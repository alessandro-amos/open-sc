//! `sc-wwise-bank` — Clean-room Wwise 2012.1 SoundBank loader and stream manager.
//!
//! - **Wave:** 3 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** Wwise/SDK (SoundBank, StreamMgr, MemoryMgr)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-wwise-bank";
pub const WAVE: u8 = 3;

/// Domain error type for `sc-wwise-bank`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-wwise-bank: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-wwise-bank");
        assert_eq!(WAVE, 3);
    }
}
