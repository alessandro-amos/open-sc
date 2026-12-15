//! Collision volumes, transforms and bounding boxes.

use crate::kdtree::TriangleMeshVolume;
use crate::{V3, add, cross, dot, normalize, scale, sub};
use sc_math::Mat4x3;

/// Axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Aabb {
    /// Minimum corner.
    pub min: V3,
    /// Maximum corner.
    pub max: V3,
}

impl Aabb {
    /// The empty box (identity of `merge`).
    pub const EMPTY: Self = Aabb {
        min: [f32::INFINITY; 3],
        max: [f32::NEG_INFINITY; 3],
    };

    /// True if the box contains no points.
    pub fn is_empty(&self) -> bool {
        self.min.iter().zip(self.max.iter()).any(|(a, b)| a > b)
    }
    /// Grows the box to include `p`.
    pub fn expand(&mut self, p: V3) {
        for (i, &c) in p.iter().enumerate() {
            self.min[i] = self.min[i].min(c);
            self.max[i] = self.max[i].max(c);
        }
    }
    /// Grows the box to include another box.
    pub fn merge(&mut self, o: &Aabb) {
        if o.is_empty() {
            return;
        }
        self.expand(o.min);
        self.expand(o.max);
    }
    /// Builds a box around points.
    pub fn from_points(points: &[V3]) -> Self {
        let mut b = Self::EMPTY;
        for &p in points {
            b.expand(p);
        }
        b
    }
    /// True if the boxes share any point.
    pub fn overlaps(&self, o: &Aabb) -> bool {
        if self.is_empty() || o.is_empty() {
            return false;
        }
        (0..3).all(|i| self.min[i] <= o.max[i] && o.min[i] <= self.max[i])
    }
    /// True if `p` lies inside (inclusive).
    pub fn contains(&self, p: V3) -> bool {
        (0..3).all(|i| p[i] >= self.min[i] && p[i] <= self.max[i])
    }
    /// Box center (zero for an empty box).
    pub fn center(&self) -> V3 {
        if self.is_empty() {
            return [0.0; 3];
        }
        scale(add(self.min, self.max), 0.5)
    }
    /// Half extents (zero for an empty box).
    pub fn half_extent(&self) -> V3 {
        if self.is_empty() {
            return [0.0; 3];
        }
        scale(sub(self.max, self.min), 0.5)
    }
    /// Box grown by `r` on every side.
    pub fn inflated(&self, r: f32) -> Aabb {
        if self.is_empty() {
            return *self;
        }
        Aabb {
            min: sub(self.min, [r; 3]),
            max: add(self.max, [r; 3]),
        }
    }
}

impl Default for Aabb {
    fn default() -> Self {
        Self::EMPTY
    }
}

/// Rigid-ish transform: `p' = right*x + up*y + at*z + pos`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Transform {
    /// Image of X.
    pub right: V3,
    /// Image of Y.
    pub up: V3,
    /// Image of Z.
    pub at: V3,
    /// Translation.
    pub pos: V3,
}

fn project(v: V3, axis: V3) -> f32 {
    let l = dot(axis, axis);
    if l > 0.0 { dot(v, axis) / l } else { 0.0 }
}

impl Transform {
    /// Identity transform.
    pub const IDENTITY: Self = Transform {
        right: [1.0, 0.0, 0.0],
        up: [0.0, 1.0, 0.0],
        at: [0.0, 0.0, 1.0],
        pos: [0.0; 3],
    };

    /// Pure translation.
    pub fn from_translation(pos: V3) -> Self {
        Transform { pos, ..Self::IDENTITY }
    }
    /// Rotation about Y by `angle` radians, then translation.
    pub fn rotation_y(angle: f32, pos: V3) -> Self {
        let (s, c) = angle.sin_cos();
        Transform {
            right: [c, 0.0, -s],
            up: [0.0, 1.0, 0.0],
            at: [s, 0.0, c],
            pos,
        }
    }
    /// Converts from an `sc-math` affine matrix.
    pub fn from_mat4x3(m: &Mat4x3) -> Self {
        Transform {
            right: m.right.to_array(),
            up: m.up.to_array(),
            at: m.at.to_array(),
            pos: m.pos.to_array(),
        }
    }
    /// Transforms a vector (no translation).
    pub fn apply_vector(&self, v: V3) -> V3 {
        add(
            add(scale(self.right, v[0]), scale(self.up, v[1])),
            scale(self.at, v[2]),
        )
    }
    /// Transforms a point.
    pub fn apply_point(&self, p: V3) -> V3 {
        add(self.apply_vector(p), self.pos)
    }
    /// Inverse of `apply_vector` (axes assumed orthogonal).
    pub fn inverse_vector(&self, v: V3) -> V3 {
        [project(v, self.right), project(v, self.up), project(v, self.at)]
    }
    /// Inverse of `apply_point` (axes assumed orthogonal).
    pub fn inverse_point(&self, p: V3) -> V3 {
        self.inverse_vector(sub(p, self.pos))
    }
    /// `self ∘ child`: applies `child` first, then `self`.
    pub fn compose(&self, c: &Transform) -> Transform {
        Transform {
            right: self.apply_vector(c.right),
            up: self.apply_vector(c.up),
            at: self.apply_vector(c.at),
            pos: self.apply_point(c.pos),
        }
    }
}

impl Default for Transform {
    fn default() -> Self {
        Self::IDENTITY
    }
}

/// Unit face normal of a triangle (Y axis for degenerate triangles).
pub fn triangle_normal(a: V3, b: V3, c: V3) -> V3 {
    normalize(cross(sub(b, a), sub(c, a))).unwrap_or([0.0, 1.0, 0.0])
}

/// A collision shape in its local space (capsule/cylinder axes are Y).
#[derive(Clone, Debug, PartialEq)]
pub enum Volume {
    /// Sphere at the origin.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// Capsule along Y.
    Capsule {
        /// Cap radius.
        radius: f32,
        /// Half length of the segment.
        half_height: f32,
    },
    /// Box centered at the origin.
    Box {
        /// Half extents.
        half_extents: V3,
    },
    /// Cylinder along Y.
    Cylinder {
        /// Radius.
        radius: f32,
        /// Half height.
        half_height: f32,
    },
    /// Single triangle.
    Triangle {
        /// Vertices.
        vertices: [V3; 3],
    },
    /// Triangle mesh with KD-tree.
    Mesh(TriangleMeshVolume),
    /// Group of placed volumes.
    Aggregate(Vec<Placed>),
}

/// A volume with a local transform and a collision group id.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    /// The shape.
    pub volume: Volume,
    /// Transform into the parent space.
    pub transform: Transform,
    /// Collision group id (0..32 participate in filtering).
    pub group: u32,
}

impl Placed {
    /// Creates a placed volume.
    pub fn new(volume: Volume, transform: Transform, group: u32) -> Self {
        Placed { volume, transform, group }
    }
    /// Bounding box in the parent space.
    pub fn world_bbox(&self) -> Aabb {
        self.volume.world_bbox(&self.transform)
    }
}

impl Volume {
    fn shape_bbox(&self) -> Aabb {
        let (min, max) = match self {
            Volume::Sphere { radius } => ([-radius; 3], [*radius; 3]),
            Volume::Capsule { radius, half_height } => (
                [-radius, -(half_height + radius), -radius],
                [*radius, half_height + radius, *radius],
            ),
            Volume::Box { half_extents } => (scale(*half_extents, -1.0), *half_extents),
            Volume::Cylinder { radius, half_height } => {
                ([-radius, -half_height, -radius], [*radius, *half_height, *radius])
            }
            Volume::Triangle { vertices } => return Aabb::from_points(vertices),
            Volume::Mesh(m) => return *m.bbox(),
            Volume::Aggregate(_) => return Aabb::EMPTY,
        };
        Aabb { min, max }
    }

    /// Bounding box in the volume's local space.
    pub fn local_bbox(&self) -> Aabb {
        self.world_bbox(&Transform::IDENTITY)
    }

    /// Bounding box after applying `t`.
    pub fn world_bbox(&self, t: &Transform) -> Aabb {
        if let Volume::Aggregate(children) = self {
            let mut b = Aabb::EMPTY;
            for c in children {
                b.merge(&c.volume.world_bbox(&t.compose(&c.transform)));
            }
            return b;
        }
        let l = self.shape_bbox();
        if l.is_empty() {
            return Aabb::EMPTY;
        }
        let mut b = Aabb::EMPTY;
        for i in 0..8u32 {
            let p = [
                if i & 1 == 0 { l.min[0] } else { l.max[0] },
                if i & 2 == 0 { l.min[1] } else { l.max[1] },
                if i & 4 == 0 { l.min[2] } else { l.max[2] },
            ];
            b.expand(t.apply_point(p));
        }
        b
    }

    /// Outward surface normal nearest to local point `p`.
    pub fn normal_at(&self, p: V3) -> V3 {
        let y = [0.0, 1.0, 0.0];
        match self {
            Volume::Sphere { .. } => normalize(p).unwrap_or(y),
            Volume::Box { half_extents } => {
                let mut best = 0;
                let mut bv = -1.0f32;
                for (i, &c) in p.iter().enumerate() {
                    let h = half_extents[i];
                    let r = if h > 0.0 { c.abs() / h } else { 0.0 };
                    if r > bv {
                        bv = r;
                        best = i;
                    }
                }
                let mut n = [0.0; 3];
                n[best] = if p[best] < 0.0 { -1.0 } else { 1.0 };
                n
            }
            Volume::Capsule { half_height, .. } => {
                let cy = p[1].clamp(-half_height, *half_height);
                normalize([p[0], p[1] - cy, p[2]]).unwrap_or(y)
            }
            Volume::Cylinder { radius, half_height } => {
                let radial = (p[0] * p[0] + p[2] * p[2]).sqrt();
                let rr = if *radius > 0.0 { radial / radius } else { 0.0 };
                let hr = if *half_height > 0.0 { p[1].abs() / half_height } else { 0.0 };
                if hr > rr || radial == 0.0 {
                    [0.0, if p[1] < 0.0 { -1.0 } else { 1.0 }, 0.0]
                } else {
                    normalize([p[0], 0.0, p[2]]).unwrap_or(y)
                }
            }
            Volume::Triangle { vertices } => {
                triangle_normal(vertices[0], vertices[1], vertices[2])
            }
            Volume::Mesh(m) => m.closest_triangle_normal(p),
            Volume::Aggregate(children) => {
                let mut best: Option<(f32, &Placed)> = None;
                for c in children {
                    let bb = c.world_bbox();
                    if bb.is_empty() {
                        continue;
                    }
                    let d = sub(bb.center(), p);
                    let d2 = dot(d, d);
                    if best.is_none_or(|(b, _)| d2 < b) {
                        best = Some((d2, c));
                    }
                }
                match best {
                    Some((_, c)) => {
                        let lp = c.transform.inverse_point(p);
                        let n = c.volume.normal_at(lp);
                        normalize(c.transform.apply_vector(n)).unwrap_or(y)
                    }
                    None => y,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aabb_empty_and_expand() {
        let mut b = Aabb::EMPTY;
        assert!(b.is_empty());
        assert!(Aabb::default().is_empty());
        b.expand([1.0, 2.0, 3.0]);
        assert!(!b.is_empty());
        b.expand([-1.0, 0.0, 5.0]);
        assert_eq!(b.min, [-1.0, 0.0, 3.0]);
        assert_eq!(b.max, [1.0, 2.0, 5.0]);
    }

    #[test]
    fn aabb_overlap_cases() {
        let a = Aabb::from_points(&[[0.0; 3], [2.0; 3]]);
        let b = Aabb::from_points(&[[1.0; 3], [3.0; 3]]);
        let c = Aabb::from_points(&[[5.0; 3], [6.0; 3]]);
        assert!(a.overlaps(&b));
        assert!(!a.overlaps(&c));
        assert!(!a.overlaps(&Aabb::EMPTY));
        assert!(!Aabb::EMPTY.overlaps(&Aabb::EMPTY));
    }

    #[test]
    fn aabb_merge_center_inflate() {
        let mut a = Aabb::from_points(&[[0.0; 3], [2.0; 3]]);
        a.merge(&Aabb::EMPTY);
        assert_eq!(a.center(), [1.0; 3]);
        assert_eq!(a.half_extent(), [1.0; 3]);
        let i = a.inflated(1.0);
        assert_eq!(i.min, [-1.0; 3]);
        assert!(i.contains([3.0, 3.0, 3.0]));
        assert!(!a.contains([3.0, 3.0, 3.0]));
        assert_eq!(Aabb::EMPTY.center(), [0.0; 3]);
        assert!(Aabb::EMPTY.inflated(2.0).is_empty());
    }

    #[test]
    fn transform_roundtrip() {
        let t = Transform::rotation_y(0.7, [1.0, 2.0, 3.0]);
        let p = [0.5, -1.0, 2.0];
        let q = t.inverse_point(t.apply_point(p));
        for i in 0..3 {
            assert!((p[i] - q[i]).abs() < 1e-5);
        }
    }

    #[test]
    fn transform_rotation_axes() {
        let t = Transform::rotation_y(core::f32::consts::FRAC_PI_2, [0.0; 3]);
        let v = t.apply_vector([1.0, 0.0, 0.0]);
        assert!(v[0].abs() < 1e-6 && (v[2] + 1.0).abs() < 1e-6);
    }

    #[test]
    fn transform_compose() {
        let a = Transform::from_translation([1.0, 0.0, 0.0]);
        let b = Transform::from_translation([0.0, 2.0, 0.0]);
        assert_eq!(a.compose(&b).apply_point([0.0; 3]), [1.0, 2.0, 0.0]);
        assert_eq!(Transform::default(), Transform::IDENTITY);
    }

    #[test]
    fn transform_degenerate_axis_inverse() {
        let t = Transform { right: [0.0; 3], ..Transform::IDENTITY };
        assert_eq!(t.inverse_vector([1.0, 2.0, 3.0]), [0.0, 2.0, 3.0]);
    }

    #[test]
    fn bboxes_of_shapes() {
        assert_eq!(Volume::Sphere { radius: 2.0 }.local_bbox().max, [2.0; 3]);
        let c = Volume::Capsule { radius: 1.0, half_height: 2.0 }.local_bbox();
        assert_eq!(c.max, [1.0, 3.0, 1.0]);
        let b = Volume::Box { half_extents: [1.0, 2.0, 3.0] }.local_bbox();
        assert_eq!(b.min, [-1.0, -2.0, -3.0]);
        let y = Volume::Cylinder { radius: 1.0, half_height: 2.0 }.local_bbox();
        assert_eq!(y.max, [1.0, 2.0, 1.0]);
        let t = Volume::Triangle { vertices: [[0.0; 3], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] };
        assert_eq!(t.local_bbox().max, [1.0, 1.0, 0.0]);
    }

    #[test]
    fn world_bbox_translated() {
        let v = Volume::Sphere { radius: 1.0 };
        let b = v.world_bbox(&Transform::from_translation([5.0, 0.0, 0.0]));
        assert_eq!(b.min, [4.0, -1.0, -1.0]);
    }

    #[test]
    fn aggregate_bbox() {
        let a = Volume::Aggregate(vec![
            Placed::new(Volume::Sphere { radius: 1.0 }, Transform::from_translation([3.0, 0.0, 0.0]), 0),
            Placed::new(Volume::Sphere { radius: 1.0 }, Transform::from_translation([-3.0, 0.0, 0.0]), 0),
        ]);
        let b = a.local_bbox();
        assert_eq!(b.min[0], -4.0);
        assert_eq!(b.max[0], 4.0);
        assert!(Volume::Aggregate(vec![]).local_bbox().is_empty());
    }

    #[test]
    fn normals() {
        let s = Volume::Sphere { radius: 1.0 };
        assert_eq!(s.normal_at([0.0, 0.0, 2.0]), [0.0, 0.0, 1.0]);
        assert_eq!(s.normal_at([0.0; 3]), [0.0, 1.0, 0.0]);
        let b = Volume::Box { half_extents: [1.0, 1.0, 1.0] };
        assert_eq!(b.normal_at([-1.0, 0.2, 0.3]), [-1.0, 0.0, 0.0]);
        let c = Volume::Capsule { radius: 1.0, half_height: 1.0 };
        assert_eq!(c.normal_at([1.0, 0.5, 0.0]), [1.0, 0.0, 0.0]);
        assert_eq!(c.normal_at([0.0, 3.0, 0.0]), [0.0, 1.0, 0.0]);
        let y = Volume::Cylinder { radius: 1.0, half_height: 1.0 };
        assert_eq!(y.normal_at([0.0, -1.0, 0.1]), [0.0, -1.0, 0.0]);
        assert_eq!(y.normal_at([1.0, 0.0, 0.0]), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn triangle_normal_and_degenerate() {
        let n = triangle_normal([0.0; 3], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        assert_eq!(n, [0.0, -1.0, 0.0]);
        assert_eq!(triangle_normal([0.0; 3], [0.0; 3], [0.0; 3]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn aggregate_normal_picks_nearest_child() {
        let a = Volume::Aggregate(vec![
            Placed::new(Volume::Sphere { radius: 1.0 }, Transform::from_translation([10.0, 0.0, 0.0]), 0),
            Placed::new(Volume::Sphere { radius: 1.0 }, Transform::IDENTITY, 0),
        ]);
        assert_eq!(a.normal_at([0.0, 0.0, 1.0]), [0.0, 0.0, 1.0]);
        assert_eq!(Volume::Aggregate(vec![]).normal_at([1.0; 3]), [0.0, 1.0, 0.0]);
    }

    #[test]
    fn from_mat4x3_identity() {
        let t = Transform::from_mat4x3(&Mat4x3::IDENTITY);
        assert_eq!(t, Transform::IDENTITY);
    }
}
