//! `sc-city-core` — Shared SimCity simulation helpers, eco utilities, and spline geometry.
//!
//! - **Wave:** 8 | **Tier:** M (~2.8k LOC)
//! - **Replaces:** SimCity/SCLib, SimCity/SCApp (EcoUtilities, RegionUtilities), SimCity/SCZoning (SplineGeo)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-city-core";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-city-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-city-core: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-city-core");
        assert_eq!(WAVE, 8);
    }
}
