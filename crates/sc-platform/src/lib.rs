#![forbid(unsafe_code)]
//! `sc-platform`: cross-platform windowing, display modes, audio output,
//! paths and clocks, expressed as pure Rust traits with headless backends.

/// Crate identifier.
pub const CRATE_NAME: &str = "sc-platform";

use core::fmt;

pub mod audio;
pub mod clock;
pub mod display;
pub mod paths;
pub mod window;

/// Errors produced by the platform layer.
#[derive(Debug, Clone, PartialEq)]
pub enum Error {
    /// A window or display configuration was invalid.
    InvalidConfig(String),
    /// An audio format was invalid.
    InvalidFormat(String),
    /// A path or locale was invalid.
    InvalidPath(String),
    /// No display modes were available.
    NoModes,
    /// The device is already running.
    AlreadyRunning,
    /// The device is not running.
    NotRunning,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::InvalidConfig(s) => write!(f, "invalid configuration: {s}"),
            Error::InvalidFormat(s) => write!(f, "invalid audio format: {s}"),
            Error::InvalidPath(s) => write!(f, "invalid path: {s}"),
            Error::NoModes => write!(f, "no display modes available"),
            Error::AlreadyRunning => write!(f, "device already running"),
            Error::NotRunning => write!(f, "device not running"),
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
    fn error_display() {
        assert!(Error::NoModes.to_string().contains("no display"));
        assert!(Error::InvalidConfig("x".into()).to_string().contains('x'));
        assert!(Error::InvalidFormat("y".into()).to_string().contains('y'));
        assert!(Error::InvalidPath("z".into()).to_string().contains('z'));
        assert!(Error::AlreadyRunning.to_string().contains("already"));
        assert!(Error::NotRunning.to_string().contains("not running"));
    }

    #[test]
    fn error_is_std_error() {
        fn takes(_: &dyn std::error::Error) {}
        takes(&Error::NoModes);
    }
}
