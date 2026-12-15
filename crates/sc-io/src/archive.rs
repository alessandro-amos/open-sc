//! Windowed sub-streams and checksum helpers.

use crate::stream::{resolve_seek, ReadStream, SeekOrigin};
use crate::{Error, Result};

/// A read-only window over a parent stream.
#[derive(Debug)]
pub struct SubStream<S: ReadStream> {
    inner: S,
    offset: u64,
    len: u64,
    pos: u64,
}

impl<S: ReadStream> SubStream<S> {
    /// Creates a window of `len` bytes starting at `offset`.
    pub fn new(mut inner: S, offset: u64, len: u64) -> Result<Self> {
        let size = inner.size()?;
        let end = offset.checked_add(len);
        if end.is_none_or(|e| e > size) {
            return Err(Error::OutOfBounds { offset, len, size });
        }
        Ok(Self { inner, offset, len, pos: 0 })
    }
}

impl<S: ReadStream> ReadStream for SubStream<S> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let left = self.len.saturating_sub(self.pos);
        let n = (buf.len() as u64).min(left) as usize;
        if n == 0 {
            return Ok(0);
        }
        let abs = i64::try_from(self.offset + self.pos).map_err(|_| Error::InvalidSeek)?;
        self.inner.seek(SeekOrigin::Start, abs)?;
        let got = self.inner.read(&mut buf[..n])?;
        self.pos += got as u64;
        Ok(got)
    }
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64> {
        self.pos = resolve_seek(origin, offset, self.pos, self.len)?;
        Ok(self.pos)
    }
    fn size(&mut self) -> Result<u64> {
        Ok(self.len)
    }
}

/// Verifies the IEEE CRC-32 of `data` against `expected`.
pub fn verify_crc32(data: &[u8], expected: u32) -> Result<()> {
    let actual = sc_kernel::crc::crc32_ieee(data);
    if actual == expected {
        Ok(())
    } else {
        Err(Error::ChecksumMismatch { expected, actual })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::MemoryStream;

    #[test]
    fn window_reads() {
        let m = MemoryStream::from_vec((0..10u8).collect());
        let mut s = SubStream::new(m, 2, 4).unwrap();
        assert_eq!(s.read_to_end().unwrap(), vec![2, 3, 4, 5]);
        assert_eq!(s.size().unwrap(), 4);
    }

    #[test]
    fn window_out_of_bounds() {
        let m = MemoryStream::from_vec(vec![0; 4]);
        assert!(matches!(
            SubStream::new(m, 3, 5),
            Err(Error::OutOfBounds { .. })
        ));
    }

    #[test]
    fn crc_mismatch() {
        let c = sc_kernel::crc::crc32_ieee(b"abc");
        assert!(verify_crc32(b"abc", c).is_ok());
        assert!(verify_crc32(b"abd", c).is_err());
    }
}
