//! `sc-kernel` — Core IDs, hashing, compression helpers, messaging, and kernel primitives.
//!
//! - **Wave:** 1 | **Tier:** M (~5.0k LOC)
//! - **Replaces:** Core/UTFKernel, Core/UTFCommon, Spark/SPLib (ID/utilities/zlib), Core/UTFApp (EAMessage)
//! - **Planned external / OpenSCP deps:** flate2, sha1, md-5, tracing
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-kernel";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-kernel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-kernel: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-kernel");
        assert_eq!(WAVE, 1);
    }
}
