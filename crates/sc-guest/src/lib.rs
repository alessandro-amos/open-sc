//! `sc-guest` — Safe guest-memory abstractions and LP64 struct layout helpers for migration.
//!
//! - **Wave:** 1 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** Migration guest-memory trait & layouts (hostmem from sc-ffi)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-guest";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-guest`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-guest: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-guest");
        assert_eq!(WAVE, 1);
    }
}
