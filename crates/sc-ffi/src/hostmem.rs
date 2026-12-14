//! Live host-memory `GuestMem` implementation matching `runtime/include/sc_mem.h` (`SC_TSO=1`):
//! Acquire atomic loads / Release atomic stores when naturally aligned, unaligned read/write +
//! fence otherwise.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use sc_glassbox::mem::GuestMem;

pub struct HostMem;

impl GuestMem for HostMem {
    #[inline]
    fn ld32(&self, addr: u64) -> u32 {
        let ptr = addr as usize as *const u32;
        if (addr & 3) == 0 {
            // SAFETY: Caller upholds valid guest/host pointer; alignment verified.
            unsafe { AtomicU32::from_ptr(ptr as *mut u32).load(Ordering::Acquire) }
        } else {
            let v = unsafe { ptr.read_unaligned() };
            fence(Ordering::Acquire);
            v
        }
    }

    #[inline]
    fn ld64(&self, addr: u64) -> u64 {
        let ptr = addr as usize as *const u64;
        if (addr & 7) == 0 {
            unsafe { AtomicU64::from_ptr(ptr as *mut u64).load(Ordering::Acquire) }
        } else {
            let v = unsafe { ptr.read_unaligned() };
            fence(Ordering::Acquire);
            v
        }
    }

    #[inline]
    fn st32(&self, addr: u64, val: u32) {
        let ptr = addr as usize as *mut u32;
        if (addr & 3) == 0 {
            unsafe { AtomicU32::from_ptr(ptr).store(val, Ordering::Release) };
        } else {
            fence(Ordering::Release);
            unsafe { ptr.write_unaligned(val) };
        }
    }

    #[inline]
    fn st64(&self, addr: u64, val: u64) {
        let ptr = addr as usize as *mut u64;
        if (addr & 7) == 0 {
            unsafe { AtomicU64::from_ptr(ptr).store(val, Ordering::Release) };
        } else {
            fence(Ordering::Release);
            unsafe { ptr.write_unaligned(val) };
        }
    }
}
