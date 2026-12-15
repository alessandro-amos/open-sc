//! Skyline rectangle packer and glyph cache over A8/RGBA8 pages.

use crate::raster::Bitmap;
use crate::{Error, Result};
use std::collections::BTreeMap;

/// Pixel format of atlas pages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AtlasFormat {
    /// One byte per pixel.
    A8,
    /// Four bytes per pixel (coverage expanded into white + alpha).
    Rgba8,
}

impl AtlasFormat {
    /// Bytes per pixel.
    pub const fn bytes_per_pixel(self) -> usize {
        match self {
            AtlasFormat::A8 => 1,
            AtlasFormat::Rgba8 => 4,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Node {
    x: u32,
    y: u32,
    w: u32,
}

/// A skyline bottom-left rectangle packer.
#[derive(Debug, Clone)]
pub struct Skyline {
    width: u32,
    height: u32,
    nodes: Vec<Node>,
}

impl Skyline {
    /// Creates an empty packer.
    pub fn new(width: u32, height: u32) -> Result<Self> {
        if width == 0 || height == 0 {
            return Err(Error::ZeroSize);
        }
        Ok(Skyline {
            width,
            height,
            nodes: vec![Node { x: 0, y: 0, w: width }],
        })
    }

    fn fit(&self, i: usize, w: u32, h: u32) -> Option<u32> {
        let x = self.nodes[i].x;
        if x.checked_add(w)? > self.width {
            return None;
        }
        let mut y = 0;
        let mut covered = 0;
        let mut j = i;
        while covered < w {
            let node = self.nodes.get(j)?;
            y = y.max(node.y);
            if y.checked_add(h)? > self.height {
                return None;
            }
            covered += node.w;
            j += 1;
        }
        Some(y)
    }

    /// Places a `w`x`h` rectangle, returning its top-left corner.
    pub fn pack(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        if w == 0 || h == 0 {
            return None;
        }
        let mut best: Option<(u32, u32, usize, u32)> = None;
        for (i, n) in self.nodes.iter().enumerate() {
            if let Some(y) = self.fit(i, w, h) {
                let bottom = y + h;
                if best.is_none_or(|(bb, bx, _, _)| bottom < bb || (bottom == bb && n.x < bx)) {
                    best = Some((bottom, n.x, i, y));
                }
            }
        }
        let (bottom, x, i, y) = best?;
        self.nodes.insert(i, Node { x, y: bottom, w });
        let right = x + w;
        let j = i + 1;
        while j < self.nodes.len() && self.nodes[j].x < right {
            let shrink = right - self.nodes[j].x;
            if shrink >= self.nodes[j].w {
                self.nodes.remove(j);
            } else {
                self.nodes[j].x += shrink;
                self.nodes[j].w -= shrink;
                break;
            }
        }
        Some((x, y))
    }
}

/// Location of a glyph inside the atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Entry {
    /// Page index.
    pub page: usize,
    /// Left pixel.
    pub x: u32,
    /// Top pixel.
    pub y: u32,
    /// Width.
    pub width: u32,
    /// Height.
    pub height: u32,
}

#[derive(Debug, Clone)]
struct Page {
    skyline: Skyline,
    pixels: Vec<u8>,
}

/// A multi-page glyph atlas.
#[derive(Debug, Clone)]
pub struct Atlas {
    size: u32,
    format: AtlasFormat,
    max_pages: usize,
    pages: Vec<Page>,
}

impl Atlas {
    /// Creates an atlas of square pages. Fails on zero size or zero pages.
    pub fn new(size: u32, format: AtlasFormat, max_pages: usize) -> Result<Self> {
        if size == 0 || max_pages == 0 {
            return Err(Error::ZeroSize);
        }
        Ok(Atlas {
            size,
            format,
            max_pages,
            pages: Vec::new(),
        })
    }

    /// Number of allocated pages.
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    /// Raw pixels of a page.
    pub fn page_pixels(&self, page: usize) -> Option<&[u8]> {
        self.pages.get(page).map(|p| p.pixels.as_slice())
    }

    /// Page edge length.
    pub fn size(&self) -> u32 {
        self.size
    }

    /// Inserts an A8 coverage image (`w * h` bytes), with 1px padding.
    pub fn insert(&mut self, w: u32, h: u32, data: &[u8]) -> Result<Entry> {
        if data.len() != w as usize * h as usize {
            return Err(Error::Invalid("data length does not match dimensions"));
        }
        if w == 0 || h == 0 {
            return Ok(Entry { page: 0, x: 0, y: 0, width: w, height: h });
        }
        if w >= self.size || h >= self.size {
            return Err(Error::GlyphTooLarge { width: w, height: h });
        }
        let mut found = None;
        for (i, p) in self.pages.iter_mut().enumerate() {
            if let Some(pos) = p.skyline.pack(w + 1, h + 1) {
                found = Some((i, pos));
                break;
            }
        }
        if found.is_none() {
            if self.pages.len() >= self.max_pages {
                return Err(Error::AtlasFull { width: w, height: h });
            }
            let bpp = self.format.bytes_per_pixel();
            let mut page = Page {
                skyline: Skyline::new(self.size, self.size)?,
                pixels: vec![0; (self.size as usize).pow(2) * bpp],
            };
            let pos = page
                .skyline
                .pack(w + 1, h + 1)
                .ok_or(Error::AtlasFull { width: w, height: h })?;
            self.pages.push(page);
            found = Some((self.pages.len() - 1, pos));
        }
        let (page, (x, y)) = found.ok_or(Error::AtlasFull { width: w, height: h })?;
        let bpp = self.format.bytes_per_pixel();
        let stride = self.size as usize * bpp;
        let pixels = &mut self.pages[page].pixels;
        for row in 0..h as usize {
            for col in 0..w as usize {
                let a = data[row * w as usize + col];
                let o = (y as usize + row) * stride + (x as usize + col) * bpp;
                if bpp == 1 {
                    pixels[o] = a;
                } else {
                    pixels[o..o + 4].copy_from_slice(&[255, 255, 255, a]);
                }
            }
        }
        Ok(Entry { page, x, y, width: w, height: h })
    }
}

/// Cache key for a rasterized glyph.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct GlyphKey {
    /// Font identifier.
    pub font: u32,
    /// Glyph id.
    pub glyph: u32,
    /// Size in pixels.
    pub size: u32,
}

/// Glyph cache over an [`Atlas`].
#[derive(Debug, Clone)]
pub struct GlyphCache {
    atlas: Atlas,
    map: BTreeMap<GlyphKey, Entry>,
}

impl GlyphCache {
    /// Wraps an atlas.
    pub fn new(atlas: Atlas) -> Self {
        GlyphCache { atlas, map: BTreeMap::new() }
    }

    /// Cached entry count.
    pub fn len(&self) -> usize {
        self.map.len()
    }

    /// `true` if nothing is cached.
    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Looks up an entry.
    pub fn get(&self, key: &GlyphKey) -> Option<Entry> {
        self.map.get(key).copied()
    }

    /// The underlying atlas.
    pub fn atlas(&self) -> &Atlas {
        &self.atlas
    }

    /// Returns the cached entry or rasterizes via `make` and inserts it.
    pub fn get_or_insert<F: FnOnce() -> Result<Bitmap>>(
        &mut self,
        key: GlyphKey,
        make: F,
    ) -> Result<Entry> {
        if let Some(e) = self.map.get(&key) {
            return Ok(*e);
        }
        let bm = make()?;
        let e = self.atlas.insert(bm.width, bm.height, &bm.data)?;
        self.map.insert(key, e);
        Ok(e)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skyline_zero() {
        assert!(Skyline::new(0, 4).is_err());
        let mut s = Skyline::new(4, 4).unwrap();
        assert!(s.pack(0, 1).is_none());
    }

    #[test]
    fn skyline_packs_row() {
        let mut s = Skyline::new(10, 10).unwrap();
        assert_eq!(s.pack(4, 4), Some((0, 0)));
        assert_eq!(s.pack(4, 4), Some((4, 0)));
        assert_eq!(s.pack(4, 4), Some((0, 4)));
    }

    #[test]
    fn skyline_too_big() {
        let mut s = Skyline::new(10, 10).unwrap();
        assert!(s.pack(11, 1).is_none());
        assert!(s.pack(1, 11).is_none());
        assert!(s.pack(10, 10).is_some());
        assert!(s.pack(1, 1).is_none());
    }

    #[test]
    fn skyline_no_overlap() {
        let mut s = Skyline::new(32, 32).unwrap();
        let mut rects = Vec::new();
        for i in 0..20u32 {
            let (w, h) = (3 + i % 5, 2 + i % 7);
            if let Some((x, y)) = s.pack(w, h) {
                assert!(x + w <= 32 && y + h <= 32);
                rects.push((x, y, w, h));
            }
        }
        for (i, a) in rects.iter().enumerate() {
            for b in &rects[i + 1..] {
                let sep = a.0 + a.2 <= b.0 || b.0 + b.2 <= a.0 || a.1 + a.3 <= b.1 || b.1 + b.3 <= a.1;
                assert!(sep);
            }
        }
    }

    #[test]
    fn atlas_new_validation() {
        assert!(Atlas::new(0, AtlasFormat::A8, 1).is_err());
        assert!(Atlas::new(8, AtlasFormat::A8, 0).is_err());
    }

    #[test]
    fn atlas_insert_copies_pixels() {
        let mut a = Atlas::new(8, AtlasFormat::A8, 1).unwrap();
        let e = a.insert(2, 2, &[1, 2, 3, 4]).unwrap();
        let px = a.page_pixels(e.page).unwrap();
        let o = e.y as usize * 8 + e.x as usize;
        assert_eq!(px[o], 1);
        assert_eq!(px[o + 1], 2);
        assert_eq!(px[o + 8], 3);
        assert_eq!(px[o + 9], 4);
    }

    #[test]
    fn atlas_rgba_expands() {
        let mut a = Atlas::new(8, AtlasFormat::Rgba8, 1).unwrap();
        let e = a.insert(1, 1, &[7]).unwrap();
        let px = a.page_pixels(0).unwrap();
        let o = (e.y as usize * 8 + e.x as usize) * 4;
        assert_eq!(&px[o..o + 4], &[255, 255, 255, 7]);
    }

    #[test]
    fn atlas_errors() {
        let mut a = Atlas::new(8, AtlasFormat::A8, 1).unwrap();
        assert!(matches!(a.insert(2, 2, &[0]), Err(Error::Invalid(_))));
        assert!(matches!(
            a.insert(8, 2, &[0; 16]),
            Err(Error::GlyphTooLarge { .. })
        ));
        a.insert(7, 7, &[0; 49]).unwrap();
        assert!(matches!(
            a.insert(3, 3, &[0; 9]),
            Err(Error::AtlasFull { .. })
        ));
    }

    #[test]
    fn atlas_empty_glyph() {
        let mut a = Atlas::new(8, AtlasFormat::A8, 1).unwrap();
        let e = a.insert(0, 0, &[]).unwrap();
        assert_eq!(e.width, 0);
        assert_eq!(a.page_count(), 0);
    }

    #[test]
    fn atlas_grows_pages() {
        let mut a = Atlas::new(8, AtlasFormat::A8, 3).unwrap();
        a.insert(7, 7, &[0; 49]).unwrap();
        let e = a.insert(7, 7, &[0; 49]).unwrap();
        assert_eq!(e.page, 1);
        assert_eq!(a.page_count(), 2);
        assert_eq!(a.size(), 8);
    }

    #[test]
    fn cache_hits() {
        let mut c = GlyphCache::new(Atlas::new(16, AtlasFormat::A8, 1).unwrap());
        assert!(c.is_empty());
        let key = GlyphKey { font: 1, glyph: 2, size: 12 };
        let mk = || Ok(Bitmap { width: 2, height: 2, data: vec![9; 4] });
        let e1 = c.get_or_insert(key, mk).unwrap();
        let e2 = c
            .get_or_insert(key, || Err(Error::Invalid("must not be called")))
            .unwrap();
        assert_eq!(e1, e2);
        assert_eq!(c.len(), 1);
        assert_eq!(c.get(&key), Some(e1));
        assert!(c.atlas().page_count() == 1);
    }

    #[test]
    fn cache_propagates_error() {
        let mut c = GlyphCache::new(Atlas::new(16, AtlasFormat::A8, 1).unwrap());
        let key = GlyphKey { font: 0, glyph: 0, size: 1 };
        assert!(c.get_or_insert(key, || Err(Error::ZeroSize)).is_err());
        assert!(c.is_empty());
    }
}
