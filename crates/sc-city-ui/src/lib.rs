//! `sc-city-ui` — SimCity HUD/editor UI controllers and error reporting.
//!
//! - **Wave:** 8 | **Tier:** M (~2.5k LOC)
//! - **Replaces:** SimCity/SCUI (GameUI, EditorUI, ErrorManager)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-city-ui";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-city-ui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-city-ui: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-city-ui");
        assert_eq!(WAVE, 8);
    }
}
