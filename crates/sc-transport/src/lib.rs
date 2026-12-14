//! `sc-transport` — Road network traffic simulation, vehicles, pedestrians, and intersections.
//!
//! - **Wave:** 9 | **Tier:** XL (~10.5k LOC)
//! - **Replaces:** SimCity/SCTransport (vehicles, pedestrians, roads, traffic, signals)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-transport";
pub const WAVE: u8 = 9;

/// Domain error type for `sc-transport`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-transport: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-transport");
        assert_eq!(WAVE, 9);
    }
}
