//! Geração de headers C++20 de layout por classe (`out/phase5/headers/<Módulo>/<Classe>.h`):
//! campos nos offsets provados, `uint8_t pad_…[]` entre eles, `static_assert` de `offsetof`
//! e `sizeof`, comentários de evidência e tabela da vtable. Estruturas com `#pragma pack(1)`
//! para que o layout seja exatamente o declarado (sem padding implícito).

use super::db::Db;
use super::demangle::{self, split_top};
use super::infer::{ClassAgg, FieldAgg, Model};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub const HEADER_MODULES: &[&str] = &["GlassBox/", "SimCity/", "Spark/"];

fn is_ident(s: &str) -> bool {
    let b = s.as_bytes();
    !b.is_empty() && (b[0].is_ascii_alphabetic() || b[0] == b'_') && b.iter().all(|c| c.is_ascii_alphanumeric() || *c == b'_')
}

const KEYWORDS: &[&str] = &[
    "class", "struct", "union", "enum", "namespace", "template", "typename", "operator", "new", "delete", "int", "char",
    "void", "bool", "float", "double", "long", "short", "signed", "unsigned", "const", "static", "virtual", "public",
    "private", "protected", "default", "this", "true", "false", "auto", "register", "return", "using", "friend",
    "inline", "explicit", "export", "module", "import", "concept", "requires",
];

/// Nome C++ (namespaces, identificador) de uma classe; `None` se não representável
/// (template, namespace anônimo, `std::`…). Classes aninhadas em classes são achatadas com `__`.
pub fn cpp_name(model: &Model, class: &str) -> Option<(Vec<String>, String)> {
    if class.starts_with("std::") || class.contains('<') || class.contains('(') || class.contains('@') {
        return None;
    }
    let comps = split_top(class, "::");
    if comps.iter().any(|c| !is_ident(c) || KEYWORDS.contains(&c.as_str())) {
        return None;
    }
    let mut k = 0;
    while k + 1 < comps.len() {
        let pre = comps[..=k].join("::");
        if model.env.classes.contains(&pre) {
            break;
        }
        k += 1;
    }
    let ns = comps[..k].to_vec();
    let ident = comps[k..].join("__");
    Some((ns, ident))
}

fn qualified(ns: &[String], id: &str) -> String {
    let mut s = String::new();
    for n in ns {
        s.push_str("::");
        s.push_str(n);
    }
    s.push_str("::");
    s.push_str(id);
    s
}

enum Repr {
    Vptr(String),
    Ptr { cpp: String, note: String },
    Scalar { cpp: String, size: u64, note: String },
    Embedded { class: String, size: Option<u64>, note: String },
    Bytes { size: u64, note: String },
}

struct Cand {
    off: u64,
    own: bool,
    repr: Repr,
    from: Option<String>,
}

fn raw_repr(fa: &FieldAgg) -> Option<Repr> {
    let w = fa.width() as u64;
    let note = format!(
        "bruto: {}{} L{} E{}{}",
        fa.raw_kind(),
        if w > 0 { format!("/{w}B") } else { String::new() },
        fa.reads,
        fa.writes,
        if fa.indexed > 0 { format!(" indexado×{}", fa.indexed) } else { String::new() }
    );
    let k = fa.raw_kind();
    Some(match (k, w) {
        ("ptr", _) => Repr::Ptr { cpp: "void*".into(), note },
        ("float", 4) => Repr::Scalar { cpp: "float".into(), size: 4, note },
        ("double", 8) => Repr::Scalar { cpp: "double".into(), size: 8, note },
        ("int", 1) => Repr::Scalar { cpp: "uint8_t".into(), size: 1, note },
        ("int", 2) => Repr::Scalar { cpp: "uint16_t".into(), size: 2, note },
        ("int", 4) => Repr::Scalar { cpp: "uint32_t".into(), size: 4, note },
        ("int", 8) => Repr::Scalar { cpp: "uint64_t".into(), size: 8, note },
        (_, 0) => return None,
        (_, w) => Repr::Bytes { size: w, note },
    })
}

fn field_repr(model: &Model, db: &Db, owner: &str, fa: &FieldAgg, fwd: &mut BTreeSet<(Vec<String>, String)>) -> Option<Repr> {
    if let Some((&sub, _)) = fa.vptr.iter().max_by_key(|(s, c)| (db.subvts[**s].class == owner, **c, std::cmp::Reverse(**s))) {
        let s = &db.subvts[sub];
        return Some(Repr::Vptr(format!("vptr → vtable de {} (sub +{:#x}) @{:#x}", s.class, s.sub_off, s.point)));
    }
    if let Some((t, ev)) = fa.best_type() {
        if ev.best_rank() >= 60 {
            let kinds: Vec<String> = ev.kinds.iter().map(|(k, n)| format!("{k}×{n}")).collect();
            let mut note = format!("{t} [{}; 1º site {:#x}]", kinds.join(", "), ev.first_site);
            let alts: Vec<String> = fa
                .types
                .iter()
                .filter(|(o, e)| o.as_str() != t && e.best_rank() >= 60)
                .map(|(o, e)| format!("{o} ({})", e.kinds.iter().map(|(k, n)| format!("{k}×{n}")).collect::<Vec<_>>().join(", ")))
                .collect();
            if !alts.is_empty() {
                note.push_str(&format!("; também provado como: {}", alts.join("; ")));
            }
            if let Some(k) = t.strip_suffix('*') {
                let cpp = match cpp_name(model, k) {
                    Some((ns, id)) => {
                        fwd.insert((ns.clone(), id.clone()));
                        format!("{}*", qualified(&ns, &id))
                    }
                    None => "void*".into(),
                };
                return Some(Repr::Ptr { cpp, note });
            }
            if let (Some(c), Some(sz)) = (demangle::builtin_cpp(t), demangle::builtin_size(t)) {
                let w = fa.width();
                if w == 0 || w == sz {
                    return Some(Repr::Scalar { cpp: c.into(), size: sz as u64, note });
                }
            } else {
                let size = model.classes.get(t).and_then(|c| c.sizeof());
                return Some(Repr::Embedded { class: t.into(), size, note });
            }
        }
    }
    raw_repr(fa)
}

fn has_content(fa: &FieldAgg) -> bool {
    fa.reads + fa.writes + fa.derefs > 0 || !fa.types.is_empty() || !fa.vptr.is_empty()
}

/// Bases factuais (ctor/dtor/vptr), transitivas, com deslocamento acumulado.
fn proven_bases(model: &Model, class: &str) -> Vec<(String, i64)> {
    let mut out = vec![];
    let mut seen = BTreeSet::new();
    let mut stack = vec![(class.to_string(), 0i64)];
    while let Some((c, o)) = stack.pop() {
        let Some(ca) = model.classes.get(&c) else { continue };
        for ((b, bo), evs) in &ca.bases {
            if !evs.iter().any(|e| !e.starts_with("upcast")) {
                continue;
            }
            if b != class && seen.insert(b.clone()) {
                out.push((b.clone(), o + bo));
                stack.push((b.clone(), o + bo));
            }
        }
    }
    out.sort();
    out
}

pub struct Header {
    pub rel_path: String,
    pub text: String,
    pub source_stem: String,
    pub fields: usize,
}

pub fn eligible(ca: &ClassAgg) -> bool {
    let m = ca.module().unwrap_or("");
    HEADER_MODULES.iter().any(|p| m.starts_with(p)) && (ca.sizeof().is_some() || ca.fields.iter().any(|(o, f)| *o >= 0 && has_content(f)))
}

fn size_of(r: &Repr) -> Option<u64> {
    match r {
        Repr::Vptr(_) | Repr::Ptr { .. } => Some(8),
        Repr::Scalar { size, .. } | Repr::Bytes { size, .. } => Some(*size),
        Repr::Embedded { size, .. } => *size,
    }
}

pub fn generate(model: &Model, db: &Db) -> Vec<Header> {
    // nomes de arquivo (colisões dentro de um mesmo diretório de módulo → qualificado)
    let mut targets: Vec<(String, String, String, Vec<String>, String)> = vec![]; // (class, module, file_stem, ns, ident)
    for (name, ca) in &model.classes {
        if !eligible(ca) {
            continue;
        }
        let Some((ns, id)) = cpp_name(model, name) else { continue };
        targets.push((name.clone(), ca.module().unwrap_or("").to_string(), id.clone(), ns, id));
    }
    // colisões comparadas sem caixa (APFS/HFS+ são case-insensitive por padrão)
    let mut count: BTreeMap<(String, String), usize> = BTreeMap::new();
    for t in &targets {
        *count.entry((t.1.to_ascii_lowercase(), t.2.to_ascii_lowercase())).or_default() += 1;
    }
    let mut out = vec![];
    for (name, module, stem, ns, id) in &targets {
        let ca = &model.classes[name];
        let file = if count[&(module.to_ascii_lowercase(), stem.to_ascii_lowercase())] > 1 {
            let mut s = ns.join("_");
            s.push('_');
            s.push_str(id);
            s
        } else {
            stem.clone()
        };
        let (text, nf) = render(model, db, name, ca, ns, id);
        let src = ca.source().unwrap_or("");
        let source_stem = src.rsplit('/').next().unwrap_or("").rsplit_once('.').map(|(a, _)| a.to_string()).unwrap_or_default();
        out.push(Header { rel_path: format!("{module}/{file}.h"), text, source_stem, fields: nf });
    }
    out.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    out
}

/// Headers guarda-chuva por arquivo-fonte (`GBEcoGameEffect.h`), incluindo as classes cujo
/// fonte majoritário é aquele `.cpp`.
pub fn umbrellas(headers: &[Header]) -> Vec<(String, String)> {
    let mut by: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
    let existing: BTreeSet<String> = headers.iter().map(|h| h.rel_path.to_ascii_lowercase()).collect();
    for h in headers {
        if h.source_stem.is_empty() || !is_ident(&h.source_stem) {
            continue;
        }
        let module = h.rel_path.rsplit_once('/').map(|(m, _)| m.to_string()).unwrap_or_default();
        let file = h.rel_path.rsplit('/').next().unwrap().to_string();
        by.entry((module, h.source_stem.clone())).or_default().push(file);
    }
    let mut out = vec![];
    for ((module, stem), files) in by {
        let mut p = format!("{module}/{stem}.h");
        if existing.contains(&p.to_ascii_lowercase()) {
            p = format!("{module}/{stem}_all.h");
        }
        let mut t = String::new();
        let _ = writeln!(t, "// Gerado por sc-analyze types (Fase 5, Passo 5.1B) — NÃO EDITAR.");
        let _ = writeln!(t, "// Classes cujo fonte majoritário é {stem}.cpp.");
        t.push_str("#pragma once\n");
        for f in files {
            let _ = writeln!(t, "#include \"{f}\"");
        }
        out.push((p, t));
    }
    out
}

fn render(model: &Model, db: &Db, name: &str, ca: &ClassAgg, ns: &[String], id: &str) -> (String, usize) {
    let mut fwd: BTreeSet<(Vec<String>, String)> = BTreeSet::new();
    let sizeof = ca.sizeof();
    let mut cands: Vec<Cand> = vec![];
    for (&off, fa) in &ca.fields {
        if off < 0 || !has_content(fa) {
            continue;
        }
        if let Some(r) = field_repr(model, db, name, fa, &mut fwd) {
            cands.push(Cand { off: off as u64, own: true, repr: r, from: None });
        }
    }
    let bases = proven_bases(model, name);
    for (b, bo) in &bases {
        let Some(ba) = model.classes.get(b) else { continue };
        for (&off, fa) in &ba.fields {
            if off < 0 || !has_content(fa) || bo + off < 0 {
                continue;
            }
            if let Some(r) = field_repr(model, db, b, fa, &mut fwd) {
                cands.push(Cand { off: (bo + off) as u64, own: false, repr: r, from: Some(b.clone()) });
            }
        }
    }
    cands.sort_by_key(|c| (c.off, !c.own));
    // colocação gulosa
    let mut body = String::new();
    let mut asserts = String::new();
    let mut notes: Vec<String> = vec![];
    let mut cur: u64 = 0;
    let mut nf = 0;
    let offs: Vec<u64> = cands.iter().map(|c| c.off).collect();
    for (i, c) in cands.iter().enumerate() {
        let next = offs[i + 1..].iter().copied().find(|&o| o > c.off);
        let size = match size_of(&c.repr) {
            Some(s) => s,
            None => match (next, sizeof) {
                (Some(n), _) => n - c.off,
                (None, Some(s)) if s > c.off => s - c.off,
                _ => 1,
            },
        };
        let from = c.from.as_ref().map(|b| format!(" (herdado de {b})")).unwrap_or_default();
        if c.off < cur {
            notes.push(format!("+{:#x}: sobreposto{from} — {}", c.off, describe(&c.repr)));
            continue;
        }
        if let Some(s) = sizeof {
            if c.off + size > s {
                notes.push(format!("+{:#x}: além do sizeof {s:#x}{from} — {}", c.off, describe(&c.repr)));
                continue;
            }
        }
        if c.off > cur {
            let _ = writeln!(body, "    uint8_t pad_{cur:#x}[{:#x}];", c.off - cur);
        }
        let fname = format!("m_{:#x}", c.off);
        let decl = match &c.repr {
            Repr::Vptr(_) => format!("void* {fname};"),
            Repr::Ptr { cpp, .. } => format!("{cpp} {fname};"),
            Repr::Scalar { cpp, .. } => format!("{cpp} {fname};"),
            Repr::Embedded { .. } | Repr::Bytes { .. } => format!("uint8_t {fname}[{size:#x}];"),
        };
        let _ = writeln!(body, "    {decl:<40} // +{:#x}{from} {}", c.off, describe(&c.repr));
        let _ = writeln!(asserts, "static_assert(offsetof({id}, {fname}) == {:#x});", c.off);
        cur = c.off + size;
        nf += 1;
    }
    if let Some(s) = sizeof {
        if s > cur {
            let _ = writeln!(body, "    uint8_t pad_{cur:#x}[{:#x}];", s - cur);
        }
        let _ = writeln!(asserts, "static_assert(sizeof({id}) == {s:#x});");
    }
    if body.is_empty() {
        body.push_str("    uint8_t pad_0x0[0x1];\n");
    }
    // texto
    let mut t = String::new();
    let _ = writeln!(t, "// Gerado por sc-analyze types (Fase 5, Passo 5.1B) — NÃO EDITAR.");
    let _ = writeln!(t, "// Classe: {name}");
    let _ = writeln!(t, "// Módulo: {}  Fonte: {}", ca.module().unwrap_or("?"), ca.source().unwrap_or("?").rsplit('/').next().unwrap_or("?"));
    match sizeof {
        Some(s) => {
            let ev = &ca.sizeof_ev[&s];
            let sites: Vec<String> = ev.iter().take(4).map(|(a, k)| format!("{k}@{a:#x}")).collect();
            let _ = writeln!(t, "// sizeof = {s:#x} (provado: operator new({s:#x}) → ctor; {} evidência(s): {})", ev.len(), sites.join(", "));
            for (v, e) in &ca.sizeof_ev {
                if *v != s {
                    let _ = writeln!(t, "//   conflito: {v:#x} ({} evidência(s))", e.len());
                }
            }
        }
        None => {
            let _ = writeln!(t, "// sizeof: não provado");
        }
    }
    for ((b, o), evs) in &ca.bases {
        let e: Vec<&String> = evs.iter().take(3).collect();
        let _ = writeln!(t, "// Base: {b} @ +{o:#x} ({})", e.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", "));
    }
    if let Some((b, l)) = &ca.estimated_base {
        let _ = writeln!(t, "// Base estimada (prefixo de vtable, {l} slots): {b}");
    }
    if let Some(subs) = db.class_subs.get(name) {
        for &s in subs {
            let sv = &db.subvts[s];
            let _ = writeln!(t, "// vtable {} sub +{:#x} @{:#x} ({} slots):", sv.vt_sym, sv.sub_off, sv.point, sv.slots.len());
            for (k, sl) in sv.slots.iter().enumerate() {
                let tgt = sl.target.map(|a| format!("{a:#x}")).unwrap_or_else(|| "-".into());
                let sig = db.slot_sig(sl).replace("*/", "* /");
                let _ = writeln!(t, "//   [{k:>3}] +{:#05x} {tgt:<12} {sig}", k * 8);
            }
        }
    }
    for n in &notes {
        let _ = writeln!(t, "// nota: {n}");
    }
    t.push_str("#pragma once\n#include <cstddef>\n#include <cstdint>\n\n");
    let self_key = (ns.to_vec(), id.to_string());
    for (fns, fid) in &fwd {
        if (fns, fid) == (&self_key.0, &self_key.1) {
            continue;
        }
        if fns.is_empty() {
            let _ = writeln!(t, "struct {fid};");
        } else {
            let _ = writeln!(t, "namespace {} {{ struct {fid}; }}", fns.join("::"));
        }
    }
    if !fwd.is_empty() {
        t.push('\n');
    }
    if !ns.is_empty() {
        let _ = writeln!(t, "namespace {} {{\n", ns.join("::"));
    }
    t.push_str("#pragma pack(push, 1)\n");
    let _ = writeln!(t, "struct {id} {{");
    t.push_str(&body);
    t.push_str("};\n#pragma pack(pop)\n\n");
    t.push_str(&asserts);
    if !ns.is_empty() {
        let _ = writeln!(t, "\n}} // namespace {}", ns.join("::"));
    }
    (t, nf)
}

fn describe(r: &Repr) -> String {
    let s = match r {
        Repr::Vptr(n) => n.clone(),
        Repr::Ptr { note, .. } | Repr::Scalar { note, .. } | Repr::Bytes { note, .. } => note.clone(),
        Repr::Embedded { class, size, note } => {
            format!("objeto embutido {class}{} — {note}", size.map(|s| format!(" (sizeof {s:#x})")).unwrap_or_default())
        }
    };
    s.replace('\n', " ")
}
