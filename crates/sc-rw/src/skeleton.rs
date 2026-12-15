//! Bone hierarchy, inverse bind poses and world matrix evaluation.
//!
//! Matrices follow the `sc_math` row-vector convention: a point is
//! transformed as `p * M`, and a child's world matrix is
//! `local * parent_world`.

use crate::{Error, Result};
use sc_math::Mat4;

/// 32-bit FNV-1a hash of a string.
pub fn fnv1a32(s: &str) -> u32 {
    let mut h: u32 = 0x811C_9DC5;
    for b in s.bytes() {
        h ^= u32::from(b);
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Row-vector matrix product: applying `a` first, then `b`.
pub fn mat4_mul(a: &Mat4, b: &Mat4) -> Mat4 {
    let x = a.to_array();
    let y = b.to_array();
    let out: [[f32; 4]; 4] = std::array::from_fn(|i| {
        std::array::from_fn(|j| (0..4).fold(0.0f32, |acc, k| acc + x[i][k] * y[k][j]))
    });
    Mat4::from_array(out)
}

/// A single joint.
#[derive(Debug, Clone, PartialEq)]
pub struct Bone {
    /// FNV-1a hash of the bone name.
    pub name_hash: u32,
    /// Parent bone index, `None` for roots.
    pub parent: Option<usize>,
    /// Local transform in the bind pose.
    pub local_bind: Mat4,
    /// Inverse of the bind-pose world matrix.
    pub inverse_bind: Mat4,
}

/// Joint hierarchy with a precomputed parent-before-child order.
#[derive(Debug, Clone, PartialEq)]
pub struct Skeleton {
    bones: Vec<Bone>,
    order: Vec<usize>,
}

fn depth_of(bones: &[Bone], i: usize) -> Result<usize> {
    let mut d = 0usize;
    let mut cur = i;
    while let Some(p) = bones[cur].parent {
        if p >= bones.len() {
            return Err(Error::IndexOutOfRange {
                index: p,
                len: bones.len(),
            });
        }
        d += 1;
        if d > bones.len() {
            return Err(Error::Cycle);
        }
        cur = p;
    }
    Ok(d)
}

impl Skeleton {
    /// Validate the hierarchy and build a skeleton.
    pub fn new(bones: Vec<Bone>) -> Result<Self> {
        let mut keyed = Vec::with_capacity(bones.len());
        for i in 0..bones.len() {
            keyed.push((depth_of(&bones, i)?, i));
        }
        keyed.sort_unstable();
        let order = keyed.into_iter().map(|(_, i)| i).collect();
        Ok(Self { bones, order })
    }

    /// Build from `(name, parent, local bind)` entries, computing inverse binds.
    pub fn from_bind_pose(entries: &[(&str, Option<usize>, Mat4)]) -> Result<Self> {
        let bones: Vec<Bone> = entries
            .iter()
            .map(|(n, p, m)| Bone {
                name_hash: fnv1a32(n),
                parent: *p,
                local_bind: *m,
                inverse_bind: Mat4::IDENTITY,
            })
            .collect();
        let mut sk = Self::new(bones)?;
        let world = sk.bind_world()?;
        for (b, w) in sk.bones.iter_mut().zip(world.iter()) {
            b.inverse_bind = w.inverse().ok_or(Error::SingularMatrix)?;
        }
        Ok(sk)
    }

    /// Bones in storage order.
    pub fn bones(&self) -> &[Bone] {
        &self.bones
    }

    /// Number of bones.
    pub fn len(&self) -> usize {
        self.bones.len()
    }

    /// True when there are no bones.
    pub fn is_empty(&self) -> bool {
        self.bones.is_empty()
    }

    /// Parent-before-child evaluation order.
    pub fn evaluation_order(&self) -> &[usize] {
        &self.order
    }

    /// Index of the first bone with the given name hash.
    pub fn find_by_hash(&self, hash: u32) -> Option<usize> {
        self.bones.iter().position(|b| b.name_hash == hash)
    }

    /// Index of the first bone with the given name.
    pub fn find_by_name(&self, name: &str) -> Option<usize> {
        self.find_by_hash(fnv1a32(name))
    }

    /// Compute world matrices from per-bone local transforms.
    pub fn evaluate_world(&self, locals: &[Mat4]) -> Result<Vec<Mat4>> {
        if locals.len() != self.bones.len() {
            return Err(Error::LengthMismatch {
                expected: self.bones.len(),
                got: locals.len(),
            });
        }
        let mut world = vec![Mat4::IDENTITY; self.bones.len()];
        for &i in &self.order {
            let m = match self.bones[i].parent {
                None => locals[i],
                Some(p) => mat4_mul(&locals[i], &world[p]),
            };
            world[i] = m;
        }
        Ok(world)
    }

    /// World matrices of the bind pose.
    pub fn bind_world(&self) -> Result<Vec<Mat4>> {
        let locals: Vec<Mat4> = self.bones.iter().map(|b| b.local_bind).collect();
        self.evaluate_world(&locals)
    }

    /// Inverse bind matrices in bone order.
    pub fn inverse_bind_matrices(&self) -> Vec<Mat4> {
        self.bones.iter().map(|b| b.inverse_bind).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn trans(x: f32, y: f32, z: f32) -> Mat4 {
        Mat4::from_array([
            [1.0, 0.0, 0.0, 0.0],
            [0.0, 1.0, 0.0, 0.0],
            [0.0, 0.0, 1.0, 0.0],
            [x, y, z, 1.0],
        ])
    }

    fn bone(parent: Option<usize>) -> Bone {
        Bone {
            name_hash: 0,
            parent,
            local_bind: Mat4::IDENTITY,
            inverse_bind: Mat4::IDENTITY,
        }
    }

    #[test]
    fn fnv_known_values() {
        assert_eq!(fnv1a32(""), 0x811C_9DC5);
        assert_eq!(fnv1a32("a"), 0xE40C_292C);
        assert_eq!(fnv1a32("foobar"), 0xBF9C_F968);
    }

    #[test]
    fn mat_mul_identity_and_translation() {
        let t = trans(1.0, 2.0, 3.0);
        assert_eq!(mat4_mul(&t, &Mat4::IDENTITY).to_array(), t.to_array());
        assert_eq!(mat4_mul(&Mat4::IDENTITY, &t).to_array(), t.to_array());
        let s = mat4_mul(&t, &trans(1.0, 1.0, 1.0));
        assert_eq!(s.to_array()[3], [2.0, 3.0, 4.0, 1.0]);
    }

    #[test]
    fn empty_skeleton() {
        let s = Skeleton::new(vec![]).unwrap();
        assert!(s.is_empty());
        assert!(s.evaluate_world(&[]).unwrap().is_empty());
    }

    #[test]
    fn rejects_cycle_and_self_parent() {
        assert_eq!(
            Skeleton::new(vec![bone(Some(1)), bone(Some(0))]).unwrap_err(),
            Error::Cycle
        );
        assert_eq!(Skeleton::new(vec![bone(Some(0))]).unwrap_err(), Error::Cycle);
    }

    #[test]
    fn rejects_bad_parent_index() {
        assert!(matches!(
            Skeleton::new(vec![bone(Some(5))]),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn order_is_parent_first_even_when_unsorted() {
        let s = Skeleton::new(vec![bone(Some(1)), bone(Some(2)), bone(None)]).unwrap();
        assert_eq!(s.evaluation_order(), &[2, 1, 0]);
    }

    #[test]
    fn world_accumulates_translations() {
        let s = Skeleton::new(vec![bone(None), bone(Some(0)), bone(Some(1))]).unwrap();
        let locals = vec![trans(1.0, 0.0, 0.0), trans(0.0, 2.0, 0.0), trans(0.0, 0.0, 3.0)];
        let w = s.evaluate_world(&locals).unwrap();
        assert_eq!(w[2].to_array()[3], [1.0, 2.0, 3.0, 1.0]);
        assert_eq!(w[1].to_array()[3], [1.0, 2.0, 0.0, 1.0]);
    }

    #[test]
    fn world_length_mismatch() {
        let s = Skeleton::new(vec![bone(None)]).unwrap();
        assert_eq!(
            s.evaluate_world(&[]).unwrap_err(),
            Error::LengthMismatch {
                expected: 1,
                got: 0
            }
        );
    }

    #[test]
    fn from_bind_pose_inverse() {
        let sk = Skeleton::from_bind_pose(&[
            ("root", None, trans(0.0, 0.0, 0.0)),
            ("child", Some(0), trans(0.0, 1.0, 0.0)),
        ])
        .unwrap();
        assert_eq!(sk.len(), 2);
        assert_eq!(sk.bones()[1].inverse_bind.to_array()[3], [0.0, -1.0, 0.0, 1.0]);
        assert_eq!(sk.find_by_name("child"), Some(1));
        assert_eq!(sk.find_by_hash(fnv1a32("root")), Some(0));
        assert_eq!(sk.find_by_name("nope"), None);
        assert_eq!(sk.inverse_bind_matrices().len(), 2);
    }

    #[test]
    fn bind_world_times_inverse_is_identity() {
        let sk = Skeleton::from_bind_pose(&[
            ("a", None, trans(1.0, 2.0, 3.0)),
            ("b", Some(0), trans(4.0, 5.0, 6.0)),
        ])
        .unwrap();
        let w = sk.bind_world().unwrap();
        for (m, b) in w.iter().zip(sk.bones()) {
            let p = mat4_mul(m, &b.inverse_bind);
            assert!(p.approx_eq(&Mat4::IDENTITY, 1e-6));
        }
    }

    #[test]
    fn singular_bind_pose_rejected() {
        let zero = Mat4::ZERO;
        assert_eq!(
            Skeleton::from_bind_pose(&[("a", None, zero)]).unwrap_err(),
            Error::SingularMatrix
        );
    }
}
