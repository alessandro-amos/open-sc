/*
 * sc_vptr_trace.h — Fase 5, Passo 5.1: trace dinâmico de vptr nas chamadas virtuais do código
 * levantado (entrada `--vptr-trace` de `sc-analyze types`).
 *
 * Só existe no build de diagnóstico: `sc-recomp emit --trace-vcall` emite, antes de cada `call`
 * indireto que não é slot de import,
 *
 *     #ifdef SC_TRACE_VCALL
 *         sc_trace_vcall_vptr(ctx, 0x<site>ull, ctx-><reg>);   // call [reg + disp]: reg = vptr
 *         sc_trace_vcall(ctx, 0x<site>ull);                    // call reg etc.: vptr = [rdi]
 *     #endif
 *
 * e o build normal (sem -DSC_TRACE_VCALL, nem a flag) não muda nada. O vptr só é contado se cair
 * em __DATA da imagem carregada ([base + data_off, base + image_span), onde moram as 1.994
 * vtables) e for alinhado a 8. Contadores (call_site, vptr) → n em tabela hash de endereçamento
 * aberto lock-free, estática (sem alocar na via quente).
 *
 * Saída (sc_vptr_trace_dump): uma linha por par, ordenada por (call_site, vptr), endereços guest
 * sem slide (image_base 0x100000000):
 *
 *     0x<call_site_hex>\t0x<vptr_hex>\t<count>
 *
 * Com SC_VPTR_TRACE_OUT no ambiente, grava nesse caminho no atexit (ou antes, via
 * sc_vptr_trace_dump_env, em harnesses que saem com _Exit).
 */
#ifndef SC_VPTR_TRACE_H
#define SC_VPTR_TRACE_H

#include <cstdint>

#include "sc_cpu_ctx.h"

#ifdef __cplusplus
extern "C" {
#endif

/* call [reg + disp]: vptr_host = valor de reg (já é o vptr carregado de [obj]). */
void sc_trace_vcall_vptr(const CpuCtx *ctx, uint64_t guest_call_site, uint64_t vptr_host);
/* Demais formas: receptor this em rdi; lê [rdi] com validação de legibilidade. */
void sc_trace_vcall(const CpuCtx *ctx, uint64_t guest_call_site);

/* Faixa de __DATA em offsets de imagem (padrão: SimCitysub, 0xf30000..0x121c000). */
void sc_vptr_trace_configure(uint64_t data_off, uint64_t image_span);

struct ScVptrTraceStats {
    uint64_t calls;      /* chamadas a sc_trace_vcall* */
    uint64_t recorded;   /* contadas (vptr em __DATA) */
    uint64_t rejected;   /* rdi nulo/ilegível ou vptr fora de __DATA */
    uint64_t dropped;    /* tabela cheia */
    uint64_t pairs;      /* pares (site, vptr) distintos */
};
ScVptrTraceStats sc_vptr_trace_stats(void);

/* Grava o trace em `path` (ordenado). Devolve o número de pares ou -1 em erro. */
int64_t sc_vptr_trace_dump(const char *path);
/* sc_vptr_trace_dump(getenv("SC_VPTR_TRACE_OUT")) uma única vez; 0 se a variável não existe. */
int64_t sc_vptr_trace_dump_env(void);

#ifdef __cplusplus
}
#endif

#endif /* SC_VPTR_TRACE_H */
