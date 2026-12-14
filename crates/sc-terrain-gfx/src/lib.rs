//! `sc-terrain-gfx` — Terrain virtual texturing, forests, grass, FFT water, and Perez sun/sky rendering.
//!
//! - **Wave:** 8 | **Tier:** L (~5.5k LOC)
//! - **Replaces:** SimCity/SCTerrain (Graphics2, SVT, Forest2, Grass2, Water, SunSky)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-terrain-gfx";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-terrain-gfx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-terrain-gfx: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-terrain-gfx");
        assert_eq!(WAVE, 8);
    }
}
