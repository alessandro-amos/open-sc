//! Bit-exact x86_64 SSE/SSE2 scalar floating-point semantics.
//!
//! Clean-room Rust port of the contract in `runtime/include/sc_fp.h` (decision D2): every function
//! here returns exactly the bits a real x86_64 core (and Rosetta 2) produces for the corresponding
//! instruction under the given [`Mxcsr`], independent of the host CPU. Only round-to-nearest-even
//! is modelled — [`Mxcsr::new`] rejects any other rounding control, just like `sc_ldmxcsr`.
//!
//! Semantics (Intel SDM vol. 1 §4.8.3.5, §4.9.1.5, §10.2.3.3–4, §11.5.2.2):
//!
//! - **DAZ** (bit 6): denormal *inputs* become ±0 (sign kept) before every arithmetic, compare,
//!   min/max and conversion instruction.
//! - **NaN inputs**: if `a` is NaN return `quiet(a)`, else if `b` is NaN return `quiet(b)`;
//!   `a` is the destination / first operand. SNaN is quieted by setting the quiet bit.
//! - **Invalid without a NaN input** (∞−∞, 0·∞, 0/0, ∞/∞, √negative) → the x86 *indefinite*
//!   QNaN [`F32_INDEFINITE`] / [`F64_INDEFINITE`].
//! - **FTZ** (bit 15): a *tiny* result becomes zero with the sign of the true result. x86 detects
//!   tininess **after rounding to the destination precision with unbounded exponent**, so the
//!   test must use the exact result, not the IEEE (denormal-grid) rounded one:
//!   - `f32`: tiny ⇔ |exact| < `0x1.ffffffp-127` = `FLT_MIN·(1 − 2⁻²⁵)`; e.g.
//!     `(1 − 2⁻²⁴)·FLT_MIN` flushes to ±0 even though it IEEE-rounds up to `FLT_MIN`.
//!   - `f64`: add/sub use an error-free [`two_sum`] (tiny sums are always exact); mul/div
//!     rescale both operands to `[0.5, 1)` mantissas so the host's rounding equals rounding with
//!     unbounded exponent, then compare the resulting exponent with `DBL_MIN`'s.
//!   - `sqrt` never produces a tiny result and is never flushed.
//! - **minss/maxss**: `a < b ? a : b` / `a > b ? a : b` after DAZ: any NaN, or `±0` vs `±0`,
//!   returns `b` untouched (an SNaN in `b` is **not** quieted). No FTZ.
//! - **cvt(t)ss2si/cvt(t)sd2si**: NaN or out of range → `i32::MIN` / `i64::MIN`
//!   ("integer indefinite").
//! - **rcpss/rsqrtss**: the exact Rosetta 2 lookup tables (measured exhaustively over all 2³²
//!   inputs); see [`rcpss`] / [`rsqrtss`].
//!
//! No fused multiply-add is used anywhere: every multiply and add is a separately rounded IEEE
//! operation, exactly like SSE code compiled without FMA.

use crate::rcp_lut_data::{RCP_LUT, RSQRT_LUT};
use std::fmt;

/// x86 single-precision "real indefinite" QNaN (`0xFFC00000`).
pub const F32_INDEFINITE_BITS: u32 = 0xFFC0_0000;
/// x86 double-precision "real indefinite" QNaN (`0xFFF8000000000000`).
pub const F64_INDEFINITE_BITS: u64 = 0xFFF8_0000_0000_0000;
/// x86 single-precision indefinite QNaN as a value.
pub const F32_INDEFINITE: f32 = f32::from_bits(F32_INDEFINITE_BITS);
/// x86 double-precision indefinite QNaN as a value.
pub const F64_INDEFINITE: f64 = f64::from_bits(F64_INDEFINITE_BITS);

/// f32 tininess limit for round-to-nearest-even with unbounded exponent: `FLT_MIN·(1 − 2⁻²⁵)`.
///
/// An exact result `x` is tiny iff `0 < |x| < F32_TINY_LIMIT` (exactly at the limit the tie
/// goes to even, i.e. `FLT_MIN`, which is not tiny).
pub const F32_TINY_LIMIT: f64 = f64::from_bits(0x380F_FFFF_F000_0000); // 0x1.ffffffp-127

const F32_SIGN: u32 = 0x8000_0000;
const F32_EXP: u32 = 0x7F80_0000;
const F32_FRAC: u32 = 0x007F_FFFF;
const F32_QUIET: u32 = 0x0040_0000;
const F64_SIGN: u64 = 0x8000_0000_0000_0000;
const F64_EXP: u64 = 0x7FF0_0000_0000_0000;
const F64_FRAC: u64 = 0x000F_FFFF_FFFF_FFFF;
const F64_QUIET: u64 = 0x0008_0000_0000_0000;

/// Exact `2^e` as an `f64` for `e ∈ [-1074, 1023]` (bit construction, no libm).
///
/// # Panics
/// If `e` is outside the representable range (compile-time error in const contexts).
#[must_use]
pub const fn pow2(e: i32) -> f64 {
    assert!(e >= -1074 && e <= 1023, "pow2 exponent out of range");
    if e >= -1022 {
        f64::from_bits(((e + 1023) as u64) << 52)
    } else {
        f64::from_bits(1u64 << (e + 1074))
    }
}

// ---------------------------------------------------------------------------------------------
// MXCSR
// ---------------------------------------------------------------------------------------------

/// Validated SSE control/status register value.
///
/// Only the control bits matter here (DAZ, FTZ, rounding control); exception flags are accepted
/// but never accumulated. Rounding control must be round-to-nearest (`RC = 0`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Mxcsr(u32);

/// Why an MXCSR value was rejected by [`Mxcsr::new`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MxcsrError {
    /// Bits 16..31 are reserved (`ldmxcsr` raises `#GP` on real hardware).
    ReservedBits(u32),
    /// Rounding control other than round-to-nearest-even is not modelled (D2).
    UnsupportedRounding(u32),
}

impl fmt::Display for MxcsrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ReservedBits(v) => write!(f, "MXCSR 0x{v:08x}: reserved bits 16..31 set (#GP)"),
            Self::UnsupportedRounding(v) => {
                write!(f, "MXCSR 0x{v:08x}: rounding control != nearest is unsupported")
            }
        }
    }
}

impl std::error::Error for MxcsrError {}

impl Mxcsr {
    /// DAZ (denormals-are-zero) bit.
    pub const DAZ_BIT: u32 = 0x0040;
    /// FTZ (flush-to-zero) bit.
    pub const FTZ_BIT: u32 = 0x8000;
    /// Rounding-control field mask.
    pub const RC_MASK: u32 = 0x6000;
    /// Reserved bits.
    pub const RESERVED_MASK: u32 = 0xFFFF_0000;

    /// Power-on default: all exceptions masked, nearest, no FTZ/DAZ (`0x1F80`).
    pub const DEFAULT: Self = Self(0x1F80);
    /// DAZ only (`0x1FC0`).
    pub const DAZ: Self = Self(0x1FC0);
    /// FTZ only (`0x9F80`).
    pub const FTZ: Self = Self(0x9F80);
    /// FTZ + DAZ (`0x9FC0`), the usual game-engine setting.
    pub const FTZ_DAZ: Self = Self(0x9FC0);
    /// The four modes measured for the rcp/rsqrt tables, indexed by [`Mxcsr::mode_index`].
    pub const MEASURED_MODES: [Self; 4] = [Self::DEFAULT, Self::DAZ, Self::FTZ, Self::FTZ_DAZ];

    /// Validates a raw MXCSR value (the `ldmxcsr` contract).
    ///
    /// # Errors
    /// [`MxcsrError::ReservedBits`] if bits 16..31 are set, [`MxcsrError::UnsupportedRounding`]
    /// if the rounding control is not round-to-nearest.
    pub const fn new(bits: u32) -> Result<Self, MxcsrError> {
        if bits & Self::RESERVED_MASK != 0 {
            return Err(MxcsrError::ReservedBits(bits));
        }
        if bits & Self::RC_MASK != 0 {
            return Err(MxcsrError::UnsupportedRounding(bits));
        }
        Ok(Self(bits))
    }

    /// Raw register bits.
    #[must_use]
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// Whether denormal inputs are treated as zero.
    #[must_use]
    pub const fn daz(self) -> bool {
        self.0 & Self::DAZ_BIT != 0
    }

    /// Whether tiny results are flushed to zero.
    #[must_use]
    pub const fn ftz(self) -> bool {
        self.0 & Self::FTZ_BIT != 0
    }

    /// `(DAZ ? 1 : 0) | (FTZ ? 2 : 0)`: index into [`Mxcsr::MEASURED_MODES`].
    #[must_use]
    pub const fn mode_index(self) -> usize {
        (self.daz() as usize) | ((self.ftz() as usize) << 1)
    }
}

impl Default for Mxcsr {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl TryFrom<u32> for Mxcsr {
    type Error = MxcsrError;
    fn try_from(bits: u32) -> Result<Self, MxcsrError> {
        Self::new(bits)
    }
}

// ---------------------------------------------------------------------------------------------
// Classification / NaN helpers
// ---------------------------------------------------------------------------------------------

/// `true` if `x` is any NaN (bit test, independent of host NaN handling).
#[must_use]
pub const fn is_nan_f32(x: f32) -> bool {
    x.to_bits() & !F32_SIGN > F32_EXP
}

/// `true` if `x` is any NaN.
#[must_use]
pub const fn is_nan_f64(x: f64) -> bool {
    x.to_bits() & !F64_SIGN > F64_EXP
}

/// `true` if `x` is a non-zero denormal.
#[must_use]
pub const fn is_denormal_f32(x: f32) -> bool {
    let u = x.to_bits();
    u & F32_EXP == 0 && u & F32_FRAC != 0
}

/// `true` if `x` is a non-zero denormal.
#[must_use]
pub const fn is_denormal_f64(x: f64) -> bool {
    let u = x.to_bits();
    u & F64_EXP == 0 && u & F64_FRAC != 0
}

/// Sets the quiet bit (SNaN → QNaN, payload and sign preserved).
#[must_use]
pub const fn quiet_f32(x: f32) -> f32 {
    f32::from_bits(x.to_bits() | F32_QUIET)
}

/// Sets the quiet bit (SNaN → QNaN, payload and sign preserved).
#[must_use]
pub const fn quiet_f64(x: f64) -> f64 {
    f64::from_bits(x.to_bits() | F64_QUIET)
}

/// x86 first-operand NaN propagation (call only when `a` or `b` is NaN).
const fn nan_prop_f32(a: f32, b: f32) -> f32 {
    quiet_f32(if is_nan_f32(a) { a } else { b })
}

const fn nan_prop_f64(a: f64, b: f64) -> f64 {
    quiet_f64(if is_nan_f64(a) { a } else { b })
}

/// Applies DAZ: a denormal input becomes ±0 when `m.daz()`.
#[must_use]
pub const fn daz_f32(x: f32, m: Mxcsr) -> f32 {
    if m.daz() && is_denormal_f32(x) {
        f32::from_bits(x.to_bits() & F32_SIGN)
    } else {
        x
    }
}

/// Applies DAZ: a denormal input becomes ±0 when `m.daz()`.
#[must_use]
pub const fn daz_f64(x: f64, m: Mxcsr) -> f64 {
    if m.daz() && is_denormal_f64(x) {
        f64::from_bits(x.to_bits() & F64_SIGN)
    } else {
        x
    }
}

const fn signed_zero_f32(negative: bool) -> f32 {
    if negative { -0.0 } else { 0.0 }
}

const fn signed_zero_f64(negative: bool) -> f64 {
    if negative { -0.0 } else { 0.0 }
}

/// FTZ for an f32 result given the operation's (near-)exact value in f64.
///
/// `exact` must be the exact result, or within 2⁻⁴⁹ relative of it (true for f32 quotients
/// computed in f64), so that it lies on the same side of [`F32_TINY_LIMIT`] as the exact value.
#[must_use]
pub fn ftz_f32_exact(exact: f64, rounded: f32, m: Mxcsr) -> f32 {
    if m.ftz() && exact != 0.0 && exact.abs() < F32_TINY_LIMIT {
        signed_zero_f32(exact.is_sign_negative())
    } else {
        rounded
    }
}

// ---------------------------------------------------------------------------------------------
// Error-free transforms (no FMA)
// ---------------------------------------------------------------------------------------------

/// Knuth's TwoSum: `(hi, lo)` with `hi = fl(a + b)` and `a + b = hi + lo` exactly
/// (for finite inputs without overflow).
#[must_use]
pub fn two_sum(a: f64, b: f64) -> (f64, f64) {
    let hi = a + b;
    let z = hi - a;
    let lo = (a - (hi - z)) + (b - z);
    (hi, lo)
}

/// Veltkamp split of `a` into two 26-bit halves (`a = hi + lo` exactly).
fn split(a: f64) -> (f64, f64) {
    const FACTOR: f64 = 134_217_729.0; // 2^27 + 1
    let c = FACTOR * a;
    let hi = c - (c - a);
    (hi, a - hi)
}

/// Dekker's TwoProd **without FMA**: `(hi, lo)` with `hi = fl(a·b)` and `a·b = hi + lo` exactly,
/// provided no overflow/underflow occurs (e.g. for mantissas in `[0.5, 1)`).
#[must_use]
pub fn two_prod(a: f64, b: f64) -> (f64, f64) {
    let hi = a * b;
    let (ah, al) = split(a);
    let (bh, bl) = split(b);
    let lo = ((ah * bh - hi) + ah * bl + al * bh) + al * bl;
    (hi, lo)
}

/// `frexp`: `x = m·2^e` with `|m| ∈ [0.5, 1)` for finite non-zero `x` (exact, also for
/// denormals). Zero, infinities and NaN are returned unchanged with `e = 0`.
#[must_use]
pub fn frexp(x: f64) -> (f64, i32) {
    let u = x.to_bits();
    let be = ((u >> 52) & 0x7FF) as i32;
    if be == 0x7FF || x == 0.0 {
        return (x, 0);
    }
    if be == 0 {
        // Denormal: scale by 2^64 (exact) and retry.
        let (m, e) = frexp(x * f64::from_bits(0x43F0_0000_0000_0000));
        return (m, e - 64);
    }
    let m = f64::from_bits((u & !F64_EXP) | (1022u64 << 52));
    (m, be - 1022)
}

// ---------------------------------------------------------------------------------------------
// Scalar arithmetic
// ---------------------------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Op {
    Add,
    Sub,
    Mul,
    Div,
}

fn f32_binop(op: Op, a: f32, b: f32, m: Mxcsr) -> f32 {
    let a = daz_f32(a, m);
    let b = daz_f32(b, m);
    if is_nan_f32(a) || is_nan_f32(b) {
        return nan_prop_f32(a, b);
    }
    let r = match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        Op::Div => a / b,
    };
    if is_nan_f32(r) {
        return F32_INDEFINITE;
    }
    if m.ftz() {
        let ar = r.abs();
        if ar > 0.0 && ar <= f32::MIN_POSITIVE {
            // Products/sums of floats are exact in f64; quotients are within 2^-49 relative.
            let (da, db) = (f64::from(a), f64::from(b));
            let exact = match op {
                Op::Add => da + db,
                Op::Sub => da - db,
                Op::Mul => da * db,
                Op::Div => da / db,
            };
            return ftz_f32_exact(exact, r, m);
        }
    }
    r
}

/// FTZ decision for an f64 result of `a op b` (inputs already DAZ'd and non-NaN).
fn ftz_f64_from_op(op: Op, a: f64, b: f64, rounded: f64, m: Mxcsr) -> f64 {
    if !m.ftz() {
        return rounded;
    }
    let ar = rounded.abs();
    // A tiny exact result rounds to at most DBL_MIN; tiny results rounding to ±0 already carry
    // the right sign; normals > DBL_MIN, infinities and NaN are never tiny.
    if !(ar > 0.0 && ar <= f64::MIN_POSITIVE) {
        return rounded;
    }
    let zero = signed_zero_f64(rounded.is_sign_negative());
    match op {
        Op::Add | Op::Sub => {
            let bb = if op == Op::Add { b } else { -b };
            let (hi, lo) = two_sum(a, bb);
            // |hi| < DBL_MIN ⇒ the sum is exact (Hauser) ⇒ tiny. |hi| == DBL_MIN with a zero
            // residual is exactly DBL_MIN (not tiny); with a residual it rounded up from the
            // normal binade or down onto it — either way not tiny.
            if hi.abs() < f64::MIN_POSITIVE && lo == 0.0 { zero } else { rounded }
        }
        Op::Mul | Op::Div => {
            let (ma, ea) = frexp(a);
            let (mb, eb) = frexp(b);
            // q = round53(ma op mb) lies in the normal range, so the host rounding *is* rounding
            // with unbounded exponent.
            let q = if op == Op::Mul { ma * mb } else { ma / mb };
            let e = if op == Op::Mul { ea + eb } else { ea - eb } + frexp(q).1;
            // |value| = mq·2^e with mq ∈ [0.5, 1); DBL_MIN = 0.5·2^-1021 ⇒ tiny ⇔ e < -1021.
            if e < -1021 { zero } else { rounded }
        }
    }
}

fn f64_binop(op: Op, a: f64, b: f64, m: Mxcsr) -> f64 {
    let a = daz_f64(a, m);
    let b = daz_f64(b, m);
    if is_nan_f64(a) || is_nan_f64(b) {
        return nan_prop_f64(a, b);
    }
    let r = match op {
        Op::Add => a + b,
        Op::Sub => a - b,
        Op::Mul => a * b,
        Op::Div => a / b,
    };
    if is_nan_f64(r) {
        return F64_INDEFINITE;
    }
    ftz_f64_from_op(op, a, b, r, m)
}

/// `addss a, b`.
#[must_use]
pub fn addss(a: f32, b: f32, m: Mxcsr) -> f32 {
    f32_binop(Op::Add, a, b, m)
}
/// `subss a, b` (`a − b`).
#[must_use]
pub fn subss(a: f32, b: f32, m: Mxcsr) -> f32 {
    f32_binop(Op::Sub, a, b, m)
}
/// `mulss a, b`.
#[must_use]
pub fn mulss(a: f32, b: f32, m: Mxcsr) -> f32 {
    f32_binop(Op::Mul, a, b, m)
}
/// `divss a, b` (`a / b`).
#[must_use]
pub fn divss(a: f32, b: f32, m: Mxcsr) -> f32 {
    f32_binop(Op::Div, a, b, m)
}
/// `addsd a, b`.
#[must_use]
pub fn addsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    f64_binop(Op::Add, a, b, m)
}
/// `subsd a, b` (`a − b`).
#[must_use]
pub fn subsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    f64_binop(Op::Sub, a, b, m)
}
/// `mulsd a, b`.
#[must_use]
pub fn mulsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    f64_binop(Op::Mul, a, b, m)
}
/// `divsd a, b` (`a / b`).
#[must_use]
pub fn divsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    f64_binop(Op::Div, a, b, m)
}

/// `sqrtss`: correctly rounded; `√(−0) = −0`; negative → indefinite; never flushed.
#[must_use]
pub fn sqrtss(b: f32, m: Mxcsr) -> f32 {
    let b = daz_f32(b, m);
    if is_nan_f32(b) {
        quiet_f32(b)
    } else if b < 0.0 {
        F32_INDEFINITE
    } else {
        b.sqrt()
    }
}

/// `sqrtsd`: correctly rounded; `√(−0) = −0`; negative → indefinite; never flushed.
#[must_use]
pub fn sqrtsd(b: f64, m: Mxcsr) -> f64 {
    let b = daz_f64(b, m);
    if is_nan_f64(b) {
        quiet_f64(b)
    } else if b < 0.0 {
        F64_INDEFINITE
    } else {
        b.sqrt()
    }
}

/// `minss a, b`: `a < b ? a : b` after DAZ (NaN or ±0 ties return `b` unmodified).
#[must_use]
pub fn minss(a: f32, b: f32, m: Mxcsr) -> f32 {
    let (a, b) = (daz_f32(a, m), daz_f32(b, m));
    if a < b { a } else { b }
}

/// `maxss a, b`: `a > b ? a : b` after DAZ (NaN or ±0 ties return `b` unmodified).
#[must_use]
pub fn maxss(a: f32, b: f32, m: Mxcsr) -> f32 {
    let (a, b) = (daz_f32(a, m), daz_f32(b, m));
    if a > b { a } else { b }
}

/// `minsd a, b`: `a < b ? a : b` after DAZ.
#[must_use]
pub fn minsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    let (a, b) = (daz_f64(a, m), daz_f64(b, m));
    if a < b { a } else { b }
}

/// `maxsd a, b`: `a > b ? a : b` after DAZ.
#[must_use]
pub fn maxsd(a: f64, b: f64, m: Mxcsr) -> f64 {
    let (a, b) = (daz_f64(a, m), daz_f64(b, m));
    if a > b { a } else { b }
}

// ---------------------------------------------------------------------------------------------
// Packed (per-lane) helpers
// ---------------------------------------------------------------------------------------------

fn map4(a: [f32; 4], b: [f32; 4], f: impl Fn(f32, f32) -> f32) -> [f32; 4] {
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), f(a[3], b[3])]
}

/// `addps`: lane-wise [`addss`].
#[must_use]
pub fn addps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| addss(x, y, m))
}
/// `subps`: lane-wise [`subss`].
#[must_use]
pub fn subps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| subss(x, y, m))
}
/// `mulps`: lane-wise [`mulss`].
#[must_use]
pub fn mulps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| mulss(x, y, m))
}
/// `divps`: lane-wise [`divss`].
#[must_use]
pub fn divps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| divss(x, y, m))
}
/// `minps`: lane-wise [`minss`].
#[must_use]
pub fn minps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| minss(x, y, m))
}
/// `maxps`: lane-wise [`maxss`].
#[must_use]
pub fn maxps(a: [f32; 4], b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    map4(a, b, |x, y| maxss(x, y, m))
}
/// `sqrtps`: lane-wise [`sqrtss`].
#[must_use]
pub fn sqrtps(b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    b.map(|x| sqrtss(x, m))
}
/// `rcpps`: lane-wise [`rcpss`] (identical to the scalar form under Rosetta 2).
#[must_use]
pub fn rcpps(b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    b.map(|x| rcpss(x, m))
}
/// `rsqrtps`: lane-wise [`rsqrtss`].
#[must_use]
pub fn rsqrtps(b: [f32; 4], m: Mxcsr) -> [f32; 4] {
    b.map(|x| rsqrtss(x, m))
}

// ---------------------------------------------------------------------------------------------
// FP <-> FP conversions
// ---------------------------------------------------------------------------------------------

/// `cvtss2sd`: exact widening; NaN keeps sign and the top 22 payload bits, quieted.
#[must_use]
pub fn cvtss2sd(f: f32, m: Mxcsr) -> f64 {
    let f = daz_f32(f, m);
    if is_nan_f32(f) {
        let u = u64::from(f.to_bits());
        return f64::from_bits(((u & 0x8000_0000) << 32) | 0x7FF8_0000_0000_0000 | ((u & 0x003F_FFFF) << 29));
    }
    f64::from(f)
}

/// `cvtsd2ss`: nearest-even narrowing with exact-tininess FTZ; NaN payload truncated, quieted.
#[must_use]
pub fn cvtsd2ss(d: f64, m: Mxcsr) -> f32 {
    let d = daz_f64(d, m);
    if is_nan_f64(d) {
        let u = d.to_bits();
        let sign = ((u >> 32) & 0x8000_0000) as u32;
        let payload = ((u >> 29) & 0x003F_FFFF) as u32;
        return f32::from_bits(sign | 0x7FC0_0000 | payload);
    }
    #[allow(clippy::cast_possible_truncation)] // intentional nearest-even narrowing
    let r = d as f32;
    ftz_f32_exact(d, r, m)
}

// ---------------------------------------------------------------------------------------------
// Integer <-> FP conversions
// ---------------------------------------------------------------------------------------------

/// `cvtsi2ss r32`: round-to-nearest-even.
#[must_use]
pub fn cvtsi2ss_i32(v: i32) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let r = v as f32;
    r
}
/// `cvtsi2ss r64`: round-to-nearest-even.
#[must_use]
pub fn cvtsi2ss_i64(v: i64) -> f32 {
    #[allow(clippy::cast_precision_loss)]
    let r = v as f32;
    r
}
/// `cvtsi2sd r32`: exact.
#[must_use]
pub fn cvtsi2sd_i32(v: i32) -> f64 {
    f64::from(v)
}
/// `cvtsi2sd r64`: round-to-nearest-even.
#[must_use]
pub fn cvtsi2sd_i64(v: i64) -> f64 {
    #[allow(clippy::cast_precision_loss)]
    let r = v as f64;
    r
}

/// Range-checked conversion of an already-integral `t`; NaN fails both comparisons.
fn to_i32_checked(t: f64) -> i32 {
    if (-pow2(31)..pow2(31)).contains(&t) {
        #[allow(clippy::cast_possible_truncation)]
        let r = t as i32;
        r
    } else {
        i32::MIN
    }
}

fn to_i64_checked(t: f64) -> i64 {
    if (-pow2(63)..pow2(63)).contains(&t) {
        #[allow(clippy::cast_possible_truncation)]
        let r = t as i64;
        r
    } else {
        i64::MIN
    }
}

/// `cvttss2si r32`: truncate toward zero; NaN/out of range → `i32::MIN`.
#[must_use]
pub fn cvttss2si_i32(f: f32, m: Mxcsr) -> i32 {
    to_i32_checked(f64::from(daz_f32(f, m).trunc()))
}
/// `cvttss2si r64`: truncate toward zero; NaN/out of range → `i64::MIN`.
#[must_use]
pub fn cvttss2si_i64(f: f32, m: Mxcsr) -> i64 {
    to_i64_checked(f64::from(daz_f32(f, m).trunc()))
}
/// `cvttsd2si r32`: truncate toward zero; NaN/out of range → `i32::MIN`.
#[must_use]
pub fn cvttsd2si_i32(d: f64, m: Mxcsr) -> i32 {
    to_i32_checked(daz_f64(d, m).trunc())
}
/// `cvttsd2si r64`: truncate toward zero; NaN/out of range → `i64::MIN`.
#[must_use]
pub fn cvttsd2si_i64(d: f64, m: Mxcsr) -> i64 {
    to_i64_checked(daz_f64(d, m).trunc())
}
/// `cvtss2si r32`: round-to-nearest-even; NaN/out of range → `i32::MIN`.
#[must_use]
pub fn cvtss2si_i32(f: f32, m: Mxcsr) -> i32 {
    to_i32_checked(f64::from(daz_f32(f, m).round_ties_even()))
}
/// `cvtss2si r64`: round-to-nearest-even; NaN/out of range → `i64::MIN`.
#[must_use]
pub fn cvtss2si_i64(f: f32, m: Mxcsr) -> i64 {
    to_i64_checked(f64::from(daz_f32(f, m).round_ties_even()))
}
/// `cvtsd2si r32`: round-to-nearest-even; NaN/out of range → `i32::MIN`.
#[must_use]
pub fn cvtsd2si_i32(d: f64, m: Mxcsr) -> i32 {
    to_i32_checked(daz_f64(d, m).round_ties_even())
}
/// `cvtsd2si r64`: round-to-nearest-even; NaN/out of range → `i64::MIN`.
#[must_use]
pub fn cvtsd2si_i64(d: f64, m: Mxcsr) -> i64 {
    to_i64_checked(daz_f64(d, m).round_ties_even())
}

// ---------------------------------------------------------------------------------------------
// Comparisons
// ---------------------------------------------------------------------------------------------

/// Outcome of `ucomiss`/`comiss` (and the `sd` forms).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FpCmp {
    /// `a < b`: CF = 1.
    Less,
    /// `a == b` (including `+0 == −0`): ZF = 1.
    Equal,
    /// `a > b`: all three flags clear.
    Greater,
    /// Either operand NaN: ZF = PF = CF = 1.
    Unordered,
}

impl FpCmp {
    /// RFLAGS ZF/PF/CF bits (6/2/0) as written by the instruction (OF/SF/AF are cleared).
    #[must_use]
    pub const fn rflags(self) -> u64 {
        match self {
            Self::Less => 1,
            Self::Equal => 1 << 6,
            Self::Greater => 0,
            Self::Unordered => (1 << 6) | (1 << 2) | 1,
        }
    }

    fn of<T: PartialOrd>(a: T, b: T) -> Self {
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
}

/// `ucomiss a, b` (also `comiss`: they differ only in exception signalling).
#[must_use]
pub fn ucomiss(a: f32, b: f32, m: Mxcsr) -> FpCmp {
    FpCmp::of(daz_f32(a, m), daz_f32(b, m))
}

/// `ucomisd a, b` (also `comisd`).
#[must_use]
pub fn ucomisd(a: f64, b: f64, m: Mxcsr) -> FpCmp {
    FpCmp::of(daz_f64(a, m), daz_f64(b, m))
}

// ---------------------------------------------------------------------------------------------
// rcp / rsqrt (Rosetta 2 measured tables)
// ---------------------------------------------------------------------------------------------

/// Number of high fraction bits indexing the rcp/rsqrt tables.
const LUT_BITS: u32 = 12;
/// `rsqrt` of a negative non-zero value or of −∞: x86 indefinite.
const RSQRT_NEG_OUT: u32 = F32_INDEFINITE_BITS;

/// Integer-only evaluation of the Rosetta 2 rcp/rsqrt model (`sc_rcp_rsqrt.h`, measured
/// parameters: NaN → quiet source, denormal input → treated as ±0 in every mode, tiny rcp
/// output → ±0, no exception runs). The result is the same for all four measured MXCSR modes.
fn rcp_model_eval(rsqrt: bool, u: u32) -> u32 {
    let s = u & F32_SIGN;
    let e = (u >> 23) & 0xFF;
    let f = u & F32_FRAC;
    if e == 0xFF {
        if f != 0 {
            return u | F32_QUIET;
        }
        if !rsqrt {
            return s; // rcp(±∞) = ±0
        }
        return if s != 0 { RSQRT_NEG_OUT } else { 0 };
    }
    if e == 0 {
        // ±0 and (measured) every denormal, regardless of DAZ → ±∞.
        return s | F32_EXP;
    }
    if rsqrt && s != 0 {
        return RSQRT_NEG_OUT;
    }
    let exp = e as i32;
    let idx = (f >> (23 - LUT_BITS)) as usize;
    if rsqrt {
        let par = ((exp - 127) & 1) as u32;
        let ent = RSQRT_LUT[((par << LUT_BITS) as usize) | idx];
        let k = (exp - 127 - par as i32) / 2; // exact: even numerator
        let eo = ((ent >> 23) & 0xFF) as i32 - k;
        // For any positive normal input eo stays well inside (0, 255).
        return ((eo as u32) << 23) | (ent & F32_FRAC);
    }
    let ent = RCP_LUT[idx];
    let eo = ((ent >> 23) & 0xFF) as i32 - (exp - 127);
    if eo >= 255 {
        return s | F32_EXP;
    }
    if eo <= 0 {
        return s; // tiny results are always flushed
    }
    s | ((eo as u32) << 23) | (ent & F32_FRAC)
}

/// `rcpss`: approximate reciprocal, bit-exact with Rosetta 2 (all MXCSR modes measured equal).
///
/// `±0` and denormals → `±∞`; `±∞` → `±0`; NaN → quieted source; tiny results → `±0`.
#[must_use]
pub fn rcpss(b: f32, m: Mxcsr) -> f32 {
    let _ = m.mode_index(); // measured identical in all four modes
    f32::from_bits(rcp_model_eval(false, b.to_bits()))
}

/// `rsqrtss`: approximate reciprocal square root, bit-exact with Rosetta 2.
///
/// `±0` and denormals → `±∞`; `+∞` → `+0`; negative (incl. `−∞`) → indefinite; NaN → quieted.
#[must_use]
pub fn rsqrtss(b: f32, m: Mxcsr) -> f32 {
    let _ = m.mode_index();
    f32::from_bits(rcp_model_eval(true, b.to_bits()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rcp_lut_data::{RCP_MEASURE_HASH, RSQRT_MEASURE_HASH};

    const D: Mxcsr = Mxcsr::DEFAULT;
    const F: Mxcsr = Mxcsr::FTZ;
    const FD: Mxcsr = Mxcsr::FTZ_DAZ;
    const DZ: Mxcsr = Mxcsr::DAZ;

    fn b32(x: f32) -> u32 {
        x.to_bits()
    }
    fn b64(x: f64) -> u64 {
        x.to_bits()
    }
    const SNAN32: f32 = f32::from_bits(0x7F80_0001);
    const QNAN32_PAYLOAD: f32 = f32::from_bits(0x7FC1_2345);
    const SNAN64: f64 = f64::from_bits(0x7FF0_0000_0000_0001);
    const DEN32: f32 = f32::from_bits(1); // 2^-149
    const DEN64: f64 = f64::from_bits(1); // 2^-1074

    // ---- MXCSR ----

    #[test]
    fn mxcsr_validation() {
        assert_eq!(Mxcsr::new(0x1F80), Ok(Mxcsr::DEFAULT));
        assert_eq!(Mxcsr::try_from(0x9FC0), Ok(Mxcsr::FTZ_DAZ));
        assert_eq!(Mxcsr::new(0x1_1F80), Err(MxcsrError::ReservedBits(0x1_1F80)));
        assert_eq!(Mxcsr::new(0x3F80), Err(MxcsrError::UnsupportedRounding(0x3F80)));
        assert_eq!(Mxcsr::new(0x7F80), Err(MxcsrError::UnsupportedRounding(0x7F80)));
        assert!(Mxcsr::new(0x1F80 | 0x3F).is_ok(), "exception flags are accepted");
        assert!(!D.daz() && !D.ftz());
        assert!(FD.daz() && FD.ftz());
        for (i, m) in Mxcsr::MEASURED_MODES.iter().enumerate() {
            assert_eq!(m.mode_index(), i);
        }
        assert_eq!(Mxcsr::default(), D);
        assert!(MxcsrError::ReservedBits(1).to_string().contains("reserved"));
    }

    // ---- basic arithmetic ----

    #[test]
    fn ordinary_arithmetic_matches_ieee() {
        let vals = [1.5f32, -2.25, 3.0e-3, 7.0e20, -1.0e-20, 0.1, 1.0 / 3.0];
        for &a in &vals {
            for &b in &vals {
                for m in Mxcsr::MEASURED_MODES {
                    // Under FTZ a clearly-tiny IEEE (denormal) result becomes a signed zero.
                    let w = |r: f32| if m.ftz() && is_denormal_f32(r) { r.to_bits() & F32_SIGN } else { r.to_bits() };
                    assert_eq!(b32(addss(a, b, m)), w(a + b));
                    assert_eq!(b32(subss(a, b, m)), w(a - b));
                    assert_eq!(b32(mulss(a, b, m)), w(a * b));
                    assert_eq!(b32(divss(a, b, m)), w(a / b));
                    let (da, db) = (f64::from(a), f64::from(b));
                    assert_eq!(b64(addsd(da, db, m)), b64(da + db));
                    assert_eq!(b64(mulsd(da, db, m)), b64(da * db));
                    assert_eq!(b64(divsd(da, db, m)), b64(da / db));
                    assert_eq!(b64(subsd(da, db, m)), b64(da - db));
                }
            }
        }
    }

    #[test]
    fn signed_zero_results() {
        assert_eq!(b32(addss(-0.0, -0.0, D)), 0x8000_0000);
        assert_eq!(b32(addss(-0.0, 0.0, D)), 0);
        assert_eq!(b32(subss(1.0, 1.0, D)), 0);
        assert_eq!(b32(mulss(-1.0, 0.0, D)), 0x8000_0000);
        assert_eq!(b32(divss(1.0, -0.0, D)), b32(f32::NEG_INFINITY));
        assert_eq!(b64(addsd(-0.0, -0.0, D)), F64_SIGN);
    }

    // ---- NaN ----

    #[test]
    fn invalid_ops_produce_indefinite() {
        for m in Mxcsr::MEASURED_MODES {
            assert_eq!(b32(subss(f32::INFINITY, f32::INFINITY, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(addss(f32::INFINITY, f32::NEG_INFINITY, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(mulss(0.0, f32::INFINITY, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(divss(0.0, 0.0, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(divss(f32::INFINITY, f32::NEG_INFINITY, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(sqrtss(-1.0, m)), F32_INDEFINITE_BITS);
            assert_eq!(b64(subsd(f64::INFINITY, f64::INFINITY, m)), F64_INDEFINITE_BITS);
            assert_eq!(b64(mulsd(0.0, f64::NEG_INFINITY, m)), F64_INDEFINITE_BITS);
            assert_eq!(b64(divsd(0.0, -0.0, m)), F64_INDEFINITE_BITS);
            assert_eq!(b64(sqrtsd(-1e-300, m)), F64_INDEFINITE_BITS);
        }
        // DAZ turns 0/denormal into 0/0.
        assert_eq!(b32(divss(0.0, DEN32, DZ)), F32_INDEFINITE_BITS);
        assert_eq!(b32(divss(0.0, DEN32, D)), 0);
        // Under DAZ a negative denormal is -0 → √(-0) = -0, not indefinite.
        assert_eq!(b32(sqrtss(-DEN32, DZ)), 0x8000_0000);
        assert_eq!(b32(sqrtss(-DEN32, D)), F32_INDEFINITE_BITS);
        assert_eq!(b32(sqrtss(-0.0, D)), 0x8000_0000);
    }

    #[test]
    fn first_operand_nan_propagation() {
        let qa = f32::from_bits(0x7FC0_0AAA);
        let qb = f32::from_bits(0xFFC0_0BBB);
        assert_eq!(b32(addss(qa, qb, D)), 0x7FC0_0AAA);
        assert_eq!(b32(addss(qb, qa, D)), 0xFFC0_0BBB);
        assert_eq!(b32(mulss(1.0, qb, D)), 0xFFC0_0BBB);
        // SNaN is quieted, payload preserved, even if the other operand is a QNaN.
        assert_eq!(b32(subss(SNAN32, qb, D)), 0x7FC0_0001);
        assert_eq!(b32(divss(2.0, SNAN32, FD)), 0x7FC0_0001);
        assert_eq!(b32(addss(QNAN32_PAYLOAD, 1.0, D)), 0x7FC1_2345);
        assert_eq!(b32(sqrtss(SNAN32, D)), 0x7FC0_0001);
        // NaN beats invalid: ∞ − NaN returns the NaN, not indefinite.
        assert_eq!(b32(subss(f32::INFINITY, qa, D)), 0x7FC0_0AAA);
        let qa64 = f64::from_bits(0x7FF8_0000_0000_0123);
        assert_eq!(b64(addsd(SNAN64, qa64, D)), 0x7FF8_0000_0000_0001);
        assert_eq!(b64(mulsd(3.0, qa64, D)), 0x7FF8_0000_0000_0123);
        assert_eq!(b64(sqrtsd(SNAN64, D)), 0x7FF8_0000_0000_0001);
    }

    // ---- denormals / DAZ ----

    #[test]
    fn denormals_without_daz_are_ieee() {
        assert_eq!(b32(addss(DEN32, DEN32, D)), 2);
        assert_eq!(b32(mulss(f32::MIN_POSITIVE, 0.5, D)), 0x0040_0000);
        assert_eq!(b32(mulss(DEN32, 0.5, D)), 0, "2^-150 ties to even → 0");
        assert_eq!(b32(mulss(f32::from_bits(3), 0.5, D)), 2, "1.5·2^-149 ties to even → 2");
        assert_eq!(b64(addsd(DEN64, DEN64, D)), 2);
    }

    #[test]
    fn daz_zeroes_inputs_with_sign() {
        assert_eq!(b32(daz_f32(-DEN32, DZ)), 0x8000_0000);
        assert_eq!(b32(daz_f32(DEN32, D)), 1);
        assert_eq!(b32(addss(DEN32, DEN32, DZ)), 0);
        assert_eq!(b32(addss(-DEN32, -DEN32, DZ)), 0x8000_0000);
        assert_eq!(b32(mulss(f32::from_bits(0x007F_FFFF), 2.0, DZ)), 0);
        assert_eq!(b32(mulss(f32::from_bits(0x007F_FFFF), 2.0, D)), 0x00FF_FFFE);
        assert_eq!(b64(addsd(DEN64, 1.0, DZ)), b64(1.0));
        assert_eq!(b64(daz_f64(-DEN64, DZ)), F64_SIGN);
        // DAZ does not touch normals or NaNs.
        assert_eq!(b32(daz_f32(f32::MIN_POSITIVE, FD)), 0x0080_0000);
        assert_eq!(b32(daz_f32(SNAN32, FD)), b32(SNAN32));
    }

    // ---- FTZ ----

    #[test]
    fn ftz_flushes_tiny_results_with_true_sign() {
        assert_eq!(b32(mulss(f32::MIN_POSITIVE, 0.5, F)), 0);
        assert_eq!(b32(mulss(f32::MIN_POSITIVE, -0.5, F)), 0x8000_0000);
        assert_eq!(b32(divss(-f32::MIN_POSITIVE, 3.0, F)), 0x8000_0000);
        // FTZ does not touch denormal *inputs* (that is DAZ): denormal + 1 is exact-ish.
        assert_eq!(b32(addss(DEN32, 1.0, F)), b32(1.0));
        // A tiny sum of normals.
        let a = f32::from_bits(0x0080_0001);
        assert_eq!(b32(subss(a, f32::MIN_POSITIVE, D)), 1);
        assert_eq!(b32(subss(a, f32::MIN_POSITIVE, F)), 0);
        assert_eq!(b32(subss(f32::MIN_POSITIVE, a, F)), 0x8000_0000);
        // Exactly FLT_MIN is not tiny.
        assert_eq!(b32(mulss(f32::from_bits(0x0100_0000), 0.5, F)), 0x0080_0000);
        // Underflow to zero keeps IEEE sign.
        assert_eq!(b32(mulss(-1e-30, 1e-30, F)), 0x8000_0000);
    }

    /// The defining boundary: `(1 − 2⁻²⁴)·FLT_MIN` IEEE-rounds up to `FLT_MIN` (normal) but is
    /// tiny when rounded with unbounded exponent → x86 FTZ gives ±0.
    #[test]
    fn ftz_exact_tininess_boundary_f32_mul() {
        let a = f32::from_bits(0x4B7F_FFFF); // 2^24 − 1
        let s = f32::from_bits(0x0B80_0000); // 2^-104
        let k = f32::from_bits(0x2880_0000); // 2^-46
        assert_eq!((f64::from(a), f64::from(s), f64::from(k)), (pow2(24) - 1.0, pow2(-104), pow2(-46)));
        let m = mulss(a, s, D); // (2^24 − 1)·2^-104, exact and normal
        let exact = f64::from(m) * f64::from(k);
        assert_eq!(exact, (1.0 - pow2(-24)) * f64::from(f32::MIN_POSITIVE));
        assert_eq!(b32(mulss(m, k, D)), 0x0080_0000, "IEEE rounds up to FLT_MIN");
        assert_eq!(b32(mulss(m, k, F)), 0, "x86 FTZ: tiny before rounding → +0");
        assert_eq!(b32(mulss(-m, k, F)), 0x8000_0000);
        assert_eq!(b32(mulss(m, -k, FD)), 0x8000_0000);
        assert_eq!(b32(mulss(m, k, DZ)), 0x0080_0000, "DAZ alone does not flush outputs");
    }

    #[test]
    fn ftz_exact_tininess_boundary_f32_div() {
        let m = f32::from_bits(0x0BFF_FFFF); // (2 − 2^-23)·2^-104 = (2^24 − 1)·2^-127
        assert_eq!(f64::from(m), (pow2(24) - 1.0) * pow2(-127));
        let p = f32::from_bits(0x4B00_0000); // 2^23
        assert_eq!(f64::from(p), pow2(23));
        assert_eq!(b32(divss(m, p, D)), 0x0080_0000);
        assert_eq!(b32(divss(m, p, F)), 0);
        assert_eq!(b32(divss(-m, p, FD)), 0x8000_0000);
        // One ulp above: (2^24 − 1 + 1)… i.e. m' = 2^-103 → exactly FLT_MIN, never flushed.
        let m2 = f32::from_bits(0x0C00_0000);
        assert_eq!(b32(divss(m2, p, F)), 0x0080_0000);
    }

    /// Rosetta-measured: `(2^25 − 1)·2^-151 = FLT_MIN·(1 − 2⁻²⁵)` is the exact tie; it rounds to
    /// even (`FLT_MIN`), which is not tiny → `0x00800000` even under FTZ.
    #[test]
    fn ftz_tie_point_is_not_tiny() {
        // 2^25 − 1 = 18631 · 1801; both factors fit easily in a float significand.
        let a = 18631.0f32 * f32::from_bits(0x1A00_0000); // 18631·2^-75
        let b = 1801.0f32 * f32::from_bits(0x1980_0000); // 1801·2^-76
        assert_eq!(f64::from(a), 18631.0 * pow2(-75));
        assert_eq!(f64::from(b), 1801.0 * pow2(-76));
        let exact = f64::from(a) * f64::from(b);
        assert_eq!(exact, F32_TINY_LIMIT);
        assert_eq!(b32(mulss(a, b, D)), 0x0080_0000);
        assert_eq!(b32(mulss(a, b, F)), 0x0080_0000);
        assert_eq!(b32(mulss(-a, b, FD)), 0x8080_0000);
        // Direct checks of the limit predicate.
        assert_eq!(b32(ftz_f32_exact(F32_TINY_LIMIT, f32::MIN_POSITIVE, F)), 0x0080_0000);
        let below = f64::from_bits(F32_TINY_LIMIT.to_bits() - 1);
        assert_eq!(b32(ftz_f32_exact(below, f32::MIN_POSITIVE, F)), 0);
        assert_eq!(b32(ftz_f32_exact(-below, -f32::MIN_POSITIVE, F)), 0x8000_0000);
        assert_eq!(b32(ftz_f32_exact(below, f32::MIN_POSITIVE, D)), 0x0080_0000);
    }

    #[test]
    fn ftz_f64_boundaries() {
        let dmin = f64::MIN_POSITIVE;
        // Products.
        assert_eq!(b64(mulsd(dmin, 0.5, D)), 0x0008_0000_0000_0000);
        assert_eq!(b64(mulsd(dmin, 0.5, F)), 0);
        assert_eq!(b64(mulsd(-dmin, 0.5, F)), F64_SIGN);
        // (1 − 2^-53)·DBL_MIN: IEEE rounds up to DBL_MIN, x86 FTZ flushes.
        let a = 1.0 - pow2(-53); // exactly representable
        assert_eq!(b64(mulsd(dmin, a, D)), b64(dmin));
        assert_eq!(b64(mulsd(dmin, a, F)), 0);
        assert_eq!(b64(mulsd(a, -dmin, F)), F64_SIGN);
        // DBL_MIN/(1 + 2^-52) = DBL_MIN − 2^-1074 + ε: one denormal ulp below, tiny → flushed.
        assert_eq!(b64(divsd(dmin, 1.0 + pow2(-52), D)), 0x000F_FFFF_FFFF_FFFF);
        assert_eq!(b64(divsd(dmin, 1.0 + pow2(-52), F)), 0);
        // The f64 tie (1 − 2^-54)·DBL_MIN = (2^27 − 1)(2^27 + 1)·2^-1076 rounds to even
        // (DBL_MIN) with unbounded exponent → not tiny, kept under FTZ.
        let ta = 134_217_727.0 * pow2(-538);
        let tb = 134_217_729.0 * pow2(-538);
        assert_eq!(b64(mulsd(ta, tb, D)), b64(dmin));
        assert_eq!(b64(mulsd(ta, tb, F)), b64(dmin));
        assert_eq!(b64(mulsd(-ta, tb, F)), b64(-dmin));
        // One step below the tie: (2^27 − 1)(2^27 + 1) − 2 … use (2^27 − 3)(2^27 + 3) = 2^54 − 9.
        let ua = 134_217_725.0 * pow2(-538);
        let ub = 134_217_731.0 * pow2(-538);
        assert_eq!(b64(mulsd(ua, ub, D)), 0x000F_FFFF_FFFF_FFFE, "DBL_MIN − 2.25 ulp(denormal)");
        assert_eq!(b64(mulsd(ua, ub, F)), 0);
        assert_eq!(b64(mulsd(dmin, 1.0, F)), b64(dmin));
        // Product of a denormal input (no DAZ) by a large number is normal → kept.
        assert_eq!(b64(mulsd(DEN64, pow2(100), F)), b64(pow2(-974)));
        assert_eq!(b64(mulsd(DEN64, pow2(100), FD)), 0);
        // Sums.
        let n = f64::from_bits(0x0010_0000_0000_0001);
        assert_eq!(b64(subsd(n, dmin, D)), 1);
        assert_eq!(b64(subsd(n, dmin, F)), 0);
        assert_eq!(b64(subsd(dmin, n, F)), F64_SIGN);
        assert_eq!(b64(addsd(n, -dmin, F)), 0);
        assert_eq!(b64(addsd(dmin, DEN64, F)), b64(n), "result normal → kept");
        assert_eq!(b64(addsd(1.0, 2.0, F)), b64(3.0));
    }

    #[test]
    fn error_free_transforms() {
        let (hi, lo) = two_sum(1.0, pow2(-60));
        assert_eq!((hi, lo), (1.0, pow2(-60)));
        let (hi, lo) = two_sum(0.1, 0.2);
        assert_eq!(hi, 0.1 + 0.2);
        assert_ne!(lo, 0.0);
        let a = 1.0 + pow2(-30);
        let (hi, lo) = two_prod(a, a);
        // (1 + 2^-30)^2 = 1 + 2^-29 + 2^-60: hi = 1 + 2^-29, lo = 2^-60.
        assert_eq!(hi, 1.0 + pow2(-29));
        assert_eq!(lo, pow2(-60));
        let (hi, lo) = two_prod(0.75, 0.5);
        assert_eq!((hi, lo), (0.375, 0.0));
    }

    #[test]
    fn frexp_matches_definition() {
        assert_eq!(frexp(1.0), (0.5, 1));
        assert_eq!(frexp(-3.0), (-0.75, 2));
        assert_eq!(frexp(f64::MIN_POSITIVE), (0.5, -1021));
        assert_eq!(frexp(DEN64), (0.5, -1073));
        assert_eq!(frexp(f64::from_bits(3)), (0.75, -1072));
        assert_eq!(frexp(0.0), (0.0, 0));
        assert!(frexp(f64::INFINITY).0.is_infinite());
    }

    // ---- min / max ----

    #[test]
    fn minss_maxss_zero_and_nan_return_second_operand() {
        assert_eq!(b32(minss(0.0, -0.0, D)), 0x8000_0000);
        assert_eq!(b32(minss(-0.0, 0.0, D)), 0);
        assert_eq!(b32(maxss(0.0, -0.0, D)), 0x8000_0000);
        assert_eq!(b32(maxss(-0.0, 0.0, D)), 0);
        let q = f32::from_bits(0x7FC0_1234);
        assert_eq!(b32(minss(q, 1.0, D)), b32(1.0));
        assert_eq!(b32(minss(1.0, q, D)), 0x7FC0_1234);
        assert_eq!(b32(maxss(q, 1.0, D)), b32(1.0));
        assert_eq!(b32(maxss(1.0, SNAN32, D)), 0x7F80_0001, "SNaN in b is not quieted");
        assert_eq!(b32(minss(1.0, 2.0, D)), b32(1.0));
        assert_eq!(b32(maxss(1.0, 2.0, D)), b32(2.0));
        assert_eq!(b32(minss(f32::NEG_INFINITY, -1.0, D)), b32(f32::NEG_INFINITY));
        // DAZ: denormal compares equal to zero → b returned (DAZ'd).
        assert_eq!(b32(minss(DEN32, 0.0, DZ)), 0);
        assert_eq!(b32(minss(0.0, DEN32, DZ)), 0);
        assert_eq!(b32(minss(0.0, DEN32, D)), 0);
        assert_eq!(b32(maxss(0.0, DEN32, D)), 1);
        // f64
        assert_eq!(b64(minsd(0.0, -0.0, D)), F64_SIGN);
        assert_eq!(b64(maxsd(-0.0, 0.0, D)), 0);
        assert_eq!(b64(maxsd(1.0, SNAN64, D)), b64(SNAN64));
        assert_eq!(b64(minsd(SNAN64, 2.0, D)), b64(2.0));
    }

    #[test]
    fn packed_ops_are_lanewise() {
        let a = [1.0, -0.0, f32::INFINITY, DEN32];
        let b = [2.0, 0.0, f32::INFINITY, DEN32];
        let r = subps(a, b, FD);
        assert_eq!(r.map(b32), [b32(-1.0), 0x8000_0000, F32_INDEFINITE_BITS, 0]);
        assert_eq!(addps(a, b, D)[3].to_bits(), 2);
        assert_eq!(mulps(a, b, D)[0], 2.0);
        assert_eq!(divps(a, b, D)[0], 0.5);
        assert_eq!(minps(a, b, D).map(b32)[1], 0);
        assert_eq!(maxps(a, b, D).map(b32)[1], 0);
        assert_eq!(sqrtps([4.0, 9.0, -0.0, -1.0], D).map(b32), [b32(2.0), b32(3.0), 0x8000_0000, F32_INDEFINITE_BITS]);
        assert_eq!(rcpps([1.0; 4], D), [rcpss(1.0, D); 4]);
        assert_eq!(rsqrtps([4.0; 4], D), [rsqrtss(4.0, D); 4]);
    }

    // ---- conversions ----

    #[test]
    fn cvtt_overflow_and_nan_are_integer_indefinite() {
        for m in Mxcsr::MEASURED_MODES {
            assert_eq!(cvttss2si_i32(f32::NAN, m), i32::MIN);
            assert_eq!(cvttss2si_i32(2_147_483_648.0, m), i32::MIN);
            assert_eq!(cvttss2si_i32(-2_147_483_648.0, m), i32::MIN);
            assert_eq!(cvttss2si_i32(-2_147_483_904.0, m), i32::MIN);
            assert_eq!(cvttss2si_i32(2_147_483_520.0, m), 2_147_483_520);
            assert_eq!(cvttss2si_i32(f32::INFINITY, m), i32::MIN);
            assert_eq!(cvttss2si_i32(f32::NEG_INFINITY, m), i32::MIN);
            assert_eq!(cvttss2si_i64(f32::NAN, m), i64::MIN);
            assert_eq!(cvttss2si_i64(9.223_372e18, m), i64::MIN);
            assert_eq!(cvttsd2si_i32(2_147_483_647.9, m), i32::MAX);
            assert_eq!(cvttsd2si_i32(2_147_483_648.0, m), i32::MIN);
            assert_eq!(cvttsd2si_i32(-2_147_483_648.9, m), i32::MIN);
            assert_eq!(cvttsd2si_i32(-2_147_483_649.0, m), i32::MIN);
            assert_eq!(cvttsd2si_i64(f64::NAN, m), i64::MIN);
            assert_eq!(cvttsd2si_i64(pow2(63), m), i64::MIN);
            assert_eq!(cvttsd2si_i64(-pow2(63), m), i64::MIN);
            assert_eq!(cvttsd2si_i64(pow2(63) - 1024.0, m), i64::MAX - 1023);
        }
    }

    #[test]
    fn cvtt_truncates_and_cvt_rounds_even() {
        assert_eq!(cvttss2si_i32(-1.9, D), -1);
        assert_eq!(cvttss2si_i32(1.9, D), 1);
        assert_eq!(cvttsd2si_i64(-0.999, D), 0);
        assert_eq!(cvtss2si_i32(2.5, D), 2);
        assert_eq!(cvtss2si_i32(3.5, D), 4);
        assert_eq!(cvtss2si_i32(-2.5, D), -2);
        assert_eq!(cvtsd2si_i32(0.5, D), 0);
        assert_eq!(cvtsd2si_i32(1.5, D), 2);
        assert_eq!(cvtsd2si_i32(2_147_483_647.4, D), i32::MAX);
        assert_eq!(cvtsd2si_i32(2_147_483_647.5, D), i32::MIN, "rounds to 2^31 → overflow");
        assert_eq!(cvtsd2si_i64(f64::NAN, D), i64::MIN);
        assert_eq!(cvtss2si_i64(-3.5, D), -4);
    }

    #[test]
    fn int_to_fp_conversions() {
        assert_eq!(cvtsi2ss_i32(16_777_217), 16_777_216.0);
        assert_eq!(cvtsi2ss_i32(16_777_219), 16_777_220.0);
        assert_eq!(f64::from(cvtsi2ss_i64(i64::MAX)), pow2(63));
        assert_eq!(cvtsi2sd_i32(i32::MIN), -pow2(31));
        assert_eq!(cvtsi2sd_i64((1 << 53) + 1), pow2(53));
    }

    #[test]
    fn fp_fp_conversions() {
        assert_eq!(cvtss2sd(1.5, D), 1.5);
        assert_eq!(b64(cvtss2sd(DEN32, D)), b64(pow2(-149)));
        assert_eq!(b64(cvtss2sd(-DEN32, DZ)), F64_SIGN);
        assert_eq!(b64(cvtss2sd(SNAN32, D)), 0x7FF8_0000_2000_0000);
        assert_eq!(b64(cvtss2sd(f32::from_bits(0xFFC0_0001), D)), 0xFFF8_0000_2000_0000);
        assert_eq!(b32(cvtsd2ss(SNAN64, D)), 0x7FC0_0000);
        assert_eq!(b32(cvtsd2ss(f64::from_bits(0xFFF0_0000_2000_0000), D)), 0xFFC0_0001);
        assert_eq!(b32(cvtsd2ss(1e300, D)), b32(f32::INFINITY));
        let tiny = (1.0 - pow2(-24)) * pow2(-126);
        assert_eq!(b32(cvtsd2ss(tiny, D)), 0x0080_0000);
        assert_eq!(b32(cvtsd2ss(tiny, F)), 0);
        assert_eq!(b32(cvtsd2ss(-tiny, F)), 0x8000_0000);
        assert_eq!(b32(cvtsd2ss(F32_TINY_LIMIT, F)), 0x0080_0000);
        assert_eq!(b32(cvtsd2ss(1e-40, F)), 0);
        assert_eq!(b32(cvtsd2ss(1e-40, D)), b32(1e-40_f32));
        assert_eq!(b32(cvtsd2ss(DEN64, FD)), 0);
    }

    #[test]
    fn comparisons() {
        assert_eq!(ucomiss(1.0, 2.0, D), FpCmp::Less);
        assert_eq!(ucomiss(2.0, 1.0, D), FpCmp::Greater);
        assert_eq!(ucomiss(0.0, -0.0, D), FpCmp::Equal);
        assert_eq!(ucomiss(f32::NAN, 0.0, D), FpCmp::Unordered);
        assert_eq!(ucomiss(DEN32, 0.0, D), FpCmp::Greater);
        assert_eq!(ucomiss(DEN32, 0.0, DZ), FpCmp::Equal);
        assert_eq!(ucomisd(1.0, f64::NAN, D), FpCmp::Unordered);
        assert_eq!(FpCmp::Unordered.rflags(), 0x45);
        assert_eq!(FpCmp::Less.rflags(), 0x01);
        assert_eq!(FpCmp::Equal.rflags(), 0x40);
        assert_eq!(FpCmp::Greater.rflags(), 0);
    }

    // ---- rcp / rsqrt ----

    #[test]
    fn rcp_lut_spot_checks() {
        for m in Mxcsr::MEASURED_MODES {
            assert_eq!(b32(rcpss(1.0, m)), 0x3F7F_F800);
            assert_eq!(b32(rcpss(-1.0, m)), 0xBF7F_F800);
            assert_eq!(b32(rcpss(2.0, m)), 0x3EFF_F800);
            assert_eq!(b32(rcpss(0.5, m)), 0x3FFF_F800);
            assert_eq!(b32(rcpss(0.0, m)), 0x7F80_0000);
            assert_eq!(b32(rcpss(-0.0, m)), 0xFF80_0000);
            assert_eq!(b32(rcpss(DEN32, m)), 0x7F80_0000, "denormal input → +∞ in every mode");
            assert_eq!(b32(rcpss(-DEN32, m)), 0xFF80_0000);
            assert_eq!(b32(rcpss(f32::INFINITY, m)), 0);
            assert_eq!(b32(rcpss(f32::NEG_INFINITY, m)), 0x8000_0000);
            assert_eq!(b32(rcpss(SNAN32, m)), 0x7FC0_0001);
            assert_eq!(b32(rcpss(f32::MAX, m)), 0, "tiny output flushed");
            assert_eq!(b32(rcpss(-f32::MAX, m)), 0x8000_0000);
            assert_eq!(b32(rcpss(f32::MIN_POSITIVE, m)), 0x7E7F_F800);
        }
        // Table entries are reproduced for exponent 127 and scaled for others.
        for idx in [0usize, 1, 100, 2047, 4095] {
            let u = 0x3F80_0000 | ((idx as u32) << 11);
            assert_eq!(b32(rcpss(f32::from_bits(u), D)), RCP_LUT[idx]);
            assert_eq!(b32(rcpss(f32::from_bits(u + 0x7FF), D)), RCP_LUT[idx], "low bits ignored");
            let u4 = u + (2 << 23); // ×4
            assert_eq!(b32(rcpss(f32::from_bits(u4), D)), RCP_LUT[idx] - (2 << 23));
        }
        // Relative error of the Rosetta table is within the SDM bound 1.5·2^-12.
        for i in 0..4096u32 {
            let x = f32::from_bits(0x3F80_0000 | (i << 11) | 0x400);
            let r = f64::from(rcpss(x, D));
            let err = (r * f64::from(x) - 1.0).abs();
            assert!(err <= 1.5 * pow2(-12), "rcp({x}) err {err:e}");
        }
    }

    #[test]
    fn rsqrt_lut_spot_checks() {
        for m in Mxcsr::MEASURED_MODES {
            assert_eq!(b32(rsqrtss(1.0, m)), RSQRT_LUT[0]);
            assert_eq!(b32(rsqrtss(2.0, m)), RSQRT_LUT[4096]);
            assert_eq!(b32(rsqrtss(0.0, m)), 0x7F80_0000);
            assert_eq!(b32(rsqrtss(-0.0, m)), 0xFF80_0000);
            assert_eq!(b32(rsqrtss(DEN32, m)), 0x7F80_0000);
            assert_eq!(b32(rsqrtss(-DEN32, m)), 0xFF80_0000);
            assert_eq!(b32(rsqrtss(-1.0, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(rsqrtss(f32::NEG_INFINITY, m)), F32_INDEFINITE_BITS);
            assert_eq!(b32(rsqrtss(f32::INFINITY, m)), 0);
            assert_eq!(b32(rsqrtss(QNAN32_PAYLOAD, m)), 0x7FC1_2345);
        }
        // rsqrt(4x) = rsqrt(x)/2 exactly (exponent scaling).
        for i in (0..4096u32).step_by(97) {
            let x = f32::from_bits(0x3F80_0000 | (i << 11));
            let r1 = rsqrtss(x, D);
            let r4 = rsqrtss(x * 4.0, D);
            assert_eq!(b32(r4), b32(r1 * 0.5));
            let r2 = rsqrtss(x * 2.0, D);
            assert_eq!(b32(r2), RSQRT_LUT[4096 + i as usize]);
        }
        for x in [f32::MIN_POSITIVE, 1e-30, 0.25, 3.0, 1e30, f32::MAX] {
            let r = f64::from(rsqrtss(x, D));
            let err = (r * f64::from(x).sqrt() - 1.0).abs();
            assert!(err <= 1.5 * pow2(-12), "rsqrt({x}) err {err:e}");
        }
    }

    fn fnv1a(bytes: &[u8], mut h: u64) -> u64 {
        for &b in bytes {
            h ^= u64::from(b);
            h = h.wrapping_mul(0x0000_0100_0000_01b3);
        }
        h
    }

    /// Reproduces the exhaustive Rosetta 2 measurement hash over all 2^32 inputs
    /// (`sc_rcp_rsqrt_measure.cpp`: 256 chunks of 2^24 inputs, FNV-1a of the LE output words,
    /// then FNV-1a of the chunk hashes). Slow in debug builds: run with
    /// `cargo test -p sc-math --release -- --ignored`.
    #[test]
    #[ignore = "exhaustive 2x2^32 sweep; run in release"]
    fn rcp_rsqrt_match_rosetta_measure_hash_exhaustively() {
        for (rsqrt, want) in [(false, RCP_MEASURE_HASH), (true, RSQRT_MEASURE_HASH)] {
            let chunks: Vec<u64> = std::thread::scope(|s| {
                let handles: Vec<_> = (0..256u32)
                    .collect::<Vec<_>>()
                    .chunks(16)
                    .map(|cs| {
                        let cs = cs.to_vec();
                        s.spawn(move || {
                            cs.iter()
                                .map(|&c| {
                                    let mut h = 0xcbf2_9ce4_8422_2325u64;
                                    let base = c << 24;
                                    for k in 0..(1u32 << 24) {
                                        let out = rcp_model_eval(rsqrt, base + k);
                                        h = fnv1a(&out.to_le_bytes(), h);
                                    }
                                    h
                                })
                                .collect::<Vec<u64>>()
                        })
                    })
                    .collect();
                handles.into_iter().flat_map(|h| h.join().expect("worker")).collect()
            });
            let mut h = 0xcbf2_9ce4_8422_2325u64;
            for c in chunks {
                h = fnv1a(&c.to_le_bytes(), h);
            }
            assert_eq!(h, want, "rsqrt={rsqrt}");
        }
    }
}
