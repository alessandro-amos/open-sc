//! `sc-gfx-model` — 3D model rendering, mesh batching, morphing, and hierarchical culling.
//!
//! - **Wave:** 5 | **Tier:** XL (~15.0k LOC)
//! - **Replaces:** Spark/SPGraphics (Model*, Mesh*, MultiBlender, SplitModel, MorphModel, HierGrid)
//! - **Planned external / OpenSCP deps:** rw4 (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gfx-model";
pub const WAVE: u8 = 5;

/// Domain error type for `sc-gfx-model`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gfx-model: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gfx-model");
        assert_eq!(WAVE, 5);
    }
}
