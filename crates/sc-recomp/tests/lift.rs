//! Testes do lifter da Fase 2 (Etapa 2/4).
//!
//! Sintéticos (sempre): liveness de flags, relaxação segura de pilha (D5), escrita parcial de
//! registradores (compila e executa), jump table → `switch`/`goto` (compila e executa), calls /
//! tail calls / stubs (compila), famílias irmãs (compila e executa uma amostra).
//! Reais (se `SimCitysub` + `out/phase1` existirem): cobertura 188/188 das formas de 99% e
//! `EA::StdC::FNV1`/`EA::StdC::CRC32` ponta a ponta em arm64.
//!
//! Fase 3, Etapa 1: as 25 formas restantes (MMX, x87 soft-f80, rcp/rsqrt) levantadas, compiladas
//! e executadas em arm64 (x86_64: só compila); `_UnpackBlock_MMX`/`_ReconBlock_MMX` (VP6) reais
//! ponta a ponta; `VscanfCore` (as 24 instruções x87); cobertura 673/673 e 128.474/128.474
//! funções sem instrução não suportada.

use iced_x86::Instruction;
use sc_recomp::lift::cfg;
use sc_recomp::lift::liveness::{self, CF, OF, PF, SF, ZF};
use sc_recomp::lift::program::{Import, JumpTable, Program, SlotTarget, Stub};
use sc_recomp::lift::stack_safety;
use sc_recomp::lift::{self, LiftOptions, coverage};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

const BASE: u64 = 0x1_0000_1000; // text_lo dos programas sintéticos (image_base = 0x100000000)
const BIN: &str = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}
fn include_dir() -> PathBuf {
    root().join("runtime/include")
}
fn tmp(name: &str) -> PathBuf {
    let p = Path::new(env!("CARGO_TARGET_TMPDIR")).join("sc-lift-tests").join(name);
    if p.exists() {
        std::fs::remove_dir_all(&p).unwrap();
    }
    std::fs::create_dir_all(&p).unwrap();
    p
}
fn have_clang() -> bool {
    let ok = Command::new("clang++").arg("--version").output().is_ok_and(|o| o.status.success());
    if !ok {
        eprintln!("clang++ ausente; pulando a parte compilada");
    }
    ok
}
fn real_inputs() -> Option<(PathBuf, PathBuf, PathBuf)> {
    let db = root().join("out/phase1/symbols.sqlite");
    let fx = root().join("out/phase1/fixups.bin");
    if !Path::new(BIN).exists() || !db.exists() || !fx.exists() {
        eprintln!("SimCitysub ou out/phase1 ausentes; pulando teste real");
        return None;
    }
    Some((PathBuf::from(BIN), db, fx))
}

fn prog(code: &[u8], funcs: &[(u64, &str)], jts: Vec<JumpTable>) -> Program {
    Program::synthetic(BASE, code.to_vec(), funcs, jts)
}
fn one(code: &[u8]) -> Program {
    prog(code, &[(BASE, "f")], vec![])
}
fn decode_at(p: &Program, a: u64) -> Instruction {
    p.decode_at(a).unwrap()
}

/// Compila `tu` (código levantado, flags completas com -Wpedantic) + `harness` e executa.
fn build_run(dir: &Path, tu: &str, harness: &str, extra_srcs: &[PathBuf], extra_flags: &[&str]) -> String {
    let inc = format!("-I{}", include_dir().display());
    let tu_p = dir.join("lifted.cpp");
    std::fs::write(&tu_p, tu).unwrap();
    let obj = dir.join("lifted.o");
    lift::compile::compile_object("clang++", &include_dir(), &tu_p, &obj, extra_flags).unwrap_or_else(|e| panic!("{e}"));
    let h = dir.join("harness.cpp");
    std::fs::write(&h, harness).unwrap();
    let exe = dir.join("run");
    let out = Command::new("clang++")
        .args(["-std=c++20", "-O1", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-Wall", "-Wextra", "-Werror"])
        .args(extra_flags)
        .arg(&inc)
        .arg(&obj)
        .arg(&h)
        .args(extra_srcs)
        .arg("-o")
        .arg(&exe)
        .output()
        .unwrap();
    assert!(out.status.success(), "link/compilação do harness falhou:\n{}", String::from_utf8_lossy(&out.stderr));
    let r = Command::new(&exe).output().unwrap();
    let so = String::from_utf8_lossy(&r.stdout).into_owned();
    assert!(r.status.success(), "execução falhou ({:?}):\n{so}\n{}", r.status, String::from_utf8_lossy(&r.stderr));
    so
}

const HARNESS_PRELUDE: &str = r#"
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include "sc_lift_rt.h"
extern "C" [[noreturn]] void sc_trap_invalid_switch(CpuCtx *, uint64_t s, uint64_t v) {
    std::printf("TRAP switch 0x%llx valor 0x%llx\n", (unsigned long long)s, (unsigned long long)v); std::exit(3); }
extern "C" [[noreturn]] void sc_trap_ud2(CpuCtx *, uint64_t) { std::exit(3); }
extern "C" [[noreturn]] void sc_trap_int3(CpuCtx *, uint64_t) { std::exit(3); }
extern "C" [[noreturn]] void sc_trap_noreturn(CpuCtx *, uint64_t) { std::exit(3); }
extern "C" [[noreturn]] void sc_trap_divide(CpuCtx *, uint64_t) { std::exit(3); }
extern "C" [[noreturn]] void sc_trap_unsupported(CpuCtx *, uint64_t, const char *) { std::exit(3); }
static int g_fail = 0, g_checks = 0;
#define CHECK_EQ(a, b) do { const unsigned long long x_ = (unsigned long long)(a), y_ = (unsigned long long)(b); ++g_checks; \
    if (x_ != y_) { std::printf("FALHOU linha %d: %s = 0x%llx, esperado 0x%llx\n", __LINE__, #a, x_, y_); g_fail = 1; } } while (0)
"#;

// ---------------------------------------------------------------------------------------------
// Liveness de flags (D2)
// ---------------------------------------------------------------------------------------------

#[test]
fn liveness_cmp_jb_so_cf() {
    // cmp edi, esi; jb L; xor eax, eax; ret; L: mov eax, 1; ret
    let code = [0x39, 0xF7, 0x72, 0x03, 0x31, 0xC0, 0xC3, 0xB8, 0x01, 0, 0, 0, 0xC3];
    let p = one(&code);
    let c = cfg::build(&p, BASE).unwrap();
    let lv = liveness::analyze(&c);
    assert_eq!(lv.emit(&c, BASE), CF, "cmp calcula só CF (lida pelo jb)");
    assert_eq!(lv.emit(&c, BASE + 4), 0, "flags do xor estão mortas (ret)");
    assert_eq!(lv.entry_live(&c), 0);
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    assert!(f.code.contains("cf = (fl & SC_CF) != 0;"), "{}", f.code);
    assert!(!f.code.contains("zf ="), "nenhuma outra flag é calculada:\n{}", f.code);
    assert!(f.code.contains("if (cf) goto L_100001007;"), "{}", f.code);
}

#[test]
fn liveness_inc_preserva_cf_e_shift_cl_condicional() {
    // cmp edi, esi; inc eax; jb L; ret; L: ret  → CF do cmp atravessa o inc
    let code = [0x39, 0xF7, 0xFF, 0xC0, 0x72, 0x01, 0xC3, 0xC3];
    let p = one(&code);
    let c = cfg::build(&p, BASE).unwrap();
    let lv = liveness::analyze(&c);
    assert_eq!(lv.emit(&c, BASE), CF);
    assert_eq!(lv.emit(&c, BASE + 2), 0, "inc não modifica CF e suas flags estão mortas");
    assert_eq!(lv.live_in[&(BASE + 2)], CF);

    // test edi, edi; shl eax, cl; je L; ret; L: ret  → ZF do test vivo através do shl (contagem 0)
    let code = [0x85, 0xFF, 0xD3, 0xE0, 0x74, 0x01, 0xC3, 0xC3];
    let p = one(&code);
    let c = cfg::build(&p, BASE).unwrap();
    let lv = liveness::analyze(&c);
    assert_eq!(lv.emit(&c, BASE), ZF, "test precisa de ZF: shl por cl pode não alterar as flags");
    assert_eq!(lv.emit(&c, BASE + 2), ZF);
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    assert!(f.code.contains("if ((c & 31u) != 0) {"), "{}", f.code);

    // shl eax, 0 (imediato mascarado 0): não lê nem escreve flags
    let ins = decode_at(&one(&[0xC1, 0xE0, 0x00]), BASE);
    assert_eq!(liveness::insn_flags(&ins), liveness::InsnFlags::default());
}

#[test]
fn liveness_call_mata_flags_laco_e_entrada() {
    // f: cmp edi, esi; call g; ret     g: ret
    let mut code = vec![0x39, 0xF7, 0xE8, 0, 0, 0, 0, 0xC3];
    let g = BASE + 0x10;
    let rel = (g as i64 - (BASE + 7) as i64) as i32;
    code[3..7].copy_from_slice(&rel.to_le_bytes());
    code.resize(0x10, 0xCC);
    code.push(0xC3);
    let p = prog(&code, &[(BASE, "f"), (g, "g")], vec![]);
    let c = cfg::build(&p, BASE).unwrap();
    let lv = liveness::analyze(&c);
    assert_eq!(lv.emit(&c, BASE), 0, "flags mortas no call");

    // L: dec ecx; jne L; ret  → ZF do dec vivo pelo laço
    let p = one(&[0xFF, 0xC9, 0x75, 0xFC, 0xC3]);
    let c = cfg::build(&p, BASE).unwrap();
    let lv = liveness::analyze(&c);
    assert_eq!(lv.emit(&c, BASE), ZF);

    // jb no início: CF viva na entrada → inicializada de ctx->rflags
    let p = one(&[0x72, 0x01, 0xC3, 0xC3]);
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    assert_eq!(f.entry_live, CF);
    assert!(f.code.contains("bool cf = (ctx->rflags & SC_CF) != 0;"), "{}", f.code);
}

#[test]
fn liveness_modo_emit_all_defined_flags() {
    // add eax, ebx; ret → em modo emit_all todas as 6 flags vão para ctx->rflags
    let p = one(&[0x01, 0xD8, 0xC3]);
    let f = lift::lift_function(&p, BASE, &LiftOptions { emit_all_defined_flags: true, ..Default::default() }).unwrap();
    for n in ["cf =", "pf =", "af =", "zf =", "sf =", "of ="] {
        assert!(f.code.contains(n), "{n} ausente:\n{}", f.code);
    }
    assert!(f.code.contains("ctx->rflags = sc_flags_merge(ctx->rflags, sc_flags_pack(cf, pf, af, zf, sf, of));"));
    // isolada: idem, inc não toca CF
    let pi = one(&[0xFF, 0xC0]);
    let li = lift::lift_isolated(&pi, &decode_at(&pi, BASE), "t").unwrap();
    assert!(!li.code.contains("cf = (fl"), "{}", li.code);
    assert!(li.code.contains("zf = (fl & SC_ZF) != 0;"));
    assert_eq!(liveness::insn_flags(&decode_at(&pi, BASE)).modified, PF | liveness::AF | ZF | SF | OF);
}

// ---------------------------------------------------------------------------------------------
// Relaxação segura de pilha (D5)
// ---------------------------------------------------------------------------------------------

fn safety(code: &[u8]) -> (stack_safety::StackSafety, String) {
    let p = one(code);
    let c = cfg::build(&p, BASE).unwrap();
    let s = stack_safety::analyze(&c);
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    (s, f.code)
}

#[test]
fn pilha_com_push_rbp_sem_lea() {
    // push rbp; mov rbp, rsp; mov [rbp-8], rdi; mov rax, [rbp-8]; pop rbp; ret
    let (s, code) = safety(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x89, 0x7D, 0xF8, 0x48, 0x8B, 0x45, 0xF8, 0x5D, 0xC3]);
    assert!(s.fp_proven && !s.escapes, "{s:?}");
    assert!(s.relax_rsp() && s.relax_rbp());
    assert!(code.contains("sc_store_stack64(ea, ctx->rdi);"), "{code}");
    assert!(code.contains("sc_load_stack64(ea)"), "{code}");
    assert!(code.contains("sc_push64_stack(ctx, v);") && code.contains("sc_pop64_stack(ctx)"), "{code}");
    assert!(!code.contains("sc_store64(") && !code.contains("sc_load64("), "{code}");
}

#[test]
fn pilha_com_push_rbp_e_lea_rbp_escapa() {
    // push rbp; mov rbp, rsp; mov [rbp-8], rdi; lea rdi, [rbp-8]; mov rax, [rbp-8]; pop rbp; ret
    let (s, code) = safety(&[
        0x55, 0x48, 0x89, 0xE5, 0x48, 0x89, 0x7D, 0xF8, 0x48, 0x8D, 0x7D, 0xF8, 0x48, 0x8B, 0x45, 0xF8, 0x5D, 0xC3,
    ]);
    assert!(s.fp_proven && s.escapes, "{s:?}");
    assert!(!s.relax_rsp() && !s.relax_rbp());
    assert!(code.contains("sc_store64(ea, ctx->rdi);") && code.contains("sc_load64(ea)"), "{code}");
    assert!(code.contains("sc_push64(ctx, v);") && code.contains("sc_pop64(ctx)"), "{code}");
    assert!(!code.contains("_stack"), "{code}");
}

#[test]
fn pilha_sem_push_rbp() {
    // sub rsp, 0x18; mov [rsp+8], rdi; mov rax, [rsp+8]; add rsp, 0x18; ret
    let rsp_only = [0x48, 0x83, 0xEC, 0x18, 0x48, 0x89, 0x7C, 0x24, 0x08, 0x48, 0x8B, 0x44, 0x24, 0x08, 0x48, 0x83, 0xC4, 0x18, 0xC3];
    let (s, code) = safety(&rsp_only);
    assert!(!s.fp_proven && !s.escapes, "{s:?}");
    assert!(s.relax_rsp() && !s.relax_rbp());
    assert!(code.contains("sc_store_stack64(ea, ctx->rdi);"), "{code}");

    // rbp como registrador comum (sem prólogo): [rbp+8] continua TSO mesmo sem escape
    let (s, code) = safety(&[0x48, 0x89, 0xFD, 0x48, 0x8B, 0x45, 0x08, 0xC3]);
    assert!(!s.fp_proven && !s.escapes, "{s:?}");
    assert!(code.contains("sc_load64(ea)") && !code.contains("sc_load_stack64"), "{code}");

    // sem push rbp, com lea rdi, [rsp+8] → escapa
    let (s, code) = safety(&[0x48, 0x83, 0xEC, 0x18, 0x48, 0x8D, 0x7C, 0x24, 0x08, 0x48, 0x89, 0x7C, 0x24, 0x08, 0x48, 0x83, 0xC4, 0x18, 0xC3]);
    assert!(s.escapes && !s.relax_rsp(), "{s:?}");
    assert!(code.contains("sc_store64(ea, ctx->rdi);"), "{code}");

    // mov rax, rsp → escapa
    let (s, _) = safety(&[0x48, 0x89, 0xE0, 0xC3]);
    assert!(s.escapes, "{s:?}");

    // push rbp; mov rbp, rsp; mov rbp, rdi (rbp redefinido) → frame pointer não provado; o
    // `mov rbp, rsp` do prólogo passa a contar como escape
    let (s, _) = safety(&[0x55, 0x48, 0x89, 0xE5, 0x48, 0x89, 0xFD, 0x48, 0x8B, 0x45, 0x08, 0x5D, 0xC3]);
    assert!(!s.fp_proven && s.escapes, "{s:?}");
}

// ---------------------------------------------------------------------------------------------
// Escrita parcial de registradores (compila e executa)
// ---------------------------------------------------------------------------------------------

#[test]
fn registradores_parciais_8_16_32_64_e_ah_bh_ch_dh() {
    // (bytes, setup C++, verificações C++). Estado inicial: rax=0x1111…, rbx=0x2222…, rcx=0x3333…,
    // rdx=0x4444…, rsi=0x5555…, r8=0x8888…, r9=0x9999…, rflags=0x202.
    let cases: Vec<(Vec<u8>, &str, &str)> = vec![
        (vec![0xB4, 0x12], "", "CHECK_EQ(c.rax, 0x1111111111111211ull);"), // mov ah, 0x12
        (vec![0xB7, 0x34], "", "CHECK_EQ(c.rbx, 0x2222222222223422ull);"), // mov bh, 0x34
        (vec![0xB5, 0x56], "", "CHECK_EQ(c.rcx, 0x3333333333335633ull);"), // mov ch, 0x56
        (vec![0xB6, 0x78], "", "CHECK_EQ(c.rdx, 0x4444444444447844ull);"), // mov dh, 0x78
        (vec![0xB0, 0x9A], "", "CHECK_EQ(c.rax, 0x111111111111119Aull);"), // mov al, 0x9a
        (vec![0x66, 0xB8, 0xBC, 0x9A], "", "CHECK_EQ(c.rax, 0x1111111111119ABCull);"), // mov ax, 0x9abc
        (vec![0xB8, 0xF0, 0xDE, 0xBC, 0x9A], "", "CHECK_EQ(c.rax, 0x000000009ABCDEF0ull);"), // mov eax (zera alto)
        (vec![0x48, 0xB8, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11], "", "CHECK_EQ(c.rax, 0x1122334455667788ull);"),
        (vec![0x00, 0xE3], "", "CHECK_EQ(c.rbx, 0x2222222222222233ull); CHECK_EQ(c.rflags & SC_CF, 0);"), // add bl, ah
        (vec![0x88, 0xE7], "", "CHECK_EQ(c.rbx, 0x2222222222221122ull);"), // mov bh, ah
        (vec![0x41, 0xB0, 0x01], "", "CHECK_EQ(c.r8, 0x8888888888888801ull);"), // mov r8b, 1
        (vec![0x40, 0xB6, 0x02], "", "CHECK_EQ(c.rsi, 0x5555555555555502ull);"), // mov sil, 2 (REX)
        (vec![0x66, 0x41, 0xFF, 0xC1], "", "CHECK_EQ(c.r9, 0x999999999999999Aull);"), // inc r9w
        (vec![0x01, 0xC8], "", "CHECK_EQ(c.rax, 0x0000000044444444ull);"), // add eax, ecx (zera alto)
        (vec![0x0F, 0x44, 0xC1], "", "CHECK_EQ(c.rax, 0x0000000011111111ull);"), // cmove eax, ecx com ZF=0: zera alto
        (vec![0x86, 0xE0], "c.rax = 0x1111111111112233ull;", "CHECK_EQ(c.rax, 0x1111111111113322ull);"), // xchg al, ah
        (vec![0x8A, 0xC4], "c.rax = 0x1111111111112233ull;", "CHECK_EQ(c.rax, 0x1111111111112222ull);"), // mov al, ah
        (vec![0x0F, 0xB6, 0xC4], "c.rax = 0x1111111111112233ull;", "CHECK_EQ(c.rax, 0x22ull);"), // movzx eax, ah
        (vec![0x0F, 0xBE, 0xDC], "c.rax = 0x1111111111118033ull;", "CHECK_EQ(c.rbx, 0x00000000FFFFFF80ull);"), // movsx ebx, ah
        (vec![0x66, 0x89, 0xC8], "", "CHECK_EQ(c.rax, 0x1111111111113333ull);"), // mov ax, cx
        (
            vec![0x30, 0xE4], // xor ah, ah
            "",
            "CHECK_EQ(c.rax, 0x1111111111110011ull); CHECK_EQ(c.rflags & (SC_ZF | SC_PF | SC_CF), SC_ZF | SC_PF);",
        ),
        (
            vec![0x80, 0xC4, 0xF0], // add ah, 0xf0 → 0x01, CF=1
            "",
            "CHECK_EQ(c.rax, 0x1111111111110111ull); CHECK_EQ(c.rflags & SC_CF, SC_CF);",
        ),
        (vec![0x88, 0x60, 0x01], "c.rax = (uint64_t)(uintptr_t)buf; buf[1] = 0;", "CHECK_EQ(buf[1], (uint8_t)(c.rax >> 8));"), // mov [rax+1], ah
    ];
    let mut code = Vec::new();
    for (b, _, _) in &cases {
        let mut s = b.clone();
        s.resize(16, 0x90);
        code.extend(s);
    }
    let p = one(&code);
    let mut fns = Vec::new();
    let mut body = String::new();
    for (i, (_, setup, check)) in cases.iter().enumerate() {
        let a = BASE + 16 * i as u64;
        let ins = decode_at(&p, a);
        fns.push(lift::lift_isolated(&p, &ins, &format!("sc_insn_{a:x}")).unwrap());
        body.push_str(&format!(
            "    {{ CpuCtx c = init(); {setup} sc_insn_{a:x}(&c); {check} CHECK_EQ(c.rip, 0x{:x}ull + base); }}\n",
            ins.next_ip() - 0x1_0000_0000
        ));
    }
    let tu = lift::render_unit(&fns, "teste: registradores parciais");
    // ah/bh/ch/dh: escrita preserva todos os bits fora de 8..15
    assert!(tu.contains("ctx->rax = (ctx->rax & ~0xFF00ull) | (static_cast<uint64_t>(static_cast<uint8_t>(0x12u)) << 8);"), "{tu}");
    assert!(tu.contains("static_cast<uint8_t>(ctx->rax >> 8)"), "{tu}");
    if !have_clang() {
        return;
    }
    let mut harness = String::from(HARNESS_PRELUDE);
    for f in &fns {
        harness.push_str(&format!("extern \"C\" void {}(CpuCtx *);\n", f.symbol));
    }
    harness.push_str(
        r#"
static uint8_t buf[64];
static const uint64_t base = 0x40000000ull;
static CpuCtx init() {
    CpuCtx c;
    c.rax = 0x1111111111111111ull; c.rbx = 0x2222222222222222ull; c.rcx = 0x3333333333333333ull;
    c.rdx = 0x4444444444444444ull; c.rsi = 0x5555555555555555ull; c.r8 = 0x8888888888888888ull;
    c.r9 = 0x9999999999999999ull; c.rflags = 0x202; c.image_base_host = reinterpret_cast<uint8_t *>(base);
    return c;
}
int main() {
"#,
    );
    harness.push_str(&body);
    harness.push_str("    std::printf(\"%d verificações, %s\\n\", g_checks, g_fail ? \"FALHOU\" : \"OK\");\n    return g_fail;\n}\n");
    let out = build_run(&tmp("parciais"), &tu, &harness, &[], &[]);
    assert!(out.contains("OK"), "{out}");
}

// ---------------------------------------------------------------------------------------------
// Jump table → switch/goto (compila e executa)
// ---------------------------------------------------------------------------------------------

fn jump_table_program() -> Program {
    // 0x00 cmp edi, 2 | 0x03 ja 0x29 | 0x05 mov eax, edi | 0x07 lea rcx, [rip+T] |
    // 0x0E movsxd rax, [rcx+rax*4] | 0x12 add rax, rcx | 0x15 jmp rax |
    // 0x17/0x1D/0x23 mov eax, 10/20/30; ret | 0x29 mov eax, -1; ret | T = 0x30
    let mut c = vec![0x83, 0xFF, 0x02, 0x77, 0x24, 0x89, 0xF8, 0x48, 0x8D, 0x0D, 0x22, 0, 0, 0, 0x48, 0x63, 0x04, 0x81, 0x48, 0x01, 0xC8, 0xFF, 0xE0];
    for v in [10u32, 20, 30, 0xFFFF_FFFF] {
        c.push(0xB8);
        c.extend(v.to_le_bytes());
        c.push(0xC3);
    }
    assert_eq!(c.len(), 0x2F);
    c.push(0xCC);
    for t in [0x17i32, 0x1D, 0x23] {
        c.extend((t - 0x30).to_le_bytes());
    }
    let jt = JumpTable {
        site: BASE + 0x15,
        func: BASE,
        table: BASE + 0x30,
        entries: 3,
        absolute: false,
        targets: vec![BASE + 0x17, BASE + 0x1D, BASE + 0x23],
    };
    prog(&c, &[(BASE, "jt")], vec![jt])
}

#[test]
fn jump_table_switch_goto() {
    let p = jump_table_program();
    let c = cfg::build(&p, BASE).unwrap();
    assert_eq!(c.flow[&(BASE + 0x15)], cfg::Flow::Switch);
    assert_eq!(
        lift::emit::jump_table_selector(&c, BASE + 0x15, false),
        Some(lift::emit::JtSelector::Captured { load: BASE + 0x0E, idx: iced_x86::Register::RAX })
    );
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    let code = &f.code;
    assert!(code.contains("uint64_t jt_idx_100001015 = 0;"), "{code}");
    assert!(code.contains("jt_idx_100001015 = ctx->rax;"), "índice capturado antes da carga (que o sobrescreve):\n{code}");
    assert!(code.contains("switch (jt_idx_100001015) {"), "{code}");
    for (k, t) in [(0, 0x17), (1, 0x1D), (2, 0x23)] {
        assert!(code.contains(&format!("case 0x{k:x}: goto L_{:x};", BASE + t)), "{code}");
    }
    assert!(code.contains("default: sc_trap_invalid_switch(ctx, 0x100001015ull, jt_idx_100001015);"), "{code}");
    if !have_clang() {
        return;
    }
    let tu = lift::render_unit(&[f], "teste: jump table");
    let harness = format!(
        "{HARNESS_PRELUDE}{}",
        r#"
extern "C" void sc_fn_100001000(CpuCtx *);
alignas(16) static uint8_t code_buf[64];
alignas(16) static uint8_t stack[4096];
int main() {
    std::memcpy(code_buf, CODE, sizeof CODE);
    const uint32_t want[] = {10, 20, 30, 0xFFFFFFFFu, 0xFFFFFFFFu};
    const uint32_t idx[] = {0, 1, 2, 3, 0x80000000u};
    for (int i = 0; i < 5; ++i) {
        CpuCtx c;
        c.image_base_host = reinterpret_cast<uint8_t *>(reinterpret_cast<uintptr_t>(code_buf) - 0x1000);
        c.rsp = reinterpret_cast<uintptr_t>(stack + sizeof stack);
        c.rdi = idx[i];
        sc_push64(&c, 0x5C5C5C5C5C5C5C50ull);
        sc_fn_100001000(&c);
        CHECK_EQ((uint32_t)c.rax, want[i]);
        CHECK_EQ(c.rsp, reinterpret_cast<uintptr_t>(stack + sizeof stack));
    }
    std::printf("%d verificações, %s\n", g_checks, g_fail ? "FALHOU" : "OK");
    return g_fail;
}
"#
    );
    let bytes: Vec<String> = p.code.iter().map(|b| format!("0x{b:02x}")).collect();
    let harness = harness.replace("int main() {", &format!("static const uint8_t CODE[] = {{{}}};\nint main() {{", bytes.join(",")));
    let out = build_run(&tmp("jump_table"), &tu, &harness, &[], &[]);
    assert!(out.contains("OK"), "{out}");
}

// ---------------------------------------------------------------------------------------------
// call / tail call (musttail) / stubs de import (compila)
// ---------------------------------------------------------------------------------------------

#[test]
fn calls_tail_calls_e_stubs() {
    let g = BASE + 0x40;
    let stub = 0x1_0000_3000;
    let rel = |from_next: u64, to: u64| ((to as i64 - from_next as i64) as i32).to_le_bytes();
    let mut c = vec![0x55, 0x48, 0x89, 0xE5]; // push rbp; mov rbp, rsp
    c.push(0xE8);
    c.extend(rel(BASE + 0x09, g)); // 0x04 call g
    c.push(0xE8);
    c.extend(rel(BASE + 0x0E, stub)); // 0x09 call stub (_malloc)
    c.extend([0xFF, 0xD0]); // 0x0E call rax
    c.push(0x5D); // 0x10 pop rbp
    c.extend([0x85, 0xC0, 0x74, 0x05]); // 0x11 test eax, eax; 0x13 je 0x1A
    c.push(0xE9);
    c.extend(rel(BASE + 0x1A, g)); // 0x15 jmp g (tail)
    c.push(0xE9);
    c.extend(rel(BASE + 0x1F, stub)); // 0x1A jmp stub (tail)
    c.extend([0xFF, 0xE1]); // 0x1F (inalcançável) jmp rcx
    c.resize(0x40, 0xCC);
    c.push(0xC3); // g: ret
    let mut p = prog(&c, &[(BASE, "f"), (g, "g")], vec![]);
    p.stubs_lo = stub;
    p.stubs_hi = stub + 6;
    p.stubs.insert(stub, Stub { addr: stub, slot: 0x1_0000_4000, target: Some(SlotTarget::Import(0)) });
    p.imports.push(Import { id: 0, symbol: "_malloc".into(), synth_offset: Some(0x121c000) });
    let f = lift::lift_function(&p, BASE, &LiftOptions::default()).unwrap();
    let code = &f.code;
    assert_eq!(f.callees, BTreeSet::from([g]));
    assert!(code.contains("sc_push64_stack(ctx, sc_img(ctx, 0x1009ull));\n        sc_fn_100001040(ctx);"), "{code}");
    assert!(code.contains("sc_push64_stack(ctx, sc_img(ctx, 0x100eull));\n        sc_dispatch(ctx, sc_img(ctx, 0x121c000ull) /* _malloc */);"), "{code}");
    assert!(code.contains("const uint64_t target = ctx->rax;"), "{code}");
    assert!(code.contains("sc_dispatch(ctx, target);"), "{code}");
    assert!(code.contains("[[clang::musttail]] return sc_fn_100001040(ctx);"), "{code}");
    assert!(code.contains("[[clang::musttail]] return sc_dispatch_resolve(ctx, sc_img(ctx, 0x121c000ull) /* _malloc */)(ctx);"), "{code}");
    let fg = lift::lift_function(&p, g, &LiftOptions::default()).unwrap();
    assert!(fg.code.contains("ctx->rsp += 8;\n        return;"), "ret = rsp += 8; return:\n{}", fg.code);
    // compila (musttail exige assinaturas idênticas void(CpuCtx*))
    if have_clang() {
        let tu = lift::render_unit(&[f, fg], "teste: calls");
        let d = tmp("calls");
        let src = d.join("calls.cpp");
        std::fs::write(&src, &tu).unwrap();
        lift::compile::compile_object("clang++", &include_dir(), &src, &d.join("calls.o"), &[]).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn tabela_auxiliar_table() {
    // f: call g; ret   g: lea eax, [rdi+1]; ret
    let g = BASE + 0x10;
    let mut c = vec![0xE8];
    c.extend(((g as i64 - (BASE + 5) as i64) as i32).to_le_bytes());
    c.push(0xC3);
    c.resize(0x10, 0xCC);
    c.extend([0x8D, 0x47, 0x01, 0xC3]);
    let p = prog(&c, &[(BASE, "_f\"q"), (g, "_g")], vec![]);
    let fns = lift::lift_many(&p, &[BASE], true, &BTreeSet::new(), &LiftOptions::default()).unwrap();
    assert_eq!(fns.len(), 2);
    for bad in ["", "1x", "a-b", "a b"] {
        assert!(lift::render_table(&fns, bad, p.image_base).is_err(), "{bad:?}");
    }
    let t = lift::render_table(&fns, "sc_teste_fns", p.image_base).unwrap();
    let want = "extern \"C\" const ScLiftedFnEntry sc_teste_fns[] = {\n    {0x1000ull, sc_fn_100001000, \"_f\\\"q\"},\n    {0x1010ull, sc_fn_100001010, \"_g\"},\n};\n";
    assert!(t.contains(want), "{t}");
    assert!(t.contains("extern \"C\" const uint32_t sc_teste_fns_count = 2;"), "{t}");
    // mesma saída em ordem inversa de entrada (D1)
    let rev: Vec<_> = fns.iter().rev().cloned().collect();
    assert_eq!(lift::render_table(&rev, "sc_teste_fns", p.image_base).unwrap(), t);
    // write_output: só em unidade única
    let d = tmp("table");
    assert!(lift::write_output(&p, &fns, &d.join("dir"), "x", Some("sc_teste_fns")).is_err());
    let files = lift::write_output(&p, &fns, &d.join("t.cpp"), "x", Some("sc_teste_fns")).unwrap();
    let tu = std::fs::read_to_string(&files[0]).unwrap();
    assert!(tu.ends_with(&t));
    if have_clang() {
        let harness = r#"
#include <cstdio>
#include "sc_lift_rt.h"
extern "C" const ScLiftedFnEntry sc_teste_fns[];
extern "C" const uint32_t sc_teste_fns_count;
int main() {
    alignas(16) static uint8_t stk[256];
    CpuCtx c;
    c.rsp = reinterpret_cast<uint64_t>(stk + 248);
    c.rdi = 41;
    if (sc_teste_fns_count != 2) return 1;
    sc_teste_fns[1].fn(&c);
    std::printf("%llu %s %llx\n", (unsigned long long)c.rax, sc_teste_fns[1].name, (unsigned long long)sc_teste_fns[0].image_offset);
    return 0;
}
"#;
        let out = build_run(&d, &tu, harness, &[], &[]);
        assert_eq!(out.trim(), "42 _g 1000");
    }
}

// ---------------------------------------------------------------------------------------------
// Famílias irmãs (todas as Jcc/Cmovcc/Setcc etc.): levantam e compilam; amostra executada
// ---------------------------------------------------------------------------------------------

#[test]
fn familias_irmas_levantam_compilam_e_executam() {
    let mut list: Vec<Vec<u8>> = Vec::new();
    for cc in 0..16u8 {
        list.push(vec![0x70 + cc, 0x00]); // jcc rel8
        list.push(vec![0x0F, 0x80 + cc, 0, 0, 0, 0]); // jcc rel32
        list.push(vec![0x0F, 0x40 + cc, 0xC1]); // cmovcc eax, ecx
        list.push(vec![0x48, 0x0F, 0x40 + cc, 0xC1]); // cmovcc rax, rcx
        list.push(vec![0x0F, 0x90 + cc, 0xC0]); // setcc al
    }
    let more: &[&[u8]] = &[
        &[0xD1, 0xC8], &[0xC1, 0xC8, 0x05], &[0xD3, 0xC8], &[0x48, 0xC1, 0xC8, 0x07], // ror
        &[0x11, 0xC8], &[0x48, 0x83, 0xD0, 0x05], &[0x19, 0xC8], &[0x48, 0x83, 0xD8, 0x05], // adc/sbb
        &[0x99], &[0x48, 0x99], &[0x98], &[0x48, 0x98], &[0x66, 0x98], &[0x66, 0x99], // cdq cqo cwde cdqe cbw cwd
        &[0xF7, 0xE1], &[0x48, 0xF7, 0xE1], &[0xF6, 0xE1], &[0x66, 0xF7, 0xE1], // mul
        &[0xF7, 0xE9], &[0x48, 0xF7, 0xE9], &[0xF6, 0xE9], // imul 1 operando
        &[0xF7, 0xF1], &[0x48, 0xF7, 0xF1], &[0xF6, 0xF1], &[0x66, 0xF7, 0xF1], // div
        &[0xF7, 0xF9], &[0x48, 0xF7, 0xF9], &[0xF6, 0xF9], &[0x66, 0xF7, 0xF9], // idiv
        &[0x0F, 0xC8], &[0x48, 0x0F, 0xC8], // bswap
        &[0x66, 0x0F, 0x6E, 0xC0], &[0x66, 0x0F, 0x7E, 0xC0], // movd
        &[0x66, 0x48, 0x0F, 0x6E, 0xC0], &[0x66, 0x48, 0x0F, 0x7E, 0xC0], &[0xF3, 0x0F, 0x7E, 0xC1], &[0x66, 0x0F, 0xD6, 0x07], // movq
        &[0x66, 0x0F, 0x6F, 0xC1], &[0x66, 0x0F, 0x6F, 0x07], &[0x66, 0x0F, 0x7F, 0x07], // movdqa
        &[0x0F, 0x16, 0x07], &[0x0F, 0x17, 0x07], // movhps
        &[0x0F, 0x54, 0xC1], &[0x0F, 0x56, 0xC1], &[0x0F, 0x55, 0xC1], &[0x66, 0x0F, 0x57, 0xC1], // andps orps andnps xorpd
        &[0x66, 0x0F, 0xEF, 0xC1], &[0x66, 0x0F, 0xEB, 0xC1], &[0x66, 0x0F, 0xDB, 0xC1], // pxor por pand
        &[0xF2, 0x0F, 0x5C, 0xC1], &[0xF2, 0x0F, 0x5E, 0xC1], &[0x0F, 0x5E, 0xC1], &[0x66, 0x0F, 0x2E, 0xC1], // subsd divsd divps ucomisd
        &[0xF3, 0x0F, 0x5D, 0xC1], &[0xF2, 0x0F, 0x5D, 0xC1], &[0x0F, 0x5D, 0xC1], &[0x66, 0x0F, 0x5D, 0xC1], // min*
        &[0xF3, 0x0F, 0x5F, 0xC1], &[0xF2, 0x0F, 0x5F, 0xC1], &[0x0F, 0x5F, 0xC1], &[0x66, 0x0F, 0x5F, 0xC1], // max*
        &[0xF3, 0x0F, 0x51, 0xC1], &[0xF2, 0x0F, 0x51, 0xC1], &[0x0F, 0x51, 0xC1], &[0x66, 0x0F, 0x51, 0xC1], // sqrt*
        &[0xF3, 0x0F, 0x2C, 0xC1], &[0xF3, 0x48, 0x0F, 0x2C, 0xC1], &[0xF2, 0x0F, 0x2C, 0xC1], &[0xF2, 0x48, 0x0F, 0x2C, 0xC1], // cvtt*2si
        &[0xF3, 0x0F, 0x2D, 0xC1], &[0xF3, 0x48, 0x0F, 0x2D, 0xC1], &[0xF2, 0x0F, 0x2D, 0xC1], &[0xF2, 0x48, 0x0F, 0x2D, 0xC1], // cvt*2si
        &[0xF2, 0x0F, 0x2A, 0xC1], &[0xF2, 0x48, 0x0F, 0x2A, 0xC1], // cvtsi2sd
        &[0x0F, 0xA4, 0xC8, 0x05], &[0x0F, 0xA5, 0xC8], &[0x48, 0x0F, 0xAC, 0xC8, 0x05], // shld/shrd
        &[0x66, 0x0F, 0x38, 0x00, 0xC1], &[0x0F, 0xA3, 0xC8], &[0x0F, 0xBC, 0xC1], &[0x0F, 0xBD, 0xC1], // pshufb bt bsf bsr
        &[0xF3, 0xA4], &[0xF3, 0x48, 0xAB], &[0x48, 0xA5], &[0xC9], &[0x91], // rep movsb, rep stosq, movsq, leave, xchg
        &[0x68, 1, 2, 3, 4], &[0xFF, 0x30], &[0x58], &[0xF5], &[0xF8], &[0xF9], // push imm32, push [rax], pop, cmc clc stc
    ];
    list.extend(more.iter().map(|b| b.to_vec()));
    let mut code = Vec::new();
    for b in &list {
        let mut s = b.clone();
        s.resize(16, 0x90);
        code.extend(s);
    }
    let p = one(&code);
    let mut fns = Vec::new();
    for i in 0..list.len() {
        let a = BASE + 16 * i as u64;
        let ins = decode_at(&p, a);
        let f = lift::lift_isolated(&p, &ins, &format!("sc_insn_{a:x}")).unwrap_or_else(|e| panic!("{}: {e}", coverage::form_of(&ins)));
        fns.push(f);
    }
    if !have_clang() {
        return;
    }
    // Amostra semântica (endereço da i-ésima instrução de `more`).
    let at = |b: &[u8]| -> String {
        let i = list.iter().position(|x| x.as_slice() == b).unwrap();
        format!("sc_insn_{:x}", BASE + 16 * i as u64)
    };
    let checks = vec![
        // div ecx: 0x1_00000005 / 2
        (at(&[0xF7, 0xF1]), "c.rdx = 1; c.rax = 5; c.rcx = 2;", "CHECK_EQ(c.rax, 0x80000002ull); CHECK_EQ(c.rdx, 1);"),
        // idiv ecx: -7 / 2 = -3 r -1 (zera os 32 altos)
        (at(&[0xF7, 0xF9]), "c.rdx = 0xFFFFFFFFull; c.rax = 0xFFFFFFF9ull; c.rcx = 2;", "CHECK_EQ(c.rax, 0xFFFFFFFDull); CHECK_EQ(c.rdx, 0xFFFFFFFFull);"),
        // idiv rcx: -7 / 2 (128 bits)
        (at(&[0x48, 0xF7, 0xF9]), "c.rdx = ~0ull; c.rax = (uint64_t)-7; c.rcx = 2;", "CHECK_EQ(c.rax, (uint64_t)-3); CHECK_EQ(c.rdx, ~0ull);"),
        // mul rcx: (2^64-1)*2
        (at(&[0x48, 0xF7, 0xE1]), "c.rax = ~0ull; c.rcx = 2;", "CHECK_EQ(c.rdx, 1); CHECK_EQ(c.rax, 0xFFFFFFFFFFFFFFFEull); CHECK_EQ(c.rflags & (SC_CF | SC_OF), SC_CF | SC_OF);"),
        // imul rcx (1 operando): -3*5
        (at(&[0x48, 0xF7, 0xE9]), "c.rax = (uint64_t)-3; c.rcx = 5;", "CHECK_EQ(c.rax, (uint64_t)-15); CHECK_EQ(c.rdx, ~0ull); CHECK_EQ(c.rflags & SC_CF, 0);"),
        // mul cl: al*cl → ax
        (at(&[0xF6, 0xE1]), "c.rax = 0xAAAAAAAAAAAA00F0ull; c.rcx = 0x10;", "CHECK_EQ(c.rax, 0xAAAAAAAAAAAA0F00ull);"),
        (at(&[0x48, 0x99]), "c.rax = 0x8000000000000000ull; c.rdx = 5;", "CHECK_EQ(c.rdx, ~0ull);"), // cqo
        (at(&[0x99]), "c.rax = 0x1234567880000000ull; c.rdx = 5;", "CHECK_EQ(c.rdx, 0xFFFFFFFFull);"), // cdq
        (at(&[0x98]), "c.rax = 0xFFFFFFFFFFFF8001ull;", "CHECK_EQ(c.rax, 0x00000000FFFF8001ull);"), // cwde
        (at(&[0x0F, 0xC8]), "c.rax = 0xAAAAAAAA11223344ull;", "CHECK_EQ(c.rax, 0x44332211ull);"), // bswap eax
        (at(&[0xD1, 0xC8]), "c.rax = 1;", "CHECK_EQ(c.rax, 0x80000000ull); CHECK_EQ(c.rflags & (SC_CF | SC_OF), SC_CF | SC_OF);"), // ror eax,1
        (at(&[0x11, 0xC8]), "c.rax = 1; c.rcx = 2; c.rflags |= SC_CF;", "CHECK_EQ(c.rax, 4);"), // adc
        (at(&[0x19, 0xC8]), "c.rax = 5; c.rcx = 2; c.rflags |= SC_CF;", "CHECK_EQ(c.rax, 2); CHECK_EQ(c.rflags & SC_CF, 0);"), // sbb
        (at(&[0x0F, 0xA4, 0xC8, 0x05]), "c.rax = 0x80000001ull; c.rcx = 0xF8000000ull;", "CHECK_EQ(c.rax, 0x3Full);"), // shld
        (at(&[0x0F, 0x9F, 0xC0]), "c.rax = ~0ull; c.rflags = 0x202;", "CHECK_EQ(c.rax, 0xFFFFFFFFFFFFFF01ull);"), // setg al (ZF=0,SF=OF)
        (at(&[0x0F, 0x9C, 0xC0]), "c.rax = 0; c.rflags = 0x202 | SC_SF;", "CHECK_EQ(c.rax, 1);"), // setl al (SF!=OF)
        (at(&[0x0F, 0x47, 0xC1]), "c.rax = ~0ull; c.rcx = 7; c.rflags = 0x202;", "CHECK_EQ(c.rax, 7);"), // cmova (CF=0,ZF=0)
        (at(&[0x0F, 0x46, 0xC1]), "c.rax = ~0ull; c.rcx = 7; c.rflags = 0x202;", "CHECK_EQ(c.rax, 0xFFFFFFFFull);"), // cmovbe falso: zera alto
        (at(&[0x0F, 0xBD, 0xC1]), "c.rax = 9; c.rcx = 0x100;", "CHECK_EQ(c.rax, 8); CHECK_EQ(c.rflags & SC_ZF, 0);"), // bsr
        (at(&[0xF2, 0x0F, 0x2C, 0xC1]), "c.xmm[1] = sc_xset_f64(c.xmm[1], 0, -2.7);", "CHECK_EQ(c.rax, 0xFFFFFFFEull);"), // cvttsd2si
        (at(&[0xF2, 0x0F, 0x2D, 0xC1]), "c.xmm[1] = sc_xset_f64(c.xmm[1], 0, 2.5);", "CHECK_EQ(c.rax, 2);"), // cvtsd2si (par mais próximo)
        (at(&[0xF3, 0x0F, 0x2C, 0xC1]), "c.xmm[1] = sc_xset_u32(c.xmm[1], 0, 0x7FC00000u);", "CHECK_EQ(c.rax, 0x80000000ull);"), // NaN → indefinido
        (
            at(&[0xF3, 0x0F, 0x5D, 0xC1]), // minss: NaN na fonte → devolve a fonte
            "c.xmm[0] = sc_xset_f32(c.xmm[0], 0, 1.0f); c.xmm[1] = sc_xset_u32(c.xmm[1], 0, 0x7FC00001u);",
            "CHECK_EQ(sc_xu32(c.xmm[0], 0), 0x7FC00001u);",
        ),
        (
            at(&[0x66, 0x0F, 0x2E, 0xC1]), // ucomisd 1.0, 2.0 → CF
            "c.xmm[0] = sc_xset_f64(c.xmm[0], 0, 1.0); c.xmm[1] = sc_xset_f64(c.xmm[1], 0, 2.0);",
            "CHECK_EQ(c.rflags & (SC_CF | SC_ZF | SC_PF), SC_CF);",
        ),
        (at(&[0xF2, 0x0F, 0x2A, 0xC1]), "c.rcx = (uint64_t)-3;", "CHECK_EQ(sc_xu64(c.xmm[0], 0), 0xC008000000000000ull);"), // cvtsi2sd ecx
        (at(&[0x66, 0x0F, 0x6E, 0xC0]), "c.rax = 0x1122334455667788ull; c.xmm[0] = sc_xmm_u64x2(~0ull, ~0ull);", "CHECK_EQ(sc_xu64(c.xmm[0], 0), 0x55667788ull); CHECK_EQ(sc_xu64(c.xmm[0], 1), 0);"), // movd
        (at(&[0x0F, 0x16, 0x07]), "c.rdi = (uint64_t)(uintptr_t)mem; std::memcpy(mem, \"ABCDEFGH\", 8); c.xmm[0] = sc_xmm_u64x2(7, 9);", "CHECK_EQ(sc_xu64(c.xmm[0], 0), 7); CHECK_EQ(sc_xu64(c.xmm[0], 1), 0x4847464544434241ull);"), // movhps
        (at(&[0xF3, 0x48, 0xAB]), "c.rdi = (uint64_t)(uintptr_t)mem; c.rcx = 3; c.rax = 0x0101010101010101ull;", "CHECK_EQ(c.rcx, 0); CHECK_EQ(c.rdi, (uint64_t)(uintptr_t)(mem + 24)); CHECK_EQ(mem[23], 1);"), // rep stosq
    ];
    let mut harness = String::from(HARNESS_PRELUDE);
    for f in &fns {
        harness.push_str(&format!("extern \"C\" void {}(CpuCtx *);\n", f.symbol));
    }
    harness.push_str("alignas(16) static uint8_t mem[256];\nalignas(16) static uint8_t stack[4096];\nint main() {\n");
    // todas executam ao menos uma vez com estado neutro (não podem abortar), exceto div/idiv/ud2
    for (i, b) in list.iter().enumerate() {
        let a = BASE + 16 * i as u64;
        let ins = decode_at(&p, a);
        let m = format!("{:?}", ins.mnemonic());
        if m == "Div" || m == "Idiv" || b == &[0xFF, 0x30] {
            continue;
        }
        harness.push_str(&format!(
            "    {{ CpuCtx c; c.rsp = (uint64_t)(uintptr_t)(stack + 2048); c.rbp = c.rsp; c.rsi = c.rdi = (uint64_t)(uintptr_t)mem; c.rcx = 2; sc_insn_{a:x}(&c); }}\n"
        ));
    }
    for (sym, setup, check) in &checks {
        harness.push_str(&format!(
            "    {{ CpuCtx c; c.rsp = (uint64_t)(uintptr_t)(stack + 2048); {setup} {sym}(&c); {check} }}\n"
        ));
    }
    harness.push_str("    std::printf(\"%d verificações, %s\\n\", g_checks, g_fail ? \"FALHOU\" : \"OK\");\n    return g_fail;\n}\n");
    let tu = lift::render_unit(&fns, "teste: famílias irmãs");
    let out = build_run(&tmp("irmas"), &tu, &harness, &[], &[]);
    assert!(out.contains("OK"), "{out}");
    // e também em x86_64 (alvo secundário) sob Rosetta 2, se disponível
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        let out = build_run(&tmp("irmas_x86"), &tu, &harness, &[], &["-arch", "x86_64"]);
        assert!(out.contains("OK"), "{out}");
    }
}

// ---------------------------------------------------------------------------------------------
// Reais: cobertura 188/188 e FNV1/CRC32 ponta a ponta
// ---------------------------------------------------------------------------------------------

#[test]
fn cobertura_188_formas_99_por_cento() {
    let Some((bin, db, fx)) = real_inputs() else { return };
    let forms = root().join("out/phase0/isa_forms.tsv");
    let rows = coverage::read_forms(&forms).unwrap();
    let (sel, grand, covered) = coverage::select_coverage(&rows, 99, 100);
    assert_eq!(sel.len(), 188, "o conjunto de 99% tem 188 formas");
    assert_eq!(grand, 3_692_006);
    assert!(covered * 100 >= grand * 99);
    let p = Program::load(&bin, &db, &fx).unwrap();
    let cc = have_clang().then(|| coverage::CompileCfg { clang: "clang++".into(), include: include_dir() });
    let r = coverage::run(&p, &forms, &tmp("coverage"), cc.as_ref(), (99, 100)).unwrap();
    let bad: Vec<String> = r.forms.iter().filter_map(|f| f.error.as_ref().map(|e| format!("{}: {e}", f.form))).collect();
    assert!(bad.is_empty(), "formas não suportadas:\n{}", bad.join("\n"));
    assert_eq!(r.supported, 188);
    for (v, res) in &r.compiles {
        assert!(res.is_ok(), "compilação [{v}] falhou: {}", res.as_ref().unwrap_err());
    }
    if cc.is_some() {
        assert!(r.compiles.len() >= 2);
    }
    eprintln!("188/188 formas levantadas e compiladas ({} de {} instruções)", covered, grand);
}

#[test]
fn fnv1_crc32_ponta_a_ponta_arm64() {
    let Some((bin, db, fx)) = real_inputs() else { return };
    if !have_clang() || !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        eprintln!("teste nativo arm64: pulando neste host");
        return;
    }
    const FNV1: u64 = 0x1001b5960; // EA::StdC::FNV1(const void*, size_t, uint32_t)
    const CRC32: u64 = 0x1001b5500; // EA::StdC::CRC32(const void*, size_t, uint32_t, bool) — lê crc32Table
    let p = Program::load(&bin, &db, &fx).unwrap();
    assert_eq!(p.func_name(FNV1), "__ZN2EA4StdC4FNV1EPKvmj");
    assert_eq!(p.func_name(CRC32), "__ZN2EA4StdC5CRC32EPKvmjb");
    let fns = lift::lift_many(&p, &[FNV1, CRC32], true, &BTreeSet::new(), &LiftOptions::default()).unwrap();
    assert_eq!(fns.len(), 2, "folhas: --transitive não acrescenta nada");
    let tu = lift::render_unit(&fns, "teste: FNV1 + CRC32");
    assert!(tu.contains("sc_img(ctx, 0xfa7840ull)"), "lea rip-relativo da crc32Table vira sc_img(ctx, off)");
    let rt = root().join("runtime/src");
    let srcs = [rt.join("sc_runtime.cpp"), rt.join("sc_loader.cpp"), rt.join("sc_recomp_support.cpp")];
    let harness = format!(
        r#"
#include <cstdio>
#include <cstring>
#include <string>
#include "sc_lift_rt.h"
#include "sc_loader.h"
extern "C" void sc_fn_1001b5960(CpuCtx *ctx);
extern "C" void sc_fn_1001b5500(CpuCtx *ctx);
static uint32_t ref_fnv1(const uint8_t *p, size_t n, uint32_t h) {{ for (size_t i = 0; i < n; ++i) h = (h * 0x1000193u) ^ p[i]; return h; }}
static uint32_t ref_crc32(const uint8_t *p, size_t n, uint32_t crc, bool fin) {{
    uint32_t t[256];
    for (uint32_t i = 0; i < 256; ++i) {{ uint32_t c = i << 24; for (int k = 0; k < 8; ++k) c = (c & 0x80000000u) ? (c << 1) ^ 0x04C11DB7u : c << 1; t[i] = c; }}
    for (size_t i = 0; i < n; ++i) crc = (crc << 8) ^ t[(crc >> 24) ^ p[i]];
    return fin ? ~crc : crc;
}}
int main() {{
    ScLoadOptions o; o.binary_path = "{bin}"; o.fixups_path = "{fx}";
    std::string err;
    auto l = ScLoader::load(o, &err);
    if (!l) {{ std::printf("load: %s\n", err.c_str()); return 1; }}
    auto st = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!st) {{ std::printf("stack: %s\n", err.c_str()); return 1; }}
    CpuCtx ctx;
    ctx.image_base_host = reinterpret_cast<uint8_t *>(l->base_host());
    ctx.rsp = st->top();
    static uint8_t big[4096];
    for (unsigned i = 0; i < sizeof big; ++i) big[i] = (uint8_t)(i * 131u + 7u);
    struct M {{ const uint8_t *p; size_t n; }};
    const char *s1 = "SimCity GlassBox: cEcoGame tick 0001", *s2 = "The quick brown fox jumps over the lazy dog";
    const M msgs[] = {{{{(const uint8_t *)"", 0}}, {{(const uint8_t *)"a", 1}}, {{(const uint8_t *)s1, std::strlen(s1)}},
                      {{(const uint8_t *)s2, std::strlen(s2)}}, {{big, sizeof big}}, {{big + 1, 1001}}}};
    int fails = 0, checks = 0;
    for (const M &m : msgs) {{
        for (uint32_t seed : {{0x811C9DC5u, 0u, 0xDEADBEEFu}}) {{
            const uint64_t rsp0 = ctx.rsp;
            ctx.rax = ~0ull; ctx.rdi = (uint64_t)(uintptr_t)m.p; ctx.rsi = m.n; ctx.rdx = seed;
            sc_push64(&ctx, kScGuestReturnSentinel);
            sc_fn_1001b5960(&ctx);
            ++checks; if (ctx.rax != ref_fnv1(m.p, m.n, seed) || ctx.rsp != rsp0) {{ ++fails; std::printf("FNV1 len=%zu seed=%08x: 0x%llx\n", m.n, seed, (unsigned long long)ctx.rax); }}
            for (int fin = 0; fin < 2; ++fin) {{
                ctx.rax = ~0ull; ctx.rdi = (uint64_t)(uintptr_t)m.p; ctx.rsi = m.n; ctx.rdx = seed; ctx.rcx = 0xABCD00ull | (uint64_t)fin;
                sc_push64(&ctx, kScGuestReturnSentinel);
                sc_fn_1001b5500(&ctx);
                ++checks; if (ctx.rax != ref_crc32(m.p, m.n, seed, fin) || ctx.rsp != rsp0) {{ ++fails; std::printf("CRC32 len=%zu fin=%d: 0x%llx\n", m.n, fin, (unsigned long long)ctx.rax); }}
            }}
        }}
    }}
    std::printf("FNV1(s1)=0x%08x CRC32(s1)=0x%08x | %d verificações, %s\n", ref_fnv1((const uint8_t *)s1, std::strlen(s1), 0x811C9DC5u),
                ref_crc32((const uint8_t *)s1, std::strlen(s1), 0xFFFFFFFFu, true), checks, fails ? "FALHOU" : "OK");
    return fails != 0;
}}
"#,
        bin = bin.display(),
        fx = fx.display()
    );
    let out = build_run(&tmp("fnv_crc_e2e"), &tu, &harness, &srcs, &["-arch", "arm64"]);
    assert!(out.contains("54 verificações, OK"), "{out}");
    eprintln!("{}", out.trim());
}

// ---------------------------------------------------------------------------------------------
// Fase 3, Etapa 1: MMX, x87 soft-f80 e rcp/rsqrt (as 25 formas que faltavam para 673/673)
// ---------------------------------------------------------------------------------------------

/// Levanta cada instrução de `list` (uma por slot de 16 B) isoladamente.
fn lift_list(list: &[&[u8]]) -> (Program, Vec<lift::LiftedFn>, Vec<String>) {
    let mut code = Vec::new();
    for b in list {
        let mut s = b.to_vec();
        s.resize(16, 0x90);
        code.extend(s);
    }
    let p = one(&code);
    let mut fns = Vec::new();
    let mut forms = Vec::new();
    for i in 0..list.len() {
        let a = BASE + 16 * i as u64;
        let ins = decode_at(&p, a);
        forms.push(coverage::form_of(&ins));
        let f = lift::lift_isolated(&p, &ins, &format!("sc_insn_{a:x}")).unwrap_or_else(|e| panic!("{}: {e}", coverage::form_of(&ins)));
        fns.push(f);
    }
    (p, fns, forms)
}

#[test]
fn mmx_x87_rcp_rsqrt_levantam_compilam_e_executam() {
    let list: &[&[u8]] = &[
        &[0x0F, 0x77],                   // 0  emms
        &[0x0F, 0x6F, 0x06],             // 1  movq mm0, [rsi]
        &[0x0F, 0x6F, 0xD0],             // 2  movq mm2, mm0
        &[0x0F, 0x7F, 0x07],             // 3  movq [rdi], mm0
        &[0x0F, 0x7F, 0xD9],             // 4  movq mm1, mm3 (0F 7F, forma registrador)
        &[0x0F, 0x7E, 0x07],             // 5  movd [rdi], mm0
        &[0x0F, 0x7E, 0xC8],             // 6  movd eax, mm1
        &[0x0F, 0xDA, 0xC1],             // 7  pminub mm0, mm1
        &[0x0F, 0xDE, 0xCA],             // 8  pmaxub mm1, mm2
        &[0x0F, 0xDE, 0x0E],             // 9  pmaxub mm1, [rsi]
        &[0x0F, 0xEF, 0xFF],             // 10 pxor mm7, mm7
        &[0x0F, 0xEB, 0xC1],             // 11 por mm0, mm1
        &[0x0F, 0xFD, 0xC1],             // 12 paddw mm0, mm1
        &[0x0F, 0x63, 0x56, 0x08],       // 13 packsswb mm2, [rsi+8]
        &[0x0F, 0x67, 0xC2],             // 14 packuswb mm0, mm2
        &[0x0F, 0x6A, 0xD0],             // 15 punpckhdq mm2, mm0
        &[0x0F, 0x68, 0xD7],             // 16 punpckhbw mm2, mm7
        &[0x0F, 0x60, 0xC7],             // 17 punpcklbw mm0, mm7
        &[0x0F, 0x60, 0x06],             // 18 punpcklbw mm0, [rsi] (m32)
        &[0x67, 0x0F, 0x7E, 0x00],       // 19 movd [eax], mm0 (endereço de 32 bits)
        &[0xDD, 0x06],                   // 20 fld qword ptr [rsi]
        &[0xD9, 0xEE],                   // 21 fldz
        &[0xDB, 0x3F],                   // 22 fstp tbyte ptr [rdi]
        &[0xDD, 0xD8],                   // 23 fstp st(0)
        &[0xDD, 0xD9],                   // 24 fstp st(1)
        &[0x0F, 0x53, 0xC1],             // 25 rcpps xmm0, xmm1
        &[0x0F, 0x53, 0x06],             // 26 rcpps xmm0, [rsi]
        &[0x0F, 0x52, 0xC1],             // 27 rsqrtps xmm0, xmm1
        &[0x0F, 0x52, 0x06],             // 28 rsqrtps xmm0, [rsi]
        &[0xF3, 0x0F, 0x52, 0xC1],       // 29 rsqrtss xmm0, xmm1
        &[0xF3, 0x0F, 0x53, 0xC1],       // 30 rcpss xmm0, xmm1
        &[0x67, 0x0F, 0x63, 0x50, 0x08], // 31 packsswb mm2, [eax+8]
        &[0xA5],                         // 32 movsd (string; fora dos vetores do runner)
        &[0x48, 0xA5],                   // 33 movsq
        &[0xF3, 0xA5],                   // 34 rep movsd
    ];
    let (_p, fns, forms) = lift_list(list);
    // As 25 formas novas do SimCitysub estão todas aqui.
    let want = [
        "Emms",
        "Movq_mm_mmm64/m",
        "Movq_mmm64_mm/m",
        "Movq_mm_mmm64",
        "Movd_rm32_mm/m",
        "Pminub_mm_mmm64",
        "Pmaxub_mm_mmm64",
        "Pmaxub_mm_mmm64/m",
        "Pxor_mm_mmm64",
        "Por_mm_mmm64",
        "Paddw_mm_mmm64",
        "Packsswb_mm_mmm64/m",
        "Packuswb_mm_mmm64",
        "Punpckhdq_mm_mmm64",
        "Punpckhbw_mm_mmm64",
        "Punpcklbw_mm_mmm32",
        "Fld_m64fp/m",
        "Fldz",
        "Fstp_m80fp/m",
        "Fstp_sti",
        "Rsqrtss_xmm_xmmm32",
        "Rsqrtps_xmm_xmmm128",
        "Rsqrtps_xmm_xmmm128/m",
        "Rcpps_xmm_xmmm128",
        "Rcpps_xmm_xmmm128/m",
    ];
    for w in want {
        assert!(forms.iter().any(|f| f == w), "forma {w} ausente da lista: {forms:?}");
    }
    // Endereço de 32 bits (0x67): truncado como no x86.
    assert!(fns[19].code.contains("static_cast<uint64_t>(static_cast<uint32_t>(ctx->rax))"), "{}", fns[19].code);
    assert!(fns[31].code.contains("static_cast<uint64_t>(static_cast<uint32_t>(ctx->rax + 0x8ull))"), "{}", fns[31].code);
    assert!(fns[0].code.contains("emms: no-op"));
    if !have_clang() {
        return;
    }
    let s = |i: usize| format!("sc_insn_{:x}", BASE + 16 * i as u64);
    let mut body = String::new();
    let mut case = |setup: &str, sym: String, check: &str| {
        body.push_str(&format!(
            "    {{ CpuCtx c; c.rsp = (uint64_t)(uintptr_t)(stack + 2048); c.rsi = (uint64_t)(uintptr_t)src; c.rdi = (uint64_t)(uintptr_t)dst; std::memset(dst, 0xEE, sizeof dst); {setup} {sym}(&c); {check} }}\n"
        ));
    };
    // ---- MMX ----
    case("c.mm[3] = 0x1122334455667788ull;", s(0), "CHECK_EQ(c.mm[3], 0x1122334455667788ull); CHECK_EQ(c.rip, (uint64_t)(uintptr_t)c.image_base_host + 0x1002ull);");
    case("", s(1), "CHECK_EQ(c.mm[0], 0x8877665544332211ull);");
    case("c.mm[0] = 0xA1B2C3D4E5F60718ull; c.mm[2] = 1;", s(2), "CHECK_EQ(c.mm[2], 0xA1B2C3D4E5F60718ull);");
    case("c.mm[0] = 0x0102030405060708ull;", s(3), "uint64_t v; std::memcpy(&v, dst, 8); CHECK_EQ(v, 0x0102030405060708ull); CHECK_EQ(dst[8], 0xEE);");
    case("c.mm[3] = 0xCAFEull; c.mm[1] = 7;", s(4), "CHECK_EQ(c.mm[1], 0xCAFEull);");
    case("c.mm[0] = 0x0102030405060708ull;", s(5), "uint32_t v; std::memcpy(&v, dst, 4); CHECK_EQ(v, 0x05060708u); CHECK_EQ(dst[4], 0xEE);");
    case("c.mm[1] = 0x89ABCDEF01234567ull; c.rax = ~0ull;", s(6), "CHECK_EQ(c.rax, 0x01234567ull);");
    case("c.mm[0] = 0x00FF7F8001FE1080ull; c.mm[1] = 0xFF00807F02FD2070ull;", s(7), "CHECK_EQ(c.mm[0], 0x00007F7F01FD1070ull);");
    case("c.mm[1] = 0x00FF7F8001FE1080ull; c.mm[2] = 0xFF00807F02FD2070ull;", s(8), "CHECK_EQ(c.mm[1], 0xFFFF808002FE2080ull);");
    case("c.mm[1] = 0x0000000000000000ull;", s(9), "CHECK_EQ(c.mm[1], 0x8877665544332211ull);");
    case("c.mm[7] = 0x123456789ull;", s(10), "CHECK_EQ(c.mm[7], 0);");
    case("c.mm[0] = 0xF0F0000000000001ull; c.mm[1] = 0x0F0F000000000100ull;", s(11), "CHECK_EQ(c.mm[0], 0xFFFF000000000101ull);");
    case("c.mm[0] = 0xFFFF7FFF00010000ull; c.mm[1] = 0x0001000100020000ull;", s(12), "CHECK_EQ(c.mm[0], 0x0000800000030000ull);");
    // src+8 = words 0xFF80 (−128), 0x0080 (128), 0x007F, 0x8000 → bytes 4..7; mm2 → bytes 0..3
    case("c.mm[2] = 0x7FFFFF7F0001FFFFull;", s(13), "CHECK_EQ(c.mm[2], 0x807F7F807F8001FFull);");
    case("c.mm[0] = 0x8000007F0100FF80ull; c.mm[2] = 0x7FFF00FF0001FFFFull;", s(14), "CHECK_EQ(c.mm[0], 0xFFFF0100007FFF00ull);");
    case("c.mm[2] = 0x8877665544332211ull; c.mm[0] = 0xFFEEDDCCBBAA9988ull;", s(15), "CHECK_EQ(c.mm[2], 0xFFEEDDCC88776655ull);");
    case("c.mm[2] = 0x0807060504030201ull; c.mm[7] = 0;", s(16), "CHECK_EQ(c.mm[2], 0x0008000700060005ull);");
    case("c.mm[0] = 0x0807060504030201ull; c.mm[7] = 0;", s(17), "CHECK_EQ(c.mm[0], 0x0004000300020001ull);");
    // m32: só src[0..3] (11 22 33 44) entram; src[4..] tem outro conteúdo
    case("c.mm[0] = 0xA0A0A0A0B0B1B2B3ull;", s(18), "CHECK_EQ(c.mm[0], 0x44B033B122B211B3ull);");
    // ---- x87 soft-f80 ----
    case(
        "const double d = -123.456; std::memcpy(src, &d, 8);",
        s(20),
        "CHECK_EQ(c.x87_top, 7); CHECK_EQ(c.x87_tag, 0x80); CHECK_EQ(c.x87_st[7].mant, 0xF6E978D4FDF3B800ull); CHECK_EQ(c.x87_st[7].se, 0xC005);",
    );
    case(
        "const uint64_t snan = 0x7FF0000000000001ull; std::memcpy(src, &snan, 8);",
        s(20),
        "CHECK_EQ(c.x87_st[7].mant, 0xC000000000000800ull); CHECK_EQ(c.x87_st[7].se, 0x7FFF);",
    );
    case(
        "const uint64_t den = 0x0000000000000001ull; std::memcpy(src, &den, 8);",
        s(20),
        "CHECK_EQ(c.x87_st[7].mant, 0x8000000000000000ull); CHECK_EQ(c.x87_st[7].se, 0x3BCD);",
    );
    case("", s(21), "CHECK_EQ(c.x87_top, 7); CHECK_EQ(c.x87_tag, 0x80); CHECK_EQ(c.x87_st[7].mant, 0); CHECK_EQ(c.x87_st[7].se, 0);");
    // fld [rsi] → fstp tbyte [rdi]: 10 bytes exatos, pilha volta a vazia, byte 10 intocado
    case(
        &format!("const double d = -123.456; std::memcpy(src, &d, 8); {}(&c);", s(20)),
        s(22),
        "static const uint8_t want[11] = {0x00, 0xB8, 0xF3, 0xFD, 0xD4, 0x78, 0xE9, 0xF6, 0x05, 0xC0, 0xEE}; \
         for (int i = 0; i < 11; ++i) CHECK_EQ(dst[i], want[i]); CHECK_EQ(c.x87_top, 0); CHECK_EQ(c.x87_tag, 0);",
    );
    // fstp tbyte com a pilha vazia: real indefinido (FFFF C000000000000000)
    case(
        "",
        s(22),
        "static const uint8_t want[10] = {0, 0, 0, 0, 0, 0, 0, 0xC0, 0xFF, 0xFF}; for (int i = 0; i < 10; ++i) CHECK_EQ(dst[i], want[i]); CHECK_EQ(c.x87_top, 1);",
    );
    // fldz; fstp st(0) (fim do %Lf em VscanfCore) → pilha vazia
    case(&format!("{}(&c);", s(21)), s(23), "CHECK_EQ(c.x87_top, 0); CHECK_EQ(c.x87_tag, 0);");
    // fld 1.0; fldz; fstp st(1) → ST0 = +0 (ST1 recebeu o 0 e virou o topo)
    case(
        &format!("const double d = 1.0; std::memcpy(src, &d, 8); {}(&c); {}(&c);", s(20), s(21)),
        s(24),
        "CHECK_EQ(c.x87_top, 7); CHECK_EQ(c.x87_tag, 0x80); CHECK_EQ(c.x87_st[7].mant, 0); CHECK_EQ(c.x87_st[7].se, 0);",
    );
    // ---- rcp / rsqrt: fiação do lifter (valores = runtime; especiais do SDM conferidos) ----
    let lanes = "c.xmm[1] = sc_xmm_u64x2(0x400000003F800000ull, 0x7F80000080000000ull); c.xmm[0] = sc_xmm_u64x2(~0ull, ~0ull);";
    case(
        lanes,
        s(25),
        "CHECK_EQ(sc_xu32(c.xmm[0], 0), sc_f32_bits(sc_rcpss_f32(1.0f, 0x1F80u))); CHECK_EQ(sc_xu32(c.xmm[0], 1), sc_f32_bits(sc_rcpss_f32(2.0f, 0x1F80u))); \
         CHECK_EQ(sc_xu32(c.xmm[0], 2), 0xFF800000u); CHECK_EQ(sc_xu32(c.xmm[0], 3), 0u);",
    );
    case(
        "const float f[4] = {4.0f, 0.25f, -0.0f, 0.0f}; std::memcpy(src, f, 16); c.mxcsr = 0x9F80u;",
        s(26),
        "CHECK_EQ(sc_xu32(c.xmm[0], 0), sc_f32_bits(sc_rcpss_f32(4.0f, 0x9F80u))); CHECK_EQ(sc_xu32(c.xmm[0], 2), 0xFF800000u); CHECK_EQ(sc_xu32(c.xmm[0], 3), 0x7F800000u);",
    );
    case(
        lanes,
        s(27),
        "CHECK_EQ(sc_xu32(c.xmm[0], 0), sc_f32_bits(sc_rsqrtss_f32(1.0f, 0x1F80u))); CHECK_EQ(sc_xu32(c.xmm[0], 1), sc_f32_bits(sc_rsqrtss_f32(2.0f, 0x1F80u))); \
         CHECK_EQ(sc_xu32(c.xmm[0], 2), 0xFF800000u); CHECK_EQ(sc_xu32(c.xmm[0], 3), 0u);",
    );
    case(
        "const float f[4] = {4.0f, 16.0f, 0.0f, 1.0f}; std::memcpy(src, f, 16);",
        s(28),
        "CHECK_EQ(sc_xu32(c.xmm[0], 1), sc_f32_bits(sc_rsqrtss_f32(16.0f, 0x1F80u))); CHECK_EQ(sc_xu32(c.xmm[0], 2), 0x7F800000u);",
    );
    // escalares preservam as lanes 1..3 do destino
    case(
        "c.xmm[1] = sc_xmm_u64x2(0x40800000ull, 0); c.xmm[0] = sc_xmm_u64x2(0x1111111122222222ull, 0x3333333344444444ull);",
        s(29),
        "CHECK_EQ(sc_xu32(c.xmm[0], 0), sc_f32_bits(sc_rsqrtss_f32(4.0f, 0x1F80u))); CHECK_EQ(sc_xu32(c.xmm[0], 1), 0x11111111u); CHECK_EQ(sc_xu64(c.xmm[0], 1), 0x3333333344444444ull);",
    );
    case(
        "c.xmm[1] = sc_xmm_u64x2(0xFF800000ull, 0); c.xmm[0] = sc_xmm_u64x2(0x1111111122222222ull, 0x3333333344444444ull);",
        s(30),
        "CHECK_EQ(sc_xu32(c.xmm[0], 0), 0x80000000u); CHECK_EQ(sc_xu32(c.xmm[0], 1), 0x11111111u); CHECK_EQ(sc_xu64(c.xmm[0], 1), 0x3333333344444444ull);",
    );
    // ---- string moves (Movsd_m32_m32 / Movsq_m64_m64); DF = 0 (ABI; o binário não tem `std`) ----
    case("", s(32), "uint32_t v; std::memcpy(&v, dst, 4); CHECK_EQ(v, 0x44332211u); CHECK_EQ(dst[4], 0xEE); CHECK_EQ(c.rsi, (uint64_t)(uintptr_t)(src + 4)); CHECK_EQ(c.rdi, (uint64_t)(uintptr_t)(dst + 4));");
    case("", s(33), "uint64_t v; std::memcpy(&v, dst, 8); CHECK_EQ(v, 0x8877665544332211ull); CHECK_EQ(dst[8], 0xEE); CHECK_EQ(c.rsi, (uint64_t)(uintptr_t)(src + 8)); CHECK_EQ(c.rdi, (uint64_t)(uintptr_t)(dst + 8));");
    case("c.rcx = 3;", s(34), "CHECK_EQ(std::memcmp(dst, src, 12), 0); CHECK_EQ(dst[12], 0xEE); CHECK_EQ(c.rcx, 0); CHECK_EQ(c.rdi, (uint64_t)(uintptr_t)(dst + 12));");
    let mut harness = String::from(HARNESS_PRELUDE);
    for f in &fns {
        harness.push_str(&format!("extern \"C\" void {}(CpuCtx *);\n", f.symbol));
    }
    harness.push_str(
        "alignas(16) static uint8_t src[64] = {0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x80, 0xFF, 0x80, 0x00, 0x7F, 0x00, 0x00, 0x80, 0xA5, 0xA5};\n\
         alignas(16) static uint8_t dst[64];\nalignas(16) static uint8_t stack[4096];\nint main() {\n",
    );
    harness.push_str("    static const uint8_t src0[18] = {0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x80, 0xFF, 0x80, 0x00, 0x7F, 0x00, 0x00, 0x80, 0xA5, 0xA5};\n");
    harness.push_str(&body.replace("std::memset(dst, 0xEE, sizeof dst);", "std::memset(dst, 0xEE, sizeof dst); std::memcpy(src, src0, sizeof src0);"));
    harness.push_str("    std::printf(\"%d verificações, %s\\n\", g_checks, g_fail ? \"FALHOU\" : \"OK\");\n    return g_fail;\n}\n");
    let tu = lift::render_unit(&fns, "teste: MMX + x87 soft-f80 + rcp/rsqrt");
    let arch: &[&str] = if cfg!(target_os = "macos") { &["-arch", "arm64"] } else { &[] };
    if cfg!(target_arch = "aarch64") || !cfg!(target_os = "macos") {
        let out = build_run(&tmp("fase3_familias"), &tu, &harness, &[], arch);
        assert!(out.contains("OK"), "{out}");
        eprintln!("{}", out.trim());
    }
    // x86_64 (alvo secundário): só compila (sem executar; a Rosetta não é usada aqui).
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        let d = tmp("fase3_familias_x86_obj");
        let p = d.join("lifted.cpp");
        std::fs::write(&p, &tu).unwrap();
        lift::compile::compile_object("clang++", &include_dir(), &p, &d.join("lifted.o"), &["-arch", "x86_64"]).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn vp6_mmx_reais_ponta_a_ponta_arm64() {
    let Some((bin, db, fx)) = real_inputs() else { return };
    const UNPACK: u64 = 0x100473c60; // _UnpackBlock_MMX (cai em UnpackBlock_Loop0, outra entrada → tail call)
    const RECON: u64 = 0x100473cc0; // _ReconBlock_MMX
    let p = Program::load(&bin, &db, &fx).unwrap();
    assert_eq!(p.func_name(UNPACK), "_UnpackBlock_MMX");
    assert_eq!(p.func_name(RECON), "_ReconBlock_MMX");
    let fns = lift::lift_many(&p, &[UNPACK, RECON], true, &BTreeSet::new(), &LiftOptions::default()).unwrap();
    let names: Vec<&str> = fns.iter().map(|f| f.name.as_str()).collect();
    assert!(names.contains(&"UnpackBlock_Loop0") && names.contains(&"ReconBlock_Loop1"), "{names:?}");
    assert!(fns.iter().all(|f| f.unsupported.is_empty()));
    let tu = lift::render_unit(&fns, "teste: VP6 MMX real");
    assert!(tu.contains("sc_mmx_punpcklbw") && tu.contains("sc_mmx_packuswb") && tu.contains("sc_mmx_paddw"));
    if !have_clang() || !cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        eprintln!("teste nativo arm64: pulando neste host");
        return;
    }
    let harness = format!(
        r#"{HARNESS_PRELUDE}
#include <random>
extern "C" void sc_fn_100473c60(CpuCtx *ctx);
extern "C" void sc_fn_100473cc0(CpuCtx *ctx);
alignas(16) static uint8_t stack[8192];
static uint8_t fake_image[16];
int main() {{
    std::mt19937 rng(0x5C6);
    int bad = 0;
    for (int it = 0; it < 2000; ++it) {{
        const unsigned stride = 8 + (rng() % 40);
        static uint8_t src[8 * 64];
        static int16_t blk[64], a[64], b[64];
        static uint8_t out[8 * 64], ref[8 * 64];
        for (auto &x : src) x = (uint8_t)rng();
        for (int i = 0; i < 64; ++i) {{ a[i] = (int16_t)(rng() % 700 - 200); b[i] = (int16_t)rng(); if (it % 7 == 0) b[i] = (int16_t)(rng() % 512 - 256); }}
        // UnpackBlock_MMX(src, int16 dst[64], stride): bytes → words, 8 linhas
        CpuCtx c; c.image_base_host = fake_image; c.rsp = (uint64_t)(uintptr_t)(stack + 4096);
        c.rdi = (uint64_t)(uintptr_t)src; c.rsi = (uint64_t)(uintptr_t)blk; c.rdx = stride;
        sc_push64(&c, kScGuestReturnSentinel); const uint64_t rsp0 = c.rsp + 8;
        sc_fn_100473c60(&c);
        CHECK_EQ(c.rsp, rsp0);
        for (int r = 0; r < 8; ++r) for (int i = 0; i < 8; ++i) if (blk[r * 8 + i] != src[r * stride + i]) ++bad;
        // ReconBlock_MMX(int16 a[64], int16 b[64], uint8 dst, stride): sat_u8(a + b) (soma de 16 bits modular)
        std::memset(out, 0xEE, sizeof out); std::memset(ref, 0xEE, sizeof ref);
        for (int r = 0; r < 8; ++r) for (int i = 0; i < 8; ++i) {{
            const int16_t s = (int16_t)(uint16_t)((uint16_t)a[r * 8 + i] + (uint16_t)b[r * 8 + i]);
            ref[r * stride + i] = (uint8_t)(s < 0 ? 0 : s > 255 ? 255 : s);
        }}
        CpuCtx d; d.image_base_host = fake_image; d.rsp = (uint64_t)(uintptr_t)(stack + 4096);
        d.rdi = (uint64_t)(uintptr_t)a; d.rsi = (uint64_t)(uintptr_t)b; d.rdx = (uint64_t)(uintptr_t)out; d.rcx = stride;
        sc_push64(&d, kScGuestReturnSentinel);
        sc_fn_100473cc0(&d);
        CHECK_EQ(d.rsp, rsp0);
        if (std::memcmp(out, ref, sizeof out) != 0) ++bad;
    }}
    CHECK_EQ(bad, 0);
    std::printf("%d verificações, %s\n", g_checks, g_fail ? "FALHOU" : "OK");
    return g_fail;
}}
"#
    );
    let out = build_run(&tmp("vp6_mmx_e2e"), &tu, &harness, &[], &["-arch", "arm64"]);
    assert!(out.contains("4001 verificações, OK"), "{out}");
    eprintln!("{}", out.trim());
}

#[test]
fn vscanfcore_x87_levanta_e_compila() {
    let Some((bin, db, fx)) = real_inputs() else { return };
    let p = Program::load(&bin, &db, &fx).unwrap();
    // As três instâncias de EA::StdC::ScanfLocal::VscanfCore (char, wchar_t e char32_t): as 24
    // instruções x87 do binário (8 em cada: fld m64, fldz, fstp m80 e 5 × fstp st(0)).
    let addrs: Vec<u64> = p.funcs.keys().copied().filter(|&a| p.func_name(a).starts_with("__ZN2EA4StdC10ScanfLocal10VscanfCore")).collect();
    assert_eq!(addrs.len(), 3, "{addrs:x?}");
    assert!(addrs.contains(&0x1001bbdd0));
    // Todas as 24 instruções x87 do binário (§2.6) estão nestas três funções e só usam st(0).
    let mut by_form: std::collections::BTreeMap<String, usize> = Default::default();
    for &a in &addrs {
        let c = cfg::build(&p, a).unwrap();
        for ins in c.insns.values() {
            let f = coverage::form_of(ins);
            if ins.cpuid_features().contains(&iced_x86::CpuidFeature::FPU) {
                *by_form.entry(f).or_default() += 1;
                if ins.code() == iced_x86::Code::Fstp_sti {
                    assert_eq!(ins.op0_register(), iced_x86::Register::ST0, "fstp st(i) com i != 0 em 0x{:x}", ins.ip());
                }
            }
        }
    }
    let n = |f: &str| by_form.get(f).copied().unwrap_or(0);
    assert_eq!(by_form.values().sum::<usize>(), 24, "{by_form:?}");
    assert_eq!((n("Fld_m64fp/m"), n("Fldz"), n("Fstp_m80fp/m"), n("Fstp_sti")), (3, 3, 3, 15), "{by_form:?}");
    let fns = lift::lift_many(&p, &addrs, false, &BTreeSet::new(), &LiftOptions::default()).unwrap();
    assert!(fns.iter().all(|f| f.unsupported.is_empty()));
    let tu = lift::render_unit(&fns, "teste: VscanfCore (x87 soft-f80)");
    let count = |s: &str| tu.matches(s).count();
    assert_eq!((count("sc_fld_m64(ctx, "), count("sc_fldz(ctx);"), count("sc_fstp_sti(ctx, 0u);"), count("sc_x87_pop(ctx);")), (3, 3, 15, 3));
    if have_clang() {
        let d = tmp("vscanfcore");
        let src = d.join("vscanf.cpp");
        std::fs::write(&src, &tu).unwrap();
        lift::compile::compile_object("clang++", &include_dir(), &src, &d.join("vscanf.o"), &[]).unwrap_or_else(|e| panic!("{e}"));
    }
}

#[test]
fn cobertura_673_formas_100_por_cento() {
    let Some((bin, db, fx)) = real_inputs() else { return };
    let forms = root().join("out/phase0/isa_forms.tsv");
    let p = Program::load(&bin, &db, &fx).unwrap();
    let cc = have_clang().then(|| coverage::CompileCfg { clang: "clang++".into(), include: include_dir() });
    let r = coverage::run(&p, &forms, &tmp("coverage_all"), cc.as_ref(), (1, 1)).unwrap();
    let bad: Vec<String> = r.forms.iter().filter_map(|f| f.error.as_ref().map(|e| format!("{}: {e}", f.form))).collect();
    assert!(bad.is_empty(), "formas não suportadas:\n{}", bad.join("\n"));
    assert_eq!((r.supported, r.forms.len()), (673, 673));
    assert_eq!(r.covered_total, 3_692_006);
    for (v, res) in &r.compiles {
        assert!(res.is_ok(), "compilação [{v}] falhou: {}", res.as_ref().unwrap_err());
    }
    // E todas as funções do binário levantam sem nenhuma instrução não suportada.
    let st = lift::scan_all(&p, &BTreeSet::new());
    assert_eq!((st.functions, st.lifted, st.unsupported_fns, st.cfg_errors.len()), (128_474, 128_474, 0, 0));
    eprintln!("673/673 formas; {}/{} funções sem instrução não suportada", st.lifted, st.functions);
}
