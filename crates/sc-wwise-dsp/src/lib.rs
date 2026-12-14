//! `sc-wwise-dsp` — Clean-room Wwise Vorbis/MDCT and audio DSP effect kernels.
//!
//! - **Wave:** 1 | **Tier:** M (~4.5k LOC)
//! - **Replaces:** Wwise/SDK DSP codecs & effects (mdct_backward, Compressor, PeakLimiter)
//! - **Planned external / OpenSCP deps:** lewton (optional)
//! - **Status:** Skeleton (Wave 0 workspace map).

#![forbid(unsafe_code)]

use std::fmt;

pub const CRATE_NAME: &str = "sc-wwise-dsp";
pub const WAVE: u8 = 1;

/// Domain error type for `sc-wwise-dsp`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Unimplemented(&'static str),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-wwise-dsp: unimplemented: {what}"),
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
        assert_eq!(CRATE_NAME, "sc-wwise-dsp");
        assert_eq!(WAVE, 1);
    }
}
