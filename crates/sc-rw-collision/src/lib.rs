#![forbid(unsafe_code)]
//! Clean-room RenderWare-style collision: volumes, KD-tree meshes, queries and
//! clustered quantized meshes.

pub mod cluster;
pub mod kdtree;
pub mod query;
pub mod volume;

use core::fmt;

/// A 3-component vector in plain array form.
pub type V3 = [f32; 3];

/// Errors produced by this crate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// An index was outside its valid range.
    IndexOutOfRange {
        /// Offending index.
        index: usize,
        /// Exclusive upper bound.
        len: usize,
    },
    /// A non-finite value was supplied where finite data is required.
    NonFinite,
    /// A structural invariant was violated.
    Invalid(&'static str),
    /// Input ended early.
    Truncated {
        /// Bytes required.
        needed: usize,
        /// Bytes available.
        got: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::IndexOutOfRange { index, len } => {
                write!(f, "index {index} out of range (len {len})")
            }
            Error::NonFinite => write!(f, "non-finite value"),
            Error::Invalid(m) => write!(f, "invalid data: {m}"),
            Error::Truncated { needed, got } => {
                write!(f, "truncated input: need {needed} bytes, got {got}")
            }
        }
    }
}

impl std::error::Error for Error {}

/// Crate result alias.
pub type Result<T> = core::result::Result<T, Error>;

/// Component-wise addition.
pub fn add(a: V3, b: V3) -> V3 {
    [a[0] + b[0], a[1] + b[1], a[2] + b[2]]
}
/// Component-wise subtraction.
pub fn sub(a: V3, b: V3) -> V3 {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}
/// Scalar multiplication.
pub fn scale(a: V3, s: f32) -> V3 {
    [a[0] * s, a[1] * s, a[2] * s]
}
/// Dot product.
pub fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}
/// Cross product.
pub fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
/// Euclidean length.
pub fn length(a: V3) -> f32 {
    dot(a, a).sqrt()
}
/// Normalizes a vector; `None` for zero or non-finite input.
pub fn normalize(a: V3) -> Option<V3> {
    let l = length(a);
    if l > 0.0 && l.is_finite() {
        Some(scale(a, 1.0 / l))
    } else {
        None
    }
}
/// True when all components are finite.
pub fn is_finite3(a: V3) -> bool {
    a.iter().all(|c| c.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vector_helpers() {
        assert_eq!(add([1.0, 2.0, 3.0], [1.0, 1.0, 1.0]), [2.0, 3.0, 4.0]);
        assert_eq!(sub([1.0, 2.0, 3.0], [1.0, 1.0, 1.0]), [0.0, 1.0, 2.0]);
        assert_eq!(scale([1.0, 2.0, 3.0], 2.0), [2.0, 4.0, 6.0]);
        assert_eq!(dot([1.0, 2.0, 3.0], [4.0, 5.0, 6.0]), 32.0);
        assert_eq!(cross([1.0, 0.0, 0.0], [0.0, 1.0, 0.0]), [0.0, 0.0, 1.0]);
        assert_eq!(length([3.0, 4.0, 0.0]), 5.0);
    }

    #[test]
    fn normalize_cases() {
        assert_eq!(normalize([0.0, 0.0, 2.0]), Some([0.0, 0.0, 1.0]));
        assert_eq!(normalize([0.0; 3]), None);
        assert_eq!(normalize([f32::NAN, 0.0, 0.0]), None);
        assert_eq!(normalize([f32::INFINITY, 0.0, 0.0]), None);
    }

    #[test]
    fn finite_check() {
        assert!(is_finite3([1.0, 2.0, 3.0]));
        assert!(!is_finite3([1.0, f32::NAN, 3.0]));
    }

    #[test]
    fn error_display() {
        let e = Error::IndexOutOfRange { index: 3, len: 2 };
        assert!(e.to_string().contains('3'));
        assert!(Error::NonFinite.to_string().contains("finite"));
        assert!(Error::Truncated { needed: 4, got: 1 }.to_string().contains("truncated"));
        assert!(Error::Invalid("x").to_string().contains('x'));
    }
}
