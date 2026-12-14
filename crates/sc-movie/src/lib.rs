//! `sc-movie` — Optional intro/cutscene video playback.
//!
//! - **Wave:** 11 | **Tier:** M (~4.0k LOC)
//! - **Replaces:** Core/RWMovie, Spark/SPMovie
//! - **Planned external / OpenSCP deps:** none (optional)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-movie";
pub const WAVE: u8 = 11;

/// Domain error type for `sc-movie`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-movie: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-movie");
        assert_eq!(WAVE, 11);
    }
}
