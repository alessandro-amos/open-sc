//! Clean-room EA RefPack / QFS decompressor.
//!
//! Pure safe Rust core (`core` module with `#![forbid(unsafe_code)]`) plus a thin
//! C-ABI staticlib entry point (`sc_rust_refpack_inflate`) for live integration into
//! `open-sc` runtime binaries.

pub mod ffi;

pub mod core {
    #![forbid(unsafe_code)]

    /// Errors returned by bounded RefPack decompression.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum RefPackError {
        /// Input ended before the header or command stream finished.
        UnexpectedEof,
        /// Output buffer is smaller than the declared or written payload.
        OutputTooSmall,
        /// Back-reference offset points before the start of the output buffer.
        InvalidOffset,
    }

    /// Reads the declared decompressed byte length from a RefPack header.
    pub fn decompressed_size(src: &[u8]) -> Result<usize, RefPackError> {
        let (size, _) = parse_header(src)?;
        Ok(size)
    }

    #[inline]
    fn parse_header(src: &[u8]) -> Result<(usize, usize), RefPackError> {
        if src.len() < 2 {
            return Err(RefPackError::UnexpectedEof);
        }
        let flag0 = src[0];
        let long_size = (flag0 & 0x80) != 0;
        let has_compressed_size = (flag0 & 0x01) != 0;
        let size_bytes = if long_size { 4 } else { 3 };
        let mut pos = 2;
        if has_compressed_size {
            pos += size_bytes;
        }
        if src.len() < pos + size_bytes {
            return Err(RefPackError::UnexpectedEof);
        }
        let decomp = if long_size {
            u32::from_be_bytes([src[pos], src[pos + 1], src[pos + 2], src[pos + 3]]) as usize
        } else {
            ((src[pos] as usize) << 16) | ((src[pos + 1] as usize) << 8) | (src[pos + 2] as usize)
        };
        Ok((decomp, pos + size_bytes))
    }

    /// Decompresses a RefPack stream into `dst`, returning the declared decompressed size.
    pub fn inflate_into(src: &[u8], dst: &mut [u8]) -> Result<usize, RefPackError> {
        let (declared_size, mut sp) = parse_header(src)?;
        let mut dp = 0usize;

        loop {
            let b0 = *src.get(sp).ok_or(RefPackError::UnexpectedEof)?;
            sp += 1;

            let (lit_len, copy_len, copy_off, stop) = if b0 < 0x80 {
                // 2-byte short command: 0..3 literals, 3..10 copy, 1..1024 offset
                let b1 = *src.get(sp).ok_or(RefPackError::UnexpectedEof)?;
                sp += 1;
                let lit = (b0 & 0x03) as usize;
                let copy = (((b0 >> 2) & 0x07) as usize) + 3;
                let off = ((((b0 & 0x60) as usize) << 3) | (b1 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xC0 {
                // 3-byte medium command: 0..3 literals, 4..67 copy, 1..16384 offset
                let b1 = *src.get(sp).ok_or(RefPackError::UnexpectedEof)?;
                let b2 = *src.get(sp + 1).ok_or(RefPackError::UnexpectedEof)?;
                sp += 2;
                let lit = ((b1 >> 6) & 0x03) as usize;
                let copy = ((b0 & 0x3F) as usize) + 4;
                let off = ((((b1 & 0x3F) as usize) << 8) | (b2 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xE0 {
                // 4-byte long command: 0..3 literals, 5..1028 copy, 1..131072 offset
                let b1 = *src.get(sp).ok_or(RefPackError::UnexpectedEof)?;
                let b2 = *src.get(sp + 1).ok_or(RefPackError::UnexpectedEof)?;
                let b3 = *src.get(sp + 2).ok_or(RefPackError::UnexpectedEof)?;
                sp += 3;
                let lit = (b0 & 0x03) as usize;
                let copy = ((((b0 & 0x0C) as usize) << 6) | (b3 as usize)) + 5;
                let off = ((((b0 & 0x10) as usize) << 12) | ((b1 as usize) << 8) | (b2 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xFC {
                // 1-byte long literal run: 4..112 bytes
                let lit = (((b0 & 0x1F) as usize) + 1) * 4;
                (lit, 0, 0, false)
            } else {
                // 1-byte stop command: 0..3 trailing literals
                let lit = (b0 & 0x03) as usize;
                (lit, 0, 0, true)
            };

            if lit_len > 0 {
                let s_end = sp.checked_add(lit_len).ok_or(RefPackError::UnexpectedEof)?;
                let d_end = dp.checked_add(lit_len).ok_or(RefPackError::OutputTooSmall)?;
                if s_end > src.len() {
                    return Err(RefPackError::UnexpectedEof);
                }
                if d_end > dst.len() {
                    return Err(RefPackError::OutputTooSmall);
                }
                dst[dp..d_end].copy_from_slice(&src[sp..s_end]);
                sp = s_end;
                dp = d_end;
            }

            if stop {
                return Ok(declared_size);
            }

            if copy_len > 0 {
                if copy_off == 0 || copy_off > dp {
                    return Err(RefPackError::InvalidOffset);
                }
                let d_end = dp.checked_add(copy_len).ok_or(RefPackError::OutputTooSmall)?;
                if d_end > dst.len() {
                    return Err(RefPackError::OutputTooSmall);
                }
                let mut from = dp - copy_off;
                if copy_off >= copy_len {
                    dst.copy_within(from..from + copy_len, dp);
                    dp = d_end;
                } else if copy_off == 1 {
                    let b = dst[from];
                    dst[dp..d_end].fill(b);
                    dp = d_end;
                } else {
                    while dp < d_end {
                        dst[dp] = dst[from];
                        dp += 1;
                        from += 1;
                    }
                }
            }
        }
    }

    /// Allocates and decompresses a RefPack stream into a `Vec<u8>`.
    pub fn inflate(src: &[u8]) -> Result<Vec<u8>, RefPackError> {
        let size = decompressed_size(src)?;
        let mut out = vec![0u8; size];
        inflate_into(src, &mut out)?;
        Ok(out)
    }
}

pub use core::{RefPackError, decompressed_size, inflate, inflate_into};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stop_only_empty_payload() {
        // 0x10 0xFB + 3-byte size 0 + stop(0 literals)
        let src = [0x10, 0xFB, 0x00, 0x00, 0x00, 0xFC];
        assert_eq!(decompressed_size(&src).unwrap(), 0);
        assert_eq!(inflate(&src).unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn literal_stop_and_long_literal() {
        // 4-byte literal run (0xE0 => 4 bytes "ABCD") + stop with 2 literals ("EF")
        let src = [0x10, 0xFB, 0x00, 0x00, 0x06, 0xE0, b'A', b'B', b'C', b'D', 0xFE, b'E', b'F'];
        assert_eq!(inflate(&src).unwrap(), b"ABCDEF");
    }

    #[test]
    fn short_2byte_overlapping_rle_copy() {
        // 2-byte cmd: lit=1 ('X'), copy=5 (bits 4..2 = 2 -> 2+3=5), off=1 (b1=0 -> 0+1=1)
        // b0 = (0<<5) | (2<<2) | 1 = 0x09, b1 = 0x00
        let src = [0x10, 0xFB, 0x00, 0x00, 0x06, 0x09, 0x00, b'X', 0xFC];
        assert_eq!(inflate(&src).unwrap(), b"XXXXXX");
    }

    #[test]
    fn medium_3byte_copy_with_overlapping_pattern() {
        // 2 literals ("AB"), then 3-byte cmd: lit=0, copy=6 (b0=0x82 -> 2+4=6), off=2 (b1=0x00, b2=0x01 -> 1+1=2)
        // First emit "AB" via 2-byte? Easier: 3-byte cmd with lit=2 (b1 = 2<<6 | 0 = 0x80), b2 = 0x01 (off=2), b0 = 0x82 (copy=6)
        let src = [0x10, 0xFB, 0x00, 0x00, 0x08, 0x82, 0x80, 0x01, b'A', b'B', 0xFC];
        assert_eq!(inflate(&src).unwrap(), b"ABABABAB");
    }

    #[test]
    fn long_4byte_copy_and_32bit_compressed_size_header() {
        // flag0 = 0x81 (long 4-byte sizes + compressed size present), flag1 = 0xFB
        // compressed_size = 0x00000011, decompressed_size = 0x00000008
        // 4-byte cmd: lit=3 ("XYZ"), copy=5 (b0=0xC3, b3=0), off=3 (b1=0, b2=2 -> 2+1=3)
        let src = [
            0x81, 0xFB,
            0x00, 0x00, 0x00, 0x11,
            0x00, 0x00, 0x00, 0x08,
            0xC3, 0x00, 0x02, 0x00, b'X', b'Y', b'Z',
            0xFC,
        ];
        assert_eq!(inflate(&src).unwrap(), b"XYZXYZXY");
    }

    #[test]
    fn rejects_invalid_offset_and_truncated_input() {
        let bad_off = [0x10, 0xFB, 0x00, 0x00, 0x04, 0x00, 0x00, 0xFC]; // copy off=1 with dp=0
        assert_eq!(inflate(&bad_off), Err(RefPackError::InvalidOffset));

        let trunc = [0x10, 0xFB, 0x00];
        assert_eq!(inflate(&trunc), Err(RefPackError::UnexpectedEof));
    }
}
