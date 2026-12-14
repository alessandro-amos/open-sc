//! `sc-physics` — Rigid-body collision and physics simulation subset.
//!
//! - **Wave:** 2 | **Tier:** L (~8.0k LOC)
//! - **Replaces:** Core/BulletPhysics (rigid-body subset + LinearMath)
//! - **Planned external / OpenSCP deps:** none (zlib Bullet subset)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-physics";
pub const WAVE: u8 = 2;

/// Domain error type for `sc-physics`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-physics: unimplemented: {what}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-physics");
        assert_eq!(WAVE, 2);
    }
}
