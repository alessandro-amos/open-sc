//! Animation clips, keyframes and channel tracks.

use crate::{Error, Result};
use std::collections::BTreeMap;

/// A single TRS keyframe. Rotation is a quaternion `[x, y, z, w]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Keyframe {
    /// Time in seconds.
    pub time: f32,
    /// Translation.
    pub translation: [f32; 3],
    /// Rotation quaternion.
    pub rotation: [f32; 4],
    /// Scale.
    pub scale: [f32; 3],
}

impl Keyframe {
    /// Identity keyframe at `time`.
    pub fn identity(time: f32) -> Self {
        Self {
            time,
            translation: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
        }
    }

    fn is_finite(&self) -> bool {
        self.time.is_finite()
            && self.translation.iter().all(|v| v.is_finite())
            && self.rotation.iter().all(|v| v.is_finite())
            && self.scale.iter().all(|v| v.is_finite())
    }
}

/// Quantized key: translation/scale as u16 within a range, rotation as i16.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct QuantizedKey {
    /// Quantized translation.
    pub t: [u16; 3],
    /// Quantized rotation.
    pub r: [i16; 4],
    /// Quantized scale.
    pub s: [u16; 3],
}

/// Quantized track with per-track ranges.
#[derive(Debug, Clone, PartialEq)]
pub struct QuantizedTrack {
    times: Vec<f32>,
    t_min: [f32; 3],
    t_max: [f32; 3],
    s_min: [f32; 3],
    s_max: [f32; 3],
    keys: Vec<QuantizedKey>,
}

fn quant_u16(v: f32, lo: f32, hi: f32) -> u16 {
    let range = hi - lo;
    if range <= 0.0 {
        return 0;
    }
    (((v - lo) / range) * 65535.0).round().clamp(0.0, 65535.0) as u16
}

fn dequant_u16(q: u16, lo: f32, hi: f32) -> f32 {
    lo + (f32::from(q) / 65535.0) * (hi - lo)
}

impl QuantizedTrack {
    /// Quantize a validated list of float keyframes.
    pub fn from_keyframes(frames: &[Keyframe]) -> Result<Self> {
        validate_frames(frames)?;
        let mut t_min = [f32::MAX; 3];
        let mut t_max = [f32::MIN; 3];
        let mut s_min = [f32::MAX; 3];
        let mut s_max = [f32::MIN; 3];
        for k in frames {
            for i in 0..3 {
                t_min[i] = t_min[i].min(k.translation[i]);
                t_max[i] = t_max[i].max(k.translation[i]);
                s_min[i] = s_min[i].min(k.scale[i]);
                s_max[i] = s_max[i].max(k.scale[i]);
            }
        }
        let keys = frames
            .iter()
            .map(|k| {
                let q = crate::eval::quat_normalize(k.rotation);
                let mut qt = [0u16; 3];
                let mut qs = [0u16; 3];
                for i in 0..3 {
                    qt[i] = quant_u16(k.translation[i], t_min[i], t_max[i]);
                    qs[i] = quant_u16(k.scale[i], s_min[i], s_max[i]);
                }
                let mut r = [0i16; 4];
                for (o, c) in r.iter_mut().zip(q) {
                    *o = (c * 32767.0).round().clamp(-32767.0, 32767.0) as i16;
                }
                QuantizedKey { t: qt, r, s: qs }
            })
            .collect();
        Ok(Self {
            times: frames.iter().map(|k| k.time).collect(),
            t_min,
            t_max,
            s_min,
            s_max,
            keys,
        })
    }

    /// Number of keys.
    pub fn len(&self) -> usize {
        self.keys.len()
    }

    /// True when there are no keys.
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }

    /// Dequantize key `i`.
    pub fn key(&self, i: usize) -> Keyframe {
        let k = self.keys[i];
        let mut translation = [0.0; 3];
        let mut scale = [0.0; 3];
        for j in 0..3 {
            translation[j] = dequant_u16(k.t[j], self.t_min[j], self.t_max[j]);
            scale[j] = dequant_u16(k.s[j], self.s_min[j], self.s_max[j]);
        }
        let mut rotation = [0.0; 4];
        for (o, c) in rotation.iter_mut().zip(k.r) {
            *o = f32::from(c) / 32767.0;
        }
        Keyframe {
            time: self.times[i],
            translation,
            rotation: crate::eval::quat_normalize(rotation),
            scale,
        }
    }
}

fn validate_frames(frames: &[Keyframe]) -> Result<()> {
    if frames.is_empty() {
        return Err(Error::EmptyTrack);
    }
    if frames.iter().any(|k| !k.is_finite()) {
        return Err(Error::NonFinite);
    }
    if frames.windows(2).any(|w| w[1].time <= w[0].time) {
        return Err(Error::UnsortedTimes);
    }
    Ok(())
}

/// A per-bone channel, stored as floats or quantized.
#[derive(Debug, Clone, PartialEq)]
pub enum ChannelTrack {
    /// Full precision keyframes.
    Float(Vec<Keyframe>),
    /// Quantized keyframes.
    Quantized(QuantizedTrack),
}

impl ChannelTrack {
    /// Build a validated float track.
    pub fn float(frames: Vec<Keyframe>) -> Result<Self> {
        validate_frames(&frames)?;
        Ok(Self::Float(frames))
    }

    /// Build a validated quantized track.
    pub fn quantized(frames: &[Keyframe]) -> Result<Self> {
        Ok(Self::Quantized(QuantizedTrack::from_keyframes(frames)?))
    }

    /// Number of keyframes.
    pub fn len(&self) -> usize {
        match self {
            Self::Float(v) => v.len(),
            Self::Quantized(q) => q.len(),
        }
    }

    /// True when there are no keyframes.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Time of key `i`.
    pub fn time(&self, i: usize) -> f32 {
        match self {
            Self::Float(v) => v[i].time,
            Self::Quantized(q) => q.times[i],
        }
    }

    /// Key `i` (dequantized if needed).
    pub fn key(&self, i: usize) -> Keyframe {
        match self {
            Self::Float(v) => v[i],
            Self::Quantized(q) => q.key(i),
        }
    }
}

/// Looping behaviour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LoopMode {
    /// Clamp at the ends.
    Once,
    /// Wrap around.
    Loop,
    /// Bounce back and forth.
    PingPong,
}

/// A named event at a clip time.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EventMarker {
    /// Time in seconds.
    pub time: f32,
    /// Event id.
    pub id: u32,
}

/// An animation clip keyed by bone name hash.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationClip {
    /// Clip name.
    pub name: String,
    duration: f32,
    /// Loop mode.
    pub loop_mode: LoopMode,
    events: Vec<EventMarker>,
    channels: BTreeMap<u32, ChannelTrack>,
}

impl AnimationClip {
    /// Create an empty clip; `duration` must be finite and positive.
    pub fn new(name: &str, duration: f32, loop_mode: LoopMode) -> Result<Self> {
        if !duration.is_finite() || duration <= 0.0 {
            return Err(Error::InvalidDuration);
        }
        Ok(Self {
            name: name.to_string(),
            duration,
            loop_mode,
            events: Vec::new(),
            channels: BTreeMap::new(),
        })
    }

    /// Clip duration in seconds.
    pub fn duration(&self) -> f32 {
        self.duration
    }

    /// Set the channel for a bone hash (replaces any previous).
    pub fn set_channel(&mut self, bone_hash: u32, track: ChannelTrack) -> Result<()> {
        if track.is_empty() {
            return Err(Error::EmptyTrack);
        }
        self.channels.insert(bone_hash, track);
        Ok(())
    }

    /// Channel for a bone hash.
    pub fn channel(&self, bone_hash: u32) -> Option<&ChannelTrack> {
        self.channels.get(&bone_hash)
    }

    /// Number of channels.
    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    /// Add an event marker, kept sorted by time.
    pub fn add_event(&mut self, time: f32, id: u32) -> Result<()> {
        if !time.is_finite() {
            return Err(Error::NonFinite);
        }
        let pos = self.events.partition_point(|e| e.time <= time);
        self.events.insert(pos, EventMarker { time, id });
        Ok(())
    }

    /// All events.
    pub fn events(&self) -> &[EventMarker] {
        &self.events
    }

    /// Events with `from < time <= to`.
    pub fn events_in_range(&self, from: f32, to: f32) -> Vec<EventMarker> {
        self.events
            .iter()
            .copied()
            .filter(|e| e.time > from && e.time <= to)
            .collect()
    }

    /// Map an unbounded time into `[0, duration]` according to the loop mode.
    pub fn wrap_time(&self, t: f32) -> f32 {
        let d = self.duration;
        if !t.is_finite() {
            return 0.0;
        }
        match self.loop_mode {
            LoopMode::Once => t.clamp(0.0, d),
            LoopMode::Loop => t.rem_euclid(d),
            LoopMode::PingPong => {
                let m = t.rem_euclid(2.0 * d);
                if m > d { 2.0 * d - m } else { m }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kf(t: f32, x: f32) -> Keyframe {
        let mut k = Keyframe::identity(t);
        k.translation = [x, 0.0, 0.0];
        k
    }

    #[test]
    fn identity_key() {
        let k = Keyframe::identity(1.0);
        assert_eq!(k.rotation, [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn float_track_valid() {
        let t = ChannelTrack::float(vec![kf(0.0, 0.0), kf(1.0, 1.0)]).unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(t.time(1), 1.0);
        assert!(!t.is_empty());
    }

    #[test]
    fn float_track_empty() {
        assert_eq!(ChannelTrack::float(vec![]), Err(Error::EmptyTrack));
    }

    #[test]
    fn float_track_unsorted() {
        assert_eq!(
            ChannelTrack::float(vec![kf(1.0, 0.0), kf(1.0, 1.0)]),
            Err(Error::UnsortedTimes)
        );
    }

    #[test]
    fn float_track_nan() {
        assert_eq!(ChannelTrack::float(vec![kf(f32::NAN, 0.0)]), Err(Error::NonFinite));
    }

    #[test]
    fn quantized_roundtrip() {
        let frames = vec![kf(0.0, -2.0), kf(0.5, 3.0), kf(1.0, 10.0)];
        let q = ChannelTrack::quantized(&frames).unwrap();
        assert_eq!(q.len(), 3);
        for (i, f) in frames.iter().enumerate() {
            let k = q.key(i);
            assert!((k.translation[0] - f.translation[0]).abs() < 1e-3);
            assert!((k.rotation[3] - 1.0).abs() < 1e-3);
            assert!((k.scale[0] - 1.0).abs() < 1e-4);
            assert_eq!(k.time, f.time);
        }
    }

    #[test]
    fn quantized_constant_range() {
        let q = QuantizedTrack::from_keyframes(&[kf(0.0, 5.0)]).unwrap();
        assert!(!q.is_empty());
        assert_eq!(q.key(0).translation[0], 5.0);
    }

    #[test]
    fn quantized_rejects_empty() {
        assert_eq!(ChannelTrack::quantized(&[]), Err(Error::EmptyTrack));
    }

    #[test]
    fn clip_invalid_duration() {
        assert!(AnimationClip::new("a", 0.0, LoopMode::Once).is_err());
        assert!(AnimationClip::new("a", f32::NAN, LoopMode::Once).is_err());
        assert!(AnimationClip::new("a", -1.0, LoopMode::Once).is_err());
    }

    #[test]
    fn clip_channels() {
        let mut c = AnimationClip::new("a", 1.0, LoopMode::Once).unwrap();
        c.set_channel(7, ChannelTrack::float(vec![kf(0.0, 0.0)]).unwrap()).unwrap();
        assert_eq!(c.channel_count(), 1);
        assert!(c.channel(7).is_some());
        assert!(c.channel(8).is_none());
        assert_eq!(c.duration(), 1.0);
    }

    #[test]
    fn clip_rejects_empty_channel() {
        let mut c = AnimationClip::new("a", 1.0, LoopMode::Once).unwrap();
        assert!(c.set_channel(1, ChannelTrack::Float(vec![])).is_err());
    }

    #[test]
    fn events_sorted_and_range() {
        let mut c = AnimationClip::new("a", 2.0, LoopMode::Once).unwrap();
        c.add_event(1.0, 2).unwrap();
        c.add_event(0.5, 1).unwrap();
        c.add_event(1.5, 3).unwrap();
        let ids: Vec<u32> = c.events().iter().map(|e| e.id).collect();
        assert_eq!(ids, vec![1, 2, 3]);
        let r = c.events_in_range(0.5, 1.5);
        assert_eq!(r.len(), 2);
        assert_eq!(r[0].id, 2);
        assert!(c.add_event(f32::INFINITY, 9).is_err());
    }

    #[test]
    fn wrap_once() {
        let c = AnimationClip::new("a", 2.0, LoopMode::Once).unwrap();
        assert_eq!(c.wrap_time(-1.0), 0.0);
        assert_eq!(c.wrap_time(5.0), 2.0);
        assert_eq!(c.wrap_time(1.0), 1.0);
    }

    #[test]
    fn wrap_loop() {
        let c = AnimationClip::new("a", 2.0, LoopMode::Loop).unwrap();
        assert_eq!(c.wrap_time(2.5), 0.5);
        assert_eq!(c.wrap_time(-0.5), 1.5);
        assert_eq!(c.wrap_time(f32::NAN), 0.0);
    }

    #[test]
    fn wrap_pingpong() {
        let c = AnimationClip::new("a", 2.0, LoopMode::PingPong).unwrap();
        assert_eq!(c.wrap_time(2.5), 1.5);
        assert_eq!(c.wrap_time(4.5), 0.5);
        assert_eq!(c.wrap_time(1.0), 1.0);
    }
}
