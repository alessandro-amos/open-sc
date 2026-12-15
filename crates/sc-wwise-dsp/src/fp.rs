//! Bit-exact emulation of the x86-64 SSE scalar/packed float semantics used by
//! the Wwise DSP kernels.
//!
//! The game's audio graph runs with `MXCSR = 0x9F80` (flush-to-zero on,
//! denormals-are-zero off, round-to-nearest); the rest of the engine runs with
//! the power-on default `0x1F80`. This module reproduces both modes on any
//! host (in particular arm64, whose `FPCR.FZ` behaves differently) by doing
//! the plain IEEE operation and then post-processing the result:
//!
//! * **NaN propagation** — if an input is NaN the result is the *first* NaN
//!   operand, quieted (x86 SSE rule). An invalid operation without NaN inputs
//!   (`∞−∞`, `0·∞`, `0/0`, …) yields the x86 "real indefinite" `0xFFC00000`.
//! * **Flush-to-zero** — x86 detects tininess *after* rounding to 24 bits with
//!   an unbounded exponent, so a result is flushed iff the exact value
//!   satisfies `0 < |exact| < 0x1.ffffffp-127` (= `FLT_MIN·(1−2⁻²⁵)`). The
//!   exact value is recomputed in `f64` only when the host result is in
//!   `(0, FLT_MIN]`, which keeps the common path cheap.
//! * **`maxss`/`minss`** — `a > b ? a : b` returning `b` on NaN or `±0` ties
//!   (never [`f32::max`]).
//! * **`cvttss2si`** — `i32::MIN`/`i64::MIN` ("integer indefinite") for NaN or
//!   out-of-range inputs, where Rust's `as` would saturate.
//! * **No fused multiply-add** — Rust never contracts `a * b + c`, and this
//!   module never calls `mul_add`.
//!
//! DAZ is never set by the modes this crate supports (see
//! [`ftz_from_mxcsr`]), so denormal *inputs* are always used as-is.

use crate::{Error, Result};

/// x86 power-on MXCSR: all exceptions masked, round-to-nearest, no FTZ/DAZ.
pub const MXCSR_DEFAULT: u32 = 0x1F80;
/// MXCSR used by `CAkLEngine::Perform` while rendering audio (FTZ on).
pub const MXCSR_AUDIO_FTZ: u32 = 0x9F80;
/// MXCSR flush-to-zero bit.
pub const MXCSR_FTZ_BIT: u32 = 0x8000;

/// x86 single-precision "real indefinite" quiet NaN.
pub const QNAN_F32_BITS: u32 = 0xFFC0_0000;
/// x86 double-precision "real indefinite" quiet NaN.
pub const QNAN_F64_BITS: u64 = 0xFFF8_0000_0000_0000;

/// `0x1.ffffffp-127` = `FLT_MIN·(1−2⁻²⁵)`: an exact result whose magnitude is
/// below this rounds (with unbounded exponent) to less than `FLT_MIN`, so x86
/// flushes it under FTZ.
pub const F32_TINY_LIMIT: f64 = f64::from_bits(0x380F_FFFF_F000_0000);

/// Maps an MXCSR value to the FTZ flag the kernels are instantiated with.
///
/// Only `0x1F80` and `0x9F80` are supported; anything else (DAZ set, directed
/// rounding, unmasked exceptions) returns [`Error::UnsupportedMxcsr`] so the
/// caller can fall back to the lifted code ("decline").
pub fn ftz_from_mxcsr(mxcsr: u32) -> Result<bool> {
    match mxcsr {
        MXCSR_DEFAULT => Ok(false),
        MXCSR_AUDIO_FTZ => Ok(true),
        other => Err(Error::UnsupportedMxcsr(other)),
    }
}

/// Result of `ucomiss`/`ucomisd`, i.e. the ZF/PF/CF triple.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FpCmp {
    /// `a < b` (CF=1).
    Less,
    /// `a == b` (ZF=1).
    Equal,
    /// `a > b` (all clear).
    Greater,
    /// Either operand NaN (ZF=PF=CF=1).
    Unordered,
}

impl FpCmp {
    #[inline(always)]
    fn of<F: PartialOrd>(a: F, b: F) -> Self {
        if a < b {
            Self::Less
        } else if a > b {
            Self::Greater
        } else if a == b {
            Self::Equal
        } else {
            Self::Unordered
        }
    }

    /// Carry flag: set for `Less` and `Unordered` (`jb`/`jc` taken).
    #[inline(always)]
    pub fn cf(self) -> bool {
        matches!(self, Self::Less | Self::Unordered)
    }

    /// Zero flag: set for `Equal` and `Unordered`.
    #[inline(always)]
    pub fn zf(self) -> bool {
        matches!(self, Self::Equal | Self::Unordered)
    }

    /// Parity flag: set only for `Unordered`.
    #[inline(always)]
    pub fn pf(self) -> bool {
        matches!(self, Self::Unordered)
    }

    /// `ja` condition (CF=0 and ZF=0): strictly greater, ordered.
    #[inline(always)]
    pub fn above(self) -> bool {
        matches!(self, Self::Greater)
    }

    /// `jae` condition (CF=0): greater or equal, ordered.
    #[inline(always)]
    pub fn above_equal(self) -> bool {
        !self.cf()
    }

    /// `jb` condition (CF=1): less, or unordered.
    #[inline(always)]
    pub fn below(self) -> bool {
        self.cf()
    }

    /// `je`+`jnp` pair as emitted by compilers for `==`: ordered equal.
    #[inline(always)]
    pub fn ordered_equal(self) -> bool {
        matches!(self, Self::Equal)
    }
}

#[derive(Clone, Copy)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

/// Quiets a single-precision NaN (sets the quiet bit, keeps sign and payload).
#[inline(always)]
fn quiet_f32(f: f32) -> f32 {
    f32::from_bits(f.to_bits() | 0x0040_0000)
}

/// Quiets a double-precision NaN.
#[inline(always)]
fn quiet_f64(d: f64) -> f64 {
    f64::from_bits(d.to_bits() | 0x0008_0000_0000_0000)
}

#[inline(always)]
fn signed_zero_f32(negative: bool) -> f32 {
    if negative { -0.0 } else { 0.0 }
}

#[inline(always)]
fn signed_zero_f64(negative: bool) -> f64 {
    if negative { -0.0 } else { 0.0 }
}

/// `frexp`: `x = m·2^e` with `|m| ∈ [0.5, 1)` for finite non-zero `x`
/// (subnormals included). Zero, ∞ and NaN return `(x, 0)`.
fn frexp(x: f64) -> (f64, i32) {
    if x == 0.0 || !x.is_finite() {
        return (x, 0);
    }
    let bits = x.to_bits();
    let biased = ((bits >> 52) & 0x7FF) as i32;
    if biased == 0 {
        // Subnormal: scale by 2^54 (exact) and retry.
        let (m, e) = frexp(x * f64::from_bits(0x4350_0000_0000_0000));
        return (m, e - 54);
    }
    let m = f64::from_bits((bits & !(0x7FFu64 << 52)) | (1022u64 << 52));
    (m, biased - 1022)
}

/// x86 SSE float semantics under a fixed MXCSR: `FTZ = false` models
/// `0x1F80`, `FTZ = true` models `0x9F80`.
///
/// All methods are associated functions; the type is a zero-sized marker so
/// kernels can be monomorphised once per mode (`kernel::<FTZ>()`).
#[derive(Debug, Clone, Copy, Default)]
pub struct X86F32<const FTZ: bool>;

impl<const FTZ: bool> X86F32<FTZ> {
    /// Applies x86 FTZ to a host-rounded single result `rounded` whose exact
    /// value is `exact` (FTZ only).
    #[inline(always)]
    pub fn ftz_exact(exact: f64, rounded: f32) -> f32 {
        if FTZ && exact != 0.0 && exact.abs() < F32_TINY_LIMIT {
            signed_zero_f32(exact.is_sign_negative())
        } else {
            rounded
        }
    }

    #[inline(always)]
    fn binop(op: Op, a: f32, b: f32) -> f32 {
        if a.is_nan() || b.is_nan() {
            return quiet_f32(if a.is_nan() { a } else { b });
        }
        let r = match op {
            Op::Add => a + b,
            Op::Sub => a - b,
            Op::Mul => a * b,
            Op::Div => a / b,
        };
        if r.is_nan() {
            return f32::from_bits(QNAN_F32_BITS);
        }
        if FTZ {
            let ar = r.abs();
            if ar > 0.0 && ar <= f32::MIN_POSITIVE {
                // Products and sums of two floats are exact in f64; quotients
                // are ≥ 2⁻⁴⁹ (relative) away from any 25-bit number, so the
                // f64 rounding never crosses the tininess threshold.
                let (da, db) = (f64::from(a), f64::from(b));
                let exact = match op {
                    Op::Add => da + db,
                    Op::Sub => da - db,
                    Op::Mul => da * db,
                    Op::Div => da / db,
                };
                return Self::ftz_exact(exact, r);
            }
        }
        r
    }

    /// `addss a, b`.
    #[inline(always)]
    pub fn add(a: f32, b: f32) -> f32 {
        Self::binop(Op::Add, a, b)
    }

    /// `subss a, b` (`a − b`).
    #[inline(always)]
    pub fn sub(a: f32, b: f32) -> f32 {
        Self::binop(Op::Sub, a, b)
    }

    /// `mulss a, b`.
    #[inline(always)]
    pub fn mul(a: f32, b: f32) -> f32 {
        Self::binop(Op::Mul, a, b)
    }

    /// `divss a, b` (`a / b`).
    #[inline(always)]
    pub fn div(a: f32, b: f32) -> f32 {
        Self::binop(Op::Div, a, b)
    }

    /// `maxss a, b`: `a > b ? a : b`, returning `b` bit-for-bit on NaN or a
    /// `±0` tie (no quieting, no FTZ).
    #[inline(always)]
    pub fn max(a: f32, b: f32) -> f32 {
        if a > b { a } else { b }
    }

    /// `minss a, b`: `a < b ? a : b`, returning `b` on NaN or a `±0` tie.
    #[inline(always)]
    pub fn min(a: f32, b: f32) -> f32 {
        if a < b { a } else { b }
    }

    /// `xorps` with the sign mask `0x80000000` (`r1 = −x[1]` in Tremor).
    #[inline(always)]
    pub fn neg(a: f32) -> f32 {
        f32::from_bits(a.to_bits() ^ 0x8000_0000)
    }

    /// `ucomiss a, b`.
    #[inline(always)]
    pub fn ucomiss(a: f32, b: f32) -> FpCmp {
        FpCmp::of(a, b)
    }

    /// `ucomisd a, b`.
    #[inline(always)]
    pub fn ucomisd(a: f64, b: f64) -> FpCmp {
        FpCmp::of(a, b)
    }

    /// `cvtss2sd`: exact widening; NaNs are quieted with sign and payload kept.
    #[inline(always)]
    pub fn cvtss2sd(f: f32) -> f64 {
        if f.is_nan() {
            let u = f.to_bits();
            let bits = (u64::from(u & 0x8000_0000) << 32)
                | 0x7FF8_0000_0000_0000
                | (u64::from(u & 0x003F_FFFF) << 29);
            return f64::from_bits(bits);
        }
        f64::from(f)
    }

    /// `cvtsd2ss`: round-to-nearest narrowing, FTZ on tiny results, NaNs
    /// quieted with sign and the top payload bits kept.
    #[inline(always)]
    pub fn cvtsd2ss(d: f64) -> f32 {
        if d.is_nan() {
            let u = d.to_bits();
            let bits =
                ((u >> 32) as u32 & 0x8000_0000) | 0x7FC0_0000 | ((u >> 29) as u32 & 0x003F_FFFF);
            return f32::from_bits(bits);
        }
        Self::ftz_exact(d, d as f32)
    }

    /// `cvttss2si r32`: truncation; NaN / out of range → `i32::MIN`.
    #[inline(always)]
    pub fn cvttss2si32(f: f32) -> i32 {
        let t = f.trunc();
        // ±2^31 are exact in f32; NaN fails both comparisons.
        if (-2_147_483_648.0..2_147_483_648.0).contains(&t) {
            t as i32
        } else {
            i32::MIN
        }
    }

    /// `cvttss2si r64`: truncation; NaN / out of range → `i64::MIN`.
    #[inline(always)]
    pub fn cvttss2si64(f: f32) -> i64 {
        let t = f.trunc();
        if (-9_223_372_036_854_775_808.0..9_223_372_036_854_775_808.0).contains(&t) {
            t as i64
        } else {
            i64::MIN
        }
    }

    /// `cvtsi2ss r32` (round-to-nearest).
    #[inline(always)]
    pub fn cvtsi2ss32(v: i32) -> f32 {
        v as f32
    }

    /// `cvtsi2ss r64` (round-to-nearest).
    #[inline(always)]
    pub fn cvtsi2ss64(v: i64) -> f32 {
        v as f32
    }

    /// `mulsd a, b` with x86 NaN rules and double-precision FTZ.
    pub fn mulsd(a: f64, b: f64) -> f64 {
        if a.is_nan() || b.is_nan() {
            return quiet_f64(if a.is_nan() { a } else { b });
        }
        let r = a * b;
        if r.is_nan() {
            return f64::from_bits(QNAN_F64_BITS);
        }
        if FTZ {
            let ar = r.abs();
            if ar > 0.0 && ar <= f64::MIN_POSITIVE {
                // Tininess before rounding: normalise the mantissas so the
                // product rounds in the normal range (unbounded exponent).
                let (ma, ea) = frexp(a);
                let (mb, eb) = frexp(b);
                let q = ma * mb;
                let e = ea + eb + frexp(q).1;
                if e < -1021 {
                    return signed_zero_f64(r.is_sign_negative());
                }
            }
        }
        r
    }

    /// FTZ applied by the runtime's libm shims (`MathWrap`) to a `double`
    /// return value: subnormal results become a signed zero.
    #[inline(always)]
    pub fn libm_ret(d: f64) -> f64 {
        if FTZ && d != 0.0 && d.abs() < f64::MIN_POSITIVE {
            signed_zero_f64(d.is_sign_negative())
        } else {
            d
        }
    }

    /// `_exp` through the runtime shim (host `exp` + FTZ on the result).
    #[inline(always)]
    pub fn exp(d: f64) -> f64 {
        Self::libm_ret(d.exp())
    }

    /// `_log10` through the runtime shim (host `log10` + FTZ on the result).
    #[inline(always)]
    pub fn log10(d: f64) -> f64 {
        Self::libm_ret(d.log10())
    }

    /// `cvtss2sd → andpd 0x7FFF… → cvtsd2ss`: the limiter's `|x|`. Under FTZ a
    /// denormal magnitude comes back as `+0`.
    #[inline(always)]
    pub fn abs_via_f64(x: f32) -> f32 {
        let d = Self::cvtss2sd(x);
        Self::cvtsd2ss(f64::from_bits(d.to_bits() & 0x7FFF_FFFF_FFFF_FFFF))
    }

    /// `addps`.
    #[inline(always)]
    pub fn addps(a: F32x4, b: F32x4) -> F32x4 {
        F32x4::zip(a, b, Self::add)
    }

    /// `subps`.
    #[inline(always)]
    pub fn subps(a: F32x4, b: F32x4) -> F32x4 {
        F32x4::zip(a, b, Self::sub)
    }

    /// `mulps`.
    #[inline(always)]
    pub fn mulps(a: F32x4, b: F32x4) -> F32x4 {
        F32x4::zip(a, b, Self::mul)
    }
}

/// A 128-bit XMM register viewed as four `f32` lanes (lane 0 = lowest
/// address). Shuffles move bits only; arithmetic goes through [`X86F32`].
#[derive(Debug, Clone, Copy, Default)]
pub struct F32x4(pub [f32; 4]);

impl PartialEq for F32x4 {
    /// Bitwise equality (distinguishes `±0` and NaN payloads).
    fn eq(&self, other: &Self) -> bool {
        self.to_bits() == other.to_bits()
    }
}

impl F32x4 {
    /// Builds a register from raw lane bits (image constants).
    pub const fn from_bits(b: [u32; 4]) -> Self {
        Self([
            f32::from_bits(b[0]),
            f32::from_bits(b[1]),
            f32::from_bits(b[2]),
            f32::from_bits(b[3]),
        ])
    }

    /// Raw lane bits.
    pub fn to_bits(self) -> [u32; 4] {
        self.0.map(f32::to_bits)
    }

    /// `movups xmm, [s + i]`.
    #[inline(always)]
    pub fn load(s: &[f32], i: usize) -> Self {
        Self([s[i], s[i + 1], s[i + 2], s[i + 3]])
    }

    /// `movups [s + i], xmm`.
    #[inline(always)]
    pub fn store(self, s: &mut [f32], i: usize) {
        s[i..i + 4].copy_from_slice(&self.0);
    }

    #[inline(always)]
    fn zip(a: Self, b: Self, f: impl Fn(f32, f32) -> f32) -> Self {
        Self([f(a.0[0], b.0[0]), f(a.0[1], b.0[1]), f(a.0[2], b.0[2]), f(a.0[3], b.0[3])])
    }

    /// `shufps a, b, imm`: lanes 0–1 from `a`, lanes 2–3 from `b`.
    #[inline(always)]
    pub fn shufps(a: Self, b: Self, imm: u8) -> Self {
        let s = |k: u8| usize::from((imm >> (2 * k)) & 3);
        Self([a.0[s(0)], a.0[s(1)], b.0[s(2)], b.0[s(3)]])
    }

    /// `pshufd a, imm`.
    #[inline(always)]
    pub fn pshufd(a: Self, imm: u8) -> Self {
        let s = |k: u8| usize::from((imm >> (2 * k)) & 3);
        Self([a.0[s(0)], a.0[s(1)], a.0[s(2)], a.0[s(3)]])
    }

    /// `movhlps a, b`: `[b2, b3, a2, a3]`.
    #[inline(always)]
    pub fn movhlps(a: Self, b: Self) -> Self {
        Self([b.0[2], b.0[3], a.0[2], a.0[3]])
    }

    /// `movlhps a, b`: `[a0, a1, b0, b1]`.
    #[inline(always)]
    pub fn movlhps(a: Self, b: Self) -> Self {
        Self([a.0[0], a.0[1], b.0[0], b.0[1]])
    }

    /// Broadcast (`pshufd x, 0` of a register whose lane 0 is `v`).
    #[inline(always)]
    pub fn splat(v: f32) -> Self {
        Self([v; 4])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type Nz = X86F32<false>;
    type Fz = X86F32<true>;

    fn fb(u: u32) -> f32 {
        f32::from_bits(u)
    }

    #[test]
    fn tiny_limit_constant_is_flt_min_times_one_minus_2_pow_minus_25() {
        let expected = (1.0 - 2f64.powi(-25)) * 2f64.powi(-126);
        assert_eq!(F32_TINY_LIMIT, expected);
    }

    #[test]
    fn mxcsr_modes() {
        assert_eq!(ftz_from_mxcsr(0x1F80), Ok(false));
        assert_eq!(ftz_from_mxcsr(0x9F80), Ok(true));
        assert_eq!(ftz_from_mxcsr(0x9FC0), Err(Error::UnsupportedMxcsr(0x9FC0)));
        assert_eq!(ftz_from_mxcsr(0x3F80), Err(Error::UnsupportedMxcsr(0x3F80)));
    }

    #[test]
    fn ftz_flushes_denormal_products_only_in_ftz_mode() {
        let a = fb(0x0080_0000); // FLT_MIN
        let half = 0.5f32;
        let r_nz = Nz::mul(a, half);
        let r_fz = Fz::mul(a, half);
        assert_eq!(r_nz.to_bits(), 0x0040_0000);
        assert_eq!(r_fz.to_bits(), 0);
        assert_eq!(Fz::mul(-a, half).to_bits(), 0x8000_0000);
    }

    #[test]
    fn ftz_uses_pre_rounding_tininess() {
        // (2^25 − 1)·2^-151 rounds up to FLT_MIN but is tiny before rounding
        // → x86 FTZ flushes it, while the naïve post-rounding test would not.
        let a = fb(0x3F7F_FFFF); // 1 − 2^-24
        let b = fb(0x0080_0000); // FLT_MIN
        let host = a * b;
        assert_eq!(host.to_bits(), 0x0080_0000);
        assert_eq!(Fz::mul(a, b).to_bits(), 0);
        assert_eq!(Nz::mul(a, b).to_bits(), 0x0080_0000);
        // Exactly FLT_MIN·(1 − 2^-25) is the tie: rounds to even (FLT_MIN),
        // so it is *not* tiny.
        let c = fb(0x3F7F_FFFF);
        let d = fb(0x0080_0001);
        let exact = f64::from(c) * f64::from(d);
        assert!(exact >= F32_TINY_LIMIT);
        assert_ne!(Fz::mul(c, d).to_bits(), 0);
    }

    #[test]
    fn ftz_keeps_denormal_inputs_daz_off() {
        let den = fb(0x0000_0001);
        // Adding a normal to a denormal input: the input is not zeroed.
        assert_eq!(Fz::add(1.0, den), 1.0 + den);
        assert_eq!(Fz::add(den, 0.0).to_bits(), 0); // result tiny → flushed
        assert_eq!(Nz::add(den, 0.0).to_bits(), 1);
    }

    #[test]
    fn silence_decay_flushes_under_ftz_but_not_default() {
        // env = (env − 0)·c + 0 decays geometrically during silence.
        let c = 0.5f32;
        // Start at an exact power of two (2^-100) so every halving is exact
        // until the denormal range.
        let mut env_nz = fb(27 << 23);
        let mut env_fz = env_nz;
        let mut steps_to_zero_nz = None;
        let mut steps_to_zero_fz = None;
        for i in 0..400 {
            env_nz = Nz::add(Nz::mul(Nz::sub(env_nz, 0.0), c), 0.0);
            env_fz = Fz::add(Fz::mul(Fz::sub(env_fz, 0.0), c), 0.0);
            if env_nz == 0.0 && steps_to_zero_nz.is_none() {
                steps_to_zero_nz = Some(i);
            }
            if env_fz == 0.0 && steps_to_zero_fz.is_none() {
                steps_to_zero_fz = Some(i);
            }
            if env_fz != 0.0 {
                assert!(env_fz.abs() >= f32::MIN_POSITIVE, "FTZ produced a denormal");
            }
        }
        let (nz, fz) = (steps_to_zero_nz.unwrap(), steps_to_zero_fz.unwrap());
        // FTZ: 2^-126 survives, 2^-127 flushes (27th halving). Default: walks
        // the denormal range down to 2^-149; 2^-150 ties to even → 0.
        assert_eq!(fz, 26);
        assert_eq!(nz, 49);
        assert_eq!(nz - fz, 23);
    }

    #[test]
    fn nan_propagation_is_first_operand_and_indefinite() {
        let qa = fb(0x7FC0_1234);
        let sb = fb(0xFF80_0001); // signalling NaN
        assert_eq!(Nz::add(qa, sb).to_bits(), 0x7FC0_1234);
        assert_eq!(Nz::add(1.0, sb).to_bits(), 0xFFC0_0001);
        assert_eq!(Nz::sub(f32::INFINITY, f32::INFINITY).to_bits(), QNAN_F32_BITS);
        assert_eq!(Nz::mul(0.0, f32::INFINITY).to_bits(), QNAN_F32_BITS);
        assert_eq!(Nz::div(0.0, 0.0).to_bits(), QNAN_F32_BITS);
    }

    #[test]
    fn maxss_semantics() {
        let nan = f32::NAN;
        assert_eq!(Nz::max(nan, 1.0), 1.0);
        assert!(Nz::max(1.0, nan).is_nan());
        assert_eq!(Nz::max(0.0, -0.0).to_bits(), 0x8000_0000);
        assert_eq!(Nz::max(-0.0, 0.0).to_bits(), 0);
        assert_eq!(Nz::max(2.0, 1.0), 2.0);
        assert_eq!(Nz::min(nan, 1.0), 1.0);
    }

    #[test]
    fn cvtt_integer_indefinite() {
        assert_eq!(Nz::cvttss2si32(2_147_483_648.0), i32::MIN);
        assert_eq!(Nz::cvttss2si32(f32::NAN), i32::MIN);
        assert_eq!(Nz::cvttss2si32(-2_147_483_648.0), i32::MIN);
        assert_eq!(Nz::cvttss2si32(-2_147_483_904.0), i32::MIN);
        assert_eq!(Nz::cvttss2si32(-1.9), -1);
        assert_eq!(Nz::cvttss2si32(32767.99), 32767);
        assert_eq!(Nz::cvttss2si64(f32::INFINITY), i64::MIN);
        assert_eq!(Nz::cvttss2si64(97.9), 97);
    }

    #[test]
    fn cvt_between_widths() {
        let den = fb(0x0000_0003);
        assert_eq!(Fz::cvtsd2ss(Fz::cvtss2sd(den)).to_bits(), 0);
        assert_eq!(Nz::cvtsd2ss(Nz::cvtss2sd(den)).to_bits(), 3);
        assert_eq!(Fz::abs_via_f64(fb(0x8000_0005)).to_bits(), 0);
        assert_eq!(Nz::abs_via_f64(fb(0x8000_0005)).to_bits(), 5);
        assert_eq!(Fz::abs_via_f64(-1.5), 1.5);
        // sNaN → quiet, sign cleared by the mask.
        assert_eq!(Nz::abs_via_f64(fb(0xFF80_0001)).to_bits(), 0x7FC0_0001);
        assert_eq!(Nz::cvtss2sd(fb(0x7F80_0001)).to_bits(), 0x7FF8_0000_2000_0000);
        // Double just below the f32 tiny limit flushes; at FLT_MIN it does not.
        assert_eq!(Fz::cvtsd2ss(F32_TINY_LIMIT * 0.999_999).to_bits(), 0);
        assert_eq!(Fz::cvtsd2ss(f64::from(f32::MIN_POSITIVE)), f32::MIN_POSITIVE);
    }

    #[test]
    fn mulsd_ftz() {
        let a = f64::MIN_POSITIVE;
        assert_eq!(X86F32::<true>::mulsd(a, 0.5), 0.0);
        assert_eq!(X86F32::<false>::mulsd(a, 0.5), a * 0.5);
        assert_eq!(X86F32::<true>::mulsd(-3.0, 20.0), -60.0);
        assert_eq!(X86F32::<true>::libm_ret(1e-310), 0.0);
        assert_eq!(X86F32::<false>::libm_ret(1e-310), 1e-310);
    }

    #[test]
    fn frexp_matches_definition() {
        for &x in &[1.0, 0.75, 3.0, -10.5, 1e-310, f64::MIN_POSITIVE, 5e-324] {
            let (m, e) = frexp(x);
            assert!((0.5..1.0).contains(&m.abs()), "{x}: {m}");
            // Scale in two steps so 2^e itself never underflows.
            assert_eq!(m * 2f64.powi(e + 600) * 2f64.powi(-600), x);
        }
    }

    #[test]
    fn shuffles() {
        let a = F32x4([0.0, 1.0, 2.0, 3.0]);
        let b = F32x4([10.0, 11.0, 12.0, 13.0]);
        assert_eq!(F32x4::shufps(a, b, 0xd8).0, [0.0, 2.0, 11.0, 13.0]);
        assert_eq!(F32x4::shufps(a, b, 0x8d).0, [1.0, 3.0, 10.0, 12.0]);
        assert_eq!(F32x4::pshufd(a, 0x72).0, [2.0, 0.0, 3.0, 1.0]);
        assert_eq!(F32x4::pshufd(a, 0x1b).0, [3.0, 2.0, 1.0, 0.0]);
        assert_eq!(F32x4::movhlps(a, b).0, [12.0, 13.0, 2.0, 3.0]);
        assert_eq!(F32x4::movlhps(a, b).0, [0.0, 1.0, 10.0, 11.0]);
        let mut s = [0.0f32; 6];
        F32x4::load(&[5.0, 6.0, 7.0, 8.0, 9.0], 1).store(&mut s, 2);
        assert_eq!(s, [0.0, 0.0, 6.0, 7.0, 8.0, 9.0]);
        let m = X86F32::<true>::mulps(a, b);
        assert_eq!(m.0, [0.0, 11.0, 24.0, 39.0]);
    }
}
