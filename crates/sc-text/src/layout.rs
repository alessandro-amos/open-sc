//! Text segmentation, line breaking, bidi reordering and hit-testing.

use crate::font::{BuiltinFont, Font};
use crate::{Error, Result};

/// Supplies per-character advances in pixels.
pub trait Metrics {
    /// Horizontal advance of `ch`.
    fn advance(&self, ch: char) -> f32;
}

/// Metrics for the built-in 8x8 font.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinMetrics {
    /// Integer scale factor.
    pub scale: u32,
}

impl Metrics for BuiltinMetrics {
    fn advance(&self, _ch: char) -> f32 {
        (BuiltinFont::SIZE * self.scale) as f32
    }
}

/// Metrics for a parsed [`Font`] at a pixel size.
#[derive(Debug, Clone, Copy)]
pub struct FontMetrics<'a> {
    /// The font.
    pub font: &'a Font,
    /// Pixels per em.
    pub px: f32,
}

impl Metrics for FontMetrics<'_> {
    fn advance(&self, ch: char) -> f32 {
        let gid = self.font.glyph_index(ch);
        self.font
            .advance(gid)
            .map_or(0.0, |a| a as f32 * self.px / self.font.units_per_em() as f32)
    }
}

/// Decodes UTF-8 bytes, reporting the offset of the first error.
pub fn decode_utf8(bytes: &[u8]) -> Result<Vec<char>> {
    match std::str::from_utf8(bytes) {
        Ok(s) => Ok(s.chars().collect()),
        Err(e) => Err(Error::InvalidUtf8 { offset: e.valid_up_to() }),
    }
}

/// Decodes UTF-16 code units, reporting the offset of an unpaired surrogate.
pub fn decode_utf16(units: &[u16]) -> Result<Vec<char>> {
    let mut out = Vec::with_capacity(units.len());
    let mut offset = 0;
    for r in char::decode_utf16(units.iter().copied()) {
        match r {
            Ok(c) => {
                offset += c.len_utf16();
                out.push(c);
            }
            Err(_) => return Err(Error::InvalidUtf16 { offset }),
        }
    }
    Ok(out)
}

/// `true` for characters in right-to-left script blocks.
pub fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Computes visual order (indices into `text`) for a single line.
pub fn visual_order(text: &[char]) -> Vec<usize> {
    let n = text.len();
    // 1 = rtl, 0 = ltr, 2 = neutral.
    let mut level: Vec<u8> = text
        .iter()
        .map(|&c| {
            if is_rtl(c) {
                1
            } else if c.is_alphanumeric() {
                0
            } else {
                2
            }
        })
        .collect();
    let mut i = 0;
    while i < n {
        if level[i] != 2 {
            i += 1;
            continue;
        }
        let start = i;
        while i < n && level[i] == 2 {
            i += 1;
        }
        let before = if start > 0 { level[start - 1] } else { 0 };
        let after = if i < n { level[i] } else { 0 };
        let resolved = if before == after { before } else { 0 };
        for l in &mut level[start..i] {
            *l = resolved;
        }
    }
    let mut order: Vec<usize> = (0..n).collect();
    let mut i = 0;
    while i < n {
        if level[i] == 1 {
            let start = i;
            while i < n && level[i] == 1 {
                i += 1;
            }
            order[start..i].reverse();
        } else {
            i += 1;
        }
    }
    order
}

/// Layout parameters.
#[derive(Debug, Clone, Copy)]
pub struct LayoutOptions {
    /// Wrap width in pixels, or `None` for no wrapping.
    pub max_width: Option<f32>,
    /// Distance between baselines.
    pub line_height: f32,
}

/// A positioned glyph.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PositionedGlyph {
    /// Character.
    pub ch: char,
    /// Index into the source character sequence.
    pub index: usize,
    /// Left x.
    pub x: f32,
    /// Line top y.
    pub y: f32,
    /// Advance.
    pub advance: f32,
}

/// A laid-out line.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Line {
    /// First source index.
    pub start: usize,
    /// One past the last source index.
    pub end: usize,
    /// Top y.
    pub y: f32,
    /// Line width.
    pub width: f32,
    glyph_start: usize,
    glyph_end: usize,
}

/// Result of laying out a text.
#[derive(Debug, Clone, PartialEq)]
pub struct Layout {
    /// Glyphs in visual order, line by line.
    pub glyphs: Vec<PositionedGlyph>,
    /// Lines.
    pub lines: Vec<Line>,
    line_height: f32,
}

fn break_lines(chars: &[char], adv: &[f32], max: Option<f32>) -> Vec<(usize, usize)> {
    let n = chars.len();
    let mut lines = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut width = 0.0f32;
    let mut last_break: Option<usize> = None;
    while i < n {
        if chars[i] == '\n' {
            lines.push((start, i));
            start = i + 1;
            i = start;
            width = 0.0;
            last_break = None;
            continue;
        }
        let w = adv[i];
        if max.is_some_and(|m| width + w > m) && i > start {
            let b = match last_break {
                Some(b) if b > start => b,
                _ => i,
            };
            lines.push((start, b));
            start = b;
            i = b;
            width = 0.0;
            last_break = None;
            continue;
        }
        width += w;
        if chars[i].is_whitespace() {
            last_break = Some(i + 1);
        }
        i += 1;
    }
    lines.push((start, n));
    lines
}

impl Layout {
    /// Lays out `chars` using `metrics`.
    pub fn new(chars: &[char], metrics: &dyn Metrics, opts: LayoutOptions) -> Result<Self> {
        if !opts.line_height.is_finite() || opts.line_height <= 0.0 {
            return Err(Error::Invalid("line height must be positive"));
        }
        let adv: Vec<f32> = chars.iter().map(|&c| metrics.advance(c)).collect();
        let mut glyphs = Vec::new();
        let mut lines = Vec::new();
        for (li, (start, end)) in break_lines(chars, &adv, opts.max_width).into_iter().enumerate() {
            let y = li as f32 * opts.line_height;
            let glyph_start = glyphs.len();
            let mut x = 0.0f32;
            for o in visual_order(&chars[start..end]) {
                let idx = start + o;
                glyphs.push(PositionedGlyph {
                    ch: chars[idx],
                    index: idx,
                    x,
                    y,
                    advance: adv[idx],
                });
                x += adv[idx];
            }
            lines.push(Line {
                start,
                end,
                y,
                width: x,
                glyph_start,
                glyph_end: glyphs.len(),
            });
        }
        Ok(Layout { glyphs, lines, line_height: opts.line_height })
    }

    /// Convenience wrapper over a `&str`.
    pub fn from_str(text: &str, metrics: &dyn Metrics, opts: LayoutOptions) -> Result<Self> {
        let chars: Vec<char> = text.chars().collect();
        Self::new(&chars, metrics, opts)
    }

    /// Total height.
    pub fn height(&self) -> f32 {
        self.lines.len() as f32 * self.line_height
    }

    /// Maximum line width.
    pub fn width(&self) -> f32 {
        self.lines.iter().fold(0.0, |m, l| m.max(l.width))
    }

    /// Maps a point to the nearest caret source index.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<usize> {
        if !x.is_finite() || !y.is_finite() || y < 0.0 {
            return None;
        }
        let li = (y / self.line_height) as usize;
        let line = self.lines.get(li)?;
        for g in &self.glyphs[line.glyph_start..line.glyph_end] {
            if x < g.x + g.advance / 2.0 {
                return Some(g.index);
            }
        }
        Some(line.end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn opts(max: Option<f32>) -> LayoutOptions {
        LayoutOptions { max_width: max, line_height: 10.0 }
    }

    const M: BuiltinMetrics = BuiltinMetrics { scale: 1 };

    #[test]
    fn utf8_ok_and_err() {
        assert_eq!(decode_utf8("aé".as_bytes()).unwrap(), vec!['a', 'é']);
        assert_eq!(
            decode_utf8(&[b'a', 0xFF]).unwrap_err(),
            Error::InvalidUtf8 { offset: 1 }
        );
        assert!(decode_utf8(&[]).unwrap().is_empty());
    }

    #[test]
    fn utf16_ok_and_err() {
        let v: Vec<u16> = "a😀".encode_utf16().collect();
        assert_eq!(decode_utf16(&v).unwrap(), vec!['a', '😀']);
        assert_eq!(
            decode_utf16(&[0x61, 0xD800]).unwrap_err(),
            Error::InvalidUtf16 { offset: 1 }
        );
    }

    #[test]
    fn rtl_detection() {
        assert!(is_rtl('\u{05D0}'));
        assert!(!is_rtl('a'));
    }

    #[test]
    fn visual_order_ltr_identity() {
        let t: Vec<char> = "abc".chars().collect();
        assert_eq!(visual_order(&t), vec![0, 1, 2]);
        assert!(visual_order(&[]).is_empty());
    }

    #[test]
    fn visual_order_rtl_reversed() {
        let t: Vec<char> = "\u{05D0}\u{05D1}\u{05D2}".chars().collect();
        assert_eq!(visual_order(&t), vec![2, 1, 0]);
    }

    #[test]
    fn visual_order_mixed() {
        let t: Vec<char> = "a\u{05D0}\u{05D1}b".chars().collect();
        assert_eq!(visual_order(&t), vec![0, 2, 1, 3]);
    }

    #[test]
    fn visual_order_neutral_inside_rtl() {
        let t: Vec<char> = "\u{05D0} \u{05D1}".chars().collect();
        assert_eq!(visual_order(&t), vec![2, 1, 0]);
    }

    #[test]
    fn single_line() {
        let l = Layout::from_str("AB", &M, opts(None)).unwrap();
        assert_eq!(l.lines.len(), 1);
        assert_eq!(l.glyphs[1].x, 8.0);
        assert_eq!(l.width(), 16.0);
        assert_eq!(l.height(), 10.0);
    }

    #[test]
    fn newline_splits() {
        let l = Layout::from_str("A\nB", &M, opts(None)).unwrap();
        assert_eq!(l.lines.len(), 2);
        assert_eq!(l.glyphs[1].y, 10.0);
        assert_eq!(l.glyphs.len(), 2);
    }

    #[test]
    fn empty_text() {
        let l = Layout::from_str("", &M, opts(None)).unwrap();
        assert_eq!(l.lines.len(), 1);
        assert!(l.glyphs.is_empty());
        assert_eq!(l.width(), 0.0);
    }

    #[test]
    fn wraps_at_space() {
        let l = Layout::from_str("AA BB", &M, opts(Some(24.0))).unwrap();
        assert_eq!(l.lines.len(), 2);
        assert_eq!((l.lines[0].start, l.lines[0].end), (0, 3));
        assert_eq!((l.lines[1].start, l.lines[1].end), (3, 5));
    }

    #[test]
    fn wraps_long_word() {
        let l = Layout::from_str("AAAAA", &M, opts(Some(16.0))).unwrap();
        assert_eq!(l.lines.len(), 3);
    }

    #[test]
    fn narrow_width_still_progresses() {
        let l = Layout::from_str("ABC", &M, opts(Some(1.0))).unwrap();
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.glyphs.len(), 3);
    }

    #[test]
    fn bad_line_height() {
        let o = LayoutOptions { max_width: None, line_height: 0.0 };
        assert!(Layout::from_str("A", &M, o).is_err());
        let o = LayoutOptions { max_width: None, line_height: f32::NAN };
        assert!(Layout::from_str("A", &M, o).is_err());
    }

    #[test]
    fn hit_testing() {
        let l = Layout::from_str("AB\nC", &M, opts(None)).unwrap();
        assert_eq!(l.hit_test(1.0, 1.0), Some(0));
        assert_eq!(l.hit_test(6.0, 1.0), Some(1));
        assert_eq!(l.hit_test(100.0, 1.0), Some(2));
        assert_eq!(l.hit_test(1.0, 11.0), Some(3));
        assert_eq!(l.hit_test(1.0, -1.0), None);
        assert_eq!(l.hit_test(1.0, 100.0), None);
        assert_eq!(l.hit_test(f32::NAN, 1.0), None);
    }

    #[test]
    fn scaled_metrics() {
        let m = BuiltinMetrics { scale: 2 };
        assert_eq!(m.advance('A'), 16.0);
    }
}
