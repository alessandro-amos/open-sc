//! Testes do `sc-recomp emit` (Fase 3): árvore levantada com `manual` + `stub` + funções reais
//! (código `x86_64` de verdade, em programa sintético).
//!
//! - determinismo (D1): mesma árvore / `tree_sha256` com 1, 4 e 16 threads, em memória e no disco;
//! - contrato: `manual` sem definição (só declarado onde é chamado), `stub` com corpo neutro,
//!   declarações em ordem de endereço, `dispatch_table.cpp`/`oracle_overrides.cpp` de
//!   `sc_recomp.h`; o verificador recusa um `manual` definido;
//! - compila cada `.cpp` com `-O2 -Wall -Wextra -Wpedantic -Werror` sem nenhum diagnóstico; os
//!   únicos `sc_fn_*` indefinidos são os `manual`; linka com um `manual` de teste e executa.

use sc_recomp::emit::{DISPATCH_FILE, ORACLE_FILE};
use sc_recomp::game::{self, EmitOptions};
use sc_recomp::lift::{self, Program};
use sc_recomp::model::{Func, Input, Meta};
use sc_recomp::{overrides, tree, verify};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

const TEXT: u64 = 0x1_0000_1000;
const F_MAIN: u64 = TEXT; // chama manual, stub e a desalinhada
const F_TAIL: u64 = TEXT + 0x20; // tail call para F_LESS (outro arquivo)
const F_LESS: u64 = TEXT + 0x40;
const F_MANUAL: u64 = TEXT + 0x60;
const F_STUB: u64 = TEXT + 0x80;
const F_UNAL: u64 = TEXT + 0x95; // desalinhada (D4)

const PORT: &str = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn include_dir() -> PathBuf {
    root().join("runtime/include")
}
fn tmp(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-emit-tests").join(name);
    if p.exists() {
        std::fs::remove_dir_all(&p).unwrap();
    }
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    p
}
fn have(tool: &str, arg: &str) -> bool {
    let ok = Command::new(tool).arg(arg).output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("{tool} ausente; pulando a parte compilada");
    }
    ok
}

fn code() -> Vec<u8> {
    let mut c = vec![0xCCu8; 0xA0];
    let mut put = |a: u64, b: &[u8]| {
        let o = (a - TEXT) as usize;
        c[o..o + b.len()].copy_from_slice(b);
    };
    // F_MAIN: push rbp; mov rbp,rsp; call F_MANUAL; call F_STUB; call F_UNAL; lea eax,[rdi+1]; pop rbp; ret
    let rel = |from_next: u64, to: u64| ((to as i64 - from_next as i64) as i32).to_le_bytes();
    let mut m = vec![0x55, 0x48, 0x89, 0xE5];
    for (k, t) in [F_MANUAL, F_STUB, F_UNAL].into_iter().enumerate() {
        m.push(0xE8);
        m.extend(rel(F_MAIN + 4 + 5 * (k as u64 + 1), t));
    }
    m.extend([0x8D, 0x47, 0x01, 0x5D, 0xC3]);
    put(F_MAIN, &m);
    // F_TAIL: lea eax,[rdi+rsi]; test eax,eax; jne +1; ret; jmp F_LESS
    let mut t = vec![0x8D, 0x04, 0x37, 0x85, 0xC0, 0x75, 0x01, 0xC3, 0xE9];
    t.extend(rel(F_TAIL + 13, F_LESS));
    put(F_TAIL, &t);
    // F_LESS: xor eax,eax; cmp edi,5; setl al; ret
    put(F_LESS, &[0x31, 0xC0, 0x83, 0xFF, 0x05, 0x0F, 0x9C, 0xC0, 0xC3]);
    put(F_MANUAL, &[0x31, 0xC0, 0xC3]);
    put(F_STUB, &[0xB8, 0x05, 0x00, 0x00, 0x00, 0xC3]);
    // F_UNAL: mov eax,edi; ret
    put(F_UNAL, &[0x89, 0xF8, 0xC3]);
    c
}

const NAMES: [(u64, &str); 6] = [
    (F_MAIN, "__ZN2GB4Game4InitEv"),
    (F_TAIL, "__ZN2GB4Game4TickEv"),
    (F_LESS, "_BN_nist_mod_192"),
    (F_MANUAL, "__ZN2SC9cAppMac4RunEv"),
    (F_STUB, "__ZN2GB4Game6OnlineEv"),
    (F_UNAL, "_bn_\"weird\"?"),
];

fn inputs() -> (Input, Program, overrides::Overrides) {
    let gb = format!("{PORT}GlassBox/GBApp/source/GBGame.cpp");
    let ssl = format!("{PORT}Core/OpenSSL/buildSC.1.0.2t/crypto/bn/bn_nist.c");
    let src = |a: u64| if a == F_LESS || a == F_MANUAL || a == F_UNAL { (&ssl, "Core/OpenSSL") } else { (&gb, "GlassBox/GBApp") };
    let funcs: BTreeMap<u64, Func> = NAMES
        .iter()
        .map(|&(a, n)| {
            let (s, m) = src(a);
            (a, Func { addr: a, size: 0x14, name: n.into(), source_path: s.clone(), module: m.into(), aligned16: a & 0xF == 0 })
        })
        .collect();
    let inp = Input {
        meta: Meta {
            image_base: 0x1_0000_0000,
            text_vmaddr: TEXT,
            text_size: 0xA0,
            functions: Some(funcs.len() as u64),
            unaligned_functions: Some(1),
            jump_tables: Some(0),
            imports: Some(0),
            binary_sha256: "00".repeat(32),
        },
        funcs,
        jump_tables: BTreeMap::new(),
        imports: 0,
    };
    let prog = Program::synthetic(TEXT, code(), &NAMES, vec![]);
    let ovs_toml = format!(
        "[[function]]\naddr = {F_MANUAL:#x}\nmode = \"manual\"\nreason = \"D8: loop principal em SDL3\"\n\n\
         [[function]]\naddr = {F_STUB:#x}\nmode = \"stub\"\nreason = \"D8: rede offline\"\nname = \"__ZN2GB4Game6OnlineEv\"\n"
    );
    let ovs = overrides::validate(&overrides::parse_str(&ovs_toml).unwrap(), &inp.funcs).unwrap();
    (inp, prog, ovs)
}

fn mem_hash(files: &BTreeMap<String, String>) -> String {
    let h = tree::file_hashes(files);
    tree::tree_hash(h.iter().map(|(p, h)| (p.as_str(), h.as_str())))
}

fn opts(jobs: usize) -> EmitOptions {
    EmitOptions { jobs, ..EmitOptions::default() }
}

#[test]
fn emit_manual_stub_reais_deterministico_e_compila() {
    let (inp, prog, ovs) = inputs();
    let g1 = game::generate(&inp, &prog, &ovs, &opts(1)).unwrap();
    for j in [4, 16] {
        let g = game::generate(&inp, &prog, &ovs, &opts(j)).unwrap();
        assert_eq!(g.files, g1.files, "D1: árvore com {j} threads ≠ com 1");
        assert_eq!(g.stats, g1.stats);
    }
    let s = &g1.stats;
    assert_eq!((s.functions, s.lifted, s.stub, s.manual), (6, 4, 1, 1));
    assert_eq!((s.source_files, s.cpp_files, s.unaligned), (2, 4, 1));
    assert_eq!((g1.report.defined, g1.report.lifted, g1.report.oracle_overrides), (5, 4, 1));

    // Mesma estrutura de arquivos do skeleton.
    let sk = sc_recomp::generate_checked(&inp, &overrides::parse_str("").unwrap()).unwrap().0;
    assert_eq!(g1.files.keys().collect::<Vec<_>>(), sk.files.keys().collect::<Vec<_>>());

    let gb = &g1.files["GlassBox/GBApp/source/GBGame.cpp"];
    let ssl = g1.files.iter().find(|(p, _)| p.starts_with("Core/")).unwrap().1;
    for t in [gb, ssl] {
        assert!(t.contains("\n#include \"sc_lift_rt.h\"\n"));
        assert!(!t.contains("sc_unimplemented_fn"));
        assert!(!t.contains(&format!("void sc_fn_{F_MANUAL:x}(CpuCtx *ctx) {{")), "manual definido em src/recomp");
    }
    // Declarações em ordem de endereço: definidas aqui + chamadas (inclusive o manual, de outro arquivo).
    let decls: Vec<&str> = gb.lines().filter(|l| l.starts_with("extern \"C\" void ") && l.contains(");")).collect();
    assert_eq!(
        decls,
        [
            format!("extern \"C\" void sc_fn_{F_MAIN:x}(CpuCtx *ctx);"),
            format!("extern \"C\" void sc_fn_{F_TAIL:x}(CpuCtx *ctx);"),
            format!("extern \"C\" void sc_fn_{F_LESS:x}(CpuCtx *ctx); // outra unidade"),
            format!("extern \"C\" void sc_fn_{F_MANUAL:x}(CpuCtx *ctx); // manual (src/manual)"),
            format!("extern \"C\" void sc_fn_{F_STUB:x}(CpuCtx *ctx);"),
            format!("extern \"C\" void sc_fn_{F_UNAL:x}(CpuCtx *ctx); // outra unidade"),
        ]
    );
    assert!(gb.contains(&verify::emit_stub_line(F_STUB)), "{gb}");
    assert!(gb.contains(&format!("sc_fn_{F_MANUAL:x}(ctx);")), "{gb}");
    assert!(gb.contains(&format!("[[clang::musttail]] return sc_fn_{F_LESS:x}(ctx);")), "{gb}");
    // O arquivo do manual não declara o manual (ninguém ali o chama), só comenta.
    assert!(!ssl.contains(&format!("extern \"C\" void sc_fn_{F_MANUAL:x}(")), "{ssl}");
    assert!(ssl.contains(&format!("// override manual: definicao de sc_fn_{F_MANUAL:x} em src/manual/")));
    assert!(g1.files[ORACLE_FILE].contains(&format!("{:#x}ULL, sc_fn_{F_MANUAL:x}, \"D8: loop principal em SDL3\"", F_MANUAL - 0x1_0000_0000)));
    assert!(g1.files[DISPATCH_FILE].contains(&format!("{:#x}ULL, sc_fn_{F_UNAL:x}", F_UNAL - 0x1_0000_0000)));

    // O verificador recusa um `manual` com definição em src/recomp.
    let mut bad = g1.files.clone();
    bad.get_mut("GlassBox/GBApp/source/GBGame.cpp")
        .unwrap()
        .push_str(&format!("extern \"C\" void sc_fn_{F_MANUAL:x}(CpuCtx *ctx) {{\n}}\n"));
    assert!(verify::verify_emit(&bad, &inp, &ovs).is_err());

    // Disco: mesmo hash com 1 e 16 threads, igual ao da memória.
    let d1 = tmp("tree_j1");
    let d16 = tmp("tree_j16");
    let h1 = tree::write_tree_jobs(&d1, &g1.files, 1).unwrap();
    let h16 = tree::write_tree_jobs(&d16, &g1.files, 16).unwrap();
    assert_eq!(h1, h16);
    assert_eq!(h1, mem_hash(&g1.files));
    assert_eq!(tree::hash_dir_jobs(&d1, 3).unwrap().0, h1);

    if !have("clang++", "--version") {
        return;
    }
    // Cada .cpp com as flags do código gerado em -O2: nenhum diagnóstico.
    let objdir = tmp("obj");
    std::fs::create_dir_all(&objdir).unwrap();
    let mut objs = Vec::new();
    for (i, p) in g1.files.keys().filter(|p| p.ends_with(".cpp")).enumerate() {
        let o = objdir.join(format!("u{i}.o"));
        let out = Command::new("clang++")
            .args(lift::compile::CXXFLAGS)
            .args(["-O2", "-DSC_TSO=1"])
            .arg(format!("-I{}", include_dir().display()))
            .arg("-c")
            .arg(d1.join(p))
            .arg("-o")
            .arg(&o)
            .output()
            .unwrap();
        assert!(out.status.success() && out.stderr.is_empty(), "{p}:\n{}", String::from_utf8_lossy(&out.stderr));
        objs.push(o);
    }
    // Únicos `sc_fn_*` indefinidos = os `manual`.
    if Command::new("nm").arg("-g").arg(&objs[0]).output().is_ok_and(|o| o.status.success()) {
        let (mut def, mut undef) = (BTreeSet::new(), BTreeSet::new());
        for o in &objs {
            let out = Command::new("nm").arg("-g").arg(o).output().unwrap();
            for l in String::from_utf8_lossy(&out.stdout).lines() {
                let f: Vec<&str> = l.split_whitespace().collect();
                let (Some(sym), Some(ty)) = (f.last(), f.len().checked_sub(2).map(|i| f[i])) else { continue };
                let Some(h) = sym.trim_start_matches('_').strip_prefix("sc_fn_") else { continue };
                let a = u64::from_str_radix(h, 16).unwrap();
                if ty == "U" { undef.insert(a) } else { def.insert(a) };
            }
        }
        let missing: BTreeSet<u64> = undef.difference(&def).copied().collect();
        assert_eq!(missing, BTreeSet::from([F_MANUAL]));
        assert_eq!(def.len(), 5);
    }
    // Linka com um `manual` de teste e executa (arm64 nativo).
    let h = objdir.join("harness.cpp");
    std::fs::write(
        &h,
        format!(
            r#"#include <cstdio>
#include <cstdlib>
#include "sc_lift_rt.h"
extern "C" [[noreturn]] void sc_unimplemented_fn(CpuCtx *, uint64_t, const char *) {{ std::exit(4); }}
static int g_manual = 0;
extern "C" void sc_fn_{F_MANUAL:x}(CpuCtx *ctx) {{ ++g_manual; ctx->rax = 0x77; ctx->rsp += 8; }}
extern "C" void sc_fn_{F_MAIN:x}(CpuCtx *);
extern "C" void sc_fn_{F_TAIL:x}(CpuCtx *);
extern "C" void sc_fn_{F_UNAL:x}(CpuCtx *);
alignas(16) static uint8_t stack[8192];
int main() {{
    int fail = 0;
    auto run = [&](void (*f)(CpuCtx *), uint64_t rdi, uint64_t rsi, uint64_t want) {{
        CpuCtx c; c.rsp = (uint64_t)(uintptr_t)(stack + 4096); c.rdi = rdi; c.rsi = rsi;
        const uint64_t sp = c.rsp; f(&c);
        if (c.rax != want || c.rsp != sp + 8) {{ std::printf("FALHOU rax=0x%llx rsp-sp=%lld\n", (unsigned long long)c.rax, (long long)(c.rsp - sp)); fail = 1; }}
    }};
    run(sc_fn_{F_MAIN:x}, 41, 0, 42);
    run(sc_fn_{F_TAIL:x}, 2, 1, 1);  // 3 != 0 -> tail call: 2 < 5
    run(sc_fn_{F_TAIL:x}, 7, 1, 0);  // 8 != 0 -> tail call: 7 >= 5
    run(sc_fn_{F_TAIL:x}, 0, 0, 0);  // 0 -> ret
    run(sc_fn_{F_UNAL:x}, 9, 0, 9);
    if (g_manual != 1) {{ std::printf("manual chamado %d vezes\n", g_manual); fail = 1; }}
    std::printf("%s\n", fail ? "FALHOU" : "OK");
    return fail;
}}
"#
        ),
    )
    .unwrap();
    let exe = objdir.join("run");
    let out = Command::new("clang++")
        .args(["-std=c++20", "-O1", "-Wall", "-Wextra", "-Werror"])
        .arg(format!("-I{}", include_dir().display()))
        .arg(&h)
        .args(&objs)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(out.status.success(), "link:\n{}", String::from_utf8_lossy(&out.stderr));
    let r = Command::new(&exe).output().unwrap();
    let so = String::from_utf8_lossy(&r.stdout);
    assert!(r.status.success() && so.contains("OK"), "{so}{}", String::from_utf8_lossy(&r.stderr));
}

/// `emit` recusa override que não existe e símbolos/programa divergentes.
#[test]
fn emit_recusa_entrada_incoerente() {
    let (inp, prog, ovs) = inputs();
    let mut inp2 = inp.clone();
    inp2.funcs.get_mut(&F_LESS).unwrap().name = "_outro".into();
    assert!(game::generate(&inp2, &prog, &ovs, &opts(2)).is_err(), "nome divergente aceito");
    let short = "[[function]]\naddr = 0x100001060\nmode = \"manual\"\nreason = \"x\"\n";
    let mut inp3 = inp.clone();
    inp3.funcs.get_mut(&F_MANUAL).unwrap().size = 4;
    assert!(overrides::validate(&overrides::parse_str(short).unwrap(), &inp3.funcs).is_err(), "Gate 1(e)");
}

/// `--file-layout`: funções sem `source_path` vão para o arquivo de `[[tu_range]]` (prioridade)
/// ou `[[class_file]]`; sem regra, `<module>/_no_source.cpp`; as que têm `SO` não mudam. Mesmo
/// código por função, D1 com 1 e 4 threads, e o verificador aceita a árvore.
#[test]
fn emit_file_layout_reconstroi_no_source() {
    let (mut inp, prog, ovs) = inputs();
    for a in [F_TAIL, F_LESS, F_STUB] {
        inp.funcs.get_mut(&a).unwrap().source_path.clear();
    }
    let layout = sc_recomp::layout::FileLayout::parse(&format!(
        "version = 1\n\
         [[tu_range]]\nmodule = \"GlassBox/GBApp\"\naddr_start = \"{F_TAIL:#x}\"\naddr_end = \"{:#x}\"\nfunctions = 1\n\
         first = \"__ZN2GB4Game4TickEv\"\nlast = \"__ZN2GB4Game4TickEv\"\ntarget = \"GlassBox/GBApp/source/GBTick.cpp\"\n\
         original_source = \"{PORT}GlassBox/GBApp/source/GBTick.cpp\"\nconfidence = \"high\"\n\
         [[class_file]]\nmodule = \"GlassBox/GBApp\"\nclass = \"GB::Game\"\ntarget = \"GlassBox/GBApp/source/GBGameOnline.cpp\"\n",
        F_TAIL + 0x1f
    ))
    .unwrap();
    let plain = game::generate(&inp, &prog, &ovs, &opts(1)).unwrap();
    assert!(plain.files.contains_key("GlassBox/GBApp/_no_source.cpp"));
    assert!(plain.files.contains_key("Core/OpenSSL/_no_source.cpp"));
    let with = |jobs: usize| {
        let o = EmitOptions { jobs, file_layout: Some(std::sync::Arc::new(layout.clone())), ..EmitOptions::default() };
        game::generate(&inp, &prog, &ovs, &o).unwrap()
    };
    let (g1, g4) = (with(1), with(4));
    assert_eq!(g1.files, g4.files, "D1 com --file-layout");
    let keys: BTreeSet<&str> = g1.files.keys().map(String::as_str).collect();
    let cxxfilt = Command::new("c++filt").arg("--version").output().is_ok_and(|o| o.status.success());
    assert!(keys.contains("GlassBox/GBApp/source/GBTick.cpp"), "{keys:?}");
    assert!(keys.contains("GlassBox/GBApp/source/GBGame.cpp"), "função com SO mantém o caminho: {keys:?}");
    assert!(!keys.contains("GlassBox/GBApp/_no_source.cpp") || !cxxfilt, "{keys:?}");
    if cxxfilt {
        // GB::Game::Online() fora de faixa → [[class_file]]
        assert!(keys.contains("GlassBox/GBApp/source/GBGameOnline.cpp"), "{keys:?}");
    }
    // C sem regra: continua em _no_source.cpp
    assert!(keys.contains("Core/OpenSSL/_no_source.cpp"), "{keys:?}");
    let l = g1.stats.layout.as_ref().unwrap();
    assert_eq!((l.orphans, l.by_range, l.unresolved + l.by_class), (3, 1, 2));
    let t = &g1.files["GlassBox/GBApp/source/GBTick.cpp"];
    assert!(t.contains("// Origem: (sem SO; reconstruida por metadata/file_layout.toml: [[tu_range]]"), "{t}");
    // o código de cada função é o mesmo, só muda o arquivo
    let body = |files: &BTreeMap<String, String>, a: u64| -> String {
        let key = format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{");
        let t = files.values().find(|t| t.contains(&key)).unwrap();
        let s = &t[t.find(&key).unwrap()..];
        s[..s.find("\n}\n").unwrap()].to_string()
    };
    for a in [F_MAIN, F_TAIL, F_LESS, F_UNAL] {
        assert_eq!(body(&plain.files, a), body(&g1.files, a), "{a:#x}");
    }
    // faixa com `functions` errado é recusada contra symbols.sqlite
    let bad = sc_recomp::layout::FileLayout::parse(&format!(
        "version = 1\n[[tu_range]]\nmodule = \"GlassBox/GBApp\"\naddr_start = \"{F_TAIL:#x}\"\naddr_end = \"{F_TAIL:#x}\"\nfunctions = 2\ntarget = \"GlassBox/GBApp/source/X.cpp\"\n"
    ))
    .unwrap();
    let o = EmitOptions { jobs: 1, file_layout: Some(std::sync::Arc::new(bad)), ..EmitOptions::default() };
    assert!(game::generate(&inp, &prog, &ovs, &o).is_err());
}
