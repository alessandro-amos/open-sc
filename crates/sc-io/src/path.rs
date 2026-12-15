//! Canonical, case-insensitive virtual paths.

use crate::{Error, Result};
use core::fmt;
use core::hash::{Hash, Hasher};
use core::str::FromStr;

/// A normalized virtual path: optional drive/mount prefix, forward slashes,
/// no `.`/empty segments, `..` resolved. Comparison is ASCII case-insensitive
/// while the original casing is preserved for display.
#[derive(Debug, Clone)]
pub struct VirtualPath {
    prefix: Option<String>,
    absolute: bool,
    segments: Vec<String>,
}

fn push_segment(
    segs: &mut Vec<String>,
    absolute: bool,
    part: &str,
    original: &str,
) -> Result<()> {
    match part {
        "" | "." => {}
        ".." => {
            let can_pop = segs.last().is_some_and(|l| l.as_str() != "..");
            if can_pop {
                segs.pop();
            } else if absolute {
                return Err(Error::InvalidPath(original.to_string()));
            } else {
                segs.push("..".to_string());
            }
        }
        p => {
            if p.contains('\0') {
                return Err(Error::InvalidPath(original.to_string()));
            }
            segs.push(p.to_string());
        }
    }
    Ok(())
}

fn split_prefix(s: &str) -> (Option<&str>, &str) {
    if let Some(idx) = s.find(':') {
        let cand = &s[..idx];
        let ok = !cand.is_empty()
            && cand
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.');
        if ok {
            return (Some(cand), &s[idx + 1..]);
        }
    }
    (None, s)
}

impl VirtualPath {
    /// The absolute root path `/`.
    pub fn root() -> Self {
        Self { prefix: None, absolute: true, segments: Vec::new() }
    }

    /// Builds a path directly from already-clean segments.
    pub fn from_parts(prefix: Option<&str>, absolute: bool, segments: Vec<String>) -> Self {
        Self { prefix: prefix.map(str::to_string), absolute, segments }
    }

    /// Parses and normalizes `s`.
    pub fn parse(s: &str) -> Result<Self> {
        let unified = s.replace('\\', "/");
        let (prefix, rest) = split_prefix(&unified);
        let absolute = rest.starts_with('/');
        let mut segments = Vec::new();
        for part in rest.split('/') {
            push_segment(&mut segments, absolute, part, s)?;
        }
        Ok(Self { prefix: prefix.map(str::to_string), absolute, segments })
    }

    /// Drive or mount prefix, without the colon.
    pub fn prefix(&self) -> Option<&str> {
        self.prefix.as_deref()
    }
    /// Whether the path is rooted.
    pub fn is_absolute(&self) -> bool {
        self.absolute
    }
    /// Normalized segments.
    pub fn segments(&self) -> &[String] {
        &self.segments
    }
    /// True if there are no segments.
    pub fn is_root(&self) -> bool {
        self.segments.is_empty()
    }
    /// Segments joined with `/`, no prefix or leading slash.
    pub fn relative_string(&self) -> String {
        self.segments.join("/")
    }
    /// Last segment.
    pub fn file_name(&self) -> Option<&str> {
        self.segments.last().map(String::as_str)
    }

    fn split_name(&self) -> Option<(&str, Option<&str>)> {
        let name = self.file_name()?;
        match name.rfind('.') {
            Some(i) if i > 0 && i + 1 < name.len() => Some((&name[..i], Some(&name[i + 1..]))),
            _ => Some((name, None)),
        }
    }

    /// File name without its extension.
    pub fn stem(&self) -> Option<&str> {
        self.split_name().map(|(s, _)| s)
    }
    /// Extension without the dot.
    pub fn extension(&self) -> Option<&str> {
        self.split_name().and_then(|(_, e)| e)
    }

    /// The path without its last segment.
    pub fn parent(&self) -> Option<Self> {
        if self.segments.is_empty() {
            return None;
        }
        let mut p = self.clone();
        p.segments.pop();
        Some(p)
    }

    /// Joins `other`; an absolute or prefixed `other` replaces `self`.
    pub fn join(&self, other: &str) -> Result<Self> {
        let o = Self::parse(other)?;
        if o.prefix.is_some() || o.absolute {
            return Ok(o);
        }
        let mut out = self.clone();
        for seg in &o.segments {
            push_segment(&mut out.segments, out.absolute, seg, other)?;
        }
        Ok(out)
    }

    /// Appends a single plain segment.
    pub fn child(&self, name: &str) -> Result<Self> {
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', '\0']) {
            return Err(Error::InvalidPath(name.to_string()));
        }
        let mut out = self.clone();
        out.segments.push(name.to_string());
        Ok(out)
    }

    /// Replaces (or removes, if `ext` is empty) the extension.
    pub fn with_extension(&self, ext: &str) -> Result<Self> {
        let stem = self
            .stem()
            .ok_or_else(|| Error::InvalidPath(self.to_string()))?
            .to_string();
        let name = if ext.is_empty() { stem } else { format!("{stem}.{ext}") };
        let mut out = self.clone();
        out.segments.pop();
        out.segments.push(name);
        Ok(out)
    }

    /// Case-insensitive prefix equality.
    pub fn prefix_eq(&self, other: &Self) -> bool {
        match (&self.prefix, &other.prefix) {
            (None, None) => true,
            (Some(a), Some(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        }
    }

    /// If `base`'s prefix and segments lead `self`, returns the remaining segments.
    pub fn segments_after(&self, base: &Self) -> Option<&[String]> {
        if !self.prefix_eq(base) || base.segments.len() > self.segments.len() {
            return None;
        }
        let n = base.segments.len();
        let same = self.segments[..n]
            .iter()
            .zip(&base.segments)
            .all(|(a, b)| a.eq_ignore_ascii_case(b));
        same.then(|| &self.segments[n..])
    }

    /// Whether `base` is a (case-insensitive) ancestor of or equal to `self`.
    pub fn starts_with(&self, base: &Self) -> bool {
        self.absolute == base.absolute && self.segments_after(base).is_some()
    }

    /// Relative remainder after `base`.
    pub fn strip_prefix(&self, base: &Self) -> Option<Self> {
        if self.absolute != base.absolute {
            return None;
        }
        self.segments_after(base)
            .map(|rest| Self { prefix: None, absolute: false, segments: rest.to_vec() })
    }

    /// Lowercase canonical string used for lookups.
    pub fn key(&self) -> String {
        self.to_string().to_ascii_lowercase()
    }
}

/// Normalizes `s` to canonical string form.
pub fn normalize(s: &str) -> Result<String> {
    VirtualPath::parse(s).map(|p| p.to_string())
}

impl fmt::Display for VirtualPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if let Some(p) = &self.prefix {
            write!(f, "{p}:")?;
        }
        if self.absolute {
            f.write_str("/")?;
        }
        f.write_str(&self.segments.join("/"))
    }
}

impl FromStr for VirtualPath {
    type Err = Error;
    fn from_str(s: &str) -> Result<Self> {
        Self::parse(s)
    }
}

impl PartialEq for VirtualPath {
    fn eq(&self, other: &Self) -> bool {
        self.absolute == other.absolute
            && self.prefix_eq(other)
            && self.segments.len() == other.segments.len()
            && self
                .segments
                .iter()
                .zip(&other.segments)
                .all(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

impl Eq for VirtualPath {}

impl Hash for VirtualPath {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.key().hash(state);
    }
}

impl PartialOrd for VirtualPath {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for VirtualPath {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// Case-insensitive glob match. `?` matches one non-`/` character, `*` any run
/// of non-`/` characters, `**` any run including `/`.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    fn rec(p: &[u8], t: &[u8]) -> bool {
        let Some(&c) = p.first() else {
            return t.is_empty();
        };
        match c {
            b'*' => {
                let double = p.get(1) == Some(&b'*');
                let rest = &p[if double { 2 } else { 1 }..];
                let mut i = 0;
                loop {
                    if rec(rest, &t[i..]) {
                        return true;
                    }
                    if i >= t.len() || (!double && t[i] == b'/') {
                        return false;
                    }
                    i += 1;
                }
            }
            b'?' => !t.is_empty() && t[0] != b'/' && rec(&p[1..], &t[1..]),
            _ => !t.is_empty() && t[0] == c && rec(&p[1..], &t[1..]),
        }
    }
    let p = pattern.to_ascii_lowercase();
    let t = text.to_ascii_lowercase();
    rec(p.as_bytes(), t.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn p(s: &str) -> VirtualPath {
        VirtualPath::parse(s).unwrap()
    }

    #[test]
    fn backslashes_and_duplicates() {
        assert_eq!(normalize("a\\b//c/").unwrap(), "a/b/c");
        assert_eq!(normalize("/a/./b").unwrap(), "/a/b");
    }

    #[test]
    fn dotdot_resolution() {
        assert_eq!(normalize("/a/b/../c").unwrap(), "/a/c");
        assert_eq!(normalize("a/../../b").unwrap(), "../b");
        assert!(matches!(
            VirtualPath::parse("/a/../.."),
            Err(Error::InvalidPath(_))
        ));
    }

    #[test]
    fn prefix_parsing() {
        let v = p("C:\\Games\\SimCity");
        assert_eq!(v.prefix(), Some("C"));
        assert_eq!(v.to_string(), "C:/Games/SimCity");
        let m = p("data:/tex/a.dds");
        assert_eq!(m.prefix(), Some("data"));
        assert!(m.is_absolute());
        assert_eq!(m.to_string(), "data:/tex/a.dds");
    }

    #[test]
    fn root_and_empty() {
        assert_eq!(VirtualPath::root().to_string(), "/");
        assert!(VirtualPath::root().is_root());
        assert_eq!(p("").to_string(), "");
        assert!(VirtualPath::root().parent().is_none());
    }

    #[test]
    fn case_insensitive_eq_and_hash() {
        assert_eq!(p("/Data/Foo.DDS"), p("/data/foo.dds"));
        assert_ne!(p("/a"), p("a"));
        assert_ne!(p("x:/a"), p("/a"));
        let mut set = HashSet::new();
        set.insert(p("/A/B"));
        assert!(set.contains(&p("/a/b")));
        assert!(p("/a") < p("/b"));
    }

    #[test]
    fn stem_and_extension() {
        let v = p("/x/model.final.rw4");
        assert_eq!(v.file_name(), Some("model.final.rw4"));
        assert_eq!(v.stem(), Some("model.final"));
        assert_eq!(v.extension(), Some("rw4"));
        assert_eq!(p("/x/.hidden").extension(), None);
        assert_eq!(p("/x/.hidden").stem(), Some(".hidden"));
        assert_eq!(p("/x/trail.").extension(), None);
        assert_eq!(VirtualPath::root().stem(), None);
    }

    #[test]
    fn join_behaviour() {
        assert_eq!(p("/a/b").join("c/../d").unwrap().to_string(), "/a/b/d");
        assert_eq!(p("/a/b").join("/z").unwrap().to_string(), "/z");
        assert_eq!(p("/a").join("d:/q").unwrap().to_string(), "d:/q");
        assert!(p("/").join("..").is_err());
    }

    #[test]
    fn child_validation() {
        assert_eq!(p("/a").child("b").unwrap().to_string(), "/a/b");
        assert!(p("/a").child("b/c").is_err());
        assert!(p("/a").child("..").is_err());
        assert!(p("/a").child("").is_err());
    }

    #[test]
    fn with_extension_cases() {
        assert_eq!(p("/a/b.txt").with_extension("md").unwrap().to_string(), "/a/b.md");
        assert_eq!(p("/a/b.txt").with_extension("").unwrap().to_string(), "/a/b");
        assert_eq!(p("/a/b").with_extension("x").unwrap().to_string(), "/a/b.x");
        assert!(VirtualPath::root().with_extension("x").is_err());
    }

    #[test]
    fn parent_chain() {
        let v = p("/a/b");
        assert_eq!(v.parent().unwrap().to_string(), "/a");
        assert_eq!(v.parent().unwrap().parent().unwrap().to_string(), "/");
    }

    #[test]
    fn starts_with_and_strip() {
        let v = p("/Data/Tex/a.dds");
        assert!(v.starts_with(&p("/data")));
        assert!(!v.starts_with(&p("/other")));
        assert!(!v.starts_with(&p("data")));
        assert_eq!(v.strip_prefix(&p("/DATA")).unwrap().to_string(), "Tex/a.dds");
        assert!(v.strip_prefix(&p("/x")).is_none());
    }

    #[test]
    fn nul_rejected() {
        assert!(VirtualPath::parse("a\0b").is_err());
    }

    #[test]
    fn from_str_works() {
        let v: VirtualPath = "/a/b".parse().unwrap();
        assert_eq!(v.segments(), &["a".to_string(), "b".to_string()]);
        assert_eq!(v.relative_string(), "a/b");
    }

    #[test]
    fn glob_basics() {
        assert!(glob_match("*.dds", "a.DDS"));
        assert!(!glob_match("*.dds", "dir/a.dds"));
        assert!(glob_match("**/*.dds", "dir/sub/a.dds"));
        assert!(glob_match("tex/?.png", "tex/a.png"));
        assert!(!glob_match("tex/?.png", "tex/ab.png"));
        assert!(glob_match("", ""));
        assert!(!glob_match("", "a"));
        assert!(glob_match("a**", "a/b/c"));
        assert!(glob_match("*", ""));
    }
}
