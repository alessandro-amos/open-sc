//! RW4 arena container: header, section table, dictionary and fixups.
//!
//! Layout (all little-endian `u32`, offsets absolute from file start):
//!
//! ```text
//! header   : magic[4] version section_count dict_count fixup_count   (20 bytes)
//! dict     : dict_count    * { name_hash, section_index, user_data } (12 bytes)
//! sections : section_count * { type_id, offset, size, alignment }   (16 bytes)
//! fixups   : fixup_count   * { section, offset, target_section, target_offset } (16 bytes)
//! ```
//!
//! A fixup patches the `u32` at `section.offset + offset` with the absolute
//! file offset `target_section.offset + target_offset`.

use crate::{Error, Result};
use std::collections::BTreeMap;

/// File magic.
pub const MAGIC: [u8; 4] = [0x89, b'R', b'W', b'4'];
/// Supported container version.
pub const VERSION: u32 = 0x0004_0000;
/// Header size in bytes.
pub const HEADER_SIZE: usize = 20;
/// Dictionary entry size in bytes.
pub const DICT_ENTRY_SIZE: usize = 12;
/// Section table entry size in bytes.
pub const SECTION_ENTRY_SIZE: usize = 16;
/// Fixup entry size in bytes.
pub const FIXUP_ENTRY_SIZE: usize = 16;

/// Known section types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum SectionType {
    /// Vertex format description.
    VertexFormat,
    /// Vertex data.
    VertexBuffer,
    /// Index data.
    IndexBuffer,
    /// Mesh description.
    Mesh,
    /// Skin matrix buffer.
    SkinMatrixBuffer,
    /// Animation skin.
    AnimationSkin,
    /// Skeleton.
    Skeleton,
    /// Material.
    Material,
    /// Texture.
    Texture,
    /// Compiled render state.
    CompiledState,
    /// Bounding box.
    BBox,
}

impl SectionType {
    /// All section types.
    pub const ALL: [SectionType; 11] = [
        SectionType::VertexFormat,
        SectionType::VertexBuffer,
        SectionType::IndexBuffer,
        SectionType::Mesh,
        SectionType::SkinMatrixBuffer,
        SectionType::AnimationSkin,
        SectionType::Skeleton,
        SectionType::Material,
        SectionType::Texture,
        SectionType::CompiledState,
        SectionType::BBox,
    ];

    /// Numeric id of this section type.
    pub const fn id(self) -> u32 {
        match self {
            SectionType::VertexFormat => 0x0002_0000,
            SectionType::VertexBuffer => 0x0002_0001,
            SectionType::IndexBuffer => 0x0002_0002,
            SectionType::Mesh => 0x0002_0003,
            SectionType::SkinMatrixBuffer => 0x0002_0004,
            SectionType::AnimationSkin => 0x0002_0005,
            SectionType::Skeleton => 0x0002_0006,
            SectionType::Material => 0x0002_0007,
            SectionType::Texture => 0x0002_0008,
            SectionType::CompiledState => 0x0002_0009,
            SectionType::BBox => 0x0002_000A,
        }
    }

    /// Decode a numeric id.
    pub fn from_id(id: u32) -> Option<Self> {
        Self::ALL.iter().copied().find(|t| t.id() == id)
    }
}

/// Parsed container header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArenaHeader {
    /// Container version.
    pub version: u32,
    /// Number of sections.
    pub section_count: u32,
    /// Number of dictionary entries.
    pub dict_count: u32,
    /// Number of fixups.
    pub fixup_count: u32,
}

/// One section table entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionEntry {
    /// Raw type id.
    pub type_id: u32,
    /// Absolute file offset.
    pub offset: u32,
    /// Size in bytes.
    pub size: u32,
    /// Alignment (0 or a power of two).
    pub alignment: u32,
}

impl SectionEntry {
    /// Decoded section type, if known.
    pub fn section_type(&self) -> Option<SectionType> {
        SectionType::from_id(self.type_id)
    }
}

/// Dictionary entry mapping a name hash to a section.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DictEntry {
    /// Hash of the object name.
    pub name_hash: u32,
    /// Section index holding the object.
    pub section_index: u32,
    /// Free user data.
    pub user_data: u32,
}

/// Pointer fixup record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Fixup {
    /// Section containing the pointer.
    pub section: u32,
    /// Offset of the pointer inside that section.
    pub offset: u32,
    /// Target section.
    pub target_section: u32,
    /// Offset inside the target section.
    pub target_offset: u32,
}

/// Ordered dictionary of objects keyed by name hash.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArenaDict {
    entries: BTreeMap<u32, DictEntry>,
}

impl ArenaDict {
    /// Empty dictionary.
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert an entry; returns `false` (and keeps the old one) on duplicate hash.
    pub fn insert(&mut self, e: DictEntry) -> bool {
        if self.entries.contains_key(&e.name_hash) {
            return false;
        }
        self.entries.insert(e.name_hash, e);
        true
    }

    /// Lookup by name hash.
    pub fn get(&self, name_hash: u32) -> Option<&DictEntry> {
        self.entries.get(&name_hash)
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Iterate in ascending hash order.
    pub fn iter(&self) -> impl Iterator<Item = &DictEntry> {
        self.entries.values()
    }
}

fn rd_u32(data: &[u8], pos: usize) -> Result<u32> {
    let end = pos.checked_add(4).ok_or(Error::Invalid("offset overflow"))?;
    let b = data.get(pos..end).ok_or(Error::Truncated {
        needed: end,
        got: data.len(),
    })?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn table_bytes(count: usize, entry: usize) -> Result<usize> {
    count
        .checked_mul(entry)
        .ok_or(Error::Invalid("table size overflow"))
}

/// Parser over a borrowed RW4 byte image.
#[derive(Debug, Clone)]
pub struct ArenaReader<'a> {
    data: &'a [u8],
    header: ArenaHeader,
    sections: Vec<SectionEntry>,
    dict: ArenaDict,
    fixups: Vec<Fixup>,
}

impl<'a> ArenaReader<'a> {
    /// Parse and fully validate an RW4 image.
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        if data.len() < HEADER_SIZE {
            return Err(Error::Truncated {
                needed: HEADER_SIZE,
                got: data.len(),
            });
        }
        if data[0..4] != MAGIC {
            return Err(Error::BadMagic);
        }
        let version = rd_u32(data, 4)?;
        if version != VERSION {
            return Err(Error::Invalid("unsupported version"));
        }
        let section_count = rd_u32(data, 8)?;
        let dict_count = rd_u32(data, 12)?;
        let fixup_count = rd_u32(data, 16)?;
        let header = ArenaHeader {
            version,
            section_count,
            dict_count,
            fixup_count,
        };
        let sc = section_count as usize;
        let dc = dict_count as usize;
        let fc = fixup_count as usize;
        let dict_bytes = table_bytes(dc, DICT_ENTRY_SIZE)?;
        let sec_bytes = table_bytes(sc, SECTION_ENTRY_SIZE)?;
        let fix_bytes = table_bytes(fc, FIXUP_ENTRY_SIZE)?;
        let total = HEADER_SIZE
            .checked_add(dict_bytes)
            .and_then(|v| v.checked_add(sec_bytes))
            .and_then(|v| v.checked_add(fix_bytes))
            .ok_or(Error::Invalid("table size overflow"))?;
        if data.len() < total {
            return Err(Error::Truncated {
                needed: total,
                got: data.len(),
            });
        }

        let mut pos = HEADER_SIZE;
        let mut dict_raw = Vec::with_capacity(dc);
        for _ in 0..dc {
            dict_raw.push(DictEntry {
                name_hash: rd_u32(data, pos)?,
                section_index: rd_u32(data, pos + 4)?,
                user_data: rd_u32(data, pos + 8)?,
            });
            pos += DICT_ENTRY_SIZE;
        }
        let mut sections = Vec::with_capacity(sc);
        for _ in 0..sc {
            let e = SectionEntry {
                type_id: rd_u32(data, pos)?,
                offset: rd_u32(data, pos + 4)?,
                size: rd_u32(data, pos + 8)?,
                alignment: rd_u32(data, pos + 12)?,
            };
            pos += SECTION_ENTRY_SIZE;
            let end = u64::from(e.offset) + u64::from(e.size);
            if end > data.len() as u64 {
                return Err(Error::Truncated {
                    needed: usize::try_from(end).unwrap_or(usize::MAX),
                    got: data.len(),
                });
            }
            if (e.offset as usize) < total {
                return Err(Error::Invalid("section overlaps tables"));
            }
            if e.alignment != 0 {
                if !e.alignment.is_power_of_two() {
                    return Err(Error::Invalid("alignment not a power of two"));
                }
                if !e.offset.is_multiple_of(e.alignment) {
                    return Err(Error::Invalid("section misaligned"));
                }
            }
            sections.push(e);
        }
        let mut fixups = Vec::with_capacity(fc);
        for _ in 0..fc {
            let f = Fixup {
                section: rd_u32(data, pos)?,
                offset: rd_u32(data, pos + 4)?,
                target_section: rd_u32(data, pos + 8)?,
                target_offset: rd_u32(data, pos + 12)?,
            };
            pos += FIXUP_ENTRY_SIZE;
            let src = sections
                .get(f.section as usize)
                .ok_or(Error::IndexOutOfRange {
                    index: f.section as usize,
                    len: sc,
                })?;
            let dst = sections
                .get(f.target_section as usize)
                .ok_or(Error::IndexOutOfRange {
                    index: f.target_section as usize,
                    len: sc,
                })?;
            if u64::from(f.offset) + 4 > u64::from(src.size) {
                return Err(Error::Invalid("fixup outside section"));
            }
            if f.target_offset > dst.size {
                return Err(Error::Invalid("fixup target outside section"));
            }
            fixups.push(f);
        }
        let mut dict = ArenaDict::new();
        for e in dict_raw {
            if e.section_index as usize >= sc {
                return Err(Error::IndexOutOfRange {
                    index: e.section_index as usize,
                    len: sc,
                });
            }
            if !dict.insert(e) {
                return Err(Error::Invalid("duplicate dictionary hash"));
            }
        }
        Ok(Self {
            data,
            header,
            sections,
            dict,
            fixups,
        })
    }

    /// Container header.
    pub fn header(&self) -> &ArenaHeader {
        &self.header
    }

    /// Section table.
    pub fn sections(&self) -> &[SectionEntry] {
        &self.sections
    }

    /// Dictionary.
    pub fn dict(&self) -> &ArenaDict {
        &self.dict
    }

    /// Fixup table.
    pub fn fixups(&self) -> &[Fixup] {
        &self.fixups
    }

    /// Raw bytes of section `index`.
    pub fn section_data(&self, index: usize) -> Result<&'a [u8]> {
        let e = self.sections.get(index).ok_or(Error::IndexOutOfRange {
            index,
            len: self.sections.len(),
        })?;
        let start = e.offset as usize;
        Ok(&self.data[start..start + e.size as usize])
    }

    /// Index of the first section of the given type.
    pub fn find_section(&self, ty: SectionType) -> Option<usize> {
        self.sections.iter().position(|s| s.type_id == ty.id())
    }

    /// Indices of all sections of the given type, ascending.
    pub fn sections_of(&self, ty: SectionType) -> Vec<usize> {
        self.sections
            .iter()
            .enumerate()
            .filter(|(_, s)| s.type_id == ty.id())
            .map(|(i, _)| i)
            .collect()
    }

    /// Section index registered under a name hash.
    pub fn lookup_section(&self, name_hash: u32) -> Option<usize> {
        self.dict.get(name_hash).map(|e| e.section_index as usize)
    }

    /// Return a copy of the image with all fixups applied (pointers become
    /// absolute file offsets).
    pub fn apply_fixups(&self) -> Vec<u8> {
        let mut out = self.data.to_vec();
        for f in &self.fixups {
            let src = self.sections[f.section as usize];
            let dst = self.sections[f.target_section as usize];
            let at = src.offset as usize + f.offset as usize;
            let value = dst.offset.wrapping_add(f.target_offset);
            out[at..at + 4].copy_from_slice(&value.to_le_bytes());
        }
        out
    }
}

#[derive(Debug, Clone)]
struct PendingSection {
    type_id: u32,
    align: u32,
    data: Vec<u8>,
}

/// Builder that serialises an RW4 image.
#[derive(Debug, Clone, Default)]
pub struct ArenaWriter {
    sections: Vec<PendingSection>,
    dict: Vec<DictEntry>,
    fixups: Vec<Fixup>,
}

impl ArenaWriter {
    /// New empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Add a section, returning its index.
    pub fn add_section(&mut self, ty: SectionType, data: Vec<u8>, align: u32) -> usize {
        self.sections.push(PendingSection {
            type_id: ty.id(),
            align,
            data,
        });
        self.sections.len() - 1
    }

    /// Add a dictionary entry.
    pub fn add_dict(&mut self, name_hash: u32, section_index: u32, user_data: u32) {
        self.dict.push(DictEntry {
            name_hash,
            section_index,
            user_data,
        });
    }

    /// Add a fixup.
    pub fn add_fixup(&mut self, f: Fixup) {
        self.fixups.push(f);
    }

    /// Serialise to bytes.
    pub fn finish(&self) -> Vec<u8> {
        let tables_end = HEADER_SIZE
            + self.dict.len() * DICT_ENTRY_SIZE
            + self.sections.len() * SECTION_ENTRY_SIZE
            + self.fixups.len() * FIXUP_ENTRY_SIZE;
        let mut offsets = Vec::with_capacity(self.sections.len());
        let mut cur = tables_end;
        for s in &self.sections {
            let a = (s.align as usize).max(1);
            cur = cur.div_ceil(a) * a;
            offsets.push(cur);
            cur += s.data.len();
        }
        let mut out = Vec::with_capacity(cur);
        out.extend_from_slice(&MAGIC);
        for v in [
            VERSION,
            self.sections.len() as u32,
            self.dict.len() as u32,
            self.fixups.len() as u32,
        ] {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for d in &self.dict {
            for v in [d.name_hash, d.section_index, d.user_data] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        for (s, off) in self.sections.iter().zip(offsets.iter()) {
            for v in [s.type_id, *off as u32, s.data.len() as u32, s.align] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        for f in &self.fixups {
            for v in [f.section, f.offset, f.target_section, f.target_offset] {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        for (s, off) in self.sections.iter().zip(offsets.iter()) {
            out.resize(*off, 0);
            out.extend_from_slice(&s.data);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<u8> {
        let mut w = ArenaWriter::new();
        let a = w.add_section(SectionType::VertexBuffer, vec![1, 2, 3, 4, 0, 0, 0, 0], 16);
        let b = w.add_section(SectionType::IndexBuffer, vec![9, 8, 7], 4);
        w.add_dict(0xAA, a as u32, 1);
        w.add_dict(0xBB, b as u32, 2);
        w.add_fixup(Fixup {
            section: a as u32,
            offset: 4,
            target_section: b as u32,
            target_offset: 1,
        });
        w.finish()
    }

    #[test]
    fn section_ids_round_trip() {
        for t in SectionType::ALL {
            assert_eq!(SectionType::from_id(t.id()), Some(t));
        }
        assert_eq!(SectionType::from_id(0), None);
    }

    #[test]
    fn section_ids_unique() {
        let mut ids: Vec<u32> = SectionType::ALL.iter().map(|t| t.id()).collect();
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 11);
    }

    #[test]
    fn parse_round_trip() {
        let bytes = sample();
        let r = ArenaReader::parse(&bytes).unwrap();
        assert_eq!(r.header().section_count, 2);
        assert_eq!(r.header().dict_count, 2);
        assert_eq!(r.sections().len(), 2);
        assert_eq!(r.section_data(1).unwrap(), &[9, 8, 7]);
        assert_eq!(r.sections()[0].offset % 16, 0);
    }

    #[test]
    fn find_and_lookup() {
        let bytes = sample();
        let r = ArenaReader::parse(&bytes).unwrap();
        assert_eq!(r.find_section(SectionType::IndexBuffer), Some(1));
        assert_eq!(r.find_section(SectionType::Mesh), None);
        assert_eq!(r.lookup_section(0xBB), Some(1));
        assert_eq!(r.lookup_section(0xCC), None);
        assert_eq!(r.sections_of(SectionType::VertexBuffer), vec![0]);
        assert_eq!(r.sections()[0].section_type(), Some(SectionType::VertexBuffer));
    }

    #[test]
    fn apply_fixups_patches_pointer() {
        let bytes = sample();
        let r = ArenaReader::parse(&bytes).unwrap();
        let patched = r.apply_fixups();
        let src = r.sections()[0].offset as usize + 4;
        let expect = r.sections()[1].offset + 1;
        let got = u32::from_le_bytes([
            patched[src],
            patched[src + 1],
            patched[src + 2],
            patched[src + 3],
        ]);
        assert_eq!(got, expect);
    }

    #[test]
    fn bad_magic() {
        let mut bytes = sample();
        bytes[0] = 0;
        assert_eq!(ArenaReader::parse(&bytes).unwrap_err(), Error::BadMagic);
    }

    #[test]
    fn truncated_header() {
        assert!(matches!(
            ArenaReader::parse(&[1, 2, 3]),
            Err(Error::Truncated { .. })
        ));
        assert!(matches!(
            ArenaReader::parse(&[]),
            Err(Error::Truncated { .. })
        ));
    }

    #[test]
    fn truncated_body() {
        let bytes = sample();
        let cut = &bytes[..bytes.len() - 1];
        assert!(matches!(
            ArenaReader::parse(cut),
            Err(Error::Truncated { .. })
        ));
    }

    #[test]
    fn bad_version() {
        let mut bytes = sample();
        bytes[4] = 0x77;
        assert!(matches!(
            ArenaReader::parse(&bytes),
            Err(Error::Invalid(_))
        ));
    }

    #[test]
    fn huge_counts_rejected() {
        let mut bytes = sample();
        bytes[8..12].copy_from_slice(&u32::MAX.to_le_bytes());
        assert!(ArenaReader::parse(&bytes).is_err());
    }

    #[test]
    fn duplicate_dict_rejected() {
        let mut w = ArenaWriter::new();
        let a = w.add_section(SectionType::Mesh, vec![0; 4], 4);
        w.add_dict(1, a as u32, 0);
        w.add_dict(1, a as u32, 0);
        assert!(ArenaReader::parse(&w.finish()).is_err());
    }

    #[test]
    fn dict_bad_section_rejected() {
        let mut w = ArenaWriter::new();
        w.add_section(SectionType::Mesh, vec![0; 4], 4);
        w.add_dict(1, 5, 0);
        assert!(matches!(
            ArenaReader::parse(&w.finish()),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn fixup_out_of_section_rejected() {
        let mut w = ArenaWriter::new();
        let a = w.add_section(SectionType::Mesh, vec![0; 4], 4);
        w.add_fixup(Fixup {
            section: a as u32,
            offset: 2,
            target_section: a as u32,
            target_offset: 0,
        });
        assert!(ArenaReader::parse(&w.finish()).is_err());
    }

    #[test]
    fn section_data_out_of_range() {
        let bytes = sample();
        let r = ArenaReader::parse(&bytes).unwrap();
        assert!(matches!(
            r.section_data(9),
            Err(Error::IndexOutOfRange { .. })
        ));
    }

    #[test]
    fn empty_arena_parses() {
        let bytes = ArenaWriter::new().finish();
        assert_eq!(bytes.len(), HEADER_SIZE);
        let r = ArenaReader::parse(&bytes).unwrap();
        assert!(r.dict().is_empty());
        assert!(r.sections().is_empty());
        assert!(r.fixups().is_empty());
    }

    #[test]
    fn dict_ordering_and_insert() {
        let mut d = ArenaDict::new();
        let e = |h| DictEntry {
            name_hash: h,
            section_index: 0,
            user_data: 0,
        };
        assert!(d.insert(e(5)));
        assert!(d.insert(e(1)));
        assert!(!d.insert(e(5)));
        let hs: Vec<u32> = d.iter().map(|x| x.name_hash).collect();
        assert_eq!(hs, vec![1, 5]);
        assert_eq!(d.len(), 2);
    }

    #[test]
    fn misaligned_section_rejected() {
        let mut bytes = sample();
        // Section 1 alignment field lives at tables: header + 2 dict + sec1 entry + 12.
        let pos = HEADER_SIZE + 2 * DICT_ENTRY_SIZE + SECTION_ENTRY_SIZE + 12;
        bytes[pos..pos + 4].copy_from_slice(&3u32.to_le_bytes());
        assert!(ArenaReader::parse(&bytes).is_err());
    }
}
