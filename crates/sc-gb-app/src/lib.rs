//! `sc-gb-app` — GlassBox application layer, simulation tick orchestration, and save persistence.
//!
//! - **Wave:** 8 | **Tier:** L (~7.0k LOC)
//! - **Replaces:** GlassBox/GBApp (UpdateManager, GameManager, LocalSave, LocalTemplate, ZoneHandlers)
//! - **Planned external / OpenSCP deps:** none
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gb-app";
pub const WAVE: u8 = 8;

/// Domain error type for `sc-gb-app`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gb-app: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gb-app");
        assert_eq!(WAVE, 8);
    }
}
