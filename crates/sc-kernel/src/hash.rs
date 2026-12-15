//! String and buffer hashes with exact `EA::StdC` (EAHashString) semantics.
//!
//! * **FNV-1** (multiply, *then* xor — not FNV-1a) in 32- and 64-bit widths.
//! * **DJB2** (`h * 33 + c`).
//! * The `*_str8` / `*_str16` / `*_str32` variants treat their input like a C
//!   string: hashing stops at the first NUL code unit (or at the end of the
//!   slice).
//!
//! # Sign-extension quirk
//!
//! For the 8-bit string variants with [`CharCase::Lower`] / [`CharCase::Upper`],
//! the original code calls `Tolower(char)` and then **sign-extends** the
//! resulting `char` before mixing it into the hash. Bytes `0x80..=0xFF`
//! therefore contribute `0xFFFF_FF80..=0xFFFF_FFFF` (or the 64-bit equivalent),
//! whereas [`CharCase::AsIs`] zero-extends. This is reproduced bit-for-bit
//! because resource IDs baked into SimCity's data depend on it.
//!
//! # Spark IDs
//!
//! [`sp_id_from_name`] is `SPIDFromName`: FNV-1/32, offset basis seed,
//! lower-cased. It is the canonical "name → 32-bit ID" hash used by Spark and
//! SimCity for resource instances, groups and types.

use crate::ctype::{CharCase, to_lower8};
use std::hash::{BuildHasher, Hasher};

/// FNV-1 32-bit offset basis (`EA::StdC::kFNV1InitialValue`).
pub const FNV1_32_INIT: u32 = 0x811C_9DC5;
/// FNV-1 32-bit prime.
pub const FNV1_32_PRIME: u32 = 0x0100_0193;
/// FNV-1 64-bit offset basis (`EA::StdC::kFNV64InitialValue`).
pub const FNV1_64_INIT: u64 = 0xCBF2_9CE4_8422_2325;
/// FNV-1 64-bit prime.
pub const FNV1_64_PRIME: u64 = 0x0000_0100_0000_01B3;
/// DJB2 conventional seed (`EA::StdC::kDJB2InitialValue`).
pub const DJB2_INIT: u32 = 5381;

/// Folds an 8-bit character the way `FNV1_String8` / `DJB2_String8` do:
/// zero-extended for [`CharCase::AsIs`], sign-extended after case mapping
/// otherwise.
#[must_use]
const fn fold8(c: u8, case: CharCase) -> u32 {
    match case {
        CharCase::AsIs => c as u32,
        _ => case.apply8(c) as i8 as i32 as u32,
    }
}

/// 64-bit counterpart of [`fold8`] (`FNV64_String8` sign-extends to 64 bits).
#[must_use]
const fn fold8_64(c: u8, case: CharCase) -> u64 {
    match case {
        CharCase::AsIs => c as u64,
        _ => case.apply8(c) as i8 as i64 as u64,
    }
}

/// Iterates a C-style string: stops at the first zero code unit.
fn c_str<T: Copy + PartialEq + Default>(s: &[T]) -> impl Iterator<Item = T> + '_ {
    s.iter().copied().take_while(|c| *c != T::default())
}

/// `EA::StdC::FNV1(const void*, size_t, uint32_t)`: FNV-1/32 over raw bytes.
#[must_use]
pub fn fnv1(data: &[u8], init: u32) -> u32 {
    data.iter()
        .fold(init, |h, &b| h.wrapping_mul(FNV1_32_PRIME) ^ u32::from(b))
}

/// `EA::StdC::FNV1_String8`: FNV-1/32 over a NUL-terminated 8-bit string.
#[must_use]
pub fn fnv1_str8(s: &[u8], init: u32, case: CharCase) -> u32 {
    c_str(s).fold(init, |h, c| h.wrapping_mul(FNV1_32_PRIME) ^ fold8(c, case))
}

/// `EA::StdC::FNV1_String16`: FNV-1/32 over a NUL-terminated 16-bit string.
/// Code units are zero-extended after case mapping.
#[must_use]
pub fn fnv1_str16(s: &[u16], init: u32, case: CharCase) -> u32 {
    c_str(s).fold(init, |h, c| {
        h.wrapping_mul(FNV1_32_PRIME) ^ u32::from(case.apply16(c))
    })
}

/// `EA::StdC::FNV1_String32`: FNV-1/32 over a NUL-terminated 32-bit string.
#[must_use]
pub fn fnv1_str32(s: &[u32], init: u32, case: CharCase) -> u32 {
    c_str(s).fold(init, |h, c| h.wrapping_mul(FNV1_32_PRIME) ^ case.apply32(c))
}

/// `EA::StdC::FNV64(const void*, size_t, uint64_t)`: FNV-1/64 over raw bytes.
#[must_use]
pub fn fnv64(data: &[u8], init: u64) -> u64 {
    data.iter()
        .fold(init, |h, &b| h.wrapping_mul(FNV1_64_PRIME) ^ u64::from(b))
}

/// `EA::StdC::FNV64_String8`: FNV-1/64 over a NUL-terminated 8-bit string.
#[must_use]
pub fn fnv64_str8(s: &[u8], init: u64, case: CharCase) -> u64 {
    c_str(s).fold(init, |h, c| {
        h.wrapping_mul(FNV1_64_PRIME) ^ fold8_64(c, case)
    })
}

/// `EA::StdC::FNV64_String16`: FNV-1/64 over a NUL-terminated 16-bit string.
#[must_use]
pub fn fnv64_str16(s: &[u16], init: u64, case: CharCase) -> u64 {
    c_str(s).fold(init, |h, c| {
        h.wrapping_mul(FNV1_64_PRIME) ^ u64::from(case.apply16(c))
    })
}

/// `EA::StdC::DJB2(const void*, size_t, uint32_t)`: `h = h * 33 + byte`.
#[must_use]
pub fn djb2(data: &[u8], init: u32) -> u32 {
    data.iter()
        .fold(init, |h, &b| h.wrapping_mul(33).wrapping_add(u32::from(b)))
}

/// `EA::StdC::DJB2_String8`: DJB2 over a NUL-terminated 8-bit string
/// (same sign-extension rule as [`fnv1_str8`]).
#[must_use]
pub fn djb2_str8(s: &[u8], init: u32, case: CharCase) -> u32 {
    c_str(s).fold(init, |h, c| {
        h.wrapping_mul(33).wrapping_add(fold8(c, case))
    })
}

/// `EA::StdC::DJB2_String16`: DJB2 over a NUL-terminated 16-bit string.
#[must_use]
pub fn djb2_str16(s: &[u16], init: u32, case: CharCase) -> u32 {
    c_str(s).fold(init, |h, c| {
        h.wrapping_mul(33).wrapping_add(u32::from(case.apply16(c)))
    })
}

/// `SPIDFromName(const char*)`: case-insensitive FNV-1/32 of a name.
///
/// ```
/// use sc_kernel::hash::{sp_id_from_name, FNV1_32_INIT};
/// assert_eq!(sp_id_from_name(""), FNV1_32_INIT);
/// assert_eq!(sp_id_from_name("Foo"), sp_id_from_name("fOO"));
/// ```
#[must_use]
pub fn sp_id_from_name(name: &str) -> u32 {
    fnv1_str8(name.as_bytes(), FNV1_32_INIT, CharCase::Lower)
}

/// `SPIDFromName(const wchar_t*)`: case-insensitive FNV-1/32 of a UTF-16 name.
#[must_use]
pub fn sp_id_from_name16(name: &[u16]) -> u32 {
    fnv1_str16(name, FNV1_32_INIT, CharCase::Lower)
}

/// Group IDs derived from names always carry this bit (see
/// [`sp_group_id_from_name`]).
pub const NAMED_GROUP_FLAG: u32 = 0x8000_0000;

/// `SPGroupIDFromName(const char*, uint32_t* scheme)`.
///
/// Names that start with `'@'` denote a group scheme and yield `0`;
/// otherwise the result is [`sp_id_from_name`] with [`NAMED_GROUP_FLAG`] set.
/// (The scheme out-parameter of the original is always `0xFFFFFFFF` because
/// `GroupSchemeIDFromName` is a stub in this build.)
#[must_use]
pub fn sp_group_id_from_name(name: &str) -> u32 {
    if name.as_bytes().first() == Some(&b'@') {
        0
    } else {
        sp_id_from_name(name) | NAMED_GROUP_FLAG
    }
}

/// Wide (`wchar_t`) counterpart of [`sp_group_id_from_name`].
#[must_use]
pub fn sp_group_id_from_name16(name: &[u16]) -> u32 {
    if name.first() == Some(&u16::from(b'@')) {
        0
    } else {
        sp_id_from_name16(name) | NAMED_GROUP_FLAG
    }
}

/// `(anonymous)::HashName32(const char*, unsigned)` from SPID.cpp: like
/// [`fnv1_str8`] with [`CharCase::Lower`] but bounded by length instead of
/// NUL (embedded NULs are hashed).
#[must_use]
pub fn hash_name32(name: &[u8]) -> u32 {
    name.iter().fold(FNV1_32_INIT, |h, &c| {
        h.wrapping_mul(FNV1_32_PRIME) ^ (to_lower8(c) as i8 as i32 as u32)
    })
}

/// Wide counterpart of [`hash_name32`].
#[must_use]
pub fn hash_name32_16(name: &[u16]) -> u32 {
    name.iter().fold(FNV1_32_INIT, |h, &c| {
        h.wrapping_mul(FNV1_32_PRIME) ^ u32::from(CharCase::Lower.apply16(c))
    })
}

/// Streaming FNV-1/32 hasher, usable with `std::collections::HashMap`.
///
/// `finish()` returns the 32-bit state zero-extended to `u64`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fnv1Hasher32 {
    state: u32,
}

impl Fnv1Hasher32 {
    /// Creates a hasher seeded with an arbitrary initial value.
    #[must_use]
    pub const fn with_seed(seed: u32) -> Self {
        Self { state: seed }
    }

    /// Current 32-bit hash value.
    #[must_use]
    pub const fn value(&self) -> u32 {
        self.state
    }
}

impl Default for Fnv1Hasher32 {
    fn default() -> Self {
        Self::with_seed(FNV1_32_INIT)
    }
}

impl Hasher for Fnv1Hasher32 {
    fn finish(&self) -> u64 {
        u64::from(self.state)
    }

    fn write(&mut self, bytes: &[u8]) {
        self.state = fnv1(bytes, self.state);
    }
}

/// Streaming FNV-1/64 hasher.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fnv1Hasher64 {
    state: u64,
}

impl Fnv1Hasher64 {
    /// Creates a hasher seeded with an arbitrary initial value.
    #[must_use]
    pub const fn with_seed(seed: u64) -> Self {
        Self { state: seed }
    }
}

impl Default for Fnv1Hasher64 {
    fn default() -> Self {
        Self::with_seed(FNV1_64_INIT)
    }
}

impl Hasher for Fnv1Hasher64 {
    fn finish(&self) -> u64 {
        self.state
    }

    fn write(&mut self, bytes: &[u8]) {
        self.state = fnv64(bytes, self.state);
    }
}

/// [`BuildHasher`] producing [`Fnv1Hasher64`] (deterministic across runs).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BuildFnv1;

impl BuildHasher for BuildFnv1 {
    type Hasher = Fnv1Hasher64;

    fn build_hasher(&self) -> Self::Hasher {
        Fnv1Hasher64::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn fnv1_32_reference_vectors() {
        // Official FNV-1 (not 1a) test vectors.
        assert_eq!(fnv1(b"", FNV1_32_INIT), 0x811C_9DC5);
        assert_eq!(fnv1(b"a", FNV1_32_INIT), 0x050C_5D7E);
        assert_eq!(fnv1(b"foobar", FNV1_32_INIT), 0x31F0_B262);
    }

    #[test]
    fn fnv1_64_reference_vectors() {
        assert_eq!(fnv64(b"", FNV1_64_INIT), FNV1_64_INIT);
        assert_eq!(fnv64(b"a", FNV1_64_INIT), 0xAF63_BD4C_8601_B7BE);
        assert_eq!(fnv64(b"foobar", FNV1_64_INIT), 0x340D_8765_A4DD_A9C2);
    }

    #[test]
    fn string_variants_stop_at_nul() {
        assert_eq!(
            fnv1_str8(b"foo\0bar", FNV1_32_INIT, CharCase::AsIs),
            fnv1(b"foo", FNV1_32_INIT)
        );
        let w: Vec<u16> = "foo\0bar".encode_utf16().collect();
        assert_eq!(
            fnv1_str16(&w, FNV1_32_INIT, CharCase::AsIs),
            fnv1(b"foo", FNV1_32_INIT)
        );
    }

    #[test]
    fn case_folding() {
        let lower = fnv1_str8(b"foobar", FNV1_32_INIT, CharCase::AsIs);
        assert_eq!(fnv1_str8(b"FooBAR", FNV1_32_INIT, CharCase::Lower), lower);
        let upper = fnv1_str8(b"FOOBAR", FNV1_32_INIT, CharCase::AsIs);
        assert_eq!(fnv1_str8(b"foobar", FNV1_32_INIT, CharCase::Upper), upper);
        assert_eq!(
            fnv64_str8(b"FooBar", FNV1_64_INIT, CharCase::Lower),
            fnv64(b"foobar", FNV1_64_INIT)
        );
        let w: Vec<u16> = "FooBar".encode_utf16().collect();
        assert_eq!(
            fnv64_str16(&w, FNV1_64_INIT, CharCase::Lower),
            fnv64(b"foobar", FNV1_64_INIT)
        );
        assert_eq!(fnv1_str32(&[0x41, 0x42], FNV1_32_INIT, CharCase::Lower), fnv1(b"ab", FNV1_32_INIT));
    }

    #[test]
    fn high_byte_sign_extension_quirk() {
        let h0 = FNV1_32_INIT.wrapping_mul(FNV1_32_PRIME);
        // AsIs zero-extends ...
        assert_eq!(fnv1_str8(&[0xC3], FNV1_32_INIT, CharCase::AsIs), h0 ^ 0xC3);
        // ... while case-folded variants sign-extend.
        assert_eq!(fnv1_str8(&[0xC3], FNV1_32_INIT, CharCase::Lower), h0 ^ 0xFFFF_FFC3);
        assert_eq!(fnv1_str8(&[0xC3], FNV1_32_INIT, CharCase::Upper), h0 ^ 0xFFFF_FFC3);
        let h64 = FNV1_64_INIT.wrapping_mul(FNV1_64_PRIME);
        assert_eq!(
            fnv64_str8(&[0x80], FNV1_64_INIT, CharCase::Lower),
            h64 ^ 0xFFFF_FFFF_FFFF_FF80
        );
        assert_eq!(hash_name32(&[0xC3]), h0 ^ 0xFFFF_FFC3);
        // The wide variant zero-extends.
        assert_eq!(fnv1_str16(&[0xC3], FNV1_32_INIT, CharCase::Lower), h0 ^ 0xC3);
    }

    #[test]
    fn djb2_vectors() {
        assert_eq!(djb2(b"", DJB2_INIT), DJB2_INIT);
        assert_eq!(djb2(b"a", DJB2_INIT), 5381 * 33 + 97);
        assert_eq!(djb2_str8(b"A\0zz", DJB2_INIT, CharCase::Lower), 5381 * 33 + 97);
        let w: Vec<u16> = "AB".encode_utf16().collect();
        assert_eq!(djb2_str16(&w, DJB2_INIT, CharCase::Lower), djb2(b"ab", DJB2_INIT));
        assert_eq!(
            djb2_str8(&[0xFF], 0, CharCase::Upper),
            0xFFFF_FFFF,
            "sign-extended 0xFF"
        );
    }

    #[test]
    fn sp_ids() {
        assert_eq!(sp_id_from_name("A"), fnv1(b"a", FNV1_32_INIT));
        let w: Vec<u16> = "Foobar".encode_utf16().collect();
        assert_eq!(sp_id_from_name16(&w), sp_id_from_name("foobar"));
        assert_eq!(sp_id_from_name("foobar"), 0x31F0_B262);
    }

    #[test]
    fn group_ids() {
        assert_eq!(sp_group_id_from_name("@scheme"), 0);
        assert_eq!(sp_group_id_from_name("foobar"), 0x31F0_B262 | NAMED_GROUP_FLAG);
        let w: Vec<u16> = "@x".encode_utf16().collect();
        assert_eq!(sp_group_id_from_name16(&w), 0);
        let w: Vec<u16> = "FOOBAR".encode_utf16().collect();
        assert_eq!(sp_group_id_from_name16(&w), 0xB1F0_B262);
    }

    #[test]
    fn hash_name32_is_length_bounded() {
        assert_eq!(hash_name32(b""), FNV1_32_INIT);
        assert_eq!(hash_name32(b"FooBar"), 0x31F0_B262);
        assert_ne!(hash_name32(b"a\0b"), hash_name32(b"a"));
        let w: Vec<u16> = "FooBar".encode_utf16().collect();
        assert_eq!(hash_name32_16(&w), 0x31F0_B262);
    }

    #[test]
    fn streaming_hashers() {
        let mut h = Fnv1Hasher32::default();
        h.write(b"foo");
        h.write(b"bar");
        assert_eq!(h.value(), 0x31F0_B262);
        assert_eq!(h.finish(), 0x31F0_B262);

        let mut h = Fnv1Hasher64::default();
        h.write(b"foobar");
        assert_eq!(h.finish(), 0x340D_8765_A4DD_A9C2);

        let mut map: HashMap<&str, i32, BuildFnv1> = HashMap::with_hasher(BuildFnv1);
        map.insert("x", 1);
        assert_eq!(map.get("x"), Some(&1));
    }
}
