//! `sc-audio` — Spark audio subsystem integrating Wwise engine with game resources.
//!
//! - **Wave:** 7 | **Tier:** S (~1.8k LOC)
//! - **Replaces:** Audio_Wwise/SPWwise
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-audio";
pub const WAVE: u8 = 7;

/// Domain error type for `sc-audio`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-audio: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-audio");
        assert_eq!(WAVE, 7);
    }
}
