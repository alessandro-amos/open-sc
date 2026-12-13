// test_lift_rt_pedantic — sc_lift_rt.h precisa compilar com -Wpedantic (como o código gerado) e
// instanciar os helpers mais usados em todas as larguras. Linkado em toda variante.
#include "sc_lift_rt.h"

extern "C" void sc_lift_rt_pedantic_probe(CpuCtx *ctx) {
    const uint64_t a = ctx->rdi;
    ctx->rax = sc_load64(a) + sc_load32(a + 1) + sc_load16(a + 3) + sc_load8(a + 5);
    sc_store64(a, ctx->rax);
    sc_store_stack32(ctx->rsp - 4, static_cast<uint32_t>(ctx->rax));
    ctx->xmm[0] = sc_addps(ctx->xmm[1], sc_load128(a), ctx->mxcsr);
    sc_store128(a, ctx->xmm[0]);
    ctx->rflags = sc_flags_merge(ctx->rflags, sc_flags_add8(uint8_t(a), 1) | sc_flags_sub16(uint16_t(a), 2) |
                                                  sc_flags_logic32(uint32_t(a)) | sc_flags_imul64(a, 3) |
                                                  sc_flags_rol64(a, 5, ctx->rflags) | sc_ucomisd(1.0, 2.0, ctx->mxcsr));
    ctx->xmm[2].f64[0] = sc_divsd(ctx->xmm[2].f64[0], ctx->xmm[3].f64[0], ctx->mxcsr);
    /* Fase 3: MMX, x87 soft-f80 e rcp/rsqrt (D2). */
    ctx->mm[0] = sc_mmx_packuswb(sc_mmx_paddw(ctx->mm[1], ctx->mm[2]), sc_mmx_punpckhbw(ctx->mm[3], ctx->mm[7]));
    ctx->mm[1] = sc_mmx_pminub(ctx->mm[1], sc_mmx_pmaxub(ctx->mm[2], sc_mmx_packsswb(ctx->mm[3], sc_mmx_punpcklbw(ctx->mm[4], ctx->mm[5]))));
    ctx->mm[2] = sc_mmx_punpckhdq(ctx->mm[2], ctx->mm[0]);
    sc_fld_m64(ctx, sc_load64(a));
    sc_fldz(ctx);
    sc_fstp_sti(ctx, 1);
    const ScF80 st0 = sc_x87_get(ctx, 0);
    sc_store64(a, st0.mant);
    sc_store16(a + 8, st0.se);
    sc_x87_pop(ctx);
    ctx->xmm[4] = sc_rcpps(sc_rsqrtps(ctx->xmm[5], ctx->mxcsr), ctx->mxcsr);
    ctx->xmm[6] = sc_xset_f32(ctx->xmm[6], 0, sc_rcpss_f32(sc_rsqrtss_f32(sc_xf32(ctx->xmm[7], 0), ctx->mxcsr), ctx->mxcsr));
}
