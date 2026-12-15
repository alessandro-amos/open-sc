//! Cyclic redundancy checks with exact `EA::StdC` (EAHashCRC) semantics.
//!
//! All lookup tables are generated at compile time and were verified
//! entry-for-entry against the tables embedded in `SimCitysub`
//! (image offsets `0xfa7240`, `0xfa7440`, `0xfa7840`, `0xfa7c40`, `0xfa8040`).
//!
//! | EA function       | Rust                   | Algorithm                                              |
//! |-------------------|------------------------|--------------------------------------------------------|
//! | `CRC16`           | [`crc16`]              | reflected, poly `0x8005` (`0xA001` reversed)           |
//! | `CRC24`           | [`crc24`]              | reflected, reversed poly `0xAD85DD`, odd finalizer     |
//! | `CRC32`           | [`crc32`]              | MSB-first, poly `0x04C11DB7` (BZIP2 / MPEG-2 family)   |
//! | `CRC32Reverse`    | [`crc32_reverse`]      | reflected, poly `0xEDB88320` (**IEEE / zlib / PNG**)   |
//! | `CRC32Rwstdc`     | [`crc32_rwstdc`]       | RenderWare augmented-message variant                   |
//! | `CRC64`           | [`crc64`]              | MSB-first, poly `0x42F0E1EBA9EA3693` (ECMA-182)        |
//!
//! Every EA CRC takes an explicit initial value and a `finalize` flag. When
//! `finalize` is `true` the register is XOR-ed with all ones (CRC24: see
//! [`crc24`]). To checksum data in pieces, pass `finalize = false` for all but
//! the last chunk and feed the returned value back as the next `init`.

/// Conventional EA initial value for [`crc16`] (`kCRC16InitialValue`).
pub const CRC16_INIT: u16 = 0xFFFF;
/// Conventional EA initial value for [`crc24`] (`kCRC24InitialValue`).
pub const CRC24_INIT: u32 = 0x00FF_FFFF;
/// Conventional EA initial value for the 32-bit CRCs (`kCRC32InitialValue`).
pub const CRC32_INIT: u32 = 0xFFFF_FFFF;
/// Conventional EA initial value for [`crc64`] (`kCRC64InitialValue`).
pub const CRC64_INIT: u64 = 0xFFFF_FFFF_FFFF_FFFF;

const fn reflected_table(poly: u32) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = i as u32;
        let mut k = 0;
        while k < 8 {
            c = if c & 1 != 0 { (c >> 1) ^ poly } else { c >> 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const fn msb_table32(poly: u32) -> [u32; 256] {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u32) << 24;
        let mut k = 0;
        while k < 8 {
            c = if c & 0x8000_0000 != 0 { (c << 1) ^ poly } else { c << 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const fn msb_table64(poly: u64) -> [u64; 256] {
    let mut table = [0u64; 256];
    let mut i = 0;
    while i < 256 {
        let mut c = (i as u64) << 56;
        let mut k = 0;
        while k < 8 {
            c = if c & (1 << 63) != 0 { (c << 1) ^ poly } else { c << 1 };
            k += 1;
        }
        table[i] = c;
        i += 1;
    }
    table
}

const fn narrow16(t: [u32; 256]) -> [u16; 256] {
    let mut out = [0u16; 256];
    let mut i = 0;
    while i < 256 {
        out[i] = t[i] as u16;
        i += 1;
    }
    out
}

static CRC16_TABLE: [u16; 256] = narrow16(reflected_table(0xA001));
static CRC24_TABLE: [u32; 256] = reflected_table(0x00AD_85DD);
static CRC32_TABLE: [u32; 256] = msb_table32(0x04C1_1DB7);
static CRC32_REFLECTED_TABLE: [u32; 256] = reflected_table(0xEDB8_8320);
static CRC64_TABLE: [u64; 256] = msb_table64(0x42F0_E1EB_A9EA_3693);

#[inline]
const fn final_mask32(finalize: bool) -> u32 {
    if finalize { u32::MAX } else { 0 }
}

/// `EA::StdC::CRC16(data, len, init, finalize)` — reflected CRC-16 with the
/// IBM polynomial. With `init = 0, finalize = false` this is CRC-16/ARC; with
/// `init = 0xFFFF, finalize = false` it is CRC-16/MODBUS.
#[must_use]
pub fn crc16(data: &[u8], init: u16, finalize: bool) -> u16 {
    let crc = data.iter().fold(init, |crc, &b| {
        CRC16_TABLE[usize::from((crc as u8) ^ b)] ^ (crc >> 8)
    });
    crc ^ (final_mask32(finalize) as u16)
}

/// `EA::StdC::CRC24(data, len, init, finalize)`.
///
/// Reflected table-driven update with reversed polynomial `0xAD85DD`. The
/// original finalizer is unusual and reproduced verbatim: when `finalize` is
/// set the result is `!crc | 0xFF00_0000`; otherwise the raw register.
#[must_use]
pub fn crc24(data: &[u8], init: u32, finalize: bool) -> u32 {
    let crc = data.iter().fold(init, |crc, &b| {
        (crc >> 8) ^ CRC24_TABLE[usize::from((crc as u8) ^ b)]
    });
    if finalize { !crc | 0xFF00_0000 } else { crc }
}

/// `EA::StdC::CRC32(data, len, init, finalize)` — MSB-first CRC-32 with
/// polynomial `0x04C11DB7`. With `init = 0xFFFFFFFF, finalize = true` this is
/// CRC-32/BZIP2; with `finalize = false` it is CRC-32/MPEG-2.
#[must_use]
pub fn crc32(data: &[u8], init: u32, finalize: bool) -> u32 {
    let crc = data.iter().fold(init, |crc, &b| {
        (crc << 8) ^ CRC32_TABLE[usize::from(((crc >> 24) as u8) ^ b)]
    });
    crc ^ final_mask32(finalize)
}

/// `EA::StdC::CRC32Reverse(data, len, init, finalize)` — the reflected,
/// IEEE 802.3 CRC-32 used by zlib, PNG and ZIP. With
/// `init = 0xFFFFFFFF, finalize = true` it equals the standard `crc32()`.
#[must_use]
pub fn crc32_reverse(data: &[u8], init: u32, finalize: bool) -> u32 {
    let crc = data.iter().fold(init, |crc, &b| {
        (crc >> 8) ^ CRC32_REFLECTED_TABLE[usize::from((crc as u8) ^ b)]
    });
    crc ^ final_mask32(finalize)
}

/// Convenience: standard IEEE CRC-32 (zlib/PNG) of `data`.
#[must_use]
pub fn crc32_ieee(data: &[u8]) -> u32 {
    crc32_reverse(data, CRC32_INIT, true)
}

/// `EA::StdC::CRC32Rwstdc(data, len)` — RenderWare's "augmented message"
/// CRC-32 (MSB-first table, the first four bytes pre-loaded inverted).
///
/// Reproduced verbatim, including the irregular path for inputs shorter than
/// four bytes. The original reads `data[0]` even for empty input; this port
/// returns `0` in that case instead of reading out of bounds.
#[must_use]
pub fn crc32_rwstdc(data: &[u8]) -> u32 {
    match data {
        [] => 0,
        [first, ..] if data.len() <= 3 => {
            let mut crc = u32::from(*first);
            for &b in data {
                let idx = usize::from(crc as u8);
                crc = (u32::from(b) | (crc << 8)) ^ CRC32_TABLE[idx];
            }
            crc
        }
        [a, b, c, d, rest @ ..] => {
            let mut crc = !u32::from_be_bytes([*a, *b, *c, *d]);
            for &byte in rest {
                let idx = (crc >> 24) as usize;
                crc = (u32::from(byte) | (crc << 8)) ^ CRC32_TABLE[idx];
            }
            !crc
        }
        _ => unreachable!("slices of length 1..=3 are handled above"),
    }
}

/// `EA::StdC::CRC64(data, len, init, finalize)` — MSB-first ECMA-182 CRC-64.
/// With `init = 0, finalize = false` this is CRC-64/ECMA-182; with
/// `init = !0, finalize = true` it is CRC-64/WE.
#[must_use]
pub fn crc64(data: &[u8], init: u64, finalize: bool) -> u64 {
    let crc = data.iter().fold(init, |crc, &b| {
        (crc << 8) ^ CRC64_TABLE[usize::from(((crc >> 56) as u8) ^ b)]
    });
    if finalize { !crc } else { crc }
}

/// Incremental IEEE CRC-32 (reflected, zlib-compatible).
///
/// ```
/// use sc_kernel::crc::Crc32;
/// let mut c = Crc32::new();
/// c.update(b"1234");
/// c.update(b"56789");
/// assert_eq!(c.finish(), 0xCBF4_3926);
/// ```
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crc32 {
    state: u32,
}

impl Crc32 {
    /// Starts a new checksum.
    #[must_use]
    pub const fn new() -> Self {
        Self { state: CRC32_INIT }
    }

    /// Feeds more bytes.
    pub fn update(&mut self, data: &[u8]) {
        self.state = crc32_reverse(data, self.state, false);
    }

    /// Returns the finalized checksum (the hasher may continue to be updated).
    #[must_use]
    pub const fn finish(&self) -> u32 {
        !self.state
    }
}

impl Default for Crc32 {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHECK: &[u8] = b"123456789";

    #[test]
    fn tables_match_simcity_image() {
        // First/middle/last entries dumped from SimCitysub.
        assert_eq!((CRC16_TABLE[1], CRC16_TABLE[0x80], CRC16_TABLE[255]), (0xC0C1, 0xA001, 0x4040));
        assert_eq!((CRC24_TABLE[1], CRC24_TABLE[0x80], CRC24_TABLE[255]), (0x00D6_A776, 0x00AD_85DD, 0x004D_9D2D));
        assert_eq!((CRC32_TABLE[1], CRC32_TABLE[0x80], CRC32_TABLE[255]), (0x04C1_1DB7, 0x690C_E0EE, 0xB1F7_40B4));
        assert_eq!(
            (CRC32_REFLECTED_TABLE[1], CRC32_REFLECTED_TABLE[0x80], CRC32_REFLECTED_TABLE[255]),
            (0x7707_3096, 0xEDB8_8320, 0x2D02_EF8D)
        );
        assert_eq!(
            (CRC64_TABLE[1], CRC64_TABLE[0x80], CRC64_TABLE[255]),
            (0x42F0_E1EB_A9EA_3693, 0xF6FA_E5C0_7D32_74CD, 0x9AFC_E626_CE85_B507)
        );
    }

    #[test]
    fn crc16_catalogue() {
        assert_eq!(crc16(CHECK, 0, false), 0xBB3D); // CRC-16/ARC
        assert_eq!(crc16(CHECK, 0xFFFF, false), 0x4B37); // CRC-16/MODBUS
        assert_eq!(crc16(CHECK, 0xFFFF, true), !0x4B37);
        assert_eq!(crc16(&[], 0x1234, true), !0x1234);
    }

    #[test]
    fn crc32_catalogue() {
        assert_eq!(crc32(CHECK, CRC32_INIT, true), 0xFC89_1918); // CRC-32/BZIP2
        assert_eq!(crc32(CHECK, CRC32_INIT, false), 0x0376_E6E7); // CRC-32/MPEG-2
        assert_eq!(crc32_reverse(CHECK, CRC32_INIT, true), 0xCBF4_3926); // IEEE
        assert_eq!(crc32_ieee(b""), 0);
        assert_eq!(crc32_ieee(b"The quick brown fox jumps over the lazy dog"), 0x414F_A339);
    }

    #[test]
    fn crc64_catalogue() {
        assert_eq!(crc64(CHECK, 0, false), 0x6C40_DF5F_0B49_7347); // ECMA-182
        assert_eq!(crc64(CHECK, CRC64_INIT, true), 0x62EC_59E3_F1A4_F00A); // CRC-64/WE
    }

    #[test]
    fn crc24_finalizer_quirk() {
        let raw = crc24(CHECK, CRC24_INIT, false);
        assert!(raw <= 0x00FF_FFFF, "24-bit register stays 24-bit");
        assert_eq!(crc24(CHECK, CRC24_INIT, true), !raw | 0xFF00_0000);
        assert_eq!(crc24(&[], 0x12, true), !0x12u32 | 0xFF00_0000);
        assert_eq!(crc24(&[], 0x12, false), 0x12);
    }

    #[test]
    fn chunked_equals_whole() {
        let (a, b) = CHECK.split_at(4);
        let part = crc32(a, CRC32_INIT, false);
        assert_eq!(crc32(b, part, true), crc32(CHECK, CRC32_INIT, true));
        let part = crc64(a, 0, false);
        assert_eq!(crc64(b, part, false), crc64(CHECK, 0, false));
        let mut c = Crc32::default();
        for chunk in CHECK.chunks(2) {
            c.update(chunk);
        }
        assert_eq!(c.finish(), 0xCBF4_3926);
    }

    #[test]
    fn rwstdc_paths() {
        assert_eq!(crc32_rwstdc(&[]), 0);
        // Exactly four bytes: the inverted preload is undone.
        assert_eq!(crc32_rwstdc(&[1, 2, 3, 4]), 0x0102_0304);
        // Short path, computed by hand from the reference loop.
        let t = &CRC32_TABLE;
        let crc0 = 0xABu32;
        let crc1 = (0xAB | (crc0 << 8)) ^ t[0xAB];
        assert_eq!(crc32_rwstdc(&[0xAB]), crc1);
        // Long path equals the generic augmented-message recurrence.
        let data = b"hello world";
        let mut crc = !u32::from_be_bytes(*b"hell");
        for &b in &data[4..] {
            crc = (u32::from(b) | (crc << 8)) ^ t[(crc >> 24) as usize];
        }
        assert_eq!(crc32_rwstdc(data), !crc);
    }
}
