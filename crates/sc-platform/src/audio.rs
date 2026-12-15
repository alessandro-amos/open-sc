//! Audio format, callback, device trait and deterministic devices.

use crate::{Error, Result};
use std::collections::VecDeque;

/// PCM output format (interleaved f32).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AudioFormat {
    /// Sample rate in Hz.
    pub sample_rate: u32,
    /// Channel count.
    pub channels: u16,
    /// Frames per mix quantum.
    pub quantum_frames: u32,
}

impl Default for AudioFormat {
    fn default() -> Self {
        Self {
            sample_rate: 48_000,
            channels: 2,
            quantum_frames: 1024,
        }
    }
}

impl AudioFormat {
    /// Validates the format.
    pub fn validate(&self) -> Result<()> {
        if self.sample_rate == 0 {
            return Err(Error::InvalidFormat("sample rate is zero".into()));
        }
        if self.channels == 0 {
            return Err(Error::InvalidFormat("channel count is zero".into()));
        }
        if self.quantum_frames == 0 {
            return Err(Error::InvalidFormat("quantum is zero".into()));
        }
        Ok(())
    }

    /// Samples (all channels) in one quantum.
    pub fn samples_per_quantum(&self) -> usize {
        self.quantum_frames as usize * self.channels as usize
    }

    /// Duration of one quantum in nanoseconds.
    pub fn quantum_nanos(&self) -> u64 {
        self.quantum_frames as u64 * 1_000_000_000 / self.sample_rate.max(1) as u64
    }
}

/// Producer of audio samples.
pub trait AudioCallback: Send {
    /// Fills `out` with interleaved samples.
    fn fill(&mut self, out: &mut [f32], format: &AudioFormat);
}

/// Audio output device.
pub trait AudioDevice {
    /// Device format.
    fn format(&self) -> AudioFormat;
    /// Starts the device with a callback.
    fn start(&mut self, callback: Box<dyn AudioCallback>) -> Result<()>;
    /// Stops the device, dropping the callback.
    fn stop(&mut self);
    /// Whether the device is running.
    fn is_running(&self) -> bool;
    /// Synchronously renders `frames` frames; returns frames rendered.
    fn pump(&mut self, frames: usize) -> Result<usize>;
}

/// Renders `frames` frames in quantum-sized chunks, passing each chunk to `sink`.
fn render(
    cb: &mut dyn AudioCallback,
    format: &AudioFormat,
    frames: usize,
    mut sink: impl FnMut(&[f32]),
) {
    let mut remaining = frames;
    let ch = format.channels as usize;
    let mut buf = vec![0.0f32; format.samples_per_quantum()];
    while remaining > 0 {
        let n = remaining.min(format.quantum_frames as usize);
        let slice = &mut buf[..n * ch];
        slice.fill(0.0);
        cb.fill(slice, format);
        sink(slice);
        remaining -= n;
    }
}

/// Device that discards output.
pub struct NullAudioDevice {
    format: AudioFormat,
    callback: Option<Box<dyn AudioCallback>>,
    frames_rendered: u64,
}

impl NullAudioDevice {
    /// Creates a device with a validated format.
    pub fn new(format: AudioFormat) -> Result<Self> {
        format.validate()?;
        Ok(Self {
            format,
            callback: None,
            frames_rendered: 0,
        })
    }

    /// Total frames rendered.
    pub fn frames_rendered(&self) -> u64 {
        self.frames_rendered
    }
}

impl AudioDevice for NullAudioDevice {
    fn format(&self) -> AudioFormat {
        self.format
    }

    fn start(&mut self, callback: Box<dyn AudioCallback>) -> Result<()> {
        if self.callback.is_some() {
            return Err(Error::AlreadyRunning);
        }
        self.callback = Some(callback);
        Ok(())
    }

    fn stop(&mut self) {
        self.callback = None;
    }

    fn is_running(&self) -> bool {
        self.callback.is_some()
    }

    fn pump(&mut self, frames: usize) -> Result<usize> {
        let format = self.format;
        let cb = self.callback.as_mut().ok_or(Error::NotRunning)?;
        render(cb.as_mut(), &format, frames, |_| {});
        self.frames_rendered += frames as u64;
        Ok(frames)
    }
}

/// Device capturing output into a bounded ring buffer for tests.
pub struct RingBufferAudioDevice {
    format: AudioFormat,
    callback: Option<Box<dyn AudioCallback>>,
    capacity_samples: usize,
    ring: VecDeque<f32>,
    dropped_samples: u64,
}

impl RingBufferAudioDevice {
    /// Creates a ring device holding at most `capacity_samples` samples.
    pub fn new(format: AudioFormat, capacity_samples: usize) -> Result<Self> {
        format.validate()?;
        if capacity_samples == 0 {
            return Err(Error::InvalidFormat("zero ring capacity".into()));
        }
        Ok(Self {
            format,
            callback: None,
            capacity_samples,
            ring: VecDeque::new(),
            dropped_samples: 0,
        })
    }

    /// Samples currently buffered.
    pub fn len(&self) -> usize {
        self.ring.len()
    }

    /// Whether the ring is empty.
    pub fn is_empty(&self) -> bool {
        self.ring.is_empty()
    }

    /// Samples dropped due to overflow.
    pub fn dropped_samples(&self) -> u64 {
        self.dropped_samples
    }

    /// Removes and returns all buffered samples (oldest first).
    pub fn drain(&mut self) -> Vec<f32> {
        self.ring.drain(..).collect()
    }
}

impl AudioDevice for RingBufferAudioDevice {
    fn format(&self) -> AudioFormat {
        self.format
    }

    fn start(&mut self, callback: Box<dyn AudioCallback>) -> Result<()> {
        if self.callback.is_some() {
            return Err(Error::AlreadyRunning);
        }
        self.callback = Some(callback);
        Ok(())
    }

    fn stop(&mut self) {
        self.callback = None;
    }

    fn is_running(&self) -> bool {
        self.callback.is_some()
    }

    fn pump(&mut self, frames: usize) -> Result<usize> {
        let format = self.format;
        let cap = self.capacity_samples;
        let cb = self.callback.as_mut().ok_or(Error::NotRunning)?;
        let ring = &mut self.ring;
        let dropped = &mut self.dropped_samples;
        render(cb.as_mut(), &format, frames, |chunk| {
            for &s in chunk {
                if ring.len() == cap {
                    ring.pop_front();
                    *dropped += 1;
                }
                ring.push_back(s);
            }
        });
        Ok(frames)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Counter {
        n: f32,
    }

    impl AudioCallback for Counter {
        fn fill(&mut self, out: &mut [f32], _format: &AudioFormat) {
            for s in out.iter_mut() {
                *s = self.n;
                self.n += 1.0;
            }
        }
    }

    fn small() -> AudioFormat {
        AudioFormat {
            sample_rate: 48_000,
            channels: 2,
            quantum_frames: 4,
        }
    }

    #[test]
    fn default_format() {
        let f = AudioFormat::default();
        assert_eq!((f.sample_rate, f.channels, f.quantum_frames), (48_000, 2, 1024));
        assert_eq!(f.samples_per_quantum(), 2048);
        assert!(f.validate().is_ok());
    }

    #[test]
    fn quantum_nanos_value() {
        // 1024 / 48000 s = 21_333_333 ns (floor)
        assert_eq!(AudioFormat::default().quantum_nanos(), 21_333_333);
    }

    #[test]
    fn format_validation() {
        let f = AudioFormat { sample_rate: 0, ..Default::default() };
        assert!(f.validate().is_err());
        let f = AudioFormat { channels: 0, ..Default::default() };
        assert!(f.validate().is_err());
        let f = AudioFormat { quantum_frames: 0, ..Default::default() };
        assert!(f.validate().is_err());
    }

    #[test]
    fn null_requires_start() {
        let mut d = NullAudioDevice::new(small()).unwrap();
        assert!(!d.is_running());
        assert_eq!(d.pump(4), Err(Error::NotRunning));
    }

    #[test]
    fn null_invalid_format() {
        let mut f = small();
        f.channels = 0;
        assert!(NullAudioDevice::new(f).is_err());
    }

    #[test]
    fn null_counts_frames() {
        let mut d = NullAudioDevice::new(small()).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        assert!(d.is_running());
        assert_eq!(d.pump(10).unwrap(), 10);
        assert_eq!(d.pump(5).unwrap(), 5);
        assert_eq!(d.frames_rendered(), 15);
        assert_eq!(d.format(), small());
    }

    #[test]
    fn double_start_fails() {
        let mut d = NullAudioDevice::new(small()).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        assert_eq!(
            d.start(Box::new(Counter { n: 0.0 })),
            Err(Error::AlreadyRunning)
        );
        d.stop();
        assert!(!d.is_running());
        assert!(d.start(Box::new(Counter { n: 0.0 })).is_ok());
    }

    #[test]
    fn ring_captures_deterministically() {
        let mut d = RingBufferAudioDevice::new(small(), 1024).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        d.pump(6).unwrap();
        assert_eq!(d.len(), 12);
        let v = d.drain();
        let expected: Vec<f32> = (0..12).map(|i| i as f32).collect();
        assert_eq!(v, expected);
        assert!(d.is_empty());
    }

    #[test]
    fn ring_continues_across_pumps() {
        let mut d = RingBufferAudioDevice::new(small(), 1024).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        d.pump(1).unwrap();
        d.pump(1).unwrap();
        assert_eq!(d.drain(), vec![0.0, 1.0, 2.0, 3.0]);
    }

    #[test]
    fn ring_overflow_drops_oldest() {
        let mut d = RingBufferAudioDevice::new(small(), 4).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        d.pump(4).unwrap(); // 8 samples, cap 4
        assert_eq!(d.dropped_samples(), 4);
        assert_eq!(d.drain(), vec![4.0, 5.0, 6.0, 7.0]);
    }

    #[test]
    fn ring_zero_capacity_rejected() {
        assert!(RingBufferAudioDevice::new(small(), 0).is_err());
    }

    #[test]
    fn pump_zero_frames() {
        let mut d = RingBufferAudioDevice::new(small(), 8).unwrap();
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        assert_eq!(d.pump(0).unwrap(), 0);
        assert!(d.is_empty());
    }

    #[test]
    fn ring_not_running_errors() {
        let mut d = RingBufferAudioDevice::new(small(), 8).unwrap();
        assert_eq!(d.pump(1), Err(Error::NotRunning));
        d.start(Box::new(Counter { n: 0.0 })).unwrap();
        d.stop();
        assert_eq!(d.pump(1), Err(Error::NotRunning));
    }

    #[test]
    fn two_runs_identical() {
        let run = || {
            let mut d = RingBufferAudioDevice::new(AudioFormat::default(), 1 << 16).unwrap();
            d.start(Box::new(Counter { n: 0.5 })).unwrap();
            d.pump(3000).unwrap();
            d.drain()
        };
        assert_eq!(run(), run());
    }
}
