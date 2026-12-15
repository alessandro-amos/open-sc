#![forbid(unsafe_code)]
//! RenderWare skeletal animation evaluation and keyframe blending.

pub mod blend;
pub mod clip;
pub mod eval;

use core::fmt;

/// Crate name.
pub const CRATE_NAME: &str = "sc-rw-anim";

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A channel track has no keyframes.
    EmptyTrack,
    /// Keyframe times are not strictly increasing.
    UnsortedTimes,
    /// A non-finite value was supplied.
    NonFinite,
    /// Clip duration is invalid.
    InvalidDuration,
    /// Pose bone count differs from the expected count.
    BoneCountMismatch {
        /// Expected count.
        expected: usize,
        /// Actual count.
        got: usize,
    },
    /// An index (clip, state) is out of range.
    IndexOutOfRange {
        /// Offending index.
        index: usize,
        /// Exclusive bound.
        len: usize,
    },
    /// Invalid graph description.
    Graph(&'static str),
    /// Error from the RW layer.
    Rw(sc_rw::Error),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::EmptyTrack => write!(f, "channel track is empty"),
            Error::UnsortedTimes => write!(f, "keyframe times not strictly increasing"),
            Error::NonFinite => write!(f, "non-finite value"),
            Error::InvalidDuration => write!(f, "invalid clip duration"),
            Error::BoneCountMismatch { expected, got } => {
                write!(f, "bone count mismatch: expected {expected}, got {got}")
            }
            Error::IndexOutOfRange { index, len } => {
                write!(f, "index {index} out of range (len {len})")
            }
            Error::Graph(m) => write!(f, "graph error: {m}"),
            Error::Rw(e) => write!(f, "rw error: {e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<sc_rw::Error> for Error {
    fn from(e: sc_rw::Error) -> Self {
        Error::Rw(e)
    }
}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn display_all() {
        let errs = [
            Error::EmptyTrack,
            Error::UnsortedTimes,
            Error::NonFinite,
            Error::InvalidDuration,
            Error::BoneCountMismatch { expected: 1, got: 2 },
            Error::IndexOutOfRange { index: 3, len: 2 },
            Error::Graph("x"),
            Error::Rw(sc_rw::Error::Cycle),
        ];
        for e in errs {
            assert!(!e.to_string().is_empty());
        }
    }

    #[test]
    fn from_rw() {
        let e: Error = sc_rw::Error::Cycle.into();
        assert_eq!(e, Error::Rw(sc_rw::Error::Cycle));
    }

    #[test]
    fn crate_name() {
        assert_eq!(CRATE_NAME, "sc-rw-anim");
    }
}
