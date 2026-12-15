//! `sc-testkit` — Differential test harness and oracle trace replay utilities.
//!
//! - **Wave:** 1 | **Tier:** S
//! - **Replaces:** Oracle `sc_shadow` trace replay, golden fixtures, PCM diff.
//!
//! Modules:
//!
//! - [`summary`]: parser + differential comparator for `sc_headless_summary.tsv` /
//!   `sc_oracle_headless_summary.tsv` (and `_checkpoints.tsv`), ignoring `perf.*` telemetry and
//!   explaining checkpoint SHA-256 / simticks / unit slot / `mxcsr_control` divergences row by row.
//! - [`pcm`]: `i16` / `f32` interleaved or planar PCM comparison (bit-exact, max |Δ|, RMSE, SNR,
//!   first divergence) and layout-independent stream fingerprints (FNV-1a 64 + SHA-256).
//! - [`shadow`]: `SCSHREC1` shadow-record reader/writer bit-compatible with
//!   `runtime/include/sc_shadow.h`, plus the `SCSHOUT1` expected-outcome companion and an offline
//!   replay comparator with `sc_shadow_verify` semantics.
//! - [`golden`]: ratchet comparator for metric tables (PSNR / SSIM / coverage / CPU budgets) whose
//!   bars only ever tighten.
//! - [`hash`]: dependency-free FNV-1a 64 and SHA-256.

#![forbid(unsafe_code)]

use std::fmt;

pub mod golden;
pub mod hash;
pub mod pcm;
pub mod shadow;
pub mod summary;

pub const CRATE_NAME: &str = "sc-testkit";
pub const WAVE: u8 = 1;

/// Umbrella error type for `sc-testkit`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    Summary(summary::SummaryError),
    Pcm(pcm::PcmError),
    Shadow(shadow::ShadowError),
    Case(shadow::CaseError),
    Golden(golden::GoldenError),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Summary(e) => e.fmt(f),
            Self::Pcm(e) => e.fmt(f),
            Self::Shadow(e) => e.fmt(f),
            Self::Case(e) => e.fmt(f),
            Self::Golden(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Summary(e) => Some(e),
            Self::Pcm(e) => Some(e),
            Self::Shadow(e) => Some(e),
            Self::Case(e) => Some(e),
            Self::Golden(e) => Some(e),
        }
    }
}

macro_rules! impl_from {
    ($($variant:ident($ty:ty)),* $(,)?) => {
        $(impl From<$ty> for Error {
            fn from(e: $ty) -> Self {
                Self::$variant(e)
            }
        })*
    };
}

impl_from!(
    Summary(summary::SummaryError),
    Pcm(pcm::PcmError),
    Shadow(shadow::ShadowError),
    Case(shadow::CaseError),
    Golden(golden::GoldenError),
);

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-testkit");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn errors_convert_and_display() {
        let e: Error = pcm::PcmError::NoChannels.into();
        assert!(e.to_string().contains("zero channels"));
        assert!(std::error::Error::source(&e).is_some());
        let e: Error = shadow::ShadowError::UnknownVersion(9).into();
        assert_eq!(e, Error::Shadow(shadow::ShadowError::UnknownVersion(9)));
        let r: Result<summary::Summary> = summary::Summary::parse_tsv("bad").map_err(Error::from);
        assert!(matches!(r, Err(Error::Summary(_))));
    }
}
