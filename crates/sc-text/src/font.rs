//! SFNT (TrueType) table parser and a tiny built-in 8x8 bitmap font.

use crate::{Error, Result};
use std::collections::BTreeMap;

/// An outline point in font units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    /// X coordinate.
    pub x: f32,
    /// Y coordinate (up).
    pub y: f32,
    /// `true` if on-curve.
    pub on: bool,
}

fn rd_u16(d: &[u8], off: usize, table: &'static str) -> Result<u16> {
    off.checked_add(2)
        .and_then(|e| d.get(off..e))
        .map(|b| u16::from_be_bytes([b[0], b[1]]))
        .ok_or(Error::Truncated { table, offset: off })
}

fn rd_i16(d: &[u8], off: usize, table: &'static str) -> Result<i16> {
    rd_u16(d, off, table).map(|v| v as i16)
}

fn rd_u32(d: &[u8], off: usize, table: &'static str) -> Result<u32> {
    off.checked_add(4)
        .and_then(|e| d.get(off..e))
        .map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        .ok_or(Error::Truncated { table, offset: off })
}

fn rd_u8(d: &[u8], off: usize, table: &'static str) -> Result<u8> {
    d.get(off)
        .copied()
        .ok_or(Error::Truncated { table, offset: off })
}

/// A parsed TrueType font.
#[derive(Debug, Clone)]
pub struct Font {
    data: Vec<u8>,
    tables: BTreeMap<[u8; 4], (usize, usize)>,
    units_per_em: u16,
    num_glyphs: u16,
    loca_long: bool,
    num_hmetrics: u16,
    ascent: i16,
    descent: i16,
    cmap_offset: Option<usize>,
}

impl Font {
    /// Parses font bytes (TrueType outlines only).
    pub fn parse(data: &[u8]) -> Result<Self> {
        let magic = rd_u32(data, 0, "sfnt")?;
        if magic != 0x0001_0000 && magic != 0x7472_7565 {
            return Err(Error::BadMagic(magic));
        }
        let count = rd_u16(data, 4, "sfnt")? as usize;
        let mut tables = BTreeMap::new();
        for i in 0..count {
            let rec = 12 + i * 16;
            let tag_bytes = data
                .get(rec..rec + 4)
                .ok_or(Error::Truncated {
                    table: "directory",
                    offset: rec,
                })?;
            let tag = [tag_bytes[0], tag_bytes[1], tag_bytes[2], tag_bytes[3]];
            let off = rd_u32(data, rec + 8, "directory")? as usize;
            let len = rd_u32(data, rec + 12, "directory")? as usize;
            let end = off.checked_add(len).ok_or(Error::Invalid("table range"))?;
            if end > data.len() {
                return Err(Error::Truncated {
                    table: "directory",
                    offset: off,
                });
            }
            tables.insert(tag, (off, len));
        }
        let mut font = Font {
            data: data.to_vec(),
            tables,
            units_per_em: 0,
            num_glyphs: 0,
            loca_long: false,
            num_hmetrics: 0,
            ascent: 0,
            descent: 0,
            cmap_offset: None,
        };
        for (tag, name) in [
            (b"head", "head"),
            (b"maxp", "maxp"),
            (b"hhea", "hhea"),
            (b"hmtx", "hmtx"),
            (b"cmap", "cmap"),
            (b"loca", "loca"),
            (b"glyf", "glyf"),
        ] {
            font.table(tag, name)?;
        }
        let (head, _) = font.table(b"head", "head")?;
        font.units_per_em = rd_u16(&font.data, head + 18, "head")?;
        if font.units_per_em == 0 {
            return Err(Error::Invalid("units per em is zero"));
        }
        font.loca_long = rd_i16(&font.data, head + 50, "head")? != 0;
        let (maxp, _) = font.table(b"maxp", "maxp")?;
        font.num_glyphs = rd_u16(&font.data, maxp + 4, "maxp")?;
        let (hhea, _) = font.table(b"hhea", "hhea")?;
        font.ascent = rd_i16(&font.data, hhea + 4, "hhea")?;
        font.descent = rd_i16(&font.data, hhea + 6, "hhea")?;
        font.num_hmetrics = rd_u16(&font.data, hhea + 34, "hhea")?;
        if font.num_hmetrics == 0 {
            return Err(Error::Invalid("no horizontal metrics"));
        }
        font.cmap_offset = font.find_cmap()?;
        Ok(font)
    }

    fn table(&self, tag: &[u8; 4], name: &'static str) -> Result<(usize, usize)> {
        self.tables
            .get(tag)
            .copied()
            .ok_or(Error::MissingTable(name))
    }

    fn find_cmap(&self) -> Result<Option<usize>> {
        let (cmap, _) = self.table(b"cmap", "cmap")?;
        let n = rd_u16(&self.data, cmap + 2, "cmap")? as usize;
        for i in 0..n {
            let rec = cmap + 4 + i * 8;
            let platform = rd_u16(&self.data, rec, "cmap")?;
            let sub = cmap + rd_u32(&self.data, rec + 4, "cmap")? as usize;
            let unicode = platform == 0 || platform == 3;
            if unicode && rd_u16(&self.data, sub, "cmap")? == 4 {
                return Ok(Some(sub));
            }
        }
        Ok(None)
    }

    /// Design units per em.
    pub fn units_per_em(&self) -> u16 {
        self.units_per_em
    }

    /// Number of glyphs.
    pub fn num_glyphs(&self) -> u16 {
        self.num_glyphs
    }

    /// Ascent in font units.
    pub fn ascent(&self) -> i16 {
        self.ascent
    }

    /// Descent in font units (usually negative).
    pub fn descent(&self) -> i16 {
        self.descent
    }

    /// Maps a character to a glyph id (0 = missing).
    pub fn glyph_index(&self, ch: char) -> u16 {
        let Some(sub) = self.cmap_offset else {
            return 0;
        };
        let Ok(code) = u16::try_from(ch as u32) else {
            return 0;
        };
        self.lookup4(sub, code).unwrap_or(0)
    }

    fn lookup4(&self, sub: usize, code: u16) -> Result<u16> {
        let d = &self.data;
        let segx2 = rd_u16(d, sub + 6, "cmap")? as usize;
        let ends = sub + 14;
        let starts = ends + segx2 + 2;
        let deltas = starts + segx2;
        let ranges = deltas + segx2;
        for s in 0..segx2 / 2 {
            let end = rd_u16(d, ends + s * 2, "cmap")?;
            if end < code {
                continue;
            }
            let start = rd_u16(d, starts + s * 2, "cmap")?;
            if start > code {
                return Ok(0);
            }
            let delta = rd_u16(d, deltas + s * 2, "cmap")?;
            let ro = rd_u16(d, ranges + s * 2, "cmap")? as usize;
            if ro == 0 {
                return Ok(code.wrapping_add(delta));
            }
            let addr = ranges + s * 2 + ro + 2 * (code - start) as usize;
            let g = rd_u16(d, addr, "cmap")?;
            return Ok(if g == 0 { 0 } else { g.wrapping_add(delta) });
        }
        Ok(0)
    }

    /// Horizontal advance of a glyph in font units.
    pub fn advance(&self, gid: u16) -> Result<u16> {
        if gid >= self.num_glyphs {
            return Err(Error::GlyphOutOfRange(gid));
        }
        let (hmtx, _) = self.table(b"hmtx", "hmtx")?;
        let idx = gid.min(self.num_hmetrics - 1) as usize;
        rd_u16(&self.data, hmtx + idx * 4, "hmtx")
    }

    fn glyph_range(&self, gid: u16) -> Result<(usize, usize)> {
        let (loca, _) = self.table(b"loca", "loca")?;
        let (glyf, _) = self.table(b"glyf", "glyf")?;
        let g = gid as usize;
        let (a, b) = if self.loca_long {
            (
                rd_u32(&self.data, loca + g * 4, "loca")? as usize,
                rd_u32(&self.data, loca + g * 4 + 4, "loca")? as usize,
            )
        } else {
            (
                rd_u16(&self.data, loca + g * 2, "loca")? as usize * 2,
                rd_u16(&self.data, loca + g * 2 + 2, "loca")? as usize * 2,
            )
        };
        if b < a {
            return Err(Error::Invalid("loca not monotonic"));
        }
        Ok((glyf + a, glyf + b))
    }

    /// Returns the contours of a simple glyph in font units.
    pub fn glyph_outline(&self, gid: u16) -> Result<Vec<Vec<Point>>> {
        if gid >= self.num_glyphs {
            return Err(Error::GlyphOutOfRange(gid));
        }
        let (start, end) = self.glyph_range(gid)?;
        if start == end {
            return Ok(Vec::new());
        }
        let d = &self.data;
        let ncont = rd_i16(d, start, "glyf")?;
        if ncont < 0 {
            return Err(Error::Invalid("composite glyphs unsupported"));
        }
        let ncont = ncont as usize;
        let mut ends = Vec::with_capacity(ncont);
        let mut p = start + 10;
        for _ in 0..ncont {
            ends.push(rd_u16(d, p, "glyf")? as usize);
            p += 2;
        }
        let npts = ends.last().map_or(0, |e| e + 1);
        let ilen = rd_u16(d, p, "glyf")? as usize;
        p += 2 + ilen;
        let mut flags = Vec::with_capacity(npts);
        while flags.len() < npts {
            let f = rd_u8(d, p, "glyf")?;
            p += 1;
            flags.push(f);
            if f & 8 != 0 {
                let rep = rd_u8(d, p, "glyf")?;
                p += 1;
                for _ in 0..rep {
                    if flags.len() < npts {
                        flags.push(f);
                    }
                }
            }
        }
        let mut xs = Vec::with_capacity(npts);
        let mut cur = 0i32;
        for &f in &flags {
            if f & 2 != 0 {
                let v = rd_u8(d, p, "glyf")? as i32;
                p += 1;
                cur += if f & 16 != 0 { v } else { -v };
            } else if f & 16 == 0 {
                cur += rd_i16(d, p, "glyf")? as i32;
                p += 2;
            }
            xs.push(cur);
        }
        let mut ys = Vec::with_capacity(npts);
        cur = 0;
        for &f in &flags {
            if f & 4 != 0 {
                let v = rd_u8(d, p, "glyf")? as i32;
                p += 1;
                cur += if f & 32 != 0 { v } else { -v };
            } else if f & 32 == 0 {
                cur += rd_i16(d, p, "glyf")? as i32;
                p += 2;
            }
            ys.push(cur);
        }
        let mut out = Vec::with_capacity(ncont);
        let mut first = 0usize;
        for &e in &ends {
            if e < first || e >= npts {
                return Err(Error::Invalid("bad contour end point"));
            }
            let contour = (first..=e)
                .map(|i| Point {
                    x: xs[i] as f32,
                    y: ys[i] as f32,
                    on: flags[i] & 1 != 0,
                })
                .collect();
            out.push(contour);
            first = e + 1;
        }
        Ok(out)
    }
}

/// Built-in 8x8 bitmap font (tiny subset; unknown characters render as a box).
#[derive(Debug, Clone, Copy, Default)]
pub struct BuiltinFont;

const GLYPHS: [(char, [u8; 8]); 7] = [
    (' ', [0; 8]),
    ('.', [0, 0, 0, 0, 0, 0, 0x18, 0x18]),
    ('-', [0, 0, 0, 0x7E, 0, 0, 0, 0]),
    ('0', [0x3C, 0x66, 0x6E, 0x76, 0x66, 0x66, 0x3C, 0]),
    ('1', [0x18, 0x38, 0x18, 0x18, 0x18, 0x18, 0x7E, 0]),
    ('A', [0x18, 0x3C, 0x66, 0x66, 0x7E, 0x66, 0x66, 0]),
    ('B', [0x7C, 0x66, 0x66, 0x7C, 0x66, 0x66, 0x7C, 0]),
];

const FALLBACK: [u8; 8] = [0x7E, 0x42, 0x42, 0x42, 0x42, 0x42, 0x7E, 0];

impl BuiltinFont {
    /// Glyph size in pixels.
    pub const SIZE: u32 = 8;

    /// Returns `true` if `ch` has a dedicated glyph.
    pub fn has_glyph(&self, ch: char) -> bool {
        GLYPHS.iter().any(|(c, _)| *c == ch)
    }

    /// Eight rows, most significant bit = leftmost pixel.
    pub fn glyph(&self, ch: char) -> [u8; 8] {
        GLYPHS
            .iter()
            .find(|(c, _)| *c == ch)
            .map_or(FALLBACK, |(_, g)| *g)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_empty_truncated() {
        assert!(matches!(
            Font::parse(&[]),
            Err(Error::Truncated { .. })
        ));
    }

    #[test]
    fn parse_bad_magic() {
        let d = [0xDE, 0xAD, 0xBE, 0xEF, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(Font::parse(&d).unwrap_err(), Error::BadMagic(0xDEAD_BEEF));
    }

    #[test]
    fn parse_missing_tables() {
        let d = [0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
        assert_eq!(Font::parse(&d).unwrap_err(), Error::MissingTable("head"));
    }

    #[test]
    fn parse_truncated_directory() {
        let d = [0, 1, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0];
        assert!(matches!(Font::parse(&d), Err(Error::Truncated { .. })));
    }

    #[test]
    fn table_out_of_bounds() {
        let mut d = vec![0, 1, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
        d.extend_from_slice(b"head");
        d.extend_from_slice(&[0; 4]);
        d.extend_from_slice(&100u32.to_be_bytes());
        d.extend_from_slice(&100u32.to_be_bytes());
        assert!(matches!(Font::parse(&d), Err(Error::Truncated { .. })));
    }

    #[test]
    fn readers_bounds() {
        assert!(rd_u16(&[1], 0, "t").is_err());
        assert!(rd_u32(&[1, 2, 3], 0, "t").is_err());
        assert!(rd_u8(&[], 0, "t").is_err());
        assert_eq!(rd_u16(&[1, 2], 0, "t").unwrap(), 0x0102);
        assert_eq!(rd_i16(&[0xFF, 0xFF], 0, "t").unwrap(), -1);
        assert!(rd_u16(&[1, 2], usize::MAX, "t").is_err());
    }

    #[test]
    fn builtin_glyphs() {
        let f = BuiltinFont;
        assert!(f.has_glyph('A'));
        assert!(!f.has_glyph('z'));
        assert_eq!(f.glyph('z'), FALLBACK);
        assert_eq!(f.glyph(' '), [0; 8]);
        assert_eq!(f.glyph('-')[3], 0x7E);
    }
}
