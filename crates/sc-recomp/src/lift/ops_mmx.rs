//! MMX (D2): `mm0..mm7` são 8 registradores de 64 bits próprios em `CpuCtx::mm[]`, sem aliasing
//! com a pilha x87 (nenhuma função do binário mistura MMX e x87); `emms` é no-op. As operações
//! viram aritmética por lane sobre `uint64_t` (`sc_mmx_*` de `sc_lift_ops.h`).
//!
//! Formas presentes no `SimCitysub` (54 sites em 9 funções: 7 VP6/`RWMovie`, 2 `SPGraphics`):
//! `emms`, `movq mm, mm/m64`, `movq mm/m64, mm`, `movd r/m32, mm`, `pxor`/`por`, `paddw`,
//! `pminub`/`pmaxub`, `packsswb`/`packuswb`, `punpckhdq`/`punpckhbw` (`mm, mm/m64`) e
//! `punpcklbw mm, mm/m32`. Qualquer outra instrução com operando MMX → não suportada.
//!
//! Endereçamento de 32 bits (`0x67`, ex.: `movq mm2, [eax]` em `_MMXReconIntra`) já sai truncado
//! de `InsnCx::ea_expr` (`static_cast<uint32_t>(...)`), como no x86.

use super::operands::InsnCx;
use crate::unsupported;
use anyhow::Result;
use iced_x86::{Code, Mnemonic, OpKind};

/// Fonte de 64 bits: `mm` ou m64.
fn src64(cx: &mut InsnCx, i: u32) -> Result<String> {
    match cx.ins.op_kind(i) {
        OpKind::Register => cx.mm(cx.ins.op_register(i)),
        OpKind::Memory => cx.load(8),
        k => unsupported!(cx, "operando MMX {k:?}"),
    }
}

fn has_mm(cx: &InsnCx) -> bool {
    (0..cx.ins.op_count()).any(|i| cx.ins.op_kind(i) == OpKind::Register && cx.ins.op_register(i).is_mm())
}

pub fn emit(cx: &mut InsnCx) -> Result<bool> {
    let ins = *cx.ins;
    if ins.mnemonic() == Mnemonic::Emms {
        cx.line("/* emms: no-op (D2: mm0..mm7 próprios no CpuCtx, sem aliasing com a pilha x87) */");
        return Ok(true);
    }
    if !has_mm(cx) {
        return Ok(false);
    }
    let binop = |cx: &mut InsnCx, f: &str| -> Result<()> {
        let d = cx.mm(cx.ins.op0_register())?;
        let s = src64(cx, 1)?;
        cx.line(format!("{d} = {f}({d}, {s});"));
        Ok(())
    };
    match ins.code() {
        Code::Movq_mm_mmm64 => {
            let d = cx.mm(ins.op0_register())?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} = {s};"));
        }
        Code::Movq_mmm64_mm => {
            let s = cx.mm(ins.op1_register())?;
            if ins.op_kind(0) == OpKind::Register {
                let d = cx.mm(ins.op0_register())?;
                cx.line(format!("{d} = {s};"));
            } else {
                let st = cx.store(8, &s)?;
                cx.line(st);
            }
        }
        Code::Movd_rm32_mm => {
            let s = cx.mm(ins.op1_register())?;
            let st = cx.wr(0, 4, &format!("static_cast<uint32_t>({s})"))?;
            cx.line(st);
        }
        Code::Pxor_mm_mmm64 => {
            let d = cx.mm(ins.op0_register())?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} ^= {s};"));
        }
        Code::Por_mm_mmm64 => {
            let d = cx.mm(ins.op0_register())?;
            let s = src64(cx, 1)?;
            cx.line(format!("{d} |= {s};"));
        }
        Code::Paddw_mm_mmm64 => binop(cx, "sc_mmx_paddw")?,
        Code::Pminub_mm_mmm64 => binop(cx, "sc_mmx_pminub")?,
        Code::Pmaxub_mm_mmm64 => binop(cx, "sc_mmx_pmaxub")?,
        Code::Packsswb_mm_mmm64 => binop(cx, "sc_mmx_packsswb")?,
        Code::Packuswb_mm_mmm64 => binop(cx, "sc_mmx_packuswb")?,
        Code::Punpckhdq_mm_mmm64 => binop(cx, "sc_mmx_punpckhdq")?,
        Code::Punpckhbw_mm_mmm64 => binop(cx, "sc_mmx_punpckhbw")?,
        Code::Punpcklbw_mm_mmm32 => {
            // Fonte m32 (só a metade baixa é usada); registrador: os 64 bits, dos quais a
            // operação lê só os 32 baixos.
            let d = cx.mm(ins.op0_register())?;
            let s = match ins.op_kind(1) {
                OpKind::Memory => format!("static_cast<uint64_t>({})", cx.load(4)?),
                _ => cx.mm(ins.op1_register())?,
            };
            cx.line(format!("{d} = sc_mmx_punpcklbw({d}, {s});"));
        }
        c => unsupported!(cx, "MMX {c:?}"),
    }
    Ok(true)
}
