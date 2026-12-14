//! `sc-transport-ext` — Rail, air, helicopter, ship, and utility pipe transport extensions.
//!
//! - **Wave:** 10 | **Tier:** L (~6.0k LOC)
//! - **Replaces:** SimCity/SCTransport (rail, airplane, helicopter, pipe)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-transport-ext";
pub const WAVE: u8 = 10;

/// Domain error type for `sc-transport-ext`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-transport-ext: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-transport-ext");
        assert_eq!(WAVE, 10);
    }
}
