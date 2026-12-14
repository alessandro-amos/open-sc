//! Testes unitários do Passo 5.2b (`--native-sig`): liveness por partes, prova global (IND só
//! com os registradores de retorno da ABI, só nas funções de endereço tomado), junção do frame
//! por interseção e as inelegibilidades que mantêm a função no `--typed` byte a byte.

use super::native::*;
use super::*;
use iced_x86::{Decoder, DecoderOptions};
use std::sync::Arc;

const TEXT: u64 = 0x1_0000_1000;

fn insn(b: &[u8]) -> iced_x86::Instruction {
    Decoder::with_ip(64, b, TEXT, DecoderOptions::NONE).decode()
}

fn prog(funcs: &[(u64, &[u8])]) -> Program {
    let mut c = vec![0xCCu8; 0x100];
    for (a, b) in funcs {
        let o = (a - TEXT) as usize;
        c[o..o + b.len()].copy_from_slice(b);
    }
    let names: Vec<(u64, String)> = funcs.iter().map(|(a, _)| (*a, format!("_f{:x}", a - TEXT))).collect();
    let n: Vec<(u64, &str)> = names.iter().map(|(a, s)| (*a, s.as_str())).collect();
    Program::synthetic(TEXT, c, &n, vec![])
}

fn native(p: &Program, f: u64) -> TypedFn {
    let funcs: Vec<u64> = p.funcs.keys().copied().collect();
    let mut tcx = TypedCtx::new(None, None);
    tcx.native_sig = true;
    tcx.native = Some(Arc::new(NativeGlobal::compute(p, &funcs, None, 1)));
    let t = lift_function_typed(p, f, &LiftOptions::default(), &tcx).unwrap();
    assert!(t.fallback.is_none(), "{:?}", t.fallback);
    t
}

#[test]
fn partes_escrita_parcial_nao_le_o_resto() {
    let mut rw = Rw::default();
    // mov cl, 1: escreve só [0:8) de rcx, não lê nada
    let (r, w, mw) = rw.rwp(&insn(&[0xB1, 0x01]), false);
    assert_eq!((r, w, mw), (0, 0x1 << (4 * RCX), 0x1 << (4 * RCX)));
    // mov eax, ecx: lê [0:32) de rcx, escreve rax inteiro (extensão com zero)
    let (r, w, _) = rw.rwp(&insn(&[0x89, 0xC8]), false);
    assert_eq!((r, w), (0x7 << (4 * RCX), pbit(RAX)));
    // mov ah, 1: só [8:16)
    let (_, w, _) = rw.rwp(&insn(&[0xB4, 0x01]), false);
    assert_eq!(w, 0x2 << (4 * RAX));
    // cmovne eax, ecx: lê eax antigo e sempre escreve rax inteiro (iced: EAX:Read, RAX:Write)
    let (r, w, _) = rw.rwp(&insn(&[0x0F, 0x45, 0xC1]), false);
    assert_eq!((r, w), ((0x7 << (4 * RAX)) | (0x7 << (4 * RCX)), pbit(RAX)));
    // cmovne rax, rcx: escrita condicional não mata (lê as partes que talvez escreva)
    let (r, w, mw) = rw.rwp(&insn(&[0x48, 0x0F, 0x45, 0xC1]), false);
    assert_eq!((w, mw), (0, pbit(RAX)));
    assert_eq!(r & pbit(RAX), pbit(RAX));
    // [rsp+8] como base: com skip_base não lê rsp
    let (r, _, _) = rw.rwp(&insn(&[0x48, 0x8B, 0x44, 0x24, 0x08]), true);
    assert_eq!(r & pbit(RSP), 0);
    // modelo antigo (por registrador): escrita parcial = leitura + escrita
    assert_eq!(rw.rw(&insn(&[0xB1, 0x01])), (bit(RCX), bit(RCX)));
}

#[test]
fn prova_global_ind_so_rax_rdx_e_direto_exato() {
    let f = TEXT; // call [rdi] ; mov eax, ecx (lixo de rcx) ; add rax, rdx ; ret
    let g = TEXT + 0x20; // mov rdx, rsi ; ret
    let h = TEXT + 0x40; // call g ; mov rax, rdx ; ret
    let p = prog(&[
        (f, &[0xFF, 0x17, 0x89, 0xC8, 0x48, 0x01, 0xD0, 0xC3]),
        (g, &[0x48, 0x89, 0xF2, 0xC3]),
        (h, &[0xE8, 0xDB, 0xFF, 0xFF, 0xFF, 0x48, 0x89, 0xD0, 0xC3]),
    ]);
    let gl = NativeGlobal::compute(&p, &[f, g, h], None, 1);
    // A depois do call indireto = rcx (lixo: `mov eax, ecx`) e rdx (`add rax, rdx`): IND só rdx
    assert_eq!(gl.ind, bit(RDX), "IND = ABI (rcx lido depois do call indireto é lixo)");
    assert_eq!(gl.ret[&g] & bit(RDX), bit(RDX), "chamado direto: rdx lido pelo chamador");
    assert_eq!(gl.sites, 2);
    // sem dados de endereço tomado (sintético) toda função recebe o IND
    assert!(gl.is_taken(g));
    assert_eq!(gl.ret_of(g), bit(RAX) | bit(RDX));
}

#[test]
fn juncao_do_frame_por_intersecao() {
    // push rbx ; test edi, edi ; je L ; mov ebx, 1 ; L: mov eax, ebx ; pop rbx ; ret
    let f = TEXT;
    let p = prog(&[(f, &[0x53, 0x85, 0xFF, 0x74, 0x05, 0xBB, 0x01, 0x00, 0x00, 0x00, 0x89, 0xD8, 0x5B, 0xC3])]);
    let t = native(&p, f);
    assert!(t.native_fallback.is_none(), "{:?}\n{}", t.native_fallback, t.lifted.code);
    let c = &t.lifted.code;
    assert!(c.contains("static uint64_t fn_f0(uint64_t rdi, uint64_t rbx) {"), "{c}");
    assert!(!c.contains("ctx->rbx =") && !c.contains("sc::push") && !c.contains("sc_push"), "{c}");
    assert!(c.contains("    ctx->rax = fn_f0(ctx->rdi, ctx->rbx);\n    ctx->rsp += 8; // ret\n"), "{c}");
}

#[test]
fn red_zone_e_slot_de_push_ficam_no_typed() {
    // mov [rsp-8], rdi ; mov rax, [rsp-8] ; ret  (red zone)
    let rz = TEXT;
    // push rbx ; mov rax, [rsp] ; pop rbx ; ret  (lê o slot do push eliminado)
    let sl = TEXT + 0x20;
    let p = prog(&[(rz, &[0x48, 0x89, 0x7C, 0x24, 0xF8, 0x48, 0x8B, 0x44, 0x24, 0xF8, 0xC3]), (sl, &[0x53, 0x48, 0x8B, 0x04, 0x24, 0x5B, 0xC3])]);
    for (f, why) in [(rz, "red zone"), (sl, "slot de push")] {
        let t = native(&p, f);
        assert!(t.native_fallback.as_deref().is_some_and(|w| w.contains(why)), "{f:x}: {:?}", t.native_fallback);
        let typed = lift_function_typed(&p, f, &LiftOptions::default(), &TypedCtx::new(None, None)).unwrap();
        assert_eq!(t.lifted.code, typed.lifted.code, "fallback = --typed byte a byte");
    }
}

#[test]
fn escrita_parcial_com_resto_morto_vira_inteira_e_retorno_estreito() {
    // setne al ; ret  (bool: só al escrito; o resto de rax é o da entrada)
    let f = TEXT;
    let p = prog(&[(f, &[0x85, 0xFF, 0x0F, 0x95, 0xC0, 0xC3])]);
    let t = native(&p, f);
    let c = &t.lifted.code;
    assert!(c.contains("static uint8_t fn_f0(uint64_t rdi) {"), "{c}");
    assert!(c.contains("ctx->rax = (ctx->rax & ~0xFFull) | fn_f0(ctx->rdi);"), "{c}");
    assert!(!c.contains("& ~0xFFull) | static_cast"), "escrita parcial com resto morto: {c}");
}

#[test]
fn forward_returns_sequencia_de_saida() {
    let mut v: Vec<String> = ["    rax = rdi;", "    rdx = rsi;", "    ctx->rdx = rdx;", "    return rax;"].iter().map(|s| s.to_string()).collect();
    assert_eq!(forward_returns(&mut v), 2);
    assert_eq!(v, vec!["    ctx->rdx = rsi;".to_string(), "    return rdi;".to_string()]);
    // uso fora da sequência (depois de rótulo) não é tocado
    let mut w: Vec<String> = ["    rax = rdi;", "L_1:", "    return rax;"].iter().map(|s| s.to_string()).collect();
    assert_eq!(forward_returns(&mut w), 0);
    // carga não atravessa outra carga
    let mut x: Vec<String> = ["    rax = sc_load64(rdi);", "    sc_store64(rsi, 0x1ull);", "    return rax;"].iter().map(|s| s.to_string()).collect();
    assert_eq!(forward_returns(&mut x), 0);
    // `r15 = rax; rax = r15;` não vira `rax = rax;` (-Wself-assign): as duas linhas somem
    let mut y: Vec<String> = ["    rax = sc::call(ctx, f, 0x1ull, rbx);", "    r15 = rax;", "    rax = r15;", "    return rax;"].iter().map(|s| s.to_string()).collect();
    forward_returns(&mut y);
    assert!(!y.iter().any(|l| l.trim() == "rax = rax;"), "{y:?}");
    assert_eq!(y.last().unwrap(), "    return rax;", "{y:?}");
    // `rdx = ctx->rdx; ctx->rdx = rdx;` não vira o no-op `ctx->rdx = ctx->rdx;`
    let mut z: Vec<String> = ["    rdx = ctx->rdx;", "    ctx->rdx = rdx;", "    return 0u;"].iter().map(|s| s.to_string()).collect();
    forward_returns(&mut z);
    assert_eq!(z, vec!["    return 0u;".to_string()]);
}


#[test]
fn setcc_do_registrador_contra_ele_mesmo_vira_constante() {
    let mut v: Vec<String> = [
        "    rax = (rax & ~0xFFull) | static_cast<uint8_t>(rax != rax);",
        "    rcx = static_cast<uint8_t>(static_cast<uint32_t>(rdx) == static_cast<uint32_t>(rdx));",
        "    rdx = static_cast<uint8_t>(rcx != rax);",
        "    rsi = static_cast<uint8_t>(sc_load32(rdi) == sc_load32(rdi));",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    assert_eq!(fold_self_compare(&mut v), 2);
    assert_eq!(v[0], "    rax = (rax & ~0xFFull) | 0u;");
    assert_eq!(v[1], "    rcx = 1u;");
    assert_eq!(v[2], "    rdx = static_cast<uint8_t>(rcx != rax);");
    // carga pode ter efeito (trap): não é dobrada
    assert_eq!(v[3], "    rsi = static_cast<uint8_t>(sc_load32(rdi) == sc_load32(rdi));");
}

#[test]
fn inline_call_args_nao_dobra_sync_se_a_chamada_ainda_le_o_local() {
    // `mov rax, [rbx]; call [rax+0x108]` com rax exigido pelo alvo indireto (ABI): o local rax
    // continua lido no alvo, então `rax = vptr;` não pode sumir para dentro de `ctx->rax = ...`
    let mut v: Vec<String> = [
        "rax = sc_load64(rbx);",
        "ctx->rax = rax;",
        "rax = sc::icall(ctx, sc_load64(rax + 0x108ull), 0x1ull, rbx); // f",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    inline_call_args(&mut v);
    assert!(v.iter().any(|l| l == "rax = sc_load64(rbx);"), "{v:?}");
    assert!(v.iter().all(|l| !l.starts_with("ctx->rax = sc_load64")), "{v:?}");
    // sem outro uso, a sincronização recebe a expressão
    let mut w: Vec<String> = ["rdx = rbx + 0x8ull;", "ctx->rdx = rdx;", "rax = sc::icall(ctx, sc_load64(rbx), 0x1ull, rbx);"].iter().map(|s| s.to_string()).collect();
    assert_eq!(inline_call_args(&mut w), 1);
    assert_eq!(w[0], "ctx->rdx = rbx + 0x8ull;");
}

// ---------------------------------------------------------------------------------------------
// N1 / N3 (ADVERSARIAL_AUDIT_PRE_RUST.md §3.1): fallthrough/switch para outra função é tail call;
// `musttail` nunca no corpo nativo; sem prova, a prova global é conservadora.

/// f: `mov eax, 1` e cai em g (sem ret); g: `mov rdx, rsi; ret`; h: `call f; mov rax, rdx; ret`.
fn prog_fallthrough() -> (Program, u64, u64, u64) {
    let (f, g, h) = (TEXT, TEXT + 5, TEXT + 0x20);
    let p = prog(&[(f, &[0xB8, 0x01, 0x00, 0x00, 0x00]), (g, &[0x48, 0x89, 0xF2, 0xC3]), (h, &[0xE8, 0xDB, 0xFF, 0xFF, 0xFF, 0x48, 0x89, 0xD0, 0xC3])]);
    (p, f, g, h)
}

#[test]
fn n1_fallthrough_para_outra_funcao_e_tail_e_fica_no_typed() {
    let (p, f, g, _) = prog_fallthrough();
    let cfg = crate::lift::cfg::build(&p, f).unwrap();
    assert_eq!(other_exits(&cfg, f), vec![Dest::Func(g)]);
    let t = native(&p, f);
    let why = t.native_fallback.as_deref().unwrap_or("");
    assert!(why.contains("N1") && why.contains("fallthrough"), "{why}");
    // o --typed (CpuCtx inteiro) é quem escreve o tail call; idêntico ao --typed sem --native-sig
    assert!(t.lifted.code.contains("[[clang::musttail]] return sc_fn_100001005(ctx);"), "{}", t.lifted.code);
    let typed = lift_function_typed(&p, f, &LiftOptions::default(), &TypedCtx::new(None, None)).unwrap();
    assert_eq!(t.lifted.code, typed.lifted.code, "fallback = --typed byte a byte");
    assert!(!t.lifted.code.contains("static "), "nenhum corpo nativo: {}", t.lifted.code);
}

#[test]
fn n1_prova_global_propaga_pelo_fallthrough() {
    let (p, f, g, h) = prog_fallthrough();
    let gl = NativeGlobal::compute(&p, &[f, g, h], None, 1);
    // h lê rdx depois de `call f`; f cai em g, então o rdx de g chega a h: g precisa devolvê-lo
    assert_eq!(gl.ret[&f] & bit(RDX), bit(RDX));
    assert_eq!(gl.ret[&g] & bit(RDX), bit(RDX), "necessidade do chamador de f atravessa o fallthrough");
}

#[test]
fn n1_switch_com_caso_em_outra_funcao_e_tail() {
    // f: jmp rax (jump table: caso 0 local → ret em f+2, caso 1 → g) ; g: ret
    let (f, g) = (TEXT, TEXT + 0x10);
    let mut c = vec![0xCCu8; 0x100];
    c[0..3].copy_from_slice(&[0xFF, 0xE0, 0xC3]);
    c[0x10] = 0xC3;
    let jt = crate::lift::program::JumpTable { site: f, func: f, table: 0, entries: 2, absolute: true, targets: vec![f + 2, g] };
    let p = Program::synthetic(TEXT, c, &[(f, "_f0"), (g, "_f10")], vec![jt]);
    let cfg = crate::lift::cfg::build(&p, f).unwrap();
    assert_eq!(other_exits(&cfg, f), vec![Dest::Func(g)]);
    let mut rw = Rw::default();
    let mut pl = Plan::default();
    let e = frame_for_test(&cfg, &mut rw, &mut pl).unwrap_err().to_string();
    assert!(e.contains("N1"), "{e}");
}

#[test]
fn n1_musttail_proibido_no_corpo_nativo() {
    let l = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(forbidden_in_native(&l(&["rax = rdi;", "[[clang::musttail]] return sc_fn_100001005(ctx);"])), Some("musttail"));
    assert_eq!(forbidden_in_native(&l(&["[[clang::musttail]] return sc_dispatch_resolve(ctx, rax)(ctx);"])), Some("musttail"));
    assert_eq!(forbidden_in_native(&l(&["return rax; // [[clang::musttail]] só em comentário"])), None);
    assert!(NATIVE_FORBIDDEN.contains(&"musttail") && NATIVE_FORBIDDEN.contains(&"sc_dispatch_resolve"));
}

#[test]
fn n3_sem_prova_nunca_degrada_para_so_rax() {
    // NativeGlobal vazio (prova não calculada) e função fora do conjunto: todos os caller-saved
    assert_eq!(NativeGlobal::default().ret_of(TEXT), CALLER);
    let (p, f, g, h) = prog_fallthrough();
    let gl = NativeGlobal::compute(&p, &[g, h], None, 1);
    assert_eq!(gl.ret_of(f), CALLER, "f fora do conjunto provado");
    // h: só rax provado (ninguém o chama, endereço tomado por padrão recebe o IND = vazio)
    assert_eq!(gl.ret_of(h), bit(RAX));
    // fronteira: h é override (manual) → o que h chama (f) devolve tudo; extra (src/manual) idem
    let extra: BTreeSet<u64> = [g].into_iter().collect();
    let gb = NativeGlobal::compute(&p, &[f, g, h], None, 1).with_boundary(&p, &[h], &extra, 1);
    assert!(gb.boundary.contains(&f) && gb.boundary.contains(&g));
    assert_eq!(gb.ret_of(f), CALLER);
    assert_eq!(gb.ret_of(g), CALLER);
    assert_eq!(gb.cfg_errors, 0);
}

#[test]
fn n3_emissao_sem_prova_sincroniza_todos_os_caller_saved_escritos() {
    // mov ecx, 1 ; mov eax, 2 ; ret — sem prova global: rcx também volta para o ctx
    let f = TEXT;
    let p = prog(&[(f, &[0xB9, 0x01, 0x00, 0x00, 0x00, 0xB8, 0x02, 0x00, 0x00, 0x00, 0xC3])]);
    let mut tcx = TypedCtx::new(None, None);
    tcx.native_sig = true; // native = None → NativeGlobal::default()
    let t = lift_function_typed(&p, f, &LiftOptions::default(), &tcx).unwrap();
    assert!(t.native_fallback.is_none(), "{:?}", t.native_fallback);
    assert!(t.lifted.code.contains("ctx->rcx = "), "N3: rcx precisa voltar ao ctx sem prova:\n{}", t.lifted.code);
    // com a prova (ninguém lê rcx): só rax
    let t2 = native(&p, f);
    assert!(!t2.lifted.code.contains("ctx->rcx = "), "{}", t2.lifted.code);
}
