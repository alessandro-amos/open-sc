/*
 * sc_headless.cpp — Fase 3: harness headless do código levantado (arm64 nativo).
 *
 * Carrega SimCitysub com o ScLoader (__TEXT só PROT_READ: nada x86 executa), monta o ScRuntime com
 * as tabelas geradas por `sc-recomp emit` (libsc_recomp_game.a: 128.474 funções + 737 desalinhadas +
 * desvios `manual`), registra os 889 shims headless e roda os estágios de sc_headless_common.h:
 *
 *   init     374 __mod_init_func (alocador EA, RNG, estáticos)
 *   dbpf     DatabasePackedFile: Open + GetKeyList + leitura de cada registro (SHA-256)
 *   ecogame  ResourceMan + IDs + SetupResources + regras GlassBox + cEcoGame::InitCore
 *            [+ LoadGame(--city) + N × UpdateBySimTicks(1) com checkpoints via WriteInternal]
 *
 * A saída determinística (stdout / <out-dir>/sc_headless_summary.tsv) é comparável linha a linha com
 * a de sc_oracle_headless (D9) rodando com os mesmos argumentos.
 */
#include "sc_headless_common.h"
#include "sc_recomp.h"

#if defined(__x86_64__)
#error "sc_headless executa código levantado (arm64); o lado x86_64 é sc_oracle_headless.cpp"
#endif

namespace {

bool make_tables(schh::State &st, ScDispatchTables *out, std::string *err) {
    *out = sc_generated_dispatch_tables();
    /* ScRuntime::create confere de novo; aqui só para a mensagem dizer de onde vem a falha. */
    const std::string e = st.loader->check_dispatch_tables(*out);
    if (!e.empty()) {
        *err = "libsc_recomp_game.a não corresponde a fixups.bin: " + e;
        return false;
    }
    return true;
}

const schh::Backend kBackend = {
    "sc_headless", "arm64", /*oracle_mode=*/false, /*overrides=*/nullptr, 0, make_tables, /*after_install=*/nullptr,
    /*report=*/nullptr,
};

} // namespace

int main(int argc, char **argv) { return schh::run_main(argc, argv, kBackend); }
