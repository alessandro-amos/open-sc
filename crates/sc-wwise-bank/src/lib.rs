#![forbid(unsafe_code)]
//! Clean-room Wwise 2012.1 SoundBank loader and stream manager.
//!
//! * [`bnk`]    – RIFF-like section reader for `.bnk` files.
//! * [`hirc`]   – typed object hierarchy parser.
//! * [`wem`]    – `.wem` RIFF/WAVE header parser.
//! * [`stream`] – bank registry and event → media resolution.

pub mod bnk;
pub mod hirc;
pub mod stream;
pub mod wem;

use core::fmt;

/// Crate name, for downstream skeletons.
pub const CRATE_NAME: &str = "sc-wwise-bank";

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Input ended before `needed` bytes were available.
    Truncated {
        /// End offset required.
        needed: usize,
        /// Bytes available.
        available: usize,
    },
    /// A magic tag did not match.
    BadMagic([u8; 4]),
    /// Unsupported bank version.
    UnsupportedVersion(u32),
    /// A required section or chunk is missing.
    MissingSection(&'static str),
    /// Structurally invalid data.
    Invalid(&'static str),
    /// An object, media or stream id was not found.
    NotFound(u32),
    /// Hierarchy traversal exceeded the depth limit (likely a cycle).
    DepthExceeded,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated { needed, available } => {
                write!(f, "truncated input: need {needed} bytes, have {available}")
            }
            Error::BadMagic(m) => write!(f, "bad magic {m:?}"),
            Error::UnsupportedVersion(v) => write!(f, "unsupported bank version {v}"),
            Error::MissingSection(s) => write!(f, "missing section {s}"),
            Error::Invalid(s) => write!(f, "invalid data: {s}"),
            Error::NotFound(id) => write!(f, "id {id} not found"),
            Error::DepthExceeded => write!(f, "hierarchy depth exceeded"),
        }
    }
}

impl std::error::Error for Error {}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crate_name() {
        assert_eq!(CRATE_NAME, "sc-wwise-bank");
    }

    #[test]
    fn display_variants() {
        assert!(Error::Truncated { needed: 5, available: 2 }.to_string().contains("need 5"));
        assert!(Error::UnsupportedVersion(3).to_string().contains('3'));
        assert!(Error::MissingSection("HIRC").to_string().contains("HIRC"));
        assert!(Error::NotFound(9).to_string().contains('9'));
        assert!(Error::DepthExceeded.to_string().contains("depth"));
        assert!(Error::Invalid("x").to_string().contains('x'));
        assert!(Error::BadMagic(*b"ABCD").to_string().contains("bad magic"));
    }

    #[test]
    fn is_std_error() {
        let e: Box<dyn std::error::Error> = Box::new(Error::DepthExceeded);
        assert!(!e.to_string().is_empty());
    }
}
