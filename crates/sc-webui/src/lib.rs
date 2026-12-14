//! `sc-webui` — HTML/CSS/JS UI webview host abstraction.
//!
//! - **Wave:** 7 | **Tier:** M (~4.0k LOC)
//! - **Replaces:** UI_WebKit/SPWebkit
//! - **Planned external / OpenSCP deps:** Ultralight SDK behind backend trait
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-webui";
pub const WAVE: u8 = 7;

/// Domain error type for `sc-webui`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-webui: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-webui");
        assert_eq!(WAVE, 7);
    }
}
