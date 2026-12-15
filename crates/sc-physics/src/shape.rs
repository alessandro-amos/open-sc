//! Collision shapes: validation, inertia, support functions and bounds.

use crate::math::{Aabb, Transform, Vec3};
use crate::{Error, Result};

/// A convex collision shape defined in local space (centred at the origin).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Shape {
    /// Sphere of the given radius.
    Sphere {
        /// Radius.
        radius: f32,
    },
    /// Box with the given half extents.
    Cuboid {
        /// Half extents along local axes.
        half_extents: Vec3,
    },
    /// Capsule aligned with the local Y axis.
    Capsule {
        /// Half the length of the core segment.
        half_height: f32,
        /// Cap radius.
        radius: f32,
    },
}

impl Shape {
    /// Check that the parameters are finite and positive.
    pub fn validate(&self) -> Result<()> {
        match *self {
            Shape::Sphere { radius } => {
                if !(radius.is_finite() && radius > 0.0) {
                    return Err(Error::InvalidShape("sphere radius must be positive"));
                }
            }
            Shape::Cuboid { half_extents: h } => {
                if !(h.is_finite() && h.x > 0.0 && h.y > 0.0 && h.z > 0.0) {
                    return Err(Error::InvalidShape("box extents must be positive"));
                }
            }
            Shape::Capsule {
                half_height,
                radius,
            } => {
                if !(half_height.is_finite() && half_height >= 0.0) {
                    return Err(Error::InvalidShape("capsule half height invalid"));
                }
                if !(radius.is_finite() && radius > 0.0) {
                    return Err(Error::InvalidShape("capsule radius must be positive"));
                }
            }
        }
        Ok(())
    }

    /// Local-space bounding box.
    pub fn local_aabb(&self) -> Aabb {
        let h = match *self {
            Shape::Sphere { radius } => Vec3::splat(radius),
            Shape::Cuboid { half_extents } => half_extents,
            Shape::Capsule {
                half_height,
                radius,
            } => Vec3::new(radius, half_height + radius, radius),
        };
        Aabb::new(-h, h)
    }

    /// World-space bounding box under transform `t`.
    pub fn aabb(&self, t: &Transform) -> Aabb {
        let h = self.local_aabb().half_extents();
        let m = t.rot.to_mat3();
        let e = Vec3::new(
            m.rows[0].abs().dot(h),
            m.rows[1].abs().dot(h),
            m.rows[2].abs().dot(h),
        );
        Aabb::from_center_half(t.pos, e)
    }

    /// Approximate volume.
    pub fn volume(&self) -> f32 {
        use core::f32::consts::PI;
        match *self {
            Shape::Sphere { radius } => 4.0 / 3.0 * PI * radius * radius * radius,
            Shape::Cuboid { half_extents: h } => 8.0 * h.x * h.y * h.z,
            Shape::Capsule {
                half_height,
                radius,
            } => {
                PI * radius * radius * (2.0 * half_height)
                    + 4.0 / 3.0 * PI * radius * radius * radius
            }
        }
    }

    /// Diagonal of the local inertia tensor for a body of `mass`.
    pub fn inertia_diagonal(&self, mass: f32) -> Vec3 {
        match *self {
            Shape::Sphere { radius } => Vec3::splat(0.4 * mass * radius * radius),
            Shape::Cuboid { half_extents: h } => Vec3::new(
                mass / 3.0 * (h.y * h.y + h.z * h.z),
                mass / 3.0 * (h.x * h.x + h.z * h.z),
                mass / 3.0 * (h.x * h.x + h.y * h.y),
            ),
            Shape::Capsule {
                half_height,
                radius,
            } => {
                let len = 2.0 * half_height + 2.0 * radius;
                let side = mass * (3.0 * radius * radius + len * len) / 12.0;
                Vec3::new(side, 0.5 * mass * radius * radius, side)
            }
        }
    }

    /// Furthest local-space point in direction `dir`.
    pub fn support(&self, dir: Vec3) -> Vec3 {
        let sign = |v: f32| if v < 0.0 { -1.0 } else { 1.0 };
        match *self {
            Shape::Sphere { radius } => dir.normalized() * radius,
            Shape::Cuboid { half_extents: h } => {
                Vec3::new(sign(dir.x) * h.x, sign(dir.y) * h.y, sign(dir.z) * h.z)
            }
            Shape::Capsule {
                half_height,
                radius,
            } => Vec3::new(0.0, sign(dir.y) * half_height, 0.0) + dir.normalized() * radius,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Quat;

    #[test]
    fn validate_ok_and_bad() {
        assert!(Shape::Sphere { radius: 1.0 }.validate().is_ok());
        assert!(Shape::Sphere { radius: 0.0 }.validate().is_err());
        assert!(Shape::Sphere { radius: f32::NAN }.validate().is_err());
        assert!(
            Shape::Cuboid {
                half_extents: Vec3::new(1.0, 0.0, 1.0)
            }
            .validate()
            .is_err()
        );
        assert!(
            Shape::Capsule {
                half_height: -1.0,
                radius: 1.0
            }
            .validate()
            .is_err()
        );
        assert!(
            Shape::Capsule {
                half_height: 0.0,
                radius: 1.0
            }
            .validate()
            .is_ok()
        );
    }

    #[test]
    fn aabb_rotated_box() {
        let s = Shape::Cuboid {
            half_extents: Vec3::new(1.0, 2.0, 3.0),
        };
        let t = Transform::new(
            Vec3::new(5.0, 0.0, 0.0),
            Quat::from_axis_angle(Vec3::Z, core::f32::consts::FRAC_PI_2),
        );
        let b = s.aabb(&t);
        let h = b.half_extents();
        assert!((h.x - 2.0).abs() < 1e-5 && (h.y - 1.0).abs() < 1e-5 && (h.z - 3.0).abs() < 1e-5);
        assert!((b.center().x - 5.0).abs() < 1e-6);
    }

    #[test]
    fn local_aabb_capsule() {
        let b = Shape::Capsule {
            half_height: 1.0,
            radius: 0.5,
        }
        .local_aabb();
        assert_eq!(b.max, Vec3::new(0.5, 1.5, 0.5));
    }

    #[test]
    fn volumes() {
        let v = Shape::Cuboid {
            half_extents: Vec3::splat(1.0),
        }
        .volume();
        assert!((v - 8.0).abs() < 1e-5);
        assert!(Shape::Sphere { radius: 1.0 }.volume() > 4.18);
        assert!(
            Shape::Capsule {
                half_height: 1.0,
                radius: 1.0
            }
            .volume()
                > Shape::Sphere { radius: 1.0 }.volume()
        );
    }

    #[test]
    fn inertia_positive() {
        for s in [
            Shape::Sphere { radius: 1.0 },
            Shape::Cuboid {
                half_extents: Vec3::new(1.0, 2.0, 3.0),
            },
            Shape::Capsule {
                half_height: 1.0,
                radius: 0.5,
            },
        ] {
            let i = s.inertia_diagonal(2.0);
            assert!(i.x > 0.0 && i.y > 0.0 && i.z > 0.0);
        }
        let i = Shape::Sphere { radius: 1.0 }.inertia_diagonal(5.0);
        assert!((i.x - 2.0).abs() < 1e-6);
    }

    #[test]
    fn support_points() {
        let b = Shape::Cuboid {
            half_extents: Vec3::new(1.0, 2.0, 3.0),
        };
        assert_eq!(b.support(Vec3::new(1.0, -1.0, 1.0)), Vec3::new(1.0, -2.0, 3.0));
        let s = Shape::Sphere { radius: 2.0 };
        assert!((s.support(Vec3::X) - Vec3::new(2.0, 0.0, 0.0)).length() < 1e-6);
        assert_eq!(s.support(Vec3::ZERO), Vec3::ZERO);
        let c = Shape::Capsule {
            half_height: 1.0,
            radius: 0.5,
        };
        assert!((c.support(Vec3::Y).y - 1.5).abs() < 1e-6);
    }
}
