//! `sc-gb-map` — GlassBox 2D simulation grids, diffusion maps, cell regions, and splines.
//!
//! - **Wave:** 6 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** GlassBox/GBLib (EcoMap, CellRegion, Zone, Spline)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gb-map";
pub const WAVE: u8 = 6;

/// Domain error type for `sc-gb-map`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gb-map: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gb-map");
        assert_eq!(WAVE, 6);
    }
}
