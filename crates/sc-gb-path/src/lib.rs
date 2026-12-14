//! `sc-gb-path` — GlassBox road/network path graph and routing tables.
//!
//! - **Wave:** 7 | **Tier:** M (~4.5k LOC)
//! - **Replaces:** GlassBox/GBLib (EcoPath, PathRegion, RoutingTable), GlassBox/GBApp (TransportPath*)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gb-path";
pub const WAVE: u8 = 7;

/// Domain error type for `sc-gb-path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gb-path: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gb-path");
        assert_eq!(WAVE, 7);
    }
}
