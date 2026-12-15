#![forbid(unsafe_code)]
//! `sc-physics`: a deterministic rigid-body collision and dynamics subset.
//!
//! The crate is organised as:
//! * [`math`]: vectors, quaternions, matrices, transforms, AABBs and rays.
//! * [`shape`]: collision shapes, inertia tensors, support functions, AABBs.
//! * [`narrow`]: narrow-phase contact generation and ray casting.
//! * [`broad`]: sweep-and-prune broadphase with filter groups/masks.
//! * [`world`]: rigid bodies and the fixed-timestep dynamics world.

pub mod broad;
pub mod math;
pub mod narrow;
pub mod shape;
pub mod world;

use core::fmt;

/// Errors produced by the physics crate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A collision shape has invalid parameters.
    InvalidShape(&'static str),
    /// A rigid body has invalid parameters.
    InvalidBody(&'static str),
    /// A handle (proxy or body id) does not refer to a live object.
    InvalidHandle(u32),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidShape(m) => write!(f, "invalid shape: {m}"),
            Error::InvalidBody(m) => write!(f, "invalid body: {m}"),
            Error::InvalidHandle(h) => write!(f, "invalid handle: {h}"),
        }
    }
}

impl std::error::Error for Error {}

/// Crate-wide result alias.
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_display() {
        assert_eq!(
            Error::InvalidShape("bad").to_string(),
            "invalid shape: bad"
        );
        assert_eq!(Error::InvalidBody("x").to_string(), "invalid body: x");
        assert_eq!(Error::InvalidHandle(7).to_string(), "invalid handle: 7");
    }

    #[test]
    fn error_is_std_error() {
        fn takes(_: &dyn std::error::Error) {}
        takes(&Error::InvalidHandle(1));
    }
}
