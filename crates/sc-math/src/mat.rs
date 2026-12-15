//! Row-major matrices with the RenderWare **row-vector** convention.
//!
//! Vectors multiply from the left (`v' = v · M`), rows are the images of the basis axes and the
//! translation lives in the last row — the layout of `rw::math::fpu::Matrix33Template`,
//! `Matrix44Template` and `vpu::Matrix44Affine` (`right`, `up`, `at`, `pos`). Consequently
//! `a * b` (and `rw::math::fpu::Mult(out, a, b)`) means "apply `a`, then `b`":
//! `v · (a · b) = (v · a) · b`.
//!
//! The `*_x86` methods are bit-exact with a non-FMA SSE build: every element of a product is
//! `c[i][j] = ((a[i][0]·b[0][j] + a[i][1]·b[1][j]) + a[i][2]·b[2][j]) [+ a[i][3]·b[3][j]]`, i.e.
//! `SP::dot(row_i(a), col_j(b))` evaluated left to right with [`crate::fp`] ops.

use crate::fp::Mxcsr;
use crate::vec::{Quat, Vec3, Vec4};
use std::ops::Mul;

// ---------------------------------------------------------------------------------------------
// Mat3
// ---------------------------------------------------------------------------------------------

/// 3×3 rotation/scale matrix, rows = images of X, Y, Z.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat3 {
    /// Rows (`right`, `up`, `at`).
    pub rows: [Vec3; 3],
}

impl Default for Mat3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat3 {
    /// Identity.
    pub const IDENTITY: Self = Self { rows: [Vec3::X, Vec3::Y, Vec3::Z] };
    /// All zeros.
    pub const ZERO: Self = Self { rows: [Vec3::ZERO; 3] };

    /// Matrix from rows.
    #[must_use]
    pub const fn from_rows(r0: Vec3, r1: Vec3, r2: Vec3) -> Self {
        Self { rows: [r0, r1, r2] }
    }

    /// Matrix from columns.
    #[must_use]
    pub fn from_cols(c0: Vec3, c1: Vec3, c2: Vec3) -> Self {
        Self::from_rows(c0, c1, c2).transpose()
    }

    /// Non-uniform scale.
    #[must_use]
    pub const fn from_scale(s: Vec3) -> Self {
        Self::from_rows(Vec3::new(s.x, 0.0, 0.0), Vec3::new(0.0, s.y, 0.0), Vec3::new(0.0, 0.0, s.z))
    }

    /// Rotation by a unit quaternion (rows = rotated basis axes).
    #[must_use]
    pub fn from_quat(q: Quat) -> Self {
        let (x, y, z, w) = (q.x, q.y, q.z, q.w);
        let (x2, y2, z2) = (x + x, y + y, z + z);
        let (xx, yy, zz) = (x * x2, y * y2, z * z2);
        let (xy, xz, yz) = (x * y2, x * z2, y * z2);
        let (wx, wy, wz) = (w * x2, w * y2, w * z2);
        Self::from_rows(
            Vec3::new(1.0 - (yy + zz), xy + wz, xz - wy),
            Vec3::new(xy - wz, 1.0 - (xx + zz), yz + wx),
            Vec3::new(xz + wy, yz - wx, 1.0 - (xx + yy)),
        )
    }

    /// Rotation of `angle` radians about `axis`; `None` if the axis cannot be normalized.
    #[must_use]
    pub fn from_axis_angle(axis: Vec3, angle: f32) -> Option<Self> {
        Quat::from_axis_angle(axis, angle).map(Self::from_quat)
    }

    /// Rotation about X (Y → Z for positive angles).
    #[must_use]
    pub fn rotation_x(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::from_rows(Vec3::X, Vec3::new(0.0, c, s), Vec3::new(0.0, -s, c))
    }

    /// Rotation about Y (Z → X for positive angles).
    #[must_use]
    pub fn rotation_y(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::from_rows(Vec3::new(c, 0.0, -s), Vec3::Y, Vec3::new(s, 0.0, c))
    }

    /// Rotation about Z (X → Y for positive angles).
    #[must_use]
    pub fn rotation_z(angle: f32) -> Self {
        let (s, c) = angle.sin_cos();
        Self::from_rows(Vec3::new(c, s, 0.0), Vec3::new(-s, c, 0.0), Vec3::Z)
    }

    /// Column `j`.
    #[must_use]
    pub fn col(&self, j: usize) -> Vec3 {
        Vec3::new(self.rows[0][j], self.rows[1][j], self.rows[2][j])
    }

    /// Transpose.
    #[must_use]
    pub fn transpose(&self) -> Self {
        Self::from_rows(self.col(0), self.col(1), self.col(2))
    }

    /// Determinant (`r0 · (r1 × r2)`).
    #[must_use]
    pub fn determinant(&self) -> f32 {
        self.rows[0].dot(self.rows[1].cross(self.rows[2]))
    }

    /// Inverse via the adjugate, or `None` if singular / non-finite.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let [r0, r1, r2] = self.rows;
        let det = self.determinant();
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let inv = 1.0 / det;
        // Columns of the inverse are the cross products of the rows.
        Some(Self::from_cols(r1.cross(r2) * inv, r2.cross(r0) * inv, r0.cross(r1) * inv))
    }

    /// `v · M` = `x·r0 + y·r1 + z·r2`.
    #[must_use]
    pub fn transform(&self, v: Vec3) -> Vec3 {
        self.rows[0] * v.x + self.rows[1] * v.y + self.rows[2] * v.z
    }

    /// Unit quaternion of a pure rotation matrix (Shepperd's method).
    #[must_use]
    pub fn to_quat(&self) -> Quat {
        let m = |i: usize, j: usize| self.rows[i][j];
        let tr = m(0, 0) + m(1, 1) + m(2, 2);
        // With rows = rotated axes, m(i, j) is the column-convention element (j, i).
        let q = if tr > 0.0 {
            let s = (tr + 1.0).sqrt() * 2.0;
            Quat::new((m(1, 2) - m(2, 1)) / s, (m(2, 0) - m(0, 2)) / s, (m(0, 1) - m(1, 0)) / s, 0.25 * s)
        } else if m(0, 0) > m(1, 1) && m(0, 0) > m(2, 2) {
            let s = (1.0 + m(0, 0) - m(1, 1) - m(2, 2)).sqrt() * 2.0;
            Quat::new(0.25 * s, (m(0, 1) + m(1, 0)) / s, (m(2, 0) + m(0, 2)) / s, (m(1, 2) - m(2, 1)) / s)
        } else if m(1, 1) > m(2, 2) {
            let s = (1.0 + m(1, 1) - m(0, 0) - m(2, 2)).sqrt() * 2.0;
            Quat::new((m(0, 1) + m(1, 0)) / s, 0.25 * s, (m(1, 2) + m(2, 1)) / s, (m(2, 0) - m(0, 2)) / s)
        } else {
            let s = (1.0 + m(2, 2) - m(0, 0) - m(1, 1)).sqrt() * 2.0;
            Quat::new((m(2, 0) + m(0, 2)) / s, (m(1, 2) + m(2, 1)) / s, 0.25 * s, (m(0, 1) - m(1, 0)) / s)
        };
        q.normalize().unwrap_or(Quat::IDENTITY)
    }

    /// Bit-exact `v · M`: lane `j` is `((x·r0[j] + y·r1[j]) + z·r2[j])`.
    #[must_use]
    pub fn transform_x86(&self, v: Vec3, m: Mxcsr) -> Vec3 {
        Vec3::new(v.dot_x86(self.col(0), m), v.dot_x86(self.col(1), m), v.dot_x86(self.col(2), m))
    }

    /// Bit-exact product `self · o` (`rw::math::fpu::Mult`).
    #[must_use]
    pub fn mul_x86(&self, o: &Self, m: Mxcsr) -> Self {
        Self { rows: self.rows.map(|r| o.transform_x86(r, m)) }
    }

    /// `true` if every element differs by at most `eps`.
    #[must_use]
    pub fn approx_eq(&self, o: &Self, eps: f32) -> bool {
        self.rows.iter().zip(&o.rows).all(|(a, b)| a.approx_eq(*b, eps))
    }
}

impl Mul for Mat3 {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self { rows: self.rows.map(|r| o.transform(r)) }
    }
}

impl Mul<Mat3> for Vec3 {
    type Output = Vec3;
    fn mul(self, m: Mat3) -> Vec3 {
        m.transform(self)
    }
}

// ---------------------------------------------------------------------------------------------
// Mat4x3 (affine)
// ---------------------------------------------------------------------------------------------

/// Affine transform: 3×3 linear part plus translation (`right`, `up`, `at`, `pos` rows).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4x3 {
    /// Image of X.
    pub right: Vec3,
    /// Image of Y.
    pub up: Vec3,
    /// Image of Z.
    pub at: Vec3,
    /// Translation.
    pub pos: Vec3,
}

impl Default for Mat4x3 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4x3 {
    /// Identity.
    pub const IDENTITY: Self = Self { right: Vec3::X, up: Vec3::Y, at: Vec3::Z, pos: Vec3::ZERO };

    /// Affine transform from a linear part and a translation.
    #[must_use]
    pub const fn new(linear: Mat3, pos: Vec3) -> Self {
        let [right, up, at] = linear.rows;
        Self { right, up, at, pos }
    }

    /// Pure translation.
    #[must_use]
    pub const fn from_translation(pos: Vec3) -> Self {
        Self::new(Mat3::IDENTITY, pos)
    }

    /// Rotation by `q` followed by translation `pos`.
    #[must_use]
    pub fn from_rotation_translation(q: Quat, pos: Vec3) -> Self {
        Self::new(Mat3::from_quat(q), pos)
    }

    /// Linear (3×3) part.
    #[must_use]
    pub const fn linear(&self) -> Mat3 {
        Mat3::from_rows(self.right, self.up, self.at)
    }

    /// Transforms a point: `p · L + pos`.
    #[must_use]
    pub fn transform_point(&self, p: Vec3) -> Vec3 {
        self.linear().transform(p) + self.pos
    }

    /// Transforms a direction (ignores translation).
    #[must_use]
    pub fn transform_vector(&self, v: Vec3) -> Vec3 {
        self.linear().transform(v)
    }

    /// General affine inverse, or `None` if the linear part is singular.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let li = self.linear().inverse()?;
        Some(Self::new(li, -li.transform(self.pos)))
    }

    /// Inverse of a rigid (orthonormal linear part) transform: transpose + rotated translation.
    #[must_use]
    pub fn orthonormal_inverse(&self) -> Self {
        let lt = self.linear().transpose();
        Self::new(lt, -lt.transform(self.pos))
    }

    /// Promotes to a full 4×4 matrix with last column `(0, 0, 0, 1)`.
    #[must_use]
    pub fn to_mat4(&self) -> Mat4 {
        Mat4::from_rows(self.right.extend(0.0), self.up.extend(0.0), self.at.extend(0.0), self.pos.extend(1.0))
    }

    /// Bit-exact point transform: lane `j` is `(((x·r[j] + y·u[j]) + z·a[j]) + pos[j])`.
    #[must_use]
    pub fn transform_point_x86(&self, p: Vec3, m: Mxcsr) -> Vec3 {
        self.linear().transform_x86(p, m).add_x86(self.pos, m)
    }

    /// Bit-exact affine product `self · o`: linear `L_a·L_b`, translation `pos_a·L_b + pos_b`.
    #[must_use]
    pub fn mul_x86(&self, o: &Self, m: Mxcsr) -> Self {
        Self::new(self.linear().mul_x86(&o.linear(), m), o.transform_point_x86(self.pos, m))
    }

    /// `true` if every element differs by at most `eps`.
    #[must_use]
    pub fn approx_eq(&self, o: &Self, eps: f32) -> bool {
        self.linear().approx_eq(&o.linear(), eps) && self.pos.approx_eq(o.pos, eps)
    }
}

impl Mul for Mat4x3 {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self::new(self.linear() * o.linear(), o.transform_point(self.pos))
    }
}

// ---------------------------------------------------------------------------------------------
// Mat4
// ---------------------------------------------------------------------------------------------

/// General 4×4 matrix (row-vector convention, translation in row 3).
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mat4 {
    /// Rows.
    pub rows: [Vec4; 4],
}

impl Default for Mat4 {
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl Mat4 {
    /// Identity.
    pub const IDENTITY: Self = Self {
        rows: [
            Vec4::new(1.0, 0.0, 0.0, 0.0),
            Vec4::new(0.0, 1.0, 0.0, 0.0),
            Vec4::new(0.0, 0.0, 1.0, 0.0),
            Vec4::new(0.0, 0.0, 0.0, 1.0),
        ],
    };
    /// All zeros.
    pub const ZERO: Self = Self { rows: [Vec4::ZERO; 4] };

    /// Matrix from rows.
    #[must_use]
    pub const fn from_rows(r0: Vec4, r1: Vec4, r2: Vec4, r3: Vec4) -> Self {
        Self { rows: [r0, r1, r2, r3] }
    }

    /// Matrix from a row-major `[[f32; 4]; 4]`.
    #[must_use]
    pub fn from_array(a: [[f32; 4]; 4]) -> Self {
        Self { rows: a.map(Vec4::from_array) }
    }

    /// Row-major `[[f32; 4]; 4]`.
    #[must_use]
    pub fn to_array(&self) -> [[f32; 4]; 4] {
        self.rows.map(Vec4::to_array)
    }

    /// Element at row `i`, column `j`.
    #[must_use]
    pub fn get(&self, i: usize, j: usize) -> f32 {
        self.rows[i][j]
    }

    /// Column `j`.
    #[must_use]
    pub fn col(&self, j: usize) -> Vec4 {
        Vec4::new(self.rows[0][j], self.rows[1][j], self.rows[2][j], self.rows[3][j])
    }

    /// Transpose.
    #[must_use]
    pub fn transpose(&self) -> Self {
        Self::from_rows(self.col(0), self.col(1), self.col(2), self.col(3))
    }

    /// Affine part, if the last column is exactly `(0, 0, 0, 1)`.
    #[must_use]
    pub fn to_affine(&self) -> Option<Mat4x3> {
        (self.col(3) == Vec4::new(0.0, 0.0, 0.0, 1.0)).then(|| {
            Mat4x3::new(
                Mat3::from_rows(self.rows[0].truncate(), self.rows[1].truncate(), self.rows[2].truncate()),
                self.rows[3].truncate(),
            )
        })
    }

    /// `v · M`.
    #[must_use]
    pub fn transform(&self, v: Vec4) -> Vec4 {
        self.rows[0] * v.x + self.rows[1] * v.y + self.rows[2] * v.z + self.rows[3] * v.w
    }

    /// Transforms a point (`w = 1`) with homogeneous divide; `None` if the result has `w = 0`.
    #[must_use]
    pub fn transform_point(&self, p: Vec3) -> Option<Vec3> {
        self.transform(p.extend(1.0)).project()
    }

    /// Determinant (Laplace expansion via 2×2 sub-determinants).
    #[must_use]
    pub fn determinant(&self) -> f32 {
        let (c, s) = self.cofactor_parts();
        s[0] * c[5] - s[1] * c[4] + s[2] * c[3] + s[3] * c[2] - s[4] * c[1] + s[5] * c[0]
    }

    /// The 2×2 minors of the top two rows (`s`) and bottom two rows (`c`).
    fn cofactor_parts(&self) -> ([f32; 6], [f32; 6]) {
        let a = self.to_array();
        let s = [
            a[0][0] * a[1][1] - a[1][0] * a[0][1],
            a[0][0] * a[1][2] - a[1][0] * a[0][2],
            a[0][0] * a[1][3] - a[1][0] * a[0][3],
            a[0][1] * a[1][2] - a[1][1] * a[0][2],
            a[0][1] * a[1][3] - a[1][1] * a[0][3],
            a[0][2] * a[1][3] - a[1][2] * a[0][3],
        ];
        let c = [
            a[2][0] * a[3][1] - a[3][0] * a[2][1],
            a[2][0] * a[3][2] - a[3][0] * a[2][2],
            a[2][0] * a[3][3] - a[3][0] * a[2][3],
            a[2][1] * a[3][2] - a[3][1] * a[2][2],
            a[2][1] * a[3][3] - a[3][1] * a[2][3],
            a[2][2] * a[3][3] - a[3][2] * a[2][3],
        ];
        (c, s)
    }

    /// Inverse via the adjugate, or `None` if singular / non-finite.
    #[must_use]
    pub fn inverse(&self) -> Option<Self> {
        let a = self.to_array();
        let (c, s) = self.cofactor_parts();
        let det = s[0] * c[5] - s[1] * c[4] + s[2] * c[3] + s[3] * c[2] - s[4] * c[1] + s[5] * c[0];
        if det == 0.0 || !det.is_finite() {
            return None;
        }
        let i = 1.0 / det;
        let r = [
            [
                (a[1][1] * c[5] - a[1][2] * c[4] + a[1][3] * c[3]) * i,
                (-a[0][1] * c[5] + a[0][2] * c[4] - a[0][3] * c[3]) * i,
                (a[3][1] * s[5] - a[3][2] * s[4] + a[3][3] * s[3]) * i,
                (-a[2][1] * s[5] + a[2][2] * s[4] - a[2][3] * s[3]) * i,
            ],
            [
                (-a[1][0] * c[5] + a[1][2] * c[2] - a[1][3] * c[1]) * i,
                (a[0][0] * c[5] - a[0][2] * c[2] + a[0][3] * c[1]) * i,
                (-a[3][0] * s[5] + a[3][2] * s[2] - a[3][3] * s[1]) * i,
                (a[2][0] * s[5] - a[2][2] * s[2] + a[2][3] * s[1]) * i,
            ],
            [
                (a[1][0] * c[4] - a[1][1] * c[2] + a[1][3] * c[0]) * i,
                (-a[0][0] * c[4] + a[0][1] * c[2] - a[0][3] * c[0]) * i,
                (a[3][0] * s[4] - a[3][1] * s[2] + a[3][3] * s[0]) * i,
                (-a[2][0] * s[4] + a[2][1] * s[2] - a[2][3] * s[0]) * i,
            ],
            [
                (-a[1][0] * c[3] + a[1][1] * c[1] - a[1][2] * c[0]) * i,
                (a[0][0] * c[3] - a[0][1] * c[1] + a[0][2] * c[0]) * i,
                (-a[3][0] * s[3] + a[3][1] * s[1] - a[3][2] * s[0]) * i,
                (a[2][0] * s[3] - a[2][1] * s[1] + a[2][2] * s[0]) * i,
            ],
        ];
        Some(Self::from_array(r))
    }

    /// Bit-exact `v · M`: lane `j` is `SP::dot(v, col_j)` evaluated left to right.
    #[must_use]
    pub fn transform_x86(&self, v: Vec4, m: Mxcsr) -> Vec4 {
        Vec4::new(v.dot_x86(self.col(0), m), v.dot_x86(self.col(1), m), v.dot_x86(self.col(2), m), v.dot_x86(self.col(3), m))
    }

    /// Bit-exact product `self · o` (`rw::math::fpu::Mult(out, self, o)`).
    #[must_use]
    pub fn mul_x86(&self, o: &Self, m: Mxcsr) -> Self {
        Self { rows: self.rows.map(|r| o.transform_x86(r, m)) }
    }

    /// `true` if every element differs by at most `eps`.
    #[must_use]
    pub fn approx_eq(&self, o: &Self, eps: f32) -> bool {
        self.rows.iter().zip(&o.rows).all(|(a, b)| a.approx_eq(*b, eps))
    }
}

impl Mul for Mat4 {
    type Output = Self;
    fn mul(self, o: Self) -> Self {
        Self { rows: self.rows.map(|r| o.transform(r)) }
    }
}

impl Mul<Mat4> for Vec4 {
    type Output = Vec4;
    fn mul(self, m: Mat4) -> Vec4 {
        m.transform(self)
    }
}

impl From<Mat4x3> for Mat4 {
    fn from(m: Mat4x3) -> Self {
        m.to_mat4()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::f32::consts::FRAC_PI_2;

    const D: Mxcsr = Mxcsr::DEFAULT;
    const EPS: f32 = 1e-5;

    fn sample_mat4() -> Mat4 {
        Mat4::from_array([[2.0, 0.5, -1.0, 0.0], [0.25, 3.0, 0.0, 1.0], [1.0, -2.0, 4.0, 0.5], [0.0, 1.0, 2.0, 1.0]])
    }

    #[test]
    fn layouts_match_guest() {
        use std::mem::size_of;
        assert_eq!(size_of::<Mat3>(), 36);
        assert_eq!(size_of::<Mat4x3>(), 48);
        assert_eq!(size_of::<Mat4>(), 64);
    }

    #[test]
    fn mat3_identities() {
        let r = Mat3::from_axis_angle(Vec3::new(1.0, -2.0, 0.5), 0.9).unwrap();
        assert!((r * Mat3::IDENTITY).approx_eq(&r, 0.0));
        assert!((Mat3::IDENTITY * r).approx_eq(&r, 0.0));
        assert!((r * r.transpose()).approx_eq(&Mat3::IDENTITY, EPS), "rotation is orthogonal");
        assert!((r.determinant() - 1.0).abs() < EPS);
        assert!((r * r.inverse().unwrap()).approx_eq(&Mat3::IDENTITY, EPS));
        assert!(Mat3::ZERO.inverse().is_none());
        assert_eq!(Mat3::default(), Mat3::IDENTITY);
        let s = Mat3::from_scale(Vec3::new(2.0, 3.0, 4.0));
        assert_eq!(s.determinant(), 24.0);
        assert_eq!(s.inverse().unwrap(), Mat3::from_scale(Vec3::new(0.5, 1.0 / 3.0, 0.25)));
        assert_eq!(Vec3::ONE * s, Vec3::new(2.0, 3.0, 4.0));
        let m = Mat3::from_rows(Vec3::new(1.0, 2.0, 3.0), Vec3::new(4.0, 5.0, 6.0), Vec3::new(7.0, 8.0, 10.0));
        assert_eq!(Mat3::from_cols(m.col(0), m.col(1), m.col(2)), m);
        assert_eq!(m.transpose().transpose(), m);
        assert!((m * m.inverse().unwrap()).approx_eq(&Mat3::IDENTITY, 1e-5));
        assert!((m.determinant() - -3.0).abs() < EPS);
    }

    #[test]
    fn axis_rotations_follow_right_hand_rule() {
        assert!(Mat3::rotation_z(FRAC_PI_2).transform(Vec3::X).approx_eq(Vec3::Y, EPS));
        assert!(Mat3::rotation_x(FRAC_PI_2).transform(Vec3::Y).approx_eq(Vec3::Z, EPS));
        assert!(Mat3::rotation_y(FRAC_PI_2).transform(Vec3::Z).approx_eq(Vec3::X, EPS));
        for (axis, m) in [(Vec3::X, Mat3::rotation_x(0.4)), (Vec3::Y, Mat3::rotation_y(0.4)), (Vec3::Z, Mat3::rotation_z(0.4))] {
            assert!(Mat3::from_axis_angle(axis, 0.4).unwrap().approx_eq(&m, EPS));
        }
    }

    #[test]
    fn quat_matrix_consistency() {
        let qa = Quat::from_axis_angle(Vec3::new(0.3, 1.0, -0.2), 1.3).unwrap();
        let qb = Quat::from_axis_angle(Vec3::new(-1.0, 0.1, 0.4), -0.6).unwrap();
        let v = Vec3::new(0.7, -1.1, 2.5);
        assert!(Mat3::from_quat(qa).transform(v).approx_eq(qa.rotate(v), EPS));
        // Row-vector composition: apply A then B  ⇔  quaternion qb·qa.
        let ab = Mat3::from_quat(qa) * Mat3::from_quat(qb);
        assert!(ab.approx_eq(&Mat3::from_quat(qb * qa), EPS));
        // Round trip through to_quat (sign ambiguity: q and −q are the same rotation).
        for q in [qa, qb, Quat::IDENTITY, Quat::from_axis_angle(Vec3::X, 3.1).unwrap(), Quat::from_axis_angle(Vec3::Y, 3.0).unwrap(), Quat::from_axis_angle(Vec3::Z, 3.0).unwrap()] {
            let back = Mat3::from_quat(q).to_quat();
            assert!(back.dot(q).abs() > 1.0 - 1e-5, "{q:?} -> {back:?}");
        }
    }

    #[test]
    fn mat4x3_affine_identities() {
        let a = Mat4x3::from_rotation_translation(Quat::from_axis_angle(Vec3::Z, 0.5).unwrap(), Vec3::new(1.0, 2.0, 3.0));
        let b = Mat4x3::new(Mat3::from_scale(Vec3::new(2.0, 2.0, 0.5)), Vec3::new(-4.0, 0.0, 1.0));
        let p = Vec3::new(0.3, -0.7, 5.0);
        // v·(a·b) = (v·a)·b
        assert!((a * b).transform_point(p).approx_eq(b.transform_point(a.transform_point(p)), EPS));
        assert!((a * a.inverse().unwrap()).approx_eq(&Mat4x3::IDENTITY, EPS));
        assert!((a.orthonormal_inverse() * a).approx_eq(&Mat4x3::IDENTITY, EPS));
        assert!(a.inverse().unwrap().approx_eq(&a.orthonormal_inverse(), EPS));
        assert!((b.inverse().unwrap() * b).approx_eq(&Mat4x3::IDENTITY, EPS));
        assert!(Mat4x3::new(Mat3::ZERO, Vec3::ONE).inverse().is_none());
        assert_eq!(Mat4x3::from_translation(Vec3::ONE).transform_point(Vec3::ZERO), Vec3::ONE);
        assert_eq!(Mat4x3::from_translation(Vec3::ONE).transform_vector(Vec3::X), Vec3::X);
        assert_eq!(Mat4x3::default(), Mat4x3::IDENTITY);
        // Agreement with Mat4.
        let m4 = Mat4::from(a);
        assert!(m4.transform_point(p).unwrap().approx_eq(a.transform_point(p), EPS));
        assert!((Mat4::from(a) * Mat4::from(b)).to_affine().unwrap().approx_eq(&(a * b), EPS));
        assert_eq!(m4.to_affine(), Some(a));
        assert!(sample_mat4().to_affine().is_none());
    }

    #[test]
    fn mat4_identities() {
        let m = sample_mat4();
        assert_eq!(m * Mat4::IDENTITY, m);
        assert_eq!(Mat4::IDENTITY * m, m);
        assert_eq!(m.transpose().transpose(), m);
        assert_eq!(Mat4::IDENTITY.determinant(), 1.0);
        let inv = m.inverse().unwrap();
        assert!((m * inv).approx_eq(&Mat4::IDENTITY, 1e-5));
        assert!((inv * m).approx_eq(&Mat4::IDENTITY, 1e-5));
        assert!((m.determinant() * inv.determinant() - 1.0).abs() < 1e-4);
        assert!((m.transpose().determinant() - m.determinant()).abs() < 1e-4);
        assert!(Mat4::ZERO.inverse().is_none());
        let mut sing = m;
        sing.rows[3] = sing.rows[0] * 2.0;
        assert!(sing.inverse().is_none());
        // det(AB) = det(A)det(B)
        let n = Mat4::from(Mat4x3::from_rotation_translation(Quat::from_axis_angle(Vec3::Y, 0.3).unwrap(), Vec3::ONE));
        assert!(((m * n).determinant() - m.determinant() * n.determinant()).abs() < 1e-3);
        let v = Vec4::new(1.0, 2.0, 3.0, 1.0);
        assert_eq!(v * m, m.transform(v));
        assert_eq!(m.get(2, 1), -2.0);
        assert_eq!(Mat4::default(), Mat4::IDENTITY);
        assert_eq!(Mat4::from_array(m.to_array()), m);
        let proj = Mat4::from_rows(Vec4::new(1.0, 0.0, 0.0, 0.0), Vec4::new(0.0, 1.0, 0.0, 0.0), Vec4::new(0.0, 0.0, 1.0, 1.0), Vec4::ZERO);
        assert_eq!(proj.transform_point(Vec3::new(2.0, 4.0, 2.0)), Some(Vec3::new(1.0, 2.0, 1.0)));
        assert_eq!(proj.transform_point(Vec3::new(2.0, 4.0, 0.0)), None);
    }

    #[test]
    fn x86_products_match_left_to_right_ieee() {
        let a = sample_mat4();
        let b = sample_mat4().transpose();
        assert_eq!(a.mul_x86(&b, D), a * b);
        let c = a.mul_x86(&b, D);
        for i in 0..4 {
            for j in 0..4 {
                let r = a.rows[i];
                let col = b.col(j);
                let want = ((r.x * col.x + r.y * col.y) + r.z * col.z) + r.w * col.w;
                assert_eq!(c.get(i, j).to_bits(), want.to_bits());
            }
        }
        let r3 = Mat3::from_axis_angle(Vec3::new(0.1, 0.2, 0.3), 0.4).unwrap();
        assert_eq!(r3.mul_x86(&r3, D), r3 * r3);
        let v = Vec3::new(1.5, -0.25, 8.0);
        assert_eq!(r3.transform_x86(v, D), r3.transform(v));
        let af = Mat4x3::new(r3, Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(af.transform_point_x86(v, D), af.transform_point(v));
        assert_eq!(af.mul_x86(&af, D), af * af);
        let v4 = Vec4::new(1.0, 2.0, 3.0, 1.0);
        assert_eq!(a.transform_x86(v4, D), a.transform(v4));
    }

    #[test]
    fn x86_products_flush_under_ftz() {
        let tiny = Mat3::from_scale(Vec3::splat(1e-20));
        let p = tiny.mul_x86(&tiny, Mxcsr::FTZ);
        assert_eq!(p, Mat3::ZERO);
        assert!((tiny * tiny).rows[0].x > 0.0, "IEEE keeps the denormal");
    }
}
