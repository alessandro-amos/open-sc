//! `sc-city-physics` — City destruction physics, debris, and disaster rigid-body world.
//!
//! - **Wave:** 9 | **Tier:** M (~4.0k LOC)
//! - **Replaces:** SimCity/SCApp (PhysicsWorld, PhysicsGame), SimCity/SCBullet
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-city-physics";
pub const WAVE: u8 = 9;

/// Domain error type for `sc-city-physics`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-city-physics: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-city-physics");
        assert_eq!(WAVE, 9);
    }
}
