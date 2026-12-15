//! Raw guest-memory access.
//!
//! [`GuestMem`] follows the shape of the existing `sc_glassbox::mem::GuestMem` /
//! `sc_ffi::hostmem::HostMem` pair — little-endian, raw `u64` guest addresses, stores through
//! `&self` (live guest memory is shared, fixtures use interior mutability) — but every access is
//! fallible. Implementors only provide [`GuestMem::read_bytes`] and [`GuestMem::write_bytes`];
//! the fixed-width loads/stores have default implementations that a live backend can override
//! with its TSO-preserving atomic fast paths (and return `Ok` unconditionally).
//!
//! [`CheckedMem`] (aliased as [`VecMem`] for an owned buffer and [`SliceMem`] for a borrowed one)
//! is the bounds-checked fixture shared by unit tests across the workspace. It also implements
//! [`GuestAlloc`], a tiny bump allocator used by [`crate::eastl::build`].

use std::cell::{Cell, RefCell};

use crate::{Error, Result};

/// Little-endian guest memory addressed by raw 64-bit guest addresses.
///
/// This trait is object safe: `&dyn GuestMem` works everywhere a `&M` is accepted.
pub trait GuestMem {
    /// Copy `buf.len()` bytes starting at `addr` into `buf`.
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<()>;

    /// Copy `data` into guest memory starting at `addr`.
    fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<()>;

    /// Read `len` bytes at `addr` into a fresh `Vec`.
    fn read_vec(&self, addr: u64, len: usize) -> Result<Vec<u8>> {
        let mut buf = vec![0u8; len];
        self.read_bytes(addr, &mut buf)?;
        Ok(buf)
    }

    fn ld8(&self, addr: u64) -> Result<u8> {
        load::<1, _>(self, addr).map(u8::from_le_bytes)
    }
    fn ld16(&self, addr: u64) -> Result<u16> {
        load::<2, _>(self, addr).map(u16::from_le_bytes)
    }
    fn ld32(&self, addr: u64) -> Result<u32> {
        load::<4, _>(self, addr).map(u32::from_le_bytes)
    }
    fn ld64(&self, addr: u64) -> Result<u64> {
        load::<8, _>(self, addr).map(u64::from_le_bytes)
    }
    fn ld_f32(&self, addr: u64) -> Result<f32> {
        self.ld32(addr).map(f32::from_bits)
    }
    fn ld_f64(&self, addr: u64) -> Result<f64> {
        self.ld64(addr).map(f64::from_bits)
    }

    fn st8(&self, addr: u64, val: u8) -> Result<()> {
        self.write_bytes(addr, &val.to_le_bytes())
    }
    fn st16(&self, addr: u64, val: u16) -> Result<()> {
        self.write_bytes(addr, &val.to_le_bytes())
    }
    fn st32(&self, addr: u64, val: u32) -> Result<()> {
        self.write_bytes(addr, &val.to_le_bytes())
    }
    fn st64(&self, addr: u64, val: u64) -> Result<()> {
        self.write_bytes(addr, &val.to_le_bytes())
    }
    fn st_f32(&self, addr: u64, val: f32) -> Result<()> {
        self.st32(addr, val.to_bits())
    }
    fn st_f64(&self, addr: u64, val: f64) -> Result<()> {
        self.st64(addr, val.to_bits())
    }
}

fn load<const N: usize, M: GuestMem + ?Sized>(mem: &M, addr: u64) -> Result<[u8; N]> {
    let mut buf = [0u8; N];
    mem.read_bytes(addr, &mut buf)?;
    Ok(buf)
}

impl<M: GuestMem + ?Sized> GuestMem for &M {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_bytes(addr, buf)
    }
    fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<()> {
        (**self).write_bytes(addr, data)
    }
    // Forward the fixed-width paths too so backend overrides (atomics) are preserved.
    fn ld32(&self, addr: u64) -> Result<u32> {
        (**self).ld32(addr)
    }
    fn ld64(&self, addr: u64) -> Result<u64> {
        (**self).ld64(addr)
    }
    fn st32(&self, addr: u64, val: u32) -> Result<()> {
        (**self).st32(addr, val)
    }
    fn st64(&self, addr: u64, val: u64) -> Result<()> {
        (**self).st64(addr, val)
    }
}

impl<M: GuestMem + ?Sized> GuestMem for Box<M> {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<()> {
        (**self).read_bytes(addr, buf)
    }
    fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<()> {
        (**self).write_bytes(addr, data)
    }
    fn ld32(&self, addr: u64) -> Result<u32> {
        (**self).ld32(addr)
    }
    fn ld64(&self, addr: u64) -> Result<u64> {
        (**self).ld64(addr)
    }
    fn st32(&self, addr: u64, val: u32) -> Result<()> {
        (**self).st32(addr, val)
    }
    fn st64(&self, addr: u64, val: u64) -> Result<()> {
        (**self).st64(addr, val)
    }
}

/// Allocation of guest memory, used by fixture builders.
pub trait GuestAlloc {
    /// Allocate `size` zeroed bytes aligned to `align` (a power of two; `0` means `1`)
    /// and return the guest address.
    fn alloc(&self, size: u64, align: u64) -> Result<u64>;
}

/// Bounds-checked little-endian memory fixture mapped at `[base, base + len)`.
///
/// Reads and writes outside the mapping return [`Error::OutOfBounds`]; nothing panics. Writes go
/// through `&self` (interior mutability) to match the [`GuestMem`] contract. The embedded bump
/// allocator starts at `base` and never frees.
#[derive(Debug)]
pub struct CheckedMem<B> {
    base: u64,
    bytes: RefCell<B>,
    cursor: Cell<u64>,
}

/// Owned fixture backed by a `Vec<u8>`.
pub type VecMem = CheckedMem<Vec<u8>>;

/// Fixture borrowing an existing mutable byte slice.
pub type SliceMem<'a> = CheckedMem<&'a mut [u8]>;

impl VecMem {
    /// Zero-filled fixture of `size` bytes mapped at `base`.
    pub fn new(base: u64, size: usize) -> Self {
        Self::from_bytes(base, vec![0u8; size])
    }

    /// Return the backing buffer.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes.into_inner()
    }
}

impl<'a> SliceMem<'a> {
    /// Map `bytes` at guest address `base`.
    pub fn new(base: u64, bytes: &'a mut [u8]) -> Self {
        Self::from_bytes(base, bytes)
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> CheckedMem<B> {
    /// Map an existing buffer at guest address `base`.
    pub fn from_bytes(base: u64, bytes: B) -> Self {
        Self {
            base,
            bytes: RefCell::new(bytes),
            cursor: Cell::new(base),
        }
    }

    /// First mapped guest address.
    pub fn base(&self) -> u64 {
        self.base
    }

    /// Mapped size in bytes.
    pub fn len(&self) -> usize {
        self.bytes.borrow().as_ref().len()
    }

    /// `true` if nothing is mapped.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// One past the last mapped guest address (saturating).
    pub fn end(&self) -> u64 {
        self.base.saturating_add(self.len() as u64)
    }

    /// `true` if `[addr, addr + len)` lies entirely inside the mapping.
    pub fn contains(&self, addr: u64, len: u64) -> bool {
        self.range(addr, len).is_ok()
    }

    /// Copy of the whole backing buffer (for snapshot assertions).
    pub fn snapshot(&self) -> Vec<u8> {
        self.bytes.borrow().as_ref().to_vec()
    }

    /// Next address the bump allocator would consider.
    pub fn alloc_cursor(&self) -> u64 {
        self.cursor.get()
    }

    /// Move the bump allocator, e.g. to reserve a region written at fixed addresses.
    pub fn set_alloc_cursor(&self, addr: u64) {
        self.cursor.set(addr);
    }

    fn range(&self, addr: u64, len: u64) -> Result<std::ops::Range<usize>> {
        let oob = Error::OutOfBounds { addr, len };
        let start = addr.checked_sub(self.base).ok_or(oob.clone())?;
        let end = start.checked_add(len).ok_or(oob.clone())?;
        if end > self.len() as u64 {
            return Err(oob);
        }
        // Both fit in usize because they are bounded by the buffer length.
        Ok(start as usize..end as usize)
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> GuestMem for CheckedMem<B> {
    fn read_bytes(&self, addr: u64, buf: &mut [u8]) -> Result<()> {
        let r = self.range(addr, buf.len() as u64)?;
        buf.copy_from_slice(&self.bytes.borrow().as_ref()[r]);
        Ok(())
    }

    fn write_bytes(&self, addr: u64, data: &[u8]) -> Result<()> {
        let r = self.range(addr, data.len() as u64)?;
        self.bytes.borrow_mut().as_mut()[r].copy_from_slice(data);
        Ok(())
    }
}

impl<B: AsRef<[u8]> + AsMut<[u8]>> GuestAlloc for CheckedMem<B> {
    fn alloc(&self, size: u64, align: u64) -> Result<u64> {
        let align = align.max(1);
        if !align.is_power_of_two() {
            return Err(Error::Misaligned {
                addr: self.cursor.get(),
                align,
            });
        }
        let oom = Error::OutOfMemory { requested: size };
        let start = self
            .cursor
            .get()
            .checked_add(align - 1)
            .ok_or(oom.clone())?
            & !(align - 1);
        let end = start.checked_add(size).ok_or(oom.clone())?;
        // Zero-size allocations still get a distinct, in-range (or one-past-end) address.
        let r = self.range(start, size).map_err(|_| oom)?;
        self.bytes.borrow_mut().as_mut()[r].fill(0);
        self.cursor.set(end.max(start.saturating_add(1)));
        Ok(start)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_every_width_little_endian() {
        let m = VecMem::new(0x1000, 64);
        m.st8(0x1000, 0xAB).unwrap();
        m.st16(0x1002, 0xBEEF).unwrap();
        m.st32(0x1004, 0xDEAD_BEEF).unwrap();
        m.st64(0x1008, 0x0123_4567_89AB_CDEF).unwrap();
        m.st_f32(0x1010, 1.5).unwrap();
        m.st_f64(0x1018, -2.25).unwrap();

        assert_eq!(m.ld8(0x1000).unwrap(), 0xAB);
        assert_eq!(m.ld16(0x1002).unwrap(), 0xBEEF);
        assert_eq!(m.ld32(0x1004).unwrap(), 0xDEAD_BEEF);
        assert_eq!(m.ld64(0x1008).unwrap(), 0x0123_4567_89AB_CDEF);
        assert_eq!(m.ld_f32(0x1010).unwrap(), 1.5);
        assert_eq!(m.ld_f64(0x1018).unwrap(), -2.25);

        let snap = m.snapshot();
        assert_eq!(&snap[2..4], &[0xEF, 0xBE]);
        assert_eq!(&snap[8..16], &0x0123_4567_89AB_CDEFu64.to_le_bytes());
    }

    #[test]
    fn unaligned_access_is_allowed() {
        let m = VecMem::new(0, 16);
        m.st64(3, u64::MAX - 1).unwrap();
        assert_eq!(m.ld64(3).unwrap(), u64::MAX - 1);
        m.st32(9, 7).unwrap();
        assert_eq!(m.ld32(9).unwrap(), 7);
    }

    #[test]
    fn nan_bits_preserved_through_float_paths() {
        let m = VecMem::new(0, 16);
        let nan = f32::from_bits(0x7FC0_1234);
        m.st_f32(0, nan).unwrap();
        assert_eq!(m.ld32(0).unwrap(), 0x7FC0_1234);
        let nan64 = f64::from_bits(0x7FF8_0000_0000_BEEF);
        m.st_f64(8, nan64).unwrap();
        assert_eq!(m.ld_f64(8).unwrap().to_bits(), 0x7FF8_0000_0000_BEEF);
    }

    #[test]
    fn bounds_are_checked_on_both_edges() {
        let m = VecMem::new(0x100, 8);
        assert!(m.ld64(0x100).is_ok());
        assert_eq!(
            m.ld64(0x101).unwrap_err(),
            Error::OutOfBounds { addr: 0x101, len: 8 }
        );
        assert_eq!(
            m.ld8(0xFF).unwrap_err(),
            Error::OutOfBounds { addr: 0xFF, len: 1 }
        );
        assert!(m.ld8(0x107).is_ok());
        assert!(m.ld8(0x108).is_err());
        assert!(m.st32(0x106, 0).is_err());
        // Failed writes leave memory untouched.
        assert_eq!(m.snapshot(), vec![0; 8]);
        // Zero-length accesses at one-past-end are fine; beyond are not.
        assert!(m.read_bytes(0x108, &mut []).is_ok());
        assert!(m.read_bytes(0x109, &mut []).is_err());
    }

    #[test]
    fn address_wraparound_is_rejected() {
        let m = VecMem::new(u64::MAX - 3, 4);
        assert!(m.ld32(u64::MAX - 3).is_ok());
        assert!(m.ld64(u64::MAX - 3).is_err());
        assert!(m.ld64(u64::MAX).is_err());
        assert_eq!(m.end(), u64::MAX);
        assert!(m.contains(u64::MAX - 3, 4));
        assert!(!m.contains(u64::MAX - 3, 5));
    }

    #[test]
    fn read_vec_and_write_bytes() {
        let m = VecMem::new(0x10, 8);
        m.write_bytes(0x12, b"abc").unwrap();
        assert_eq!(m.read_vec(0x12, 3).unwrap(), b"abc");
        assert_eq!(m.read_vec(0x10, 0).unwrap(), Vec::<u8>::new());
        assert!(m.read_vec(0x16, 3).is_err());
        assert_eq!(m.into_bytes(), vec![0, 0, b'a', b'b', b'c', 0, 0, 0]);
    }

    #[test]
    fn slice_mem_writes_through_to_borrowed_buffer() {
        let mut buf = [0u8; 8];
        {
            let m = SliceMem::new(0x40, &mut buf);
            assert_eq!(m.len(), 8);
            assert!(!m.is_empty());
            assert_eq!(m.base(), 0x40);
            m.st32(0x44, 0x0403_0201).unwrap();
            assert!(m.st32(0x46, 0).is_err());
        }
        assert_eq!(buf, [0, 0, 0, 0, 1, 2, 3, 4]);
    }

    #[test]
    fn empty_fixture() {
        let m = VecMem::new(0x10, 0);
        assert!(m.is_empty());
        assert!(m.ld8(0x10).is_err());
        assert!(m.alloc(1, 1).is_err());
    }

    #[test]
    fn dyn_box_and_ref_forwarding() {
        let m = VecMem::new(0, 16);
        let r: &dyn GuestMem = &m;
        r.st64(0, 42).unwrap();
        let rr = &r;
        assert_eq!(rr.ld64(0).unwrap(), 42);
        let b: Box<dyn GuestMem> = Box::new(VecMem::new(0, 4));
        b.st32(0, 9).unwrap();
        assert_eq!(b.ld32(0).unwrap(), 9);
        assert_eq!(b.ld16(0).unwrap(), 9);
    }

    /// A backend that only overrides the fixed-width paths, like `HostMem`, must keep them.
    #[test]
    fn fixed_width_overrides_are_preserved_through_refs() {
        struct Counting(Cell<u32>);
        impl GuestMem for Counting {
            fn read_bytes(&self, _: u64, buf: &mut [u8]) -> Result<()> {
                buf.fill(0);
                Ok(())
            }
            fn write_bytes(&self, _: u64, _: &[u8]) -> Result<()> {
                Ok(())
            }
            fn ld32(&self, _: u64) -> Result<u32> {
                self.0.set(self.0.get() + 1);
                Ok(0x1234)
            }
        }
        let c = Counting(Cell::new(0));
        let r = &&c;
        assert_eq!(r.ld32(0).unwrap(), 0x1234);
        assert_eq!(r.ld_f32(0).unwrap().to_bits(), 0x1234);
        assert_eq!(c.0.get(), 2);
        assert_eq!(r.ld16(0).unwrap(), 0);
    }

    #[test]
    fn bump_allocator_aligns_zeroes_and_exhausts() {
        let m = VecMem::new(0x1001, 64);
        m.write_bytes(0x1001, &[0xFF; 64]).unwrap();
        let a = m.alloc(3, 1).unwrap();
        assert_eq!(a, 0x1001);
        let b = m.alloc(8, 8).unwrap();
        assert_eq!(b, 0x1008);
        assert_eq!(m.ld64(b).unwrap(), 0, "allocations are zeroed");
        let z1 = m.alloc(0, 4).unwrap();
        let z2 = m.alloc(0, 4).unwrap();
        assert_ne!(z1, z2, "zero-size allocations are distinct");
        assert!(matches!(
            m.alloc(1000, 8),
            Err(Error::OutOfMemory { requested: 1000 })
        ));
        assert!(matches!(m.alloc(1, 3), Err(Error::Misaligned { .. })));
        m.set_alloc_cursor(0x1030);
        assert_eq!(m.alloc_cursor(), 0x1030);
        assert_eq!(m.alloc(16, 16).unwrap(), 0x1030);
        assert_eq!(m.alloc(1, 1).unwrap(), 0x1040, "exactly one byte left");
        assert!(m.alloc(1, 1).is_err(), "region exhausted at 0x1041");
    }

    #[test]
    fn alloc_cursor_overflow_is_oom() {
        let m = VecMem::new(0, 8);
        m.set_alloc_cursor(u64::MAX - 1);
        assert!(matches!(m.alloc(1, 8), Err(Error::OutOfMemory { .. })));
        assert!(matches!(m.alloc(4, 1), Err(Error::OutOfMemory { .. })));
    }
}
