//! Narrow-phase contact generation and shape ray casting.

use crate::math::{Ray, Transform, Vec3, closest_point_on_segment, ray_aabb};
use crate::shape::Shape;

/// A single contact point between two shapes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Contact {
    /// World-space contact point.
    pub point: Vec3,
    /// Unit normal pointing from shape A towards shape B.
    pub normal: Vec3,
    /// Penetration depth (positive when overlapping).
    pub depth: f32,
}

/// Closest points between segments `p1q1` and `p2q2`.
pub fn closest_points_segments(p1: Vec3, q1: Vec3, p2: Vec3, q2: Vec3) -> (Vec3, Vec3) {
    let d1 = q1 - p1;
    let d2 = q2 - p2;
    let r = p1 - p2;
    let a = d1.dot(d1);
    let e = d2.dot(d2);
    let f = d2.dot(r);
    let eps = 1.0e-12;
    if a <= eps && e <= eps {
        return (p1, p2);
    }
    let s;
    let t;
    if a <= eps {
        s = 0.0;
        t = (f / e).clamp(0.0, 1.0);
    } else {
        let c = d1.dot(r);
        if e <= eps {
            t = 0.0;
            s = (-c / a).clamp(0.0, 1.0);
        } else {
            let b = d1.dot(d2);
            let denom = a * e - b * b;
            let mut ss = if denom > eps {
                ((b * f - c * e) / denom).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let mut tt = (b * ss + f) / e;
            if tt < 0.0 {
                tt = 0.0;
                ss = (-c / a).clamp(0.0, 1.0);
            } else if tt > 1.0 {
                tt = 1.0;
                ss = ((b - c) / a).clamp(0.0, 1.0);
            }
            s = ss;
            t = tt;
        }
    }
    (p1 + d1 * s, p2 + d2 * t)
}

/// World-space core segment and radius for sphere/capsule shapes.
fn core_segment(shape: &Shape, t: &Transform) -> Option<(Vec3, Vec3, f32)> {
    match *shape {
        Shape::Sphere { radius } => Some((t.pos, t.pos, radius)),
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let up = t.apply_vector(Vec3::Y) * half_height;
            Some((t.pos - up, t.pos + up, radius))
        }
        Shape::Cuboid { .. } => None,
    }
}

fn segment_segment(
    a: (Vec3, Vec3, f32),
    b: (Vec3, Vec3, f32),
) -> Option<Contact> {
    let (c1, c2) = closest_points_segments(a.0, a.1, b.0, b.1);
    let delta = c2 - c1;
    let dist = delta.length();
    let sum = a.2 + b.2;
    if dist >= sum {
        return None;
    }
    let normal = if dist > 1.0e-9 { delta / dist } else { Vec3::Y };
    let depth = sum - dist;
    Some(Contact {
        point: c1 + normal * (a.2 - depth * 0.5),
        normal,
        depth,
    })
}

/// Segment (with radius) versus box; normal points from segment to box.
fn segment_box(seg: (Vec3, Vec3, f32), tb: &Transform, half: Vec3) -> Option<Contact> {
    let r = seg.2;
    let lp = tb.inverse_point(seg.0);
    let lq = tb.inverse_point(seg.1);
    let clampv = |v: Vec3| {
        Vec3::new(
            v.x.clamp(-half.x, half.x),
            v.y.clamp(-half.y, half.y),
            v.z.clamp(-half.z, half.z),
        )
    };
    let mut s = (lp + lq) * 0.5;
    for _ in 0..4 {
        let bp = clampv(s);
        s = closest_point_on_segment(bp, lp, lq);
    }
    let bp = clampv(s);
    let diff = bp - s;
    let d = diff.length();
    let (n_local, depth, pt) = if d > 1.0e-9 {
        if d >= r {
            return None;
        }
        (diff / d, r - d, bp)
    } else {
        let gaps = [half.x - s.x.abs(), half.y - s.y.abs(), half.z - s.z.abs()];
        let mut idx = 0;
        for (i, g) in gaps.iter().enumerate() {
            if *g < gaps[idx] {
                idx = i;
            }
        }
        let sign = if s.get(idx) >= 0.0 { 1.0 } else { -1.0 };
        let mut outward = Vec3::ZERO;
        outward.set(idx, sign);
        (-outward, r + gaps[idx], s)
    };
    Some(Contact {
        point: tb.apply_point(pt),
        normal: tb.apply_vector(n_local),
        depth,
    })
}

fn box_radius(axes: &[Vec3; 3], h: Vec3, l: Vec3) -> f32 {
    axes[0].dot(l).abs() * h.x + axes[1].dot(l).abs() * h.y + axes[2].dot(l).abs() * h.z
}

fn box_box(ta: &Transform, ha: Vec3, tb: &Transform, hb: Vec3) -> Option<Contact> {
    let ua = [
        ta.apply_vector(Vec3::X),
        ta.apply_vector(Vec3::Y),
        ta.apply_vector(Vec3::Z),
    ];
    let ub = [
        tb.apply_vector(Vec3::X),
        tb.apply_vector(Vec3::Y),
        tb.apply_vector(Vec3::Z),
    ];
    let d = tb.pos - ta.pos;
    let mut axes: Vec<Vec3> = ua.iter().chain(ub.iter()).copied().collect();
    for a in &ua {
        for b in &ub {
            let c = a.cross(*b);
            if c.length_sq() > 1.0e-8 {
                axes.push(c.normalized());
            }
        }
    }
    let mut best_depth = f32::INFINITY;
    let mut best_n = Vec3::Y;
    for l in axes {
        let overlap = box_radius(&ua, ha, l) + box_radius(&ub, hb, l) - d.dot(l).abs();
        if overlap <= 0.0 {
            return None;
        }
        if overlap < best_depth - 1.0e-6 {
            best_depth = overlap;
            best_n = if d.dot(l) < 0.0 { -l } else { l };
        }
    }
    let mut pt = tb.pos;
    for (i, u) in ub.iter().enumerate() {
        let s = if best_n.dot(*u) > 0.0 { -1.0 } else { 1.0 };
        pt += *u * (hb.get(i) * s);
    }
    Some(Contact {
        point: pt + best_n * (best_depth * 0.5),
        normal: best_n,
        depth: best_depth,
    })
}

/// Generate a contact between two shapes; the normal points from A to B.
pub fn collide(a: &Shape, ta: &Transform, b: &Shape, tb: &Transform) -> Option<Contact> {
    match (a, b) {
        (Shape::Cuboid { half_extents: ha }, Shape::Cuboid { half_extents: hb }) => {
            box_box(ta, *ha, tb, *hb)
        }
        (Shape::Cuboid { half_extents: ha }, _) => {
            let seg = core_segment(b, tb)?;
            segment_box(seg, ta, *ha).map(|c| Contact {
                normal: -c.normal,
                ..c
            })
        }
        (_, Shape::Cuboid { half_extents: hb }) => {
            let seg = core_segment(a, ta)?;
            segment_box(seg, tb, *hb)
        }
        _ => segment_segment(core_segment(a, ta)?, core_segment(b, tb)?),
    }
}

fn ray_sphere(o: Vec3, d: Vec3, center: Vec3, r: f32, max_t: f32) -> Option<f32> {
    let oc = o - center;
    let c = oc.dot(oc) - r * r;
    if c <= 0.0 {
        return Some(0.0);
    }
    let a = d.dot(d);
    if a < 1.0e-20 {
        return None;
    }
    let b = oc.dot(d);
    let disc = b * b - a * c;
    if disc < 0.0 {
        return None;
    }
    let t = (-b - disc.sqrt()) / a;
    if (0.0..=max_t).contains(&t) { Some(t) } else { None }
}

/// Cast a world-space ray against a shape; returns the hit parameter `t`.
pub fn raycast_shape(ray: &Ray, shape: &Shape, t: &Transform, max_t: f32) -> Option<f32> {
    let o = t.inverse_point(ray.origin);
    let d = t.inverse_vector(ray.dir);
    match *shape {
        Shape::Sphere { radius } => ray_sphere(o, d, Vec3::ZERO, radius, max_t),
        Shape::Cuboid { half_extents } => {
            let local = Ray::new(o, d);
            ray_aabb(&local, &crate::math::Aabb::new(-half_extents, half_extents), max_t)
        }
        Shape::Capsule {
            half_height,
            radius,
        } => {
            let mut best: Option<f32> = None;
            let mut consider = |t: Option<f32>| {
                if let Some(v) = t {
                    best = Some(best.map_or(v, |b| b.min(v)));
                }
            };
            consider(ray_sphere(o, d, Vec3::new(0.0, half_height, 0.0), radius, max_t));
            consider(ray_sphere(o, d, Vec3::new(0.0, -half_height, 0.0), radius, max_t));
            let c = o.x * o.x + o.z * o.z - radius * radius;
            if c <= 0.0 && o.y.abs() <= half_height {
                consider(Some(0.0));
            }
            let a = d.x * d.x + d.z * d.z;
            if a > 1.0e-12 {
                let b = o.x * d.x + o.z * d.z;
                let disc = b * b - a * c;
                if disc >= 0.0 {
                    let th = (-b - disc.sqrt()) / a;
                    if (0.0..=max_t).contains(&th) && (o.y + d.y * th).abs() <= half_height {
                        consider(Some(th));
                    }
                }
            }
            best
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sphere(r: f32) -> Shape {
        Shape::Sphere { radius: r }
    }
    fn cube(h: f32) -> Shape {
        Shape::Cuboid {
            half_extents: Vec3::splat(h),
        }
    }

    #[test]
    fn sphere_sphere_hit() {
        let c = collide(
            &sphere(1.0),
            &Transform::IDENTITY,
            &sphere(1.0),
            &Transform::from_pos(Vec3::new(1.5, 0.0, 0.0)),
        )
        .unwrap();
        assert!((c.depth - 0.5).abs() < 1e-5);
        assert!((c.normal - Vec3::X).length() < 1e-5);
        assert!((c.point.x - 0.75).abs() < 1e-5);
    }

    #[test]
    fn sphere_sphere_miss_and_coincident() {
        let far = Transform::from_pos(Vec3::new(5.0, 0.0, 0.0));
        assert!(collide(&sphere(1.0), &Transform::IDENTITY, &sphere(1.0), &far).is_none());
        let c = collide(
            &sphere(1.0),
            &Transform::IDENTITY,
            &sphere(1.0),
            &Transform::IDENTITY,
        )
        .unwrap();
        assert!((c.normal.length() - 1.0).abs() < 1e-5);
        assert!((c.depth - 2.0).abs() < 1e-5);
    }

    #[test]
    fn sphere_box_both_orders() {
        let tb = Transform::IDENTITY;
        let ts = Transform::from_pos(Vec3::new(1.4, 0.0, 0.0));
        let c = collide(&cube(1.0), &tb, &sphere(0.5), &ts).unwrap();
        assert!((c.depth - 0.1).abs() < 1e-5);
        assert!((c.normal - Vec3::X).length() < 1e-5);
        let c2 = collide(&sphere(0.5), &ts, &cube(1.0), &tb).unwrap();
        assert!((c2.normal + Vec3::X).length() < 1e-5);
    }

    #[test]
    fn sphere_inside_box() {
        let c = collide(
            &sphere(0.1),
            &Transform::from_pos(Vec3::new(0.9, 0.0, 0.0)),
            &cube(1.0),
            &Transform::IDENTITY,
        )
        .unwrap();
        assert!(c.depth > 0.1);
        assert!(c.normal.x < -0.9);
    }

    #[test]
    fn box_box_overlap_and_miss() {
        let c = collide(
            &cube(1.0),
            &Transform::IDENTITY,
            &cube(1.0),
            &Transform::from_pos(Vec3::new(1.5, 0.2, 0.0)),
        )
        .unwrap();
        assert!((c.depth - 0.5).abs() < 1e-5);
        assert!((c.normal - Vec3::X).length() < 1e-5);
        assert!(
            collide(
                &cube(1.0),
                &Transform::IDENTITY,
                &cube(1.0),
                &Transform::from_pos(Vec3::new(2.5, 0.0, 0.0)),
            )
            .is_none()
        );
    }

    #[test]
    fn capsule_capsule_and_box() {
        let cap = Shape::Capsule {
            half_height: 1.0,
            radius: 0.5,
        };
        let c = collide(
            &cap,
            &Transform::IDENTITY,
            &cap,
            &Transform::from_pos(Vec3::new(0.8, 0.5, 0.0)),
        )
        .unwrap();
        assert!((c.depth - 0.2).abs() < 1e-5);
        let c = collide(
            &cap,
            &Transform::from_pos(Vec3::new(0.0, 2.2, 0.0)),
            &cube(1.0),
            &Transform::IDENTITY,
        )
        .unwrap();
        assert!(c.normal.y < -0.9);
        assert!(c.depth > 0.0);
    }

    #[test]
    fn segments_closest() {
        let (a, b) = closest_points_segments(
            Vec3::new(-1.0, 0.0, 0.0),
            Vec3::new(1.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, -1.0),
            Vec3::new(0.0, 1.0, 1.0),
        );
        assert!((a - Vec3::ZERO).length() < 1e-6);
        assert!((b - Vec3::Y).length() < 1e-6);
        let (a, b) = closest_points_segments(Vec3::ZERO, Vec3::ZERO, Vec3::X, Vec3::X);
        assert_eq!((a, b), (Vec3::ZERO, Vec3::X));
    }

    #[test]
    fn ray_sphere_hits() {
        let r = Ray::new(Vec3::new(-5.0, 0.0, 0.0), Vec3::X);
        let t = raycast_shape(&r, &sphere(1.0), &Transform::IDENTITY, 100.0).unwrap();
        assert!((t - 4.0).abs() < 1e-4);
        assert!(raycast_shape(&r, &sphere(1.0), &Transform::IDENTITY, 2.0).is_none());
        let up = Ray::new(Vec3::new(-5.0, 3.0, 0.0), Vec3::X);
        assert!(raycast_shape(&up, &sphere(1.0), &Transform::IDENTITY, 100.0).is_none());
    }

    #[test]
    fn ray_box_and_capsule() {
        let r = Ray::new(Vec3::new(-5.0, 0.0, 0.0), Vec3::X);
        let t = raycast_shape(&r, &cube(1.0), &Transform::IDENTITY, 100.0).unwrap();
        assert!((t - 4.0).abs() < 1e-4);
        let cap = Shape::Capsule {
            half_height: 1.0,
            radius: 0.5,
        };
        let t = raycast_shape(&r, &cap, &Transform::IDENTITY, 100.0).unwrap();
        assert!((t - 4.5).abs() < 1e-4);
        let top = Ray::new(Vec3::new(0.0, 5.0, 0.0), -Vec3::Y);
        let t = raycast_shape(&top, &cap, &Transform::IDENTITY, 100.0).unwrap();
        assert!((t - 3.5).abs() < 1e-4);
        let inside = Ray::new(Vec3::ZERO, Vec3::X);
        assert_eq!(raycast_shape(&inside, &cap, &Transform::IDENTITY, 1.0), Some(0.0));
    }
}
