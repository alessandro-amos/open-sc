//! `sc-wwise-engine` — Clean-room Wwise audio engine graph, voices, buses, and RTPCs.
//!
//! - **Wave:** 4 | **Tier:** XL (~11.0k LOC)
//! - **Replaces:** Wwise/SDK (AkAudiolib)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-wwise-engine";
pub const WAVE: u8 = 4;

/// Domain error type for `sc-wwise-engine`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-wwise-engine: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-wwise-engine");
        assert_eq!(WAVE, 4);
    }
}
