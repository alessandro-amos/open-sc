//! Fase 1: indexador — `symbols.sqlite` + `fixups.bin` e validação do Gate 1 (a, b, c).
//!
//! Determinismo: toda coleção é `BTreeMap`/`BTreeSet`/`Vec` ordenado; o SQLite é criado do zero
//! (arquivo removido antes), com `page_size=4096`, `journal_mode=DELETE`, uma transação só e
//! inserção em ordem de chave primária; nenhum timestamp ou caminho de máquina é gravado.

use crate::audit::{self, Ctx, TextCoverage};
use crate::cfg::IjmpKind;
use crate::fixups::BindKind;
use crate::fixups_bin::{self as fb, FixBin};
use crate::lists::ImportKind;
use crate::macho::{Section, Segment};
use anyhow::{Context, Result};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

/// Contagens do Gate 1(b) medidas no `SimCitysub` (§2.4 do plano).
pub const EXPECTED_REBASES: usize = 35_070;
pub const EXPECTED_BINDS: usize = 3_548;
pub const EXPECTED_LAZY_BINDS: usize = 789;
pub const EXPECTED_WEAK_BINDS: usize = 64;

pub const IMPORT_SLOT_SIZE: u32 = 16;
/// Slots extras na faixa de imports para stubs devolvidos por `dlsym` (D8).
pub const IMPORT_DLSYM_RESERVE: u32 = 4096;
/// Alinhamento do fim da imagem (página de 16 KB do arm64).
pub const IMAGE_ALIGN: u64 = 0x4000;

pub struct FuncRow {
    pub addr: u64,
    pub size: u64,
    /// `stabs` (tamanho do `FUN` que começa no endereço) ou `span` (até a próxima entrada).
    pub size_source: &'static str,
    pub name: String,
    pub source_path: String,
    pub object_path: String,
    pub module: String,
    pub is_noreturn: bool,
    pub has_lsda: bool,
    pub platform_override: Option<String>,
}

pub struct VtSlot {
    pub idx: u32,
    pub slot_addr: u64,
    /// `func` (rebase para `__text`), `import` (bind), `data` (rebase fora de `__text`), `zero`, `int`.
    pub kind: &'static str,
    pub target_addr: Option<i64>,
    pub target_symbol: Option<String>,
    pub addend: i64,
}

pub struct Vtable {
    pub addr: u64,
    pub name: String,
    pub size: u64,
    pub slots: Vec<VtSlot>,
}

pub struct JumpTable {
    pub site: u64,
    pub func: u64,
    pub table: u64,
    pub entries: u32,
    pub method: &'static str,
    pub absolute: bool,
    pub targets: Vec<u64>,
}

pub struct ImportRow {
    pub id: u32,
    pub symbol: String,
    pub library: String,
    pub is_data: bool,
    pub synth_offset: i64,
    pub callback: Option<String>,
}

pub struct Index {
    pub meta: BTreeMap<&'static str, String>,
    pub segments: Vec<Segment>,
    pub sections: Vec<Section>,
    pub functions: BTreeMap<u64, FuncRow>,
    pub vtables: BTreeMap<u64, Vtable>,
    pub jump_tables: BTreeMap<u64, JumpTable>,
    pub imports: Vec<ImportRow>,
    pub init_funcs: Vec<u64>,
    pub strong_defs: BTreeSet<String>,
    /// função → (call sites, landing pads distintos)
    pub lsda: BTreeMap<u64, (u32, u32)>,
    pub fixbin: FixBin,
    pub coverage: TextCoverage,
    /// Símbolos de binds normais/lazy que não resolvem para import.
    pub unresolved_binds: Vec<(u64, String)>,
    /// Destinos de rebase em `__text` que não estão em `LC_FUNCTION_STARTS` nem em STABS `FUN`.
    pub rebase_only_entries: usize,
    /// Destinos de rebase em `__text`.
    pub rebases_to_text: Vec<(u64, u64)>,
}

pub fn hex_sha256(b: &[u8]) -> String {
    Sha256::digest(b).iter().fold(String::with_capacity(64), |mut s, x| {
        let _ = write!(s, "{x:02x}");
        s
    })
}

/// Módulo de um símbolo pelo namespace de topo (`GB::` → `GlassBox/GBLib`), inclusive thunks
/// (`__ZThn8_N2GB…`) e inicializadores estáticos (`__GLOBAL__sub_I_GBEcoMap.cpp`).
pub fn namespace_module(sym: &str) -> Option<&'static str> {
    let file_prefix = sym.strip_prefix("__GLOBAL__sub_I_").map(|f| &f[..f.len().min(2)]);
    let ns = match file_prefix {
        Some(p) => p.to_string(),
        None => top_namespace(sym)?,
    };
    match ns.as_str() {
        "GB" => Some("GlassBox/GBLib"),
        "SC" => Some("SimCity/SCLib"),
        "SP" => Some("Spark/SPLib"),
        _ => None,
    }
}

/// Primeiro componente de um nome Itanium mangled (`__ZN2GB9cEcoGame…` → `GB`), atravessando
/// thunks (`__ZThn8_`, `__ZTv0_n24_`).
pub fn top_namespace(sym: &str) -> Option<String> {
    let mut s = sym.strip_prefix("__Z").or_else(|| sym.strip_prefix("_Z"))?;
    while let Some(r) = s.strip_prefix("Th").or_else(|| s.strip_prefix("Tv")) {
        // offsets do thunk: [n]<dígitos>_ (uma vez para Th, duas para Tv)
        let mut r = r;
        for _ in 0..if s.starts_with("Tv") { 2 } else { 1 } {
            r = r.strip_prefix('n').unwrap_or(r);
            r = r.trim_start_matches(|c: char| c.is_ascii_digit()).strip_prefix('_')?;
        }
        s = r;
    }
    let s = s.strip_prefix('N').map(|r| r.trim_start_matches(['K', 'V'])).unwrap_or(s);
    let digits: String = s.chars().take_while(|c| c.is_ascii_digit()).collect();
    let n: usize = digits.parse().ok()?;
    s[digits.len()..].get(..n).map(|x| x.to_string())
}

/// Funções sem `SO` (biblioteca estática sem debug, ex.: `GB::cEcoGame`/`cEcoBinSet`): cada bloco
/// contíguo recebe o módulo mais frequente pelo namespace dos seus símbolos (empate → menor nome);
/// sem namespace conhecido, herda o módulo da função com fonte imediatamente anterior.
pub fn assign_static_modules(functions: &mut BTreeMap<u64, FuncRow>) {
    let addrs: Vec<u64> = functions.keys().copied().collect();
    let mut i = 0;
    let mut prev_module = "?".to_string();
    while i < addrs.len() {
        if !functions[&addrs[i]].source_path.is_empty() {
            prev_module = functions[&addrs[i]].module.clone();
            i += 1;
            continue;
        }
        let start = i;
        while i < addrs.len() && functions[&addrs[i]].source_path.is_empty() {
            i += 1;
        }
        let mut votes: BTreeMap<&'static str, usize> = BTreeMap::new();
        for a in &addrs[start..i] {
            if let Some(m) = namespace_module(&functions[a].name) {
                *votes.entry(m).or_default() += 1;
            }
        }
        let best = votes.iter().max_by(|a, b| a.1.cmp(b.1).then(b.0.cmp(a.0))).map(|(m, _)| m.to_string());
        let module = best.unwrap_or_else(|| prev_module.clone());
        for a in &addrs[start..i] {
            functions.get_mut(a).unwrap().module = module.clone();
        }
    }
}

pub fn build(cx: &Ctx) -> Result<Index> {
    let img = cx.img;
    let st = cx.st;
    let fx = cx.fx;
    let base = img.base();
    let text = img.text().clone();
    let data_seg = img.segments.iter().find(|s| s.name == "__DATA").context("sem segmento __DATA")?;
    let image_span = (data_seg.vmaddr + data_seg.vmsize).next_multiple_of(IMAGE_ALIGN) - base;
    let import_region_offset = image_span;

    let (code, funcs) = audit::explore_all(cx);
    let meta = audit::func_meta(st, &code.entries);
    let lists = crate::lists::run(cx, &code, &funcs, &meta, None)?;
    let insn_owner = audit::unique_insns(&funcs);
    let coverage = audit::text_coverage(cx, &code, &funcs, &insn_owner);
    drop(insn_owner);

    // ---- funções ----
    let mut functions = BTreeMap::new();
    for &e in &code.entries {
        let sf = audit::stab_covering(st, e);
        let source_path = sf.map(|f| st.sources[f.source as usize].clone()).unwrap_or_default();
        let object_path = sf.map(|f| st.objects[f.object as usize].clone()).unwrap_or_default();
        let (size, size_source) = match sf {
            Some(f) if f.addr == e && f.size > 0 => (f.size, "stabs"),
            _ => (code.next_entry_after(e) - e, "span"),
        };
        let m = &meta[&e];
        let module = if source_path.is_empty() { String::new() } else { m.module.clone() };
        functions.insert(
            e,
            FuncRow {
                addr: e,
                size,
                size_source,
                name: m.name.clone(),
                source_path,
                object_path,
                module,
                is_noreturn: code.noreturn_local.contains(&e),
                has_lsda: cx.eh.lsdas.contains_key(&e),
                platform_override: lists.platform.get(&e).cloned(),
            },
        );
    }

    assign_static_modules(&mut functions);

    // ---- imports (id = ordem por nome; função ganha slot de 16 B na faixa de imports) ----
    let mut imports = vec![];
    let mut func_rank = 0u32;
    for (id, (name, (lib, kind))) in lists.imports.iter().enumerate() {
        let is_data = matches!(kind, ImportKind::Data(_));
        let synth_offset = if is_data {
            -1
        } else {
            let o = import_region_offset + func_rank as u64 * IMPORT_SLOT_SIZE as u64;
            func_rank += 1;
            o as i64
        };
        imports.push(ImportRow {
            id: id as u32,
            symbol: name.clone(),
            library: lib.clone(),
            is_data,
            synth_offset,
            callback: lists.callbacks.get(name).cloned(),
        });
    }
    let import_func_count = func_rank;
    let import_id: BTreeMap<&str, &ImportRow> = imports.iter().map(|i| (i.symbol.as_str(), i)).collect();

    // ---- fixups ----
    let mut rebases: Vec<fb::Rebase> = fx.rebases.iter().map(|r| fb::Rebase { offset: r.addr - base, kind: r.kind }).collect();
    rebases.sort_by_key(|r| (r.offset, r.kind));
    let mut binds = vec![];
    let mut lazy_binds = vec![];
    let mut weak_binds = vec![];
    let mut unresolved_binds = vec![];
    for b in &fx.binds {
        let imp = import_id.get(b.symbol.as_str());
        match b.kind {
            BindKind::Weak => weak_binds.push(fb::WeakBind {
                offset: b.addr - base,
                symbol: b.symbol.clone(),
                addend: b.addend,
                flags: b.flags,
                bind_type: b.ty,
                import_id: imp.map(|i| i.id).unwrap_or(fb::NO_IMPORT),
            }),
            BindKind::Normal | BindKind::Lazy => {
                let Some(imp) = imp else {
                    unresolved_binds.push((b.addr, b.symbol.clone()));
                    continue;
                };
                let lazy = b.kind == BindKind::Lazy;
                let e = fb::Bind {
                    offset: b.addr - base,
                    import_id: imp.id,
                    kind: if lazy { fb::BIND_KIND_LAZY } else { fb::BIND_KIND_NORMAL },
                    is_data: imp.is_data,
                    flags: b.flags,
                    bind_type: b.ty,
                    addend: b.addend,
                };
                if lazy { lazy_binds.push(e) } else { binds.push(e) }
            }
        }
    }
    binds.sort_by_key(|b| (b.offset, b.import_id, b.addend));
    lazy_binds.sort_by_key(|b| (b.offset, b.import_id, b.addend));
    weak_binds.sort_by(|a, b| (a.offset, &a.symbol, a.addend).cmp(&(b.offset, &b.symbol, b.addend)));

    // ---- __mod_init_func ----
    let mut init_funcs = vec![];
    if let Some(s) = img.section("__DATA", "__mod_init_func") {
        for k in 0..s.size / 8 {
            init_funcs.push(img.u64_at(s.addr + 8 * k).context("__mod_init_func ilegível")?);
        }
    }

    let unaligned: Vec<u64> = functions.keys().filter(|a| *a & 0xF != 0).map(|a| a - base).collect();
    let copy_segs: Vec<&Segment> = img.segments.iter().filter(|s| s.name == "__TEXT" || s.name == "__DATA").collect();
    let fixbin = FixBin {
        image_base: base,
        image_span,
        text_vmaddr: text.addr,
        text_size: text.size,
        import_region_offset,
        import_slot_size: IMPORT_SLOT_SIZE,
        import_func_count,
        import_dlsym_slots: IMPORT_DLSYM_RESERVE,
        segments: copy_segs
            .iter()
            .map(|s| fb::Segment {
                name: s.name.clone(),
                vmaddr: s.vmaddr,
                vmsize: s.vmsize,
                fileoff: s.fileoff,
                filesize: s.filesize,
                initprot: s.initprot,
                maxprot: s.maxprot,
                is_text: s.name == "__TEXT",
            })
            .collect(),
        rebases,
        binds,
        lazy_binds,
        weak_binds,
        imports: imports
            .iter()
            .map(|i| fb::Import {
                id: i.id,
                symbol: i.symbol.clone(),
                is_data: i.is_data,
                has_callback: i.callback.is_some(),
                synth_offset: i.synth_offset,
            })
            .collect(),
        init_funcs: init_funcs.iter().map(|a| a - base).collect(),
        unaligned_funcs: unaligned,
    };

    // ---- vtables: `__ZTV*` definidas; extensão até o próximo símbolo da mesma seção ----
    let rebase_at: BTreeSet<u64> = fx.rebases.iter().map(|r| r.addr).collect();
    let bind_at: BTreeMap<u64, (&str, i64)> =
        fx.binds.iter().filter(|b| b.kind != BindKind::Weak).map(|b| (b.addr, (b.symbol.as_str(), b.addend))).collect();
    let mut sym_addrs: BTreeMap<u8, BTreeSet<u64>> = BTreeMap::new();
    let mut vt_syms: BTreeMap<u64, &str> = BTreeMap::new();
    for n in st.all.iter().filter(|n| n.is_defined_sect()) {
        sym_addrs.entry(n.n_sect).or_default().insert(n.n_value);
        if n.name.starts_with("__ZTV") {
            let e = vt_syms.entry(n.n_value).or_insert(n.name.as_str());
            if n.name.as_str() < *e {
                *e = n.name.as_str();
            }
        }
    }
    let ti_syms: BTreeSet<u64> = st.all.iter().filter(|n| n.is_defined_sect() && n.name.starts_with("__ZTI")).map(|n| n.n_value).collect();
    let classify = |w: u64, idx: u32, zerofill: bool| -> Result<VtSlot> {
        let raw = if zerofill { Some(0) } else { img.u64_at(w) };
        Ok(if let Some(&(sym, addend)) = bind_at.get(&w) {
            VtSlot { idx, slot_addr: w, kind: "import", target_addr: None, target_symbol: Some(sym.to_string()), addend }
        } else if rebase_at.contains(&w) {
            let v = raw.context("slot de vtable ilegível")?;
            if text.contains(v) {
                let nm = functions.get(&v).map(|f| f.name.clone());
                VtSlot { idx, slot_addr: w, kind: "func", target_addr: Some(v as i64), target_symbol: nm, addend: 0 }
            } else {
                VtSlot { idx, slot_addr: w, kind: "data", target_addr: Some(v as i64), target_symbol: None, addend: 0 }
            }
        } else {
            match raw {
                Some(0) | None => VtSlot { idx, slot_addr: w, kind: "zero", target_addr: None, target_symbol: None, addend: 0 },
                Some(v) => VtSlot { idx, slot_addr: w, kind: "int", target_addr: Some(v as i64), target_symbol: None, addend: 0 },
            }
        })
    };
    let is_code = |s: &VtSlot| s.kind == "func" || s.kind == "import";
    let mut vtables = BTreeMap::new();
    for (&addr, &name) in &vt_syms {
        let sect = img.sections.iter().find(|s| s.contains(addr)).context("vtable fora de seção")?;
        let sym_end = sym_addrs[&sect.index].range(addr + 1..).next().copied().unwrap_or(sect.end()).min(sect.end());
        // Palavras a partir do address point primário (addr+16). A vtable termina no último slot de
        // código; um trecho de 1..=4 palavras sem fixup (vbase/vcall/offset_to_top) terminado em
        // typeinfo (nulo com -fno-rtti, ou ponteiro para __ZTI*) seguido de código é grupo secundário.
        let mut words = vec![];
        let mut w = addr + 16;
        while w + 8 <= sym_end {
            words.push(classify(w, ((w - addr - 16) / 8) as u32, sect.is_zerofill())?);
            w += 8;
        }
        let mut end = 0usize;
        let mut i = 0usize;
        while i < words.len() {
            if is_code(&words[i]) {
                i += 1;
                end = i;
                continue;
            }
            let mut j = i;
            while j < words.len() && j - i < 4 && !is_code(&words[j]) && (words[j].kind == "int" || words[j].kind == "zero" || words[j].kind == "data") {
                j += 1;
            }
            let ti = |s: &VtSlot| s.kind == "zero" || (s.kind == "data" && ti_syms.contains(&(s.target_addr.unwrap_or(0) as u64)));
            let data_only_ti = words[i..j].iter().all(|s| s.kind != "data" || ti(s));
            if j > i && j < words.len() && is_code(&words[j]) && ti(&words[j - 1]) && data_only_ti {
                i = j;
                continue;
            }
            break;
        }
        words.truncate(end);
        let size = 16 + 8 * words.len() as u64;
        vtables.insert(addr, Vtable { addr, name: name.to_string(), size, slots: words });
    }

    // ---- jump tables (site único; dona = função de menor endereço que o alcança) ----
    let mut jump_tables = BTreeMap::new();
    for f in funcs.values() {
        for j in &f.ijmps {
            let (table, entries, method, absolute) = match j.kind {
                IjmpKind::JumpTableRel { table, entries, bound } => (table, entries, bound, false),
                IjmpKind::JumpTableAbs { table, entries, bound } => (table, entries, bound, true),
                _ => continue,
            };
            if jump_tables.contains_key(&j.addr) {
                continue;
            }
            let mut targets = vec![];
            for k in 0..entries {
                targets.push(code.table_entry(table, k, absolute).context("entrada de jump table ilegível")?);
            }
            jump_tables.insert(j.addr, JumpTable { site: j.addr, func: j.func, table, entries, method, absolute, targets });
        }
    }

    // ---- LSDA ----
    let lsda = cx
        .eh
        .lsdas
        .iter()
        .map(|(&f, l)| {
            let lps: BTreeSet<u64> = l.call_sites.iter().map(|c| c.landing_pad).filter(|&x| x != 0).collect();
            (f, (l.call_sites.len() as u32, lps.len() as u32))
        })
        .collect();

    // ---- rebases para __text e corroboração independente ----
    let independent: BTreeSet<u64> = img.function_starts().into_iter().chain(st.funs.iter().map(|f| f.addr)).collect();
    let rebases_to_text: Vec<(u64, u64)> =
        fx.rebases.iter().filter_map(|r| img.u64_at(r.addr).filter(|v| text.contains(*v)).map(|v| (r.addr, v))).collect();
    let rebase_only_entries = rebases_to_text.iter().map(|x| x.1).collect::<BTreeSet<_>>().iter().filter(|v| !independent.contains(v)).count();

    let strong_defs: BTreeSet<String> = fx.strong_defs.iter().cloned().collect();

    let mut m: BTreeMap<&'static str, String> = BTreeMap::new();
    m.insert("format_version", "1".into());
    m.insert("binary_sha256", hex_sha256(img.data));
    m.insert("binary_size", img.data.len().to_string());
    m.insert("image_base", format!("{base:#x}"));
    m.insert("image_span", format!("{image_span:#x}"));
    m.insert("text_vmaddr", format!("{:#x}", text.addr));
    m.insert("text_size", format!("{:#x}", text.size));
    m.insert("import_region_offset", format!("{import_region_offset:#x}"));
    m.insert("import_slot_size", IMPORT_SLOT_SIZE.to_string());
    m.insert("import_dlsym_reserve", IMPORT_DLSYM_RESERVE.to_string());
    m.insert("import_func_count", import_func_count.to_string());
    m.insert("import_data_count", (imports.len() as u32 - import_func_count).to_string());
    m.insert("import_region_size", format!("{:#x}", fixbin.import_region_size()));
    m.insert("rebases", fixbin.rebases.len().to_string());
    m.insert("binds", fixbin.binds.len().to_string());
    m.insert("lazy_binds", fixbin.lazy_binds.len().to_string());
    m.insert("weak_binds", fixbin.weak_binds.len().to_string());
    m.insert("functions", functions.len().to_string());
    m.insert("unaligned_functions", fixbin.unaligned_funcs.len().to_string());
    m.insert("vtables", vtables.len().to_string());
    m.insert("jump_tables", jump_tables.len().to_string());
    m.insert("init_funcs", init_funcs.len().to_string());
    m.insert("strong_defs", strong_defs.len().to_string());
    m.insert("lsda_functions", cx.eh.lsdas.len().to_string());
    m.insert("text_bytes_code", coverage.code.to_string());
    m.insert("text_bytes_table", coverage.table.to_string());
    m.insert("text_bytes_padding", coverage.padding.to_string());
    m.insert("text_bytes_dead", coverage.dead.to_string());
    m.insert("text_bytes_unassigned", coverage.unassigned().to_string());
    m.insert("functions_size_semantics", "stabs: tamanho do FUN que começa no endereço; span: até a próxima entrada".into());

    Ok(Index {
        meta: m,
        segments: img.segments.clone(),
        sections: img.sections.clone(),
        functions,
        vtables,
        jump_tables,
        imports,
        init_funcs,
        strong_defs,
        lsda,
        fixbin,
        coverage,
        unresolved_binds,
        rebase_only_entries,
        rebases_to_text,
    })
}

pub struct GateReport {
    pub ok: bool,
    pub text: String,
}

/// Gate 1 (a), (b), (c). Diagnóstico detalhado das falhas (até 20 por item).
pub fn check_gates(ix: &Index) -> GateReport {
    let mut t = String::new();
    let mut ok = true;
    let fbx = &ix.fixbin;
    macro_rules! line { ($($a:tt)*) => { let _ = writeln!(t, $($a)*); } }
    macro_rules! diag {
        ($list:expr, $fmt:expr) => {
            for x in $list.iter().take(20) {
                let _ = writeln!(t, $fmt, x);
            }
            if $list.len() > 20 {
                let _ = writeln!(t, "    … +{}", $list.len() - 20);
            }
        };
    }

    // (a)
    let c = &ix.coverage;
    let a_ok = c.unassigned() == 0;
    ok &= a_ok;
    line!(
        "Gate 1(a) __text {} B: código {}, tabela {}, padding {}, morto após noreturn {}, não atribuído {} → {}",
        c.size, c.code, c.table, c.padding, c.dead, c.unassigned(), pass(a_ok)
    );
    let gaps: Vec<String> = c.gaps.iter().map(|(a, n)| format!("{a:#x}+{n}")).collect();
    diag!(gaps, "    não atribuído: {}");

    // (b)
    let counts = [fbx.rebases.len(), fbx.binds.len(), fbx.lazy_binds.len(), fbx.weak_binds.len()];
    let expected = [EXPECTED_REBASES, EXPECTED_BINDS, EXPECTED_LAZY_BINDS, EXPECTED_WEAK_BINDS];
    let counts_ok = counts == expected && ix.unresolved_binds.is_empty();
    let lo = fbx.import_region_offset as i64;
    let hi = lo + (fbx.import_func_count as i64) * fbx.import_slot_size as i64;
    let mut bad_func_binds = vec![];
    for b in fbx.binds.iter().chain(&fbx.lazy_binds) {
        let imp = &fbx.imports[b.import_id as usize];
        if imp.is_data != b.is_data {
            bad_func_binds.push(format!("{:#x} {}: is_data divergente", b.offset, imp.symbol));
        } else if !imp.is_data && !(imp.synth_offset >= lo && imp.synth_offset < hi && (imp.synth_offset - lo) % fbx.import_slot_size as i64 == 0) {
            bad_func_binds.push(format!("{:#x} {}: synth_offset {:#x} fora da faixa", b.offset, imp.symbol, imp.synth_offset));
        }
    }
    let nfunc_binds = fbx.binds.iter().chain(&fbx.lazy_binds).filter(|b| !b.is_data).count();
    let b_ok = counts_ok && bad_func_binds.is_empty();
    ok &= b_ok;
    line!(
        "Gate 1(b) fixups rebases/binds/lazy/weak = {}/{}/{}/{} (esperado {}/{}/{}/{}); binds sem import: {}; binds de função: {} → faixa [{:#x}, {:#x}) inválidos: {} → {}",
        counts[0], counts[1], counts[2], counts[3], expected[0], expected[1], expected[2], expected[3],
        ix.unresolved_binds.len(), nfunc_binds, lo, hi, bad_func_binds.len(), pass(b_ok)
    );
    let ub: Vec<String> = ix.unresolved_binds.iter().map(|(a, s)| format!("{a:#x} {s}")).collect();
    diag!(ub, "    bind sem import: {}");
    diag!(bad_func_binds, "    {}");

    // (c)
    let import_set: BTreeSet<&str> = ix.imports.iter().map(|i| i.symbol.as_str()).collect();
    let mut bad_vt = vec![];
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut pure = 0usize;
    for v in ix.vtables.values() {
        for s in &v.slots {
            *kinds.entry(s.kind).or_default() += 1;
            match s.kind {
                "func" => {
                    let tgt = s.target_addr.unwrap_or(0) as u64;
                    if !ix.functions.contains_key(&tgt) {
                        bad_vt.push(format!("{} slot {} ({:#x}) → {tgt:#x} não é início de função", v.name, s.idx, s.slot_addr));
                    }
                }
                "import" => {
                    let sym = s.target_symbol.as_deref().unwrap_or("");
                    if sym == "___cxa_pure_virtual" {
                        pure += 1;
                    }
                    if !import_set.contains(sym) {
                        bad_vt.push(format!("{} slot {} ({:#x}) → import desconhecido {sym}", v.name, s.idx, s.slot_addr));
                    }
                }
                _ => {}
            }
        }
    }
    let bad_rb: Vec<String> =
        ix.rebases_to_text.iter().filter(|(_, v)| !ix.functions.contains_key(v)).map(|(a, v)| format!("{a:#x} → {v:#x}")).collect();
    let c_ok = bad_vt.is_empty() && bad_rb.is_empty();
    ok &= c_ok;
    line!(
        "Gate 1(c) vtables {} com {} slots {kinds:?} ({pure} em ___cxa_pure_virtual), inválidos: {}; rebases para __text: {} ({} destinos fora de LC_FUNCTION_STARTS/STABS), fora de início de função: {} → {}",
        ix.vtables.len(),
        kinds.values().sum::<usize>(),
        bad_vt.len(),
        ix.rebases_to_text.len(),
        ix.rebase_only_entries,
        bad_rb.len(),
        pass(c_ok)
    );
    diag!(bad_vt, "    {}");
    diag!(bad_rb, "    rebase: {}");
    GateReport { ok, text: t }
}

fn pass(b: bool) -> &'static str {
    if b { "PASSOU" } else { "FALHOU" }
}

const SCHEMA: &str = "
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE segments(idx INTEGER PRIMARY KEY, name TEXT, vmaddr INTEGER, vmsize INTEGER, fileoff INTEGER, filesize INTEGER, initprot INTEGER, maxprot INTEGER);
CREATE TABLE sections(idx INTEGER PRIMARY KEY, segname TEXT, sectname TEXT, addr INTEGER, size INTEGER, fileoff INTEGER, flags INTEGER);
CREATE TABLE functions(addr INTEGER PRIMARY KEY, size INTEGER, name TEXT, source_path TEXT, object_path TEXT, module TEXT, is_aligned16 INTEGER, is_noreturn INTEGER, has_lsda INTEGER, platform_override TEXT, size_source TEXT);
CREATE TABLE vtables(addr INTEGER PRIMARY KEY, name TEXT, size INTEGER, slot_count INTEGER);
CREATE TABLE vtable_slots(vtable_addr INTEGER, slot_idx INTEGER, slot_addr INTEGER, target_kind TEXT, target_addr INTEGER, target_symbol TEXT, addend INTEGER, PRIMARY KEY(vtable_addr, slot_idx));
CREATE TABLE jump_tables(site_addr INTEGER PRIMARY KEY, func_addr INTEGER, table_addr INTEGER, entries INTEGER, method TEXT, absolute INTEGER);
CREATE TABLE jump_table_targets(site_addr INTEGER, idx INTEGER, target_addr INTEGER, PRIMARY KEY(site_addr, idx));
CREATE TABLE imports(id INTEGER PRIMARY KEY, symbol TEXT UNIQUE, kind TEXT, synth_offset INTEGER, has_callback INTEGER, callback_info TEXT, library TEXT);
CREATE TABLE init_funcs(idx INTEGER PRIMARY KEY, addr INTEGER);
CREATE TABLE strong_defs(symbol TEXT PRIMARY KEY);
CREATE TABLE lsda_functions(func_addr INTEGER PRIMARY KEY, call_site_count INTEGER, landing_pad_count INTEGER);
CREATE INDEX functions_module ON functions(module);
CREATE INDEX vtable_slots_target ON vtable_slots(target_addr);
";

pub fn write_sqlite(ix: &Index, path: &Path) -> Result<()> {
    let tmp = path.with_extension("sqlite.tmp");
    for p in [&tmp, &path.with_extension("sqlite.tmp-journal")] {
        if p.exists() {
            std::fs::remove_file(p)?;
        }
    }
    let mut db = Connection::open(&tmp)?;
    db.execute_batch("PRAGMA page_size=4096; PRAGMA user_version=1; PRAGMA application_id=1396918360;")?;
    let jm: String = db.query_row("PRAGMA journal_mode=DELETE", [], |r| r.get(0))?;
    anyhow::ensure!(jm.eq_ignore_ascii_case("delete"), "journal_mode={jm}");
    let tx = db.transaction()?;
    tx.execute_batch(SCHEMA)?;
    {
        let mut s = tx.prepare("INSERT INTO meta VALUES (?1, ?2)")?;
        for (k, v) in &ix.meta {
            s.execute(params![k, v])?;
        }
        let mut s = tx.prepare("INSERT INTO segments VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)")?;
        for g in &ix.segments {
            s.execute(params![g.index, g.name, g.vmaddr as i64, g.vmsize as i64, g.fileoff as i64, g.filesize as i64, g.initprot, g.maxprot])?;
        }
        let mut s = tx.prepare("INSERT INTO sections VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        for c in &ix.sections {
            s.execute(params![c.index, c.segname, c.sectname, c.addr as i64, c.size as i64, c.offset, c.flags])?;
        }
        let mut s = tx.prepare("INSERT INTO functions VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)")?;
        for f in ix.functions.values() {
            s.execute(params![
                f.addr as i64,
                f.size as i64,
                f.name,
                f.source_path,
                f.object_path,
                f.module,
                f.addr & 0xF == 0,
                f.is_noreturn,
                f.has_lsda,
                f.platform_override,
                f.size_source
            ])?;
        }
        let mut s = tx.prepare("INSERT INTO vtables VALUES (?1, ?2, ?3, ?4)")?;
        let mut ss = tx.prepare("INSERT INTO vtable_slots VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        for v in ix.vtables.values() {
            s.execute(params![v.addr as i64, v.name, v.size as i64, v.slots.len() as i64])?;
            for x in &v.slots {
                ss.execute(params![v.addr as i64, x.idx, x.slot_addr as i64, x.kind, x.target_addr, x.target_symbol, x.addend])?;
            }
        }
        let mut s = tx.prepare("INSERT INTO jump_tables VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?;
        let mut ss = tx.prepare("INSERT INTO jump_table_targets VALUES (?1, ?2, ?3)")?;
        for j in ix.jump_tables.values() {
            s.execute(params![j.site as i64, j.func as i64, j.table as i64, j.entries, j.method, j.absolute])?;
            for (k, t) in j.targets.iter().enumerate() {
                ss.execute(params![j.site as i64, k as i64, *t as i64])?;
            }
        }
        let mut s = tx.prepare("INSERT INTO imports VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
        for i in &ix.imports {
            let kind = if i.is_data { "data" } else { "func" };
            s.execute(params![i.id, i.symbol, kind, i.synth_offset, i.callback.is_some(), i.callback, i.library])?;
        }
        let mut s = tx.prepare("INSERT INTO init_funcs VALUES (?1, ?2)")?;
        for (k, a) in ix.init_funcs.iter().enumerate() {
            s.execute(params![k as i64, *a as i64])?;
        }
        let mut s = tx.prepare("INSERT INTO strong_defs VALUES (?1)")?;
        for d in &ix.strong_defs {
            s.execute(params![d])?;
        }
        let mut s = tx.prepare("INSERT INTO lsda_functions VALUES (?1, ?2, ?3)")?;
        for (f, (cs, lp)) in &ix.lsda {
            s.execute(params![*f as i64, cs, lp])?;
        }
    }
    tx.commit()?;
    db.close().map_err(|(_, e)| e)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub struct Outputs {
    pub ok: bool,
    pub sqlite_sha256: String,
    pub fixups_sha256: String,
    /// Resumo e gates (sem as linhas de hash; `summary.txt` traz ambos).
    pub summary: String,
}

/// `sc-analyze index [OUT_DIR]`.
pub fn run(cx: &Ctx, out: &Path) -> Result<Outputs> {
    std::fs::create_dir_all(out)?;
    let mut ix = build(cx)?;
    let bin = ix.fixbin.to_bytes();
    // o carregador lê exatamente o que foi gerado
    anyhow::ensure!(FixBin::parse(&bin)? == ix.fixbin, "roundtrip de fixups.bin divergiu");
    let fixups_sha256 = hex_sha256(&bin);
    ix.meta.insert("fixups_bin_sha256", fixups_sha256.clone());
    std::fs::write(out.join("fixups.bin"), &bin)?;
    let db_path = out.join("symbols.sqlite");
    write_sqlite(&ix, &db_path)?;
    let sqlite_sha256 = hex_sha256(&std::fs::read(&db_path)?);

    let g = check_gates(&ix);
    let mut s = String::new();
    writeln!(
        s,
        "funções: {} ({} desalinhadas)  vtables: {}  jump tables: {}  imports: {} ({} função, {} dado)  init_funcs: {}  strong_defs: {}  LSDA: {}",
        ix.functions.len(),
        ix.fixbin.unaligned_funcs.len(),
        ix.vtables.len(),
        ix.jump_tables.len(),
        ix.imports.len(),
        ix.fixbin.import_func_count,
        ix.imports.len() as u32 - ix.fixbin.import_func_count,
        ix.init_funcs.len(),
        ix.strong_defs.len(),
        ix.lsda.len()
    )?;
    let no_src = ix.functions.values().filter(|f| f.source_path.is_empty()).count();
    writeln!(s, "funções sem SO (módulo por bloco contíguo + namespace): {no_src}")?;
    writeln!(
        s,
        "imagem: base {:#x} span {:#x}; faixa de imports em +{:#x}, {} slots de função + {} dlsym × {} B",
        ix.fixbin.image_base, ix.fixbin.image_span, ix.fixbin.import_region_offset, ix.fixbin.import_func_count, ix.fixbin.import_dlsym_slots, ix.fixbin.import_slot_size
    )?;
    s.push_str(&g.text);
    writeln!(s, "GATE Fase 1 (a,b,c): {}", pass(g.ok))?;
    let o = Outputs { ok: g.ok, sqlite_sha256, fixups_sha256, summary: s };
    std::fs::write(out.join("summary.txt"), format!("{}{}", o.summary, o.hash_lines()))?;
    Ok(o)
}

impl Outputs {
    pub fn hash_lines(&self) -> String {
        format!("sha256 symbols.sqlite = {}\nsha256 fixups.bin     = {}\n", self.sqlite_sha256, self.fixups_sha256)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fixups_bin::testutil;

    const BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";

    #[test]
    fn namespace_de_simbolos() {
        assert_eq!(top_namespace("__ZN2GB10cEcoBinSetC2Ev").as_deref(), Some("GB"));
        assert_eq!(top_namespace("__ZNK2GB10cEcoBinSet5WriteEPN2EA2IO7IStreamE").as_deref(), Some("GB"));
        assert_eq!(top_namespace("__ZThn8_N2GB8cEcoGameD1Ev").as_deref(), Some("GB"));
        assert_eq!(top_namespace("__ZThn568_N12_GLOBAL__N_113cEcoRulesNullD1Ev").as_deref(), Some("_GLOBAL__N_1"));
        assert_eq!(top_namespace("__ZTv0_n24_N2SP9cResourceD1Ev").as_deref(), Some("SP"));
        assert_eq!(top_namespace("__Z26GetUnitBoundingBoxInternalPKN2SP13cPropertyListE").as_deref(), Some("GetUnitBoundingBoxInternal"));
        assert_eq!(top_namespace("_main"), None);
        assert_eq!(namespace_module("__GLOBAL__sub_I_GBEcoMap.cpp"), Some("GlassBox/GBLib"));
        assert_eq!(namespace_module("__ZN5eastl6vectorIiEE"), None);
    }

    fn q(db: &Connection, sql: &str) -> i64 {
        db.query_row(sql, [], |r| r.get(0)).unwrap_or_else(|e| panic!("{sql}: {e}"))
    }

    /// Gates 1(a), 1(b), 1(c) e determinismo (duas execuções completas) contra o binário real.
    #[test]
    fn fase1_simcitysub() {
        let Ok(data) = std::fs::read(BIN) else {
            eprintln!("binário ausente, teste pulado");
            return;
        };
        let img = crate::macho::Image::parse(&data).unwrap();
        let st = crate::symtab::Symtab::parse(&img);
        let fx = crate::fixups::parse(&img).unwrap();
        let imps = crate::imports::Imports::build(&img, &st, &fx);
        let ov = crate::overrides::Overrides::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../overrides.toml"))).unwrap();
        let eh = crate::eh::parse(&img).unwrap();
        let cx = Ctx { img: &img, st: &st, fx: &fx, imps: &imps, ov: &ov, eh: &eh };
        let tmp = std::env::temp_dir().join(format!("sc-index-test-{}", std::process::id()));
        let (da, db_) = (tmp.join("a"), tmp.join("b"));
        let a = run(&cx, &da).unwrap();
        let b = run(&cx, &db_).unwrap();
        assert!(a.ok, "gate falhou:\n{}", a.summary);
        for gate in ["Gate 1(a)", "Gate 1(b)", "Gate 1(c)"] {
            assert!(a.summary.lines().any(|l| l.starts_with(gate) && l.ends_with("PASSOU")), "{gate}:\n{}", a.summary);
        }
        // (d) determinismo
        assert_eq!(a.sqlite_sha256, b.sqlite_sha256, "symbols.sqlite não determinístico");
        assert_eq!(a.fixups_sha256, b.fixups_sha256, "fixups.bin não determinístico");
        assert_eq!(std::fs::read(da.join("symbols.sqlite")).unwrap(), std::fs::read(db_.join("symbols.sqlite")).unwrap());
        assert_eq!(hex_sha256(&std::fs::read(da.join("fixups.bin")).unwrap()), a.fixups_sha256);

        // fixups.bin
        let raw = std::fs::read(da.join("fixups.bin")).unwrap();
        let f = FixBin::parse(&raw).unwrap();
        assert_eq!(
            (f.rebases.len(), f.binds.len(), f.lazy_binds.len(), f.weak_binds.len()),
            (EXPECTED_REBASES, EXPECTED_BINDS, EXPECTED_LAZY_BINDS, EXPECTED_WEAK_BINDS)
        );
        assert_eq!((f.image_base, f.image_span, f.import_region_offset), (0x1_0000_0000, 0x121_c000, 0x121_c000));
        assert!(f.rebases.windows(2).all(|p| p[0].offset < p[1].offset));
        assert!(f.unaligned_funcs.windows(2).all(|p| p[0] < p[1]));
        assert_eq!(f.unaligned_funcs.len(), 737);
        assert_eq!(f.init_funcs.len(), 374);
        assert_eq!(f.segments.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["__TEXT", "__DATA"]);
        let lo = f.import_region_offset as i64;
        let hi = lo + f.import_func_count as i64 * 16;
        for bd in f.binds.iter().chain(&f.lazy_binds) {
            let im = &f.imports[bd.import_id as usize];
            assert_eq!(im.is_data, bd.is_data);
            if !im.is_data {
                assert!(im.synth_offset >= lo && im.synth_offset < hi, "{} fora da faixa", im.symbol);
            }
        }
        // addend preservado (D3): __ZTVN10__cxxabiv117__class_type_infoE + 0x10
        assert!(f.binds.iter().any(|bd| f.imports[bd.import_id as usize].symbol == "__ZTVN10__cxxabiv117__class_type_infoE" && bd.addend == 0x10));
        if let Some(exe) = testutil::build_scfx_dump(&tmp.join("cpp")) {
            testutil::check_with_cpp(&exe, &da.join("fixups.bin"), &f);
        }

        // symbols.sqlite
        let db = Connection::open(da.join("symbols.sqlite")).unwrap();
        assert_eq!(q(&db, "PRAGMA page_size"), 4096);
        assert_eq!(q(&db, "SELECT count(*) FROM functions"), 128_474);
        assert_eq!(q(&db, "SELECT count(*) FROM functions WHERE is_aligned16 = 0"), 737);
        assert_eq!(q(&db, "SELECT count(*) FROM functions WHERE module IN ('', '?')"), 0);
        // biblioteca estática sem SO (§2.5): módulo pelo namespace
        let m: String = db.query_row("SELECT module FROM functions WHERE addr = 0x10039a5a0", [], |r| r.get(0)).unwrap();
        assert_eq!(m, "GlassBox/GBLib");
        assert_eq!(q(&db, "SELECT count(*) FROM vtables"), 1_994);
        assert_eq!(q(&db, "SELECT count(*) FROM vtable_slots WHERE target_kind = 'import' AND target_symbol = '___cxa_pure_virtual'"), 3_347);
        assert_eq!(q(&db, "SELECT count(*) FROM vtable_slots WHERE target_kind = 'func' AND target_addr NOT IN (SELECT addr FROM functions)"), 0);
        assert_eq!(q(&db, "SELECT count(*) FROM vtable_slots WHERE target_kind = 'import' AND target_symbol NOT IN (SELECT symbol FROM imports)"), 0);
        assert_eq!(q(&db, "SELECT count(*) FROM imports"), 889);
        assert_eq!(q(&db, "SELECT count(*) FROM imports WHERE kind = 'func'"), 803);
        assert_eq!(q(&db, "SELECT count(*) FROM imports WHERE kind = 'data' AND synth_offset = -1"), 86);
        assert_eq!(q(&db, "SELECT count(DISTINCT synth_offset) FROM imports WHERE kind = 'func'"), 803);
        assert_eq!(q(&db, "SELECT max(synth_offset) - min(synth_offset) FROM imports WHERE kind = 'func'"), 802 * 16);
        assert_eq!(q(&db, "SELECT count(*) FROM imports WHERE has_callback = 1"), 20);
        assert_eq!(q(&db, "SELECT count(*) FROM init_funcs"), 374);
        assert_eq!(q(&db, "SELECT count(*) FROM init_funcs WHERE addr NOT IN (SELECT addr FROM functions)"), 0);
        assert_eq!(q(&db, "SELECT count(*) FROM strong_defs"), 8);
        assert_eq!(q(&db, "SELECT count(*) FROM lsda_functions"), 7_958);
        assert_eq!(q(&db, "SELECT sum(call_site_count) FROM lsda_functions"), 40_218);
        assert_eq!(q(&db, "SELECT count(*) FROM jump_tables"), 777);
        assert_eq!(q(&db, "SELECT count(DISTINCT table_addr) FROM jump_tables"), 768);
        assert_eq!(q(&db, "SELECT count(*) FROM jump_table_targets"), q(&db, "SELECT sum(entries) FROM jump_tables"));
        assert_eq!(q(&db, "SELECT count(*) FROM jump_table_targets WHERE target_addr < 0x100001bd0 OR target_addr >= 0x100001bd0 + 0xdc1660"), 0);
        let meta = |k: &str| -> String { db.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0)).unwrap() };
        assert_eq!(meta("text_bytes_unassigned"), "0");
        assert_eq!(meta("fixups_bin_sha256"), a.fixups_sha256);
        assert_eq!((meta("rebases"), meta("binds"), meta("lazy_binds"), meta("weak_binds")), ("35070".into(), "3548".into(), "789".into(), "64".into()));
        assert_eq!(meta("image_base"), "0x100000000");
        drop(db);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
