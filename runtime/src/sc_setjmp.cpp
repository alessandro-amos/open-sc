// sc_setjmp.cpp — tabela lateral de jmp_buf por thread e longjmp guest (D6). Ver sc_setjmp.h.
#include "sc_setjmp.h"

#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <map>
#include <memory>

struct ScJmpBufTable {
    std::map<uint64_t, std::unique_ptr<ScJmpEntry>> entries; /* nós estáveis: host_buf não se move */
};

namespace {

thread_local std::unique_ptr<ScJmpBufTable> t_table;

ScJmpBufTable *thread_table(CpuCtx *ctx) {
    if (!t_table) t_table = std::make_unique<ScJmpBufTable>();
    // Sempre a tabela da thread corrente (um ctx reaproveitado em outra thread é religado).
    if (ctx) ctx->jmp_bufs = t_table.get();
    return t_table.get();
}

} // namespace

ScJmpEntry *sc_setjmp_prepare(CpuCtx *ctx, uint64_t guest_buf_addr) {
    ScJmpBufTable *t = thread_table(ctx);
    std::unique_ptr<ScJmpEntry> &slot = t->entries[guest_buf_addr];
    if (!slot) slot = std::make_unique<ScJmpEntry>();
    ScJmpEntry *e = slot.get();
    e->guest_buf = guest_buf_addr;
    e->rsp = ctx->rsp; // pós-retorno: o intrínseco não empurra endereço de retorno
    e->rbp = ctx->rbp;
    e->rbx = ctx->rbx;
    e->r12 = ctx->r12;
    e->r13 = ctx->r13;
    e->r14 = ctx->r14;
    e->r15 = ctx->r15;
    e->mxcsr = ctx->mxcsr;
    e->x87_cw = ctx->x87_cw;
    e->active_val = 0;
    return e;
}

void sc_longjmp_exec(CpuCtx *ctx, uint64_t guest_buf_addr, int32_t val) {
    ScJmpBufTable *t = thread_table(ctx);
    auto it = t->entries.find(guest_buf_addr);
    if (it == t->entries.end()) {
        std::fprintf(stderr,
                     "sc: longjmp guest para jmp_buf 0x%" PRIx64 " sem setjmp correspondente nesta thread (D6)\n"
                     "    rsp=0x%" PRIx64 " rbp=0x%" PRIx64 " val=%d, %zu jmp_buf conhecidos\n",
                     guest_buf_addr, ctx->rsp, ctx->rbp, val, t->entries.size());
        std::fflush(stderr);
        std::abort();
    }
    ScJmpEntry *e = it->second.get();
    const uint32_t v = val == 0 ? 1u : static_cast<uint32_t>(val);
    e->active_val = v;
    ctx->rsp = e->rsp;
    ctx->rbp = e->rbp;
    ctx->rbx = e->rbx;
    ctx->r12 = e->r12;
    ctx->r13 = e->r13;
    ctx->r14 = e->r14;
    ctx->r15 = e->r15;
    ctx->mxcsr = e->mxcsr;
    ctx->x87_cw = e->x87_cw;
    ctx->rax = v; // int em eax: 32 bits altos zerados
    std::longjmp(e->host_buf, 1);
}

size_t sc_jmpbuf_table_size() { return t_table ? t_table->entries.size() : 0; }

void sc_jmpbuf_table_release(CpuCtx *ctx) {
    if (ctx && ctx->jmp_bufs == t_table.get()) ctx->jmp_bufs = nullptr;
    t_table.reset();
}

extern "C" void sc_shim_longjmp(CpuCtx *ctx) {
    sc_longjmp_exec(ctx, ctx->rdi, static_cast<int32_t>(static_cast<uint32_t>(ctx->rsi)));
}

extern "C" void sc_shim_setjmp(CpuCtx *ctx) {
    std::fprintf(stderr,
                 "sc: _setjmp chamado por ponteiro (faixa de imports): setjmp guest só existe como intrínseco do lifter "
                 "(D6); rdi=0x%" PRIx64 " rsp=0x%" PRIx64 "\n",
                 ctx->rdi, ctx->rsp);
    std::fflush(stderr);
    std::abort();
}
