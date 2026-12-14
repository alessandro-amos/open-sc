/*
 * sc_cov.h — cobertura de funções levantadas sem TSan (variante SC_COV=ON; P2-1 da auditoria adversária).
 *
 * O código levantado (src/recomp, 1.637 .cpp) é compilado na variante de cobertura com
 *   -fsanitize-coverage=func,trace-pc-guard,pc-table -fno-inline-functions
 * (um guard na ENTRADA de cada função C++; -fno-inline-functions mantém fora de linha as nativas `static`
 * do --native-sig, que não são `inline`, para cada função guest ter o próprio guard; os helpers
 * `inline` de sc_lift_rt.h/sc_typed_rt.h continuam inline). sc_cov.cpp — compilado SEM cobertura —
 * fornece os callbacks:
 *
 *   modo padrão   1ª execução marca um byte e zera o guard: depois disso o custo por chamada é um load
 *                 + branch (≈ 1× a velocidade do build normal).
 *   SC_COV_COUNTS=1  contador atômico relaxado (u32 saturado) por função; o guard nunca é zerado.
 *
 * Saída (sc_cov_dump(), chamado pelo sc_headless/sc_simcity antes do _Exit): SC_COV_OUT=<arquivo>
 * (também aceita SC_TSAN_COV_OUT, nome da Fase 4), uma linha por função instrumentada:
 *   <pc_sem_slide_hex> <hits>          (hits = 0/1 no modo padrão)
 * O pc sem slide é o endereço no Mach-O do executável; runtime/tools/sc_cov_report.py mapeia
 * pc → símbolo (link map -Wl,-map) → função guest (sc_fn_<addr> ou nativa `static` do mesmo .cpp)
 * → módulo (out/phase1/symbols.sqlite).
 */
#ifndef SC_COV_H
#define SC_COV_H

#include <cstddef>
#include <cstdint>

extern "C" {
/* Grava SC_COV_OUT (ou SC_TSAN_COV_OUT). Sem variável ou sem instrumentação: não faz nada. */
void sc_cov_dump(void);
/* Zera os contadores e rearma os guards (ex.: medir só os ticks, depois do boot). */
void sc_cov_reset(void);
/* Nº de funções instrumentadas e quantas foram executadas desde o início/último reset. */
size_t sc_cov_functions(void);
size_t sc_cov_hit_functions(void);
}

#endif /* SC_COV_H */
