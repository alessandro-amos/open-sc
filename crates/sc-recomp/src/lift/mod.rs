//! Lifter `x86_64` → C++20 da Fase 2 (D2/D4/D5/D6).
//!
//! - [`program`]: bytes de `__text` do `SimCitysub`, funções, jump tables e imports do
//!   `symbols.sqlite`; [`stub_map`]: stubs/slots → import (`fixups.bin`);
//! - [`eh`]: LSDA (`__unwind_info` + `__gcc_except_tab`) resolvida por função (D7);
//! - [`cfg`]: CFG intra-função por descida recursiva (D4), com landing pads como raízes (D7);
//! - [`liveness`]: liveness das flags de status (D2);
//! - [`stack_safety`]: frame pointer provado + escape do frame (D5);
//! - [`operands`], [`ops_int`], [`ops_sse`], [`ops_mmx`], [`ops_x87`]: semântica por instrução;
//! - [`emit`]: função inteira (com `try`/`catch` por call site, D7, e `setjmp`/`longjmp`
//!   intrínsecos, D6) e instrução isolada; [`coverage`]: `lift-coverage`; [`eh_audit`]:
//!   `eh-audit`.

pub mod cfg;
pub mod compile;
pub mod coverage;
pub mod eh;
pub mod emit;
pub mod insn_tests;
pub mod liveness;
pub mod operands;
pub mod ops_int;
pub mod ops_mmx;
pub mod ops_sse;
pub mod ops_x87;
pub mod program;
pub mod stack_safety;
pub mod stub_map;

pub use emit::{LiftOptions, LiftedFn, lift_function, lift_isolated, render_table, render_unit};
pub use program::Program;

use anyhow::{Context, Result, bail};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};

/// Levanta `addrs` e, com `transitive`, todos os chamados diretos (exceto os de `skip`, ex.:
/// funções `manual`/`stub` do `overrides.toml`, que são definidas fora). Saída por endereço.
pub fn lift_many(prog: &Program, addrs: &[u64], transitive: bool, skip: &BTreeSet<u64>, opts: &LiftOptions) -> Result<Vec<LiftedFn>> {
    let mut done: BTreeMap<u64, LiftedFn> = BTreeMap::new();
    let mut queue: VecDeque<u64> = addrs.iter().copied().collect();
    for a in addrs {
        if !prog.is_entry(*a) {
            bail!("{a:#x} não é início de função em symbols.sqlite");
        }
        if skip.contains(a) {
            bail!("{a:#x} é `manual`/`stub` no overrides.toml (definição fora de src/recomp)");
        }
    }
    while let Some(a) = queue.pop_front() {
        if done.contains_key(&a) {
            continue;
        }
        let f = lift_function(prog, a, opts).with_context(|| format!("levantando {a:#x} ({})", prog.func_name(a)))?;
        if transitive {
            for &c in &f.callees {
                if !done.contains_key(&c) && !skip.contains(&c) {
                    queue.push_back(c);
                }
            }
        }
        done.insert(a, f);
    }
    Ok(done.into_values().collect())
}

/// Grava a saída: `out` terminado em `.cpp`/`.cc` → uma unidade; senão diretório com um
/// `sc_fn_<hex>.cpp` por função. Com `table` (só em unidade única), acrescenta a tabela auxiliar
/// [`render_table`]. Devolve os arquivos escritos.
pub fn write_output(prog: &Program, fns: &[LiftedFn], out: &Path, what: &str, table: Option<&str>) -> Result<Vec<PathBuf>> {
    let single = matches!(out.extension().and_then(|e| e.to_str()), Some("cpp" | "cc" | "cxx"));
    if single {
        if let Some(p) = out.parent()
            && !p.as_os_str().is_empty()
        {
            std::fs::create_dir_all(p)?;
        }
        let mut tu = render_unit(fns, what);
        if let Some(t) = table {
            tu.push_str(&render_table(fns, t, prog.image_base)?);
        }
        std::fs::write(out, tu)?;
        return Ok(vec![out.to_path_buf()]);
    }
    if table.is_some() {
        bail!("--table exige --out com um único .cpp");
    }
    std::fs::create_dir_all(out)?;
    let mut v = Vec::new();
    for f in fns {
        let p = out.join(format!("{}.cpp", f.symbol));
        std::fs::write(&p, render_unit(std::slice::from_ref(f), what))?;
        v.push(p);
    }
    Ok(v)
}

/// Grava `fns` (em ordem de endereço) em `out/unit_NNNNN.cpp`, `per_unit` funções por unidade
/// (`sc-recomp lift --split N`): compilação paralela de conferência de todas as funções.
pub fn write_units(fns: &[LiftedFn], out: &Path, per_unit: usize, what: &str) -> Result<Vec<PathBuf>> {
    if per_unit == 0 {
        bail!("--split 0");
    }
    std::fs::create_dir_all(out)?;
    let mut sorted: Vec<&LiftedFn> = fns.iter().collect();
    sorted.sort_by_key(|f| f.addr);
    let mut v = Vec::new();
    for (i, chunk) in sorted.chunks(per_unit).enumerate() {
        let p = out.join(format!("unit_{i:05}.cpp"));
        let owned: Vec<LiftedFn> = chunk.iter().map(|f| (*f).clone()).collect();
        std::fs::write(&p, render_unit(&owned, &format!("{what}, unidade {i}")))?;
        v.push(p);
    }
    Ok(v)
}

/// `fixups.bin` padrão: ao lado do `symbols.sqlite`.
pub fn default_fixups(db: &Path) -> PathBuf {
    db.parent().map(|p| p.join("fixups.bin")).unwrap_or_else(|| PathBuf::from("fixups.bin"))
}

/// Estatísticas de uma varredura de todas as funções (`sc-recomp lift-stats`).
#[derive(Debug, Clone, Default)]
pub struct ScanStats {
    pub functions: usize,
    pub lifted: usize,
    pub cfg_errors: Vec<String>,
    pub unsupported_fns: usize,
    pub unsupported_by_form: BTreeMap<String, usize>,
    pub insns: usize,
    pub relax_rsp: usize,
    pub fp_proven: usize,
    pub switches: usize,
    pub switch_by_index: usize,
}

/// Levanta (em memória, sem compilar) todas as funções que não são `skip`.
pub fn scan_all(prog: &Program, skip: &BTreeSet<u64>) -> ScanStats {
    let mut st = ScanStats::default();
    let opts = LiftOptions { allow_unsupported: true, ..Default::default() };
    for &a in prog.funcs.keys() {
        if skip.contains(&a) {
            continue;
        }
        st.functions += 1;
        let c = match cfg::build(prog, a) {
            Ok(c) => c,
            Err(e) => {
                st.cfg_errors.push(format!("{a:#x}: {e}"));
                continue;
            }
        };
        for (&site, f) in &c.flow {
            if *f == cfg::Flow::Switch {
                st.switches += 1;
                if emit::jump_table_selector(&c, site, prog.jump_tables[&site].absolute).is_some() {
                    st.switch_by_index += 1;
                }
            }
        }
        match emit::lift_cfg(prog, &c, &opts) {
            Ok(f) => {
                st.insns += f.insns;
                st.relax_rsp += f.safety.relax_rsp() as usize;
                st.fp_proven += f.safety.fp_proven as usize;
                if f.unsupported.is_empty() {
                    st.lifted += 1;
                } else {
                    st.unsupported_fns += 1;
                    for u in &f.unsupported {
                        let a: u64 = u64::from_str_radix(u.split(':').next().unwrap_or("0x0").trim_start_matches("0x"), 16).unwrap_or(0);
                        if let Some(ins) = c.insns.get(&a) {
                            *st.unsupported_by_form.entry(coverage::form_of(ins)).or_default() += 1;
                        }
                    }
                }
            }
            Err(e) => st.cfg_errors.push(format!("{a:#x}: {e}")),
        }
    }
    st
}

/// Auditoria de exceções (D7) e `setjmp`/`longjmp` (D6) sobre o binário inteiro
/// (`sc-recomp eh-audit`).
#[derive(Debug, Clone, Default)]
pub struct EhAudit {
    pub stats: eh::EhStats,
    /// Funções com LSDA levantadas sem erro (de `stats.functions`).
    pub lsda_lifted: usize,
    pub errors: Vec<String>,
    /// Landing pads presentes no CFG (soma por função) e quantos deles ficaram fora de `insns`.
    pub landing_pads_in_cfg: usize,
    pub landing_pads_missing: usize,
    /// `call` envolvidos em `try` (call site com landing pad) e, destes, os de cleanup puro.
    pub calls_in_try: usize,
    pub calls_in_try_cleanup_only: usize,
    /// `call` dentro de call site sem landing pad (a exceção atravessa o frame).
    pub calls_in_sites_without_lp: usize,
    /// Tail calls (`jmp` para função/stub/indireto) dentro de call site com landing pad.
    pub tail_calls_in_lp_ranges: Vec<(u64, u64)>,
    /// (função, nome, sites) de `call _setjmp` e de `longjmp` (call/jmp direto ou via slot).
    pub setjmp_funcs: Vec<(u64, String, usize)>,
    pub longjmp_funcs: Vec<(u64, String, usize)>,
    /// Leituras do slot `__got` de `_longjmp` (uso como valor).
    pub longjmp_value_uses: Vec<(u64, u64)>,
    /// Funções com LSDA e setjmp ao mesmo tempo.
    pub lsda_and_setjmp: Vec<u64>,
    /// Funções levantadas (LSDA ∪ setjmp ∪ longjmp), em ordem de endereço.
    pub lifted: Vec<LiftedFn>,
}

pub fn eh_audit(prog: &Program) -> EhAudit {
    use cfg::{Dest, Flow};
    let mut a = EhAudit::default();
    a.stats = eh::stats(&prog.eh);
    let is_set = |n: &str| emit::SETJMP_IMPORTS.contains(&n);
    let is_long = |n: &str| emit::LONGJMP_IMPORTS.contains(&n);
    let slot_sym = |ins: &iced_x86::Instruction| -> Option<&str> {
        if ins.is_ip_rel_memory_operand()
            && let Some(program::SlotTarget::Import(id)) = prog.slots.get(&ins.ip_rel_memory_address())
        {
            return prog.import(*id).map(|i| i.symbol.as_str());
        }
        None
    };
    let mut want: BTreeSet<u64> = prog.eh.keys().copied().collect();
    let mut setjmp_set = BTreeSet::new();
    for &f in prog.funcs.keys() {
        let Ok(c) = cfg::build(prog, f) else { continue };
        let (mut sj, mut lj) = (0usize, 0usize);
        for (&ia, fl) in &c.flow {
            let ins = &c.insns[&ia];
            match fl {
                Flow::Call { target: Dest::Stub(s), .. } | Flow::Jmp { target: Dest::Stub(s) } | Flow::Jcc { target: Dest::Stub(s), .. } => {
                    match prog.stub_import_symbol(*s) {
                        Some(n) if is_set(n) => sj += 1,
                        Some(n) if is_long(n) => lj += 1,
                        _ => {}
                    }
                }
                Flow::CallIndirect | Flow::JmpIndirect => {
                    if slot_sym(ins).is_some_and(is_long) {
                        lj += 1;
                    }
                }
                Flow::Next => {
                    if ins.op_count() == 2 && ins.op_kind(1) == iced_x86::OpKind::Memory && slot_sym(ins).is_some_and(is_long) {
                        a.longjmp_value_uses.push((f, ia));
                    }
                }
                _ => {}
            }
        }
        if sj > 0 {
            a.setjmp_funcs.push((f, prog.func_name(f).to_string(), sj));
            setjmp_set.insert(f);
            want.insert(f);
        }
        if lj > 0 {
            a.longjmp_funcs.push((f, prog.func_name(f).to_string(), lj));
            want.insert(f);
        }
    }
    a.lsda_and_setjmp = setjmp_set.iter().copied().filter(|f| prog.eh.contains_key(f)).collect();
    let opts = LiftOptions::default();
    for &f in &want {
        let c = match cfg::build(prog, f) {
            Ok(c) => c,
            Err(e) => {
                a.errors.push(format!("{f:#x} ({}): {e}", prog.func_name(f)));
                continue;
            }
        };
        if let Some(fe) = prog.eh.get(&f) {
            a.landing_pads_in_cfg += c.landing_pads.len();
            a.landing_pads_missing += c.landing_pads.iter().filter(|lp| !c.insns.contains_key(lp)).count();
            for (&ia, fl) in &c.flow {
                let ins = &c.insns[&ia];
                let tail = matches!(fl, Flow::Jmp { target: Dest::Func(_) | Dest::Stub(_) } | Flow::JmpIndirect);
                let call = matches!(fl, Flow::Call { .. } | Flow::CallIndirect);
                let cs = fe.call_site_for(ins.next_ip());
                if tail && cs.is_some_and(|cs| cs.landing_pad != 0) {
                    a.tail_calls_in_lp_ranges.push((f, ia));
                }
                if call && cs.is_some_and(|cs| cs.landing_pad == 0) {
                    a.calls_in_sites_without_lp += 1;
                }
            }
            a.calls_in_try += c.eh_calls.len();
            a.calls_in_try_cleanup_only += c.eh_calls.values().filter(|e| e.action == 0).count();
        }
        match emit::lift_cfg(prog, &c, &opts) {
            Ok(l) => {
                if prog.eh.contains_key(&f) {
                    a.lsda_lifted += 1;
                }
                a.lifted.push(l);
            }
            Err(e) => a.errors.push(format!("{f:#x} ({}): {e:#}", prog.func_name(f))),
        }
    }
    a
}
