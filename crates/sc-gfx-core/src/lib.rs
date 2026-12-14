//! `sc-gfx-core` — Clean-room wgpu graphics device, material system, and resource pipeline.
//!
//! - **Wave:** 4 | **Tier:** XL (~11.0k LOC)
//! - **Replaces:** Spark/SPGraphics (backend, materials, shaders, buffers, textures), Spark/RW GL device
//! - **Planned external / OpenSCP deps:** wgpu
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-gfx-core";
pub const WAVE: u8 = 4;

/// Domain error type for `sc-gfx-core`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-gfx-core: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-gfx-core");
        assert_eq!(WAVE, 4);
    }
}
