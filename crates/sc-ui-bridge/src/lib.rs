//! `sc-ui-bridge` — JS-to-engine UI command and query bridge (via ToolCommands trait).
//!
//! - **Wave:** 11 | **Tier:** L (~5.5k LOC)
//! - **Replaces:** SimCity/SCUI (SCWebkit*), UI_WebKit/SCRUI
//! - **Planned external / OpenSCP deps:** serde_json
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-ui-bridge";
pub const WAVE: u8 = 11;

/// Domain error type for `sc-ui-bridge`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-ui-bridge: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-ui-bridge");
        assert_eq!(WAVE, 11);
    }
}
