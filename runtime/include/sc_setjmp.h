/*
 * sc_setjmp.h — `_setjmp`/`_longjmp` guest como intrínsecos do lifter (D6).
 *
 * O jmp_buf guest (148 B, embutido em png_struct, no error manager do libjpeg etc.) nunca muda de
 * tamanho nem de layout: o estado host fica numa tabela lateral por thread (ScJmpBufTable,
 * apontada por ctx->jmp_bufs) com chave no endereço do jmp_buf guest.
 *
 * `call _setjmp` (via stub) vira, no próprio frame C++ da função levantada:
 *     {
 *         ScJmpEntry *const sc_je = sc_setjmp_prepare(ctx, ctx->rdi);
 *         if (setjmp(sc_je->host_buf) == 0) {
 *             ctx->rax = 0;
 *         } else {
 *             sc_setjmp_landed(ctx, sc_je);
 *         }
 *     }
 * (ctx->rsp antes e depois é o mesmo: o `call` não empurra nada). `call/jmp _longjmp` vira
 * `sc_longjmp_exec(ctx, ctx->rdi, int32_t(uint32_t(ctx->rsi)))`; `_longjmp` usado como valor
 * (ponteiro em __data/__got) cai em sc_shim_longjmp pela faixa de imports.
 *
 * Snapshot (o que o _setjmp do macOS x86_64 salva): rsp pós-retorno, rbp, rbx, r12–r15, MXCSR
 * e control word x87. `longjmp(buf, 0)` devolve 1 (C/POSIX); o valor vai em eax com os 32 bits
 * altos zerados (`int` em eax).
 */
#ifndef SC_SETJMP_H
#define SC_SETJMP_H

#include <csetjmp>
#include <cstddef>
#include <cstdint>

#include "sc_cpu_ctx.h"

struct ScJmpEntry {
    jmp_buf host_buf;
    uint64_t guest_buf;
    uint64_t rsp, rbp, rbx, r12, r13, r14, r15;
    uint32_t mxcsr;
    uint16_t x87_cw;
    uint16_t pad;
    uint32_t active_val; /* valor do último longjmp (já normalizado 0 → 1) */
    uint32_t pad2;
};

/* Entrada (criada ou reaproveitada) do jmp_buf guest `guest_buf_addr`, com o snapshot do ctx já
 * gravado. A tabela da thread é criada sob demanda (e ctx->jmp_bufs apontado para ela). */
ScJmpEntry *sc_setjmp_prepare(CpuCtx *ctx, uint64_t guest_buf_addr);
inline ScJmpEntry *sc_setjmp_alloc(CpuCtx *ctx, uint64_t guest_buf_addr) { return sc_setjmp_prepare(ctx, guest_buf_addr); }

/* Segundo retorno do setjmp host (depois de sc_longjmp_exec): eax = valor do longjmp. */
inline void sc_setjmp_landed(CpuCtx *ctx, const ScJmpEntry *je) { ctx->rax = je->active_val; }

/* Restaura o snapshot de `guest_buf_addr` em *ctx, eax = (val == 0 ? 1 : val) e faz longjmp
 * host. Aborta com diagnóstico se o jmp_buf não passou por setjmp nesta thread. */
[[noreturn]] void sc_longjmp_exec(CpuCtx *ctx, uint64_t guest_buf_addr, int32_t val);

/* Diagnóstico/testes: nº de entradas da tabela da thread; libera a tabela da thread (e zera
 * ctx->jmp_bufs se apontar para ela). */
size_t sc_jmpbuf_table_size();
void sc_jmpbuf_table_release(CpuCtx *ctx);

extern "C" {
/* `_longjmp` chamado por ponteiro (faixa de imports): rdi = jmp_buf guest, esi = valor. */
void sc_shim_longjmp(CpuCtx *ctx);
/* `_setjmp` chamado por ponteiro: impossível (o setjmp precisa do frame do chamador) → aborta. */
void sc_shim_setjmp(CpuCtx *ctx);
}

#endif /* SC_SETJMP_H */
