//! String utilities: UTF-8 ⇄ UTF-16(LE) conversion, C-string helpers,
//! `EA::StdC::StrtoU32`-compatible parsing and ASCII case-insensitive compare.
//!
//! SimCity's engine stores text as 16-bit `wchar_t` (UTF-16 code units, the
//! build uses `-fshort-wchar`) and serializes it little-endian. The
//! [`CodeUnit`] trait lets the parsing helpers here (and the resource-key
//! parser in [`crate::key`]) work uniformly over `u8` and `u16` strings.

use crate::ctype::to_lower32;
use crate::{Error, Result};
use std::cmp::Ordering;

/// A character code unit of an EA string: `char` (`u8`) or 16-bit `wchar_t` (`u16`).
pub trait CodeUnit: Copy + Eq + Default + std::fmt::Debug {
    /// Zero-extended numeric value of the code unit.
    fn value(self) -> u32;
    /// The code unit for an ASCII byte.
    fn from_ascii(b: u8) -> Self;
}

impl CodeUnit for u8 {
    fn value(self) -> u32 {
        u32::from(self)
    }
    fn from_ascii(b: u8) -> Self {
        b
    }
}

impl CodeUnit for u16 {
    fn value(self) -> u32 {
        u32::from(self)
    }
    fn from_ascii(b: u8) -> Self {
        u16::from(b)
    }
}

/// Length of a NUL-terminated string stored in `s` (or `s.len()` if no NUL).
#[must_use]
pub fn c_strlen<T: CodeUnit>(s: &[T]) -> usize {
    s.iter().position(|c| *c == T::default()).unwrap_or(s.len())
}

/// The prefix of `s` up to (excluding) the first NUL.
#[must_use]
pub fn c_str<T: CodeUnit>(s: &[T]) -> &[T] {
    &s[..c_strlen(s)]
}

/// Encodes a Rust string as UTF-16 code units (no terminator).
#[must_use]
pub fn to_utf16(s: &str) -> Vec<u16> {
    s.encode_utf16().collect()
}

/// Encodes a Rust string as UTF-16 code units followed by a NUL terminator,
/// ready to hand to `const wchar_t*` style APIs.
#[must_use]
pub fn to_utf16_nul(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Strictly decodes UTF-16 code units. Stops at the first NUL.
///
/// # Errors
/// [`Error::InvalidUtf16`] on an unpaired surrogate (with its code-unit index).
pub fn from_utf16(units: &[u16]) -> Result<String> {
    let units = c_str(units);
    let mut out = String::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let (decoded, width) = match units[i] {
            hi @ 0xD800..=0xDBFF => match units.get(i + 1) {
                Some(&lo @ 0xDC00..=0xDFFF) => {
                    let cp = 0x1_0000 + ((u32::from(hi) - 0xD800) << 10) + (u32::from(lo) - 0xDC00);
                    (char::from_u32(cp), 2)
                }
                _ => (None, 1),
            },
            0xDC00..=0xDFFF => (None, 1),
            u => (char::from_u32(u32::from(u)), 1),
        };
        out.push(decoded.ok_or(Error::InvalidUtf16 { offset: i })?);
        i += width;
    }
    Ok(out)
}

/// Decodes UTF-16, replacing unpaired surrogates with U+FFFD. Stops at NUL.
#[must_use]
pub fn from_utf16_lossy(units: &[u16]) -> String {
    char::decode_utf16(c_str(units).iter().copied())
        .map(|r| r.unwrap_or(char::REPLACEMENT_CHARACTER))
        .collect()
}

/// Reinterprets little-endian bytes as UTF-16 code units.
///
/// # Errors
/// [`Error::OddByteLength`] if `bytes.len()` is odd.
pub fn utf16le_units(bytes: &[u8]) -> Result<Vec<u16>> {
    if !bytes.len().is_multiple_of(2) {
        return Err(Error::OddByteLength { len: bytes.len() });
    }
    let (pairs, _) = bytes.as_chunks::<2>();
    Ok(pairs.iter().map(|p| u16::from_le_bytes(*p)).collect())
}

/// Serializes UTF-16 code units as little-endian bytes.
#[must_use]
pub fn utf16le_bytes(units: &[u16]) -> Vec<u8> {
    units.iter().flat_map(|u| u.to_le_bytes()).collect()
}

/// Decodes a UTF-16LE byte buffer into a `String` (stops at a NUL unit).
///
/// # Errors
/// [`Error::OddByteLength`] or [`Error::InvalidUtf16`].
pub fn decode_utf16le(bytes: &[u8]) -> Result<String> {
    from_utf16(&utf16le_units(bytes)?)
}

/// Encodes a string as UTF-16LE bytes (no terminator).
#[must_use]
pub fn encode_utf16le(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// Strictly decodes UTF-8 bytes (stops at the first NUL).
///
/// # Errors
/// [`Error::InvalidUtf8`] with the byte offset of the first invalid sequence.
pub fn from_utf8(bytes: &[u8]) -> Result<&str> {
    std::str::from_utf8(c_str(bytes)).map_err(|e| Error::InvalidUtf8 {
        offset: e.valid_up_to(),
    })
}

/// Converts UTF-8 bytes directly to UTF-16 code units.
///
/// # Errors
/// [`Error::InvalidUtf8`] for malformed input.
pub fn utf8_to_utf16(bytes: &[u8]) -> Result<Vec<u16>> {
    from_utf8(bytes).map(to_utf16)
}

/// Converts UTF-16 code units directly to UTF-8 bytes.
///
/// # Errors
/// [`Error::InvalidUtf16`] for unpaired surrogates.
pub fn utf16_to_utf8(units: &[u16]) -> Result<Vec<u8>> {
    from_utf16(units).map(String::into_bytes)
}

/// ASCII case-insensitive comparison (`EA::StdC::Stricmp`) over code units;
/// stops at NUL like the C original.
#[must_use]
pub fn stricmp<T: CodeUnit>(a: &[T], b: &[T]) -> Ordering {
    let a = c_str(a).iter().map(|c| to_lower32(c.value()));
    let b = c_str(b).iter().map(|c| to_lower32(c.value()));
    a.cmp(b)
}

/// ASCII case-insensitive equality (NUL-terminated semantics).
#[must_use]
pub fn eq_ignore_case<T: CodeUnit>(a: &[T], b: &[T]) -> bool {
    stricmp(a, b) == Ordering::Equal
}

/// Result of [`strtou64`] / [`strtou32`]: the parsed value and the number of
/// code units consumed (0 when no digits were found, like `endptr == str`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Parsed<T> {
    /// Parsed value.
    pub value: T,
    /// Code units consumed, including whitespace, sign and `0x` prefix.
    pub consumed: usize,
    /// Whether the magnitude overflowed 64 bits (`errno == ERANGE`).
    pub overflow: bool,
}

/// `EA::StdC::StrtoU64(str, &end, base)` (`StrtoU64Common(..., bUnsigned = true)`).
///
/// * Leading ASCII whitespace (`Isspace`) and one optional `+`/`-` are skipped.
/// * `base == 0` selects 16 for `0x`/`0X`, 8 for a leading `0`, else 10.
/// * With base 16 a `0x` prefix is skipped (even if no hex digit follows).
/// * Digits are `0-9`, `a-z`, `A-Z` limited to `base`; parsing stops at the
///   first other code unit or NUL.
/// * Overflow beyond 64 bits yields `u64::MAX` (and `overflow = true`).
/// * A leading `-` negates the result with 64-bit wrap-around — even after
///   overflow, so `"-<huge>"` yields `1`, exactly like the original.
///
/// Returns `None` for an invalid base (1 or greater than 36), where the
/// original returns 0 and leaves `end` at the start.
#[must_use]
pub fn strtou64<T: CodeUnit>(s: &[T], base: u32) -> Option<Parsed<u64>> {
    if base == 1 || base > 36 {
        return None;
    }
    let s = c_str(s);
    let at = |i: usize| s.get(i).map_or(0, |c| c.value());
    let is_space = |c: u32| matches!(c, 0x20 | 0x09..=0x0D);

    let mut i = 0;
    while is_space(at(i)) {
        i += 1;
    }
    let negative = at(i) == 0x2D;
    if matches!(at(i), 0x2B | 0x2D) {
        i += 1;
    }
    let x_follows = at(i) == 0x30 && (at(i + 1) | 0x20) == 0x78;
    let base = match base {
        0 if x_follows => 16,
        0 if at(i) == 0x30 => 8,
        0 => 10,
        b => b,
    };
    if base == 16 && x_follows {
        i += 2;
    }

    let digit = |c: u32| -> Option<u64> {
        let d = match c {
            0x30..=0x39 => c - 0x30,
            0x41..=0x5A => c - 0x41 + 10,
            0x61..=0x7A => c - 0x61 + 10,
            _ => return None,
        };
        (d < base).then_some(u64::from(d))
    };

    let start = i;
    let mut acc: u64 = 0;
    let mut overflow = false;
    while let Some(d) = digit(at(i)) {
        match acc.checked_mul(u64::from(base)).and_then(|v| v.checked_add(d)) {
            Some(v) if !overflow => acc = v,
            _ => overflow = true,
        }
        i += 1;
    }
    if i == start {
        return Some(Parsed { value: 0, consumed: 0, overflow: false });
    }
    let magnitude = if overflow { u64::MAX } else { acc };
    let value = if negative { magnitude.wrapping_neg() } else { magnitude };
    Some(Parsed { value, consumed: i, overflow })
}

/// `EA::StdC::StrtoU32(str, &end, base)`.
///
/// In this build `StrtoU32` is a thin wrapper over the 64-bit parser and the
/// caller keeps only the low 32 bits, so values wider than 32 bits are
/// **truncated**, not saturated (`"123456789abcdef0"` → `0x9abcdef0`).
/// See [`strtou64`] for the remaining rules.
#[must_use]
pub fn strtou32<T: CodeUnit>(s: &[T], base: u32) -> Option<Parsed<u32>> {
    strtou64(s, base).map(|p| Parsed {
        // Truncation is the documented original behaviour.
        value: p.value as u32,
        consumed: p.consumed,
        overflow: p.overflow,
    })
}

/// Formats a value as `0x%08x` (lower-case, zero-padded), the canonical way
/// SimCity prints IDs.
#[must_use]
pub fn format_hex32(value: u32) -> String {
    format!("0x{value:08x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_roundtrip() {
        let s = "Sim City — ünïcödé 🏙";
        let w = to_utf16(s);
        assert_eq!(from_utf16(&w).unwrap(), s);
        assert_eq!(from_utf16_lossy(&w), s);
        let nul = to_utf16_nul("ab");
        assert_eq!(nul, vec![0x61, 0x62, 0]);
        assert_eq!(from_utf16(&nul).unwrap(), "ab");
        assert_eq!(utf16_to_utf8(&w).unwrap(), s.as_bytes());
        assert_eq!(utf8_to_utf16(s.as_bytes()).unwrap(), w);
    }

    #[test]
    fn utf16_errors() {
        let bad = [0x61, 0xD800, 0x62];
        assert_eq!(from_utf16(&bad), Err(Error::InvalidUtf16 { offset: 1 }));
        assert_eq!(from_utf16_lossy(&bad), "a\u{FFFD}b");
        let lone_low = [0xDC00];
        assert_eq!(from_utf16(&lone_low), Err(Error::InvalidUtf16 { offset: 0 }));
    }

    #[test]
    fn utf16le_bytes_roundtrip() {
        let bytes = encode_utf16le("Hi€");
        assert_eq!(bytes, vec![b'H', 0, b'i', 0, 0xAC, 0x20]);
        assert_eq!(decode_utf16le(&bytes).unwrap(), "Hi€");
        assert_eq!(utf16le_bytes(&utf16le_units(&bytes).unwrap()), bytes);
        assert_eq!(utf16le_units(&[1, 2, 3]), Err(Error::OddByteLength { len: 3 }));
    }

    #[test]
    fn utf8_errors() {
        assert_eq!(from_utf8(b"ok\0junk").unwrap(), "ok");
        assert_eq!(from_utf8(&[b'a', 0xFF]), Err(Error::InvalidUtf8 { offset: 1 }));
    }

    #[test]
    fn c_string_helpers() {
        assert_eq!(c_strlen(b"abc\0def"), 3);
        assert_eq!(c_strlen::<u8>(b"abc"), 3);
        assert_eq!(c_str(&[1u16, 2, 0, 3]), &[1, 2]);
    }

    #[test]
    fn case_insensitive_compare() {
        assert!(eq_ignore_case(b"Hello", b"hELLO"));
        assert!(eq_ignore_case(b"abc\0x", b"ABC"));
        assert_eq!(stricmp(b"abc", b"abd"), Ordering::Less);
        assert_eq!(stricmp(b"b", b"A"), Ordering::Greater);
        assert_eq!(stricmp(b"ab", b"abc"), Ordering::Less);
        assert!(eq_ignore_case(&to_utf16("ÀB"), &to_utf16("Àb")));
        assert!(!eq_ignore_case(&to_utf16("À"), &to_utf16("à")), "ASCII-only folding");
    }

    #[test]
    fn strtou32_hex_and_decimal() {
        let p = strtou32(b"0x1F", 16).unwrap();
        assert_eq!((p.value, p.consumed, p.overflow), (0x1F, 4, false));
        assert_eq!(strtou32(b"deadBEEF", 16).unwrap().value, 0xDEAD_BEEF);
        assert_eq!(strtou32(b"  42abc", 10).unwrap(), Parsed { value: 42, consumed: 4, overflow: false });
        assert_eq!(strtou32(b"0x10", 0).unwrap().value, 16);
        assert_eq!(strtou32(b"010", 0).unwrap().value, 8);
        assert_eq!(strtou32(b"10", 0).unwrap().value, 10);
        assert_eq!(strtou32(&to_utf16("ff"), 16).unwrap().value, 255);
        assert_eq!(strtou32(b"+5.type", 10).unwrap(), Parsed { value: 5, consumed: 2, overflow: false });
    }

    #[test]
    fn strtou32_truncates_wide_values() {
        let p = strtou32(b"123456789abcdef0", 16).unwrap();
        assert_eq!((p.value, p.overflow, p.consumed), (0x9ABC_DEF0, false, 16));
        assert_eq!(strtou64(b"123456789abcdef0", 16).unwrap().value, 0x1234_5678_9ABC_DEF0);
    }

    #[test]
    fn strtou_edge_cases() {
        assert_eq!(strtou32(b"zz", 10).unwrap(), Parsed { value: 0, consumed: 0, overflow: false });
        let p = strtou64(b"1ffffffffffffffff", 16).unwrap();
        assert_eq!((p.value, p.overflow, p.consumed), (u64::MAX, true, 17));
        assert_eq!(strtou64(b"-1ffffffffffffffff", 16).unwrap().value, 1, "negated saturation");
        assert_eq!(strtou32(b"-1", 10).unwrap().value, u32::MAX);
        assert_eq!(strtou32(b"+7", 10).unwrap().value, 7);
        // "0x" is consumed as a prefix, then no digits: nothing parsed.
        assert_eq!(strtou32(b"0x", 16).unwrap(), Parsed { value: 0, consumed: 0, overflow: false });
        assert_eq!(strtou32(b"0", 0).unwrap(), Parsed { value: 0, consumed: 1, overflow: false });
        assert_eq!(strtou32(b"1", 1), None);
        assert_eq!(strtou32(b"1", 37), None);
        assert_eq!(strtou32(b"z", 36).unwrap().value, 35);
        assert_eq!(strtou32(b"\t\n 9", 10).unwrap().value, 9);
    }

    #[test]
    fn hex_format() {
        assert_eq!(format_hex32(0xAB), "0x000000ab");
        assert_eq!(format_hex32(u32::MAX), "0xffffffff");
    }
}
