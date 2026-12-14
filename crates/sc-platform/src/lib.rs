//! `sc-platform` — Cross-platform windowing, display modes, audio output, and OS integration.
//!
//! - **Wave:** 2 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** Core/UTFApp (EAApp/OSX), Spark/SPLib/OSX, src/manual/sc_manual_sdl3
//! - **Planned external / OpenSCP deps:** winit, cpal, raw-window-handle
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-platform";
pub const WAVE: u8 = 2;

/// Domain error type for `sc-platform`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-platform: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-platform");
        assert_eq!(WAVE, 2);
    }
}
