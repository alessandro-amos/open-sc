//! `sc-swarm` — Swarm particle and visual effects simulation runtime.
//!
//! - **Wave:** 6 | **Tier:** L (~8.0k LOC)
//! - **Replaces:** Core/Swarm (effects runtime, world, manager)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-swarm";
pub const WAVE: u8 = 6;

/// Domain error type for `sc-swarm`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-swarm: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-swarm");
        assert_eq!(WAVE, 6);
    }
}
