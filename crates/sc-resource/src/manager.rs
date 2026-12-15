//! Resource manager: mounts, priority resolution, patch overlay, typed cache.

use crate::dbpf::DbpfPackage;
use crate::{Error, Result};
use sc_kernel::ResourceKey;
use std::any::{Any, TypeId};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

type Tup = (u32, u32, u32); // (group, type, instance)

fn tup(k: &ResourceKey) -> Tup {
    (k.group, k.type_id, k.instance)
}

fn to_key(t: Tup) -> ResourceKey {
    ResourceKey::new(t.2, t.1, t.0)
}

/// Identifier of a mounted source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct MountId(pub u32);

/// A type that can be decoded from resource bytes and cached.
pub trait Resource: Any + Send + Sync + Sized {
    /// Decodes the resource from its payload.
    fn decode(bytes: &[u8]) -> Result<Self>;
}

/// Parses a loose-file name of the form `GGGGGGGG!IIIIIIII.TTTTTTTT` (hex).
/// Returns `(group, type, instance)`.
pub fn parse_loose_name(name: &str) -> Option<(u32, u32, u32)> {
    let (g, rest) = name.split_once('!')?;
    let (i, t) = rest.split_once('.')?;
    let p = |s: &str| u32::from_str_radix(s, 16).ok();
    Some((p(g)?, p(t)?, p(i)?))
}

enum Source {
    Package(Box<DbpfPackage>),
    Memory(BTreeMap<Tup, Vec<u8>>),
    Dir(BTreeMap<Tup, PathBuf>),
}

impl Source {
    fn contains(&self, k: Tup) -> bool {
        match self {
            Source::Package(p) => p.find_tuple(k).is_some(),
            Source::Memory(m) => m.contains_key(&k),
            Source::Dir(m) => m.contains_key(&k),
        }
    }

    fn read(&self, k: Tup) -> Result<Vec<u8>> {
        let nf = Error::NotFound(k.0, k.1, k.2);
        match self {
            Source::Package(p) => match p.find_tuple(k) {
                Some(e) => p.read_entry(e),
                None => Err(nf),
            },
            Source::Memory(m) => m.get(&k).cloned().ok_or(nf),
            Source::Dir(m) => {
                let path = m.get(&k).ok_or(nf)?;
                std::fs::read(path).map_err(|e| Error::Io(e.to_string()))
            }
        }
    }

    fn keys(&self) -> Vec<Tup> {
        match self {
            Source::Package(p) => p
                .entries()
                .iter()
                .map(|e| (e.group, e.type_id, e.instance_lo))
                .collect(),
            Source::Memory(m) => m.keys().copied().collect(),
            Source::Dir(m) => m.keys().copied().collect(),
        }
    }
}

struct Mount {
    id: MountId,
    priority: i32,
    patch: bool,
    seq: u64,
    source: Source,
}

/// Multi-source resource manager.
///
/// Resolution order: patch mounts beat base mounts; within each class higher
/// priority wins; ties go to the most recently mounted source.
#[derive(Default)]
pub struct ResourceManager {
    mounts: Vec<Mount>,
    next_id: u32,
    seq: u64,
    cache: BTreeMap<(Tup, TypeId), Arc<dyn Any + Send + Sync>>,
}

impl ResourceManager {
    /// Creates an empty manager.
    pub fn new() -> Self {
        Self::default()
    }

    fn push(&mut self, source: Source, priority: i32, patch: bool) -> MountId {
        let id = MountId(self.next_id);
        self.next_id += 1;
        self.seq += 1;
        self.mounts.push(Mount { id, priority, patch, seq: self.seq, source });
        self.cache.clear();
        id
    }

    /// Mounts a DBPF package from bytes.
    pub fn mount_package(&mut self, data: Vec<u8>, priority: i32, patch: bool) -> Result<MountId> {
        let pkg = DbpfPackage::parse(data)?;
        Ok(self.push(Source::Package(Box::new(pkg)), priority, patch))
    }

    /// Mounts an in-memory set of resources.
    pub fn mount_memory(
        &mut self,
        items: Vec<(ResourceKey, Vec<u8>)>,
        priority: i32,
        patch: bool,
    ) -> MountId {
        let m = items.into_iter().map(|(k, v)| (tup(&k), v)).collect();
        self.push(Source::Memory(m), priority, patch)
    }

    /// Mounts a directory of loose files named `GGGGGGGG!IIIIIIII.TTTTTTTT`.
    /// Files with other names are ignored.
    pub fn mount_directory(&mut self, dir: &Path, priority: i32, patch: bool) -> Result<MountId> {
        let rd = std::fs::read_dir(dir).map_err(|e| Error::Io(e.to_string()))?;
        let mut map = BTreeMap::new();
        for ent in rd {
            let ent = ent.map_err(|e| Error::Io(e.to_string()))?;
            let name = ent.file_name();
            if let Some(k) = name.to_str().and_then(parse_loose_name) {
                map.insert(k, ent.path());
            }
        }
        Ok(self.push(Source::Dir(map), priority, patch))
    }

    /// Unmounts a source; returns whether it existed.
    pub fn unmount(&mut self, id: MountId) -> bool {
        let before = self.mounts.len();
        self.mounts.retain(|m| m.id != id);
        let removed = self.mounts.len() != before;
        if removed {
            self.cache.clear();
        }
        removed
    }

    /// Number of mounted sources.
    pub fn mount_count(&self) -> usize {
        self.mounts.len()
    }

    fn resolve(&self, k: Tup) -> Option<&Mount> {
        self.mounts
            .iter()
            .filter(|m| m.source.contains(k))
            .max_by_key(|m| (m.patch, m.priority, m.seq))
    }

    /// Which mount provides the key, if any.
    pub fn source_of(&self, key: &ResourceKey) -> Option<MountId> {
        self.resolve(tup(key)).map(|m| m.id)
    }

    /// Whether any mount provides the key.
    pub fn contains(&self, key: &ResourceKey) -> bool {
        self.resolve(tup(key)).is_some()
    }

    /// Reads the winning payload for a key.
    pub fn read(&self, key: &ResourceKey) -> Result<Vec<u8>> {
        match self.resolve(tup(key)) {
            Some(m) => m.source.read(tup(key)),
            None => Err(Error::NotFound(key.group, key.type_id, key.instance)),
        }
    }

    /// Reads, decodes and caches a typed resource.
    pub fn get_typed<T: Resource>(&mut self, key: &ResourceKey) -> Result<Arc<T>> {
        let ck = (tup(key), TypeId::of::<T>());
        if let Some(a) = self.cache.get(&ck) {
            return a.clone().downcast::<T>().map_err(|_| Error::TypeMismatch);
        }
        let bytes = self.read(key)?;
        let v = Arc::new(T::decode(&bytes)?);
        self.cache.insert(ck, v.clone());
        Ok(v)
    }

    /// Number of cached typed objects.
    pub fn cache_len(&self) -> usize {
        self.cache.len()
    }

    /// Drops all cached objects.
    pub fn clear_cache(&mut self) {
        self.cache.clear();
    }

    fn key_set(&self) -> BTreeSet<Tup> {
        self.mounts.iter().flat_map(|m| m.source.keys()).collect()
    }

    /// All distinct keys, sorted by (group, type, instance).
    pub fn keys(&self) -> Vec<ResourceKey> {
        self.key_set().into_iter().map(to_key).collect()
    }

    /// All keys of a type.
    pub fn keys_by_type(&self, type_id: u32) -> Vec<ResourceKey> {
        self.key_set()
            .into_iter()
            .filter(|t| t.1 == type_id)
            .map(to_key)
            .collect()
    }

    /// All keys of a group.
    pub fn keys_by_group(&self, group: u32) -> Vec<ResourceKey> {
        self.key_set()
            .into_iter()
            .filter(|t| t.0 == group)
            .map(to_key)
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dbpf::DbpfWriter;

    fn k(i: u32, t: u32, g: u32) -> ResourceKey {
        ResourceKey::new(i, t, g)
    }

    struct Text(String);
    impl Resource for Text {
        fn decode(bytes: &[u8]) -> Result<Self> {
            String::from_utf8(bytes.to_vec())
                .map(Text)
                .map_err(|e| Error::Decode(e.to_string()))
        }
    }

    struct Len(usize);
    impl Resource for Len {
        fn decode(bytes: &[u8]) -> Result<Self> {
            Ok(Len(bytes.len()))
        }
    }

    #[test]
    fn empty_manager() {
        let m = ResourceManager::new();
        assert_eq!(m.mount_count(), 0);
        assert!(!m.contains(&k(1, 2, 3)));
        assert!(m.keys().is_empty());
        assert_eq!(m.read(&k(1, 2, 3)).unwrap_err(), Error::NotFound(3, 2, 1));
    }

    #[test]
    fn memory_mount_read() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"abc".to_vec())], 0, false);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"abc");
    }

    #[test]
    fn priority_wins() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"hi".to_vec())], 10, false);
        m.mount_memory(vec![(k(1, 2, 3), b"lo".to_vec())], 1, false);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"hi");
    }

    #[test]
    fn tie_goes_to_latest() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"a".to_vec())], 5, false);
        let b = m.mount_memory(vec![(k(1, 2, 3), b"b".to_vec())], 5, false);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"b");
        assert_eq!(m.source_of(&k(1, 2, 3)), Some(b));
    }

    #[test]
    fn patch_beats_base() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"base".to_vec())], 100, false);
        m.mount_memory(vec![(k(1, 2, 3), b"patch".to_vec())], -5, true);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"patch");
    }

    #[test]
    fn patch_order_by_priority() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"p2".to_vec())], 2, true);
        m.mount_memory(vec![(k(1, 2, 3), b"p1".to_vec())], 1, true);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"p2");
    }

    #[test]
    fn unmount_restores() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"base".to_vec())], 0, false);
        let p = m.mount_memory(vec![(k(1, 2, 3), b"over".to_vec())], 9, false);
        assert!(m.unmount(p));
        assert!(!m.unmount(p));
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"base");
        assert_eq!(m.mount_count(), 1);
    }

    #[test]
    fn package_mount() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"pkg");
        let mut m = ResourceManager::new();
        m.mount_package(w.build(), 0, false).unwrap();
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"pkg");
    }

    #[test]
    fn bad_package_rejected() {
        let mut m = ResourceManager::new();
        assert!(m.mount_package(vec![1, 2, 3], 0, false).is_err());
        assert_eq!(m.mount_count(), 0);
    }

    #[test]
    fn package_overridden_by_memory() {
        let mut w = DbpfWriter::new();
        w.add(&k(1, 2, 3), b"pkg");
        w.add(&k(9, 2, 3), b"only");
        let mut m = ResourceManager::new();
        m.mount_package(w.build(), 0, false).unwrap();
        m.mount_memory(vec![(k(1, 2, 3), b"mem".to_vec())], 1, false);
        assert_eq!(m.read(&k(1, 2, 3)).unwrap(), b"mem");
        assert_eq!(m.read(&k(9, 2, 3)).unwrap(), b"only");
    }

    #[test]
    fn enumeration() {
        let mut m = ResourceManager::new();
        m.mount_memory(
            vec![
                (k(2, 10, 1), vec![]),
                (k(1, 10, 1), vec![]),
                (k(1, 20, 2), vec![]),
            ],
            0,
            false,
        );
        m.mount_memory(vec![(k(1, 10, 1), vec![1])], 1, false);
        let keys = m.keys();
        assert_eq!(keys.len(), 3);
        assert_eq!((keys[0].group, keys[0].type_id, keys[0].instance), (1, 10, 1));
        assert_eq!(m.keys_by_type(10).len(), 2);
        assert_eq!(m.keys_by_type(99).len(), 0);
        assert_eq!(m.keys_by_group(2).len(), 1);
    }

    #[test]
    fn typed_cache_hit() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"text".to_vec())], 0, false);
        let a = m.get_typed::<Text>(&k(1, 2, 3)).unwrap();
        let b = m.get_typed::<Text>(&k(1, 2, 3)).unwrap();
        assert!(Arc::ptr_eq(&a, &b));
        assert_eq!(a.0, "text");
        assert_eq!(m.cache_len(), 1);
    }

    #[test]
    fn typed_cache_separate_types() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"text".to_vec())], 0, false);
        let _ = m.get_typed::<Text>(&k(1, 2, 3)).unwrap();
        let l = m.get_typed::<Len>(&k(1, 2, 3)).unwrap();
        assert_eq!(l.0, 4);
        assert_eq!(m.cache_len(), 2);
    }

    #[test]
    fn cache_invalidated_on_mount() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"old".to_vec())], 0, false);
        let a = m.get_typed::<Text>(&k(1, 2, 3)).unwrap();
        assert_eq!(a.0, "old");
        m.mount_memory(vec![(k(1, 2, 3), b"new".to_vec())], 5, false);
        assert_eq!(m.cache_len(), 0);
        assert_eq!(m.get_typed::<Text>(&k(1, 2, 3)).unwrap().0, "new");
    }

    #[test]
    fn decode_error_not_cached() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), vec![0xFF, 0xFE])], 0, false);
        assert!(matches!(m.get_typed::<Text>(&k(1, 2, 3)), Err(Error::Decode(_))));
        assert_eq!(m.cache_len(), 0);
    }

    #[test]
    fn typed_missing() {
        let mut m = ResourceManager::new();
        assert!(matches!(m.get_typed::<Len>(&k(1, 2, 3)), Err(Error::NotFound(..))));
    }

    #[test]
    fn clear_cache_works() {
        let mut m = ResourceManager::new();
        m.mount_memory(vec![(k(1, 2, 3), b"x".to_vec())], 0, false);
        let _ = m.get_typed::<Len>(&k(1, 2, 3)).unwrap();
        m.clear_cache();
        assert_eq!(m.cache_len(), 0);
    }

    #[test]
    fn loose_name_parse() {
        assert_eq!(
            parse_loose_name("00000001!0000000A.0000000B"),
            Some((1, 0xB, 0xA))
        );
        assert_eq!(parse_loose_name("garbage"), None);
        assert_eq!(parse_loose_name("zz!11.22"), None);
        assert_eq!(parse_loose_name("1!2"), None);
    }

    #[test]
    fn directory_mount() {
        let dir = std::env::temp_dir().join(format!("sc_resource_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("00000001!0000000A.0000000B"), b"loose").unwrap();
        std::fs::write(dir.join("ignored.txt"), b"x").unwrap();
        let mut m = ResourceManager::new();
        m.mount_directory(&dir, 0, false).unwrap();
        assert_eq!(m.read(&k(0xA, 0xB, 1)).unwrap(), b"loose");
        assert_eq!(m.keys().len(), 1);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn directory_missing() {
        let mut m = ResourceManager::new();
        let r = m.mount_directory(Path::new("/definitely/not/here/sc"), 0, false);
        assert!(matches!(r, Err(Error::Io(_))));
    }

    #[test]
    fn mount_ids_unique() {
        let mut m = ResourceManager::new();
        let a = m.mount_memory(vec![], 0, false);
        let b = m.mount_memory(vec![], 0, false);
        assert_ne!(a, b);
        assert_eq!(m.mount_count(), 2);
    }

    #[test]
    fn source_of_none() {
        let m = ResourceManager::new();
        assert_eq!(m.source_of(&k(1, 1, 1)), None);
    }
}
