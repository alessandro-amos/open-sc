//! Testes do `--typed` (Passo 5.2) sobre código `x86_64` real (bytes montados à mão) num
//! programa sintético: estruturas (if-then, if-then-else, early return, do-while, while, switch),
//! dobramento com/sem sinal, `ucomiss` (NaN), campos nomeados e determinismo (D1).

use super::*;
use crate::lift::program::JumpTable;

const TEXT: u64 = 0x1_0000_1000;

fn prog(code: &[u8], jts: Vec<JumpTable>) -> Program {
    let mut c = code.to_vec();
    c.resize(0x40.max(code.len()), 0xCC);
    Program::synthetic(TEXT, c, &[(TEXT, "_f")], jts)
}

fn typed(p: &Program, tcx: &TypedCtx) -> TypedFn {
    let t = lift_function_typed(p, TEXT, &LiftOptions::default(), tcx).unwrap();
    assert!(t.fallback.is_none(), "fallback: {:?}\n{}", t.fallback, t.lifted.code);
    t
}

fn code_of(code: &[u8]) -> (String, TypedStats) {
    let p = prog(code, vec![]);
    let t = typed(&p, &TypedCtx::default());
    (t.lifted.code, t.stats)
}

fn no_goto(c: &str) {
    assert!(!c.lines().any(|l| !l.trim_start().starts_with("//") && l.contains("goto ")), "goto inesperado:\n{c}");
}

#[test]
fn if_then() {
    let (c, st) = code_of(&[
        0x83, 0xFF, 0x05, // 0x0 cmp edi, 5
        0x75, 0x05, // 0x3 jne 0xa
        0xB8, 0x01, 0x00, 0x00, 0x00, // 0x5 mov eax, 1
        0xE8, 0xF1, 0xFF, 0xFF, 0xFF, // 0xa call 0x0
        0xC3, // 0xf ret
    ]);
    assert!(c.contains("    if (static_cast<uint32_t>(ctx->rdi) == 5u) {\n"), "{c}");
    assert!(!c.contains("} else"), "{c}");
    assert!(c.contains("sc::call(ctx, sc_fn_100001000, 0x100full); // _f\n"), "{c}");
    assert!(c.contains("    return sc::ret(ctx);\n"), "{c}");
    no_goto(&c);
    assert_eq!((st.st.ifs, st.st.elses, st.folded_int), (1, 0, 1));
    // `cmp` dobrado: nenhuma flag calculada
    assert!(!c.contains("sc_flags_sub32") && !c.contains("bool zf"), "{c}");
}

#[test]
fn if_then_else_com_sinal() {
    let (c, st) = code_of(&[
        0x83, 0xFF, 0x05, // 0x0 cmp edi, 5
        0x7C, 0x07, // 0x3 jl 0xc
        0xB8, 0x01, 0x00, 0x00, 0x00, // 0x5 mov eax, 1
        0xEB, 0x05, // 0xa jmp 0x11
        0xB8, 0x02, 0x00, 0x00, 0x00, // 0xc mov eax, 2
        0xE8, 0xEA, 0xFF, 0xFF, 0xFF, // 0x11 call 0x0
        0xC3, // 0x16 ret
    ]);
    assert!(c.contains("if (static_cast<int32_t>(ctx->rdi) "), "{c}");
    assert!(c.contains("} else {"), "{c}");
    no_goto(&c);
    assert_eq!((st.st.ifs, st.st.elses), (1, 1));
}

#[test]
fn early_return() {
    let (c, st) = code_of(&[
        0x48, 0x85, 0xFF, // 0x0 test rdi, rdi
        0x74, 0x06, // 0x3 je 0xb
        0xE8, 0xF6, 0xFF, 0xFF, 0xFF, // 0x5 call 0x0
        0xC3, // 0xa ret
        0xC3, // 0xb ret
    ]);
    assert!(c.contains("    if (ctx->rdi == 0) {\n        return sc::ret(ctx);\n    }\n"), "{c}");
    no_goto(&c);
    assert!(st.st.early_returns >= 1 && st.st.elses == 0, "{st:?}");
}

#[test]
fn do_while_sem_sinal() {
    let (c, st) = code_of(&[
        0xFF, 0xC0, // 0x0 inc eax
        0x39, 0xF8, // 0x2 cmp eax, edi
        0x72, 0xFA, // 0x4 jb 0x0
        0xC3, // 0x6 ret
    ]);
    assert!(c.contains("    do {\n"), "{c}");
    assert!(c.contains("} while (static_cast<uint32_t>(ctx->rax) < static_cast<uint32_t>(ctx->rdi));"), "{c}");
    no_goto(&c);
    assert_eq!(st.st.do_whiles, 1);
}

#[test]
fn while_com_break_implicito() {
    let (c, st) = code_of(&[
        0x39, 0xF8, // 0x0 cmp eax, edi
        0x73, 0x04, // 0x2 jae 0x8
        0xFF, 0xC0, // 0x4 inc eax
        0xEB, 0xF8, // 0x6 jmp 0x0
        0xC3, // 0x8 ret
    ]);
    assert!(c.contains("    while (static_cast<uint32_t>(ctx->rax) < static_cast<uint32_t>(ctx->rdi)) {\n"), "{c}");
    no_goto(&c);
    assert_eq!(st.st.whiles, 1);
}

#[test]
fn switch_por_alvo() {
    let jt = JumpTable { site: TEXT, func: TEXT, table: TEXT + 0x30, entries: 3, absolute: true, targets: vec![TEXT + 2, TEXT + 8, TEXT + 2] };
    let p = prog(
        &[
            0xFF, 0xE0, // 0x0 jmp rax (jump table)
            0xB8, 0x01, 0x00, 0x00, 0x00, // 0x2 mov eax, 1
            0xC3, // 0x7 ret
            0xB8, 0x02, 0x00, 0x00, 0x00, // 0x8 mov eax, 2
            0xC3, // 0xd ret
        ],
        vec![jt],
    );
    let t = typed(&p, &TypedCtx::default());
    let c = &t.lifted.code;
    assert!(c.contains("uint64_t jt_tgt_100001000 = 0;"), "{c}");
    assert!(c.contains("switch (jt_tgt_100001000) {"), "{c}");
    assert!(c.contains("case 0x1002:") && c.contains("case 0x1008:"), "{c}");
    assert!(c.contains("default:") && c.contains("sc_trap_invalid_switch(ctx, 0x100001000ull, jt_tgt_100001000);"), "{c}");
    no_goto(c);
    assert_eq!(t.stats.st.switches, 1);
}

#[test]
fn ucomiss_nan_usa_predicado_exato() {
    let (c, st) = code_of(&[
        0x0F, 0x2E, 0xC1, // 0x0 ucomiss xmm0, xmm1
        0x75, 0x05, // 0x3 jne 0xa
        0xB8, 0x01, 0x00, 0x00, 0x00, // 0x5 mov eax, 1
        0xE8, 0xF1, 0xFF, 0xFF, 0xFF, // 0xa call 0x0
        0xC3, // 0xf ret
    ]);
    // jne é ZF == 0: NaN (não ordenado) dá ZF=1 → "igual" (bug real de cTransform::operator=); a
    // condição precisa vir de sc_ucomiss, nunca de `!=` em float.
    assert!(c.contains("if (!sc::jcc_ne(sc_ucomiss(sc_xf32(ctx->xmm[0], 0), sc_xf32(ctx->xmm[1], 0), ctx->mxcsr))) {"), "{c}");
    assert!(!c.contains(" != sc_xf32") && !c.contains("float"), "{c}");
    assert_eq!(st.folded_fp, 1);
}

#[test]
fn flags_vivas_nao_dobram() {
    // cmp; jne; e o alvo lê CF (adc) → flags vivas depois do salto: nada é dobrado.
    let (c, st) = code_of(&[
        0x39, 0xF8, // 0x0 cmp eax, edi
        0x75, 0x02, // 0x2 jne 0x6
        0xFF, 0xC0, // 0x4 inc eax (preserva CF)
        0x83, 0xD0, 0x00, // 0x6 adc eax, 0
        0xC3, // 0x9 ret
    ]);
    assert_eq!(st.folded_int, 0, "{c}");
    assert!(c.contains("if (!zf)") || c.contains("if (zf)"), "{c}");
}

#[test]
fn dobramento_int_cond() {
    use ConditionCode as C;
    let ic = |t, cc, w, imm, same| int_cond(t, cc, w, "A", "B", imm, same).map(|x| x.0);
    // cmp sem sinal / com sinal
    assert_eq!(ic(false, C::b, 4, None, false).unwrap(), "A < B");
    assert_eq!(ic(false, C::a, 8, Some(0x10), false).unwrap(), "A > 0x10ull");
    assert_eq!(ic(false, C::l, 4, None, false).unwrap(), "static_cast<int32_t>(A) < static_cast<int32_t>(B)");
    assert_eq!(ic(false, C::ge, 8, Some(u64::MAX), false).unwrap(), "static_cast<int64_t>(A) >= -1");
    assert_eq!(ic(false, C::g, 1, Some(0x7e), false).unwrap(), "static_cast<int8_t>(A) > 126");
    assert_eq!(ic(false, C::e, 2, Some(0x1234), false).unwrap(), "A == 0x1234");
    assert_eq!(ic(false, C::s, 4, Some(0), false).unwrap(), "static_cast<int32_t>(A) < 0");
    // test
    assert_eq!(ic(true, C::e, 8, None, true).unwrap(), "A == 0");
    assert_eq!(ic(true, C::ne, 1, Some(0x80), false).unwrap(), "(A & 0x80) != 0");
    assert_eq!(ic(true, C::s, 4, None, true).unwrap(), "static_cast<int32_t>(A) < 0");
    assert_eq!(ic(true, C::le, 4, None, true).unwrap(), "static_cast<int32_t>(A) <= 0");
    // tautologias e flags sem forma legível → predicado exato sc::jcc_*
    assert!(ic(false, C::ae, 4, Some(0), false).is_none());
    assert!(ic(false, C::be, 1, Some(0xff), false).is_none());
    assert!(ic(false, C::l, 4, Some(0x8000_0000), false).is_none());
    assert!(ic(false, C::g, 8, Some(i64::MAX as u64), false).is_none());
    assert!(ic(false, C::o, 4, None, false).is_none());
    assert!(ic(true, C::b, 4, None, true).is_none());
    assert!(int_cond(false, C::e, 4, "A", "A", None, false).is_none(), "auto-comparação");
    // negação
    assert_eq!(int_cond(false, C::b, 4, "A", "B", None, false).unwrap().1, "A >= B");
    assert_eq!(negate("zf"), "!zf");
    assert_eq!(negate("!zf"), "zf");
    assert_eq!(negate("a < b"), "!(a < b)");
}

fn foo_ann() -> Arc<Annotations> {
    let classes = r#"{"format":"sc-analyze types v1","classes":[
{"name":"GB::cFoo","module":null,"source":null,"sizeof":null,
"vtables":[{"vtable":"0x100f00000","symbol":"__ZTVN2GB4cFooE","sub_offset":"0x0","point":"0x100f00010","slots":[]}],
"bases":[],"estimated_base":null,
"fields":[
  {"offset":"0x0","width":8,"raw":"ptr","reads":1,"writes":0,"indexed":0,"derefs":1,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0},
  {"offset":"0x10","width":4,"raw":"int","reads":1,"writes":0,"indexed":0,"derefs":0,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0},
  {"offset":"0x14","width":4,"raw":"int","reads":0,"writes":1,"indexed":0,"derefs":0,"via_ptr":0,"site":"0x0","type":null,"type_evidence":[],"vptr":[],"vslots":[],"vcandidates":[],"vcand_count":0}],
"methods":[["0x100001000","GB::cFoo::Update()","certain",false]]}
]}"#;
    let mut a = Annotations::default();
    a.add_classes(&annotate::parse_json(classes).unwrap()).unwrap();
    let toml = "[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x10\"\nto = \"mnCount\"\n[[rename]]\nscope = \"GB::cFoo\"\nfrom = \"m_0x0\"\nto = \"naoUsar\"\n";
    assert_eq!(a.add_renames(toml).unwrap(), (2, 0, 0));
    Arc::new(a)
}

#[test]
fn campos_nomeados_e_self() {
    let p = prog(
        &[
            0x48, 0x89, 0xFB, // 0x0 mov rbx, rdi
            0x8B, 0x47, 0x10, // 0x3 mov eax, [rdi+0x10]
            0x89, 0x43, 0x14, // 0x6 mov [rbx+0x14], eax
            0x48, 0x8B, 0x0B, // 0x9 mov rcx, [rbx]
            0xFF, 0x51, 0x18, // 0xc call [rcx+0x18]
            0x89, 0x43, 0x10, // 0xf mov [rbx+0x10], eax     rbx sobrevive ao call
            0x89, 0x47, 0x10, // 0x12 mov [rdi+0x10], eax    rdi não: sem self
            0xC3, // 0x15 ret
        ],
        vec![],
    );
    let mut tcx = TypedCtx::new(Some(foo_ann()), None);
    tcx.field_views = false;
    assert_eq!(tcx.ns, vec!["GB_cFoo".to_string()]);
    let t = typed(&p, &tcx);
    let c = &t.lifted.code;
    assert!(c.contains("    uint64_t &rax = ctx->rax, &rcx = ctx->rcx, &rbx = ctx->rbx, &rdi = ctx->rdi; // registradores guest (aliases de ctx->)\n    namespace off = sc_off::GB_cFoo;\n    const uint64_t self = rdi; // this: GB::cFoo*\n"), "{c}");
    assert!(c.contains("    rbx = self;\n"), "{c}");
    assert!(c.contains("    rax = sc::field_get<uint32_t>(self, off::mnCount);\n"), "{c}");
    assert!(c.contains("    sc::field_set<uint32_t>(self, off::m_0x14, static_cast<uint32_t>(rax));\n"), "{c}");
    assert!(c.contains("    rcx = sc::field_get<uint64_t>(self, off::vptr);\n"), "vptr nunca renomeado: {c}");
    assert!(c.contains("    sc::vcall(ctx, rcx, 0x18ull, 0x100full); // slot +0x18\n"), "{c}");
    assert!(c.contains("    sc::field_set<uint32_t>(self, off::mnCount, static_cast<uint32_t>(rax));\n"), "{c}");
    assert!(c.contains("    sc_store32(rdi + 0x10ull, static_cast<uint32_t>(rax));\n"), "rdi depois do call não é self: {c}");
    let o = &t.offsets["GB_cFoo"];
    assert_eq!(o.0, "GB::cFoo");
    assert_eq!(o.1.iter().map(|(k, v)| (k.as_str(), v.off, v.via_off, v.via_view)).collect::<Vec<_>>(), vec![("m_0x14", 0x14, true, false), ("mnCount", 0x10, true, false), ("vptr", 0, true, false)]);
    let mut r = String::new();
    render_offsets(&mut r, &t.offsets);
    assert!(r.contains("namespace sc_off::GB_cFoo { // GB::cFoo\n    constexpr uint32_t vptr = 0x0;\n    constexpr uint32_t mnCount = 0x10;\n    constexpr uint32_t m_0x14 = 0x14;\n}\n"), "{r}");
    assert_eq!((t.stats.field_get, t.stats.field_set, t.stats.self_fns, t.stats.calls_vcall), (2, 2, 1, 1));
}

/// Mesmo programa de `campos_nomeados_e_self`.
fn prog_campos() -> Program {
    prog(
        &[
            0x48, 0x89, 0xFB, // 0x0 mov rbx, rdi
            0x8B, 0x47, 0x10, // 0x3 mov eax, [rdi+0x10]
            0x89, 0x43, 0x14, // 0x6 mov [rbx+0x14], eax
            0x48, 0x8B, 0x0B, // 0x9 mov rcx, [rbx]
            0xFF, 0x51, 0x18, // 0xc call [rcx+0x18]
            0x89, 0x43, 0x10, // 0xf mov [rbx+0x10], eax
            0x89, 0x47, 0x10, // 0x12 mov [rdi+0x10], eax
            0xC3, // 0x15 ret
        ],
        vec![],
    )
}

#[test]
fn self_seta_campo_com_visao() {
    let p = prog_campos();
    let tcx = TypedCtx::new(Some(foo_ann()), None);
    assert!(tcx.field_views);
    let t = typed(&p, &tcx);
    let c = &t.lifted.code;
    assert!(c.contains("    const ScView_GB_cFoo self{rdi}; // this: GB::cFoo*\n"), "{c}");
    assert!(c.contains("    rax = self->mnCount;\n"), "{c}");
    assert!(c.contains("    self->m_0x14 = static_cast<uint32_t>(rax);\n"), "{c}");
    assert!(c.contains("    rcx = self->vptr;\n"), "{c}");
    assert!(c.contains("    self->mnCount = static_cast<uint32_t>(rax);\n"), "{c}");
    assert!(!c.contains("off::") && !c.contains("sc::field_") && !c.contains("namespace off"), "{c}");
    assert_eq!((t.stats.view_fns, t.stats.view_reads, t.stats.view_writes), (1, 2, 2));
    let mut r = String::new();
    render_offsets(&mut r, &t.offsets);
    assert!(!r.contains("sc_off::"), "{r}");
    assert!(
        r.contains("namespace {\nstruct ScView_GB_cFoo { // GB::cFoo\n    uint64_t raw_;\n    sc::FieldAt<uint64_t, 0x0> vptr;\n    sc::FieldAt<uint32_t, 0x10> mnCount;\n    sc::FieldAt<uint32_t, 0x14> m_0x14;\n"),
        "{r}"
    );
}

#[test]
fn setjmp_e_fora_do_intervalo_caem_no_classico() {
    let code = [0xC3u8];
    let p = prog(&code, vec![]);
    let tcx = TypedCtx { range: Some((TEXT + 1, TEXT + 2)), ..TypedCtx::default() };
    let t = lift_function_typed(&p, TEXT, &LiftOptions::default(), &tcx).unwrap();
    assert!(t.fallback.as_deref().is_some_and(|w| w.contains("--typed-range")));
    let classic = crate::lift::lift_function(&p, TEXT, &LiftOptions::default()).unwrap();
    assert_eq!(t.lifted.code, classic.code, "fallback = clássico byte a byte");
    assert_eq!(reason_key("setjmp (D6) em 0x1000a: 12 x"), "setjmp (DN) em #: N x");
}

#[test]
fn deterministico() {
    let code = [
        0x83, 0xFF, 0x05, 0x7C, 0x07, 0xB8, 0x01, 0x00, 0x00, 0x00, 0xEB, 0x05, 0xB8, 0x02, 0x00, 0x00, 0x00, 0xE8, 0xEA, 0xFF, 0xFF, 0xFF,
        0xC3,
    ];
    let p = prog(&code, vec![]);
    let tcx = TypedCtx::new(Some(foo_ann()), None);
    let a = typed(&p, &tcx);
    let v: Vec<String> = crate::par::map(&[0u8; 8], 4, |_| typed(&p, &tcx).lifted.code);
    assert!(v.iter().all(|x| *x == a.lifted.code), "D1");
}

// ---------------------------------------------------------------------------------------------
// Passo 5.3: setcc/cmov dobrados, flags legíveis, push/pop agrupados, aliases, this → self

#[test]
fn setcc_dobrado() {
    let (c, st) = code_of(&[
        0x83, 0xFF, 0x05, // cmp edi, 5
        0x0F, 0x94, 0xC0, // sete al
        0xC3,
    ]);
    assert!(c.contains("static_cast<uint8_t>(static_cast<uint32_t>(ctx->rdi) == 5u)"), "{c}");
    assert!(!c.contains("bool zf") && !c.contains("? 1u : 0u"), "{c}");
    assert_eq!((st.folded_setcc, st.setcc_total, st.folded_int), (1, 1, 0));
}

#[test]
fn cmov_dobrado_ternario() {
    let (c, st) = code_of(&[
        0x39, 0xF7, // cmp edi, esi
        0x0F, 0x4C, 0xC2, // cmovl eax, edx
        0xC3,
    ]);
    assert!(c.contains("(static_cast<int32_t>(ctx->rdi) < static_cast<int32_t>(ctx->rsi) ? "), "{c}");
    assert!(!c.contains("bool sf") && !c.contains("bool of"), "{c}");
    assert_eq!((st.folded_cmov, st.cmov_total), (1, 1));
}

#[test]
fn setcc_com_flags_vivas_nao_dobra_mas_fica_legivel() {
    let (c, st) = code_of(&[
        0x83, 0xFF, 0x05, // 0x0 cmp edi, 5
        0x0F, 0x94, 0xC0, // 0x3 sete al
        0x75, 0x01, // 0x6 jne 0x9 (ZF ainda viva)
        0xC3, // 0x8
        0xC3, // 0x9
    ]);
    assert_eq!(st.folded_setcc, 0);
    assert!(c.contains("zf = static_cast<uint32_t>(ctx->rdi) == 5u;"), "{c}");
    assert!(c.contains("static_cast<uint8_t>(zf)"), "{c}");
    assert!(!c.contains("sc_flags_sub32"), "{c}");
    assert_eq!(st.readable_flags, 1);
}

#[test]
fn cmov_de_memoria_carrega_sempre() {
    // cmovcc r, [m]: a carga acontece mesmo com a condição falsa (nunca dentro do `?:`)
    let (c, st) = code_of(&[
        0x83, 0xFF, 0x05, // cmp edi, 5
        0x0F, 0x44, 0x06, // cmove eax, [rsi]
        0xC3,
    ]);
    assert_eq!(st.folded_cmov, 1);
    assert!(c.contains("const uint32_t s = sc_load32(ctx->rsi);"), "{c}");
    assert!(!c.contains("? sc_load"), "{c}");
    // cmp [m1] + cmov [m2]: dobrar trocaria a ordem das cargas (D5) → não dobra; flag legível,
    // com a carga do cmp antes da do cmov
    let (c, st) = code_of(&[
        0x83, 0x3F, 0x05, // cmp dword [rdi], 5
        0x0F, 0x44, 0x06, // cmove eax, [rsi]
        0xC3,
    ]);
    assert_eq!(st.folded_cmov, 0);
    let z = c.find("zf = sc_load32(ctx->rdi) == 5u;").unwrap_or_else(|| panic!("{c}"));
    assert!(z < c.find("sc_load32(ctx->rsi)").unwrap(), "{c}");
}

#[test]
fn test_flags_legiveis() {
    // test eax, eax; mov ecx, 0; cmovs ecx, edx; cmove eax, edx (ZF e SF vivas, não adjacentes)
    let (c, _) = code_of(&[
        0x85, 0xC0, // test eax, eax
        0xB9, 0x00, 0x00, 0x00, 0x00, // mov ecx, 0
        0x0F, 0x48, 0xCA, // cmovs ecx, edx
        0x0F, 0x44, 0xC2, // cmove eax, edx
        0xC3,
    ]);
    assert!(c.contains("zf = static_cast<uint32_t>(ctx->rax) == 0;"), "{c}");
    assert!(c.contains("sf = static_cast<int32_t>(ctx->rax) < 0;"), "{c}");
    assert!(!c.contains("sc_flags_logic32"), "{c}");
}

#[test]
fn push_pop_agrupados_e_aliases() {
    let code = [
        0x55, // push rbp
        0x48, 0x89, 0xE5, // mov rbp, rsp
        0x53, // push rbx
        0x41, 0x54, // push r12
        0x41, 0x5C, // pop r12
        0x5B, // pop rbx
        0x5D, // pop rbp
        0xC3,
    ];
    let (c, st) = code_of(&code);
    assert!(c.contains("    sc::push(ctx, ctx->rbx, ctx->r12);\n"), "{c}");
    assert!(c.contains("    sc::pop(ctx, ctx->r12, ctx->rbx, ctx->rbp);\n"), "{c}");
    assert_eq!((st.pushpop_groups, st.pushpop_lines_saved), (2, 3));
    let p = prog(&code, vec![]);
    let t = typed(&p, &TypedCtx { alias_regs: true, ..TypedCtx::default() });
    let c = &t.lifted.code;
    assert!(c.contains("    uint64_t &rbx = ctx->rbx, &rsp = ctx->rsp, &rbp = ctx->rbp, &r12 = ctx->r12; // registradores guest (aliases de ctx->)\n"), "{c}");
    assert!(c.contains("    rbp = rsp;\n    sc::push(ctx, rbx, r12);\n    sc::pop(ctx, r12, rbx, rbp);\n"), "{c}");
    assert!(!c.lines().filter(|l| !l.trim_start().starts_with("uint64_t &")).any(|l| l.contains("ctx->r")), "{c}");
}

#[test]
fn push_pop_nao_agrupa_pilha_nem_memoria() {
    let mut v: Vec<String> = ["sc_push64_stack(ctx, ctx->rsp);", "sc_push64_stack(ctx, ctx->rbx);", "sc_push64_stack(ctx, sc_load64(ctx->rdi));", "sc_push64_stack(ctx, ctx->rcx);", "sc_push64(ctx, ctx->rdx);"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let orig = v.clone();
    assert_eq!(group_pushpop(&mut v), (0, 0));
    assert_eq!(v, orig, "rsp, carga e variantes TSO/stack misturadas não agrupam");
}

#[test]
fn self_so_enquanto_o_registrador_e_this() {
    let mut v: Vec<String> = ["ctx->rax = ctx->rbx + 0x8ull;", "ctx->rbx = ctx->rbx + 1;", "ctx->rcx = ctx->rbx;"].iter().map(|s| s.to_string()).collect();
    assert_eq!(self_subst_lines(&mut v, &["rbx"]), 2);
    assert_eq!(v, ["ctx->rax = self + 0x8ull;", "ctx->rbx = self + 1;", "ctx->rcx = ctx->rbx;"]);
    // chamada com ctx: argumentos ainda leem o this, linhas seguintes não
    let mut v: Vec<String> = ["sc_foo(ctx, ctx->rbx);", "ctx->rax = ctx->rbx;"].iter().map(|s| s.to_string()).collect();
    assert_eq!(self_subst_lines(&mut v, &["rbx"]), 1);
    assert_eq!(v[1], "ctx->rax = ctx->rbx;");
    // alias: comentários intactos, nomes que só começam com o registrador também
    let mut v: Vec<String> = vec!["ctx->rax = ctx->rax_x + ctx->r8; // ctx->rax".into()];
    assert_eq!(alias_regs(&mut v), vec!["rax", "r8"]);
    assert_eq!(v[0], "rax = ctx->rax_x + r8; // ctx->rax");
}

#[test]
fn negacao_por_cc_inverso() {
    use iced_x86::ConditionCode as C;
    let all = [C::o, C::no, C::b, C::ae, C::e, C::ne, C::be, C::a, C::s, C::ns, C::p, C::np, C::l, C::ge, C::le, C::g];
    let p = prog(&[0x90], vec![]);
    let ins = iced_x86::Instruction::default();
    for cc in all {
        assert_eq!(inverse_cc(inverse_cc(cc)), cc);
        // tabela verdade: cond(inverso) == !cond(cc) para todas as 32 combinações de flags
        let mut cx = InsnCx::new(&p, &ins, 0, false, false);
        let (t, f) = (cx.cond(cc).unwrap(), cx.cond(inverse_cc(cc)).unwrap());
        for bits in 0u32..32 {
            let v = |n: &str| bits >> ["cf", "zf", "sf", "of", "pf"].iter().position(|x| *x == n).unwrap() & 1 == 1;
            let ev = |e: &str| -> bool {
                // avaliador mínimo das 16 formas de InsnCx::cond
                match e {
                    "of" | "cf" | "zf" | "sf" | "pf" => v(e),
                    "!of" | "!cf" | "!zf" | "!sf" | "!pf" => !v(&e[1..]),
                    "cf || zf" => v("cf") || v("zf"),
                    "!cf && !zf" => !v("cf") && !v("zf"),
                    "sf != of" => v("sf") != v("of"),
                    "sf == of" => v("sf") == v("of"),
                    "zf || sf != of" => v("zf") || v("sf") != v("of"),
                    "!zf && sf == of" => !v("zf") && v("sf") == v("of"),
                    _ => panic!("{e}"),
                }
            };
            assert_eq!(ev(&f), !ev(&t), "{cc:?} {bits:05b}");
        }
    }
    // jle não dobrado (flags de `sub`): sem `!(...)` na negação
    let (c, _) = code_of(&[
        0x29, 0xF7, // sub edi, esi
        0x7E, 0x01, // jle +1
        0xC3, 0xC3,
    ]);
    assert!(!c.contains("!(zf || sf != of)"), "{c}");
}
