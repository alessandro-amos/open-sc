//! `sc-zoning` — R/C/I zoning, lot subdivision, density growth, and building placement.
//!
//! - **Wave:** 9 | **Tier:** XL (~12.5k LOC)
//! - **Replaces:** SimCity/SCZoning
//! - **Planned external / OpenSCP deps:** sc-properties (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-zoning";
pub const WAVE: u8 = 9;

/// Domain error type for `sc-zoning`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-zoning: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-zoning");
        assert_eq!(WAVE, 9);
    }
}
