//! C-ABI entry point matching `EA::Refpack::InflateBuf(void *dst, int dst_len, const void *src)`.
//!
//! Note: `EA::Refpack::InflateBuf` in the original binary ignores `dst_len` (unchecked stream read
//! terminating on opcode `0xFC..0xFF`) and returns the declared decompressed size (`0` if `src` is null).
//! Here we honor the exact RefPack stream semantics at native ARM64/x86_64 speed with fast non-overlapping
//! slice copies and single-byte RLE fills.

/// Decompresses a RefPack stream from `src` into `dst`, returning the declared decompressed size.
///
/// # Safety
/// `src` must point to a valid RefPack stream (or be null, in which case 0 is returned) and `dst`
/// must be writable for at least the stream's decompressed size.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn sc_rust_refpack_inflate(
    dst: *mut u8,
    _dst_len: i32,
    src: *const u8,
) -> u32 {
    if src.is_null() {
        return 0;
    }
    // SAFETY: Caller upholds valid RefPack buffer pointers (same contract as EA::Refpack::InflateBuf).
    unsafe {
        let flag0 = *src;
        let long_size = (flag0 & 0x80) != 0;
        let has_comp = (flag0 & 0x01) != 0;
        let size_bytes = if long_size { 4usize } else { 3usize };
        let mut sp = src.add(2 + if has_comp { size_bytes } else { 0 });

        let declared = if long_size {
            u32::from_be_bytes([*sp, *sp.add(1), *sp.add(2), *sp.add(3)])
        } else {
            ((*sp as u32) << 16) | ((*sp.add(1) as u32) << 8) | (*sp.add(2) as u32)
        };
        sp = sp.add(size_bytes);

        let mut dp = dst;
        loop {
            let b0 = *sp;
            sp = sp.add(1);

            let (lit_len, copy_len, copy_off, stop) = if b0 < 0x80 {
                let b1 = *sp;
                sp = sp.add(1);
                let lit = (b0 & 0x03) as usize;
                let copy = (((b0 >> 2) & 0x07) as usize) + 3;
                let off = ((((b0 & 0x60) as usize) << 3) | (b1 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xC0 {
                let b1 = *sp;
                let b2 = *sp.add(1);
                sp = sp.add(2);
                let lit = ((b1 >> 6) & 0x03) as usize;
                let copy = ((b0 & 0x3F) as usize) + 4;
                let off = ((((b1 & 0x3F) as usize) << 8) | (b2 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xE0 {
                let b1 = *sp;
                let b2 = *sp.add(1);
                let b3 = *sp.add(2);
                sp = sp.add(3);
                let lit = (b0 & 0x03) as usize;
                let copy = ((((b0 & 0x0C) as usize) << 6) | (b3 as usize)) + 5;
                let off = ((((b0 & 0x10) as usize) << 12) | ((b1 as usize) << 8) | (b2 as usize)) + 1;
                (lit, copy, off, false)
            } else if b0 < 0xFC {
                let lit = (((b0 & 0x1F) as usize) + 1) * 4;
                (lit, 0, 0, false)
            } else {
                let lit = (b0 & 0x03) as usize;
                (lit, 0, 0, true)
            };

            if lit_len > 0 {
                core::ptr::copy_nonoverlapping(sp, dp, lit_len);
                sp = sp.add(lit_len);
                dp = dp.add(lit_len);
            }

            if stop {
                return declared;
            }

            if copy_len > 0 {
                let mut from = dp.sub(copy_off);
                if copy_off >= copy_len {
                    core::ptr::copy_nonoverlapping(from, dp, copy_len);
                    dp = dp.add(copy_len);
                } else if copy_off == 1 {
                    let b = *from;
                    core::ptr::write_bytes(dp, b, copy_len);
                    dp = dp.add(copy_len);
                } else {
                    let end = dp.add(copy_len);
                    while dp < end {
                        *dp = *from;
                        dp = dp.add(1);
                        from = from.add(1);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ffi_matches_safe_core() {
        let src = [0x10, 0xFB, 0x00, 0x00, 0x08, 0x82, 0x80, 0x01, b'A', b'B', 0xFC];
        let mut out = [0u8; 8];
        let n = unsafe { sc_rust_refpack_inflate(out.as_mut_ptr(), 8, src.as_ptr()) };
        assert_eq!(n, 8);
        assert_eq!(&out, b"ABABABAB");
        assert_eq!(unsafe { sc_rust_refpack_inflate(out.as_mut_ptr(), 8, core::ptr::null()) }, 0);
    }
}
