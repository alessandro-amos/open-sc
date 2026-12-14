//! `sc-city-gfx-path` — Procedural road/bridge mesh extrusion, decals, and path texture atlases.
//!
//! - **Wave:** 8 | **Tier:** L (~9.0k LOC)
//! - **Replaces:** SimCity/SCGraphics (GraphicsPath, MeshExtrusion, Decals, ProceduralMesh, TextureAtlas)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-city-gfx-path";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-city-gfx-path`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-city-gfx-path: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-city-gfx-path");
        assert_eq!(WAVE, 8);
    }
}
