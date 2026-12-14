//! `sc-resource` — DBPF 3.0 package resource manager, indexing, and asset streaming.
//!
//! - **Wave:** 3 | **Tier:** M (~4.5k LOC)
//! - **Replaces:** Core/UTFApp (ResourceMan), Spark/SPLib (Resource/Patch)
//! - **Planned external / OpenSCP deps:** dbpf, sc-format (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-resource";
pub const WAVE: u8 = 3;

/// Domain error type for `sc-resource`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-resource: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-resource");
        assert_eq!(WAVE, 3);
    }
}
