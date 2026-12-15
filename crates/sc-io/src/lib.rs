#![forbid(unsafe_code)]
//! `sc-io`: cross-platform filesystem, streams, and virtual path I/O.
//!
//! Modules:
//! * [`stream`] — binary read/write streams, in-memory and buffered adapters,
//!   endian-safe primitives and length-prefixed strings.
//! * [`path`] — canonical, case-insensitive virtual paths and glob matching.
//! * [`vfs`] — the [`vfs::FileSystem`] trait with in-memory, host and layered
//!   mount implementations.
//! * [`archive`] — windowed sub-streams, frame tables and checksum helpers.

pub mod archive;
pub mod path;
pub mod stream;
pub mod vfs;

use core::fmt;

/// Errors produced by the I/O layer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A read hit the end of the stream before completing.
    UnexpectedEof,
    /// A seek computed a negative or unrepresentable position.
    InvalidSeek,
    /// Bytes were not valid UTF-8.
    InvalidUtf8,
    /// Code units were not valid UTF-16.
    InvalidUtf16,
    /// A string contained an interior NUL where one is not allowed.
    InteriorNul,
    /// A string did not fit in its length prefix.
    StringTooLong(usize),
    /// A write could not make progress.
    WriteZero,
    /// A path was malformed or escaped its root.
    InvalidPath(String),
    /// The entry does not exist.
    NotFound(String),
    /// The entry already exists.
    AlreadyExists(String),
    /// A file was expected but something else was found.
    NotAFile(String),
    /// A directory was expected but something else was found.
    NotADirectory(String),
    /// A directory was not empty.
    DirectoryNotEmpty(String),
    /// The target is read-only.
    ReadOnly,
    /// The host denied access.
    PermissionDenied(String),
    /// A window exceeded the bounds of its parent stream.
    OutOfBounds {
        /// Requested window offset.
        offset: u64,
        /// Requested window length.
        len: u64,
        /// Size of the parent stream.
        size: u64,
    },
    /// A checksum did not match.
    ChecksumMismatch {
        /// Expected checksum.
        expected: u32,
        /// Computed checksum.
        actual: u32,
    },
    /// Any other host I/O failure.
    Io(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::UnexpectedEof => f.write_str("unexpected end of stream"),
            Error::InvalidSeek => f.write_str("invalid seek position"),
            Error::InvalidUtf8 => f.write_str("invalid UTF-8"),
            Error::InvalidUtf16 => f.write_str("invalid UTF-16"),
            Error::InteriorNul => f.write_str("string contains interior NUL"),
            Error::StringTooLong(n) => write!(f, "string of length {n} too long for prefix"),
            Error::WriteZero => f.write_str("write made no progress"),
            Error::InvalidPath(p) => write!(f, "invalid path: {p}"),
            Error::NotFound(p) => write!(f, "not found: {p}"),
            Error::AlreadyExists(p) => write!(f, "already exists: {p}"),
            Error::NotAFile(p) => write!(f, "not a file: {p}"),
            Error::NotADirectory(p) => write!(f, "not a directory: {p}"),
            Error::DirectoryNotEmpty(p) => write!(f, "directory not empty: {p}"),
            Error::ReadOnly => f.write_str("read-only file system"),
            Error::PermissionDenied(p) => write!(f, "permission denied: {p}"),
            Error::OutOfBounds { offset, len, size } => {
                write!(f, "window {offset}+{len} exceeds stream size {size}")
            }
            Error::ChecksumMismatch { expected, actual } => {
                write!(f, "checksum mismatch: expected {expected:#010x}, got {actual:#010x}")
            }
            Error::Io(m) => write!(f, "i/o error: {m}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::NotFound => Error::NotFound(e.to_string()),
            std::io::ErrorKind::AlreadyExists => Error::AlreadyExists(e.to_string()),
            std::io::ErrorKind::PermissionDenied => Error::PermissionDenied(e.to_string()),
            std::io::ErrorKind::UnexpectedEof => Error::UnexpectedEof,
            _ => Error::Io(e.to_string()),
        }
    }
}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

pub use path::VirtualPath;
pub use stream::{ReadExt, ReadStream, SeekOrigin, WriteExt, WriteStream};
pub use vfs::FileSystem;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_variants() {
        assert_eq!(Error::UnexpectedEof.to_string(), "unexpected end of stream");
        assert!(Error::NotFound("x".into()).to_string().contains('x'));
        let e = Error::ChecksumMismatch { expected: 1, actual: 2 };
        assert!(e.to_string().contains("0x00000001"));
    }

    #[test]
    fn io_error_conversion() {
        let e: Error = std::io::Error::from(std::io::ErrorKind::NotFound).into();
        assert!(matches!(e, Error::NotFound(_)));
        let e: Error = std::io::Error::from(std::io::ErrorKind::PermissionDenied).into();
        assert!(matches!(e, Error::PermissionDenied(_)));
        let e: Error = std::io::Error::other("boom").into();
        assert!(matches!(e, Error::Io(_)));
    }

    #[test]
    fn is_std_error() {
        fn takes(_: &dyn std::error::Error) {}
        takes(&Error::ReadOnly);
    }
}
