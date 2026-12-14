//! `sc-rw-anim` — RenderWare skeletal animation evaluation and keyframe blending.
//!
//! - **Wave:** 3 | **Tier:** M (~3.5k LOC)
//! - **Replaces:** Spark/RW (animation)
//! - **Planned external / OpenSCP deps:** rw4 (OpenSCP MIT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-rw-anim";
pub const WAVE: u8 = 3;

/// Domain error type for `sc-rw-anim`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-rw-anim: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-rw-anim");
        assert_eq!(WAVE, 3);
    }
}
