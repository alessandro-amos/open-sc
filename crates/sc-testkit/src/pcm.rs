//! Audio PCM comparator and deterministic stream fingerprints.
//!
//! Buffers are described by a [`PcmView`]: a slice of `i16` or `f32` samples plus a channel count
//! and a [`Layout`] (interleaved `L R L R …` or planar `L L … R R …`). [`compare`] works across
//! layouts (an interleaved reference can be checked against a planar candidate) and reports:
//!
//! - bit-exact equality (for `f32`: identical bit patterns, so `-0.0 != 0.0` and equal NaNs match);
//! - number of differing samples, maximum absolute delta and where it happened;
//! - RMSE (in native sample units) and SNR in dB (`+inf` when identical);
//! - first diverging frame / channel, in frame-major order.
//!
//! [`fingerprint`] / [`StreamFingerprint`] hash a *canonical* representation (format tag, channel
//! count, interleaved little-endian samples, frame count trailer) with FNV-1a 64 and SHA-256, so the
//! fingerprint is layout-independent and identical whether a stream is hashed at once or in chunks.

use std::fmt;

use crate::hash::{Fnv1a64, Sha256, to_hex};

/// Sample memory layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Layout {
    /// Frame-major: `[f0c0, f0c1, f1c0, f1c1, …]`.
    Interleaved,
    /// Channel-major: `[c0f0, c0f1, …, c1f0, c1f1, …]`.
    Planar,
}

/// Sample format tag used in fingerprints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SampleFormat {
    I16,
    F32,
}

impl SampleFormat {
    fn tag(self) -> u8 {
        match self {
            Self::I16 => 1,
            Self::F32 => 2,
        }
    }
}

/// A PCM sample type (`i16` or `f32`).
pub trait Sample: Copy + fmt::Debug + PartialEq + private::Sealed {
    /// Format tag.
    const FORMAT: SampleFormat;
    /// Value as `f64` (native units: `i16` stays in `-32768..=32767`).
    fn to_f64(self) -> f64;
    /// Bit-level equality.
    fn bits_eq(self, other: Self) -> bool;
    /// Appends the little-endian encoding.
    fn le_bytes(self, out: &mut Vec<u8>);
}

mod private {
    pub trait Sealed {}
    impl Sealed for i16 {}
    impl Sealed for f32 {}
}

impl Sample for i16 {
    const FORMAT: SampleFormat = SampleFormat::I16;
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn bits_eq(self, other: Self) -> bool {
        self == other
    }
    fn le_bytes(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

impl Sample for f32 {
    const FORMAT: SampleFormat = SampleFormat::F32;
    fn to_f64(self) -> f64 {
        f64::from(self)
    }
    fn bits_eq(self, other: Self) -> bool {
        self.to_bits() == other.to_bits()
    }
    fn le_bytes(self, out: &mut Vec<u8>) {
        out.extend_from_slice(&self.to_le_bytes());
    }
}

/// PCM shape / comparison errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PcmError {
    /// Zero channels.
    NoChannels,
    /// Sample count is not a multiple of the channel count.
    RaggedBuffer { samples: usize, channels: usize },
    /// The two buffers differ in shape.
    ShapeMismatch { expected_channels: usize, expected_frames: usize, actual_channels: usize, actual_frames: usize },
}

impl fmt::Display for PcmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoChannels => f.write_str("pcm: zero channels"),
            Self::RaggedBuffer { samples, channels } => {
                write!(f, "pcm: {samples} samples is not a multiple of {channels} channels")
            }
            Self::ShapeMismatch { expected_channels, expected_frames, actual_channels, actual_frames } => write!(
                f,
                "pcm: shape mismatch: expected {expected_channels}ch×{expected_frames} frames, \
                 got {actual_channels}ch×{actual_frames} frames"
            ),
        }
    }
}

impl std::error::Error for PcmError {}

/// Borrowed, shape-checked PCM buffer.
#[derive(Debug, Clone, Copy)]
pub struct PcmView<'a, T: Sample> {
    data: &'a [T],
    channels: usize,
    frames: usize,
    layout: Layout,
}

impl<'a, T: Sample> PcmView<'a, T> {
    /// Wraps `data` with `channels` channels in `layout`.
    pub fn new(data: &'a [T], channels: usize, layout: Layout) -> Result<Self, PcmError> {
        if channels == 0 {
            return Err(PcmError::NoChannels);
        }
        if !data.len().is_multiple_of(channels) {
            return Err(PcmError::RaggedBuffer { samples: data.len(), channels });
        }
        Ok(Self { data, channels, frames: data.len() / channels, layout })
    }

    /// Interleaved shorthand.
    pub fn interleaved(data: &'a [T], channels: usize) -> Result<Self, PcmError> {
        Self::new(data, channels, Layout::Interleaved)
    }

    /// Planar shorthand.
    pub fn planar(data: &'a [T], channels: usize) -> Result<Self, PcmError> {
        Self::new(data, channels, Layout::Planar)
    }

    #[must_use]
    pub fn channels(&self) -> usize {
        self.channels
    }

    #[must_use]
    pub fn frames(&self) -> usize {
        self.frames
    }

    #[must_use]
    pub fn layout(&self) -> Layout {
        self.layout
    }

    /// Sample at (`frame`, `channel`). Panics when out of range (like slice indexing).
    #[must_use]
    pub fn sample(&self, frame: usize, channel: usize) -> T {
        assert!(frame < self.frames && channel < self.channels, "pcm index out of range");
        match self.layout {
            Layout::Interleaved => self.data[frame * self.channels + channel],
            Layout::Planar => self.data[channel * self.frames + frame],
        }
    }

    /// Iterates samples in canonical (interleaved, frame-major) order.
    pub fn iter_interleaved(&self) -> impl Iterator<Item = T> + '_ {
        (0..self.frames).flat_map(move |f| (0..self.channels).map(move |c| self.sample(f, c)))
    }
}

/// Location and values of a differing sample.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SampleDiff {
    pub frame: usize,
    pub channel: usize,
    pub expected: f64,
    pub actual: f64,
}

/// Result of [`compare`].
#[derive(Debug, Clone, PartialEq)]
pub struct PcmReport {
    pub format: SampleFormat,
    pub channels: usize,
    pub frames: usize,
    /// Every sample bit-identical.
    pub bit_exact: bool,
    /// Samples whose bits differ.
    pub differing_samples: usize,
    /// Max `|expected - actual|` (native units; `inf` if a NaN pairs with a non-identical value).
    pub max_abs_delta: f64,
    /// Where the max delta first occurred.
    pub max_delta_at: Option<SampleDiff>,
    /// Root-mean-square error over all samples (native units).
    pub rmse: f64,
    /// `10·log10(Σexpected² / Σ(expected-actual)²)`; `+inf` when the error energy is zero.
    pub snr_db: f64,
    /// First differing sample in frame-major order.
    pub first_divergence: Option<SampleDiff>,
}

impl PcmReport {
    /// `true` when `max_abs_delta <= tol.max_abs_delta` and `snr_db >= tol.min_snr_db`.
    #[must_use]
    pub fn within(&self, tol: &Tolerance) -> bool {
        self.bit_exact || (self.max_abs_delta <= tol.max_abs_delta && self.snr_db >= tol.min_snr_db)
    }

    /// RMSE normalised to full scale (`i16`: 32768, `f32`: 1.0).
    #[must_use]
    pub fn rmse_full_scale(&self) -> f64 {
        match self.format {
            SampleFormat::I16 => self.rmse / 32768.0,
            SampleFormat::F32 => self.rmse,
        }
    }
}

impl fmt::Display for PcmReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pcm {:?} {}ch×{}: ", self.format, self.channels, self.frames)?;
        if self.bit_exact {
            return f.write_str("bit-exact");
        }
        write!(
            f,
            "{} differing samples, max|Δ|={} rmse={:.6} snr={:.2} dB",
            self.differing_samples, self.max_abs_delta, self.rmse, self.snr_db
        )?;
        if let Some(d) = self.first_divergence {
            write!(f, ", first at frame {} ch {} ({} vs {})", d.frame, d.channel, d.expected, d.actual)?;
        }
        Ok(())
    }
}

/// Acceptance thresholds for lossy comparisons.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tolerance {
    pub max_abs_delta: f64,
    pub min_snr_db: f64,
}

impl Tolerance {
    /// Only bit-exact buffers pass.
    pub const EXACT: Self = Self { max_abs_delta: 0.0, min_snr_db: f64::INFINITY };
}

/// Compares `expected` vs `actual` sample by sample.
pub fn compare<T: Sample>(expected: &PcmView<'_, T>, actual: &PcmView<'_, T>) -> Result<PcmReport, PcmError> {
    if expected.channels != actual.channels || expected.frames != actual.frames {
        return Err(PcmError::ShapeMismatch {
            expected_channels: expected.channels,
            expected_frames: expected.frames,
            actual_channels: actual.channels,
            actual_frames: actual.frames,
        });
    }
    let mut differing = 0usize;
    let mut first = None;
    let mut max_abs = 0.0f64;
    let mut max_at = None;
    let mut sig = 0.0f64;
    let mut noise = 0.0f64;
    for frame in 0..expected.frames {
        for channel in 0..expected.channels {
            let e = expected.sample(frame, channel);
            let a = actual.sample(frame, channel);
            let (ef, af) = (e.to_f64(), a.to_f64());
            if ef.is_finite() {
                sig += ef * ef;
            }
            if e.bits_eq(a) {
                continue;
            }
            differing += 1;
            let d = SampleDiff { frame, channel, expected: ef, actual: af };
            first.get_or_insert(d);
            let delta = if ef.is_nan() || af.is_nan() { f64::INFINITY } else { (ef - af).abs() };
            noise += delta * delta;
            if max_at.is_none() || delta > max_abs {
                max_abs = delta;
                max_at = Some(d);
            }
        }
    }
    let n = expected.frames * expected.channels;
    let rmse = if n == 0 { 0.0 } else { (noise / n as f64).sqrt() };
    let snr_db = if noise == 0.0 { f64::INFINITY } else { 10.0 * (sig / noise).log10() };
    Ok(PcmReport {
        format: T::FORMAT,
        channels: expected.channels,
        frames: expected.frames,
        bit_exact: differing == 0,
        differing_samples: differing,
        max_abs_delta: max_abs,
        max_delta_at: max_at,
        rmse,
        snr_db,
        first_divergence: first,
    })
}

/// Deterministic fingerprint of a PCM stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PcmFingerprint {
    pub fnv1a64: u64,
    pub sha256: [u8; 32],
    pub frames: u64,
}

impl fmt::Display for PcmFingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "frames={} fnv1a64={:016x} sha256={}", self.frames, self.fnv1a64, to_hex(&self.sha256))
    }
}

/// Magic prefix of the canonical fingerprint stream.
pub const FINGERPRINT_MAGIC: &[u8; 8] = b"SCPCMFP1";

/// Incremental fingerprint over interleaved chunks.
///
/// Canonical stream: `"SCPCMFP1"`, `u8 format`, `u32 channels` (LE), the interleaved LE samples,
/// then `u64 frames` (LE).
#[derive(Debug, Clone)]
pub struct StreamFingerprint {
    channels: usize,
    format: SampleFormat,
    frames: u64,
    fnv: Fnv1a64,
    sha: Sha256,
    scratch: Vec<u8>,
}

impl StreamFingerprint {
    /// Starts a fingerprint for `channels`-channel samples of type `T`.
    pub fn new<T: Sample>(channels: usize) -> Result<Self, PcmError> {
        let ch = u32::try_from(channels).map_err(|_| PcmError::NoChannels)?;
        if ch == 0 {
            return Err(PcmError::NoChannels);
        }
        let mut s = Self {
            channels,
            format: T::FORMAT,
            frames: 0,
            fnv: Fnv1a64::new(),
            sha: Sha256::new(),
            scratch: Vec::new(),
        };
        let mut head = FINGERPRINT_MAGIC.to_vec();
        head.push(T::FORMAT.tag());
        head.extend_from_slice(&ch.to_le_bytes());
        s.absorb(&head);
        Ok(s)
    }

    fn absorb(&mut self, bytes: &[u8]) {
        self.fnv.update(bytes);
        self.sha.update(bytes);
    }

    /// Absorbs an interleaved chunk (length must be a multiple of the channel count).
    ///
    /// # Panics
    /// Panics if `T` differs from the type given to [`StreamFingerprint::new`].
    pub fn push_interleaved<T: Sample>(&mut self, chunk: &[T]) -> Result<(), PcmError> {
        assert_eq!(T::FORMAT, self.format, "sample type changed mid-stream");
        if !chunk.len().is_multiple_of(self.channels) {
            return Err(PcmError::RaggedBuffer { samples: chunk.len(), channels: self.channels });
        }
        let mut buf = std::mem::take(&mut self.scratch);
        buf.clear();
        for &s in chunk {
            s.le_bytes(&mut buf);
        }
        self.absorb(&buf);
        self.scratch = buf;
        self.frames += (chunk.len() / self.channels) as u64;
        Ok(())
    }

    /// Absorbs any view (converted to canonical interleaved order).
    ///
    /// # Panics
    /// Panics if `T` differs from the type given to [`StreamFingerprint::new`].
    pub fn push_view<T: Sample>(&mut self, view: &PcmView<'_, T>) -> Result<(), PcmError> {
        if view.channels != self.channels {
            return Err(PcmError::ShapeMismatch {
                expected_channels: self.channels,
                expected_frames: view.frames,
                actual_channels: view.channels,
                actual_frames: view.frames,
            });
        }
        let samples: Vec<T> = view.iter_interleaved().collect();
        self.push_interleaved(&samples)
    }

    /// Finishes the fingerprint.
    #[must_use]
    pub fn finish(mut self) -> PcmFingerprint {
        let frames = self.frames;
        self.absorb(&frames.to_le_bytes());
        PcmFingerprint { fnv1a64: self.fnv.digest(), sha256: self.sha.finalize(), frames }
    }
}

/// One-shot fingerprint of a view.
#[must_use]
pub fn fingerprint<T: Sample>(view: &PcmView<'_, T>) -> PcmFingerprint {
    let mut s = StreamFingerprint::new::<T>(view.channels).expect("view has ≥1 channel");
    s.push_view(view).expect("same channel count");
    s.finish()
}

/// Converts an interleaved buffer to planar (helper for tests / adapters).
pub fn to_planar<T: Sample>(view: &PcmView<'_, T>) -> Vec<T> {
    (0..view.channels).flat_map(|c| (0..view.frames).map(move |f| view.sample(f, c))).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine_i16(frames: usize, channels: usize) -> Vec<i16> {
        (0..frames * channels)
            .map(|i| {
                let (f, c) = (i / channels, i % channels);
                ((f as f64 * 0.05 + c as f64).sin() * 20000.0) as i16
            })
            .collect()
    }

    fn sine_f32(frames: usize, channels: usize) -> Vec<f32> {
        sine_i16(frames, channels).into_iter().map(|s| f32::from(s) / 32768.0).collect()
    }

    #[test]
    fn identical_buffers_are_bit_exact() {
        let a = sine_i16(256, 2);
        let v = PcmView::interleaved(&a, 2).unwrap();
        let r = compare(&v, &v).unwrap();
        assert!(r.bit_exact);
        assert_eq!(r.differing_samples, 0);
        assert_eq!(r.max_abs_delta, 0.0);
        assert_eq!(r.rmse, 0.0);
        assert!(r.snr_db.is_infinite() && r.snr_db > 0.0);
        assert!(r.first_divergence.is_none());
        assert!(r.within(&Tolerance::EXACT));
        assert_eq!(r.to_string(), "pcm I16 2ch×256: bit-exact");
    }

    #[test]
    fn mutation_every_single_i16_sample_is_caught() {
        let a = sine_i16(64, 3);
        let ea = PcmView::interleaved(&a, 3).unwrap();
        for i in 0..a.len() {
            let mut b = a.clone();
            b[i] = b[i].wrapping_add(1);
            let r = compare(&ea, &PcmView::interleaved(&b, 3).unwrap()).unwrap();
            assert!(!r.bit_exact);
            assert_eq!(r.differing_samples, 1);
            assert_eq!(r.max_abs_delta, 1.0);
            let d = r.first_divergence.unwrap();
            assert_eq!((d.frame, d.channel), (i / 3, i % 3));
            assert!(!r.within(&Tolerance::EXACT));
            assert_ne!(fingerprint(&ea), fingerprint(&PcmView::interleaved(&b, 3).unwrap()));
        }
    }

    #[test]
    fn mutation_one_ulp_f32_planar_is_caught() {
        let a = sine_f32(50, 2);
        let mut b = a.clone();
        b[77] = f32::from_bits(b[77].to_bits() + 1);
        let r = compare(&PcmView::planar(&a, 2).unwrap(), &PcmView::planar(&b, 2).unwrap()).unwrap();
        assert!(!r.bit_exact);
        let d = r.first_divergence.unwrap();
        assert_eq!((d.frame, d.channel), (27, 1)); // planar: index 77 = ch1, frame 27
        assert!(r.max_abs_delta > 0.0 && r.max_abs_delta < 1e-6);
        assert!(r.snr_db > 100.0);
    }

    #[test]
    fn signed_zero_and_nan_semantics() {
        let a = [0.0f32, f32::NAN];
        let same = [0.0f32, f32::NAN];
        let r = compare(&PcmView::interleaved(&a, 1).unwrap(), &PcmView::interleaved(&same, 1).unwrap()).unwrap();
        assert!(r.bit_exact, "identical NaN bits match");
        let b = [-0.0f32, f32::NAN];
        let r = compare(&PcmView::interleaved(&a, 1).unwrap(), &PcmView::interleaved(&b, 1).unwrap()).unwrap();
        assert!(!r.bit_exact, "-0.0 differs from 0.0 bitwise");
        assert_eq!(r.max_abs_delta, 0.0);
        let c = [0.0f32, 1.0];
        let r = compare(&PcmView::interleaved(&a, 1).unwrap(), &PcmView::interleaved(&c, 1).unwrap()).unwrap();
        assert!(r.max_abs_delta.is_infinite());
        assert_eq!(r.first_divergence.unwrap().frame, 1);
    }

    #[test]
    fn metrics_are_correct() {
        let a = [100i16, -100, 100, -100];
        let b = [101i16, -100, 97, -100];
        let r = compare(&PcmView::interleaved(&a, 2).unwrap(), &PcmView::interleaved(&b, 2).unwrap()).unwrap();
        assert_eq!(r.differing_samples, 2);
        assert_eq!(r.max_abs_delta, 3.0);
        let at = r.max_delta_at.unwrap();
        assert_eq!((at.frame, at.channel), (1, 0));
        assert_eq!(r.first_divergence.unwrap().frame, 0);
        // noise = 1 + 9 = 10 over 4 samples; signal = 40000.
        assert!((r.rmse - (10.0f64 / 4.0).sqrt()).abs() < 1e-12);
        assert!((r.snr_db - 10.0 * 4000.0f64.log10()).abs() < 1e-9);
        assert!((r.rmse_full_scale() - r.rmse / 32768.0).abs() < 1e-15);
        assert!(r.within(&Tolerance { max_abs_delta: 3.0, min_snr_db: 30.0 }));
        assert!(!r.within(&Tolerance { max_abs_delta: 2.0, min_snr_db: 30.0 }));
        assert!(!r.within(&Tolerance { max_abs_delta: 3.0, min_snr_db: 40.0 }));
        assert!(r.to_string().contains("first at frame 0 ch 0"));
    }

    #[test]
    fn silence_vs_noise_gives_negative_infinite_snr() {
        let a = [0i16; 4];
        let b = [0i16, 1, 0, 0];
        let r = compare(&PcmView::interleaved(&a, 1).unwrap(), &PcmView::interleaved(&b, 1).unwrap()).unwrap();
        assert!(r.snr_db.is_infinite() && r.snr_db < 0.0);
    }

    #[test]
    fn cross_layout_compare_and_fingerprint() {
        let inter = sine_i16(100, 2);
        let iv = PcmView::interleaved(&inter, 2).unwrap();
        let planar = to_planar(&iv);
        let pv = PcmView::planar(&planar, 2).unwrap();
        assert!(compare(&iv, &pv).unwrap().bit_exact);
        assert_eq!(fingerprint(&iv), fingerprint(&pv));
        assert_ne!(inter, planar);
    }

    #[test]
    fn fingerprint_is_chunking_invariant_and_shape_sensitive() {
        let a = sine_i16(300, 2);
        let whole = fingerprint(&PcmView::interleaved(&a, 2).unwrap());
        let mut s = StreamFingerprint::new::<i16>(2).unwrap();
        for chunk in a.chunks(14) {
            s.push_interleaved(chunk).unwrap();
        }
        assert_eq!(s.finish(), whole);
        assert_eq!(whole.frames, 300);
        // Same bytes, different channel count → different fingerprint.
        let mono = fingerprint(&PcmView::interleaved(&a, 1).unwrap());
        assert_ne!(mono.sha256, whole.sha256);
        assert_ne!(mono.fnv1a64, whole.fnv1a64);
        // Truncation (one frame shorter) changes the fingerprint.
        let short = fingerprint(&PcmView::interleaved(&a[..598], 2).unwrap());
        assert_ne!(short, whole);
        assert!(whole.to_string().starts_with("frames=300 fnv1a64="));
    }

    #[test]
    fn fingerprint_known_value_is_stable() {
        let a = [1i16, -2];
        let fp = fingerprint(&PcmView::interleaved(&a, 2).unwrap());
        let mut canon = b"SCPCMFP1".to_vec();
        canon.push(1);
        canon.extend_from_slice(&2u32.to_le_bytes());
        canon.extend_from_slice(&1i16.to_le_bytes());
        canon.extend_from_slice(&(-2i16).to_le_bytes());
        canon.extend_from_slice(&1u64.to_le_bytes());
        assert_eq!(fp.fnv1a64, crate::hash::fnv1a64(&canon, crate::hash::FNV64_OFFSET));
        assert_eq!(fp.sha256, crate::hash::sha256(&canon));
    }

    #[test]
    fn f32_vs_i16_fingerprints_differ() {
        let fi = fingerprint(&PcmView::interleaved(&[0i16, 0], 1).unwrap());
        let ff = fingerprint(&PcmView::interleaved(&[0.0f32], 1).unwrap());
        assert_ne!(fi.sha256, ff.sha256);
    }

    #[test]
    fn shape_errors() {
        let a = [0i16; 5];
        assert_eq!(PcmView::interleaved(&a, 0).unwrap_err(), PcmError::NoChannels);
        assert_eq!(
            PcmView::interleaved(&a, 2).unwrap_err(),
            PcmError::RaggedBuffer { samples: 5, channels: 2 }
        );
        let x = PcmView::interleaved(&a[..4], 2).unwrap();
        let y = PcmView::interleaved(&a[..4], 1).unwrap();
        assert!(matches!(compare(&x, &y), Err(PcmError::ShapeMismatch { .. })));
        let mut s = StreamFingerprint::new::<i16>(2).unwrap();
        assert!(s.push_interleaved(&a[..3]).is_err());
        assert!(s.push_view(&y).is_err());
        assert!(StreamFingerprint::new::<i16>(0).is_err());
        assert!(PcmError::NoChannels.to_string().contains("zero"));
    }

    #[test]
    fn empty_buffers() {
        let a: [i16; 0] = [];
        let v = PcmView::interleaved(&a, 2).unwrap();
        let r = compare(&v, &v).unwrap();
        assert!(r.bit_exact);
        assert_eq!(r.rmse, 0.0);
        assert_eq!(fingerprint(&v).frames, 0);
    }
}
