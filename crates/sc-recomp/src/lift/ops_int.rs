//! Instruções inteiras (GPR) sem desvio: mov/lea/aritmética/lógica/shifts/mul/div/setcc/cmovcc/
//! push/pop/string ops. Flags via `sc_flags.h` (só as pedidas em `cx.emit`).
//!
//! Devolve `Ok(false)` se o mnemônico não é desta família (o chamador tenta `ops_sse`).

use super::liveness::{ALL, CF, OF, ZF};
use super::operands::{InsnCx, bits, ty};
use crate::unsupported;
use anyhow::Result;
use iced_x86::{Code, Mnemonic, OpKind, Register};


pub fn emit(cx: &mut InsnCx) -> Result<bool> {
    let ins = *cx.ins;
    let m = ins.mnemonic();
    if ins.has_lock_prefix() {
        unsupported!(cx, "prefixo lock");
    }
    match m {
        Mnemonic::Nop | Mnemonic::Prefetchnta | Mnemonic::Prefetcht0 | Mnemonic::Prefetcht1 | Mnemonic::Prefetcht2 => {}
        Mnemonic::Mov => {
            if ins.op_kind(0) == OpKind::Register && !ins.op0_register().is_gpr() {
                unsupported!(cx, "mov com registrador não-GPR");
            }
            if ins.op_kind(1) == OpKind::Register && !ins.op1_register().is_gpr() {
                unsupported!(cx, "mov com registrador não-GPR");
            }
            let w = cx.width(0);
            let v = cx.rd(1, w)?;
            let s = cx.wr(0, w, &v)?;
            cx.line(s);
        }
        Mnemonic::Movzx | Mnemonic::Movsx | Mnemonic::Movsxd => {
            let wd = cx.width(0);
            let ws = cx.width(1);
            let v = cx.rd(1, ws)?;
            let e = if m == Mnemonic::Movzx || ws >= wd {
                format!("static_cast<{}>({v})", ty(wd))
            } else {
                format!("sc_sext{}_{}({v})", bits(ws), bits(wd))
            };
            let s = cx.wr(0, wd, &e)?;
            cx.line(s);
        }
        Mnemonic::Lea => {
            let w = cx.width(0);
            let e = cx.ea_expr()?;
            let s = cx.wr(0, w, &format!("static_cast<{}>({e})", ty(w)))?;
            cx.line(s);
        }
        Mnemonic::Add | Mnemonic::Or | Mnemonic::Adc | Mnemonic::Sbb | Mnemonic::And | Mnemonic::Sub | Mnemonic::Xor => {
            alu(cx, m, true)?
        }
        Mnemonic::Cmp | Mnemonic::Test => alu(cx, m, false)?,
        Mnemonic::Inc | Mnemonic::Dec => {
            let w = cx.width(0);
            let t = ty(w);
            let a = cx.rd(0, w)?;
            cx.line(format!("const {t} a = {a};"));
            let op = if m == Mnemonic::Inc { "+" } else { "-" };
            cx.line(format!("const {t} r = static_cast<{t}>(a {op} 1u);"));
            let s = cx.wr(0, w, "r")?;
            cx.line(s);
            let f = if m == Mnemonic::Inc { "inc" } else { "dec" };
            cx.flags_from(&format!("sc_flags_{f}{}(a, 0)", bits(w)), ALL & !CF)?;
        }
        Mnemonic::Neg => {
            let w = cx.width(0);
            let t = ty(w);
            let a = cx.rd(0, w)?;
            cx.line(format!("const {t} a = {a};"));
            let s = cx.wr(0, w, &format!("static_cast<{t}>(0u - a)"))?;
            cx.line(s);
            cx.flags_from(&format!("sc_flags_neg{}(a)", bits(w)), ALL)?;
        }
        Mnemonic::Not => {
            let w = cx.width(0);
            let t = ty(w);
            let a = cx.rd(0, w)?;
            let s = cx.wr(0, w, &format!("static_cast<{t}>(~{a})"))?;
            cx.line(s);
        }
        Mnemonic::Shl | Mnemonic::Sal | Mnemonic::Shr | Mnemonic::Sar | Mnemonic::Rol | Mnemonic::Ror => shift(cx, m)?,
        Mnemonic::Shld | Mnemonic::Shrd => shift(cx, m)?,
        Mnemonic::Imul | Mnemonic::Mul => mul(cx, m)?,
        Mnemonic::Div | Mnemonic::Idiv => div(cx, m)?,
        Mnemonic::Cbw => cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | sc_sext8_16(static_cast<uint8_t>(ctx->rax));"),
        Mnemonic::Cwde => cx.line("ctx->rax = sc_sext16_32(static_cast<uint16_t>(ctx->rax));"),
        Mnemonic::Cdqe => cx.line("ctx->rax = sc_sext32_64(static_cast<uint32_t>(ctx->rax));"),
        Mnemonic::Cwd => cx.line("ctx->rdx = (ctx->rdx & ~0xFFFFull) | ((ctx->rax & 0x8000u) ? 0xFFFFull : 0ull);"),
        Mnemonic::Cdq => cx.line("ctx->rdx = (ctx->rax & 0x80000000u) ? 0xFFFFFFFFull : 0ull;"),
        Mnemonic::Cqo => cx.line("ctx->rdx = (ctx->rax >> 63) ? ~0ull : 0ull;"),
        Mnemonic::Bswap => {
            let w = cx.width(0);
            if w < 4 {
                unsupported!(cx, "bswap de 16 bits");
            }
            let a = cx.rd(0, w)?;
            let s = cx.wr(0, w, &format!("sc_bswap{}({a})", bits(w)))?;
            cx.line(s);
        }
        Mnemonic::Xchg => {
            if ins.op_kind(0) != OpKind::Register || ins.op_kind(1) != OpKind::Register {
                unsupported!(cx, "xchg com memória (lock implícito, D5)");
            }
            let w = cx.width(0);
            let t = ty(w);
            let a = cx.rd(0, w)?;
            let b = cx.rd(1, w)?;
            cx.line(format!("const {t} a = {a};"));
            cx.line(format!("const {t} b = {b};"));
            let s0 = cx.wr(0, w, "b")?;
            let s1 = cx.wr(1, w, "a")?;
            cx.line(s0);
            cx.line(s1);
        }
        Mnemonic::Sete
        | Mnemonic::Setne
        | Mnemonic::Setb
        | Mnemonic::Setae
        | Mnemonic::Setbe
        | Mnemonic::Seta
        | Mnemonic::Setl
        | Mnemonic::Setge
        | Mnemonic::Setle
        | Mnemonic::Setg
        | Mnemonic::Sets
        | Mnemonic::Setns
        | Mnemonic::Seto
        | Mnemonic::Setno
        | Mnemonic::Setp
        | Mnemonic::Setnp => {
            let c = cx.cond(ins.condition_code())?;
            let s = cx.wr(0, 1, &format!("static_cast<uint8_t>({c} ? 1u : 0u)"))?;
            cx.line(s);
        }
        Mnemonic::Cmove
        | Mnemonic::Cmovne
        | Mnemonic::Cmovb
        | Mnemonic::Cmovae
        | Mnemonic::Cmovbe
        | Mnemonic::Cmova
        | Mnemonic::Cmovl
        | Mnemonic::Cmovge
        | Mnemonic::Cmovle
        | Mnemonic::Cmovg
        | Mnemonic::Cmovs
        | Mnemonic::Cmovns
        | Mnemonic::Cmovo
        | Mnemonic::Cmovno
        | Mnemonic::Cmovp
        | Mnemonic::Cmovnp => {
            // A carga da fonte acontece sempre (como no x86); a escrita de 32 bits zera os altos
            // mesmo com condição falsa.
            let w = cx.width(0);
            let t = ty(w);
            let s = cx.rd(1, w)?;
            cx.line(format!("const {t} s = {s};"));
            let c = cx.cond(ins.condition_code())?;
            let d = cx.rd(0, w)?;
            let st = cx.wr(0, w, &format!("({c} ? s : {d})"))?;
            cx.line(st);
        }
        Mnemonic::Push => {
            if !matches!(ins.code(), Code::Push_r64 | Code::Push_rm64 | Code::Pushq_imm8 | Code::Pushq_imm32) {
                unsupported!(cx, "push que não é de 64 bits");
            }
            let v = cx.rd(0, 8)?;
            cx.line(format!("const uint64_t v = {v};"));
            let stack = if cx.relax_rsp { "_stack" } else { "" };
            cx.line(format!("sc_push64{stack}(ctx, v);"));
        }
        Mnemonic::Pop => {
            if ins.code() != Code::Pop_r64 {
                unsupported!(cx, "pop que não é r64");
            }
            let stack = if cx.relax_rsp { "_stack" } else { "" };
            if ins.op0_register() == Register::RSP {
                cx.line(format!("ctx->rsp = sc_load{stack}64(ctx->rsp);"));
            } else {
                cx.line(format!("const uint64_t v = sc_pop64{stack}(ctx);"));
                let s = cx.wr(0, 8, "v")?;
                cx.line(s);
            }
        }
        Mnemonic::Leave => {
            let stack = if cx.relax_rsp { "_stack" } else { "" };
            cx.line("ctx->rsp = ctx->rbp;");
            cx.line(format!("ctx->rbp = sc_pop64{stack}(ctx);"));
        }
        Mnemonic::Bt | Mnemonic::Bts | Mnemonic::Btr | Mnemonic::Btc => bit_test(cx, m)?,
        Mnemonic::Bsf | Mnemonic::Bsr => {
            let w = cx.width(0);
            let t = ty(w);
            let s = cx.rd(1, w)?;
            cx.line(format!("const {t} s = {s};"));
            let d = cx.rd(0, w)?;
            let f = if m == Mnemonic::Bsf { "sc_bsf" } else { "sc_bsr" };
            let st = cx.wr(0, w, &format!("{f}<{t}>(s, {d})"))?;
            cx.line(st);
            cx.flags_from("(s == 0 ? SC_ZF : 0ull)", ZF)?;
        }
        Mnemonic::Clc => cx.set_flag(CF, "false"),
        Mnemonic::Stc => cx.set_flag(CF, "true"),
        Mnemonic::Cmc => {
            if cx.emit & CF != 0 {
                let c = cx.read_flag(CF);
                cx.set_flag(CF, &format!("!{c}"));
            }
        }
        Mnemonic::Cld => {} // DF = 0 é o estado assumido (ABI)
        Mnemonic::Movsb | Mnemonic::Movsw | Mnemonic::Movsd | Mnemonic::Movsq | Mnemonic::Stosb | Mnemonic::Stosw | Mnemonic::Stosd | Mnemonic::Stosq
            if !matches!(ins.code(), Code::Movsd_xmm_xmmm64 | Code::Movsd_xmmm64_xmm) =>
        {
            string_op(cx, m)?
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn alu(cx: &mut InsnCx, m: Mnemonic, writes: bool) -> Result<()> {
    let w = cx.width(0);
    let t = ty(w);
    let n = bits(w);
    let is_cmp_like = !writes;
    if is_cmp_like && cx.emit == 0 {
        // Flags mortas: só a carga (ordem de memória) permanece.
        for i in 0..2 {
            if cx.ins.op_kind(i) == OpKind::Memory {
                let l = cx.load(w)?;
                cx.line(format!("(void){l};"));
            }
        }
        return Ok(());
    }
    let a = cx.rd(0, w)?;
    let b = cx.rd(1, w)?;
    cx.line(format!("const {t} a = {a};"));
    cx.line(format!("const {t} b = {b};"));
    let mut cin = "";
    if matches!(m, Mnemonic::Adc | Mnemonic::Sbb) {
        let c = cx.read_flag(CF);
        cx.line(format!("const bool cin = {c};"));
        cin = "cin";
    }
    let (rexpr, fl) = match m {
        Mnemonic::Add => (format!("static_cast<{t}>(a + b)"), format!("sc_flags_add{n}(a, b)")),
        Mnemonic::Adc => (format!("static_cast<{t}>(a + b + static_cast<{t}>({cin}))"), format!("sc_flags_adc{n}(a, b, {cin})")),
        Mnemonic::Sub | Mnemonic::Cmp => (format!("static_cast<{t}>(a - b)"), format!("sc_flags_sub{n}(a, b)")),
        Mnemonic::Sbb => (format!("static_cast<{t}>(a - b - static_cast<{t}>({cin}))"), format!("sc_flags_sbb{n}(a, b, {cin})")),
        Mnemonic::And | Mnemonic::Test => (format!("static_cast<{t}>(a & b)"), format!("sc_flags_logic{n}(static_cast<{t}>(a & b))")),
        Mnemonic::Or => (format!("static_cast<{t}>(a | b)"), format!("sc_flags_logic{n}(static_cast<{t}>(a | b))")),
        Mnemonic::Xor => (format!("static_cast<{t}>(a ^ b)"), format!("sc_flags_logic{n}(static_cast<{t}>(a ^ b))")),
        _ => unreachable!(),
    };
    if writes {
        let s = cx.wr(0, w, &rexpr)?;
        cx.line(s);
    }
    cx.flags_from(&fl, ALL)?;
    Ok(())
}

fn shift(cx: &mut InsnCx, m: Mnemonic) -> Result<()> {
    let ins = *cx.ins;
    let w = cx.width(0);
    let t = ty(w);
    let n = bits(w);
    let name = match m {
        Mnemonic::Shl | Mnemonic::Sal => "shl",
        Mnemonic::Shr => "shr",
        Mnemonic::Sar => "sar",
        Mnemonic::Rol => "rol",
        Mnemonic::Ror => "ror",
        Mnemonic::Shld => "shld",
        _ => "shrd",
    };
    let double = matches!(name, "shld" | "shrd");
    if double && w < 4 {
        unsupported!(cx, "{name} de 16 bits");
    }
    let ci = if double { 2 } else { 1 };
    let a = cx.rd(0, w)?;
    cx.line(format!("const {t} a = {a};"));
    if double {
        let s = cx.rd(1, w)?;
        cx.line(format!("const {t} s = {s};"));
    }
    let from_cl = ins.op_kind(ci) == OpKind::Register;
    if from_cl {
        if ins.op_register(ci) != Register::CL {
            unsupported!(cx, "contagem em {:?}", ins.op_register(ci));
        }
        cx.line("const unsigned c = static_cast<uint8_t>(ctx->rcx);");
    } else {
        cx.line(format!("const unsigned c = {}u;", ins.immediate(ci) as u8));
    }
    let (res, fl) = if double {
        (format!("sc_{name}<{t}>(a, s, c)"), format!("sc_flags_{name}<{t}>(a, s, c, 0)"))
    } else {
        (format!("sc_{name}<{t}>(a, c)"), format!("sc_flags_{name}{n}(a, c, 0)"))
    };
    let st = cx.wr(0, w, &res)?;
    cx.line(st);
    let producible = if matches!(name, "rol" | "ror") { CF | OF } else { ALL };
    if cx.emit != 0 {
        let mask = if w == 8 { 63 } else { 31 };
        if from_cl {
            // contagem mascarada 0: flags inalteradas
            let mut inner = InsnCx::new(cx.prog, cx.ins, cx.emit, cx.relax_rsp, cx.relax_rbp);
            inner.flags_from(&fl, producible)?;
            cx.flags_written |= inner.flags_written;
            cx.line(format!("if ((c & {mask}u) != 0) {{"));
            for l in inner.out {
                cx.line(format!("    {l}"));
            }
            cx.line("}");
        } else {
            cx.flags_from(&fl, producible)?;
        }
    }
    Ok(())
}

fn mul(cx: &mut InsnCx, m: Mnemonic) -> Result<()> {
    let ins = *cx.ins;
    let signed = m == Mnemonic::Imul;
    if ins.op_count() >= 2 {
        // imul r, r/m  |  imul r, r/m, imm
        let w = cx.width(0);
        let t = ty(w);
        let n = bits(w);
        let (a, b) = if ins.op_count() == 2 { (cx.rd(0, w)?, cx.rd(1, w)?) } else { (cx.rd(1, w)?, cx.rd(2, w)?) };
        cx.line(format!("const {t} a = {a};"));
        cx.line(format!("const {t} b = {b};"));
        let s = cx.wr(0, w, &format!("sc_imul_trunc<{t}>(a, b)"))?;
        cx.line(s);
        cx.flags_from(&format!("sc_flags_imul{n}(a, b)"), ALL)?;
        return Ok(());
    }
    // um operando: rdx:rax = rax * src
    let w = cx.width(0);
    let t = ty(w);
    let n = bits(w);
    let b = cx.rd(0, w)?;
    let a = cx.read_gpr(match w {
        1 => Register::AL,
        2 => Register::AX,
        4 => Register::EAX,
        _ => Register::RAX,
    })?;
    cx.line(format!("const {t} a = {a};"));
    cx.line(format!("const {t} b = {b};"));
    match (w, signed) {
        (1, false) => cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | static_cast<uint16_t>(static_cast<uint32_t>(a) * b);"),
        (1, true) => cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | sc_mul_s8_wide(a, b);"),
        (2, _) => {
            let p = if signed { "sc_mul_s16_wide(a, b)" } else { "static_cast<uint32_t>(a) * b" };
            cx.line(format!("const uint32_t p = {p};"));
            cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | static_cast<uint16_t>(p);");
            cx.line("ctx->rdx = (ctx->rdx & ~0xFFFFull) | static_cast<uint16_t>(p >> 16);");
        }
        (4, _) => {
            let p = if signed { "sc_mul_s32_wide(a, b)" } else { "static_cast<uint64_t>(a) * b" };
            cx.line(format!("const uint64_t p = {p};"));
            cx.line("ctx->rax = static_cast<uint32_t>(p);");
            cx.line("ctx->rdx = static_cast<uint32_t>(p >> 32);");
        }
        _ => {
            let hi = if signed { "sc_mulhi_s64(a, b)" } else { "sc_mulhi_u64(a, b)" };
            cx.line(format!("ctx->rdx = {hi};"));
            cx.line("ctx->rax = a * b;");
        }
    }
    let f = if signed { "imul" } else { "mul" };
    cx.flags_from(&format!("sc_flags_{f}{n}(a, b)"), ALL)?;
    Ok(())
}

fn div(cx: &mut InsnCx, m: Mnemonic) -> Result<()> {
    let w = cx.width(0);
    let t = ty(w);
    let n = bits(w);
    let d = cx.rd(0, w)?;
    cx.line(format!("const {t} d = {d};"));
    let g = cx.guest();
    let (f, sz) = if m == Mnemonic::Div { ("sc_div_u", n) } else { ("sc_idiv_s", n) };
    cx.line(format!("{t} q, r;"));
    match w {
        1 => {
            cx.line(format!("{f}{sz}(ctx, {g}, static_cast<uint16_t>(ctx->rax), d, &q, &r);"));
            cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | static_cast<uint16_t>(q | (static_cast<uint16_t>(r) << 8));");
        }
        2 => {
            cx.line(format!("{f}{sz}(ctx, {g}, static_cast<uint16_t>(ctx->rdx), static_cast<uint16_t>(ctx->rax), d, &q, &r);"));
            cx.line("ctx->rax = (ctx->rax & ~0xFFFFull) | q;");
            cx.line("ctx->rdx = (ctx->rdx & ~0xFFFFull) | r;");
        }
        4 => {
            cx.line(format!("{f}{sz}(ctx, {g}, static_cast<uint32_t>(ctx->rdx), static_cast<uint32_t>(ctx->rax), d, &q, &r);"));
            cx.line("ctx->rax = q;");
            cx.line("ctx->rdx = r;");
        }
        _ => {
            cx.line(format!("{f}{sz}(ctx, {g}, ctx->rdx, ctx->rax, d, &q, &r);"));
            cx.line("ctx->rax = q;");
            cx.line("ctx->rdx = r;");
        }
    }
    // Todas as flags indefinidas.
    cx.flags_from("0ull", 0)?;
    Ok(())
}

fn bit_test(cx: &mut InsnCx, m: Mnemonic) -> Result<()> {
    let ins = *cx.ins;
    let w = cx.width(0);
    let t = ty(w);
    let n = bits(w);
    let op = match m {
        Mnemonic::Bts => Some("|"),
        Mnemonic::Btr => Some("& ~"),
        Mnemonic::Btc => Some("^"),
        _ => None,
    };
    if ins.op_kind(0) == OpKind::Memory && ins.op_kind(1) == OpKind::Register {
        // bit string: endereço += (offset com sinal) >> 3, opera em byte
        let off = cx.rd(1, w)?;
        let ext = match w {
            2 => format!("static_cast<int64_t>(static_cast<int16_t>({off}))"),
            4 => format!("static_cast<int64_t>(static_cast<int32_t>({off}))"),
            _ => format!("static_cast<int64_t>({off})"),
        };
        let ea = cx.ea_expr()?;
        cx.line(format!("const int64_t bo = {ext};"));
        cx.line(format!("const uint64_t ba = ({ea}) + static_cast<uint64_t>(bo >> 3);"));
        cx.line("const unsigned bi = static_cast<unsigned>(bo & 7);");
        cx.line("const uint8_t v = sc_load8(ba);");
        if let Some(o) = op {
            cx.line(format!("sc_store8(ba, static_cast<uint8_t>(v {o} static_cast<uint8_t>(1u << bi)));"));
        }
        cx.flags_from("((v >> bi) & 1u ? SC_CF : 0ull)", CF)?;
        return Ok(());
    }
    let a = cx.rd(0, w)?;
    let b = cx.rd(1, w)?;
    cx.line(format!("const {t} a = {a};"));
    cx.line(format!("const unsigned bi = static_cast<unsigned>({b}) & {}u;", n - 1));
    if let Some(o) = op {
        let s = cx.wr(0, w, &format!("static_cast<{t}>(a {o} static_cast<{t}>(static_cast<uint64_t>(1) << bi))"))?;
        cx.line(s);
    }
    cx.flags_from("((static_cast<uint64_t>(a) >> bi) & 1u ? SC_CF : 0ull)", CF)?;
    if op.is_none() && cx.emit == 0 {
        cx.line("(void)a;");
        cx.line("(void)bi;");
    }
    Ok(())
}

fn string_op(cx: &mut InsnCx, m: Mnemonic) -> Result<()> {
    let ins = *cx.ins;
    if ins.has_repne_prefix() {
        unsupported!(cx, "repne");
    }
    let (w, is_movs) = match m {
        Mnemonic::Movsb => (1, true),
        Mnemonic::Movsw => (2, true),
        Mnemonic::Movsd => (4, true),
        Mnemonic::Movsq => (8, true),
        Mnemonic::Stosb => (1, false),
        Mnemonic::Stosw => (2, false),
        Mnemonic::Stosd => (4, false),
        _ => (8, false),
    };
    let t = ty(w);
    let n = bits(w);
    let rep = ins.has_rep_prefix();
    // DF = 0 (ABI). rep: barreira antes e depois, acessos comuns dentro (D5).
    let (ld, st) = if rep {
        (format!("sc_mem_load<ScMemMode::Plain, {t}>"), format!("sc_mem_store<ScMemMode::Plain, {t}>"))
    } else {
        (format!("sc_load{n}"), format!("sc_store{n}"))
    };
    let val = if is_movs { format!("{ld}(ctx->rsi)") } else { cx.read_gpr(acc(w))? };
    let mut body = vec![format!("{st}(ctx->rdi, {val});")];
    if is_movs {
        body.push(format!("ctx->rsi += {w};"));
    }
    body.push(format!("ctx->rdi += {w};"));
    if rep {
        cx.line("std::atomic_thread_fence(std::memory_order_seq_cst);");
        cx.line("while (ctx->rcx != 0) {");
        for b in body {
            cx.line(format!("    {b}"));
        }
        cx.line("    ctx->rcx -= 1;");
        cx.line("}");
        cx.line("std::atomic_thread_fence(std::memory_order_seq_cst);");
    } else {
        for b in body {
            cx.line(b);
        }
    }
    Ok(())
}

fn acc(w: usize) -> Register {
    match w {
        1 => Register::AL,
        2 => Register::AX,
        4 => Register::EAX,
        _ => Register::RAX,
    }
}
