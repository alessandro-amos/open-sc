//! CPU-side dynamic uniform / vertex-index ring allocator with configurable alignment.
//!
//! Batches all uniform uploads across a frame into a single `queue.write_buffer` flush right
//! before command submission, returning aligned byte offsets for dynamic bind group bindings.

#![forbid(unsafe_code)]

/// Monotonic per-frame bump allocator backed by a reusable CPU byte buffer.
#[derive(Debug)]
pub struct FrameRing {
    align: usize,
    data: Vec<u8>,
}

impl FrameRing {
    pub fn new(align: usize, initial_cap: usize) -> Self {
        let align = align.max(1);
        debug_assert!(align.is_power_of_two(), "alignment must be a power of two");
        Self {
            align,
            data: Vec::with_capacity(initial_cap),
        }
    }

    #[inline]
    pub fn reset(&mut self) {
        self.data.clear();
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    /// Appends `bytes` aligned up to `self.align` and returns the starting byte offset.
    pub fn push(&mut self, bytes: &[u8]) -> u32 {
        let mask = self.align - 1;
        let aligned = (self.data.len() + mask) & !mask;
        if aligned > self.data.len() {
            self.data.resize(aligned, 0);
        }
        let off = self.data.len();
        self.data.extend_from_slice(bytes);
        off as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn respects_256_byte_uniform_alignment_and_resets() {
        let mut ring = FrameRing::new(256, 1024);
        assert_eq!(ring.push(&[1, 2, 3, 4]), 0);
        assert_eq!(ring.push(&[5, 6, 7, 8]), 256);
        assert_eq!(ring.push(&[9; 300]), 512);
        assert_eq!(ring.push(&[10]), 1024);
        assert_eq!(&ring.as_bytes()[0..4], &[1, 2, 3, 4]);
        assert_eq!(&ring.as_bytes()[256..260], &[5, 6, 7, 8]);
        assert_eq!(ring.as_bytes()[1024], 10);
        ring.reset();
        assert!(ring.is_empty());
        assert_eq!(ring.push(&[42]), 0);
    }
}
