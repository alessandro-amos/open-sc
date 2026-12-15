//! `SCSHREC1` shadow-record reader/writer and offline replay comparator.
//!
//! # Input records — `SCSHREC1` (bit-compatible with `runtime/include/sc_shadow.h`)
//!
//! ```text
//! 0    char[8]  "SCSHREC1"
//! 8    u32      version (1)
//! 12   u32      nbufs
//! 16   u64      guest_addr of the function
//! 24   u32      mxcsr
//! 28   u32      name length (no NUL)
//! 32   u64      seq (call index at the site)
//! 40   u64[18]  rax rcx rdx rbx rsp rbp rsi rdi r8..r15 rip rflags
//! 184  u8[256]  xmm0..xmm15
//! 440  u8[name]
//! …    per buffer: u64 addr, u32 size, u32 flags, u8[size]
//! end  u64      FNV-1a 64 of every preceding byte
//! ```
//!
//! All integers are little-endian. Validation order and failure cases mirror
//! `sc_shadow_parse_record` (magic → version → checksum → name → buffers → trailing bytes). Corpus
//! files are named `<dir>/<safe_name(site)>/<hash16>.bin`, where `hash16` is the FNV-1a 64 of the
//! image without its checksum and with `seq` zeroed ([`ShadowRecord::dedup_key`]).
//!
//! # Expected outputs — `SCSHOUT1` (Rust-side extension, same conventions)
//!
//! The C++ recorder stores inputs only. To replay a function offline against what the original
//! (lifted, or x86_64 under Rosetta 2) produced, the expected *outcome* is stored next to it as
//! `<hash16>.out`:
//!
//! ```text
//! 0    char[8]  "SCSHOUT1"
//! 8    u32      version (1)
//! 12   u32      nbufs
//! 16   u64      input_key (dedup key of the SCSHREC1 input it belongs to)
//! 24   u32      mxcsr after the call
//! 28   i32      status (0 ok, 1 guest exception, 2 host exception — SC_FFI_*)
//! 32   u64[18]  GPRs after the call (same order as SCSHREC1)
//! 176  u8[256]  xmm0..xmm15 after the call
//! 432  per buffer: u64 addr, u32 size, u32 flags, u8[size]   (buffer contents after the call)
//! end  u64      FNV-1a 64 of every preceding byte
//! ```
//!
//! [`compare_outcome`] applies the exact comparison rules of `sc_shadow_verify`: status first;
//! when both succeeded, `rax`/`rdx` under masks, `xmm0`/`xmm1` 64-bit lanes under masks, and
//! (optionally) the callee-saved set `rsp rbp rbx r12–r15`; then every non-`VOLATILE` buffer byte by
//! byte (an `IN`-only buffer that was written is a divergence too).

use std::fmt;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::hash::{FNV64_OFFSET, fnv1a64};

/// Input record magic.
pub const MAGIC: [u8; 8] = *b"SCSHREC1";
/// Expected-outcome record magic.
pub const OUT_MAGIC: [u8; 8] = *b"SCSHOUT1";
/// Format version for both record kinds.
pub const VERSION: u32 = 1;
/// Size of the fixed `SCSHREC1` header (up to the name).
pub const FIXED_LEN: usize = 440;
/// Size of the fixed `SCSHOUT1` header (up to the buffers).
pub const OUT_FIXED_LEN: usize = 432;
/// Number of serialised GPR slots.
pub const NUM_GPRS: usize = 18;
/// Offset of `seq` inside `SCSHREC1` (zeroed for the dedup key).
pub const SEQ_OFFSET: usize = 32;

/// Buffer flags (`SC_SHADOW_*`).
pub mod flags {
    /// Read by the function.
    pub const IN: u32 = 1;
    /// Written by the function (compared).
    pub const OUT: u32 = 2;
    /// Read and written.
    pub const INOUT: u32 = 3;
    /// Isolated/restored but never compared (caches, statistics counters).
    pub const VOLATILE: u32 = 4;
}

/// FFI status codes (`SC_FFI_*`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FfiStatus {
    Ok,
    GuestException,
    HostException,
    /// Any other value read from disk.
    Other(i32),
}

impl FfiStatus {
    #[must_use]
    pub fn from_raw(v: i32) -> Self {
        match v {
            0 => Self::Ok,
            1 => Self::GuestException,
            2 => Self::HostException,
            x => Self::Other(x),
        }
    }

    #[must_use]
    pub fn to_raw(self) -> i32 {
        match self {
            Self::Ok => 0,
            Self::GuestException => 1,
            Self::HostException => 2,
            Self::Other(x) => x,
        }
    }
}

/// GPR slot indices in serialisation order (x86 encoding order, then `rip`, `rflags`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(usize)]
pub enum Gpr {
    Rax = 0,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    R10,
    R11,
    R12,
    R13,
    R14,
    R15,
    Rip,
    Rflags,
}

impl Gpr {
    /// All slots in order.
    pub const ALL: [Self; NUM_GPRS] = [
        Self::Rax, Self::Rcx, Self::Rdx, Self::Rbx, Self::Rsp, Self::Rbp, Self::Rsi, Self::Rdi,
        Self::R8, Self::R9, Self::R10, Self::R11, Self::R12, Self::R13, Self::R14, Self::R15,
        Self::Rip, Self::Rflags,
    ];
    /// Callee-saved set compared by `sc_shadow_verify` (in its diagnostic order).
    pub const CALLEE_SAVED: [Self; 7] =
        [Self::Rsp, Self::Rbp, Self::Rbx, Self::R12, Self::R13, Self::R14, Self::R15];

    /// Lowercase register name.
    #[must_use]
    pub fn name(self) -> &'static str {
        const NAMES: [&str; NUM_GPRS] = [
            "rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12",
            "r13", "r14", "r15", "rip", "rflags",
        ];
        NAMES[self as usize]
    }
}

/// Register file snapshot (GPRs + XMM + MXCSR).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Regs {
    pub gpr: [u64; NUM_GPRS],
    pub xmm: [[u8; 16]; 16],
    pub mxcsr: u32,
}

impl Default for Regs {
    /// Matches a default `CpuCtx`: zeros, `rflags = 0x202`, `mxcsr = 0x1F80`.
    fn default() -> Self {
        let mut gpr = [0; NUM_GPRS];
        gpr[Gpr::Rflags as usize] = 0x202;
        Self { gpr, xmm: [[0; 16]; 16], mxcsr: 0x1F80 }
    }
}

impl Regs {
    #[must_use]
    pub fn get(&self, r: Gpr) -> u64 {
        self.gpr[r as usize]
    }

    pub fn set(&mut self, r: Gpr, v: u64) {
        self.gpr[r as usize] = v;
    }

    /// 64-bit lane `lane` (0 = low) of `xmm[index]`.
    #[must_use]
    pub fn xmm_lane(&self, index: usize, lane: usize) -> u64 {
        let mut b = [0u8; 8];
        b.copy_from_slice(&self.xmm[index][lane * 8..lane * 8 + 8]);
        u64::from_le_bytes(b)
    }
}

/// One declared memory buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowBuf {
    /// Guest address.
    pub addr: u64,
    /// `flags::*` bitset.
    pub flags: u32,
    pub bytes: Vec<u8>,
}

impl ShadowBuf {
    #[must_use]
    pub fn new(addr: u64, flags: u32, bytes: impl Into<Vec<u8>>) -> Self {
        Self { addr, flags, bytes: bytes.into() }
    }

    /// Compared by verify (everything except `VOLATILE`).
    #[must_use]
    pub fn is_compared(&self) -> bool {
        self.flags & flags::VOLATILE == 0
    }
}

/// Parse / I/O errors (messages mirror `sc_shadow_parse_record`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ShadowError {
    TooShort { len: usize, min: usize },
    BadMagic([u8; 8]),
    UnknownVersion(u32),
    ChecksumMismatch { stored: u64, computed: u64 },
    NameOutOfBounds,
    NameNotUtf8,
    BufHeaderOutOfBounds { index: u32 },
    BufOutOfBounds { index: u32 },
    TrailingBytes { count: usize },
    /// A field does not fit its on-disk width (e.g. a buffer > 4 GiB).
    TooLarge(&'static str),
    Io(String),
}

impl fmt::Display for ShadowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { len, min } => write!(f, "shadow: too short ({len} < {min} bytes)"),
            Self::BadMagic(m) => write!(f, "shadow: bad magic {:?}", String::from_utf8_lossy(m)),
            Self::UnknownVersion(v) => write!(f, "shadow: unknown version {v}"),
            Self::ChecksumMismatch { stored, computed } => {
                write!(f, "shadow: FNV-1a checksum mismatch (stored {stored:016x}, computed {computed:016x})")
            }
            Self::NameOutOfBounds => f.write_str("shadow: name out of bounds"),
            Self::NameNotUtf8 => f.write_str("shadow: name is not UTF-8"),
            Self::BufHeaderOutOfBounds { index } => write!(f, "shadow: buffer {index} header out of bounds"),
            Self::BufOutOfBounds { index } => write!(f, "shadow: buffer {index} data out of bounds"),
            Self::TrailingBytes { count } => write!(f, "shadow: {count} trailing bytes after buffers"),
            Self::TooLarge(what) => write!(f, "shadow: {what} too large for the format"),
            Self::Io(e) => write!(f, "shadow: I/O: {e}"),
        }
    }
}

impl std::error::Error for ShadowError {}

impl From<io::Error> for ShadowError {
    fn from(e: io::Error) -> Self {
        Self::Io(e.to_string())
    }
}

// ---- little-endian helpers ----------------------------------------------------------------------

fn u32_at(p: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([p[off], p[off + 1], p[off + 2], p[off + 3]])
}

fn u64_at(p: &[u8], off: usize) -> u64 {
    let mut b = [0u8; 8];
    b.copy_from_slice(&p[off..off + 8]);
    u64::from_le_bytes(b)
}

fn len_u32(n: usize, what: &'static str) -> Result<u32, ShadowError> {
    u32::try_from(n).map_err(|_| ShadowError::TooLarge(what))
}

fn put_regs(v: &mut Vec<u8>, regs: &Regs) {
    for g in regs.gpr {
        v.extend_from_slice(&g.to_le_bytes());
    }
    for x in &regs.xmm {
        v.extend_from_slice(x);
    }
}

fn get_regs(p: &[u8], gpr_off: usize, mxcsr: u32) -> Regs {
    let mut r = Regs { mxcsr, ..Regs::default() };
    for (i, g) in r.gpr.iter_mut().enumerate() {
        *g = u64_at(p, gpr_off + 8 * i);
    }
    let xoff = gpr_off + 8 * NUM_GPRS;
    for (i, x) in r.xmm.iter_mut().enumerate() {
        x.copy_from_slice(&p[xoff + 16 * i..xoff + 16 * i + 16]);
    }
    r
}

fn put_bufs(v: &mut Vec<u8>, bufs: &[ShadowBuf]) -> Result<(), ShadowError> {
    for b in bufs {
        v.extend_from_slice(&b.addr.to_le_bytes());
        v.extend_from_slice(&len_u32(b.bytes.len(), "buffer")?.to_le_bytes());
        v.extend_from_slice(&b.flags.to_le_bytes());
        v.extend_from_slice(&b.bytes);
    }
    Ok(())
}

fn get_bufs(p: &[u8], mut off: usize, end: usize, nbufs: u32) -> Result<Vec<ShadowBuf>, ShadowError> {
    // Cap the pre-allocation: nbufs comes from untrusted input.
    let mut out = Vec::with_capacity((nbufs as usize).min((end - off) / 16 + 1));
    for index in 0..nbufs {
        if end - off < 16 {
            return Err(ShadowError::BufHeaderOutOfBounds { index });
        }
        let addr = u64_at(p, off);
        let size = u32_at(p, off + 8) as usize;
        let fl = u32_at(p, off + 12);
        off += 16;
        if size > end - off {
            return Err(ShadowError::BufOutOfBounds { index });
        }
        out.push(ShadowBuf { addr, flags: fl, bytes: p[off..off + size].to_vec() });
        off += size;
    }
    if off != end {
        return Err(ShadowError::TrailingBytes { count: end - off });
    }
    Ok(out)
}

fn check_envelope(p: &[u8], magic: &[u8; 8], min: usize) -> Result<(), ShadowError> {
    if p.len() < min + 8 {
        return Err(ShadowError::TooShort { len: p.len(), min: min + 8 });
    }
    if &p[..8] != magic {
        let mut m = [0u8; 8];
        m.copy_from_slice(&p[..8]);
        return Err(ShadowError::BadMagic(m));
    }
    let v = u32_at(p, 8);
    if v != VERSION {
        return Err(ShadowError::UnknownVersion(v));
    }
    let end = p.len() - 8;
    let computed = fnv1a64(&p[..end], FNV64_OFFSET);
    let stored = u64_at(p, end);
    if computed != stored {
        return Err(ShadowError::ChecksumMismatch { stored, computed });
    }
    Ok(())
}

fn seal(mut v: Vec<u8>) -> Vec<u8> {
    let h = fnv1a64(&v, FNV64_OFFSET);
    v.extend_from_slice(&h.to_le_bytes());
    v
}

/// Port of `safe_name` from `sc_shadow.cpp`: `[A-Za-z0-9_.-]`, others → `_`, no leading `.`.
#[must_use]
pub fn safe_name(name: &str) -> String {
    let mut s: String = if name.is_empty() { String::new() } else { name.to_owned() };
    // The C++ version maps per *byte*; reproduce that for non-ASCII names.
    s = s
        .bytes()
        .map(|b| if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.') { b as char } else { '_' })
        .collect();
    if s.is_empty() || s.starts_with('.') {
        s.insert(0, '_');
    }
    s
}

// ---- SCSHREC1 -----------------------------------------------------------------------------------

/// A function-call input recording.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowRecord {
    /// Site identifier.
    pub name: String,
    /// Guest address of the original function.
    pub guest_addr: u64,
    /// Call index at the site.
    pub seq: u64,
    /// Registers at entry (`regs.mxcsr` is the serialised `mxcsr`).
    pub regs: Regs,
    pub bufs: Vec<ShadowBuf>,
}

impl ShadowRecord {
    /// Serialises to the exact `sc_shadow_serialize` image (checksum included).
    pub fn to_bytes(&self) -> Result<Vec<u8>, ShadowError> {
        let mut v = Vec::with_capacity(
            FIXED_LEN + self.name.len() + 8 + self.bufs.iter().map(|b| 16 + b.bytes.len()).sum::<usize>(),
        );
        v.extend_from_slice(&MAGIC);
        v.extend_from_slice(&VERSION.to_le_bytes());
        v.extend_from_slice(&len_u32(self.bufs.len(), "buffer count")?.to_le_bytes());
        v.extend_from_slice(&self.guest_addr.to_le_bytes());
        v.extend_from_slice(&self.regs.mxcsr.to_le_bytes());
        v.extend_from_slice(&len_u32(self.name.len(), "name")?.to_le_bytes());
        v.extend_from_slice(&self.seq.to_le_bytes());
        put_regs(&mut v, &self.regs);
        debug_assert_eq!(v.len(), FIXED_LEN);
        v.extend_from_slice(self.name.as_bytes());
        put_bufs(&mut v, &self.bufs)?;
        Ok(seal(v))
    }

    /// Parses and validates an image.
    pub fn parse(p: &[u8]) -> Result<Self, ShadowError> {
        check_envelope(p, &MAGIC, FIXED_LEN)?;
        let nbufs = u32_at(p, 12);
        let guest_addr = u64_at(p, 16);
        let mxcsr = u32_at(p, 24);
        let name_len = u32_at(p, 28) as usize;
        let seq = u64_at(p, SEQ_OFFSET);
        let regs = get_regs(p, 40, mxcsr);
        let end = p.len() - 8;
        let mut off = FIXED_LEN;
        if name_len > end - off {
            return Err(ShadowError::NameOutOfBounds);
        }
        let name = std::str::from_utf8(&p[off..off + name_len]).map_err(|_| ShadowError::NameNotUtf8)?.to_owned();
        off += name_len;
        let bufs = get_bufs(p, off, end, nbufs)?;
        Ok(Self { name, guest_addr, seq, regs, bufs })
    }

    /// Reads and parses a `.bin` file.
    pub fn read_file(path: impl AsRef<Path>) -> Result<Self, ShadowError> {
        Self::parse(&fs::read(path)?)
    }

    /// FNV-1a 64 of the image without checksum and with `seq` zeroed (`store_record` naming).
    pub fn dedup_key(&self) -> Result<u64, ShadowError> {
        let mut img = self.to_bytes()?;
        img.truncate(img.len() - 8);
        img[SEQ_OFFSET..SEQ_OFFSET + 8].fill(0);
        Ok(fnv1a64(&img, FNV64_OFFSET))
    }

    /// `<hash16>` file stem used by the C++ recorder.
    pub fn file_stem(&self) -> Result<String, ShadowError> {
        Ok(format!("{:016x}", self.dedup_key()?))
    }

    /// Path the C++ recorder would use under `dir`: `<dir>/<safe_name>/<hash16>.bin`.
    pub fn corpus_path(&self, dir: impl AsRef<Path>) -> Result<PathBuf, ShadowError> {
        Ok(dir.as_ref().join(safe_name(&self.name)).join(format!("{}.bin", self.file_stem()?)))
    }

    /// Writes to [`Self::corpus_path`] unless it already exists (dedup, first one wins).
    pub fn store(&self, dir: impl AsRef<Path>) -> Result<PathBuf, ShadowError> {
        let path = self.corpus_path(dir)?;
        if !path.exists() {
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::write(&path, self.to_bytes()?)?;
        }
        Ok(path)
    }
}

// ---- SCSHOUT1 -----------------------------------------------------------------------------------

/// Expected (or observed) result of a call: status, registers and buffer contents afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowOutcome {
    /// [`ShadowRecord::dedup_key`] of the input this outcome belongs to.
    pub input_key: u64,
    pub status: FfiStatus,
    pub regs: Regs,
    pub bufs: Vec<ShadowBuf>,
}

impl ShadowOutcome {
    /// Serialises to `SCSHOUT1`.
    pub fn to_bytes(&self) -> Result<Vec<u8>, ShadowError> {
        let mut v = Vec::with_capacity(OUT_FIXED_LEN + 8 + self.bufs.iter().map(|b| 16 + b.bytes.len()).sum::<usize>());
        v.extend_from_slice(&OUT_MAGIC);
        v.extend_from_slice(&VERSION.to_le_bytes());
        v.extend_from_slice(&len_u32(self.bufs.len(), "buffer count")?.to_le_bytes());
        v.extend_from_slice(&self.input_key.to_le_bytes());
        v.extend_from_slice(&self.regs.mxcsr.to_le_bytes());
        v.extend_from_slice(&self.status.to_raw().to_le_bytes());
        put_regs(&mut v, &self.regs);
        debug_assert_eq!(v.len(), OUT_FIXED_LEN);
        put_bufs(&mut v, &self.bufs)?;
        Ok(seal(v))
    }

    /// Parses and validates an `SCSHOUT1` image.
    pub fn parse(p: &[u8]) -> Result<Self, ShadowError> {
        check_envelope(p, &OUT_MAGIC, OUT_FIXED_LEN)?;
        let nbufs = u32_at(p, 12);
        let input_key = u64_at(p, 16);
        let mxcsr = u32_at(p, 24);
        let status = FfiStatus::from_raw(u32_at(p, 28) as i32);
        let regs = get_regs(p, 32, mxcsr);
        let bufs = get_bufs(p, OUT_FIXED_LEN, p.len() - 8, nbufs)?;
        Ok(Self { input_key, status, regs, bufs })
    }

    /// Reads and parses a `.out` file.
    pub fn read_file(path: impl AsRef<Path>) -> Result<Self, ShadowError> {
        Self::parse(&fs::read(path)?)
    }
}

/// An input with its expected outcome (a replay test case).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShadowCase {
    pub input: ShadowRecord,
    pub expected: ShadowOutcome,
}

impl ShadowCase {
    /// Pairs them, checking that `expected.input_key` matches the input.
    pub fn new(input: ShadowRecord, expected: ShadowOutcome) -> Result<Self, CaseError> {
        let key = input.dedup_key().map_err(CaseError::Shadow)?;
        if key != expected.input_key {
            return Err(CaseError::KeyMismatch { input: key, outcome: expected.input_key });
        }
        Ok(Self { input, expected })
    }

    /// Loads `<stem>.bin` + `<stem>.out` from the same directory.
    pub fn load(bin_path: impl AsRef<Path>) -> Result<Self, CaseError> {
        let bin = bin_path.as_ref();
        let input = ShadowRecord::read_file(bin).map_err(CaseError::Shadow)?;
        let expected = ShadowOutcome::read_file(bin.with_extension("out")).map_err(CaseError::Shadow)?;
        Self::new(input, expected)
    }

    /// Writes `<dir>/<safe_name>/<hash16>.bin` and `.out`; returns the `.bin` path.
    pub fn store(&self, dir: impl AsRef<Path>) -> Result<PathBuf, ShadowError> {
        let bin = self.input.store(dir)?;
        fs::write(bin.with_extension("out"), self.expected.to_bytes()?)?;
        Ok(bin)
    }

    /// Runs `f` on the input and compares its outcome with the expected one.
    pub fn replay<F>(&self, spec: &CompareSpec, f: F) -> Vec<Mismatch>
    where
        F: FnOnce(&ShadowRecord) -> ShadowOutcome,
    {
        compare_outcome(&self.expected, &f(&self.input), spec)
    }
}

/// Errors pairing an input with its outcome.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseError {
    Shadow(ShadowError),
    KeyMismatch { input: u64, outcome: u64 },
}

impl fmt::Display for CaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Shadow(e) => e.fmt(f),
            Self::KeyMismatch { input, outcome } => {
                write!(f, "shadow: outcome belongs to input {outcome:016x}, not {input:016x}")
            }
        }
    }
}

impl std::error::Error for CaseError {}

/// Comparison masks (mirror of the `ScShadowSite` fields).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompareSpec {
    pub rax_mask: u64,
    pub rdx_mask: u64,
    /// `[xmm0, xmm1][lane64 low, high]`.
    pub xmm_mask: [[u64; 2]; 2],
    pub compare_callee_saved: bool,
}

impl Default for CompareSpec {
    /// `ScShadowSite` defaults: full `rax`, no `rdx`, no xmm, callee-saved on.
    fn default() -> Self {
        Self { rax_mask: !0, rdx_mask: 0, xmm_mask: [[0; 2]; 2], compare_callee_saved: true }
    }
}

impl CompareSpec {
    /// Float return in `xmm0` low lane (`double`) on top of the defaults, without `rax`.
    #[must_use]
    pub fn float_return() -> Self {
        Self { rax_mask: 0, xmm_mask: [[!0, 0], [0, 0]], ..Self::default() }
    }
}

/// One divergence between expected and actual outcomes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mismatch {
    Status { expected: FfiStatus, actual: FfiStatus },
    Gpr { reg: Gpr, expected: u64, actual: u64, mask: u64 },
    Xmm { index: usize, lane: usize, expected: u64, actual: u64 },
    /// A compared buffer is absent (or at another address) on the actual side.
    BufMissing { index: usize, addr: u64 },
    BufSize { index: usize, addr: u64, expected: usize, actual: usize },
    BufBytes {
        index: usize,
        addr: u64,
        /// First differing offset.
        offset: usize,
        expected: u8,
        actual: u8,
        /// Total differing bytes.
        count: usize,
        size: usize,
        /// The buffer is not `OUT` (an input-only buffer was written).
        input_only: bool,
    },
}

impl fmt::Display for Mismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Status { expected, actual } => {
                write!(f, "status: original={} candidate={}", expected.to_raw(), actual.to_raw())
            }
            Self::Gpr { reg, expected, actual, mask } => {
                write!(f, "{}: {expected:#x} vs {actual:#x} (mask {mask:#x})", reg.name())
            }
            Self::Xmm { index, lane, expected, actual } => {
                write!(f, "xmm{index}[lane64 {lane}]: {expected:#x} vs {actual:#x}")
            }
            Self::BufMissing { index, addr } => write!(f, "buf[{index}] addr={addr:#x}: missing"),
            Self::BufSize { index, addr, expected, actual } => {
                write!(f, "buf[{index}] addr={addr:#x}: size {expected} vs {actual}")
            }
            Self::BufBytes { index, addr, offset, expected, actual, count, size, input_only } => write!(
                f,
                "buf[{index}] addr={addr:#x}+{offset:#x}: {expected:#04x} vs {actual:#04x} ({count} differing bytes of {size}{})",
                if *input_only { "; input-only buffer was written" } else { "" }
            ),
        }
    }
}

/// Compares outcomes with `sc_shadow_verify` semantics.
#[must_use]
pub fn compare_outcome(expected: &ShadowOutcome, actual: &ShadowOutcome, spec: &CompareSpec) -> Vec<Mismatch> {
    let mut out = Vec::new();
    if expected.status != actual.status {
        out.push(Mismatch::Status { expected: expected.status, actual: actual.status });
    }
    if expected.status == FfiStatus::Ok && actual.status == FfiStatus::Ok {
        let (e, a) = (&expected.regs, &actual.regs);
        for (reg, mask) in [(Gpr::Rax, spec.rax_mask), (Gpr::Rdx, spec.rdx_mask)] {
            if (e.get(reg) ^ a.get(reg)) & mask != 0 {
                out.push(Mismatch::Gpr { reg, expected: e.get(reg), actual: a.get(reg), mask });
            }
        }
        for (index, masks) in spec.xmm_mask.iter().enumerate() {
            for (lane, &mask) in masks.iter().enumerate() {
                let (ev, av) = (e.xmm_lane(index, lane), a.xmm_lane(index, lane));
                if (ev ^ av) & mask != 0 {
                    out.push(Mismatch::Xmm { index, lane, expected: ev, actual: av });
                }
            }
        }
        if spec.compare_callee_saved {
            for reg in Gpr::CALLEE_SAVED {
                if e.get(reg) != a.get(reg) {
                    out.push(Mismatch::Gpr { reg, expected: e.get(reg), actual: a.get(reg), mask: !0 });
                }
            }
        }
    }
    for (index, eb) in expected.bufs.iter().enumerate() {
        if !eb.is_compared() {
            continue;
        }
        let Some(ab) = actual.bufs.get(index).filter(|b| b.addr == eb.addr) else {
            out.push(Mismatch::BufMissing { index, addr: eb.addr });
            continue;
        };
        if eb.bytes.len() != ab.bytes.len() {
            out.push(Mismatch::BufSize { index, addr: eb.addr, expected: eb.bytes.len(), actual: ab.bytes.len() });
            continue;
        }
        let mut diffs = eb.bytes.iter().zip(&ab.bytes).enumerate().filter(|(_, (x, y))| x != y);
        if let Some((offset, (&ev, &av))) = diffs.next() {
            out.push(Mismatch::BufBytes {
                index,
                addr: eb.addr,
                offset,
                expected: ev,
                actual: av,
                count: 1 + diffs.count(),
                size: eb.bytes.len(),
                input_only: eb.flags & flags::OUT == 0,
            });
        }
    }
    out
}

/// Recursively lists `*.bin` files under `dir`, sorted (deterministic replay order).
pub fn list_corpus(dir: impl AsRef<Path>) -> Result<Vec<PathBuf>, ShadowError> {
    fn walk(d: &Path, out: &mut Vec<PathBuf>) -> io::Result<()> {
        for entry in fs::read_dir(d)? {
            let p = entry?.path();
            if p.is_dir() {
                walk(&p, out)?;
            } else if p.extension().is_some_and(|e| e == "bin") {
                out.push(p);
            }
        }
        Ok(())
    }
    let mut out = Vec::new();
    walk(dir.as_ref(), &mut out)?;
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_record() -> ShadowRecord {
        let mut regs = Regs::default();
        for (i, g) in regs.gpr.iter_mut().enumerate() {
            *g = 0x1000_0000_0000_0000 | ((i as u64) << 8) | 0x11;
        }
        for (i, x) in regs.xmm.iter_mut().enumerate() {
            for (j, b) in x.iter_mut().enumerate() {
                *b = (i * 16 + j) as u8;
            }
        }
        regs.mxcsr = 0x9F80;
        ShadowRecord {
            name: "GBVec3Normalize".into(),
            guest_addr: 0x1_003a_6cf0,
            seq: 7,
            regs,
            bufs: vec![
                ShadowBuf::new(0x7000_0000, flags::IN, vec![1, 2, 3, 4]),
                ShadowBuf::new(0x7000_1000, flags::OUT, vec![0; 12]),
                ShadowBuf::new(0x7000_2000, flags::VOLATILE, Vec::new()),
            ],
        }
    }

    /// Independent hand-built image following the header comment byte by byte.
    fn manual_image(r: &ShadowRecord) -> Vec<u8> {
        let mut v = b"SCSHREC1".to_vec();
        v.extend(1u32.to_le_bytes());
        v.extend((r.bufs.len() as u32).to_le_bytes());
        v.extend(r.guest_addr.to_le_bytes());
        v.extend(r.regs.mxcsr.to_le_bytes());
        v.extend((r.name.len() as u32).to_le_bytes());
        v.extend(r.seq.to_le_bytes());
        assert_eq!(v.len(), 40);
        for g in r.regs.gpr {
            v.extend(g.to_le_bytes());
        }
        assert_eq!(v.len(), 184);
        for x in r.regs.xmm {
            v.extend(x);
        }
        assert_eq!(v.len(), 440);
        v.extend(r.name.as_bytes());
        for b in &r.bufs {
            v.extend(b.addr.to_le_bytes());
            v.extend((b.bytes.len() as u32).to_le_bytes());
            v.extend(b.flags.to_le_bytes());
            v.extend(&b.bytes);
        }
        let h = fnv1a64(&v, FNV64_OFFSET);
        v.extend(h.to_le_bytes());
        v
    }

    #[test]
    fn layout_matches_header_spec() {
        let r = sample_record();
        let img = r.to_bytes().unwrap();
        assert_eq!(img, manual_image(&r));
        assert_eq!(img.len(), 440 + r.name.len() + (16 + 4) + (16 + 12) + 16 + 8);
    }

    #[test]
    fn round_trip() {
        let r = sample_record();
        let back = ShadowRecord::parse(&r.to_bytes().unwrap()).unwrap();
        assert_eq!(back, r);
        assert_eq!(back.regs.get(Gpr::Rflags), r.regs.gpr[17]);
        assert_eq!(back.regs.mxcsr, 0x9F80);
    }

    #[test]
    fn mutation_every_single_byte_flip_is_rejected() {
        let img = sample_record().to_bytes().unwrap();
        for i in 0..img.len() {
            let mut m = img.clone();
            m[i] ^= 0x01;
            assert!(ShadowRecord::parse(&m).is_err(), "flip at byte {i} accepted");
        }
    }

    #[test]
    fn validation_order_mirrors_cpp() {
        let img = sample_record().to_bytes().unwrap();
        assert!(matches!(ShadowRecord::parse(&img[..447]), Err(ShadowError::TooShort { .. })));
        let mut m = img.clone();
        m[0] = b'X';
        assert!(matches!(ShadowRecord::parse(&m), Err(ShadowError::BadMagic(_))));
        let mut m = img.clone();
        m[8] = 2;
        assert_eq!(ShadowRecord::parse(&m), Err(ShadowError::UnknownVersion(2)));
        let mut m = img.clone();
        m[100] ^= 0xFF;
        assert!(matches!(ShadowRecord::parse(&m), Err(ShadowError::ChecksumMismatch { .. })));

        // Structural errors behind a *valid* checksum.
        let reseal = |mut v: Vec<u8>| {
            v.truncate(v.len() - 8);
            seal(v)
        };
        let mut m = img.clone();
        m[28..32].copy_from_slice(&10_000u32.to_le_bytes());
        assert_eq!(ShadowRecord::parse(&reseal(m)), Err(ShadowError::NameOutOfBounds));
        let mut m = img.clone();
        m[12..16].copy_from_slice(&4u32.to_le_bytes());
        assert_eq!(ShadowRecord::parse(&reseal(m)), Err(ShadowError::BufHeaderOutOfBounds { index: 3 }));
        let mut m = img.clone();
        m[12..16].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(ShadowRecord::parse(&reseal(m)), Err(ShadowError::TrailingBytes { count: 16 }));
        let mut m = img.clone();
        let size_off = 440 + 15 + 8; // first buffer's size field
        m[size_off..size_off + 4].copy_from_slice(&0xFFFF_FFFFu32.to_le_bytes());
        assert_eq!(ShadowRecord::parse(&reseal(m)), Err(ShadowError::BufOutOfBounds { index: 0 }));
        let mut m = img;
        m[440] = 0xFF;
        assert_eq!(ShadowRecord::parse(&reseal(m)), Err(ShadowError::NameNotUtf8));
    }

    #[test]
    fn dedup_key_ignores_seq_only() {
        let a = sample_record();
        let mut b = a.clone();
        b.seq = 99_999;
        assert_eq!(a.dedup_key().unwrap(), b.dedup_key().unwrap());
        assert_ne!(a.to_bytes().unwrap(), b.to_bytes().unwrap());
        let mut c = a.clone();
        c.bufs[0].bytes[3] ^= 1;
        assert_ne!(a.dedup_key().unwrap(), c.dedup_key().unwrap());
        // Explicit definition.
        let mut img = a.to_bytes().unwrap();
        img.truncate(img.len() - 8);
        img[32..40].fill(0);
        assert_eq!(a.dedup_key().unwrap(), fnv1a64(&img, FNV64_OFFSET));
        assert_eq!(a.file_stem().unwrap().len(), 16);
    }

    #[test]
    fn safe_name_matches_cpp() {
        assert_eq!(safe_name("GB::cEcoGame/Tick"), "GB__cEcoGame_Tick");
        assert_eq!(safe_name(".hidden"), "_.hidden");
        assert_eq!(safe_name(""), "_");
        assert_eq!(safe_name("ok-name_1.2"), "ok-name_1.2");
        assert_eq!(safe_name("é"), "__"); // per byte, like the C++ loop
    }

    fn outcome_for(r: &ShadowRecord) -> ShadowOutcome {
        let mut regs = r.regs.clone();
        regs.set(Gpr::Rax, 42);
        let mut bufs = r.bufs.clone();
        bufs[1].bytes = (0..12).collect();
        ShadowOutcome { input_key: r.dedup_key().unwrap(), status: FfiStatus::Ok, regs, bufs }
    }

    #[test]
    fn outcome_round_trip_and_mutation() {
        let r = sample_record();
        let o = outcome_for(&r);
        let img = o.to_bytes().unwrap();
        assert_eq!(&img[..8], b"SCSHOUT1");
        assert_eq!(ShadowOutcome::parse(&img).unwrap(), o);
        for i in 0..img.len() {
            let mut m = img.clone();
            m[i] ^= 0x80;
            assert!(ShadowOutcome::parse(&m).is_err(), "flip at {i} accepted");
        }
        assert!(matches!(ShadowOutcome::parse(&r.to_bytes().unwrap()), Err(ShadowError::BadMagic(_))));
        let mut g = o.clone();
        g.status = FfiStatus::Other(-5);
        assert_eq!(ShadowOutcome::parse(&g.to_bytes().unwrap()).unwrap().status, FfiStatus::Other(-5));
    }

    #[test]
    fn identical_outcomes_have_no_mismatch() {
        let r = sample_record();
        let o = outcome_for(&r);
        assert!(compare_outcome(&o, &o, &CompareSpec::default()).is_empty());
    }

    #[test]
    fn masks_and_callee_saved() {
        let o = outcome_for(&sample_record());
        let spec = CompareSpec::default();

        let mut a = o.clone();
        a.regs.set(Gpr::Rdx, 1); // rdx_mask = 0 → ignored
        a.regs.set(Gpr::Rcx, 1); // caller-saved → ignored
        a.regs.xmm[0][0] ^= 1; // xmm mask = 0 → ignored
        assert!(compare_outcome(&o, &a, &spec).is_empty());

        let mut a = o.clone();
        a.regs.set(Gpr::Rax, 43);
        a.regs.set(Gpr::R12, 0);
        let m = compare_outcome(&o, &a, &spec);
        assert_eq!(m.len(), 2);
        assert!(matches!(m[0], Mismatch::Gpr { reg: Gpr::Rax, .. }));
        assert!(matches!(m[1], Mismatch::Gpr { reg: Gpr::R12, .. }));
        assert!(m[0].to_string().starts_with("rax: 0x2a vs 0x2b"));

        let no_callee = CompareSpec { compare_callee_saved: false, ..spec.clone() };
        assert_eq!(compare_outcome(&o, &a, &no_callee).len(), 1);

        let mut a = o.clone();
        a.regs.xmm[0][7] ^= 0x80; // sign bit of xmm0 low lane
        let m = compare_outcome(&o, &a, &CompareSpec::float_return());
        assert_eq!(m.len(), 1);
        assert!(matches!(m[0], Mismatch::Xmm { index: 0, lane: 0, .. }));
        let mut a = o.clone();
        a.regs.xmm[0][8] ^= 1; // high lane not compared for a double return
        assert!(compare_outcome(&o, &a, &CompareSpec::float_return()).is_empty());
    }

    #[test]
    fn status_mismatch_skips_registers_but_not_buffers() {
        let o = outcome_for(&sample_record());
        let mut a = o.clone();
        a.status = FfiStatus::GuestException;
        a.regs.set(Gpr::Rax, 0);
        a.bufs[1].bytes[0] = 0xEE;
        let m = compare_outcome(&o, &a, &CompareSpec::default());
        assert_eq!(m.len(), 2, "{m:?}");
        assert!(matches!(m[0], Mismatch::Status { .. }));
        assert!(matches!(m[1], Mismatch::BufBytes { index: 1, offset: 0, .. }));
    }

    #[test]
    fn mutation_every_output_byte_is_caught_and_volatile_ignored() {
        let o = outcome_for(&sample_record());
        for i in 0..o.bufs[1].bytes.len() {
            let mut a = o.clone();
            a.bufs[1].bytes[i] ^= 1;
            let m = compare_outcome(&o, &a, &CompareSpec::default());
            assert_eq!(
                m,
                vec![Mismatch::BufBytes {
                    index: 1,
                    addr: 0x7000_1000,
                    offset: i,
                    expected: o.bufs[1].bytes[i],
                    actual: o.bufs[1].bytes[i] ^ 1,
                    count: 1,
                    size: 12,
                    input_only: false,
                }]
            );
        }
        let mut a = o.clone();
        a.bufs[2].bytes = vec![9, 9];
        assert!(compare_outcome(&o, &a, &CompareSpec::default()).is_empty());

        let mut a = o.clone();
        a.bufs[0].bytes[0] = 0; // input-only buffer written
        a.bufs[0].bytes[2] = 0;
        let m = compare_outcome(&o, &a, &CompareSpec::default());
        assert!(matches!(m[0], Mismatch::BufBytes { input_only: true, count: 2, .. }));
        assert!(m[0].to_string().contains("input-only buffer was written"));
    }

    #[test]
    fn buffer_shape_mismatches() {
        let o = outcome_for(&sample_record());
        let mut a = o.clone();
        a.bufs[1].bytes.pop();
        assert!(matches!(compare_outcome(&o, &a, &CompareSpec::default())[0], Mismatch::BufSize { .. }));
        let mut a = o.clone();
        a.bufs.truncate(1);
        assert_eq!(
            compare_outcome(&o, &a, &CompareSpec::default()),
            vec![Mismatch::BufMissing { index: 1, addr: 0x7000_1000 }]
        );
    }

    #[test]
    fn case_pairing_replay_and_disk_round_trip() {
        let r = sample_record();
        let o = outcome_for(&r);
        let case = ShadowCase::new(r.clone(), o.clone()).unwrap();

        // A correct port reproduces the outcome.
        let good = |inp: &ShadowRecord| {
            let mut regs = inp.regs.clone();
            regs.set(Gpr::Rax, 42);
            let mut bufs = inp.bufs.clone();
            bufs[1].bytes = (0..12).collect();
            ShadowOutcome { input_key: 0, status: FfiStatus::Ok, regs, bufs }
        };
        assert!(case.replay(&CompareSpec::default(), good).is_empty());
        let bad = |inp: &ShadowRecord| {
            let mut out = good(inp);
            out.bufs[1].bytes[11] = 0;
            out
        };
        assert_eq!(case.replay(&CompareSpec::default(), bad).len(), 1);

        let mut wrong = o.clone();
        wrong.input_key ^= 1;
        assert!(matches!(ShadowCase::new(r.clone(), wrong), Err(CaseError::KeyMismatch { .. })));

        let dir = std::env::temp_dir().join(format!("sc-testkit-shadow-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let bin = case.store(&dir).unwrap();
        assert_eq!(bin, dir.join("GBVec3Normalize").join(format!("{}.bin", r.file_stem().unwrap())));
        // Dedup: a later seq of the same input keeps the first file.
        let mut later = r.clone();
        later.seq = 1234;
        assert_eq!(later.store(&dir).unwrap(), bin);
        assert_eq!(ShadowRecord::read_file(&bin).unwrap().seq, 7);
        assert_eq!(ShadowCase::load(&bin).unwrap(), case);
        assert_eq!(list_corpus(&dir).unwrap(), vec![bin.clone()]);
        assert!(matches!(ShadowRecord::read_file(dir.join("nope.bin")), Err(ShadowError::Io(_))));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn gpr_helpers() {
        assert_eq!(Gpr::ALL.len(), NUM_GPRS);
        for (i, g) in Gpr::ALL.iter().enumerate() {
            assert_eq!(*g as usize, i);
        }
        assert_eq!(Gpr::R15.name(), "r15");
        assert_eq!(Regs::default().get(Gpr::Rflags), 0x202);
        assert_eq!(FfiStatus::from_raw(2), FfiStatus::HostException);
        assert_eq!(FfiStatus::HostException.to_raw(), 2);
    }
}
