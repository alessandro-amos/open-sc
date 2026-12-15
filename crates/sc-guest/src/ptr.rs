//! Typed guest addresses and pointers.
//!
//! [`GuestAddr`] is an untyped 64-bit guest address; [`GuestPtr<T>`] adds the pointee type so
//! offset arithmetic is in units of `T` (its LP64 [`GuestType::SIZE`]). All arithmetic is checked
//! and null handling is expressed through `Option` ([`GuestAddr::non_null`]) or
//! [`Error::NullPointer`] on dereference.

use std::fmt;
use std::hash::{Hash, Hasher};
use std::marker::PhantomData;

use crate::mem::GuestMem;
use crate::{Error, Result};

/// Round `value` up to a multiple of `align` (a power of two; `0` is treated as `1`).
/// Returns `None` on overflow.
pub const fn checked_align_up(value: u64, align: u64) -> Option<u64> {
    let align = if align == 0 { 1 } else { align };
    match value.checked_add(align - 1) {
        Some(v) => Some(v & !(align - 1)),
        None => None,
    }
}

/// Const helper for layout computations; panics (at compile time) on overflow.
const fn align_up(value: u64, align: u64) -> u64 {
    match checked_align_up(value, align) {
        Some(v) => v,
        None => panic!("layout overflow"),
    }
}

const fn max(a: u64, b: u64) -> u64 {
    if a > b { a } else { b }
}

/// An untyped 64-bit guest address.
#[derive(Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GuestAddr(pub u64);

impl GuestAddr {
    pub const NULL: Self = Self(0);

    pub const fn new(addr: u64) -> Self {
        Self(addr)
    }

    /// Raw address value.
    pub const fn get(self) -> u64 {
        self.0
    }

    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// `Some(self)` unless null.
    pub const fn non_null(self) -> Option<Self> {
        if self.is_null() { None } else { Some(self) }
    }

    /// `Ok(self)` unless null, in which case [`Error::NullPointer`].
    pub fn require_non_null(self) -> Result<Self> {
        self.non_null().ok_or(Error::NullPointer)
    }

    pub const fn checked_add(self, bytes: u64) -> Option<Self> {
        match self.0.checked_add(bytes) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    pub const fn checked_sub(self, bytes: u64) -> Option<Self> {
        match self.0.checked_sub(bytes) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Signed byte offset.
    pub const fn checked_offset(self, bytes: i64) -> Option<Self> {
        match self.0.checked_add_signed(bytes) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Like [`checked_add`](Self::checked_add) but returns [`Error::AddressOverflow`].
    pub fn offset(self, bytes: u64) -> Result<Self> {
        self.checked_add(bytes)
            .ok_or(Error::AddressOverflow { addr: self.0 })
    }

    /// Bytes from `self` up to `later`, or `None` if `later < self`.
    pub const fn distance_to(self, later: Self) -> Option<u64> {
        later.0.checked_sub(self.0)
    }

    pub const fn is_aligned(self, align: u64) -> bool {
        align == 0 || self.0.is_multiple_of(align)
    }

    pub const fn align_up(self, align: u64) -> Option<Self> {
        match checked_align_up(self.0, align) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    /// Reinterpret as a typed pointer.
    pub const fn cast<T>(self) -> GuestPtr<T> {
        GuestPtr::new(self)
    }
}

impl From<u64> for GuestAddr {
    fn from(v: u64) -> Self {
        Self(v)
    }
}

impl From<GuestAddr> for u64 {
    fn from(a: GuestAddr) -> Self {
        a.0
    }
}

impl fmt::Debug for GuestAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "GuestAddr({:#x})", self.0)
    }
}

impl fmt::Display for GuestAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:#x}", self.0)
    }
}

impl fmt::LowerHex for GuestAddr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::LowerHex::fmt(&self.0, f)
    }
}

/// A value with a fixed LP64 guest layout that can be loaded from / stored to guest memory.
///
/// Implement this for guest structs (reading fields at their offsets) to use them as container
/// elements. `SIZE` must already include tail padding (i.e. be a multiple of `ALIGN`), like C++
/// `sizeof`.
pub trait GuestType: Sized {
    /// `sizeof(T)` in the guest.
    const SIZE: u64;
    /// `alignof(T)` in the guest.
    const ALIGN: u64;

    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self>;
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()>;
}

macro_rules! impl_guest_int {
    ($($t:ty => $n:literal),* $(,)?) => {$(
        impl GuestType for $t {
            const SIZE: u64 = $n;
            const ALIGN: u64 = $n;
            fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
                let mut b = [0u8; $n];
                mem.read_bytes(addr.0, &mut b)?;
                Ok(<$t>::from_le_bytes(b))
            }
            fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
                mem.write_bytes(addr.0, &self.to_le_bytes())
            }
        }
    )*};
}

impl_guest_int!(u8 => 1, i8 => 1, u16 => 2, i16 => 2, u32 => 4, i32 => 4, u64 => 8, i64 => 8);

impl GuestType for f32 {
    const SIZE: u64 = 4;
    const ALIGN: u64 = 4;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        mem.ld_f32(addr.0)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        mem.st_f32(addr.0, *self)
    }
}

impl GuestType for f64 {
    const SIZE: u64 = 8;
    const ALIGN: u64 = 8;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        mem.ld_f64(addr.0)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        mem.st_f64(addr.0, *self)
    }
}

/// C++ `bool`: one byte, any non-zero value reads as `true`, written as `0`/`1`.
impl GuestType for bool {
    const SIZE: u64 = 1;
    const ALIGN: u64 = 1;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        mem.ld8(addr.0).map(|b| b != 0)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        mem.st8(addr.0, u8::from(*self))
    }
}

/// An LP64 pointer slot (8 bytes).
impl GuestType for GuestAddr {
    const SIZE: u64 = 8;
    const ALIGN: u64 = 8;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        mem.ld64(addr.0).map(GuestAddr)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        mem.st64(addr.0, self.0)
    }
}

impl<T> GuestType for GuestPtr<T> {
    const SIZE: u64 = 8;
    const ALIGN: u64 = 8;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        GuestAddr::read_from(mem, addr).map(GuestPtr::new)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        self.addr.write_to(mem, addr)
    }
}

/// Fixed-size arrays: `T[N]` with stride `T::SIZE`.
impl<T: GuestType, const N: usize> GuestType for [T; N] {
    const SIZE: u64 = T::SIZE * N as u64;
    const ALIGN: u64 = T::ALIGN;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        let items = (0..N as u64)
            .map(|i| {
                let a = addr.offset(i * T::SIZE)?;
                T::read_from(mem, a)
            })
            .collect::<Result<Vec<T>>>()?;
        // Exactly N items were collected, so the conversion cannot fail.
        items.try_into().map_err(|_| Error::ZeroSizedType)
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        self.iter()
            .enumerate()
            .try_for_each(|(i, v)| v.write_to(mem, addr.offset(i as u64 * T::SIZE)?))
    }
}

/// `eastl::pair<K, V>` / `std::pair<K, V>` with the C++ LP64 layout: `first` at 0, `second` at
/// the next offset aligned for `V`, total size padded to the max alignment.
impl<K: GuestType, V: GuestType> GuestType for (K, V) {
    const SIZE: u64 = align_up(Self::SECOND_OFFSET + V::SIZE, max(K::ALIGN, V::ALIGN));
    const ALIGN: u64 = max(K::ALIGN, V::ALIGN);
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        let k = K::read_from(mem, addr)?;
        let v = V::read_from(mem, addr.offset(Self::SECOND_OFFSET)?)?;
        Ok((k, v))
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        self.0.write_to(mem, addr)?;
        self.1.write_to(mem, addr.offset(Self::SECOND_OFFSET)?)
    }
}

/// Layout helpers for pairs.
pub trait PairLayout {
    /// Offset of `second` inside the pair.
    const SECOND_OFFSET: u64;
}

impl<K: GuestType, V: GuestType> PairLayout for (K, V) {
    const SECOND_OFFSET: u64 = align_up(K::SIZE, V::ALIGN);
}

/// Opaque `N`-byte blob with alignment 1 — a stand-in element type for structs whose fields you
/// access through [`GuestPtr::field`] rather than decoding whole.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GuestBytes<const N: usize>(pub [u8; N]);

impl<const N: usize> Default for GuestBytes<N> {
    fn default() -> Self {
        Self([0; N])
    }
}

impl<const N: usize> GuestType for GuestBytes<N> {
    const SIZE: u64 = N as u64;
    const ALIGN: u64 = 1;
    fn read_from<M: GuestMem + ?Sized>(mem: &M, addr: GuestAddr) -> Result<Self> {
        let mut b = [0u8; N];
        mem.read_bytes(addr.0, &mut b)?;
        Ok(Self(b))
    }
    fn write_to<M: GuestMem + ?Sized>(&self, mem: &M, addr: GuestAddr) -> Result<()> {
        mem.write_bytes(addr.0, &self.0)
    }
}

/// A typed guest pointer (`T*` in the guest). Arithmetic is in units of `T::SIZE`.
pub struct GuestPtr<T> {
    addr: GuestAddr,
    _pointee: PhantomData<fn() -> T>,
}

impl<T> GuestPtr<T> {
    pub const fn new(addr: GuestAddr) -> Self {
        Self {
            addr,
            _pointee: PhantomData,
        }
    }

    pub const fn null() -> Self {
        Self::new(GuestAddr::NULL)
    }

    pub const fn addr(self) -> GuestAddr {
        self.addr
    }

    pub const fn is_null(self) -> bool {
        self.addr.is_null()
    }

    /// `Some(self)` unless null.
    pub const fn non_null(self) -> Option<Self> {
        if self.is_null() { None } else { Some(self) }
    }

    /// Reinterpret the pointee type.
    pub const fn cast<U>(self) -> GuestPtr<U> {
        GuestPtr::new(self.addr)
    }

    /// Pointer to a field of type `U` at `byte_offset` inside `*self`. `None` on overflow.
    pub const fn field<U>(self, byte_offset: u64) -> Option<GuestPtr<U>> {
        match self.addr.checked_add(byte_offset) {
            Some(a) => Some(GuestPtr::new(a)),
            None => None,
        }
    }
}

impl<T: GuestType> GuestPtr<T> {
    /// `self + count` (in elements). `None` on overflow.
    pub fn checked_add(self, count: u64) -> Option<Self> {
        let bytes = count.checked_mul(T::SIZE)?;
        self.addr.checked_add(bytes).map(Self::new)
    }

    /// `self - count` (in elements). `None` on underflow.
    pub fn checked_sub(self, count: u64) -> Option<Self> {
        let bytes = count.checked_mul(T::SIZE)?;
        self.addr.checked_sub(bytes).map(Self::new)
    }

    /// Signed element offset.
    pub fn checked_offset(self, count: i64) -> Option<Self> {
        let size = i64::try_from(T::SIZE).ok()?;
        let bytes = count.checked_mul(size)?;
        self.addr.checked_offset(bytes).map(Self::new)
    }

    /// Element count from `self` to `end` (`end - self` in C++), or `None` if `end` precedes
    /// `self`, `T` is zero-sized, or the distance is not a whole number of elements.
    pub fn elements_until(self, end: Self) -> Option<u64> {
        let bytes = self.addr.distance_to(end.addr)?;
        if T::SIZE == 0 || !bytes.is_multiple_of(T::SIZE) {
            return None;
        }
        Some(bytes / T::SIZE)
    }

    /// Load `*self`. Null is [`Error::NullPointer`].
    pub fn read<M: GuestMem + ?Sized>(self, mem: &M) -> Result<T> {
        T::read_from(mem, self.addr.require_non_null()?)
    }

    /// Store `*self = *value`. Null is [`Error::NullPointer`].
    pub fn write<M: GuestMem + ?Sized>(self, mem: &M, value: &T) -> Result<()> {
        value.write_to(mem, self.addr.require_non_null()?)
    }

    /// Load `self[index]`.
    pub fn read_at<M: GuestMem + ?Sized>(self, mem: &M, index: u64) -> Result<T> {
        self.require_non_null()?
            .checked_add(index)
            .ok_or(Error::AddressOverflow { addr: self.addr.0 })?
            .read(mem)
    }

    fn require_non_null(self) -> Result<Self> {
        self.non_null().ok_or(Error::NullPointer)
    }
}

// Manual impls so `T` need not be Clone/Eq/etc.
impl<T> Clone for GuestPtr<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T> Copy for GuestPtr<T> {}
impl<T> PartialEq for GuestPtr<T> {
    fn eq(&self, other: &Self) -> bool {
        self.addr == other.addr
    }
}
impl<T> Eq for GuestPtr<T> {}
impl<T> PartialOrd for GuestPtr<T> {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl<T> Ord for GuestPtr<T> {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.addr.cmp(&other.addr)
    }
}
impl<T> Hash for GuestPtr<T> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.addr.hash(state);
    }
}
impl<T> Default for GuestPtr<T> {
    fn default() -> Self {
        Self::null()
    }
}
impl<T> fmt::Debug for GuestPtr<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "GuestPtr<{}>({:#x})",
            std::any::type_name::<T>(),
            self.addr.0
        )
    }
}
impl<T> From<GuestAddr> for GuestPtr<T> {
    fn from(a: GuestAddr) -> Self {
        Self::new(a)
    }
}
impl<T> From<GuestPtr<T>> for GuestAddr {
    fn from(p: GuestPtr<T>) -> Self {
        p.addr
    }
}

/// Typed convenience accessors on any [`GuestMem`] (including `dyn GuestMem`).
pub trait GuestMemExt: GuestMem {
    /// Load a `T` at `addr` (no null check — use [`GuestPtr::read`] for that).
    fn read<T: GuestType>(&self, addr: GuestAddr) -> Result<T> {
        T::read_from(self, addr)
    }

    /// Store a `T` at `addr`.
    fn write<T: GuestType>(&self, addr: GuestAddr, value: &T) -> Result<()> {
        value.write_to(self, addr)
    }

    /// Load the pointer stored at `addr`; `Ok(None)` if it is null.
    fn read_ptr(&self, addr: GuestAddr) -> Result<Option<GuestAddr>> {
        self.read::<GuestAddr>(addr).map(GuestAddr::non_null)
    }
}

impl<M: GuestMem + ?Sized> GuestMemExt for M {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mem::VecMem;

    #[test]
    fn addr_null_and_option_semantics() {
        assert!(GuestAddr::NULL.is_null());
        assert_eq!(GuestAddr::NULL.non_null(), None);
        assert_eq!(GuestAddr(8).non_null(), Some(GuestAddr(8)));
        assert_eq!(GuestAddr::NULL.require_non_null(), Err(Error::NullPointer));
        assert_eq!(GuestAddr::default(), GuestAddr::NULL);
    }

    #[test]
    fn addr_checked_arithmetic() {
        let a = GuestAddr(0x100);
        assert_eq!(a.checked_add(0x10), Some(GuestAddr(0x110)));
        assert_eq!(GuestAddr(u64::MAX).checked_add(1), None);
        assert_eq!(a.checked_sub(0x101), None);
        assert_eq!(a.checked_sub(0x100), Some(GuestAddr::NULL));
        assert_eq!(a.checked_offset(-0x10), Some(GuestAddr(0xF0)));
        assert_eq!(a.checked_offset(-0x101), None);
        assert_eq!(GuestAddr(u64::MAX - 1).checked_offset(2), None);
        assert_eq!(a.offset(8), Ok(GuestAddr(0x108)));
        assert_eq!(
            GuestAddr(u64::MAX).offset(1),
            Err(Error::AddressOverflow { addr: u64::MAX })
        );
        assert_eq!(a.distance_to(GuestAddr(0x180)), Some(0x80));
        assert_eq!(GuestAddr(0x180).distance_to(a), None);
    }

    #[test]
    fn addr_alignment() {
        assert!(GuestAddr(0x18).is_aligned(8));
        assert!(!GuestAddr(0x1C).is_aligned(8));
        assert!(GuestAddr(3).is_aligned(0));
        assert_eq!(GuestAddr(0x19).align_up(8), Some(GuestAddr(0x20)));
        assert_eq!(GuestAddr(0x20).align_up(8), Some(GuestAddr(0x20)));
        assert_eq!(GuestAddr(u64::MAX).align_up(8), None);
        assert_eq!(checked_align_up(5, 0), Some(5));
    }

    #[test]
    fn addr_formatting_and_conversions() {
        let a = GuestAddr::from(0xABCu64);
        assert_eq!(format!("{a}"), "0xabc");
        assert_eq!(format!("{a:?}"), "GuestAddr(0xabc)");
        assert_eq!(format!("{a:x}"), "abc");
        assert_eq!(u64::from(a), 0xABC);
        let p: GuestPtr<u32> = a.cast();
        assert_eq!(GuestAddr::from(p), a);
        assert!(format!("{p:?}").contains("u32"));
    }

    #[test]
    fn primitive_layouts() {
        assert_eq!((u8::SIZE, u16::SIZE, u32::SIZE, u64::SIZE), (1, 2, 4, 8));
        assert_eq!((f32::SIZE, f64::SIZE, bool::SIZE), (4, 8, 1));
        assert_eq!(<GuestPtr<u8>>::SIZE, 8);
        assert_eq!(<[u16; 5]>::SIZE, 10);
        assert_eq!(<[u16; 5]>::ALIGN, 2);
        assert_eq!(<GuestBytes<13>>::SIZE, 13);
    }

    #[test]
    fn pair_layout_matches_cpp() {
        // pair<uint32_t, uint64_t>: second at 8, sizeof 16.
        assert_eq!(<(u32, u64)>::SECOND_OFFSET, 8);
        assert_eq!(<(u32, u64)>::SIZE, 16);
        // pair<uint64_t, uint32_t>: second at 8, sizeof 16 (tail padding).
        assert_eq!(<(u64, u32)>::SECOND_OFFSET, 8);
        assert_eq!(<(u64, u32)>::SIZE, 16);
        // pair<uint32_t, uint32_t>: 8.
        assert_eq!(<(u32, u32)>::SIZE, 8);
        // pair<uint8_t, uint16_t>: second at 2, sizeof 4.
        assert_eq!(<(u8, u16)>::SECOND_OFFSET, 2);
        assert_eq!(<(u8, u16)>::SIZE, 4);
        // pair<uint32_t, void*>
        assert_eq!(<(u32, GuestAddr)>::SIZE, 16);
        assert_eq!(<(u16, u8)>::SIZE, 4);
    }

    #[test]
    fn typed_roundtrips() {
        let m = VecMem::new(0x1000, 128);
        let at = GuestAddr(0x1000);
        m.write(at, &-5i16).unwrap();
        assert_eq!(m.read::<i16>(at).unwrap(), -5);
        m.write(at, &-7i64).unwrap();
        assert_eq!(m.read::<i64>(at).unwrap(), -7);
        m.write(at, &0.75f64).unwrap();
        assert_eq!(m.read::<f64>(at).unwrap(), 0.75);
        m.write(at, &[1u32, 2, 3]).unwrap();
        assert_eq!(m.read::<[u32; 3]>(at).unwrap(), [1, 2, 3]);
        m.write(at, &(7u8, 0x1122u16)).unwrap();
        assert_eq!(m.read_vec(0x1000, 4).unwrap(), vec![7, 0, 0x22, 0x11]);
        assert_eq!(m.read::<(u8, u16)>(at).unwrap(), (7, 0x1122));
        m.write(at, &GuestBytes(*b"xyz")).unwrap();
        assert_eq!(m.read::<GuestBytes<3>>(at).unwrap().0, *b"xyz");
        assert_eq!(GuestBytes::<2>::default().0, [0, 0]);
    }

    #[test]
    fn bool_reads_nonzero_as_true() {
        let m = VecMem::new(0, 4);
        m.st8(0, 2).unwrap();
        assert!(m.read::<bool>(GuestAddr(0)).unwrap());
        m.write(GuestAddr(1), &true).unwrap();
        assert_eq!(m.ld8(1).unwrap(), 1);
        assert!(!m.read::<bool>(GuestAddr(2)).unwrap());
    }

    #[test]
    fn read_ptr_maps_null_to_none() {
        let m = VecMem::new(0, 16);
        assert_eq!(m.read_ptr(GuestAddr(0)).unwrap(), None);
        m.st64(8, 0x1234).unwrap();
        assert_eq!(m.read_ptr(GuestAddr(8)).unwrap(), Some(GuestAddr(0x1234)));
        assert!(m.read_ptr(GuestAddr(12)).is_err());
    }

    #[test]
    fn ptr_element_arithmetic() {
        let p: GuestPtr<u32> = GuestPtr::new(GuestAddr(0x100));
        assert_eq!(p.checked_add(3).unwrap().addr(), GuestAddr(0x10C));
        assert_eq!(p.checked_sub(1).unwrap().addr(), GuestAddr(0xFC));
        assert_eq!(p.checked_offset(-2).unwrap().addr(), GuestAddr(0xF8));
        assert_eq!(p.checked_add(u64::MAX), None);
        assert_eq!(p.checked_sub(0x41), None);
        assert_eq!(p.checked_offset(i64::MIN), None);
        let end = p.checked_add(5).unwrap();
        assert_eq!(p.elements_until(end), Some(5));
        assert_eq!(end.elements_until(p), None);
        let torn: GuestPtr<u32> = GuestPtr::new(GuestAddr(0x102));
        assert_eq!(p.elements_until(torn), None);
        let z: GuestPtr<GuestBytes<0>> = GuestPtr::new(GuestAddr(0));
        assert_eq!(z.elements_until(z), None);
    }

    #[test]
    fn ptr_null_field_cast_and_traits() {
        let p = GuestPtr::<u64>::null();
        assert!(p.is_null());
        assert_eq!(p.non_null(), None);
        assert_eq!(GuestPtr::<u64>::default(), p);
        let q: GuestPtr<u64> = GuestAddr(0x40).into();
        assert_eq!(q.non_null(), Some(q));
        assert!(p < q);
        let f: GuestPtr<u16> = q.field(6).unwrap();
        assert_eq!(f.addr(), GuestAddr(0x46));
        assert_eq!(q.cast::<u8>().addr(), q.addr());
        assert!(GuestPtr::<u8>::new(GuestAddr(u64::MAX)).field::<u8>(1).is_none());
        let set: std::collections::HashSet<_> = [q, q, p].into_iter().collect();
        assert_eq!(set.len(), 2);
    }

    #[test]
    fn ptr_read_write_with_null_checks() {
        let m = VecMem::new(0x200, 64);
        let p: GuestPtr<u32> = GuestPtr::new(GuestAddr(0x200));
        p.write(&m, &99).unwrap();
        assert_eq!(p.read(&m).unwrap(), 99);
        p.checked_add(2).unwrap().write(&m, &7).unwrap();
        assert_eq!(p.read_at(&m, 2).unwrap(), 7);
        assert_eq!(
            GuestPtr::<u32>::null().read(&m).unwrap_err(),
            Error::NullPointer
        );
        assert_eq!(
            GuestPtr::<u32>::null().write(&m, &1).unwrap_err(),
            Error::NullPointer
        );
        assert_eq!(
            GuestPtr::<u32>::null().read_at(&m, 3).unwrap_err(),
            Error::NullPointer
        );
        assert!(matches!(
            p.read_at(&m, u64::MAX),
            Err(Error::AddressOverflow { .. })
        ));
        assert!(matches!(p.read_at(&m, 16), Err(Error::OutOfBounds { .. })));
    }

    #[test]
    fn ptr_to_ptr_roundtrip() {
        let m = VecMem::new(0x10, 32);
        let slot: GuestPtr<GuestPtr<u8>> = GuestPtr::new(GuestAddr(0x10));
        let target: GuestPtr<u8> = GuestPtr::new(GuestAddr(0x20));
        slot.write(&m, &target).unwrap();
        target.write(&m, &0x5A).unwrap();
        assert_eq!(slot.read(&m).unwrap().read(&m).unwrap(), 0x5A);
    }

    #[test]
    fn array_write_out_of_bounds_reports_error() {
        let m = VecMem::new(0, 6);
        assert!(m.write(GuestAddr(0), &[1u32, 2]).is_err());
        assert!(m.read::<[u32; 2]>(GuestAddr(0)).is_err());
        assert_eq!(m.read::<[u32; 0]>(GuestAddr(100)).unwrap(), []);
    }
}
