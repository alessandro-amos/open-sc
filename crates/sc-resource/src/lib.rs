#![forbid(unsafe_code)]
//! Clean-room DBPF package reader/writer and resource manager for `open-sc`.

pub mod dbpf;
pub mod format;
pub mod manager;

use std::fmt;

/// Name of this crate.
pub const CRATE_NAME: &str = "sc-resource";

/// Errors produced by the resource layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Input ended before a structure was complete.
    Truncated,
    /// The magic bytes did not match.
    BadMagic,
    /// Unsupported DBPF version `(major, minor)`.
    UnsupportedVersion(u32, u32),
    /// The index table was malformed.
    BadIndex(&'static str),
    /// Unsupported compression tag.
    UnsupportedCompression(u16),
    /// Decompression failed or produced the wrong size.
    Decompress(&'static str),
    /// Resource `(group, type, instance)` was not found.
    NotFound(u32, u32, u32),
    /// A cached object had a different type than requested.
    TypeMismatch,
    /// Host I/O failure.
    Io(String),
    /// A resource payload could not be decoded.
    Decode(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated => write!(f, "truncated data"),
            Error::BadMagic => write!(f, "bad magic"),
            Error::UnsupportedVersion(a, b) => write!(f, "unsupported DBPF version {a}.{b}"),
            Error::BadIndex(s) => write!(f, "bad index: {s}"),
            Error::UnsupportedCompression(c) => write!(f, "unsupported compression 0x{c:04X}"),
            Error::Decompress(s) => write!(f, "decompression failed: {s}"),
            Error::NotFound(g, t, i) => write!(f, "resource not found: {g:08X}!{i:08X}.{t:08X}"),
            Error::TypeMismatch => write!(f, "cached type mismatch"),
            Error::Io(s) => write!(f, "io error: {s}"),
            Error::Decode(s) => write!(f, "decode error: {s}"),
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
        assert_eq!(CRATE_NAME, "sc-resource");
    }

    #[test]
    fn display_variants() {
        assert_eq!(Error::Truncated.to_string(), "truncated data");
        assert!(Error::NotFound(1, 2, 3).to_string().contains("00000001"));
        assert!(Error::UnsupportedCompression(0x5A42).to_string().contains("5A42"));
        assert!(Error::UnsupportedVersion(1, 2).to_string().contains("1.2"));
    }

    #[test]
    fn is_std_error() {
        let e: Box<dyn std::error::Error> = Box::new(Error::BadMagic);
        assert_eq!(e.to_string(), "bad magic");
    }
}
