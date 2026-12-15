//! Ray, bbox and sphere-sweep queries.

use crate::volume::{Aabb, Placed, Volume, triangle_normal};
use crate::{V3, add, cross, dot, is_finite3, normalize, scale, sub};

/// Collision group bitmask filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GroupFilter {
    /// Bit `g` set means group `g` participates.
    pub mask: u32,
}

impl GroupFilter {
    /// Accepts all groups.
    pub const ALL: Self = GroupFilter { mask: u32::MAX };
    /// Creates a filter from a mask.
    pub fn new(mask: u32) -> Self {
        GroupFilter { mask }
    }
    /// True if `group` passes. Groups >= 32 never pass.
    pub fn passes(&self, group: u32) -> bool {
        group < 32 && (self.mask >> group) & 1 == 1
    }
}

impl Default for GroupFilter {
    fn default() -> Self {
        Self::ALL
    }
}

/// A query hit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit {
    /// Parameter along the query direction (`[0,1]` for segments).
    pub t: f32,
    /// World-space contact point.
    pub point: V3,
    /// World-space unit normal.
    pub normal: V3,
    /// Group of the volume hit.
    pub group: u32,
    /// Index of the top-level volume.
    pub index: usize,
}

/// Ray vs sphere; returns the entry (or exit when starting inside) parameter.
pub fn ray_sphere(o: V3, d: V3, c: V3, r: f32, tmax: f32) -> Option<f32> {
    let a = dot(d, d);
    if a <= 0.0 || r < 0.0 {
        return None;
    }
    let oc = sub(o, c);
    let b = dot(oc, d);
    let cc = dot(oc, oc) - r * r;
    let disc = b * b - a * cc;
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let t0 = (-b - s) / a;
    let t1 = (-b + s) / a;
    let t = if t0 >= 0.0 { t0 } else { t1 };
    if (0.0..=tmax).contains(&t) { Some(t) } else { None }
}

/// Ray vs box (slab method); returns entry parameter (0 if inside).
pub fn ray_aabb(o: V3, d: V3, b: &Aabb, tmax: f32) -> Option<f32> {
    if b.is_empty() {
        return None;
    }
    let mut tmin = 0.0f32;
    let mut tm = tmax;
    for (i, &di) in d.iter().enumerate() {
        if di == 0.0 {
            if o[i] < b.min[i] || o[i] > b.max[i] {
                return None;
            }
        } else {
            let inv = 1.0 / di;
            let t1 = (b.min[i] - o[i]) * inv;
            let t2 = (b.max[i] - o[i]) * inv;
            tmin = tmin.max(t1.min(t2));
            tm = tm.min(t1.max(t2));
            if tmin > tm {
                return None;
            }
        }
    }
    Some(tmin)
}

/// Möller–Trumbore two-sided ray/triangle intersection.
pub fn ray_triangle(o: V3, d: V3, tri: &[V3; 3], tmax: f32) -> Option<f32> {
    let e1 = sub(tri[1], tri[0]);
    let e2 = sub(tri[2], tri[0]);
    let p = cross(d, e2);
    let det = dot(e1, p);
    if det.abs() < 1e-12 {
        return None;
    }
    let inv = 1.0 / det;
    let tv = sub(o, tri[0]);
    let u = dot(tv, p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = cross(tv, e1);
    let v = dot(d, q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = dot(e2, q) * inv;
    if (0.0..=tmax).contains(&t) { Some(t) } else { None }
}

/// Triangle hit, optionally against the plane-offset (inflated) triangle used by sweeps.
/// Returns `(t, normal facing against d)`.
pub fn triangle_hit(o: V3, d: V3, tri: &[V3; 3], tmax: f32, inflate: f32) -> Option<(f32, V3)> {
    let e1 = sub(tri[1], tri[0]);
    let e2 = sub(tri[2], tri[0]);
    let n = normalize(cross(e1, e2))?;
    let t = if inflate <= 0.0 {
        ray_triangle(o, d, tri, tmax)?
    } else {
        let side = dot(sub(o, tri[0]), n);
        let s = if side >= 0.0 { 1.0 } else { -1.0 };
        let denom = dot(d, n);
        if denom.abs() < 1e-12 {
            return None;
        }
        let t = (s * inflate - side) / denom;
        if !(0.0..=tmax).contains(&t) {
            return None;
        }
        let p = sub(add(o, scale(d, t)), scale(n, s * inflate));
        let v = sub(p, tri[0]);
        let d00 = dot(e1, e1);
        let d01 = dot(e1, e2);
        let d11 = dot(e2, e2);
        let d20 = dot(v, e1);
        let d21 = dot(v, e2);
        let den = d00 * d11 - d01 * d01;
        if den.abs() < 1e-20 {
            return None;
        }
        let bv = (d11 * d20 - d01 * d21) / den;
        let bw = (d00 * d21 - d01 * d20) / den;
        if bv < 0.0 || bw < 0.0 || bv + bw > 1.0 {
            return None;
        }
        t
    };
    let nn = if dot(n, d) > 0.0 { scale(n, -1.0) } else { n };
    Some((t, nn))
}

/// Ray vs capsule with segment `p0..p1` and radius `r`.
pub fn ray_capsule(o: V3, d: V3, p0: V3, p1: V3, r: f32, tmax: f32) -> Option<f32> {
    let ba = sub(p1, p0);
    let oc = sub(o, p0);
    let baba = dot(ba, ba);
    let mut best: Option<f32> = None;
    let mut consider = |t: Option<f32>| {
        if let Some(t) = t
            && best.is_none_or(|b| t < b)
        {
            best = Some(t);
        }
    };
    if baba > 1e-12 {
        let bard = dot(ba, d);
        let baoc = dot(ba, oc);
        let a = baba - bard * bard;
        let b = baba * dot(oc, d) - baoc * bard;
        let c = baba * dot(oc, oc) - baoc * baoc - r * r * baba;
        let h = b * b - a * c;
        if h >= 0.0 && a > 1e-12 {
            let t = (-b - h.sqrt()) / a;
            let y = baoc + t * bard;
            if y > 0.0 && y < baba && (0.0..=tmax).contains(&t) {
                consider(Some(t));
            }
        }
    }
    consider(ray_sphere(o, d, p0, r, tmax));
    consider(ray_sphere(o, d, p1, r, tmax));
    best
}

/// Ray vs Y-axis cylinder centered at the origin.
pub fn ray_cylinder(o: V3, d: V3, r: f32, hh: f32, tmax: f32) -> Option<f32> {
    let mut best: Option<f32> = None;
    let mut consider = |t: f32| {
        if (0.0..=tmax).contains(&t) && best.is_none_or(|b| t < b) {
            best = Some(t);
        }
    };
    let a = d[0] * d[0] + d[2] * d[2];
    if a > 1e-12 {
        let b = o[0] * d[0] + o[2] * d[2];
        let c = o[0] * o[0] + o[2] * o[2] - r * r;
        let disc = b * b - a * c;
        if disc >= 0.0 {
            let t = (-b - disc.sqrt()) / a;
            if (o[1] + t * d[1]).abs() <= hh {
                consider(t);
            }
        }
    }
    if d[1] != 0.0 {
        for sign in [1.0f32, -1.0] {
            let t = (sign * hh - o[1]) / d[1];
            let x = o[0] + t * d[0];
            let z = o[2] + t * d[2];
            if x * x + z * z <= r * r {
                consider(t);
            }
        }
    }
    best
}

fn push_hit(out: &mut Vec<Hit>, t: f32, normal: V3, group: u32) {
    out.push(Hit { t, point: [0.0; 3], normal, group, index: 0 });
}

fn collect_hits(p: &Placed, o: V3, d: V3, tmax: f32, inflate: f32, f: GroupFilter, out: &mut Vec<Hit>) {
    if !f.passes(p.group) {
        return;
    }
    let lo = p.transform.inverse_point(o);
    let ld = p.transform.inverse_vector(d);
    let start = out.len();
    let at = |t: f32| add(lo, scale(ld, t));
    let simple = |t: Option<f32>, out: &mut Vec<Hit>| {
        if let Some(t) = t {
            let n = normalize(p.volume.normal_at(at(t))).unwrap_or([0.0, 1.0, 0.0]);
            push_hit(out, t, n, p.group);
        }
    };
    match &p.volume {
        Volume::Sphere { radius } => {
            simple(ray_sphere(lo, ld, [0.0; 3], radius + inflate, tmax), out)
        }
        Volume::Capsule { radius, half_height } => simple(
            ray_capsule(lo, ld, [0.0, -half_height, 0.0], [0.0, *half_height, 0.0], radius + inflate, tmax),
            out,
        ),
        Volume::Box { half_extents } => {
            let h = add(*half_extents, [inflate; 3]);
            let b = Aabb { min: scale(h, -1.0), max: h };
            simple(ray_aabb(lo, ld, &b, tmax), out)
        }
        Volume::Cylinder { radius, half_height } => simple(
            ray_cylinder(lo, ld, radius + inflate, half_height + inflate, tmax),
            out,
        ),
        Volume::Triangle { vertices } => {
            if let Some((t, n)) = triangle_hit(lo, ld, vertices, tmax, inflate) {
                push_hit(out, t, n, p.group);
            }
        }
        Volume::Mesh(m) => {
            if let Some((t, n)) = m.raycast(lo, ld, tmax, inflate) {
                push_hit(out, t, n, p.group);
            }
        }
        Volume::Aggregate(children) => {
            for c in children {
                collect_hits(c, lo, ld, tmax, inflate, f, out);
            }
        }
    }
    for h in &mut out[start..] {
        h.normal = normalize(p.transform.apply_vector(h.normal)).unwrap_or(h.normal);
    }
    // keep helper used for triangle normal fallback consistency
    let _ = triangle_normal;
}

/// Casts `o + t*d` (`t` in `[0, tmax]`) against all volumes; hits sorted by `t`.
/// `inflate > 0` sweeps a sphere of that radius.
pub fn raycast_all(volumes: &[Placed], o: V3, d: V3, tmax: f32, inflate: f32, f: GroupFilter) -> Vec<Hit> {
    let mut out = Vec::new();
    if !is_finite3(o) || !is_finite3(d) || !tmax.is_finite() || !inflate.is_finite() {
        return out;
    }
    for (i, p) in volumes.iter().enumerate() {
        let start = out.len();
        collect_hits(p, o, d, tmax, inflate, f, &mut out);
        for h in &mut out[start..] {
            h.index = i;
            h.point = add(o, scale(d, h.t));
        }
    }
    out.sort_by(|a, b| a.t.total_cmp(&b.t).then(a.index.cmp(&b.index)));
    out
}

/// Line segment query (`t` in `[0,1]` from `start` to `end`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LineQuery {
    /// Segment start.
    pub start: V3,
    /// Segment end.
    pub end: V3,
    /// Group filter.
    pub filter: GroupFilter,
    /// Maximum hits returned by `all` (0 = unlimited).
    pub max_hits: usize,
}

impl LineQuery {
    /// Creates a query with no filtering.
    pub fn new(start: V3, end: V3) -> Self {
        LineQuery { start, end, filter: GroupFilter::ALL, max_hits: 0 }
    }
    /// Sets the group filter.
    pub fn with_filter(mut self, filter: GroupFilter) -> Self {
        self.filter = filter;
        self
    }
    /// Sets the hit limit.
    pub fn with_max_hits(mut self, n: usize) -> Self {
        self.max_hits = n;
        self
    }
    /// All hits sorted by distance.
    pub fn all(&self, volumes: &[Placed]) -> Vec<Hit> {
        let mut h = raycast_all(volumes, self.start, sub(self.end, self.start), 1.0, 0.0, self.filter);
        if self.max_hits > 0 {
            h.truncate(self.max_hits);
        }
        h
    }
    /// Closest hit.
    pub fn closest(&self, volumes: &[Placed]) -> Option<Hit> {
        self.all(volumes).into_iter().next()
    }
}

/// Box overlap query.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BBoxQuery {
    /// Query box.
    pub bbox: Aabb,
    /// Group filter.
    pub filter: GroupFilter,
}

impl BBoxQuery {
    /// Creates a query.
    pub fn new(bbox: Aabb, filter: GroupFilter) -> Self {
        BBoxQuery { bbox, filter }
    }
    /// Indices of top-level volumes whose bounds overlap the query box.
    pub fn overlaps(&self, volumes: &[Placed]) -> Vec<usize> {
        volumes
            .iter()
            .enumerate()
            .filter(|(_, p)| self.filter.passes(p.group) && p.world_bbox().overlaps(&self.bbox))
            .map(|(i, _)| i)
            .collect()
    }
}

/// Sphere sweep (conservative: inflated shapes, triangle plane offset).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SphereSweepQuery {
    /// Initial sphere center.
    pub center: V3,
    /// Sphere radius.
    pub radius: f32,
    /// Total displacement.
    pub delta: V3,
    /// Group filter.
    pub filter: GroupFilter,
}

impl SphereSweepQuery {
    /// Creates a sweep query.
    pub fn new(center: V3, radius: f32, delta: V3) -> Self {
        SphereSweepQuery { center, radius, delta, filter: GroupFilter::ALL }
    }
    /// All hits sorted by `t`; `point` is the contact on the swept sphere surface.
    pub fn sweep(&self, volumes: &[Placed]) -> Vec<Hit> {
        let mut h = raycast_all(volumes, self.center, self.delta, 1.0, self.radius.max(0.0), self.filter);
        for x in &mut h {
            x.point = sub(add(self.center, scale(self.delta, x.t)), scale(x.normal, self.radius));
        }
        h
    }
    /// Earliest hit.
    pub fn closest(&self, volumes: &[Placed]) -> Option<Hit> {
        self.sweep(volumes).into_iter().next()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::volume::Transform;

    fn sphere_at(z: f32, group: u32) -> Placed {
        Placed::new(Volume::Sphere { radius: 1.0 }, Transform::from_translation([0.0, 0.0, z]), group)
    }

    #[test]
    fn sphere_ray() {
        assert_eq!(ray_sphere([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], [0.0; 3], 1.0, 100.0), Some(4.0));
        assert_eq!(ray_sphere([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], [0.0; 3], 1.0, 2.0), None);
        assert_eq!(ray_sphere([0.0, 5.0, -5.0], [0.0, 0.0, 1.0], [0.0; 3], 1.0, 100.0), None);
        assert_eq!(ray_sphere([0.0; 3], [0.0; 3], [0.0; 3], 1.0, 1.0), None);
        assert_eq!(ray_sphere([0.0, 0.0, 5.0], [0.0, 0.0, 1.0], [0.0; 3], 1.0, 100.0), None);
    }

    #[test]
    fn sphere_ray_from_inside() {
        let t = ray_sphere([0.0; 3], [0.0, 0.0, 1.0], [0.0; 3], 1.0, 10.0).unwrap();
        assert!((t - 1.0).abs() < 1e-6);
    }

    #[test]
    fn box_ray() {
        let b = Aabb { min: [-1.0; 3], max: [1.0; 3] };
        assert_eq!(ray_aabb([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], &b, 100.0), Some(4.0));
        assert_eq!(ray_aabb([0.0, 3.0, -5.0], [0.0, 0.0, 1.0], &b, 100.0), None);
        assert_eq!(ray_aabb([0.0; 3], [0.0, 0.0, 1.0], &b, 100.0), Some(0.0));
        assert_eq!(ray_aabb([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], &b, 1.0), None);
        assert_eq!(ray_aabb([0.0; 3], [1.0; 3], &Aabb::EMPTY, 1.0), None);
    }

    #[test]
    fn triangle_ray() {
        let tri = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        assert_eq!(ray_triangle([0.0, 0.0, -1.0], [0.0, 0.0, 1.0], &tri, 10.0), Some(1.0));
        assert_eq!(ray_triangle([0.0, 0.0, 1.0], [0.0, 0.0, -1.0], &tri, 10.0), Some(1.0));
        assert_eq!(ray_triangle([5.0, 0.0, -1.0], [0.0, 0.0, 1.0], &tri, 10.0), None);
        assert_eq!(ray_triangle([0.0, 0.0, -1.0], [1.0, 0.0, 0.0], &tri, 10.0), None);
        assert_eq!(ray_triangle([0.0, 0.0, -1.0], [0.0, 0.0, 1.0], &tri, 0.5), None);
    }

    #[test]
    fn triangle_hit_normal_faces_ray() {
        let tri = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        let (_, n) = triangle_hit([0.0, 0.0, -1.0], [0.0, 0.0, 1.0], &tri, 10.0, 0.0).unwrap();
        assert_eq!(n, [0.0, 0.0, -1.0]);
        let (_, n) = triangle_hit([0.0, 0.0, 1.0], [0.0, 0.0, -1.0], &tri, 10.0, 0.0).unwrap();
        assert_eq!(n, [0.0, 0.0, 1.0]);
    }

    #[test]
    fn triangle_hit_inflated_and_degenerate() {
        let tri = [[-1.0, -1.0, 0.0], [1.0, -1.0, 0.0], [0.0, 1.0, 0.0]];
        let (t, _) = triangle_hit([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], &tri, 10.0, 0.5).unwrap();
        assert!((t - 4.5).abs() < 1e-5);
        assert!(triangle_hit([0.0; 3], [0.0, 0.0, 1.0], &[[0.0; 3]; 3], 1.0, 0.0).is_none());
    }

    #[test]
    fn capsule_ray() {
        let t = ray_capsule([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 0.5, 100.0).unwrap();
        assert!((t - 4.5).abs() < 1e-5);
        let t = ray_capsule([0.0, 5.0, 0.0], [0.0, -1.0, 0.0], [0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 0.5, 100.0).unwrap();
        assert!((t - 3.5).abs() < 1e-5);
        assert!(ray_capsule([-5.0, 3.0, 0.0], [1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 1.0, 0.0], 0.5, 100.0).is_none());
    }

    #[test]
    fn capsule_degenerate_is_sphere() {
        let t = ray_capsule([0.0, 0.0, -5.0], [0.0, 0.0, 1.0], [0.0; 3], [0.0; 3], 1.0, 100.0);
        assert_eq!(t, Some(4.0));
    }

    #[test]
    fn cylinder_ray() {
        assert_eq!(ray_cylinder([-5.0, 0.0, 0.0], [1.0, 0.0, 0.0], 1.0, 1.0, 100.0), Some(4.0));
        assert_eq!(ray_cylinder([0.0, 5.0, 0.0], [0.0, -1.0, 0.0], 1.0, 1.0, 100.0), Some(4.0));
        assert_eq!(ray_cylinder([-5.0, 3.0, 0.0], [1.0, 0.0, 0.0], 1.0, 1.0, 100.0), None);
    }

    #[test]
    fn group_filter() {
        let f = GroupFilter::new(1 << 3);
        assert!(f.passes(3));
        assert!(!f.passes(2));
        assert!(!f.passes(40));
        assert!(GroupFilter::default().passes(31));
        assert!(!GroupFilter::ALL.passes(32));
    }

    #[test]
    fn line_query_closest() {
        let vols = vec![sphere_at(20.0, 0), sphere_at(5.0, 0)];
        let h = LineQuery::new([0.0; 3], [0.0, 0.0, 30.0]).closest(&vols).unwrap();
        assert_eq!(h.index, 1);
        assert!((h.t - 4.0 / 30.0).abs() < 1e-5);
        assert!((h.point[2] - 4.0).abs() < 1e-4);
        assert_eq!(h.normal, [0.0, 0.0, -1.0]);
    }

    #[test]
    fn line_query_all_sorted_and_limited() {
        let vols = vec![sphere_at(20.0, 0), sphere_at(5.0, 0)];
        let q = LineQuery::new([0.0; 3], [0.0, 0.0, 30.0]);
        let all = q.all(&vols);
        assert_eq!(all.len(), 2);
        assert!(all[0].t < all[1].t);
        assert_eq!(q.with_max_hits(1).all(&vols).len(), 1);
    }

    #[test]
    fn line_query_filter() {
        let vols = vec![sphere_at(5.0, 2)];
        let q = LineQuery::new([0.0; 3], [0.0, 0.0, 10.0]);
        assert!(q.with_filter(GroupFilter::new(1)).closest(&vols).is_none());
        assert!(q.with_filter(GroupFilter::new(1 << 2)).closest(&vols).is_some());
    }

    #[test]
    fn line_query_non_finite() {
        let vols = vec![sphere_at(5.0, 0)];
        assert!(LineQuery::new([f32::NAN; 3], [0.0; 3]).all(&vols).is_empty());
        assert!(LineQuery::new([0.0; 3], [0.0; 3]).all(&vols).is_empty());
        assert!(LineQuery::new([0.0; 3], [0.0, 0.0, 1.0]).all(&[]).is_empty());
    }

    #[test]
    fn aggregate_line_query() {
        let agg = Placed::new(
            Volume::Aggregate(vec![sphere_at(2.0, 0)]),
            Transform::from_translation([0.0, 0.0, 10.0]),
            0,
        );
        let h = LineQuery::new([0.0; 3], [0.0, 0.0, 20.0]).closest(&[agg]).unwrap();
        assert!((h.t - 0.55).abs() < 1e-5);
    }

    #[test]
    fn box_and_cylinder_line() {
        let b = Placed::new(Volume::Box { half_extents: [1.0; 3] }, Transform::from_translation([0.0, 0.0, 5.0]), 0);
        let h = LineQuery::new([0.0; 3], [0.0, 0.0, 10.0]).closest(&[b]).unwrap();
        assert!((h.t - 0.4).abs() < 1e-6);
        assert_eq!(h.normal, [0.0, 0.0, -1.0]);
        let c = Placed::new(Volume::Cylinder { radius: 1.0, half_height: 1.0 }, Transform::from_translation([5.0, 0.0, 0.0]), 0);
        let h = LineQuery::new([0.0; 3], [10.0, 0.0, 0.0]).closest(&[c]).unwrap();
        assert!((h.t - 0.4).abs() < 1e-6);
    }

    #[test]
    fn rotated_box_hit() {
        let b = Placed::new(
            Volume::Box { half_extents: [1.0, 1.0, 3.0] },
            Transform::rotation_y(core::f32::consts::FRAC_PI_2, [0.0; 3]),
            0,
        );
        // Long axis now along world X.
        let h = LineQuery::new([-10.0, 0.0, 0.0], [10.0, 0.0, 0.0]).closest(&[b]).unwrap();
        assert!((h.point[0] + 3.0).abs() < 1e-3);
    }

    #[test]
    fn bbox_query() {
        let vols = vec![sphere_at(0.0, 0), sphere_at(50.0, 1)];
        let q = Aabb { min: [-2.0; 3], max: [2.0; 3] };
        assert_eq!(BBoxQuery::new(q, GroupFilter::ALL).overlaps(&vols), vec![0]);
        let q2 = Aabb { min: [-2.0, -2.0, 40.0], max: [2.0, 2.0, 60.0] };
        assert_eq!(BBoxQuery::new(q2, GroupFilter::ALL).overlaps(&vols), vec![1]);
        assert!(BBoxQuery::new(q2, GroupFilter::new(1)).overlaps(&vols).is_empty());
    }

    #[test]
    fn sphere_sweep_hits_inflated() {
        let vols = vec![sphere_at(5.0, 0)];
        let q = SphereSweepQuery::new([0.0; 3], 1.0, [0.0, 0.0, 10.0]);
        let h = q.closest(&vols).unwrap();
        assert!((h.t - 0.3).abs() < 1e-5);
        assert!((h.point[2] - 4.0).abs() < 1e-4);
    }

    #[test]
    fn sphere_sweep_miss_and_plane() {
        let vols = vec![sphere_at(5.0, 0)];
        assert!(SphereSweepQuery::new([5.0, 0.0, 0.0], 0.5, [0.0, 0.0, 10.0]).closest(&vols).is_none());
        let tri = Placed::new(
            Volume::Triangle { vertices: [[-5.0, 0.0, -5.0], [5.0, 0.0, -5.0], [0.0, 0.0, 5.0]] },
            Transform::IDENTITY,
            0,
        );
        let h = SphereSweepQuery::new([0.0, 5.0, 0.0], 1.0, [0.0, -10.0, 0.0]).closest(&[tri]).unwrap();
        assert!((h.t - 0.4).abs() < 1e-5);
    }

    #[test]
    fn mesh_volume_line_query() {
        let mesh = crate::kdtree::TriangleMeshVolume::new(
            vec![[-5.0, 0.0, -5.0], [5.0, 0.0, -5.0], [0.0, 0.0, 5.0]],
            vec![[0, 1, 2]],
        )
        .unwrap();
        let p = Placed::new(Volume::Mesh(mesh), Transform::IDENTITY, 0);
        let h = LineQuery::new([0.0, 4.0, 0.0], [0.0, -4.0, 0.0]).closest(&[p]).unwrap();
        assert!((h.t - 0.5).abs() < 1e-6);
        assert_eq!(h.normal, [0.0, 1.0, 0.0]);
    }
}
