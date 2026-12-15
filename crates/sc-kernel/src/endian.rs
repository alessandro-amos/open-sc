//! Endian helpers: byte swapping, slice readers/writers and a bounds-checked
//! cursor for parsing EA binary formats (DBPF packages, save files, ...).
//!
//! SimCity data is predominantly little-endian; a few formats (and
//! `CRC32Rwstdc`) use big-endian words, so both orders are provided.

use crate::{Error, Result};

/// Byte order selector.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum Endian {
    /// Least-significant byte first (x86, ARM; SimCity's native order).
    #[default]
    Little,
    /// Most-significant byte first (network order).
    Big,
}

impl Endian {
    /// The byte order of the machine running this code.
    #[must_use]
    pub const fn native() -> Self {
        if cfg!(target_endian = "big") { Self::Big } else { Self::Little }
    }
}

/// Integer types that can be read/written in either byte order.
pub trait EndianInt: Copy + Sized {
    /// Size in bytes.
    const SIZE: usize;
    /// Reverses the byte order.
    #[must_use]
    fn swap_bytes(self) -> Self;
    /// Decodes from exactly [`Self::SIZE`] bytes.
    fn from_bytes(bytes: &[u8], order: Endian) -> Self;
    /// Encodes into exactly [`Self::SIZE`] bytes.
    fn write_bytes(self, out: &mut [u8], order: Endian);
}

macro_rules! impl_endian_int {
    ($($t:ty),*) => {$(
        impl EndianInt for $t {
            const SIZE: usize = std::mem::size_of::<$t>();
            fn swap_bytes(self) -> Self { <$t>::swap_bytes(self) }
            fn from_bytes(bytes: &[u8], order: Endian) -> Self {
                let mut buf = [0u8; std::mem::size_of::<$t>()];
                buf.copy_from_slice(bytes);
                match order {
                    Endian::Little => <$t>::from_le_bytes(buf),
                    Endian::Big => <$t>::from_be_bytes(buf),
                }
            }
            fn write_bytes(self, out: &mut [u8], order: Endian) {
                let b = match order {
                    Endian::Little => self.to_le_bytes(),
                    Endian::Big => self.to_be_bytes(),
                };
                out.copy_from_slice(&b);
            }
        }
    )*};
}

impl_endian_int!(u8, i8, u16, i16, u32, i32, u64, i64, u128, i128);

/// Reads a value at `offset`.
///
/// # Errors
/// [`Error::BufferTooSmall`] if the buffer is too short.
pub fn read<T: EndianInt>(buf: &[u8], offset: usize, order: Endian) -> Result<T> {
    let end = offset.checked_add(T::SIZE).ok_or(Error::BufferTooSmall {
        needed: usize::MAX,
        available: buf.len(),
    })?;
    let bytes = buf.get(offset..end).ok_or(Error::BufferTooSmall {
        needed: end,
        available: buf.len(),
    })?;
    Ok(T::from_bytes(bytes, order))
}

/// Writes a value at `offset`.
///
/// # Errors
/// [`Error::BufferTooSmall`] if the buffer is too short.
pub fn write<T: EndianInt>(buf: &mut [u8], offset: usize, value: T, order: Endian) -> Result<()> {
    let available = buf.len();
    let end = offset.checked_add(T::SIZE).ok_or(Error::BufferTooSmall {
        needed: usize::MAX,
        available,
    })?;
    let bytes = buf
        .get_mut(offset..end)
        .ok_or(Error::BufferTooSmall { needed: end, available })?;
    value.write_bytes(bytes, order);
    Ok(())
}

/// Reads a little-endian `f32` (IEEE-754 bits).
///
/// # Errors
/// [`Error::BufferTooSmall`] if the buffer is too short.
pub fn read_f32_le(buf: &[u8], offset: usize) -> Result<f32> {
    read::<u32>(buf, offset, Endian::Little).map(f32::from_bits)
}

/// Reads a little-endian `f64` (IEEE-754 bits).
///
/// # Errors
/// [`Error::BufferTooSmall`] if the buffer is too short.
pub fn read_f64_le(buf: &[u8], offset: usize) -> Result<f64> {
    read::<u64>(buf, offset, Endian::Little).map(f64::from_bits)
}

/// Bounds-checked sequential reader over a byte slice.
#[derive(Debug, Clone)]
pub struct ByteReader<'a> {
    buf: &'a [u8],
    pos: usize,
    order: Endian,
}

impl<'a> ByteReader<'a> {
    /// Creates a reader at position 0 with the given default byte order.
    #[must_use]
    pub const fn new(buf: &'a [u8], order: Endian) -> Self {
        Self { buf, pos: 0, order }
    }

    /// Current position.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.pos
    }

    /// Bytes left to read.
    #[must_use]
    pub const fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    /// Moves to an absolute position.
    ///
    /// # Errors
    /// [`Error::OutOfRange`] if `pos` is past the end.
    pub fn seek(&mut self, pos: usize) -> Result<()> {
        if pos > self.buf.len() {
            return Err(Error::OutOfRange { index: pos, len: self.buf.len() });
        }
        self.pos = pos;
        Ok(())
    }

    /// Reads a value in the reader's default byte order.
    ///
    /// # Errors
    /// [`Error::BufferTooSmall`] on truncated input.
    pub fn read<T: EndianInt>(&mut self) -> Result<T> {
        let order = self.order;
        self.read_with(order)
    }

    /// Reads a value in an explicit byte order.
    ///
    /// # Errors
    /// [`Error::BufferTooSmall`] on truncated input.
    pub fn read_with<T: EndianInt>(&mut self, order: Endian) -> Result<T> {
        let v = read::<T>(self.buf, self.pos, order)?;
        self.pos += T::SIZE;
        Ok(v)
    }

    /// Borrows the next `n` bytes.
    ///
    /// # Errors
    /// [`Error::BufferTooSmall`] on truncated input.
    pub fn bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self.pos.checked_add(n).filter(|e| *e <= self.buf.len()).ok_or(
            Error::BufferTooSmall {
                needed: self.pos.saturating_add(n),
                available: self.buf.len(),
            },
        )?;
        let out = &self.buf[self.pos..end];
        self.pos = end;
        Ok(out)
    }
}

/// Growable writer producing a byte vector.
#[derive(Debug, Clone, Default)]
pub struct ByteWriter {
    buf: Vec<u8>,
    order: Endian,
}

impl ByteWriter {
    /// Creates an empty writer with the given default byte order.
    #[must_use]
    pub const fn new(order: Endian) -> Self {
        Self { buf: Vec::new(), order }
    }

    /// Appends a value in the writer's default byte order.
    pub fn write<T: EndianInt>(&mut self, value: T) -> &mut Self {
        let order = self.order;
        self.write_with(value, order)
    }

    /// Appends a value in an explicit byte order.
    pub fn write_with<T: EndianInt>(&mut self, value: T, order: Endian) -> &mut Self {
        let start = self.buf.len();
        self.buf.resize(start + T::SIZE, 0);
        value.write_bytes(&mut self.buf[start..], order);
        self
    }

    /// Appends raw bytes.
    pub fn bytes(&mut self, data: &[u8]) -> &mut Self {
        self.buf.extend_from_slice(data);
        self
    }

    /// Bytes written so far.
    #[must_use]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf
    }

    /// Consumes the writer, returning its buffer.
    #[must_use]
    pub fn into_inner(self) -> Vec<u8> {
        self.buf
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn read_both_orders() {
        let b = [0x01, 0x02, 0x03, 0x04];
        assert_eq!(read::<u32>(&b, 0, Endian::Little).unwrap(), 0x0403_0201);
        assert_eq!(read::<u32>(&b, 0, Endian::Big).unwrap(), 0x0102_0304);
        assert_eq!(read::<u16>(&b, 2, Endian::Little).unwrap(), 0x0403);
        assert_eq!(read::<i8>(&[0xFF], 0, Endian::Big).unwrap(), -1);
    }

    #[test]
    fn bounds_are_checked() {
        let b = [0u8; 3];
        assert_eq!(
            read::<u32>(&b, 0, Endian::Little),
            Err(Error::BufferTooSmall { needed: 4, available: 3 })
        );
        assert!(read::<u8>(&b, usize::MAX, Endian::Little).is_err());
        let mut w = [0u8; 2];
        assert!(write(&mut w, 1, 0u16, Endian::Little).is_err());
    }

    #[test]
    fn write_then_read() {
        let mut b = [0u8; 8];
        write(&mut b, 0, 0xDEAD_BEEF_u32, Endian::Big).unwrap();
        assert_eq!(&b[..4], &[0xDE, 0xAD, 0xBE, 0xEF]);
        write(&mut b, 4, -2i32, Endian::Little).unwrap();
        assert_eq!(read::<i32>(&b, 4, Endian::Little).unwrap(), -2);
        assert_eq!(EndianInt::swap_bytes(0x1122_u16), 0x2211);
    }

    #[test]
    fn floats() {
        let b = 1.5f32.to_le_bytes();
        assert_eq!(read_f32_le(&b, 0).unwrap(), 1.5);
        let b = (-0.25f64).to_le_bytes();
        assert_eq!(read_f64_le(&b, 0).unwrap(), -0.25);
    }

    #[test]
    fn cursor_roundtrip() {
        let mut w = ByteWriter::new(Endian::Little);
        w.write(7u8).write(0x1234u16).write_with(0xAABB_CCDDu32, Endian::Big).bytes(b"xy");
        let data = w.into_inner();
        assert_eq!(data.len(), 1 + 2 + 4 + 2);

        let mut r = ByteReader::new(&data, Endian::Little);
        assert_eq!(r.read::<u8>().unwrap(), 7);
        assert_eq!(r.read::<u16>().unwrap(), 0x1234);
        assert_eq!(r.read_with::<u32>(Endian::Big).unwrap(), 0xAABB_CCDD);
        assert_eq!(r.remaining(), 2);
        assert_eq!(r.bytes(2).unwrap(), b"xy");
        assert!(r.read::<u8>().is_err());
        assert!(r.bytes(1).is_err());
        r.seek(1).unwrap();
        assert_eq!(r.position(), 1);
        assert!(r.seek(100).is_err());
    }

    #[test]
    fn native_order() {
        assert_eq!(Endian::native(), if cfg!(target_endian = "big") { Endian::Big } else { Endian::Little });
    }
}
