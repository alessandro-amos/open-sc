//! `sc-math` — Bit-exact deterministic math, vectors, matrices, and x86 FP emulation.
//!
//! - **Wave:** 1 | **Tier:** M (~2.5k LOC)
//! - **Replaces:** Spark/SPLib (math), x86_64 MXCSR deterministic math
//! - **Planned external / OpenSCP deps:** none (bit-exact x86 FP + Rosetta rcp/rsqrt LUT)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-math";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-math`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-math: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-math");
        assert_eq!(WAVE, 1);
    }
}
