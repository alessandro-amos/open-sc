//! Abstract guest-memory trait so `sc-glassbox` remains 100% `#![forbid(unsafe_code)]`
//! while executing directly over live guest memory in `sc-ffi` or over in-memory fixtures in tests.

#![forbid(unsafe_code)]

pub trait GuestMem {
    fn ld32(&self, addr: u64) -> u32;
    fn ld64(&self, addr: u64) -> u64;
    fn st32(&self, addr: u64, val: u32);
    fn st64(&self, addr: u64, val: u64);
}

/// Deterministic in-memory little-endian fixture for unit tests.
#[cfg(test)]
pub struct SliceMem {
    pub base: u64,
    pub bytes: Vec<u8>,
}

#[cfg(test)]
impl SliceMem {
    pub fn new(base: u64, size: usize) -> Self {
        Self {
            base,
            bytes: vec![0u8; size],
        }
    }

    pub fn write_u32(&mut self, addr: u64, v: u32) {
        let off = (addr - self.base) as usize;
        self.bytes[off..off + 4].copy_from_slice(&v.to_le_bytes());
    }

    pub fn write_u64(&mut self, addr: u64, v: u64) {
        let off = (addr - self.base) as usize;
        self.bytes[off..off + 8].copy_from_slice(&v.to_le_bytes());
    }
}

#[cfg(test)]
impl GuestMem for SliceMem {
    fn ld32(&self, addr: u64) -> u32 {
        let off = (addr - self.base) as usize;
        u32::from_le_bytes(self.bytes[off..off + 4].try_into().unwrap())
    }

    fn ld64(&self, addr: u64) -> u64 {
        let off = (addr - self.base) as usize;
        u64::from_le_bytes(self.bytes[off..off + 8].try_into().unwrap())
    }

    fn st32(&self, _addr: u64, _val: u32) {
        unimplemented!("SliceMem is read-only unless using RefCell");
    }

    fn st64(&self, _addr: u64, _val: u64) {
        unimplemented!("SliceMem is read-only unless using RefCell");
    }
}
