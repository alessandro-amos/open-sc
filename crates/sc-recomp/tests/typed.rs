//! Passo 5.2 (`emit --typed`) pela árvore inteira (`game::generate`), num programa sintético com
//! código `x86_64` real:
//! - D1: árvore `--typed` idêntica com 1 e 4 threads;
//! - sem `--typed` a árvore é a mesma de sempre (o clássico não muda);
//! - o `.cpp` estruturado compila com as flags do código gerado (`-Wall -Wextra -Wpedantic -Werror`);
//! - `sc::jcc_*` sobre `sc_ucomiss` executado de verdade: NaN não ordenado (ZF=PF=CF=1);
//! - Passo 5.3 `--split-by-class`: métodos em `<Modulo>/<Classe>.cpp` (ctor → getters → demais),
//!   templates `eastl::` no arquivo do módulo, D1, `dispatch_table.cpp` idêntico, `-Werror`.

use sc_recomp::annotate::{self, Annotations};
use sc_recomp::game::{self, EmitOptions};
use sc_recomp::lift::Program;
use sc_recomp::model::{Func, Input, Meta};
use sc_recomp::overrides;
use sc_recomp::typed::TypedCtx;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

const TEXT: u64 = 0x1_0000_1000;
const F_UPD: u64 = TEXT; // GB::cFoo::Update()
const F_LOOP: u64 = TEXT + 0x40;
const F_FP: u64 = TEXT + 0x60;
const FILE: &str = "GlassBox/GBApp/source/GBFoo.cpp";

fn code() -> Vec<u8> {
    let mut c = vec![0xCCu8; 0x80];
    let upd: &[u8] = &[
        0x55, // 0x00 push rbp
        0x48, 0x89, 0xE5, // 0x01 mov rbp, rsp
        0x53, // 0x04 push rbx
        0x50, // 0x05 push rax
        0x48, 0x89, 0xFB, // 0x06 mov rbx, rdi
        0x83, 0x7F, 0x10, 0x00, // 0x09 cmp dword [rdi+0x10], 0
        0x74, 0x0B, // 0x0d je 0x1a
        0x48, 0x8B, 0x03, // 0x0f mov rax, [rbx]
        0x48, 0x89, 0xDF, // 0x12 mov rdi, rbx
        0xFF, 0x50, 0x18, // 0x15 call [rax+0x18]
        0x89, 0x43, 0x14, // 0x18 mov [rbx+0x14], eax   (0x18..0x1b)
        0x48, 0x83, 0xC4, 0x08, // 0x1b add rsp, 8
        0x5B, // 0x1f pop rbx
        0x5D, // 0x20 pop rbp
        0xC3, // 0x21 ret
    ];
    // ajuste: `je` salta para o epílogo (0x1b)
    let mut upd = upd.to_vec();
    upd[0x0e] = 0x1b - 0x0f;
    c[..upd.len()].copy_from_slice(&upd);
    let lp: &[u8] = &[
        0x31, 0xC0, // 0x40 xor eax, eax
        0x39, 0xF8, // 0x42 cmp eax, edi
        0x73, 0x06, // 0x44 jae 0x4c
        0x01, 0xC1, // 0x46 add ecx, eax
        0xFF, 0xC0, // 0x48 inc eax
        0xEB, 0xF6, // 0x4a jmp 0x42
        0x89, 0xC8, // 0x4c mov eax, ecx
        0xC3, // 0x4e ret
    ];
    c[0x40..0x40 + lp.len()].copy_from_slice(lp);
    let fp: &[u8] = &[
        0x0F, 0x2E, 0xC1, // 0x60 ucomiss xmm0, xmm1
        0x75, 0x06, // 0x63 jne 0x6b
        0x7A, 0x04, // 0x65 jp 0x6b
        0x31, 0xC0, // 0x67 xor eax, eax
        0xEB, 0x05, // 0x69 jmp 0x70
        0xB8, 0x01, 0x00, 0x00, 0x00, // 0x6b mov eax, 1
        0xC3, // 0x70 ret
    ];
    c[0x60..0x60 + fp.len()].copy_from_slice(fp);
    c
}

const NAMES: [(u64, &str); 3] = [(F_UPD, "__ZN2GB4cFoo6UpdateEv"), (F_LOOP, "_soma"), (F_FP, "_diferente")];

fn inputs() -> (Input, Program, overrides::Overrides) {
    let src = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBApp/source/GBFoo.cpp".to_string();
    let funcs: BTreeMap<u64, Func> = NAMES
        .iter()
        .map(|&(a, n)| (a, Func { addr: a, size: 0x20, name: n.into(), source_path: src.clone(), module: "GlassBox/GBApp".into(), aligned16: a & 0xF == 0 }))
        .collect();
    let inp = Input {
        meta: Meta {
            image_base: 0x1_0000_0000,
            text_vmaddr: TEXT,
            text_size: 0x80,
            functions: Some(3),
            unaligned_functions: Some(0),
            jump_tables: Some(0),
            imports: Some(0),
            binary_sha256: "00".repeat(32),
        },
        funcs,
        jump_tables: BTreeMap::new(),
        imports: 0,
    };
    let prog = Program::synthetic(TEXT, code(), &NAMES, vec![]);
    let ovs = overrides::validate(&overrides::parse_str("").unwrap(), &inp.funcs).unwrap();
    (inp, prog, ovs)
}

fn annotations() -> Arc<Annotations> {
    let classes = format!(
        r#"{{"format":"sc-analyze types v1","classes":[
{{"name":"GB::cFoo","module":"GlassBox/GBApp","source":null,"sizeof":null,
"vtables":[{{"vtable":"0x100f00000","symbol":"__ZTVN2GB4cFooE","sub_offset":"0x0","point":"0x100f00010","slots":[[3,"func","0x100001040","GB::cFoo::Count()"]]}}],
"bases":[],"estimated_base":null,
"fields":[
  {{"offset":"0x10","width":4,"raw":"int","reads":1,"writes":0,"indexed":0,"derefs":0,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}},
  {{"offset":"0x14","width":4,"raw":"int","reads":0,"writes":1,"indexed":0,"derefs":0,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}}],
"methods":[["{F_UPD:#x}","GB::cFoo::Update()","certain",false]]}}
]}}"#
    );
    let mut a = Annotations::default();
    a.add_classes(&annotate::parse_json(&classes).unwrap()).unwrap();
    a.add_renames("[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x10\"\nto = \"mnPending\"\n[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x14\"\nto = \"mnCount\"\n").unwrap();
    Arc::new(a)
}

fn opts(jobs: usize, ann: Option<Arc<Annotations>>, typed: bool) -> EmitOptions {
    let tcx = typed.then(|| Arc::new(TypedCtx::new(ann.clone(), None)));
    EmitOptions { jobs, annotate: ann, typed: tcx, ..EmitOptions::default() }
}

fn clang() -> bool {
    Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn inc() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/include")
}

#[test]
fn typed_deterministico_compila_e_nao_muda_o_classico() {
    let (inp, prog, ovs) = inputs();
    let ann = annotations();
    let c1 = game::generate(&inp, &prog, &ovs, &opts(1, Some(ann.clone()), false)).unwrap();
    let c4 = game::generate(&inp, &prog, &ovs, &opts(4, Some(ann.clone()), false)).unwrap();
    assert_eq!(c1.files, c4.files);
    assert!(!c1.files[FILE].contains("sc_typed_rt.h"), "clássico intacto");
    let t1 = game::generate(&inp, &prog, &ovs, &opts(1, Some(ann.clone()), true)).unwrap();
    let t4 = game::generate(&inp, &prog, &ovs, &opts(4, Some(ann), true)).unwrap();
    assert_eq!(t1.files, t4.files, "D1: --typed com 4 threads ≠ com 1");
    assert_eq!(t1.stats.typed, t4.stats.typed);
    assert_eq!((t1.stats.typed.typed, t1.stats.typed.fallback), (3, 0), "{:?}", t1.stats.typed_fallback);
    // fora dos .cpp de funções, a árvore é a mesma
    for (p, t) in &c1.files {
        if p != FILE {
            assert_eq!(&t1.files[p], t, "{p}");
        }
    }

    let t = &t1.files[FILE];
    assert!(t.contains("#include \"sc_lift_rt.h\"\n#include \"sc_typed_rt.h\"\n"), "{t}");
    // acabamento visual: struct de visão (self->campo) no lugar do namespace sc_off
    assert!(t.contains("namespace {\nstruct ScView_GB_cFoo { // GB::cFoo\n    uint64_t raw_;\n    sc::FieldAt<uint64_t, 0x0> vptr;\n    sc::FieldAt<uint32_t, 0x10> mnPending;\n    sc::FieldAt<uint32_t, 0x14> mnCount;\n"), "{t}");
    assert!(!t.contains("sc_off::") && !t.contains("off::") && !t.contains("sc::field_"), "{t}");
    assert!(t.contains("    const ScView_GB_cFoo self{rdi}; // this: GB::cFoo*\n"), "{t}");
    assert!(t.contains("// [5.1] assinatura: GB::cFoo::Update()\n"), "{t}");
    // `je` para o epílogo (≤ 8 instruções, sem call) → early return duplicado
    assert!(t.contains("    if (self->mnPending == 0u) {\n        rsp += 0x8ull;\n        sc::pop(ctx, rbx, rbp);\n"), "{t}");
    // Passo 5.3: aliases de registradores e push/pop agrupados
    assert!(t.contains("    uint64_t &rax = ctx->rax, &rbx = ctx->rbx, &rsp = ctx->rsp, &rbp = ctx->rbp, &rdi = ctx->rdi; // registradores guest"), "{t}");
    assert!(t.contains("    sc::push(ctx, rbx, rax);\n"), "{t}");
    assert!(t.contains("    rax = self->vptr;\n"), "vptr implícito: {t}");
    assert!(t.contains("    rcx = static_cast<uint32_t>(rcx) + static_cast<uint32_t>(rax);\n"), "{t}");
    assert!(t.contains("sc::vcall(ctx, rax, 0x18ull, 0x1018ull); // slot +0x18\n"), "{t}");
    assert!(t.contains("self->mnCount = static_cast<uint32_t>(rax);\n"), "{t}");
    assert!(t.contains("    while (static_cast<uint32_t>(rax) < static_cast<uint32_t>(rdi)) {\n"), "{t}");
    // jne + jp: o primeiro dobra (ZF), o segundo lê PF do mesmo ucomiss → flags vivas, nada dobrado
    assert!(t.contains("sc_ucomiss(sc_xf32(ctx->xmm[0], 0), sc_xf32(ctx->xmm[1], 0), ctx->mxcsr)"), "{t}");
    assert!(!t.lines().any(|l| !l.trim_start().starts_with("//") && l.contains("goto ")), "{t}");

    if !clang() {
        eprintln!("clang++ ausente; pulando compilação");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-typed-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("typed.cpp");
    std::fs::write(&src, t).unwrap();
    let out = Command::new("clang++")
        .args(["-std=c++20", "-O2", "-fsyntax-only", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1"])
        .args(["-Wall", "-Wextra", "-Wpedantic", "-Werror"])
        .arg("-I")
        .arg(inc())
        .arg(&src)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
}

/// `ucomiss` + `jne` dobrado vira `sc::jcc_ne(sc_ucomiss(...))`: executa os predicados de verdade
/// (NaN não ordenado: ZF=PF=CF=1 → `jne` não salta, `je`/`jp`/`jb`/`jbe` saltam).
#[test]
fn jcc_sobre_ucomiss_nan_executa() {
    if !clang() {
        eprintln!("clang++ ausente; pulando");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-typed-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("nan.cpp");
    std::fs::write(
        &src,
        r#"#include "sc_typed_rt.h"
#include <cmath>
#include <cstdio>
int main() {
    const float n = std::nanf(""), one = 1.0f, two = 2.0f;
    const uint32_t mx = 0x1F80;
    int bad = 0;
    auto chk = [&](bool got, bool want, const char *what) { if (got != want) { std::printf("FALHOU %s\n", what); ++bad; } };
    chk(sc::jcc_ne(sc_ucomiss(n, one, mx)), false, "NaN jne");
    chk(sc::jcc_e(sc_ucomiss(n, one, mx)), true, "NaN je");
    chk(sc::jcc_p(sc_ucomiss(n, one, mx)), true, "NaN jp");
    chk(sc::jcc_b(sc_ucomiss(n, one, mx)), true, "NaN jb");
    chk(sc::jcc_be(sc_ucomiss(n, one, mx)), true, "NaN jbe");
    chk(sc::jcc_a(sc_ucomiss(n, one, mx)), false, "NaN ja");
    chk(sc::jcc_ne(sc_ucomiss(one, two, mx)), true, "1 jne 2");
    chk(sc::jcc_b(sc_ucomiss(one, two, mx)), true, "1 jb 2");
    chk(sc::jcc_a(sc_ucomiss(two, one, mx)), true, "2 ja 1");
    chk(sc::jcc_e(sc_ucomiss(one, one, mx)), true, "1 je 1");
    chk(sc::jcc_p(sc_ucomiss(one, one, mx)), false, "1 jp 1");
    // cmp inteiro: sinal (jl/jg) e sem sinal (jb/ja) a partir das mesmas flags do lifter
    chk(sc::jcc_l(sc_flags_sub32(0xFFFFFFFFu, 1u)), true, "-1 jl 1");
    chk(sc::jcc_b(sc_flags_sub32(0xFFFFFFFFu, 1u)), false, "0xffffffff jb 1");
    chk(sc::jcc_g(sc_flags_sub8(0x7F, 0x80)), true, "127 jg -128");
    return bad;
}
"#,
    )
    .unwrap();
    let exe = dir.join("nan");
    let out = Command::new("clang++")
        .args(["-std=c++20", "-O2", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1", "-Wall", "-Wextra", "-Werror"])
        .arg("-I")
        .arg(inc())
        .arg(&src)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let r = Command::new(&exe).output().unwrap();
    assert!(r.status.success(), "{}", String::from_utf8_lossy(&r.stdout));
}

const F_TPL: u64 = TEXT + 0x78; // eastl::vector<int>::clear() (desalinhada)
const CLASS_FILE: &str = "GlassBox/GBApp/GB_cFoo.cpp";

fn split_inputs() -> (Input, Program, overrides::Overrides) {
    let names: [(u64, &str); 4] = [
        (F_UPD, "__ZN2GB4cFoo6UpdateEv"),
        (F_LOOP, "__ZN2GB4cFooC2Ev"),
        (F_FP, "__ZNK2GB4cFoo8GetCountEv"),
        (F_TPL, "__ZN5eastl6vectorIiNS_9allocatorEE5clearEv"),
    ];
    let src = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBApp/source/GBFoo.cpp".to_string();
    let funcs: BTreeMap<u64, Func> = names
        .iter()
        .map(|&(a, n)| (a, Func { addr: a, size: 0x8, name: n.into(), source_path: src.clone(), module: "GlassBox/GBApp".into(), aligned16: a & 0xF == 0 }))
        .collect();
    let inp = Input {
        meta: Meta {
            image_base: 0x1_0000_0000,
            text_vmaddr: TEXT,
            text_size: 0x80,
            functions: Some(4),
            unaligned_functions: Some(1),
            jump_tables: Some(0),
            imports: Some(0),
            binary_sha256: "00".repeat(32),
        },
        funcs,
        jump_tables: BTreeMap::new(),
        imports: 0,
    };
    let mut c = code();
    c[0x78] = 0xC3; // ret
    let prog = Program::synthetic(TEXT, c, &names, vec![]);
    let ovs = overrides::validate(&overrides::parse_str("").unwrap(), &inp.funcs).unwrap();
    (inp, prog, ovs)
}

#[test]
fn split_by_class_arquivos_ordem_d1_e_compila() {
    let (inp, prog, ovs) = split_inputs();
    let ann = annotations();
    let o = |jobs, split| EmitOptions { split_by_class: split, ..opts(jobs, Some(ann.clone()), true) };
    let base = game::generate(&inp, &prog, &ovs, &o(1, false)).unwrap();
    let s1 = game::generate(&inp, &prog, &ovs, &o(1, true)).unwrap();
    let s4 = game::generate(&inp, &prog, &ovs, &o(4, true)).unwrap();
    assert_eq!(s1.files, s4.files, "D1: --split-by-class com 4 threads ≠ com 1");
    let st = s1.stats.split.clone().unwrap();
    assert_eq!((st.classes, st.class_files, st.class_funcs, st.module_files, st.module_funcs), (1, 1, 3, 1, 1), "{st:?}");
    // dispatch_table / oracle_overrides iguais; sources.cmake com os dois .cpp
    assert_eq!(s1.files["dispatch_table.cpp"], base.files["dispatch_table.cpp"]);
    assert_eq!(s1.files["oracle_overrides.cpp"], base.files["oracle_overrides.cpp"]);
    let cm = &s1.files["sources.cmake"];
    assert!(cm.contains(CLASS_FILE) && cm.contains(FILE), "{cm}");
    assert_eq!(s1.report.lifted, base.report.lifted);
    // classe: ctor → getter → demais; template eastl fica no arquivo da fonte original
    let c = &s1.files[CLASS_FILE];
    let pos = |a: u64| c.find(&format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{")).unwrap_or_else(|| panic!("{a:#x} fora de {CLASS_FILE}:\n{c}"));
    assert!(pos(F_LOOP) < pos(F_FP) && pos(F_FP) < pos(F_UPD), "{c}");
    let m = &s1.files[FILE];
    assert!(m.contains(&format!("extern \"C\" void sc_fn_{F_TPL:x}(CpuCtx *ctx) {{")), "{m}");
    assert!(!m.contains(&format!("extern \"C\" void sc_fn_{F_UPD:x}(CpuCtx *ctx) {{")), "{m}");
    // cada função definida uma vez, com o mesmo corpo do --typed sem split
    for a in [F_UPD, F_LOOP, F_FP, F_TPL] {
        let head = format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{");
        let body = |t: &str| t.find(&head).map(|i| t[i..].split("\n}\n").next().unwrap().to_string());
        let b0 = base.files.values().find_map(|t| body(t)).unwrap();
        let n = s1.files.values().filter(|t| t.contains(&head)).count();
        assert_eq!(n, 1, "{a:#x}");
        assert_eq!(s1.files.values().find_map(|t| body(t)).unwrap(), b0, "{a:#x}");
    }
    if !clang() {
        eprintln!("clang++ ausente; pulando compilação");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-typed-tests");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, text) in [("split_class.cpp", c), ("split_module.cpp", m)] {
        let src = dir.join(name);
        std::fs::write(&src, text).unwrap();
        let out = Command::new("clang++")
            .args(["-std=c++20", "-O2", "-fsyntax-only", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1"])
            .args(["-Wall", "-Wextra", "-Wpedantic", "-Werror"])
            .arg("-I")
            .arg(inc())
            .arg(&src)
            .output()
            .unwrap();
        assert!(out.status.success(), "{name}: {}", String::from_utf8_lossy(&out.stderr));
    }
}
