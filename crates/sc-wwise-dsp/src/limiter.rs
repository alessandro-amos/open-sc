//! Clean-room `CAkPeakLimiterFX::ProcessLinked` (guest `0x100593e68`).
//!
//! A linked look-ahead peak limiter. Input frames go into a frame-interleaved
//! ring of `L` frames (`nch·L` floats); the sample written back to the buffer
//! is the one that left the ring, so the output is delayed by `L` frames while
//! the detector already sees the new frame. Per frame:
//!
//! ```text
//! for c: d[c] = ring[c]; ring[c] = x_c; m = maxss(|x_c|, m)       // |x| via f64
//! if hold == 0 || m >ₓ peak { hold = L; peak = m } else { hold −= 1 }
//! over = maxss((f32)(log10((f64)peak)·20) − threshold, 0)
//! env  = (env − over)·(over − env <ₓ 0 ? coef_falling : coef_rising) + over
//! gain = LUT(env·(1/ratio − 1))
//! x_c  = d[c]·gain
//! ```
//!
//! On the very first buffer after (re)initialisation the detector is primed:
//! peak/hold are seeded from the first `min(L, frames)` input frames before
//! the main loop runs. The ring position wraps at `L` frames; the main loop is
//! split into chunks at the wrap point exactly like the original.

use crate::fp::X86F32;
use crate::gain::{GAIN_TABLE_LEN, MINUS_ONE, ONE, db_to_gain};
use crate::{Error, Result};

/// Mask of the channel bits counted by the limiter (`0x3ffff`, 18 speakers).
pub const CHANNEL_MASK_BITS: u32 = 0x3FFFF;
/// Maximum channel count (size of the original's on-stack delay temp).
pub const MAX_CHANNELS: usize = 18;

/// `20.0` (`0xe26000`, `double`).
const TWENTY: f64 = 20.0;

/// `AkPeakLimiterFXParams` fields read by `ProcessLinked` (`this+0x18`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterParams {
    /// `params+0x8`: threshold in dB.
    pub threshold_db: f32,
    /// `params+0xC`: ratio.
    pub ratio: f32,
}

/// The parts of `CAkPeakLimiterFX` that `ProcessLinked` reads and writes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LimiterState {
    /// `this+0x30`: channel mask; `popcount(mask & 0x3ffff)` channels.
    pub channel_mask: u32,
    /// `this+0x3c`: look-ahead `L` in frames (= ring length in frames).
    pub lookahead_frames: u32,
    /// `state[0]`: gain-computer envelope (dB over threshold).
    pub env_db: f32,
    /// `state[1]`: held peak (linear).
    pub peak: f32,
    /// `state[2]`: frames left before the held peak may decay.
    pub hold: u32,
    /// `this+0x50`: ring position in frames (`0..=L`).
    pub ring_pos: u32,
    /// `this+0x5c`: smoothing coefficient used when `over < env` (release).
    pub coef_falling: f32,
    /// `this+0x60`: smoothing coefficient otherwise (attack).
    pub coef_rising: f32,
    /// `this+0x64` bit 0: first buffer since reset (prime peak/hold).
    pub first_buffer: bool,
}

impl LimiterState {
    /// Channels processed: `popcount(channel_mask & 0x3ffff)`.
    pub fn channel_count(&self) -> usize {
        (self.channel_mask & CHANNEL_MASK_BITS).count_ones() as usize
    }
}

/// Clean-room `CAkPeakLimiterFX::ProcessLinked`.
///
/// * `channels` — planar buffers; the first [`LimiterState::channel_count`]
///   are processed (each at least `valid_frames` long).
/// * `ring` — the look-ahead delay line (`this+0x48`), at least
///   `channel_count · lookahead_frames` floats, frame-interleaved.
/// * `gain_table` — the image table at `0xe1f6e0` (≥ 99 entries).
/// * `ftz` — `true` for MXCSR `0x9F80`, `false` for `0x1F80`.
///
/// Errors (instead of the original's crash/hang): zero channels (division by
/// zero), more than 18 channels (stack overflow), `L == 0` with frames to
/// process (infinite loop), and `ring_pos > L` (out-of-bounds ring access).
pub fn process_linked(
    channels: &mut [&mut [f32]],
    valid_frames: usize,
    state: &mut LimiterState,
    params: &LimiterParams,
    ring: &mut [f32],
    gain_table: &[f32],
    ftz: bool,
) -> Result<()> {
    let nch = state.channel_count();
    if nch == 0 {
        return Err(Error::InvalidParameter("limiter channel mask selects no channel"));
    }
    if nch > MAX_CHANNELS {
        return Err(Error::InvalidParameter("limiter supports at most 18 channels"));
    }
    if channels.len() < nch {
        return Err(Error::BufferTooShort { what: "limiter channels", needed: nch, got: channels.len() });
    }
    if let Some(short) = channels[..nch].iter().find(|c| c.len() < valid_frames) {
        return Err(Error::BufferTooShort {
            what: "limiter channel frames",
            needed: valid_frames,
            got: short.len(),
        });
    }
    let lookahead = state.lookahead_frames as usize;
    if lookahead == 0 && valid_frames != 0 {
        return Err(Error::InvalidParameter("limiter look-ahead of 0 frames"));
    }
    if state.ring_pos > state.lookahead_frames {
        return Err(Error::InvalidParameter("limiter ring position beyond look-ahead"));
    }
    let ring_len = nch * lookahead;
    if ring.len() < ring_len {
        return Err(Error::BufferTooShort { what: "limiter ring", needed: ring_len, got: ring.len() });
    }
    if gain_table.len() < GAIN_TABLE_LEN {
        return Err(Error::BufferTooShort {
            what: "limiter gain table",
            needed: GAIN_TABLE_LEN,
            got: gain_table.len(),
        });
    }
    let channels = &mut channels[..nch];
    let ring = &mut ring[..ring_len];
    if ftz {
        kernel::<true>(channels, valid_frames, state, params, ring, gain_table);
    } else {
        kernel::<false>(channels, valid_frames, state, params, ring, gain_table);
    }
    Ok(())
}

fn kernel<const FTZ: bool>(
    channels: &mut [&mut [f32]],
    frames: usize,
    st: &mut LimiterState,
    params: &LimiterParams,
    ring: &mut [f32],
    table: &[f32],
) {
    type X<const F: bool> = X86F32<F>;
    let add = X::<FTZ>::add;
    let sub = X::<FTZ>::sub;
    let mul = X::<FTZ>::mul;
    let abs = X::<FTZ>::abs_via_f64;

    let nch = channels.len();
    let lookahead = st.lookahead_frames as usize;
    let inv_ratio = X::<FTZ>::div(ONE, params.ratio);
    let threshold = params.threshold_db;

    let mut hold = st.hold;
    let mut env = st.env_db;
    let mut peak = st.peak;

    if st.first_buffer {
        // Prime the detector over the first min(L, frames) frames; `hold`
        // records the countdown value at the last new maximum.
        let n = lookahead.min(frames);
        for ch in channels.iter() {
            for (j, &x) in ch[..n].iter().enumerate() {
                let a = abs(x);
                if X::<FTZ>::ucomiss(a, peak).above() {
                    hold = (n - j) as u32;
                }
                peak = X::<FTZ>::max(a, peak);
            }
        }
        st.first_buffer = false;
    }

    let mut pos = st.ring_pos as usize;
    if frames != 0 {
        let slope = add(inv_ratio, MINUS_ONE);
        let mut delayed = [0.0f32; MAX_CHANNELS];
        let mut f = 0usize;
        loop {
            let chunk = (frames - f).min(lookahead - pos);
            for _ in 0..chunk {
                let slot = &mut ring[pos * nch..(pos + 1) * nch];
                let mut m = 0.0f32;
                for (c, ch) in channels.iter().enumerate() {
                    delayed[c] = slot[c];
                    let x = ch[f];
                    let a = abs(x);
                    slot[c] = x;
                    m = X::<FTZ>::max(a, m);
                }

                let above = X::<FTZ>::ucomiss(m, peak).above();
                let expired = hold == 0;
                hold = hold.wrapping_sub(1);
                if above || expired {
                    hold = st.lookahead_frames;
                    peak = m;
                }

                let db = X::<FTZ>::mulsd(X::<FTZ>::log10(X::<FTZ>::cvtss2sd(peak)), TWENTY);
                let over = X::<FTZ>::max(sub(X::<FTZ>::cvtsd2ss(db), threshold), 0.0);
                let coef = if X::<FTZ>::ucomiss(sub(over, env), 0.0).below() {
                    st.coef_falling
                } else {
                    st.coef_rising
                };
                env = add(mul(sub(env, over), coef), over);

                let gain = db_to_gain::<FTZ>(mul(env, slope), table);
                for (c, ch) in channels.iter_mut().enumerate() {
                    ch[f] = mul(delayed[c], gain);
                }
                pos += 1;
                f += 1;
            }
            if pos == lookahead {
                pos = 0;
            }
            if f >= frames {
                break;
            }
        }
    }

    st.env_db = env;
    st.peak = peak;
    st.hold = hold;
    st.ring_pos = pos as u32;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gain::tests::test_gain_table;

    fn state(mask: u32, lookahead: u32) -> LimiterState {
        LimiterState {
            channel_mask: mask,
            lookahead_frames: lookahead,
            env_db: 0.0,
            peak: 0.0,
            hold: 0,
            ring_pos: 0,
            coef_falling: 0.999,
            coef_rising: 0.5,
            first_buffer: true,
        }
    }

    const P: LimiterParams = LimiterParams { threshold_db: -6.0, ratio: 1000.0 };

    fn run(bufs: &mut [Vec<f32>], st: &mut LimiterState, ring: &mut [f32], ftz: bool) -> Result<()> {
        let frames = bufs.first().map_or(0, Vec::len);
        let table = test_gain_table();
        let mut refs: Vec<&mut [f32]> = bufs.iter_mut().map(|b| b.as_mut_slice()).collect();
        process_linked(&mut refs, frames, st, &P, ring, &table, ftz)
    }

    #[test]
    fn quiet_signal_is_pure_delay_of_lookahead() {
        let l = 5u32;
        let mut st = state(0x3, l);
        let mut ring = vec![0.0f32; 2 * l as usize];
        let a: Vec<f32> = (1..=12).map(|i| i as f32 * 0.01).collect();
        let b: Vec<f32> = a.iter().map(|x| -x).collect();
        let mut bufs = vec![a.clone(), b.clone()];
        run(&mut bufs, &mut st, &mut ring, true).unwrap();
        // Peak ≤ 0.12 → −18 dB < −6 dB threshold → gain exactly 1.0.
        for f in 0..12 {
            let expect = if f < 5 { 0.0 } else { a[f - 5] };
            assert_eq!(bufs[0][f], expect, "frame {f}");
            assert_eq!(bufs[1][f], -expect, "frame {f}");
        }
        // Ring holds the last L input frames (interleaved), position wrapped.
        assert_eq!(st.ring_pos, (12 % 5) as u32);
        assert!(!st.first_buffer);
        // Next call continues the delay line across the call boundary.
        let mut next = vec![vec![0.0f32; 5], vec![0.0f32; 5]];
        run(&mut next, &mut st, &mut ring, true).unwrap();
        assert_eq!(next[0], a[7..12].to_vec());
        assert_eq!(next[1], b[7..12].to_vec());
    }

    #[test]
    fn priming_values() {
        let l = 4u32;
        let mut st = state(0x1, l);
        let mut ring = vec![0.0f32; l as usize];
        let table = test_gain_table();
        let mut a = [0.1f32, -0.2, 0.3, 0.05, 0.9];
        let mut refs: Vec<&mut [f32]> = vec![&mut a[..]];
        // Zero valid frames: priming window is min(L, 0) = 0 → nothing primed,
        // flag still cleared.
        process_linked(&mut refs, 0, &mut st, &P, &mut ring, &table, true).unwrap();
        assert!(!st.first_buffer);
        assert_eq!((st.peak, st.hold), (0.0, 0));

        let mut st = state(0x1, l);
        st.hold = 77;
        // Priming over 4 frames, then the main loop runs: emulate by hand.
        let mut probe = st;
        probe.first_buffer = true;
        let mut ring2 = ring.clone();
        process_linked(&mut refs, 5, &mut probe, &P, &mut ring2, &table, true).unwrap();
        // After priming: peak = 0.3, hold = 2. Main loop frame 0: m = 0.1,
        // not above, hold 2 → 1. Frame 1: m=0.2 → hold 0. Frame 2: m = 0.3,
        // not above (equal) but hold==0 → hold = L = 4, peak = 0.3. Frame 3:
        // hold 3. Frame 4: m = 0.9 > peak → hold = 4, peak = 0.9.
        assert_eq!(probe.peak, 0.9);
        assert_eq!(probe.hold, 4);
    }

    #[test]
    fn peak_hold_then_decay() {
        let l = 3u32;
        let mut st = state(0x1, l);
        st.first_buffer = false;
        let mut ring = vec![0.0f32; 3];
        let mut bufs = vec![vec![0.5, 0.1, 0.1, 0.1, 0.1, 0.1]];
        run(&mut bufs, &mut st, &mut ring, false).unwrap();
        // f0: m=0.5 > 0 → peak 0.5 hold 3; f1..f3: hold 2,1,0; f4: hold==0 →
        // peak resets to m = 0.1, hold 3; f5: hold 2.
        assert_eq!(st.peak, 0.1);
        assert_eq!(st.hold, 2);
    }

    #[test]
    fn loud_peak_is_limited_before_it_leaves_the_delay_line() {
        let l = 8u32;
        let mut st = state(0x1, l);
        st.first_buffer = false;
        st.coef_rising = 0.0; // instant attack
        let mut ring = vec![0.0f32; l as usize];
        let mut input = vec![0.0f32; 32];
        input[10] = 1.0; // 0 dBFS spike, 6 dB over threshold
        let mut bufs = vec![input];
        run(&mut bufs, &mut st, &mut ring, true).unwrap();
        // The spike exits at frame 18; the detector saw it at frame 10 and
        // held it for L frames, so the gain at frame 18 is ≈ −6 dB.
        let out = bufs[0][18];
        let db = 20.0 * out.log10();
        assert!((-6.2..-5.8).contains(&db), "{db}");
        // Nothing else leaks.
        for (f, &x) in bufs[0].iter().enumerate() {
            if f != 18 {
                assert_eq!(x, 0.0, "frame {f}");
            }
        }
    }

    #[test]
    fn ring_wraps_mid_buffer_from_nonzero_position() {
        let l = 4u32;
        let mut st = state(0x3, l);
        st.first_buffer = false;
        st.ring_pos = 3;
        let mut ring: Vec<f32> = (0..8).map(|i| 100.0 + i as f32).collect();
        // Make it loud-proof: threshold huge.
        let table = test_gain_table();
        let p = LimiterParams { threshold_db: 1000.0, ratio: 2.0 };
        let mut a = [1.0f32, 2.0, 3.0];
        let mut b = [-1.0f32, -2.0, -3.0];
        let mut refs: Vec<&mut [f32]> = vec![&mut a[..], &mut b[..]];
        process_linked(&mut refs, 3, &mut st, &p, &mut ring, &table, true).unwrap();
        // Delayed samples: slot 3 (106,107), then wrap to slot 0 (100,101),
        // slot 1 (102,103).
        assert_eq!(a, [106.0, 100.0, 102.0]);
        assert_eq!(b, [107.0, 101.0, 103.0]);
        assert_eq!(st.ring_pos, 2);
        assert_eq!(ring, vec![2.0, -2.0, 3.0, -3.0, 104.0, 105.0, 1.0, -1.0]);
    }

    #[test]
    fn ring_at_end_wraps_immediately() {
        let l = 2u32;
        let mut st = state(0x1, l);
        st.first_buffer = false;
        st.ring_pos = 2; // == L: zero-length first chunk, then wrap
        let mut ring = vec![7.0f32, 8.0];
        let table = test_gain_table();
        let p = LimiterParams { threshold_db: 1000.0, ratio: 2.0 };
        let mut a = [1.0f32];
        let mut refs: Vec<&mut [f32]> = vec![&mut a[..]];
        process_linked(&mut refs, 1, &mut st, &p, &mut ring, &table, false).unwrap();
        assert_eq!(a, [7.0]);
        assert_eq!(st.ring_pos, 1);
    }

    #[test]
    fn abs_of_denormal_is_zero_under_ftz() {
        let l = 1u32;
        let den = f32::from_bits(0x8000_0010);
        for (ftz, expect_peak) in [(true, 0.0f32), (false, f32::from_bits(0x10))] {
            let mut st = state(0x1, l);
            st.first_buffer = false;
            let mut ring = vec![0.0f32];
            let mut bufs = vec![vec![den]];
            run(&mut bufs, &mut st, &mut ring, ftz).unwrap();
            assert_eq!(st.peak.to_bits(), expect_peak.to_bits(), "ftz={ftz}");
            assert_eq!(ring[0].to_bits(), den.to_bits()); // raw sample stored
        }
    }

    #[test]
    fn envelope_release_into_denormals_differs_by_mode() {
        let l = 1u32;
        let p = LimiterParams { threshold_db: 1000.0, ratio: 2.0 };
        let table = test_gain_table();
        let mut st = state(0x1, l);
        st.first_buffer = false;
        st.coef_falling = 0.5;
        st.env_db = f32::from_bits(27 << 23); // 2^-100
        let mut st_fz = st;
        let mut st_nz = st;
        let mut ring_a = vec![0.0f32];
        let mut ring_b = vec![0.0f32];
        let mut a = [0.0f32; 30];
        let mut b = [0.0f32; 30];
        process_linked(&mut [&mut a[..]], 30, &mut st_fz, &p, &mut ring_a, &table, true).unwrap();
        process_linked(&mut [&mut b[..]], 30, &mut st_nz, &p, &mut ring_b, &table, false).unwrap();
        assert_eq!(st_fz.env_db.to_bits(), 0);
        assert_eq!(st_nz.env_db.to_bits(), 1 << 19);
    }

    #[test]
    fn validation_errors() {
        let table = test_gain_table();
        let mut ring = vec![0.0f32; 16];
        let mut a = vec![0.0f32; 4];
        let mut refs: Vec<&mut [f32]> = vec![a.as_mut_slice()];
        let mut st = state(0, 4);
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table, true),
            Err(Error::InvalidParameter(_))
        ));
        let mut st = state(0x3FFFF, 4);
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table, true),
            Err(Error::BufferTooShort { needed: 18, .. })
        ));
        let mut st = state(0x1, 0);
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table, true),
            Err(Error::InvalidParameter(_))
        ));
        assert!(process_linked(&mut refs, 0, &mut st, &P, &mut ring, &table, true).is_ok());
        let mut st = state(0x1, 4);
        st.ring_pos = 5;
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table, true),
            Err(Error::InvalidParameter(_))
        ));
        let mut st = state(0x1, 32);
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table, true),
            Err(Error::BufferTooShort { needed: 32, got: 16, .. })
        ));
        let mut st = state(0x1, 4);
        assert!(matches!(
            process_linked(&mut refs, 4, &mut st, &P, &mut ring, &table[..10], true),
            Err(Error::BufferTooShort { needed: 99, .. })
        ));
        assert!(matches!(
            process_linked(&mut refs, 5, &mut st, &P, &mut ring, &table, true),
            Err(Error::BufferTooShort { needed: 5, got: 4, .. })
        ));
    }
}
