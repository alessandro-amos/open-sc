//! `sc-tool-path` — Interactive road, rail, and curved path placement & upgrade tools.
//!
//! - **Wave:** 10 | **Tier:** L (~7.5k LOC)
//! - **Replaces:** SimCity/SCTool (PathPlacer, path utilities, snapping, paving truck)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-tool-path";
pub const WAVE: u8 = 10;

/// Domain error type for `sc-tool-path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-tool-path: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-tool-path");
        assert_eq!(WAVE, 10);
    }
}
