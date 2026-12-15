//! Pose blending, blend trees and a simple state machine.

use crate::clip::AnimationClip;
use crate::eval::{Pose, Transform, lerp3, quat_mul, quat_normalize, quat_slerp, sample_clip};
use crate::{Error, Result, eval::QUAT_IDENTITY};

fn check_len(a: &Pose, b: &Pose) -> Result<()> {
    if a.len() != b.len() {
        return Err(Error::BoneCountMismatch { expected: a.len(), got: b.len() });
    }
    Ok(())
}

fn clamp01(w: f32) -> f32 {
    if w.is_nan() { 0.0 } else { w.clamp(0.0, 1.0) }
}

fn blend_tf(a: &Transform, b: &Transform, w: f32) -> Transform {
    Transform {
        translation: lerp3(a.translation, b.translation, w),
        rotation: quat_slerp(quat_normalize(a.rotation), quat_normalize(b.rotation), w),
        scale: lerp3(a.scale, b.scale, w),
    }
}

/// Blend two poses: `weight` 0 gives `a`, 1 gives `b`.
pub fn blend_poses(a: &Pose, b: &Pose, weight: f32) -> Result<Pose> {
    check_len(a, b)?;
    let w = clamp01(weight);
    Ok(Pose { bones: a.bones.iter().zip(&b.bones).map(|(x, y)| blend_tf(x, y, w)).collect() })
}

/// Apply `additive` (a delta from identity) on top of `base` scaled by `weight`.
pub fn additive_blend(base: &Pose, additive: &Pose, weight: f32) -> Result<Pose> {
    check_len(base, additive)?;
    let w = clamp01(weight);
    let bones = base
        .bones
        .iter()
        .zip(&additive.bones)
        .map(|(b, a)| {
            let dq = quat_slerp(QUAT_IDENTITY, quat_normalize(a.rotation), w);
            let ds = lerp3([1.0; 3], a.scale, w);
            Transform {
                translation: [
                    b.translation[0] + a.translation[0] * w,
                    b.translation[1] + a.translation[1] * w,
                    b.translation[2] + a.translation[2] * w,
                ],
                rotation: quat_normalize(quat_mul(quat_normalize(b.rotation), dq)),
                scale: [b.scale[0] * ds[0], b.scale[1] * ds[1], b.scale[2] * ds[2]],
            }
        })
        .collect();
    Ok(Pose { bones })
}

/// Blend with a per-bone weight mask.
pub fn masked_blend(a: &Pose, b: &Pose, weights: &[f32]) -> Result<Pose> {
    check_len(a, b)?;
    if weights.len() != a.len() {
        return Err(Error::BoneCountMismatch { expected: a.len(), got: weights.len() });
    }
    Ok(Pose {
        bones: a
            .bones
            .iter()
            .zip(&b.bones)
            .zip(weights)
            .map(|((x, y), w)| blend_tf(x, y, clamp01(*w)))
            .collect(),
    })
}

/// A node of a blend tree.
#[derive(Debug, Clone, PartialEq)]
pub enum BlendNode {
    /// Play a clip (index into the clip list).
    Clip {
        /// Clip index.
        clip: usize,
        /// Playback speed multiplier.
        speed: f32,
        /// Current time.
        time: f32,
    },
    /// Linear blend of two children.
    Lerp {
        /// First child.
        a: Box<BlendNode>,
        /// Second child.
        b: Box<BlendNode>,
        /// Weight toward `b`.
        weight: f32,
    },
    /// Additive layer over a base.
    Additive {
        /// Base child.
        base: Box<BlendNode>,
        /// Additive child.
        add: Box<BlendNode>,
        /// Additive weight.
        weight: f32,
    },
    /// Masked layer over a base.
    Layered {
        /// Base child.
        base: Box<BlendNode>,
        /// Layer child.
        layer: Box<BlendNode>,
        /// Per-bone weights.
        mask: Vec<f32>,
    },
    /// Timed crossfade from one child to another.
    CrossFade {
        /// Source child.
        from: Box<BlendNode>,
        /// Destination child.
        to: Box<BlendNode>,
        /// Fade duration in seconds.
        duration: f32,
        /// Elapsed fade time.
        elapsed: f32,
    },
}

impl BlendNode {
    /// Clip leaf starting at time zero.
    pub fn clip(clip: usize, speed: f32) -> Self {
        BlendNode::Clip { clip, speed, time: 0.0 }
    }

    /// Advance all clip times (and fades) by `dt` seconds.
    pub fn advance(&mut self, dt: f32) {
        match self {
            BlendNode::Clip { speed, time, .. } => *time += dt * *speed,
            BlendNode::Lerp { a, b, .. } => {
                a.advance(dt);
                b.advance(dt);
            }
            BlendNode::Additive { base, add, .. } => {
                base.advance(dt);
                add.advance(dt);
            }
            BlendNode::Layered { base, layer, .. } => {
                base.advance(dt);
                layer.advance(dt);
            }
            BlendNode::CrossFade { from, to, elapsed, .. } => {
                *elapsed += dt;
                from.advance(dt);
                to.advance(dt);
            }
        }
    }

    /// Evaluate into a pose.
    pub fn evaluate(&self, clips: &[AnimationClip], hashes: &[u32]) -> Result<Pose> {
        match self {
            BlendNode::Clip { clip, time, .. } => {
                let c = clips
                    .get(*clip)
                    .ok_or(Error::IndexOutOfRange { index: *clip, len: clips.len() })?;
                Ok(sample_clip(c, hashes, *time))
            }
            BlendNode::Lerp { a, b, weight } => {
                blend_poses(&a.evaluate(clips, hashes)?, &b.evaluate(clips, hashes)?, *weight)
            }
            BlendNode::Additive { base, add, weight } => {
                additive_blend(&base.evaluate(clips, hashes)?, &add.evaluate(clips, hashes)?, *weight)
            }
            BlendNode::Layered { base, layer, mask } => {
                masked_blend(&base.evaluate(clips, hashes)?, &layer.evaluate(clips, hashes)?, mask)
            }
            BlendNode::CrossFade { from, to, duration, elapsed } => {
                let w = fade_weight(*elapsed, *duration);
                blend_poses(&from.evaluate(clips, hashes)?, &to.evaluate(clips, hashes)?, w)
            }
        }
    }
}

fn fade_weight(elapsed: f32, duration: f32) -> f32 {
    if duration <= 0.0 || duration.is_nan() {
        1.0
    } else {
        clamp01(elapsed / duration)
    }
}

/// A blend tree with a root node.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendTree {
    /// Root node.
    pub root: BlendNode,
}

impl BlendTree {
    /// Create a tree.
    pub fn new(root: BlendNode) -> Self {
        Self { root }
    }

    /// Advance time.
    pub fn advance(&mut self, dt: f32) {
        self.root.advance(dt);
    }

    /// Evaluate the tree.
    pub fn evaluate(&self, clips: &[AnimationClip], hashes: &[u32]) -> Result<Pose> {
        self.root.evaluate(clips, hashes)
    }
}

/// A named state wrapping a blend tree.
#[derive(Debug, Clone, PartialEq)]
pub struct State {
    /// State name.
    pub name: String,
    /// Tree evaluated while in this state.
    pub tree: BlendTree,
}

/// A transition between states triggered by an id.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transition {
    /// Source state index.
    pub from: usize,
    /// Destination state index.
    pub to: usize,
    /// Trigger id.
    pub trigger: u32,
    /// Crossfade duration.
    pub duration: f32,
}

/// Deterministic animation state machine.
#[derive(Debug, Clone, PartialEq)]
pub struct StateMachine {
    states: Vec<State>,
    transitions: Vec<Transition>,
    current: usize,
    fading: Option<(usize, f32, f32)>,
}

impl StateMachine {
    /// Create with at least one state; starts in state 0.
    pub fn new(states: Vec<State>) -> Result<Self> {
        if states.is_empty() {
            return Err(Error::Graph("state machine needs at least one state"));
        }
        Ok(Self { states, transitions: Vec::new(), current: 0, fading: None })
    }

    /// Add a transition.
    pub fn add_transition(&mut self, t: Transition) -> Result<()> {
        let len = self.states.len();
        for index in [t.from, t.to] {
            if index >= len {
                return Err(Error::IndexOutOfRange { index, len });
            }
        }
        self.transitions.push(t);
        Ok(())
    }

    /// Current state index.
    pub fn current(&self) -> usize {
        self.current
    }

    /// True while a crossfade is active.
    pub fn is_transitioning(&self) -> bool {
        self.fading.is_some()
    }

    /// Fire a trigger; returns true if a transition started.
    pub fn trigger(&mut self, id: u32) -> bool {
        if self.fading.is_some() {
            return false;
        }
        let cur = self.current;
        let found = self.transitions.iter().find(|t| t.from == cur && t.trigger == id).copied();
        match found {
            Some(t) if t.duration > 0.0 => {
                self.fading = Some((t.to, 0.0, t.duration));
                true
            }
            Some(t) => {
                self.current = t.to;
                true
            }
            None => false,
        }
    }

    /// Advance time by `dt`.
    pub fn advance(&mut self, dt: f32) {
        self.states[self.current].tree.advance(dt);
        if let Some((to, elapsed, dur)) = self.fading {
            self.states[to].tree.advance(dt);
            let e = elapsed + dt;
            if e >= dur {
                self.current = to;
                self.fading = None;
            } else {
                self.fading = Some((to, e, dur));
            }
        }
    }

    /// Evaluate the current pose.
    pub fn evaluate(&self, clips: &[AnimationClip], hashes: &[u32]) -> Result<Pose> {
        let cur = self.states[self.current].tree.evaluate(clips, hashes)?;
        match self.fading {
            Some((to, e, d)) => {
                let target = self.states[to].tree.evaluate(clips, hashes)?;
                blend_poses(&cur, &target, fade_weight(e, d))
            }
            None => Ok(cur),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{ChannelTrack, Keyframe, LoopMode};

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn pose_x(xs: &[f32]) -> Pose {
        Pose {
            bones: xs
                .iter()
                .map(|x| Transform { translation: [*x, 0.0, 0.0], ..Transform::IDENTITY })
                .collect(),
        }
    }

    fn clip_const(x: f32, mode: LoopMode) -> AnimationClip {
        let mut c = AnimationClip::new("c", 1.0, mode).unwrap();
        let mut k = Keyframe::identity(0.0);
        k.translation = [x, 0.0, 0.0];
        c.set_channel(1, ChannelTrack::float(vec![k]).unwrap()).unwrap();
        c
    }

    fn clip_ramp() -> AnimationClip {
        let mut c = AnimationClip::new("r", 1.0, LoopMode::Loop).unwrap();
        let a = Keyframe::identity(0.0);
        let mut b = Keyframe::identity(1.0);
        b.translation = [10.0, 0.0, 0.0];
        c.set_channel(1, ChannelTrack::float(vec![a, b]).unwrap()).unwrap();
        c
    }

    #[test]
    fn blend_endpoints() {
        let a = pose_x(&[0.0]);
        let b = pose_x(&[10.0]);
        assert!(close(blend_poses(&a, &b, 0.0).unwrap().bones[0].translation[0], 0.0));
        assert!(close(blend_poses(&a, &b, 1.0).unwrap().bones[0].translation[0], 10.0));
        assert!(close(blend_poses(&a, &b, 0.25).unwrap().bones[0].translation[0], 2.5));
    }

    #[test]
    fn blend_clamps_and_nan() {
        let a = pose_x(&[0.0]);
        let b = pose_x(&[10.0]);
        assert!(close(blend_poses(&a, &b, 5.0).unwrap().bones[0].translation[0], 10.0));
        assert!(close(blend_poses(&a, &b, -5.0).unwrap().bones[0].translation[0], 0.0));
        assert!(close(blend_poses(&a, &b, f32::NAN).unwrap().bones[0].translation[0], 0.0));
    }

    #[test]
    fn blend_len_mismatch() {
        assert!(blend_poses(&pose_x(&[0.0]), &pose_x(&[0.0, 1.0]), 0.5).is_err());
    }

    #[test]
    fn blend_empty() {
        assert!(blend_poses(&Pose::identity(0), &Pose::identity(0), 0.5).unwrap().is_empty());
    }

    #[test]
    fn additive_translation_and_weight() {
        let base = pose_x(&[1.0]);
        let add = pose_x(&[4.0]);
        let r = additive_blend(&base, &add, 0.5).unwrap();
        assert!(close(r.bones[0].translation[0], 3.0));
        let r0 = additive_blend(&base, &add, 0.0).unwrap();
        assert!(close(r0.bones[0].translation[0], 1.0));
    }

    #[test]
    fn additive_rotation() {
        let mut add = Pose::identity(1);
        add.bones[0].rotation = [0.0, 0.0, (0.5f32).sin(), (0.5f32).cos()];
        let r = additive_blend(&Pose::identity(1), &add, 1.0).unwrap();
        assert!(close(r.bones[0].rotation[2], (0.5f32).sin()));
    }

    #[test]
    fn additive_scale() {
        let mut add = Pose::identity(1);
        add.bones[0].scale = [3.0; 3];
        let mut base = Pose::identity(1);
        base.bones[0].scale = [2.0; 3];
        let r = additive_blend(&base, &add, 1.0).unwrap();
        assert!(close(r.bones[0].scale[0], 6.0));
    }

    #[test]
    fn additive_identity_noop() {
        let base = pose_x(&[1.0, 2.0]);
        let r = additive_blend(&base, &Pose::identity(2), 1.0).unwrap();
        assert!(close(r.bones[1].translation[0], 2.0));
    }

    #[test]
    fn masked_blend_per_bone() {
        let a = pose_x(&[0.0, 0.0]);
        let b = pose_x(&[10.0, 10.0]);
        let r = masked_blend(&a, &b, &[0.0, 1.0]).unwrap();
        assert!(close(r.bones[0].translation[0], 0.0));
        assert!(close(r.bones[1].translation[0], 10.0));
    }

    #[test]
    fn masked_blend_bad_mask() {
        let a = pose_x(&[0.0, 0.0]);
        assert!(masked_blend(&a, &a, &[1.0]).is_err());
    }

    #[test]
    fn node_clip_advance() {
        let clips = vec![clip_ramp()];
        let mut n = BlendNode::clip(0, 2.0);
        n.advance(0.25);
        let p = n.evaluate(&clips, &[1]).unwrap();
        assert!(close(p.bones[0].translation[0], 5.0));
    }

    #[test]
    fn node_clip_bad_index() {
        let n = BlendNode::clip(3, 1.0);
        assert!(matches!(n.evaluate(&[], &[1]), Err(Error::IndexOutOfRange { .. })));
    }

    #[test]
    fn node_lerp() {
        let clips = vec![clip_const(0.0, LoopMode::Once), clip_const(8.0, LoopMode::Once)];
        let n = BlendNode::Lerp {
            a: Box::new(BlendNode::clip(0, 1.0)),
            b: Box::new(BlendNode::clip(1, 1.0)),
            weight: 0.5,
        };
        assert!(close(n.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 4.0));
    }

    #[test]
    fn node_additive() {
        let clips = vec![clip_const(1.0, LoopMode::Once), clip_const(2.0, LoopMode::Once)];
        let n = BlendNode::Additive {
            base: Box::new(BlendNode::clip(0, 1.0)),
            add: Box::new(BlendNode::clip(1, 1.0)),
            weight: 1.0,
        };
        assert!(close(n.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 3.0));
    }

    #[test]
    fn node_layered() {
        let clips = vec![clip_const(1.0, LoopMode::Once), clip_const(5.0, LoopMode::Once)];
        let n = BlendNode::Layered {
            base: Box::new(BlendNode::clip(0, 1.0)),
            layer: Box::new(BlendNode::clip(1, 1.0)),
            mask: vec![1.0],
        };
        assert!(close(n.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 5.0));
    }

    #[test]
    fn node_crossfade_progress() {
        let clips = vec![clip_const(0.0, LoopMode::Once), clip_const(10.0, LoopMode::Once)];
        let mut t = BlendTree::new(BlendNode::CrossFade {
            from: Box::new(BlendNode::clip(0, 1.0)),
            to: Box::new(BlendNode::clip(1, 1.0)),
            duration: 1.0,
            elapsed: 0.0,
        });
        assert!(close(t.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 0.0));
        t.advance(0.5);
        assert!(close(t.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 5.0));
        t.advance(5.0);
        assert!(close(t.evaluate(&clips, &[1]).unwrap().bones[0].translation[0], 10.0));
    }

    #[test]
    fn crossfade_zero_duration() {
        assert_eq!(fade_weight(0.0, 0.0), 1.0);
        assert_eq!(fade_weight(0.5, 1.0), 0.5);
    }

    fn machine() -> StateMachine {
        let s = |n: &str, c: usize| State {
            name: n.to_string(),
            tree: BlendTree::new(BlendNode::clip(c, 1.0)),
        };
        let mut m = StateMachine::new(vec![s("idle", 0), s("run", 1)]).unwrap();
        m.add_transition(Transition { from: 0, to: 1, trigger: 7, duration: 1.0 }).unwrap();
        m.add_transition(Transition { from: 1, to: 0, trigger: 8, duration: 0.0 }).unwrap();
        m
    }

    fn clips2() -> Vec<AnimationClip> {
        vec![clip_const(0.0, LoopMode::Once), clip_const(10.0, LoopMode::Once)]
    }

    #[test]
    fn sm_empty_rejected() {
        assert!(StateMachine::new(vec![]).is_err());
    }

    #[test]
    fn sm_bad_transition() {
        let mut m = machine();
        assert!(m.add_transition(Transition { from: 0, to: 9, trigger: 1, duration: 0.0 }).is_err());
    }

    #[test]
    fn sm_unknown_trigger() {
        let mut m = machine();
        assert!(!m.trigger(99));
        assert_eq!(m.current(), 0);
    }

    #[test]
    fn sm_fade_and_complete() {
        let mut m = machine();
        let c = clips2();
        assert!(m.trigger(7));
        assert!(m.is_transitioning());
        assert!(!m.trigger(7));
        m.advance(0.5);
        let p = m.evaluate(&c, &[1]).unwrap();
        assert!(close(p.bones[0].translation[0], 5.0));
        m.advance(0.6);
        assert!(!m.is_transitioning());
        assert_eq!(m.current(), 1);
        assert!(close(m.evaluate(&c, &[1]).unwrap().bones[0].translation[0], 10.0));
    }

    #[test]
    fn sm_instant_transition() {
        let mut m = machine();
        m.trigger(7);
        m.advance(2.0);
        assert!(m.trigger(8));
        assert_eq!(m.current(), 0);
        assert!(!m.is_transitioning());
    }

    #[test]
    fn sm_deterministic() {
        let c = clips2();
        let run = || {
            let mut m = machine();
            m.trigger(7);
            for _ in 0..3 {
                m.advance(0.1);
            }
            m.evaluate(&c, &[1]).unwrap()
        };
        assert_eq!(run(), run());
    }
}
