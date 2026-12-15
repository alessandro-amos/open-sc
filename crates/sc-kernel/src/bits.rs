//! Fixed-capacity bit sets and ID pools.
//!
//! * [`BitSet`] — `eastl::bitset<N>`-style set of `WORDS * 64` bits with no
//!   heap allocation.
//! * [`IdPool`] — a fixed-capacity allocator of small integer IDs that always
//!   hands out the lowest free ID (deterministic, like the slot allocators in
//!   the simulation and render code).
//! * [`bitfield`] helpers for packing values into sub-ranges of a word.

use crate::{Error, Result};

/// A fixed-size set of `WORDS * 64` bits.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct BitSet<const WORDS: usize> {
    words: [u64; WORDS],
}

impl<const WORDS: usize> BitSet<WORDS> {
    /// Number of bits in the set.
    pub const CAPACITY: usize = WORDS * 64;

    /// An empty set.
    #[must_use]
    pub const fn new() -> Self {
        Self { words: [0; WORDS] }
    }

    /// Number of bits in the set (same as [`Self::CAPACITY`]).
    #[must_use]
    pub const fn capacity(&self) -> usize {
        Self::CAPACITY
    }

    fn check(index: usize) -> Result<()> {
        if index < Self::CAPACITY {
            Ok(())
        } else {
            Err(Error::OutOfRange { index, len: Self::CAPACITY })
        }
    }

    /// Tests a bit. Out-of-range indices read as `false`.
    #[must_use]
    pub fn get(&self, index: usize) -> bool {
        index < Self::CAPACITY && self.words[index / 64] & (1 << (index % 64)) != 0
    }

    /// Sets or clears a bit, returning its previous value.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `index >= CAPACITY`.
    pub fn set(&mut self, index: usize, value: bool) -> Result<bool> {
        Self::check(index)?;
        let old = self.get(index);
        let mask = 1u64 << (index % 64);
        if value {
            self.words[index / 64] |= mask;
        } else {
            self.words[index / 64] &= !mask;
        }
        Ok(old)
    }

    /// Flips a bit, returning its new value.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `index >= CAPACITY`.
    pub fn toggle(&mut self, index: usize) -> Result<bool> {
        Self::check(index)?;
        self.words[index / 64] ^= 1u64 << (index % 64);
        Ok(self.get(index))
    }

    /// Clears every bit.
    pub fn clear(&mut self) {
        self.words = [0; WORDS];
    }

    /// Sets every bit.
    pub fn fill(&mut self) {
        self.words = [u64::MAX; WORDS];
    }

    /// Number of set bits.
    #[must_use]
    pub fn count(&self) -> usize {
        self.words.iter().map(|w| w.count_ones() as usize).sum()
    }

    /// `true` if no bit is set.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.words.iter().all(|w| *w == 0)
    }

    /// `true` if every bit is set.
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.words.iter().all(|w| *w == u64::MAX)
    }

    /// Index of the lowest set bit at or after `from`.
    #[must_use]
    pub fn next_set(&self, from: usize) -> Option<usize> {
        self.scan(from, |w| w)
    }

    /// Index of the lowest clear bit at or after `from`.
    #[must_use]
    pub fn next_clear(&self, from: usize) -> Option<usize> {
        self.scan(from, |w| !w)
    }

    fn scan(&self, from: usize, map: impl Fn(u64) -> u64) -> Option<usize> {
        if from >= Self::CAPACITY {
            return None;
        }
        let mut word_idx = from / 64;
        let mut word = map(self.words[word_idx]) & (u64::MAX << (from % 64));
        loop {
            if word != 0 {
                return Some(word_idx * 64 + word.trailing_zeros() as usize);
            }
            word_idx += 1;
            if word_idx >= WORDS {
                return None;
            }
            word = map(self.words[word_idx]);
        }
    }

    /// Iterates the indices of set bits in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = usize> + '_ {
        let mut next = self.next_set(0);
        std::iter::from_fn(move || {
            let cur = next?;
            next = self.next_set(cur + 1);
            Some(cur)
        })
    }

    /// Bitwise union.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        let mut out = *self;
        out.words.iter_mut().zip(other.words).for_each(|(a, b)| *a |= b);
        out
    }

    /// Bitwise intersection.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        let mut out = *self;
        out.words.iter_mut().zip(other.words).for_each(|(a, b)| *a &= b);
        out
    }

    /// Raw backing words (bit `i` lives in `words[i / 64]`, bit `i % 64`).
    #[must_use]
    pub const fn words(&self) -> &[u64; WORDS] {
        &self.words
    }
}

impl<const WORDS: usize> Default for BitSet<WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const WORDS: usize> std::fmt::Debug for BitSet<WORDS> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_set().entries(self.iter()).finish()
    }
}

/// A fixed-capacity pool of integer IDs `0..capacity`.
///
/// `allocate` always returns the lowest free ID, so allocation order is fully
/// deterministic. `capacity` may be any value up to `WORDS * 64`.
#[derive(Clone, PartialEq, Eq)]
pub struct IdPool<const WORDS: usize> {
    used: BitSet<WORDS>,
    capacity: usize,
}

impl<const WORDS: usize> IdPool<WORDS> {
    /// Creates a pool using the full `WORDS * 64` capacity.
    #[must_use]
    pub const fn new() -> Self {
        Self { used: BitSet::new(), capacity: BitSet::<WORDS>::CAPACITY }
    }

    /// Creates a pool limited to `capacity` IDs.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `capacity > WORDS * 64`.
    pub fn with_capacity(capacity: usize) -> Result<Self> {
        if capacity > BitSet::<WORDS>::CAPACITY {
            return Err(Error::OutOfRange { index: capacity, len: BitSet::<WORDS>::CAPACITY });
        }
        Ok(Self { used: BitSet::new(), capacity })
    }

    /// Maximum number of simultaneously allocated IDs.
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Number of IDs currently allocated.
    #[must_use]
    pub fn len(&self) -> usize {
        self.used.count()
    }

    /// `true` if no ID is allocated.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.used.is_empty()
    }

    /// Allocates the lowest free ID.
    ///
    /// # Errors
    /// [`Error::CapacityExhausted`] when every ID is in use.
    pub fn allocate(&mut self) -> Result<u32> {
        let id = self
            .used
            .next_clear(0)
            .filter(|id| *id < self.capacity)
            .ok_or(Error::CapacityExhausted { capacity: self.capacity })?;
        self.used.set(id, true)?;
        u32::try_from(id).map_err(|_| Error::OutOfRange { index: id, len: self.capacity })
    }

    /// Marks a specific ID as used (e.g. when restoring a save).
    /// Returns `false` if it was already allocated.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `id >= capacity`.
    pub fn reserve(&mut self, id: u32) -> Result<bool> {
        let idx = self.index(id)?;
        Ok(!self.used.set(idx, true)?)
    }

    /// Releases an ID. Returns `false` if it was not allocated.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `id >= capacity`.
    pub fn free(&mut self, id: u32) -> Result<bool> {
        let idx = self.index(id)?;
        self.used.set(idx, false)
    }

    /// Whether `id` is currently allocated.
    #[must_use]
    pub fn contains(&self, id: u32) -> bool {
        usize::try_from(id).is_ok_and(|i| self.used.get(i))
    }

    /// Releases every ID.
    pub fn clear(&mut self) {
        self.used.clear();
    }

    /// Iterates allocated IDs in ascending order.
    pub fn iter(&self) -> impl Iterator<Item = u32> + '_ {
        self.used.iter().filter_map(|i| u32::try_from(i).ok())
    }

    fn index(&self, id: u32) -> Result<usize> {
        usize::try_from(id)
            .ok()
            .filter(|i| *i < self.capacity)
            .ok_or(Error::OutOfRange { index: id as usize, len: self.capacity })
    }
}

impl<const WORDS: usize> Default for IdPool<WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const WORDS: usize> std::fmt::Debug for IdPool<WORDS> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IdPool")
            .field("capacity", &self.capacity)
            .field("allocated", &self.used)
            .finish()
    }
}

/// Helpers for packing values into bit ranges of a `u32` word.
pub mod bitfield {
    /// Mask with the low `width` bits set (`width` may be 0..=32).
    #[must_use]
    pub const fn mask(width: u32) -> u32 {
        if width >= 32 { u32::MAX } else { (1u32 << width) - 1 }
    }

    /// Extracts `width` bits starting at bit `shift`.
    #[must_use]
    pub const fn get(word: u32, shift: u32, width: u32) -> u32 {
        (word >> shift) & mask(width)
    }

    /// Returns `word` with `width` bits at `shift` replaced by `value`
    /// (excess high bits of `value` are discarded).
    #[must_use]
    pub const fn set(word: u32, shift: u32, width: u32, value: u32) -> u32 {
        let m = mask(width) << shift;
        (word & !m) | ((value << shift) & m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bitset_basics() {
        let mut b = BitSet::<2>::new();
        assert_eq!(b.capacity(), 128);
        assert!(b.is_empty());
        assert_eq!(b.set(0, true), Ok(false));
        assert_eq!(b.set(70, true), Ok(false));
        assert_eq!(b.set(70, true), Ok(true));
        assert!(b.get(70));
        assert!(!b.get(71));
        assert!(!b.get(1000));
        assert_eq!(b.count(), 2);
        assert_eq!(b.iter().collect::<Vec<_>>(), vec![0, 70]);
        assert_eq!(b.toggle(0), Ok(false));
        assert_eq!(b.set(128, true), Err(Error::OutOfRange { index: 128, len: 128 }));
        assert_eq!(format!("{b:?}"), "{70}");
    }

    #[test]
    fn bitset_scans() {
        let mut b = BitSet::<2>::new();
        assert_eq!(b.next_set(0), None);
        assert_eq!(b.next_clear(5), Some(5));
        b.fill();
        assert!(b.is_full());
        assert_eq!(b.next_clear(0), None);
        b.set(127, false).unwrap();
        assert_eq!(b.next_clear(64), Some(127));
        assert_eq!(b.next_set(127), None);
        assert_eq!(b.next_set(200), None);
        b.clear();
        assert!(b.is_empty());
    }

    #[test]
    fn bitset_set_ops() {
        let mut a = BitSet::<1>::new();
        let mut b = BitSet::<1>::new();
        a.set(1, true).unwrap();
        a.set(2, true).unwrap();
        b.set(2, true).unwrap();
        b.set(3, true).unwrap();
        assert_eq!(a.union(&b).iter().collect::<Vec<_>>(), vec![1, 2, 3]);
        assert_eq!(a.intersection(&b).iter().collect::<Vec<_>>(), vec![2]);
        assert_eq!(a.words()[0], 0b110);
    }

    #[test]
    fn id_pool_lowest_first() {
        let mut p = IdPool::<1>::with_capacity(3).unwrap();
        assert_eq!(p.allocate(), Ok(0));
        assert_eq!(p.allocate(), Ok(1));
        assert_eq!(p.allocate(), Ok(2));
        assert_eq!(p.allocate(), Err(Error::CapacityExhausted { capacity: 3 }));
        assert_eq!(p.free(1), Ok(true));
        assert_eq!(p.free(1), Ok(false));
        assert_eq!(p.allocate(), Ok(1));
        assert_eq!(p.len(), 3);
        assert_eq!(p.iter().collect::<Vec<_>>(), vec![0, 1, 2]);
        p.clear();
        assert!(p.is_empty());
    }

    #[test]
    fn id_pool_reserve_and_bounds() {
        let mut p = IdPool::<1>::new();
        assert_eq!(p.capacity(), 64);
        assert_eq!(p.reserve(0), Ok(true));
        assert_eq!(p.reserve(0), Ok(false));
        assert!(p.contains(0));
        assert_eq!(p.allocate(), Ok(1));
        assert!(p.free(64).is_err());
        assert!(!p.contains(64));
        assert!(IdPool::<1>::with_capacity(65).is_err());
        assert!(format!("{p:?}").contains("capacity: 64"));
    }

    #[test]
    fn bitfield_helpers() {
        use bitfield::*;
        assert_eq!(mask(0), 0);
        assert_eq!(mask(6), 0x3F);
        assert_eq!(mask(32), u32::MAX);
        assert_eq!(get(0x4012_3400, 16, 8), 0x12);
        assert_eq!(set(0xFFFF_FFFF, 24, 6, 0), 0xC0FF_FFFF);
        assert_eq!(set(0, 8, 4, 0xFF), 0xF00);
    }
}
