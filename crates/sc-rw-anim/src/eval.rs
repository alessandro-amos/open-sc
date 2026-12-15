//! Pose representation, clip sampling and world/skin matrix generation.

use crate::clip::{AnimationClip, ChannelTrack};
use crate::{Error, Result};
use sc_math::Mat4;
use sc_rw::skeleton::{Skeleton, mat4_mul};
use sc_rw::skin::{SkinMatrix, to_skin_matrix};

/// Identity quaternion.
pub const QUAT_IDENTITY: [f32; 4] = [0.0, 0.0, 0.0, 1.0];

/// Quaternion dot product.
pub fn quat_dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]
}

/// Normalize a quaternion; degenerate input yields identity.
pub fn quat_normalize(q: [f32; 4]) -> [f32; 4] {
    let n = quat_dot(q, q).sqrt();
    if !n.is_finite() || n < 1e-12 {
        return QUAT_IDENTITY;
    }
    [q[0] / n, q[1] / n, q[2] / n, q[3] / n]
}

/// Hamilton product `a * b`.
pub fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ]
}

/// Shortest-path spherical interpolation.
pub fn quat_slerp(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let mut d = quat_dot(a, b);
    let mut b = b;
    if d < 0.0 {
        d = -d;
        b = [-b[0], -b[1], -b[2], -b[3]];
    }
    if d > 0.9995 {
        let mut r = [0.0; 4];
        for i in 0..4 {
            r[i] = a[i] + (b[i] - a[i]) * t;
        }
        return quat_normalize(r);
    }
    let theta = d.clamp(-1.0, 1.0).acos();
    let s = theta.sin();
    let wa = ((1.0 - t) * theta).sin() / s;
    let wb = (t * theta).sin() / s;
    let mut r = [0.0; 4];
    for i in 0..4 {
        r[i] = a[i] * wa + b[i] * wb;
    }
    quat_normalize(r)
}

/// Linear interpolation of 3-vectors.
pub fn lerp3(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

/// Translation / rotation / scale of one bone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Transform {
    /// Translation.
    pub translation: [f32; 3],
    /// Rotation quaternion `[x, y, z, w]`.
    pub rotation: [f32; 4],
    /// Scale.
    pub scale: [f32; 3],
}

impl Transform {
    /// Identity transform.
    pub const IDENTITY: Transform = Transform {
        translation: [0.0; 3],
        rotation: QUAT_IDENTITY,
        scale: [1.0; 3],
    };

    /// Row-vector convention matrix (translation in the last row).
    pub fn to_mat4(&self) -> Mat4 {
        let [x, y, z, w] = quat_normalize(self.rotation);
        let r00 = 1.0 - 2.0 * (y * y + z * z);
        let r01 = 2.0 * (x * y - z * w);
        let r02 = 2.0 * (x * z + y * w);
        let r10 = 2.0 * (x * y + z * w);
        let r11 = 1.0 - 2.0 * (x * x + z * z);
        let r12 = 2.0 * (y * z - x * w);
        let r20 = 2.0 * (x * z - y * w);
        let r21 = 2.0 * (y * z + x * w);
        let r22 = 1.0 - 2.0 * (x * x + y * y);
        let s = self.scale;
        let t = self.translation;
        Mat4::from_array([
            [s[0] * r00, s[0] * r10, s[0] * r20, 0.0],
            [s[1] * r01, s[1] * r11, s[1] * r21, 0.0],
            [s[2] * r02, s[2] * r12, s[2] * r22, 0.0],
            [t[0], t[1], t[2], 1.0],
        ])
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Per-bone local transforms.
#[derive(Debug, Clone, PartialEq)]
pub struct Pose {
    /// Bone transforms.
    pub bones: Vec<Transform>,
}

/// Skin matrices (3x4) generated from a pose.
#[derive(Debug, Clone, PartialEq)]
pub struct PosePalette {
    /// One matrix per bone.
    pub matrices: Vec<SkinMatrix>,
}

impl PosePalette {
    /// Number of matrices.
    pub fn len(&self) -> usize {
        self.matrices.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.matrices.is_empty()
    }

    /// Little-endian byte serialization (12 floats per matrix).
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.matrices.len() * 48);
        for m in &self.matrices {
            for row in m {
                for v in row {
                    out.extend_from_slice(&v.to_le_bytes());
                }
            }
        }
        out
    }
}

/// Bone name hashes of a skeleton in bone order.
pub fn bone_hashes(skel: &Skeleton) -> Vec<u32> {
    skel.bones().iter().map(|b| b.name_hash).collect()
}

impl Pose {
    /// Identity pose with `n` bones.
    pub fn identity(n: usize) -> Self {
        Self { bones: vec![Transform::IDENTITY; n] }
    }

    /// Number of bones.
    pub fn len(&self) -> usize {
        self.bones.len()
    }

    /// True when there are no bones.
    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }

    /// Compute world matrices (`world = local * parent_world`).
    pub fn to_world_matrices(&self, skel: &Skeleton) -> Result<Vec<Mat4>> {
        if self.bones.len() != skel.len() {
            return Err(Error::BoneCountMismatch { expected: skel.len(), got: self.bones.len() });
        }
        let mut world = vec![Mat4::IDENTITY; skel.len()];
        for &i in skel.evaluation_order() {
            let local = self.bones[i].to_mat4();
            world[i] = match skel.bones()[i].parent {
                Some(p) => mat4_mul(&local, &world[p]),
                None => local,
            };
        }
        Ok(world)
    }

    /// Generate the skin palette (`inverse_bind * world`).
    pub fn skin_palette(&self, skel: &Skeleton) -> Result<PosePalette> {
        let world = self.to_world_matrices(skel)?;
        let matrices = world
            .iter()
            .zip(skel.bones())
            .map(|(w, b)| to_skin_matrix(&mat4_mul(&b.inverse_bind, w)))
            .collect();
        Ok(PosePalette { matrices })
    }
}

/// Sample a single track at a time (clamped outside the key range).
pub fn sample_track(track: &ChannelTrack, time: f32) -> Transform {
    let n = track.len();
    if n == 0 {
        return Transform::IDENTITY;
    }
    let to_tf = |i: usize| {
        let k = track.key(i);
        Transform { translation: k.translation, rotation: k.rotation, scale: k.scale }
    };
    // Number of keys with time <= `time`.
    let mut lo = 0usize;
    let mut hi = n;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if track.time(mid) <= time {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo == 0 {
        return to_tf(0);
    }
    if lo == n {
        return to_tf(n - 1);
    }
    let (a, b) = (track.key(lo - 1), track.key(lo));
    let t = (time - a.time) / (b.time - a.time);
    Transform {
        translation: lerp3(a.translation, b.translation, t),
        rotation: quat_slerp(quat_normalize(a.rotation), quat_normalize(b.rotation), t),
        scale: lerp3(a.scale, b.scale, t),
    }
}

/// Sample a clip for the given bone hashes (bones without channel stay identity).
pub fn sample_clip(clip: &AnimationClip, bone_hashes: &[u32], time: f32) -> Pose {
    let t = clip.wrap_time(time);
    let bones = bone_hashes
        .iter()
        .map(|h| match clip.channel(*h) {
            Some(tr) => sample_track(tr, t),
            None => Transform::IDENTITY,
        })
        .collect();
    Pose { bones }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::{Keyframe, LoopMode};
    use sc_math::{Mat4x3, Vec3};

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1e-4
    }

    fn rot_z(angle: f32) -> [f32; 4] {
        [0.0, 0.0, (angle / 2.0).sin(), (angle / 2.0).cos()]
    }

    fn track() -> ChannelTrack {
        let mut a = Keyframe::identity(0.0);
        let mut b = Keyframe::identity(1.0);
        let mut c = Keyframe::identity(3.0);
        a.translation = [0.0, 0.0, 0.0];
        b.translation = [10.0, 0.0, 0.0];
        c.translation = [10.0, 20.0, 0.0];
        ChannelTrack::float(vec![a, b, c]).unwrap()
    }

    fn skel() -> Skeleton {
        let off = Mat4x3::from_translation(Vec3::new(0.0, 2.0, 0.0)).to_mat4();
        Skeleton::from_bind_pose(&[("root", None, Mat4::IDENTITY), ("child", Some(0), off)])
            .unwrap()
    }

    #[test]
    fn quat_normalize_cases() {
        assert_eq!(quat_normalize([0.0; 4]), QUAT_IDENTITY);
        assert_eq!(quat_normalize([f32::NAN; 4]), QUAT_IDENTITY);
        let q = quat_normalize([0.0, 0.0, 0.0, 5.0]);
        assert_eq!(q, QUAT_IDENTITY);
    }

    #[test]
    fn quat_mul_identity() {
        let q = rot_z(0.7);
        let r = quat_mul(q, QUAT_IDENTITY);
        for i in 0..4 {
            assert!(close(r[i], q[i]));
        }
    }

    #[test]
    fn quat_mul_composes() {
        let r = quat_mul(rot_z(0.5), rot_z(0.25));
        let e = rot_z(0.75);
        for i in 0..4 {
            assert!(close(r[i], e[i]));
        }
    }

    #[test]
    fn slerp_endpoints_and_mid() {
        let a = QUAT_IDENTITY;
        let b = rot_z(1.0);
        let s0 = quat_slerp(a, b, 0.0);
        let s1 = quat_slerp(a, b, 1.0);
        let sm = quat_slerp(a, b, 0.5);
        for i in 0..4 {
            assert!(close(s0[i], a[i]));
            assert!(close(s1[i], b[i]));
            assert!(close(sm[i], rot_z(0.5)[i]));
        }
    }

    #[test]
    fn slerp_shortest_path() {
        let b = rot_z(0.4);
        let nb = [-b[0], -b[1], -b[2], -b[3]];
        let r = quat_slerp(QUAT_IDENTITY, nb, 0.5);
        assert!(close(r[2], rot_z(0.2)[2]));
    }

    #[test]
    fn slerp_close_quats_nlerp() {
        let r = quat_slerp(QUAT_IDENTITY, rot_z(0.001), 0.5);
        assert!(close(quat_dot(r, r), 1.0));
    }

    #[test]
    fn sample_track_clamps() {
        let t = track();
        assert_eq!(sample_track(&t, -5.0).translation, [0.0; 3]);
        assert_eq!(sample_track(&t, 99.0).translation, [10.0, 20.0, 0.0]);
    }

    #[test]
    fn sample_track_exact_keys() {
        let t = track();
        assert_eq!(sample_track(&t, 1.0).translation, [10.0, 0.0, 0.0]);
        assert_eq!(sample_track(&t, 0.0).translation, [0.0; 3]);
        assert_eq!(sample_track(&t, 3.0).translation, [10.0, 20.0, 0.0]);
    }

    #[test]
    fn sample_track_interpolates() {
        let t = track();
        assert!(close(sample_track(&t, 0.5).translation[0], 5.0));
        assert!(close(sample_track(&t, 2.0).translation[1], 10.0));
    }

    #[test]
    fn sample_track_slerps() {
        let mut a = Keyframe::identity(0.0);
        let mut b = Keyframe::identity(1.0);
        a.rotation = QUAT_IDENTITY;
        b.rotation = rot_z(1.0);
        let t = ChannelTrack::float(vec![a, b]).unwrap();
        let s = sample_track(&t, 0.5);
        assert!(close(s.rotation[2], rot_z(0.5)[2]));
    }

    #[test]
    fn sample_track_quantized_close() {
        let mut a = Keyframe::identity(0.0);
        let mut b = Keyframe::identity(1.0);
        a.translation = [0.0, 0.0, 0.0];
        b.translation = [4.0, 0.0, 0.0];
        let t = ChannelTrack::quantized(&[a, b]).unwrap();
        assert!((sample_track(&t, 0.5).translation[0] - 2.0).abs() < 1e-2);
    }

    #[test]
    fn sample_clip_missing_channel_identity() {
        let mut c = AnimationClip::new("c", 3.0, LoopMode::Once).unwrap();
        c.set_channel(1, track()).unwrap();
        let p = sample_clip(&c, &[1, 2], 0.5);
        assert!(close(p.bones[0].translation[0], 5.0));
        assert_eq!(p.bones[1], Transform::IDENTITY);
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn sample_clip_loops() {
        let mut c = AnimationClip::new("c", 3.0, LoopMode::Loop).unwrap();
        c.set_channel(1, track()).unwrap();
        let p = sample_clip(&c, &[1], 3.5);
        assert!(close(p.bones[0].translation[0], 5.0));
    }

    #[test]
    fn to_mat4_identity() {
        let m = Transform::IDENTITY.to_mat4().to_array();
        assert_eq!(m, Mat4::IDENTITY.to_array());
    }

    #[test]
    fn to_mat4_translation_row() {
        let mut t = Transform::IDENTITY;
        t.translation = [1.0, 2.0, 3.0];
        let m = t.to_mat4().to_array();
        assert_eq!(m[3], [1.0, 2.0, 3.0, 1.0]);
    }

    #[test]
    fn to_mat4_rot_z_90_maps_x_to_y() {
        let mut t = Transform::IDENTITY;
        t.rotation = rot_z(std::f32::consts::FRAC_PI_2);
        let m = t.to_mat4().to_array();
        assert!(close(m[0][0], 0.0));
        assert!(close(m[0][1], 1.0));
    }

    #[test]
    fn to_mat4_scale() {
        let mut t = Transform::IDENTITY;
        t.scale = [2.0, 3.0, 4.0];
        let m = t.to_mat4().to_array();
        assert_eq!((m[0][0], m[1][1], m[2][2]), (2.0, 3.0, 4.0));
    }

    #[test]
    fn world_matrices_chain() {
        let s = skel();
        let mut p = Pose::identity(2);
        p.bones[0].translation = [1.0, 0.0, 0.0];
        p.bones[1].translation = [0.0, 2.0, 0.0];
        let w = p.to_world_matrices(&s).unwrap();
        assert_eq!(w[1].to_array()[3], [1.0, 2.0, 0.0, 1.0]);
    }

    #[test]
    fn world_matrices_len_mismatch() {
        let s = skel();
        assert!(matches!(
            Pose::identity(3).to_world_matrices(&s),
            Err(Error::BoneCountMismatch { expected: 2, got: 3 })
        ));
    }

    #[test]
    fn skin_palette_bind_is_identity() {
        let s = skel();
        let mut p = Pose::identity(2);
        p.bones[1].translation = [0.0, 2.0, 0.0];
        let pal = p.skin_palette(&s).unwrap();
        assert_eq!(pal.len(), 2);
        assert!(!pal.is_empty());
        for m in &pal.matrices {
            for r in 0..3 {
                for c in 0..4 {
                    let e = if r == c { 1.0 } else { 0.0 };
                    assert!(close(m[r][c], e), "{m:?}");
                }
            }
        }
        assert_eq!(pal.to_bytes().len(), 96);
    }

    #[test]
    fn bone_hashes_order() {
        let s = skel();
        let h = bone_hashes(&s);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0], sc_rw::skeleton::fnv1a32("root"));
    }

    #[test]
    fn pose_identity_empty() {
        assert!(Pose::identity(0).is_empty());
    }
}
