//! Clean-room Wwise/Tremor float MDCT: `mdct_backward` (guest `0x10058d010`)
//! and `mdct_unroll_lap` (guest `0x10058dd00`).
//!
//! The structure is Xiph Tremor's (BSD-3): presymmetric pass, generic
//! butterflies, a 32-point SSE butterfly, bit reversal, step 7 and step 8.
//! Wwise's float port vectorises the middle stages with 4-lane SSE and orders
//! operations differently from the C source, so this module follows the
//! *machine code* op by op (lane-wise SSE semantics from [`crate::fp`]) rather
//! than Tremor's source. Index arithmetic replaces the original pointer walks.
//!
//! The two trig tables are passed in from the game image (they are not
//! regenerated, so values match bit for bit):
//!
//! * `sincos0` — image `0xe0ba80`, 1026 floats: `(sin, cos)(k·π/2048)`,
//!   `k = 0..=512`.
//! * `sincos1` — image `0xe0ca90`, 1024 floats: `(sin, cos)((k+½)·π/2048)`,
//!   `k = 0..512`.
//!
//! The small SSE constants (`cos π/8` vectors, sign masks, `0.5`, `0.25`) and
//! the 4-bit reversal table are fixed image data, embedded here as raw bits.

use crate::fp::{F32x4, X86F32};
use crate::{Error, Result};

/// Entries required in `sincos0` (`sincos_lookup0`).
pub const SINCOS0_LEN: usize = 1026;
/// Entries required in `sincos1` (`sincos_lookup1`).
pub const SINCOS1_LEN: usize = 1024;
/// Smallest supported block size (one 32-point butterfly).
pub const MIN_N: usize = 64;
/// Largest supported block size (trig stride `2 << (13 − log2 n)` ≥ 2).
pub const MAX_N: usize = 8192;

/// 4-bit reversal table (image `0xe0da90`).
pub const BITREV4: [u8; 16] = [0, 8, 4, 12, 2, 10, 6, 14, 1, 9, 5, 13, 3, 11, 7, 15];

/// `0.001953125` = 2⁻⁹ (image `0xe288f0`): Tremor's `>> 9`.
pub const UNROLL_SCALE: f32 = f32::from_bits(0x3B00_0000);
/// `-0.001953125` (image `0xe0daa0`): the post-lap tail `(-x) >> 9`.
pub const UNROLL_SCALE_NEG: f32 = f32::from_bits(0xBB00_0000);

const HALF: f32 = f32::from_bits(0x3F00_0000); // 0xdc6400
const QUARTER: f32 = f32::from_bits(0x3E80_0000); // 0xdc6574
const ONE: f32 = f32::from_bits(0x3F80_0000); // 0xdc6424

const MASK_PPMM: F32x4 = F32x4::from_bits([0x3F80_0000, 0x3F80_0000, 0xBF80_0000, 0xBF80_0000]); // 0xe0b9e0
const MASK_MMPP: F32x4 = F32x4::from_bits([0xBF80_0000, 0xBF80_0000, 0x3F80_0000, 0x3F80_0000]); // 0xe0b9f0
const C_BA00: F32x4 = F32x4::from_bits([0xBEC3_EF15, 0x3F6C_835E, 0x3EC3_EF15, 0xBF6C_835E]);
const C_BA10: F32x4 = F32x4::from_bits([0x3F6C_835E, 0x3EC3_EF15, 0x3F6C_835E, 0x3EC3_EF15]);
const C_BA20: F32x4 = F32x4::from_bits([0xBF6C_835E, 0x3EC3_EF15, 0x3F6C_835E, 0xBEC3_EF15]);
const C_BA30: F32x4 = F32x4::from_bits([0x3EC3_EF15, 0x3F6C_835E, 0x3EC3_EF15, 0x3F6C_835E]);
const C_BA40: F32x4 = F32x4::from_bits([0xBF80_0000, 0x3F80_0000, 0x3F80_0000, 0xBF80_0000]);
const C_BA50: F32x4 = F32x4::from_bits([0x3F35_04F3; 4]);
const C_BA60: F32x4 = F32x4::from_bits([0x3F80_0000, 0xBF80_0000, 0xBF80_0000, 0x3F80_0000]);

/// The image trig tables used by [`mdct_backward`].
#[derive(Debug, Clone, Copy)]
pub struct MdctTables<'a> {
    sincos0: &'a [f32],
    sincos1: &'a [f32],
}

impl<'a> MdctTables<'a> {
    /// Wraps the image tables, checking their lengths (extra entries are
    /// ignored).
    pub fn new(sincos0: &'a [f32], sincos1: &'a [f32]) -> Result<Self> {
        if sincos0.len() < SINCOS0_LEN {
            return Err(Error::BufferTooShort { what: "sincos_lookup0", needed: SINCOS0_LEN, got: sincos0.len() });
        }
        if sincos1.len() < SINCOS1_LEN {
            return Err(Error::BufferTooShort { what: "sincos_lookup1", needed: SINCOS1_LEN, got: sincos1.len() });
        }
        Ok(Self { sincos0: &sincos0[..SINCOS0_LEN], sincos1: &sincos1[..SINCOS1_LEN] })
    }
}

/// In-place inverse MDCT of block size `n` on `buf[..n/2]`, bit-exact with
/// the game's `mdct_backward(int n, float *in)`.
///
/// `n` must be a power of two in `64..=8192`; `buf` must hold at least `n/2`
/// floats. `ftz` selects MXCSR `0x9F80` (`true`) or `0x1F80` (`false`).
pub fn mdct_backward(n: usize, buf: &mut [f32], tables: &MdctTables<'_>, ftz: bool) -> Result<()> {
    if !n.is_power_of_two() || !(MIN_N..=MAX_N).contains(&n) {
        return Err(Error::InvalidBlockSize(n));
    }
    if buf.len() < n / 2 {
        return Err(Error::BufferTooShort { what: "mdct buffer", needed: n / 2, got: buf.len() });
    }
    let x = &mut buf[..n / 2];
    if ftz {
        backward::<true>(n, x, tables.sincos0, tables.sincos1);
    } else {
        backward::<false>(n, x, tables.sincos0, tables.sincos1);
    }
    Ok(())
}

fn backward<const FTZ: bool>(n: usize, x: &mut [f32], t0: &[f32], t1: &[f32]) {
    let log2n = n.trailing_zeros() as usize;
    let shift = 13 - log2n;
    let stride = 2usize << shift;
    let n2 = n >> 1;
    let n4 = n >> 2;

    presymmetric::<FTZ>(x, t0, n2, n4, stride);
    for stage in 0..log2n.saturating_sub(6) {
        butterfly_generic::<FTZ>(x, t0, n2, stage, 4 << (shift + stage));
    }
    for base in (0..n2).step_by(32) {
        butterfly_32::<FTZ>(x, base);
    }
    bitreverse(x, n2, shift);
    step7::<FTZ>(x, t0, t1, n2, stride);
    step8::<FTZ>(x, t0, t1, n2, stride);
}

/// Stage 1: the three pre-rotation loops.
fn presymmetric<const FTZ: bool>(x: &mut [f32], t: &[f32], n2: usize, n4: usize, stride: usize) {
    type X<const F: bool> = X86F32<F>;
    let (add, sub, mul) = (X::<FTZ>::add, X::<FTZ>::sub, X::<FTZ>::mul);

    // Loop 1: walk x down from n2−3 to n4 by 4, T up.
    let mut ti = 1usize;
    let mut j = n2 - 3;
    loop {
        let (ta, tb) = (t[ti - 1], t[ti]);
        let (r0, r2) = (x[j], x[j + 2]);
        x[j] = add(mul(r0, ta), mul(r2, tb));
        x[j + 2] = sub(mul(r2, ta), mul(r0, tb));
        ti += stride;
        if j < n4 + 4 {
            j = j.wrapping_sub(4);
            break;
        }
        j -= 4;
    }
    // Loop 2: continue down to 0, T back down (operands swapped).
    let mut j = j as isize;
    loop {
        let (ta, tb) = (t[ti - 1], t[ti]);
        let ju = j as usize;
        let (r0, r2) = (x[ju], x[ju + 2]);
        x[ju] = add(mul(r0, tb), mul(r2, ta));
        x[ju + 2] = sub(mul(r2, tb), mul(r0, ta));
        ti -= stride;
        j -= 4;
        if j < 0 {
            break;
        }
    }
    // Loop 3: a from the bottom, b from the top, T up.
    let mut a = 2usize;
    let mut b = n2 - 4;
    let mut ti = 1usize;
    loop {
        let (x2, x3) = (x[a - 2], x[a]);
        let (t5, t4) = (t[ti - 1], t[ti]);
        let v = sub(mul(x3, t4), mul(x2, t5));
        let (x0, x1) = (x[b], x[b + 2]);
        x[b] = v;
        x[b + 2] = add(mul(x2, t4), mul(x3, t5));
        let (u2, u3) = (t[ti + stride - 1], t[ti + stride]);
        let next_b = b.wrapping_sub(4);
        ti += stride;
        x[a - 2] = sub(mul(x1, u2), mul(x0, u3));
        x[a] = add(mul(x0, u2), mul(x1, u3));
        a += 4;
        if b < n4 + 4 {
            break;
        }
        b = next_b;
    }
}

/// One generic butterfly stage (`stage` = 0 for the first), SSE version.
fn butterfly_generic<const FTZ: bool>(x: &mut [f32], t: &[f32], n2: usize, stage: usize, step: usize) {
    type X<const F: bool> = X86F32<F>;
    let (addps, subps, mulps) = (X::<FTZ>::addps, X::<FTZ>::subps, X::<FTZ>::mulps);
    let (shufps, pshufd) = (F32x4::shufps, F32x4::pshufd);

    let blocks = 1usize << stage;
    let blk = n2 >> stage;
    let half = blk >> 1;
    for block in 0..blocks {
        let r15 = block * blk;
        // `up` walks the upper half, `lo` the lower half, both downwards.
        let mut up = r15 + blk - 4;
        let mut lo = r15 + half - 4;
        let mut ti = 0usize;
        loop {
            let x2 = F32x4::load(x, up);
            let x3 = F32x4::load(x, lo);
            let x5 = pshufd(shufps(x3, x2, 0xd8), 0x72);
            let x4 = pshufd(shufps(x3, x2, 0x8d), 0x72);
            addps(x4, x5).store(x, up);
            let x5 = shufps(x2, x3, 0x89);
            let x2 = subps(shufps(x2, x3, 0xdc), x5);
            let x4 = pshufd(x2, 0xc9);
            let (c0, c1) = (t[ti], t[ti + 1]);
            ti += step;
            let x3 = mulps(F32x4::splat(c0), x4);
            let x4 = pshufd(x2, 0x9c);
            let x2 = mulps(mulps(F32x4::splat(c1), x4), MASK_PPMM);
            addps(x2, x3).store(x, lo);
            up = up.wrapping_sub(4);
            lo = lo.wrapping_sub(4);
            if ti >= 1024 {
                break;
            }
        }
        loop {
            let x2 = F32x4::load(x, up);
            let x3 = F32x4::load(x, lo);
            let x4 = pshufd(shufps(x3, x2, 0xd8), 0x72);
            let x5 = pshufd(shufps(x3, x2, 0x8d), 0x72);
            addps(x5, x4).store(x, up);
            let x4 = shufps(x2, x3, 0x9d);
            let x2 = subps(shufps(x2, x3, 0xc8), x4);
            let x5 = pshufd(x2, 0x9c);
            let (c0, c1) = (t[ti], t[ti + 1]);
            let x3 = mulps(F32x4::splat(c0), x5);
            let x5 = pshufd(x2, 0xc9);
            let x2 = mulps(mulps(F32x4::splat(c1), x5), MASK_MMPP);
            addps(x2, x3).store(x, lo);
            ti -= step;
            up = up.wrapping_sub(4);
            lo = lo.wrapping_sub(4);
            if ti == 0 {
                break;
            }
        }
    }
}

/// The 32-point butterfly at `x[b..b+32]` (74 packed ops in the original),
/// transcribed register by register.
#[allow(clippy::many_single_char_names)]
fn butterfly_32<const FTZ: bool>(x: &mut [f32], b: usize) {
    type X<const F: bool> = X86F32<F>;
    let (addps, subps, mulps) = (X::<FTZ>::addps, X::<FTZ>::subps, X::<FTZ>::mulps);
    let (shufps, pshufd) = (F32x4::shufps, F32x4::pshufd);
    let (movhlps, movlhps) = (F32x4::movhlps, F32x4::movlhps);
    let ld = |x: &[f32], o: usize| F32x4::load(x, b + o);

    let x13 = C_BA50;
    let mut x0 = ld(x, 0);
    let mut x12 = ld(x, 16);
    let mut x10 = shufps(x12, x0, 0x8d);
    x12 = shufps(x12, x0, 0xd8);
    x0 = ld(x, 8);
    let mut x3 = ld(x, 24);
    let mut x1 = subps(x12, x10);
    let mut x6 = shufps(x3, x0, 0x8d);
    x3 = shufps(x3, x0, 0xd8);
    let mut x2 = subps(x3, x6);
    x0 = pshufd(x2, 0xd8);
    let mut x4 = pshufd(x2, 0x8d);
    x4 = mulps(x4, C_BA00);
    x0 = mulps(x0, C_BA10);
    let mut x7 = mulps(pshufd(x1, 0x8d), C_BA20);
    x1 = mulps(pshufd(x1, 0xd8), C_BA30);
    let mut x5 = ld(x, 4);
    x2 = ld(x, 20);
    x1 = addps(x1, x7);
    x0 = addps(x0, x4);
    x7 = shufps(x2, x5, 0x8d);
    x2 = shufps(x2, x5, 0xd8);
    let spill_b = x2;
    x4 = subps(x2, x7);
    let spill_c = x7;
    x5 = pshufd(x4, 0x99);
    let x11c = C_BA40;
    x5 = mulps(x5, x11c);
    x2 = pshufd(x4, 0xcc);
    x2 = addps(x2, x5);
    let mut x8 = shufps(x0, x1, 0x8d);
    x0 = shufps(x0, x1, 0xd8);
    x5 = pshufd(x6, 0xd8);
    let mut x9 = pshufd(x3, 0xd8);
    x1 = pshufd(x10, 0xd8);
    x3 = pshufd(x12, 0xd8);
    x3 = addps(x3, x1);
    x1 = ld(x, 12);
    x9 = addps(x9, x5);
    x7 = ld(x, 28);
    x5 = shufps(x7, x1, 0x9d);
    x4 = shufps(x7, x1, 0xc8);
    x4 = subps(x4, x5);
    x2 = mulps(x2, x13);
    x12 = pshufd(x4, 0x9c);
    x6 = shufps(x2, x12, 0x8c);
    x4 = shufps(x2, x12, 0xd9);
    let x14 = shufps(x12, x2, 0xd8);
    x12 = shufps(x12, x2, 0x8d);
    x10 = shufps(x9, x3, 0x8d);
    x9 = shufps(x9, x3, 0xd8);
    let x15 = shufps(x7, x1, 0xd8);
    x7 = shufps(x7, x1, 0x8d);
    x2 = subps(x0, x8);
    x1 = pshufd(x8, 0xd8);
    x5 = pshufd(x0, 0xd8);
    x5 = addps(x5, x1);
    let x13b = mulps(pshufd(x2, 0x9d), x11c);
    x3 = subps(x9, x10);
    x8 = mulps(pshufd(x3, 0x9d), x11c);
    x0 = pshufd(x12, 0xd8);
    x1 = pshufd(x14, 0xd8);
    x1 = addps(x1, x0);
    x6 = subps(x6, x4);
    x0 = pshufd(x7, 0xd8);
    x7 = pshufd(x15, 0xd8);
    x7 = addps(x7, x0);
    x4 = pshufd(spill_c, 0xd8);
    x0 = pshufd(spill_b, 0xd8);
    x0 = addps(x0, x4);
    x2 = pshufd(x2, 0xc8);
    x2 = addps(x2, x13b);
    x2 = mulps(x2, C_BA50);
    x6 = pshufd(x6, 0x36);
    x4 = shufps(x2, x6, 0xdd);
    x2 = shufps(x2, x6, 0x88);
    let mut x11 = addps(x2, x4);
    x2 = subps(x2, x4);
    x12 = shufps(x5, x1, 0xdd);
    x5 = shufps(x5, x1, 0x88);
    x1 = pshufd(x3, 0xc8);
    x1 = addps(x1, x8);
    x6 = shufps(x0, x7, 0x8c);
    x4 = shufps(x0, x7, 0xd9);
    x3 = shufps(x7, x0, 0xd8);
    x7 = shufps(x7, x0, 0x8d);
    x7 = pshufd(x7, 0xd8);
    x0 = pshufd(x3, 0xd8);
    x0 = addps(x0, x7);
    x7 = pshufd(x10, 0xd8);
    x3 = pshufd(x9, 0xd8);
    x3 = addps(x3, x7);
    x1 = mulps(x1, C_BA50);
    x7 = shufps(x3, x0, 0xdd);
    x3 = shufps(x3, x0, 0x88);
    x6 = subps(x6, x4);
    x6 = pshufd(x6, 0x36);
    x0 = addps(x5, x12);
    x5 = subps(x5, x12);
    x9 = addps(x3, x7);
    x3 = subps(x3, x7);
    x7 = pshufd(x2, 0x11);
    let x10c = C_BA60;
    x7 = mulps(x7, x10c);
    x2 = movhlps(x2, x2);
    x2 = addps(x2, x7);
    x8 = shufps(x1, x6, 0xdd);
    x1 = shufps(x1, x6, 0x88);
    x2.store(x, b);
    x2 = movlhps(x11, x11);
    x4 = MASK_MMPP;
    x2 = mulps(x2, x4);
    x11 = movhlps(x11, x11);
    x11 = addps(x11, x2);
    x2 = movlhps(x0, x0);
    x2 = mulps(x2, x4);
    x0 = movhlps(x0, x0);
    x0 = addps(x0, x2);
    x2 = pshufd(x5, 0x11);
    x2 = mulps(x2, x10c);
    x5 = movhlps(x5, x5);
    x5 = addps(x5, x2);
    x6 = movlhps(x9, x9);
    x6 = mulps(x6, x4);
    x2 = addps(x1, x8);
    x7 = movlhps(x2, x2);
    x7 = mulps(x7, x4);
    x9 = movhlps(x9, x9);
    x9 = addps(x9, x6);
    x6 = pshufd(x3, 0x11);
    x6 = mulps(x6, x10c);
    x3 = movhlps(x3, x3);
    x3 = addps(x3, x6);
    x2 = movhlps(x2, x2);
    x11.store(x, b + 4);
    x5.store(x, b + 8);
    x0.store(x, b + 12);
    x2 = addps(x2, x7);
    x1 = subps(x1, x8);
    x0 = mulps(pshufd(x1, 0x11), x10c);
    x1 = movhlps(x1, x1);
    x1 = addps(x1, x0);
    x1.store(x, b + 16);
    x2.store(x, b + 20);
    x3.store(x, b + 24);
    x9.store(x, b + 28);
}

/// Bit-reversal permutation of the `n2/2` complex pairs.
fn bitreverse(x: &mut [f32], n2: usize, shift: usize) {
    let mut ai = n2 - 2;
    let mut cnt = 0usize;
    loop {
        let rev = (usize::from(BITREV4[cnt & 0xf]) << 8)
            | (usize::from(BITREV4[(cnt >> 4) & 0xf]) << 4)
            | usize::from(BITREV4[cnt >> 8]);
        let bi = rev >> shift;
        if ai > bi {
            x.swap(bi, ai);
            x.swap(bi + 1, ai + 1);
        }
        cnt += 1;
        if ai == 0 {
            break;
        }
        ai -= 2;
    }
}

/// Step 7: symmetric post-rotation from both ends towards the middle.
fn step7<const FTZ: bool>(x: &mut [f32], t0: &[f32], t1: &[f32], n2: usize, stride: usize) {
    type X<const F: bool> = X86F32<F>;
    let (add, sub, mul) = (X::<FTZ>::add, X::<FTZ>::sub, X::<FTZ>::mul);
    let (t, base) = if stride >= 4 { (t0, stride >> 1) } else { (t1, 0) };
    let bound = base + 1024;

    let mut tj = base + 1;
    let mut i = 0usize;
    let mut d = n2 - 1;
    loop {
        let (x3, x1, x9, x10) = (x[i], x[i + 1], x[d - 1], x[d]);
        let s = add(x3, x9);
        let dif = sub(x10, x1);
        let (ta, tb) = (t[tj - 1], t[tj]);
        let x6 = mul(dif, ta);
        let x5 = mul(add(mul(s, tb), x6), HALF);
        let x7 = mul(s, ta);
        let x2 = mul(sub(mul(dif, tb), x7), HALF);
        let x1b = mul(add(x1, x10), HALF);
        x[i] = add(x1b, x5);
        let x3b = mul(sub(x3, x9), HALF);
        let x4 = add(x3b, x2);
        let x2b = sub(x2, x3b);
        let x1c = sub(x1b, x5);
        let cont = tj + stride - 1 < bound;
        tj += stride;
        x[i + 1] = x4;
        i += 2;
        x[d - 1] = x1c;
        x[d] = x2b;
        d -= 2;
        if !cont {
            break;
        }
    }

    let mut d2 = n2 - 2 - i;
    tj -= stride;
    loop {
        let (x9, x10, x3, x1) = (x[d2], x[d2 + 1], x[i], x[i + 1]);
        let s = add(x3, x9);
        let dif = sub(x10, x1);
        let (ta, tb) = (t[tj - 1], t[tj]);
        let x0 = mul(dif, tb);
        let x5 = mul(s, ta);
        let x7 = mul(s, tb);
        let x2 = sub(mul(dif, ta), x7);
        let x5b = mul(add(x5, x0), HALF);
        let x1b = mul(add(x1, x10), HALF);
        x[i] = add(x1b, x5b);
        let x2c = mul(x2, HALF);
        let x3b = mul(sub(x3, x9), HALF);
        let x0b = add(x3b, x2c);
        let x2d = sub(x2c, x3b);
        let x1c = sub(x1b, x5b);
        tj = tj.wrapping_sub(stride);
        let next_i = i + 2;
        x[i + 1] = x0b;
        i = next_i;
        x[d2] = x1c;
        x[d2 + 1] = x2d;
        let old_d2 = d2;
        if next_i >= old_d2 {
            break;
        }
        d2 -= 2;
    }
}

/// Step 8: final rotation, with Tremor's interpolated half/quarter-step
/// variants for `n = 4096` and `n = 8192` (including its `x+5, x+6` quirk).
#[allow(clippy::many_single_char_names)]
fn step8<const FTZ: bool>(x: &mut [f32], t0: &[f32], t1: &[f32], n2: usize, stride: usize) {
    type X<const F: bool> = X86F32<F>;
    let (add, sub, mul, neg) = (X::<FTZ>::add, X::<FTZ>::sub, X::<FTZ>::mul, X::<FTZ>::neg);
    let step = stride >> 2;
    let mut i = 0usize;
    match step {
        0 => {
            // Quarter-step interpolation (n = 8192).
            let mut ta1 = ONE; // xmm3
            let mut ta0 = 0.0f32; // xmm0
            let mut c = 1usize; // sincos1
            let mut e = 3usize; // sincos0
            while i < n2 {
                let v0 = t1[c - 1];
                let v1 = t1[c];
                let q1 = mul(sub(v1, ta1), QUARTER);
                ta1 = add(ta1, q1);
                let (r0, r1) = (x[i], x[i + 1]);
                let p0 = mul(r0, ta1);
                let p1 = mul(ta1, r1);
                let q0 = mul(sub(v0, ta0), QUARTER);
                ta0 = add(ta0, q0);
                x[i] = sub(mul(r0, ta0), p1);
                c += 2;
                let u0 = sub(v0, q0);
                let u1 = sub(v1, q1);
                x[i + 1] = sub(mul(neg(r1), ta0), p0);
                let (r2, r3) = (x[i + 2], x[i + 3]);
                let p2 = mul(r2, u1);
                let p3 = mul(u1, r3);
                x[i + 2] = sub(mul(r2, u0), p3);
                x[i + 3] = sub(mul(neg(r3), u0), p2);
                let n0 = t0[e - 1];
                let n1 = t0[e];
                let w0 = sub(n0, v0);
                let q1b = mul(sub(n1, v1), QUARTER);
                let w1 = mul(add(v1, q1b), x[i + 5]);
                let q0b = mul(w0, QUARTER);
                x[i + 4] = sub(mul(add(v0, q0b), x[i + 4]), w1);
                let z0 = sub(n0, q0b);
                let z1 = sub(n1, q1b);
                e += 2;
                let (r6, r7) = (x[i + 6], x[i + 7]);
                let p6 = mul(r6, z1);
                let p7 = mul(z1, r7);
                x[i + 5] = sub(mul(r6, z0), p7);
                x[i + 6] = sub(mul(neg(r7), z0), p6);
                ta0 = n0;
                ta1 = n1;
                i += 8;
            }
        }
        1 => {
            // Half-step interpolation (n = 4096).
            let mut ta1 = HALF; // xmm3 = T[1]·½
            let mut ta0 = 0.0f32; // xmm0 = T[0]·½
            let mut c = 1usize;
            let mut e = 3usize;
            while i < n2 {
                let v1 = mul(t1[c], HALF);
                ta1 = add(ta1, v1);
                let (r0, r1) = (x[i], x[i + 1]);
                let p0 = mul(r0, ta1);
                let p1 = mul(ta1, r1);
                let v0 = mul(t1[c - 1], HALF);
                ta0 = add(ta0, v0);
                x[i] = sub(mul(r0, ta0), p1);
                x[i + 1] = sub(mul(neg(r1), ta0), p0);
                c += 2;
                let n0 = mul(t0[e - 1], HALF);
                let s0 = add(v0, n0);
                let n1 = mul(t0[e], HALF);
                let s1 = add(v1, n1);
                let (r2, r3) = (x[i + 2], x[i + 3]);
                e += 2;
                let p2 = mul(r2, s1);
                let p3 = mul(s1, r3);
                x[i + 2] = sub(mul(r2, s0), p3);
                x[i + 3] = sub(mul(neg(r3), s0), p2);
                ta0 = n0;
                ta1 = n1;
                i += 4;
            }
        }
        _ => {
            let (t, mut c) = if step >= 4 { (t0, (stride >> 3) + 1) } else { (t1, 1) };
            while i < n2 {
                let (ta, tb) = (t[c - 1], t[c]);
                let (r0, r1) = (x[i], x[i + 1]);
                let p = mul(r0, tb);
                x[i] = sub(mul(r0, ta), mul(tb, r1));
                x[i + 1] = sub(mul(neg(r1), ta), p);
                c += step;
                i += 2;
            }
        }
    }
}

/// Arguments of `mdct_unroll_lap` (Tremor names).
#[derive(Debug, Clone, Copy)]
pub struct UnrollLap<'a> {
    /// Short block size.
    pub n0: i32,
    /// Long block size.
    pub n1: i32,
    /// Previous window is long (`lW`).
    pub lw: i32,
    /// Current window is long (`W`).
    pub w: i32,
    /// Current block's `mdct_backward` output (`in`).
    pub input: &'a [f32],
    /// Previous block's right half (`right`).
    pub right: &'a [f32],
    /// Short window (`w0`).
    pub w0: &'a [f32],
    /// Long window (`w1`).
    pub w1: &'a [f32],
    /// Output stride in samples (interleaved channels).
    pub step: usize,
    /// First sample of this frame to produce.
    pub start: i32,
    /// One past the last sample of this frame to produce.
    pub end: i32,
}

/// Tremor `CLIP_TO_15` on a `cvttss2si` result, as compiled: branch-free
/// masks against `0x7fff` and `0xffff8000` (so integer indefinite, i.e. any
/// value ≥ 2³¹ or NaN, clamps to **−32768**).
#[inline(always)]
pub fn clip_to_15(v: i32) -> i16 {
    if v > 0x7FFF {
        i16::MAX
    } else if v < -0x8000 {
        i16::MIN
    } else {
        v as i16
    }
}

#[inline(always)]
fn to_pcm<const FTZ: bool>(v: f32) -> i16 {
    clip_to_15(X86F32::<FTZ>::cvttss2si32(v))
}

fn get(s: &[f32], i: isize, what: &'static str) -> Result<f32> {
    usize::try_from(i).ok().and_then(|i| s.get(i).copied()).ok_or(Error::OutOfBounds(what))
}

/// Writes PCM through a stride, bounds-checked.
struct Out<'o> {
    buf: &'o mut [i16],
    pos: usize,
    step: usize,
    written: usize,
}

impl Out<'_> {
    fn push(&mut self, v: i16) -> Result<()> {
        let slot = self.buf.get_mut(self.pos).ok_or(Error::OutOfBounds("unroll_lap output"))?;
        *slot = v;
        self.pos += self.step;
        self.written += 1;
        Ok(())
    }
}

/// Clean-room `mdct_unroll_lap`: overlap-adds the previous block's right half
/// with the current block, windows, scales by 2⁻⁹, truncates (`cvttss2si`) and
/// clamps to `i16`, writing `out[k·step]`.
///
/// Returns the number of samples written. Index errors (inconsistent sizes)
/// return [`Error::OutOfBounds`]; samples produced before the error remain in
/// `out`.
pub fn mdct_unroll_lap(args: &UnrollLap<'_>, out: &mut [i16], ftz: bool) -> Result<usize> {
    if args.step == 0 {
        return Err(Error::InvalidParameter("unroll_lap step must be ≥ 1"));
    }
    if ftz { unroll_lap::<true>(args, out) } else { unroll_lap::<false>(args, out) }
}

fn unroll_lap<const FTZ: bool>(a: &UnrollLap<'_>, out: &mut [i16]) -> Result<usize> {
    type X<const F: bool> = X86F32<F>;
    let (add, sub, mul) = (X::<FTZ>::add, X::<FTZ>::sub, X::<FTZ>::mul);
    let min = |p: i32, q: i32| if p < q { p } else { q };

    let both_long = a.w != 0 && a.lw != 0;
    let mut l = isize::try_from(if both_long { a.n1 >> 1 } else { a.n0 >> 1 }).unwrap_or(0);
    let mut r = isize::try_from(if a.lw != 0 { a.n1 >> 2 } else { a.n0 >> 2 }).unwrap_or(0);
    let (wr_win, wl_win) = if both_long { (a.w1, a.w1) } else { (a.w0, a.w0) };
    let mut wr = isize::try_from(if both_long { a.n1 >> 1 } else { a.n0 >> 1 }).unwrap_or(0);
    let mut wl: isize = 0;

    let pre_lap = if a.lw != 0 && a.w == 0 { (a.n1 >> 2) - (a.n0 >> 2) } else { 0 };
    let half_lap = if both_long { a.n1 >> 2 } else { a.n0 >> 2 };
    let post_lap = if a.lw == 0 && a.w != 0 { (a.n1 >> 2) - (a.n0 >> 2) } else { 0 };

    let mut start = a.start;
    let mut end = a.end;
    let mut o = Out { buf: out, pos: 0, step: a.step, written: 0 };

    // Direct copy of the previous long block's tail.
    if pre_lap != 0 {
        let n = min(end, pre_lap);
        let off = min(start, pre_lap);
        let post = r - n as isize;
        r -= off as isize;
        start -= off;
        end -= n;
        while r > post {
            r -= 1;
            o.push(to_pcm::<FTZ>(mul(get(a.right, r, "unroll_lap right")?, UNROLL_SCALE)))?;
        }
    }

    // Cross-lap, first half (walking down).
    let n = min(end, half_lap);
    let off = min(start, half_lap);
    let post = r - n as isize;
    r -= off as isize;
    l -= 2 * off as isize;
    start -= off;
    wr -= off as isize;
    wl += off as isize;
    end -= n;
    while r > post {
        l -= 2;
        r -= 1;
        wr -= 1;
        let rv = mul(get(a.right, r, "unroll_lap right")?, get(wr_win, wr, "unroll_lap window")?);
        let lv = mul(get(a.input, l, "unroll_lap input")?, get(wl_win, wl, "unroll_lap window")?);
        wl += 1;
        o.push(to_pcm::<FTZ>(mul(add(rv, lv), UNROLL_SCALE)))?;
    }

    // Cross-lap, second half (walking up).
    let n = min(end, half_lap);
    let off = min(start, half_lap);
    let post = r + n as isize;
    r += off as isize;
    l += 2 * off as isize;
    start -= off;
    end -= n;
    wr -= off as isize;
    wl += off as isize;
    while r < post {
        wr -= 1;
        let lv = mul(get(a.input, l, "unroll_lap input")?, get(wl_win, wl, "unroll_lap window")?);
        wl += 1;
        let rv = mul(get(a.right, r, "unroll_lap right")?, get(wr_win, wr, "unroll_lap window")?);
        r += 1;
        o.push(to_pcm::<FTZ>(mul(sub(rv, lv), UNROLL_SCALE)))?;
        l += 2;
    }

    // Direct copy of the current long block's head.
    if post_lap != 0 {
        let n = min(end, post_lap);
        let off = min(start, post_lap);
        let post = l + 2 * n as isize;
        l += 2 * off as isize;
        while l < post {
            o.push(to_pcm::<FTZ>(mul(get(a.input, l, "unroll_lap input")?, UNROLL_SCALE_NEG)))?;
            l += 2;
        }
    }
    Ok(o.written)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::f64::consts::PI;

    /// Tables shaped like the image ones (values from `f64` trig).
    pub(crate) fn test_tables() -> (Vec<f32>, Vec<f32>) {
        let mut t0 = Vec::with_capacity(SINCOS0_LEN);
        for k in 0..=512 {
            let a = k as f64 * PI / 2048.0;
            t0.push(a.sin() as f32);
            t0.push(a.cos() as f32);
        }
        let mut t1 = Vec::with_capacity(SINCOS1_LEN);
        for k in 0..512 {
            let a = (k as f64 + 0.5) * PI / 2048.0;
            t1.push(a.sin() as f32);
            t1.push(a.cos() as f32);
        }
        (t0, t1)
    }

    fn run(n: usize, input: &[f32], ftz: bool) -> Vec<f32> {
        let (t0, t1) = test_tables();
        let tables = MdctTables::new(&t0, &t1).unwrap();
        let mut buf = input.to_vec();
        mdct_backward(n, &mut buf, &tables, ftz).unwrap();
        buf
    }

    /// Direct `O(n²)` IMDCT in `f64`, packed the way Tremor's
    /// `mdct_backward` leaves it: with
    /// `y[t] = Σ_j X[j]·cos(2π/n·(t + ½ + n/4)·(j + ½))`,
    /// `out[2m] = y[n/4 − 1 − m]` and `out[2m+1] = y[3n/4 − 1 − m]`.
    fn reference(n: usize, x: &[f32]) -> Vec<f64> {
        let y = |t: usize| -> f64 {
            x.iter()
                .enumerate()
                .map(|(j, &v)| {
                    let arg = 2.0 * PI / n as f64 * (t as f64 + 0.5 + n as f64 / 4.0) * (j as f64 + 0.5);
                    f64::from(v) * arg.cos()
                })
                .sum()
        };
        let mut out = vec![0.0; n / 2];
        for m in 0..n / 4 {
            out[2 * m] = y(n / 4 - 1 - m);
            out[2 * m + 1] = y(3 * n / 4 - 1 - m);
        }
        out
    }

    fn assert_close(n: usize, got: &[f32], want: &[f64], tol: f64, what: &str) {
        let err = got.iter().zip(want).map(|(&g, &w)| (f64::from(g) - w).abs()).fold(0.0, f64::max);
        assert!(err < tol, "{what} n={n}: max error {err} ≥ {tol}");
    }

    /// Like [`assert_close`] against [`reference`], but for `n = 8192`
    /// applies Tremor's step-8 quirk (`XPROD31(…, x+5, x+6)`): in every group
    /// of 8 outputs, lane 5 holds reference lane 6, lane 6 holds lane 7, and
    /// lane 7 keeps its pre-step-8 value (not compared).
    fn assert_matches_reference(n: usize, got: &[f32], input: &[f32], tol: f64, what: &str) {
        let want = reference(n, input);
        if n != MAX_N {
            return assert_close(n, got, &want, tol, what);
        }
        let mut g = Vec::new();
        let mut w = Vec::new();
        for (q, chunk) in got.as_chunks::<8>().0.iter().enumerate() {
            let r = &want[q * 8..q * 8 + 8];
            g.extend_from_slice(&chunk[..7]);
            w.extend_from_slice(&[r[0], r[1], r[2], r[3], r[4], r[6], r[7]]);
        }
        assert_close(n, &g, &w, tol, what);
    }

    fn lcg(seed: &mut u64) -> f32 {
        *seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((*seed >> 40) as f32 / (1u64 << 24) as f32) * 2.0 - 1.0
    }

    #[test]
    fn table_validation_and_block_sizes() {
        let (t0, t1) = test_tables();
        assert!(MdctTables::new(&t0[..1025], &t1).is_err());
        assert!(MdctTables::new(&t0, &t1[..1023]).is_err());
        let tables = MdctTables::new(&t0, &t1).unwrap();
        let mut buf = vec![0.0f32; 4096];
        for bad in [0, 32, 48, 100, 16384] {
            assert_eq!(mdct_backward(bad, &mut buf, &tables, true), Err(Error::InvalidBlockSize(bad)));
        }
        assert!(matches!(
            mdct_backward(256, &mut buf[..127], &tables, true),
            Err(Error::BufferTooShort { needed: 128, got: 127, .. })
        ));
    }

    #[test]
    fn zero_in_zero_out_all_sizes() {
        let mut n = MIN_N;
        while n <= MAX_N {
            let out = run(n, &vec![0.0; n / 2], true);
            assert!(out.iter().all(|&v| v == 0.0), "n={n}");
            n <<= 1;
        }
    }

    #[test]
    fn impulse_matches_direct_imdct_all_sizes() {
        let mut n = MIN_N;
        while n <= MAX_N {
            let n2 = n / 2;
            for k in [0, 1, n2 / 3, n2 - 1] {
                let mut input = vec![0.0f32; n2];
                input[k] = 1.0;
                let out = run(n, &input, true);
                assert_matches_reference(n, &out, &input, 2e-5, "impulse");
            }
            n <<= 1;
        }
    }

    #[test]
    fn cosine_input_matches_direct_imdct() {
        for n in [64, 256, 1024, 4096, 8192] {
            let n2 = n / 2;
            let input: Vec<f32> =
                (0..n2).map(|i| (2.0 * PI * 5.3 * i as f64 / n2 as f64).cos() as f32).collect();
            let out = run(n, &input, false);
            let tol = 2e-5 * (n2 as f64);
            assert_matches_reference(n, &out, &input, tol, "cosine");
        }
    }

    #[test]
    fn random_input_matches_direct_imdct_and_is_linear() {
        for n in [64, 128, 512, 2048, 8192] {
            let n2 = n / 2;
            let mut seed = n as u64;
            let a: Vec<f32> = (0..n2).map(|_| lcg(&mut seed)).collect();
            let b: Vec<f32> = (0..n2).map(|_| lcg(&mut seed)).collect();
            let sum: Vec<f32> = a.iter().zip(&b).map(|(p, q)| p + q).collect();
            let (ya, yb, ys) = (run(n, &a, true), run(n, &b, true), run(n, &sum, true));
            let tol = 2e-6 * (n2 as f64) * (n.trailing_zeros() as f64);
            assert_matches_reference(n, &ya, &a, tol, "random");
            let lin: Vec<f32> = ya.iter().zip(&yb).map(|(p, q)| p + q).collect();
            let ys64: Vec<f64> = ys.iter().map(|&v| f64::from(v)).collect();
            assert_close(n, &lin, &ys64, tol, "linearity");
        }
    }

    #[test]
    fn n8192_reproduces_tremor_step8_lane_quirk() {
        let n = MAX_N;
        let n2 = n / 2;
        let mut input = vec![0.0f32; n2];
        input[1] = 1.0;
        let out = run(n, &input, true);
        let want = reference(n, &input);
        let mut bad_lanes = [0usize; 8];
        for (i, (&g, &w)) in out.iter().zip(&want).enumerate() {
            if (f64::from(g) - w).abs() > 1e-4 {
                bad_lanes[i % 8] += 1;
            }
        }
        // Only lanes 5, 6, 7 of each 8-group differ from a true IMDCT.
        assert_eq!(bad_lanes, [0, 0, 0, 0, 0, n2 / 8, n2 / 8, n2 / 8]);
        assert!((f64::from(out[5]) - want[6]).abs() < 1e-5);
        assert!((f64::from(out[6]) - want[7]).abs() < 1e-5);
    }

    #[test]
    fn deterministic_and_mode_independent_for_normal_data() {
        let n = 2048;
        let mut seed = 7;
        let a: Vec<f32> = (0..n / 2).map(|_| lcg(&mut seed)).collect();
        assert_eq!(run(n, &a, true), run(n, &a, true));
        // No denormals anywhere → FTZ mode is bit-identical to default.
        let (p, q) = (run(n, &a, true), run(n, &a, false));
        assert_eq!(p.iter().map(|v| v.to_bits()).collect::<Vec<_>>(), q.iter().map(|v| v.to_bits()).collect::<Vec<_>>());
    }

    #[test]
    fn denormal_input_flushes_only_under_ftz() {
        let n = 256;
        let mut input = vec![0.0f32; n / 2];
        input[3] = f32::from_bits(0x0000_1000);
        let fz = run(n, &input, true);
        let nz = run(n, &input, false);
        assert!(fz.iter().all(|&v| v == 0.0));
        assert!(nz.iter().any(|&v| v != 0.0));
        assert!(nz.iter().all(|&v| v == 0.0 || v.is_subnormal()));
    }

    #[test]
    fn clip_matches_branchless_masks() {
        let masked = |v: i32| -> i16 {
            let gt = if v > 0x7fff { u32::MAX } else { 0 };
            let lt = if v < -0x8000 { u32::MAX } else { 0 };
            let a = (v as u32).wrapping_add(0x8001) & gt;
            let b = (v as u32).wrapping_add(0x8000) & lt;
            (v as u32).wrapping_sub(a).wrapping_sub(b) as u16 as i16
        };
        for v in [i32::MIN, i32::MIN + 1, -40000, -32769, -32768, -1, 0, 1, 32767, 32768, 40000, i32::MAX] {
            assert_eq!(clip_to_15(v), masked(v), "{v}");
        }
        let mut s = 1u64;
        for _ in 0..10_000 {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1);
            let v = (s >> 32) as i32;
            assert_eq!(clip_to_15(v), masked(v));
        }
    }

    #[test]
    fn pcm_conversion_edges() {
        type Z = X86F32<true>;
        let pcm = |v: f32| to_pcm::<true>(Z::mul(v, UNROLL_SCALE));
        assert_eq!(pcm(512.0), 1);
        assert_eq!(pcm(511.9), 0); // truncation
        assert_eq!(pcm(-511.9), 0);
        assert_eq!(pcm(-1023.0), -1);
        assert_eq!(pcm(32767.0 * 512.0), 32767);
        assert_eq!(pcm(40000.0 * 512.0), 32767);
        assert_eq!(pcm(-40000.0 * 512.0), -32768);
        // ≥ 2^31 after scaling → integer indefinite → −32768 (not +32767).
        assert_eq!(pcm(2_147_483_648.0 * 512.0), -32768);
        assert_eq!(pcm(f32::INFINITY), -32768);
        assert_eq!(pcm(f32::NAN), -32768);
        assert_eq!(pcm(2_147_483_520.0 * 512.0), 32767); // largest f32 < 2^31
    }

    fn windows(n0: usize, n1: usize) -> (Vec<f32>, Vec<f32>) {
        let w = |n: usize| -> Vec<f32> {
            (0..n / 2)
                .map(|i| {
                    let s = (PI / n as f64 * (i as f64 + 0.5)).sin();
                    (0.5 * PI * s * s).sin() as f32
                })
                .collect()
        };
        (w(n0), w(n1))
    }

    #[test]
    fn unroll_lap_short_short_overlap_add() {
        let (n0, n1) = (64usize, 256usize);
        let (w0, w1) = windows(n0, n1);
        let input: Vec<f32> = (0..n0 / 2).map(|i| (i as f32 + 1.0) * 512.0).collect();
        let right: Vec<f32> = (0..n0 / 4).map(|i| (i as f32 + 100.0) * 512.0).collect();
        let args = UnrollLap {
            n0: n0 as i32,
            n1: n1 as i32,
            lw: 0,
            w: 0,
            input: &input,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 2,
            start: 0,
            end: (n0 / 2) as i32,
        };
        let mut out = vec![i16::MIN + 1; n0];
        let written = mdct_unroll_lap(&args, &mut out, true).unwrap();
        assert_eq!(written, n0 / 2);
        // Independent restatement of Tremor's two cross-lap halves.
        let half = n0 / 4;
        let mut expect = Vec::new();
        for k in 0..half {
            let r = right[half - 1 - k];
            let wr = w0[n0 / 2 - 1 - k];
            let l = input[n0 / 2 - 2 - 2 * k];
            let wl = w0[k];
            expect.push(clip_to_15(((r * wr + l * wl) * UNROLL_SCALE) as i32));
        }
        for k in 0..half {
            let r = right[k];
            let wr = w0[n0 / 2 - half - 1 - k];
            let l = input[2 * k];
            let wl = w0[half + k];
            expect.push(clip_to_15(((r * wr - l * wl) * UNROLL_SCALE) as i32));
        }
        let got: Vec<i16> = out.iter().step_by(2).copied().collect();
        assert_eq!(got, expect);
        // Untouched interleaved slots.
        assert!(out.iter().skip(1).step_by(2).all(|&v| v == i16::MIN + 1));
    }

    #[test]
    fn unroll_lap_prelap_and_postlap() {
        let (n0, n1) = (64usize, 256usize);
        let (w0, w1) = windows(n0, n1);
        let input: Vec<f32> = (0..n1 / 2).map(|i| (i as f32 - 20.0) * 1024.0).collect();
        let right: Vec<f32> = (0..n1 / 4).map(|i| (i as f32 + 1.0) * 1024.0).collect();
        // Long → short: preLap = n1/4 − n0/4 = 48 copied samples first.
        let args = UnrollLap {
            n0: n0 as i32,
            n1: n1 as i32,
            lw: 1,
            w: 0,
            input: &input,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 1,
            start: 0,
            end: 1000,
        };
        let mut out = vec![0i16; 200];
        let written = mdct_unroll_lap(&args, &mut out, false).unwrap();
        assert_eq!(written, 48 + 32);
        for k in 0..48 {
            // *--r from r = n1/4: right[63], right[62], …
            assert_eq!(out[k], clip_to_15((right[63 - k] * UNROLL_SCALE) as i32), "k={k}");
        }

        // Short → long: postLap copies −l>>9 from the long block's head.
        let args = UnrollLap { lw: 0, w: 1, start: 0, end: 1000, ..args };
        let mut out = vec![0i16; 200];
        let written = mdct_unroll_lap(&args, &mut out, false).unwrap();
        assert_eq!(written, 32 + 48);
        // After the cross-lap, l = n0/2 + 2·(n0/4)… walking up by 2.
        let l0 = n0 / 2;
        for k in 0..48 {
            let v = input[l0 + 2 * k];
            assert_eq!(out[32 + k], clip_to_15((v * UNROLL_SCALE_NEG) as i32), "k={k}");
        }
    }

    #[test]
    fn unroll_lap_start_end_window() {
        let (n0, n1) = (64usize, 256usize);
        let (w0, w1) = windows(n0, n1);
        let input: Vec<f32> = (0..n0 / 2).map(|i| i as f32 * 300.0).collect();
        let right: Vec<f32> = (0..n0 / 4).map(|i| i as f32 * -200.0).collect();
        let full = UnrollLap {
            n0: n0 as i32,
            n1: n1 as i32,
            lw: 0,
            w: 0,
            input: &input,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 1,
            start: 0,
            end: 32,
        };
        let mut all = vec![0i16; 32];
        mdct_unroll_lap(&full, &mut all, true).unwrap();
        // A sub-range [5, 27) yields exactly the corresponding samples.
        let part = UnrollLap { start: 5, end: 27, ..full };
        let mut some = vec![0i16; 32];
        let written = mdct_unroll_lap(&part, &mut some, true).unwrap();
        assert_eq!(written, 22);
        assert_eq!(&some[..22], &all[5..27]);
    }

    #[test]
    fn unroll_lap_clamps_and_overflows() {
        let (n0, n1) = (64usize, 256usize);
        let w0 = vec![1.0f32; n0 / 2];
        let w1 = vec![1.0f32; n1 / 2];
        let mut input = vec![0.0f32; n0 / 2];
        let mut right = vec![0.0f32; n0 / 4];
        right[15] = 1.0e7 * 512.0; // → +32767
        right[14] = -1.0e7 * 512.0; // → −32768
        right[13] = 3.0e9 * 512.0; // ≥ 2^31 → indefinite → −32768
        right[12] = f32::INFINITY; // → −32768
        input[0] = 5.0 * 512.0;
        let args = UnrollLap {
            n0: n0 as i32,
            n1: n1 as i32,
            lw: 0,
            w: 0,
            input: &input,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 1,
            start: 0,
            end: 32,
        };
        let mut out = vec![0i16; 32];
        mdct_unroll_lap(&args, &mut out, true).unwrap();
        assert_eq!(&out[..4], &[32767, -32768, -32768, -32768]);
        // Second half first sample: r[0]·wR − l[0]·wL = 0 − 5·512 → −5.
        assert_eq!(out[16], -5);
    }

    #[test]
    fn unroll_lap_errors() {
        let (n0, n1) = (64usize, 256usize);
        let (w0, w1) = windows(n0, n1);
        let input = vec![0.0f32; n0 / 2];
        let right = vec![0.0f32; n0 / 4];
        let args = UnrollLap {
            n0: n0 as i32,
            n1: n1 as i32,
            lw: 0,
            w: 0,
            input: &input,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 0,
            start: 0,
            end: 32,
        };
        let mut out = vec![0i16; 64];
        assert!(matches!(mdct_unroll_lap(&args, &mut out, true), Err(Error::InvalidParameter(_))));
        let args = UnrollLap { step: 4, ..args };
        assert!(matches!(mdct_unroll_lap(&args, &mut out, true), Err(Error::OutOfBounds(_))));
        let args = UnrollLap { step: 1, right: &right[..8], ..args };
        assert!(matches!(mdct_unroll_lap(&args, &mut out, true), Err(Error::OutOfBounds(_))));
        let args = UnrollLap { right: &right, end: 0, ..args };
        assert_eq!(mdct_unroll_lap(&args, &mut out, true), Ok(0));
    }

    #[test]
    fn decode_roundtrip_reconstructs_signal_shape() {
        // backward + unroll_lap on two consecutive short blocks produces
        // finite, in-range PCM and is deterministic across runs.
        let n = 256usize;
        let (t0, t1) = test_tables();
        let tables = MdctTables::new(&t0, &t1).unwrap();
        let mut seed = 99;
        let mut blk_a: Vec<f32> = (0..n / 2).map(|_| lcg(&mut seed) * 2000.0).collect();
        let mut blk_b: Vec<f32> = (0..n / 2).map(|_| lcg(&mut seed) * 2000.0).collect();
        mdct_backward(n, &mut blk_a, &tables, true).unwrap();
        mdct_backward(n, &mut blk_b, &tables, true).unwrap();
        let (w0, w1) = windows(n, 2048);
        let right: Vec<f32> = blk_a[..n / 4].to_vec();
        let args = UnrollLap {
            n0: n as i32,
            n1: 2048,
            lw: 0,
            w: 0,
            input: &blk_b,
            right: &right,
            w0: &w0,
            w1: &w1,
            step: 1,
            start: 0,
            end: (n / 2) as i32,
        };
        let mut out1 = vec![0i16; n / 2];
        let mut out2 = vec![0i16; n / 2];
        assert_eq!(mdct_unroll_lap(&args, &mut out1, true), Ok(n / 2));
        mdct_unroll_lap(&args, &mut out2, true).unwrap();
        assert_eq!(out1, out2);
        assert!(out1.iter().any(|&v| v != 0));
    }
}
