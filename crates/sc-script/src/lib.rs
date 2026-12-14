//! `sc-script` — ArgScript parser and script execution runtime.
//!
//! - **Wave:** 3 | **Tier:** M (~3.0k LOC)
//! - **Replaces:** Core/UTFApp (ArgScript)
//! - **Planned external / OpenSCP deps:** sc-argscript (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-script";
pub const WAVE: u8 = 3;

/// Domain error type for `sc-script`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-script: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-script");
        assert_eq!(WAVE, 3);
    }
}
