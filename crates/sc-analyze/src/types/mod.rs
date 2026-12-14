//! Fase 5, Passo 5.1B — `sc-analyze types`: extrator factual de tipos, layouts de struct,
//! hierarquia de classes, dicionário reverso FNV e gerador de headers `.h`.
//!
//! Determinismo (D1): coleções `BTreeMap`/`BTreeSet`, paralelismo só em `map` com coleta em
//! ordem, nenhuma marca de tempo/caminho de máquina nos artefatos (o tempo vai só para a
//! saída padrão).

pub mod dataflow;
pub mod db;
pub mod demangle;
pub mod fnv;
pub mod headers;
pub mod infer;
#[cfg(test)]
mod tests_real;

use crate::imports::Imports;
use crate::macho::Image;
use anyhow::{Context, Result, bail};
use rayon::prelude::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Opts {
    pub bin: PathBuf,
    pub db: PathBuf,
    pub data_dir: PathBuf,
    pub vptr_trace: PathBuf,
    pub out: PathBuf,
}

impl Opts {
    pub fn parse(bin: &str, args: &[String]) -> Result<Opts> {
        let mut o = Opts {
            bin: bin.into(),
            db: "out/phase1/symbols.sqlite".into(),
            data_dir: "/Applications/SimCity.app/Contents/Resources/SimCityData".into(),
            vptr_trace: "out/phase5/vptr_trace.tsv".into(),
            out: "out/phase5".into(),
        };
        let mut i = 0;
        while i < args.len() {
            let v = args.get(i + 1).cloned();
            let slot = match args[i].as_str() {
                "--db" => &mut o.db,
                "--data-dir" => &mut o.data_dir,
                "--vptr-trace" => &mut o.vptr_trace,
                "--out" => &mut o.out,
                "--bin" => &mut o.bin,
                a => bail!("opção desconhecida para types: {a}"),
            };
            *slot = v.context("valor ausente")?.into();
            i += 2;
        }
        Ok(o)
    }
}

/// Resultado completo (o binário só imprime `summary`; os testes inspecionam o resto).
#[cfg_attr(not(test), allow(dead_code))]
pub struct Outcome {
    pub summary: String,
    pub hashes: BTreeMap<String, String>,
    pub model: infer::Model,
    pub db: db::Db,
    pub fnv_hits: BTreeSet<fnv::Hit>,
    pub headers: Vec<String>,
}

/// Trace de vptr: `call_site_hex <TAB> vptr_hex [<TAB> contagem]` (linhas `#` ignoradas).
pub fn load_trace(p: &Path) -> Result<BTreeMap<u64, BTreeSet<u64>>> {
    let mut m: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    if !p.exists() {
        return Ok(m);
    }
    let txt = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
    for line in txt.lines() {
        let l = line.trim();
        if l.is_empty() || l.starts_with('#') {
            continue;
        }
        let mut it = l.split(['\t', ' ', ',']).filter(|s| !s.is_empty());
        let (Some(a), Some(b)) = (it.next(), it.next()) else { continue };
        let h = |s: &str| u64::from_str_radix(s.trim_start_matches("0x"), 16).ok();
        if let (Some(site), Some(vp)) = (h(a), h(b)) {
            m.entry(site).or_default().insert(vp);
        }
    }
    Ok(m)
}

#[cfg(test)]
mod tests {
    #[test]
    fn trace_parse() {
        let p = std::env::temp_dir().join(format!("sc5_trace_{}.tsv", std::process::id()));
        std::fs::write(&p, "# call_site vptr count\n0x100920224\t0x100f62600\t3\n100920224 100f7db68\n\n").unwrap();
        let m = super::load_trace(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        assert_eq!(m.len(), 1);
        assert_eq!(m[&0x100920224].iter().copied().collect::<Vec<_>>(), vec![0x100f62600, 0x100f7db68]);
        assert!(super::load_trace(std::path::Path::new("/nonexistent/x.tsv")).unwrap().is_empty());
    }
}

pub fn js(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("\\t"),
            '\r' => o.push_str("\\r"),
            c if (c as u32) < 0x20 => {
                let _ = write!(o, "\\u{:04x}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn hx(v: u64) -> String {
    format!("\"{v:#x}\"")
}
fn hxi(v: i64) -> String {
    if v < 0 { format!("\"-{:#x}\"", -v) } else { format!("\"{v:#x}\"") }
}

fn sha(b: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(b);
    h.finalize().iter().map(|x| format!("{x:02x}")).collect()
}

pub fn run(img: &Image, imps: &Imports, o: &Opts) -> Result<Outcome> {
    let t0 = Instant::now();
    let db = db::load(&o.db)?;
    let t_db = t0.elapsed();
    // dataflow em paralelo, coleta em ordem
    let env = dataflow::CallEnv { stubs: &imps.stubs, slots: &imps.slots };
    let facts: Vec<dataflow::Facts> = db
        .funcs
        .par_iter()
        .map(|f| {
            let empty = dataflow::Facts::default();
            if f.size == 0 || f.sig.as_ref().is_some_and(|s| s.thunk) {
                return empty;
            }
            match img.read_va(f.addr, f.size as usize) {
                Some(code) => dataflow::analyze(code, f.addr, &db.jt, &env),
                None => empty,
            }
        })
        .collect();
    let t_df = t0.elapsed();
    let trace = load_trace(&o.vptr_trace)?;
    let model = infer::build(&db, &facts, trace.clone());
    let t_inf = t0.elapsed();

    // ---------------- FNV
    let in_scope = |m: &str| m.starts_with("GlassBox/") || m.starts_with("SimCity/") || m.starts_with("Spark/");
    let mut const_sites: Vec<(u64, u32, usize, &'static str)> = vec![];
    for (fi, f) in db.funcs.iter().enumerate() {
        if !in_scope(&f.module) {
            continue;
        }
        for c in &facts[fi].consts {
            if c.mnem != "mask" {
                const_sites.push((c.site, c.imm, fi, c.mnem));
            }
        }
    }
    const_sites.sort();
    const_sites.dedup_by_key(|c| (c.0, c.1));
    let want: BTreeSet<u32> = const_sites.iter().map(|c| c.1).collect();
    let mut dict = fnv::Dict::new(&want);
    for sect in ["__cstring", "__objc_methname", "__objc_classname"] {
        if let Some(s) = img.section("__TEXT", sect) {
            for st in fnv::cstrings(img.section_bytes(s)) {
                dict.add_with_tokens(st, "cstring");
            }
        }
    }
    {
        let mut syms: BTreeSet<String> = BTreeSet::new();
        for f in &db.funcs {
            if let Some(s) = &f.sig {
                syms.insert(demangle::strip_targs(&s.method).to_string());
                for c in demangle::split_top(&s.scope, "::") {
                    syms.insert(demangle::strip_targs(&c).to_string());
                }
                syms.insert(s.scope.clone());
            }
        }
        for c in &model.env.classes {
            syms.insert(c.clone());
        }
        for s in &syms {
            dict.add(s, "symbols");
        }
    }
    let mut cfg_files: Vec<PathBuf> = vec![];
    if let Ok(rd) = std::fs::read_dir(o.data_dir.join("Config")) {
        for e in rd.flatten() {
            cfg_files.push(e.path());
        }
    }
    cfg_files.sort();
    for p in &cfg_files {
        if let Ok(txt) = std::fs::read_to_string(p) {
            if p.file_name().is_some_and(|n| n == "Properties.txt") {
                for (n, h) in fnv::explicit_properties(&txt) {
                    dict.add_explicit(&n, h);
                }
            }
            for u in fnv::text_units(&txt) {
                dict.add_with_tokens(u, "config");
            }
        }
    }
    // packages: SimCity_App primeiro, depois os demais não-áudio (ordem de nome)
    let t_pk = Instant::now();
    let mut pkgs: Vec<PathBuf> = vec![];
    if let Ok(rd) = std::fs::read_dir(&o.data_dir) {
        for e in rd.flatten() {
            let p = e.path();
            let n = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if n.ends_with(".package") && !n.contains("Audio") {
                pkgs.push(p);
            }
        }
    }
    pkgs.sort_by_key(|p| (!p.ends_with("SimCity_App.package"), p.clone()));
    let mut pk_stats: Vec<String> = vec![];
    for p in &pkgs {
        let stem = p.file_stem().and_then(|s| s.to_str()).unwrap_or("?").to_string();
        let (texts, n, nt) = fnv::package_texts(p);
        let label: &'static str = Box::leak(format!("package:{stem}").into_boxed_str());
        for txt in &texts {
            for u in fnv::text_units(txt) {
                dict.add_with_tokens(u, label);
            }
        }
        pk_stats.push(format!("{stem} {nt}/{n}"));
    }
    let pk_time = t_pk.elapsed();
    let dict_texts = dict.texts;
    let mut hits = dict.hits;
    // variante minúscula redundante com uma exata (mesmo texto/algoritmo/fonte)
    let exact: BTreeSet<(u32, &'static str, String, &'static str)> =
        hits.iter().filter(|h| h.case == "exact").map(|h| (h.hash, h.algo, h.text.clone(), h.source)).collect();
    hits.retain(|h| h.case == "exact" || !exact.contains(&(h.hash, h.algo, h.text.clone(), h.source)));
    let expected_fp = dict_texts as f64 * 4.0 * want.len() as f64 / 4294967296.0;
    let best = fnv::best_names(&hits);
    let t_fnv = t0.elapsed();

    // ---------------- saídas
    let tdir = o.out.join("types");
    std::fs::create_dir_all(&tdir)?;
    let classes_json = render_classes(&model, &db);
    let vcall_json = render_vcalls(&model, &db, &const_sites, &best);
    let mut tsv = String::from("hash_hex\talgo\tcase\ttext\tsource\n");
    let mut sorted_hits: Vec<&fnv::Hit> = hits.iter().collect();
    sorted_hits.sort_by(|a, b| (a.hash, a.pref()).cmp(&(b.hash, b.pref())));
    for h in &sorted_hits {
        let t = h.text.replace(['\t', '\n', '\r'], " ");
        let _ = writeln!(tsv, "{:#010x}\t{}\t{}\t{}\t{}", h.hash, h.algo, h.case, t, h.source);
    }
    // headers
    let hdrs = headers::generate(&model, &db);
    let umb = headers::umbrellas(&hdrs);
    let hroot = o.out.join("headers");
    if hroot.exists() {
        std::fs::remove_dir_all(&hroot)?;
    }
    let mut hdr_list: Vec<String> = vec![];
    let mut hdr_hash = Sha256::new();
    for h in &hdrs {
        let p = hroot.join(&h.rel_path);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, &h.text)?;
        hdr_hash.update(h.rel_path.as_bytes());
        hdr_hash.update(h.text.as_bytes());
        hdr_list.push(h.rel_path.clone());
    }
    for (rp, t) in &umb {
        let p = hroot.join(rp);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, t)?;
        hdr_hash.update(rp.as_bytes());
        hdr_hash.update(t.as_bytes());
        hdr_list.push(rp.clone());
    }
    let hdr_sha: String = hdr_hash.finalize().iter().map(|x| format!("{x:02x}")).collect();

    // métricas
    let st = &model.stats;
    let n_classes = model.classes.len();
    let with_vt = model.classes.keys().filter(|c| db.class_subs.contains_key(*c)).count();
    let with_sizeof = model.classes.values().filter(|c| c.sizeof().is_some()).count();
    let sizeof_conflict = model.classes.values().filter(|c| c.sizeof_ev.len() > 1).count();
    let mut n_fields = 0usize;
    let mut n_typed = 0usize;
    let mut n_vptr = 0usize;
    let mut classes_with_fields = 0usize;
    for ca in model.classes.values() {
        let mut any = false;
        for (o, fa) in &ca.fields {
            if *o < 0 {
                continue;
            }
            n_fields += 1;
            any = true;
            if fa.best_type().is_some_and(|(_, e)| e.best_rank() >= 60) {
                n_typed += 1;
            }
            if !fa.vptr.is_empty() {
                n_vptr += 1;
            }
        }
        classes_with_fields += any as usize;
    }
    let n_bases: usize = model.classes.values().map(|c| c.bases.values().filter(|e| e.iter().any(|x| !x.starts_with("upcast"))).count()).sum();
    let n_upcast: usize = model.classes.values().map(|c| c.bases.values().filter(|e| e.iter().all(|x| x.starts_with("upcast"))).count()).sum();
    let n_est = model.classes.values().filter(|c| c.estimated_base.is_some()).count();
    let one_to_one: usize = ["static_type", "static_type_pure_impl", "receiver_unique", "receiver_lub", "vptr_trace", "local_unique"]
        .iter()
        .map(|k| st.vcall_by_conf.get(k).copied().unwrap_or(0))
        .sum();
    let with_sig = model.vcalls.values().filter(|v| v.resolved_sig.is_some()).count();
    let multi = st.vcall_by_conf.get("multi").copied().unwrap_or(0);
    let none = st.vcall_by_conf.get("none").copied().unwrap_or(0);
    let annotated_consts = const_sites.iter().filter(|c| best.contains_key(&c.1)).count();
    let mut s = String::new();
    let _ = writeln!(s, "sc-analyze types — Fase 5, Passo 5.1B");
    let _ = writeln!(s, "funções analisadas: {} (instruções: {}, truncadas: {})", st.funcs, st.insns, st.truncated);
    let _ = writeln!(s, "classificação: {:?}  (sret detectado: {})", st.kind_counts, st.sret_funcs);
    let _ = writeln!(s, "vtables: {}  sub-vtables: {}", db.n_vtables, db.subvts.len());
    let _ = writeln!(s, "classes totais: {n_classes}  com vtable: {with_vt}  com campos: {classes_with_fields}");
    let _ = writeln!(s, "classes com sizeof provado: {with_sizeof} (conflitos: {sizeof_conflict}; sites operator new→ctor: {})", st.sizeof_sites);
    let _ = writeln!(s, "bases provadas (ctor C2/dtor D2/sobrescrita de vptr): {n_bases}  só por upcast: {n_upcast}  estimadas por prefixo: {n_est}");
    let _ = writeln!(s, "campos extraídos: {n_fields}  com tipo C++ provado: {n_typed}  vptr: {n_vptr}");
    let _ = writeln!(
        s,
        "chamadas virtuais: {}  resolvidas 1-para-1: {one_to_one}  candidatos múltiplos: {multi}  sem candidato: {none}  com assinatura resolvida: {with_sig}",
        st.vcall_sites
    );
    let _ = writeln!(s, "  por confiança: {:?}", st.vcall_by_conf);
    let _ = writeln!(s, "vptr trace: sites observados {} receptores desambiguados {}", st.trace_sites, st.trace_narrowed_keys);
    let _ = writeln!(
        s,
        "FNV: constantes imm32 distintas (GlassBox/SimCity/Spark): {}  sites: {}  textos no dicionário: {dict_texts}  hashes recuperados: {}  entradas: {}  sites anotados: {annotated_consts}",
        want.len(),
        const_sites.len(),
        best.len(),
        hits.len()
    );
    let _ = writeln!(s, "FNV: colisões aleatórias esperadas ≈ {expected_fp:.1} (textos × 4 variantes × constantes / 2^32); FNV-1a recuperados: {}", hits.iter().filter(|h| h.algo == "fnv1a").count());
    let _ = writeln!(s, "packages (entradas de texto/total): {}", pk_stats.join(", "));
    let _ = writeln!(
        s,
        "headers gerados: {} (+{} guarda-chuva por fonte; {} campos posicionados com static_assert)",
        hdrs.len(),
        umb.len(),
        hdrs.iter().map(|h| h.fields).sum::<usize>()
    );
    let summary_file = s.clone();
    std::fs::write(tdir.join("classes.json"), &classes_json)?;
    std::fs::write(tdir.join("vcall_annotations.json"), &vcall_json)?;
    std::fs::write(tdir.join("fnv_dict.tsv"), &tsv)?;
    std::fs::write(tdir.join("summary.txt"), &summary_file)?;
    let mut hashes = BTreeMap::new();
    hashes.insert("classes.json".to_string(), sha(classes_json.as_bytes()));
    hashes.insert("vcall_annotations.json".to_string(), sha(vcall_json.as_bytes()));
    hashes.insert("fnv_dict.tsv".to_string(), sha(tsv.as_bytes()));
    hashes.insert("summary.txt".to_string(), sha(summary_file.as_bytes()));
    hashes.insert("headers/".to_string(), hdr_sha);
    let mut out = s;
    let _ = writeln!(
        out,
        "tempo: db+demangle {:.2}s, dataflow {:.2}s, inferência {:.2}s, FNV {:.2}s (package {:.2}s), total {:.2}s",
        t_db.as_secs_f64(),
        (t_df - t_db).as_secs_f64(),
        (t_inf - t_df).as_secs_f64(),
        (t_fnv - t_inf).as_secs_f64(),
        pk_time.as_secs_f64(),
        t0.elapsed().as_secs_f64()
    );
    for (k, v) in &hashes {
        let _ = writeln!(out, "sha256 {k} {v}");
    }
    Ok(Outcome { summary: out, hashes, model, db, fnv_hits: hits, headers: hdr_list })
}

fn render_classes(m: &infer::Model, db: &db::Db) -> String {
    let mut o = String::with_capacity(64 << 20);
    o.push_str("{\"format\":\"sc-analyze types v1\",\"classes\":[\n");
    let mut first = true;
    for (name, ca) in &m.classes {
        if !first {
            o.push_str(",\n");
        }
        first = false;
        let _ = write!(o, "{{\"name\":{}", js(name));
        let _ = write!(o, ",\"module\":{}", ca.module().map(js).unwrap_or_else(|| "null".into()));
        let _ = write!(o, ",\"source\":{}", ca.source().map(js).unwrap_or_else(|| "null".into()));
        match ca.sizeof() {
            Some(s) => {
                let ev: Vec<String> = ca.sizeof_ev[&s].iter().map(|(a, k)| format!("{{\"site\":{},\"ctor\":\"{k}\"}}", hx(*a))).collect();
                let conf: Vec<String> =
                    ca.sizeof_ev.iter().filter(|(v, _)| **v != s).map(|(v, e)| format!("{{\"value\":{},\"count\":{}}}", hx(*v), e.len())).collect();
                let _ = write!(o, ",\"sizeof\":{{\"value\":{},\"evidence\":[{}],\"conflicts\":[{}]}}", hx(s), ev.join(","), conf.join(","));
            }
            None => o.push_str(",\"sizeof\":null"),
        }
        o.push_str(",\"vtables\":[");
        if let Some(subs) = db.class_subs.get(name) {
            let v: Vec<String> = subs
                .iter()
                .map(|&s| {
                    let sv = &db.subvts[s];
                    let slots: Vec<String> = sv
                        .slots
                        .iter()
                        .enumerate()
                        .map(|(k, sl)| {
                            format!(
                                "[{k},{},{},{}]",
                                js(&sl.kind),
                                sl.target.map(hx).unwrap_or_else(|| "null".into()),
                                js(&db.slot_sig(sl))
                            )
                        })
                        .collect();
                    format!(
                        "{{\"vtable\":{},\"symbol\":{},\"sub_offset\":{},\"point\":{},\"slots\":[{}]}}",
                        hx(sv.vt_addr),
                        js(&sv.vt_sym),
                        hxi(sv.sub_off),
                        hx(sv.point),
                        slots.join(",")
                    )
                })
                .collect();
            o.push_str(&v.join(","));
        }
        o.push(']');
        let bases: Vec<String> = ca
            .bases
            .iter()
            .map(|((b, off), ev)| {
                let e: Vec<String> = ev.iter().map(|x| js(x)).collect();
                format!("{{\"name\":{},\"offset\":{},\"evidence\":[{}]}}", js(b), hxi(*off), e.join(","))
            })
            .collect();
        let _ = write!(o, ",\"bases\":[{}]", bases.join(","));
        match &ca.estimated_base {
            Some((b, l)) => {
                let _ = write!(o, ",\"estimated_base\":{{\"name\":{},\"prefix_slots\":{l}}}", js(b));
            }
            None => o.push_str(",\"estimated_base\":null"),
        }
        o.push_str(",\"fields\":[");
        let mut ff = true;
        for (off, fa) in &ca.fields {
            if !ff {
                o.push(',');
            }
            ff = false;
            let best = fa.best_type().filter(|(_, e)| e.best_rank() >= 60).map(|(t, _)| js(t)).unwrap_or_else(|| "null".into());
            let tev: Vec<String> = fa
                .types
                .iter()
                .map(|(t, e)| {
                    let k: Vec<String> = e.kinds.iter().map(|(k, n)| format!("\"{k}\":{n}")).collect();
                    format!("{{\"type\":{},\"count\":{},\"kinds\":{{{}}},\"site\":{}}}", js(t), e.count, k.join(","), hx(e.first_site))
                })
                .collect();
            let vptr: Vec<String> = fa
                .vptr
                .iter()
                .map(|(&s, n)| {
                    let sv = &db.subvts[s];
                    format!("{{\"class\":{},\"sub_offset\":{},\"point\":{},\"count\":{n}}}", js(&sv.class), hxi(sv.sub_off), hx(sv.point))
                })
                .collect();
            let vs: Vec<String> = fa.vslots.keys().map(|k| k.to_string()).collect();
            let vc: Vec<String> = fa.vcands.iter().map(|c| js(c)).collect();
            let _ = write!(
                o,
                "\n  {{\"offset\":{},\"width\":{},\"raw\":\"{}\",\"reads\":{},\"writes\":{},\"indexed\":{},\"derefs\":{},\"via_ptr\":{},\"site\":{},\"type\":{},\"type_evidence\":[{}],\"vptr\":[{}],\"vslots\":[{}],\"vcandidates\":[{}],\"vcand_count\":{}}}",
                hxi(*off),
                fa.width(),
                fa.raw_kind(),
                fa.reads,
                fa.writes,
                fa.indexed,
                fa.derefs,
                fa.via_ptr,
                hx(fa.first_site),
                best,
                tev.join(","),
                vptr.join(","),
                vs.join(","),
                vc.join(","),
                fa.vcand_count
            );
        }
        o.push(']');
        let methods: Vec<String> = ca
            .methods
            .iter()
            .map(|&fi| {
                let f = &db.funcs[fi];
                let a = &m.abis[fi];
                let k = match a.kind {
                    infer::MethodKind::Certain => "certain",
                    infer::MethodKind::Inferred => "inferred",
                    _ => "ambiguous",
                };
                format!(
                    "[{},{},\"{k}\",{}]",
                    hx(f.addr),
                    js(&f.sig.as_ref().map(|s| s.text()).unwrap_or_else(|| f.dem.clone())),
                    a.sret
                )
            })
            .collect();
        let _ = write!(o, ",\"methods\":[{}]}}", methods.join(","));
    }
    o.push_str("\n]}\n");
    o
}

fn render_vcalls(m: &infer::Model, db: &db::Db, consts: &[(u64, u32, usize, &'static str)], best: &BTreeMap<u32, &fnv::Hit>) -> String {
    let mut o = String::with_capacity(32 << 20);
    o.push_str("{\"format\":\"sc-analyze types v1\",\"vcalls\":{");
    let mut first = true;
    for (site, v) in &m.vcalls {
        if !first {
            o.push(',');
        }
        first = false;
        let c: Vec<String> = v.candidates.iter().map(|x| js(x)).collect();
        let _ = write!(
            o,
            "\n{}:{{\"slot_idx\":{},\"slot_offset\":{},\"receiver_desc\":{},\"receiver_type\":{},\"candidates\":[{}],\"cand_count\":{},\"resolved_sig\":{},\"target\":{},\"confidence\":\"{}\",\"func\":{}}}",
            hx(*site),
            v.slot,
            hx(v.slot as u64 * 8),
            js(&v.receiver),
            v.static_type.as_deref().map(js).unwrap_or_else(|| "null".into()),
            c.join(","),
            v.cand_count,
            v.resolved_sig.as_deref().map(js).unwrap_or_else(|| "null".into()),
            v.target.map(hx).unwrap_or_else(|| "null".into()),
            v.confidence,
            hx(db.funcs[v.func].addr)
        );
    }
    o.push_str("\n},\"consts\":{");
    let mut first = true;
    for (site, imm, fi, mnem) in consts {
        let Some(h) = best.get(imm) else { continue };
        if !first {
            o.push(',');
        }
        first = false;
        let _ = write!(
            o,
            "\n{}:{{\"hash_hex\":\"{:#010x}\",\"fnv_name\":{},\"algo\":\"{}\",\"case\":\"{}\",\"source\":\"{}\",\"insn\":\"{mnem}\",\"func\":{}}}",
            hx(*site),
            imm,
            js(&h.text),
            h.algo,
            h.case,
            h.source,
            hx(db.funcs[*fi].addr)
        );
    }
    o.push_str("\n}}\n");
    o
}
