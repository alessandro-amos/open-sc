//! Pixel formats and raw pixel-buffer manipulation.
//!
//! Everything here works on plain byte slices so it can be fed directly from
//! guest memory, Ultralight bitmaps or GL upload buffers:
//!
//! - [`swizzle_rb_in_place`] / [`swizzle_rb`]: BGRA8 ⇄ RGBA8 (the operation is
//!   its own inverse). Used for Ultralight dirty rects and `GL_BGRA` uploads.
//! - [`rgb8_to_rgba8`]: RGB8 → RGBA8 expansion with a constant alpha.
//! - [`flip_rows_in_place`] / [`flip_rows`]: vertical flip, converting between
//!   GL's bottom-up and the usual top-down row order.
//! - [`copy_subrect`]: stride-aware rectangle blit between two surfaces.

use crate::{Error, Result, ensure_len};

/// Pixel / texel storage format.
///
/// Byte order is memory order: [`PixelFormat::Bgra8`] stores `B, G, R, A`
/// bytes in that sequence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 8-bit red, green, blue, alpha.
    Rgba8,
    /// 8-bit blue, green, red, alpha (`GL_BGRA` / D3D `A8R8G8B8`).
    Bgra8,
    /// 8-bit red, green, blue (no alpha).
    Rgb8,
    /// Single 8-bit channel (red / luminance / alpha).
    R8,
    /// Two 8-bit channels.
    Rg8,
    /// Four IEEE half-float channels (8 bytes per pixel).
    Rgba16F,
    /// Four IEEE single-float channels (16 bytes per pixel).
    Rgba32F,
    /// BC1 / DXT1: 8 bytes per 4x4 block.
    Bc1,
    /// BC2 / DXT3: 16 bytes per 4x4 block (explicit 4-bit alpha).
    Bc2,
    /// BC3 / DXT5: 16 bytes per 4x4 block (interpolated alpha).
    Bc3,
}

impl PixelFormat {
    /// All formats, handy for exhaustive tests.
    pub const ALL: [PixelFormat; 10] = [
        Self::Rgba8,
        Self::Bgra8,
        Self::Rgb8,
        Self::R8,
        Self::Rg8,
        Self::Rgba16F,
        Self::Rgba32F,
        Self::Bc1,
        Self::Bc2,
        Self::Bc3,
    ];

    /// `true` for block-compressed (BCn) formats.
    pub const fn is_compressed(self) -> bool {
        matches!(self, Self::Bc1 | Self::Bc2 | Self::Bc3)
    }

    /// Bytes per pixel for uncompressed formats, `None` for block formats.
    pub const fn bytes_per_pixel(self) -> Option<usize> {
        match self {
            Self::R8 => Some(1),
            Self::Rg8 => Some(2),
            Self::Rgb8 => Some(3),
            Self::Rgba8 | Self::Bgra8 => Some(4),
            Self::Rgba16F => Some(8),
            Self::Rgba32F => Some(16),
            Self::Bc1 | Self::Bc2 | Self::Bc3 => None,
        }
    }

    /// Edge length of the storage unit: 4 for BCn blocks, 1 otherwise.
    pub const fn block_dim(self) -> u32 {
        if self.is_compressed() { 4 } else { 1 }
    }

    /// Bytes per storage unit (a pixel, or a 4x4 block for BCn).
    pub const fn block_bytes(self) -> usize {
        match self {
            Self::Bc1 => 8,
            Self::Bc2 | Self::Bc3 => 16,
            Self::R8 => 1,
            Self::Rg8 => 2,
            Self::Rgb8 => 3,
            Self::Rgba8 | Self::Bgra8 => 4,
            Self::Rgba16F => 8,
            Self::Rgba32F => 16,
        }
    }

    /// Number of colour channels in the decoded representation.
    pub const fn channel_count(self) -> usize {
        match self {
            Self::R8 => 1,
            Self::Rg8 => 2,
            Self::Rgb8 => 3,
            _ => 4,
        }
    }

    /// `true` if the format carries an alpha channel.
    pub const fn has_alpha(self) -> bool {
        !matches!(self, Self::R8 | Self::Rg8 | Self::Rgb8)
    }

    /// Number of storage units (blocks for BCn, pixels otherwise) along an
    /// axis of `extent` pixels. A zero extent yields zero units.
    pub const fn units(self, extent: u32) -> u32 {
        let d = self.block_dim();
        extent.div_ceil(d)
    }

    /// Tightly packed bytes per row (per block row for BCn).
    pub fn row_pitch(self, width: u32) -> Result<usize> {
        (self.units(width) as usize)
            .checked_mul(self.block_bytes())
            .ok_or(Error::SizeOverflow)
    }

    /// Number of rows (block rows for BCn) in a surface of `height` pixels.
    pub const fn row_count(self, height: u32) -> u32 {
        self.units(height)
    }

    /// Tightly packed byte size of a `width` x `height` surface.
    pub fn surface_size(self, width: u32, height: u32) -> Result<usize> {
        self.row_pitch(width)?
            .checked_mul(self.row_count(height) as usize)
            .ok_or(Error::SizeOverflow)
    }

    /// Bytes per pixel, or `Err(UnsupportedFormat)` for block formats.
    pub fn require_bpp(self) -> Result<usize> {
        self.bytes_per_pixel().ok_or(Error::UnsupportedFormat(self))
    }
}

/// An axis-aligned pixel rectangle (`x`, `y` is the top-left corner).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl Rect {
    /// Creates a rectangle.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// `true` if the rectangle covers no pixels.
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// `true` if the rectangle lies entirely inside a `width` x `height` area.
    pub fn fits_in(&self, width: u32, height: u32) -> bool {
        let right = u64::from(self.x) + u64::from(self.width);
        let bottom = u64::from(self.y) + u64::from(self.height);
        right <= u64::from(width) && bottom <= u64::from(height)
    }

    /// Intersection of two rectangles (`None` if they do not overlap).
    pub fn intersect(&self, other: &Rect) -> Option<Rect> {
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = (u64::from(self.x) + u64::from(self.width))
            .min(u64::from(other.x) + u64::from(other.width));
        let y1 = (u64::from(self.y) + u64::from(self.height))
            .min(u64::from(other.y) + u64::from(other.height));
        if x1 <= u64::from(x0) || y1 <= u64::from(y0) {
            return None;
        }
        // Both bounds are <= an existing u32 coordinate sum clamp, safe to narrow.
        let w = u32::try_from(x1 - u64::from(x0)).ok()?;
        let h = u32::try_from(y1 - u64::from(y0)).ok()?;
        Some(Rect::new(x0, y0, w, h))
    }
}

/// Minimum buffer length for `rows` rows of `row_bytes` at `stride`
/// (the final row need not be padded).
fn strided_len(row_bytes: usize, stride: usize, rows: usize) -> Result<usize> {
    if rows == 0 {
        return Ok(0);
    }
    stride
        .checked_mul(rows - 1)
        .and_then(|v| v.checked_add(row_bytes))
        .ok_or(Error::SizeOverflow)
}

fn validate_surface(
    len: usize,
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
) -> Result<()> {
    let bpp = format.require_bpp()?;
    let row = (width as usize)
        .checked_mul(bpp)
        .ok_or(Error::SizeOverflow)?;
    if stride < row {
        return Err(Error::InvalidStride { stride, min: row });
    }
    ensure_len(strided_len(row, stride, height as usize)?, len)
}

/// Borrowed, read-only view of an uncompressed, possibly padded surface.
#[derive(Debug, Clone, Copy)]
pub struct SurfaceRef<'a> {
    data: &'a [u8],
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
}

impl<'a> SurfaceRef<'a> {
    /// Wraps `data` as a `width` x `height` surface with rows `stride` bytes apart.
    ///
    /// Fails for block-compressed formats, a stride smaller than a row, or a
    /// buffer too short to hold all rows.
    pub fn new(
        data: &'a [u8],
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
    ) -> Result<Self> {
        validate_surface(data.len(), width, height, stride, format)?;
        Ok(Self {
            data,
            width,
            height,
            stride,
            format,
        })
    }

    /// Wraps a tightly packed surface (`stride == width * bpp`).
    pub fn tight(data: &'a [u8], width: u32, height: u32, format: PixelFormat) -> Result<Self> {
        let stride = format.row_pitch(width)?;
        format.require_bpp()?;
        Self::new(data, width, height, stride, format)
    }

    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub const fn stride(&self) -> usize {
        self.stride
    }
    pub const fn format(&self) -> PixelFormat {
        self.format
    }
    pub const fn data(&self) -> &'a [u8] {
        self.data
    }

    /// Bytes of row `y` (exactly `width * bpp` long). Panics if `y >= height`.
    pub fn row(&self, y: u32) -> &'a [u8] {
        let bpp = self.format.block_bytes();
        let start = y as usize * self.stride;
        &self.data[start..start + self.width as usize * bpp]
    }
}

/// Borrowed, mutable view of an uncompressed, possibly padded surface.
#[derive(Debug)]
pub struct SurfaceMut<'a> {
    data: &'a mut [u8],
    width: u32,
    height: u32,
    stride: usize,
    format: PixelFormat,
}

impl<'a> SurfaceMut<'a> {
    /// Mutable counterpart of [`SurfaceRef::new`].
    pub fn new(
        data: &'a mut [u8],
        width: u32,
        height: u32,
        stride: usize,
        format: PixelFormat,
    ) -> Result<Self> {
        validate_surface(data.len(), width, height, stride, format)?;
        Ok(Self {
            data,
            width,
            height,
            stride,
            format,
        })
    }

    /// Mutable counterpart of [`SurfaceRef::tight`].
    pub fn tight(data: &'a mut [u8], width: u32, height: u32, format: PixelFormat) -> Result<Self> {
        format.require_bpp()?;
        let stride = format.row_pitch(width)?;
        Self::new(data, width, height, stride, format)
    }

    pub const fn width(&self) -> u32 {
        self.width
    }
    pub const fn height(&self) -> u32 {
        self.height
    }
    pub const fn stride(&self) -> usize {
        self.stride
    }
    pub const fn format(&self) -> PixelFormat {
        self.format
    }

    /// Read-only view of the same memory.
    pub fn as_surface_ref(&self) -> SurfaceRef<'_> {
        SurfaceRef {
            data: self.data,
            width: self.width,
            height: self.height,
            stride: self.stride,
            format: self.format,
        }
    }

    /// Mutable bytes of row `y`. Panics if `y >= height`.
    pub fn row_mut(&mut self, y: u32) -> &mut [u8] {
        let bpp = self.format.block_bytes();
        let start = y as usize * self.stride;
        &mut self.data[start..start + self.width as usize * bpp]
    }

    /// Mutable bytes of the span `[x, x + w)` in row `y`.
    fn span_mut(&mut self, x: u32, y: u32, w: u32) -> &mut [u8] {
        let bpp = self.format.block_bytes();
        let start = y as usize * self.stride + x as usize * bpp;
        &mut self.data[start..start + w as usize * bpp]
    }
}

/// Swaps the R and B bytes of one 4-byte pixel packed as a little-endian word.
#[inline(always)]
fn swap_rb_word(v: u32) -> u32 {
    (v & 0xFF00_FF00) | ((v >> 16) & 0xFF) | ((v & 0xFF) << 16)
}

#[inline]
fn swizzle_chunks_in_place(buf: &mut [u8]) {
    for px in buf.as_chunks_mut::<4>().0 {
        *px = swap_rb_word(u32::from_le_bytes(*px)).to_le_bytes();
    }
}

/// Swaps bytes 0 and 2 of every 4-byte pixel in place (BGRA8 ⇄ RGBA8).
///
/// The operation is an involution, so the same call converts in both
/// directions. Fails if `buf.len()` is not a multiple of 4.
pub fn swizzle_rb_in_place(buf: &mut [u8]) -> Result<()> {
    if !buf.len().is_multiple_of(4) {
        return Err(Error::InvalidLength {
            len: buf.len(),
            multiple_of: 4,
        });
    }
    swizzle_chunks_in_place(buf);
    Ok(())
}

/// Alias of [`swizzle_rb_in_place`] named for the BGRA → RGBA direction.
pub fn bgra_to_rgba_in_place(buf: &mut [u8]) -> Result<()> {
    swizzle_rb_in_place(buf)
}

/// Alias of [`swizzle_rb_in_place`] named for the RGBA → BGRA direction.
pub fn rgba_to_bgra_in_place(buf: &mut [u8]) -> Result<()> {
    swizzle_rb_in_place(buf)
}

/// Out-of-place BGRA8 ⇄ RGBA8 swizzle of `src` into the front of `dst`.
///
/// `src.len()` must be a multiple of 4 and `dst` at least as long.
pub fn swizzle_rb(src: &[u8], dst: &mut [u8]) -> Result<()> {
    if !src.len().is_multiple_of(4) {
        return Err(Error::InvalidLength {
            len: src.len(),
            multiple_of: 4,
        });
    }
    ensure_len(src.len(), dst.len())?;
    for (s, d) in src
        .as_chunks::<4>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        *d = swap_rb_word(u32::from_le_bytes(*s)).to_le_bytes();
    }
    Ok(())
}

/// Allocating variant of [`swizzle_rb`].
pub fn swizzle_rb_to_vec(src: &[u8]) -> Result<Vec<u8>> {
    let mut out = vec![0; src.len()];
    swizzle_rb(src, &mut out)?;
    Ok(out)
}

/// Swizzles R/B only inside `rect` of a 4-byte-per-pixel surface.
///
/// This is the hot path for Ultralight dirty rectangles, which are copied out
/// of a BGRA bitmap with an arbitrary row stride.
pub fn swizzle_rb_rect_in_place(surface: &mut SurfaceMut<'_>, rect: Rect) -> Result<()> {
    if surface.format.block_bytes() != 4 || surface.format.is_compressed() {
        return Err(Error::UnsupportedFormat(surface.format));
    }
    if !rect.fits_in(surface.width, surface.height) {
        return Err(Error::RectOutOfBounds);
    }
    for y in rect.y..rect.y + rect.height {
        swizzle_chunks_in_place(surface.span_mut(rect.x, y, rect.width));
    }
    Ok(())
}

/// Expands tightly packed RGB8 into RGBA8 with constant `alpha`.
///
/// `src.len()` must be a multiple of 3; `dst` needs `src.len() / 3 * 4` bytes.
pub fn rgb8_to_rgba8(src: &[u8], dst: &mut [u8], alpha: u8) -> Result<()> {
    if !src.len().is_multiple_of(3) {
        return Err(Error::InvalidLength {
            len: src.len(),
            multiple_of: 3,
        });
    }
    let pixels = src.len() / 3;
    ensure_len(pixels * 4, dst.len())?;
    for (s, d) in src
        .as_chunks::<3>()
        .0
        .iter()
        .zip(dst.as_chunks_mut::<4>().0)
    {
        *d = [s[0], s[1], s[2], alpha];
    }
    Ok(())
}

/// Allocating variant of [`rgb8_to_rgba8`].
pub fn rgb8_to_rgba8_vec(src: &[u8], alpha: u8) -> Result<Vec<u8>> {
    let mut out = vec![0; src.len() / 3 * 4];
    rgb8_to_rgba8(src, &mut out, alpha)?;
    Ok(out)
}

/// Flips `rows` rows of `row_bytes` each, spaced `stride` bytes apart, in place.
///
/// Converts between GL's bottom-up (`glReadPixels`) and top-down row order.
/// Padding bytes between rows are left untouched.
pub fn flip_rows_in_place(
    buf: &mut [u8],
    row_bytes: usize,
    stride: usize,
    rows: usize,
) -> Result<()> {
    if stride < row_bytes {
        return Err(Error::InvalidStride {
            stride,
            min: row_bytes,
        });
    }
    ensure_len(strided_len(row_bytes, stride, rows)?, buf.len())?;
    for top in 0..rows / 2 {
        let bottom = rows - 1 - top;
        let (head, tail) = buf.split_at_mut(bottom * stride);
        head[top * stride..top * stride + row_bytes].swap_with_slice(&mut tail[..row_bytes]);
    }
    Ok(())
}

/// Copies `rows` rows from `src` into `dst` in reverse vertical order.
///
/// Both buffers use the same `stride`; only the first `row_bytes` of each
/// row are written.
pub fn flip_rows(
    src: &[u8],
    dst: &mut [u8],
    row_bytes: usize,
    stride: usize,
    rows: usize,
) -> Result<()> {
    if stride < row_bytes {
        return Err(Error::InvalidStride {
            stride,
            min: row_bytes,
        });
    }
    let need = strided_len(row_bytes, stride, rows)?;
    ensure_len(need, src.len())?;
    ensure_len(need, dst.len())?;
    for y in 0..rows {
        let s = y * stride;
        let d = (rows - 1 - y) * stride;
        dst[d..d + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
    }
    Ok(())
}

/// Copies `src_rect` of `src` into `dst` with its top-left corner at
/// (`dst_x`, `dst_y`). Both surfaces must share the same pixel format; each
/// honours its own row stride.
pub fn copy_subrect(
    src: &SurfaceRef<'_>,
    src_rect: Rect,
    dst: &mut SurfaceMut<'_>,
    dst_x: u32,
    dst_y: u32,
) -> Result<()> {
    if src.format != dst.format {
        return Err(Error::FormatMismatch {
            src: src.format,
            dst: dst.format,
        });
    }
    if !src_rect.fits_in(src.width, src.height) {
        return Err(Error::RectOutOfBounds);
    }
    let dst_rect = Rect::new(dst_x, dst_y, src_rect.width, src_rect.height);
    if !dst_rect.fits_in(dst.width, dst.height) {
        return Err(Error::RectOutOfBounds);
    }
    let bpp = src.format.block_bytes();
    let span = src_rect.width as usize * bpp;
    for row in 0..src_rect.height {
        let s = (src_rect.y + row) as usize * src.stride + src_rect.x as usize * bpp;
        dst.span_mut(dst_x, dst_y + row, src_rect.width)
            .copy_from_slice(&src.data[s..s + span]);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_sizes() {
        assert_eq!(PixelFormat::Rgba8.surface_size(3, 5).unwrap(), 60);
        assert_eq!(PixelFormat::Rgb8.row_pitch(5).unwrap(), 15);
        assert_eq!(PixelFormat::Rgba32F.surface_size(2, 2).unwrap(), 64);
        assert_eq!(PixelFormat::Rgba16F.surface_size(2, 2).unwrap(), 32);
        // BCn rounds up to whole blocks; 1x1 still needs one block.
        assert_eq!(PixelFormat::Bc1.surface_size(1, 1).unwrap(), 8);
        assert_eq!(PixelFormat::Bc1.surface_size(5, 5).unwrap(), 32);
        assert_eq!(PixelFormat::Bc3.surface_size(8, 4).unwrap(), 32);
        assert_eq!(PixelFormat::Bc2.row_pitch(13).unwrap(), 64);
        assert_eq!(PixelFormat::Bc1.surface_size(0, 4).unwrap(), 0);
        for f in PixelFormat::ALL {
            assert_eq!(f.bytes_per_pixel().is_none(), f.is_compressed());
            assert!(f.channel_count() >= 1);
        }
        assert!(!PixelFormat::Rgb8.has_alpha());
        assert!(PixelFormat::Bc1.has_alpha());
        assert_eq!(
            PixelFormat::Bc1.require_bpp(),
            Err(Error::UnsupportedFormat(PixelFormat::Bc1))
        );
    }

    #[test]
    fn swizzle_in_place_and_roundtrip() {
        let orig: Vec<u8> = (0..64).collect();
        let mut buf = orig.clone();
        bgra_to_rgba_in_place(&mut buf).unwrap();
        assert_eq!(&buf[..8], &[2, 1, 0, 3, 6, 5, 4, 7]);
        rgba_to_bgra_in_place(&mut buf).unwrap();
        assert_eq!(buf, orig);
    }

    #[test]
    fn swizzle_out_of_place_matches_in_place() {
        let src: Vec<u8> = (0..=255u8).cycle().take(4 * 37).collect();
        let out = swizzle_rb_to_vec(&src).unwrap();
        let mut inplace = src.clone();
        swizzle_rb_in_place(&mut inplace).unwrap();
        assert_eq!(out, inplace);
        assert_eq!(swizzle_rb_to_vec(&out).unwrap(), src);
    }

    #[test]
    fn swizzle_rejects_bad_lengths() {
        let mut buf = [0u8; 6];
        assert_eq!(
            swizzle_rb_in_place(&mut buf),
            Err(Error::InvalidLength {
                len: 6,
                multiple_of: 4
            })
        );
        let mut small = [0u8; 4];
        assert_eq!(
            swizzle_rb(&[0; 8], &mut small),
            Err(Error::BufferTooSmall {
                needed: 8,
                actual: 4
            })
        );
    }

    #[test]
    fn swizzle_dirty_rect_with_stride() {
        // 3x3 BGRA surface with 4 bytes of row padding.
        let stride = 16;
        let mut data = vec![0u8; stride * 3];
        for y in 0..3 {
            for x in 0..3 {
                let o = y * stride + x * 4;
                data[o..o + 4].copy_from_slice(&[10, 20, 30, 40]);
            }
            data[y * stride + 12..y * stride + 16].copy_from_slice(&[0xEE; 4]);
        }
        let mut s = SurfaceMut::new(&mut data, 3, 3, stride, PixelFormat::Bgra8).unwrap();
        swizzle_rb_rect_in_place(&mut s, Rect::new(1, 1, 2, 2)).unwrap();
        assert_eq!(s.row_mut(0), &[10, 20, 30, 40].repeat(3)[..]);
        assert_eq!(&s.row_mut(1)[..4], &[10, 20, 30, 40]);
        assert_eq!(&s.row_mut(1)[4..], &[30, 20, 10, 40, 30, 20, 10, 40]);
        assert_eq!(
            swizzle_rb_rect_in_place(&mut s, Rect::new(2, 2, 2, 1)),
            Err(Error::RectOutOfBounds)
        );
        // Padding untouched.
        for y in 0..3 {
            assert_eq!(&data[y * stride + 12..y * stride + 16], &[0xEE; 4]);
        }
        let mut rgb = vec![0u8; 9];
        let mut s = SurfaceMut::tight(&mut rgb, 3, 1, PixelFormat::Rgb8).unwrap();
        assert_eq!(
            swizzle_rb_rect_in_place(&mut s, Rect::new(0, 0, 1, 1)),
            Err(Error::UnsupportedFormat(PixelFormat::Rgb8))
        );
    }

    #[test]
    fn rgb_expansion() {
        let out = rgb8_to_rgba8_vec(&[1, 2, 3, 4, 5, 6], 255).unwrap();
        assert_eq!(out, vec![1, 2, 3, 255, 4, 5, 6, 255]);
        assert!(rgb8_to_rgba8_vec(&[1, 2], 0).is_err());
        let mut dst = [0u8; 4];
        assert_eq!(
            rgb8_to_rgba8(&[0; 6], &mut dst, 0),
            Err(Error::BufferTooSmall {
                needed: 8,
                actual: 4
            })
        );
    }

    #[test]
    fn flip_in_place_even_and_odd() {
        for rows in [0usize, 1, 2, 3, 4, 7] {
            let row_bytes = 3;
            let stride = 5;
            let len = if rows == 0 { 0 } else { stride * rows };
            let orig: Vec<u8> = (0..len as u8).collect();
            let mut buf = orig.clone();
            flip_rows_in_place(&mut buf, row_bytes, stride, rows).unwrap();
            for y in 0..rows {
                let src = (rows - 1 - y) * stride;
                assert_eq!(&buf[y * stride..y * stride + 3], &orig[src..src + 3]);
                // padding preserved
                assert_eq!(
                    &buf[y * stride + 3..y * stride + 5],
                    &orig[y * stride + 3..y * stride + 5]
                );
            }
            flip_rows_in_place(&mut buf, row_bytes, stride, rows).unwrap();
            assert_eq!(buf, orig);
        }
    }

    #[test]
    fn flip_out_of_place_and_errors() {
        let src = [1u8, 1, 2, 2, 3, 3];
        let mut dst = [0u8; 6];
        flip_rows(&src, &mut dst, 2, 2, 3).unwrap();
        assert_eq!(dst, [3, 3, 2, 2, 1, 1]);
        assert_eq!(
            flip_rows(&src, &mut dst, 4, 2, 1),
            Err(Error::InvalidStride { stride: 2, min: 4 })
        );
        let mut short = [0u8; 5];
        assert!(flip_rows_in_place(&mut short, 2, 2, 3).is_err());
        // The last row needs no padding.
        let mut unpadded = [0u8; 7];
        flip_rows_in_place(&mut unpadded, 3, 4, 2).unwrap();
    }

    #[test]
    fn subrect_copy_strided() {
        // Source: 4x3 R8 with stride 6; pixel value = y*10 + x.
        let mut src_data = vec![0xFFu8; 6 * 3];
        for y in 0..3 {
            for x in 0..4 {
                src_data[y * 6 + x] = (y * 10 + x) as u8;
            }
        }
        let src = SurfaceRef::new(&src_data, 4, 3, 6, PixelFormat::R8).unwrap();
        let mut dst_data = vec![0u8; 5 * 4];
        let mut dst = SurfaceMut::new(&mut dst_data, 4, 4, 5, PixelFormat::R8).unwrap();
        copy_subrect(&src, Rect::new(1, 1, 2, 2), &mut dst, 2, 2).unwrap();
        assert_eq!(dst.as_surface_ref().row(2), &[0, 0, 11, 12]);
        assert_eq!(dst.as_surface_ref().row(3), &[0, 0, 21, 22]);
        assert_eq!(dst.as_surface_ref().row(0), &[0, 0, 0, 0]);
        assert_eq!(
            copy_subrect(&src, Rect::new(1, 1, 2, 2), &mut dst, 3, 3),
            Err(Error::RectOutOfBounds)
        );
        assert_eq!(
            copy_subrect(&src, Rect::new(3, 0, 2, 1), &mut dst, 0, 0),
            Err(Error::RectOutOfBounds)
        );
    }

    #[test]
    fn subrect_copy_rgba_and_mismatch() {
        let src_data: Vec<u8> = (0..32).collect(); // 4x2 RGBA8
        let src = SurfaceRef::tight(&src_data, 4, 2, PixelFormat::Rgba8).unwrap();
        let mut dst_data = vec![0u8; 8];
        let mut dst = SurfaceMut::tight(&mut dst_data, 1, 2, PixelFormat::Rgba8).unwrap();
        copy_subrect(&src, Rect::new(2, 0, 1, 2), &mut dst, 0, 0).unwrap();
        assert_eq!(dst_data, [8, 9, 10, 11, 24, 25, 26, 27]);

        let mut bgra = vec![0u8; 8];
        let mut dst = SurfaceMut::tight(&mut bgra, 1, 2, PixelFormat::Bgra8).unwrap();
        assert_eq!(
            copy_subrect(&src, Rect::new(0, 0, 1, 1), &mut dst, 0, 0),
            Err(Error::FormatMismatch {
                src: PixelFormat::Rgba8,
                dst: PixelFormat::Bgra8
            })
        );
    }

    #[test]
    fn surface_validation() {
        let data = [0u8; 10];
        assert_eq!(
            SurfaceRef::new(&data, 4, 1, 3, PixelFormat::Rg8).unwrap_err(),
            Error::InvalidStride { stride: 3, min: 8 }
        );
        assert_eq!(
            SurfaceRef::new(&data, 2, 3, 4, PixelFormat::Rg8).unwrap_err(),
            Error::BufferTooSmall {
                needed: 12,
                actual: 10
            }
        );
        assert_eq!(
            SurfaceRef::tight(&data, 4, 4, PixelFormat::Bc1).unwrap_err(),
            Error::UnsupportedFormat(PixelFormat::Bc1)
        );
        let s = SurfaceRef::new(&data, 0, 0, 0, PixelFormat::R8).unwrap();
        assert_eq!((s.width(), s.height(), s.stride()), (0, 0, 0));
    }

    #[test]
    fn rect_ops() {
        let a = Rect::new(0, 0, 10, 10);
        let b = Rect::new(5, 5, 10, 10);
        assert_eq!(a.intersect(&b), Some(Rect::new(5, 5, 5, 5)));
        assert_eq!(a.intersect(&Rect::new(10, 0, 1, 1)), None);
        assert!(a.fits_in(10, 10));
        assert!(!b.fits_in(10, 10));
        assert!(!Rect::new(u32::MAX, 0, 1, 1).fits_in(u32::MAX, 1));
        assert!(Rect::default().is_empty());
    }
}
