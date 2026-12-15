//! `sc-kernel` — core IDs, hashing, CRCs, strings, endian helpers, bit sets
//! and the message server shared by every other SimCity clean-room crate.
//!
//! - **Wave:** 1 | **Tier:** M
//! - **Replaces:** Core/UTFKernel (EAStdC hash/CRC/string/ctype), Spark/SPLib
//!   (`SPID`, `SPIDGenerator`), Core/UTFApp (`EAMessage`).
//!
//! Every algorithm here was checked against the lifted `SimCitysub` code in
//! `src/recomp/` (and, for lookup tables, the binary image itself), including
//! the original's quirks — see the module docs for details.
//!
//! | Module      | Contents                                                        |
//! |-------------|-----------------------------------------------------------------|
//! | [`ctype`]   | EA ASCII-only case mapping and digit classes, [`CharCase`]       |
//! | [`hash`]    | FNV-1 32/64, DJB2, `SPIDFromName`, `HashName32`, `Hasher` impls  |
//! | [`crc`]     | CRC16/24/32/32-reverse(IEEE)/32-RW/64                           |
//! | [`key`]     | [`ResourceKey`] TGI, group IDs, name ⇄ key, ID generator        |
//! | [`string`]  | UTF-8 ⇄ UTF-16(LE), C strings, `StrtoU32/U64`, `Stricmp`         |
//! | [`endian`]  | byte-order reads/writes, [`ByteReader`]/[`ByteWriter`]          |
//! | [`bits`]    | fixed-capacity [`BitSet`], [`IdPool`], bit-field helpers        |
//! | [`message`] | `EA::Messaging` [`MessageServer`] with typed messages           |

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod bits;
pub mod crc;
pub mod ctype;
pub mod endian;
pub mod hash;
pub mod key;
pub mod message;
pub mod string;

use std::fmt;

pub use bits::{BitSet, IdPool};
pub use crc::{Crc32, crc32_ieee};
pub use ctype::CharCase;
pub use endian::{ByteReader, ByteWriter, Endian};
pub use hash::{sp_group_id_from_name, sp_id_from_name};
pub use key::{GroupId, KeyGenerator, KeyNameContext, ResourceKey, TypeNameTable, make_group_id};
pub use message::{Handler, HandlerId, Message, MessageId, MessageServer};

/// Crate name, for diagnostics.
pub const CRATE_NAME: &str = "sc-kernel";
/// Roadmap wave this crate belongs to.
pub const WAVE: u8 = 1;

/// Domain error type for `sc-kernel`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Error {
    /// Feature not implemented yet.
    Unimplemented(&'static str),
    /// Malformed UTF-8; `offset` is the byte index of the first bad sequence.
    InvalidUtf8 {
        /// Byte offset of the error.
        offset: usize,
    },
    /// Unpaired UTF-16 surrogate at code-unit index `offset`.
    InvalidUtf16 {
        /// Code-unit offset of the error.
        offset: usize,
    },
    /// A UTF-16LE byte buffer had an odd length.
    OddByteLength {
        /// The offending length.
        len: usize,
    },
    /// A read or write needed more bytes than available.
    BufferTooSmall {
        /// Bytes required (end offset).
        needed: usize,
        /// Bytes available.
        available: usize,
    },
    /// An index was outside `0..len`.
    OutOfRange {
        /// The offending index.
        index: usize,
        /// The valid length.
        len: usize,
    },
    /// A fixed-capacity pool has no free slot.
    CapacityExhausted {
        /// The pool's capacity.
        capacity: usize,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unimplemented(what) => write!(f, "sc-kernel: unimplemented: {what}"),
            Self::InvalidUtf8 { offset } => write!(f, "invalid UTF-8 at byte {offset}"),
            Self::InvalidUtf16 { offset } => write!(f, "unpaired UTF-16 surrogate at unit {offset}"),
            Self::OddByteLength { len } => write!(f, "UTF-16LE buffer has odd length {len}"),
            Self::BufferTooSmall { needed, available } => {
                write!(f, "buffer too small: need {needed} bytes, have {available}")
            }
            Self::OutOfRange { index, len } => write!(f, "index {index} out of range 0..{len}"),
            Self::CapacityExhausted { capacity } => {
                write!(f, "capacity of {capacity} exhausted")
            }
        }
    }
}

impl std::error::Error for Error {}

/// Result alias for `sc-kernel`.
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn metadata_is_consistent() {
        assert_eq!(CRATE_NAME, "sc-kernel");
        assert_eq!(WAVE, 1);
    }

    #[test]
    fn errors_display() {
        let cases = [
            (Error::Unimplemented("x"), "sc-kernel: unimplemented: x"),
            (Error::InvalidUtf8 { offset: 3 }, "invalid UTF-8 at byte 3"),
            (Error::InvalidUtf16 { offset: 1 }, "unpaired UTF-16 surrogate at unit 1"),
            (Error::OddByteLength { len: 5 }, "UTF-16LE buffer has odd length 5"),
            (
                Error::BufferTooSmall { needed: 8, available: 4 },
                "buffer too small: need 8 bytes, have 4",
            ),
            (Error::OutOfRange { index: 9, len: 2 }, "index 9 out of range 0..2"),
            (Error::CapacityExhausted { capacity: 4 }, "capacity of 4 exhausted"),
        ];
        for (err, text) in cases {
            assert_eq!(err.to_string(), text);
        }
    }

    #[test]
    fn reexports_work_together() {
        let key: ResourceKey = "grp!inst.0x00000001".parse().unwrap();
        assert_eq!(key.instance, sp_id_from_name("inst"));
        assert_eq!(key.group, sp_group_id_from_name("grp"));
        assert_eq!(crc32_ieee(b"123456789"), 0xCBF4_3926);
    }
}
