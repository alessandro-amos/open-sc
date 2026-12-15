//! `sc-guest` — Safe guest-memory abstractions and LP64 struct layout helpers for migration.
//!
//! - **Wave:** 1 | **Tier:** M
//! - **Replaces:** Migration guest-memory trait & layouts (hostmem from sc-ffi)
//! - **External deps:** none (pure `std`, `#![forbid(unsafe_code)]`)
//!
//! # Layers
//!
//! 1. [`mem`] — the raw [`GuestMem`] trait (little-endian, `u64` addresses, `&self` stores,
//!    mirroring the `sc-glassbox` / `sc-ffi::hostmem` pattern) but **fallible**: every access
//!    returns [`Result`]. A live host-memory backend simply returns `Ok` and keeps its
//!    acquire/release atomic fast paths by overriding `ld32`/`ld64`/`st32`/`st64`.
//!    [`VecMem`] / [`SliceMem`] are bounds-checked fixtures with a bump allocator
//!    ([`GuestAlloc`]) for unit tests in every crate.
//! 2. [`ptr`] — [`GuestAddr`] / typed [`GuestPtr<T>`] newtypes with checked arithmetic and
//!    `Option`-based null handling, plus the [`GuestType`] trait describing how a value is laid
//!    out in LP64 guest memory.
//! 3. [`eastl`] — clean-room, read-mostly views over the EASTL containers used by
//!    SimCity / Spark / GlassBox (`vector`, `vector_map`, `deque`, `string`, `string16`),
//!    `AutoRefCount<T>` and Itanium-ABI vtables, together with [`eastl::build`] helpers that
//!    lay those containers out inside a fixture for tests.
//!
//! # Example
//!
//! ```
//! use sc_guest::{eastl::{build, EastlVector}, VecMem};
//!
//! let mem = VecMem::new(0x1000, 0x400);
//! let hdr = build::vector(&mem, &[10u32, 20, 30]).unwrap();
//! let v = EastlVector::<_, u32>::read(&mem, hdr).unwrap();
//! assert_eq!(v.len(), 3);
//! assert_eq!(v.get(1).unwrap(), Some(20));
//! ```

#![forbid(unsafe_code)]

use std::fmt;

pub mod eastl;
pub mod mem;
pub mod ptr;

pub use eastl::{
    AutoRefCount, DequeIterator, EastlDeque, EastlString, EastlString16, EastlVector,
    EastlVectorMap, Vtable,
};
pub use mem::{CheckedMem, GuestAlloc, GuestMem, SliceMem, VecMem};
pub use ptr::{GuestAddr, GuestBytes, GuestMemExt, GuestPtr, GuestType, PairLayout};

pub const CRATE_NAME: &str = "sc-guest";
pub const WAVE: u8 = 1;

/// Errors produced while accessing or interpreting guest memory.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    /// An access of `len` bytes at `addr` falls outside the mapped region.
    OutOfBounds { addr: u64, len: u64 },
    /// Address arithmetic starting at `addr` overflowed the 64-bit address space.
    AddressOverflow { addr: u64 },
    /// A null pointer was dereferenced.
    NullPointer,
    /// `addr` is not aligned to `align` bytes where alignment is required.
    Misaligned { addr: u64, align: u64 },
    /// A container header failed a structural invariant (wrong element type, torn read, garbage).
    CorruptContainer {
        kind: &'static str,
        addr: u64,
        reason: &'static str,
    },
    /// An index-based write was out of range.
    IndexOutOfRange { index: u64, len: u64 },
    /// A read would exceed a configured safety limit.
    TooLarge { len: u64, limit: u64 },
    /// Guest bytes at `addr` are not valid UTF-8.
    InvalidUtf8 { addr: u64, valid_up_to: usize },
    /// Guest code units at `addr` are not valid UTF-16.
    InvalidUtf16 { addr: u64 },
    /// A zero-sized element type was used where a stride is required.
    ZeroSizedType,
    /// The fixture allocator ran out of space.
    OutOfMemory { requested: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::OutOfBounds { addr, len } => {
                write!(f, "sc-guest: access of {len} bytes at {addr:#x} is out of bounds")
            }
            Self::AddressOverflow { addr } => {
                write!(f, "sc-guest: address arithmetic overflow from {addr:#x}")
            }
            Self::NullPointer => f.write_str("sc-guest: null pointer dereference"),
            Self::Misaligned { addr, align } => {
                write!(f, "sc-guest: address {addr:#x} is not {align}-byte aligned")
            }
            Self::CorruptContainer { kind, addr, reason } => {
                write!(f, "sc-guest: corrupt {kind} at {addr:#x}: {reason}")
            }
            Self::IndexOutOfRange { index, len } => {
                write!(f, "sc-guest: index {index} out of range for length {len}")
            }
            Self::TooLarge { len, limit } => {
                write!(f, "sc-guest: length {len} exceeds limit {limit}")
            }
            Self::InvalidUtf8 { addr, valid_up_to } => write!(
                f,
                "sc-guest: invalid UTF-8 at {addr:#x} (valid up to byte {valid_up_to})"
            ),
            Self::InvalidUtf16 { addr } => write!(f, "sc-guest: invalid UTF-16 at {addr:#x}"),
            Self::ZeroSizedType => f.write_str("sc-guest: zero-sized element type"),
            Self::OutOfMemory { requested } => {
                write!(f, "sc-guest: fixture allocator exhausted ({requested} bytes requested)")
            }
        }
    }
}

impl std::error::Error for Error {}

pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    //! Cross-module tests: every container through the public re-exports, including
    //! corrupted headers, faults and `dyn GuestMem` usage.

    use super::*;
    use crate::eastl::build;

    fn mem() -> VecMem {
        VecMem::new(0x10_0000, 0x4000)
    }

    #[test]
    fn skeleton_metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-guest");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn error_display_is_informative() {
        let cases = [
            (Error::OutOfBounds { addr: 0x10, len: 4 }, "0x10"),
            (Error::AddressOverflow { addr: u64::MAX }, "overflow"),
            (Error::NullPointer, "null"),
            (Error::Misaligned { addr: 3, align: 8 }, "8-byte"),
            (
                Error::CorruptContainer {
                    kind: "eastl::vector",
                    addr: 0x20,
                    reason: "end < begin",
                },
                "end < begin",
            ),
            (Error::IndexOutOfRange { index: 5, len: 2 }, "index 5"),
            (Error::TooLarge { len: 9, limit: 8 }, "limit 8"),
            (
                Error::InvalidUtf8 {
                    addr: 1,
                    valid_up_to: 2,
                },
                "UTF-8",
            ),
            (Error::InvalidUtf16 { addr: 1 }, "UTF-16"),
            (Error::ZeroSizedType, "zero-sized"),
            (Error::OutOfMemory { requested: 7 }, "7 bytes"),
        ];
        for (err, needle) in cases {
            let s = err.to_string();
            assert!(s.starts_with("sc-guest:"), "{s}");
            assert!(s.contains(needle), "{s} should contain {needle}");
        }
        let boxed: Box<dyn std::error::Error> = Box::new(Error::NullPointer);
        assert!(boxed.to_string().contains("null"));
    }

    #[test]
    fn vector_of_structs_via_guest_bytes_and_element_ptr() {
        let m = mem();
        let items: Vec<GuestBytes<12>> = (0..4u8).map(|i| GuestBytes([i; 12])).collect();
        let hdr = build::vector(&m, &items).unwrap();
        let v = EastlVector::<_, GuestBytes<12>>::read(&m, hdr).unwrap();
        assert_eq!(v.len(), 4);
        // Access a "field" of element 2 at +4 through a typed pointer.
        let field: GuestPtr<u32> = v.element_ptr(2).unwrap().field(4).unwrap();
        assert_eq!(field.read(&m).unwrap(), u32::from_le_bytes([2; 4]));
        field.write(&m, &0xAABB_CCDD).unwrap();
        assert_eq!(v.get(2).unwrap().unwrap().0[4..8], 0xAABB_CCDDu32.to_le_bytes());
    }

    #[test]
    fn containers_work_through_dyn_guest_mem() {
        let m = mem();
        let vh = build::vector(&m, &[1u64, 2, 3]).unwrap();
        let sh = build::string(&m, "hello").unwrap();
        let s16 = build::string16(&m, "wörld").unwrap();
        let dh = build::deque(&m, &[7u16, 8, 9], 2, 1).unwrap();
        let mh = build::vector_map(&m, &[(3u32, 30u32), (1, 10), (2, 20)]).unwrap();

        let d: &dyn GuestMem = &m;
        let v = EastlVector::<_, u64>::read(d, vh).unwrap();
        assert_eq!(v.to_vec().unwrap(), vec![1, 2, 3]);
        assert_eq!(EastlString::read(d, sh).unwrap().decode().unwrap(), "hello");
        assert_eq!(EastlString16::read(d, s16).unwrap().decode().unwrap(), "wörld");
        let dq = EastlDeque::<_, u16>::read(d, dh).unwrap();
        assert_eq!(dq.to_vec().unwrap(), vec![7, 8, 9]);
        let map = EastlVectorMap::<_, u32, u32>::read(d, mh).unwrap();
        assert_eq!(map.find(&2).unwrap(), Some(20));
        assert_eq!(map.find(&4).unwrap(), None);
    }

    #[test]
    fn vector_of_auto_ref_counts_dispatches_through_vtables() {
        let m = mem();
        let objs: Vec<AutoRefCount<GuestBytes<16>>> = [[0x100u64, 0x200], [0x300, 0x400]]
            .iter()
            .map(|slots| {
                let obj = build::object_with_vtable(&m, slots, 16).unwrap();
                AutoRefCount::new(GuestPtr::new(obj))
            })
            .chain(std::iter::once(AutoRefCount::null()))
            .collect();
        let hdr = build::vector(&m, &objs).unwrap();
        let v = EastlVector::<_, AutoRefCount<GuestBytes<16>>>::read(&m, hdr).unwrap();
        let slot1: Vec<Option<u64>> = v
            .iter()
            .map(|r| {
                let rc = r.unwrap();
                rc.vtable(&m)
                    .unwrap()
                    .map(|vt| vt.slot(&m, 1).unwrap().get())
            })
            .collect();
        assert_eq!(slot1, vec![Some(0x200), Some(0x400), None]);
    }

    #[test]
    fn corrupt_headers_are_rejected_not_panicking() {
        let m = mem();
        let hdr = GuestAddr::new(m.alloc(80, 8).unwrap());
        // vector with end < begin
        m.st64(hdr.get(), 0x10_0100).unwrap();
        m.st64(hdr.get() + 8, 0x10_00F0).unwrap();
        m.st64(hdr.get() + 16, 0x10_0200).unwrap();
        assert!(matches!(
            EastlVector::<_, u32>::read(&m, hdr),
            Err(Error::CorruptContainer { .. })
        ));
        // string pointing outside the fixture: header ok, decode faults.
        m.st64(hdr.get(), 0xDEAD_0000).unwrap();
        m.st64(hdr.get() + 8, 0xDEAD_0004).unwrap();
        let s = EastlString::read(&m, hdr).unwrap();
        assert_eq!(s.len(), 4);
        assert!(matches!(s.decode(), Err(Error::OutOfBounds { .. })));
        // header itself unreadable
        assert!(matches!(
            EastlDeque::<_, u32>::read(&m, GuestAddr::new(0x10)),
            Err(Error::OutOfBounds { .. })
        ));
    }

    #[test]
    fn null_header_address_is_a_null_pointer_error() {
        let m = mem();
        assert_eq!(
            EastlVector::<_, u8>::read(&m, GuestAddr::NULL).unwrap_err(),
            Error::NullPointer
        );
        assert_eq!(
            EastlString::read(&m, GuestAddr::NULL).unwrap_err(),
            Error::NullPointer
        );
        assert_eq!(
            EastlDeque::<_, u8>::read(&m, GuestAddr::NULL).unwrap_err(),
            Error::NullPointer
        );
        assert_eq!(
            EastlVectorMap::<_, u8, u8>::read(&m, GuestAddr::NULL).unwrap_err(),
            Error::NullPointer
        );
    }

    #[test]
    fn slice_mem_fixture_hosts_containers_and_releases_buffer() {
        let mut backing = vec![0u8; 0x400];
        {
            let m = SliceMem::new(0x8000, &mut backing[..]);
            let hdr = build::string(&m, "slice").unwrap();
            assert_eq!(EastlString::read(&m, hdr).unwrap().decode().unwrap(), "slice");
        }
        // The terminator-including bytes landed in the borrowed buffer.
        assert!(backing.windows(6).any(|w| w == b"slice\0"));
    }
}
