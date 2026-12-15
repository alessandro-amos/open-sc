//! SoundBank (`.bnk`) section reader.

use crate::hirc::{HircObject, parse_hirc};
use crate::{Error, Result};
use std::collections::BTreeMap;

/// Bank header tag.
pub const TAG_BKHD: [u8; 4] = *b"BKHD";
/// Media index tag.
pub const TAG_DIDX: [u8; 4] = *b"DIDX";
/// Media data tag.
pub const TAG_DATA: [u8; 4] = *b"DATA";
/// Object hierarchy tag.
pub const TAG_HIRC: [u8; 4] = *b"HIRC";
/// String table tag.
pub const TAG_STID: [u8; 4] = *b"STID";
/// Environment settings tag.
pub const TAG_ENVS: [u8; 4] = *b"ENVS";

/// Oldest supported bank version.
pub const MIN_VERSION: u32 = 72;
/// Newest supported bank version.
pub const MAX_VERSION: u32 = 88;

pub(crate) fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_le_bytes());
}

/// Bounds-checked little-endian cursor.
#[derive(Debug, Clone)]
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Creates a reader at offset 0.
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Current offset.
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Bytes left.
    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Takes `n` bytes.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or(Error::Invalid("length overflow"))?;
        if end > self.buf.len() {
            return Err(Error::Truncated { needed: end, available: self.buf.len() });
        }
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    /// Skips `n` bytes.
    pub fn skip(&mut self, n: usize) -> Result<()> {
        self.bytes(n).map(|_| ())
    }

    /// Reads a `u8`.
    pub fn read_u8(&mut self) -> Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    /// Reads a little-endian `u16`.
    pub fn read_u16(&mut self) -> Result<u16> {
        let b = self.bytes(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    /// Reads a little-endian `u32`.
    pub fn read_u32(&mut self) -> Result<u32> {
        let b = self.bytes(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Reads a little-endian `f32`.
    pub fn read_f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32()?))
    }

    /// Takes everything that is left.
    pub fn rest(&mut self) -> &'a [u8] {
        let s = &self.buf[self.pos..];
        self.pos = self.buf.len();
        s
    }
}

/// A located section (payload offset/length within the file).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// Four-character tag.
    pub tag: [u8; 4],
    /// Payload offset.
    pub offset: usize,
    /// Payload length.
    pub len: usize,
}

/// Splits a bank file into sections.
pub fn read_sections(data: &[u8]) -> Result<Vec<Section>> {
    let mut r = Reader::new(data);
    let mut out = Vec::new();
    while r.remaining() > 0 {
        let t = r.bytes(4)?;
        let tag = [t[0], t[1], t[2], t[3]];
        let len = r.read_u32()? as usize;
        let offset = r.pos();
        r.skip(len)?;
        out.push(Section { tag, offset, len });
    }
    Ok(out)
}

/// Parsed `BKHD` contents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BankHeader {
    /// Bank format version.
    pub version: u32,
    /// Bank id.
    pub bank_id: u32,
    /// Language id (0 if absent).
    pub language_id: u32,
}

fn parse_header(p: &[u8]) -> Result<BankHeader> {
    let mut r = Reader::new(p);
    let version = r.read_u32()?;
    if !(MIN_VERSION..=MAX_VERSION).contains(&version) {
        return Err(Error::UnsupportedVersion(version));
    }
    let bank_id = r.read_u32()?;
    let language_id = if r.remaining() >= 4 { r.read_u32()? } else { 0 };
    Ok(BankHeader { version, bank_id, language_id })
}

/// One `DIDX` entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaEntry {
    /// Media (source) id.
    pub id: u32,
    /// Offset within the `DATA` blob.
    pub offset: u32,
    /// Size in bytes.
    pub size: u32,
}

/// A fully parsed bank.
#[derive(Debug, Clone, PartialEq)]
pub struct Bank {
    /// Header.
    pub header: BankHeader,
    /// Media index.
    pub media: Vec<MediaEntry>,
    /// Embedded media blob.
    pub data: Vec<u8>,
    /// Hierarchy objects.
    pub objects: Vec<HircObject>,
    /// String table (id → name).
    pub strings: BTreeMap<u32, String>,
    /// Whether an `ENVS` section was present.
    pub has_envs: bool,
}

impl Bank {
    /// Parses a bank from bytes.
    pub fn parse(data: &[u8]) -> Result<Self> {
        let sections = read_sections(data)?;
        let mut header = None;
        let mut didx: &[u8] = &[];
        let mut blob: &[u8] = &[];
        let mut hirc: &[u8] = &[];
        let mut stid: Option<&[u8]> = None;
        let mut has_envs = false;
        for s in &sections {
            let p = &data[s.offset..s.offset + s.len];
            match &s.tag {
                b"BKHD" => header = Some(parse_header(p)?),
                b"DIDX" => didx = p,
                b"DATA" => blob = p,
                b"HIRC" => hirc = p,
                b"STID" => stid = Some(p),
                b"ENVS" => has_envs = true,
                _ => {}
            }
        }
        let header = header.ok_or(Error::MissingSection("BKHD"))?;
        if !didx.len().is_multiple_of(12) {
            return Err(Error::Invalid("DIDX size not multiple of 12"));
        }
        let mut media = Vec::new();
        let mut r = Reader::new(didx);
        while r.remaining() > 0 {
            let e = MediaEntry { id: r.read_u32()?, offset: r.read_u32()?, size: r.read_u32()? };
            let end = u64::from(e.offset) + u64::from(e.size);
            if end > blob.len() as u64 {
                return Err(Error::Invalid("media entry outside DATA"));
            }
            media.push(e);
        }
        let objects = if hirc.is_empty() { Vec::new() } else { parse_hirc(hirc)? };
        let mut strings = BTreeMap::new();
        if let Some(p) = stid {
            let mut r = Reader::new(p);
            let _kind = r.read_u32()?;
            let count = r.read_u32()?;
            for _ in 0..count {
                let id = r.read_u32()?;
                let n = usize::from(r.read_u8()?);
                let s = String::from_utf8(r.bytes(n)?.to_vec())
                    .map_err(|_| Error::Invalid("STID not utf-8"))?;
                strings.insert(id, s);
            }
        }
        Ok(Self { header, media, data: blob.to_vec(), objects, strings, has_envs })
    }

    /// Looks up a media entry.
    pub fn media_entry(&self, id: u32) -> Option<&MediaEntry> {
        self.media.iter().find(|m| m.id == id)
    }

    /// Returns the embedded bytes of media `id`.
    pub fn media_slice(&self, id: u32) -> Result<&[u8]> {
        let e = self.media_entry(id).ok_or(Error::NotFound(id))?;
        let start = e.offset as usize;
        self.data
            .get(start..start + e.size as usize)
            .ok_or(Error::Invalid("media entry outside DATA"))
    }
}

/// Builds bank files (useful for tooling and tests).
#[derive(Debug, Clone, Default)]
pub struct BankBuilder {
    version: u32,
    bank_id: u32,
    media: Vec<(u32, Vec<u8>)>,
    objects: Vec<(u8, u32, Vec<u8>)>,
    strings: Vec<(u32, String)>,
}

fn chunk(out: &mut Vec<u8>, tag: &[u8; 4], payload: &[u8]) {
    out.extend_from_slice(tag);
    put32(out, payload.len() as u32);
    out.extend_from_slice(payload);
}

impl BankBuilder {
    /// Creates a builder.
    pub fn new(version: u32, bank_id: u32) -> Self {
        Self { version, bank_id, ..Self::default() }
    }

    /// Adds an embedded media blob.
    pub fn add_media(&mut self, id: u32, bytes: Vec<u8>) -> &mut Self {
        self.media.push((id, bytes));
        self
    }

    /// Adds a raw HIRC object.
    pub fn add_object(&mut self, type_id: u8, id: u32, body: Vec<u8>) -> &mut Self {
        self.objects.push((type_id, id, body));
        self
    }

    /// Adds a string-table entry.
    pub fn add_string(&mut self, id: u32, name: &str) -> &mut Self {
        self.strings.push((id, name.to_string()));
        self
    }

    /// Serialises the bank.
    pub fn build(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut h = Vec::new();
        put32(&mut h, self.version);
        put32(&mut h, self.bank_id);
        put32(&mut h, 0);
        chunk(&mut out, &TAG_BKHD, &h);
        if !self.media.is_empty() {
            let mut idx = Vec::new();
            let mut blob = Vec::new();
            for (id, b) in &self.media {
                put32(&mut idx, *id);
                put32(&mut idx, blob.len() as u32);
                put32(&mut idx, b.len() as u32);
                blob.extend_from_slice(b);
            }
            chunk(&mut out, &TAG_DIDX, &idx);
            chunk(&mut out, &TAG_DATA, &blob);
        }
        if !self.objects.is_empty() {
            let mut p = Vec::new();
            put32(&mut p, self.objects.len() as u32);
            for (t, id, body) in &self.objects {
                p.push(*t);
                put32(&mut p, body.len() as u32 + 4);
                put32(&mut p, *id);
                p.extend_from_slice(body);
            }
            chunk(&mut out, &TAG_HIRC, &p);
        }
        if !self.strings.is_empty() {
            let mut p = Vec::new();
            put32(&mut p, 1);
            put32(&mut p, self.strings.len() as u32);
            for (id, s) in &self.strings {
                put32(&mut p, *id);
                p.push(s.len() as u8);
                p.extend_from_slice(s.as_bytes());
            }
            chunk(&mut out, &TAG_STID, &p);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_basics() {
        let mut r = Reader::new(&[1, 2, 3, 4, 5, 6, 7]);
        assert_eq!(r.read_u8().unwrap(), 1);
        assert_eq!(r.read_u16().unwrap(), 0x0302);
        assert_eq!(r.pos(), 3);
        assert_eq!(r.read_u32().unwrap(), 0x0706_0504);
        assert_eq!(r.remaining(), 0);
    }

    #[test]
    fn reader_truncated() {
        let mut r = Reader::new(&[1, 2]);
        assert_eq!(r.read_u32(), Err(Error::Truncated { needed: 4, available: 2 }));
        assert_eq!(r.pos(), 0);
    }

    #[test]
    fn reader_overflow() {
        let mut r = Reader::new(&[1]);
        r.read_u8().unwrap();
        assert!(r.bytes(usize::MAX).is_err());
    }

    #[test]
    fn reader_f32_and_rest() {
        let b = 1.5f32.to_le_bytes();
        let mut r = Reader::new(&b);
        assert_eq!(r.read_f32().unwrap(), 1.5);
        assert!(r.rest().is_empty());
        let mut r = Reader::new(&[9, 8]);
        r.skip(1).unwrap();
        assert_eq!(r.rest(), &[8]);
    }

    #[test]
    fn sections_split() {
        let mut v = Vec::new();
        chunk(&mut v, b"AAAA", &[1, 2]);
        chunk(&mut v, b"BBBB", &[]);
        let s = read_sections(&v).unwrap();
        assert_eq!(s.len(), 2);
        assert_eq!(s[0], Section { tag: *b"AAAA", offset: 8, len: 2 });
        assert_eq!(s[1].len, 0);
    }

    #[test]
    fn sections_truncated() {
        let mut v = Vec::new();
        chunk(&mut v, b"AAAA", &[1, 2, 3]);
        v.pop();
        assert!(matches!(read_sections(&v), Err(Error::Truncated { .. })));
        assert!(read_sections(&[1, 2, 3]).is_err());
    }

    #[test]
    fn sections_empty() {
        assert!(read_sections(&[]).unwrap().is_empty());
    }

    #[test]
    fn missing_bkhd() {
        assert_eq!(Bank::parse(&[]), Err(Error::MissingSection("BKHD")));
    }

    #[test]
    fn version_checks() {
        for v in [71, 89, 0] {
            let b = BankBuilder::new(v, 1).build();
            assert_eq!(Bank::parse(&b), Err(Error::UnsupportedVersion(v)));
        }
        for v in [72, 88] {
            assert!(Bank::parse(&BankBuilder::new(v, 1).build()).is_ok());
        }
    }

    #[test]
    fn header_without_language() {
        let mut v = Vec::new();
        let mut h = Vec::new();
        put32(&mut h, 72);
        put32(&mut h, 5);
        chunk(&mut v, &TAG_BKHD, &h);
        let b = Bank::parse(&v).unwrap();
        assert_eq!(b.header, BankHeader { version: 72, bank_id: 5, language_id: 0 });
    }

    #[test]
    fn round_trip_media() {
        let mut bb = BankBuilder::new(72, 7);
        bb.add_media(1, vec![1, 2, 3]).add_media(2, vec![9; 5]);
        let b = Bank::parse(&bb.build()).unwrap();
        assert_eq!(b.header.bank_id, 7);
        assert_eq!(b.media.len(), 2);
        assert_eq!(b.media_slice(1).unwrap(), &[1, 2, 3]);
        assert_eq!(b.media_slice(2).unwrap(), &[9; 5]);
        assert_eq!(b.media_entry(2).unwrap().offset, 3);
    }

    #[test]
    fn media_not_found() {
        let b = Bank::parse(&BankBuilder::new(72, 1).build()).unwrap();
        assert_eq!(b.media_slice(4), Err(Error::NotFound(4)));
    }

    #[test]
    fn didx_bad_size() {
        let mut v = BankBuilder::new(72, 1).build();
        chunk(&mut v, &TAG_DIDX, &[0; 5]);
        assert!(matches!(Bank::parse(&v), Err(Error::Invalid(_))));
    }

    #[test]
    fn didx_outside_data() {
        let mut v = BankBuilder::new(72, 1).build();
        let mut idx = Vec::new();
        put32(&mut idx, 1);
        put32(&mut idx, 0);
        put32(&mut idx, 10);
        chunk(&mut v, &TAG_DIDX, &idx);
        chunk(&mut v, &TAG_DATA, &[0; 4]);
        assert!(matches!(Bank::parse(&v), Err(Error::Invalid(_))));
    }

    #[test]
    fn strings_round_trip() {
        let mut bb = BankBuilder::new(88, 1);
        bb.add_string(3, "Init").add_string(4, "Music");
        let b = Bank::parse(&bb.build()).unwrap();
        assert_eq!(b.strings.get(&3).map(String::as_str), Some("Init"));
        assert_eq!(b.strings.len(), 2);
    }

    #[test]
    fn stid_bad_utf8() {
        let mut v = BankBuilder::new(72, 1).build();
        let mut p = Vec::new();
        put32(&mut p, 1);
        put32(&mut p, 1);
        put32(&mut p, 1);
        p.push(1);
        p.push(0xFF);
        chunk(&mut v, &TAG_STID, &p);
        assert!(Bank::parse(&v).is_err());
    }

    #[test]
    fn envs_flag_and_unknown_sections() {
        let mut v = BankBuilder::new(72, 1).build();
        chunk(&mut v, &TAG_ENVS, &[0; 4]);
        chunk(&mut v, b"ZZZZ", &[1]);
        let b = Bank::parse(&v).unwrap();
        assert!(b.has_envs);
        assert!(b.objects.is_empty());
    }

    #[test]
    fn hirc_objects_parsed() {
        let mut bb = BankBuilder::new(72, 1);
        bb.add_object(4, 10, crate::hirc::encode_event(&[1, 2]));
        let b = Bank::parse(&bb.build()).unwrap();
        assert_eq!(b.objects.len(), 1);
        assert_eq!(b.objects[0].id, 10);
    }
}
