//! `sc-math` — Bit-exact deterministic math, vectors, matrices, and x86 FP emulation.
//!
//! - **Wave:** 1 | **Tier:** M (~2.5k LOC)
//! - **Replaces:** Spark/SPLib (math), x86_64 MXCSR deterministic math
//! - **External deps:** none (pure `std`)
//!
//! Modules:
//!
//! - [`fp`]: bit-exact x86_64 SSE scalar semantics under any supported [`fp::Mxcsr`] (FTZ/DAZ,
//!   x86 NaN rules, `minss`/`maxss`, `cvtt*2si`, Rosetta 2 `rcpss`/`rsqrtss` tables). Clean-room
//!   port of the contract in `runtime/include/sc_fp.h`.
//! - [`vec`]: [`Vec2`], [`Vec3`], [`Vec4`], [`Quat`], [`BBox3`], [`Plane`].
//! - [`mat`]: [`Mat3`], [`Mat4x3`], [`Mat4`] (RenderWare row-vector convention).
//! - [`spline`]: cubic Bézier / Hermite / Catmull-Rom evaluation and arc length.
//!
//! No fused multiply-add is used anywhere in this crate.

#![forbid(unsafe_code)]

use std::fmt;

pub mod fp;
pub mod mat;
mod rcp_lut_data;
pub mod spline;
pub mod vec;

pub use fp::{FpCmp, Mxcsr, MxcsrError};
pub use mat::{Mat3, Mat4, Mat4x3};
pub use spline::{ArcLengthTable, CatmullRomSpline, SplinePoint};
pub use vec::{BBox3, Plane, PlaneSide, Quat, Vec2, Vec3, Vec4};

/// Crate name (workspace map metadata).
pub const CRATE_NAME: &str = "sc-math";
/// Roadmap wave.
pub const WAVE: u8 = 1;

/// Domain error type for `sc-math`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// An MXCSR value was rejected (reserved bits or unsupported rounding).
    Mxcsr(MxcsrError),
    /// A curve needs more control points than were supplied.
    TooFewPoints {
        /// Minimum number of points.
        needed: usize,
        /// Number of points supplied.
        got: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mxcsr(e) => write!(f, "sc-math: {e}"),
            Self::TooFewPoints { needed, got } => {
                write!(f, "sc-math: need at least {needed} points, got {got}")
            }
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Mxcsr(e) => Some(e),
            Self::TooFewPoints { .. } => None,
        }
    }
}

impl From<MxcsrError> for Error {
    fn from(e: MxcsrError) -> Self {
        Self::Mxcsr(e)
    }
}

/// Crate result alias.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skeleton_metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-math");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn errors_display_and_convert() {
        let e: Error = Mxcsr::new(0x3F80).unwrap_err().into();
        assert!(e.to_string().contains("rounding"));
        assert!(std::error::Error::source(&e).is_some());
        let t = Error::TooFewPoints { needed: 2, got: 0 };
        assert_eq!(t.to_string(), "sc-math: need at least 2 points, got 0");
        assert!(std::error::Error::source(&t).is_none());
    }
}
