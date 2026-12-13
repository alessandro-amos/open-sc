/*
 * sc_manual.h — funções `mode = "manual"` de overrides.toml (D8/D9): C++ escrito à mão no lugar da
 * função guest, com a mesma convenção do código levantado (`extern "C" void sc_fn_<addr>(CpuCtx*)`,
 * argumentos SysV no CpuCtx, emula o `ret`).
 *
 * O mesmo fonte compila no sc-runtime (arm64: entra na tabela de dispatch no lugar da função) e no
 * sc-oracle (x86_64 sob Rosetta 2: desvio de 12 B no __text, ScLoadOptions::overrides =
 * g_sc_oracle_overrides gerado por `sc-recomp skeleton`). Chamadas de volta ao guest usam
 * sc_call_guest (dispatch D4).
 */
#ifndef SC_MANUAL_H
#define SC_MANUAL_H

#include <cstddef>
#include <cstdint>
#include <span>

#include "sc_cpu_ctx.h"

struct ScManualOverride {
    uint64_t addr;      /* endereço guest original (functions.addr) */
    const char *name;   /* símbolo (functions.name) */
    ScFn fn;            /* sc_fn_<addr> */
    const char *reason; /* motivo (igual ao `reason` de overrides.toml) */
};

/* Etapa 4/6 da Fase 3: EA::Debug::ExceptionHandlerApple (26), OriginSDK offline (32) e ARCLite (1),
 * em ordem de endereço. */
std::span<const ScManualOverride> sc_manual_d8_overrides();

/* Diagnóstico para testes: nº de vezes que RunTrapped executou o callback guest. */
uint64_t sc_manual_d8_run_trapped_calls();

#endif /* SC_MANUAL_H */
