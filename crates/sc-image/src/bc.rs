//! Clean-room BC1 / BC2 / BC3 (DXT1 / DXT3 / DXT5) block decoders.
//!
//! Each 4x4 block decodes to 16 RGBA8 texels (64 bytes, row-major). The
//! surface decoders handle widths and heights that are not multiples of 4 by
//! clipping the edge blocks.
//!
//! Colour endpoints are RGB565 expanded to 8 bits by bit replication;
//! interpolated colours use `(2a + b + 1) / 3` (rounded) and `(a + b) / 2`
//! (truncated).
//! As in Direct3D 10+, BC2/BC3 colour blocks are always decoded in 4-colour
//! mode regardless of endpoint order; only BC1 has the 3-colour +
//! transparent-black "punch-through" mode.

use crate::pixel::PixelFormat;
use crate::{Error, Result, ensure_len};

/// Decoded 4x4 block: 16 RGBA8 texels in row-major order.
pub type DecodedBlock = [u8; 64];

/// How the colour half of a block interprets `c0 <= c1`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ColorMode {
    /// BC1 semantics: `c0 <= c1` selects 3 colours + transparent black.
    Bc1,
    /// BC2/BC3 semantics: always 4 opaque colours.
    FourColor,
}

/// Expands an RGB565 word to RGBA8 (opaque).
pub const fn rgb565_to_rgba8(c: u16) -> [u8; 4] {
    let r = ((c >> 11) & 0x1F) as u8;
    let g = ((c >> 5) & 0x3F) as u8;
    let b = (c & 0x1F) as u8;
    [
        (r << 3) | (r >> 2),
        (g << 2) | (g >> 4),
        (b << 3) | (b >> 2),
        255,
    ]
}

#[inline]
fn mix(a: [u8; 4], b: [u8; 4], wa: u16, wb: u16) -> [u8; 4] {
    let d = wa + wb;
    let f = |x: u8, y: u8| ((u16::from(x) * wa + u16::from(y) * wb + d / 2) / d) as u8;
    [f(a[0], b[0]), f(a[1], b[1]), f(a[2], b[2]), 255]
}

/// Builds the 4-entry colour palette of a BC colour block.
pub fn color_palette(c0: u16, c1: u16, mode: ColorMode) -> [[u8; 4]; 4] {
    let p0 = rgb565_to_rgba8(c0);
    let p1 = rgb565_to_rgba8(c1);
    if mode == ColorMode::FourColor || c0 > c1 {
        [p0, p1, mix(p0, p1, 2, 1), mix(p0, p1, 1, 2)]
    } else {
        // Truncating midpoint (rounding would differ by at most one LSB).
        let mid = |x: u8, y: u8| ((u16::from(x) + u16::from(y)) / 2) as u8;
        [
            p0,
            p1,
            [mid(p0[0], p1[0]), mid(p0[1], p1[1]), mid(p0[2], p1[2]), 255],
            [0, 0, 0, 0],
        ]
    }
}

/// Decodes the 8-byte colour half of a block into `out` (alpha included).
fn decode_color(block: &[u8], mode: ColorMode, out: &mut DecodedBlock) {
    let c0 = u16::from_le_bytes([block[0], block[1]]);
    let c1 = u16::from_le_bytes([block[2], block[3]]);
    let palette = color_palette(c0, c1, mode);
    let indices = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
    for (i, texel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        *texel = palette[((indices >> (2 * i)) & 0b11) as usize];
    }
}

/// Decodes one 8-byte BC1 (DXT1) block, including 1-bit punch-through alpha.
pub fn decode_bc1_block(block: &[u8; 8]) -> DecodedBlock {
    let mut out = [0u8; 64];
    decode_color(block, ColorMode::Bc1, &mut out);
    out
}

/// Decodes one 16-byte BC2 (DXT3) block: 4-bit explicit alpha + colour.
pub fn decode_bc2_block(block: &[u8; 16]) -> DecodedBlock {
    let mut out = [0u8; 64];
    decode_color(&block[8..], ColorMode::FourColor, &mut out);
    let alpha = u64::from_le_bytes(block[..8].try_into().expect("8-byte slice"));
    for (i, texel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let a4 = ((alpha >> (4 * i)) & 0xF) as u8;
        texel[3] = a4 * 17;
    }
    out
}

/// Builds the 8-entry BC3 / BC4 alpha palette from its two endpoints.
///
/// `a0 > a1` selects 8 interpolated values; otherwise 6 interpolated values
/// plus explicit 0 and 255.
pub fn alpha_palette(a0: u8, a1: u8) -> [u8; 8] {
    let (a, b) = (u16::from(a0), u16::from(a1));
    let mut p = [a0, a1, 0, 0, 0, 0, 0, 0];
    if a0 > a1 {
        for i in 1..7u16 {
            p[usize::from(i) + 1] = (((7 - i) * a + i * b + 3) / 7) as u8;
        }
    } else {
        for i in 1..5u16 {
            p[usize::from(i) + 1] = (((5 - i) * a + i * b + 2) / 5) as u8;
        }
        p[6] = 0;
        p[7] = 255;
    }
    p
}

/// Decodes one 16-byte BC3 (DXT5) block: interpolated alpha + colour.
pub fn decode_bc3_block(block: &[u8; 16]) -> DecodedBlock {
    let mut out = [0u8; 64];
    decode_color(&block[8..], ColorMode::FourColor, &mut out);
    let palette = alpha_palette(block[0], block[1]);
    let mut bits = [0u8; 8];
    bits[..6].copy_from_slice(&block[2..8]);
    let indices = u64::from_le_bytes(bits);
    for (i, texel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        texel[3] = palette[((indices >> (3 * i)) & 0b111) as usize];
    }
    out
}

/// Decodes one block of `format` (`Bc1`, `Bc2` or `Bc3`).
///
/// `block` must be exactly [`PixelFormat::block_bytes`] long.
pub fn decode_block(format: PixelFormat, block: &[u8]) -> Result<DecodedBlock> {
    let expect = format.block_bytes();
    if !format.is_compressed() {
        return Err(Error::UnsupportedFormat(format));
    }
    if block.len() != expect {
        return Err(Error::InvalidLength {
            len: block.len(),
            multiple_of: expect,
        });
    }
    Ok(match format {
        PixelFormat::Bc1 => decode_bc1_block(block.try_into().expect("checked length")),
        PixelFormat::Bc2 => decode_bc2_block(block.try_into().expect("checked length")),
        _ => decode_bc3_block(block.try_into().expect("checked length")),
    })
}

/// Decodes a whole BCn surface into tightly packed RGBA8 written to `out`.
///
/// `data` must hold at least `format.surface_size(width, height)` bytes and
/// `out` at least `width * height * 4` bytes.
pub fn decode_into(
    format: PixelFormat,
    data: &[u8],
    width: u32,
    height: u32,
    out: &mut [u8],
) -> Result<()> {
    if !format.is_compressed() {
        return Err(Error::UnsupportedFormat(format));
    }
    ensure_len(format.surface_size(width, height)?, data.len())?;
    let out_stride = (width as usize).checked_mul(4).ok_or(Error::SizeOverflow)?;
    let out_len = out_stride
        .checked_mul(height as usize)
        .ok_or(Error::SizeOverflow)?;
    ensure_len(out_len, out.len())?;

    let block_bytes = format.block_bytes();
    let blocks_x = format.units(width) as usize;
    let blocks_y = format.units(height) as usize;
    let (w, h) = (width as usize, height as usize);
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let off = (by * blocks_x + bx) * block_bytes;
            let texels = decode_block(format, &data[off..off + block_bytes])?;
            let px = bx * 4;
            let cols = (w - px).min(4);
            for row in 0..(h - by * 4).min(4) {
                let dst = (by * 4 + row) * out_stride + px * 4;
                out[dst..dst + cols * 4].copy_from_slice(&texels[row * 16..row * 16 + cols * 4]);
            }
        }
    }
    Ok(())
}

/// Allocating variant of [`decode_into`].
pub fn decode(format: PixelFormat, data: &[u8], width: u32, height: u32) -> Result<Vec<u8>> {
    let len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|v| v.checked_mul(4))
        .ok_or(Error::SizeOverflow)?;
    let mut out = vec![0; len];
    decode_into(format, data, width, height, &mut out)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: u16 = 0xF800;
    const GREEN: u16 = 0x07E0;
    const BLUE: u16 = 0x001F;
    const WHITE: u16 = 0xFFFF;

    fn color_half(c0: u16, c1: u16, indices: u32) -> [u8; 8] {
        let mut b = [0u8; 8];
        b[..2].copy_from_slice(&c0.to_le_bytes());
        b[2..4].copy_from_slice(&c1.to_le_bytes());
        b[4..].copy_from_slice(&indices.to_le_bytes());
        b
    }

    fn texel(out: &DecodedBlock, i: usize) -> [u8; 4] {
        out[i * 4..i * 4 + 4].try_into().unwrap()
    }

    #[test]
    fn rgb565_expansion_is_full_range() {
        assert_eq!(rgb565_to_rgba8(0), [0, 0, 0, 255]);
        assert_eq!(rgb565_to_rgba8(WHITE), [255, 255, 255, 255]);
        assert_eq!(rgb565_to_rgba8(RED), [255, 0, 0, 255]);
        assert_eq!(rgb565_to_rgba8(GREEN), [0, 255, 0, 255]);
        assert_eq!(rgb565_to_rgba8(BLUE), [0, 0, 255, 255]);
        // r5 = 16 -> 0b10000_100 = 132
        assert_eq!(rgb565_to_rgba8(16 << 11)[0], 132);
    }

    #[test]
    fn bc1_solid_block() {
        let out = decode_bc1_block(&color_half(RED, 0, 0));
        for i in 0..16 {
            assert_eq!(texel(&out, i), [255, 0, 0, 255]);
        }
    }

    #[test]
    fn bc1_four_color_interpolation() {
        // c0 = white > c1 = black; indices 0,1,2,3 repeating.
        let idx = 0b11_10_01_00_11_10_01_00_11_10_01_00_11_10_01_00u32;
        let out = decode_bc1_block(&color_half(WHITE, 0, idx));
        assert_eq!(texel(&out, 0), [255, 255, 255, 255]);
        assert_eq!(texel(&out, 1), [0, 0, 0, 255]);
        assert_eq!(texel(&out, 2), [170, 170, 170, 255]);
        assert_eq!(texel(&out, 3), [85, 85, 85, 255]);
        assert_eq!(texel(&out, 15), [85, 85, 85, 255]);
    }

    #[test]
    fn bc1_punchthrough_alpha() {
        // c0 = black <= c1 = white -> 3-colour mode.
        let idx = 0b11_10_01_00u32;
        let out = decode_bc1_block(&color_half(0, WHITE, idx));
        assert_eq!(texel(&out, 0), [0, 0, 0, 255]);
        assert_eq!(texel(&out, 1), [255, 255, 255, 255]);
        assert_eq!(texel(&out, 2), [127, 127, 127, 255]);
        assert_eq!(texel(&out, 3), [0, 0, 0, 0]);
        // Equal endpoints are also 3-colour mode.
        let out = decode_bc1_block(&color_half(RED, RED, 0xFFFF_FFFF));
        assert_eq!(texel(&out, 5), [0, 0, 0, 0]);
    }

    #[test]
    fn bc2_explicit_alpha() {
        let mut block = [0u8; 16];
        // Alpha nibbles 0..=15 in texel order.
        let mut alpha = 0u64;
        for i in 0..16u64 {
            alpha |= i << (4 * i);
        }
        block[..8].copy_from_slice(&alpha.to_le_bytes());
        // c0 <= c1 must still be 4-colour in BC2: index 3 is opaque.
        block[8..].copy_from_slice(&color_half(0, WHITE, 0xFFFF_FFFF));
        let out = decode_bc2_block(&block);
        for i in 0..16 {
            let t = texel(&out, i);
            assert_eq!(t[3], (i as u8) * 17);
            assert_eq!(&t[..3], &[170, 170, 170]);
        }
    }

    #[test]
    fn bc2_solid() {
        let mut block = [0xFFu8; 16];
        block[8..].copy_from_slice(&color_half(BLUE, BLUE, 0));
        let out = decode_bc2_block(&block);
        for i in 0..16 {
            assert_eq!(texel(&out, i), [0, 0, 255, 255]);
        }
    }

    #[test]
    fn bc3_alpha_palettes() {
        assert_eq!(alpha_palette(255, 0), [255, 0, 219, 182, 146, 109, 73, 36]);
        assert_eq!(alpha_palette(0, 255), [0, 255, 51, 102, 153, 204, 0, 255]);
        assert_eq!(
            alpha_palette(100, 100),
            [100, 100, 100, 100, 100, 100, 0, 255]
        );
    }

    #[test]
    fn bc3_interpolated_block() {
        let mut block = [0u8; 16];
        block[0] = 255;
        block[1] = 0;
        // 3-bit indices: texel i gets index i % 8.
        let mut idx = 0u64;
        for i in 0..16u64 {
            idx |= (i % 8) << (3 * i);
        }
        block[2..8].copy_from_slice(&idx.to_le_bytes()[..6]);
        block[8..].copy_from_slice(&color_half(GREEN, 0, 0));
        let out = decode_bc3_block(&block);
        let pal = alpha_palette(255, 0);
        for i in 0..16 {
            let t = texel(&out, i);
            assert_eq!(t[3], pal[i % 8]);
            assert_eq!(&t[..3], &[0, 255, 0]);
        }
    }

    #[test]
    fn bc3_six_value_mode() {
        let mut block = [0u8; 16];
        block[0] = 0;
        block[1] = 255;
        let idx: u64 = 6 | (7 << 3) | (2 << 6);
        block[2..8].copy_from_slice(&idx.to_le_bytes()[..6]);
        block[8..].copy_from_slice(&color_half(WHITE, WHITE, 0));
        let out = decode_bc3_block(&block);
        assert_eq!(texel(&out, 0)[3], 0);
        assert_eq!(texel(&out, 1)[3], 255);
        assert_eq!(texel(&out, 2)[3], 51);
        assert_eq!(texel(&out, 3)[3], 0);
    }

    #[test]
    fn decode_surface_clips_npot() {
        // 6x5 BC1 surface = 2x2 blocks; each block a distinct solid colour.
        let colors = [RED, GREEN, BLUE, WHITE];
        let mut data = Vec::new();
        for c in colors {
            data.extend_from_slice(&color_half(c, 0, 0));
        }
        let out = decode(PixelFormat::Bc1, &data, 6, 5).unwrap();
        assert_eq!(out.len(), 6 * 5 * 4);
        let px =
            |x: usize, y: usize| -> [u8; 4] { out[(y * 6 + x) * 4..][..4].try_into().unwrap() };
        assert_eq!(px(0, 0), [255, 0, 0, 255]);
        assert_eq!(px(3, 3), [255, 0, 0, 255]);
        assert_eq!(px(4, 0), [0, 255, 0, 255]);
        assert_eq!(px(5, 3), [0, 255, 0, 255]);
        assert_eq!(px(0, 4), [0, 0, 255, 255]);
        assert_eq!(px(5, 4), [255, 255, 255, 255]);
    }

    #[test]
    fn decode_tiny_surface() {
        let mut block = [0u8; 16];
        block[0] = 128;
        block[1] = 128;
        block[8..].copy_from_slice(&color_half(RED, RED, 0));
        let out = decode(PixelFormat::Bc3, &block, 1, 1).unwrap();
        assert_eq!(out, vec![255, 0, 0, 128]);
        let out = decode(PixelFormat::Bc2, &[0u8; 16], 2, 2).unwrap();
        assert_eq!(out.len(), 16);
    }

    #[test]
    fn decode_errors() {
        assert_eq!(
            decode(PixelFormat::Rgba8, &[0; 16], 2, 2),
            Err(Error::UnsupportedFormat(PixelFormat::Rgba8))
        );
        assert_eq!(
            decode(PixelFormat::Bc1, &[0; 8], 8, 4),
            Err(Error::BufferTooSmall {
                needed: 16,
                actual: 8
            })
        );
        assert_eq!(
            decode_block(PixelFormat::Bc3, &[0; 8]),
            Err(Error::InvalidLength {
                len: 8,
                multiple_of: 16
            })
        );
        let mut out = [0u8; 4];
        assert!(decode_into(PixelFormat::Bc1, &[0; 8], 2, 2, &mut out).is_err());
        assert_eq!(
            decode(PixelFormat::Bc1, &[], 0, 0).unwrap(),
            Vec::<u8>::new()
        );
    }
}
