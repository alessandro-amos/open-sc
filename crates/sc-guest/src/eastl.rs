//! Clean-room readers for the LP64 EASTL containers used by SimCity / Spark / GlassBox.
//!
//! All views are *snapshots of the header*: [`EastlVector::read`] and friends load and validate
//! the container header once, then element accesses go to guest memory on demand. Call the
//! `refresh` methods after the guest mutates the container. Headers that violate structural
//! invariants (end before begin, sizes that are not a multiple of the element size, iterators
//! outside their subarrays, …) are rejected with [`Error::CorruptContainer`] — usually a sign the
//! wrong element type or address was used.
//!
//! Layouts (all pointers are 8 bytes):
//!
//! | container | header |
//! |-----------|--------|
//! | `eastl::vector<T>` / `vector_map<K,V>` | `mpBegin @0`, `mpEnd @8`, `mpCapacity @16` |
//! | `eastl::deque<T>` iterator | `mpCurrent @0`, `mpBegin @8`, `mpEnd @16`, `mpCurrentArrayPtr @24` |
//! | `eastl::deque<T>` | `mpPtrArray @0`, `mnPtrArraySize @8`, `mItBegin @16`, `mItEnd @48` |
//! | `eastl::string` / `string16` | `mpBegin @0`, `mpEnd @8` |
//! | `AutoRefCount<T>` | `mpObject @0` |
//! | polymorphic object | `vptr @0` → Itanium vtable (`offset_to_top @-16`, `typeinfo @-8`) |
//!
//! Allocator storage that may follow a header is not interpreted.

use std::cmp::Ordering;
use std::fmt;
use std::iter::FusedIterator;
use std::marker::PhantomData;

use crate::mem::{GuestAlloc, GuestMem};
use crate::ptr::{GuestAddr, GuestMemExt, GuestPtr, GuestType};
use crate::{Error, Result};

const PTR: u64 = 8;

fn corrupt(kind: &'static str, addr: GuestAddr, reason: &'static str) -> Error {
    Error::CorruptContainer {
        kind,
        addr: addr.get(),
        reason,
    }
}

/// Read `N` consecutive pointer-sized slots from a non-null header address.
fn read_slots<const N: usize, M: GuestMem + ?Sized>(
    mem: &M,
    addr: GuestAddr,
) -> Result<[GuestAddr; N]> {
    addr.require_non_null()?;
    let mut out = [GuestAddr::NULL; N];
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = mem.read(addr.offset(i as u64 * PTR)?)?;
    }
    Ok(out)
}

/// Validate a `[begin, end)` span of `size`-byte elements; returns the element count.
fn span_len(
    kind: &'static str,
    addr: GuestAddr,
    begin: GuestAddr,
    end: GuestAddr,
    size: u64,
) -> Result<u64> {
    if size == 0 {
        return Err(Error::ZeroSizedType);
    }
    if begin.is_null() && !end.is_null() {
        return Err(corrupt(kind, addr, "null begin with non-null end"));
    }
    let bytes = begin
        .distance_to(end)
        .ok_or_else(|| corrupt(kind, addr, "end precedes begin"))?;
    if !bytes.is_multiple_of(size) {
        return Err(corrupt(
            kind,
            addr,
            "byte length is not a multiple of the element size",
        ));
    }
    Ok(bytes / size)
}

// ---------------------------------------------------------------------------------------------
// vector
// ---------------------------------------------------------------------------------------------

/// View over an `eastl::vector<T>` header in guest memory.
pub struct EastlVector<'m, M: ?Sized, T> {
    mem: &'m M,
    addr: GuestAddr,
    begin: GuestAddr,
    end: GuestAddr,
    capacity: GuestAddr,
    len: u64,
    _elem: PhantomData<fn() -> T>,
}

impl<'m, M: GuestMem + ?Sized, T: GuestType> EastlVector<'m, M, T> {
    pub const KIND: &'static str = "eastl::vector";
    pub const OFFSET_BEGIN: u64 = 0;
    pub const OFFSET_END: u64 = 8;
    pub const OFFSET_CAPACITY: u64 = 16;
    pub const HEADER_SIZE: u64 = 24;

    /// Load and validate the header at `addr`.
    pub fn read(mem: &'m M, addr: GuestAddr) -> Result<Self> {
        let [begin, end, capacity] = read_slots::<3, _>(mem, addr)?;
        let len = span_len(Self::KIND, addr, begin, end, T::SIZE)?;
        if end.is_null() != capacity.is_null() || capacity < end {
            return Err(corrupt(Self::KIND, addr, "capacity precedes end"));
        }
        if !(capacity.get() - begin.get()).is_multiple_of(T::SIZE) {
            return Err(corrupt(
                Self::KIND,
                addr,
                "capacity is not a multiple of the element size",
            ));
        }
        Ok(Self {
            mem,
            addr,
            begin,
            end,
            capacity,
            len,
            _elem: PhantomData,
        })
    }

    /// Re-read the header (after the guest mutated the vector).
    pub fn refresh(&self) -> Result<Self> {
        Self::read(self.mem, self.addr)
    }

    /// Address of the header.
    pub fn addr(&self) -> GuestAddr {
        self.addr
    }

    pub fn mem(&self) -> &'m M {
        self.mem
    }

    /// `mpBegin`.
    pub fn begin_ptr(&self) -> GuestPtr<T> {
        GuestPtr::new(self.begin)
    }

    /// `mpEnd`.
    pub fn end_ptr(&self) -> GuestPtr<T> {
        GuestPtr::new(self.end)
    }

    /// `mpCapacity`.
    pub fn capacity_ptr(&self) -> GuestPtr<T> {
        GuestPtr::new(self.capacity)
    }

    /// Number of elements (`size()`).
    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Allocated capacity in elements (`capacity()`).
    pub fn capacity(&self) -> u64 {
        (self.capacity.get() - self.begin.get()) / T::SIZE
    }

    /// Pointer to element `index`, or `None` if out of range.
    pub fn element_ptr(&self, index: u64) -> Option<GuestPtr<T>> {
        (index < self.len)
            .then(|| self.begin_ptr().checked_add(index))
            .flatten()
    }

    /// Load element `index`; `Ok(None)` if out of range.
    pub fn get(&self, index: u64) -> Result<Option<T>> {
        self.element_ptr(index)
            .map(|p| T::read_from(self.mem, p.addr()))
            .transpose()
    }

    pub fn first(&self) -> Result<Option<T>> {
        self.get(0)
    }

    pub fn last(&self) -> Result<Option<T>> {
        match self.len.checked_sub(1) {
            Some(i) => self.get(i),
            None => Ok(None),
        }
    }

    /// Overwrite element `index` in place.
    pub fn set(&self, index: u64, value: &T) -> Result<()> {
        let p = self.element_ptr(index).ok_or(Error::IndexOutOfRange {
            index,
            len: self.len,
        })?;
        value.write_to(self.mem, p.addr())
    }

    /// Iterate over the elements, loading each on demand.
    pub fn iter(&self) -> VectorIter<'m, M, T> {
        VectorIter {
            mem: self.mem,
            begin: self.begin,
            front: 0,
            back: self.len,
            _elem: PhantomData,
        }
    }

    /// Load all elements.
    pub fn to_vec(&self) -> Result<Vec<T>> {
        self.iter().collect()
    }
}

impl<M: ?Sized, T> Clone for EastlVector<'_, M, T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M: ?Sized, T> Copy for EastlVector<'_, M, T> {}

impl<M: ?Sized, T> fmt::Debug for EastlVector<'_, M, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EastlVector")
            .field("addr", &self.addr)
            .field("begin", &self.begin)
            .field("end", &self.end)
            .field("capacity", &self.capacity)
            .field("len", &self.len)
            .finish()
    }
}

impl<'m, M: GuestMem + ?Sized, T: GuestType> IntoIterator for &EastlVector<'m, M, T> {
    type Item = Result<T>;
    type IntoIter = VectorIter<'m, M, T>;
    fn into_iter(self) -> Self::IntoIter {
        self.iter()
    }
}

/// Iterator over an [`EastlVector`]; yields `Result<T>` per element.
pub struct VectorIter<'m, M: ?Sized, T> {
    mem: &'m M,
    begin: GuestAddr,
    front: u64,
    back: u64,
    _elem: PhantomData<fn() -> T>,
}

impl<M: GuestMem + ?Sized, T: GuestType> VectorIter<'_, M, T> {
    fn load(&self, index: u64) -> Result<T> {
        // In range of a validated [begin, end) span, so this cannot overflow.
        T::read_from(self.mem, self.begin.offset(index * T::SIZE)?)
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> Iterator for VectorIter<'_, M, T> {
    type Item = Result<T>;
    fn next(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            let item = self.load(self.front);
            self.front += 1;
            item
        })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = usize::try_from(self.back - self.front).unwrap_or(usize::MAX);
        (n, Some(n))
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> DoubleEndedIterator for VectorIter<'_, M, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            self.back -= 1;
            self.load(self.back)
        })
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> ExactSizeIterator for VectorIter<'_, M, T> {}
impl<M: GuestMem + ?Sized, T: GuestType> FusedIterator for VectorIter<'_, M, T> {}

// ---------------------------------------------------------------------------------------------
// vector_map
// ---------------------------------------------------------------------------------------------

/// View over an `eastl::vector_map<K, V>`: a vector of `pair<K, V>` sorted by key.
///
/// Lookups use the same lower-bound binary search as EASTL (`find` = `lower_bound` followed by
/// `!(key < it->first)`), so the probe sequence and the result for any key — including on
/// unsorted/corrupt data — match the guest. Only keys are loaded while searching.
pub struct EastlVectorMap<'m, M: ?Sized, K, V> {
    vec: EastlVector<'m, M, (K, V)>,
}

impl<'m, M: GuestMem + ?Sized, K: GuestType + Ord, V: GuestType> EastlVectorMap<'m, M, K, V> {
    pub const KIND: &'static str = "eastl::vector_map";

    pub fn read(mem: &'m M, addr: GuestAddr) -> Result<Self> {
        EastlVector::read(mem, addr).map(|vec| Self { vec })
    }

    pub fn refresh(&self) -> Result<Self> {
        self.vec.refresh().map(|vec| Self { vec })
    }

    /// The underlying `vector<pair<K, V>>`.
    pub fn as_vector(&self) -> &EastlVector<'m, M, (K, V)> {
        &self.vec
    }

    pub fn len(&self) -> u64 {
        self.vec.len()
    }

    pub fn is_empty(&self) -> bool {
        self.vec.is_empty()
    }

    /// Load the `(key, value)` pair at `index`.
    pub fn entry(&self, index: u64) -> Result<Option<(K, V)>> {
        self.vec.get(index)
    }

    /// Load only the key at `index`.
    pub fn key_at(&self, index: u64) -> Result<K> {
        let p = self.vec.element_ptr(index).ok_or(Error::IndexOutOfRange {
            index,
            len: self.len(),
        })?;
        K::read_from(self.vec.mem, p.addr())
    }

    /// Pointer to the value stored at `index` (for in-place reads/writes).
    pub fn value_ptr_at(&self, index: u64) -> Option<GuestPtr<V>> {
        use crate::ptr::PairLayout;
        self.vec
            .element_ptr(index)?
            .field(<(K, V)>::SECOND_OFFSET)
    }

    /// First index whose key is not ordered before the target, as decided by `cmp`, which
    /// returns the ordering of an element key relative to the target.
    pub fn lower_bound_by<F: FnMut(&K) -> Ordering>(&self, mut cmp: F) -> Result<u64> {
        self.partition_point(|k| cmp(k) == Ordering::Less)
    }

    /// First index whose key is ordered after the target (see [`lower_bound_by`](Self::lower_bound_by)).
    pub fn upper_bound_by<F: FnMut(&K) -> Ordering>(&self, mut cmp: F) -> Result<u64> {
        self.partition_point(|k| cmp(k) != Ordering::Greater)
    }

    /// `lower_bound(key)`.
    pub fn lower_bound(&self, key: &K) -> Result<u64> {
        self.lower_bound_by(|k| k.cmp(key))
    }

    /// `upper_bound(key)`.
    pub fn upper_bound(&self, key: &K) -> Result<u64> {
        self.upper_bound_by(|k| k.cmp(key))
    }

    /// Index of the entry matching `cmp`, if any.
    pub fn find_index_by<F: FnMut(&K) -> Ordering>(&self, mut cmp: F) -> Result<Option<u64>> {
        let i = self.lower_bound_by(&mut cmp)?;
        if i < self.len() && cmp(&self.key_at(i)?) == Ordering::Equal {
            Ok(Some(i))
        } else {
            Ok(None)
        }
    }

    /// Index of `key`, if present.
    pub fn find_index(&self, key: &K) -> Result<Option<u64>> {
        self.find_index_by(|k| k.cmp(key))
    }

    /// Value for `key`, if present.
    pub fn find(&self, key: &K) -> Result<Option<V>> {
        self.find_ptr(key)?
            .map(|p| V::read_from(self.vec.mem, p.addr()))
            .transpose()
    }

    /// Pointer to the value for `key`, if present.
    pub fn find_ptr(&self, key: &K) -> Result<Option<GuestPtr<V>>> {
        Ok(self
            .find_index(key)?
            .and_then(|i| self.value_ptr_at(i)))
    }

    pub fn contains_key(&self, key: &K) -> Result<bool> {
        self.find_index(key).map(|i| i.is_some())
    }

    /// Iterate over `(key, value)` pairs in storage order.
    pub fn iter(&self) -> VectorIter<'m, M, (K, V)> {
        self.vec.iter()
    }

    /// Load all keys in storage order.
    pub fn keys(&self) -> Result<Vec<K>> {
        (0..self.len()).map(|i| self.key_at(i)).collect()
    }

    /// `true` if keys are strictly increasing (the `vector_map` invariant).
    pub fn is_sorted(&self) -> Result<bool> {
        let keys = self.keys()?;
        Ok(keys.windows(2).all(|w| w[0] < w[1]))
    }

    /// EASTL/STL-style `partition_point` (identical probe order to `eastl::lower_bound`).
    fn partition_point<F: FnMut(&K) -> bool>(&self, mut pred: F) -> Result<u64> {
        let (mut first, mut count) = (0u64, self.len());
        while count > 0 {
            let step = count / 2;
            let mid = first + step;
            if pred(&self.key_at(mid)?) {
                first = mid + 1;
                count -= step + 1;
            } else {
                count = step;
            }
        }
        Ok(first)
    }
}

impl<M: ?Sized, K, V> Clone for EastlVectorMap<'_, M, K, V> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M: ?Sized, K, V> Copy for EastlVectorMap<'_, M, K, V> {}

impl<M: ?Sized, K, V> fmt::Debug for EastlVectorMap<'_, M, K, V> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("EastlVectorMap").field(&self.vec).finish()
    }
}

// ---------------------------------------------------------------------------------------------
// deque
// ---------------------------------------------------------------------------------------------

/// Default `kDequeSubarraySize` EASTL picks for an element of `elem_size` bytes.
pub const fn default_subarray_len(elem_size: u64) -> u64 {
    match elem_size {
        0..=4 => 64,
        5..=8 => 32,
        9..=16 => 16,
        17..=32 => 8,
        _ => 4,
    }
}

/// An `eastl::DequeIterator` (32 bytes).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct DequeIterator {
    /// `mpCurrent @0`
    pub current: GuestAddr,
    /// `mpBegin @8` — start of the current subarray.
    pub begin: GuestAddr,
    /// `mpEnd @16` — one past the end of the current subarray.
    pub end: GuestAddr,
    /// `mpCurrentArrayPtr @24` — slot in the pointer array holding `begin`.
    pub current_array_ptr: GuestAddr,
}

impl DequeIterator {
    pub const OFFSET_CURRENT: u64 = 0;
    pub const OFFSET_BEGIN: u64 = 8;
    pub const OFFSET_END: u64 = 16;
    pub const OFFSET_CURRENT_ARRAY_PTR: u64 = 24;

    pub fn is_null(&self) -> bool {
        *self == Self::default()
    }
}

impl GuestType for DequeIterator {
    const SIZE: u64 = 32;
    const ALIGN: u64 = 8;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        let [current, begin, end, current_array_ptr] = read_slots::<4, _>(mem, addr)?;
        Ok(Self {
            current,
            begin,
            end,
            current_array_ptr,
        })
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        [self.current, self.begin, self.end, self.current_array_ptr]
            .iter()
            .enumerate()
            .try_for_each(|(i, p)| mem.write(addr.offset(i as u64 * PTR)?, p))
    }
}

/// View over an `eastl::deque<T>` header.
///
/// The subarray length is derived from the begin iterator (`mpEnd - mpBegin`), so non-default
/// `kDequeSubarraySize` template arguments are handled automatically.
pub struct EastlDeque<'m, M: ?Sized, T> {
    mem: &'m M,
    addr: GuestAddr,
    ptr_array: GuestAddr,
    ptr_array_size: u64,
    it_begin: DequeIterator,
    it_end: DequeIterator,
    subarray_len: u64,
    begin_offset: u64,
    len: u64,
    _elem: PhantomData<fn() -> T>,
}

impl<'m, M: GuestMem + ?Sized, T: GuestType> EastlDeque<'m, M, T> {
    pub const KIND: &'static str = "eastl::deque";
    pub const OFFSET_PTR_ARRAY: u64 = 0;
    pub const OFFSET_PTR_ARRAY_SIZE: u64 = 8;
    pub const OFFSET_IT_BEGIN: u64 = 16;
    pub const OFFSET_IT_END: u64 = 48;
    pub const HEADER_SIZE: u64 = 80;

    /// Load and validate the header at `addr`.
    pub fn read(mem: &'m M, addr: GuestAddr) -> Result<Self> {
        if T::SIZE == 0 {
            return Err(Error::ZeroSizedType);
        }
        let [ptr_array, size] = read_slots::<2, _>(mem, addr)?;
        let ptr_array_size = size.get();
        let it_begin: DequeIterator = mem.read(addr.offset(Self::OFFSET_IT_BEGIN)?)?;
        let it_end: DequeIterator = mem.read(addr.offset(Self::OFFSET_IT_END)?)?;
        let err = |reason| corrupt(Self::KIND, addr, reason);

        let mut deque = Self {
            mem,
            addr,
            ptr_array,
            ptr_array_size,
            it_begin,
            it_end,
            subarray_len: default_subarray_len(T::SIZE),
            begin_offset: 0,
            len: 0,
            _elem: PhantomData,
        };
        // A zero-filled header (never initialised / moved-from) is an empty deque.
        if ptr_array.is_null() && ptr_array_size == 0 && it_begin.is_null() && it_end.is_null() {
            return Ok(deque);
        }

        let sub_bytes = it_begin
            .begin
            .distance_to(it_begin.end)
            .filter(|&b| b > 0 && !it_begin.begin.is_null())
            .ok_or_else(|| err("begin iterator has an empty or inverted subarray"))?;
        if !sub_bytes.is_multiple_of(T::SIZE) {
            return Err(err("subarray size is not a multiple of the element size"));
        }
        if it_end.begin.distance_to(it_end.end) != Some(sub_bytes) || it_end.begin.is_null() {
            return Err(err("begin/end iterators disagree on subarray size"));
        }
        let offset_in = |it: &DequeIterator| -> Result<u64> {
            let bytes = it
                .begin
                .distance_to(it.current)
                .filter(|&b| b <= sub_bytes)
                .ok_or_else(|| err("iterator current outside its subarray"))?;
            if !bytes.is_multiple_of(T::SIZE) {
                return Err(err("iterator current is not element-aligned"));
            }
            Ok(bytes / T::SIZE)
        };
        let begin_offset = offset_in(&it_begin)?;
        let end_offset = offset_in(&it_end)?;

        let array_bytes = it_begin
            .current_array_ptr
            .distance_to(it_end.current_array_ptr)
            .ok_or_else(|| err("end iterator's array slot precedes begin's"))?;
        if !array_bytes.is_multiple_of(PTR) || !it_begin.current_array_ptr.is_aligned(PTR) {
            return Err(err("pointer-array slot is misaligned"));
        }
        if !ptr_array.is_null() {
            let table_end = ptr_array_size
                .checked_mul(PTR)
                .and_then(|b| ptr_array.checked_add(b))
                .ok_or_else(|| err("pointer array size overflows"))?;
            let inside = |p: GuestAddr| p >= ptr_array && p < table_end;
            if !inside(it_begin.current_array_ptr) || !inside(it_end.current_array_ptr) {
                return Err(err("iterator array slot outside the pointer array"));
            }
        }
        if mem.read::<GuestAddr>(it_begin.current_array_ptr)? != it_begin.begin
            || mem.read::<GuestAddr>(it_end.current_array_ptr)? != it_end.begin
        {
            return Err(err("pointer array does not reference the iterator subarrays"));
        }

        let subarray_len = sub_bytes / T::SIZE;
        let len = (array_bytes / PTR)
            .checked_mul(subarray_len)
            .and_then(|n| n.checked_add(end_offset))
            .and_then(|n| n.checked_sub(begin_offset))
            .ok_or_else(|| err("end iterator precedes begin iterator"))?;

        deque.subarray_len = subarray_len;
        deque.begin_offset = begin_offset;
        deque.len = len;
        Ok(deque)
    }

    pub fn refresh(&self) -> Result<Self> {
        Self::read(self.mem, self.addr)
    }

    pub fn addr(&self) -> GuestAddr {
        self.addr
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Elements per subarray.
    pub fn subarray_len(&self) -> u64 {
        self.subarray_len
    }

    /// `mpPtrArray`.
    pub fn ptr_array(&self) -> GuestAddr {
        self.ptr_array
    }

    /// `mnPtrArraySize` (number of slots).
    pub fn ptr_array_size(&self) -> u64 {
        self.ptr_array_size
    }

    /// `mItBegin`.
    pub fn begin_iter(&self) -> DequeIterator {
        self.it_begin
    }

    /// `mItEnd`.
    pub fn end_iter(&self) -> DequeIterator {
        self.it_end
    }

    /// Address of element `index` (reads one pointer-array slot); `Ok(None)` if out of range.
    pub fn element_addr(&self, index: u64) -> Result<Option<GuestAddr>> {
        if index >= self.len {
            return Ok(None);
        }
        let off = self.begin_offset + index;
        let (block, slot) = (off / self.subarray_len, off % self.subarray_len);
        let base = if block == 0 {
            self.it_begin.begin
        } else {
            let slot_addr = self.it_begin.current_array_ptr.offset(block * PTR)?;
            self.mem
                .read_ptr(slot_addr)?
                .ok_or_else(|| corrupt(Self::KIND, self.addr, "null subarray pointer"))?
        };
        base.offset(slot * T::SIZE).map(Some)
    }

    /// Load element `index`; `Ok(None)` if out of range.
    pub fn get(&self, index: u64) -> Result<Option<T>> {
        self.element_addr(index)?
            .map(|a| T::read_from(self.mem, a))
            .transpose()
    }

    pub fn front(&self) -> Result<Option<T>> {
        self.get(0)
    }

    pub fn back(&self) -> Result<Option<T>> {
        match self.len.checked_sub(1) {
            Some(i) => self.get(i),
            None => Ok(None),
        }
    }

    /// Overwrite element `index` in place.
    pub fn set(&self, index: u64, value: &T) -> Result<()> {
        let a = self.element_addr(index)?.ok_or(Error::IndexOutOfRange {
            index,
            len: self.len,
        })?;
        value.write_to(self.mem, a)
    }

    /// Iterate front to back.
    pub fn iter(&self) -> DequeIter<'_, 'm, M, T> {
        DequeIter {
            deque: self,
            front: 0,
            back: self.len,
        }
    }

    pub fn to_vec(&self) -> Result<Vec<T>> {
        self.iter().collect()
    }
}

impl<M: ?Sized, T> fmt::Debug for EastlDeque<'_, M, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EastlDeque")
            .field("addr", &self.addr)
            .field("ptr_array", &self.ptr_array)
            .field("ptr_array_size", &self.ptr_array_size)
            .field("it_begin", &self.it_begin)
            .field("it_end", &self.it_end)
            .field("subarray_len", &self.subarray_len)
            .field("len", &self.len)
            .finish()
    }
}

/// Iterator over an [`EastlDeque`]; yields `Result<T>` per element.
pub struct DequeIter<'d, 'm, M: ?Sized, T> {
    deque: &'d EastlDeque<'m, M, T>,
    front: u64,
    back: u64,
}

impl<M: GuestMem + ?Sized, T: GuestType> DequeIter<'_, '_, M, T> {
    fn load(&self, index: u64) -> Result<T> {
        let addr = self.deque.element_addr(index)?.ok_or(Error::IndexOutOfRange {
            index,
            len: self.deque.len,
        })?;
        T::read_from(self.deque.mem, addr)
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> Iterator for DequeIter<'_, '_, M, T> {
    type Item = Result<T>;
    fn next(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            let item = self.load(self.front);
            self.front += 1;
            item
        })
    }
    fn size_hint(&self) -> (usize, Option<usize>) {
        let n = usize::try_from(self.back - self.front).unwrap_or(usize::MAX);
        (n, Some(n))
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> DoubleEndedIterator for DequeIter<'_, '_, M, T> {
    fn next_back(&mut self) -> Option<Self::Item> {
        (self.front < self.back).then(|| {
            self.back -= 1;
            self.load(self.back)
        })
    }
}

impl<M: GuestMem + ?Sized, T: GuestType> ExactSizeIterator for DequeIter<'_, '_, M, T> {}
impl<M: GuestMem + ?Sized, T: GuestType> FusedIterator for DequeIter<'_, '_, M, T> {}

// ---------------------------------------------------------------------------------------------
// string / string16
// ---------------------------------------------------------------------------------------------

mod sealed {
    pub trait Sealed {}
    impl Sealed for u8 {}
    impl Sealed for u16 {}
}

/// Code unit of an EASTL string: `u8` (UTF-8 `char`) or `u16` (UTF-16LE `char16_t`).
pub trait CodeUnit: GuestType + Copy + sealed::Sealed {
    const KIND: &'static str;
    fn from_le_bytes(bytes: &[u8]) -> Vec<Self>;
    fn decode(units: &[Self], addr: GuestAddr) -> Result<String>;
    fn decode_lossy(units: &[Self]) -> String;
}

impl CodeUnit for u8 {
    const KIND: &'static str = "eastl::string";
    fn from_le_bytes(bytes: &[u8]) -> Vec<Self> {
        bytes.to_vec()
    }
    fn decode(units: &[Self], addr: GuestAddr) -> Result<String> {
        std::str::from_utf8(units)
            .map(str::to_owned)
            .map_err(|e| Error::InvalidUtf8 {
                addr: addr.get(),
                valid_up_to: e.valid_up_to(),
            })
    }
    fn decode_lossy(units: &[Self]) -> String {
        String::from_utf8_lossy(units).into_owned()
    }
}

impl CodeUnit for u16 {
    const KIND: &'static str = "eastl::string16";
    fn from_le_bytes(bytes: &[u8]) -> Vec<Self> {
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_le_bytes(c))
            .collect()
    }
    fn decode(units: &[Self], addr: GuestAddr) -> Result<String> {
        String::from_utf16(units).map_err(|_| Error::InvalidUtf16 { addr: addr.get() })
    }
    fn decode_lossy(units: &[Self]) -> String {
        String::from_utf16_lossy(units)
    }
}

/// Default cap on the number of bytes a string view will copy out of the guest (16 MiB).
pub const DEFAULT_MAX_STRING_BYTES: u64 = 16 << 20;

/// View over an `eastl::basic_string<C>` header (`mpBegin @0`, `mpEnd @8`).
pub struct EastlBasicString<'m, M: ?Sized, C> {
    mem: &'m M,
    addr: GuestAddr,
    begin: GuestAddr,
    end: GuestAddr,
    len: u64,
    max_bytes: u64,
    _unit: PhantomData<fn() -> C>,
}

/// `eastl::string` (UTF-8).
pub type EastlString<'m, M> = EastlBasicString<'m, M, u8>;
/// `eastl::string16` (UTF-16LE).
pub type EastlString16<'m, M> = EastlBasicString<'m, M, u16>;

impl<'m, M: GuestMem + ?Sized, C: CodeUnit> EastlBasicString<'m, M, C> {
    pub const OFFSET_BEGIN: u64 = 0;
    pub const OFFSET_END: u64 = 8;

    /// Load and validate the header at `addr`.
    pub fn read(mem: &'m M, addr: GuestAddr) -> Result<Self> {
        let [begin, end] = read_slots::<2, _>(mem, addr)?;
        let len = span_len(C::KIND, addr, begin, end, C::SIZE)?;
        Ok(Self {
            mem,
            addr,
            begin,
            end,
            len,
            max_bytes: DEFAULT_MAX_STRING_BYTES,
            _unit: PhantomData,
        })
    }

    /// Change the copy-out safety limit (bytes).
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    pub fn refresh(&self) -> Result<Self> {
        Self::read(self.mem, self.addr).map(|s| s.with_max_bytes(self.max_bytes))
    }

    pub fn addr(&self) -> GuestAddr {
        self.addr
    }

    pub fn begin_ptr(&self) -> GuestPtr<C> {
        GuestPtr::new(self.begin)
    }

    pub fn end_ptr(&self) -> GuestPtr<C> {
        GuestPtr::new(self.end)
    }

    /// Length in code units (excluding the terminator).
    pub fn len(&self) -> u64 {
        self.len
    }

    /// Length in bytes.
    pub fn len_bytes(&self) -> u64 {
        self.len * C::SIZE
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Copy the code units out of the guest.
    pub fn code_units(&self) -> Result<Vec<C>> {
        let n = self.len_bytes();
        let too_large = Error::TooLarge {
            len: n,
            limit: self.max_bytes,
        };
        if n > self.max_bytes {
            return Err(too_large);
        }
        let n = usize::try_from(n).map_err(|_| too_large)?;
        if n == 0 {
            return Ok(Vec::new());
        }
        let bytes = self.mem.read_vec(self.begin.get(), n)?;
        Ok(C::from_le_bytes(&bytes))
    }

    /// Strictly decode the contents.
    pub fn decode(&self) -> Result<String> {
        C::decode(&self.code_units()?, self.begin)
    }

    /// Decode, replacing invalid sequences with U+FFFD.
    pub fn decode_lossy(&self) -> Result<String> {
        self.code_units().map(|u| C::decode_lossy(&u))
    }
}

impl<M: ?Sized, C> Clone for EastlBasicString<'_, M, C> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<M: ?Sized, C> Copy for EastlBasicString<'_, M, C> {}

impl<M: ?Sized, C> fmt::Debug for EastlBasicString<'_, M, C> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EastlBasicString")
            .field("addr", &self.addr)
            .field("begin", &self.begin)
            .field("end", &self.end)
            .field("len", &self.len)
            .finish()
    }
}

// ---------------------------------------------------------------------------------------------
// AutoRefCount / vtables
// ---------------------------------------------------------------------------------------------

/// `EA::AutoRefCount<T>`: a single intrusive-refcounted object pointer (`mpObject @0`).
pub struct AutoRefCount<T> {
    ptr: GuestPtr<T>,
}

impl<T> AutoRefCount<T> {
    pub const OFFSET_OBJECT: u64 = 0;

    pub const fn new(ptr: GuestPtr<T>) -> Self {
        Self { ptr }
    }

    pub const fn null() -> Self {
        Self::new(GuestPtr::null())
    }

    /// Load the smart pointer stored at `addr`.
    pub fn read<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        mem.read(addr)
    }

    /// The object pointer, or `None` if null.
    pub fn get(&self) -> Option<GuestPtr<T>> {
        self.ptr.non_null()
    }

    pub fn is_null(&self) -> bool {
        self.ptr.is_null()
    }

    /// The object's primary vtable, or `None` if the pointer is null.
    pub fn vtable<M: GuestMem + ?Sized>(&self, mem: &M) -> Result<Option<Vtable>> {
        self.get()
            .map(|p| Vtable::of(mem, p.addr()))
            .transpose()
    }
}

impl<T: GuestType> AutoRefCount<T> {
    /// Load the pointee, or `None` if null.
    pub fn object<M: GuestMem + ?Sized>(&self, mem: &M) -> Result<Option<T>> {
        self.get().map(|p| p.read(mem)).transpose()
    }
}

impl<T> GuestType for AutoRefCount<T> {
    const SIZE: u64 = 8;
    const ALIGN: u64 = 8;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        GuestPtr::read_from(mem, addr).map(Self::new)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        self.ptr.write_to(mem, addr)
    }
}

impl<T> Clone for AutoRefCount<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for AutoRefCount<T> {}
impl<T> PartialEq for AutoRefCount<T> {
    fn eq(&self, other: &Self) -> bool {
        self.ptr == other.ptr
    }
}
impl<T> Eq for AutoRefCount<T> {}
impl<T> Default for AutoRefCount<T> {
    fn default() -> Self {
        Self::null()
    }
}
impl<T> fmt::Debug for AutoRefCount<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("AutoRefCount").field(&self.ptr).finish()
    }
}

/// An object's Itanium-ABI vtable pointer, with helpers to read virtual-function slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Vtable {
    object: GuestAddr,
    vptr: GuestAddr,
}

impl Vtable {
    pub const KIND: &'static str = "vtable";
    pub const SLOT_SIZE: u64 = PTR;
    /// `offset_to_top` lives two slots before the address point.
    pub const OFFSET_TO_TOP: i64 = -16;
    /// The `std::type_info*` lives one slot before the address point.
    pub const OFFSET_TYPEINFO: i64 = -8;

    /// Read the primary vptr (`@0`) of `object`.
    pub fn of<M: GuestMem + ?Sized>(mem: &M, object: GuestAddr) -> Result<Self> {
        Self::of_at(mem, object, 0)
    }

    /// Read a secondary vptr stored at `object + vptr_offset` (multiple inheritance).
    pub fn of_at<M: GuestMem + ?Sized>(
        mem: &M,
        object: GuestAddr,
        vptr_offset: u64,
    ) -> Result<Self> {
        let object = object.require_non_null()?;
        let vptr = mem
            .read_ptr(object.offset(vptr_offset)?)?
            .ok_or_else(|| corrupt(Self::KIND, object, "null vptr"))?;
        Ok(Self { object, vptr })
    }

    pub fn object(&self) -> GuestAddr {
        self.object
    }

    /// The vtable address point.
    pub fn vptr(&self) -> GuestAddr {
        self.vptr
    }

    /// Slot index for a byte offset into the vtable (as seen in `call [vptr + 0x18]`).
    pub const fn slot_index(byte_offset: u64) -> Option<u64> {
        if byte_offset.is_multiple_of(Self::SLOT_SIZE) {
            Some(byte_offset / Self::SLOT_SIZE)
        } else {
            None
        }
    }

    /// Function pointer in virtual slot `index`.
    pub fn slot<M: GuestMem + ?Sized>(&self, mem: &M, index: u64) -> Result<GuestAddr> {
        let off = index
            .checked_mul(Self::SLOT_SIZE)
            .ok_or(Error::AddressOverflow {
                addr: self.vptr.get(),
            })?;
        self.slot_at_offset(mem, off)
    }

    /// Function pointer at `vptr + byte_offset`; the offset must be slot-aligned.
    pub fn slot_at_offset<M: GuestMem + ?Sized>(
        &self,
        mem: &M,
        byte_offset: u64,
    ) -> Result<GuestAddr> {
        let addr = self.vptr.offset(byte_offset)?;
        if Self::slot_index(byte_offset).is_none() {
            return Err(Error::Misaligned {
                addr: addr.get(),
                align: Self::SLOT_SIZE,
            });
        }
        mem.read(addr)
    }

    /// `offset_to_top` (non-zero for secondary-base vptrs).
    pub fn offset_to_top<M: GuestMem + ?Sized>(&self, mem: &M) -> Result<i64> {
        let addr = self
            .vptr
            .checked_offset(Self::OFFSET_TO_TOP)
            .ok_or(Error::AddressOverflow {
                addr: self.vptr.get(),
            })?;
        mem.read(addr)
    }

    /// RTTI `type_info` pointer, or `None` if compiled without RTTI.
    pub fn type_info<M: GuestMem + ?Sized>(&self, mem: &M) -> Result<Option<GuestAddr>> {
        let addr = self
            .vptr
            .checked_offset(Self::OFFSET_TYPEINFO)
            .ok_or(Error::AddressOverflow {
                addr: self.vptr.get(),
            })?;
        mem.read_ptr(addr)
    }
}

// ---------------------------------------------------------------------------------------------
// fixture builders
// ---------------------------------------------------------------------------------------------

/// Builders that lay EASTL containers out inside an allocating fixture (e.g. [`crate::VecMem`]),
/// for unit tests in any crate. Every function returns the address of the container header.
pub mod build {
    use super::*;

    fn alloc_header<A: GuestMem + GuestAlloc + ?Sized>(mem: &A, size: u64) -> Result<GuestAddr> {
        mem.alloc(size, PTR).map(GuestAddr::new)
    }

    fn write_slots<A: GuestMem + ?Sized>(mem: &A, at: GuestAddr, slots: &[GuestAddr]) -> Result<()> {
        slots
            .iter()
            .enumerate()
            .try_for_each(|(i, p)| mem.write(at.offset(i as u64 * PTR)?, p))
    }

    fn alloc_array<A, T>(mem: &A, items: &[T], capacity: u64) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        T: GuestType,
    {
        let bytes = capacity
            .checked_mul(T::SIZE)
            .ok_or(Error::OutOfMemory {
                requested: u64::MAX,
            })?;
        let base = GuestAddr::new(mem.alloc(bytes, T::ALIGN)?);
        items
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| v.write_to(mem, base.offset(i as u64 * T::SIZE)?))?;
        Ok(base)
    }

    /// Write a raw 3-pointer vector header (useful for corrupt-header tests).
    pub fn vector_header<A: GuestMem + GuestAlloc + ?Sized>(
        mem: &A,
        begin: GuestAddr,
        end: GuestAddr,
        capacity: GuestAddr,
    ) -> Result<GuestAddr> {
        let hdr = alloc_header(mem, 24)?;
        write_slots(mem, hdr, &[begin, end, capacity])?;
        Ok(hdr)
    }

    /// `eastl::vector<T>` holding `items` with capacity == size (null pointers when empty).
    pub fn vector<A, T>(mem: &A, items: &[T]) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        T: GuestType,
    {
        vector_with_capacity(mem, items, items.len() as u64)
    }

    /// `eastl::vector<T>` holding `items` with `capacity` elements reserved.
    pub fn vector_with_capacity<A, T>(mem: &A, items: &[T], capacity: u64) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        T: GuestType,
    {
        let len = items.len() as u64;
        if capacity < len {
            return Err(Error::TooLarge {
                len,
                limit: capacity,
            });
        }
        if capacity == 0 {
            return vector_header(mem, GuestAddr::NULL, GuestAddr::NULL, GuestAddr::NULL);
        }
        let begin = alloc_array(mem, items, capacity)?;
        let end = begin.offset(len * T::SIZE)?;
        let cap = begin.offset(capacity * T::SIZE)?;
        vector_header(mem, begin, end, cap)
    }

    /// `eastl::vector_map<K, V>`: entries are sorted by key; duplicate keys keep the first.
    pub fn vector_map<A, K, V>(mem: &A, entries: &[(K, V)]) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        K: GuestType + Ord + Clone,
        V: GuestType + Clone,
    {
        let mut sorted = entries.to_vec();
        sorted.sort_by(|a, b| a.0.cmp(&b.0));
        sorted.dedup_by(|later, earlier| later.0 == earlier.0);
        vector(mem, &sorted)
    }

    fn basic_string<A, C>(mem: &A, units: &[C]) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        C: CodeUnit + Default,
    {
        let len = units.len() as u64;
        let begin = alloc_array(mem, units, len + 1)?; // + NUL terminator (already zeroed)
        let end = begin.offset(len * C::SIZE)?;
        // Third slot (capacity) is not interpreted by the readers; point it past the terminator.
        let hdr = alloc_header(mem, 24)?;
        write_slots(mem, hdr, &[begin, end, end.offset(C::SIZE)?])?;
        Ok(hdr)
    }

    /// NUL-terminated `eastl::string`.
    pub fn string<A: GuestMem + GuestAlloc + ?Sized>(mem: &A, s: &str) -> Result<GuestAddr> {
        basic_string(mem, s.as_bytes())
    }

    /// NUL-terminated `eastl::string16` (UTF-16LE).
    pub fn string16<A: GuestMem + GuestAlloc + ?Sized>(mem: &A, s: &str) -> Result<GuestAddr> {
        basic_string(mem, &s.encode_utf16().collect::<Vec<_>>())
    }

    /// `eastl::string16` from raw code units (e.g. lone surrogates).
    pub fn string16_units<A: GuestMem + GuestAlloc + ?Sized>(
        mem: &A,
        units: &[u16],
    ) -> Result<GuestAddr> {
        basic_string(mem, units)
    }

    /// `eastl::deque<T>` with `subarray_len` elements per block, whose first element sits at
    /// `start_offset` inside the first block (as after `pop_front`/`push_front`). One spare
    /// pointer-array slot is reserved on each side.
    pub fn deque<A, T>(
        mem: &A,
        items: &[T],
        subarray_len: u64,
        start_offset: u64,
    ) -> Result<GuestAddr>
    where
        A: GuestMem + GuestAlloc + ?Sized,
        T: GuestType,
    {
        if T::SIZE == 0 {
            return Err(Error::ZeroSizedType);
        }
        if subarray_len == 0 || start_offset >= subarray_len {
            return Err(Error::IndexOutOfRange {
                index: start_offset,
                len: subarray_len,
            });
        }
        let total = start_offset + items.len() as u64;
        let blocks = total / subarray_len + 1;
        let ptr_array_size = blocks + 2;
        let ptr_array = alloc_header(mem, ptr_array_size * PTR)?;
        let subarrays = (0..blocks)
            .map(|b| {
                let arr = alloc_array::<A, T>(mem, &[], subarray_len)?;
                mem.write(ptr_array.offset((1 + b) * PTR)?, &arr)?;
                Ok(arr)
            })
            .collect::<Result<Vec<_>>>()?;
        let elem_addr = |off: u64| subarrays[(off / subarray_len) as usize]
            .offset((off % subarray_len) * T::SIZE);
        items
            .iter()
            .enumerate()
            .try_for_each(|(i, v)| v.write_to(mem, elem_addr(start_offset + i as u64)?))?;

        let iter_at = |off: u64| -> Result<DequeIterator> {
            let block = off / subarray_len;
            let begin = subarrays[block as usize];
            Ok(DequeIterator {
                current: elem_addr(off)?,
                begin,
                end: begin.offset(subarray_len * T::SIZE)?,
                current_array_ptr: ptr_array.offset((1 + block) * PTR)?,
            })
        };
        let hdr = alloc_header(mem, 80)?;
        write_slots(mem, hdr, &[ptr_array, GuestAddr::new(ptr_array_size)])?;
        mem.write(hdr.offset(16)?, &iter_at(start_offset)?)?;
        mem.write(hdr.offset(48)?, &iter_at(total)?)?;
        Ok(hdr)
    }

    /// A polymorphic object of `object_size` bytes whose vptr points at a fresh Itanium vtable
    /// (`offset_to_top = 0`, null `type_info`) holding `slots`. Returns the object address.
    pub fn object_with_vtable<A: GuestMem + GuestAlloc + ?Sized>(
        mem: &A,
        slots: &[u64],
        object_size: u64,
    ) -> Result<GuestAddr> {
        let table = alloc_header(mem, (slots.len() as u64 + 2) * PTR)?;
        let vptr = table.offset(2 * PTR)?;
        slots
            .iter()
            .enumerate()
            .try_for_each(|(i, &s)| mem.write(vptr.offset(i as u64 * PTR)?, &s))?;
        let obj = alloc_header(mem, object_size.max(PTR))?;
        mem.write(obj, &vptr)?;
        Ok(obj)
    }
}

#[cfg(test)]
mod tests {
    use super::build;
    use super::*;
    use crate::mem::VecMem;
    use crate::ptr::GuestBytes;

    fn mem() -> VecMem {
        VecMem::new(0x4000_0000, 0x1_0000)
    }

    // ----- vector -----------------------------------------------------------------------------

    #[test]
    fn vector_basic_access() {
        let m = mem();
        let hdr = build::vector(&m, &[1u32, 2, 3, 4]).unwrap();
        let v = EastlVector::<_, u32>::read(&m, hdr).unwrap();
        assert_eq!(v.addr(), hdr);
        assert_eq!(v.len(), 4);
        assert!(!v.is_empty());
        assert_eq!(v.capacity(), 4);
        assert_eq!(v.get(0).unwrap(), Some(1));
        assert_eq!(v.get(3).unwrap(), Some(4));
        assert_eq!(v.get(4).unwrap(), None);
        assert_eq!(v.get(u64::MAX).unwrap(), None);
        assert_eq!(v.first().unwrap(), Some(1));
        assert_eq!(v.last().unwrap(), Some(4));
        assert_eq!(v.to_vec().unwrap(), vec![1, 2, 3, 4]);
        assert_eq!(v.begin_ptr().elements_until(v.end_ptr()), Some(4));
        assert_eq!(v.capacity_ptr(), v.end_ptr());
        assert!(format!("{v:?}").contains("len: 4"));
    }

    #[test]
    fn vector_header_offsets_are_lp64() {
        let m = mem();
        let hdr = build::vector_with_capacity(&m, &[7u64, 8], 5).unwrap();
        let begin = m.ld64(hdr.get()).unwrap();
        assert_eq!(m.ld64(hdr.get() + 8).unwrap(), begin + 16);
        assert_eq!(m.ld64(hdr.get() + 16).unwrap(), begin + 40);
        assert_eq!(m.ld64(begin + 8).unwrap(), 8);
        let v = EastlVector::<_, u64>::read(&m, hdr).unwrap();
        assert_eq!((v.len(), v.capacity()), (2, 5));
        assert_eq!(EastlVector::<VecMem, u64>::HEADER_SIZE, 24);
    }

    #[test]
    fn vector_empty_variants() {
        let m = mem();
        // Default-constructed: all null.
        let v = EastlVector::<_, u32>::read(&m, build::vector::<_, u32>(&m, &[]).unwrap()).unwrap();
        assert!(v.is_empty());
        assert_eq!(v.capacity(), 0);
        assert_eq!(v.first().unwrap(), None);
        assert_eq!(v.last().unwrap(), None);
        assert_eq!(v.iter().count(), 0);
        // Cleared but with reserved storage.
        let hdr = build::vector_with_capacity::<_, u32>(&m, &[], 8).unwrap();
        let v = EastlVector::<_, u32>::read(&m, hdr).unwrap();
        assert!(v.is_empty());
        assert_eq!(v.capacity(), 8);
        assert!(matches!(
            build::vector_with_capacity(&m, &[1u8, 2], 1),
            Err(Error::TooLarge { len: 2, limit: 1 })
        ));
    }

    #[test]
    fn vector_iterators_both_ends_and_exact_size() {
        let m = mem();
        let hdr = build::vector(&m, &[10u16, 20, 30, 40, 50]).unwrap();
        let v = EastlVector::<_, u16>::read(&m, hdr).unwrap();
        let mut it = v.iter();
        assert_eq!(it.len(), 5);
        assert_eq!(it.next().unwrap().unwrap(), 10);
        assert_eq!(it.next_back().unwrap().unwrap(), 50);
        assert_eq!(it.len(), 3);
        let rest: Vec<u16> = it.by_ref().map(Result::unwrap).collect();
        assert_eq!(rest, vec![20, 30, 40]);
        assert!(it.next().is_none());
        assert!(it.next_back().is_none());
        let rev: Vec<u16> = v.iter().rev().map(Result::unwrap).collect();
        assert_eq!(rev, vec![50, 40, 30, 20, 10]);
        let via_into: u32 = (&v).into_iter().map(|r| u32::from(r.unwrap())).sum();
        assert_eq!(via_into, 150);
    }

    #[test]
    fn vector_set_and_refresh() {
        let m = mem();
        let hdr = build::vector_with_capacity(&m, &[1i32, 2], 4).unwrap();
        let v = EastlVector::<_, i32>::read(&m, hdr).unwrap();
        v.set(1, &-9).unwrap();
        assert_eq!(v.get(1).unwrap(), Some(-9));
        assert_eq!(
            v.set(2, &0).unwrap_err(),
            Error::IndexOutOfRange { index: 2, len: 2 }
        );
        // Guest push_back: bump mpEnd and write the slot.
        let end = v.end_ptr();
        end.write(&m, &3).unwrap();
        m.st64(hdr.get() + 8, end.checked_add(1).unwrap().addr().get())
            .unwrap();
        assert_eq!(v.len(), 2, "snapshot is unchanged");
        let v2 = v.refresh().unwrap();
        assert_eq!(v2.to_vec().unwrap(), vec![1, -9, 3]);
    }

    #[test]
    fn vector_of_pointers_and_floats() {
        let m = mem();
        let target = build::vector(&m, &[1.5f32, -0.0, f32::INFINITY]).unwrap();
        let fv = EastlVector::<_, f32>::read(&m, target).unwrap();
        assert_eq!(fv.to_vec().unwrap(), vec![1.5, -0.0, f32::INFINITY]);
        let ptrs = [fv.begin_ptr(), GuestPtr::null(), fv.end_ptr()];
        let pv = EastlVector::<_, GuestPtr<f32>>::read(&m, build::vector(&m, &ptrs).unwrap())
            .unwrap();
        assert_eq!(pv.get(0).unwrap().unwrap().read(&m).unwrap(), 1.5);
        assert!(pv.get(1).unwrap().unwrap().is_null());
    }

    #[test]
    fn vector_rejects_corrupt_headers() {
        let m = mem();
        let a = GuestAddr::new(0x4000_8000);
        let at = |o: u64| a.offset(o).unwrap();
        let cases: [(GuestAddr, GuestAddr, GuestAddr, &str); 6] = [
            (at(8), at(0), at(16), "end precedes begin"),
            (at(0), at(16), at(8), "capacity precedes end"),
            (at(0), at(6), at(8), "byte length"),
            (at(0), at(8), at(10), "capacity is not"),
            (GuestAddr::NULL, at(8), at(8), "null begin"),
            (at(0), at(0), GuestAddr::NULL, "capacity precedes end"),
        ];
        for (b, e, c, reason) in cases {
            let hdr = build::vector_header(&m, b, e, c).unwrap();
            match EastlVector::<_, u32>::read(&m, hdr) {
                Err(Error::CorruptContainer { kind, reason: r, .. }) => {
                    assert_eq!(kind, "eastl::vector");
                    assert!(r.contains(reason), "{r} vs {reason}");
                }
                other => panic!("expected corrupt for {reason}, got {other:?}"),
            }
        }
    }

    #[test]
    fn vector_zero_sized_type_is_rejected() {
        let m = mem();
        let hdr = build::vector_header(&m, GuestAddr::NULL, GuestAddr::NULL, GuestAddr::NULL)
            .unwrap();
        assert_eq!(
            EastlVector::<_, GuestBytes<0>>::read(&m, hdr).unwrap_err(),
            Error::ZeroSizedType
        );
    }

    #[test]
    fn vector_with_dangling_storage_faults_per_element() {
        let m = mem();
        let begin = GuestAddr::new(0x10);
        let hdr = build::vector_header(
            &m,
            begin,
            begin.offset(8).unwrap(),
            begin.offset(8).unwrap(),
        )
        .unwrap();
        let v = EastlVector::<_, u32>::read(&m, hdr).unwrap();
        assert_eq!(v.len(), 2);
        assert!(matches!(v.get(0), Err(Error::OutOfBounds { .. })));
        let results: Vec<_> = v.iter().collect();
        assert_eq!(results.len(), 2);
        assert!(results.iter().all(Result::is_err));
        assert!(v.to_vec().is_err());
    }

    #[test]
    fn vector_header_at_bad_address() {
        let m = mem();
        assert!(matches!(
            EastlVector::<_, u8>::read(&m, GuestAddr::new(0x10)),
            Err(Error::OutOfBounds { .. })
        ));
        assert!(matches!(
            EastlVector::<_, u8>::read(&m, GuestAddr::new(u64::MAX - 8)),
            Err(Error::OutOfBounds { .. } | Error::AddressOverflow { .. })
        ));
    }

    // ----- vector_map -------------------------------------------------------------------------

    fn sample_map(m: &VecMem) -> GuestAddr {
        // pair<uint32_t, uint64_t>: 16-byte stride, value at +8.
        let entries: Vec<(u32, u64)> = [5u32, 1, 9, 3, 7]
            .iter()
            .map(|&k| (k, u64::from(k) * 100))
            .collect();
        build::vector_map(m, &entries).unwrap()
    }

    #[test]
    fn vector_map_find_and_bounds() {
        let m = mem();
        let map = EastlVectorMap::<_, u32, u64>::read(&m, sample_map(&m)).unwrap();
        assert_eq!(map.len(), 5);
        assert!(!map.is_empty());
        assert!(map.is_sorted().unwrap());
        assert_eq!(map.keys().unwrap(), vec![1, 3, 5, 7, 9]);
        for k in [1u32, 3, 5, 7, 9] {
            assert_eq!(map.find(&k).unwrap(), Some(u64::from(k) * 100));
            assert!(map.contains_key(&k).unwrap());
        }
        for k in [0u32, 2, 4, 8, 10, u32::MAX] {
            assert_eq!(map.find(&k).unwrap(), None, "key {k}");
        }
        assert_eq!(map.lower_bound(&0).unwrap(), 0);
        assert_eq!(map.lower_bound(&4).unwrap(), 2);
        assert_eq!(map.lower_bound(&5).unwrap(), 2);
        assert_eq!(map.upper_bound(&5).unwrap(), 3);
        assert_eq!(map.lower_bound(&10).unwrap(), 5);
        assert_eq!(map.find_index(&9).unwrap(), Some(4));
        assert_eq!(map.entry(1).unwrap(), Some((3, 300)));
        assert_eq!(map.entry(5).unwrap(), None);
        assert!(matches!(
            map.key_at(5),
            Err(Error::IndexOutOfRange { index: 5, len: 5 })
        ));
    }

    #[test]
    fn vector_map_pair_layout_and_value_ptr_writes() {
        let m = mem();
        let hdr = sample_map(&m);
        let map = EastlVectorMap::<_, u32, u64>::read(&m, hdr).unwrap();
        let v = map.as_vector();
        // stride 16, value at +8
        let e0 = v.element_ptr(0).unwrap().addr();
        assert_eq!(v.element_ptr(1).unwrap().addr(), e0.offset(16).unwrap());
        assert_eq!(map.value_ptr_at(0).unwrap().addr(), e0.offset(8).unwrap());
        assert_eq!(map.value_ptr_at(5), None);
        let p = map.find_ptr(&7).unwrap().unwrap();
        p.write(&m, &0xFEED).unwrap();
        assert_eq!(map.find(&7).unwrap(), Some(0xFEED));
        assert_eq!(map.find_ptr(&8).unwrap(), None);
        let all: Vec<(u32, u64)> = map.iter().map(Result::unwrap).collect();
        assert_eq!(all[3], (7, 0xFEED));
    }

    #[test]
    fn vector_map_custom_comparator() {
        let m = mem();
        // Keys stored descending (as with eastl::greater<K>).
        let hdr = build::vector(&m, &[(9u16, 1u8), (6, 2), (2, 3)]).unwrap();
        let map = EastlVectorMap::<_, u16, u8>::read(&m, hdr).unwrap();
        let desc = |target: u16| move |k: &u16| target.cmp(k);
        assert_eq!(map.find_index_by(desc(6)).unwrap(), Some(1));
        assert_eq!(map.find_index_by(desc(7)).unwrap(), None);
        assert_eq!(map.lower_bound_by(desc(7)).unwrap(), 1);
        assert_eq!(map.upper_bound_by(desc(6)).unwrap(), 2);
        assert!(!map.is_sorted().unwrap());
    }

    #[test]
    fn vector_map_dedups_and_handles_empty_and_single() {
        let m = mem();
        let hdr = build::vector_map(&m, &[(2u32, 20u32), (1, 10), (2, 99)]).unwrap();
        let map = EastlVectorMap::<_, u32, u32>::read(&m, hdr).unwrap();
        assert_eq!(map.len(), 2);
        assert_eq!(map.find(&2).unwrap(), Some(20), "first duplicate wins");

        let empty = build::vector_map::<_, u32, u32>(&m, &[]).unwrap();
        let map = EastlVectorMap::<_, u32, u32>::read(&m, empty).unwrap();
        assert!(map.is_empty());
        assert_eq!(map.find(&0).unwrap(), None);
        assert_eq!(map.lower_bound(&0).unwrap(), 0);
        assert!(map.is_sorted().unwrap());

        let one = build::vector_map(&m, &[(42u64, 7u8)]).unwrap();
        let map = EastlVectorMap::<_, u64, u8>::read(&m, one).unwrap();
        assert_eq!(map.find(&42).unwrap(), Some(7));
        assert_eq!(map.find(&41).unwrap(), None);
        assert_eq!(map.find(&43).unwrap(), None);
        assert!(format!("{map:?}").contains("EastlVectorMap"));
    }

    /// The search must agree with a reference `partition_point` (EASTL lower_bound semantics)
    /// for many sizes and every probe key, including absent ones.
    #[test]
    fn vector_map_matches_reference_lower_bound_exhaustively() {
        let m = VecMem::new(0x1000, 0x4_0000);
        for n in 0..40u32 {
            let keys: Vec<u32> = (0..n).map(|i| i * 3 + 1).collect();
            let entries: Vec<(u32, u32)> = keys.iter().map(|&k| (k, !k)).collect();
            let map =
                EastlVectorMap::<_, u32, u32>::read(&m, build::vector_map(&m, &entries).unwrap())
                    .unwrap();
            for probe in 0..(n * 3 + 3) {
                let expect = keys.partition_point(|&k| k < probe) as u64;
                assert_eq!(map.lower_bound(&probe).unwrap(), expect);
                let found = keys.binary_search(&probe).is_ok().then_some(!probe);
                assert_eq!(map.find(&probe).unwrap(), found);
            }
        }
    }

    #[test]
    fn vector_map_search_counts_only_log_n_key_reads() {
        use std::cell::Cell;
        struct Counting<'a> {
            inner: &'a VecMem,
            reads: Cell<u32>,
        }
        impl GuestMem for Counting<'_> {
            fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<()> {
                self.reads.set(self.reads.get() + 1);
                self.inner.read_bytes(addr, buf)
            }
            fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<()> {
                self.inner.write_bytes(addr, data)
            }
        }
        let m = VecMem::new(0x1000, 0x4_0000);
        let entries: Vec<(u32, u32)> = (0..1024).map(|k| (k, k)).collect();
        let hdr = build::vector_map(&m, &entries).unwrap();
        let c = Counting {
            inner: &m,
            reads: Cell::new(0),
        };
        let map = EastlVectorMap::<_, u32, u32>::read(&c, hdr).unwrap();
        c.reads.set(0);
        assert_eq!(map.find(&777).unwrap(), Some(777));
        // ≤ 11 probes + 1 equality check + 1 value read.
        assert!(c.reads.get() <= 13, "reads = {}", c.reads.get());
    }

    // ----- deque ------------------------------------------------------------------------------

    #[test]
    fn default_subarray_len_matches_eastl_formula() {
        assert_eq!(default_subarray_len(1), 64);
        assert_eq!(default_subarray_len(4), 64);
        assert_eq!(default_subarray_len(8), 32);
        assert_eq!(default_subarray_len(12), 16);
        assert_eq!(default_subarray_len(16), 16);
        assert_eq!(default_subarray_len(32), 8);
        assert_eq!(default_subarray_len(33), 4);
    }

    #[test]
    fn deque_iterator_layout() {
        let m = mem();
        let it = DequeIterator {
            current: GuestAddr(1),
            begin: GuestAddr(2),
            end: GuestAddr(3),
            current_array_ptr: GuestAddr(4),
        };
        let at = GuestAddr::new(m.alloc(32, 8).unwrap());
        m.write(at, &it).unwrap();
        assert_eq!(m.ld64(at.get()).unwrap(), 1);
        assert_eq!(m.ld64(at.get() + 8).unwrap(), 2);
        assert_eq!(m.ld64(at.get() + 16).unwrap(), 3);
        assert_eq!(m.ld64(at.get() + 24).unwrap(), 4);
        assert_eq!(m.read::<DequeIterator>(at).unwrap(), it);
        assert!(DequeIterator::default().is_null());
        assert!(!it.is_null());
    }

    #[test]
    fn deque_spanning_multiple_subarrays_with_offset() {
        let m = mem();
        let items: Vec<u32> = (100..117).collect(); // 17 items
        let hdr = build::deque(&m, &items, 4, 3).unwrap();
        let d = EastlDeque::<_, u32>::read(&m, hdr).unwrap();
        assert_eq!(d.addr(), hdr);
        assert_eq!(d.len(), 17);
        assert_eq!(d.subarray_len(), 4);
        assert!(!d.is_empty());
        // (3 + 17) / 4 + 1 = 6 blocks, plus one spare slot on each side.
        assert_eq!(d.ptr_array_size(), 8);
        assert_eq!(d.to_vec().unwrap(), items);
        assert_eq!(d.front().unwrap(), Some(100));
        assert_eq!(d.back().unwrap(), Some(116));
        assert_eq!(d.get(17).unwrap(), None);
        assert_eq!(d.element_addr(17).unwrap(), None);
        let rev: Vec<u32> = d.iter().rev().map(Result::unwrap).collect();
        assert_eq!(rev, items.iter().rev().copied().collect::<Vec<_>>());
        assert_eq!(d.iter().len(), 17);
        assert_eq!(d.begin_iter().current_array_ptr, d.ptr_array().offset(8).unwrap());
        assert!(format!("{d:?}").contains("subarray_len: 4"));
    }

    #[test]
    fn deque_exact_block_boundaries() {
        let m = mem();
        for (n, start) in [(0usize, 0u64), (4, 0), (8, 0), (3, 1), (1, 3), (5, 3)] {
            let items: Vec<u64> = (0..n as u64).map(|i| i * 11).collect();
            let hdr = build::deque(&m, &items, 4, start).unwrap();
            let d = EastlDeque::<_, u64>::read(&m, hdr).unwrap();
            assert_eq!(d.len(), n as u64, "n={n} start={start}");
            assert_eq!(d.to_vec().unwrap(), items);
            assert_eq!(d.is_empty(), n == 0);
        }
    }

    #[test]
    fn deque_set_and_refresh() {
        let m = mem();
        let hdr = build::deque(&m, &[1u8, 2, 3, 4, 5], 2, 1).unwrap();
        let d = EastlDeque::<_, u8>::read(&m, hdr).unwrap();
        d.set(4, &50).unwrap();
        d.set(0, &10).unwrap();
        assert_eq!(d.to_vec().unwrap(), vec![10, 2, 3, 4, 50]);
        assert_eq!(
            d.set(5, &0).unwrap_err(),
            Error::IndexOutOfRange { index: 5, len: 5 }
        );
        // Guest pop_front within the first block: advance mItBegin.mpCurrent.
        let cur = m.ld64(hdr.get() + 16).unwrap();
        m.st64(hdr.get() + 16, cur + 1).unwrap();
        let d2 = d.refresh().unwrap();
        assert_eq!(d2.to_vec().unwrap(), vec![2, 3, 4, 50]);
    }

    #[test]
    fn deque_with_default_subarray_size_of_struct_elements() {
        let m = mem();
        let items: Vec<GuestBytes<24>> = (0..20u8).map(|i| GuestBytes([i; 24])).collect();
        let sub = default_subarray_len(24);
        assert_eq!(sub, 8);
        let hdr = build::deque(&m, &items, sub, 0).unwrap();
        let d = EastlDeque::<_, GuestBytes<24>>::read(&m, hdr).unwrap();
        assert_eq!(d.subarray_len(), 8);
        assert_eq!(d.get(19).unwrap().unwrap().0[0], 19);
    }

    #[test]
    fn deque_zeroed_header_is_empty() {
        let m = mem();
        let hdr = GuestAddr::new(m.alloc(80, 8).unwrap());
        let d = EastlDeque::<_, u32>::read(&m, hdr).unwrap();
        assert!(d.is_empty());
        assert_eq!(d.front().unwrap(), None);
        assert_eq!(d.back().unwrap(), None);
        assert_eq!(d.subarray_len(), 64);
        assert_eq!(d.iter().count(), 0);
    }

    #[test]
    fn deque_rejects_corruption() {
        let m = mem();
        let fresh = || build::deque(&m, &[1u32, 2, 3, 4, 5, 6], 4, 2).unwrap();
        let expect = |hdr: GuestAddr, needle: &str| match EastlDeque::<_, u32>::read(&m, hdr) {
            Err(Error::CorruptContainer { kind, reason, .. }) => {
                assert_eq!(kind, "eastl::deque");
                assert!(reason.contains(needle), "{reason} vs {needle}");
            }
            other => panic!("expected {needle}, got {other:?}"),
        };
        let poke = |hdr: GuestAddr, off: u64, f: &dyn Fn(u64) -> u64| {
            let a = hdr.get() + off;
            m.st64(a, f(m.ld64(a).unwrap())).unwrap();
        };

        let h = fresh();
        poke(h, 16 + 16, &|v| v + 4); // begin.mpEnd → subarray of 5 elems ≠ end's
        expect(h, "disagree");

        let h = fresh();
        poke(h, 16 + 16, &|v| v - 2); // begin subarray not a multiple of 4
        expect(h, "multiple of the element size");

        let h = fresh();
        poke(h, 16, &|v| v + 2); // begin.mpCurrent misaligned
        expect(h, "element-aligned");

        let h = fresh();
        poke(h, 48, &|v| v + 64); // end.mpCurrent past its subarray
        expect(h, "outside its subarray");

        let h = fresh();
        poke(h, 48 + 24, &|v| v - 24); // end array slot before begin's
        expect(h, "precedes begin's");

        let h = fresh();
        poke(h, 8, &|_| 1); // ptr array too small
        expect(h, "outside the pointer array");

        let h = fresh();
        poke(h, 8, &|_| u64::MAX); // size overflow
        expect(h, "overflows");

        let h = fresh();
        let slot = m.ld64(h.get() + 16 + 24).unwrap();
        m.st64(slot, 0x1234).unwrap(); // pointer array doesn't match iterator
        expect(h, "does not reference");

        let h = fresh();
        poke(h, 16 + 8, &|_| 0); // null begin.mpBegin
        expect(h, "empty or inverted");

        // Same block, end before begin.
        let h = fresh();
        let b = m.ld64(h.get() + 16 + 24).unwrap();
        m.st64(h.get() + 48 + 24, b).unwrap();
        let bb = m.ld64(h.get() + 16 + 8).unwrap();
        m.st64(h.get() + 48 + 8, bb).unwrap();
        m.st64(h.get() + 48 + 16, bb + 16).unwrap();
        m.st64(h.get() + 48, bb).unwrap();
        expect(h, "end iterator precedes begin iterator");
    }

    #[test]
    fn deque_null_subarray_pointer_found_lazily() {
        let m = mem();
        let hdr = build::deque(&m, &[1u16, 2, 3, 4, 5, 6, 7, 8, 9], 4, 0).unwrap();
        let d = EastlDeque::<_, u16>::read(&m, hdr).unwrap();
        // Null out the middle block pointer (block 1): begin/end blocks still validate.
        let slot = d.begin_iter().current_array_ptr.offset(8).unwrap();
        m.st64(slot.get(), 0).unwrap();
        assert_eq!(d.get(0).unwrap(), Some(1));
        assert!(matches!(d.get(4), Err(Error::CorruptContainer { .. })));
        assert_eq!(d.get(8).unwrap(), Some(9));
        let r: Vec<_> = d.iter().collect();
        assert_eq!(r.iter().filter(|x| x.is_err()).count(), 4);
    }

    #[test]
    fn deque_builder_validates_arguments() {
        let m = mem();
        assert!(matches!(
            build::deque(&m, &[1u8], 0, 0),
            Err(Error::IndexOutOfRange { .. })
        ));
        assert!(matches!(
            build::deque(&m, &[1u8], 4, 4),
            Err(Error::IndexOutOfRange { .. })
        ));
        assert_eq!(
            build::deque::<_, GuestBytes<0>>(&m, &[], 4, 0).unwrap_err(),
            Error::ZeroSizedType
        );
        assert_eq!(
            EastlDeque::<_, GuestBytes<0>>::read(&m, GuestAddr::new(0x4000_0000)).unwrap_err(),
            Error::ZeroSizedType
        );
    }

    // ----- strings ----------------------------------------------------------------------------

    #[test]
    fn string_utf8_roundtrip_and_layout() {
        let m = mem();
        let hdr = build::string(&m, "Sim€ity").unwrap();
        let s = EastlString::read(&m, hdr).unwrap();
        assert_eq!(s.addr(), hdr);
        assert_eq!(s.len(), "Sim€ity".len() as u64);
        assert_eq!(s.len_bytes(), s.len());
        assert!(!s.is_empty());
        assert_eq!(s.decode().unwrap(), "Sim€ity");
        assert_eq!(s.decode_lossy().unwrap(), "Sim€ity");
        // NUL terminator present at mpEnd.
        assert_eq!(s.end_ptr().read(&m).unwrap(), 0);
        assert_eq!(s.begin_ptr().read(&m).unwrap(), b'S');
        assert!(format!("{s:?}").contains("EastlBasicString"));
    }

    #[test]
    fn string_empty_and_null() {
        let m = mem();
        let s = EastlString::read(&m, build::string(&m, "").unwrap()).unwrap();
        assert!(s.is_empty());
        assert_eq!(s.decode().unwrap(), "");
        let hdr = build::vector_header(&m, GuestAddr::NULL, GuestAddr::NULL, GuestAddr::NULL)
            .unwrap();
        let s = EastlString::read(&m, hdr).unwrap();
        assert!(s.is_empty());
        assert_eq!(s.code_units().unwrap(), Vec::<u8>::new());
    }

    #[test]
    fn string_invalid_utf8_strict_vs_lossy() {
        let m = mem();
        let begin = GuestAddr::new(m.alloc(4, 1).unwrap());
        m.write_bytes(begin.get(), &[b'o', b'k', 0xFF, b'!']).unwrap();
        let hdr =
            build::vector_header(&m, begin, begin.offset(4).unwrap(), GuestAddr::NULL).unwrap();
        let s = EastlString::read(&m, hdr).unwrap();
        assert_eq!(
            s.decode().unwrap_err(),
            Error::InvalidUtf8 {
                addr: begin.get(),
                valid_up_to: 2
            }
        );
        assert_eq!(s.decode_lossy().unwrap(), "ok\u{FFFD}!");
        assert_eq!(s.code_units().unwrap(), vec![b'o', b'k', 0xFF, b'!']);
    }

    #[test]
    fn string_size_limit() {
        let m = mem();
        let hdr = build::string(&m, "0123456789").unwrap();
        let s = EastlString::read(&m, hdr).unwrap().with_max_bytes(4);
        assert_eq!(
            s.decode().unwrap_err(),
            Error::TooLarge { len: 10, limit: 4 }
        );
        assert_eq!(s.refresh().unwrap().decode().unwrap_err(), s.decode().unwrap_err());
        assert_eq!(s.with_max_bytes(10).decode().unwrap(), "0123456789");
        // A huge corrupt span is refused before any allocation.
        let huge = build::vector_header(
            &m,
            GuestAddr::new(0x1000),
            GuestAddr::new(u64::MAX),
            GuestAddr::NULL,
        )
        .unwrap();
        assert!(matches!(
            EastlString::read(&m, huge).unwrap().decode(),
            Err(Error::TooLarge { .. })
        ));
    }

    #[test]
    fn string_rejects_inverted_span() {
        let m = mem();
        let hdr =
            build::vector_header(&m, GuestAddr::new(0x20), GuestAddr::new(0x10), GuestAddr::NULL)
                .unwrap();
        assert!(matches!(
            EastlString::read(&m, hdr),
            Err(Error::CorruptContainer {
                kind: "eastl::string",
                ..
            })
        ));
    }

    #[test]
    fn string16_utf16le_roundtrip() {
        let m = mem();
        let text = "Région 🏙️";
        let hdr = build::string16(&m, text).unwrap();
        let s = EastlString16::read(&m, hdr).unwrap();
        assert_eq!(s.len(), text.encode_utf16().count() as u64);
        assert_eq!(s.len_bytes(), s.len() * 2);
        assert_eq!(s.decode().unwrap(), text);
        // Little-endian on the wire: 'R' = 0x0052.
        assert_eq!(m.read_vec(s.begin_ptr().addr().get(), 2).unwrap(), vec![0x52, 0]);
        assert_eq!(s.end_ptr().read(&m).unwrap(), 0, "NUL16 terminator");
    }

    #[test]
    fn string16_invalid_and_odd_length() {
        let m = mem();
        let hdr = build::string16_units(&m, &[0x0041, 0xD800, 0x0042]).unwrap();
        let s = EastlString16::read(&m, hdr).unwrap();
        assert!(matches!(s.decode(), Err(Error::InvalidUtf16 { .. })));
        assert_eq!(s.decode_lossy().unwrap(), "A\u{FFFD}B");

        let begin = GuestAddr::new(m.alloc(4, 2).unwrap());
        let odd =
            build::vector_header(&m, begin, begin.offset(3).unwrap(), GuestAddr::NULL).unwrap();
        assert!(matches!(
            EastlString16::read(&m, odd),
            Err(Error::CorruptContainer {
                kind: "eastl::string16",
                ..
            })
        ));
    }

    // ----- AutoRefCount / vtable --------------------------------------------------------------

    #[test]
    fn auto_ref_count_null_and_object() {
        let m = mem();
        let at = GuestAddr::new(m.alloc(8, 8).unwrap());
        let rc: AutoRefCount<u32> = AutoRefCount::read(&m, at).unwrap();
        assert!(rc.is_null());
        assert_eq!(rc, AutoRefCount::default());
        assert_eq!(rc.get(), None);
        assert_eq!(rc.vtable(&m).unwrap(), None);
        assert_eq!(rc.object(&m).unwrap(), None);

        let obj = GuestPtr::<u32>::new(GuestAddr::new(m.alloc(4, 4).unwrap()));
        obj.write(&m, &0xC0FFEE).unwrap();
        m.write(at, &AutoRefCount::new(obj)).unwrap();
        let rc: AutoRefCount<u32> = AutoRefCount::read(&m, at).unwrap();
        assert_eq!(rc.get(), Some(obj));
        assert_eq!(rc.object(&m).unwrap(), Some(0xC0FFEE));
        assert!(format!("{rc:?}").contains("AutoRefCount"));
        // An object whose first 8 bytes are zero has no vptr.
        obj.write(&m, &0).unwrap();
        assert!(matches!(
            rc.vtable(&m),
            Err(Error::CorruptContainer { kind: "vtable", .. })
        ));
    }

    #[test]
    fn vtable_slots_by_index_and_offset() {
        let m = mem();
        let obj = build::object_with_vtable(&m, &[0xA000, 0xA100, 0xA200, 0xA300], 32).unwrap();
        let vt = Vtable::of(&m, obj).unwrap();
        assert_eq!(vt.object(), obj);
        assert_eq!(m.ld64(obj.get()).unwrap(), vt.vptr().get());
        assert_eq!(vt.slot(&m, 0).unwrap(), GuestAddr(0xA000));
        assert_eq!(vt.slot(&m, 3).unwrap(), GuestAddr(0xA300));
        assert_eq!(vt.slot_at_offset(&m, 0x10).unwrap(), GuestAddr(0xA200));
        assert_eq!(Vtable::slot_index(0x18), Some(3));
        assert_eq!(Vtable::slot_index(0x1C), None);
        assert!(matches!(
            vt.slot_at_offset(&m, 0x1C),
            Err(Error::Misaligned { align: 8, .. })
        ));
        assert!(matches!(
            vt.slot(&m, u64::MAX),
            Err(Error::AddressOverflow { .. })
        ));
        assert_eq!(vt.offset_to_top(&m).unwrap(), 0);
        assert_eq!(vt.type_info(&m).unwrap(), None);
    }

    #[test]
    fn vtable_secondary_base_and_errors() {
        let m = mem();
        let obj = build::object_with_vtable(&m, &[1, 2], 24).unwrap();
        // Secondary vptr at +16 with offset_to_top = -16 and a typeinfo pointer.
        let table = GuestAddr::new(m.alloc(24, 8).unwrap());
        m.write(table, &-16i64).unwrap();
        m.write(table.offset(8).unwrap(), &GuestAddr(0x7777)).unwrap();
        m.write(table.offset(16).unwrap(), &0xB0B0u64).unwrap();
        m.write(obj.offset(16).unwrap(), &table.offset(16).unwrap())
            .unwrap();
        let vt2 = Vtable::of_at(&m, obj, 16).unwrap();
        assert_eq!(vt2.offset_to_top(&m).unwrap(), -16);
        assert_eq!(vt2.type_info(&m).unwrap(), Some(GuestAddr(0x7777)));
        assert_eq!(vt2.slot(&m, 0).unwrap(), GuestAddr(0xB0B0));

        assert_eq!(
            Vtable::of(&m, GuestAddr::NULL).unwrap_err(),
            Error::NullPointer
        );
        let blank = GuestAddr::new(m.alloc(8, 8).unwrap());
        assert!(matches!(
            Vtable::of(&m, blank),
            Err(Error::CorruptContainer {
                kind: "vtable",
                reason: "null vptr",
                ..
            })
        ));
        let low = Vtable {
            object: obj,
            vptr: GuestAddr(8),
        };
        assert!(matches!(
            low.offset_to_top(&m),
            Err(Error::AddressOverflow { .. })
        ));
    }
}
