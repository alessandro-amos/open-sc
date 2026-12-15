//! Clean-room `CAkCompressorFX::ProcessLinked` (guest `0x100592a78`).
//!
//! A linked (all channels share one detector) RMS compressor. Per frame:
//!
//! ```text
//! p     = (Σc x_c²)·(1/nch) + 1e-25
//! pow   = (pow − p)·k + p                           // RMS follower
//! dB    = 10·log10(pow)   via a fast log2 bit trick:
//!           b = bits(pow); e = (b >> 23) & 0xff; m = from_bits(b | 0x3f800000)
//!           t = (m − 1)/(m + 1); s = 2·(t·⅓·t·t + t) + (e − 127)·ln2
//!           dB = s·(1/ln10)·10
//! over  = maxss(dB − threshold, 0)
//! env   = (env − over)·(over − env <ₓ 0 ? release : attack) + over
//! gain  = LUT(env·(1/ratio − 1))
//! x_c  *= gain
//! ```
//!
//! Every operation is done in the same order and with the same operands as
//! the original x86 code (see [`crate::fp`] for the FP rules), so the output is
//! bit-identical to the game under both MXCSR modes.
//!
//! Note the mantissa extraction ORs `0x3f800000` into the full bit pattern
//! (it does not mask the exponent first) — reproduced literally.

use crate::fp::X86F32;
use crate::gain::{GAIN_TABLE_LEN, MINUS_ONE, ONE, db_to_gain};
use crate::{Error, Result};

/// `-2.2f` (`0xe0a784`): `exp(-2.2/(sr·t))` time-constant numerator.
const TIME_CONST: f32 = f32::from_bits(0xC00C_CCCD);
/// `1e-25f` (`0xe0a78c`): keeps `log2` away from zero.
const POWER_FLOOR: f32 = f32::from_bits(0x15F7_9688);
/// `-127.0f` (`0xe0a790`).
const EXP_BIAS: f32 = f32::from_bits(0xC2FE_0000);
/// `ln 2` as `f32` (`0xe0a794`).
const LN2: f32 = f32::from_bits(0x3F31_7218);
/// `1/3` as `f32` (`0xdc654c`).
const THIRD: f32 = f32::from_bits(0x3EAA_AAAB);
/// `1/ln 10` as `f32` (`0xe1f510`).
const INV_LN10: f32 = f32::from_bits(0x3EDE_5BD9);
/// `10.0f` (`0xdfd990`).
const TEN: f32 = f32::from_bits(0x4120_0000);

/// Channel-mask bit of the LFE channel (`AK_SPEAKER_LOW_FREQUENCY`).
pub const CHANNEL_MASK_LFE: u32 = 0x8;

/// `AkCompressorFXParams` fields read by `ProcessLinked`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorParams {
    /// `+0x0`: threshold in dB.
    pub threshold_db: f32,
    /// `+0x4`: compression ratio.
    pub ratio: f32,
    /// `+0x8`: attack time in seconds.
    pub attack_s: f32,
    /// `+0xC`: release time in seconds.
    pub release_s: f32,
}

/// The parts of `CAkCompressorFX` (and its channel-state block) that
/// `ProcessLinked` reads and writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CompressorState {
    /// `this+0x24`: channels in the buffer (including the LFE).
    pub channel_count: u32,
    /// `this+0x28`: sample rate in Hz.
    pub sample_rate: u32,
    /// `this+0x30`: RMS follower coefficient `k`.
    pub rms_coef: f32,
    /// `state[0]`: gain-computer envelope (dB over threshold).
    pub env_db: f32,
    /// `state[1]`: smoothed mean power.
    pub power: f32,
    /// `this+0x40`: attack time the cached coefficient was computed for.
    pub cached_attack_s: f32,
    /// `this+0x44`: attack coefficient.
    pub attack_coef: f32,
    /// `this+0x48`: release time the cached coefficient was computed for.
    pub cached_release_s: f32,
    /// `this+0x4c`: release coefficient.
    pub release_coef: f32,
    /// `this+0x50` bit 0: also process (and detect on) the LFE channel.
    pub process_lfe: bool,
}

impl CompressorState {
    /// Number of channels the kernel processes for a buffer with
    /// `channel_mask` (the LFE, last in Wwise order, is skipped unless
    /// [`Self::process_lfe`]). Wraps like the original `u32` arithmetic.
    pub fn processed_channels(&self, channel_mask: u32) -> u32 {
        if channel_mask & CHANNEL_MASK_LFE != 0 && !self.process_lfe {
            self.channel_count.wrapping_sub(1)
        } else {
            self.channel_count
        }
    }
}

/// Clean-room `CAkCompressorFX::ProcessLinked`.
///
/// * `channels` — planar channel buffers (`AkAudioBuffer` data, one slice per
///   channel); the first [`CompressorState::processed_channels`] are used.
/// * `channel_mask` — `AkAudioBuffer::uChannelMask` (only the LFE bit matters).
/// * `valid_frames` — `uValidFrames`; each processed slice must be at least
///   this long.
/// * `gain_table` — the image table at `0xe1f520` (≥ 99 entries).
/// * `ftz` — `true` for MXCSR `0x9F80` (audio thread), `false` for `0x1F80`.
///
/// Updates `state` (envelope, power, cached coefficients) exactly like the
/// original and scales the samples in place.
pub fn process_linked(
    channels: &mut [&mut [f32]],
    channel_mask: u32,
    valid_frames: usize,
    state: &mut CompressorState,
    params: &CompressorParams,
    gain_table: &[f32],
    ftz: bool,
) -> Result<()> {
    let nch = state.processed_channels(channel_mask) as usize;
    if channels.len() < nch {
        return Err(Error::BufferTooShort { what: "compressor channels", needed: nch, got: channels.len() });
    }
    if let Some(short) = channels[..nch].iter().find(|c| c.len() < valid_frames) {
        return Err(Error::BufferTooShort {
            what: "compressor channel frames",
            needed: valid_frames,
            got: short.len(),
        });
    }
    if gain_table.len() < GAIN_TABLE_LEN {
        return Err(Error::BufferTooShort {
            what: "compressor gain table",
            needed: GAIN_TABLE_LEN,
            got: gain_table.len(),
        });
    }
    let channels = &mut channels[..nch];
    if ftz {
        kernel::<true>(channels, valid_frames, state, params, gain_table);
    } else {
        kernel::<false>(channels, valid_frames, state, params, gain_table);
    }
    Ok(())
}

/// `exp(−2.2 / (sr·t))` computed as `(f32)exp((f64)(−2.2f / ((f32)sr·t)))`.
fn time_coef<const FTZ: bool>(sample_rate: u32, time_s: f32) -> f32 {
    type X<const F: bool> = X86F32<F>;
    let sr = X::<FTZ>::cvtsi2ss64(i64::from(sample_rate));
    let denom = X::<FTZ>::mul(sr, time_s);
    let q = X::<FTZ>::div(TIME_CONST, denom);
    X::<FTZ>::cvtsd2ss(X::<FTZ>::exp(X::<FTZ>::cvtss2sd(q)))
}

fn kernel<const FTZ: bool>(
    channels: &mut [&mut [f32]],
    frames: usize,
    st: &mut CompressorState,
    params: &CompressorParams,
    table: &[f32],
) {
    type X<const F: bool> = X86F32<F>;
    let add = X::<FTZ>::add;
    let sub = X::<FTZ>::sub;
    let mul = X::<FTZ>::mul;
    let div = X::<FTZ>::div;

    let nch = channels.len();
    // Prologue, in the original order.
    let inv_ratio = div(ONE, params.ratio);
    let inv_nch = div(ONE, X::<FTZ>::cvtsi2ss64(nch as i64));
    let threshold = params.threshold_db;
    let attack_hit = X::<FTZ>::ucomiss(params.attack_s, st.cached_attack_s).ordered_equal();
    let slope = add(inv_ratio, MINUS_ONE);
    let attack_coef = if attack_hit {
        st.attack_coef
    } else {
        st.cached_attack_s = params.attack_s;
        let c = time_coef::<FTZ>(st.sample_rate, params.attack_s);
        st.attack_coef = c;
        c
    };
    let release_hit = X::<FTZ>::ucomiss(params.release_s, st.cached_release_s).ordered_equal();
    let release_coef = if release_hit {
        st.release_coef
    } else {
        st.cached_release_s = params.release_s;
        let c = time_coef::<FTZ>(st.sample_rate, params.release_s);
        st.release_coef = c;
        c
    };

    let k = st.rms_coef;
    let mut env = st.env_db;
    let mut power = st.power;

    for f in 0..frames {
        // Mean power across the linked channels.
        let mut sum = 0.0f32;
        for ch in channels.iter() {
            let x = ch[f];
            sum = add(sum, mul(x, x));
        }
        let p = add(mul(sum, inv_nch), POWER_FLOOR);
        power = add(mul(sub(power, p), k), p);

        // Fast 10·log10(power).
        let bits = power.to_bits();
        let e = X::<FTZ>::cvtsi2ss32(((bits >> 23) & 0xFF) as i32);
        let e_term = mul(add(e, EXP_BIAS), LN2);
        let m = f32::from_bits(bits | 0x3F80_0000);
        let den = add(m, ONE);
        let t = div(add(m, MINUS_ONE), den);
        let mut s = mul(t, THIRD);
        s = mul(s, t);
        s = mul(s, t);
        s = add(s, t);
        s = add(s, s);
        s = add(s, e_term);
        s = mul(s, INV_LN10);
        s = mul(s, TEN);
        s = sub(s, threshold);
        let over = X::<FTZ>::max(s, 0.0);

        // Attack/release envelope.
        let coef =
            if X::<FTZ>::ucomiss(sub(over, env), 0.0).below() { release_coef } else { attack_coef };
        env = add(mul(sub(env, over), coef), over);

        let gain = db_to_gain::<FTZ>(mul(env, slope), table);
        for ch in channels.iter_mut() {
            ch[f] = mul(ch[f], gain);
        }
    }

    st.power = power;
    st.env_db = env;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gain::tests::test_gain_table;

    fn state(nch: u32) -> CompressorState {
        CompressorState {
            channel_count: nch,
            sample_rate: 48_000,
            rms_coef: 0.99,
            env_db: 0.0,
            power: 0.0,
            cached_attack_s: -1.0,
            attack_coef: 0.0,
            cached_release_s: -1.0,
            release_coef: 0.0,
            process_lfe: false,
        }
    }

    fn params() -> CompressorParams {
        CompressorParams { threshold_db: -20.0, ratio: 4.0, attack_s: 0.001, release_s: 0.1 }
    }

    fn run(
        bufs: &mut [Vec<f32>],
        mask: u32,
        st: &mut CompressorState,
        p: &CompressorParams,
        ftz: bool,
    ) -> Result<()> {
        let frames = bufs[0].len();
        let table = test_gain_table();
        let mut refs: Vec<&mut [f32]> = bufs.iter_mut().map(|b| b.as_mut_slice()).collect();
        process_linked(&mut refs, mask, frames, st, p, &table, ftz)
    }

    fn sine(n: usize, amp: f32) -> Vec<f32> {
        (0..n).map(|i| amp * ((i as f32) * 0.05).sin()).collect()
    }

    #[test]
    fn coefficients_cached_and_match_formula() {
        let mut st = state(2);
        let p = params();
        let mut bufs = vec![vec![0.0; 4], vec![0.0; 4]];
        run(&mut bufs, 0x3, &mut st, &p, true).unwrap();
        let expect = |t: f32| ((-2.2f32 / (48_000.0f32 * t)) as f64).exp() as f32;
        assert_eq!(st.attack_coef, expect(0.001));
        assert_eq!(st.release_coef, expect(0.1));
        assert_eq!(st.cached_attack_s, 0.001);
        assert_eq!(st.cached_release_s, 0.1);
        // Cached: a poisoned coefficient survives when the times are unchanged.
        st.attack_coef = 0.25;
        run(&mut bufs, 0x3, &mut st, &p, true).unwrap();
        assert_eq!(st.attack_coef, 0.25);
        // NaN time never compares equal → recomputed every call.
        let mut p2 = p;
        p2.release_s = f32::NAN;
        st.release_coef = 0.25;
        run(&mut bufs, 0x3, &mut st, &p2, true).unwrap();
        assert!(st.release_coef.is_nan());
        assert!(st.cached_release_s.is_nan());
    }

    #[test]
    fn loud_signal_is_reduced_quiet_signal_untouched() {
        let p = params();
        // Loud: 0 dBFS sine on both channels, far above −20 dB.
        let mut st = state(2);
        let mut loud = vec![sine(4800, 1.0), sine(4800, 1.0)];
        let orig = loud.clone();
        run(&mut loud, 0x3, &mut st, &p, true).unwrap();
        let tail_in: f32 = orig[0][4000..].iter().map(|x| x.abs()).fold(0.0, f32::max);
        let tail_out: f32 = loud[0][4000..].iter().map(|x| x.abs()).fold(0.0, f32::max);
        let reduction_db = 20.0 * (tail_out / tail_in).log10();
        // RMS ≈ −3 dB, 17 dB over threshold, ratio 4 → ≈ −12.75 dB.
        assert!(reduction_db < -10.0 && reduction_db > -15.0, "{reduction_db}");
        assert!(st.env_db > 15.0 && st.env_db < 19.0, "{}", st.env_db);
        // Channels linked: identical input → identical output.
        assert_eq!(loud[0], loud[1]);

        // Quiet: −60 dBFS stays bit-identical (gain exactly 1.0).
        let mut st = state(2);
        let mut quiet = vec![sine(4800, 0.001), sine(4800, 0.001)];
        let orig = quiet.clone();
        run(&mut quiet, 0x3, &mut st, &p, true).unwrap();
        assert_eq!(quiet, orig);
        assert_eq!(st.env_db, 0.0);
    }

    #[test]
    fn release_after_signal_stops() {
        let p = params();
        let mut st = state(1);
        let mut loud = vec![sine(4800, 1.0)];
        run(&mut loud, 0x1, &mut st, &p, false).unwrap();
        let env_loud = st.env_db;
        let mut silence = vec![vec![0.0; 4800]];
        run(&mut silence, 0x1, &mut st, &p, false).unwrap();
        assert!(st.env_db < env_loud);
        assert!(silence[0].iter().all(|&x| x == 0.0));
    }

    #[test]
    fn lfe_skipped_unless_enabled() {
        let p = params();
        let mut st = state(3);
        // Mask L|R|LFE: LFE channel (last) untouched.
        let mut bufs = vec![sine(2000, 1.0), sine(2000, 1.0), sine(2000, 1.0)];
        let lfe_orig = bufs[2].clone();
        run(&mut bufs, 0x3 | CHANNEL_MASK_LFE, &mut st, &p, true).unwrap();
        assert_eq!(bufs[2], lfe_orig);
        assert_ne!(bufs[0], lfe_orig);

        let mut st = state(3);
        st.process_lfe = true;
        let mut bufs = vec![sine(2000, 1.0), sine(2000, 1.0), sine(2000, 1.0)];
        run(&mut bufs, 0x3 | CHANNEL_MASK_LFE, &mut st, &p, true).unwrap();
        assert_eq!(bufs[2], bufs[0]);
    }

    #[test]
    fn deterministic_and_matches_reference_formula() {
        // Independent restatement of one frame with plain IEEE ops (valid
        // when nothing is denormal/NaN, where plain IEEE == x86).
        let p = params();
        let mut st = state(2);
        st.power = 0.3;
        st.env_db = 5.0;
        st.cached_attack_s = p.attack_s;
        st.attack_coef = 0.9;
        st.cached_release_s = p.release_s;
        st.release_coef = 0.999;
        let mut bufs = vec![vec![0.8], vec![-0.6]];
        let st0 = st;
        run(&mut bufs, 0x3, &mut st, &p, true).unwrap();

        let table = test_gain_table();
        let pw = (0.0f32 + 0.8 * 0.8 + (-0.6f32) * (-0.6)) * (1.0 / 2.0) + POWER_FLOOR;
        let pow = (st0.power - pw) * st0.rms_coef + pw;
        let b = pow.to_bits();
        let e = ((b >> 23) & 0xff) as f32;
        let m = f32::from_bits(b | 0x3f80_0000);
        let t = (m + -1.0) / (m + 1.0);
        let mut s = t * THIRD * t * t + t;
        s += s;
        s += (e + -127.0) * LN2;
        let over = ((s * INV_LN10) * 10.0 - p.threshold_db).max(0.0);
        let c = if over - st0.env_db < 0.0 { 0.999 } else { 0.9 };
        let env = (st0.env_db - over) * c + over;
        let g = env * (1.0 / p.ratio + -1.0);
        let x = g + 97.0;
        let i = x as usize;
        let fr = x - i as f32;
        let gain = (1.0 - fr) * table[i] + fr * table[i + 1];
        assert_eq!(st.power, pow);
        assert_eq!(st.env_db, env);
        assert_eq!(bufs[0][0], 0.8 * gain);
        assert_eq!(bufs[1][0], -0.6 * gain);
        // log2 trick sanity: dB estimate within 0.1 dB of the true value.
        let true_db = 10.0 * pow.log10();
        assert!(((s * INV_LN10) * 10.0 - true_db).abs() < 0.1);
    }

    #[test]
    fn power_floor_keeps_follower_normal_in_both_modes() {
        // The 1e-25 floor added every frame keeps the RMS follower away from
        // the denormal range, so long silence gives identical state per mode.
        let p = params();
        let mut st_fz = state(1);
        st_fz.rms_coef = 0.5;
        st_fz.power = 1.0e-30;
        let mut st_nz = st_fz;
        run(&mut [vec![0.0f32; 400]], 0x1, &mut st_nz, &p, false).unwrap();
        run(&mut [vec![0.0f32; 400]], 0x1, &mut st_fz, &p, true).unwrap();
        assert_eq!(st_fz.power, st_nz.power);
        assert!(st_fz.power.is_normal());
    }

    #[test]
    fn denormal_envelope_differs_between_modes() {
        // Envelope decaying toward 0 with release coefficient 0.5 hits the
        // denormal range; FTZ flushes it, the default mode keeps it.
        let p = CompressorParams { threshold_db: 1000.0, ..params() };
        let mut st = state(1);
        st.cached_attack_s = p.attack_s;
        st.cached_release_s = p.release_s;
        st.attack_coef = 0.5;
        st.release_coef = 0.5;
        st.env_db = f32::from_bits(27 << 23); // 2^-100
        let mut st_nz = st;
        let mut st_fz = st;
        let frames = 30; // 2^-100 · 2^-30 = 2^-130 (denormal)
        run(&mut [vec![0.0; frames]], 0x1, &mut st_nz, &p, false).unwrap();
        run(&mut [vec![0.0; frames]], 0x1, &mut st_fz, &p, true).unwrap();
        assert_eq!(st_nz.env_db.to_bits(), 1 << 19); // 2^-130
        assert_eq!(st_fz.env_db.to_bits(), 0);
    }

    #[test]
    fn validation_errors() {
        let p = params();
        let table = test_gain_table();
        let mut st = state(2);
        let mut a = vec![0.0f32; 8];
        let mut refs: Vec<&mut [f32]> = vec![a.as_mut_slice()];
        assert!(matches!(
            process_linked(&mut refs, 0x3, 8, &mut st, &p, &table, true),
            Err(Error::BufferTooShort { needed: 2, got: 1, .. })
        ));
        let mut st = state(1);
        assert!(matches!(
            process_linked(&mut refs, 0x1, 9, &mut st, &p, &table, true),
            Err(Error::BufferTooShort { needed: 9, got: 8, .. })
        ));
        assert!(matches!(
            process_linked(&mut refs, 0x1, 8, &mut st, &p, &table[..98], true),
            Err(Error::BufferTooShort { needed: 99, got: 98, .. })
        ));
        assert!(process_linked(&mut refs, 0x1, 0, &mut st, &p, &table, true).is_ok());
    }

    #[test]
    fn zero_channels_propagates_indefinite_nan_like_x86() {
        let p = params();
        let table = test_gain_table();
        let mut st = state(0);
        let mut refs: Vec<&mut [f32]> = vec![];
        process_linked(&mut refs, 0, 2, &mut st, &p, &table, false).unwrap();
        // 0·(1/0) = 0·∞ → x86 default NaN.
        assert_eq!(st.power.to_bits(), 0xFFC0_0000);
    }
}
