//! EA::StdC character classification and case mapping.
//!
//! SimCity's EAStdC build uses 256-entry case tables (`EASTDC_WLOWER_MAP` /
//! `EASTDC_WUPPER_MAP`, image offsets `0xfa7040` / `0xfa7140`) that only map the
//! ASCII letters; bytes `0x80..=0xFF` map to themselves. The wide (`wchar_t`,
//! which is **16-bit** in this build: `-fshort-wchar`) and `char32_t` overloads
//! pass any code point above `0xFF` through unchanged and use the same table
//! otherwise, so case folding is effectively ASCII-only for every width.
//!
//! These helpers are `const fn` so they can be used to build lookup tables.

/// Case transformation applied by the EA string hash functions
/// (`EA::StdC::CharCase`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(u32)]
pub enum CharCase {
    /// Hash characters exactly as stored (`kCharCaseAny`).
    #[default]
    AsIs = 0,
    /// Fold to lower case before hashing (`kCharCaseLower`).
    Lower = 1,
    /// Fold to upper case before hashing (`kCharCaseUpper`).
    Upper = 2,
}

impl CharCase {
    /// Converts the raw EA enum value. Unknown values yield `None`
    /// (the original functions return the seed unchanged for them).
    #[must_use]
    pub const fn from_raw(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::AsIs),
            1 => Some(Self::Lower),
            2 => Some(Self::Upper),
            _ => None,
        }
    }

    /// Applies this case mapping to an 8-bit character (`EA::StdC::Tolower(char)`).
    #[must_use]
    pub const fn apply8(self, c: u8) -> u8 {
        match self {
            Self::AsIs => c,
            Self::Lower => to_lower8(c),
            Self::Upper => to_upper8(c),
        }
    }

    /// Applies this case mapping to a 16-bit code unit (`EA::StdC::Tolower(wchar_t)`).
    #[must_use]
    pub const fn apply16(self, c: u16) -> u16 {
        match self {
            Self::AsIs => c,
            Self::Lower => to_lower16(c),
            Self::Upper => to_upper16(c),
        }
    }

    /// Applies this case mapping to a 32-bit code point (`EA::StdC::Tolower(char32_t)`).
    #[must_use]
    pub const fn apply32(self, c: u32) -> u32 {
        match self {
            Self::AsIs => c,
            Self::Lower => to_lower32(c),
            Self::Upper => to_upper32(c),
        }
    }
}

/// `EA::StdC::Tolower(char)`: ASCII-only lower-casing.
#[must_use]
pub const fn to_lower8(c: u8) -> u8 {
    c.to_ascii_lowercase()
}

/// `EA::StdC::Toupper(char)`: ASCII-only upper-casing.
#[must_use]
pub const fn to_upper8(c: u8) -> u8 {
    c.to_ascii_uppercase()
}

/// `EA::StdC::Tolower(wchar_t)` for the 16-bit `wchar_t` of this build.
#[must_use]
pub const fn to_lower16(c: u16) -> u16 {
    if c > 0xFF { c } else { to_lower8(c as u8) as u16 }
}

/// `EA::StdC::Toupper(wchar_t)` for the 16-bit `wchar_t` of this build.
#[must_use]
pub const fn to_upper16(c: u16) -> u16 {
    if c > 0xFF { c } else { to_upper8(c as u8) as u16 }
}

/// `EA::StdC::Tolower(char32_t)`.
#[must_use]
pub const fn to_lower32(c: u32) -> u32 {
    if c > 0xFF { c } else { to_lower8(c as u8) as u32 }
}

/// `EA::StdC::Toupper(char32_t)`.
#[must_use]
pub const fn to_upper32(c: u32) -> u32 {
    if c > 0xFF { c } else { to_upper8(c as u8) as u32 }
}

/// `EA::StdC::Isdigit(char)`: ASCII decimal digit.
#[must_use]
pub const fn is_digit(c: u32) -> bool {
    matches!(c, 0x30..=0x39)
}

/// `EA::StdC::Isxdigit(char)`: ASCII hexadecimal digit.
#[must_use]
pub const fn is_xdigit(c: u32) -> bool {
    matches!(c, 0x30..=0x39 | 0x41..=0x46 | 0x61..=0x66)
}

/// Numeric value of an ASCII hex digit, or `None`.
#[must_use]
pub const fn hex_value(c: u32) -> Option<u32> {
    match c {
        0x30..=0x39 => Some(c - 0x30),
        0x41..=0x46 => Some(c - 0x41 + 10),
        0x61..=0x66 => Some(c - 0x61 + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ascii_letters_fold() {
        assert_eq!(to_lower8(b'A'), b'a');
        assert_eq!(to_lower8(b'Z'), b'z');
        assert_eq!(to_upper8(b'a'), b'A');
        assert_eq!(to_lower8(b'@'), b'@');
        assert_eq!(to_lower8(b'['), b'[');
    }

    #[test]
    fn high_bytes_are_identity() {
        // The EA table maps 0x80..=0xFF to themselves (no Latin-1 folding).
        for c in 0x80u8..=0xFF {
            assert_eq!(to_lower8(c), c);
            assert_eq!(to_upper8(c), c);
        }
        assert_eq!(to_lower16(0x00C0), 0x00C0); // 'À' stays
        assert_eq!(to_lower16(0x0410), 0x0410); // Cyrillic 'А' passes through
        assert_eq!(to_lower32(0x1F600), 0x1F600);
    }

    #[test]
    fn wide_ascii_folds() {
        assert_eq!(to_lower16(u16::from(b'Q')), u16::from(b'q'));
        assert_eq!(to_upper32(u32::from(b'q')), u32::from(b'Q'));
    }

    #[test]
    fn char_case_roundtrip() {
        assert_eq!(CharCase::from_raw(0), Some(CharCase::AsIs));
        assert_eq!(CharCase::from_raw(1), Some(CharCase::Lower));
        assert_eq!(CharCase::from_raw(2), Some(CharCase::Upper));
        assert_eq!(CharCase::from_raw(3), None);
        assert_eq!(CharCase::Upper.apply8(b'x'), b'X');
        assert_eq!(CharCase::AsIs.apply16(u16::from(b'x')), u16::from(b'x'));
    }

    #[test]
    fn digit_classes() {
        assert!(is_digit(u32::from(b'0')));
        assert!(!is_digit(u32::from(b'a')));
        assert!(is_xdigit(u32::from(b'f')));
        assert!(is_xdigit(u32::from(b'F')));
        assert!(!is_xdigit(u32::from(b'g')));
        assert_eq!(hex_value(u32::from(b'c')), Some(12));
        assert_eq!(hex_value(u32::from(b'x')), None);
    }
}
