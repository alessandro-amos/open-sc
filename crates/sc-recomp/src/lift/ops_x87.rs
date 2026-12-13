//! x87 soft-f80 mínimo (D2): as 24 instruções x87 do `SimCitysub`, todas em
//! `EA::StdC::ScanfLocal::VscanfCore` (as duas instâncias, `char`/`wchar_t`, `%Lf`):
//! `fld m64fp`, `fldz`, `fstp m80fp` e `fstp st(i)` (no binário sempre `st(0)`).
//!
//! A pilha vive em `CpuCtx::x87_st/x87_top/x87_tag` (registradores físicos + TOP + tags), com a
//! semântica de `sc_fp.h` (`sc_fld_m64`, `sc_fldz`, `sc_fstp_sti`, `sc_x87_get/pop`): conversão
//! exata `double → f80` (denormal normalizado, SNaN aquietado) e resposta mascarada (real
//! indefinido) a estouro/esvaziamento da pilha. Nenhuma dessas instruções lê ou escreve RFLAGS.
//! `long double` do host não é usado (64 bits no arm64).

use super::operands::InsnCx;
use crate::unsupported;
use anyhow::Result;
use iced_x86::{Code, CpuidFeature, OpKind, Register};

pub fn emit(cx: &mut InsnCx) -> Result<bool> {
    let ins = *cx.ins;
    match ins.code() {
        Code::Fld_m64fp => {
            let l = cx.load(8)?;
            cx.line(format!("sc_fld_m64(ctx, {l});"));
        }
        Code::Fldz => cx.line("sc_fldz(ctx);"),
        Code::Fstp_m80fp => {
            // tbyte: significando (8 B) em ea, sinal+expoente (2 B) em ea + 8.
            cx.line("const ScF80 st0 = sc_x87_get(ctx, 0);");
            let lo = cx.store_at(0, 8, "st0.mant")?;
            let hi = cx.store_at(8, 2, "st0.se")?;
            cx.line(lo);
            cx.line(hi);
            cx.line("sc_x87_pop(ctx);");
        }
        Code::Fstp_sti => {
            if ins.op_kind(0) != OpKind::Register {
                unsupported!(cx, "fstp sem registrador");
            }
            let i = ins.op0_register() as u32 - Register::ST0 as u32;
            if i > 7 {
                unsupported!(cx, "registrador x87 {:?}", ins.op0_register());
            }
            cx.line(format!("sc_fstp_sti(ctx, {i}u);"));
        }
        _ => {
            if (0..ins.op_count()).any(|k| ins.op_kind(k) == OpKind::Register && ins.op_register(k).is_st()) || ins.cpuid_features().contains(&CpuidFeature::FPU) {
                unsupported!(cx, "x87 {:?}", ins.code());
            }
            return Ok(false);
        }
    }
    Ok(true)
}
