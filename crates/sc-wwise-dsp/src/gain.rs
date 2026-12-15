//! dB → linear gain lookup shared by the compressor and the peak limiter.
//!
//! Both effects map a (non-positive) gain in dB to a linear factor through a
//! 99-entry table `T[i] ≈ 10^((i − 97)/20)` (`T[97] = T[98] = 1`) stored in
//! the game image (compressor `0xe1f520`, limiter `0xe1f6e0`; the contents are
//! identical). The caller passes the image table so values match bit for bit.

use crate::fp::X86F32;

/// Required number of entries in a gain table.
pub const GAIN_TABLE_LEN: usize = 99;

/// `1.0f` (`0xdc6424`).
pub(crate) const ONE: f32 = f32::from_bits(0x3F80_0000);
/// `-1.0f` (`0xdc6448`).
pub(crate) const MINUS_ONE: f32 = f32::from_bits(0xBF80_0000);
/// `-96.3f` (`0xe0a798`): below this the gain is exactly 0.
pub(crate) const FLOOR_DB: f32 = f32::from_bits(0xC2C0_999A);
/// `97.0f` (`0xe0a7a0`): table offset.
pub(crate) const TABLE_OFFSET: f32 = f32::from_bits(0x42C2_0000);

/// Gain for a dB value `g`, reproducing the branch structure of both kernels:
///
/// ```text
/// if !(−96.3 ≥ g)          // jae not taken: −96.3 < g, or g is NaN
///     if g <ₓ 0 { lerp }   // jb: g < 0, or NaN
///     else { 1.0 }
/// else { 0.0 }
/// lerp: x = g + 97; i = (u32)cvttss2si64(x); f = x − (f32)i;
///       (1 − f)·T[i] + f·T[i+1]
/// ```
///
/// For every input the index is in `0..=97` (NaN → `i64::MIN` → `0`), so a
/// table of [`GAIN_TABLE_LEN`] entries is always sufficient.
#[inline(always)]
pub(crate) fn db_to_gain<const FTZ: bool>(g: f32, table: &[f32]) -> f32 {
    type X<const F: bool> = X86F32<F>;
    if X::<FTZ>::ucomiss(FLOOR_DB, g).above_equal() {
        return 0.0;
    }
    if !X::<FTZ>::ucomiss(g, 0.0).below() {
        return ONE;
    }
    let x = X::<FTZ>::add(g, TABLE_OFFSET);
    let i = X::<FTZ>::cvttss2si64(x) as u32;
    let fi = X::<FTZ>::cvtsi2ss64(i64::from(i));
    let frac = X::<FTZ>::sub(x, fi);
    let j = i.wrapping_add(1);
    let one_minus = X::<FTZ>::sub(ONE, frac);
    let hi = X::<FTZ>::mul(frac, table[j as usize]);
    let lo = X::<FTZ>::mul(one_minus, table[i as usize]);
    X::<FTZ>::add(lo, hi)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A table with the same shape as the image one (values approximate).
    pub(crate) fn test_gain_table() -> Vec<f32> {
        let mut t: Vec<f32> =
            (0..GAIN_TABLE_LEN).map(|i| 10f64.powf((i as f64 - 97.0) / 20.0) as f32).collect();
        t[97] = 1.0;
        t[98] = 1.0;
        t
    }

    #[test]
    fn gain_branches() {
        let t = test_gain_table();
        assert_eq!(db_to_gain::<false>(-96.3, &t), 0.0);
        assert_eq!(db_to_gain::<false>(-200.0, &t), 0.0);
        assert_eq!(db_to_gain::<false>(0.0, &t), 1.0);
        assert_eq!(db_to_gain::<false>(-0.0, &t), 1.0);
        assert_eq!(db_to_gain::<false>(3.0, &t), 1.0);
        // Integer dB hits a table entry exactly: (1−0)·T[i] + 0·T[i+1].
        assert_eq!(db_to_gain::<false>(-20.0, &t), t[77]);
        assert!(db_to_gain::<false>(f32::NAN, &t).is_nan());
        // Just below zero uses T[97] and T[98] (index 98 must exist).
        let tiny = -f32::from_bits(1);
        assert_eq!(db_to_gain::<false>(tiny, &t), 1.0);
        // Halfway between two entries.
        let g = db_to_gain::<false>(-6.5, &t);
        assert_eq!(g, 0.5 * t[90] + 0.5 * t[91]);
    }

    #[test]
    fn gain_is_monotonic_over_range() {
        let t = test_gain_table();
        let mut prev = 0.0f32;
        let mut db = -96.0f32;
        while db < 0.0 {
            let g = db_to_gain::<true>(db, &t);
            assert!(g >= prev, "{db}: {g} < {prev}");
            prev = g;
            db += 0.01;
        }
    }
}
