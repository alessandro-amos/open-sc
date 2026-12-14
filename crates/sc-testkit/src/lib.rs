//! `sc-testkit` — Differential test harness and oracle trace replay utilities.
//!
//! - **Wave:** 1 | **Tier:** S (~2.0k LOC)
//! - **Replaces:** Oracle sc_shadow trace replay, golden fixtures, PCM diff
//! - **Planned external / OpenSCP deps:** openscp-sdk (dev)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-testkit";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-testkit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-testkit: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-testkit");
        assert_eq!(WAVE, 1);
    }
}
