//! Virtual file system trait and in-memory implementation.

use crate::path::VirtualPath;
use crate::{Error, Result};
use std::collections::BTreeMap;

/// A file system addressed by virtual paths.
pub trait FileSystem {
    /// Reads a whole file.
    fn read(&self, path: &VirtualPath) -> Result<Vec<u8>>;
    /// Writes (creates or replaces) a whole file.
    fn write(&mut self, path: &VirtualPath, data: &[u8]) -> Result<()>;
    /// Whether a file exists.
    fn exists(&self, path: &VirtualPath) -> bool;
}

/// An in-memory file system.
#[derive(Debug, Default)]
pub struct MemFs {
    files: BTreeMap<String, Vec<u8>>,
}

impl MemFs {
    /// Creates an empty file system.
    pub fn new() -> Self {
        Self::default()
    }
    /// Number of files stored.
    pub fn len(&self) -> usize {
        self.files.len()
    }
    /// Whether no files are stored.
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }
}

impl FileSystem for MemFs {
    fn read(&self, path: &VirtualPath) -> Result<Vec<u8>> {
        self.files
            .get(&path.key())
            .cloned()
            .ok_or_else(|| Error::NotFound(path.to_string()))
    }
    fn write(&mut self, path: &VirtualPath, data: &[u8]) -> Result<()> {
        self.files.insert(path.key(), data.to_vec());
        Ok(())
    }
    fn exists(&self, path: &VirtualPath) -> bool {
        self.files.contains_key(&path.key())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_read() {
        let mut fs = MemFs::new();
        assert!(fs.is_empty());
        let p = VirtualPath::parse("/A/b").unwrap();
        fs.write(&p, b"x").unwrap();
        let q = VirtualPath::parse("/a/B").unwrap();
        assert_eq!(fs.read(&q).unwrap(), b"x");
        assert!(fs.exists(&q));
        assert_eq!(fs.len(), 1);
    }

    #[test]
    fn missing() {
        let fs = MemFs::new();
        let p = VirtualPath::parse("/z").unwrap();
        assert!(matches!(fs.read(&p), Err(Error::NotFound(_))));
    }
}
