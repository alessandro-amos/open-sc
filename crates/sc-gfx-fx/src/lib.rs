//! `sc-gfx-fx` — Deferred lighting, shadows, post-processing filter chains, and 3D text.
//!
//! - **Wave:** 5 | **Tier:** L (~9.0k LOC)
//! - **Replaces:** Spark/SPGraphics (SHUtilities, Lighting, Shadow, EffectsRenderer, FilterChain, TextRenderer)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gfx-fx";
pub const WAVE: u8 = 5;

/// Domain error type for `sc-gfx-fx`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gfx-fx: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gfx-fx");
        assert_eq!(WAVE, 5);
    }
}
