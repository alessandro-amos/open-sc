//! Clean-room DDS (DirectDraw Surface) container parser.
//!
//! Supports the legacy 124-byte header with FourCC `DXT1`..`DXT5`, the D3D9
//! float FourCCs, uncompressed RGB(A)/luminance/alpha pixel formats, and the
//! optional `DX10` extension header for the matching DXGI formats.
//!
//! Surface data layout (what [`DdsHeader::mip_range`] computes):
//!
//! ```text
//! for layer in 0..layers          // array slices; cube faces are layers
//!     for level in 0..mip_count
//!         level data              // volume: all depth slices of the level
//! ```
//!
//! Volume textures have a single layer whose depth halves per level.

use std::fmt;
use std::ops::Range;

use crate::mipmap::next_mip_extent;
use crate::pixel::PixelFormat;

/// `"DDS "` little-endian.
pub const DDS_MAGIC: u32 = 0x2053_4444;
/// Size of the legacy header excluding the magic.
pub const HEADER_SIZE: usize = 124;
/// Size of the `DX10` extension header.
pub const DX10_HEADER_SIZE: usize = 20;

// Header flags (`dwFlags`).
const DDSD_DEPTH: u32 = 0x0080_0000;
// Pixel-format flags.
const DDPF_ALPHAPIXELS: u32 = 0x1;
const DDPF_ALPHA: u32 = 0x2;
const DDPF_FOURCC: u32 = 0x4;
const DDPF_RGB: u32 = 0x40;
const DDPF_LUMINANCE: u32 = 0x2_0000;
// Caps2.
const DDSCAPS2_CUBEMAP: u32 = 0x200;
const DDSCAPS2_CUBEMAP_ALLFACES: u32 = 0xFC00;
const DDSCAPS2_VOLUME: u32 = 0x20_0000;
// DX10 resource dimensions / flags.
const D3D10_RESOURCE_DIMENSION_TEXTURE1D: u32 = 2;
const D3D10_RESOURCE_DIMENSION_TEXTURE2D: u32 = 3;
const D3D10_RESOURCE_DIMENSION_TEXTURE3D: u32 = 4;
const D3D10_MISC_TEXTURECUBE: u32 = 0x4;

/// Builds a little-endian FourCC code.
pub const fn fourcc(code: &[u8; 4]) -> u32 {
    u32::from_le_bytes(*code)
}

/// DDS parsing failures.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DdsError {
    /// The input ends before the header(s) are complete.
    TooShort { needed: usize, actual: usize },
    /// The first four bytes are not `"DDS "`.
    BadMagic(u32),
    /// `dwSize` is not 124.
    BadHeaderSize(u32),
    /// `ddspf.dwSize` is not 32.
    BadPixelFormatSize(u32),
    /// Width, height or depth is zero.
    ZeroDimension,
    /// The legacy pixel format is not supported.
    UnsupportedPixelFormat {
        flags: u32,
        fourcc: u32,
        bit_count: u32,
    },
    /// The DX10 DXGI format is not supported.
    UnsupportedDxgiFormat(u32),
    /// The DX10 resource dimension is invalid or unsupported.
    UnsupportedDimension(u32),
    /// More mip levels than the dimensions allow.
    TooManyMips { count: u32, max: u32 },
    /// A texture is flagged as both a cubemap and a volume, or a cubemap is
    /// not square, or an array size is zero.
    InconsistentFlags,
    /// The file is shorter than its declared surfaces.
    Truncated { needed: usize, actual: usize },
    /// Layer or level index out of range.
    OutOfRange,
    /// Size arithmetic overflowed.
    SizeOverflow,
}

impl fmt::Display for DdsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { needed, actual } => {
                write!(f, "header truncated: need {needed} bytes, got {actual}")
            }
            Self::BadMagic(m) => write!(f, "bad magic {m:#010x}"),
            Self::BadHeaderSize(s) => write!(f, "bad header size {s} (expected 124)"),
            Self::BadPixelFormatSize(s) => write!(f, "bad pixel format size {s} (expected 32)"),
            Self::ZeroDimension => write!(f, "zero width, height or depth"),
            Self::UnsupportedPixelFormat {
                flags,
                fourcc,
                bit_count,
            } => write!(
                f,
                "unsupported pixel format (flags {flags:#x}, fourcc {fourcc:#010x}, {bit_count} bpp)"
            ),
            Self::UnsupportedDxgiFormat(d) => write!(f, "unsupported DXGI format {d}"),
            Self::UnsupportedDimension(d) => write!(f, "unsupported resource dimension {d}"),
            Self::TooManyMips { count, max } => {
                write!(f, "mip count {count} exceeds maximum {max}")
            }
            Self::InconsistentFlags => write!(f, "inconsistent texture type flags"),
            Self::Truncated { needed, actual } => {
                write!(
                    f,
                    "surface data truncated: need {needed} bytes, got {actual}"
                )
            }
            Self::OutOfRange => write!(f, "layer or mip level out of range"),
            Self::SizeOverflow => write!(f, "size computation overflowed"),
        }
    }
}

impl std::error::Error for DdsError {}

pub type DdsResult<T> = std::result::Result<T, DdsError>;

/// Texture shape described by a DDS header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextureKind {
    /// Plain 2D texture (or 1D / 2D array via DX10).
    Texture2D,
    /// Cube map; `faces` is the bitmask of present faces
    /// (+X, -X, +Y, -Y, +Z, -Z in bits 0..6).
    Cubemap { faces: u8 },
    /// 3D volume texture.
    Volume,
}

/// Location and size of one mip level inside the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MipInfo {
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Absolute byte range in the file.
    pub range: Range<usize>,
}

/// Parsed DDS header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DdsHeader {
    pub width: u32,
    pub height: u32,
    /// Depth for volume textures; 1 otherwise.
    pub depth: u32,
    /// Number of mip levels (at least 1).
    pub mip_count: u32,
    pub format: PixelFormat,
    pub kind: TextureKind,
    /// DX10 array size (1 for legacy files). Cubemaps have
    /// `array_size * face_count` layers.
    pub array_size: u32,
    /// `true` if the format carries meaningful alpha.
    pub has_alpha: bool,
    /// `true` for `_SRGB` DXGI formats.
    pub srgb: bool,
    /// `true` for premultiplied-alpha FourCCs (`DXT2`, `DXT4`).
    pub premultiplied: bool,
    /// Byte offset of the first surface (128 or 148).
    pub data_offset: usize,
}

fn rd(b: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

struct LegacyFormat {
    format: PixelFormat,
    has_alpha: bool,
    premultiplied: bool,
}

fn legacy_format(pf: &[u8]) -> DdsResult<Option<LegacyFormat>> {
    let flags = rd(pf, 4);
    let four = rd(pf, 8);
    let bits = rd(pf, 12);
    let (r, g, b, a) = (rd(pf, 16), rd(pf, 20), rd(pf, 24), rd(pf, 28));
    let unsupported = DdsError::UnsupportedPixelFormat {
        flags,
        fourcc: four,
        bit_count: bits,
    };
    let make = |format, has_alpha| {
        Ok(Some(LegacyFormat {
            format,
            has_alpha,
            premultiplied: false,
        }))
    };

    if flags & DDPF_FOURCC != 0 {
        if four == fourcc(b"DX10") {
            return Ok(None);
        }
        let (format, premultiplied) = match four {
            x if x == fourcc(b"DXT1") => (PixelFormat::Bc1, false),
            x if x == fourcc(b"DXT2") => (PixelFormat::Bc2, true),
            x if x == fourcc(b"DXT3") => (PixelFormat::Bc2, false),
            x if x == fourcc(b"DXT4") => (PixelFormat::Bc3, true),
            x if x == fourcc(b"DXT5") => (PixelFormat::Bc3, false),
            // D3DFMT_A16B16G16R16F / D3DFMT_A32B32G32R32F
            113 => (PixelFormat::Rgba16F, false),
            116 => (PixelFormat::Rgba32F, false),
            _ => return Err(unsupported),
        };
        return Ok(Some(LegacyFormat {
            format,
            has_alpha: true,
            premultiplied,
        }));
    }
    let alpha = flags & DDPF_ALPHAPIXELS != 0 && a != 0;
    if flags & DDPF_RGB != 0 {
        return match (bits, r, g, b) {
            (32, 0x00FF_0000, 0x0000_FF00, 0x0000_00FF) => make(PixelFormat::Bgra8, alpha),
            (32, 0x0000_00FF, 0x0000_FF00, 0x00FF_0000) => make(PixelFormat::Rgba8, alpha),
            (24, 0x0000_00FF, 0x0000_FF00, 0x00FF_0000) => make(PixelFormat::Rgb8, false),
            _ => Err(unsupported),
        };
    }
    if flags & DDPF_LUMINANCE != 0 {
        return match (bits, r, alpha) {
            (8, 0xFF, false) => make(PixelFormat::R8, false),
            (16, 0xFF, true) if a == 0xFF00 => make(PixelFormat::Rg8, true),
            _ => Err(unsupported),
        };
    }
    if flags & DDPF_ALPHA != 0 && bits == 8 && a == 0xFF {
        return make(PixelFormat::R8, true);
    }
    Err(unsupported)
}

/// Maps a DXGI format to `(format, srgb, has_alpha)`.
fn dxgi_format(code: u32) -> DdsResult<(PixelFormat, bool, bool)> {
    Ok(match code {
        2 => (PixelFormat::Rgba32F, false, true),
        10 => (PixelFormat::Rgba16F, false, true),
        28 => (PixelFormat::Rgba8, false, true),
        29 => (PixelFormat::Rgba8, true, true),
        49 => (PixelFormat::Rg8, false, false),
        61 => (PixelFormat::R8, false, false),
        65 => (PixelFormat::R8, false, true), // A8_UNORM
        71 => (PixelFormat::Bc1, false, true),
        72 => (PixelFormat::Bc1, true, true),
        74 => (PixelFormat::Bc2, false, true),
        75 => (PixelFormat::Bc2, true, true),
        77 => (PixelFormat::Bc3, false, true),
        78 => (PixelFormat::Bc3, true, true),
        87 => (PixelFormat::Bgra8, false, true),
        88 => (PixelFormat::Bgra8, false, false), // B8G8R8X8
        91 => (PixelFormat::Bgra8, true, true),
        93 => (PixelFormat::Bgra8, true, false),
        other => return Err(DdsError::UnsupportedDxgiFormat(other)),
    })
}

impl DdsHeader {
    /// Parses the header(s) at the start of `file` and verifies that the file
    /// is long enough to hold every declared surface.
    pub fn parse(file: &[u8]) -> DdsResult<Self> {
        let need = 4 + HEADER_SIZE;
        if file.len() < need {
            return Err(DdsError::TooShort {
                needed: need,
                actual: file.len(),
            });
        }
        let magic = rd(file, 0);
        if magic != DDS_MAGIC {
            return Err(DdsError::BadMagic(magic));
        }
        let h = &file[4..4 + HEADER_SIZE];
        let size = rd(h, 0);
        if size as usize != HEADER_SIZE {
            return Err(DdsError::BadHeaderSize(size));
        }
        let flags = rd(h, 4);
        let height = rd(h, 8);
        let width = rd(h, 12);
        let raw_depth = rd(h, 20);
        let raw_mips = rd(h, 24);
        let pf = &h[72..104];
        let pf_size = rd(pf, 0);
        if pf_size != 32 {
            return Err(DdsError::BadPixelFormatSize(pf_size));
        }
        let caps2 = rd(h, 108);

        let is_cube = caps2 & DDSCAPS2_CUBEMAP != 0;
        let is_volume = caps2 & DDSCAPS2_VOLUME != 0 || (flags & DDSD_DEPTH != 0 && raw_depth > 1);

        let mut header = match legacy_format(pf)? {
            Some(lf) => {
                if is_cube && is_volume {
                    return Err(DdsError::InconsistentFlags);
                }
                let kind = if is_cube {
                    let mut faces = ((caps2 & DDSCAPS2_CUBEMAP_ALLFACES) >> 10) as u8;
                    if faces == 0 {
                        faces = 0x3F; // writers that omit face bits mean "all"
                    }
                    TextureKind::Cubemap { faces }
                } else if is_volume {
                    TextureKind::Volume
                } else {
                    TextureKind::Texture2D
                };
                DdsHeader {
                    width,
                    height,
                    depth: 1,
                    mip_count: raw_mips.max(1),
                    format: lf.format,
                    kind,
                    array_size: 1,
                    has_alpha: lf.has_alpha,
                    srgb: false,
                    premultiplied: lf.premultiplied,
                    data_offset: 4 + HEADER_SIZE,
                }
            }
            None => {
                let need = 4 + HEADER_SIZE + DX10_HEADER_SIZE;
                if file.len() < need {
                    return Err(DdsError::TooShort {
                        needed: need,
                        actual: file.len(),
                    });
                }
                let x = &file[4 + HEADER_SIZE..need];
                let (format, srgb, has_alpha) = dxgi_format(rd(x, 0))?;
                let dim = rd(x, 4);
                let misc = rd(x, 8);
                let array_size = rd(x, 12);
                if array_size == 0 {
                    return Err(DdsError::InconsistentFlags);
                }
                let cube = misc & D3D10_MISC_TEXTURECUBE != 0;
                let kind = match dim {
                    D3D10_RESOURCE_DIMENSION_TEXTURE1D | D3D10_RESOURCE_DIMENSION_TEXTURE2D => {
                        if cube {
                            TextureKind::Cubemap { faces: 0x3F }
                        } else {
                            TextureKind::Texture2D
                        }
                    }
                    D3D10_RESOURCE_DIMENSION_TEXTURE3D if !cube && array_size == 1 => {
                        TextureKind::Volume
                    }
                    D3D10_RESOURCE_DIMENSION_TEXTURE3D => {
                        return Err(DdsError::InconsistentFlags);
                    }
                    other => return Err(DdsError::UnsupportedDimension(other)),
                };
                // 1D textures may legitimately store height 0.
                let height = if dim == D3D10_RESOURCE_DIMENSION_TEXTURE1D {
                    height.max(1)
                } else {
                    height
                };
                DdsHeader {
                    width,
                    height,
                    depth: 1,
                    mip_count: raw_mips.max(1),
                    format,
                    kind,
                    array_size,
                    has_alpha,
                    srgb,
                    premultiplied: false,
                    data_offset: need,
                }
            }
        };

        if header.kind == TextureKind::Volume {
            header.depth = raw_depth;
        }
        if header.width == 0 || header.height == 0 || header.depth == 0 {
            return Err(DdsError::ZeroDimension);
        }
        if let TextureKind::Cubemap { .. } = header.kind
            && header.width != header.height
        {
            return Err(DdsError::InconsistentFlags);
        }
        let max = full_mip_count_3d(header.width, header.height, header.depth);
        if header.mip_count > max {
            return Err(DdsError::TooManyMips {
                count: header.mip_count,
                max,
            });
        }
        let needed = header.total_size()?;
        if file.len() < needed {
            return Err(DdsError::Truncated {
                needed,
                actual: file.len(),
            });
        }
        Ok(header)
    }

    /// Number of cube faces present (6 for complete cubemaps, 1 otherwise).
    pub fn face_count(&self) -> u32 {
        match self.kind {
            TextureKind::Cubemap { faces } => faces.count_ones(),
            _ => 1,
        }
    }

    /// Number of independently mipmapped surfaces (array slices × faces).
    pub fn layer_count(&self) -> u32 {
        self.array_size.saturating_mul(self.face_count())
    }

    /// Width, height and depth of `level`.
    pub fn level_extent(&self, level: u32) -> (u32, u32, u32) {
        let (mut w, mut h, mut d) = (self.width, self.height, self.depth);
        for _ in 0..level {
            (w, h, d) = (next_mip_extent(w), next_mip_extent(h), next_mip_extent(d));
        }
        (w, h, d)
    }

    /// Byte size of mip `level` of one layer (all depth slices for volumes).
    pub fn level_size(&self, level: u32) -> DdsResult<usize> {
        let (w, h, d) = self.level_extent(level);
        self.format
            .surface_size(w, h)
            .ok()
            .and_then(|s| s.checked_mul(d as usize))
            .ok_or(DdsError::SizeOverflow)
    }

    /// Byte size of one layer's full mip chain.
    pub fn layer_size(&self) -> DdsResult<usize> {
        (0..self.mip_count).try_fold(0usize, |acc, l| {
            acc.checked_add(self.level_size(l)?)
                .ok_or(DdsError::SizeOverflow)
        })
    }

    /// Total file size implied by the header (headers + all surfaces).
    pub fn total_size(&self) -> DdsResult<usize> {
        self.layer_size()?
            .checked_mul(self.layer_count() as usize)
            .and_then(|s| s.checked_add(self.data_offset))
            .ok_or(DdsError::SizeOverflow)
    }

    /// Exact location of mip `level` of `layer` (absolute file offsets).
    pub fn mip_range(&self, layer: u32, level: u32) -> DdsResult<MipInfo> {
        if layer >= self.layer_count() || level >= self.mip_count {
            return Err(DdsError::OutOfRange);
        }
        let mut offset = self
            .layer_size()?
            .checked_mul(layer as usize)
            .and_then(|v| v.checked_add(self.data_offset))
            .ok_or(DdsError::SizeOverflow)?;
        for l in 0..level {
            offset = offset
                .checked_add(self.level_size(l)?)
                .ok_or(DdsError::SizeOverflow)?;
        }
        let size = self.level_size(level)?;
        let (width, height, depth) = self.level_extent(level);
        Ok(MipInfo {
            width,
            height,
            depth,
            range: offset..offset + size,
        })
    }
}

fn full_mip_count_3d(w: u32, h: u32, d: u32) -> u32 {
    let m = w.max(h).max(d);
    32 - m.leading_zeros()
}

/// A parsed DDS file borrowing its bytes.
#[derive(Debug, Clone)]
pub struct DdsFile<'a> {
    pub header: DdsHeader,
    data: &'a [u8],
}

impl<'a> DdsFile<'a> {
    /// Parses `data` (see [`DdsHeader::parse`]).
    pub fn parse(data: &'a [u8]) -> DdsResult<Self> {
        Ok(Self {
            header: DdsHeader::parse(data)?,
            data,
        })
    }

    /// Raw bytes of mip `level` of `layer`.
    pub fn mip_data(&self, layer: u32, level: u32) -> DdsResult<&'a [u8]> {
        let info = self.header.mip_range(layer, level)?;
        // `parse` validated the total size, so the range is in bounds.
        Ok(&self.data[info.range])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builder for synthetic DDS files.
    struct Builder {
        flags: u32,
        width: u32,
        height: u32,
        depth: u32,
        mips: u32,
        pf_flags: u32,
        fourcc: u32,
        bits: u32,
        masks: [u32; 4],
        caps2: u32,
        dx10: Option<[u32; 5]>,
    }

    impl Builder {
        fn fourcc(code: &[u8; 4], w: u32, h: u32) -> Self {
            Self {
                flags: 0x1 | 0x2 | 0x4 | 0x1000,
                width: w,
                height: h,
                depth: 0,
                mips: 0,
                pf_flags: DDPF_FOURCC,
                fourcc: fourcc(code),
                bits: 0,
                masks: [0; 4],
                caps2: 0,
                dx10: None,
            }
        }

        fn rgb(bits: u32, masks: [u32; 4], w: u32, h: u32) -> Self {
            let alpha = if masks[3] != 0 { DDPF_ALPHAPIXELS } else { 0 };
            Self {
                pf_flags: DDPF_RGB | alpha,
                fourcc: 0,
                bits,
                masks,
                ..Self::fourcc(b"DXT1", w, h)
            }
        }

        fn header(&self) -> Vec<u8> {
            let mut v = Vec::new();
            let mut p = |x: u32| v.extend_from_slice(&x.to_le_bytes());
            p(DDS_MAGIC);
            p(124);
            p(self.flags);
            p(self.height);
            p(self.width);
            p(0); // pitch
            p(self.depth);
            p(self.mips);
            for _ in 0..11 {
                p(0);
            }
            p(32);
            p(self.pf_flags);
            p(self.fourcc);
            p(self.bits);
            for m in self.masks {
                p(m);
            }
            p(0x1000); // caps
            p(self.caps2);
            p(0);
            p(0);
            p(0);
            if let Some(x) = self.dx10 {
                for f in x {
                    p(f);
                }
            }
            v
        }

        /// Header followed by `payload` bytes of pattern data.
        fn build(&self, payload: usize) -> Vec<u8> {
            let mut v = self.header();
            v.extend((0..payload).map(|i| (i % 251) as u8));
            v
        }
    }

    #[test]
    fn parses_dxt1_with_mips() {
        let mut b = Builder::fourcc(b"DXT1", 16, 8);
        b.mips = 5;
        // 16x8: 4x2 blocks=64, 8x4: 2x1=16, 4x2: 8, 2x1: 8, 1x1: 8 -> 104
        let file = b.build(104);
        let h = DdsHeader::parse(&file).unwrap();
        assert_eq!((h.width, h.height, h.depth, h.mip_count), (16, 8, 1, 5));
        assert_eq!(h.format, PixelFormat::Bc1);
        assert_eq!(h.kind, TextureKind::Texture2D);
        assert_eq!(h.data_offset, 128);
        assert_eq!(h.total_size().unwrap(), 128 + 104);
        let sizes: Vec<_> = (0..5).map(|l| h.level_size(l).unwrap()).collect();
        assert_eq!(sizes, vec![64, 16, 8, 8, 8]);
        let m = h.mip_range(0, 2).unwrap();
        assert_eq!((m.width, m.height, m.depth), (4, 2, 1));
        assert_eq!(m.range, 208..216);
        assert_eq!(h.mip_range(0, 4).unwrap().range, 224..232);
        assert_eq!(h.mip_range(0, 5), Err(DdsError::OutOfRange));
        assert_eq!(h.mip_range(1, 0), Err(DdsError::OutOfRange));

        let f = DdsFile::parse(&file).unwrap();
        assert_eq!(f.mip_data(0, 0).unwrap(), &file[128..192]);
    }

    #[test]
    fn parses_dxt3_dxt5_and_premultiplied() {
        for (code, fmt, pm) in [
            (b"DXT3", PixelFormat::Bc2, false),
            (b"DXT5", PixelFormat::Bc3, false),
            (b"DXT2", PixelFormat::Bc2, true),
            (b"DXT4", PixelFormat::Bc3, true),
        ] {
            let file = Builder::fourcc(code, 5, 3).build(32);
            let h = DdsHeader::parse(&file).unwrap();
            assert_eq!((h.format, h.premultiplied, h.mip_count), (fmt, pm, 1));
            assert_eq!(h.level_size(0).unwrap(), 32);
        }
    }

    #[test]
    fn parses_uncompressed() {
        let bgra = Builder::rgb(32, [0xFF_0000, 0xFF00, 0xFF, 0xFF00_0000], 3, 2).build(24);
        let h = DdsHeader::parse(&bgra).unwrap();
        assert_eq!((h.format, h.has_alpha), (PixelFormat::Bgra8, true));

        let xrgb = Builder::rgb(32, [0xFF_0000, 0xFF00, 0xFF, 0], 3, 2).build(24);
        let h = DdsHeader::parse(&xrgb).unwrap();
        assert_eq!((h.format, h.has_alpha), (PixelFormat::Bgra8, false));

        let rgba = Builder::rgb(32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000], 1, 1).build(4);
        assert_eq!(DdsHeader::parse(&rgba).unwrap().format, PixelFormat::Rgba8);

        let rgb = Builder::rgb(24, [0xFF, 0xFF00, 0xFF_0000, 0], 2, 2).build(12);
        assert_eq!(DdsHeader::parse(&rgb).unwrap().format, PixelFormat::Rgb8);

        let mut lum = Builder::rgb(8, [0xFF, 0, 0, 0], 4, 4);
        lum.pf_flags = DDPF_LUMINANCE;
        assert_eq!(
            DdsHeader::parse(&lum.build(16)).unwrap().format,
            PixelFormat::R8
        );

        let mut la = Builder::rgb(16, [0xFF, 0, 0, 0xFF00], 2, 2);
        la.pf_flags = DDPF_LUMINANCE | DDPF_ALPHAPIXELS;
        assert_eq!(
            DdsHeader::parse(&la.build(8)).unwrap().format,
            PixelFormat::Rg8
        );

        let mut a8 = Builder::rgb(8, [0, 0, 0, 0xFF], 2, 2);
        a8.pf_flags = DDPF_ALPHA;
        let h = DdsHeader::parse(&a8.build(4)).unwrap();
        assert_eq!((h.format, h.has_alpha), (PixelFormat::R8, true));

        let mut f32 = Builder::fourcc(b"DXT1", 2, 2);
        f32.fourcc = 116;
        assert_eq!(
            DdsHeader::parse(&f32.build(64)).unwrap().format,
            PixelFormat::Rgba32F
        );
        let mut f16 = Builder::fourcc(b"DXT1", 2, 2);
        f16.fourcc = 113;
        assert_eq!(
            DdsHeader::parse(&f16.build(32)).unwrap().format,
            PixelFormat::Rgba16F
        );
    }

    #[test]
    fn cubemap_layout() {
        let mut b = Builder::fourcc(b"DXT5", 8, 8);
        b.mips = 4;
        b.caps2 = DDSCAPS2_CUBEMAP | DDSCAPS2_CUBEMAP_ALLFACES;
        // per face: 8x8=64, 4x4=16, 2x2=16, 1x1=16 -> 112; 6 faces = 672
        let file = b.build(672);
        let h = DdsHeader::parse(&file).unwrap();
        assert_eq!(h.kind, TextureKind::Cubemap { faces: 0x3F });
        assert_eq!((h.face_count(), h.layer_count()), (6, 6));
        assert_eq!(h.layer_size().unwrap(), 112);
        assert_eq!(h.mip_range(1, 0).unwrap().range, 240..304);
        assert_eq!(
            h.mip_range(5, 3).unwrap().range,
            128 + 5 * 112 + 96..128 + 6 * 112
        );
        assert!(DdsHeader::parse(&b.build(671)).is_err());

        // Partial cube: only +X and -Z.
        b.caps2 = DDSCAPS2_CUBEMAP | 0x400 | 0x8000;
        let h = DdsHeader::parse(&b.build(224)).unwrap();
        assert_eq!(h.kind, TextureKind::Cubemap { faces: 0b10_0001 });
        assert_eq!(h.layer_count(), 2);

        // Non-square cube is rejected.
        let mut ns = Builder::fourcc(b"DXT1", 8, 4);
        ns.caps2 = DDSCAPS2_CUBEMAP;
        assert_eq!(
            DdsHeader::parse(&ns.build(1000)),
            Err(DdsError::InconsistentFlags)
        );
    }

    #[test]
    fn volume_layout() {
        let mut b = Builder::rgb(32, [0xFF, 0xFF00, 0xFF_0000, 0xFF00_0000], 4, 4);
        b.flags |= DDSD_DEPTH;
        b.depth = 3;
        b.mips = 3;
        b.caps2 = DDSCAPS2_VOLUME;
        // 4x4x3*4=192, 2x2x1*4=16, 1x1x1*4=4 -> 212
        let file = b.build(212);
        let h = DdsHeader::parse(&file).unwrap();
        assert_eq!(
            (h.kind, h.depth, h.layer_count()),
            (TextureKind::Volume, 3, 1)
        );
        let m = h.mip_range(0, 1).unwrap();
        assert_eq!((m.width, m.height, m.depth, m.range), (2, 2, 1, 320..336));
        assert_eq!(h.mip_range(0, 2).unwrap().range, 336..340);

        b.caps2 |= DDSCAPS2_CUBEMAP;
        assert_eq!(
            DdsHeader::parse(&b.build(212)),
            Err(DdsError::InconsistentFlags)
        );
    }

    #[test]
    fn dx10_header() {
        let mut b = Builder::fourcc(b"DX10", 4, 4);
        b.mips = 3;
        b.dx10 = Some([78, D3D10_RESOURCE_DIMENSION_TEXTURE2D, 0, 2, 0]);
        // per layer: 16 + 16 + 16 = 48; 2 layers = 96
        let file = b.build(96);
        let h = DdsHeader::parse(&file).unwrap();
        assert_eq!(
            (h.format, h.srgb, h.array_size),
            (PixelFormat::Bc3, true, 2)
        );
        assert_eq!(h.data_offset, 148);
        assert_eq!(h.mip_range(1, 0).unwrap().range, 196..212);

        b.dx10 = Some([
            71,
            D3D10_RESOURCE_DIMENSION_TEXTURE2D,
            D3D10_MISC_TEXTURECUBE,
            1,
            0,
        ]);
        let h = DdsHeader::parse(&b.build(6 * 24)).unwrap();
        assert_eq!((h.layer_count(), h.format), (6, PixelFormat::Bc1));

        b.dx10 = Some([999, D3D10_RESOURCE_DIMENSION_TEXTURE2D, 0, 1, 0]);
        assert_eq!(
            DdsHeader::parse(&b.build(96)),
            Err(DdsError::UnsupportedDxgiFormat(999))
        );
        b.dx10 = Some([71, 7, 0, 1, 0]);
        assert_eq!(
            DdsHeader::parse(&b.build(96)),
            Err(DdsError::UnsupportedDimension(7))
        );
        b.dx10 = Some([71, D3D10_RESOURCE_DIMENSION_TEXTURE2D, 0, 0, 0]);
        assert_eq!(
            DdsHeader::parse(&b.build(96)),
            Err(DdsError::InconsistentFlags)
        );
        b.dx10 = None;
        let short = b.build(0);
        assert!(matches!(
            DdsHeader::parse(&short),
            Err(DdsError::TooShort { needed: 148, .. })
        ));
    }

    #[test]
    fn invalid_headers() {
        assert_eq!(
            DdsHeader::parse(&[0; 10]),
            Err(DdsError::TooShort {
                needed: 128,
                actual: 10
            })
        );
        let good = Builder::fourcc(b"DXT1", 4, 4).build(8);
        assert!(DdsHeader::parse(&good).is_ok());

        let mut bad = good.clone();
        bad[0] = b'X';
        assert!(matches!(DdsHeader::parse(&bad), Err(DdsError::BadMagic(_))));

        let mut bad = good.clone();
        bad[4] = 24;
        assert_eq!(DdsHeader::parse(&bad), Err(DdsError::BadHeaderSize(24)));

        let mut bad = good.clone();
        bad[76] = 0;
        assert_eq!(DdsHeader::parse(&bad), Err(DdsError::BadPixelFormatSize(0)));

        assert_eq!(
            DdsHeader::parse(&Builder::fourcc(b"DXT1", 0, 4).build(8)),
            Err(DdsError::ZeroDimension)
        );
        assert!(matches!(
            DdsHeader::parse(&Builder::fourcc(b"ATI2", 4, 4).build(16)),
            Err(DdsError::UnsupportedPixelFormat { .. })
        ));
        assert!(matches!(
            DdsHeader::parse(&Builder::rgb(16, [0xF800, 0x7E0, 0x1F, 0], 4, 4).build(32)),
            Err(DdsError::UnsupportedPixelFormat { bit_count: 16, .. })
        ));

        let mut many = Builder::fourcc(b"DXT1", 4, 4);
        many.mips = 4;
        assert_eq!(
            DdsHeader::parse(&many.build(100)),
            Err(DdsError::TooManyMips { count: 4, max: 3 })
        );

        assert_eq!(
            DdsHeader::parse(&Builder::fourcc(b"DXT5", 8, 8).build(63)),
            Err(DdsError::Truncated {
                needed: 192,
                actual: 191
            })
        );
        assert!(
            DdsError::Truncated {
                needed: 1,
                actual: 0
            }
            .to_string()
            .contains("truncated")
        );
    }
}
