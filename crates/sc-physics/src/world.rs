//! Rigid bodies and a fixed-timestep dynamics world.

use std::collections::BTreeMap;

use crate::broad::Broadphase;
use crate::math::{Mat3, Ray, Transform, Vec3};
use crate::narrow::{Contact, collide, raycast_shape};
use crate::shape::Shape;
use crate::{Error, Result};

/// A rigid body.
#[derive(Clone, Debug, PartialEq)]
pub struct Body {
    /// Collision shape.
    pub shape: Shape,
    /// World transform.
    pub transform: Transform,
    /// Linear velocity.
    pub linear_velocity: Vec3,
    /// Angular velocity (world frame).
    pub angular_velocity: Vec3,
    /// Inverse mass (zero for static bodies).
    pub inv_mass: f32,
    /// Diagonal of the local inverse inertia tensor.
    pub inv_inertia: Vec3,
    /// Restitution coefficient in `[0, 1]`.
    pub restitution: f32,
    /// Collision group bits.
    pub group: u32,
    /// Collision mask bits.
    pub mask: u32,
}

impl Body {
    /// Create a body; `mass == 0` makes it static.
    pub fn new(shape: Shape, transform: Transform, mass: f32) -> Result<Body> {
        shape.validate()?;
        if !(mass.is_finite() && mass >= 0.0) {
            return Err(Error::InvalidBody("mass must be finite and non-negative"));
        }
        if !(transform.pos.is_finite()) {
            return Err(Error::InvalidBody("position must be finite"));
        }
        let (inv_mass, inv_inertia) = if mass > 0.0 {
            let i = shape.inertia_diagonal(mass);
            (1.0 / mass, Vec3::new(1.0 / i.x, 1.0 / i.y, 1.0 / i.z))
        } else {
            (0.0, Vec3::ZERO)
        };
        Ok(Body {
            shape,
            transform,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            inv_mass,
            inv_inertia,
            restitution: 0.0,
            group: 1,
            mask: u32::MAX,
        })
    }

    /// True when the body never moves.
    pub fn is_static(&self) -> bool {
        self.inv_mass == 0.0
    }

    /// Apply the world-frame inverse inertia tensor to `v`.
    pub fn inv_inertia_apply(&self, v: Vec3) -> Vec3 {
        let m = self.transform.rot.to_mat3();
        m.mul_mat(&Mat3::from_diagonal(self.inv_inertia))
            .mul_mat(&m.transpose())
            .mul_vec(v)
    }
}

/// A dynamics world with fixed-timestep stepping.
#[derive(Clone, Debug)]
pub struct World {
    /// Gravity acceleration.
    pub gravity: Vec3,
    bodies: BTreeMap<u32, Body>,
    broad: Broadphase,
    contacts: usize,
}

impl World {
    /// Create an empty world.
    pub fn new(gravity: Vec3) -> World {
        World {
            gravity,
            bodies: BTreeMap::new(),
            broad: Broadphase::new(),
            contacts: 0,
        }
    }

    /// Number of bodies.
    pub fn body_count(&self) -> usize {
        self.bodies.len()
    }

    /// Contacts resolved during the last step.
    pub fn contact_count(&self) -> usize {
        self.contacts
    }

    /// Add a body, returning its id.
    pub fn add_body(&mut self, body: Body) -> Result<u32> {
        body.shape.validate()?;
        let id = self
            .broad
            .insert(body.shape.aabb(&body.transform), body.group, body.mask);
        self.bodies.insert(id, body);
        Ok(id)
    }

    /// Remove a body.
    pub fn remove_body(&mut self, id: u32) -> Result<Body> {
        let b = self.bodies.remove(&id).ok_or(Error::InvalidHandle(id))?;
        self.broad.remove(id)?;
        Ok(b)
    }

    /// Borrow a body.
    pub fn body(&self, id: u32) -> Result<&Body> {
        self.bodies.get(&id).ok_or(Error::InvalidHandle(id))
    }

    /// Mutably borrow a body.
    pub fn body_mut(&mut self, id: u32) -> Result<&mut Body> {
        self.bodies.get_mut(&id).ok_or(Error::InvalidHandle(id))
    }

    /// Closest ray hit as `(body id, t)`.
    pub fn raycast(&self, ray: &Ray, max_t: f32) -> Option<(u32, f32)> {
        let mut best: Option<(u32, f32)> = None;
        for (id, b) in &self.bodies {
            if let Some(t) = raycast_shape(ray, &b.shape, &b.transform, max_t)
                && best.is_none_or(|(_, bt)| t < bt)
            {
                best = Some((*id, t));
            }
        }
        best
    }

    /// Advance the simulation by `dt` seconds.
    pub fn step(&mut self, dt: f32) {
        let g = self.gravity;
        for b in self.bodies.values_mut() {
            if b.is_static() {
                continue;
            }
            b.linear_velocity += g * dt;
            b.transform.pos += b.linear_velocity * dt;
            b.transform.rot = b.transform.rot.integrate(b.angular_velocity, dt);
        }
        for (id, b) in &self.bodies {
            // Ids are kept in sync with the broadphase, so this cannot fail.
            let _ = self.broad.update(*id, b.shape.aabb(&b.transform));
        }
        self.contacts = 0;
        for (ia, ib) in self.broad.pairs() {
            let (Some(a), Some(b)) = (self.bodies.get(&ia), self.bodies.get(&ib)) else {
                continue;
            };
            if a.is_static() && b.is_static() {
                continue;
            }
            if let Some(c) = collide(&a.shape, &a.transform, &b.shape, &b.transform) {
                self.resolve(ia, ib, &c);
                self.contacts += 1;
            }
        }
    }

    fn resolve(&mut self, ia: u32, ib: u32, c: &Contact) {
        let (Some(a), Some(b)) = (self.bodies.get(&ia).cloned(), self.bodies.get(&ib).cloned())
        else {
            return;
        };
        let n = c.normal;
        let ra = c.point - a.transform.pos;
        let rb = c.point - b.transform.pos;
        let va = a.linear_velocity + a.angular_velocity.cross(ra);
        let vb = b.linear_velocity + b.angular_velocity.cross(rb);
        let vn = (vb - va).dot(n);
        let ka = a.inv_inertia_apply(ra.cross(n)).cross(ra).dot(n);
        let kb = b.inv_inertia_apply(rb.cross(n)).cross(rb).dot(n);
        let k = a.inv_mass + b.inv_mass + ka + kb;
        let mut la = a.linear_velocity;
        let mut aa = a.angular_velocity;
        let mut lb = b.linear_velocity;
        let mut ab = b.angular_velocity;
        if vn < 0.0 && k > 1.0e-12 {
            let e = a.restitution.min(b.restitution);
            let j = -(1.0 + e) * vn / k;
            let p = n * j;
            la -= p * a.inv_mass;
            aa -= a.inv_inertia_apply(ra.cross(p));
            lb += p * b.inv_mass;
            ab += b.inv_inertia_apply(rb.cross(p));
        }
        let inv_sum = a.inv_mass + b.inv_mass;
        let corr = if inv_sum > 0.0 {
            (c.depth - 0.01).max(0.0) / inv_sum * 0.4
        } else {
            0.0
        };
        if let Some(x) = self.bodies.get_mut(&ia) {
            x.linear_velocity = la;
            x.angular_velocity = aa;
            x.transform.pos -= n * (corr * a.inv_mass);
        }
        if let Some(x) = self.bodies.get_mut(&ib) {
            x.linear_velocity = lb;
            x.angular_velocity = ab;
            x.transform.pos += n * (corr * b.inv_mass);
        }
    }
}

impl Default for World {
    fn default() -> Self {
        World::new(Vec3::new(0.0, -9.81, 0.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ground() -> Body {
        Body::new(
            Shape::Cuboid {
                half_extents: Vec3::new(10.0, 1.0, 10.0),
            },
            Transform::from_pos(Vec3::new(0.0, -1.0, 0.0)),
            0.0,
        )
        .unwrap()
    }

    fn ball(y: f32) -> Body {
        Body::new(
            Shape::Sphere { radius: 0.5 },
            Transform::from_pos(Vec3::new(0.0, y, 0.0)),
            1.0,
        )
        .unwrap()
    }

    #[test]
    fn body_validation() {
        let s = Shape::Sphere { radius: 1.0 };
        assert!(Body::new(s, Transform::IDENTITY, -1.0).is_err());
        assert!(Body::new(s, Transform::IDENTITY, f32::NAN).is_err());
        assert!(Body::new(Shape::Sphere { radius: 0.0 }, Transform::IDENTITY, 1.0).is_err());
        assert!(
            Body::new(s, Transform::from_pos(Vec3::splat(f32::INFINITY)), 1.0).is_err()
        );
        assert!(Body::new(s, Transform::IDENTITY, 0.0).unwrap().is_static());
    }

    #[test]
    fn add_remove_handles() {
        let mut w = World::default();
        let id = w.add_body(ball(0.0)).unwrap();
        assert_eq!(w.body_count(), 1);
        assert!(w.body(id).is_ok());
        w.body_mut(id).unwrap().restitution = 0.5;
        assert!(w.remove_body(id).is_ok());
        assert_eq!(w.remove_body(id), Err(Error::InvalidHandle(id)));
        assert!(w.body(id).is_err());
        assert!(w.body_mut(id).is_err());
    }

    #[test]
    fn free_fall() {
        let mut w = World::default();
        let id = w.add_body(ball(10.0)).unwrap();
        for _ in 0..60 {
            w.step(1.0 / 60.0);
        }
        let y = w.body(id).unwrap().transform.pos.y;
        assert!(y < 6.0 && y > 4.0);
    }

    #[test]
    fn ball_rests_on_ground() {
        let mut w = World::default();
        w.add_body(ground()).unwrap();
        let id = w.add_body(ball(2.0)).unwrap();
        for _ in 0..300 {
            w.step(1.0 / 60.0);
        }
        let b = w.body(id).unwrap();
        assert!(b.transform.pos.y > 0.4 && b.transform.pos.y < 0.6);
        assert!(b.linear_velocity.is_finite());
        assert!(w.contact_count() <= 1);
    }

    #[test]
    fn static_bodies_stay() {
        let mut w = World::default();
        let g = w.add_body(ground()).unwrap();
        for _ in 0..10 {
            w.step(0.1);
        }
        assert_eq!(w.body(g).unwrap().transform.pos, Vec3::new(0.0, -1.0, 0.0));
    }

    #[test]
    fn bounce_with_restitution() {
        let mut w = World::new(Vec3::ZERO);
        let mut g = ground();
        g.restitution = 1.0;
        w.add_body(g).unwrap();
        let mut b = ball(0.45);
        b.restitution = 1.0;
        b.linear_velocity = Vec3::new(0.0, -2.0, 0.0);
        let id = w.add_body(b).unwrap();
        w.step(1.0 / 60.0);
        assert!(w.body(id).unwrap().linear_velocity.y > 1.0);
    }

    #[test]
    fn raycast_picks_closest() {
        let mut w = World::default();
        let a = w.add_body(ball(0.0)).unwrap();
        let mut far = ball(0.0);
        far.transform.pos = Vec3::new(5.0, 0.0, 0.0);
        w.add_body(far).unwrap();
        let r = Ray::new(Vec3::new(-5.0, 0.0, 0.0), Vec3::X);
        let (id, t) = w.raycast(&r, 100.0).unwrap();
        assert_eq!(id, a);
        assert!((t - 4.5).abs() < 1e-4);
        assert!(w.raycast(&Ray::new(Vec3::new(0.0, 9.0, 0.0), Vec3::X), 10.0).is_none());
    }

    #[test]
    fn inertia_apply_identity_rot() {
        let b = ball(0.0);
        let v = b.inv_inertia_apply(Vec3::new(1.0, 0.0, 0.0));
        assert!(v.x > 0.0 && v.y == 0.0);
        let mut b2 = b.clone();
        b2.transform.rot = Quat::from_axis_angle(Vec3::Z, 1.0);
        assert!((b2.inv_inertia_apply(Vec3::X) - v).length() < 1e-4);
    }

    #[test]
    fn deterministic_runs() {
        let run = || {
            let mut w = World::default();
            w.add_body(ground()).unwrap();
            let id = w.add_body(ball(3.0)).unwrap();
            for _ in 0..120 {
                w.step(1.0 / 60.0);
            }
            w.body(id).unwrap().transform.pos
        };
        assert_eq!(run(), run());
    }
}
