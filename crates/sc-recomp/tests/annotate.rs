//! Testes do Passo 5.1 no `sc-recomp emit`: `--annotate`/`--classes` (só comentários) e
//! `--trace-vcall` (chamadas `sc_trace_vcall*` atrás de `#ifdef SC_TRACE_VCALL`), sobre código
//! `x86_64` real num programa sintético.
//!
//! - D1: árvore anotada idêntica com 1 e 4 threads;
//! - regressão zero: [`annotate::strip`] da árvore anotada == árvore sem anotação, arquivo a arquivo;
//! - conteúdo: banner de classe, `this+0x..` com tipo provado (inclusive via cópia `mov rbx, rdi`
//!   que sobrevive ao `call`), nenhum `this` em `rdi` depois do `call`, `// vcall slot`, FNV;
//! - trace: linhas só com `--trace-vcall`; compila com e sem `-DSC_TRACE_VCALL`.

use sc_recomp::annotate::{self, Annotations};
use sc_recomp::game::{self, EmitOptions};
use sc_recomp::lift::Program;
use sc_recomp::model::{Func, Input, Meta};
use sc_recomp::overrides;
use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

const TEXT: u64 = 0x1_0000_1000;
const F_TICK: u64 = TEXT; // método GB::cFoo::Update()
const F_FREE: u64 = TEXT + 0x20; // alvo do slot 3 da vtable de GB::cFoo (assinatura vem do slot)
const SITE_VCALL: u64 = TEXT + 0x11; // call [rax+0x18]
const SITE_FNV: u64 = TEXT + 0x9; // mov esi, 0x494f8678
const SITE_CALLREG: u64 = TEXT + 0x1a; // call rax

fn code() -> Vec<u8> {
    let mut c = vec![0xCCu8; 0x30];
    let f: &[u8] = &[
        0x48, 0x89, 0xFB, // 0x00 mov rbx, rdi
        0x48, 0x8B, 0x07, // 0x03 mov rax, [rdi]          this+0x0 (vptr)
        0x8B, 0x4B, 0x10, // 0x06 mov ecx, [rbx+0x10]     this+0x10 via rbx
        0xBE, 0x78, 0x86, 0x4F, 0x49, // 0x09 mov esi, 0x494f8678 (FNV-1 "environment")
        0x48, 0x89, 0xDF, // 0x0e mov rdi, rbx
        0xFF, 0x50, 0x18, // 0x11 call [rax+0x18]         vcall slot 3
        0x8B, 0x53, 0x10, // 0x14 mov edx, [rbx+0x10]     rbx sobrevive ao call → this
        0x8B, 0x47, 0x10, // 0x17 mov eax, [rdi+0x10]     rdi morto pelo call → sem anotação
        0xFF, 0xD0, // 0x1a call rax
        0xC3, // 0x1c ret
    ];
    c[..f.len()].copy_from_slice(f);
    c[0x20] = 0xC3;
    c
}

const NAMES: [(u64, &str); 2] = [(F_TICK, "__ZN2GB4cFoo6UpdateEv"), (F_FREE, "_free_fn")];

fn inputs() -> (Input, Program, overrides::Overrides) {
    let src = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBApp/source/GBFoo.cpp".to_string();
    let funcs: BTreeMap<u64, Func> = NAMES
        .iter()
        .map(|&(a, n)| (a, Func { addr: a, size: 0x1d, name: n.into(), source_path: src.clone(), module: "GlassBox/GBApp".into(), aligned16: a & 0xF == 0 }))
        .collect();
    let inp = Input {
        meta: Meta {
            image_base: 0x1_0000_0000,
            text_vmaddr: TEXT,
            text_size: 0x30,
            functions: Some(2),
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

fn annotations() -> Annotations {
    let vcalls = format!(
        r#"{{"format":"sc-analyze types v1","vcalls":{{
"{SITE_VCALL:#x}":{{"slot_idx":3,"slot_offset":"0x18","receiver_desc":"arg0","receiver_type":"GB::cFoo","candidates":["GB::cFoo"],"cand_count":1,"resolved_sig":"GB::cFoo::Tick()","target":"0x100001020","confidence":"vptr_trace","func":"{F_TICK:#x}"}},
"{SITE_CALLREG:#x}":{{"slot_idx":5,"slot_offset":"0x28","receiver_desc":"x","receiver_type":null,"candidates":["A::X","B::Y","A::X","C::Z","D::W"],"cand_count":7,"resolved_sig":null,"target":null,"confidence":"multi","func":"{F_TICK:#x}"}}
}},"consts":{{
"{SITE_FNV:#x}":{{"hash_hex":"0x494f8678","fnv_name":"environment","algo":"fnv1","case":"exact","source":"cstring","insn":"mov","func":"{F_TICK:#x}"}}
}}}}"#
    );
    let classes = format!(
        r#"{{"format":"sc-analyze types v1","classes":[
{{"name":"GB::cBar","module":null,"source":null,"sizeof":null,"vtables":[],"bases":[],"estimated_base":null,"fields":[],"methods":[]}},
{{"name":"GB::cFoo","module":"GlassBox/GBApp","source":null,"sizeof":{{"value":"0x40","evidence":[],"conflicts":[]}},
"vtables":[{{"vtable":"0x100f00000","symbol":"__ZTVN2GB4cFooE","sub_offset":"0x0","point":"0x100f00010","slots":[[3,"func","0x100001020","GB::cFoo::Tick()"]]}}],
"bases":[],"estimated_base":null,
"fields":[
  {{"offset":"0x0","width":8,"raw":"ptr","reads":1,"writes":0,"indexed":0,"derefs":1,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}},
  {{"offset":"0x10","width":8,"raw":"ptr","reads":1,"writes":0,"indexed":0,"derefs":1,"via_ptr":0,"site":"0x0","type":"GB::cBar*","type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}}],
"methods":[["{F_TICK:#x}","GB::cFoo::Update()","certain",false]]}}
]}}"#
    );
    let mut a = Annotations::default();
    a.add_vcalls(&annotate::parse_json(&vcalls).unwrap()).unwrap();
    a.add_classes(&annotate::parse_json(&classes).unwrap()).unwrap();
    a
}

fn opts(jobs: usize, ann: Option<Arc<Annotations>>, trace: bool) -> EmitOptions {
    let mut o = EmitOptions { jobs, annotate: ann, ..EmitOptions::default() };
    o.lift.trace_vcall = trace;
    o
}

const FILE: &str = "GlassBox/GBApp/source/GBFoo.cpp";

#[test]
fn annotate_so_comentarios_deterministico() {
    let (inp, prog, ovs) = inputs();
    let ann = Arc::new(annotations());
    let plain = game::generate(&inp, &prog, &ovs, &opts(1, None, false)).unwrap();
    let a1 = game::generate(&inp, &prog, &ovs, &opts(1, Some(ann.clone()), false)).unwrap();
    let a4 = game::generate(&inp, &prog, &ovs, &opts(4, Some(ann.clone()), false)).unwrap();
    assert_eq!(a1.files, a4.files, "D1: árvore anotada com 4 threads ≠ com 1");
    assert_eq!(a1.stats.ann, a4.stats.ann);
    assert_eq!(plain.files.keys().collect::<Vec<_>>(), a1.files.keys().collect::<Vec<_>>());
    for (p, t) in &a1.files {
        assert_eq!(annotate::strip(t), plain.files[p], "{p}: strip(anotado) ≠ sem anotação");
    }

    let t = &a1.files[FILE];
    assert!(t.contains("// [5.1] assinatura: GB::cFoo::Update()\n"), "{t}");
    assert!(t.contains("// [5.1] modulo: GlassBox/GBApp\n"), "{t}");
    assert!(t.contains("// [5.1] classe GB::cFoo (sizeof=0x40) | metodo certain | campos provados acessados: +0x10 GB::cBar*\n"), "{t}");
    assert!(t.contains("0x100001003: mov rax, [rdi] /* this+0x0: vptr */\n"), "{t}");
    let via_rbx = t.lines().find(|l| l.contains("0x100001006:")).unwrap();
    assert!(via_rbx.ends_with("/* this+0x10: GB::cBar* */"), "cópia mov rbx, rdi: {via_rbx}");
    // rbx (não volátil) continua `this` depois do call; rdi não.
    let after: Vec<&str> = t.lines().filter(|l| l.contains("0x100001014:") || l.contains("0x100001017:")).collect();
    assert_eq!(after.len(), 2, "{t}");
    assert!(after[0].ends_with("/* this+0x10: GB::cBar* */"), "{}", after[0]);
    assert!(!after[1].contains("/*"), "rdi depois do call não é this: {}", after[1]);
    assert!(t.contains("        // vcall slot 3 (+0x18): GB::cFoo::Tick() | receptor GB::cFoo [vptr_trace]\n"), "{t}");
    assert!(t.contains("        // vcall slot 5 (+0x28): candidatos A::X | B::Y | C::Z (+4 de 7) [multi]\n"), "{t}");
    assert!(t.contains("/* FNV-1 \"environment\" = 0x494f8678 */"), "{t}");
    // Alvo de slot de vtable: banner só com assinatura e módulo (sem classe/campos).
    let free_def = t.find(&format!("void sc_fn_{F_FREE:x}(CpuCtx *ctx) {{")).unwrap();
    let free_hdr = t[..free_def].rfind(&format!("// {F_FREE:#x} size=")).unwrap();
    let hdr = &t[free_hdr..free_def];
    assert!(hdr.contains("// [5.1] assinatura: GB::cFoo::Tick()\n// [5.1] modulo: GlassBox/GBApp\n"), "{hdr}");
    assert!(!hdr.contains("classe"), "{hdr}");
    assert!(!t[free_def..].contains("/*"), "{}", &t[free_def..]);

    let s = &a1.stats.ann;
    assert_eq!((s.banners, s.class_banners), (2, 1));
    assert_eq!((s.vcall_resolved, s.vcall_candidates, s.vcall_none), (1, 1, 0));
    assert_eq!((s.field_typed, s.field_raw, s.fnv), (2, 1, 1));
}

#[test]
fn trace_vcall_so_com_flag_e_compila() {
    let (inp, prog, ovs) = inputs();
    let plain = game::generate(&inp, &prog, &ovs, &opts(2, None, false)).unwrap();
    let tr = game::generate(&inp, &prog, &ovs, &opts(2, None, true)).unwrap();
    assert!(!plain.files[FILE].contains("SC_TRACE_VCALL"));
    let t = &tr.files[FILE];
    assert_eq!(tr.stats.vcall_traces, 2);
    assert!(t.contains("#ifdef SC_TRACE_VCALL\n#include \"sc_vptr_trace.h\"\n#endif\n"), "{t}");
    assert!(t.contains(&format!("        #ifdef SC_TRACE_VCALL\n        sc_trace_vcall_vptr(ctx, {SITE_VCALL:#x}ull, ctx->rax);\n        #endif\n")), "{t}");
    assert!(t.contains(&format!("sc_trace_vcall(ctx, {SITE_CALLREG:#x}ull);")), "{t}");

    let ok = Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("clang++ ausente; pulando compilação");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-annotate-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("trace.cpp");
    std::fs::write(&src, t).unwrap();
    let inc = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/include");
    for def in [None, Some("-DSC_TRACE_VCALL=1")] {
        let mut c = Command::new("clang++");
        c.args(["-std=c++20", "-fsyntax-only", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
            .arg("-I")
            .arg(&inc)
            .arg(&src);
        if let Some(d) = def {
            c.arg(d);
        }
        let out = c.output().unwrap();
        assert!(out.status.success(), "{def:?}: {}", String::from_utf8_lossy(&out.stderr));
    }
}

/// `--renames`: o campo ganha o nome legível no comentário inline e no banner; só comentários
/// (strip == sem anotação), D1 com 1 e 4 threads; entradas não aprovadas/sem classe são ignoradas;
/// vptr nunca é renomeado; sem renames a saída é a mesma de antes.
#[test]
fn renames_nome_legivel_so_comentarios() {
    let (inp, prog, ovs) = inputs();
    let base = Arc::new(annotations());
    let mut a = annotations();
    let toml = r#"
schema_version = 1
[[rename]]
scope = "GB::cFoo"
from = "m_0x10"
to = "mpBar"
status = "approved"
[[rename]]
scope = "GB::cFoo"
from = "m_0x0"
to = "mpVtableNaoUsar"
[[rename]]
scope = "GB::cFoo"
from = "m_0x10"
to = "mpOutro"
status = "proposed"
[[rename]]
scope = "GB::cNaoExiste"
from = "m_0x8"
to = "mnX"
[[const_name]]
scope = "GB::cFoo"
value = "0x7"
name = "kSete"
"#;
    assert_eq!(a.add_renames(toml).unwrap(), (2, 1, 1));
    assert!(a.add_renames("[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x10\"\nto = \"x y\"\n").is_err(), "identificador inválido");
    let ren = Arc::new(a);
    let plain = game::generate(&inp, &prog, &ovs, &opts(1, None, false)).unwrap();
    let old = game::generate(&inp, &prog, &ovs, &opts(1, Some(base), false)).unwrap();
    let r1 = game::generate(&inp, &prog, &ovs, &opts(1, Some(ren.clone()), false)).unwrap();
    let r4 = game::generate(&inp, &prog, &ovs, &opts(4, Some(ren), false)).unwrap();
    assert_eq!(r1.files, r4.files, "D1 com --renames");
    for (p, t) in &r1.files {
        assert_eq!(annotate::strip(t), plain.files[p], "{p}: strip(anotado com nomes) ≠ sem anotação");
    }
    let t = &r1.files[FILE];
    assert!(t.contains("// [5.1] classe GB::cFoo (sizeof=0x40) | metodo certain | campos: mpBar (+0x10: GB::cBar*)\n"), "{t}");
    let via_rbx = t.lines().find(|l| l.contains("0x100001006:")).unwrap();
    assert!(via_rbx.ends_with("/* this->mpBar (+0x10): GB::cBar* */"), "{via_rbx}");
    assert!(t.contains("0x100001003: mov rax, [rdi] /* this+0x0: vptr */\n"), "vptr não recebe nome: {t}");
    assert_eq!(r1.stats.ann.field_named, 2);
    assert_eq!(old.stats.ann.field_named, 0);
    // Sem nomes, o texto é o de antes (formato `campos provados acessados`).
    assert!(old.files[FILE].contains("campos provados acessados: +0x10 GB::cBar*"));
}
