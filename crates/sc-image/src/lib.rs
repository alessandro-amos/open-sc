//! `sc-image` — Image decoding, pixel conversion, and BC/DXT texture helpers.
//!
//! - **Wave:** 1 | **Tier:** M (~2.5k LOC)
//! - **Replaces:** Core/UTFApp (EAGimex), Spark/SPGraphics (ImageData/PNG)
//! - **Planned external / OpenSCP deps:** image, bcdec
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-image";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-image`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-image: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-image");
        assert_eq!(WAVE, 1);
    }
}
