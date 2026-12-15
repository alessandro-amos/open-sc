//! Bank registry and event → media resolution.

use crate::bnk::Bank;
use crate::hirc::{ACTION_PLAY, HircBody, HircObject, SoundSfx, StreamType};
use crate::{Error, Result};
use sc_kernel::CharCase;
use sc_kernel::hash::{FNV1_32_INIT, fnv1_str8};
use std::collections::BTreeMap;

/// Maximum hierarchy depth before traversal aborts.
pub const MAX_DEPTH: usize = 32;

/// Hashes a Wwise name (case-insensitive FNV-1) to an id.
pub fn id_from_name(name: &str) -> u32 {
    fnv1_str8(name.as_bytes(), FNV1_32_INIT, CharCase::Lower)
}

/// Where media bytes live.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaLocation {
    /// Embedded in a loaded bank's `DATA` blob.
    Embedded {
        /// Owning bank.
        bank_id: u32,
        /// Offset in the blob.
        offset: u32,
        /// Length.
        size: u32,
    },
    /// External `.wem` stream.
    Streamed {
        /// Whether a prefetched head exists in a bank.
        prefetch: bool,
    },
}

/// A resolved media reference.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaRef {
    /// Source id.
    pub source_id: u32,
    /// Location.
    pub location: MediaLocation,
}

/// Set of loaded banks with a global object index.
#[derive(Debug, Default)]
pub struct BankRegistry {
    banks: BTreeMap<u32, Bank>,
    index: BTreeMap<u32, (u32, usize)>,
}

impl BankRegistry {
    /// Creates an empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    fn reindex(&mut self) {
        self.index.clear();
        for (bid, bank) in &self.banks {
            for (i, o) in bank.objects.iter().enumerate() {
                self.index.entry(o.id).or_insert((*bid, i));
            }
        }
    }

    /// Parses and registers a bank, replacing one with the same id.
    pub fn load(&mut self, data: &[u8]) -> Result<u32> {
        Ok(self.insert(Bank::parse(data)?))
    }

    /// Registers an already-parsed bank.
    pub fn insert(&mut self, bank: Bank) -> u32 {
        let id = bank.header.bank_id;
        self.banks.insert(id, bank);
        self.reindex();
        id
    }

    /// Unloads a bank; returns whether it was loaded.
    pub fn unload(&mut self, bank_id: u32) -> bool {
        let r = self.banks.remove(&bank_id).is_some();
        if r {
            self.reindex();
        }
        r
    }

    /// Looks up a bank.
    pub fn bank(&self, id: u32) -> Option<&Bank> {
        self.banks.get(&id)
    }

    /// Loaded bank ids, ascending.
    pub fn bank_ids(&self) -> Vec<u32> {
        self.banks.keys().copied().collect()
    }

    /// Number of loaded banks.
    pub fn len(&self) -> usize {
        self.banks.len()
    }

    /// Whether no banks are loaded.
    pub fn is_empty(&self) -> bool {
        self.banks.is_empty()
    }

    /// Finds an object by id across all banks (lowest bank id wins).
    pub fn find_object(&self, id: u32) -> Option<(u32, &HircObject)> {
        let (b, i) = self.index.get(&id)?;
        Some((*b, self.banks.get(b)?.objects.get(*i)?))
    }

    /// Finds embedded media by source id.
    pub fn find_media(&self, source_id: u32) -> Option<MediaRef> {
        self.banks.iter().find_map(|(bid, bank)| {
            bank.media_entry(source_id).map(|e| MediaRef {
                source_id,
                location: MediaLocation::Embedded { bank_id: *bid, offset: e.offset, size: e.size },
            })
        })
    }
}

/// Resolves events to media and serves media bytes.
#[derive(Debug, Default)]
pub struct StreamManager {
    registry: BankRegistry,
    streams: BTreeMap<u32, Vec<u8>>,
}

impl StreamManager {
    /// Creates an empty manager.
    pub fn new() -> Self {
        Self::default()
    }

    /// Bank registry.
    pub fn registry(&self) -> &BankRegistry {
        &self.registry
    }

    /// Mutable bank registry.
    pub fn registry_mut(&mut self) -> &mut BankRegistry {
        &mut self.registry
    }

    /// Loads a bank from bytes.
    pub fn load_bank(&mut self, data: &[u8]) -> Result<u32> {
        self.registry.load(data)
    }

    /// File name a streamed source is expected under.
    pub fn streamed_file_name(source_id: u32) -> String {
        format!("{source_id}.wem")
    }

    /// Supplies the bytes of a streamed `.wem`.
    pub fn provide_stream(&mut self, source_id: u32, data: Vec<u8>) {
        self.streams.insert(source_id, data);
    }

    /// Resolves an event to the media its Play actions would trigger.
    pub fn resolve_event(&self, event_id: u32) -> Result<Vec<MediaRef>> {
        let (_, obj) = self.registry.find_object(event_id).ok_or(Error::NotFound(event_id))?;
        let HircBody::Event { actions } = &obj.body else {
            return Err(Error::Invalid("object is not an event"));
        };
        let mut out = Vec::new();
        for &aid in actions {
            let (_, a) = self.registry.find_object(aid).ok_or(Error::NotFound(aid))?;
            if let HircBody::EventAction(act) = &a.body
                && act.action_type == ACTION_PLAY {
                    self.resolve_node(act.target_id, 0, &mut out)?;
                }
        }
        Ok(out)
    }

    fn resolve_node(&self, id: u32, depth: usize, out: &mut Vec<MediaRef>) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Error::DepthExceeded);
        }
        let (_, obj) = self.registry.find_object(id).ok_or(Error::NotFound(id))?;
        match &obj.body {
            HircBody::SoundSfxVoice(s) => out.push(self.sound_ref(s)?),
            HircBody::MusicTrack(c) => {
                for &src in &c.children {
                    out.push(self.registry.find_media(src).unwrap_or(MediaRef {
                        source_id: src,
                        location: MediaLocation::Streamed { prefetch: false },
                    }));
                }
            }
            _ => {
                for &child in obj.children() {
                    self.resolve_node(child, depth + 1, out)?;
                }
            }
        }
        Ok(())
    }

    fn sound_ref(&self, s: &SoundSfx) -> Result<MediaRef> {
        match s.stream_type {
            StreamType::Embedded => {
                self.registry.find_media(s.source_id).ok_or(Error::NotFound(s.source_id))
            }
            StreamType::Streamed => Ok(MediaRef {
                source_id: s.source_id,
                location: MediaLocation::Streamed { prefetch: false },
            }),
            StreamType::Prefetch => Ok(MediaRef {
                source_id: s.source_id,
                location: MediaLocation::Streamed { prefetch: true },
            }),
        }
    }

    /// Returns the bytes behind a media reference.
    pub fn media_bytes(&self, m: &MediaRef) -> Result<&[u8]> {
        match m.location {
            MediaLocation::Embedded { bank_id, offset, size } => {
                let bank = self.registry.bank(bank_id).ok_or(Error::NotFound(bank_id))?;
                let start = offset as usize;
                bank.data
                    .get(start..start + size as usize)
                    .ok_or(Error::Invalid("media outside DATA"))
            }
            MediaLocation::Streamed { .. } => self
                .streams
                .get(&m.source_id)
                .map(Vec::as_slice)
                .ok_or(Error::NotFound(m.source_id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bnk::BankBuilder;
    use crate::hirc::*;

    fn bank() -> Vec<u8> {
        let mut b = BankBuilder::new(72, 7);
        b.add_media(100, vec![1, 2, 3, 4]);
        b.add_object(TYPE_SOUND, 10, encode_sound(0, StreamType::Embedded, 100, 4));
        b.add_object(TYPE_ACTION, 20, encode_action(ACTION_PLAY, 10));
        b.add_object(TYPE_EVENT, 30, encode_event(&[20]));
        b.build()
    }

    fn mgr() -> StreamManager {
        let mut m = StreamManager::new();
        m.load_bank(&bank()).unwrap();
        m
    }

    #[test]
    fn name_hash_case_insensitive() {
        assert_eq!(id_from_name("Play_Music"), id_from_name("play_music"));
        assert_ne!(id_from_name("a"), id_from_name("b"));
    }

    #[test]
    fn embedded_event() {
        let m = mgr();
        let r = m.resolve_event(30).unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!(
            r[0].location,
            MediaLocation::Embedded { bank_id: 7, offset: 0, size: 4 }
        );
        assert_eq!(m.media_bytes(&r[0]).unwrap(), &[1, 2, 3, 4]);
    }

    #[test]
    fn unknown_event() {
        assert_eq!(mgr().resolve_event(999), Err(Error::NotFound(999)));
    }

    #[test]
    fn non_event_rejected() {
        assert!(matches!(mgr().resolve_event(10), Err(Error::Invalid(_))));
    }

    #[test]
    fn streamed_sound() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_SOUND, 1, encode_sound(0, StreamType::Streamed, 200, 0));
        b.add_object(TYPE_ACTION, 2, encode_action(ACTION_PLAY, 1));
        b.add_object(TYPE_EVENT, 3, encode_event(&[2]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        let r = m.resolve_event(3).unwrap();
        assert_eq!(r[0].location, MediaLocation::Streamed { prefetch: false });
        assert_eq!(m.media_bytes(&r[0]), Err(Error::NotFound(200)));
        m.provide_stream(200, vec![9, 9]);
        assert_eq!(m.media_bytes(&r[0]).unwrap(), &[9, 9]);
        assert_eq!(StreamManager::streamed_file_name(200), "200.wem");
    }

    #[test]
    fn prefetch_flag() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_SOUND, 1, encode_sound(0, StreamType::Prefetch, 5, 0));
        b.add_object(TYPE_ACTION, 2, encode_action(ACTION_PLAY, 1));
        b.add_object(TYPE_EVENT, 3, encode_event(&[2]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        assert_eq!(
            m.resolve_event(3).unwrap()[0].location,
            MediaLocation::Streamed { prefetch: true }
        );
    }

    #[test]
    fn container_recursion() {
        let mut b = BankBuilder::new(72, 1);
        b.add_media(1, vec![1]).add_media(2, vec![2, 2]);
        b.add_object(TYPE_SOUND, 10, encode_sound(0, StreamType::Embedded, 1, 1));
        b.add_object(TYPE_SOUND, 12, encode_sound(0, StreamType::Embedded, 2, 2));
        b.add_object(TYPE_RAN_SEQ, 11, encode_children(&[10, 12]));
        b.add_object(TYPE_ACTION, 20, encode_action(ACTION_PLAY, 11));
        b.add_object(TYPE_EVENT, 30, encode_event(&[20]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        let r = m.resolve_event(30).unwrap();
        assert_eq!(r.iter().map(|x| x.source_id).collect::<Vec<_>>(), vec![1, 2]);
        assert_eq!(m.media_bytes(&r[1]).unwrap(), &[2, 2]);
    }

    #[test]
    fn cycle_detected() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_ACTOR_MIXER, 40, encode_children(&[40]));
        b.add_object(TYPE_ACTION, 20, encode_action(ACTION_PLAY, 40));
        b.add_object(TYPE_EVENT, 30, encode_event(&[20]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        assert_eq!(m.resolve_event(30), Err(Error::DepthExceeded));
    }

    #[test]
    fn non_play_action_skipped() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_ACTION, 20, encode_action(0x0102, 999));
        b.add_object(TYPE_EVENT, 30, encode_event(&[20]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        assert!(m.resolve_event(30).unwrap().is_empty());
    }

    #[test]
    fn missing_action_and_target() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_EVENT, 30, encode_event(&[77]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        assert_eq!(m.resolve_event(30), Err(Error::NotFound(77)));

        let mut b = BankBuilder::new(72, 2);
        b.add_object(TYPE_ACTION, 20, encode_action(ACTION_PLAY, 55));
        b.add_object(TYPE_EVENT, 31, encode_event(&[20]));
        m.load_bank(&b.build()).unwrap();
        assert_eq!(m.resolve_event(31), Err(Error::NotFound(55)));
    }

    #[test]
    fn embedded_media_missing() {
        let mut b = BankBuilder::new(72, 1);
        b.add_object(TYPE_SOUND, 10, encode_sound(0, StreamType::Embedded, 100, 4));
        b.add_object(TYPE_ACTION, 20, encode_action(ACTION_PLAY, 10));
        b.add_object(TYPE_EVENT, 30, encode_event(&[20]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        assert_eq!(m.resolve_event(30), Err(Error::NotFound(100)));
    }

    #[test]
    fn cross_bank_media() {
        let mut m = mgr();
        let mut b = BankBuilder::new(72, 8);
        b.add_media(300, vec![7]);
        b.add_object(TYPE_SOUND, 50, encode_sound(0, StreamType::Embedded, 300, 1));
        b.add_object(TYPE_ACTION, 51, encode_action(ACTION_PLAY, 50));
        b.add_object(TYPE_EVENT, 52, encode_event(&[51]));
        m.load_bank(&b.build()).unwrap();
        assert_eq!(m.registry().len(), 2);
        let r = m.resolve_event(52).unwrap();
        assert_eq!(m.media_bytes(&r[0]).unwrap(), &[7]);
    }

    #[test]
    fn music_track_sources() {
        let mut b = BankBuilder::new(72, 1);
        b.add_media(5, vec![5, 5]);
        b.add_object(TYPE_MUSIC_TRACK, 60, encode_children(&[5, 6]));
        b.add_object(TYPE_MUSIC_SEGMENT, 61, encode_children(&[60]));
        b.add_object(TYPE_ACTION, 62, encode_action(ACTION_PLAY, 61));
        b.add_object(TYPE_EVENT, 63, encode_event(&[62]));
        let mut m = StreamManager::new();
        m.load_bank(&b.build()).unwrap();
        let r = m.resolve_event(63).unwrap();
        assert_eq!(r.len(), 2);
        assert!(matches!(r[0].location, MediaLocation::Embedded { .. }));
        assert_eq!(r[1].location, MediaLocation::Streamed { prefetch: false });
    }

    #[test]
    fn registry_unload_and_reload() {
        let mut m = mgr();
        assert_eq!(m.registry().bank_ids(), vec![7]);
        assert!(m.registry_mut().unload(7));
        assert!(!m.registry_mut().unload(7));
        assert!(m.registry().is_empty());
        assert!(m.registry().find_object(30).is_none());
        assert!(m.resolve_event(30).is_err());
        m.load_bank(&bank()).unwrap();
        assert!(m.registry().find_object(30).is_some());
    }

    #[test]
    fn reload_replaces() {
        let mut m = mgr();
        m.load_bank(&bank()).unwrap();
        assert_eq!(m.registry().len(), 1);
    }

    #[test]
    fn duplicate_object_prefers_lowest_bank() {
        let mut r = BankRegistry::new();
        let mut b2 = BankBuilder::new(72, 2);
        b2.add_object(TYPE_EVENT, 1, encode_event(&[2]));
        let mut b1 = BankBuilder::new(72, 1);
        b1.add_object(TYPE_EVENT, 1, encode_event(&[1]));
        r.load(&b2.build()).unwrap();
        r.load(&b1.build()).unwrap();
        assert_eq!(r.find_object(1).unwrap().0, 1);
    }

    #[test]
    fn bad_bank_rejected() {
        let mut m = StreamManager::new();
        assert!(m.load_bank(b"garbage!").is_err());
        assert!(m.registry().is_empty());
    }

    #[test]
    fn media_bytes_missing_bank() {
        let m = StreamManager::new();
        let r = MediaRef {
            source_id: 1,
            location: MediaLocation::Embedded { bank_id: 3, offset: 0, size: 1 },
        };
        assert_eq!(m.media_bytes(&r), Err(Error::NotFound(3)));
    }
}
