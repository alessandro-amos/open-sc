//! `sc-rw-collision` — RenderWare spatial collision queries feeding simulation and tools.
//!
//! - **Wave:** 3 | **Tier:** L (~6.0k LOC)
//! - **Replaces:** Spark/RW (collision)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-rw-collision";
pub const WAVE: u8 = 3;

/// Domain error type for `sc-rw-collision`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-rw-collision: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-rw-collision");
        assert_eq!(WAVE, 3);
    }
}
