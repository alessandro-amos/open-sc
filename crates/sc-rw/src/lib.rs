#![forbid(unsafe_code)]
//! Clean-room RenderWare4 core runtime structures and skinning.
//!
//! Modules:
//! * [`arena`]    – RW4 container header, section table, dictionary, fixups.
//! * [`geometry`] – vertex formats/buffers, index buffers, meshes, AABBs.
//! * [`skeleton`] – bone hierarchy and world-matrix evaluation.
//! * [`skin`]     – skin matrix palette and CPU vertex skinning.

use core::fmt;

pub mod arena;
pub mod geometry;
pub mod skeleton;
pub mod skin;

/// Crate name.
pub const CRATE_NAME: &str = "sc-rw";

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// The RW4 magic bytes did not match.
    BadMagic,
    /// The input ended before a required structure.
    Truncated {
        /// Bytes required.
        needed: usize,
        /// Bytes available.
        got: usize,
    },
    /// A structural invariant was violated.
    Invalid(&'static str),
    /// A section type id is not known.
    UnknownSectionType(u32),
    /// An index was outside its valid range.
    IndexOutOfRange {
        /// Offending index.
        index: usize,
        /// Exclusive upper bound.
        len: usize,
    },
    /// The bone hierarchy contains a cycle.
    Cycle,
    /// A matrix could not be inverted.
    SingularMatrix,
    /// Two parallel inputs have different lengths.
    LengthMismatch {
        /// Expected length.
        expected: usize,
        /// Actual length.
        got: usize,
    },
    /// A required vertex element is missing.
    MissingElement,
    /// A non-finite value was encountered where finite data is required.
    NonFinite,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadMagic => write!(f, "bad RW4 magic"),
            Error::Truncated { needed, got } => {
                write!(f, "truncated input: needed {needed} bytes, got {got}")
            }
            Error::Invalid(s) => write!(f, "invalid data: {s}"),
            Error::UnknownSectionType(id) => write!(f, "unknown section type 0x{id:X}"),
            Error::IndexOutOfRange { index, len } => {
                write!(f, "index {index} out of range (len {len})")
            }
            Error::Cycle => write!(f, "bone hierarchy contains a cycle"),
            Error::SingularMatrix => write!(f, "matrix is singular"),
            Error::LengthMismatch { expected, got } => {
                write!(f, "length mismatch: expected {expected}, got {got}")
            }
            Error::MissingElement => write!(f, "required vertex element is missing"),
            Error::NonFinite => write!(f, "non-finite value"),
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
    fn display_all_variants_nonempty() {
        let errs = [
            Error::BadMagic,
            Error::Truncated { needed: 4, got: 1 },
            Error::Invalid("x"),
            Error::UnknownSectionType(7),
            Error::IndexOutOfRange { index: 3, len: 2 },
            Error::Cycle,
            Error::SingularMatrix,
            Error::LengthMismatch { expected: 1, got: 2 },
            Error::MissingElement,
            Error::NonFinite,
        ];
        for e in errs {
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn error_is_std_error() {
        fn takes(_: &dyn std::error::Error) {}
        takes(&Error::Cycle);
        assert_eq!(CRATE_NAME, "sc-rw");
    }
}
