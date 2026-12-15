//! Scanline glyph rasterizer with 4x vertical supersampling and exact
//! horizontal span coverage.

use crate::font::{BuiltinFont, Font, Point};
use crate::{Error, Result};

/// An 8-bit coverage bitmap.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Bitmap {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Row-major coverage, `width * height` bytes.
    pub data: Vec<u8>,
}

/// A rasterized glyph positioned relative to the pen/baseline.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct GlyphBitmap {
    /// Coverage bitmap.
    pub bitmap: Bitmap,
    /// Left bearing in pixels.
    pub left: i32,
    /// Top of the bitmap relative to the baseline (y down, usually negative).
    pub top: i32,
    /// Horizontal advance in pixels.
    pub advance: f32,
}

/// A line segment in pixel space (y down).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    /// Start x.
    pub x0: f32,
    /// Start y.
    pub y0: f32,
    /// End x.
    pub x1: f32,
    /// End y.
    pub y1: f32,
}

const CURVE_STEPS: usize = 8;
const MAX_DIM: i32 = 4096;

fn expand(c: &[Point]) -> Vec<Point> {
    let n = c.len();
    let mut out = Vec::with_capacity(n * 2);
    for i in 0..n {
        let a = c[i];
        let b = c[(i + 1) % n];
        out.push(a);
        if !a.on && !b.on {
            out.push(Point {
                x: (a.x + b.x) / 2.0,
                y: (a.y + b.y) / 2.0,
                on: true,
            });
        }
    }
    out
}

/// Flattens contours into scaled line segments (y flipped to y-down).
pub fn flatten(contours: &[Vec<Point>], scale: f32) -> Vec<Segment> {
    let mut segs = Vec::new();
    let mut push = |a: (f32, f32), b: (f32, f32)| {
        segs.push(Segment {
            x0: a.0 * scale,
            y0: -a.1 * scale,
            x1: b.0 * scale,
            y1: -b.1 * scale,
        });
    };
    for c in contours {
        if c.len() < 2 {
            continue;
        }
        let mut pts = expand(c);
        let Some(first_on) = pts.iter().position(|p| p.on) else {
            continue;
        };
        pts.rotate_left(first_on);
        pts.push(pts[0]);
        let mut cur = (pts[0].x, pts[0].y);
        let mut i = 1;
        while i < pts.len() {
            let p = pts[i];
            if p.on {
                push(cur, (p.x, p.y));
                cur = (p.x, p.y);
                i += 1;
            } else {
                let e = pts[i + 1];
                let end = (e.x, e.y);
                let mut prev = cur;
                for s in 1..=CURVE_STEPS {
                    let t = s as f32 / CURVE_STEPS as f32;
                    let u = 1.0 - t;
                    let q = (
                        u * u * cur.0 + 2.0 * u * t * p.x + t * t * end.0,
                        u * u * cur.1 + 2.0 * u * t * p.y + t * t * end.1,
                    );
                    push(prev, q);
                    prev = q;
                }
                cur = end;
                i += 2;
            }
        }
    }
    segs
}

fn add_span(acc: &mut [f32], xl: f32, xr: f32) {
    if xr <= xl {
        return;
    }
    let first = xl.max(0.0).floor() as usize;
    for (px, a) in acc.iter_mut().enumerate().skip(first) {
        let l = px as f32;
        if l >= xr {
            break;
        }
        let ov = xr.min(l + 1.0) - xl.max(l);
        if ov > 0.0 {
            *a += ov * 0.25;
        }
    }
}

/// Rasterizes already-flattened segments (nonzero winding fill).
pub fn rasterize_segments(segs: &[Segment]) -> Result<GlyphBitmap> {
    if segs.is_empty() {
        return Ok(GlyphBitmap::default());
    }
    let mut minx = f32::INFINITY;
    let mut maxx = f32::NEG_INFINITY;
    let mut miny = f32::INFINITY;
    let mut maxy = f32::NEG_INFINITY;
    for s in segs {
        for (x, y) in [(s.x0, s.y0), (s.x1, s.y1)] {
            if !x.is_finite() || !y.is_finite() {
                return Err(Error::Invalid("non-finite coordinate"));
            }
            minx = minx.min(x);
            maxx = maxx.max(x);
            miny = miny.min(y);
            maxy = maxy.max(y);
        }
    }
    let x0 = minx.floor() as i32;
    let y0 = miny.floor() as i32;
    let w = maxx.ceil() as i32 - x0;
    let h = maxy.ceil() as i32 - y0;
    if w <= 0 || h <= 0 {
        return Ok(GlyphBitmap {
            left: x0,
            top: y0,
            ..GlyphBitmap::default()
        });
    }
    if w > MAX_DIM || h > MAX_DIM {
        return Err(Error::Invalid("glyph too large"));
    }
    let (wu, hu) = (w as usize, h as usize);
    let mut data = vec![0u8; wu * hu];
    let mut crossings: Vec<(f32, i32)> = Vec::new();
    for row in 0..hu {
        let mut acc = vec![0f32; wu];
        for s in 0..4 {
            let sy = y0 as f32 + row as f32 + (s as f32 + 0.5) / 4.0;
            crossings.clear();
            for seg in segs {
                if (seg.y0 <= sy) != (seg.y1 <= sy) {
                    let x = seg.x0 + (sy - seg.y0) * (seg.x1 - seg.x0) / (seg.y1 - seg.y0);
                    let dir = if seg.y1 > seg.y0 { 1 } else { -1 };
                    crossings.push((x, dir));
                }
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));
            let mut winding = 0;
            for pair in crossings.windows(2) {
                winding += pair[0].1;
                if winding != 0 {
                    add_span(&mut acc, pair[0].0 - x0 as f32, pair[1].0 - x0 as f32);
                }
            }
        }
        for (dst, a) in data[row * wu..(row + 1) * wu].iter_mut().zip(&acc) {
            *dst = (a.min(1.0) * 255.0 + 0.5) as u8;
        }
    }
    Ok(GlyphBitmap {
        bitmap: Bitmap {
            width: w as u32,
            height: h as u32,
            data,
        },
        left: x0,
        top: y0,
        advance: 0.0,
    })
}

/// Rasterizes outline contours at the given scale (pixels per font unit).
pub fn rasterize_outline(contours: &[Vec<Point>], scale: f32) -> Result<GlyphBitmap> {
    if !scale.is_finite() || scale <= 0.0 {
        return Err(Error::Invalid("scale must be positive and finite"));
    }
    rasterize_segments(&flatten(contours, scale))
}

/// Rasterizes a glyph of `font` at `px_size` pixels per em.
pub fn rasterize_glyph(font: &Font, gid: u16, px_size: f32) -> Result<GlyphBitmap> {
    if !px_size.is_finite() || px_size <= 0.0 {
        return Err(Error::Invalid("size must be positive and finite"));
    }
    let scale = px_size / font.units_per_em() as f32;
    let outline = font.glyph_outline(gid)?;
    let mut g = rasterize_outline(&outline, scale)?;
    g.advance = font.advance(gid)? as f32 * scale;
    Ok(g)
}

/// Renders a built-in 8x8 glyph scaled by an integer factor.
pub fn rasterize_builtin(ch: char, scale: u32) -> Result<GlyphBitmap> {
    if scale == 0 {
        return Err(Error::ZeroSize);
    }
    let rows = BuiltinFont.glyph(ch);
    let dim = BuiltinFont::SIZE * scale;
    let mut data = Vec::with_capacity((dim * dim) as usize);
    for y in 0..dim {
        let bits = rows[(y / scale) as usize];
        for x in 0..dim {
            let on = bits & (0x80 >> (x / scale)) != 0;
            data.push(if on { 255 } else { 0 });
        }
    }
    Ok(GlyphBitmap {
        bitmap: Bitmap {
            width: dim,
            height: dim,
            data,
        },
        left: 0,
        top: -(dim as i32),
        advance: dim as f32,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn square(x0: f32, y0: f32, x1: f32, y1: f32) -> Vec<Point> {
        [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
            .iter()
            .map(|&(x, y)| Point { x, y, on: true })
            .collect()
    }

    #[test]
    fn empty_outline() {
        let g = rasterize_outline(&[], 1.0).unwrap();
        assert_eq!(g.bitmap.width, 0);
        assert!(g.bitmap.data.is_empty());
    }

    #[test]
    fn bad_scale() {
        assert!(rasterize_outline(&[], 0.0).is_err());
        assert!(rasterize_outline(&[], f32::NAN).is_err());
        assert!(rasterize_outline(&[], f32::INFINITY).is_err());
    }

    #[test]
    fn full_square_full_coverage() {
        let g = rasterize_outline(&[square(0.0, 0.0, 4.0, 4.0)], 1.0).unwrap();
        assert_eq!((g.bitmap.width, g.bitmap.height), (4, 4));
        assert!(g.bitmap.data.iter().all(|&v| v == 255));
        assert_eq!(g.top, -4);
        assert_eq!(g.left, 0);
    }

    #[test]
    fn half_pixel_coverage() {
        let g = rasterize_outline(&[square(0.0, 0.0, 1.5, 1.0)], 1.0).unwrap();
        assert_eq!(g.bitmap.width, 2);
        assert_eq!(g.bitmap.data[0], 255);
        assert!((g.bitmap.data[1] as i32 - 128).abs() <= 1);
    }

    #[test]
    fn winding_direction_independent() {
        let mut rev = square(0.0, 0.0, 3.0, 3.0);
        rev.reverse();
        let a = rasterize_outline(&[square(0.0, 0.0, 3.0, 3.0)], 1.0).unwrap();
        let b = rasterize_outline(&[rev], 1.0).unwrap();
        assert_eq!(a.bitmap, b.bitmap);
    }

    #[test]
    fn hole_with_opposite_winding() {
        let mut inner = square(1.0, 1.0, 3.0, 3.0);
        inner.reverse();
        let g = rasterize_outline(&[square(0.0, 0.0, 4.0, 4.0), inner], 1.0).unwrap();
        assert_eq!(g.bitmap.data[0], 255);
        assert_eq!(g.bitmap.data[5], 0);
    }

    #[test]
    fn scale_changes_size() {
        let g = rasterize_outline(&[square(0.0, 0.0, 4.0, 4.0)], 2.0).unwrap();
        assert_eq!(g.bitmap.width, 8);
    }

    #[test]
    fn quad_curve_flattens() {
        let c = vec![
            Point { x: 0.0, y: 0.0, on: true },
            Point { x: 5.0, y: 10.0, on: false },
            Point { x: 10.0, y: 0.0, on: true },
        ];
        let segs = flatten(&[c], 1.0);
        assert_eq!(segs.len(), CURVE_STEPS + 1);
        let g = rasterize_segments(&segs).unwrap();
        assert!(g.bitmap.data.iter().any(|&v| v > 0));
    }

    #[test]
    fn all_off_contour() {
        let c: Vec<Point> = [(0.0, 0.0), (4.0, 0.0), (4.0, 4.0), (0.0, 4.0)]
            .iter()
            .map(|&(x, y)| Point { x, y, on: false })
            .collect();
        let g = rasterize_outline(&[c], 1.0).unwrap();
        assert!(g.bitmap.width > 0);
    }

    #[test]
    fn degenerate_contours_skipped() {
        let c = vec![Point { x: 1.0, y: 1.0, on: true }];
        assert!(flatten(&[c], 1.0).is_empty());
    }

    #[test]
    fn non_finite_rejected() {
        let s = Segment { x0: f32::NAN, y0: 0.0, x1: 1.0, y1: 1.0 };
        assert!(rasterize_segments(&[s]).is_err());
    }

    #[test]
    fn too_large_rejected() {
        assert!(rasterize_outline(&[square(0.0, 0.0, 10000.0, 10.0)], 1.0).is_err());
    }

    #[test]
    fn builtin_render() {
        let g = rasterize_builtin('-', 2).unwrap();
        assert_eq!(g.bitmap.width, 16);
        assert_eq!(g.bitmap.data.len(), 256);
        assert_eq!(g.bitmap.data[3 * 2 * 16 + 2], 255);
        assert_eq!(g.bitmap.data[0], 0);
        assert_eq!(g.advance, 16.0);
    }

    #[test]
    fn builtin_zero_scale() {
        assert_eq!(rasterize_builtin('A', 0).unwrap_err(), Error::ZeroSize);
    }
}
