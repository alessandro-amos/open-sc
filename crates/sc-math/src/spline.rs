//! Cubic curve helpers: Bézier, Hermite and Catmull-Rom evaluation, splitting, and arc-length
//! estimation, generic over [`SplinePoint`] (`f32`, [`Vec2`], [`Vec3`], [`Vec4`]).
//!
//! These are *fast* (host IEEE, no FMA) helpers for paths, camera rails and particle curves;
//! evaluation order is fixed so results are reproducible across platforms.

use crate::vec::{Vec2, Vec3, Vec4};
use crate::{Error, Result};
use std::ops::{Add, Mul, Sub};

/// A point type that can be interpolated by the spline helpers.
pub trait SplinePoint: Copy + Add<Output = Self> + Sub<Output = Self> + Mul<f32, Output = Self> {
    /// Euclidean norm (absolute value for scalars).
    fn norm(self) -> f32;
}

impl SplinePoint for f32 {
    fn norm(self) -> f32 {
        self.abs()
    }
}

macro_rules! impl_spline_point {
    ($($t:ty),+) => {$(
        impl SplinePoint for $t {
            fn norm(self) -> f32 {
                self.length()
            }
        }
    )+};
}
impl_spline_point!(Vec2, Vec3, Vec4);

/// Maximum recursion depth of [`bezier3_length`].
const MAX_LENGTH_DEPTH: u32 = 16;

// ---------------------------------------------------------------------------------------------
// Cubic Bézier
// ---------------------------------------------------------------------------------------------

/// Cubic Bézier `B(t) = (1−t)³p0 + 3(1−t)²t·p1 + 3(1−t)t²·p2 + t³p3`.
#[must_use]
pub fn bezier3<P: SplinePoint>(p: [P; 4], t: f32) -> P {
    let u = 1.0 - t;
    let (uu, tt) = (u * u, t * t);
    p[0] * (uu * u) + p[1] * (3.0 * uu * t) + p[2] * (3.0 * u * tt) + p[3] * (tt * t)
}

/// First derivative `B'(t) = 3[(1−t)²(p1−p0) + 2(1−t)t(p2−p1) + t²(p3−p2)]`.
#[must_use]
pub fn bezier3_derivative<P: SplinePoint>(p: [P; 4], t: f32) -> P {
    let u = 1.0 - t;
    ((p[1] - p[0]) * (u * u) + (p[2] - p[1]) * (2.0 * u * t) + (p[3] - p[2]) * (t * t)) * 3.0
}

/// Splits the curve at `t` (de Casteljau) into two cubics covering `[0, t]` and `[t, 1]`.
#[must_use]
pub fn bezier3_split<P: SplinePoint>(p: [P; 4], t: f32) -> ([P; 4], [P; 4]) {
    let lerp = |a: P, b: P| a + (b - a) * t;
    let (a, b, c) = (lerp(p[0], p[1]), lerp(p[1], p[2]), lerp(p[2], p[3]));
    let (d, e) = (lerp(a, b), lerp(b, c));
    let f = lerp(d, e);
    ([p[0], a, d, f], [f, e, c, p[3]])
}

/// Arc length by adaptive subdivision: a piece is accepted when its control-polygon length and
/// chord differ by at most `tolerance`, using Gravesen's estimate `(chord + polygon) / 2`.
///
/// `tolerance` is clamped to a small positive minimum; recursion stops at depth 16.
#[must_use]
pub fn bezier3_length<P: SplinePoint>(p: [P; 4], tolerance: f32) -> f32 {
    fn rec<P: SplinePoint>(p: [P; 4], tol: f32, depth: u32) -> f32 {
        let chord = (p[3] - p[0]).norm();
        let poly = (p[1] - p[0]).norm() + (p[2] - p[1]).norm() + (p[3] - p[2]).norm();
        if poly - chord <= tol || depth >= MAX_LENGTH_DEPTH {
            return 0.5 * (chord + poly);
        }
        let (l, r) = bezier3_split(p, 0.5);
        rec(l, tol * 0.5, depth + 1) + rec(r, tol * 0.5, depth + 1)
    }
    rec(p, tolerance.max(1e-7), 0)
}

// ---------------------------------------------------------------------------------------------
// Hermite / Catmull-Rom
// ---------------------------------------------------------------------------------------------

/// Cubic Hermite with endpoints `p0`, `p1` and tangents `m0`, `m1`.
#[must_use]
pub fn hermite<P: SplinePoint>(p0: P, m0: P, p1: P, m1: P, t: f32) -> P {
    let (t2, t3) = (t * t, t * t * t);
    let h00 = 2.0 * t3 - 3.0 * t2 + 1.0;
    let h10 = t3 - 2.0 * t2 + t;
    let h01 = -2.0 * t3 + 3.0 * t2;
    let h11 = t3 - t2;
    p0 * h00 + m0 * h10 + p1 * h01 + m1 * h11
}

/// Uniform Catmull-Rom segment between `p[1]` and `p[2]`:
/// `½[2p1 + (p2−p0)t + (2p0−5p1+4p2−p3)t² + (−p0+3p1−3p2+p3)t³]`.
#[must_use]
pub fn catmull_rom<P: SplinePoint>(p: [P; 4], t: f32) -> P {
    let [p0, p1, p2, p3] = p;
    let (t2, t3) = (t * t, t * t * t);
    let a = p1 * 2.0;
    let b = (p2 - p0) * t;
    let c = (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * t2;
    let d = (p1 * 3.0 - p0 - p2 * 3.0 + p3) * t3;
    (a + b + c + d) * 0.5
}

/// Derivative of [`catmull_rom`] with respect to `t`.
#[must_use]
pub fn catmull_rom_derivative<P: SplinePoint>(p: [P; 4], t: f32) -> P {
    let [p0, p1, p2, p3] = p;
    let b = p2 - p0;
    let c = (p0 * 2.0 - p1 * 5.0 + p2 * 4.0 - p3) * (2.0 * t);
    let d = (p1 * 3.0 - p0 - p2 * 3.0 + p3) * (3.0 * t * t);
    (b + c + d) * 0.5
}

/// Control points of the cubic Bézier that traces the same curve as a Catmull-Rom segment.
#[must_use]
pub fn catmull_rom_to_bezier<P: SplinePoint>(p: [P; 4]) -> [P; 4] {
    let [p0, p1, p2, p3] = p;
    [p1, p1 + (p2 - p0) * (1.0 / 6.0), p2 - (p3 - p1) * (1.0 / 6.0), p2]
}

/// Length of the polyline through `samples + 1` evenly spaced samples of `f` on `[0, 1]`
/// (a lower bound converging to the arc length). `samples` is clamped to at least 1.
pub fn polyline_length<P: SplinePoint>(f: impl Fn(f32) -> P, samples: u32) -> f32 {
    let n = samples.max(1);
    let mut prev = f(0.0);
    let mut total = 0.0;
    for i in 1..=n {
        #[allow(clippy::cast_precision_loss)]
        let t = i as f32 / n as f32;
        let cur = f(t);
        total += (cur - prev).norm();
        prev = cur;
    }
    total
}

// ---------------------------------------------------------------------------------------------
// Catmull-Rom spline through points
// ---------------------------------------------------------------------------------------------

/// Uniform Catmull-Rom spline interpolating a sequence of points.
///
/// Open splines duplicate the end points as phantom controls; closed splines wrap around.
#[derive(Clone, Debug, PartialEq)]
pub struct CatmullRomSpline<P> {
    points: Vec<P>,
    closed: bool,
}

impl<P: SplinePoint> CatmullRomSpline<P> {
    /// Open spline through `points`.
    ///
    /// # Errors
    /// [`Error::TooFewPoints`] if fewer than 2 points are given.
    pub fn new(points: Vec<P>) -> Result<Self> {
        Self::with_closed(points, false)
    }

    /// Closed loop through `points` (the last point connects back to the first).
    ///
    /// # Errors
    /// [`Error::TooFewPoints`] if fewer than 3 points are given.
    pub fn closed(points: Vec<P>) -> Result<Self> {
        Self::with_closed(points, true)
    }

    fn with_closed(points: Vec<P>, closed: bool) -> Result<Self> {
        let needed = if closed { 3 } else { 2 };
        if points.len() < needed {
            return Err(Error::TooFewPoints { needed, got: points.len() });
        }
        Ok(Self { points, closed })
    }

    /// Interpolated points.
    #[must_use]
    pub fn points(&self) -> &[P] {
        &self.points
    }

    /// `true` for a closed loop.
    #[must_use]
    pub const fn is_closed(&self) -> bool {
        self.closed
    }

    /// Number of cubic segments.
    #[must_use]
    pub fn segment_count(&self) -> usize {
        if self.closed { self.points.len() } else { self.points.len() - 1 }
    }

    /// Control point `i` (may be −1 or `len`), clamped or wrapped.
    fn control(&self, i: isize) -> P {
        let n = self.points.len() as isize;
        let idx = if self.closed { i.rem_euclid(n) } else { i.clamp(0, n - 1) };
        self.points[idx as usize]
    }

    /// The four Catmull-Rom controls of segment `seg` (clamped to the last segment).
    #[must_use]
    pub fn segment_controls(&self, seg: usize) -> [P; 4] {
        let s = seg.min(self.segment_count() - 1) as isize;
        [self.control(s - 1), self.control(s), self.control(s + 1), self.control(s + 2)]
    }

    /// Maps a global parameter `t ∈ [0, 1]` (clamped) to `(segment, local t)`.
    fn locate(&self, t: f32) -> (usize, f32) {
        let segs = self.segment_count();
        #[allow(clippy::cast_precision_loss)]
        let x = t.clamp(0.0, 1.0) * segs as f32;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i = (x.floor() as usize).min(segs - 1);
        #[allow(clippy::cast_precision_loss)]
        let local = x - i as f32;
        (i, local)
    }

    /// Point at global parameter `t ∈ [0, 1]` (each segment spans an equal parameter range).
    #[must_use]
    pub fn eval(&self, t: f32) -> P {
        let (i, local) = self.locate(t);
        catmull_rom(self.segment_controls(i), local)
    }

    /// Tangent `dP/dt` at global parameter `t` (scaled by the segment count).
    #[must_use]
    pub fn derivative(&self, t: f32) -> P {
        let (i, local) = self.locate(t);
        #[allow(clippy::cast_precision_loss)]
        let k = self.segment_count() as f32;
        catmull_rom_derivative(self.segment_controls(i), local) * k
    }

    /// Point on segment `seg` at local parameter `t ∈ [0, 1]`.
    #[must_use]
    pub fn eval_segment(&self, seg: usize, t: f32) -> P {
        catmull_rom(self.segment_controls(seg), t)
    }

    /// Arc length of one segment (adaptive Bézier subdivision, see [`bezier3_length`]).
    #[must_use]
    pub fn segment_length(&self, seg: usize, tolerance: f32) -> f32 {
        bezier3_length(catmull_rom_to_bezier(self.segment_controls(seg)), tolerance)
    }

    /// Total arc length.
    #[must_use]
    pub fn length(&self, tolerance: f32) -> f32 {
        (0..self.segment_count()).map(|s| self.segment_length(s, tolerance)).sum()
    }

    /// Builds an arc-length table with `samples_per_segment` (≥ 1) chords per segment.
    #[must_use]
    pub fn arc_length_table(&self, samples_per_segment: u32) -> ArcLengthTable {
        #[allow(clippy::cast_possible_truncation)]
        let n = (self.segment_count() as u32).saturating_mul(samples_per_segment.max(1));
        ArcLengthTable::build(|t| self.eval(t), n)
    }
}

/// Monotone table mapping arc length ↔ curve parameter, for constant-speed traversal.
#[derive(Clone, Debug, PartialEq)]
pub struct ArcLengthTable {
    /// Cumulative chord length at `t = i / (len − 1)`.
    cumulative: Vec<f32>,
}

impl ArcLengthTable {
    /// Samples `f` at `samples + 1` evenly spaced parameters on `[0, 1]` (`samples` ≥ 1).
    pub fn build<P: SplinePoint>(f: impl Fn(f32) -> P, samples: u32) -> Self {
        let n = samples.max(1);
        let mut cumulative = Vec::with_capacity(n as usize + 1);
        cumulative.push(0.0);
        let mut prev = f(0.0);
        let mut total = 0.0f32;
        for i in 1..=n {
            #[allow(clippy::cast_precision_loss)]
            let cur = f(i as f32 / n as f32);
            total += (cur - prev).norm();
            cumulative.push(total);
            prev = cur;
        }
        Self { cumulative }
    }

    /// Total (polyline) length.
    #[must_use]
    pub fn total_length(&self) -> f32 {
        self.cumulative.last().copied().unwrap_or(0.0)
    }

    /// Parameter `t ∈ [0, 1]` at arc length `s` (clamped), linearly interpolated.
    #[must_use]
    pub fn param_at_length(&self, s: f32) -> f32 {
        let total = self.total_length();
        if total <= 0.0 || s <= 0.0 || s.is_nan() {
            return 0.0;
        }
        if s >= total {
            return 1.0;
        }
        // First index with cumulative > s (≥ 1 because cumulative[0] = 0 ≤ s).
        let hi = self.cumulative.partition_point(|&c| c <= s);
        let lo = hi - 1;
        let (c0, c1) = (self.cumulative[lo], self.cumulative[hi]);
        let frac = if c1 > c0 { (s - c0) / (c1 - c0) } else { 0.0 };
        #[allow(clippy::cast_precision_loss)]
        let n = (self.cumulative.len() - 1) as f32;
        #[allow(clippy::cast_precision_loss)]
        let t = (lo as f32 + frac) / n;
        t
    }

    /// Arc length at parameter `t ∈ [0, 1]` (clamped), linearly interpolated.
    #[must_use]
    pub fn length_at_param(&self, t: f32) -> f32 {
        #[allow(clippy::cast_precision_loss)]
        let n = (self.cumulative.len() - 1) as f32;
        let x = t.clamp(0.0, 1.0) * n;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let i = (x.floor() as usize).min(self.cumulative.len() - 2);
        #[allow(clippy::cast_precision_loss)]
        let f = x - i as f32;
        self.cumulative[i] + (self.cumulative[i + 1] - self.cumulative[i]) * f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EPS: f32 = 1e-5;

    fn line() -> [Vec3; 4] {
        [Vec3::ZERO, Vec3::new(1.0, 0.0, 0.0), Vec3::new(2.0, 0.0, 0.0), Vec3::new(3.0, 0.0, 0.0)]
    }

    #[test]
    fn bezier_endpoints_and_derivatives() {
        let p = [Vec2::new(0.0, 0.0), Vec2::new(1.0, 2.0), Vec2::new(3.0, 3.0), Vec2::new(4.0, 0.0)];
        assert_eq!(bezier3(p, 0.0), p[0]);
        assert_eq!(bezier3(p, 1.0), p[3]);
        assert_eq!(bezier3_derivative(p, 0.0), (p[1] - p[0]) * 3.0);
        assert_eq!(bezier3_derivative(p, 1.0), (p[3] - p[2]) * 3.0);
        // Numerical derivative check.
        let h = 1e-3;
        let num = (bezier3(p, 0.4 + h) - bezier3(p, 0.4 - h)) / (2.0 * h);
        assert!(num.approx_eq(bezier3_derivative(p, 0.4), 1e-2));
        // A straight, evenly spaced cubic is linear in t.
        assert!(bezier3(line(), 0.25).approx_eq(Vec3::new(0.75, 0.0, 0.0), EPS));
        assert_eq!(bezier3([1.0f32, 1.0, 1.0, 1.0], 0.37), 1.0);
    }

    #[test]
    fn bezier_split_reproduces_curve() {
        let p = [Vec3::ZERO, Vec3::new(1.0, 3.0, 0.0), Vec3::new(2.0, -1.0, 1.0), Vec3::new(4.0, 0.0, 2.0)];
        let (l, r) = bezier3_split(p, 0.3);
        assert!(l[3].approx_eq(bezier3(p, 0.3), EPS));
        assert_eq!(l[0], p[0]);
        assert_eq!(r[3], p[3]);
        for k in 0..=10 {
            let s = k as f32 / 10.0;
            assert!(bezier3(l, s).approx_eq(bezier3(p, 0.3 * s), 1e-5));
            assert!(bezier3(r, s).approx_eq(bezier3(p, 0.3 + 0.7 * s), 1e-5));
        }
    }

    #[test]
    fn bezier_length_estimates() {
        assert!((bezier3_length(line(), 1e-4) - 3.0).abs() < 1e-5);
        assert_eq!(bezier3_length([Vec3::ONE; 4], 1e-4), 0.0);
        // Quarter circle approximation (k = 0.5523): length ≈ π/2.
        let k = 0.552_284_8;
        let q = [Vec2::new(1.0, 0.0), Vec2::new(1.0, k), Vec2::new(k, 1.0), Vec2::new(0.0, 1.0)];
        let len = bezier3_length(q, 1e-5);
        assert!((len - std::f32::consts::FRAC_PI_2).abs() < 1e-3, "{len}");
        let poly = polyline_length(|t| bezier3(q, t), 2000);
        assert!((len - poly).abs() < 1e-4, "{len} vs {poly}");
        assert!(polyline_length(|t| bezier3(q, t), 4) < poly, "polyline is a lower bound");
        assert_eq!(polyline_length(|t: f32| t * 2.0, 0), 2.0);
    }

    #[test]
    fn hermite_and_catmull_rom() {
        let (p0, p1) = (Vec2::new(0.0, 0.0), Vec2::new(2.0, 1.0));
        let (m0, m1) = (Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0));
        assert_eq!(hermite(p0, m0, p1, m1, 0.0), p0);
        assert_eq!(hermite(p0, m0, p1, m1, 1.0), p1);
        let p = [Vec3::new(-1.0, 0.0, 0.0), Vec3::ZERO, Vec3::new(1.0, 1.0, 0.0), Vec3::new(2.0, 1.0, 1.0)];
        assert_eq!(catmull_rom(p, 0.0), p[1]);
        assert!(catmull_rom(p, 1.0).approx_eq(p[2], EPS));
        // Tangent at the ends is (p_{i+1} − p_{i−1}) / 2.
        assert!(catmull_rom_derivative(p, 0.0).approx_eq((p[2] - p[0]) * 0.5, EPS));
        assert!(catmull_rom_derivative(p, 1.0).approx_eq((p[3] - p[1]) * 0.5, EPS));
        // Catmull-Rom == Hermite with those tangents == Bézier conversion.
        let b = catmull_rom_to_bezier(p);
        for k in 0..=8 {
            let t = k as f32 / 8.0;
            let cr = catmull_rom(p, t);
            assert!(cr.approx_eq(hermite(p[1], (p[2] - p[0]) * 0.5, p[2], (p[3] - p[1]) * 0.5, t), 1e-5));
            assert!(cr.approx_eq(bezier3(b, t), 1e-5));
        }
    }

    #[test]
    fn spline_construction_errors() {
        assert_eq!(CatmullRomSpline::new(vec![Vec3::ZERO]).unwrap_err(), Error::TooFewPoints { needed: 2, got: 1 });
        assert_eq!(CatmullRomSpline::closed(vec![Vec3::ZERO, Vec3::X]).unwrap_err(), Error::TooFewPoints { needed: 3, got: 2 });
        assert!(CatmullRomSpline::<f32>::new(vec![]).is_err());
    }

    #[test]
    fn open_spline_interpolates_points() {
        let pts = vec![Vec3::ZERO, Vec3::new(1.0, 1.0, 0.0), Vec3::new(2.0, 0.0, 0.0), Vec3::new(3.0, 1.0, 1.0)];
        let s = CatmullRomSpline::new(pts.clone()).unwrap();
        assert!(!s.is_closed());
        assert_eq!(s.points(), &pts[..]);
        assert_eq!(s.segment_count(), 3);
        for (i, p) in pts.iter().enumerate() {
            let t = i as f32 / 3.0;
            assert!(s.eval(t).approx_eq(*p, 1e-5), "point {i}");
        }
        assert!(s.eval(-1.0).approx_eq(pts[0], EPS), "clamped below");
        assert!(s.eval(2.0).approx_eq(pts[3], EPS), "clamped above");
        assert_eq!(s.segment_controls(0)[0], pts[0], "phantom start control duplicates p0");
        assert_eq!(s.segment_controls(99), s.segment_controls(2));
        assert!(s.eval_segment(1, 0.5).approx_eq(s.eval(0.5), EPS));
        let h = 1e-3;
        let num = (s.eval(0.5 + h) - s.eval(0.5 - h)) / (2.0 * h);
        assert!(num.approx_eq(s.derivative(0.5), 2e-2));
        let len = s.length(1e-5);
        let poly = polyline_length(|t| s.eval(t), 3000);
        assert!((len - poly).abs() < 1e-3, "{len} vs {poly}");
    }

    #[test]
    fn closed_spline_wraps() {
        let pts = vec![Vec2::new(1.0, 0.0), Vec2::new(0.0, 1.0), Vec2::new(-1.0, 0.0), Vec2::new(0.0, -1.0)];
        let s = CatmullRomSpline::closed(pts.clone()).unwrap();
        assert_eq!(s.segment_count(), 4);
        assert!(s.eval(0.0).approx_eq(s.eval(1.0), EPS));
        assert!(s.eval(0.25).approx_eq(pts[1], EPS));
        assert_eq!(s.segment_controls(0)[0], pts[3]);
        assert_eq!(s.segment_controls(3)[3], pts[1]);
        // Smooth loop through the unit-circle quadrant points: longer than the inscribed square,
        // shorter than the circle (uniform tangents |m| = 1 < π/2), and matches the polyline.
        let len = s.length(1e-5);
        assert!(len > 4.0 * std::f32::consts::SQRT_2 && len < std::f32::consts::TAU, "{len}");
        let poly = polyline_length(|t| s.eval(t), 4000);
        assert!((len - poly).abs() < 1e-3, "{len} vs {poly}");
    }

    #[test]
    fn arc_length_table_round_trips() {
        let straight = ArcLengthTable::build(|t| Vec2::new(t * t * 10.0, 0.0), 1000);
        assert!((straight.total_length() - 10.0).abs() < 1e-4);
        // s = 10 t²  ⇒ t = sqrt(s / 10)
        for s in [0.1f32, 2.5, 5.0, 9.9] {
            let t = straight.param_at_length(s);
            assert!((t - (s / 10.0).sqrt()).abs() < 1e-3, "s={s}: t={t}");
            assert!((straight.length_at_param(t) - s).abs() < 1e-4);
        }
        assert_eq!(straight.param_at_length(-1.0), 0.0);
        assert_eq!(straight.param_at_length(f32::NAN), 0.0);
        assert_eq!(straight.param_at_length(100.0), 1.0);
        assert_eq!(straight.length_at_param(1.0), straight.total_length());
        assert_eq!(straight.length_at_param(0.0), 0.0);
        let flat = ArcLengthTable::build(|_| 1.0f32, 4);
        assert_eq!(flat.total_length(), 0.0);
        assert_eq!(flat.param_at_length(0.5), 0.0);
        let s = CatmullRomSpline::new(vec![Vec3::ZERO, Vec3::new(4.0, 0.0, 0.0), Vec3::new(4.0, 3.0, 0.0)]).unwrap();
        let tab = s.arc_length_table(256);
        assert!((tab.total_length() - s.length(1e-5)).abs() < 1e-2);
        let mid = s.eval(tab.param_at_length(tab.total_length() * 0.5));
        assert!(mid.is_finite());
    }
}
