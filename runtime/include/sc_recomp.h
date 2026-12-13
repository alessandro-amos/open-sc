/*
 * sc_recomp.h — interface entre o código gerado pelo sc-recomp (src/recomp/,
 * dispatch_table.cpp) e o runtime.
 *
 * As tabelas g_sc_* são DEFINIDAS em dispatch_table.cpp (gerado), que precisa incluir este
 * header antes das definições (senão `const` em escopo de namespace teria ligação interna).
 * A biblioteca do loader não referencia esses símbolos: quem quiser checá-los contra
 * fixups.bin usa sc_generated_dispatch_tables() + ScLoader::check_dispatch_tables().
 */
#ifndef SC_RECOMP_H
#define SC_RECOMP_H

#include <cstdint>

#include "sc_cpu_ctx.h"

/* Corpo de função ainda não traduzida: aborta com endereço guest, nome e estado do ctx. */
extern "C" [[noreturn]] void sc_unimplemented_fn(CpuCtx *ctx, uint64_t guest_addr, const char *name);

/* Tabela direta de __text: entrada i = função em text_vmaddr + 16*i (nullptr = vazio). */
extern const ScFn g_sc_text_table[];
extern const uint64_t g_sc_text_table_len;
/* Inícios desalinhados, ordenados por image_offset (mesma lista de UNALIGNED_FUNCS). */
extern const ScUnalignedEntry g_sc_unaligned_table[];
extern const uint32_t g_sc_unaligned_count;
/* Funções `manual` do overrides.toml, ordenadas por image_offset (Gate 1(e)). */
extern const ScOracleOverride g_sc_oracle_overrides[];
extern const uint32_t g_sc_oracle_override_count;

/* Conjunto de tabelas de dispatch, para registrar no loader/runtime sem depender dos símbolos. */
struct ScDispatchTables {
    const ScFn *text_table = nullptr;
    uint64_t text_table_len = 0;
    const ScUnalignedEntry *unaligned = nullptr;
    uint32_t unaligned_count = 0;
    const ScOracleOverride *overrides = nullptr;
    uint32_t override_count = 0;
};

/* Só referencia os símbolos g_sc_* se for chamada (exige linkar dispatch_table.cpp). */
inline ScDispatchTables sc_generated_dispatch_tables() {
    ScDispatchTables t;
    t.text_table = g_sc_text_table;
    t.text_table_len = g_sc_text_table_len;
    t.unaligned = g_sc_unaligned_table;
    t.unaligned_count = g_sc_unaligned_count;
    t.overrides = g_sc_oracle_overrides;
    t.override_count = g_sc_oracle_override_count;
    return t;
}

#endif /* SC_RECOMP_H */
