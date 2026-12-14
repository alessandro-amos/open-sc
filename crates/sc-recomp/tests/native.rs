//! Passo 5.2b (`emit --typed --native-sig`) pela árvore inteira (`game::generate`), num programa
//! sintético com código `x86_64` real:
//! - folha sem `CpuCtx*` (`static uint8_t GB_cFoo_IsRunning(uint64_t pThis)`, `self->campo`, + adaptador que
//!   preserva os bits altos de `rax`);
//! - chamadas com argumentos inteiros (`rdi`, `rsi`) e float (`xmm0` no `ctx`);
//! - retorno em `rax`/`rdx`/`xmm0`, early return de uma linha, frame via `sp`, `vcall` com
//!   argumentos, callee-saved nunca tocados no `ctx`, tail call → `--typed` byte a byte;
//! - D1 (1 e 4 threads), `-Werror`, e **execução diferencial**: o mesmo driver roda a árvore
//!   `--typed` e a `--native-sig` e o estado observável (rax, rdx onde lido, callee-saved, rsp,
//!   xmm, memória do objeto e do frame) tem que ser idêntico.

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
const FILE: &str = "GlassBox/GBApp/source/GBFoo.cpp";

const F_LEAF: u64 = TEXT; // GB::cFoo::IsRunning() const
const F_G: u64 = TEXT + 0x20;
const F_CALL: u64 = TEXT + 0x40;
const F_PAIR: u64 = TEXT + 0x70;
const F_USEPAIR: u64 = TEXT + 0x80;
const F_EARLY: u64 = TEXT + 0x90;
const F_FRAME: u64 = TEXT + 0xA0;
const F_VCALL: u64 = TEXT + 0xC0;
const F_V: u64 = TEXT + 0xD0;
const F_TAIL: u64 = TEXT + 0xE0;

const NAMES: [(u64, &str); 10] = [
    (F_LEAF, "__ZNK2GB4cFoo9IsRunningEv"),
    (F_G, "_soma2"),
    (F_CALL, "_chama"),
    (F_PAIR, "_par"),
    (F_USEPAIR, "_usa_par"),
    (F_EARLY, "_cedo"),
    (F_FRAME, "_frame"),
    (F_VCALL, "_vcall"),
    (F_V, "_v"),
    (F_TAIL, "_cauda"),
];

fn code() -> Vec<u8> {
    let mut c = vec![0xCCu8; 0x100];
    let mut put = |a: u64, b: &[u8]| {
        let o = (a - TEXT) as usize;
        c[o..o + b.len()].copy_from_slice(b);
    };
    put(
        F_LEAF,
        &[
            0x55, // push rbp
            0x48, 0x89, 0xE5, // mov rbp, rsp
            0x8A, 0x47, 0x10, // mov al, [rdi+0x10]
            0x5D, // pop rbp
            0xC3, // ret
        ],
    );
    put(
        F_G,
        &[
            0x8D, 0x04, 0x37, // lea eax, [rdi+rsi]
            0xF3, 0x0F, 0x58, 0xC0, // addss xmm0, xmm0
            0xC3, // ret
        ],
    );
    put(
        F_CALL,
        &[
            0x55, // 0x40 push rbp
            0x48, 0x89, 0xE5, // 0x41 mov rbp, rsp
            0x53, // 0x44 push rbx
            0x50, // 0x45 push rax (alinhamento)
            0x48, 0x89, 0xFB, // 0x46 mov rbx, rdi
            0xBF, 0x05, 0x00, 0x00, 0x00, // 0x49 mov edi, 5
            0x8B, 0x73, 0x18, // 0x4e mov esi, [rbx+0x18]
            0xF3, 0x0F, 0x10, 0x43, 0x14, // 0x51 movss xmm0, [rbx+0x14]
            0xE8, 0xC5, 0xFF, 0xFF, 0xFF, // 0x56 call F_G
            0x03, 0x43, 0x10, // 0x5b add eax, [rbx+0x10]
            0x48, 0x83, 0xC4, 0x08, // 0x5e add rsp, 8
            0x5B, // 0x62 pop rbx
            0x5D, // 0x63 pop rbp
            0xC3, // 0x64 ret
        ],
    );
    put(
        F_PAIR,
        &[
            0x48, 0x89, 0xF8, // mov rax, rdi
            0x48, 0x89, 0xF2, // mov rdx, rsi
            0xC3, // ret
        ],
    );
    put(
        F_USEPAIR,
        &[
            0x50, // 0x80 push rax
            0xE8, 0xEA, 0xFF, 0xFF, 0xFF, // 0x81 call F_PAIR
            0x48, 0x01, 0xD0, // 0x86 add rax, rdx
            0x59, // 0x89 pop rcx
            0xC3, // 0x8a ret
        ],
    );
    put(
        F_EARLY,
        &[
            0x48, 0x85, 0xFF, // 0x90 test rdi, rdi
            0x74, 0x08, // 0x93 je 0x9d
            0x50, // 0x95 push rax
            0xE8, 0xD5, 0xFF, 0xFF, 0xFF, // 0x96 call F_PAIR
            0x59, // 0x9b pop rcx
            0xC3, // 0x9c ret
            0x31, 0xC0, // 0x9d xor eax, eax
            0xC3, // 0x9f ret
        ],
    );
    put(
        F_FRAME,
        &[
            0x48, 0x83, 0xEC, 0x18, // 0xa0 sub rsp, 0x18
            0x48, 0x89, 0x7C, 0x24, 0x08, // 0xa4 mov [rsp+8], rdi
            0xE8, 0xC2, 0xFF, 0xFF, 0xFF, // 0xa9 call F_PAIR
            0x48, 0x8B, 0x44, 0x24, 0x08, // 0xae mov rax, [rsp+8]
            0x48, 0x83, 0xC4, 0x18, // 0xb3 add rsp, 0x18
            0xC3, // 0xb7 ret
        ],
    );
    put(
        F_VCALL,
        &[
            0x50, // 0xc0 push rax
            0x48, 0x8B, 0x07, // 0xc1 mov rax, [rdi]
            0xBE, 0x03, 0x00, 0x00, 0x00, // 0xc4 mov esi, 3
            0xFF, 0x50, 0x18, // 0xc9 call [rax+0x18]
            0x59, // 0xcc pop rcx
            0xC3, // 0xcd ret
        ],
    );
    put(
        F_V,
        &[
            0x8B, 0x47, 0x10, // mov eax, [rdi+0x10]
            0x01, 0xF0, // add eax, esi
            0xC3, // ret
        ],
    );
    put(F_TAIL, &[0xE9, 0x8B, 0xFF, 0xFF, 0xFF]); // jmp F_PAIR
    c
}

fn inputs() -> (Input, Program, overrides::Overrides) {
    let src = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBApp/source/GBFoo.cpp".to_string();
    let funcs: BTreeMap<u64, Func> = NAMES
        .iter()
        .map(|&(a, n)| (a, Func { addr: a, size: 0x10, name: n.into(), source_path: src.clone(), module: "GlassBox/GBApp".into(), aligned16: a & 0xF == 0 }))
        .collect();
    let inp = Input {
        meta: Meta {
            image_base: 0x1_0000_0000,
            text_vmaddr: TEXT,
            text_size: 0x100,
            functions: Some(NAMES.len() as u64),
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
"vtables":[],"bases":[],"estimated_base":null,
"fields":[
  {{"offset":"0x10","width":1,"raw":"bool","reads":1,"writes":0,"indexed":0,"derefs":0,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}}],
"methods":[["{F_LEAF:#x}","GB::cFoo::IsRunning() const","certain",false]]}}
]}}"#
    );
    let mut a = Annotations::default();
    a.add_classes(&annotate::parse_json(&classes).unwrap()).unwrap();
    a.add_renames("[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x10\"\nto = \"mbIsRunning\"\n").unwrap();
    Arc::new(a)
}

fn opts(jobs: usize, native: bool) -> EmitOptions {
    let ann = annotations();
    let mut t = TypedCtx::new(Some(ann.clone()), None);
    t.native_sig = native;
    EmitOptions { jobs, annotate: Some(ann), typed: Some(Arc::new(t)), ..EmitOptions::default() }
}

/// Corpo de uma função (`static ... Nome(` até a `}` da coluna 0) e o adaptador `sc_fn_<a>`.
fn native_fn(t: &str, name: &str) -> String {
    let k = t.find(&format!(" {name}(")).unwrap_or_else(|| panic!("{name} ausente:\n{t}"));
    let st = t[..k].rfind('\n').map_or(0, |x| x + 1);
    let en = t[k..].find("\n}\n").unwrap() + k + 3;
    t[st..en].to_string()
}

fn adapter(t: &str, a: u64) -> String {
    let h = format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{\n");
    let k = t.find(&h).unwrap_or_else(|| panic!("adaptador {a:x} ausente:\n{t}"));
    let en = t[k..].find("\n}\n").unwrap() + k + 3;
    t[k..en].to_string()
}

#[test]
fn native_sig_formas_d1_e_fallback() {
    let (inp, prog, ovs) = inputs();
    let n1 = game::generate(&inp, &prog, &ovs, &opts(1, true)).unwrap();
    let n4 = game::generate(&inp, &prog, &ovs, &opts(4, true)).unwrap();
    assert_eq!(n1.files, n4.files, "D1: --native-sig com 4 threads ≠ com 1");
    let ty = game::generate(&inp, &prog, &ovs, &opts(1, false)).unwrap();
    for (p, t) in &ty.files {
        if p != FILE {
            assert_eq!(&n1.files[p], t, "fora do .cpp de funções nada muda: {p}");
        }
    }
    let s = &n1.stats.typed;
    assert_eq!((s.native, s.native_fallback), (9, 1), "{:?}", n1.stats.native_fallback);
    assert!(n1.stats.native_fallback.keys().any(|k| k.contains("tail call")), "{:?}", n1.stats.native_fallback);
    let t = &n1.files[FILE];

    // folha sem CpuCtx: parâmetro `pThis` + visão `self` (self->campo), retorno uint8_t, adaptador
    // preserva o resto de rax
    let leaf = native_fn(t, "GB_cFoo_IsRunning");
    assert!(leaf.starts_with("static uint8_t GB_cFoo_IsRunning(uint64_t pThis) {\n    const ScView_GB_cFoo self{pThis}; // this: GB::cFoo*\n"), "{leaf}");
    assert!(leaf.contains("    return self->mbIsRunning;\n"), "{leaf}");
    assert!(t.contains("namespace {\nstruct ScView_GB_cFoo { // GB::cFoo\n"), "struct da visão no topo do .cpp");
    assert!(!leaf.contains("ctx"), "folha sem CpuCtx: {leaf}");
    assert_eq!(
        adapter(t, F_LEAF),
        "extern \"C\" void sc_fn_100001000(CpuCtx *ctx) {\n    ctx->rax = (ctx->rax & ~0xFFull) | GB_cFoo_IsRunning(ctx->rdi); // demais bits de rax: os da entrada\n    ctx->rsp += 8; // ret\n}\n"
    );

    // chamada com argumentos int (rdi = 5, rsi = campo) e float (xmm0 no ctx); callee-saved locais
    let call = native_fn(t, "fn_chama");
    assert!(call.contains("rax = sc::call(ctx, sc_fn_100001020, 0x105bull, 0x5u, sc_load32(rdi + 0x18ull));") || call.contains("sc::call(ctx, sc_fn_100001020, 0x105bull, "), "{call}");
    assert!(call.contains("xmm0 = "), "{call}");
    for bad in ["ctx->rbx", "ctx->rbp", "ctx->rsp", "sc::push", "sc::pop", "sc_push", "sc_pop"] {
        assert!(!call.contains(bad), "{bad} no corpo nativo: {call}");
    }
    assert!(adapter(t, F_CALL).contains("    ctx->rsp -= 0x18; //"), "{}", adapter(t, F_CALL));
    assert!(adapter(t, F_CALL).contains("    ctx->rsp += 0x20; //"), "{}", adapter(t, F_CALL));
    let g = native_fn(t, "fn_soma2");
    assert!(g.starts_with("static uint64_t fn_soma2(CpuCtx *ctx, uint64_t rdi, uint64_t rsi) {\n"), "{g}");

    // retorno em rax + rdx (o chamador lê rdx depois do call)
    let pair = native_fn(t, "fn_par");
    assert!(pair.contains("    ctx->rdx = rsi;\n    return rdi;\n"), "{pair}");
    let up = native_fn(t, "fn_usa_par");
    assert!(up.contains("rax = sc::call(ctx, sc_fn_100001070, 0x1086ull);"), "{up}");
    assert!(up.contains("rdx = ctx->rdx;"), "{up}");

    // early return de uma linha
    let early = native_fn(t, "fn_cedo");
    assert!(early.contains(" == 0) {\n        return 0;\n    }\n"), "{early}");

    // frame via sp (rsp da entrada), adaptador com a mesma altura de pilha nos calls
    let fr = native_fn(t, "fn_frame");
    assert!(fr.contains("(sp - 0x10ull, rdi);"), "{fr}");
    assert!(fr.contains("return sc_load64(sp - 0x10ull);") || fr.contains("return sc_load_stack64(sp - 0x10ull);"), "{fr}");
    let fa = adapter(t, F_FRAME);
    assert!(fa.contains("    const uint64_t sp = ctx->rsp;"), "{fa}");
    assert!(fa.contains("    ctx->rsp -= 0x18;"), "{fa}");

    // vcall com argumentos (carga da vtable dobrada)
    let vc = native_fn(t, "fn_vcall");
    assert!(vc.contains("sc::vcall(ctx, rdi, 0x18ull, 0x10ccull, rdi, 0x3u);") || vc.contains("sc::vcall(ctx, rdi, 0x18ull, 0x10ccull, rdi, 3"), "{vc}");

    // tail call: fica no --typed, byte a byte
    let tail = |x: &str| {
        let k = x.find("// 0x1000010e0 ").unwrap();
        x[k..].to_string()
    };
    assert_eq!(tail(t), tail(&ty.files[FILE]), "fallback = --typed byte a byte");

    if !clang() {
        eprintln!("clang++ ausente; pulando compilação");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-native-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let src = dir.join("native.cpp");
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

fn clang() -> bool {
    Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success())
}

fn inc() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../runtime/include")
}

/// Driver: executa cada função a partir de um estado inicial fixo e imprime o estado observável
/// (ponteiros como `obj+K`/`stk+K`, independentes do endereço de carga).
const DRIVER: &str = r#"
#include <cstdio>
#include <cstdlib>
#include <cstring>
ScDispatchState g_sc_dispatch;
extern "C" ScFn sc_dispatch_slow(CpuCtx *, uint64_t a) { std::printf("dispatch_slow %llx\n", (unsigned long long)a); std::exit(3); }
extern "C" void sc_dispatch_fail(CpuCtx *, uint64_t, const char *) { std::exit(4); }
extern "C" void sc_trap_noreturn(CpuCtx *, uint64_t) { std::exit(5); }
extern "C" void sc_trap_invalid_switch(CpuCtx *, uint64_t, uint64_t) { std::exit(6); }
extern "C" void sc_trap_ud2(CpuCtx *, uint64_t) { std::exit(7); }
extern "C" void sc_trap_int3(CpuCtx *, uint64_t) { std::exit(8); }
extern "C" void sc_trap_divide(CpuCtx *, uint64_t) { std::exit(9); }
extern "C" void sc_trap_unsupported(CpuCtx *, uint64_t, const char *) { std::exit(10); }

struct alignas(16) Obj { uint64_t vptr; uint64_t pad; uint32_t f10; float f14; uint32_t f18; uint32_t f1c; };
static Obj obj;
static uint64_t vtbl[8];
alignas(16) static uint8_t fake_text[0x100];
static ScFn table[0x10];
alignas(16) static uint8_t stack_mem[1 << 16];
static uint64_t rsp0;

static void pv(const char *n, uint64_t v) {
    const uint64_t o = reinterpret_cast<uint64_t>(&obj), s = reinterpret_cast<uint64_t>(stack_mem);
    if (v >= o && v < o + sizeof(obj)) std::printf(" %s=obj+%llx", n, (unsigned long long)(v - o));
    else if (v >= s && v < s + sizeof(stack_mem)) std::printf(" %s=stk%+lld", n, (long long)(v - rsp0));
    else std::printf(" %s=%llx", n, (unsigned long long)v);
}

static void run(const char *name, ScFn f, uint64_t rdi, uint64_t rsi, bool show_rdx, bool show_frame = false) {
    obj = Obj{reinterpret_cast<uint64_t>(vtbl), 0, 0x11223344u, 1.5f, 7u, 0};
    std::memset(stack_mem, 0x5A, sizeof(stack_mem));
    CpuCtx c;
    c.rax = 0xAAAAAAAAAAAAAAAAull; c.rcx = 0xC1C1C1C1C1C1C1C1ull; c.rdx = 0xD1D1D1D1D1D1D1D1ull;
    c.rbx = 0xB1B1B1B1B1B1B1B1ull; c.rbp = 0xB2B2B2B2B2B2B2B2ull; c.rsi = rsi; c.rdi = rdi;
    c.r8 = 0x8888; c.r9 = 0x9999; c.r10 = 0x1010; c.r11 = 0x1111;
    c.r12 = 0x1212121212121212ull; c.r13 = 0x1313131313131313ull; c.r14 = 0x1414141414141414ull; c.r15 = 0x1515151515151515ull;
    c.rsp = reinterpret_cast<uint64_t>(stack_mem) + sizeof(stack_mem) - 0x1000 - 8;
    rsp0 = c.rsp;
    std::memcpy(&c.xmm[0], "\x00\x00\x20\x40", 4); // 2.5f
    f(&c);
    std::printf("%s:", name);
    pv("rax", c.rax);
    if (show_rdx) pv("rdx", c.rdx);
    pv("rbx", c.rbx); pv("rbp", c.rbp); pv("r12", c.r12); pv("r13", c.r13); pv("r14", c.r14); pv("r15", c.r15);
    std::printf(" rsp=%+lld", (long long)(c.rsp - rsp0));
    for (int i = 0; i < 16; ++i) std::printf(" x%d=%llx.%llx", i, (unsigned long long)c.xmm[i].u64[1], (unsigned long long)c.xmm[i].u64[0]);
    std::printf(" obj=%x,%x,%x,%x", obj.f10, obj.f18, obj.f1c, (unsigned)obj.pad);
    if (show_frame) { // local do frame (os slots de push eliminados não são comparados)
        uint64_t local = 0;
        std::memcpy(&local, reinterpret_cast<void *>(rsp0 - 0x10), 8);
        pv("frame", local);
    }
    std::printf("\n");
}

int main() {
    g_sc_dispatch.text_lo = reinterpret_cast<uint64_t>(fake_text);
    g_sc_dispatch.text_hi = g_sc_dispatch.text_lo + sizeof(fake_text);
    g_sc_dispatch.text_table = table;
    g_sc_dispatch.text_table_len = 0x10;
    table[0xD] = sc_fn_1000010d0;
    vtbl[3] = g_sc_dispatch.text_lo + 0xD0;
    const uint64_t o = reinterpret_cast<uint64_t>(&obj);
    run("leaf", sc_fn_100001000, o, 0x33, false);
    run("call", sc_fn_100001040, o, 0x33, false);
    run("pair", sc_fn_100001070, o, 0x77, true);
    run("usepair", sc_fn_100001080, o, 0x10, true);
    run("early0", sc_fn_100001090, 0, 0x10, false);
    run("early1", sc_fn_100001090, o, 0x10, true);
    run("frame", sc_fn_1000010a0, o, 0x10, true, true);
    run("vcall", sc_fn_1000010c0, o, 0x10, false);
    run("tail", sc_fn_1000010e0, o, 0x55, true);
    return 0;
}
"#;

#[test]
fn native_executa_igual_ao_typed() {
    if !clang() {
        eprintln!("clang++ ausente; pulando");
        return;
    }
    let (inp, prog, ovs) = inputs();
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-native-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let mut outs = Vec::new();
    for (tag, native) in [("typed", false), ("native", true)] {
        let r = game::generate(&inp, &prog, &ovs, &opts(1, native)).unwrap();
        let src = dir.join(format!("exec_{tag}.cpp"));
        std::fs::write(&src, format!("{}{DRIVER}", r.files[FILE])).unwrap();
        let exe = dir.join(format!("exec_{tag}"));
        let out = Command::new("clang++")
            .args(["-std=c++20", "-O2", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1", "-Wall", "-Wextra", "-Werror"])
            .args(["-Wno-unused-function"])
            .arg("-I")
            .arg(inc())
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(out.status.success(), "{tag}: {}", String::from_utf8_lossy(&out.stderr));
        let run = Command::new(&exe).output().unwrap();
        assert!(run.status.success(), "{tag}: status {:?}\n{}", run.status, String::from_utf8_lossy(&run.stdout));
        outs.push(String::from_utf8(run.stdout).unwrap());
    }
    assert_eq!(outs[0], outs[1], "estado observável --typed ≠ --native-sig");
    let o = &outs[1];
    // valores esperados (independentes de endereço)
    assert!(o.contains("leaf: rax=aaaaaaaaaaaaaa44 "), "{o}");
    assert!(o.contains("call: rax=11223350 "), "5 + 7 + 0x11223344: {o}");
    assert!(o.contains("pair: rax=obj+0 rdx=77 "), "{o}");
    assert!(o.contains("usepair: rax=obj+10 "), "{o}");
    assert!(o.contains("early0: rax=0 "), "{o}");
    assert!(o.contains("frame: rax=obj+0 "), "{o}");
    assert!(o.contains("vcall: rax=11223347 "), "0x11223344 + 3: {o}");
    for l in o.lines() {
        assert!(l.contains(" rbx=b1b1b1b1b1b1b1b1 rbp=b2b2b2b2b2b2b2b2 r12=1212121212121212 r13=1313131313131313 r14=1414141414141414 r15=1515151515151515 rsp=+8 "), "callee-saved/rsp: {l}");
    }
    assert!(o.contains("call: ") && o.lines().find(|l| l.starts_with("call:")).unwrap().contains(" x0=0.40400000 "), "xmm0 = 1.5f + 1.5f = 3.0f: {o}");
}

/// Passo 5.4b (`--local-renames`): renomeio alfa dos locais de registrador.
fn opts_lr(jobs: usize, lr: &str) -> EmitOptions {
    let ann = annotations();
    let mut t = TypedCtx::new(Some(ann.clone()), None);
    t.native_sig = true;
    t.local_renames = Some(Arc::new(sc_recomp::typed::local_renames::LocalRenames::parse(lr).unwrap()));
    EmitOptions { jobs, annotate: Some(ann), typed: Some(Arc::new(t)), ..EmitOptions::default() }
}

fn lr_entry(a: u64, reg: &str, name: &str, conf: &str, status: &str) -> String {
    format!("[[local]]\naddr = \"0x{a:x}\"\nreg = \"{reg}\"\nname = \"{name}\"\nconfidence = \"{conf}\"\nstatus = \"{status}\"\n\n")
}

#[test]
fn local_renames_alfa_d1_colisao_e_execucao() {
    use sc_recomp::typed::local_renames::code_idents;
    let (inp, prog, ovs) = inputs();
    let base = game::generate(&inp, &prog, &ovs, &opts(1, true)).unwrap();
    // arquivo vazio = saída idêntica à sem --local-renames
    let empty = game::generate(&inp, &prog, &ovs, &opts_lr(1, "")).unwrap();
    assert_eq!(base.files, empty.files, "--local-renames vazio mudou a saída");
    let lr = [
        lr_entry(F_G, "rdi", "lhs", "high", "approved"),
        lr_entry(F_G, "rsi", "rhs", "medium", "approved"),
        lr_entry(F_G, "xmm0", "scale", "high", "approved"),
        lr_entry(F_PAIR, "rdi", "first", "low", "proposed"),    // low: nunca aplicado
        lr_entry(F_PAIR, "rsi", "second", "low", "approved"),   // low "approved": barrado na carga
        lr_entry(F_CALL, "rdi", "ctx", "high", "approved"),     // reservado: barrado na carga
        lr_entry(F_CALL, "rax", "lhs", "high", "approved"),     // ok (escopo próprio)
        lr_entry(F_VCALL, "rdi", "vcall", "high", "approved"),  // colide com sc::vcall citado no corpo → guarda do emissor
    ]
    .concat();
    let n1 = game::generate(&inp, &prog, &ovs, &opts_lr(1, &lr)).unwrap();
    let n4 = game::generate(&inp, &prog, &ovs, &opts_lr(4, &lr)).unwrap();
    assert_eq!(n1.files, n4.files, "D1: --local-renames com 4 threads ≠ com 1");
    for (p, t) in &base.files {
        if p != FILE {
            assert_eq!(&n1.files[p], t, "fora do .cpp de funções nada muda: {p}");
        }
    }
    let (t0, t) = (&base.files[FILE], &n1.files[FILE]);
    let s = &n1.stats.typed;
    assert_eq!(s.local_refused, 1, "vcall deve ser recusado pela guarda do emissor");
    // adaptadores (ctx->reg) idênticos
    for a in [F_LEAF, F_G, F_CALL, F_PAIR, F_USEPAIR, F_EARLY, F_FRAME, F_VCALL] {
        assert_eq!(adapter(t, a), adapter(t0, a), "adaptador 0x{a:x} mudou");
    }
    let g = native_fn(t, "fn_soma2");
    assert!(g.starts_with("static uint64_t fn_soma2(CpuCtx *ctx, uint64_t lhs, uint64_t rhs) {\n"), "{g}");
    assert!(g.contains("ScXmm &scale = ctx->xmm[0];"), "{g}");
    for x in code_idents(&g) {
        let w = &g[x.start..x.end];
        assert!(x.member || !matches!(w, "rdi" | "rsi" | "xmm0"), "sobrou {w}: {g}");
    }
    assert!(t.contains("// [5.4b] locais nomeados (metadata/local_renames.toml): rdi→lhs, rsi→rhs, xmm0→scale\n"), "{t}");
    // low (proposed ou "approved") e recusados: função byte a byte igual
    for f in ["fn_par", "fn_vcall"] {
        assert_eq!(native_fn(t, f), native_fn(t0, f), "{f} não devia mudar");
    }
    let c = native_fn(t, "fn_chama");
    assert!(code_idents(&c).iter().all(|x| x.member || &c[x.start..x.end] != "rax"), "{c}");
    assert!(c.contains("lhs"), "{c}");
    // renomeio alfa: mesmo texto depois de desfazer a troca
    let undo = |s: &str| {
        let ids = code_idents(s);
        let mut o = String::new();
        let mut last = 0;
        for x in ids {
            let w = &s[x.start..x.end];
            let r = match (x.member, w) {
                (false, "lhs") if s.contains(" fn_soma2(") => "rdi",
                (false, "lhs") => "rax",
                (false, "rhs") => "rsi",
                (false, "scale") => "xmm0",
                _ => continue,
            };
            o.push_str(&s[last..x.start]);
            o.push_str(r);
            last = x.end;
        }
        o.push_str(&s[last..]);
        o
    };
    assert_eq!(undo(&g), native_fn(t0, "fn_soma2"));
    assert_eq!(undo(&c), native_fn(t0, "fn_chama"));

    if !clang() {
        eprintln!("clang++ ausente; pulando compilação/execução");
        return;
    }
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-native-tests");
    std::fs::create_dir_all(&dir).unwrap();
    let mut outs = Vec::new();
    for (tag, src_txt) in [("lr_base", t0), ("lr_named", t)] {
        let src = dir.join(format!("exec_{tag}.cpp"));
        std::fs::write(&src, format!("{src_txt}{DRIVER}")).unwrap();
        let exe = dir.join(format!("exec_{tag}"));
        let out = Command::new("clang++")
            .args(["-std=c++20", "-O2", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1", "-Wall", "-Wextra", "-Wpedantic", "-Werror"])
            .args(["-Wno-unused-function"])
            .arg("-I")
            .arg(inc())
            .arg(&src)
            .arg("-o")
            .arg(&exe)
            .output()
            .unwrap();
        assert!(out.status.success(), "{tag}: {}", String::from_utf8_lossy(&out.stderr));
        let run = Command::new(&exe).output().unwrap();
        assert!(run.status.success(), "{tag}: status {:?}", run.status);
        outs.push(String::from_utf8(run.stdout).unwrap());
    }
    assert_eq!(outs[0], outs[1], "estado observável mudou com --local-renames");
}
