// sc_recomp_support.cpp — funções de suporte do código gerado (sc_recomp.h).
#include <cinttypes>
#include <cstdio>
#include <cstdlib>

#include "sc_recomp.h"

extern "C" [[noreturn]] void sc_unimplemented_fn(CpuCtx *ctx, uint64_t guest_addr, const char *name) {
    std::fprintf(stderr, "sc: função guest não implementada 0x%" PRIx64 " (%s)\n", guest_addr, name ? name : "?");
    if (ctx) {
        std::fprintf(stderr,
                     "    rip=0x%" PRIx64 " rsp=0x%" PRIx64 " rbp=0x%" PRIx64 " rdi=0x%" PRIx64 " rsi=0x%" PRIx64
                     " image_base_host=%p\n",
                     ctx->rip, ctx->rsp, ctx->rbp, ctx->rdi, ctx->rsi, static_cast<void *>(ctx->image_base_host));
    }
    std::fflush(stderr);
    std::abort();
}
