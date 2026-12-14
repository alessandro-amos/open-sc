//! `sc-text` — Font loading, glyph rasterization, and text layout.
//!
//! - **Wave:** 2 | **Tier:** L (~5.5k LOC)
//! - **Replaces:** Core/UTFApp (EAText), Core/FreeType
//! - **Planned external / OpenSCP deps:** swash, ttf-parser
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-text";
pub const WAVE: u8 = 2;

/// Domain error type for `sc-text`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-text: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-text");
        assert_eq!(WAVE, 2);
    }
}
