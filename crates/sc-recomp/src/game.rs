//! `sc-recomp emit` (Fase 3): a árvore `src/recomp/` com o jogo inteiro levantado.
//!
//! Mesma estrutura de arquivos do `skeleton` ([`emit::group_sources`]: um `.cpp` por `.cpp`
//! original, mais `dispatch_table.cpp`, `oracle_overrides.cpp` e `sources.cmake`), mas cada
//! função vem de [`lift_function`] (D2/D4/D5/D6/D7):
//! - `mode = "manual"`: nenhuma definição (vem de `src/manual/`); só declarada onde é chamada;
//! - `mode = "stub"`: corpo neutro `ctx->rax = 0; ctx->rsp += 8;` ([`verify::emit_stub_line`]);
//! - o resto: o código `x86_64` levantado.
//!
//! Cada fonte inclui `sc_lift_rt.h` e declara, em ordem de endereço, as funções definidas nele e
//! todas as chamadas diretamente por ele.
//!
//! Determinismo (D1): o levantamento por função e a montagem por arquivo rodam em `jobs` threads
//! ([`par::map`]), mas cada resultado depende só da sua entrada e é recolocado na ordem de
//! endereço / caminho; a árvore (e o `tree_sha256`) é a mesma para qualquer `jobs`.

use crate::annotate::{self, AnnStats, Annotations};
use crate::emit::{self, Tool, c_string, fn_symbol};
use crate::layout::{FileLayout, LayoutStats};
use crate::names;
use crate::lift::{LiftOptions, LiftedFn, Program, lift_function};
use crate::split::{self, SplitStats};
use crate::typed::{self, Offsets, TypedCtx, TypedStats};
use crate::model::{Func, Input};
use crate::overrides::{Mode, Overrides};
use crate::{par, verify};
use anyhow::{Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Flags de compilação do código gerado (mesmas do runtime, D2), citadas no cabeçalho.
pub const CXXFLAGS_LINE: &str =
    "-std=c++20 -O2 -fno-strict-aliasing -fwrapv -ffp-contract=off -DSC_TSO=1 -Wall -Wextra -Wpedantic -Werror -I runtime/include";

#[derive(Debug, Clone)]
pub struct EmitOptions {
    pub jobs: usize,
    pub lift: LiftOptions,
    /// Fase 5 (Passo 5.1): comentários de `vcall_annotations.json` + `classes.json`
    /// ([`annotate`]); só comentários, conferido por função com [`annotate::strip`].
    pub annotate: Option<Arc<Annotations>>,
    /// Fase 5 (Passo 5.2): `emit --typed` — C++ estruturado ([`typed`]), com fallback clássico
    /// por função. `None` → emissor clássico (saída byte a byte igual à de antes).
    pub typed: Option<Arc<TypedCtx>>,
    /// Fase 5 (Passo 5.3): `emit --split-by-class` — métodos de classe nomeada em
    /// `<Modulo>/<Classe>.cpp` ([`split`]); o resto como sem a opção.
    pub split_by_class: bool,
    /// `emit --file-layout metadata/file_layout.toml` ([`layout`]): caminho reconstruído para as
    /// funções sem `source_path` (em vez de `<module>/_no_source.cpp`).
    pub file_layout: Option<Arc<FileLayout>>,
    /// `--prune-unreachable <TSV>`: conjunto de endereços inalcançáveis (gerado por
    /// `sc-analyze reachability`) que viram stubs `__builtin_trap()` em vez de código levantado.
    pub prune_unreachable: Option<Arc<BTreeSet<u64>>>,
}

impl Default for EmitOptions {
    fn default() -> Self {
        EmitOptions {
            jobs: par::default_jobs(),
            lift: LiftOptions::default(),
            annotate: None,
            typed: None,
            split_by_class: false,
            file_layout: None,
            prune_unreachable: None,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmitStats {
    pub functions: usize,
    pub lifted: usize,
    pub pruned: usize,
    pub stub: usize,
    pub manual: usize,
    /// `.cpp` de funções / todos os `.cpp`.
    pub source_files: usize,
    pub cpp_files: usize,
    pub insns: usize,
    pub blocks: usize,
    /// D5: funções com acessos a `[rsp]` relaxados.
    pub relax_rsp: usize,
    /// D7: funções levantadas com LSDA, de `lsda_total` (as demais são `manual`/`stub`).
    pub eh_fns: usize,
    pub lsda_total: usize,
    pub eh_calls: usize,
    /// D6: funções (e sites) com `setjmp`/`longjmp` intrínsecos.
    pub setjmp_fns: usize,
    pub setjmp_sites: usize,
    pub longjmp_fns: usize,
    pub longjmp_sites: usize,
    /// Instruções como `sc_trap_unsupported` (só com `allow_unsupported`).
    pub unsupported: usize,
    /// Fase 5: `call` indiretos instrumentados com `sc_trace_vcall*` (`--trace-vcall`).
    pub vcall_traces: usize,
    pub text_table_len: u64,
    pub aligned: usize,
    pub unaligned: usize,
    /// Bytes de todos os arquivos gerados.
    pub bytes: usize,
    /// Fase 5: anotações inseridas (`--annotate`/`--classes`).
    pub ann: AnnStats,
    /// Fase 5 (Passo 5.2): estatísticas do `--typed` e motivos de fallback (motivo → (funções, exemplo)).
    pub typed: TypedStats,
    pub typed_fallback: BTreeMap<String, (usize, u64)>,
    /// Fase 5 (Passo 5.2b): motivos de a função estruturada não sair em `--native-sig`.
    pub native_fallback: BTreeMap<String, (usize, u64)>,
    /// Fase 5 (Passo 5.2b): prova global (call sites e registradores lidos depois do retorno).
    pub native_global: Option<(usize, usize, [usize; 16], u16, usize, usize, usize)>,
    /// Fase 5 (Passo 5.3): contagens do `--split-by-class`.
    pub split: Option<SplitStats>,
    /// `--file-layout`: funções sem `SO` resolvidas por faixa/classe.
    pub layout: Option<LayoutStats>,
    /// `--annotate`/`--typed`: declarações `extern "C"` com o nome legível no comentário.
    pub named_decls: usize,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Timings {
    pub lift: Duration,
    pub render: Duration,
    pub verify: Duration,
}

pub struct EmitGenerated {
    /// Caminho relativo (`/`) → conteúdo. Não inclui `tree_sha256.txt`.
    pub files: BTreeMap<String, String>,
    pub stats: EmitStats,
    pub report: verify::Report,
    pub timings: Timings,
}

/// `symbols.sqlite` (gerador) e `Program` (lifter) precisam descrever o mesmo binário.
pub fn check_program(inp: &Input, prog: &Program) -> Result<()> {
    ensure!(
        inp.meta.image_base == prog.image_base,
        "image_base: symbols.sqlite {:#x} ≠ programa {:#x}",
        inp.meta.image_base,
        prog.image_base
    );
    let mut bad = Vec::new();
    for (a, f) in &inp.funcs {
        match prog.funcs.get(a) {
            None => bad.push(format!("{a:#x}: função ausente do programa")),
            Some(p) if p.name != f.name => bad.push(format!("{a:#x}: nome {:?} ≠ {:?}", p.name, f.name)),
            Some(_) => {}
        }
    }
    for a in prog.funcs.keys() {
        if !inp.funcs.contains_key(a) {
            bad.push(format!("{a:#x}: função do programa ausente de symbols.sqlite"));
        }
    }
    if !bad.is_empty() {
        bad.truncate(20);
        bail!("symbols.sqlite e programa divergem:\n  {}", bad.join("\n  "));
    }
    Ok(())
}

/// Máximo de caracteres do nome legível no comentário de uma declaração `extern "C"`.
const DECL_NAME_MAX: usize = 160;

/// Nomes de um `.cpp`: legíveis das declarações (`--annotate`/`--typed`) e notas do
/// `--file-layout` para o cabeçalho `// Origem:`.
#[derive(Clone, Copy)]
struct SourceNames<'a> {
    decl: Option<&'a BTreeMap<u64, String>>,
    no_so: &'a [String],
}

/// Um `.cpp` de funções da árvore do `emit`.
fn render_source(
    funcs: &[&Func],
    ovs: &Overrides,
    lifted: &BTreeMap<u64, &LiftedFn>,
    pruned: Option<&BTreeSet<u64>>,
    jt: &BTreeMap<u64, u32>,
    trace_vcall: bool,
    typed: Option<(&BTreeMap<u64, Offsets>, &BTreeMap<u64, String>)>,
    names: &SourceNames,
) -> String {
    let SourceNames { decl: decl_names, no_so } = *names;
    let mode = |a: u64| ovs.get(&a).map(|o| o.mode);
    let is_pruned = |a: u64| pruned.is_some_and(|p| p.contains(&a)) && !ovs.contains_key(&a);
    let n_manual = funcs.iter().filter(|f| mode(f.addr) == Some(Mode::Manual)).count();
    let n_stub = funcs.iter().filter(|f| mode(f.addr) == Some(Mode::Stub)).count();
    let n_pruned = funcs.iter().filter(|f| is_pruned(f.addr)).count();
    let n_lifted = funcs.len() - n_manual - n_stub - n_pruned;

    // Declarações: definidas aqui ∪ chamadas diretamente daqui, em ordem de endereço (D1).
    let defined: BTreeSet<u64> =
        funcs.iter().map(|f| f.addr).filter(|a| mode(*a) != Some(Mode::Manual)).collect();
    let mut decls = defined.clone();
    for f in funcs {
        if let Some(l) = lifted.get(&f.addr) {
            decls.extend(l.callees.iter().copied());
        }
    }
    let manual_decl = decls.iter().filter(|a| mode(**a) == Some(Mode::Manual)).count();
    let code_len: usize = funcs.iter().filter_map(|f| lifted.get(&f.addr)).map(|l| l.code.len() + 128).sum();

    let mut o = String::with_capacity(code_len + decls.len() * 48 + 1024);
    emit::banner(&mut o, Tool::Emit, "Codigo levantado (x86_64 -> C++20): uma funcao C++ por funcao original, em ordem de endereco.");
    let _ = writeln!(o, "// Compilar com: {CXXFLAGS_LINE} (nunca -ffast-math).");
    let summary_counts = if n_pruned > 0 {
        format!("levantadas: {n_lifted}, podadas: {n_pruned}, stub: {n_stub}, manual em src/manual: {n_manual}")
    } else {
        format!("levantadas: {n_lifted}, stub: {n_stub}, manual em src/manual: {n_manual}")
    };
    emit::origin_header_ex(&mut o, funcs, &summary_counts, no_so);
    o.push_str("#include \"sc_lift_rt.h\"\n");
    if let Some((offs, _)) = typed {
        o.push_str("#include \"sc_typed_rt.h\"\n\n");
        let mut all = Offsets::new();
        for f in funcs {
            if let Some(x) = offs.get(&f.addr) {
                typed::merge_offsets(&mut all, x);
            }
        }
        typed::render_offsets(&mut o, &all);
    } else {
        o.push('\n');
    }
    if trace_vcall {
        o.push_str("#ifdef SC_TRACE_VCALL\n#include \"sc_vptr_trace.h\"\n#endif\n\n");
    }
    let _ = writeln!(
        o,
        "// Declaracoes (ordem de endereco): {} definidas aqui, {} de outras unidades ({manual_decl} manual).",
        defined.len(),
        decls.len() - defined.len()
    );
    for &a in &decls {
        let _ = write!(o, "extern \"C\" void {}(CpuCtx *ctx);", fn_symbol(a));
        // `--annotate`/`--typed`: nome legível (demangled) no comentário; sem eles, como antes.
        let name = decl_names.and_then(|n| n.get(&a)).filter(|n| !n.is_empty());
        match name {
            Some(n) if mode(a) == Some(Mode::Manual) => {
                let _ = write!(o, " // manual (src/manual): {}", names::comment_text(n, DECL_NAME_MAX));
            }
            Some(n) if !defined.contains(&a) => {
                let _ = write!(o, " // {}", names::comment_text(n, DECL_NAME_MAX));
            }
            Some(n) => {
                let _ = write!(o, " // aqui: {}", names::comment_text(names::short(n), DECL_NAME_MAX));
            }
            None if mode(a) == Some(Mode::Manual) => o.push_str(" // manual (src/manual)"),
            None if !defined.contains(&a) => o.push_str(" // outra unidade"),
            None => {}
        }
        o.push('\n');
    }
    for f in funcs {
        emit::func_comment(&mut o, f, jt.get(&f.addr).copied().unwrap_or(0));
        let sym = fn_symbol(f.addr);
        match ovs.get(&f.addr) {
            Some(ov) if ov.mode == Mode::Manual => {
                let _ = writeln!(o, "// override manual: definicao de {sym} em src/manual/ ({})", c_string(&ov.reason));
            }
            Some(ov) => {
                let _ = writeln!(o, "// override stub: {}", c_string(&ov.reason));
                o.push_str(&verify::emit_stub_line(f.addr));
                o.push('\n');
            }
            None if is_pruned(f.addr) => {
                let _ = writeln!(o, "// podada (--prune-unreachable): inalcançável no grafo de chamadas");
                let _ = writeln!(o, "extern \"C\" void {sym}(CpuCtx *ctx) {{\n    (void)ctx;\n    __builtin_trap();\n}}\n");
            }
            None => match typed.and_then(|t| t.1.get(&f.addr)) {
                // `--typed`: função que caiu no emissor clássico, byte a byte; fora do clang-format
                Some(why) => {
                    let _ = writeln!(o, "// emissor clássico (fallback do --typed: {}), fora do clang-format:", annotate::clean(why));
                    o.push_str("// clang-format off\n");
                    o.push_str(&lifted[&f.addr].code);
                    o.push_str("// clang-format on\n");
                }
                None => o.push_str(&lifted[&f.addr].code),
            },
        }
    }
    o
}

/// Notas (`// Origem:`) das regras do `--file-layout` que puseram funções sem `SO` neste arquivo.
fn no_so_notes(funcs: &[&Func], fl: Option<&FileLayout>, readable: &BTreeMap<u64, String>) -> Vec<String> {
    let Some(l) = fl else { return Vec::new() };
    let mut v: Vec<String> = Vec::new();
    for f in funcs.iter().filter(|f| f.source_path.is_empty()) {
        if let Some(r) = l.resolve(f, readable.get(&f.addr).map(String::as_str)) {
            let n = r.note();
            if !v.contains(&n) {
                v.push(n);
            }
        }
    }
    v
}

/// Gera em memória a árvore do `emit` e a verifica ([`verify::verify_emit`]).
pub fn generate(inp: &Input, prog: &Program, ovs: &Overrides, opts: &EmitOptions) -> Result<EmitGenerated> {
    emit::check_input(inp)?;
    for a in ovs.keys() {
        ensure!(inp.funcs.contains_key(a), "override {a:#x} não existe em functions");
    }
    check_program(inp, prog)?;
    let jobs = opts.jobs.max(1);

    // Nomes legíveis (c++filt): comentários das declarações (`--annotate`/`--typed`) e
    // `[[class_file]]` do `--file-layout`. Sem nenhuma dessas opções, nada muda.
    let want_decl_names = opts.annotate.is_some() || opts.typed.is_some();
    let readable: BTreeMap<u64, String> = if want_decl_names || opts.file_layout.is_some() {
        let dm = names::demangle_all(inp.funcs.values().map(|f| f.name.as_str()))?;
        inp.funcs.values().map(|f| (f.addr, names::readable(&f.name, dm.get(&f.name).map(String::as_str)))).collect()
    } else {
        BTreeMap::new()
    };
    let layout_st = match &opts.file_layout {
        Some(l) => Some(l.check(&inp.funcs, &|a| readable.get(&a).cloned())?),
        None => None,
    };

    // 1. Levanta todas as funções que não são override nem podadas, em paralelo (resultado por endereço).
    let t0 = Instant::now();
    let pruned_set = opts.prune_unreachable.as_deref();
    let mut n_pruned_total = 0usize;
    let todo: Vec<u64> = inp
        .funcs
        .keys()
        .copied()
        .filter(|a| {
            if ovs.contains_key(a) {
                return false;
            }
            if pruned_set.is_some_and(|p| p.contains(a)) {
                n_pruned_total += 1;
                return false;
            }
            true
        })
        .collect();
    // Passo 5.2b: prova global (`--native-sig`) antes do levantamento.
    let mut native_global = None;
    let tcx_native: Option<Arc<TypedCtx>> = match &opts.typed {
        Some(t) if t.native_sig && t.native.is_none() => {
            // N3: a fronteira (código original das funções override + `sc_fn_<hex>` citados fora do
            // conjunto provado) devolve todos os caller-saved; CFG com erro na prova é fatal
            let manual: Vec<u64> = ovs.keys().copied().collect();
            let g = typed::native::NativeGlobal::compute(prog, &todo, opts.annotate.as_deref(), jobs).with_boundary(prog, &manual, &t.ffi_boundary, jobs);
            ensure!(g.cfg_errors == 0, "--native-sig: {} CFG(s) com erro na prova global de retorno (N3: chamadores perdidos)", g.cfg_errors);
            native_global = Some((g.sites, g.sites_beyond_rax, g.per_reg, g.ind, g.cfg_errors, g.taken.as_ref().map_or(0, |t| t.len()), g.boundary.len()));
            let mut t2 = (**t).clone();
            t2.native = Some(Arc::new(g));
            Some(Arc::new(t2))
        }
        Some(t) => Some(t.clone()),
        None => None,
    };
    type Lifted = (LiftedFn, AnnStats, Option<(TypedStats, Option<String>, Offsets, Option<String>)>);
    let results = par::map(&todo, jobs, |&a| -> Result<Lifted> {
        let (mut f, typed_info) = match &tcx_native {
            Some(tcx) => {
                let t = typed::lift_function_typed(prog, a, &opts.lift, tcx)?;
                (t.lifted, Some((t.stats, t.fallback, t.offsets, t.native_fallback)))
            }
            None => (lift_function(prog, a, &opts.lift)?, None),
        };
        // `--typed`: funções estruturadas já trazem nomes de chamados/campos; as anotações por
        // instrução (formato clássico) só valem para as que caíram no emissor clássico.
        let classic = typed_info.as_ref().is_none_or(|t| t.1.is_some());
        let st = match &opts.annotate {
            Some(ann) if classic => annotate::annotate_lifted(prog, &mut f, ann, inp.funcs.get(&a).map(|x| x.module.as_str()))?,
            _ => AnnStats::default(),
        };
        Ok((f, st, typed_info))
    });
    let mut errors = Vec::new();
    let mut fns: Vec<LiftedFn> = Vec::with_capacity(results.len());
    let mut ann_st = AnnStats::default();
    let mut typed_st = TypedStats::default();
    let mut typed_fb: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    let mut offsets: BTreeMap<u64, Offsets> = BTreeMap::new();
    let mut fb_fns: BTreeMap<u64, String> = BTreeMap::new();
    let mut native_fb: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for (a, r) in todo.iter().zip(results) {
        match r {
            Ok((f, s, t)) => {
                ann_st.add(&s);
                if let Some((ts, fb, offs, nfb)) = t {
                    typed_st.add(&ts);
                    if let Some(why) = nfb {
                        native_fb.entry(typed::reason_key(&why)).or_insert((0, *a)).0 += 1;
                    }
                    if let Some(why) = fb {
                        typed_fb.entry(typed::reason_key(&why)).or_insert((0, *a)).0 += 1;
                        fb_fns.insert(*a, typed::reason_key(&why));
                    }
                    if !offs.is_empty() {
                        offsets.insert(*a, offs);
                    }
                }
                fns.push(f);
            }
            Err(e) => errors.push(format!("{a:#x} ({}): {e:#}", prog.func_name(*a))),
        }
    }
    if !errors.is_empty() {
        let n = errors.len();
        errors.truncate(30);
        bail!("emit: {n} funções não levantaram:\n  {}", errors.join("\n  "));
    }
    let lift_t = t0.elapsed();

    // 2. Um `.cpp` por arquivo original (em paralelo; recolocado por caminho).
    let t1 = Instant::now();
    let by_addr: BTreeMap<u64, &LiftedFn> = fns.iter().map(|f| (f.addr, f)).collect();
    let jt = inp.jump_tables_per_func();
    let fl = opts.file_layout.as_deref();
    let (groups, split_st) = if opts.split_by_class {
        let (g, s) = split::group_sources_by_class_with(inp, opts.annotate.as_deref(), fl, &readable);
        (g, Some(s))
    } else {
        (emit::group_sources_with(inp, fl, &readable), None)
    };
    let groups: Vec<(String, Vec<&Func>)> = groups.into_iter().collect();
    let decl_names = want_decl_names.then_some(&readable);
    let rendered = par::map(&groups, jobs, |(_, funcs)| {
        let no_so = no_so_notes(funcs, fl, &readable);
        render_source(funcs, ovs, &by_addr, pruned_set, &jt, opts.lift.trace_vcall, opts.typed.as_ref().map(|_| (&offsets, &fb_fns)), &SourceNames { decl: decl_names, no_so: &no_so })
    });
    let mut files: BTreeMap<String, String> = BTreeMap::new();
    for ((path, _), text) in groups.iter().zip(rendered) {
        files.insert(path.clone(), text);
    }
    let t = emit::add_tables(&mut files, inp, ovs, Tool::Emit)?;
    let render_t = t1.elapsed();

    let mut st = EmitStats {
        functions: inp.funcs.len(),
        lifted: fns.len(),
        pruned: n_pruned_total,
        stub: ovs.values().filter(|o| o.mode == Mode::Stub).count(),
        manual: ovs.values().filter(|o| o.mode == Mode::Manual).count(),
        source_files: groups.len(),
        cpp_files: t.cpp_files,
        lsda_total: prog.eh.len(),
        text_table_len: t.text_table_len,
        aligned: t.aligned,
        unaligned: t.unaligned,
        bytes: files.values().map(|c| c.len()).sum(),
        ann: ann_st,
        typed: typed_st,
        typed_fallback: typed_fb,
        native_fallback: native_fb,
        native_global,
        split: split_st,
        layout: layout_st,
        ..EmitStats::default()
    };
    if want_decl_names {
        st.named_decls = files.values().flat_map(|t| t.lines()).filter(|l| l.starts_with("extern \"C\" void sc_fn_") && l.contains("(CpuCtx *ctx); // ")).count();
    }
    for f in &fns {
        st.insns += f.insns;
        st.blocks += f.blocks;
        st.relax_rsp += f.safety.relax_rsp() as usize;
        st.eh_fns += prog.eh.contains_key(&f.addr) as usize;
        st.eh_calls += f.eh_calls;
        st.setjmp_fns += (f.setjmp_sites > 0) as usize;
        st.setjmp_sites += f.setjmp_sites;
        st.longjmp_fns += (f.longjmp_sites > 0) as usize;
        st.longjmp_sites += f.longjmp_sites;
        st.unsupported += f.unsupported.len();
        st.vcall_traces += f.vcall_traces;
    }
    drop(by_addr);
    drop(fns);

    // 3. Verificação independente do texto gerado.
    let t2 = Instant::now();
    let report = verify::verify_emit(&files, inp, ovs)?;
    ensure!(report.lifted == st.lifted + st.pruned && report.stub == st.stub, "contagens da verificação ≠ do gerador");
    let timings = Timings { lift: lift_t, render: render_t, verify: t2.elapsed() };
    Ok(EmitGenerated { files, stats: st, report, timings })
}
