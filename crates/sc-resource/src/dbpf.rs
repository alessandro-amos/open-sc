//! DBPF 2.0 / 3.0 package reader and writer.

use crate::{Error, Result};
use sc_kernel::ResourceKey;
use std::collections::BTreeMap;

/// Size of the DBPF header in bytes.
pub const HEADER_SIZE: usize = 96;
/// Compression tag: RefPack.
pub const COMPRESSION_REFPACK: u16 = 0xFFFF;
/// Compression tag: zlib.
pub const COMPRESSION_ZLIB: u16 = 0x5A42;
/// Compression tag: none.
pub const COMPRESSION_NONE: u16 = 0;

fn rd32(data: &[u8], off: usize) -> Result<u32> {
    let end = off.checked_add(4).ok_or(Error::Truncated)?;
    let b = data.get(off..end).ok_or(Error::Truncated)?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn rd16(data: &[u8], off: usize) -> Result<u16> {
    let end = off.checked_add(2).ok_or(Error::Truncated)?;
    let b = data.get(off..end).ok_or(Error::Truncated)?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn put32(buf: &mut [u8], off: usize, v: u32) {
    buf[off..off + 4].copy_from_slice(&v.to_le_bytes());
}

/// Parsed DBPF header fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbpfHeader {
    /// Major version (2 or 3).
    pub major: u32,
    /// Minor version.
    pub minor: u32,
    /// Index major version.
    pub index_major: u32,
    /// Index minor version.
    pub index_minor: u32,
    /// Number of index entries.
    pub entry_count: u32,
    /// Absolute index offset.
    pub index_offset: u32,
    /// Index size in bytes.
    pub index_size: u32,
}

/// One entry of the package index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DbpfEntry {
    /// Type ID.
    pub type_id: u32,
    /// Group ID.
    pub group: u32,
    /// High 32 bits of the instance ID.
    pub instance_hi: u32,
    /// Low 32 bits of the instance ID.
    pub instance_lo: u32,
    /// Absolute data offset.
    pub offset: u32,
    /// Stored (possibly compressed) size.
    pub size: u32,
    /// Uncompressed size.
    pub mem_size: u32,
    /// Compression tag.
    pub compression: u16,
}

impl DbpfEntry {
    /// Resource key of this entry (low instance word).
    pub fn key(&self) -> ResourceKey {
        ResourceKey::new(self.instance_lo, self.type_id, self.group)
    }

    /// Whether the payload is stored compressed.
    pub fn is_compressed(&self) -> bool {
        self.compression != COMPRESSION_NONE
    }
}

/// A parsed, in-memory DBPF package.
#[derive(Debug, Clone)]
pub struct DbpfPackage {
    data: Vec<u8>,
    header: DbpfHeader,
    entries: Vec<DbpfEntry>,
    lookup: BTreeMap<(u32, u32, u32), usize>,
}

impl DbpfPackage {
    /// Parses a package from raw bytes.
    ///
    /// Version 3 uses the full index (type/group/instance_hi constants,
    /// memory size, compression tag). Version 2 entries carry
    /// `type, group, instance, offset, size` and are always uncompressed.
    pub fn parse(data: Vec<u8>) -> Result<Self> {
        if data.len() < HEADER_SIZE {
            return Err(Error::Truncated);
        }
        if &data[0..4] != b"DBPF" {
            return Err(Error::BadMagic);
        }
        let major = rd32(&data, 4)?;
        let minor = rd32(&data, 8)?;
        let (count, index_offset, index_size, index_minor) = match major {
            3 => (
                rd32(&data, 36)?,
                rd32(&data, 64)?,
                rd32(&data, 44)?,
                rd32(&data, 60)?,
            ),
            2 => (rd32(&data, 36)?, rd32(&data, 40)?, rd32(&data, 44)?, 0),
            _ => return Err(Error::UnsupportedVersion(major, minor)),
        };
        let header = DbpfHeader {
            major,
            minor,
            index_major: rd32(&data, 32)?,
            index_minor,
            entry_count: count,
            index_offset,
            index_size,
        };
        let entries = if count == 0 {
            Vec::new()
        } else {
            Self::parse_index(&data, &header)?
        };
        let mut lookup = BTreeMap::new();
        for (i, e) in entries.iter().enumerate() {
            lookup.entry((e.group, e.type_id, e.instance_lo)).or_insert(i);
        }
        Ok(Self { data, header, entries, lookup })
    }

    fn parse_index(data: &[u8], h: &DbpfHeader) -> Result<Vec<DbpfEntry>> {
        let mut pos = h.index_offset as usize;
        let flags = rd32(data, pos)?;
        pos += 4;
        if flags & !7 != 0 {
            return Err(Error::BadIndex("unknown index flags"));
        }
        let v3 = h.major == 3;
        let mut consts = [0u32; 3];
        let mut is_const = [false; 3];
        for (i, c) in consts.iter_mut().enumerate() {
            if flags & (1 << i) != 0 {
                if !v3 && i == 2 {
                    return Err(Error::BadIndex("instance_hi constant in v2"));
                }
                is_const[i] = true;
                *c = rd32(data, pos)?;
                pos += 4;
            }
        }
        let count = h.entry_count as usize;
        // Sanity bound: every entry needs at least 12 bytes.
        let avail = data.len().saturating_sub(pos);
        if count > avail / 12 + 1 {
            return Err(Error::BadIndex("entry count exceeds data"));
        }
        let mut out = Vec::with_capacity(count);
        for _ in 0..count {
            let mut vals = consts;
            for i in 0..3 {
                if is_const[i] || (!v3 && i == 2) {
                    continue;
                }
                vals[i] = rd32(data, pos)?;
                pos += 4;
            }
            let lo = rd32(data, pos)?;
            let offset = rd32(data, pos + 4)?;
            let raw_size = rd32(data, pos + 8)?;
            pos += 12;
            let (size, mem_size, compression) = if v3 {
                let mem = rd32(data, pos)?;
                let comp = rd16(data, pos + 4)?;
                pos += 8;
                (raw_size & 0x7FFF_FFFF, mem, comp)
            } else {
                (raw_size, raw_size, COMPRESSION_NONE)
            };
            out.push(DbpfEntry {
                type_id: vals[0],
                group: vals[1],
                instance_hi: vals[2],
                instance_lo: lo,
                offset,
                size,
                mem_size,
                compression,
            });
        }
        Ok(out)
    }

    /// The parsed header.
    pub fn header(&self) -> &DbpfHeader {
        &self.header
    }

    /// All index entries in file order.
    pub fn entries(&self) -> &[DbpfEntry] {
        &self.entries
    }

    /// Number of entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the package has no entries.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Finds the entry for a key (first match wins).
    pub fn find(&self, key: &ResourceKey) -> Option<&DbpfEntry> {
        self.find_tuple((key.group, key.type_id, key.instance))
    }

    pub(crate) fn find_tuple(&self, k: (u32, u32, u32)) -> Option<&DbpfEntry> {
        self.lookup.get(&k).map(|&i| &self.entries[i])
    }

    /// Reads and decompresses the payload of an entry.
    pub fn read_entry(&self, e: &DbpfEntry) -> Result<Vec<u8>> {
        let start = e.offset as usize;
        let end = start.checked_add(e.size as usize).ok_or(Error::Truncated)?;
        let raw = self.data.get(start..end).ok_or(Error::Truncated)?;
        match e.compression {
            COMPRESSION_NONE => Ok(raw.to_vec()),
            COMPRESSION_REFPACK => {
                let out = sc_refpack::inflate(raw).map_err(|_| Error::Decompress("refpack"))?;
                if out.len() != e.mem_size as usize {
                    return Err(Error::Decompress("size mismatch"));
                }
                Ok(out)
            }
            other => Err(Error::UnsupportedCompression(other)),
        }
    }

    /// Reads a resource by key.
    pub fn read(&self, key: &ResourceKey) -> Result<Vec<u8>> {
        match self.find(key) {
            Some(e) => self.read_entry(e),
            None => Err(Error::NotFound(key.group, key.type_id, key.instance)),
        }
    }
}

struct PendingEntry {
    key: (u32, u32, u32),
    instance_hi: u32,
    compression: u16,
    mem_size: u32,
    data: Vec<u8>,
}

/// Builder that serialises a DBPF 3.0 package.
#[derive(Default)]
pub struct DbpfWriter {
    pending: Vec<PendingEntry>,
}

impl DbpfWriter {
    /// Creates an empty writer.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of queued resources.
    pub fn len(&self) -> usize {
        self.pending.len()
    }

    /// Whether nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }

    /// Adds an uncompressed resource.
    pub fn add(&mut self, key: &ResourceKey, data: &[u8]) -> &mut Self {
        self.add_raw(key, 0, COMPRESSION_NONE, data.len() as u32, data.to_vec())
    }

    /// Adds a pre-encoded payload with explicit compression metadata.
    pub fn add_raw(
        &mut self,
        key: &ResourceKey,
        instance_hi: u32,
        compression: u16,
        mem_size: u32,
        data: Vec<u8>,
    ) -> &mut Self {
        self.pending.push(PendingEntry {
            key: (key.group, key.type_id, key.instance),
            instance_hi,
            compression,
            mem_size,
            data,
        });
        self
    }

    /// Serialises the package.
    pub fn build(&self) -> Vec<u8> {
        let mut out = vec![0u8; HEADER_SIZE];
        let mut offsets = Vec::with_capacity(self.pending.len());
        for p in &self.pending {
            offsets.push(out.len() as u32);
            out.extend_from_slice(&p.data);
        }
        let index_offset = out.len();
        let mut flags = 0u32;
        let mut consts: Vec<u32> = Vec::new();
        if let Some(first) = self.pending.first() {
            let getters: [fn(&PendingEntry) -> u32; 3] =
                [|p| p.key.1, |p| p.key.0, |p| p.instance_hi];
            for (i, g) in getters.iter().enumerate() {
                let v = g(first);
                if self.pending.iter().all(|p| g(p) == v) {
                    flags |= 1 << i;
                    consts.push(v);
                }
            }
        }
        out.extend_from_slice(&flags.to_le_bytes());
        for c in &consts {
            out.extend_from_slice(&c.to_le_bytes());
        }
        for (p, off) in self.pending.iter().zip(offsets) {
            if flags & 1 == 0 {
                out.extend_from_slice(&p.key.1.to_le_bytes());
            }
            if flags & 2 == 0 {
                out.extend_from_slice(&p.key.0.to_le_bytes());
            }
            if flags & 4 == 0 {
                out.extend_from_slice(&p.instance_hi.to_le_bytes());
            }
            out.extend_from_slice(&p.key.2.to_le_bytes());
            out.extend_from_slice(&off.to_le_bytes());
            out.extend_from_slice(&((p.data.len() as u32) | 0x8000_0000).to_le_bytes());
            out.extend_from_slice(&p.mem_size.to_le_bytes());
            out.extend_from_slice(&p.compression.to_le_bytes());
            out.extend_from_slice(&1u16.to_le_bytes());
        }
        let index_size = (out.len() - index_offset) as u32;
        out[0..4].copy_from_slice(b"DBPF");
        put32(&mut out, 4, 3);
        put32(&mut out, 8, 0);
        put32(&mut out, 32, 7);
        put32(&mut out, 36, self.pending.len() as u32);
        put32(&mut out, 44, index_size);
        put32(&mut out, 60, 0);
        put32(&mut out, 64, index_offset as u32);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(i: u32, t: u32, g: u32) -> ResourceKey {
        ResourceKey::new(i, t, g)
    }

    #[test]
    fn empty_roundtrip() {
        let bytes = DbpfWriter::new().build();
        assert_eq!(bytes.len() % 4, 0);
        let p = DbpfPackage::parse(bytes).unwrap();
        assert!(p.is_empty());
        assert_eq!(p.header().major, 3);
    }

    #[test]
    fn single_roundtrip() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"hello");
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert_eq!(p.len(), 1);
        assert_eq!(p.read(&k(1, 2, 3)).unwrap(), b"hello");
    }

    #[test]
    fn multi_roundtrip_varied() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 10, 100), b"a");
        w.add(&k(2, 20, 200), b"bb");
        w.add(&k(3, 10, 100), b"");
        assert_eq!(w.len(), 3);
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert_eq!(p.read(&k(2, 20, 200)).unwrap(), b"bb");
        assert_eq!(p.read(&k(3, 10, 100)).unwrap(), b"");
        assert_eq!(p.read(&k(1, 10, 100)).unwrap(), b"a");
    }

    #[test]
    fn constant_flags_all_same() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 5, 6), b"x");
        w.add(&k(2, 5, 6), b"y");
        let bytes = w.build();
        let p = DbpfPackage::parse(bytes.clone()).unwrap();
        let flags = rd32(&bytes, p.header().index_offset as usize).unwrap();
        assert_eq!(flags, 7);
        assert_eq!(p.entries()[1].type_id, 5);
        assert_eq!(p.entries()[1].group, 6);
    }

    #[test]
    fn flags_mixed() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 5, 6), b"x");
        w.add(&k(2, 7, 6), b"y");
        let bytes = w.build();
        let p = DbpfPackage::parse(bytes.clone()).unwrap();
        let flags = rd32(&bytes, p.header().index_offset as usize).unwrap();
        assert_eq!(flags, 6);
        assert_eq!(p.entries()[1].type_id, 7);
    }

    #[test]
    fn instance_hi_preserved() {
        let mut w = DbpfWriter::new();
        w.add_raw(&k(1, 2, 3), 0xAABB, 0, 1, vec![9]);
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert_eq!(p.entries()[0].instance_hi, 0xAABB);
    }

    #[test]
    fn bad_magic() {
        let mut b = DbpfWriter::new().build();
        b[0] = b'X';
        assert_eq!(DbpfPackage::parse(b).unwrap_err(), Error::BadMagic);
    }

    #[test]
    fn too_short() {
        assert_eq!(DbpfPackage::parse(vec![0; 10]).unwrap_err(), Error::Truncated);
        assert_eq!(DbpfPackage::parse(Vec::new()).unwrap_err(), Error::Truncated);
    }

    #[test]
    fn bad_version() {
        let mut b = DbpfWriter::new().build();
        put32(&mut b, 4, 9);
        assert_eq!(
            DbpfPackage::parse(b).unwrap_err(),
            Error::UnsupportedVersion(9, 0)
        );
    }

    #[test]
    fn truncated_index() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"hello");
        let mut b = w.build();
        b.truncate(b.len() - 4);
        assert!(DbpfPackage::parse(b).is_err());
    }

    #[test]
    fn huge_count_rejected() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"hello");
        let mut b = w.build();
        put32(&mut b, 36, u32::MAX);
        assert!(matches!(DbpfPackage::parse(b), Err(Error::BadIndex(_))));
    }

    #[test]
    fn bad_flags_rejected() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"hello");
        let mut b = w.build();
        let off = rd32(&b, 64).unwrap() as usize;
        put32(&mut b, off, 0x80);
        assert!(matches!(DbpfPackage::parse(b), Err(Error::BadIndex(_))));
    }

    #[test]
    fn missing_key() {
        let p = DbpfPackage::parse(DbpfWriter::new().build()).unwrap();
        assert_eq!(p.read(&k(1, 2, 3)).unwrap_err(), Error::NotFound(3, 2, 1));
        assert!(p.find(&k(1, 2, 3)).is_none());
    }

    #[test]
    fn zlib_unsupported() {
        let mut w = DbpfWriter::new();
        w.add_raw(&k(1, 2, 3), 0, COMPRESSION_ZLIB, 4, vec![1, 2, 3]);
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert_eq!(
            p.read(&k(1, 2, 3)).unwrap_err(),
            Error::UnsupportedCompression(COMPRESSION_ZLIB)
        );
        assert!(p.entries()[0].is_compressed());
    }

    #[test]
    fn unknown_compression() {
        let mut w = DbpfWriter::new();
        w.add_raw(&k(1, 2, 3), 0, 0x1234, 4, vec![1]);
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert!(matches!(
            p.read(&k(1, 2, 3)),
            Err(Error::UnsupportedCompression(0x1234))
        ));
    }

    #[test]
    fn bad_refpack_errors() {
        let mut w = DbpfWriter::new();
        w.add_raw(&k(1, 2, 3), 0, COMPRESSION_REFPACK, 4, vec![1]);
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert!(p.read(&k(1, 2, 3)).is_err());
    }

    #[test]
    fn entry_out_of_bounds() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"abc");
        let p = DbpfPackage::parse(w.build()).unwrap();
        let mut e = p.entries()[0];
        e.offset = u32::MAX;
        assert_eq!(p.read_entry(&e).unwrap_err(), Error::Truncated);
    }

    #[test]
    fn duplicate_first_wins() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"first");
        w.add(&k(1, 2, 3), b"second");
        let p = DbpfPackage::parse(w.build()).unwrap();
        assert_eq!(p.read(&k(1, 2, 3)).unwrap(), b"first");
        assert_eq!(p.len(), 2);
    }

    #[test]
    fn entry_key_roundtrip() {
        let mut w = DbpfWriter::new();
        w.add(&k(11, 22, 33), b"z");
        let p = DbpfPackage::parse(w.build()).unwrap();
        let key = p.entries()[0].key();
        assert_eq!((key.instance, key.type_id, key.group), (11, 22, 33));
    }

    #[test]
    fn v2_parse() {
        let mut b = vec![0u8; HEADER_SIZE];
        b[0..4].copy_from_slice(b"DBPF");
        put32(&mut b, 4, 2);
        let data_off = b.len() as u32;
        b.extend_from_slice(b"hi");
        let idx = b.len() as u32;
        for v in [0u32, 7, 8, 9, data_off, 2] {
            b.extend_from_slice(&v.to_le_bytes());
        }
        put32(&mut b, 36, 1);
        put32(&mut b, 40, idx);
        put32(&mut b, 44, 24);
        let p = DbpfPackage::parse(b).unwrap();
        assert_eq!(p.read(&k(9, 7, 8)).unwrap(), b"hi");
    }

    #[test]
    fn header_fields() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"abcd");
        let p = DbpfPackage::parse(w.build()).unwrap();
        let h = p.header();
        assert_eq!(h.index_major, 7);
        assert_eq!(h.entry_count, 1);
        assert_eq!(h.index_offset as usize, HEADER_SIZE + 4);
    }

    #[test]
    fn writer_empty_flags() {
        let w = DbpfWriter::new();
        assert!(w.is_empty());
    }
}
