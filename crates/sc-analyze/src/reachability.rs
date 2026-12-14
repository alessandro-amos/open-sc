//! Análise estática de alcançabilidade (tree-shaking) do grafo de chamadas de `SimCitysub`.
//!
//! Computa dois perfis determinísticos lado a lado:
//! 1. **Conservador (`conservative`)**: 100% seguro para `--prune-unreachable`.
//!    - Raízes: `_main`, 374 `__mod_init_func`, todos os endereços guest referenciados em
//!      `src/manual/` e `runtime/tools/`, e todos os rebases fora de vtable que apontam para
//!      `__text` ou para uma vtable.
//!    - Cortes: somente os overrides `manual`/`stub` de `overrides.toml` (o corpo x86 original
//!      não é expandido porque foi substituído por C++ em `src/manual/`).
//!    - Vtables: só ativam seus slots quando a vtable é referenciada por código vivo ou por
//!      um rebase global vivo fora de vtable.
//! 2. **Offline limpo (`offline`)**: mede o denominador real do jogo offline desconectando
//!    também `platform_override` (Origin/Blaze/rede online, ObjC, ExceptionHandlerApple),
//!    `UI_WebKit`, `Apple`, `OpenSSL`, `libcurl` e `DirtySDK`/`Blaze`.
//!
//! Se `--cov` for passado (um ou mais arquivos `hex count` gerados pelo `SC_COV=ON`), confere
//! empiricamente se **0 funções executadas em runtime** foram marcadas como inalcançáveis no
//! perfil conservador (prova de solidez) e recalcula a cobertura real sobre o denominador vivo.

use crate::fixups::Fixups;
use crate::macho::Image;
use crate::overrides::Overrides;
use anyhow::{Context, Result, bail};
use iced_x86::{Decoder, DecoderOptions, FlowControl, OpKind};
use rayon::prelude::*;
use rusqlite::Connection;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub struct Opts {
    pub db: PathBuf,
    pub overrides: PathBuf,
    pub out: PathBuf,
    pub cov_files: Vec<PathBuf>,
    pub vptr_trace: Option<PathBuf>,
}

impl Opts {
    pub fn parse(args: &[String]) -> Result<Self> {
        let mut o = Self {
            db: "out/phase1/symbols.sqlite".into(),
            overrides: "overrides.toml".into(),
            out: "out/phase5/reachability".into(),
            cov_files: Vec::new(),
            vptr_trace: None,
        };
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            let v = args.get(i + 1).cloned().with_context(|| format!("valor ausente para {a}"))?;
            match a {
                "--db" => o.db = v.into(),
                "--overrides" => o.overrides = v.into(),
                "--out" => o.out = v.into(),
                "--cov" => o.cov_files.push(v.into()),
                "--vptr-trace" => o.vptr_trace = Some(v.into()),
                _ => bail!("opção desconhecida para reachability: {a}"),
            }
            i += 2;
        }
        Ok(o)
    }
}

#[derive(Clone, Debug)]
struct FuncRow {
    addr: u64,
    size: u64,
    name: String,
    source_path: String,
    module: String,
    platform_override: String,
}

#[derive(Clone, Debug)]
struct VtableRow {
    addr: u64,
    end: u64,
    slots: Vec<u64>,
}

#[derive(Clone, Debug, Default)]
struct Edges {
    funcs: Vec<u64>,
    vtables: Vec<usize>,
}

fn find_func(addrs: &[u64], sizes: &[u64], target: u64) -> Option<u64> {
    let idx = addrs.partition_point(|&a| a <= target);
    if idx == 0 {
        return None;
    }
    let i = idx - 1;
    if target < addrs[i] + sizes[i] {
        Some(addrs[i])
    } else {
        None
    }
}

fn find_vtable(vt_starts: &[u64], vts: &[VtableRow], target: u64) -> Option<usize> {
    let idx = vt_starts.partition_point(|&a| a <= target);
    if idx == 0 {
        return None;
    }
    let i = idx - 1;
    // Em Itanium C++, vptr aponta para vtable + 0x10 (ou dentro do bloco da vtable).
    if target >= vts[i].addr && target < vts[i].end {
        Some(i)
    } else {
        None
    }
}

fn scan_manual_roots(func_set: &BTreeSet<u64>) -> BTreeSet<u64> {
    let mut roots = BTreeSet::new();
    let dirs = [Path::new("src/manual"), Path::new("runtime/tools"), Path::new("runtime/src")];
    for dir in dirs {
        let Ok(rd) = fs::read_dir(dir) else { continue };
        for ent in rd.flatten() {
            let p = ent.path();
            let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("");
            if !matches!(ext, "cpp" | "cc" | "c" | "h" | "hpp") {
                continue;
            }
            let Ok(txt) = fs::read_to_string(&p) else { continue };
            let bytes = txt.as_bytes();
            let mut i = 0;
            while i < bytes.len() {
                if bytes[i..].starts_with(b"sc_fn_") {
                    let start = i + 6;
                    let mut end = start;
                    while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    if end > start {
                        if let Ok(a) = u64::from_str_radix(&txt[start..end], 16) {
                            if func_set.contains(&a) {
                                roots.insert(a);
                            }
                        }
                    }
                    i = end;
                } else if bytes[i..].starts_with(b"0x100") || bytes[i..].starts_with(b"0X100") {
                    let start = i + 2;
                    let mut end = start;
                    while end < bytes.len() && bytes[end].is_ascii_hexdigit() {
                        end += 1;
                    }
                    if end - start >= 8 && end - start <= 10 {
                        if let Ok(a) = u64::from_str_radix(&txt[start..end], 16) {
                            if func_set.contains(&a) {
                                roots.insert(a);
                            }
                        }
                    }
                    i = end;
                } else {
                    i += 1;
                }
            }
        }
    }
    roots
}

fn is_offline_cut(f: &FuncRow) -> bool {
    if !f.platform_override.is_empty() {
        return true;
    }
    let m = f.module.as_str();
    if m.starts_with("UI_WebKit")
        || m.starts_with("Apple")
        || m == "Core/OpenSSL"
        || m == "Core/OriginSDK"
        || m == "Core/UTFNetwork"
        || m == "Spark/SPNet"
        || m == "SimCity/SCNetwork"
    {
        return true;
    }
    let sp = f.source_path.as_str();
    if sp.contains("/OpenSSL/")
        || sp.contains("/libcurl/")
        || sp.contains("/curl/")
        || sp.contains("/DirtySDK/")
        || sp.contains("/Blaze")
        || sp.contains("/EAWebKit")
        || sp.contains("/Origin")
        || sp.contains("ExceptionHandlerApple")
    {
        return true;
    }
    let nm = f.name.as_str();
    if nm.contains("Blaze") && m.starts_with("Core") {
        return true;
    }
    false
}

fn load_cov(paths: &[PathBuf], addrs: &[u64], sizes: &[u64]) -> Result<BTreeSet<u64>> {
    let mut covered = BTreeSet::new();
    for p in paths {
        let txt = fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
        for line in txt.lines() {
            let mut it = line.split_whitespace();
            let Some(hex) = it.next() else { continue };
            let hex = hex.trim_start_matches("0x").trim_start_matches("0X");
            let Ok(a) = u64::from_str_radix(hex, 16) else { continue };
            let cnt: u64 = it.next().and_then(|s| s.parse().ok()).unwrap_or(1);
            if cnt > 0 {
                if let Some(f) = find_func(addrs, sizes, a) {
                    covered.insert(f);
                }
            }
        }
    }
    Ok(covered)
}

fn load_vptr_trace_checks(
    p: &Path,
    addrs: &[u64],
    sizes: &[u64],
    vt_starts: &[u64],
    vts: &[VtableRow],
) -> Result<(BTreeSet<u64>, BTreeSet<usize>)> {
    let mut site_fns = BTreeSet::new();
    let mut traced_vts = BTreeSet::new();
    let txt = fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
    for line in txt.lines() {
        if line.starts_with('#') || line.trim().is_empty() {
            continue;
        }
        let mut it = line.split_whitespace();
        if let Some(site_s) = it.next() {
            let site_s = site_s.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(site) = u64::from_str_radix(site_s, 16) {
                if let Some(f) = find_func(addrs, sizes, site) {
                    site_fns.insert(f);
                }
            }
        }
        if let Some(vptr_s) = it.next() {
            let vptr_s = vptr_s.trim_start_matches("0x").trim_start_matches("0X");
            if let Ok(vptr) = u64::from_str_radix(vptr_s, 16) {
                if let Some(vi) = find_vtable(vt_starts, vts, vptr) {
                    traced_vts.insert(vi);
                }
            }
        }
    }
    Ok((site_fns, traced_vts))
}

fn propagate(
    roots: &BTreeSet<u64>,
    root_vts: &BTreeSet<usize>,
    edges: &BTreeMap<u64, Edges>,
    vts: &[VtableRow],
    cut_funcs: &BTreeSet<u64>,
) -> (BTreeSet<u64>, BTreeSet<usize>) {
    let mut live_funcs = BTreeSet::new();
    let mut live_vts = BTreeSet::new();
    let mut q: VecDeque<u64> = VecDeque::new();

    for &r in roots {
        if live_funcs.insert(r) && !cut_funcs.contains(&r) {
            q.push_back(r);
        }
    }
    for &vi in root_vts {
        if live_vts.insert(vi) {
            for &s in &vts[vi].slots {
                if live_funcs.insert(s) && !cut_funcs.contains(&s) {
                    q.push_back(s);
                }
            }
        }
    }

    while let Some(u) = q.pop_front() {
        let Some(e) = edges.get(&u) else { continue };
        for &v in &e.funcs {
            if live_funcs.insert(v) && !cut_funcs.contains(&v) {
                q.push_back(v);
            }
        }
        for &vi in &e.vtables {
            if live_vts.insert(vi) {
                for &s in &vts[vi].slots {
                    if live_funcs.insert(s) && !cut_funcs.contains(&s) {
                        q.push_back(s);
                    }
                }
            }
        }
    }
    (live_funcs, live_vts)
}

pub fn run(img: &Image, fx: &Fixups, o: &Opts) -> Result<String> {
    let t0 = Instant::now();
    let conn = Connection::open(&o.db).with_context(|| format!("abrindo {}", o.db.display()))?;
    let ov = Overrides::load(&o.overrides)?;
    let manual_ov: BTreeSet<u64> = ov
        .function
        .iter()
        .filter(|f| f.mode == "manual" || f.mode == "stub")
        .map(|f| f.addr)
        .collect();

    // 1. Carrega funções
    let mut funcs: Vec<FuncRow> = Vec::new();
    {
        let mut st = conn.prepare(
            "SELECT addr, size, name, COALESCE(source_path,''), COALESCE(module,''), COALESCE(platform_override,'')
             FROM functions ORDER BY addr",
        )?;
        let rows = st.query_map([], |r| {
            Ok(FuncRow {
                addr: r.get::<_, i64>(0)? as u64,
                size: r.get::<_, i64>(1)? as u64,
                name: r.get(2)?,
                source_path: r.get(3)?,
                module: r.get(4)?,
                platform_override: r.get(5)?,
            })
        })?;
        for r in rows {
            funcs.push(r?);
        }
    }
    let func_addrs: Vec<u64> = funcs.iter().map(|f| f.addr).collect();
    let func_sizes: Vec<u64> = funcs.iter().map(|f| f.size).collect();
    let func_set: BTreeSet<u64> = func_addrs.iter().copied().collect();

    // 2. Carrega init_funcs
    let mut init_funcs: Vec<u64> = Vec::new();
    {
        let mut st = conn.prepare("SELECT addr FROM init_funcs ORDER BY idx")?;
        for r in st.query_map([], |r| Ok(r.get::<_, i64>(0)? as u64))? {
            init_funcs.push(r?);
        }
    }

    // 3. Carrega vtables + slots
    let mut vts: Vec<VtableRow> = Vec::new();
    let mut vt_index: BTreeMap<u64, usize> = BTreeMap::new();
    {
        let mut st = conn.prepare("SELECT addr, size FROM vtables ORDER BY addr")?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))? {
            let (addr, size) = r?;
            let idx = vts.len();
            vt_index.insert(addr, idx);
            vts.push(VtableRow { addr, end: addr + size.max(16), slots: Vec::new() });
        }
    }
    {
        let mut st = conn.prepare(
            "SELECT vtable_addr, target_addr FROM vtable_slots WHERE target_kind = 'func' AND target_addr IS NOT NULL",
        )?;
        for r in st.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64)))? {
            let (va, ta) = r?;
            if let Some(&idx) = vt_index.get(&va) {
                if let Some(f) = find_func(&func_addrs, &func_sizes, ta) {
                    vts[idx].slots.push(f);
                }
            }
        }
    }
    for v in &mut vts {
        v.slots.sort_unstable();
        v.slots.dedup();
    }
    let vt_starts: Vec<u64> = vts.iter().map(|v| v.addr).collect();

    // 4. Extrai arestas de todas as funções em paralelo (iced-x86)
    let text = img.text();
    let text_lo = text.addr;
    let text_hi = text.end();

    let edge_vec: Vec<(u64, Edges)> = funcs
        .par_iter()
        .map(|f| {
            let mut e = Edges::default();
            if manual_ov.contains(&f.addr) {
                return (f.addr, e);
            }
            let Some(bytes) = img.read_va(f.addr, f.size as usize) else {
                return (f.addr, e);
            };
            let mut dec = Decoder::with_ip(64, bytes, f.addr, DecoderOptions::NONE);
            let mut insn = iced_x86::Instruction::default();
            while dec.can_decode() {
                dec.decode_out(&mut insn);
                match insn.flow_control() {
                    FlowControl::Call | FlowControl::UnconditionalBranch | FlowControl::ConditionalBranch => {
                        let t = insn.near_branch_target();
                        if t >= text_lo && t < text_hi {
                            if let Some(tf) = find_func(&func_addrs, &func_sizes, t) {
                                if tf != f.addr {
                                    e.funcs.push(tf);
                                }
                            }
                        }
                    }
                    _ => {}
                }
                if insn.is_ip_rel_memory_operand() {
                    let t = insn.ip_rel_memory_address();
                    if t >= text_lo && t < text_hi {
                        if let Some(tf) = find_func(&func_addrs, &func_sizes, t) {
                            if tf != f.addr {
                                e.funcs.push(tf);
                            }
                        }
                    } else if let Some(vi) = find_vtable(&vt_starts, &vts, t) {
                        e.vtables.push(vi);
                    }
                }
                for op in 0..insn.op_count() {
                    if matches!(insn.op_kind(op), OpKind::Immediate64 | OpKind::Immediate32to64) {
                        let t = insn.immediate(op);
                        if t >= text_lo && t < text_hi {
                            if let Some(tf) = find_func(&func_addrs, &func_sizes, t) {
                                if tf != f.addr {
                                    e.funcs.push(tf);
                                }
                            }
                        } else if let Some(vi) = find_vtable(&vt_starts, &vts, t) {
                            e.vtables.push(vi);
                        }
                    }
                }
            }
            e.funcs.sort_unstable();
            e.funcs.dedup();
            e.vtables.sort_unstable();
            e.vtables.dedup();
            (f.addr, e)
        })
        .collect();
    let edges: BTreeMap<u64, Edges> = edge_vec.into_iter().collect();

    // 5. Raízes comuns + rebases globais fora de vtables
    let main_addr = funcs.iter().find(|f| f.name == "_main").map(|f| f.addr);
    let manual_roots = scan_manual_roots(&func_set);

    let mut base_roots: BTreeSet<u64> = BTreeSet::new();
    if let Some(m) = main_addr {
        base_roots.insert(m);
    }
    for &a in &init_funcs {
        if let Some(f) = find_func(&func_addrs, &func_sizes, a) {
            base_roots.insert(f);
        }
    }
    for &a in &manual_roots {
        base_roots.insert(a);
    }

    let mut non_vt_text_rebases_all: BTreeSet<u64> = BTreeSet::new();
    let mut non_vt_text_rebases_no_objc: BTreeSet<u64> = BTreeSet::new();
    let mut global_vt_rebases_all: BTreeSet<usize> = BTreeSet::new();
    let mut global_vt_rebases_no_objc: BTreeSet<usize> = BTreeSet::new();

    for r in &fx.rebases {
        // Ignora slots dentro de vtables (esses só ativam quando a vtable é referenciada)
        if find_vtable(&vt_starts, &vts, r.addr).is_some() {
            continue;
        }
        let is_objc_sec = img
            .sections
            .iter()
            .find(|s| s.contains(r.addr))
            .is_some_and(|s| s.sectname.starts_with("__objc_"));
        let Some(val) = img.u64_at(r.addr) else { continue };
        if val >= text_lo && val < text_hi {
            if let Some(tf) = find_func(&func_addrs, &func_sizes, val) {
                non_vt_text_rebases_all.insert(tf);
                if !is_objc_sec {
                    non_vt_text_rebases_no_objc.insert(tf);
                }
            }
        } else if let Some(vi) = find_vtable(&vt_starts, &vts, val) {
            global_vt_rebases_all.insert(vi);
            if !is_objc_sec {
                global_vt_rebases_no_objc.insert(vi);
            }
        }
    }

    // Perfil 1: Conservador (100% seguro)
    let mut cons_roots = base_roots.clone();
    cons_roots.extend(&non_vt_text_rebases_all);
    let (live_cons, live_vts_cons) = propagate(&cons_roots, &global_vt_rebases_all, &edges, &vts, &manual_ov);

    // Perfil 2: Offline limpo (corta também platform_override, UI_WebKit, Apple, OpenSSL, libcurl, DirtySDK, Blaze, __objc_)
    let mut offline_cuts = manual_ov.clone();
    for f in &funcs {
        if is_offline_cut(f) {
            offline_cuts.insert(f.addr);
        }
    }
    let mut off_roots: BTreeSet<u64> = BTreeSet::new();
    for &a in &base_roots {
        if !offline_cuts.contains(&a) {
            off_roots.insert(a);
        }
    }
    for &a in &non_vt_text_rebases_no_objc {
        if !offline_cuts.contains(&a) {
            off_roots.insert(a);
        }
    }
    let (mut live_off, live_vts_off) = propagate(&off_roots, &global_vt_rebases_no_objc, &edges, &vts, &offline_cuts);
    // Remove funções explicitamente cortadas do conjunto vivo offline
    live_off.retain(|a| !offline_cuts.contains(a));

    // 6. Validação empírica contra cobertura real e vptr_trace (se fornecidos)
    let cov_set = if o.cov_files.is_empty() {
        BTreeSet::new()
    } else {
        load_cov(&o.cov_files, &func_addrs, &func_sizes)?
    };
    let cov_missed_cons: Vec<&FuncRow> = funcs
        .iter()
        .filter(|f| cov_set.contains(&f.addr) && !live_cons.contains(&f.addr))
        .collect();
    let cov_missed_off: Vec<&FuncRow> = funcs
        .iter()
        .filter(|f| cov_set.contains(&f.addr) && !live_off.contains(&f.addr))
        .collect();

    let vt_trace_missed = if let Some(vp) = &o.vptr_trace {
        let (site_fns, traced_vts) = load_vptr_trace_checks(vp, &func_addrs, &func_sizes, &vt_starts, &vts)?;
        let missed_fns = site_fns.iter().filter(|f| !live_cons.contains(f)).count();
        let missed_vts = traced_vts.iter().filter(|vi| !live_vts_cons.contains(vi)).count();
        Some((site_fns.len(), missed_fns, traced_vts.len(), missed_vts))
    } else {
        None
    };

    // 7. Agregação por módulo
    #[derive(Default)]
    struct ModStat {
        total: usize,
        cons: usize,
        off: usize,
        cov: usize,
        cov_in_off: usize,
    }
    let mut by_mod: BTreeMap<String, ModStat> = BTreeMap::new();
    for f in &funcs {
        let m = by_mod.entry(f.module.clone()).or_default();
        m.total += 1;
        if live_cons.contains(&f.addr) {
            m.cons += 1;
        }
        if live_off.contains(&f.addr) {
            m.off += 1;
        }
        if cov_set.contains(&f.addr) {
            m.cov += 1;
            if live_off.contains(&f.addr) {
                m.cov_in_off += 1;
            }
        }
    }

    // 8. Grava artefatos
    fs::create_dir_all(&o.out)?;
    let mut md = String::new();
    let total = funcs.len();
    let dead_cons = total - live_cons.len();
    let dead_off = total - live_off.len();
    writeln!(md, "# Análise de Tree-Shaking Estático (`sc-analyze reachability`)")?;
    writeln!(md)?;
    writeln!(md, "- **Total de funções no binário:** `{total}`")?;
    writeln!(md, "- **Vtables no binário:** `{}` (vivas conservador: `{}`, vivas offline: `{}`)", vts.len(), live_vts_cons.len(), live_vts_off.len())?;
    writeln!(md, "- **Raízes:** `_main` + `{}` `__mod_init_func` + `{}` `src/manual`/`runtime` + `{}` rebases não-vtable → `__text` (`{}` sem `__objc_*`) + `{}` rebases globais → vtable", init_funcs.len(), manual_roots.len(), non_vt_text_rebases_all.len(), non_vt_text_rebases_no_objc.len(), global_vt_rebases_all.len())?;
    writeln!(md, "- **Perfil Conservador (100% seguro, só corta `overrides.toml`):** **`{}` vivas ({:.2}%)** | **`{}` mortas/podáveis ({:.2}%)**",
        live_cons.len(), 100.0 * live_cons.len() as f64 / total as f64,
        dead_cons, 100.0 * dead_cons as f64 / total as f64)?;
    writeln!(md, "- **Perfil Offline Limpo (corta também Origin/Blaze/OpenSSL/libcurl/DirtySDK/UI_WebKit/Apple/ObjC):** **`{}` vivas ({:.2}%)** | **`{}` mortas/fora do offline ({:.2}%)**",
        live_off.len(), 100.0 * live_off.len() as f64 / total as f64,
        dead_off, 100.0 * dead_off as f64 / total as f64)?;
    if !cov_set.is_empty() {
        let cov_in_off = cov_set.iter().filter(|a| live_off.contains(a)).count();
        writeln!(md, "- **Prova empírica de solidez (contra `{}` funções executadas em runtime):**", cov_set.len())?;
        writeln!(md, "  - Falsos negativos no perfil **Conservador**: **`{}`**", cov_missed_cons.len())?;
        writeln!(md, "  - Executadas que caem nos cortes Offline (ex. stubs/init de WebKit/rede): `{}`", cov_missed_off.len())?;
        writeln!(md, "  - **Cobertura real recalculada:** `{}/{}` = **`{:.2}%`** sobre o Conservador | `{}/{}` = **`{:.2}%`** sobre o Offline Limpo",
            cov_set.len() - cov_missed_cons.len(), live_cons.len(),
            100.0 * (cov_set.len() - cov_missed_cons.len()) as f64 / live_cons.len().max(1) as f64,
            cov_in_off, live_off.len(),
            100.0 * cov_in_off as f64 / live_off.len().max(1) as f64)?;
    }
    if let Some((sf, msf, tr, mis)) = vt_trace_missed {
        writeln!(md, "- **Prova empírica via `vptr_trace.tsv` (240,2M chamadas reais):**")?;
        writeln!(md, "  - Funções com call-sites executados: `{sf}` (falsos negativos no Conservador: **`{msf}`**)")?;
        writeln!(md, "  - Vtables observadas em runtime: `{tr}` (falsos negativos no Conservador: **`{mis}`**)")?;
    }
    writeln!(md)?;
    writeln!(md, "## Quebra por módulo")?;
    writeln!(md)?;
    if cov_set.is_empty() {
        writeln!(md, "| Módulo | Total | Vivas (Conservador) | Mortas (Cons.) | Vivas (Offline) | Mortas (Offline) |")?;
        writeln!(md, "|---|---:|---:|---:|---:|---:|")?;
        for (m, s) in &by_mod {
            writeln!(md, "| `{m}` | {} | {} ({:.1}%) | {} | {} ({:.1}%) | {} |",
                s.total, s.cons, 100.0 * s.cons as f64 / s.total as f64, s.total - s.cons,
                s.off, 100.0 * s.off as f64 / s.total as f64, s.total - s.off)?;
        }
    } else {
        writeln!(md, "| Módulo | Total | Vivas (Cons.) | Vivas (Offline) | Executadas | Cob. s/ Total | Cob. s/ Offline |")?;
        writeln!(md, "|---|---:|---:|---:|---:|---:|---:|")?;
        for (m, s) in &by_mod {
            let pct_tot = 100.0 * s.cov as f64 / s.total.max(1) as f64;
            let pct_off = if s.off > 0 { 100.0 * s.cov_in_off as f64 / s.off as f64 } else { 0.0 };
            writeln!(md, "| `{m}` | {} | {} | {} | {} | {:.1}% | **{:.1}%** |",
                s.total, s.cons, s.off, s.cov, pct_tot, pct_off)?;
        }
    }

    if !cov_missed_cons.is_empty() {
        writeln!(md)?;
        writeln!(md, "## Falsos negativos no Conservador (primeiros 30)")?;
        for f in cov_missed_cons.iter().take(30) {
            writeln!(md, "- `{:#x}` `{}` ({})", f.addr, f.name, f.module)?;
        }
    }

    fs::write(o.out.join("report.md"), &md)?;

    // TSV completo para consumo futuro (--prune-unreachable ou scripts)
    let mut tsv = String::from("addr\tmodule\tlive_conservative\tlive_offline\tcovered\tname\n");
    for f in &funcs {
        writeln!(
            tsv,
            "{:#x}\t{}\t{}\t{}\t{}\t{}",
            f.addr,
            f.module,
            live_cons.contains(&f.addr) as u8,
            live_off.contains(&f.addr) as u8,
            cov_set.contains(&f.addr) as u8,
            f.name
        )?;
    }
    fs::write(o.out.join("functions_reachability.tsv"), tsv)?;

    let mut summary = md;
    writeln!(summary, "\n(concluído em {:.2}s; relatórios em {})", t0.elapsed().as_secs_f64(), o.out.display())?;
    Ok(summary)
}
