//! 2D box-filter mipmap chain generation.
//!
//! Each level halves both extents with `floor(d / 2).max(1)`, so arbitrary
//! non-power-of-two sizes are supported. For odd extents the filter is an
//! exact area-weighted box: every destination texel averages the source area
//! it covers, with fractional weights at its edges (e.g. 5 → 2 uses weights
//! `0.4, 0.4, 0.2 | 0.2, 0.4, 0.4`). No source texel is dropped.
//!
//! Levels are filtered from the previous level's full-precision `f32` data,
//! not from the quantized 8-bit output, so error does not accumulate.
//!
//! In [`ColorSpace::Srgb`] mode colour channels are decoded to linear light
//! before averaging and re-encoded afterwards; alpha is always linear
//! (straight, not premultiplied).

use std::sync::OnceLock;

use crate::pixel::PixelFormat;
use crate::{Error, Result, ensure_len};

/// Transfer function of 8-bit colour channels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ColorSpace {
    /// Average stored values directly.
    #[default]
    Linear,
    /// Values are sRGB-encoded; average in linear light.
    Srgb,
}

/// One mip level, tightly packed in the chain's pixel format.
#[derive(Debug, Clone, PartialEq)]
pub struct MipLevel {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// A full or partial mip chain; level 0 is a copy of the base image.
#[derive(Debug, Clone, PartialEq)]
pub struct MipChain {
    format: PixelFormat,
    levels: Vec<MipLevel>,
}

impl MipChain {
    pub fn format(&self) -> PixelFormat {
        self.format
    }
    /// Number of levels (always at least 1).
    pub fn len(&self) -> usize {
        self.levels.len()
    }
    /// Always `false`: a chain contains at least its base level.
    pub fn is_empty(&self) -> bool {
        self.levels.is_empty()
    }
    pub fn level(&self, index: usize) -> Option<&MipLevel> {
        self.levels.get(index)
    }
    pub fn levels(&self) -> &[MipLevel] {
        &self.levels
    }
    pub fn into_levels(self) -> Vec<MipLevel> {
        self.levels
    }
    /// Total bytes across all levels.
    pub fn total_bytes(&self) -> usize {
        self.levels.iter().map(|l| l.data.len()).sum()
    }
}

/// Extent of the next mip level: `floor(d / 2).max(1)`.
pub const fn next_mip_extent(d: u32) -> u32 {
    let h = d / 2;
    if h == 0 { 1 } else { h }
}

/// Number of levels in a full chain down to 1x1 (`0` if any extent is 0).
pub const fn full_mip_count(width: u32, height: u32) -> u32 {
    if width == 0 || height == 0 {
        return 0;
    }
    let m = if width > height { width } else { height };
    32 - m.leading_zeros()
}

/// Decodes an 8-bit sRGB value to linear light in `[0, 1]`.
pub fn srgb_to_linear(v: u8) -> f32 {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0f32; 256];
        for (i, e) in t.iter_mut().enumerate() {
            let s = i as f64 / 255.0;
            let l = if s <= 0.04045 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            };
            *e = l as f32;
        }
        t
    })[usize::from(v)]
}

/// Encodes linear light (clamped to `[0, 1]`) to an 8-bit sRGB value.
pub fn linear_to_srgb(l: f32) -> u8 {
    let l = f64::from(l).clamp(0.0, 1.0);
    let s = if l <= 0.003_130_8 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    quantize(s as f32)
}

fn quantize(unit: f32) -> u8 {
    (unit * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}

/// Per-format decode/encode description.
#[derive(Debug, Clone, Copy)]
struct Layout {
    channels: usize,
    float: bool,
    /// Index of the alpha channel (never sRGB-converted), if any.
    alpha: Option<usize>,
}

fn layout(format: PixelFormat, space: ColorSpace) -> Result<Layout> {
    let l = match format {
        PixelFormat::Rgba8 | PixelFormat::Bgra8 => Layout {
            channels: 4,
            float: false,
            alpha: Some(3),
        },
        PixelFormat::Rgb8 => Layout {
            channels: 3,
            float: false,
            alpha: None,
        },
        PixelFormat::Rg8 => Layout {
            channels: 2,
            float: false,
            alpha: None,
        },
        PixelFormat::R8 => Layout {
            channels: 1,
            float: false,
            alpha: None,
        },
        PixelFormat::Rgba32F if space == ColorSpace::Linear => Layout {
            channels: 4,
            float: true,
            alpha: Some(3),
        },
        other => return Err(Error::UnsupportedFormat(other)),
    };
    Ok(l)
}

fn decode_level(data: &[u8], lay: Layout, space: ColorSpace) -> Vec<f32> {
    if lay.float {
        return data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| f32::from_le_bytes(*b))
            .collect();
    }
    data.iter()
        .enumerate()
        .map(|(i, &v)| {
            let is_alpha = lay.alpha == Some(i % lay.channels);
            if space == ColorSpace::Srgb && !is_alpha {
                srgb_to_linear(v)
            } else {
                f32::from(v) / 255.0
            }
        })
        .collect()
}

fn encode_level(values: &[f32], lay: Layout, space: ColorSpace) -> Vec<u8> {
    if lay.float {
        return values.iter().flat_map(|v| v.to_le_bytes()).collect();
    }
    values
        .iter()
        .enumerate()
        .map(|(i, &v)| {
            let is_alpha = lay.alpha == Some(i % lay.channels);
            if space == ColorSpace::Srgb && !is_alpha {
                linear_to_srgb(v)
            } else {
                quantize(v)
            }
        })
        .collect()
}

/// Area weights `(source index, weight)` for each destination index when
/// box-resampling `src` texels down to `dst` texels. Weights sum to 1.
fn box_weights(src: u32, dst: u32) -> Vec<Vec<(usize, f32)>> {
    let scale = f64::from(src) / f64::from(dst);
    (0..dst)
        .map(|i| {
            let start = f64::from(i) * scale;
            let end = f64::from(i + 1) * scale;
            let first = start.floor() as usize;
            let last = (end.ceil() as usize).min(src as usize);
            (first..last)
                .filter_map(|j| {
                    let overlap = end.min(j as f64 + 1.0) - start.max(j as f64);
                    (overlap > 1e-9).then_some((j, (overlap / scale) as f32))
                })
                .collect()
        })
        .collect()
}

/// Box-filters `src` (`w` x `h`, `ch` interleaved channels) to `dw` x `dh`.
fn resample(src: &[f32], w: u32, h: u32, ch: usize, dw: u32, dh: u32) -> Vec<f32> {
    let wx = box_weights(w, dw);
    let wy = box_weights(h, dh);
    let (w, dw) = (w as usize, dw as usize);

    // Horizontal pass: w x h -> dw x h.
    let mut tmp = vec![0f32; dw * h as usize * ch];
    for y in 0..h as usize {
        let src_row = &src[y * w * ch..(y + 1) * w * ch];
        let dst_row = &mut tmp[y * dw * ch..(y + 1) * dw * ch];
        for (x, weights) in wx.iter().enumerate() {
            let out = &mut dst_row[x * ch..(x + 1) * ch];
            for &(sx, wt) in weights {
                for (o, s) in out.iter_mut().zip(&src_row[sx * ch..(sx + 1) * ch]) {
                    *o += s * wt;
                }
            }
        }
    }

    // Vertical pass: dw x h -> dw x dh.
    let row_len = dw * ch;
    let mut out = vec![0f32; row_len * dh as usize];
    for (y, weights) in wy.iter().enumerate() {
        let dst_row = &mut out[y * row_len..(y + 1) * row_len];
        for &(sy, wt) in weights {
            for (o, s) in dst_row
                .iter_mut()
                .zip(&tmp[sy * row_len..(sy + 1) * row_len])
            {
                *o += s * wt;
            }
        }
    }
    out
}

/// Produces the next mip level of a tightly packed `width` x `height` image.
pub fn downsample(
    data: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
    space: ColorSpace,
) -> Result<MipLevel> {
    let chain = generate_mip_chain(data, width, height, format, space, Some(2))?;
    let mut levels = chain.into_levels();
    // A 1x1 base has no smaller level; return it unchanged.
    Ok(levels.pop().expect("chain has at least one level"))
}

/// Generates a mip chain from a tightly packed base image.
///
/// `max_levels` caps the number of levels (including the base); `None`
/// produces the full chain down to 1x1. Supported formats: `Rgba8`, `Bgra8`,
/// `Rgb8`, `Rg8`, `R8`, and `Rgba32F` (linear only).
pub fn generate_mip_chain(
    base: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
    space: ColorSpace,
    max_levels: Option<u32>,
) -> Result<MipChain> {
    let lay = layout(format, space)?;
    if width == 0 || height == 0 {
        return Err(Error::InvalidDimensions { width, height });
    }
    let base_len = format.surface_size(width, height)?;
    ensure_len(base_len, base.len())?;
    let base = &base[..base_len];

    let count = full_mip_count(width, height).min(max_levels.unwrap_or(u32::MAX).max(1));
    let mut levels = Vec::with_capacity(count as usize);
    levels.push(MipLevel {
        width,
        height,
        data: base.to_vec(),
    });

    let mut cur = decode_level(base, lay, space);
    let (mut w, mut h) = (width, height);
    for _ in 1..count {
        let (nw, nh) = (next_mip_extent(w), next_mip_extent(h));
        cur = resample(&cur, w, h, lay.channels, nw, nh);
        levels.push(MipLevel {
            width: nw,
            height: nh,
            data: encode_level(&cur, lay, space),
        });
        (w, h) = (nw, nh);
    }
    Ok(MipChain { format, levels })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, px: [u8; 4]) -> Vec<u8> {
        px.repeat((w * h) as usize)
    }

    #[test]
    fn extents_and_counts() {
        assert_eq!(next_mip_extent(1), 1);
        assert_eq!(next_mip_extent(7), 3);
        assert_eq!(next_mip_extent(256), 128);
        assert_eq!(full_mip_count(1, 1), 1);
        assert_eq!(full_mip_count(256, 256), 9);
        assert_eq!(full_mip_count(5, 3), 3);
        assert_eq!(full_mip_count(1024, 1), 11);
        assert_eq!(full_mip_count(0, 4), 0);
        assert_eq!(full_mip_count(u32::MAX, 1), 32);
    }

    #[test]
    fn npot_chain_dimensions() {
        let base = solid(7, 3, [1, 2, 3, 4]);
        let chain =
            generate_mip_chain(&base, 7, 3, PixelFormat::Rgba8, ColorSpace::Linear, None).unwrap();
        let dims: Vec<_> = chain.levels().iter().map(|l| (l.width, l.height)).collect();
        assert_eq!(dims, vec![(7, 3), (3, 1), (1, 1)]);
        for l in chain.levels() {
            assert_eq!(l.data.len(), (l.width * l.height * 4) as usize);
            assert!(l.data.chunks(4).all(|p| p == [1, 2, 3, 4]));
        }
        assert_eq!(chain.total_bytes(), 84 + 12 + 4);
        assert!(!chain.is_empty());

        let base = vec![9u8; 13 * 100];
        let chain =
            generate_mip_chain(&base, 13, 100, PixelFormat::R8, ColorSpace::Srgb, None).unwrap();
        assert_eq!(chain.len(), 7);
        let last = chain.level(6).unwrap();
        assert_eq!(
            (last.width, last.height, last.data.as_slice()),
            (1, 1, &[9u8][..])
        );
    }

    #[test]
    fn uniform_colour_preserved_in_srgb() {
        let base = solid(9, 6, [200, 30, 77, 128]);
        let chain =
            generate_mip_chain(&base, 9, 6, PixelFormat::Bgra8, ColorSpace::Srgb, None).unwrap();
        for l in chain.levels() {
            assert!(l.data.chunks(4).all(|p| p == [200, 30, 77, 128]), "{l:?}");
        }
    }

    #[test]
    fn checker_linear_vs_srgb() {
        let base = [
            0, 0, 0, 0, 255, 255, 255, 255, 255, 255, 255, 255, 0, 0, 0, 0,
        ];
        let lin = downsample(&base, 2, 2, PixelFormat::Rgba8, ColorSpace::Linear).unwrap();
        assert_eq!((lin.width, lin.height), (1, 1));
        assert_eq!(lin.data, vec![128, 128, 128, 128]);
        let srgb = downsample(&base, 2, 2, PixelFormat::Rgba8, ColorSpace::Srgb).unwrap();
        assert!((187..=188).contains(&srgb.data[0]), "{:?}", srgb.data);
        assert_eq!(srgb.data[3], 128, "alpha stays linear");
    }

    #[test]
    fn odd_extent_uses_area_weights() {
        // 3 -> 1: equal thirds.
        let l = downsample(&[0, 90, 180], 3, 1, PixelFormat::R8, ColorSpace::Linear).unwrap();
        assert_eq!(l.data, vec![90]);
        // 5 -> 2: weights 0.4/0.4/0.2 and 0.2/0.4/0.4.
        let l = downsample(
            &[10, 20, 30, 40, 50],
            5,
            1,
            PixelFormat::R8,
            ColorSpace::Linear,
        )
        .unwrap();
        assert_eq!((l.width, l.height), (2, 1));
        assert_eq!(l.data, vec![18, 42]);
        // Same along the vertical axis.
        let l = downsample(
            &[10, 20, 30, 40, 50],
            1,
            5,
            PixelFormat::R8,
            ColorSpace::Linear,
        )
        .unwrap();
        assert_eq!((l.width, l.height, l.data), (1, 2, vec![18, 42]));
    }

    #[test]
    fn weights_sum_to_one() {
        for src in 1..40u32 {
            let dst = next_mip_extent(src);
            for ws in box_weights(src, dst) {
                let sum: f32 = ws.iter().map(|w| w.1).sum();
                assert!((sum - 1.0).abs() < 1e-5, "src={src} sum={sum}");
            }
        }
    }

    #[test]
    fn srgb_roundtrip_all_values() {
        for v in 0..=255u8 {
            assert_eq!(linear_to_srgb(srgb_to_linear(v)), v);
        }
        assert_eq!(linear_to_srgb(-1.0), 0);
        assert_eq!(linear_to_srgb(2.0), 255);
    }

    #[test]
    fn rgb8_and_rg8_and_float() {
        let l = downsample(
            &[0, 10, 20, 100, 110, 120],
            2,
            1,
            PixelFormat::Rgb8,
            ColorSpace::Linear,
        )
        .unwrap();
        assert_eq!(l.data, vec![50, 60, 70]);
        let l = downsample(
            &[0, 255, 255, 0],
            2,
            1,
            PixelFormat::Rg8,
            ColorSpace::Linear,
        )
        .unwrap();
        assert_eq!(l.data, vec![128, 128]);

        let px: Vec<f32> = vec![0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0];
        let bytes: Vec<u8> = px.iter().flat_map(|v| v.to_le_bytes()).collect();
        let l = downsample(&bytes, 2, 1, PixelFormat::Rgba32F, ColorSpace::Linear).unwrap();
        let out: Vec<f32> = l
            .data
            .chunks(4)
            .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
            .collect();
        assert_eq!(out, vec![2.0, 3.0, 4.0, 5.0]);
    }

    #[test]
    fn max_levels_and_one_by_one() {
        let base = solid(16, 16, [0; 4]);
        let c = generate_mip_chain(
            &base,
            16,
            16,
            PixelFormat::Rgba8,
            ColorSpace::Linear,
            Some(3),
        )
        .unwrap();
        assert_eq!(c.len(), 3);
        assert_eq!(c.level(2).map(|l| l.width), Some(4));
        let c = generate_mip_chain(
            &base,
            16,
            16,
            PixelFormat::Rgba8,
            ColorSpace::Linear,
            Some(0),
        )
        .unwrap();
        assert_eq!(c.len(), 1);
        let one = downsample(&[1, 2, 3, 4], 1, 1, PixelFormat::Rgba8, ColorSpace::Srgb).unwrap();
        assert_eq!((one.width, one.height, one.data), (1, 1, vec![1, 2, 3, 4]));
    }

    #[test]
    fn errors() {
        assert_eq!(
            generate_mip_chain(&[], 0, 4, PixelFormat::Rgba8, ColorSpace::Linear, None),
            Err(Error::InvalidDimensions {
                width: 0,
                height: 4
            })
        );
        assert_eq!(
            generate_mip_chain(&[0; 15], 2, 2, PixelFormat::Rgba8, ColorSpace::Linear, None),
            Err(Error::BufferTooSmall {
                needed: 16,
                actual: 15
            })
        );
        for f in [PixelFormat::Bc1, PixelFormat::Bc3, PixelFormat::Rgba16F] {
            assert_eq!(
                generate_mip_chain(&[0; 64], 4, 4, f, ColorSpace::Linear, None),
                Err(Error::UnsupportedFormat(f))
            );
        }
        assert_eq!(
            generate_mip_chain(&[0; 64], 2, 2, PixelFormat::Rgba32F, ColorSpace::Srgb, None),
            Err(Error::UnsupportedFormat(PixelFormat::Rgba32F))
        );
    }
}
