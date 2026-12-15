//! Vector, quaternion, bounding-box and plane value types (Spark `SP::` / RenderWare
//! `rw::math::fpu::` conventions).
//!
//! All types are `#[repr(C)]` `Copy` values with the guest's memory layout (`f32` components in
//! declaration order, no padding). Each type offers two flavours of arithmetic:
//!
//! - **fast** IEEE operations through the `std::ops` traits and plain methods (`dot`, `length`,
//!   …). These use host IEEE `f32` (never FMA) but are not FTZ/DAZ aware.
//! - **deterministic** `*_x86` methods taking an [`Mxcsr`], built only from the bit-exact
//!   [`crate::fp`] scalar ops, with a fixed, documented evaluation order (left-to-right, the order
//!   a non-FMA SSE compiler emits for the C++ expression). Use these where results must match the
//!   original binary bit-for-bit.
//!
//! Conventions: `dot = ((x·x' + y·y') + z·z') + w·w'`; cross products follow the right-handed
//! formula `(y·z' − z·y', z·x' − x·z', x·y' − y·x')`; quaternions are stored `(x, y, z, w)` with
//! Hamilton multiplication; [`Plane`] stores RenderWare-style `(normal, distance)` with
//! `normal·p = distance` on the plane.

use crate::fp::{self, Mxcsr};
use std::ops::{Add, AddAssign, Div, DivAssign, Index, IndexMut, Mul, MulAssign, Neg, Sub, SubAssign};

macro_rules! impl_vector {
    ($T:ident, $n:literal, $($f:ident => $i:literal),+) => {
        impl $T {
            /// All components zero.
            pub const ZERO: Self = Self { $($f: 0.0),+ };
            /// All components one.
            pub const ONE: Self = Self { $($f: 1.0),+ };

            /// Builds a vector from its components.
            #[must_use]
            pub const fn new($($f: f32),+) -> Self {
                Self { $($f),+ }
            }

            /// Every component set to `v`.
            #[must_use]
            pub const fn splat(v: f32) -> Self {
                Self { $($f: v),+ }
            }

            /// Components as an array.
            #[must_use]
            pub const fn to_array(self) -> [f32; $n] {
                [$(self.$f),+]
            }

            /// Builds a vector from an array.
            #[must_use]
            pub const fn from_array(a: [f32; $n]) -> Self {
                Self { $($f: a[$i]),+ }
            }

            /// Raw bit patterns of the components (for bit-exact comparisons).
            #[must_use]
            pub fn to_bits(self) -> [u32; $n] {
                [$(self.$f.to_bits()),+]
            }

            /// Component-wise product.
            #[must_use]
            pub fn mul_elem(self, o: Self) -> Self {
                Self { $($f: self.$f * o.$f),+ }
            }

            /// Component-wise minimum (IEEE `f32::min`).
            #[must_use]
            pub fn min(self, o: Self) -> Self {
                Self { $($f: self.$f.min(o.$f)),+ }
            }

            /// Component-wise maximum (IEEE `f32::max`).
            #[must_use]
            pub fn max(self, o: Self) -> Self {
                Self { $($f: self.$f.max(o.$f)),+ }
            }

            /// Component-wise absolute value.
            #[must_use]
            pub fn abs(self) -> Self {
                Self { $($f: self.$f.abs()),+ }
            }

            /// Dot product, evaluated left to right.
            #[must_use]
            pub fn dot(self, o: Self) -> f32 {
                let p = [$(self.$f * o.$f),+];
                p[1..].iter().fold(p[0], |acc, &v| acc + v)
            }

            /// Squared Euclidean length.
            #[must_use]
            pub fn length_squared(self) -> f32 {
                self.dot(self)
            }

            /// Euclidean length.
            #[must_use]
            pub fn length(self) -> f32 {
                self.length_squared().sqrt()
            }

            /// Distance between two points.
            #[must_use]
            pub fn distance(self, o: Self) -> f32 {
                (self - o).length()
            }

            /// Unit vector in the same direction, or `None` for zero / non-finite length.
            #[must_use]
            pub fn normalize(self) -> Option<Self> {
                let len = self.length();
                (len > 0.0 && len.is_finite()).then(|| self * (1.0 / len))
            }

            /// [`Self::normalize`] falling back to [`Self::ZERO`].
            #[must_use]
            pub fn normalize_or_zero(self) -> Self {
                self.normalize().unwrap_or(Self::ZERO)
            }

            /// Linear interpolation `self + (o − self)·t`.
            #[must_use]
            pub fn lerp(self, o: Self, t: f32) -> Self {
                self + (o - self) * t
            }

            /// `true` if every component is finite.
            #[must_use]
            pub fn is_finite(self) -> bool {
                true $(&& self.$f.is_finite())+
            }

            /// `true` if all components differ by at most `eps`.
            #[must_use]
            pub fn approx_eq(self, o: Self, eps: f32) -> bool {
                true $(&& (self.$f - o.$f).abs() <= eps)+
            }

            // ---- deterministic x86 ----

            /// `addps`-exact component-wise sum.
            #[must_use]
            pub fn add_x86(self, o: Self, m: Mxcsr) -> Self {
                Self { $($f: fp::addss(self.$f, o.$f, m)),+ }
            }

            /// `subps`-exact component-wise difference.
            #[must_use]
            pub fn sub_x86(self, o: Self, m: Mxcsr) -> Self {
                Self { $($f: fp::subss(self.$f, o.$f, m)),+ }
            }

            /// `mulss`-exact scaling by `s`.
            #[must_use]
            pub fn scale_x86(self, s: f32, m: Mxcsr) -> Self {
                Self { $($f: fp::mulss(self.$f, s, m)),+ }
            }

            /// `mulps`-exact component-wise product.
            #[must_use]
            pub fn mul_elem_x86(self, o: Self, m: Mxcsr) -> Self {
                Self { $($f: fp::mulss(self.$f, o.$f, m)),+ }
            }

            /// `minps`-exact component-wise minimum (`b` wins on NaN / ±0 ties).
            #[must_use]
            pub fn min_x86(self, o: Self, m: Mxcsr) -> Self {
                Self { $($f: fp::minss(self.$f, o.$f, m)),+ }
            }

            /// `maxps`-exact component-wise maximum (`b` wins on NaN / ±0 ties).
            #[must_use]
            pub fn max_x86(self, o: Self, m: Mxcsr) -> Self {
                Self { $($f: fp::maxss(self.$f, o.$f, m)),+ }
            }

            /// Bit-exact dot product: `mulss` per lane, then `addss` left to right.
            #[must_use]
            pub fn dot_x86(self, o: Self, m: Mxcsr) -> f32 {
                let p = [$(fp::mulss(self.$f, o.$f, m)),+];
                p[1..].iter().fold(p[0], |acc, &v| fp::addss(acc, v, m))
            }

            /// Bit-exact length: `sqrtss(dot_x86(self, self))`.
            #[must_use]
            pub fn length_x86(self, m: Mxcsr) -> f32 {
                fp::sqrtss(self.dot_x86(self, m), m)
            }

            /// Bit-exact normalization `self · (1 / length)` (`divss` then `mulss` per lane).
            ///
            /// Returns `None` when the length is zero or not finite.
            #[must_use]
            pub fn normalize_x86(self, m: Mxcsr) -> Option<Self> {
                let len = self.length_x86(m);
                if !(len > 0.0 && len.is_finite()) {
                    return None;
                }
                let inv = fp::divss(1.0, len, m);
                Some(self.scale_x86(inv, m))
            }

            /// Fast normalization using the Rosetta-exact `rsqrtss` estimate refined by one
            /// Newton–Raphson step: `d = dot; h = 0.5·d; y = rsqrt(d); y = y·(1.5 − (h·y)·y)`.
            ///
            /// Returns `None` when `dot` is zero, denormal-as-zero or not finite.
            #[must_use]
            pub fn normalize_rsqrt_x86(self, m: Mxcsr) -> Option<Self> {
                let d = self.dot_x86(self, m);
                let y0 = fp::rsqrtss(d, m);
                if !(d > 0.0 && d.is_finite() && y0.is_finite()) {
                    return None;
                }
                let h = fp::mulss(0.5, d, m);
                let hyy = fp::mulss(fp::mulss(h, y0, m), y0, m);
                let y = fp::mulss(y0, fp::subss(1.5, hyy, m), m);
                Some(self.scale_x86(y, m))
            }

            /// Bit-exact `self + (o − self)·t`.
            #[must_use]
            pub fn lerp_x86(self, o: Self, t: f32, m: Mxcsr) -> Self {
                self.add_x86(o.sub_x86(self, m).scale_x86(t, m), m)
            }
        }

        impl Add for $T {
            type Output = Self;
            fn add(self, o: Self) -> Self {
                Self { $($f: self.$f + o.$f),+ }
            }
        }
        impl Sub for $T {
            type Output = Self;
            fn sub(self, o: Self) -> Self {
                Self { $($f: self.$f - o.$f),+ }
            }
        }
        impl Mul<f32> for $T {
            type Output = Self;
            fn mul(self, s: f32) -> Self {
                Self { $($f: self.$f * s),+ }
            }
        }
        impl Mul<$T> for f32 {
            type Output = $T;
            fn mul(self, v: $T) -> $T {
                v * self
            }
        }
        impl Div<f32> for $T {
            type Output = Self;
            fn div(self, s: f32) -> Self {
                Self { $($f: self.$f / s),+ }
            }
        }
        impl Neg for $T {
            type Output = Self;
            fn neg(self) -> Self {
                Self { $($f: -self.$f),+ }
            }
        }
        impl AddAssign for $T {
            fn add_assign(&mut self, o: Self) {
                *self = *self + o;
            }
        }
        impl SubAssign for $T {
            fn sub_assign(&mut self, o: Self) {
                *self = *self - o;
            }
        }
        impl MulAssign<f32> for $T {
            fn mul_assign(&mut self, s: f32) {
                *self = *self * s;
            }
        }
        impl DivAssign<f32> for $T {
            fn div_assign(&mut self, s: f32) {
                *self = *self / s;
            }
        }
        impl Index<usize> for $T {
            type Output = f32;
            fn index(&self, i: usize) -> &f32 {
                match i {
                    $($i => &self.$f,)+
                    _ => panic!(concat!(stringify!($T), " index {} out of range"), i),
                }
            }
        }
        impl IndexMut<usize> for $T {
            fn index_mut(&mut self, i: usize) -> &mut f32 {
                match i {
                    $($i => &mut self.$f,)+
                    _ => panic!(concat!(stringify!($T), " index {} out of range"), i),
                }
            }
        }
        impl From<[f32; $n]> for $T {
            fn from(a: [f32; $n]) -> Self {
                Self::from_array(a)
            }
        }
        impl From<$T> for [f32; $n] {
            fn from(v: $T) -> Self {
                v.to_array()
            }
        }
    };
}

/// 2-component vector (`rw::math::fpu::Vector2Template<float>`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    /// X component.
    pub x: f32,
    /// Y component.
    pub y: f32,
}

/// 3-component vector (`rw::math::fpu::Vector3Template<float>`, `cSPVector3`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec3 {
    /// X component.
    pub x: f32,
    /// Y component.
    pub y: f32,
    /// Z component.
    pub z: f32,
}

/// 4-component vector (`rw::math::fpu::Vector4Template<float>`).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec4 {
    /// X component.
    pub x: f32,
    /// Y component.
    pub y: f32,
    /// Z component.
    pub z: f32,
    /// W component.
    pub w: f32,
}

impl_vector!(Vec2, 2, x => 0, y => 1);
impl_vector!(Vec3, 3, x => 0, y => 1, z => 2);
impl_vector!(Vec4, 4, x => 0, y => 1, z => 2, w => 3);

impl Vec2 {
    /// Unit X axis.
    pub const X: Self = Self::new(1.0, 0.0);
    /// Unit Y axis.
    pub const Y: Self = Self::new(0.0, 1.0);

    /// 2D cross product (z of the 3D cross): `x·y' − y·x'`.
    #[must_use]
    pub fn perp_dot(self, o: Self) -> f32 {
        self.x * o.y - self.y * o.x
    }

    /// Counter-clockwise perpendicular `(−y, x)`.
    #[must_use]
    pub fn perp(self) -> Self {
        Self::new(-self.y, self.x)
    }

    /// Extends to 3D with the given `z`.
    #[must_use]
    pub const fn extend(self, z: f32) -> Vec3 {
        Vec3::new(self.x, self.y, z)
    }
}

impl Vec3 {
    /// Unit X axis.
    pub const X: Self = Self::new(1.0, 0.0, 0.0);
    /// Unit Y axis.
    pub const Y: Self = Self::new(0.0, 1.0, 0.0);
    /// Unit Z axis.
    pub const Z: Self = Self::new(0.0, 0.0, 1.0);

    /// Right-handed cross product.
    #[must_use]
    pub fn cross(self, o: Self) -> Self {
        Self::new(self.y * o.z - self.z * o.y, self.z * o.x - self.x * o.z, self.x * o.y - self.y * o.x)
    }

    /// Bit-exact cross product: each lane is `subss(mulss(a, b), mulss(c, d))`.
    #[must_use]
    pub fn cross_x86(self, o: Self, m: Mxcsr) -> Self {
        let f = |a, b, c, d| fp::subss(fp::mulss(a, b, m), fp::mulss(c, d, m), m);
        Self::new(f(self.y, o.z, self.z, o.y), f(self.z, o.x, self.x, o.z), f(self.x, o.y, self.y, o.x))
    }

    /// Extends to 4D with the given `w` (1 for points, 0 for directions).
    #[must_use]
    pub const fn extend(self, w: f32) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, w)
    }

    /// Drops `z`.
    #[must_use]
    pub const fn truncate(self) -> Vec2 {
        Vec2::new(self.x, self.y)
    }
}

impl Vec4 {
    /// Drops `w`.
    #[must_use]
    pub const fn truncate(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// Homogeneous divide `xyz / w`, or `None` if `w == 0`.
    #[must_use]
    pub fn project(self) -> Option<Vec3> {
        (self.w != 0.0).then(|| self.truncate() / self.w)
    }
}

// ---------------------------------------------------------------------------------------------
// Quaternion
// ---------------------------------------------------------------------------------------------

/// Rotation quaternion stored `(x, y, z, w)` (`cSPQuaternion` / RW layout), `w` = scalar part.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Quat {
    /// Vector part X.
    pub x: f32,
    /// Vector part Y.
    pub y: f32,
    /// Vector part Z.
    pub z: f32,
    /// Scalar part.
    pub w: f32,
}

impl Default for Quat {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Quat {
    /// No rotation.
    pub const IDENTITY: Self = Self::new(0.0, 0.0, 0.0, 1.0);

    /// Builds a quaternion from raw components.
    #[must_use]
    pub const fn new(x: f32, y: f32, z: f32, w: f32) -> Self {
        Self { x, y, z, w }
    }

    /// Components as a [`Vec4`] (same layout).
    #[must_use]
    pub const fn to_vec4(self) -> Vec4 {
        Vec4::new(self.x, self.y, self.z, self.w)
    }

    /// Reinterprets a [`Vec4`] as a quaternion.
    #[must_use]
    pub const fn from_vec4(v: Vec4) -> Self {
        Self::new(v.x, v.y, v.z, v.w)
    }

    /// Vector part.
    #[must_use]
    pub const fn xyz(self) -> Vec3 {
        Vec3::new(self.x, self.y, self.z)
    }

    /// Rotation of `angle` radians (counter-clockwise, right-handed) about `axis`.
    ///
    /// Returns `None` if `axis` cannot be normalized.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Option<Self> {
        let a = axis.normalize()?;
        let (s, c) = (angle * 0.5).sin_cos();
        Some(Self::new(a.x * s, a.y * s, a.z * s, c))
    }

    /// Unit axis and angle in `[0, 2π]`; the axis is `X` for (near-)identity rotations.
    #[must_use]
    pub fn to_axis_angle(self) -> (Vec3, f32) {
        let q = self.normalize().unwrap_or(Self::IDENTITY);
        let angle = 2.0 * q.w.clamp(-1.0, 1.0).acos();
        let axis = q.xyz().normalize().unwrap_or(Vec3::X);
        (axis, angle)
    }

    /// 4D dot product.
    #[must_use]
    pub fn dot(self, o: Self) -> f32 {
        self.to_vec4().dot(o.to_vec4())
    }

    /// Norm.
    #[must_use]
    pub fn length(self) -> f32 {
        self.to_vec4().length()
    }

    /// Unit quaternion, or `None` for zero / non-finite norm.
    #[must_use]
    pub fn normalize(self) -> Option<Self> {
        self.to_vec4().normalize().map(Self::from_vec4)
    }

    /// Conjugate `(−x, −y, −z, w)` (the inverse for unit quaternions).
    #[must_use]
    pub const fn conjugate(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, self.w)
    }

    /// Multiplicative inverse, or `None` for a zero quaternion.
    #[must_use]
    pub fn inverse(self) -> Option<Self> {
        let n = self.dot(self);
        (n > 0.0 && n.is_finite()).then(|| {
            let c = self.conjugate();
            Self::new(c.x / n, c.y / n, c.z / n, c.w / n)
        })
    }

    /// Rotates `v` (`q·v·q*`), using `v + 2w(u×v) + 2u×(u×v)`.
    #[must_use]
    pub fn rotate(self, v: Vec3) -> Vec3 {
        let u = self.xyz();
        let t = u.cross(v) * 2.0;
        v + t * self.w + u.cross(t)
    }

    /// Normalized linear interpolation along the shortest arc.
    #[must_use]
    pub fn nlerp(self, o: Self, t: f32) -> Self {
        let o = if self.dot(o) < 0.0 { -o } else { o };
        Self::from_vec4(self.to_vec4().lerp(o.to_vec4(), t)).normalize().unwrap_or(Self::IDENTITY)
    }

    /// Spherical linear interpolation along the shortest arc (falls back to [`Self::nlerp`]
    /// for nearly parallel inputs).
    #[must_use]
    pub fn slerp(self, o: Self, t: f32) -> Self {
        let mut d = self.dot(o);
        let o = if d < 0.0 {
            d = -d;
            -o
        } else {
            o
        };
        if d > 0.9995 {
            return self.nlerp(o, t);
        }
        let theta = d.clamp(-1.0, 1.0).acos();
        let s = theta.sin();
        let a = ((1.0 - t) * theta).sin() / s;
        let b = (t * theta).sin() / s;
        Self::from_vec4(self.to_vec4() * a + o.to_vec4() * b)
    }

    /// Bit-exact Hamilton product `self · o` with each lane evaluated left to right, e.g.
    /// `x = ((w·x' + x·w') + y·z') − z·y'`.
    #[must_use]
    pub fn mul_x86(self, o: Self, m: Mxcsr) -> Self {
        let (a, b) = (self, o);
        let mul = |p, q| fp::mulss(p, q, m);
        let add = |p, q| fp::addss(p, q, m);
        let sub = |p, q| fp::subss(p, q, m);
        Self::new(
            sub(add(add(mul(a.w, b.x), mul(a.x, b.w)), mul(a.y, b.z)), mul(a.z, b.y)),
            sub(add(add(mul(a.w, b.y), mul(a.y, b.w)), mul(a.z, b.x)), mul(a.x, b.z)),
            sub(add(add(mul(a.w, b.z), mul(a.z, b.w)), mul(a.x, b.y)), mul(a.y, b.x)),
            sub(sub(sub(mul(a.w, b.w), mul(a.x, b.x)), mul(a.y, b.y)), mul(a.z, b.z)),
        )
    }

    /// Bit-exact normalization (see [`Vec4::normalize_x86`]).
    #[must_use]
    pub fn normalize_x86(self, m: Mxcsr) -> Option<Self> {
        self.to_vec4().normalize_x86(m).map(Self::from_vec4)
    }

    /// Bit-exact rotation `v + w·t + u×t` with `t = 2·(u×v)`.
    #[must_use]
    pub fn rotate_x86(self, v: Vec3, m: Mxcsr) -> Vec3 {
        let u = self.xyz();
        let t = u.cross_x86(v, m).scale_x86(2.0, m);
        v.add_x86(t.scale_x86(self.w, m), m).add_x86(u.cross_x86(t, m), m)
    }
}

impl Mul for Quat {
    type Output = Self;
    /// Hamilton product: `(a·b).rotate(v) == a.rotate(b.rotate(v))`.
    fn mul(self, o: Self) -> Self {
        let (a, b) = (self, o);
        Self::new(
            a.w * b.x + a.x * b.w + a.y * b.z - a.z * b.y,
            a.w * b.y + a.y * b.w + a.z * b.x - a.x * b.z,
            a.w * b.z + a.z * b.w + a.x * b.y - a.y * b.x,
            a.w * b.w - a.x * b.x - a.y * b.y - a.z * b.z,
        )
    }
}

impl Neg for Quat {
    type Output = Self;
    fn neg(self) -> Self {
        Self::new(-self.x, -self.y, -self.z, -self.w)
    }
}

impl Mul<Vec3> for Quat {
    type Output = Vec3;
    fn mul(self, v: Vec3) -> Vec3 {
        self.rotate(v)
    }
}

// ---------------------------------------------------------------------------------------------
// BBox3
// ---------------------------------------------------------------------------------------------

/// Axis-aligned bounding box (`cBoundingBox`: `min` then `max`).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BBox3 {
    /// Minimum corner.
    pub min: Vec3,
    /// Maximum corner.
    pub max: Vec3,
}

impl Default for BBox3 {
    fn default() -> Self {
        Self::EMPTY
    }
}

impl BBox3 {
    /// The empty box (`min = +∞`, `max = −∞`): identity for [`Self::union`].
    pub const EMPTY: Self = Self { min: Vec3::splat(f32::INFINITY), max: Vec3::splat(f32::NEG_INFINITY) };

    /// Box from two corners, reordered so that `min ≤ max` per axis.
    #[must_use]
    pub fn new(a: Vec3, b: Vec3) -> Self {
        Self { min: a.min(b), max: a.max(b) }
    }

    /// Box centered at `center` with half-size `half_extents` (components taken as absolute).
    #[must_use]
    pub fn from_center_extents(center: Vec3, half_extents: Vec3) -> Self {
        let h = half_extents.abs();
        Self { min: center - h, max: center + h }
    }

    /// Tightest box around `points`, or `None` for an empty iterator.
    pub fn from_points<I: IntoIterator<Item = Vec3>>(points: I) -> Option<Self> {
        let b = points.into_iter().fold(Self::EMPTY, Self::include_point);
        (!b.is_empty()).then_some(b)
    }

    /// `true` if `min > max` on any axis.
    #[must_use]
    pub fn is_empty(self) -> bool {
        !(self.min.x <= self.max.x && self.min.y <= self.max.y && self.min.z <= self.max.z)
    }

    /// Grows the box to contain `p`.
    #[must_use]
    pub fn include_point(self, p: Vec3) -> Self {
        Self { min: self.min.min(p), max: self.max.max(p) }
    }

    /// Smallest box containing both.
    #[must_use]
    pub fn union(self, o: Self) -> Self {
        Self { min: self.min.min(o.min), max: self.max.max(o.max) }
    }

    /// Overlap of two boxes, or `None` if disjoint (touching boxes overlap in a face).
    #[must_use]
    pub fn intersection(self, o: Self) -> Option<Self> {
        let b = Self { min: self.min.max(o.min), max: self.max.min(o.max) };
        (!b.is_empty()).then_some(b)
    }

    /// `true` if the boxes overlap (closed intervals).
    #[must_use]
    pub fn intersects(self, o: Self) -> bool {
        self.intersection(o).is_some()
    }

    /// `true` if `p` lies inside or on the boundary.
    #[must_use]
    pub fn contains_point(self, p: Vec3) -> bool {
        (self.min.x..=self.max.x).contains(&p.x)
            && (self.min.y..=self.max.y).contains(&p.y)
            && (self.min.z..=self.max.z).contains(&p.z)
    }

    /// `true` if `o` lies entirely inside `self`.
    #[must_use]
    pub fn contains_box(self, o: Self) -> bool {
        o.is_empty() || (self.contains_point(o.min) && self.contains_point(o.max))
    }

    /// Center `(min + max)·0.5`.
    #[must_use]
    pub fn center(self) -> Vec3 {
        (self.min + self.max) * 0.5
    }

    /// Full size `max − min`.
    #[must_use]
    pub fn size(self) -> Vec3 {
        self.max - self.min
    }

    /// Half size.
    #[must_use]
    pub fn half_extents(self) -> Vec3 {
        self.size() * 0.5
    }

    /// Box grown by `margin` on every side.
    #[must_use]
    pub fn expand(self, margin: f32) -> Self {
        Self { min: self.min - Vec3::splat(margin), max: self.max + Vec3::splat(margin) }
    }

    /// Closest point of the box to `p`.
    #[must_use]
    pub fn clamp_point(self, p: Vec3) -> Vec3 {
        p.max(self.min).min(self.max)
    }

    /// The 8 corners, bit 0/1/2 of the index selecting max on x/y/z.
    #[must_use]
    pub fn corners(self) -> [Vec3; 8] {
        std::array::from_fn(|i| {
            Vec3::new(
                if i & 1 == 0 { self.min.x } else { self.max.x },
                if i & 2 == 0 { self.min.y } else { self.max.y },
                if i & 4 == 0 { self.min.z } else { self.max.z },
            )
        })
    }

    /// Slab test of the ray `origin + t·dir`: entry/exit `t` (entry may be negative when the
    /// origin is inside), or `None` if the ray misses or the box is behind it.
    #[must_use]
    pub fn ray_intersect(self, origin: Vec3, dir: Vec3) -> Option<(f32, f32)> {
        let mut t0 = f32::NEG_INFINITY;
        let mut t1 = f32::INFINITY;
        for i in 0..3 {
            let inv = 1.0 / dir[i];
            let (mut a, mut b) = ((self.min[i] - origin[i]) * inv, (self.max[i] - origin[i]) * inv);
            if inv < 0.0 {
                std::mem::swap(&mut a, &mut b);
            }
            // NaN (0·∞ when the origin lies on a slab plane and dir is 0) keeps the bound.
            if a > t0 {
                t0 = a;
            }
            if b < t1 {
                t1 = b;
            }
        }
        (t0 <= t1 && t1 >= 0.0).then_some((t0, t1))
    }

    /// Bit-exact union using `minps`/`maxps` semantics.
    #[must_use]
    pub fn union_x86(self, o: Self, m: Mxcsr) -> Self {
        Self { min: self.min.min_x86(o.min, m), max: self.max.max_x86(o.max, m) }
    }
}

// ---------------------------------------------------------------------------------------------
// Plane
// ---------------------------------------------------------------------------------------------

/// Which side of a plane a point lies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PlaneSide {
    /// Signed distance > ε (the side the normal points to).
    Front,
    /// Signed distance < −ε.
    Back,
    /// Within ε of the plane.
    On,
}

/// Plane `{ p : normal·p = distance }` (RenderWare `RwPlane` layout: normal then distance).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plane {
    /// Plane normal (unit length for metric distances).
    pub normal: Vec3,
    /// Signed distance of the plane from the origin along `normal`.
    pub distance: f32,
}

impl Plane {
    /// Plane from a (not necessarily unit) normal and distance.
    #[must_use]
    pub const fn new(normal: Vec3, distance: f32) -> Self {
        Self { normal, distance }
    }

    /// Plane through `point` with the given normal (normalized). `None` for a zero normal.
    #[must_use]
    pub fn from_point_normal(point: Vec3, normal: Vec3) -> Option<Self> {
        let n = normal.normalize()?;
        Some(Self::new(n, n.dot(point)))
    }

    /// Plane through three points, normal `(b − a) × (c − a)` (counter-clockwise front face).
    /// `None` for collinear points.
    #[must_use]
    pub fn from_points(a: Vec3, b: Vec3, c: Vec3) -> Option<Self> {
        Self::from_point_normal(a, (b - a).cross(c - a))
    }

    /// Plane with unit normal, or `None` for a zero normal.
    #[must_use]
    pub fn normalize(self) -> Option<Self> {
        let len = self.normal.length();
        (len > 0.0 && len.is_finite()).then(|| Self::new(self.normal / len, self.distance / len))
    }

    /// Signed distance `normal·p − distance` (metric if the normal is unit length).
    #[must_use]
    pub fn signed_distance(self, p: Vec3) -> f32 {
        self.normal.dot(p) - self.distance
    }

    /// Bit-exact signed distance: `subss(dot_x86(normal, p), distance)`.
    #[must_use]
    pub fn signed_distance_x86(self, p: Vec3, m: Mxcsr) -> f32 {
        fp::subss(self.normal.dot_x86(p, m), self.distance, m)
    }

    /// Classifies `p` with tolerance `eps`.
    #[must_use]
    pub fn side(self, p: Vec3, eps: f32) -> PlaneSide {
        let d = self.signed_distance(p);
        if d > eps {
            PlaneSide::Front
        } else if d < -eps {
            PlaneSide::Back
        } else {
            PlaneSide::On
        }
    }

    /// Orthogonal projection of `p` onto the plane (unit normal assumed).
    #[must_use]
    pub fn project_point(self, p: Vec3) -> Vec3 {
        p - self.normal * self.signed_distance(p)
    }

    /// Ray parameter `t` where `origin + t·dir` hits the plane, or `None` if parallel.
    #[must_use]
    pub fn ray_intersect(self, origin: Vec3, dir: Vec3) -> Option<f32> {
        let den = self.normal.dot(dir);
        (den != 0.0).then(|| -self.signed_distance(origin) / den)
    }

    /// Same plane, opposite orientation.
    #[must_use]
    pub fn flip(self) -> Self {
        Self::new(-self.normal, -self.distance)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::{FRAC_PI_2, PI};

    const D: Mxcsr = Mxcsr::DEFAULT;
    const FD: Mxcsr = Mxcsr::FTZ_DAZ;
    const EPS: f32 = 1e-5;

    #[test]
    fn layouts_match_guest() {
        use std::mem::size_of;
        assert_eq!(size_of::<Vec2>(), 8);
        assert_eq!(size_of::<Vec3>(), 12);
        assert_eq!(size_of::<Vec4>(), 16);
        assert_eq!(size_of::<Quat>(), 16);
        assert_eq!(size_of::<BBox3>(), 24);
        assert_eq!(size_of::<Plane>(), 16);
    }

    #[test]
    fn basic_vector_ops() {
        let a = Vec3::new(1.0, 2.0, 3.0);
        let b = Vec3::new(4.0, -5.0, 6.0);
        assert_eq!(a + b, Vec3::new(5.0, -3.0, 9.0));
        assert_eq!(a - b, Vec3::new(-3.0, 7.0, -3.0));
        assert_eq!(a * 2.0, 2.0 * a);
        assert_eq!(a / 2.0, Vec3::new(0.5, 1.0, 1.5));
        assert_eq!(-a, Vec3::new(-1.0, -2.0, -3.0));
        assert_eq!(a.dot(b), 12.0);
        assert_eq!(a.mul_elem(b), Vec3::new(4.0, -10.0, 18.0));
        assert_eq!(a.min(b), Vec3::new(1.0, -5.0, 3.0));
        assert_eq!(a.max(b), Vec3::new(4.0, 2.0, 6.0));
        assert_eq!(a[2], 3.0);
        let mut c = a;
        c[0] = 9.0;
        c += b;
        c -= a;
        c *= 2.0;
        c /= 4.0;
        assert_eq!(c, Vec3::new(6.0, -2.5, 3.0));
        assert_eq!(Vec3::from([1.0, 2.0, 3.0]), a);
        assert_eq!(<[f32; 3]>::from(a), [1.0, 2.0, 3.0]);
        assert_eq!(Vec4::new(3.0, 4.0, 0.0, 0.0).length(), 5.0);
        assert_eq!(Vec2::new(3.0, 4.0).distance(Vec2::ZERO), 5.0);
        assert_eq!(a.lerp(b, 0.5), Vec3::new(2.5, -1.5, 4.5));
        assert!(Vec3::ZERO.normalize().is_none());
        assert_eq!(Vec3::ZERO.normalize_or_zero(), Vec3::ZERO);
        assert!((b.normalize().unwrap().length() - 1.0).abs() < EPS);
        assert!(!Vec3::new(f32::NAN, 0.0, 0.0).is_finite());
        assert_eq!(Vec2::X.perp(), Vec2::Y);
        assert_eq!(Vec2::X.perp_dot(Vec2::Y), 1.0);
        assert_eq!(Vec2::new(1.0, 2.0).extend(3.0), a);
        assert_eq!(a.extend(1.0).truncate(), a);
        assert_eq!(Vec4::new(2.0, 4.0, 6.0, 2.0).project(), Some(a));
        assert_eq!(Vec4::new(2.0, 4.0, 6.0, 0.0).project(), None);
    }

    #[test]
    #[should_panic(expected = "out of range")]
    fn index_out_of_range_panics() {
        let _ = Vec2::ZERO[2];
    }

    #[test]
    fn cross_product_identities() {
        assert_eq!(Vec3::X.cross(Vec3::Y), Vec3::Z);
        assert_eq!(Vec3::Y.cross(Vec3::Z), Vec3::X);
        assert_eq!(Vec3::Z.cross(Vec3::X), Vec3::Y);
        let a = Vec3::new(1.5, -2.0, 0.25);
        let b = Vec3::new(-3.0, 0.5, 4.0);
        let c = a.cross(b);
        assert!(c.dot(a).abs() < EPS && c.dot(b).abs() < EPS);
        assert_eq!(a.cross(b), -b.cross(a));
        assert_eq!(a.cross_x86(b, D).to_bits(), c.to_bits());
    }

    #[test]
    fn x86_methods_match_ieee_on_normal_values() {
        let a = Vec4::new(0.1, -2.3, 4.5e3, 7.0);
        let b = Vec4::new(9.9, 0.3, -1e-3, 1.0 / 3.0);
        assert_eq!(a.dot_x86(b, D).to_bits(), a.dot(b).to_bits());
        assert_eq!(a.add_x86(b, D).to_bits(), (a + b).to_bits());
        assert_eq!(a.sub_x86(b, D).to_bits(), (a - b).to_bits());
        assert_eq!(a.scale_x86(3.0, D).to_bits(), (a * 3.0).to_bits());
        assert_eq!(a.mul_elem_x86(b, D).to_bits(), a.mul_elem(b).to_bits());
        assert_eq!(a.length_x86(D).to_bits(), a.length().to_bits());
        assert_eq!(a.normalize_x86(D).unwrap().to_bits(), a.normalize().unwrap().to_bits());
        assert_eq!(a.lerp_x86(b, 0.25, D).to_bits(), a.lerp(b, 0.25).to_bits());
        assert_eq!(a.min_x86(b, D), a.min(b));
        assert_eq!(a.max_x86(b, D), a.max(b));
    }

    #[test]
    fn x86_methods_honor_ftz_daz() {
        let den = f32::from_bits(1);
        let v = Vec3::new(den, 1.0, 0.0);
        assert_eq!(v.dot_x86(Vec3::X, D).to_bits(), 1);
        assert_eq!(v.dot_x86(Vec3::X, FD).to_bits(), 0);
        let tiny = Vec3::splat(1e-20);
        assert_eq!(tiny.length_x86(FD), 0.0, "squares flush to zero under FTZ");
        assert!(tiny.normalize_x86(FD).is_none());
        assert!(tiny.length_x86(D) > 0.0);
        // minps on ±0 picks the second operand.
        let z = Vec3::splat(0.0);
        let nz = Vec3::splat(-0.0);
        assert_eq!(z.min_x86(nz, D).to_bits(), [0x8000_0000; 3]);
        assert_eq!(nz.max_x86(z, D).to_bits(), [0; 3]);
    }

    #[test]
    fn rsqrt_normalize_is_close_and_deterministic() {
        let v = Vec3::new(3.0, -4.0, 12.0);
        let n = v.normalize_rsqrt_x86(D).unwrap();
        assert!((n.length() - 1.0).abs() < 1e-6, "{}", n.length());
        assert_eq!(n.to_bits(), v.normalize_rsqrt_x86(FD).unwrap().to_bits());
        assert!(Vec3::ZERO.normalize_rsqrt_x86(D).is_none());
        assert!(Vec3::splat(f32::INFINITY).normalize_rsqrt_x86(D).is_none());
    }

    #[test]
    fn quaternion_identities() {
        let q = Quat::from_axis_angle(Vec3::new(1.0, 2.0, -0.5), 0.7).unwrap();
        assert!((q.length() - 1.0).abs() < EPS);
        assert!((q * q.conjugate()).to_vec4().approx_eq(Quat::IDENTITY.to_vec4(), EPS));
        assert!((q * q.inverse().unwrap()).to_vec4().approx_eq(Quat::IDENTITY.to_vec4(), EPS));
        assert_eq!(Quat::IDENTITY * q, q);
        assert_eq!(q * Quat::IDENTITY, q);
        assert_eq!(Quat::default(), Quat::IDENTITY);
        assert!(Quat::new(0.0, 0.0, 0.0, 0.0).inverse().is_none());
        assert!(Quat::from_axis_angle(Vec3::ZERO, 1.0).is_none());
        // 90° about Z maps X → Y.
        let rz = Quat::from_axis_angle(Vec3::Z, FRAC_PI_2).unwrap();
        assert!(rz.rotate(Vec3::X).approx_eq(Vec3::Y, EPS));
        assert!((rz * Vec3::Y).approx_eq(-Vec3::X, EPS));
        // Composition order: (a·b)(v) = a(b(v)).
        let rx = Quat::from_axis_angle(Vec3::X, FRAC_PI_2).unwrap();
        let v = Vec3::new(0.3, -1.2, 2.0);
        assert!((rz * rx).rotate(v).approx_eq(rz.rotate(rx.rotate(v)), EPS));
        // Rotation preserves length.
        assert!((q.rotate(v).length() - v.length()).abs() < EPS);
        // Axis-angle round trip.
        let (axis, angle) = q.to_axis_angle();
        assert!((angle - 0.7).abs() < EPS);
        assert!(axis.approx_eq(Vec3::new(1.0, 2.0, -0.5).normalize().unwrap(), 1e-4));
        assert_eq!(Quat::IDENTITY.to_axis_angle(), (Vec3::X, 0.0));
    }

    #[test]
    fn quaternion_interpolation() {
        let a = Quat::IDENTITY;
        let b = Quat::from_axis_angle(Vec3::Y, PI / 2.0).unwrap();
        let h = a.slerp(b, 0.5);
        let expect = Quat::from_axis_angle(Vec3::Y, PI / 4.0).unwrap();
        assert!(h.to_vec4().approx_eq(expect.to_vec4(), EPS));
        assert!(a.slerp(b, 0.0).to_vec4().approx_eq(a.to_vec4(), EPS));
        assert!(a.slerp(b, 1.0).to_vec4().approx_eq(b.to_vec4(), EPS));
        // Shortest arc: -b is the same rotation.
        assert!(a.slerp(-b, 0.5).to_vec4().approx_eq(expect.to_vec4(), EPS));
        assert!(a.nlerp(b, 0.5).to_vec4().approx_eq(expect.to_vec4(), 1e-4));
        assert!(a.slerp(a, 0.3).to_vec4().approx_eq(a.to_vec4(), EPS));
    }

    #[test]
    fn quaternion_x86_matches_fast_path() {
        let a = Quat::from_axis_angle(Vec3::new(0.2, 0.9, 0.1), 1.1).unwrap();
        let b = Quat::from_axis_angle(Vec3::new(-0.4, 0.1, 0.8), -2.3).unwrap();
        assert_eq!(a.mul_x86(b, D).to_vec4().to_bits(), (a * b).to_vec4().to_bits());
        let v = Vec3::new(1.0, 2.0, 3.0);
        assert_eq!(a.rotate_x86(v, D).to_bits(), a.rotate(v).to_bits());
        assert!((a.normalize_x86(D).unwrap().length() - 1.0).abs() < EPS);
    }

    #[test]
    fn bbox_operations() {
        assert!(BBox3::EMPTY.is_empty());
        assert_eq!(BBox3::default(), BBox3::EMPTY);
        let b = BBox3::new(Vec3::new(1.0, -1.0, 2.0), Vec3::new(-1.0, 1.0, 0.0));
        assert_eq!(b.min, Vec3::new(-1.0, -1.0, 0.0));
        assert_eq!(b.max, Vec3::new(1.0, 1.0, 2.0));
        assert_eq!(b.center(), Vec3::new(0.0, 0.0, 1.0));
        assert_eq!(b.size(), Vec3::splat(2.0));
        assert_eq!(b.half_extents(), Vec3::ONE);
        assert_eq!(BBox3::from_center_extents(b.center(), -Vec3::ONE), b);
        assert!(b.contains_point(Vec3::new(1.0, 1.0, 2.0)));
        assert!(!b.contains_point(Vec3::new(1.1, 0.0, 1.0)));
        let pts = [Vec3::new(0.0, 5.0, 1.0), Vec3::new(-2.0, 0.0, 3.0), Vec3::new(1.0, -1.0, -1.0)];
        let pb = BBox3::from_points(pts).unwrap();
        assert_eq!(pb, BBox3::new(Vec3::new(-2.0, -1.0, -1.0), Vec3::new(1.0, 5.0, 3.0)));
        assert!(BBox3::from_points(std::iter::empty()).is_none());
        assert_eq!(BBox3::EMPTY.union(b), b);
        assert!(pb.contains_box(b));
        assert!(!b.contains_box(pb));
        assert!(b.contains_box(BBox3::EMPTY));
        let far = BBox3::new(Vec3::splat(10.0), Vec3::splat(11.0));
        assert!(!b.intersects(far));
        assert!(b.intersects(pb));
        let touch = BBox3::new(Vec3::new(1.0, -1.0, 0.0), Vec3::new(2.0, 1.0, 2.0));
        assert!(b.intersects(touch), "closed intervals: a shared face overlaps");
        assert_eq!(b.intersection(pb), Some(b));
        assert_eq!(b.expand(1.0).size(), Vec3::splat(4.0));
        assert_eq!(b.clamp_point(Vec3::new(5.0, -5.0, 1.0)), Vec3::new(1.0, -1.0, 1.0));
        let c = b.corners();
        assert_eq!(c[0], b.min);
        assert_eq!(c[7], b.max);
        assert_eq!(c[1], Vec3::new(1.0, -1.0, 0.0));
        assert_eq!(b.union_x86(pb, D), b.union(pb));
    }

    #[test]
    fn bbox_ray_intersection() {
        let b = BBox3::new(Vec3::splat(-1.0), Vec3::splat(1.0));
        assert_eq!(b.ray_intersect(Vec3::new(-5.0, 0.0, 0.0), Vec3::X), Some((4.0, 6.0)));
        assert_eq!(b.ray_intersect(Vec3::ZERO, Vec3::Y), Some((-1.0, 1.0)));
        assert_eq!(b.ray_intersect(Vec3::new(-5.0, 2.0, 0.0), Vec3::X), None);
        assert_eq!(b.ray_intersect(Vec3::new(5.0, 0.0, 0.0), Vec3::X), None, "box behind ray");
        let d = Vec3::new(1.0, 1.0, 0.0);
        assert!(b.ray_intersect(Vec3::new(-3.0, -3.0, 0.0), d).is_some());
    }

    #[test]
    fn plane_operations() {
        let p = Plane::from_points(Vec3::ZERO, Vec3::X, Vec3::Y).unwrap();
        assert_eq!(p.normal, Vec3::Z);
        assert_eq!(p.distance, 0.0);
        assert!(Plane::from_points(Vec3::ZERO, Vec3::X, Vec3::X * 2.0).is_none());
        let q = Plane::from_point_normal(Vec3::new(0.0, 0.0, 3.0), Vec3::new(0.0, 0.0, 2.0)).unwrap();
        assert_eq!(q, Plane::new(Vec3::Z, 3.0));
        assert_eq!(q.signed_distance(Vec3::new(5.0, 5.0, 5.0)), 2.0);
        assert_eq!(q.signed_distance_x86(Vec3::new(5.0, 5.0, 5.0), D), 2.0);
        assert_eq!(q.side(Vec3::new(0.0, 0.0, 4.0), EPS), PlaneSide::Front);
        assert_eq!(q.side(Vec3::new(0.0, 0.0, 2.0), EPS), PlaneSide::Back);
        assert_eq!(q.side(Vec3::new(9.0, 0.0, 3.0), EPS), PlaneSide::On);
        assert_eq!(q.project_point(Vec3::new(1.0, 2.0, 7.0)), Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(q.ray_intersect(Vec3::ZERO, Vec3::Z), Some(3.0));
        assert_eq!(q.ray_intersect(Vec3::ZERO, Vec3::X), None);
        assert_eq!(q.flip().signed_distance(Vec3::new(0.0, 0.0, 5.0)), -2.0);
        let r = Plane::new(Vec3::new(0.0, 2.0, 0.0), 4.0).normalize().unwrap();
        assert_eq!(r, Plane::new(Vec3::Y, 2.0));
        assert!(Plane::new(Vec3::ZERO, 1.0).normalize().is_none());
    }
}
