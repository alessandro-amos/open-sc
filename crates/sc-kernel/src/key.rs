//! Resource keys (`EA::ResourceMan::Key`) and Spark's name ⇄ key mapping
//! (SPLib `SPID.cpp`, `SPIDGenerator.cpp`).
//!
//! A key is the classic EA *TGI* triple, laid out in memory as
//! `{ instance: u32 @0, type: u32 @4, group: u32 @8 }`.
//!
//! # Textual form
//!
//! `SPKeyFromName` accepts `[group!]instance[.type]`:
//!
//! * **instance** — 8 hex digits (optionally `0x`-prefixed, must start with a
//!   decimal digit otherwise; 16 digits are also accepted and truncated to the
//!   low 32 bits) are taken literally; anything else is hashed with
//!   [`crate::hash::hash_name32`]. Only the text after the last
//!   `_` is considered for the literal form. An empty instance yields
//!   `0xFFFFFFFF`.
//! * **group** — if present: contains `@` → `0`; explicit 8-digit hex (after the
//!   last `_`) → literal; otherwise the hash of the whole group text with bit
//!   31 set. Absent → the caller's default group.
//! * **type** — absent → the caller's default type. Present: explicit hex →
//!   literal; otherwise resolved via [`KeyNameContext::type_from_name`], and
//!   if unknown hashed. An empty extension (`"name."`) yields `0xFFFFFFFF`.
//!
//! `SPNameFromKey` produces `0x%08x!0x%08x[.typename | .0x%08x]`, optionally
//! prefixed by `"<prefix>_"`.

use crate::ctype::{is_digit, is_xdigit};
use crate::hash::{NAMED_GROUP_FLAG, hash_name32, hash_name32_16};
use crate::string::{CodeUnit, c_str, from_utf16_lossy, strtou32};
use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::str::FromStr;

/// Sentinel used for "none / any" instance, type and group IDs.
pub const ID_NONE: u32 = 0xFFFF_FFFF;

/// Group used by [`KeyGenerator`] when the requested group has no scheme
/// (`MakeGroupID(1, 0, 0, 0)`).
pub const DEFAULT_GENERATED_GROUP: u32 = 0x4001_0000;

/// An `EA::ResourceMan::Key` (type/group/instance triple).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct ResourceKey {
    /// Instance ID (offset 0).
    pub instance: u32,
    /// Type ID (offset 4).
    pub type_id: u32,
    /// Group ID (offset 8).
    pub group: u32,
}

impl ResourceKey {
    /// Size of the in-memory representation.
    pub const SIZE: usize = 12;

    /// Builds a key from its parts.
    #[must_use]
    pub const fn new(instance: u32, type_id: u32, group: u32) -> Self {
        Self { instance, type_id, group }
    }

    /// Serializes in memory order (instance, type, group), little-endian.
    #[must_use]
    pub fn to_le_bytes(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.instance.to_le_bytes());
        out[4..8].copy_from_slice(&self.type_id.to_le_bytes());
        out[8..12].copy_from_slice(&self.group.to_le_bytes());
        out
    }

    /// Inverse of [`Self::to_le_bytes`].
    #[must_use]
    pub fn from_le_bytes(b: [u8; Self::SIZE]) -> Self {
        let w = |i: usize| u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]);
        Self::new(w(0), w(4), w(8))
    }

    /// `EA::ResourceMan::Key::SetLongInstanceId(u64)`: only the low 32 bits
    /// are stored in this build.
    pub fn set_long_instance_id(&mut self, id: u64) {
        // Truncation matches the original 32-bit store.
        self.instance = id as u32;
    }

    /// `SP::SetKeyKind(key, kind, subkind)`: rewrites the low 16 bits of the group.
    pub fn set_kind(&mut self, kind: u8, subkind: u8) {
        self.group = (self.group & 0xFFFF_0000) | (u32::from(kind) << 8) | u32::from(subkind);
    }

    /// `SP::SetKeyVariant(key, variant)`: rewrites group bits 24..30.
    pub fn set_variant(&mut self, variant: u32) {
        self.group = (self.group & 0xC0FF_FFFF) | ((variant & 0x3F) << 24);
    }

    /// `SPKeyFromName(Key&, const char*, defaultType, defaultGroup)`.
    ///
    /// Returns `None` for an empty name (the original returns `false` and
    /// leaves the key untouched).
    #[must_use]
    pub fn from_name(
        name: &str,
        default_type: u32,
        default_group: u32,
        ctx: &impl KeyNameContext,
    ) -> Option<Self> {
        parse_key(name.as_bytes(), default_type, default_group, ctx, Width::Narrow)
    }

    /// `SPKeyFromName(Key&, const wchar_t*, defaultType, defaultGroup)`.
    ///
    /// Identical to [`Self::from_name`] except for the wide-only group-scheme
    /// suffix: when no `!group` is given and
    /// [`KeyNameContext::has_group_scheme`] accepts `default_group`, a
    /// trailing `+N` (decimal, last `+` in the string) is added to the group
    /// and terminates the instance text.
    #[must_use]
    pub fn from_name16(
        name: &[u16],
        default_type: u32,
        default_group: u32,
        ctx: &impl KeyNameContext,
    ) -> Option<Self> {
        parse_key(name, default_type, default_group, ctx, Width::Wide)
    }

    /// `SPNameFromKey(key, &out, prefix)`.
    #[must_use]
    pub fn to_name(&self, ctx: &impl KeyNameContext, prefix: Option<&str>) -> String {
        let mut out = String::with_capacity(40);
        if let Some(p) = prefix {
            out.push_str(p);
            out.push('_');
        }
        out.push_str(&format!("0x{:08x}!0x{:08x}", self.group, self.instance));
        if let Some(tn) = ctx.name_from_type(self.type_id) {
            out.push('.');
            out.push_str(&tn);
        } else if self.type_id != 0 {
            out.push_str(&format!(".0x{:08x}", self.type_id));
        }
        out
    }
}

impl fmt::Display for ResourceKey {
    /// Formats as `SPNameFromKey` with no type registry and no prefix.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_name(&(), None))
    }
}

/// Error returned by [`ResourceKey::from_str`] for an empty string.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EmptyKeyName;

impl fmt::Display for EmptyKeyName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("empty resource key name")
    }
}

impl std::error::Error for EmptyKeyName {}

impl FromStr for ResourceKey {
    type Err = EmptyKeyName;

    /// Parses with [`ResourceKey::from_name`], default type/group [`ID_NONE`]
    /// and no type registry.
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_name(s, ID_NONE, ID_NONE, &()).ok_or(EmptyKeyName)
    }
}

/// Services the name ⇄ key conversion needs from the resource manager.
/// Every method has a neutral default, so `()` is a valid context.
pub trait KeyNameContext {
    /// `Manager::GetTypeFromTypename` — `None` if unknown.
    fn type_from_name(&self, _name: &str) -> Option<u32> {
        None
    }
    /// `Manager::GetTypenameFromType` — `None` if unknown.
    fn name_from_type(&self, _type_id: u32) -> Option<String> {
        None
    }
    /// `SP::HasGroupScheme(group)`.
    fn has_group_scheme(&self, _group: u32) -> bool {
        false
    }
}

impl KeyNameContext for () {}

/// A simple bidirectional, ASCII case-insensitive type-name registry.
#[derive(Debug, Clone, Default)]
pub struct TypeNameTable {
    by_name: HashMap<String, u32>,
    by_id: HashMap<u32, String>,
}

impl TypeNameTable {
    /// Creates an empty table.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers `name` ⇄ `type_id` (later registrations win).
    pub fn insert(&mut self, name: &str, type_id: u32) {
        self.by_name.insert(name.to_ascii_lowercase(), type_id);
        self.by_id.insert(type_id, name.to_owned());
    }

    /// Number of registered types.
    #[must_use]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    /// `true` if no type is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

impl KeyNameContext for TypeNameTable {
    fn type_from_name(&self, name: &str) -> Option<u32> {
        self.by_name.get(&name.to_ascii_lowercase()).copied()
    }
    fn name_from_type(&self, type_id: u32) -> Option<String> {
        self.by_id.get(&type_id).cloned()
    }
}

/// `SP::MakeGroupID(scheme, variant, kind, subkind)`:
/// `0x40000000 | (variant & 0x3F) << 24 | (scheme & 0xFF) << 16 | (kind & 0xFF) << 8 | (subkind & 0xFF)`.
#[must_use]
pub const fn make_group_id(scheme: u32, variant: u32, kind: u32, subkind: u32) -> u32 {
    0x4000_0000
        | ((variant & 0x3F) << 24)
        | ((scheme & 0xFF) << 16)
        | ((kind & 0xFF) << 8)
        | (subkind & 0xFF)
}

/// Decoded view of a group ID's bit fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u32);

impl GroupId {
    /// `true` for groups produced by name hashing (bit 31 set).
    #[must_use]
    pub const fn is_named(self) -> bool {
        self.0 & NAMED_GROUP_FLAG != 0
    }
    /// `true` for groups built by [`make_group_id`] (top bits `01`).
    #[must_use]
    pub const fn is_scheme_group(self) -> bool {
        self.0 & 0xC000_0000 == 0x4000_0000
    }
    /// Scheme byte (bits 16..24).
    #[must_use]
    pub const fn scheme(self) -> u8 {
        (self.0 >> 16) as u8
    }
    /// Variant (bits 24..30).
    #[must_use]
    pub const fn variant(self) -> u8 {
        ((self.0 >> 24) & 0x3F) as u8
    }
    /// Kind byte (bits 8..16).
    #[must_use]
    pub const fn kind(self) -> u8 {
        (self.0 >> 8) as u8
    }
    /// Sub-kind byte (bits 0..8).
    #[must_use]
    pub const fn subkind(self) -> u8 {
        self.0 as u8
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Width {
    Narrow,
    Wide,
}

fn find<T: CodeUnit>(s: &[T], range: std::ops::Range<usize>, c: u8) -> Option<usize> {
    let needle = T::from_ascii(c);
    s[range.clone()].iter().position(|x| *x == needle).map(|i| range.start + i)
}

fn rfind<T: CodeUnit>(s: &[T], range: std::ops::Range<usize>, c: u8) -> Option<usize> {
    let needle = T::from_ascii(c);
    s[range.clone()].iter().rposition(|x| *x == needle).map(|i| range.start + i)
}

/// `(anonymous)::GetExplicitIDStart(begin, end, skipToUnderscore, allow64)`.
/// Returns the index where literal hex digits start, if `[begin, end)` is an
/// explicit ID.
fn explicit_id_start<T: CodeUnit>(
    s: &[T],
    begin: usize,
    end: usize,
    skip_to_underscore: bool,
    allow_64: bool,
) -> Option<usize> {
    let mut b = begin;
    if skip_to_underscore
        && let Some(u) = rfind(s, begin..end, b'_')
    {
        b = u + 1;
    }
    if end.saturating_sub(b) < 8 {
        return None;
    }
    let at = |i: usize| s[i].value();
    if at(b) == u32::from(b'0') && (at(b + 1) | 0x20) == u32::from(b'x') {
        b += 2;
    } else if !is_digit(at(b)) {
        return None;
    }
    if !s[b..end].iter().all(|c| is_xdigit(c.value())) {
        return None;
    }
    match end - b {
        8 => Some(b),
        16 if allow_64 => Some(b),
        _ => None,
    }
}

/// Width-specific pieces of the key parser (narrow `char` vs 16-bit `wchar_t`).
trait KeyUnit: CodeUnit {
    /// `HashName32` for this width.
    fn hash_name(s: &[Self]) -> u32;
    /// Text handed to [`KeyNameContext::type_from_name`].
    fn decode(s: &[Self]) -> String;
}

impl KeyUnit for u8 {
    fn hash_name(s: &[Self]) -> u32 {
        hash_name32(s)
    }
    fn decode(s: &[Self]) -> String {
        String::from_utf8_lossy(s).into_owned()
    }
}

impl KeyUnit for u16 {
    fn hash_name(s: &[Self]) -> u32 {
        hash_name32_16(s)
    }
    fn decode(s: &[Self]) -> String {
        from_utf16_lossy(s)
    }
}

fn hex_at<T: CodeUnit>(s: &[T], start: usize) -> u32 {
    strtou32(&s[start..], 16).map_or(0, |p| p.value)
}

fn parse_key<T: KeyUnit>(
    name: &[T],
    default_type: u32,
    default_group: u32,
    ctx: &impl KeyNameContext,
    width: Width,
) -> Option<ResourceKey> {
    let name = c_str(name);
    if name.is_empty() {
        return None;
    }
    let len = name.len();
    let mut key = ResourceKey::new(0, default_type, default_group);

    let dot = find(name, 0..len, b'.');
    let (mut inst_end, ext) = dot.map_or((len, None), |d| (d, Some(d + 1)));
    let bang = find(name, 0..inst_end, b'!');
    key.group = if bang.is_some() { ID_NONE } else { default_group };
    let inst_start = bang.map_or(0, |b| b + 1);

    if inst_start == inst_end {
        key.set_long_instance_id(u64::MAX);
    } else {
        if width == Width::Wide
            && bang.is_none()
            && ctx.has_group_scheme(default_group)
            && let Some(plus) = rfind(name, 0..len, b'+')
        {
            let add = strtou32(&name[plus..], 10).map_or(0, |p| p.value);
            key.group = key.group.wrapping_add(add);
            inst_end = plus;
        }
        key.instance = match explicit_id_start(name, inst_start, inst_end, true, true) {
            Some(i) => hex_at(name, i),
            None => T::hash_name(&name[inst_start..inst_end.max(inst_start)]),
        };
    }

    if let Some(group_end) = bang.filter(|b| *b > 0) {
        key.group = if find(name, 0..group_end, b'@').is_some() {
            0
        } else {
            let start = rfind(name, 0..group_end, b'_').map_or(0, |u| u + 1);
            match explicit_id_start(name, start, group_end, false, false) {
                Some(i) => hex_at(name, i),
                None => T::hash_name(&name[..group_end]) | NAMED_GROUP_FLAG,
            }
        };
    }

    if let Some(e) = ext {
        key.type_id = ID_NONE;
        let ext = &name[e..];
        if !ext.is_empty() {
            key.type_id = match explicit_id_start(ext, 0, ext.len(), false, false) {
                Some(i) => hex_at(ext, i),
                None => ctx
                    .type_from_name(&T::decode(ext))
                    .filter(|t| *t != ID_NONE)
                    .unwrap_or_else(|| T::hash_name(ext)),
            };
        }
    }
    Some(key)
}

/// `SP::cIDGenerator`: hands out unique instance IDs per group scheme.
///
/// Each scheme byte has its own counter. The first key of a scheme receives
/// the generator seed; later keys pre-increment. A caller-supplied predicate
/// reports collisions (the original consults the save-area records) and the
/// counter is bumped until a free key is found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyGenerator {
    seed: u32,
    counters: BTreeMap<u8, u32>,
}

impl KeyGenerator {
    /// Creates a generator. The original seeds with `EA::COM::GenerateGuid32`;
    /// pass any value (a fixed seed gives reproducible IDs).
    #[must_use]
    pub const fn new(seed: u32) -> Self {
        Self { seed, counters: BTreeMap::new() }
    }

    /// `cIDGenerator::CreateKey(key, type, scheme, variant, kind, subkind)`.
    pub fn create_key(
        &mut self,
        type_id: u32,
        group_parts: [u32; 4],
        ctx: &impl KeyNameContext,
        is_taken: impl FnMut(&ResourceKey) -> bool,
    ) -> ResourceKey {
        let [scheme, variant, kind, subkind] = group_parts;
        let group = make_group_id(scheme, variant, kind, subkind);
        self.create_key_with_group(type_id, group, ctx, is_taken)
    }

    /// `cIDGenerator::CreateKeyWithGroup(key, type, group)`.
    ///
    /// If `ctx.has_group_scheme(group)` is false the key is placed in
    /// [`DEFAULT_GENERATED_GROUP`].
    pub fn create_key_with_group(
        &mut self,
        type_id: u32,
        group: u32,
        ctx: &impl KeyNameContext,
        mut is_taken: impl FnMut(&ResourceKey) -> bool,
    ) -> ResourceKey {
        let effective_group =
            if ctx.has_group_scheme(group) { group } else { DEFAULT_GENERATED_GROUP };
        let bucket = GroupId(group).scheme();
        let counter = self
            .counters
            .entry(bucket)
            .and_modify(|c| *c = c.wrapping_add(1))
            .or_insert(self.seed);
        let mut key = ResourceKey::new(*counter, type_id, effective_group);
        while is_taken(&key) {
            *counter = counter.wrapping_add(1);
            key.instance = *counter;
        }
        key
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hash::sp_id_from_name;
    use crate::string::to_utf16;

    fn k(name: &str) -> ResourceKey {
        ResourceKey::from_name(name, 0x1111_1111, 0x2222_2222, &()).unwrap()
    }

    #[test]
    fn layout_roundtrip() {
        let key = ResourceKey::new(1, 2, 3);
        let b = key.to_le_bytes();
        assert_eq!(b, [1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0]);
        assert_eq!(ResourceKey::from_le_bytes(b), key);
    }

    #[test]
    fn make_group_id_matches_original() {
        assert_eq!(make_group_id(1, 0, 0, 0), DEFAULT_GENERATED_GROUP);
        assert_eq!(make_group_id(0x12, 0x3, 0x45, 0x67), 0x4312_4567);
        // Masks: variant to 6 bits, others to 8.
        assert_eq!(make_group_id(0x1FF, 0xFF, 0x1FF, 0x1FF), 0x7FFF_FFFF);
        let g = GroupId(0x4312_4567);
        assert!(g.is_scheme_group() && !g.is_named());
        assert_eq!((g.scheme(), g.variant(), g.kind(), g.subkind()), (0x12, 3, 0x45, 0x67));
    }

    #[test]
    fn set_kind_and_variant() {
        let mut key = ResourceKey::new(0, 0, 0xFFFF_FFFF);
        key.set_kind(0x12, 0x34);
        assert_eq!(key.group, 0xFFFF_1234);
        key.set_variant(0x7F);
        assert_eq!(key.group, 0xFFFF_1234 & 0xC0FF_FFFF | 0x3F00_0000);
        key.set_long_instance_id(0x1_2345_6789);
        assert_eq!(key.instance, 0x2345_6789);
    }

    #[test]
    fn plain_name_uses_defaults() {
        let key = k("Building");
        assert_eq!(key.instance, sp_id_from_name("building"));
        assert_eq!(key.type_id, 0x1111_1111);
        assert_eq!(key.group, 0x2222_2222);
        assert_eq!(ResourceKey::from_name("", 0, 0, &()), None);
    }

    #[test]
    fn explicit_hex_parts() {
        let key = k("0x00000010!0x12345678.0x0000abcd");
        assert_eq!(key, ResourceKey::new(0x1234_5678, 0xABCD, 0x10));
        // No 0x prefix but leading decimal digit, exactly 8 digits.
        assert_eq!(k("1234abcd").instance, 0x1234_ABCD);
        // Leading letter => hashed.
        assert_eq!(k("abcd1234").instance, hash_name32(b"abcd1234"));
        // Wrong length => hashed.
        assert_eq!(k("0x1234").instance, hash_name32(b"0x1234"));
        // 16 digits allowed for the instance; low 32 bits kept.
        assert_eq!(k("0x123456789abcdef0").instance, 0x9ABC_DEF0);
        // ... but not for the group.
        let g = k("0x123456789abcdef0!x").group;
        assert_eq!(g, hash_name32(b"0x123456789abcdef0") | NAMED_GROUP_FLAG);
    }

    #[test]
    fn instance_underscore_prefix() {
        // Only the text after the last '_' is checked for a literal ID ...
        assert_eq!(k("prop_0x0000beef").instance, 0xBEEF);
        // ... but hashing covers the whole instance text.
        assert_eq!(k("prop_thing").instance, hash_name32(b"prop_thing"));
    }

    #[test]
    fn group_rules() {
        assert_eq!(k("MyGroup!inst").group, hash_name32(b"MyGroup") | NAMED_GROUP_FLAG);
        assert_eq!(k("my@group!inst").group, 0);
        assert_eq!(k("pre_0x00000042!inst").group, 0x42);
        // Leading '!' => empty group text => group stays ID_NONE.
        assert_eq!(k("!inst").group, ID_NONE);
        // A '!' after the dot belongs to the extension.
        assert_eq!(k("inst.a!b").group, 0x2222_2222);
    }

    #[test]
    fn empty_parts() {
        assert_eq!(k("grp!").instance, ID_NONE);
        assert_eq!(k(".type").instance, ID_NONE);
        assert_eq!(k("inst.").type_id, ID_NONE);
        assert_eq!(k("inst.png").type_id, hash_name32(b"png"));
    }

    #[test]
    fn type_registry_lookup() {
        let mut t = TypeNameTable::new();
        t.insert("PNG", 0x2F7D_0004);
        assert_eq!(t.len(), 1);
        assert!(!t.is_empty());
        let key = ResourceKey::from_name("icon.png", 0, 0, &t).unwrap();
        assert_eq!(key.type_id, 0x2F7D_0004);
        assert_eq!(key.to_name(&t, None), format!("0x00000000!0x{:08x}.PNG", key.instance));
    }

    #[test]
    fn name_formatting() {
        let key = ResourceKey::new(0xDEAD_BEEF, 0x1234, 0x40);
        assert_eq!(key.to_string(), "0x00000040!0xdeadbeef.0x00001234");
        assert_eq!(key.to_name(&(), Some("pfx")), "pfx_0x00000040!0xdeadbeef.0x00001234");
        let untyped = ResourceKey::new(1, 0, 2);
        assert_eq!(untyped.to_string(), "0x00000002!0x00000001");
    }

    #[test]
    fn display_parse_roundtrip() {
        for key in [
            ResourceKey::new(0, 1, 0),
            ResourceKey::new(0xFFFF_FFFE, 0x8000_0000, 0x7FFF_FFFF),
            ResourceKey::new(0x0123_4567, 0x89AB_CDEF, 0x4001_0000),
        ] {
            assert_eq!(key.to_string().parse::<ResourceKey>(), Ok(key));
        }
        assert_eq!("".parse::<ResourceKey>(), Err(EmptyKeyName));
        assert_eq!(EmptyKeyName.to_string(), "empty resource key name");
    }

    #[test]
    fn wide_matches_narrow_for_ascii() {
        for name in ["Foo", "grp!Inst.ext", "0x00000001!0x00000002.0x00000003", "a@b!c", "x."] {
            let n = ResourceKey::from_name(name, 7, 9, &()).unwrap();
            let w = ResourceKey::from_name16(&to_utf16(name), 7, 9, &()).unwrap();
            assert_eq!(n, w, "{name}");
        }
        assert_eq!(ResourceKey::from_name16(&[0, 65], 0, 0, &()), None);
    }

    #[test]
    fn high_bytes_hash_differently_by_width() {
        // Narrow hashing sign-extends UTF-8 bytes; wide hashes code units.
        let n = ResourceKey::from_name("é", 0, 0, &()).unwrap();
        let w = ResourceKey::from_name16(&to_utf16("é"), 0, 0, &()).unwrap();
        assert_eq!(n.instance, hash_name32("é".as_bytes()));
        assert_eq!(w.instance, hash_name32_16(&[0xE9]));
        assert_ne!(n.instance, w.instance);
    }

    struct Schemes;
    impl KeyNameContext for Schemes {
        fn has_group_scheme(&self, group: u32) -> bool {
            GroupId(group).is_scheme_group()
        }
    }

    #[test]
    fn wide_group_scheme_suffix() {
        let base = make_group_id(2, 0, 0, 0);
        let key = ResourceKey::from_name16(&to_utf16("tree+5"), 0, base, &Schemes).unwrap();
        assert_eq!(key.group, base + 5);
        assert_eq!(key.instance, hash_name32_16(&to_utf16("tree")));
        // Narrow variant ignores '+'.
        let n = ResourceKey::from_name("tree+5", 0, base, &Schemes).unwrap();
        assert_eq!(n.group, base);
        assert_eq!(n.instance, hash_name32(b"tree+5"));
        // Without a scheme the suffix is part of the name.
        let plain = ResourceKey::from_name16(&to_utf16("tree+5"), 0, 0x123, &Schemes).unwrap();
        assert_eq!(plain.group, 0x123);
    }

    #[test]
    fn key_generator_counters() {
        let mut g = KeyGenerator::new(100);
        let a = g.create_key(7, [3, 0, 0, 0], &Schemes, |_| false);
        assert_eq!(a, ResourceKey::new(100, 7, make_group_id(3, 0, 0, 0)));
        let b = g.create_key(7, [3, 0, 0, 0], &Schemes, |_| false);
        assert_eq!(b.instance, 101);
        // Another scheme starts from the seed again.
        let c = g.create_key(7, [4, 0, 0, 0], &Schemes, |_| false);
        assert_eq!(c.instance, 100);
        // Collisions bump the counter.
        let d = g.create_key(7, [3, 0, 0, 0], &Schemes, |k| k.instance < 105);
        assert_eq!(d.instance, 105);
        assert_eq!(g.create_key(7, [3, 0, 0, 0], &Schemes, |_| false).instance, 106);
        // Without a registered scheme the default group is used.
        let e = g.create_key_with_group(7, 0x1234_5678, &(), |_| false);
        assert_eq!(e.group, DEFAULT_GENERATED_GROUP);
    }
}
