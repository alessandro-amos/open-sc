//! Binary stream traits and adapters.

use crate::{Error, Result};
use sc_kernel::endian::{Endian, EndianInt};

/// Reference point for [`ReadStream::seek`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SeekOrigin {
    /// Offset from the start of the stream.
    Start,
    /// Offset from the current position.
    Current,
    /// Offset from the end of the stream.
    End,
}

/// Computes an absolute position for a seek request.
pub fn resolve_seek(origin: SeekOrigin, offset: i64, pos: u64, size: u64) -> Result<u64> {
    let base: i128 = match origin {
        SeekOrigin::Start => 0,
        SeekOrigin::Current => i128::from(pos),
        SeekOrigin::End => i128::from(size),
    };
    let target = base + i128::from(offset);
    if target < 0 || target > i128::from(u64::MAX) {
        Err(Error::InvalidSeek)
    } else {
        Ok(target as u64)
    }
}

/// A seekable byte source.
pub trait ReadStream {
    /// Reads up to `buf.len()` bytes; returns `0` at end of stream.
    fn read(&mut self, buf: &mut [u8]) -> Result<usize>;
    /// Moves the cursor and returns the new absolute position.
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64>;
    /// Total size of the stream in bytes.
    fn size(&mut self) -> Result<u64>;

    /// Current absolute position.
    fn position(&mut self) -> Result<u64> {
        self.seek(SeekOrigin::Current, 0)
    }

    /// Bytes between the current position and the end.
    fn remaining(&mut self) -> Result<u64> {
        let p = self.position()?;
        let s = self.size()?;
        Ok(s.saturating_sub(p))
    }

    /// Fills `buf` completely or fails with [`Error::UnexpectedEof`].
    fn read_exact(&mut self, buf: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.read(&mut buf[done..])?;
            if n == 0 {
                return Err(Error::UnexpectedEof);
            }
            done += n;
        }
        Ok(())
    }

    /// Reads everything from the current position to the end.
    fn read_to_end(&mut self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut chunk = [0u8; 4096];
        loop {
            let n = self.read(&mut chunk)?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&chunk[..n]);
        }
    }
}

/// A byte sink.
pub trait WriteStream {
    /// Writes some prefix of `buf`; returns the number of bytes accepted.
    fn write(&mut self, buf: &[u8]) -> Result<usize>;
    /// Flushes buffered data.
    fn flush(&mut self) -> Result<()>;

    /// Writes all of `buf` or fails.
    fn write_all(&mut self, buf: &[u8]) -> Result<()> {
        let mut done = 0;
        while done < buf.len() {
            let n = self.write(&buf[done..])?;
            if n == 0 {
                return Err(Error::WriteZero);
            }
            done += n;
        }
        Ok(())
    }
}

impl<S: ReadStream + ?Sized> ReadStream for &mut S {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        (**self).read(buf)
    }
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64> {
        (**self).seek(origin, offset)
    }
    fn size(&mut self) -> Result<u64> {
        (**self).size()
    }
}

impl<S: WriteStream + ?Sized> WriteStream for &mut S {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        (**self).write(buf)
    }
    fn flush(&mut self) -> Result<()> {
        (**self).flush()
    }
}

impl WriteStream for Vec<u8> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        self.extend_from_slice(buf);
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// Width of a string length prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LenPrefix {
    /// One-byte prefix.
    U8,
    /// Two-byte prefix.
    U16,
    /// Four-byte prefix.
    U32,
}

impl LenPrefix {
    /// Largest length representable by this prefix.
    pub const fn max_len(self) -> usize {
        match self {
            LenPrefix::U8 => u8::MAX as usize,
            LenPrefix::U16 => u16::MAX as usize,
            LenPrefix::U32 => u32::MAX as usize,
        }
    }
}

/// Endian-aware primitive and string reads for any [`ReadStream`].
pub trait ReadExt: ReadStream {
    /// Reads an integer of type `T`.
    fn read_int<T: EndianInt>(&mut self, order: Endian) -> Result<T> {
        let mut b = [0u8; 8];
        self.read_exact(&mut b[..T::SIZE])?;
        Ok(T::from_bytes(&b[..T::SIZE], order))
    }
    /// Reads a `u8`.
    fn read_u8(&mut self) -> Result<u8> {
        self.read_int(Endian::Little)
    }
    /// Reads a `u16`.
    fn read_u16(&mut self, order: Endian) -> Result<u16> {
        self.read_int(order)
    }
    /// Reads a `u32`.
    fn read_u32(&mut self, order: Endian) -> Result<u32> {
        self.read_int(order)
    }
    /// Reads a `u64`.
    fn read_u64(&mut self, order: Endian) -> Result<u64> {
        self.read_int(order)
    }
    /// Reads an `i32`.
    fn read_i32(&mut self, order: Endian) -> Result<i32> {
        Ok(self.read_u32(order)? as i32)
    }
    /// Reads an `f32` (IEEE-754 bits).
    fn read_f32(&mut self, order: Endian) -> Result<f32> {
        Ok(f32::from_bits(self.read_u32(order)?))
    }
    /// Reads an `f64` (IEEE-754 bits).
    fn read_f64(&mut self, order: Endian) -> Result<f64> {
        Ok(f64::from_bits(self.read_u64(order)?))
    }
    /// Reads a length prefix.
    fn read_len(&mut self, prefix: LenPrefix, order: Endian) -> Result<usize> {
        Ok(match prefix {
            LenPrefix::U8 => usize::from(self.read_u8()?),
            LenPrefix::U16 => usize::from(self.read_u16(order)?),
            LenPrefix::U32 => self.read_u32(order)? as usize,
        })
    }
    /// Reads a length-prefixed UTF-8 string (length in bytes).
    fn read_string8(&mut self, prefix: LenPrefix, order: Endian) -> Result<String> {
        let len = self.read_len(prefix, order)?;
        if len as u64 > self.remaining()? {
            return Err(Error::UnexpectedEof);
        }
        let mut v = vec![0u8; len];
        self.read_exact(&mut v)?;
        String::from_utf8(v).map_err(|_| Error::InvalidUtf8)
    }
    /// Reads a length-prefixed UTF-16LE string (length in code units).
    fn read_string16(&mut self, prefix: LenPrefix, order: Endian) -> Result<String> {
        let len = self.read_len(prefix, order)?;
        if (len as u64).saturating_mul(2) > self.remaining()? {
            return Err(Error::UnexpectedEof);
        }
        let mut v = vec![0u8; len * 2];
        self.read_exact(&mut v)?;
        let units: Vec<u16> = v
            .as_chunks::<2>().0.iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        String::from_utf16(&units).map_err(|_| Error::InvalidUtf16)
    }
    /// Reads a NUL-terminated UTF-8 string.
    fn read_cstring(&mut self) -> Result<String> {
        let mut v = Vec::new();
        loop {
            let b = self.read_u8()?;
            if b == 0 {
                break;
            }
            v.push(b);
        }
        String::from_utf8(v).map_err(|_| Error::InvalidUtf8)
    }
}

impl<R: ReadStream + ?Sized> ReadExt for R {}

/// Endian-aware primitive and string writes for any [`WriteStream`].
pub trait WriteExt: WriteStream {
    /// Writes an integer of type `T`.
    fn write_int<T: EndianInt>(&mut self, value: T, order: Endian) -> Result<()> {
        let mut b = [0u8; 8];
        value.write_bytes(&mut b[..T::SIZE], order);
        self.write_all(&b[..T::SIZE])
    }
    /// Writes a `u8`.
    fn write_u8(&mut self, v: u8) -> Result<()> {
        self.write_int(v, Endian::Little)
    }
    /// Writes a `u16`.
    fn write_u16(&mut self, v: u16, order: Endian) -> Result<()> {
        self.write_int(v, order)
    }
    /// Writes a `u32`.
    fn write_u32(&mut self, v: u32, order: Endian) -> Result<()> {
        self.write_int(v, order)
    }
    /// Writes a `u64`.
    fn write_u64(&mut self, v: u64, order: Endian) -> Result<()> {
        self.write_int(v, order)
    }
    /// Writes an `i32`.
    fn write_i32(&mut self, v: i32, order: Endian) -> Result<()> {
        self.write_u32(v as u32, order)
    }
    /// Writes an `f32`.
    fn write_f32(&mut self, v: f32, order: Endian) -> Result<()> {
        self.write_u32(v.to_bits(), order)
    }
    /// Writes an `f64`.
    fn write_f64(&mut self, v: f64, order: Endian) -> Result<()> {
        self.write_u64(v.to_bits(), order)
    }
    /// Writes a length prefix, failing if `len` does not fit.
    fn write_len(&mut self, prefix: LenPrefix, len: usize, order: Endian) -> Result<()> {
        if len > prefix.max_len() {
            return Err(Error::StringTooLong(len));
        }
        match prefix {
            LenPrefix::U8 => self.write_u8(len as u8),
            LenPrefix::U16 => self.write_u16(len as u16, order),
            LenPrefix::U32 => self.write_u32(len as u32, order),
        }
    }
    /// Writes a length-prefixed UTF-8 string.
    fn write_string8(&mut self, s: &str, prefix: LenPrefix, order: Endian) -> Result<()> {
        self.write_len(prefix, s.len(), order)?;
        self.write_all(s.as_bytes())
    }
    /// Writes a length-prefixed UTF-16LE string (prefix counts code units).
    fn write_string16(&mut self, s: &str, prefix: LenPrefix, order: Endian) -> Result<()> {
        let units: Vec<u16> = s.encode_utf16().collect();
        self.write_len(prefix, units.len(), order)?;
        let mut bytes = Vec::with_capacity(units.len() * 2);
        for u in units {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        self.write_all(&bytes)
    }
    /// Writes a NUL-terminated UTF-8 string.
    fn write_cstring(&mut self, s: &str) -> Result<()> {
        if s.as_bytes().contains(&0) {
            return Err(Error::InteriorNul);
        }
        self.write_all(s.as_bytes())?;
        self.write_u8(0)
    }
}

impl<W: WriteStream + ?Sized> WriteExt for W {}

/// A growable in-memory read/write stream.
#[derive(Debug, Clone, Default)]
pub struct MemoryStream {
    data: Vec<u8>,
    pos: usize,
}

impl MemoryStream {
    /// Creates an empty stream.
    pub fn new() -> Self {
        Self::default()
    }
    /// Wraps existing bytes with the cursor at zero.
    pub fn from_vec(data: Vec<u8>) -> Self {
        Self { data, pos: 0 }
    }
    /// Borrows the contents.
    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }
    /// Consumes the stream, returning the contents.
    pub fn into_inner(self) -> Vec<u8> {
        self.data
    }
    /// Length in bytes.
    pub fn len(&self) -> usize {
        self.data.len()
    }
    /// Whether the stream holds no bytes.
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }
    /// Truncates or zero-extends to `len` bytes.
    pub fn set_len(&mut self, len: usize) {
        self.data.resize(len, 0);
    }
}

impl ReadStream for MemoryStream {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if self.pos >= self.data.len() {
            return Ok(0);
        }
        let n = buf.len().min(self.data.len() - self.pos);
        buf[..n].copy_from_slice(&self.data[self.pos..self.pos + n]);
        self.pos += n;
        Ok(n)
    }
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64> {
        let t = resolve_seek(origin, offset, self.pos as u64, self.data.len() as u64)?;
        self.pos = usize::try_from(t).map_err(|_| Error::InvalidSeek)?;
        Ok(t)
    }
    fn size(&mut self) -> Result<u64> {
        Ok(self.data.len() as u64)
    }
}

impl WriteStream for MemoryStream {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        let end = self.pos.checked_add(buf.len()).ok_or(Error::InvalidSeek)?;
        if end > self.data.len() {
            self.data.resize(end, 0);
        }
        self.data[self.pos..end].copy_from_slice(buf);
        self.pos = end;
        Ok(buf.len())
    }
    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

/// A read-only stream over a borrowed slice.
#[derive(Debug, Clone)]
pub struct SliceReader<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> SliceReader<'a> {
    /// Creates a reader positioned at the start of `data`.
    pub fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }
    /// The unread tail of the slice.
    pub fn rest(&self) -> &'a [u8] {
        &self.data[self.pos.min(self.data.len())..]
    }
}

impl ReadStream for SliceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        let rest = self.rest();
        let n = buf.len().min(rest.len());
        buf[..n].copy_from_slice(&rest[..n]);
        self.pos += n;
        Ok(n)
    }
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64> {
        let t = resolve_seek(origin, offset, self.pos as u64, self.data.len() as u64)?;
        self.pos = usize::try_from(t).map_err(|_| Error::InvalidSeek)?;
        Ok(t)
    }
    fn size(&mut self) -> Result<u64> {
        Ok(self.data.len() as u64)
    }
}

/// A buffered reader over any [`ReadStream`].
#[derive(Debug)]
pub struct BufStream<S: ReadStream> {
    inner: S,
    buf: Vec<u8>,
    start: usize,
    end: usize,
}

impl<S: ReadStream> BufStream<S> {
    /// Wraps `inner` with an 8 KiB buffer.
    pub fn new(inner: S) -> Self {
        Self::with_capacity(inner, 8192)
    }
    /// Wraps `inner` with a buffer of `cap` bytes (minimum 1).
    pub fn with_capacity(inner: S, cap: usize) -> Self {
        Self { inner, buf: vec![0; cap.max(1)], start: 0, end: 0 }
    }
    /// Returns the wrapped stream; its cursor is ahead of the logical position.
    pub fn into_inner(self) -> S {
        self.inner
    }
}

impl<S: ReadStream> ReadStream for BufStream<S> {
    fn read(&mut self, out: &mut [u8]) -> Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.start == self.end {
            if self.buf.len() <= out.len() {
                return self.inner.read(out);
            }
            let n = self.inner.read(&mut self.buf)?;
            self.start = 0;
            self.end = n;
            if n == 0 {
                return Ok(0);
            }
        }
        let n = out.len().min(self.end - self.start);
        out[..n].copy_from_slice(&self.buf[self.start..self.start + n]);
        self.start += n;
        Ok(n)
    }
    fn seek(&mut self, origin: SeekOrigin, offset: i64) -> Result<u64> {
        let logical = self.position()?;
        let size = self.inner.size()?;
        let target = resolve_seek(origin, offset, logical, size)?;
        let t = i64::try_from(target).map_err(|_| Error::InvalidSeek)?;
        self.start = 0;
        self.end = 0;
        self.inner.seek(SeekOrigin::Start, t)
    }
    fn size(&mut self) -> Result<u64> {
        self.inner.size()
    }
    fn position(&mut self) -> Result<u64> {
        let p = self.inner.position()?;
        Ok(p - (self.end - self.start) as u64)
    }
}

/// A buffered writer; call [`BufWriter::flush`] (or `into_inner`) to push data out.
#[derive(Debug)]
pub struct BufWriter<W: WriteStream> {
    inner: W,
    buf: Vec<u8>,
    cap: usize,
}

impl<W: WriteStream> BufWriter<W> {
    /// Wraps `inner` with a buffer of `cap` bytes (minimum 1).
    pub fn with_capacity(inner: W, cap: usize) -> Self {
        Self { inner, buf: Vec::new(), cap: cap.max(1) }
    }
    /// Number of bytes currently buffered.
    pub fn buffered(&self) -> usize {
        self.buf.len()
    }
    fn drain(&mut self) -> Result<()> {
        if !self.buf.is_empty() {
            self.inner.write_all(&self.buf)?;
            self.buf.clear();
        }
        Ok(())
    }
    /// Flushes and returns the wrapped sink.
    pub fn into_inner(mut self) -> Result<W> {
        self.drain()?;
        self.inner.flush()?;
        Ok(self.inner)
    }
}

impl<W: WriteStream> WriteStream for BufWriter<W> {
    fn write(&mut self, data: &[u8]) -> Result<usize> {
        if self.buf.len() + data.len() > self.cap {
            self.drain()?;
        }
        if data.len() >= self.cap {
            self.inner.write_all(data)?;
        } else {
            self.buf.extend_from_slice(data);
        }
        Ok(data.len())
    }
    fn flush(&mut self) -> Result<()> {
        self.drain()?;
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_roundtrip() {
        let mut m = MemoryStream::new();
        m.write_all(b"hello").unwrap();
        m.seek(SeekOrigin::Start, 0).unwrap();
        let mut b = [0u8; 5];
        m.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"hello");
        assert_eq!(m.read(&mut b).unwrap(), 0);
    }

    #[test]
    fn seek_origins() {
        let mut m = MemoryStream::from_vec(vec![1, 2, 3, 4, 5]);
        assert_eq!(m.seek(SeekOrigin::End, -2).unwrap(), 3);
        assert_eq!(m.read_u8().unwrap(), 4);
        assert_eq!(m.seek(SeekOrigin::Current, -2).unwrap(), 2);
        assert_eq!(m.position().unwrap(), 2);
        assert_eq!(m.remaining().unwrap(), 3);
    }

    #[test]
    fn negative_seek_fails() {
        let mut m = MemoryStream::new();
        assert_eq!(m.seek(SeekOrigin::Start, -1), Err(Error::InvalidSeek));
        assert_eq!(m.seek(SeekOrigin::End, -1), Err(Error::InvalidSeek));
    }

    #[test]
    fn write_past_end_zero_fills() {
        let mut m = MemoryStream::new();
        m.seek(SeekOrigin::Start, 3).unwrap();
        m.write_all(&[9]).unwrap();
        assert_eq!(m.as_slice(), &[0, 0, 0, 9]);
        m.set_len(2);
        assert_eq!(m.len(), 2);
        assert!(!m.is_empty());
    }

    #[test]
    fn slice_reader_eof() {
        let mut r = SliceReader::new(&[1, 2]);
        assert_eq!(r.read_u16(Endian::Little).unwrap(), 0x0201);
        assert_eq!(r.read_u8(), Err(Error::UnexpectedEof));
        assert!(r.rest().is_empty());
    }

    #[test]
    fn endianness() {
        let mut v: Vec<u8> = Vec::new();
        v.write_u32(0x0102_0304, Endian::Big).unwrap();
        v.write_u32(0x0102_0304, Endian::Little).unwrap();
        assert_eq!(v, [1, 2, 3, 4, 4, 3, 2, 1]);
        let mut r = SliceReader::new(&v);
        assert_eq!(r.read_u32(Endian::Big).unwrap(), 0x0102_0304);
        assert_eq!(r.read_u32(Endian::Little).unwrap(), 0x0102_0304);
    }

    #[test]
    fn float_and_signed_roundtrip() {
        let mut m = MemoryStream::new();
        m.write_f32(-1.5, Endian::Little).unwrap();
        m.write_f64(f64::INFINITY, Endian::Big).unwrap();
        m.write_i32(-7, Endian::Big).unwrap();
        m.write_u64(u64::MAX, Endian::Little).unwrap();
        m.seek(SeekOrigin::Start, 0).unwrap();
        assert_eq!(m.read_f32(Endian::Little).unwrap(), -1.5);
        assert_eq!(m.read_f64(Endian::Big).unwrap(), f64::INFINITY);
        assert_eq!(m.read_i32(Endian::Big).unwrap(), -7);
        assert_eq!(m.read_u64(Endian::Little).unwrap(), u64::MAX);
    }

    #[test]
    fn nan_roundtrip_bits() {
        let mut v: Vec<u8> = Vec::new();
        v.write_f32(f32::NAN, Endian::Little).unwrap();
        let mut r = SliceReader::new(&v);
        assert!(r.read_f32(Endian::Little).unwrap().is_nan());
    }

    #[test]
    fn string8_all_prefixes() {
        for p in [LenPrefix::U8, LenPrefix::U16, LenPrefix::U32] {
            let mut m = MemoryStream::new();
            m.write_string8("héllo", p, Endian::Little).unwrap();
            m.seek(SeekOrigin::Start, 0).unwrap();
            assert_eq!(m.read_string8(p, Endian::Little).unwrap(), "héllo");
        }
    }

    #[test]
    fn string_too_long() {
        let s = "a".repeat(256);
        let mut v: Vec<u8> = Vec::new();
        assert_eq!(
            v.write_string8(&s, LenPrefix::U8, Endian::Little),
            Err(Error::StringTooLong(256))
        );
        assert!(v.is_empty());
    }

    #[test]
    fn string16_roundtrip_non_bmp() {
        let s = "a😀é";
        let mut m = MemoryStream::new();
        m.write_string16(s, LenPrefix::U16, Endian::Big).unwrap();
        // 4 code units
        assert_eq!(&m.as_slice()[..2], &[0, 4]);
        m.seek(SeekOrigin::Start, 0).unwrap();
        assert_eq!(m.read_string16(LenPrefix::U16, Endian::Big).unwrap(), s);
    }

    #[test]
    fn invalid_utf8_and_utf16() {
        let mut r = SliceReader::new(&[2, 0xFF, 0xFE]);
        assert_eq!(r.read_string8(LenPrefix::U8, Endian::Little), Err(Error::InvalidUtf8));
        let mut r = SliceReader::new(&[1, 0x00, 0xD8]);
        assert_eq!(r.read_string16(LenPrefix::U8, Endian::Little), Err(Error::InvalidUtf16));
    }

    #[test]
    fn string_length_exceeds_remaining() {
        let mut r = SliceReader::new(&[0xFF, 0xFF, 0xFF, 0xFF, 1]);
        assert_eq!(
            r.read_string8(LenPrefix::U32, Endian::Little),
            Err(Error::UnexpectedEof)
        );
    }

    #[test]
    fn cstring_roundtrip() {
        let mut v: Vec<u8> = Vec::new();
        v.write_cstring("abc").unwrap();
        v.write_cstring("").unwrap();
        assert_eq!(v, b"abc\0\0");
        let mut r = SliceReader::new(&v);
        assert_eq!(r.read_cstring().unwrap(), "abc");
        assert_eq!(r.read_cstring().unwrap(), "");
        assert_eq!(r.read_cstring(), Err(Error::UnexpectedEof));
        assert_eq!(v.write_cstring("a\0b"), Err(Error::InteriorNul));
    }

    #[test]
    fn read_to_end_works() {
        let data: Vec<u8> = (0..10000u32).map(|i| i as u8).collect();
        let mut r = SliceReader::new(&data);
        r.seek(SeekOrigin::Start, 10).unwrap();
        assert_eq!(r.read_to_end().unwrap(), data[10..]);
    }

    #[test]
    fn buf_stream_reads_and_seeks() {
        let data: Vec<u8> = (0..100u8).collect();
        let mut b = BufStream::with_capacity(MemoryStream::from_vec(data), 16);
        assert_eq!(b.read_u8().unwrap(), 0);
        assert_eq!(b.position().unwrap(), 1);
        assert_eq!(b.seek(SeekOrigin::Current, 9).unwrap(), 10);
        assert_eq!(b.read_u8().unwrap(), 10);
        assert_eq!(b.seek(SeekOrigin::End, -1).unwrap(), 99);
        assert_eq!(b.read_u8().unwrap(), 99);
        assert_eq!(b.read_u8(), Err(Error::UnexpectedEof));
        assert_eq!(b.size().unwrap(), 100);
    }

    #[test]
    fn buf_stream_large_read_bypasses_buffer() {
        let data: Vec<u8> = (0..64u8).collect();
        let mut b = BufStream::with_capacity(SliceReader::new(&data), 4);
        let mut out = [0u8; 32];
        b.read_exact(&mut out).unwrap();
        assert_eq!(out[31], 31);
        assert_eq!(b.position().unwrap(), 32);
        let _ = b.into_inner();
    }

    #[test]
    fn buf_writer_buffers_until_flush() {
        let mut w = BufWriter::with_capacity(Vec::<u8>::new(), 8);
        w.write_all(b"abc").unwrap();
        assert_eq!(w.buffered(), 3);
        w.write_all(b"defgh").unwrap();
        w.write_all(b"0123456789").unwrap();
        w.flush().unwrap();
        assert_eq!(w.buffered(), 0);
        assert_eq!(w.into_inner().unwrap(), b"abcdefgh0123456789");
    }

    #[test]
    fn mut_ref_streams() {
        let mut m = MemoryStream::new();
        {
            let r = &mut m;
            r.write_u8(5).unwrap();
        }
        m.seek(SeekOrigin::Start, 0).unwrap();
        let r = &mut m;
        assert_eq!(r.read_u8().unwrap(), 5);
    }

    #[test]
    fn resolve_seek_bounds() {
        assert_eq!(resolve_seek(SeekOrigin::Current, i64::MIN, 0, 0), Err(Error::InvalidSeek));
        assert_eq!(resolve_seek(SeekOrigin::End, 0, 0, u64::MAX), Ok(u64::MAX));
        assert_eq!(
            resolve_seek(SeekOrigin::End, 1, 0, u64::MAX),
            Err(Error::InvalidSeek)
        );
    }
}
