//! `sc-swarm-desc` — Swarm VFX effect descriptions and resource parsing.
//!
//! - **Wave:** 5 | **Tier:** L (~5.0k LOC)
//! - **Replaces:** Core/Swarm (*Description, parser, resources)
//! - **Planned external / OpenSCP deps:** sc-properties (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-swarm-desc";
pub const WAVE: u8 = 5;

/// Domain error type for `sc-swarm-desc`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-swarm-desc: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-swarm-desc");
        assert_eq!(WAVE, 5);
    }
}
