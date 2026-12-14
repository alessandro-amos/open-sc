//! Dicionário reverso de hashes FNV (`EA::StdC::FNV1_String8`: FNV-1 32 bits, primo
//! `0x01000193`, semente `0x811c9dc5`, modos exato/minúsculo) e FNV-1a, alimentado por strings
//! de `__TEXT,__cstring`, nomes demangled, `SimCityData/Config/*.txt` e recursos de texto do
//! `SimCity_App.package` (DBPF 3 + RefPack). Também ingere os pares explícitos
//! `property Nome 0xHASH` de `Properties.txt`.

use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

pub const FNV_SEED: u32 = 0x811c_9dc5;
pub const FNV_PRIME: u32 = 0x0100_0193;

pub fn fnv1_32(s: &[u8], seed: u32) -> u32 {
    let mut h = seed;
    for &c in s {
        h = h.wrapping_mul(FNV_PRIME) ^ c as u32;
    }
    h
}

pub fn fnv1a_32(s: &[u8], seed: u32) -> u32 {
    let mut h = seed;
    for &c in s {
        h = (h ^ c as u32).wrapping_mul(FNV_PRIME);
    }
    h
}

/// Entrada recuperada do dicionário.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Hit {
    pub hash: u32,
    pub algo: &'static str,
    pub case: &'static str,
    pub text: String,
    pub source: &'static str,
}

fn source_rank(s: &str) -> u8 {
    match s {
        "explicit:Properties.txt" => 0,
        "cstring" => 1,
        "config" => 2,
        "package:SimCity_App" => 3,
        "symbols" => 5,
        s if s.starts_with("package:") => 4,
        _ => 9,
    }
}

impl Hit {
    /// Ordem de preferência para nomear um hash.
    pub fn pref(&self) -> (u8, u8, u8, usize, &str) {
        let a = match self.algo {
            "explicit" => 0,
            "fnv1" => 1,
            _ => 2,
        };
        let c = if self.case == "exact" { 0 } else { 1 };
        (a, source_rank(self.source), c, self.text.len(), &self.text)
    }
}

/// Coletor: só guarda textos cujos hashes estão no conjunto procurado.
pub struct Dict<'a> {
    pub want: &'a BTreeSet<u32>,
    pub hits: BTreeSet<Hit>,
    pub texts: usize,
}

impl<'a> Dict<'a> {
    pub fn new(want: &'a BTreeSet<u32>) -> Self {
        Dict { want, hits: BTreeSet::new(), texts: 0 }
    }
    pub fn add(&mut self, text: &str, source: &'static str) {
        let t = text.trim();
        if t.len() < 2 || t.len() > 256 {
            return;
        }
        self.texts += 1;
        let lower = t.to_ascii_lowercase();
        let variants: [(&[u8], &'static str); 2] = [(t.as_bytes(), "exact"), (lower.as_bytes(), "lower")];
        for (bytes, case) in variants {
            if case == "lower" && lower == t {
                continue;
            }
            for (algo, h) in [("fnv1", fnv1_32(bytes, FNV_SEED)), ("fnv1a", fnv1a_32(bytes, FNV_SEED))] {
                if self.want.contains(&h) {
                    let text = if case == "lower" { lower.clone() } else { t.to_string() };
                    self.hits.insert(Hit { hash: h, algo, case, text, source });
                }
            }
        }
    }
    /// Texto inteiro + identificadores contidos.
    pub fn add_with_tokens(&mut self, text: &str, source: &'static str) {
        self.add(text, source);
        for tok in tokens(text) {
            if tok.len() != text.trim().len() {
                self.add(tok, source);
            }
        }
    }
    pub fn add_explicit(&mut self, name: &str, hash: u32) {
        if self.want.contains(&hash) {
            self.hits.insert(Hit { hash, algo: "explicit", case: "exact", text: name.to_string(), source: "explicit:Properties.txt" });
        }
    }
}

/// Identificadores `[A-Za-z_][A-Za-z0-9_]*` (e com `-`/`.` internos) de ≥ 2 caracteres.
pub fn tokens(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i].is_ascii_alphabetic() || b[i] == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i - st >= 2 {
                out.push(&s[st..i]);
            }
        } else {
            i += 1;
        }
    }
    out
}

/// Strings C de uma seção (terminadas em NUL, ASCII imprimível).
pub fn cstrings(bytes: &[u8]) -> Vec<&str> {
    bytes
        .split(|&c| c == 0)
        .filter(|s| !s.is_empty() && s.iter().all(|&c| (0x20..0x7f).contains(&c) || c == b'\t' || c == b'\n' || c == b'\r'))
        .filter_map(|s| std::str::from_utf8(s).ok())
        .collect()
}

/// `property Nome 0xHASH tipo` de `Properties.txt`.
pub fn explicit_properties(txt: &str) -> Vec<(String, u32)> {
    let mut out = vec![];
    for line in txt.lines() {
        let mut it = line.split_whitespace();
        if it.next() != Some("property") {
            continue;
        }
        let (Some(name), Some(id)) = (it.next(), it.next()) else { continue };
        if let Some(h) = id.strip_prefix("0x").and_then(|h| u32::from_str_radix(h, 16).ok()) {
            out.push((name.to_string(), h));
        }
    }
    out
}

// ---------------------------------------------------------------- DBPF + RefPack

pub struct DbpfEntry {
    pub offset: u64,
    pub csize: u32,
    pub compressed: bool,
}

fn rd32(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4).map(|x| u32::from_le_bytes(x.try_into().unwrap()))
}

fn dbpf_header(h: &[u8]) -> Option<(usize, usize)> {
    if h.get(0..4)? != b"DBPF" || rd32(h, 4)? != 3 {
        return None;
    }
    Some((rd32(h, 0x24)? as usize, rd32(h, 0x40)? as usize))
}

fn dbpf_parse_index(f: &[u8], count: usize) -> Option<Vec<DbpfEntry>> {
    let mut p = 0;
    let flags = rd32(f, p)?;
    p += 4;
    for k in 0..3 {
        if flags & (1 << k) != 0 {
            p += 4; // valor constante do campo k (tipo/grupo/instância alta)
        }
    }
    let mut out = Vec::with_capacity(count);
    for _ in 0..count {
        for k in 0..3 {
            if flags & (1 << k) == 0 {
                p += 4;
            }
        }
        let o = rd32(f, p + 4)?;
        let cs = rd32(f, p + 8)?;
        let comp = u16::from_le_bytes(f.get(p + 16..p + 18)?.try_into().unwrap());
        p += 20;
        out.push(DbpfEntry { offset: o as u64, csize: cs & 0x7fff_ffff, compressed: comp == 0xffff });
    }
    Some(out)
}

/// Descompressor RefPack (QFS). `None` se o cabeçalho ou o fluxo forem inválidos.
pub fn refpack(src: &[u8]) -> Option<Vec<u8>> {
    match refpack_impl(src, usize::MAX) {
        Some((v, true)) => Some(v),
        _ => None,
    }
}

/// Descompressão parcial: para ao atingir `limit` bytes ou ao fim da entrada (devolve o que
/// conseguiu e se o fluxo foi completo).
pub fn refpack_impl(src: &[u8], limit: usize) -> Option<(Vec<u8>, bool)> {
    if src.len() < 5 || src[1] != 0xfb {
        return None;
    }
    let flags = src[0];
    let mut i = 2;
    let sz = if flags & 0x80 != 0 { 4 } else { 3 };
    if flags & 0x01 != 0 {
        i += sz;
    }
    let mut n: usize = 0;
    for k in 0..sz {
        n = (n << 8) | *src.get(i + k)? as usize;
    }
    i += sz;
    if n > 256 << 20 {
        return None;
    }
    let mut out: Vec<u8> = Vec::with_capacity(n.min(limit));
    while i < src.len() {
        if out.len() >= limit {
            return Some((out, false));
        }
        let b0 = src[i] as usize;
        let g = |k: usize| src.get(i + k).map(|&b| b as usize);
        let (plain, clen, coff, adv) = if b0 < 0x80 {
            let Some(b1) = g(1) else { return Some((out, false)) };
            (b0 & 3, ((b0 & 0x1c) >> 2) + 3, ((b0 & 0x60) << 3) + b1 + 1, 2)
        } else if b0 < 0xc0 {
            let (Some(b1), Some(b2)) = (g(1), g(2)) else { return Some((out, false)) };
            ((b1 >> 6) & 3, (b0 & 0x3f) + 4, ((b1 & 0x3f) << 8) + b2 + 1, 3)
        } else if b0 < 0xe0 {
            let (Some(b1), Some(b2), Some(b3)) = (g(1), g(2), g(3)) else { return Some((out, false)) };
            (b0 & 3, ((b0 & 0x0c) << 6) + b3 + 5, ((b0 & 0x10) << 12) + (b1 << 8) + b2 + 1, 4)
        } else if b0 < 0xfc {
            (((b0 & 0x1f) << 2) + 4, 0, 0, 1)
        } else {
            let plain = b0 & 3;
            i += 1;
            let Some(lit) = src.get(i..i + plain) else { return Some((out, false)) };
            out.extend_from_slice(lit);
            return Some((out, true));
        };
        i += adv;
        let Some(lit) = src.get(i..i + plain) else { return Some((out, false)) };
        out.extend_from_slice(lit);
        i += plain;
        if clen > 0 {
            if coff > out.len() {
                return None;
            }
            let st = out.len() - coff;
            for k in 0..clen {
                let c = out[st + k];
                out.push(c);
            }
        }
        if out.len() > n {
            return None;
        }
    }
    let complete = out.len() == n;
    Some((out, complete))
}

fn is_text(b: &[u8]) -> bool {
    let n = b.len().min(4096);
    if n < 8 {
        return false;
    }
    let good = b[..n].iter().filter(|&&c| (0x20..0x7f).contains(&c) || matches!(c, b'\t' | b'\n' | b'\r')).count();
    good * 100 >= n * 95
}

/// Textos dos recursos legíveis de um `.package` (DBPF 3). Lê só o início comprimido de
/// cada entrada (`pread`) para testar se é texto; descomprime por inteiro só as de texto.
/// Devolve (textos em ordem de índice, entradas, entradas de texto).
pub fn package_texts(path: &Path) -> (Vec<String>, usize, usize) {
    use std::os::unix::fs::FileExt;
    let Ok(file) = std::fs::File::open(path) else { return (vec![], 0, 0) };
    let mut h = [0u8; 96];
    if file.read_exact_at(&mut h, 0).is_err() {
        return (vec![], 0, 0);
    }
    let Some((count, ioff)) = dbpf_header(&h) else { return (vec![], 0, 0) };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let isz = ((count * 32 + 64) as u64).min(len.saturating_sub(ioff as u64)) as usize;
    let mut ib = vec![0u8; isz];
    if file.read_exact_at(&mut ib, ioff as u64).is_err() {
        return (vec![], 0, 0);
    }
    let Some(idx) = dbpf_parse_index(&ib, count) else { return (vec![], 0, 0) };
    let read = |off: u64, n: usize| -> Option<Vec<u8>> {
        let mut b = vec![0u8; n];
        file.read_exact_at(&mut b, off).ok()?;
        Some(b)
    };
    let mut texts: Vec<(usize, String)> = idx
        .par_iter()
        .enumerate()
        .filter_map(|(k, e)| {
            if e.csize == 0 || e.csize > 64 << 20 {
                return None;
            }
            let head = read(e.offset, (e.csize as usize).min(8192))?;
            let probe = if e.compressed { refpack_impl(&head, 4096)?.0 } else { head.clone() };
            if !is_text(&probe) {
                return None;
            }
            let full = if head.len() == e.csize as usize { head } else { read(e.offset, e.csize as usize)? };
            let data = if e.compressed { refpack(&full)? } else { full };
            Some((k, String::from_utf8_lossy(&data).into_owned()))
        })
        .collect();
    texts.sort_by_key(|t| t.0);
    let nt = texts.len();
    (texts.into_iter().map(|t| t.1).collect(), idx.len(), nt)
}

/// Linhas/segmentos de texto relevantes (cada linha e cada literal entre aspas).
pub fn text_units(txt: &str) -> Vec<&str> {
    let mut out = vec![];
    for line in txt.lines() {
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        if l.len() <= 256 {
            out.push(l);
        }
        let mut parts = l.split(['"', '\'']);
        parts.next();
        for (k, p) in parts.enumerate() {
            if k % 2 == 0 && !p.is_empty() && p.len() <= 256 {
                out.push(p);
            }
        }
    }
    out
}

pub fn best_names(hits: &BTreeSet<Hit>) -> BTreeMap<u32, &Hit> {
    let mut m: BTreeMap<u32, &Hit> = BTreeMap::new();
    for h in hits {
        match m.get(&h.hash) {
            Some(o) if o.pref() <= h.pref() => {}
            _ => {
                m.insert(h.hash, h);
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fnv_known() {
        assert_eq!(fnv1_32(b"loadgame", FNV_SEED), 0xf8b1a2af);
        assert_eq!(fnv1_32(b"reloadgame", FNV_SEED), 0x658a9834);
        assert_eq!(fnv1a_32(b"loadgame", FNV_SEED), 0x6d86c163);
        assert_eq!(fnv1_32(b"", FNV_SEED), FNV_SEED);
    }

    #[test]
    fn dict_lower() {
        let want: BTreeSet<u32> = [0xf8b1a2af].into();
        let mut d = Dict::new(&want);
        d.add_with_tokens("cmd LoadGame now", "cstring");
        let h: Vec<_> = d.hits.iter().collect();
        assert_eq!(h.len(), 1);
        assert_eq!(h[0].text, "loadgame");
        assert_eq!(h[0].case, "lower");
    }

    #[test]
    fn refpack_literal_and_copy() {
        // cabeçalho 10 FB, tamanho 6; literal "abc" (0xE0 → 4 literais? usar 0x80-forma)
        // comando curto: b0<0x80 com plain=3 "abc", copy len 3 offset 3 → "abcabc"
        let b0 = 0x03; // plain=3, copy=((0)>>2)+3=3, offset=((0)<<3)+b1+1
        let src = [0x10, 0xfb, 0, 0, 6, b0, 2, b'a', b'b', b'c', 0xfc];
        assert_eq!(refpack(&src).unwrap(), b"abcabc");
    }

    #[test]
    fn refpack_partial() {
        let src = [0x10, 0xfb, 0, 0, 6, 0x03, 2, b'a', b'b', b'c', 0xfc];
        // entrada truncada no meio dos literais: nada decodificado, fluxo incompleto
        assert_eq!(refpack_impl(&src[..8], 100), Some((vec![], false)));
        // limite atingido após o 1º comando
        assert_eq!(refpack_impl(&src, 2), Some((b"abcabc".to_vec(), false)));
        assert_eq!(refpack_impl(&src, 100), Some((b"abcabc".to_vec(), true)));
    }

    #[test]
    fn props() {
        let v = explicit_properties("property OptionShadows              0x0461709e uint32\n# x\nproperty X (hash(X)) int\n");
        assert_eq!(v, vec![("OptionShadows".to_string(), 0x0461709e)]);
    }
}
