#![forbid(unsafe_code)]
//! `sc-text`: font loading, glyph rasterization, glyph atlas packing and text
//! layout for `open-sc`.
//!
//! * [`font`] — SFNT (TrueType/OpenType) table parser plus a built-in 8×8 bitmap font.
//! * [`raster`] — scanline glyph rasterizer with 4× supersampled anti-aliasing.
//! * [`atlas`] — skyline rectangle packer and glyph cache over A8/RGBA8 pages.
//! * [`layout`] — UTF-8/UTF-16 segmentation, line breaking, bidi reordering,
//!   positioned glyph runs and hit-testing.

pub mod atlas;
pub mod font;
pub mod layout;
pub mod raster;

use std::fmt;

/// Crate name.
pub const CRATE_NAME: &str = "sc-text";
/// Roadmap wave.
pub const WAVE: u8 = 2;

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Font data ended before a structure was complete.
    Truncated {
        /// Table or structure being read.
        table: &'static str,
        /// Byte offset of the failed read.
        offset: usize,
    },
    /// The SFNT version tag is not recognised.
    BadMagic(u32),
    /// A required table is missing.
    MissingTable(&'static str),
    /// Structurally invalid data.
    Invalid(&'static str),
    /// Glyph id beyond the font's glyph count.
    GlyphOutOfRange(u16),
    /// A zero-sized dimension was supplied.
    ZeroSize,
    /// The atlas has no room left for another glyph.
    AtlasFull {
        /// Width of the glyph that failed to fit.
        width: u32,
        /// Height of the glyph that failed to fit.
        height: u32,
    },
    /// A glyph is larger than an atlas page.
    GlyphTooLarge {
        /// Glyph width.
        width: u32,
        /// Glyph height.
        height: u32,
    },
    /// Malformed UTF-8 at the given byte offset.
    InvalidUtf8 {
        /// Byte offset of the first bad sequence.
        offset: usize,
    },
    /// Unpaired UTF-16 surrogate at the given code-unit offset.
    InvalidUtf16 {
        /// Code-unit offset.
        offset: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Truncated { table, offset } => {
                write!(f, "truncated {table} data at offset {offset}")
            }
            Error::BadMagic(v) => write!(f, "unrecognised sfnt version {v:#010x}"),
            Error::MissingTable(t) => write!(f, "missing required table {t}"),
            Error::Invalid(m) => write!(f, "invalid font data: {m}"),
            Error::GlyphOutOfRange(g) => write!(f, "glyph id {g} out of range"),
            Error::ZeroSize => write!(f, "zero-sized dimension"),
            Error::AtlasFull { width, height } => {
                write!(f, "atlas full, cannot place {width}x{height} glyph")
            }
            Error::GlyphTooLarge { width, height } => {
                write!(f, "glyph {width}x{height} exceeds atlas page size")
            }
            Error::InvalidUtf8 { offset } => write!(f, "invalid UTF-8 at byte {offset}"),
            Error::InvalidUtf16 { offset } => write!(f, "invalid UTF-16 at unit {offset}"),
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
    fn display_messages() {
        assert!(Error::ZeroSize.to_string().contains("zero"));
        assert!(
            Error::Truncated {
                table: "head",
                offset: 4
            }
            .to_string()
            .contains("head")
        );
        assert!(Error::BadMagic(1).to_string().contains("0x00000001"));
    }

    #[test]
    fn error_is_std_error() {
        fn takes(_: &dyn std::error::Error) {}
        takes(&Error::MissingTable("cmap"));
    }

    #[test]
    fn constants() {
        assert_eq!(CRATE_NAME, "sc-text");
        assert_eq!(WAVE, 2);
    }
}
