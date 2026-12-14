//! `sc-camera` — Glide, WASD, orthographic, and city/region camera controllers.
//!
//! - **Wave:** 6 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** Spark/SPApp (camera), SimCity/SCUI (SCCamera*)
//! - **Planned external / OpenSCP deps:** sc-properties (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-camera";
pub const WAVE: u8 = 6;

/// Domain error type for `sc-camera`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-camera: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-camera");
        assert_eq!(WAVE, 6);
    }
}
