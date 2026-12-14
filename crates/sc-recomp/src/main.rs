use anyhow::{Context, Result, bail};
use sc_recomp::lift::{self, LiftOptions};
use std::collections::BTreeSet;
use std::path::PathBuf;

const DEFAULT_BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";

fn usage() -> ! {
    eprintln!(
        "uso:\n  sc-recomp skeleton [--db out/phase1/symbols.sqlite] [--overrides overrides.toml] [--out src/recomp]\n\
         \x20 sc-recomp emit [--bin CAMINHO] [--db out/phase1/symbols.sqlite] [--fixups out/phase1/fixups.bin]\n\
         \x20                [--overrides overrides.toml] [--out src/recomp] [--jobs N] [--allow-unsupported]\n\
         \x20                [--trace-vcall] [--annotate vcall_annotations.json] [--classes classes.json]\n\
         \x20                [--renames metadata/renames.toml] [--typed [--typed-range LO:HI] [--native-sig [--local-renames metadata/local_renames.toml]]] [--split-by-class]\n\
         \x20                [--file-layout metadata/file_layout.toml] [--prune-unreachable functions_reachability.tsv]\n\
         \x20 sc-recomp lift [--bin CAMINHO] [--db out/phase1/symbols.sqlite] [--fixups <db>/fixups.bin]\n\
         \x20                [--overrides overrides.toml] --addrs 0x...,0x... [--transitive] [--all-flags]\n\
         \x20                [--table NOME] [--no-stack-relax] [--allow-unsupported] --out ARQUIVO.cpp|DIR\n\
         \x20                [--trace-vcall] [--annotate vcall_annotations.json] [--classes classes.json]\n\
         \x20                [--renames metadata/renames.toml]\n\
         \x20 sc-recomp lift-coverage [--bin CAMINHO] [--db out/phase1/symbols.sqlite] [--fixups <db>/fixups.bin]\n\
         \x20                [--forms out/phase0/isa_forms.tsv] [--out-dir out/phase2/lift-coverage]\n\
         \x20                [--clang clang++] [--include runtime/include] [--no-compile] [--all-forms]\n\
         \x20 sc-recomp lift-stats [--bin CAMINHO] [--db ...] [--fixups ...] [--overrides overrides.toml]\n\
         \x20 sc-recomp emit-insn-tests [--out out/phase2] [--forms out/phase0/isa_forms.tsv] [--vectors 10000]\n\
         \x20                [--bin CAMINHO] [--db ...] [--fixups ...] [--no-real]\n\
         \n  skeleton       Fase 1: esqueleto C++20 (uma função por função original), dispatch_table.cpp,\n\
         \x20                oracle_overrides.cpp, sources.cmake e tree_sha256.txt; confere Gates 1(d) e 1(e)\n\
         \x20 emit           Fase 3: mesma árvore do skeleton com todas as funções levantadas (manual: só\n\
         \x20                declaradas; stub: corpo neutro), em N threads; confere Gates 1(d) e 1(e)\n\
         \x20 lift           Fase 2: levanta as funções pedidas (e, com --transitive, os chamados diretos) para\n\
         \x20                C++20 que inclui sc_lift_rt.h\n\
         \x20 lift-coverage  Fase 2: levanta isoladamente uma instância real de cada forma do conjunto de 99%\n\
         \x20                (emit_all_defined_flags) e compila com -Werror; exit != 0 se faltar alguma\n\
         \x20 lift-stats     Fase 2: levanta em memória todas as funções (sem compilar) e resume cobertura,\n\
         \x20                D5 (pilha segura) e switches por índice\n\
         \x20 emit-insn-tests Fase 2 (D2): casos do teste diferencial por instrução (insn_cases.bin) e os\n\
         \x20                wrappers levantados (lifted_insns.cpp) das formas do conjunto de 99%"
    );
    std::process::exit(2)
}

fn parse_addr(s: &str) -> Result<u64> {
    let s = s.trim();
    let v = match s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        Some(h) => u64::from_str_radix(h, 16),
        None => s.parse(),
    };
    v.with_context(|| format!("endereço inválido: {s:?}"))
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else { usage() };
    match cmd.as_str() {
        "skeleton" => skeleton(&args[1..]),
        "emit" => emit_cmd(&args[1..]),
        "lift" => lift_cmd(&args[1..]),
        "lift-coverage" => coverage_cmd(&args[1..]),
        "lift-stats" => stats_cmd(&args[1..]),
        "emit-insn-tests" => insn_tests_cmd(&args[1..]),
        "eh-audit" => eh_audit_cmd(&args[1..]),
        "split-classes" => split_classes_cmd(&args[1..]),
        "-h" | "--help" => usage(),
        _ => bail!("subcomando desconhecido: {cmd}"),
    }
}

/// Passo 5.3: TSV `addr nome_mangled classe metodo tipo arquivo` do agrupamento `--split-by-class`.
fn split_classes_cmd(args: &[String]) -> Result<()> {
    let mut db = PathBuf::from("out/phase1/symbols.sqlite");
    let mut classes: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--db" => db = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--classes" => classes = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let inp = sc_recomp::db::load(&db)?;
    let ann = match &classes {
        Some(p) => Some(sc_recomp::annotate::Annotations::load(None, Some(p))?),
        None => None,
    };
    let (groups, st) = sc_recomp::split::group_sources_by_class(&inp, ann.as_ref());
    let mut out = String::from("addr\tname\tclass\tmethod\tkind\tfile\tclass_file\n");
    for (path, fs) in &groups {
        for f in fs {
            let m = sc_recomp::split::parse_method(&f.name);
            let (c, n, k) = match &m {
                Some(m) => (m.class_name(), m.name.clone(), format!("{:?}", m.kind)),
                None => (String::new(), String::new(), String::new()),
            };
            out.push_str(&format!("{:#x}\t{}\t{c}\t{n}\t{k}\t{path}\t{}\n", f.addr, f.name, st.class_paths.contains(path) as u8));
        }
    }
    print!("{out}");
    eprintln!("classes {} | arquivos de classe {} ({} funções) | arquivos de módulo {} ({} funções)", st.classes, st.class_files, st.class_funcs, st.module_files, st.module_funcs);
    Ok(())
}

fn skeleton(args: &[String]) -> Result<()> {
    let mut db = PathBuf::from("out/phase1/symbols.sqlite");
    let mut ov = PathBuf::from("overrides.toml");
    let mut out = PathBuf::from("src/recomp");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--db" => &mut db,
            "--overrides" => &mut ov,
            "--out" => &mut out,
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        };
        *slot = PathBuf::from(it.next().unwrap_or_else(|| usage()));
    }

    let o = sc_recomp::skeleton(&db, &ov, &out)?;
    let s = &o.stats;
    let r = &o.report;
    println!(
        "funções: {} (sc_unimplemented_fn: {}, stub: {}, manual: {})",
        s.functions, s.unimplemented, s.stub, s.manual
    );
    println!(
        "arquivos: {} ({} .cpp = {} fontes + dispatch_table.cpp + oracle_overrides.cpp; sources.cmake; tree_sha256.txt) em {}",
        o.files_written,
        s.cpp_files,
        s.source_files,
        out.display()
    );
    println!(
        "D4 g_sc_text_table: {} entradas, {} preenchidas, {} desalinhadas | g_sc_unaligned_table: {}",
        r.text_table_len, r.text_table_filled, r.text_table_unaligned, r.unaligned_entries
    );
    println!(
        "Gate 1(e) overrides.toml: {} manual em oracle_overrides.cpp = conjunto manual; {} stub; {} definições em src/recomp → PASSOU",
        r.oracle_overrides, r.stub, r.defined
    );
    println!("Gate 1(d) tree_sha256 = {}", o.tree_sha256);
    Ok(())
}

struct Common {
    bin: PathBuf,
    db: PathBuf,
    fixups: Option<PathBuf>,
}

impl Common {
    fn new() -> Self {
        Common { bin: PathBuf::from(DEFAULT_BIN), db: PathBuf::from("out/phase1/symbols.sqlite"), fixups: None }
    }
    /// Consome `--bin/--db/--fixups`; devolve false se `a` não é deles.
    fn take(&mut self, a: &str, it: &mut std::slice::Iter<String>) -> bool {
        let v = || PathBuf::from(it.clone().next().cloned().unwrap_or_else(|| usage()));
        match a {
            "--bin" => self.bin = v(),
            "--db" => self.db = v(),
            "--fixups" => self.fixups = Some(v()),
            _ => return false,
        }
        it.next();
        true
    }
    fn load(&self) -> Result<lift::Program> {
        let fx = self.fixups.clone().unwrap_or_else(|| lift::default_fixups(&self.db));
        lift::Program::load(&self.bin, &self.db, &fx)
    }
}

fn emit_cmd(args: &[String]) -> Result<()> {
    let mut c = Common::new();
    let mut ov = PathBuf::from("overrides.toml");
    let mut out = PathBuf::from("src/recomp");
    let mut opts = sc_recomp::game::EmitOptions::default();
    let mut ann_vcalls: Option<PathBuf> = None;
    let mut ann_classes: Option<PathBuf> = None;
    let mut ann_renames: Option<PathBuf> = None;
    let mut typed = false;
    let mut native_sig = false;
    let mut typed_range: Option<(u64, u64)> = None;
    let mut file_layout: Option<PathBuf> = None;
    let mut ffi_boundary: Option<PathBuf> = None;
    let mut field_views = true;
    let mut magic_div = true;
    let mut local_renames: Option<PathBuf> = None;
    let mut prune_unreachable: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--overrides" => ov = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--out" => out = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--ffi-boundary" => ffi_boundary = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--no-field-views" => field_views = false,
            "--no-magic-div" => magic_div = false,
            "--local-renames" => local_renames = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--prune-unreachable" => prune_unreachable = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--jobs" | "-j" => {
                opts.jobs = it.next().unwrap_or_else(|| usage()).parse().context("--jobs")?;
                if opts.jobs == 0 {
                    bail!("--jobs 0");
                }
            }
            "--allow-unsupported" => opts.lift.allow_unsupported = true,
            "--trace-vcall" => opts.lift.trace_vcall = true,
            "--annotate" => ann_vcalls = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--classes" => ann_classes = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--renames" => ann_renames = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--typed" => typed = true,
            "--native-sig" => native_sig = true,
            "--split-by-class" => opts.split_by_class = true,
            "--file-layout" => file_layout = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--typed-range" => {
                let v = it.next().unwrap_or_else(|| usage());
                let p = |x: &str| u64::from_str_radix(x.trim_start_matches("0x"), 16).with_context(|| format!("--typed-range {v}"));
                let Some((lo, hi)) = v.split_once(':') else { bail!("--typed-range LO:HI (hex)") };
                typed_range = Some((p(lo)?, p(hi)?));
            }
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let t0 = std::time::Instant::now();
    if ann_renames.is_some() && ann_classes.is_none() {
        bail!("--renames exige --classes");
    }
    if ann_vcalls.is_some() || ann_classes.is_some() {
        let mut a = sc_recomp::annotate::Annotations::load(ann_vcalls.as_deref(), ann_classes.as_deref())?;
        if let Some(p) = &ann_renames {
            let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
            let (ok, skipped, missing) = a.add_renames(&t).with_context(|| p.display().to_string())?;
            println!("Fase 5 --renames {}: {ok} campos nomeados, {skipped} não aprovados ignorados, {missing} sem classe/campo em classes.json", p.display());
        }
        println!(
            "Fase 5 --annotate: {} vcalls, {} constantes FNV, {} classes, {} métodos, {} assinaturas ({:.2}s)",
            a.vcalls.len(),
            a.consts.len(),
            a.classes.len(),
            a.methods.len(),
            a.sigs.len(),
            t0.elapsed().as_secs_f64()
        );
        opts.annotate = Some(std::sync::Arc::new(a));
    }
    if let Some(p) = &file_layout {
        let l = sc_recomp::layout::FileLayout::load(p)?;
        println!(
            "Fase 5 --file-layout {}: {} [[tu_range]] em {} módulos, {} [[class_file]]",
            p.display(),
            l.ranges.values().map(Vec::len).sum::<usize>(),
            l.ranges.len(),
            l.classes.len()
        );
        opts.file_layout = Some(std::sync::Arc::new(l));
    }
    if let Some(p) = &prune_unreachable {
        let txt = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
        let mut set = BTreeSet::new();
        for (idx, line) in txt.lines().enumerate() {
            if idx == 0 && line.starts_with("addr\t") {
                continue;
            }
            let cols: Vec<&str> = line.split('\t').collect();
            if cols.len() >= 3 && cols[2] == "0" {
                if let Ok(a) = parse_addr(cols[0]) {
                    set.insert(a);
                }
            }
        }
        println!("Tree-shaking --prune-unreachable {}: {} funções inalcançáveis → __builtin_trap()", p.display(), set.len());
        opts.prune_unreachable = Some(std::sync::Arc::new(set));
    }
    if typed_range.is_some() && !typed {
        bail!("--typed-range exige --typed");
    }
    if native_sig && !typed {
        bail!("--native-sig exige --typed");
    }
    if local_renames.is_some() && !native_sig {
        bail!("--local-renames exige --native-sig");
    }
    if typed {
        let mut t = sc_recomp::typed::TypedCtx::new(opts.annotate.clone(), typed_range);
        t.native_sig = native_sig;
        t.field_views = field_views;
        t.magic_div = magic_div;
        if let Some(p) = &local_renames {
            let lr = sc_recomp::typed::local_renames::LocalRenames::load(p)?;
            println!(
                "Fase 5.4b --local-renames {}: {} locais aprovados (high/medium) em {} funções | {} não aprovados (low/proposed/rejected) ignorados | {} recusados na carga",
                p.display(),
                lr.approved,
                lr.by_fn.len(),
                lr.not_approved,
                lr.refused_on_load
            );
            t.local_renames = Some(std::sync::Arc::new(lr));
        }
        // N3: `sc_fn_<hex>` citados por código fora do conjunto provado (padrão: src/manual)
        let dir = ffi_boundary.clone().unwrap_or_else(|| PathBuf::from("src/manual"));
        if native_sig && (ffi_boundary.is_some() || dir.is_dir()) {
            t.ffi_boundary = sc_recomp::typed::native::scan_fn_refs(&dir)?;
            println!("Fase 5.2b --native-sig: fronteira FFI {}: {} endereços sc_fn_<hex>", dir.display(), t.ffi_boundary.len());
        }
        opts.typed = Some(std::sync::Arc::new(t));
    }
    let fx = c.fixups.clone().unwrap_or_else(|| lift::default_fixups(&c.db));
    let o = sc_recomp::emit_tree(&c.bin, &c.db, &fx, &ov, &out, &opts)?;
    let total = t0.elapsed();
    let s = &o.stats;
    let r = &o.report;
    println!(
        "funções: {} (levantadas: {}, podadas: {}, stub: {}, manual em src/manual: {}) | {} instruções, {} blocos, {} não suportadas",
        s.functions, s.lifted, s.pruned, s.stub, s.manual, s.insns, s.blocks, s.unsupported
    );
    println!(
        "D5: {} funções com pilha segura em [rsp] | D7: {}/{} LSDAs levantadas, {} calls em try/catch | D6: {} sites setjmp em {} funções, {} longjmp em {}",
        s.relax_rsp, s.eh_fns, s.lsda_total, s.eh_calls, s.setjmp_sites, s.setjmp_fns, s.longjmp_sites, s.longjmp_fns
    );
    println!(
        "arquivos: {} ({} .cpp = {} fontes + dispatch_table.cpp + oracle_overrides.cpp; sources.cmake; tree_sha256.txt), {:.1} MB em {}",
        o.files_written,
        s.cpp_files,
        s.source_files,
        s.bytes as f64 / 1e6,
        out.display()
    );
    println!(
        "D4 g_sc_text_table: {} entradas, {} preenchidas | g_sc_unaligned_table: {} | declarações de chamados: {}",
        r.text_table_len, r.text_table_filled, r.unaligned_entries, r.callee_decls
    );
    println!(
        "Gate 1(e) overrides.toml: {} manual em oracle_overrides.cpp = conjunto manual; {} stub; {} definições em src/recomp ({} levantadas) → PASSOU",
        r.oracle_overrides, r.stub, r.defined, r.lifted
    );
    println!(
        "tempo: {:.2}s total (carga {:.2}s, levantamento {:.2}s, montagem {:.2}s, verificação {:.2}s, gravação {:.2}s) com {} threads",
        total.as_secs_f64(),
        o.load.as_secs_f64(),
        o.timings.lift.as_secs_f64(),
        o.timings.render.as_secs_f64(),
        o.timings.verify.as_secs_f64(),
        o.write.as_secs_f64(),
        opts.jobs
    );
    if opts.typed.is_some() {
        let t = &s.typed;
        let st = &t.st;
        println!(
            "Fase 5.2 --typed: {} estruturadas, {} fallback clássico | if {} (else {}, early return {}) | for {} while {} do-while {} | switch {} | goto {} (clássico nas mesmas funções: {}) | break {} continue {} | blocos de saída duplicados {}",
            t.typed, t.fallback, st.ifs, st.elses, st.early_returns, st.fors, st.whiles, st.do_whiles, st.switches, st.gotos, t.classic_gotos, st.breaks, st.continues, st.inlined_exits
        );
        println!(
            "  dobrados: {} cmp/test + {} ucomis/comis no jcc | setcc {}/{} e cmov {}/{} dobrados (5.3) | push/pop agrupados {} (−{} linhas) | aliases de registradores em {} funções ({} regs) | {} leituras this → self | {} cmp/test com flags legíveis (zf = a == b)\n  campos: {} field_get, {} field_set ({} constantes nomeadas, {} m_0x..) em {} funções com self | chamadas: {} diretas, {} vcall, {} indiretas/import | {} instruções em bloco {{}} | linhas {} → {}",
            t.folded_int, t.folded_fp, t.folded_setcc, t.setcc_total, t.folded_cmov, t.cmov_total, t.pushpop_groups, t.pushpop_lines_saved, t.alias_fns, t.alias_regs, t.self_reads, t.readable_flags, t.field_get, t.field_set, t.field_off_named, t.field_off_m0x, t.self_fns, t.calls_direct, t.calls_vcall, t.calls_indirect, t.insn_blocks, t.classic_lines, t.typed_lines
        );
        if t.native + t.native_fallback > 0 || s.native_global.is_some() {
            if let Some((sites, beyond, per, ind, cerr, taken, boundary)) = &s.native_global {
                let regs: Vec<String> = (0..16).filter(|i| per[*i] > 0).map(|i| format!("{}={}", sc_recomp::typed::native::NAMES[i], per[i])).collect();
                println!(
                    "Fase 5.2b --native-sig: prova global: {sites} call sites, {beyond} leem algo além de rax depois do call ({}) | indiretos exigem: {} (só nas {taken} funções de endereço tomado) | {boundary} funções de fronteira (manual/FFI: todos os caller-saved) | {cerr} CFGs com erro",
                    regs.join(" "),
                    sc_recomp::typed::native::names_of(*ind)
                );
            }
            println!(
                "  nativas: {} (folha sem CpuCtx {}, folha com ctx {}, com chamadas {}) | ficaram no --typed: {} | void {} | parâmetros {} ({} com nome da assinatura) | prólogo/epílogo eliminados: {} instruções ({} push/pop) | calls {} ({} argumentos, {} levados para dentro da chamada, {} vcall com vtable dobrada, {} sincronizações ctx->r, {} recargas) | devolvem regs além de rax: {} | locais iniciados com parâmetro: {} | DSE: {} | linhas {}\n  frame via sp: {} funções | retorno estreito (uint8/16/32, resto de rax preservado): {} | escrita parcial → inteira (resto morto): {} | return E encaminhado: {} | setcc reg contra ele mesmo dobrado: {}",
                t.native, t.native_leaf_noctx, t.native_leaf_ctx, t.native_calls, t.native_fallback, t.native_void, t.native_params, t.native_named_params, t.native_frame_ops, t.native_pushpop, t.native_call_sites, t.native_call_args, t.native_inlined_args, t.native_vfold, t.native_syncs, t.native_reloads, t.native_ret_extra, t.native_mixed, t.native_dse, t.native_lines, t.native_frame_mem, t.native_ret_narrow, t.native_partial_full, t.native_ret_fwd, t.native_self_cmp
            );
        }
        {
            println!(
                "Acabamento visual: divisões por constante revertidas: {} sem sinal + {} com sinal + {} restos ({} auxiliares mortos omitidos) | self->campo em {} funções ({} leituras, {} escritas, {} .addr()) | {} funções mantiveram off::",
                t.magic_udiv, t.magic_sdiv, t.magic_urem, t.magic_aux_dead, t.view_fns, t.view_reads, t.view_writes, t.view_addrs, t.view_kept_off
            );
            if local_renames.is_some() {
                println!("Fase 5.4b --local-renames: {} locais de registrador renomeados em {} funções nativas | {} aprovados recusados pela guarda do emissor", t.local_vars, t.local_fns, t.local_refused);
            }
            let mut nf: Vec<_> = s.native_fallback.iter().collect();
            nf.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
            for (k, (n, ex)) in nf.iter().take(40) {
                println!("  native→typed {n:>6} × {k} (ex.: {ex:#x})");
            }
        }
        let mut fb: Vec<_> = s.typed_fallback.iter().collect();
        fb.sort_by(|a, b| b.1.0.cmp(&a.1.0).then(a.0.cmp(b.0)));
        for (k, (n, ex)) in fb {
            println!("  fallback {n:>6} × {k} (ex.: {ex:#x})");
        }
    }
    if opts.annotate.is_some() {
        let a = &s.ann;
        println!(
            "Fase 5 anotações: {} no total | banners {} ({} de classe) | vcall {} (resolvidas {}, candidatos {}, sem candidato {}) | campos this+0x.. {} (tipo C++ provado {}, forma bruta {}; com nome legível this->campo {}) | FNV {}",
            a.total(),
            a.banners,
            a.class_banners,
            a.vcalls(),
            a.vcall_resolved,
            a.vcall_candidates,
            a.vcall_none,
            a.fields(),
            a.field_typed,
            a.field_raw,
            a.field_named,
            a.fnv
        );
    }
    if opts.lift.trace_vcall {
        println!(
            "Fase 5 --trace-vcall: {} call indiretos instrumentados com sc_trace_vcall* (atrás de #ifdef SC_TRACE_VCALL)",
            s.vcall_traces
        );
    }
    if let Some(sp) = &s.split {
        println!(
            "Fase 5.3 --split-by-class: {} classes em {} arquivos <Modulo>/<Classe>.cpp ({} funções) | {} arquivos de módulo/fonte ({} funções livres/templates)",
            sp.classes, sp.class_files, sp.class_funcs, sp.module_files, sp.module_funcs
        );
    }
    if let Some(l) = &s.layout {
        println!(
            "Fase 5 --file-layout: {} funções sem SO → {} por [[tu_range]], {} por [[class_file]], {} sem regra (_no_source.cpp) | {} arquivos de destino",
            l.orphans, l.by_range, l.by_class, l.unresolved, l.targets
        );
    }
    if opts.annotate.is_some() || opts.typed.is_some() {
        println!("nomes legíveis (c++filt) nas declarações extern \"C\": {}", s.named_decls);
    }
    println!("Gate 1(d) tree_sha256 = {}", o.tree_sha256);
    Ok(())
}

fn lift_cmd(args: &[String]) -> Result<()> {
    let mut c = Common::new();
    let mut ov = PathBuf::from("overrides.toml");
    let mut addrs: Vec<u64> = Vec::new();
    let mut out: Option<PathBuf> = None;
    let mut transitive = false;
    let mut table: Option<String> = None;
    let mut all = false;
    let mut split: Option<usize> = None;
    let mut opts = LiftOptions::default();
    let mut ann_vcalls: Option<PathBuf> = None;
    let mut ann_classes: Option<PathBuf> = None;
    let mut ann_renames: Option<PathBuf> = None;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--overrides" => ov = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--addrs" => {
                for s in it.next().unwrap_or_else(|| usage()).split(',').filter(|s| !s.trim().is_empty()) {
                    addrs.push(parse_addr(s)?);
                }
            }
            "--out" => out = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--transitive" => transitive = true,
            "--all" => all = true,
            "--split" => split = Some(it.next().unwrap_or_else(|| usage()).parse().context("--split")?),
            "--table" => table = Some(it.next().unwrap_or_else(|| usage()).clone()),
            "--all-flags" => opts.emit_all_defined_flags = true,
            "--no-stack-relax" => opts.stack_relax = false,
            "--allow-unsupported" => opts.allow_unsupported = true,
            "--trace-vcall" => opts.trace_vcall = true,
            "--annotate" => ann_vcalls = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--classes" => ann_classes = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--renames" => ann_renames = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let Some(out) = out else { bail!("lift: --out é obrigatório") };
    if addrs.is_empty() == !all {
        bail!("lift: use --addrs ou --all (um dos dois)");
    }
    let prog = c.load()?;
    // overrides.toml: funções manual/stub são definidas fora; nunca levantadas.
    let inp = sc_recomp::db::load(&c.db)?;
    let ovs = sc_recomp::overrides::validate(&sc_recomp::overrides::load(&ov)?, &inp.funcs)?;
    let skip: BTreeSet<u64> = ovs.keys().copied().collect();
    if all {
        addrs = prog.funcs.keys().copied().filter(|a| !skip.contains(a)).collect();
    }
    let mut fns = lift::lift_many(&prog, &addrs, transitive, &skip, &opts)?;
    if ann_vcalls.is_some() || ann_classes.is_some() {
        let mut ann = sc_recomp::annotate::Annotations::load(ann_vcalls.as_deref(), ann_classes.as_deref())?;
        if let Some(p) = &ann_renames {
            let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
            ann.add_renames(&t).with_context(|| p.display().to_string())?;
        }
        let mut st = sc_recomp::annotate::AnnStats::default();
        for f in &mut fns {
            let m = inp.funcs.get(&f.addr).map(|x| x.module.clone());
            st.add(&sc_recomp::annotate::annotate_lifted(&prog, f, &ann, m.as_deref())?);
        }
        println!(
            "anotações: {} (banners {}, vcall {}, campos {}, FNV {})",
            st.total(),
            st.banners,
            st.vcalls(),
            st.fields(),
            st.fnv
        );
    }
    let what = if all {
        format!("lift --all ({} funções)", addrs.len())
    } else {
        format!(
            "lift --addrs {}{}{}",
            addrs.iter().map(|a| format!("{a:#x}")).collect::<Vec<_>>().join(","),
            if transitive { " --transitive" } else { "" },
            table.as_deref().map(|t| format!(" --table {t}")).unwrap_or_default()
        )
    };
    let files = match split {
        Some(n) => {
            if table.is_some() {
                bail!("--split não combina com --table");
            }
            lift::write_units(&fns, &out, n, &what)?
        }
        None => lift::write_output(&prog, &fns, &out, &what, table.as_deref())?,
    };
    let insns: usize = fns.iter().map(|f| f.insns).sum();
    let relaxed = fns.iter().filter(|f| f.safety.relax_rsp()).count();
    let unsup: usize = fns.iter().map(|f| f.unsupported.len()).sum();
    for f in &fns {
        println!(
            "  {} {} ({} instruções, {} blocos, pilha {}{})",
            f.symbol,
            f.name,
            f.insns,
            f.blocks,
            if f.safety.relax_rsp() { "segura" } else { "TSO" },
            if f.unsupported.is_empty() { String::new() } else { format!(", {} não suportadas", f.unsupported.len()) }
        );
    }
    println!(
        "lift: {} funções, {} instruções, {} com pilha segura (D5), {} instruções não suportadas → {} arquivo(s) em {}",
        fns.len(),
        insns,
        relaxed,
        unsup,
        files.len(),
        out.display()
    );
    Ok(())
}

fn coverage_cmd(args: &[String]) -> Result<()> {
    let mut c = Common::new();
    let mut forms = PathBuf::from("out/phase0/isa_forms.tsv");
    let mut out_dir = PathBuf::from("out/phase2/lift-coverage");
    let mut clang = std::env::var("CXX").unwrap_or_else(|_| "clang++".into());
    let mut include = PathBuf::from("runtime/include");
    let mut compile = true;
    let mut frac = (99u64, 100u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--forms" => forms = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--out-dir" => out_dir = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--clang" => clang = it.next().unwrap_or_else(|| usage()).clone(),
            "--include" => include = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--no-compile" => compile = false,
            "--all-forms" => frac = (1, 1),
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let prog = c.load()?;
    let cc = lift::coverage::CompileCfg { clang, include };
    let r = lift::coverage::run(&prog, &forms, &out_dir, compile.then_some(&cc), frac)?;
    for (i, f) in r.forms.iter().enumerate() {
        let inst = match &f.instance {
            Some((func, a, t)) => format!("0x{a:x} {t} (em {} 0x{func:x})", prog.func_name(*func)),
            None => "-".into(),
        };
        let st = match &f.error {
            None => "ok".to_string(),
            Some(e) => format!("FALHOU: {e}"),
        };
        println!("{:>3} {:<32} {:>8}  {st:<4} {inst}", i + 1, f.form, f.total);
    }
    let pct = 100.0 * r.covered_total as f64 / r.grand_total as f64;
    println!(
        "lift-coverage: {}/{} formas suportadas (conjunto de {}/{}: {} formas = {} de {} instruções, {:.3}%)",
        r.supported,
        r.forms.len(),
        frac.0,
        frac.1,
        r.forms.len(),
        r.covered_total,
        r.grand_total,
        pct
    );
    println!("unidade: {}", r.tu_path.display());
    for (v, res) in &r.compiles {
        match res {
            Ok(()) => println!("compila com -Werror [{v}]: ok"),
            Err(e) => println!("compila com -Werror [{v}]: FALHOU\n{e}"),
        }
    }
    if !r.ok() {
        eprintln!("lift-coverage: FALHOU");
        std::process::exit(1);
    }
    Ok(())
}

fn stats_cmd(args: &[String]) -> Result<()> {
    let mut c = Common::new();
    let mut ov = PathBuf::from("overrides.toml");
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--overrides" => ov = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let prog = c.load()?;
    let inp = sc_recomp::db::load(&c.db)?;
    let ovs = sc_recomp::overrides::validate(&sc_recomp::overrides::load(&ov)?, &inp.funcs)?;
    let skip: BTreeSet<u64> = ovs.keys().copied().collect();
    let st = lift::scan_all(&prog, &skip);
    println!(
        "lift-stats: {} funções ({} overrides fora), {} levantadas sem nenhuma instrução não suportada, {} com alguma, {} erros de CFG",
        st.functions,
        skip.len(),
        st.lifted,
        st.unsupported_fns,
        st.cfg_errors.len()
    );
    println!(
        "  {} instruções; D5: {} funções com pilha segura em [rsp], {} com frame pointer provado; switches: {}/{} por índice",
        st.insns, st.relax_rsp, st.fp_proven, st.switch_by_index, st.switches
    );
    let mut v: Vec<_> = st.unsupported_by_form.iter().collect();
    v.sort_by(|a, b| b.1.cmp(a.1).then(a.0.cmp(b.0)));
    for (f, n) in v {
        println!("  não suportada: {f} ({n})");
    }
    for e in st.cfg_errors.iter().take(20) {
        println!("  erro: {e}");
    }
    Ok(())
}

fn insn_tests_cmd(args: &[String]) -> Result<()> {
    use sc_recomp::lift::insn_tests::{self, EmitConfig, class};
    let mut c = Common::new();
    let mut forms = PathBuf::from("out/phase0/isa_forms.tsv");
    let mut out: Option<PathBuf> = None;
    let mut vectors = insn_tests::DEFAULT_VECTORS;
    let mut real = true;
    let mut coverage = (99u64, 100u64);
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--forms" => forms = PathBuf::from(it.next().unwrap_or_else(|| usage())),
            "--out" => out = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--vectors" => vectors = it.next().unwrap_or_else(|| usage()).parse().context("--vectors")?,
            "--no-real" => real = false,
            "--all-forms" => coverage = (1, 1),
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let program = if real {
        match c.load() {
            Ok(p) => Some(p),
            Err(e) => {
                eprintln!("emit-insn-tests: sem instâncias reais ({e:#}); só variantes sintéticas");
                None
            }
        }
    } else {
        None
    };
    // O conjunto de 99% (188 formas) continua em out/phase2; --all-forms não o sobrescreve.
    let out = out.unwrap_or_else(|| if coverage == (1, 1) { PathBuf::from("out/phase3/insn-tests") } else { insn_tests::default_out().to_path_buf() });
    let cfg = EmitConfig { forms_path: forms, out_dir: out, vectors, program, coverage };
    let r = insn_tests::run(&cfg)?;
    let mut by_class = [0usize; 8];
    let mut reals = 0usize;
    for (i, f) in r.forms.iter().enumerate() {
        by_class[f.class as usize] += 1;
        let nreal = f.variants.iter().filter(|v| v.real).count();
        reals += nreal;
        println!(
            "{:>3} {:<28} {:>8} {:<13} {:>2} variantes{}  ex.: {}",
            i + 1,
            f.name,
            f.total,
            class::NAMES[f.class as usize],
            f.variants.len(),
            if nreal > 0 { " (1 real)" } else { "" },
            f.variants.last().map(|v| v.disasm.as_str()).unwrap_or("-")
        );
    }
    let pct = 100.0 * r.covered_total as f64 / r.grand_total as f64;
    println!(
        "emit-insn-tests: {} formas ({:.3}% de {} instruções), {} variantes ({} com operandos de instância real), {} vetores por forma",
        r.forms.len(),
        pct,
        r.grand_total,
        r.variants,
        reals,
        vectors
    );
    let classes: Vec<String> = by_class.iter().enumerate().filter(|(_, n)| **n > 0).map(|(i, n)| format!("{} {n}", class::NAMES[i])).collect();
    println!("  por classe: {}", classes.join(", "));
    if !r.excluded.is_empty() {
        let n: u64 = r.excluded.iter().map(|e| e.1).sum();
        println!("  fora dos vetores do runner: {} formas ({n} instruções)", r.excluded.len());
        for (f, t, why) in &r.excluded {
            println!("    {f:<28} {t:>6}  {why}");
        }
    }
    println!("  {} (FNV-1a 0x{:016x})", r.cases_path.display(), r.cases_hash);
    println!("  {}", r.cpp_path.display());
    Ok(())
}

fn eh_audit_cmd(args: &[String]) -> Result<()> {
    let mut c = Common::new();
    let mut out_dir: Option<PathBuf> = None;
    let mut split = 64usize;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if c.take(a, &mut it) {
            continue;
        }
        match a.as_str() {
            "--out-dir" => out_dir = Some(PathBuf::from(it.next().unwrap_or_else(|| usage()))),
            "--split" => split = it.next().unwrap_or_else(|| usage()).parse()?,
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        }
    }
    let prog = c.load()?;
    let a = lift::eh_audit(&prog);
    let s = &a.stats;
    println!(
        "D7: {} funções com LSDA, {} call sites, {} landing pads distintos ({} call sites de cleanup puro)",
        s.functions, s.call_sites, s.landing_pads, s.cleanup_only_sites
    );
    for ((lp, tt, cs), n) in &s.encodings {
        println!("  codificação lpstart=0x{lp:02x} ttype=0x{tt:02x} call-site=0x{cs:02x}: {n} LSDAs");
    }
    println!(
        "  registros de action (por call site): {} catch (tfilter > 0), {} cleanup (tfilter = 0), {} especificação (tfilter < 0)",
        s.filters_pos, s.filters_zero, s.filters_neg
    );
    for (t, n) in &s.type_infos {
        let name = if *t == 0 { "catch (...)".to_string() } else { format!("type_info guest 0x{t:x}") };
        println!("  {name}: {n}");
    }
    for (l, n) in &s.specs {
        println!("  especificação throw({}): {n}", l.iter().map(|t| format!("0x{t:x}")).collect::<Vec<_>>().join(", "));
    }
    println!(
        "  levantadas: {}/{} | landing pads no CFG: {} ({} fora das instruções) | calls em try: {} ({} cleanup puro) | calls em call site sem landing pad: {}",
        a.lsda_lifted,
        s.functions,
        a.landing_pads_in_cfg,
        a.landing_pads_missing,
        a.calls_in_try,
        a.calls_in_try_cleanup_only,
        a.calls_in_sites_without_lp
    );
    println!("  tail calls dentro de call site com landing pad: {}", a.tail_calls_in_lp_ranges.len());
    for (f, x) in a.tail_calls_in_lp_ranges.iter().take(20) {
        println!("    função 0x{f:x}: jmp em 0x{x:x}");
    }
    let sj: usize = a.setjmp_funcs.iter().map(|x| x.2).sum();
    let lj: usize = a.longjmp_funcs.iter().map(|x| x.2).sum();
    println!("D6: {sj} sites de setjmp em {} funções, {lj} de longjmp em {} funções, {} leituras do slot de _longjmp (valor)",
        a.setjmp_funcs.len(), a.longjmp_funcs.len(), a.longjmp_value_uses.len());
    for (f, n, k) in &a.setjmp_funcs {
        println!("  setjmp  0x{f:x} {n} ({k})");
    }
    for (f, n, k) in &a.longjmp_funcs {
        println!("  longjmp 0x{f:x} {n} ({k})");
    }
    for (f, x) in &a.longjmp_value_uses {
        println!("  _longjmp como valor: 0x{x:x} em 0x{f:x} {}", prog.func_name(*f));
    }
    println!("  funções com LSDA e setjmp: {}", a.lsda_and_setjmp.len());
    for e in a.errors.iter().take(30) {
        println!("  ERRO: {e}");
    }
    if let Some(d) = out_dir {
        if d.exists() {
            for e in std::fs::read_dir(&d)? {
                let p = e?.path();
                if p.extension().is_some_and(|x| x == "cpp") {
                    std::fs::remove_file(p)?;
                }
            }
        }
        let files = lift::write_units(&a.lifted, &d, split, "eh-audit (LSDA + setjmp/longjmp)")?;
        println!("  {} funções em {} unidades em {}", a.lifted.len(), files.len(), d.display());
    }
    if !a.errors.is_empty() {
        bail!("eh-audit: {} erros", a.errors.len());
    }
    Ok(())
}
