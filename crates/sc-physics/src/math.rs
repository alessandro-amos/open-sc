//! Deterministic linear-algebra primitives (no FMA, fixed evaluation order).

use core::ops::{Add, AddAssign, Div, Mul, Neg, Sub, SubAssign};

/// 3-component float vector.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Vec3 {
    /// X component.
    pub x: f32,
    /// Y component.
    pub y: f32,
    /// Z component.
    pub z: f32,
}

impl Vec3 {
    /// Zero vector.
    pub const ZERO: Vec3 = Vec3::new(0.0, 0.0, 0.0);
    /// Unit X.
    pub const X: Vec3 = Vec3::new(1.0, 0.0, 0.0);
    /// Unit Y.
    pub const Y: Vec3 = Vec3::new(0.0, 1.0, 0.0);
    /// Unit Z.
    pub const Z: Vec3 = Vec3::new(0.0, 0.0, 1.0);

    /// Construct from components.
    pub const fn new(x: f32, y: f32, z: f32) -> Self {
        Self { x, y, z }
    }

    /// All components equal to `v`.
    pub const fn splat(v: f32) -> Self {
        Self::new(v, v, v)
    }

    /// Component by index (0, 1, otherwise 2).
    pub fn get(self, i: usize) -> f32 {
        match i {
            0 => self.x,
            1 => self.y,
            _ => self.z,
        }
    }

    /// Set a component by index (0, 1, otherwise 2).
    pub fn set(&mut self, i: usize, v: f32) {
        match i {
            0 => self.x = v,
            1 => self.y = v,
            _ => self.z = v,
        }
    }

    /// Dot product.
    pub fn dot(self, o: Vec3) -> f32 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }

    /// Cross product.
    pub fn cross(self, o: Vec3) -> Vec3 {
        Vec3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }

    /// Squared length.
    pub fn length_sq(self) -> f32 {
        self.dot(self)
    }

    /// Length.
    pub fn length(self) -> f32 {
        self.length_sq().sqrt()
    }

    /// Unit vector, or zero when the length is negligible.
    pub fn normalized(self) -> Vec3 {
        let l = self.length();
        if l > 1.0e-12 { self / l } else { Vec3::ZERO }
    }

    /// Component-wise minimum.
    pub fn min(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x.min(o.x), self.y.min(o.y), self.z.min(o.z))
    }

    /// Component-wise maximum.
    pub fn max(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x.max(o.x), self.y.max(o.y), self.z.max(o.z))
    }

    /// Component-wise absolute value.
    pub fn abs(self) -> Vec3 {
        Vec3::new(self.x.abs(), self.y.abs(), self.z.abs())
    }

    /// Linear interpolation.
    pub fn lerp(self, o: Vec3, t: f32) -> Vec3 {
        self + (o - self) * t
    }

    /// True when all components are finite.
    pub fn is_finite(self) -> bool {
        self.x.is_finite() && self.y.is_finite() && self.z.is_finite()
    }

    /// A unit vector perpendicular to `self` (zero if `self` is zero).
    pub fn any_perpendicular(self) -> Vec3 {
        let a = self.abs();
        let axis = if a.x <= a.y && a.x <= a.z {
            Vec3::X
        } else if a.y <= a.z {
            Vec3::Y
        } else {
            Vec3::Z
        };
        self.cross(axis).normalized()
    }
}

impl Add for Vec3 {
    type Output = Vec3;
    fn add(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for Vec3 {
    type Output = Vec3;
    fn sub(self, o: Vec3) -> Vec3 {
        Vec3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Neg for Vec3 {
    type Output = Vec3;
    fn neg(self) -> Vec3 {
        Vec3::new(-self.x, -self.y, -self.z)
    }
}
impl Mul<f32> for Vec3 {
    type Output = Vec3;
    fn mul(self, r: f32) -> Vec3 {
        Vec3::new(self.x * r, self.y * r, self.z * r)
    }
}
impl Div<f32> for Vec3 {
    type Output = Vec3;
    fn div(self, r: f32) -> Vec3 {
        Vec3::new(self.x / r, self.y / r, self.z / r)
    }
}
impl AddAssign for Vec3 {
    fn add_assign(&mut self, o: Vec3) {
        *self = *self + o;
    }
}
impl SubAssign for Vec3 {
    fn sub_assign(&mut self, o: Vec3) {
        *self = *self - o;
    }
}

/// Unit quaternion (x, y, z, w).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    /// X.
    pub x: f32,
    /// Y.
    pub y: f32,
    /// Z.
    pub z: f32,
    /// W (scalar).
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Quat::IDENTITY
    }
}

impl Quat {
    /// Identity rotation.
    pub const IDENTITY: Quat = Quat {
        x: 0.0,
        y: 0.0,
        z: 0.0,
        w: 1.0,
    };

    /// Rotation of `angle` radians about `axis`.
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Quat {
        let a = axis.normalized();
        let h = angle * 0.5;
        let s = h.sin();
        Quat {
            x: a.x * s,
            y: a.y * s,
            z: a.z * s,
            w: h.cos(),
        }
    }

    /// Hamilton product `self * o`.
    pub fn mul_quat(self, o: Quat) -> Quat {
        Quat {
            x: self.w * o.x + self.x * o.w + self.y * o.z - self.z * o.y,
            y: self.w * o.y - self.x * o.z + self.y * o.w + self.z * o.x,
            z: self.w * o.z + self.x * o.y - self.y * o.x + self.z * o.w,
            w: self.w * o.w - self.x * o.x - self.y * o.y - self.z * o.z,
        }
    }

    /// Conjugate (inverse for unit quaternions).
    pub fn conjugate(self) -> Quat {
        Quat {
            x: -self.x,
            y: -self.y,
            z: -self.z,
            w: self.w,
        }
    }

    /// Normalised copy; identity if degenerate.
    pub fn normalized(self) -> Quat {
        let l = (self.x * self.x + self.y * self.y + self.z * self.z + self.w * self.w).sqrt();
        if l > 1.0e-12 {
            Quat {
                x: self.x / l,
                y: self.y / l,
                z: self.z / l,
                w: self.w / l,
            }
        } else {
            Quat::IDENTITY
        }
    }

    /// Rotate a vector.
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let q = Vec3::new(self.x, self.y, self.z);
        let t = q.cross(v) * 2.0;
        v + t * self.w + q.cross(t)
    }

    /// Rotation matrix.
    pub fn to_mat3(self) -> Mat3 {
        let (x, y, z, w) = (self.x, self.y, self.z, self.w);
        let (xx, yy, zz) = (x * x, y * y, z * z);
        let (xy, xz, yz) = (x * y, x * z, y * z);
        let (wx, wy, wz) = (w * x, w * y, w * z);
        Mat3 {
            rows: [
                Vec3::new(1.0 - 2.0 * (yy + zz), 2.0 * (xy - wz), 2.0 * (xz + wy)),
                Vec3::new(2.0 * (xy + wz), 1.0 - 2.0 * (xx + zz), 2.0 * (yz - wx)),
                Vec3::new(2.0 * (xz - wy), 2.0 * (yz + wx), 1.0 - 2.0 * (xx + yy)),
            ],
        }
    }

    /// Integrate angular velocity `omega` (world frame) over `dt`.
    pub fn integrate(self, omega: Vec3, dt: f32) -> Quat {
        let dq = Quat {
            x: omega.x,
            y: omega.y,
            z: omega.z,
            w: 0.0,
        }
        .mul_quat(self);
        let h = 0.5 * dt;
        Quat {
            x: self.x + dq.x * h,
            y: self.y + dq.y * h,
            z: self.z + dq.z * h,
            w: self.w + dq.w * h,
        }
        .normalized()
    }
}

/// 3x3 row-major matrix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3 {
    /// Rows.
    pub rows: [Vec3; 3],
}

impl Mat3 {
    /// Identity matrix.
    pub const IDENTITY: Mat3 = Mat3 {
        rows: [Vec3::X, Vec3::Y, Vec3::Z],
    };
    /// Zero matrix.
    pub const ZERO: Mat3 = Mat3 {
        rows: [Vec3::ZERO, Vec3::ZERO, Vec3::ZERO],
    };

    /// Diagonal matrix.
    pub fn from_diagonal(d: Vec3) -> Mat3 {
        Mat3 {
            rows: [
                Vec3::new(d.x, 0.0, 0.0),
                Vec3::new(0.0, d.y, 0.0),
                Vec3::new(0.0, 0.0, d.z),
            ],
        }
    }

    /// Matrix-vector product.
    pub fn mul_vec(&self, v: Vec3) -> Vec3 {
        Vec3::new(
            self.rows[0].dot(v),
            self.rows[1].dot(v),
            self.rows[2].dot(v),
        )
    }

    /// Transpose.
    pub fn transpose(&self) -> Mat3 {
        let r = &self.rows;
        Mat3 {
            rows: [
                Vec3::new(r[0].x, r[1].x, r[2].x),
                Vec3::new(r[0].y, r[1].y, r[2].y),
                Vec3::new(r[0].z, r[1].z, r[2].z),
            ],
        }
    }

    /// Matrix product `self * o`.
    pub fn mul_mat(&self, o: &Mat3) -> Mat3 {
        let t = o.transpose();
        let f = |r: Vec3| Vec3::new(r.dot(t.rows[0]), r.dot(t.rows[1]), r.dot(t.rows[2]));
        Mat3 {
            rows: [f(self.rows[0]), f(self.rows[1]), f(self.rows[2])],
        }
    }

    /// Determinant.
    pub fn determinant(&self) -> f32 {
        self.rows[0].dot(self.rows[1].cross(self.rows[2]))
    }
}

/// Rigid transform (rotation then translation).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Transform {
    /// Translation.
    pub pos: Vec3,
    /// Rotation.
    pub rot: Quat,
}

impl Transform {
    /// Identity transform.
    pub const IDENTITY: Transform = Transform {
        pos: Vec3::ZERO,
        rot: Quat::IDENTITY,
    };

    /// Construct from position and rotation.
    pub fn new(pos: Vec3, rot: Quat) -> Self {
        Self { pos, rot }
    }

    /// Pure translation.
    pub fn from_pos(pos: Vec3) -> Self {
        Self {
            pos,
            rot: Quat::IDENTITY,
        }
    }

    /// Transform a point to world space.
    pub fn apply_point(&self, p: Vec3) -> Vec3 {
        self.rot.rotate(p) + self.pos
    }

    /// Rotate a direction.
    pub fn apply_vector(&self, v: Vec3) -> Vec3 {
        self.rot.rotate(v)
    }

    /// Transform a world point to local space.
    pub fn inverse_point(&self, p: Vec3) -> Vec3 {
        self.rot.conjugate().rotate(p - self.pos)
    }

    /// Rotate a world direction into local space.
    pub fn inverse_vector(&self, v: Vec3) -> Vec3 {
        self.rot.conjugate().rotate(v)
    }

    /// Inverse transform.
    pub fn inverse(&self) -> Transform {
        let r = self.rot.conjugate();
        Transform {
            pos: -r.rotate(self.pos),
            rot: r,
        }
    }

    /// Composition `self * other` (apply `other` first).
    pub fn compose(&self, other: &Transform) -> Transform {
        Transform {
            pos: self.apply_point(other.pos),
            rot: self.rot.mul_quat(other.rot).normalized(),
        }
    }
}

/// Axis-aligned bounding box.
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Aabb {
    /// Minimum corner.
    pub min: Vec3,
    /// Maximum corner.
    pub max: Vec3,
}

impl Aabb {
    /// Construct from corners.
    pub fn new(min: Vec3, max: Vec3) -> Self {
        Self { min, max }
    }

    /// Construct from centre and half extents.
    pub fn from_center_half(c: Vec3, h: Vec3) -> Self {
        Self {
            min: c - h,
            max: c + h,
        }
    }

    /// Bounds of a point set; `None` if empty.
    pub fn from_points(points: impl IntoIterator<Item = Vec3>) -> Option<Aabb> {
        let mut it = points.into_iter();
        let first = it.next()?;
        let mut b = Aabb::new(first, first);
        for p in it {
            b.min = b.min.min(p);
            b.max = b.max.max(p);
        }
        Some(b)
    }

    /// Centre.
    pub fn center(&self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Half extents.
    pub fn half_extents(&self) -> Vec3 {
        (self.max - self.min) * 0.5
    }

    /// Union of two boxes.
    pub fn merge(&self, o: &Aabb) -> Aabb {
        Aabb::new(self.min.min(o.min), self.max.max(o.max))
    }

    /// Box grown by `m` on every side.
    pub fn expanded(&self, m: f32) -> Aabb {
        Aabb::new(self.min - Vec3::splat(m), self.max + Vec3::splat(m))
    }

    /// Point containment (inclusive).
    pub fn contains_point(&self, p: Vec3) -> bool {
        p.x >= self.min.x
            && p.x <= self.max.x
            && p.y >= self.min.y
            && p.y <= self.max.y
            && p.z >= self.min.z
            && p.z <= self.max.z
    }
}

/// Inclusive AABB overlap test.
pub fn aabb_overlap(a: &Aabb, b: &Aabb) -> bool {
    a.min.x <= b.max.x
        && a.max.x >= b.min.x
        && a.min.y <= b.max.y
        && a.max.y >= b.min.y
        && a.min.z <= b.max.z
        && a.max.z >= b.min.z
}

/// A ray `origin + t * dir`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray {
    /// Origin.
    pub origin: Vec3,
    /// Direction (need not be unit length; `t` is in units of `dir`).
    pub dir: Vec3,
}

impl Ray {
    /// Construct a ray.
    pub fn new(origin: Vec3, dir: Vec3) -> Self {
        Self { origin, dir }
    }

    /// Point at parameter `t`.
    pub fn at(&self, t: f32) -> Vec3 {
        self.origin + self.dir * t
    }
}

/// Slab ray/AABB test; returns the entry parameter in `[0, max_t]`.
pub fn ray_aabb(ray: &Ray, b: &Aabb, max_t: f32) -> Option<f32> {
    let mut tmin = 0.0f32;
    let mut tmax = max_t;
    for i in 0..3 {
        let o = ray.origin.get(i);
        let d = ray.dir.get(i);
        let lo = b.min.get(i);
        let hi = b.max.get(i);
        if d.abs() < 1.0e-12 {
            if o < lo || o > hi {
                return None;
            }
        } else {
            let inv = 1.0 / d;
            let mut t1 = (lo - o) * inv;
            let mut t2 = (hi - o) * inv;
            if t1 > t2 {
                core::mem::swap(&mut t1, &mut t2);
            }
            tmin = tmin.max(t1);
            tmax = tmax.min(t2);
            if tmin > tmax {
                return None;
            }
        }
    }
    Some(tmin)
}

/// Closest point to `p` on segment `a`-`b`.
pub fn closest_point_on_segment(p: Vec3, a: Vec3, b: Vec3) -> Vec3 {
    let ab = b - a;
    let l = ab.length_sq();
    if l <= 1.0e-20 {
        return a;
    }
    let t = ((p - a).dot(ab) / l).clamp(0.0, 1.0);
    a + ab * t
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::f32::consts::FRAC_PI_2;

    fn close(a: Vec3, b: Vec3, e: f32) -> bool {
        (a - b).length() < e
    }

    #[test]
    fn vec_basic_ops() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(4.0, 5.0, 6.0);
        assert_eq!(a + b, Vec3::new(5.0, 7.0, 9.0));
        assert_eq!(b - a, Vec3::new(3.0, 3.0, 3.0));
        assert_eq!(a.dot(b), 32.0);
        assert_eq!(-a, Vec3::new(-1.0, -2.0, -3.0));
        assert_eq!(a * 2.0, Vec3::new(2.0, 4.0, 6.0));
    }

    #[test]
    fn vec_cross_orthogonal() {
        assert_eq!(Vec3::X.cross(Vec3::Y), Vec3::Z);
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(-2.0, 0.5, 1.0);
        let c = a.cross(b);
        assert!(c.dot(a).abs() < 1e-5 && c.dot(b).abs() < 1e-5);
    }

    #[test]
    fn vec_normalize_zero() {
        assert_eq!(Vec3::ZERO.normalized(), Vec3::ZERO);
        let n = Vec3::new(3.0, 0.0, 4.0).normalized();
        assert!((n.length() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn vec_perpendicular() {
        for v in [Vec3::X, Vec3::new(1.0, 2.0, 3.0), Vec3::new(0.0, 0.0, -2.0)] {
            let p = v.any_perpendicular();
            assert!(p.dot(v).abs() < 1e-6);
            assert!((p.length() - 1.0).abs() < 1e-5);
        }
    }

    #[test]
    fn vec_get_set_finite() {
        let mut v = Vec3::ZERO;
        v.set(1, 5.0);
        assert_eq!(v.get(1), 5.0);
        assert!(v.is_finite());
        v.set(2, f32::NAN);
        assert!(!v.is_finite());
    }

    #[test]
    fn quat_rotate_z90() {
        let q = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2);
        assert!(close(q.rotate(Vec3::X), Vec3::Y, 1e-5));
    }

    #[test]
    fn quat_mat_matches_rotate() {
        let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, 3.0), 0.7);
        let v = Vec3::new(0.3, -1.0, 2.0);
        assert!(close(q.to_mat3().mul_vec(v), q.rotate(v), 1e-5));
        assert!((q.to_mat3().determinant() - 1.0).abs() < 1e-5);
    }

    #[test]
    fn quat_integrate_normalized() {
        let mut q = Quat::IDENTITY;
        for _ in 0..1000 {
            q = q.integrate(Vec3::new(1.0, 2.0, 3.0), 0.01);
        }
        let l = (q.x * q.x + q.y * q.y + q.z * q.z + q.w * q.w).sqrt();
        assert!((l - 1.0).abs() < 1e-5);
    }

    #[test]
    fn quat_conjugate_inverts() {
        let q = Quat::from_axis_angle(Vec3::Y, 1.1);
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert!(close(q.conjugate().rotate(q.rotate(v)), v, 1e-5));
    }

    #[test]
    fn mat_mul_transpose() {
        let m = Quat::from_axis_angle(Vec3::X, 0.4).to_mat3();
        let i = m.mul_mat(&m.transpose());
        for (r, e) in i.rows.iter().zip(Mat3::IDENTITY.rows.iter()) {
            assert!(close(*r, *e, 1e-5));
        }
    }

    #[test]
    fn transform_roundtrip() {
        let t = Transform::new(
            Vec3::new(1.0, 2.0, 3.0),
            Quat::from_axis_angle(Vec3::Y, 0.9),
        );
        let p = Vec3::new(-3.0, 0.5, 2.0);
        assert!(close(t.inverse_point(t.apply_point(p)), p, 1e-5));
        assert!(close(t.inverse().apply_point(t.apply_point(p)), p, 1e-5));
    }

    #[test]
    fn transform_compose() {
        let a = Transform::from_pos(Vec3::new(1.0, 0.0, 0.0));
        let b = Transform::new(Vec3::new(0.0, 1.0, 0.0), Quat::IDENTITY);
        assert!(close(
            a.compose(&b).apply_point(Vec3::ZERO),
            Vec3::new(1.0, 1.0, 0.0),
            1e-6
        ));
    }

    #[test]
    fn aabb_overlap_cases() {
        let a = Aabb::new(Vec3::ZERO, Vec3::ONE_TEST());
        let b = Aabb::new(Vec3::splat(0.5), Vec3::splat(2.0));
        let c = Aabb::new(Vec3::splat(1.5), Vec3::splat(2.0));
        assert!(aabb_overlap(&a, &b));
        assert!(!aabb_overlap(&a, &c));
        let touching = Aabb::new(Vec3::splat(1.0), Vec3::splat(2.0));
        assert!(aabb_overlap(&a, &touching));
    }

    #[test]
    fn aabb_helpers() {
        let a = Aabb::from_points([Vec3::new(1.0, 5.0, 0.0), Vec3::new(-1.0, 2.0, 3.0)]).unwrap();
        assert_eq!(a.min, Vec3::new(-1.0, 2.0, 0.0));
        assert_eq!(a.max, Vec3::new(1.0, 5.0, 3.0));
        assert!(Aabb::from_points(Vec::new()).is_none());
        assert!(a.contains_point(a.center()));
        assert!(!a.contains_point(Vec3::splat(100.0)));
        let e = a.expanded(1.0);
        assert!(aabb_overlap(&e, &a));
        assert_eq!(a.merge(&e), e);
    }

    #[test]
    fn ray_aabb_hit_miss() {
        let b = Aabb::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        let r = Ray::new(Vec3::new(-5.0, 0.0, 0.0), Vec3::X);
        assert!((ray_aabb(&r, &b, 100.0).unwrap() - 4.0).abs() < 1e-5);
        assert!(ray_aabb(&r, &b, 3.0).is_none());
        let miss = Ray::new(Vec3::new(-5.0, 3.0, 0.0), Vec3::X);
        assert!(ray_aabb(&miss, &b, 100.0).is_none());
        let inside = Ray::new(Vec3::ZERO, Vec3::X);
        assert_eq!(ray_aabb(&inside, &b, 10.0), Some(0.0));
    }

    #[test]
    fn segment_closest() {
        let a = Vec3::ZERO;
        let b = Vec3::new(2.0, 0.0, 0.0);
        assert_eq!(
            closest_point_on_segment(Vec3::new(1.0, 5.0, 0.0), a, b),
            Vec3::new(1.0, 0.0, 0.0)
        );
        assert_eq!(closest_point_on_segment(Vec3::new(-3.0, 1.0, 0.0), a, b), a);
        assert_eq!(closest_point_on_segment(Vec3::new(9.0, 1.0, 0.0), a, b), b);
        assert_eq!(closest_point_on_segment(Vec3::splat(1.0), a, a), a);
    }

    #[test]
    fn ray_at() {
        let r = Ray::new(Vec3::ZERO, Vec3::Y);
        assert_eq!(r.at(2.0), Vec3::new(0.0, 2.0, 0.0));
    }

    trait OneTest {
        #[allow(non_snake_case)]
        fn ONE_TEST() -> Vec3;
    }
    impl OneTest for Vec3 {
        fn ONE_TEST() -> Vec3 {
            Vec3::splat(1.0)
        }
    }
}
