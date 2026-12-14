//! `sc-city-gfx-vfx` — City lighting, impostor atlases, tilt-shift DOF, vignettes, and data-view shaders.
//!
//! - **Wave:** 8 | **Tier:** L (~9.0k LOC)
//! - **Replaces:** SimCity/SCGraphics (Vignette*, Impostors, Lights, shadows, TiltShift, DataView)
//! - **Planned external / OpenSCP deps:** sc-properties (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-city-gfx-vfx";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-city-gfx-vfx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-city-gfx-vfx: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-city-gfx-vfx");
        assert_eq!(WAVE, 8);
    }
}
