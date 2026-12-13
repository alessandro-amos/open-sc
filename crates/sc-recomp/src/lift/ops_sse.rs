//! Instruções SSE/SSE2/SSE3 (escalares e empacotadas) sobre `ctx->xmm[]`, com a semântica de
//! `sc_fp.h` (MXCSR por thread: DAZ/FTZ/NaN x86) e lanes via `sc_lift_ops.h` (memcpy).
//!
//! `rcpss/rcpps/rsqrtss/rsqrtps` chamam `sc_rcpss_f32`/`sc_rsqrtss_f32`/`sc_rcpps`/`sc_rsqrtps`
//! (D2: modelo + tabela medida sob Rosetta 2, `sc_rcp_rsqrt_lut_data.h`). MMX (`mm0..7`) está em
//! `ops_mmx` e x87 em `ops_x87`.

use super::liveness::ALL;
use super::operands::InsnCx;
use crate::unsupported;
use anyhow::Result;
use iced_x86::{Code, Mnemonic, OpKind};

/// Fonte de 128 bits (xmm ou m128).
fn src128(cx: &mut InsnCx, i: u32) -> Result<String> {
    match cx.ins.op_kind(i) {
        OpKind::Register => cx.xmm(cx.ins.op_register(i)),
        OpKind::Memory => cx.load(16),
        k => unsupported!(cx, "operando {k:?}"),
    }
}
/// Fonte de 64 bits: lane baixa de xmm ou m64.
fn src64(cx: &mut InsnCx, i: u32) -> Result<String> {
    match cx.ins.op_kind(i) {
        OpKind::Register if cx.ins.op_register(i).is_xmm() => Ok(format!("sc_xu64({}, 0)", cx.xmm(cx.ins.op_register(i))?)),
        OpKind::Register => cx.read_gpr(cx.ins.op_register(i)),
        OpKind::Memory => cx.load(8),
        k => unsupported!(cx, "operando {k:?}"),
    }
}
/// Fonte de 32 bits: lane baixa de xmm, GPR de 32 bits ou m32.
fn src32(cx: &mut InsnCx, i: u32) -> Result<String> {
    match cx.ins.op_kind(i) {
        OpKind::Register if cx.ins.op_register(i).is_xmm() => Ok(format!("sc_xu32({}, 0)", cx.xmm(cx.ins.op_register(i))?)),
        OpKind::Register => cx.read_gpr(cx.ins.op_register(i)),
        OpKind::Memory => cx.load(4),
        k => unsupported!(cx, "operando {k:?}"),
    }
}
fn srcf32(cx: &mut InsnCx, i: u32) -> Result<String> {
    if cx.ins.op_kind(i) == OpKind::Register {
        return Ok(format!("sc_xf32({}, 0)", cx.xmm(cx.ins.op_register(i))?));
    }
    Ok(format!("sc_f32_from({})", src32(cx, i)?))
}
fn srcf64(cx: &mut InsnCx, i: u32) -> Result<String> {
    if cx.ins.op_kind(i) == OpKind::Register {
        return Ok(format!("sc_xf64({}, 0)", cx.xmm(cx.ins.op_register(i))?));
    }
    Ok(format!("sc_f64_from({})", src64(cx, i)?))
}
fn dst(cx: &InsnCx) -> Result<String> {
    if cx.ins.op_kind(0) != OpKind::Register {
        unsupported!(cx, "destino não é registrador");
    }
    cx.xmm(cx.ins.op0_register())
}
fn imm8(cx: &InsnCx, i: u32) -> u8 {
    cx.ins.immediate(i) as u8
}

pub fn emit(cx: &mut InsnCx) -> Result<bool> {
    let ins = *cx.ins;
    let m = ins.mnemonic();
    let code = ins.code();
    // Qualquer operando MMX → fora desta família.
    for i in 0..ins.op_count() {
        if ins.op_kind(i) == OpKind::Register {
            let r = ins.op_register(i);
            if r.is_mm() {
                unsupported!(cx, "MMX");
            }
        }
    }
    match m {
        // ---- movimentos ----
        Mnemonic::Movss | Mnemonic::Movsd if matches!(code, Code::Movss_xmm_xmmm32 | Code::Movss_xmmm32_xmm | Code::Movsd_xmm_xmmm64 | Code::Movsd_xmmm64_xmm) => {
            let w = if m == Mnemonic::Movss { 4 } else { 8 };
            let (get, set, from) = if w == 4 { ("sc_xu32", "sc_xset_u32", "sc_xmm_from_u32") } else { ("sc_xu64", "sc_xset_u64", "sc_xmm_from_u64") };
            match (ins.op_kind(0), ins.op_kind(1)) {
                (OpKind::Register, OpKind::Register) => {
                    let d = cx.xmm(ins.op0_register())?;
                    let s = cx.xmm(ins.op1_register())?;
                    cx.line(format!("{d} = {set}({d}, 0, {get}({s}, 0));"));
                }
                (OpKind::Register, OpKind::Memory) => {
                    let d = cx.xmm(ins.op0_register())?;
                    let l = cx.load(w)?;
                    cx.line(format!("{d} = {from}({l});"));
                }
                (OpKind::Memory, OpKind::Register) => {
                    let s = cx.xmm(ins.op1_register())?;
                    let st = cx.store(w, &format!("{get}({s}, 0)"))?;
                    cx.line(st);
                }
                _ => unsupported!(cx, "forma"),
            }
        }
        Mnemonic::Movaps | Mnemonic::Movups | Mnemonic::Movapd | Mnemonic::Movupd | Mnemonic::Movdqa | Mnemonic::Movdqu => {
            match ins.op_kind(0) {
                OpKind::Register => {
                    let d = dst(cx)?;
                    let s = src128(cx, 1)?;
                    cx.line(format!("{d} = {s};"));
                }
                _ => {
                    let s = cx.xmm(ins.op1_register())?;
                    let st = cx.store(16, &s)?;
                    cx.line(st);
                }
            }
        }
        Mnemonic::Movlps | Mnemonic::Movlpd | Mnemonic::Movhps | Mnemonic::Movhpd => {
            let lane = if matches!(m, Mnemonic::Movlps | Mnemonic::Movlpd) { 0 } else { 1 };
            match ins.op_kind(0) {
                OpKind::Register => {
                    let d = dst(cx)?;
                    let l = cx.load(8)?;
                    cx.line(format!("{d} = sc_xset_u64({d}, {lane}, {l});"));
                }
                _ => {
                    let s = cx.xmm(ins.op1_register())?;
                    let st = cx.store(8, &format!("sc_xu64({s}, {lane})"))?;
                    cx.line(st);
                }
            }
        }
        Mnemonic::Movlhps | Mnemonic::Movhlps => {
            let d = dst(cx)?;
            let s = cx.xmm(ins.op1_register())?;
            let f = if m == Mnemonic::Movlhps { "sc_movlhps" } else { "sc_movhlps" };
            cx.line(format!("{d} = {f}({d}, {s});"));
        }
        Mnemonic::Movd | Mnemonic::Movq => {
            let w = if m == Mnemonic::Movd { 4 } else { 8 };
            let from = if w == 4 { "sc_xmm_from_u32" } else { "sc_xmm_from_u64" };
            let get = if w == 4 { "sc_xu32" } else { "sc_xu64" };
            if ins.op_kind(0) == OpKind::Register && ins.op0_register().is_xmm() {
                let d = dst(cx)?;
                let s = if w == 4 { src32(cx, 1)? } else { src64(cx, 1)? };
                cx.line(format!("{d} = {from}({s});"));
            } else {
                let s = cx.xmm(ins.op1_register())?;
                let st = cx.wr(0, w, &format!("{get}({s}, 0)"))?;
                cx.line(st);
            }
        }
        Mnemonic::Movddup => {
            let d = dst(cx)?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} = sc_movddup({s});"));
        }
        Mnemonic::Movshdup | Mnemonic::Movsldup => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let f = if m == Mnemonic::Movshdup { "sc_movshdup" } else { "sc_movsldup" };
            cx.line(format!("{d} = {f}({s});"));
        }

        // ---- aritmética escalar ----
        Mnemonic::Addss | Mnemonic::Subss | Mnemonic::Mulss | Mnemonic::Divss | Mnemonic::Minss | Mnemonic::Maxss => {
            let d = dst(cx)?;
            let b = srcf32(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("const float b = {b};"));
            cx.line(format!("{d} = sc_xset_f32({d}, 0, {f}(sc_xf32({d}, 0), b, ctx->mxcsr));"));
        }
        Mnemonic::Addsd | Mnemonic::Subsd | Mnemonic::Mulsd | Mnemonic::Divsd | Mnemonic::Minsd | Mnemonic::Maxsd => {
            let d = dst(cx)?;
            let b = srcf64(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("const double b = {b};"));
            cx.line(format!("{d} = sc_xset_f64({d}, 0, {f}(sc_xf64({d}, 0), b, ctx->mxcsr));"));
        }
        Mnemonic::Sqrtss => {
            let d = dst(cx)?;
            let b = srcf32(cx, 1)?;
            cx.line(format!("const float b = {b};"));
            cx.line(format!("{d} = sc_xset_f32({d}, 0, sc_sqrtss(b, ctx->mxcsr));"));
        }
        Mnemonic::Sqrtsd => {
            let d = dst(cx)?;
            let b = srcf64(cx, 1)?;
            cx.line(format!("const double b = {b};"));
            cx.line(format!("{d} = sc_xset_f64({d}, 0, sc_sqrtsd(b, ctx->mxcsr));"));
        }

        // ---- aritmética empacotada ----
        Mnemonic::Addps
        | Mnemonic::Subps
        | Mnemonic::Mulps
        | Mnemonic::Divps
        | Mnemonic::Minps
        | Mnemonic::Maxps
        | Mnemonic::Addpd
        | Mnemonic::Subpd
        | Mnemonic::Mulpd
        | Mnemonic::Divpd
        | Mnemonic::Minpd
        | Mnemonic::Maxpd => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({d}, {s}, ctx->mxcsr);"));
        }
        // ---- aproximadas (D2: tabela, não FP do host) ----
        Mnemonic::Rcpss | Mnemonic::Rsqrtss => {
            let d = dst(cx)?;
            let b = srcf32(cx, 1)?;
            let f = if m == Mnemonic::Rcpss { "sc_rcpss_f32" } else { "sc_rsqrtss_f32" };
            cx.line(format!("const float b = {b};"));
            cx.line(format!("{d} = sc_xset_f32({d}, 0, {f}(b, ctx->mxcsr));"));
        }
        Mnemonic::Rcpps | Mnemonic::Rsqrtps => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({s}, ctx->mxcsr);"));
        }
        Mnemonic::Sqrtps | Mnemonic::Sqrtpd => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({s}, ctx->mxcsr);"));
        }

        // ---- lógica 128 bits ----
        Mnemonic::Andps | Mnemonic::Andpd | Mnemonic::Pand => bitwise(cx, "sc_pand")?,
        Mnemonic::Orps | Mnemonic::Orpd | Mnemonic::Por => bitwise(cx, "sc_por")?,
        Mnemonic::Xorps | Mnemonic::Xorpd | Mnemonic::Pxor => bitwise(cx, "sc_pxor")?,
        Mnemonic::Andnps | Mnemonic::Andnpd | Mnemonic::Pandn => bitwise(cx, "sc_pandn")?,

        // ---- comparações ----
        Mnemonic::Ucomiss | Mnemonic::Comiss | Mnemonic::Ucomisd | Mnemonic::Comisd => {
            let single = matches!(m, Mnemonic::Ucomiss | Mnemonic::Comiss);
            if cx.emit == 0 {
                if ins.op_kind(1) == OpKind::Memory {
                    let l = cx.load(if single { 4 } else { 8 })?;
                    cx.line(format!("(void){l};"));
                }
            } else {
                let a = cx.xmm(ins.op0_register())?;
                let (a, b) = if single {
                    (format!("sc_xf32({a}, 0)"), srcf32(cx, 1)?)
                } else {
                    (format!("sc_xf64({a}, 0)"), srcf64(cx, 1)?)
                };
                let f = format!("sc_{}", format!("{m:?}").to_lowercase());
                cx.flags_from(&format!("{f}({a}, {b}, ctx->mxcsr)"), ALL)?;
            }
        }
        Mnemonic::Cmpss | Mnemonic::Cmpsd if matches!(code, Code::Cmpss_xmm_xmmm32_imm8 | Code::Cmpsd_xmm_xmmm64_imm8) => {
            let d = dst(cx)?;
            let p = imm8(cx, 2);
            if p > 7 {
                unsupported!(cx, "predicado {p}");
            }
            if m == Mnemonic::Cmpss {
                let b = srcf32(cx, 1)?;
                cx.line(format!("{d} = sc_xset_u32({d}, 0, sc_cmpss_mask(sc_xf32({d}, 0), {b}, {p}u, ctx->mxcsr));"));
            } else {
                let b = srcf64(cx, 1)?;
                cx.line(format!("{d} = sc_xset_u64({d}, 0, sc_cmpsd_mask(sc_xf64({d}, 0), {b}, {p}u, ctx->mxcsr));"));
            }
        }
        Mnemonic::Cmpps | Mnemonic::Cmppd => {
            let d = dst(cx)?;
            let p = imm8(cx, 2);
            if p > 7 {
                unsupported!(cx, "predicado {p}");
            }
            let s = src128(cx, 1)?;
            let f = if m == Mnemonic::Cmpps { "sc_cmpps" } else { "sc_cmppd" };
            cx.line(format!("{d} = {f}({d}, {s}, {p}u, ctx->mxcsr);"));
        }

        // ---- conversões ----
        Mnemonic::Cvtss2sd => {
            let d = dst(cx)?;
            let s = srcf32(cx, 1)?;
            cx.line(format!("{d} = sc_xset_f64({d}, 0, sc_cvtss2sd({s}, ctx->mxcsr));"));
        }
        Mnemonic::Cvtsd2ss => {
            let d = dst(cx)?;
            let s = srcf64(cx, 1)?;
            cx.line(format!("{d} = sc_xset_f32({d}, 0, sc_cvtsd2ss({s}, ctx->mxcsr));"));
        }
        Mnemonic::Cvtsi2ss | Mnemonic::Cvtsi2sd => {
            let d = dst(cx)?;
            let w = cx.width(1);
            let s = if w == 8 { src64(cx, 1)? } else { src32(cx, 1)? };
            let (set, f) = if m == Mnemonic::Cvtsi2ss { ("sc_xset_f32", "sc_cvtsi2ss") } else { ("sc_xset_f64", "sc_cvtsi2sd") };
            let n = w * 8;
            cx.line(format!("{d} = {set}({d}, 0, {f}{n}(static_cast<int{n}_t>({s})));"));
        }
        Mnemonic::Cvttss2si | Mnemonic::Cvtss2si | Mnemonic::Cvttsd2si | Mnemonic::Cvtsd2si => {
            let w = cx.width(0);
            let n = w * 8;
            let single = matches!(m, Mnemonic::Cvttss2si | Mnemonic::Cvtss2si);
            let s = if single { srcf32(cx, 1)? } else { srcf64(cx, 1)? };
            let f = format!("sc_{}{n}", format!("{m:?}").to_lowercase());
            let st = cx.wr(0, w, &format!("static_cast<uint{n}_t>({f}({s}, ctx->mxcsr))"))?;
            cx.line(st);
        }
        Mnemonic::Cvtdq2ps => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            cx.line(format!("{d} = sc_cvtdq2ps({s});"));
        }
        Mnemonic::Cvttps2dq | Mnemonic::Cvtps2dq | Mnemonic::Cvtpd2ps => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({s}, ctx->mxcsr);"));
        }
        Mnemonic::Cvtps2pd => {
            let d = dst(cx)?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} = sc_cvtps2pd({s}, ctx->mxcsr);"));
        }
        Mnemonic::Cvtdq2pd => {
            let d = dst(cx)?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} = sc_cvtdq2pd({s});"));
        }

        // ---- shuffles / unpack ----
        Mnemonic::Shufps | Mnemonic::Shufpd => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let i = imm8(cx, 2);
            let f = if m == Mnemonic::Shufps { "sc_shufps" } else { "sc_shufpd" };
            cx.line(format!("{d} = {f}({d}, {s}, 0x{i:x}u);"));
        }
        Mnemonic::Pshufd | Mnemonic::Pshuflw | Mnemonic::Pshufhw => {
            let d = dst(cx)?;
            let s = src128(cx, 1)?;
            let i = imm8(cx, 2);
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({s}, 0x{i:x}u);"));
        }
        Mnemonic::Unpcklps
        | Mnemonic::Unpckhps
        | Mnemonic::Unpcklpd
        | Mnemonic::Unpckhpd
        | Mnemonic::Punpcklbw
        | Mnemonic::Punpckhbw
        | Mnemonic::Punpcklwd
        | Mnemonic::Punpckhwd
        | Mnemonic::Punpckldq
        | Mnemonic::Punpckhdq
        | Mnemonic::Punpcklqdq
        | Mnemonic::Punpckhqdq
        | Mnemonic::Paddb
        | Mnemonic::Paddw
        | Mnemonic::Paddd
        | Mnemonic::Paddq
        | Mnemonic::Psubb
        | Mnemonic::Psubw
        | Mnemonic::Psubd
        | Mnemonic::Psubq
        | Mnemonic::Pcmpeqb
        | Mnemonic::Pcmpeqw
        | Mnemonic::Pcmpeqd
        | Mnemonic::Pcmpgtb
        | Mnemonic::Pcmpgtw
        | Mnemonic::Pcmpgtd
        | Mnemonic::Pminub
        | Mnemonic::Pmaxub
        | Mnemonic::Pmullw
        | Mnemonic::Pmulhw
        | Mnemonic::Paddsw
        | Mnemonic::Psubsw
        | Mnemonic::Packsswb
        | Mnemonic::Packuswb
        | Mnemonic::Pshufb => bitwise(cx, &format!("sc_{}", format!("{m:?}").to_lowercase()))?,
        Mnemonic::Psllw
        | Mnemonic::Pslld
        | Mnemonic::Psllq
        | Mnemonic::Psrlw
        | Mnemonic::Psrld
        | Mnemonic::Psrlq
        | Mnemonic::Psraw
        | Mnemonic::Psrad => {
            let d = dst(cx)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            let c = if ins.op_kind(1) == OpKind::Register || ins.op_kind(1) == OpKind::Memory {
                if ins.op_kind(1) == OpKind::Memory {
                    let l = cx.load(16)?;
                    format!("sc_xu64({l}, 0)")
                } else {
                    format!("sc_xu64({}, 0)", cx.xmm(ins.op1_register())?)
                }
            } else {
                format!("{}u", imm8(cx, 1))
            };
            cx.line(format!("{d} = {f}({d}, {c});"));
        }
        Mnemonic::Pslldq | Mnemonic::Psrldq => {
            let d = dst(cx)?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            cx.line(format!("{d} = {f}({d}, {}u);", imm8(cx, 1)));
        }
        Mnemonic::Pmovmskb | Mnemonic::Movmskps | Mnemonic::Movmskpd => {
            let s = cx.xmm(ins.op1_register())?;
            let f = format!("sc_{}", format!("{m:?}").to_lowercase());
            let w = cx.width(0);
            let st = cx.wr(0, w, &format!("static_cast<uint{}_t>({f}({s}))", w * 8))?;
            cx.line(st);
        }
        Mnemonic::Pinsrw => {
            let d = dst(cx)?;
            let s = if ins.op_kind(1) == OpKind::Memory { cx.load(2)? } else { cx.read_gpr(ins.op1_register())? };
            let i = imm8(cx, 2) & 7;
            cx.line(format!("{d} = sc_xset_u16({d}, {i}u, static_cast<uint16_t>({s}));"));
        }
        Mnemonic::Pextrw if code == Code::Pextrw_r32_xmm_imm8 || code == Code::Pextrw_r64_xmm_imm8 => {
            let s = cx.xmm(ins.op1_register())?;
            let i = imm8(cx, 2) & 7;
            let w = cx.width(0);
            let st = cx.wr(0, w, &format!("static_cast<uint{}_t>(sc_xu16({s}, {i}u))", w * 8))?;
            cx.line(st);
        }

        // ---- MXCSR ----
        Mnemonic::Stmxcsr => {
            let st = cx.store(4, "sc_stmxcsr(ctx)")?;
            cx.line(st);
        }
        Mnemonic::Ldmxcsr => {
            let l = cx.load(4)?;
            cx.line(format!("sc_ldmxcsr(ctx, {l});"));
        }
        _ => return Ok(false),
    }
    Ok(true)
}

/// d = f(d, src128)
fn bitwise(cx: &mut InsnCx, f: &str) -> Result<()> {
    let d = dst(cx)?;
    let s = src128(cx, 1)?;
    cx.line(format!("{d} = {f}({d}, {s});"));
    Ok(())
}
