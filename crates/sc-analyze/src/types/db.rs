//! Leitura de `symbols.sqlite` (Fase 1): funções, vtables divididas em sub-vtables
//! (primária + secundárias por `offset-to-top`) e alvos de jump tables.

use super::demangle::{self, Sig};
use anyhow::{Context, Result};
use rusqlite::Connection;
use std::collections::BTreeMap;
use std::path::Path;

pub struct Func {
    pub addr: u64,
    pub size: u64,
    pub name: String,
    pub dem: String,
    pub sig: Option<Sig>,
    pub module: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct Slot {
    /// `func`, `import`, `zero`, `int`.
    pub kind: String,
    pub target: Option<u64>,
    pub symbol: Option<String>,
}

#[derive(Clone, Debug)]
pub struct SubVt {
    pub class: String,
    pub vt_addr: u64,
    pub vt_sym: String,
    /// Deslocamento do subobjeto na classe (−offset-to-top).
    pub sub_off: i64,
    /// Endereço para onde o vptr aponta (primeiro slot).
    pub point: u64,
    pub slots: Vec<Slot>,
}

pub struct Db {
    pub funcs: Vec<Func>,
    pub by_addr: BTreeMap<u64, usize>,
    pub subvts: Vec<SubVt>,
    pub point_to_sub: BTreeMap<u64, usize>,
    pub class_subs: BTreeMap<String, Vec<usize>>,
    pub jt: BTreeMap<u64, Vec<u64>>,
    pub n_vtables: usize,
    /// Demangle de imports referenciados em slots.
    pub dem: BTreeMap<String, String>,
}

impl Db {
    pub fn func_at(&self, a: u64) -> Option<&Func> {
        self.by_addr.get(&a).map(|&i| &self.funcs[i])
    }
    pub fn sub_of_class(&self, class: &str, off: i64) -> Option<usize> {
        self.class_subs.get(class)?.iter().copied().find(|&s| self.subvts[s].sub_off == off)
    }
    /// Assinatura (texto) do alvo de um slot.
    pub fn slot_sig(&self, s: &Slot) -> String {
        match (s.kind.as_str(), s.target, &s.symbol) {
            ("func", Some(t), _) => self
                .func_at(t)
                .map(|f| f.sig.as_ref().map(|g| g.text()).unwrap_or_else(|| f.dem.clone()))
                .unwrap_or_else(|| format!("sub_{t:x}")),
            ("import", _, Some(sym)) => self.dem.get(sym).cloned().unwrap_or_else(|| sym.clone()),
            (k, _, _) => format!("<{k}>"),
        }
    }
}

pub fn load(path: &Path) -> Result<Db> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
        .with_context(|| format!("abrindo {}", path.display()))?;
    let mut raw_funcs: Vec<(u64, u64, String, String, String)> = vec![];
    {
        let mut st = db.prepare("SELECT addr, size, name, module, source_path FROM functions ORDER BY addr")?;
        let rows = st.query_map([], |r| {
            Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get(2)?, r.get(3)?, r.get(4)?))
        })?;
        for r in rows {
            raw_funcs.push(r?);
        }
    }
    let mut vts: Vec<(u64, String)> = vec![];
    {
        let mut st = db.prepare("SELECT addr, name FROM vtables ORDER BY addr")?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get(1)?)))? {
            vts.push(r?);
        }
    }
    let mut slots: BTreeMap<u64, Vec<(u32, Slot)>> = BTreeMap::new();
    {
        let mut st = db.prepare(
            "SELECT vtable_addr, slot_idx, target_kind, target_addr, target_symbol FROM vtable_slots ORDER BY vtable_addr, slot_idx",
        )?;
        let rows = st.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)? as u64,
                r.get::<_, i64>(1)? as u32,
                Slot { kind: r.get(2)?, target: r.get::<_, Option<i64>>(3)?.map(|v| v as u64), symbol: r.get(4)? },
            ))
        })?;
        for r in rows {
            let (v, i, s) = r?;
            slots.entry(v).or_default().push((i, s));
        }
    }
    let mut jt: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    {
        let mut st = db.prepare("SELECT site_addr, target_addr FROM jump_table_targets ORDER BY site_addr, idx")?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))? {
            let (s, t) = r?;
            jt.entry(s).or_default().push(t);
        }
    }
    // demangle em lote
    let mut names: Vec<String> = raw_funcs.iter().map(|f| f.2.clone()).collect();
    names.extend(vts.iter().map(|v| v.1.clone()));
    for ss in slots.values() {
        for (_, s) in ss {
            if let Some(sym) = &s.symbol {
                names.push(sym.clone());
            }
        }
    }
    let dem = demangle::demangle_all(&names)?;
    let funcs: Vec<Func> = raw_funcs
        .into_iter()
        .map(|(addr, size, name, module, source)| {
            let d = dem.get(&name).cloned().unwrap_or_else(|| name.clone());
            let sig = demangle::parse_sig(&d);
            Func { addr, size, name, dem: d, sig, module, source }
        })
        .collect();
    let by_addr = funcs.iter().enumerate().map(|(i, f)| (f.addr, i)).collect();
    let mut subvts = vec![];
    for (addr, sym) in &vts {
        let d = dem.get(sym).cloned().unwrap_or_else(|| sym.clone());
        let class = d.strip_prefix("vtable for ").unwrap_or(&d).to_string();
        let Some(ss) = slots.get(addr) else { continue };
        subvts.extend(split_subvts(&class, *addr, sym, ss));
    }
    let mut point_to_sub = BTreeMap::new();
    let mut class_subs: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, s) in subvts.iter().enumerate() {
        point_to_sub.insert(s.point, i);
        class_subs.entry(s.class.clone()).or_default().push(i);
    }
    Ok(Db { funcs, by_addr, subvts, point_to_sub, class_subs, jt, n_vtables: vts.len(), dem })
}

/// Divide um símbolo `__ZTV` em sub-vtables. Uma sequência de ≥ 2 entradas não-função
/// (`int`/`zero`: offsets de base virtual, offset-to-top, RTTI nula com `-fno-rtti`) inicia
/// a próxima sub-vtable; o offset-to-top é a penúltima entrada da sequência.
pub fn split_subvts(class: &str, vt_addr: u64, vt_sym: &str, ss: &[(u32, Slot)]) -> Vec<SubVt> {
    let mut out = vec![];
    let mut cur: Vec<Slot> = vec![];
    let mut cur_off = 0i64;
    let mut cur_point = vt_addr + 16;
    let mut i = 0;
    let nonfunc = |s: &Slot| s.kind == "int" || s.kind == "zero";
    while i < ss.len() {
        let mut j = i;
        while j < ss.len() && nonfunc(&ss[j].1) {
            j += 1;
        }
        let run = j - i;
        if run >= 2 && j < ss.len() {
            if !cur.is_empty() {
                out.push(SubVt { class: class.into(), vt_addr, vt_sym: vt_sym.into(), sub_off: cur_off, point: cur_point, slots: std::mem::take(&mut cur) });
            }
            let ott = &ss[j - 2].1;
            cur_off = if ott.kind == "int" { -(ott.target.unwrap_or(0) as i64) } else { 0 };
            cur_point = vt_addr + 16 + 8 * ss[j].0 as u64;
            i = j;
            continue;
        }
        if run >= 2 {
            break; // cauda sem funções
        }
        cur.push(ss[i].1.clone());
        i += 1;
    }
    if !cur.is_empty() {
        out.push(SubVt { class: class.into(), vt_addr, vt_sym: vt_sym.into(), sub_off: cur_off, point: cur_point, slots: cur });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn s(kind: &str, t: Option<i64>) -> Slot {
        Slot { kind: kind.into(), target: t.map(|v| v as u64), symbol: None }
    }
    #[test]
    fn split_secondary() {
        let mut ss: Vec<(u32, Slot)> = (0..18).map(|i| (i, s("func", Some(0x1000 + i as i64)))).collect();
        ss.push((18, s("int", Some(-8))));
        ss.push((19, s("zero", None)));
        ss.push((20, s("func", Some(0x2000))));
        ss.push((21, s("func", Some(0x2001))));
        let v = split_subvts("GB::cEcoGameEffect", 0x100f7db58, "x", &ss);
        assert_eq!(v.len(), 2);
        assert_eq!(v[0].slots.len(), 18);
        assert_eq!(v[0].point, 0x100f7db68);
        assert_eq!(v[1].sub_off, 8);
        assert_eq!(v[1].point, 0x100f7dc08);
        assert_eq!(v[1].slots.len(), 2);
    }
}
