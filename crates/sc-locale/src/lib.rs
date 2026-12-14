//! `sc-locale` — Localized string tables and token formatting.
//!
//! - **Wave:** 4 | **Tier:** S (~1.8k LOC)
//! - **Replaces:** Core/UTFApp (EALocale), Spark/SPLib (locale)
//! - **Planned external / OpenSCP deps:** sc-properties (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-locale";
pub const WAVE: u8 = 4;

/// Domain error type for `sc-locale`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-locale: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-locale");
        assert_eq!(WAVE, 4);
    }
}
