//! `sc-image` — Image decoding, pixel conversion, and BC/DXT texture helpers.
//!
//! - **Wave:** 1 | **Tier:** M (~2.5k LOC)
//! - **Replaces:** Core/UTFApp (EAGimex), Spark/SPGraphics (ImageData/PNG)
//! - **Status:** Clean-room core primitives (pure `std`, no `unsafe`).
//!
//! # Modules
//!
//! - [`pixel`]: [`PixelFormat`] descriptors, BGRA8⇄RGBA8 swizzles, RGB8→RGBA8
//!   expansion, vertical row flips (GL bottom-up ⇄ top-down) and stride-aware
//!   sub-rectangle copies.
//! - [`bc`]: BC1 (DXT1), BC2 (DXT3) and BC3 (DXT5) block decoders into RGBA8.
//! - [`mipmap`]: box-filter mipmap chain generation (linear and sRGB-aware,
//!   non-power-of-two friendly).
//! - [`dds`]: DDS container header parser with exact per-mip byte-offset
//!   computation.

#![forbid(unsafe_code)]

pub mod bc;
pub mod dds;
pub mod mipmap;
pub mod pixel;

use std::fmt;

pub use dds::DdsError;
pub use pixel::{PixelFormat, Rect};

pub const CRATE_NAME: &str = "sc-image";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-image`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// A buffer is shorter than the operation requires.
    BufferTooSmall { needed: usize, actual: usize },
    /// A buffer length is not a multiple of the element size (e.g. 4 for RGBA8).
    InvalidLength { len: usize, multiple_of: usize },
    /// Width or height are zero where a non-empty image is required, or the
    /// dimensions are otherwise inconsistent.
    InvalidDimensions { width: u32, height: u32 },
    /// A row stride is smaller than the number of bytes in a row.
    InvalidStride { stride: usize, min: usize },
    /// A rectangle does not fit inside its surface.
    RectOutOfBounds,
    /// Source and destination formats differ where they must match.
    FormatMismatch { src: PixelFormat, dst: PixelFormat },
    /// The operation is not supported for this pixel format.
    UnsupportedFormat(PixelFormat),
    /// A size computation overflowed `usize`.
    SizeOverflow,
    /// A DDS container could not be parsed.
    Dds(DdsError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall { needed, actual } => {
                write!(
                    f,
                    "sc-image: buffer too small: need {needed} bytes, got {actual}"
                )
            }
            Self::InvalidLength { len, multiple_of } => {
                write!(
                    f,
                    "sc-image: buffer length {len} is not a multiple of {multiple_of}"
                )
            }
            Self::InvalidDimensions { width, height } => {
                write!(f, "sc-image: invalid dimensions {width}x{height}")
            }
            Self::InvalidStride { stride, min } => {
                write!(
                    f,
                    "sc-image: stride {stride} is smaller than row size {min}"
                )
            }
            Self::RectOutOfBounds => write!(f, "sc-image: rectangle out of bounds"),
            Self::FormatMismatch { src, dst } => {
                write!(f, "sc-image: format mismatch: {src:?} vs {dst:?}")
            }
            Self::UnsupportedFormat(fmt) => {
                write!(f, "sc-image: unsupported pixel format {fmt:?}")
            }
            Self::SizeOverflow => write!(f, "sc-image: size computation overflowed"),
            Self::Dds(e) => write!(f, "sc-image: dds: {e}"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Dds(e) => Some(e),
            _ => None,
        }
    }
}

impl From<DdsError> for Error {
    fn from(e: DdsError) -> Self {
        Self::Dds(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// Returns `Err(BufferTooSmall)` unless `actual >= needed`.
pub(crate) fn ensure_len(needed: usize, actual: usize) -> Result<()> {
    if actual < needed {
        Err(Error::BufferTooSmall { needed, actual })
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-image");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn errors_display_and_source() {
        let e = Error::BufferTooSmall {
            needed: 8,
            actual: 4,
        };
        assert!(e.to_string().contains("need 8"));
        let d: Error = DdsError::BadMagic(0).into();
        assert!(std::error::Error::source(&d).is_some());
        assert!(std::error::Error::source(&e).is_none());
    }
}
