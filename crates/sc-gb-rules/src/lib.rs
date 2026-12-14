//! `sc-gb-rules` — GlassBox rule compiler, ER2 rule evaluation, and state-flow execution.
//!
//! - **Wave:** 6 | **Tier:** M (~4.5k LOC)
//! - **Replaces:** GlassBox/GBLib (EcoRules, EcoRulesFactory, GBStateFlow)
//! - **Planned external / OpenSCP deps:** sc-argscript (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gb-rules";
pub const WAVE: u8 = 6;

/// Domain error type for `sc-gb-rules`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gb-rules: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gb-rules");
        assert_eq!(WAVE, 6);
    }
}
