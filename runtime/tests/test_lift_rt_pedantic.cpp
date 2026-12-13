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
}
