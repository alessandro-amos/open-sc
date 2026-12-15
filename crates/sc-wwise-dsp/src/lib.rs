//! `sc-wwise-dsp` — Clean-room Wwise Vorbis/MDCT and audio DSP effect kernels.
//!
//! - **Wave:** 1 | **Tier:** M
//! - **Replaces:** Wwise/SDK DSP codecs & effects (`mdct_backward`,
//!   `mdct_unroll_lap`, `CAkCompressorFX::ProcessLinked`,
//!   `CAkPeakLimiterFX::ProcessLinked`).
//!
//! Every kernel is a bit-exact re-implementation of the x86-64 machine code
//! the game runs, including the audio thread's flush-to-zero mode
//! (`MXCSR = 0x9F80`). Kernels take safe slices and plain state structs; the
//! FFI layer (`sc-ffi`) is responsible for reading/writing the game objects.
//!
//! | Module | Guest function |
//! |---|---|
//! | [`fp`] | x86 SSE float semantics (`X86F32<FTZ>`, `F32x4`) |
//! | [`compressor`] | `CAkCompressorFX::ProcessLinked` `0x100592a78` |
//! | [`limiter`] | `CAkPeakLimiterFX::ProcessLinked` `0x100593e68` |
//! | [`mdct`] | `mdct_backward` `0x10058d010`, `mdct_unroll_lap` `0x10058dd00` |
//!
//! Each public kernel takes `ftz: bool`; use [`fp::ftz_from_mxcsr`] to map
//! the guest MXCSR (and to decline unsupported modes).

#![forbid(unsafe_code)]

use std::fmt;

pub mod compressor;
pub mod fp;
mod gain;
pub mod limiter;
pub mod mdct;

pub use compressor::{CompressorParams, CompressorState};
pub use fp::{F32x4, FpCmp, X86F32, ftz_from_mxcsr};
pub use gain::GAIN_TABLE_LEN;
pub use limiter::{LimiterParams, LimiterState};
pub use mdct::{MdctTables, UnrollLap, mdct_backward, mdct_unroll_lap};

pub const CRATE_NAME: &str = "sc-wwise-dsp";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-wwise-dsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// MXCSR other than `0x1F80`/`0x9F80`; the caller should run the lifted
    /// code instead.
    UnsupportedMxcsr(u32),
    /// MDCT block size not a power of two in `64..=8192`.
    InvalidBlockSize(usize),
    /// A slice is shorter than the kernel needs.
    BufferTooShort {
        /// Which buffer.
        what: &'static str,
        /// Minimum length.
        needed: usize,
        /// Actual length.
        got: usize,
    },
    /// A state/parameter value the original would crash or hang on.
    InvalidParameter(&'static str),
    /// An index derived from the arguments fell outside a slice.
    OutOfBounds(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedMxcsr(m) => write!(f, "sc-wwise-dsp: unsupported MXCSR {m:#06x}"),
            Self::InvalidBlockSize(n) => write!(f, "sc-wwise-dsp: invalid MDCT block size {n}"),
            Self::BufferTooShort { what, needed, got } => {
                write!(f, "sc-wwise-dsp: {what} too short (need {needed}, got {got})")
            }
            Self::InvalidParameter(what) => write!(f, "sc-wwise-dsp: invalid parameter: {what}"),
            Self::OutOfBounds(what) => write!(f, "sc-wwise-dsp: index out of bounds in {what}"),
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-wwise-dsp");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn errors_display() {
        assert!(Error::UnsupportedMxcsr(0x9FC0).to_string().contains("0x9fc0"));
        assert!(Error::InvalidBlockSize(100).to_string().contains("100"));
        let e = Error::BufferTooShort { what: "ring", needed: 4, got: 2 };
        assert_eq!(e.to_string(), "sc-wwise-dsp: ring too short (need 4, got 2)");
        assert!(Error::InvalidParameter("x").to_string().contains("invalid parameter"));
        assert!(Error::OutOfBounds("y").to_string().contains("out of bounds"));
    }
}
