//! Fase 0: auditoria (descida recursiva, ISA por módulo, classificação de jmp indireto).

use crate::cfg::{Code, FuncInfo, IjmpKind, NORETURN_IMPORTS};
use crate::fixups::Fixups;
use crate::imports::Imports;
use crate::macho::Image;
use crate::symtab::Symtab;
use anyhow::Result;
use iced_x86::{Instruction, OpKind};
use rayon::prelude::*;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

pub struct Ctx<'a> {
    pub img: &'a Image<'a>,
    pub st: &'a Symtab,
    pub fx: &'a Fixups,
    pub imps: &'a Imports,
    pub ov: &'a crate::overrides::Overrides,
    pub eh: &'a crate::eh::EhInfo,
}

/// Módulo a partir do caminho de fonte STABS.
pub fn module_of(src: &str) -> String {
    if let Some(i) = src.find("/Port/") {
        let rest = &src[i + 6..];
        let mut it = rest.split('/');
        let g = it.next().unwrap_or("?");
        let l = it.next().unwrap_or("?");
        return format!("{g}/{l}");
    }
    if src.contains("/Wwise/") {
        return "Wwise/SDK".into();
    }
    if src.contains("arclite") {
        return "Apple/arclite".into();
    }
    "?".into()
}

/// Grupo do plano: SC / GB / SP / libs.
pub fn group_of(module: &str) -> &'static str {
    match module.split('/').next().unwrap_or("") {
        "SimCity" => "SC",
        "GlassBox" => "GB",
        "Spark" => "SP",
        "UI_WebKit" => "SP",
        "Audio_Wwise" => "SP",
        _ => "lib",
    }
}

pub struct FuncMeta {
    pub name: String,
    pub module: String,
}

/// STABS `FUN` que cobre o endereço `e` (a de maior início ≤ `e`, se `e` cai dentro dela).
pub fn stab_covering(st: &Symtab, e: u64) -> Option<&crate::symtab::StabFun> {
    let idx = st.funs.partition_point(|f| f.addr <= e);
    if idx == 0 {
        return None;
    }
    let f = &st.funs[idx - 1];
    if e < f.addr + f.size.max(1) { Some(f) } else { None }
}

pub fn func_meta(st: &Symtab, entries: &BTreeSet<u64>) -> BTreeMap<u64, FuncMeta> {
    let mut out = BTreeMap::new();
    let syms: BTreeMap<u64, &str> = st
        .all
        .iter()
        .filter(|n| n.is_defined_sect() && n.n_sect == 1)
        .map(|n| (n.n_value, n.name.as_str()))
        .collect();
    for &e in entries {
        let sf = stab_covering(st, e);
        let name = syms
            .get(&e)
            .map(|s| s.to_string())
            .or_else(|| sf.filter(|f| f.addr == e).map(|f| f.name.clone()))
            .unwrap_or_else(|| format!("sub_{e:x}"));
        let module = sf.map(|f| module_of(&st.sources[f.source as usize])).unwrap_or_else(|| "?".into());
        out.insert(e, FuncMeta { name, module });
    }
    out
}

pub fn initial_entries(cx: &Ctx) -> BTreeSet<u64> {
    let text = cx.img.text();
    let mut e: BTreeSet<u64> = cx.img.function_starts().into_iter().collect();
    for f in &cx.st.funs {
        if text.contains(f.addr) {
            e.insert(f.addr);
        }
    }
    for r in &cx.fx.rebases {
        if let Some(v) = cx.img.u64_at(r.addr) {
            if text.contains(v) {
                e.insert(v);
            }
        }
    }
    e
}

pub fn explore_all<'a>(cx: &Ctx<'a>) -> (Code<'a>, BTreeMap<u64, FuncInfo>) {
    let text = cx.img.text().clone();
    let bytes = cx.img.section_bytes(&text);
    let dic = cx.img.data_in_code().into_iter().map(|(a, l, _)| (a, a + l as u64)).collect();
    let mut code = Code {
        img: cx.img,
        text,
        bytes,
        entries: initial_entries(cx),
        stubs: &cx.imps.stubs,
        slots: &cx.imps.slots,
        noreturn_local: BTreeSet::new(),
        dic,
        lea_targets: BTreeSet::new(),
        jt_overrides: cx.ov.jump_tables(),
        eh: &cx.eh.lsdas,
    };
    let mut round = 0;
    loop {
        round += 1;
        let entries: Vec<u64> = code.entries.iter().copied().collect();
        let res: Vec<FuncInfo> = entries.par_iter().map(|&e| code.explore(e)).collect();
        let funcs: BTreeMap<u64, FuncInfo> = res.into_iter().map(|f| (f.entry, f)).collect();
        // novos alvos de call que não eram entrada
        let mut new_entries = BTreeSet::new();
        for f in funcs.values() {
            for &(_, t) in &f.calls {
                if !code.entries.contains(&t) {
                    new_entries.insert(t);
                }
            }
        }
        // fixpoint de "retorna"
        let mut returns: BTreeMap<u64, bool> = funcs
            .iter()
            .map(|(&e, f)| {
                let r = f.has_ret
                    || f.tail_stub.iter().any(|(_, n)| !NORETURN_IMPORTS.contains(&n.as_str()))
                    || f.ijmps.iter().any(|j| {
                        matches!(j.kind, IjmpKind::TailCallReg(_) | IjmpKind::TailCallMem | IjmpKind::TailCallImport(_) | IjmpKind::Unknown(_))
                    });
                (e, r)
            })
            .collect();
        loop {
            let mut changed = false;
            for (e, f) in &funcs {
                if returns[e] {
                    continue;
                }
                if f.tail_direct.iter().any(|(_, t)| returns.get(t).copied().unwrap_or(true)) {
                    returns.insert(*e, true);
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let noret: BTreeSet<u64> = returns.iter().filter(|(_, r)| !**r).map(|(e, _)| *e).collect();
        eprintln!(
            "rodada {round}: {} funções, {} noreturn locais, {} entradas novas",
            funcs.len(),
            noret.len(),
            new_entries.len()
        );
        let leas: BTreeSet<u64> = funcs.values().flat_map(|f| f.lea_text.iter().map(|x| x.1)).collect();
        if noret == code.noreturn_local && new_entries.is_empty() && leas == code.lea_targets {
            return (code, funcs);
        }
        code.noreturn_local = noret;
        code.lea_targets = leas;
        code.entries.extend(new_entries);
        if round > 8 {
            eprintln!("aviso: fixpoint não convergiu em 8 rodadas");
            return (code, funcs);
        }
    }
}

fn operand_form(ins: &Instruction) -> String {
    let mut s = format!("{:?}", ins.code());
    for i in 0..ins.op_count() {
        if ins.op_kind(i) == OpKind::Memory {
            s.push_str("/m");
            break;
        }
    }
    s
}

/// Instruções únicas (código compartilhado conta uma vez): endereço → (dona de menor endereço, instrução).
pub fn unique_insns(funcs: &BTreeMap<u64, FuncInfo>) -> BTreeMap<u64, (u64, Instruction)> {
    let mut insn_owner: BTreeMap<u64, (u64, Instruction)> = BTreeMap::new();
    for f in funcs.values() {
        for (&a, i) in &f.insns {
            insn_owner.entry(a).or_insert((f.entry, *i));
        }
    }
    insn_owner
}

/// Atribuição dos bytes de `__text` (Gate 1(a)).
pub struct TextCoverage {
    pub size: u64,
    pub code: usize,
    pub table: usize,
    pub padding: usize,
    /// Bytes logo após chamada a import que não retorna.
    pub dead: usize,
    /// Faixas não atribuídas (início, tamanho).
    pub gaps: Vec<(u64, usize)>,
}

impl TextCoverage {
    pub fn unassigned(&self) -> usize {
        self.gaps.iter().map(|g| g.1).sum()
    }
}

pub fn text_coverage(cx: &Ctx, code: &Code, funcs: &BTreeMap<u64, FuncInfo>, insn_owner: &BTreeMap<u64, (u64, Instruction)>) -> TextCoverage {
    let text = cx.img.text();
    let mut covered = vec![0u8; text.size as usize]; // 0 nada, 1 código, 2 tabela
    for (&a, (_, i)) in insn_owner {
        let o = (a - text.addr) as usize;
        for b in &mut covered[o..o + i.len()] {
            *b = 1;
        }
    }
    for f in funcs.values() {
        for &(s, e) in &f.tables {
            if text.contains(s) {
                let o = (s - text.addr) as usize;
                let eo = ((e.min(text.end())) - text.addr) as usize;
                for b in &mut covered[o..eo] {
                    if *b == 0 {
                        *b = 2;
                    }
                }
            }
        }
    }
    let code_b = covered.iter().filter(|b| **b == 1).count();
    let tab_b = covered.iter().filter(|b| **b == 2).count();
    // bytes não cobertos: padding (nop/int3/zero) ou desconhecido
    let bytes = cx.img.section_bytes(text);
    let mut pad = 0usize;
    let mut dead = 0usize;
    let mut gaps: Vec<(u64, usize)> = vec![];
    let mut i = 0;
    while i < covered.len() {
        if covered[i] != 0 {
            i += 1;
            continue;
        }
        let s = i;
        while i < covered.len() && covered[i] == 0 {
            i += 1;
        }
        if is_padding(&bytes[s..i]) {
            pad += i - s;
        } else if after_noreturn_import(insn_owner, code, text.addr + s as u64) {
            dead += i - s;
        } else {
            gaps.push((text.addr + s as u64, i - s));
        }
    }
    TextCoverage { size: text.size, code: code_b, table: tab_b, padding: pad, dead, gaps }
}

/// Fase 0 completa; devolve `true` se o gate passou.
pub fn run(cx: &Ctx, out: &Path) -> Result<bool> {
    std::fs::create_dir_all(out)?;
    let (code, funcs) = explore_all(cx);
    let meta = func_meta(cx.st, &code.entries);
    let insn_owner = unique_insns(&funcs);
    let mut summary = String::new();
    let total_insn = insn_owner.len();
    writeln!(summary, "funções exploradas: {}", funcs.len())?;
    let ncs: usize = cx.eh.lsdas.values().map(|l| l.call_sites.len()).sum();
    let nlp: BTreeSet<u64> = cx.eh.lsdas.values().flat_map(|l| l.call_sites.iter().map(|c| c.landing_pad)).filter(|x| *x != 0).collect();
    writeln!(
        summary,
        "LSDA: {} funções ({} via __unwind_info, {} via __eh_frame), {ncs} call sites, {} landing pads",
        cx.eh.lsdas.len(),
        cx.eh.from_compact,
        cx.eh.from_dwarf,
        nlp.len()
    )?;
    writeln!(summary, "instruções (descida recursiva, únicas): {total_insn}")?;

    // ISA por forma e por grupo
    let groups = ["SC", "GB", "SP", "lib"];
    let mut forms: BTreeMap<String, [u64; 5]> = BTreeMap::new();
    let mut mnems: BTreeMap<String, u64> = BTreeMap::new();
    let mut group_insn = [0u64; 4];
    let mut x87 = vec![];
    for (&a, (owner, ins)) in &insn_owner {
        let g = group_of(&meta[owner].module);
        let gi = groups.iter().position(|x| *x == g).unwrap();
        group_insn[gi] += 1;
        let e = forms.entry(operand_form(ins)).or_default();
        e[gi] += 1;
        e[4] += 1;
        *mnems.entry(format!("{:?}", ins.mnemonic()).to_lowercase()).or_default() += 1;
        if is_x87(ins) {
            x87.push((a, *owner, format!("{ins}")));
        }
    }
    writeln!(summary, "instruções por grupo: SC={} GB={} SP={} lib={}", group_insn[0], group_insn[1], group_insn[2], group_insn[3])?;
    writeln!(summary, "mnemônicos únicos: {}  formas (Code+m) únicas: {}", mnems.len(), forms.len())?;
    let mut mv: Vec<(&String, &u64)> = mnems.iter().collect();
    mv.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    let mut acc = 0u64;
    let mut cov = vec![];
    for (k, (_, c)) in mv.iter().enumerate() {
        acc += **c;
        for (p, label) in [(0.90, "90"), (0.95, "95"), (0.99, "99"), (0.999, "99.9"), (1.0, "100")] {
            if (acc as f64) >= p * total_insn as f64 && !cov.iter().any(|(l, _)| *l == label) {
                cov.push((label, k + 1));
            }
        }
    }
    writeln!(summary, "cobertura por mnemônico: {cov:?}")?;
    let mut fv: Vec<(&String, &[u64; 5])> = forms.iter().collect();
    fv.sort_by(|a, b| b.1[4].cmp(&a.1[4]).then(a.0.cmp(b.0)));
    let mut acc = 0u64;
    let mut cov = vec![];
    for (k, (_, c)) in fv.iter().enumerate() {
        acc += c[4];
        for (p, label) in [(0.90, "90"), (0.95, "95"), (0.99, "99"), (0.999, "99.9"), (1.0, "100")] {
            if (acc as f64) >= p * total_insn as f64 && !cov.iter().any(|(l, _)| *l == label) {
                cov.push((label, k + 1));
            }
        }
    }
    writeln!(summary, "cobertura por forma: {cov:?}")?;
    let mut isa = String::from("forma\ttotal\tSC\tGB\tSP\tlib\n");
    for (k, c) in &fv {
        writeln!(isa, "{k}\t{}\t{}\t{}\t{}\t{}", c[4], c[0], c[1], c[2], c[3])?;
    }
    std::fs::write(out.join("isa_forms.tsv"), isa)?;
    let mut ms = String::from("mnemonico\ttotal\n");
    for (k, c) in &mv {
        writeln!(ms, "{k}\t{c}")?;
    }
    std::fs::write(out.join("isa_mnemonics.tsv"), ms)?;
    // extensões de ISA (CPUID) por grupo
    let mut feats: BTreeMap<String, [u64; 4]> = BTreeMap::new();
    let mut mmx_funcs: BTreeMap<u64, u64> = BTreeMap::new();
    for (owner, ins) in insn_owner.values() {
        let gi = groups.iter().position(|x| *x == group_of(&meta[owner].module)).unwrap();
        for f in ins.cpuid_features() {
            let k = format!("{f:?}");
            if k == "MMX" {
                *mmx_funcs.entry(*owner).or_default() += 1;
            }
            feats.entry(k).or_default()[gi] += 1;
        }
    }
    writeln!(summary, "extensões de ISA (instruções por grupo SC/GB/SP/lib):")?;
    for (k, c) in &feats {
        if k == "INTEL8086" || k == "INTEL386" || k == "X64" || k == "INTEL186" || k == "INTEL286" {
            continue;
        }
        writeln!(summary, "  {k:<10} {:>8} {:>8} {:>8} {:>8}", c[0], c[1], c[2], c[3])?;
    }
    let mut mmx_mods: BTreeMap<&str, usize> = BTreeMap::new();
    for o in mmx_funcs.keys() {
        *mmx_mods.entry(meta[o].module.as_str()).or_default() += 1;
    }
    writeln!(summary, "  MMX em {} funções, por módulo: {mmx_mods:?}", mmx_funcs.len())?;
    let icalls = insn_owner.values().filter(|(_, i)| i.flow_control() == iced_x86::FlowControl::IndirectCall).count();
    let dcalls = insn_owner.values().filter(|(_, i)| i.flow_control() == iced_x86::FlowControl::Call).count();
    writeln!(summary, "call direto: {dcalls}  call indireto: {icalls}")?;
    writeln!(summary, "x87: {} instruções", x87.len())?;
    let mut x87f: BTreeMap<String, usize> = BTreeMap::new();
    for (_, o, _) in &x87 {
        *x87f.entry(meta[o].name.clone()).or_default() += 1;
    }
    for (n, c) in &x87f {
        writeln!(summary, "  x87 {c} em {n}")?;
    }

    // jmp indireto
    let mut kinds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut ij = String::from("funcao\tnome\tsite\tclasse\tentradas\tlimite\tinstrucao\tdetalhe\n");
    let mut unknown = 0;
    let mut heur = 0;
    let mut bounds: BTreeMap<&str, usize> = BTreeMap::new();
    let mut tables: BTreeSet<u64> = BTreeSet::new();
    for f in funcs.values() {
        for j in &f.ijmps {
            let (k, n, h, det) = match &j.kind {
                IjmpKind::JumpTableRel { table, entries, bound } => {
                    tables.insert(*table);
                    ("jump_table_rel", *entries, *bound, format!("{table:#x}"))
                }
                IjmpKind::JumpTableAbs { table, entries, bound } => {
                    tables.insert(*table);
                    ("jump_table_abs", *entries, *bound, format!("{table:#x}"))
                }
                IjmpKind::TailCallReg(o) => ("tail_call_reg", 0, "", o.clone()),
                IjmpKind::TailCallMem => ("tail_call_mem", 0, "", String::new()),
                IjmpKind::TailCallImport(n) => ("tail_call_import", 0, "", n.clone()),
                IjmpKind::Unknown(r) => ("desconhecido", 0, "", r.clone()),
            };
            if k == "desconhecido" {
                unknown += 1;
            }
            if h == "heuristica" {
                heur += 1;
            }
            if !h.is_empty() {
                *bounds.entry(h).or_default() += 1;
            }
            *kinds.entry(k).or_default() += 1;
            writeln!(ij, "{:#x}\t{}\t{:#x}\t{k}\t{n}\t{h}\t{}\t{det}", f.entry, meta[&f.entry].name, j.addr, j.text)?;
        }
    }
    std::fs::write(out.join("ijmp.tsv"), ij)?;
    let total_ij: usize = kinds.values().sum();
    writeln!(summary, "jmp indireto: {total_ij} {kinds:?}")?;
    writeln!(summary, "  jump tables distintas: {}  limite por método: {bounds:?}  heurístico: {heur}", tables.len())?;
    let dic_tables = tables.iter().filter(|t| code.dic.iter().any(|(s, e)| **t >= *s && **t < *e)).count();
    writeln!(summary, "  tabelas dentro de LC_DATA_IN_CODE: {dic_tables}  fora: {}", tables.len() - dic_tables)?;
    let tail_direct: usize = funcs.values().map(|f| f.tail_direct.len()).sum();
    let tail_stub: usize = funcs.values().map(|f| f.tail_stub.len()).sum();
    writeln!(summary, "tail calls diretas: {tail_direct} (para stub: {tail_stub})")?;

    // anomalias
    let mut an = String::new();
    let mut an_kinds: BTreeMap<String, usize> = BTreeMap::new();
    for f in funcs.values() {
        for a in &f.anomalies {
            let k = a.split(" em ").next().unwrap_or(a).split(' ').take(3).collect::<Vec<_>>().join(" ");
            *an_kinds.entry(k).or_default() += 1;
            writeln!(an, "{:#x}\t{}\t{a}", f.entry, meta[&f.entry].name)?;
        }
    }
    std::fs::write(out.join("anomalies.tsv"), an)?;
    writeln!(summary, "anomalias: {an_kinds:?}")?;
    let ft: Vec<String> = funcs
        .values()
        .flat_map(|f| { let n = &meta[&f.entry].name; f.fallthrough.iter().map(move |(s, t)| format!("{n}@{s:#x}→{t:#x}")) })
        .collect();
    writeln!(summary, "fallthrough para outra entrada (tail call implícita): {}", ft.len())?;
    for x in &ft {
        writeln!(summary, "  {x}")?;
    }
    writeln!(summary, "noreturn locais: {}", code.noreturn_local.len())?;
    let mut nr = String::new();
    for e in &code.noreturn_local {
        writeln!(nr, "{e:#x}\t{}", meta[e].name)?;
    }
    std::fs::write(out.join("noreturn_local.tsv"), nr)?;

    // cobertura de bytes do __text
    let cov = text_coverage(cx, &code, &funcs, &insn_owner);
    let (text, code_b, tab_b, pad, dead, gaps) = (cx.img.text(), cov.code, cov.table, cov.padding, cov.dead, &cov.gaps);
    let gap_b = cov.unassigned();
    writeln!(
        summary,
        "__text {} B: código {code_b}, tabela {tab_b}, padding {pad}, morto após noreturn de import {dead}, não atribuído {gap_b} em {} faixas",
        text.size,
        gaps.len()
    )?;
    let mut gs = String::new();
    for (a, n) in gaps {
        let owner = code.entries.range(..=*a).next_back().copied().unwrap_or(0);
        let nm = meta.get(&owner).map(|m| m.name.as_str()).unwrap_or("?");
        writeln!(gs, "{a:#x}\t{n}\t{owner:#x}\t{nm}")?;
    }
    std::fs::write(out.join("text_gaps.tsv"), gs)?;

    let lists = crate::lists::run(cx, &code, &funcs, &meta, Some(out))?;
    let list_pending = lists.pending;
    summary.push_str(&lists.summary);
    let invalid = an_kinds.values().sum::<usize>();
    let ok = unknown == 0 && heur == 0 && invalid == 0 && list_pending == 0;
    writeln!(
        summary,
        "\nGATE Fase 0: jmp desconhecido = {unknown}, limite heurístico = {heur}, anomalias de decodificação = {invalid}, pendências nas listas = {list_pending} → {}",
        if ok { "PASSOU" } else { "FALHOU" }
    )?;
    print!("{summary}");
    std::fs::write(out.join("summary.txt"), &summary)?;
    Ok(ok)
}

/// O byte `a` vem logo depois de uma chamada a import que não retorna?
fn after_noreturn_import(insns: &BTreeMap<u64, (u64, Instruction)>, code: &Code, a: u64) -> bool {
    match insns.range(..a).next_back() {
        Some((_, (_, i))) if i.next_ip() == a && i.flow_control() == iced_x86::FlowControl::Call => {
            code.stubs.get(&i.near_branch_target()).is_some_and(|n| NORETURN_IMPORTS.contains(&n.as_str()))
        }
        _ => false,
    }
}

fn is_x87(ins: &Instruction) -> bool {
    use iced_x86::CpuidFeature as F;
    ins.cpuid_features().iter().any(|f| matches!(f, F::FPU | F::FPU287 | F::FPU387 | F::FPU387SL_ONLY) && format!("{:?}", ins.mnemonic()).starts_with('F'))
}

/// Padding: nops multibyte, int3, zeros.
pub fn is_padding(b: &[u8]) -> bool {
    use iced_x86::{Decoder, DecoderOptions, Mnemonic};
    if b.iter().all(|&x| x == 0 || x == 0xcc) {
        return true;
    }
    let mut d = Decoder::new(64, b, DecoderOptions::NONE);
    while d.can_decode() {
        let i = d.decode();
        if i.is_invalid() {
            return false;
        }
        if !matches!(i.mnemonic(), Mnemonic::Nop | Mnemonic::Int3 | Mnemonic::Ud2) && !(i.mnemonic() == Mnemonic::Xchg && i.len() <= 2) {
            // `66 90`/`xchg ax,ax` também é nop
            return false;
        }
    }
    true
}

#[cfg(test)]
mod tests {
    //! Regressão das regras do reconhecedor de `jmp` indireto contra o `SimCitysub` real.
    //! Cada caso é um site conferido à mão no disassembly. Pulados se o binário não existir.
    use super::*;
    use crate::cfg::IjmpKind;

    const BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";

    fn classify() -> Option<(BTreeMap<u64, IjmpKind>, BTreeSet<u64>)> {
        let data = std::fs::read(BIN).ok()?;
        let img = crate::macho::Image::parse(&data).unwrap();
        let st = Symtab::parse(&img);
        let fx = crate::fixups::parse(&img).unwrap();
        let imps = Imports::build(&img, &st, &fx);
        let ov = crate::overrides::Overrides::load(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../overrides.toml"))).unwrap();
        let eh = crate::eh::parse(&img).unwrap();
        let cx = Ctx { img: &img, st: &st, fx: &fx, imps: &imps, ov: &ov, eh: &eh };
        let (_, funcs) = explore_all(&cx);
        let ft = funcs.values().flat_map(|f| f.fallthrough.iter().map(|x| x.1)).collect();
        Some((funcs.values().flat_map(|f| f.ijmps.iter().map(|j| (j.addr, j.kind.clone()))).collect(), ft))
    }

    fn table(k: &IjmpKind) -> Option<(u32, &'static str)> {
        match k {
            IjmpKind::JumpTableRel { entries, bound, .. } | IjmpKind::JumpTableAbs { entries, bound, .. } => Some((*entries, bound)),
            _ => None,
        }
    }

    #[test]
    fn reconhecedor_de_jmp_indireto() {
        let Some((m, ft)) = classify() else {
            eprintln!("binário ausente, teste pulado");
            return;
        };
        let cases: &[(u64, u32, &str, &str)] = &[
            // cmp esi,5; ja; mov eax,ebx (cópia anterior ao cmp: mov ebx,esi)
            (0x10005ce95, 6, "cmp", "Swarm cDistributeEffect::SetIntParams"),
            // and ecx,3
            (0x1001fe560, 4, "and", "zlib inflate"),
            // cmp cl,4; ja; movzx ecx,cl
            (0x1004e5051, 5, "cmp", "SP::cJSONValue::asInt"),
            // sub esi,7; ja; índice via slot [rbp-0xa0]
            (0x10082806c, 8, "cmp", "SP::HandleAppInput (1)"),
            (0x100828917, 4, "cmp", "SP::HandleAppInput (2)"),
            // cmp r14w,0x38; ja; índice via slot [rbp-0x70] ← movzx eax,r14w
            (0x1004cf693, 57, "cmp", "SP::ReadVariant"),
            // and esi,0xf; cmp esi,5; ja; and rax,0xf
            (0x1005193b1, 6, "cmp", "CAkBankMgr::LoadSource"),
            // overrides.toml
            (0x100515faf, 4, "override", "CAkBankMgr::LoadBank"),
            // movzx de byte (opcode TrueType)
            (0x10026ccfe, 256, "movzx8", "FreeType TT_RunIns"),
        ];
        for &(site, n, how, what) in cases {
            let k = m.get(&site).unwrap_or_else(|| panic!("{what}: site {site:#x} não encontrado"));
            assert_eq!(table(k), Some((n, how)), "{what} @ {site:#x}: {k:?}");
        }
        // jmp [LPFDSPFuncTable + 8*rax] com pilha desmontada: tail call, não jump table
        assert_eq!(m.get(&0x10055fb73), Some(&IjmpKind::TailCallMem), "CAkSrcLpFilter::Execute");
        // arclite: jmp [rip+var] em __common com altura 0
        assert_eq!(m.get(&0x100dc03e6), Some(&IjmpKind::TailCallMem), "arclite object_getIndexedIvars");
        // só os rótulos de asm inline do VP6 caem em outra entrada por fallthrough
        let esperado: BTreeSet<u64> = [0x100473c82, 0x100473cea, 0x100474728, 0x1004747cb, 0x10047484a, 0x1004753e2].into();
        assert_eq!(ft, esperado);
        // gate
        assert!(m.values().all(|k| !matches!(k, IjmpKind::Unknown(_))), "há jmp desconhecido");
        assert!(m.values().all(|k| table(k).is_none_or(|(_, b)| b != "heuristica")), "há limite heurístico");
    }
}
