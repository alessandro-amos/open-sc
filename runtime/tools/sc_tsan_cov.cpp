/*
 * sc_tsan_cov.cpp — Fase 4 (D5): cobertura de funções por unidade na rodada TSan.
 *
 * O código levantado do build diagnóstico (runtime/tools/sc_phase4_tsan.sh) é compilado com
 *   -fsanitize=thread -DSC_MEM_PLAIN=1 -fsanitize-coverage=func,trace-pc-guard,pc-table
 * (um guard por função, na entrada). Este objeto (compilado SEM TSan e SEM cobertura) fornece os callbacks:
 * marca o guard na 1ª execução (byte relaxado, sem corrida visível ao TSan) e, no fim, grava
 *   <SC_TSAN_COV_OUT>: uma linha "<pc_sem_slide_hex> <0|1>" por função instrumentada
 * (pc sem slide = endereço no arquivo Mach-O; o script mapeia → sc_fn_<addr> → unidade .cpp com nm).
 *
 * sc_simcity chama sc_cov_dump() (fraco lá, forte aqui) antes do _Exit.
 */
#include <mach-o/dyld.h>

#include <cstdint>
#include <cstdio>
#include <cstdlib>

namespace {
uint32_t *g_guard_beg = nullptr, *g_guard_end = nullptr;
const uintptr_t *g_pcs_beg = nullptr, *g_pcs_end = nullptr;
uint8_t *g_hit = nullptr;
size_t g_n = 0;
} // namespace

extern "C" {

__attribute__((no_sanitize("thread", "coverage"))) void __sanitizer_cov_trace_pc_guard_init(uint32_t *start, uint32_t *stop) {
    if (start == stop || *start) return; /* já inicializado */
    g_guard_beg = start;
    g_guard_end = stop;
    g_n = size_t(stop - start);
    g_hit = static_cast<uint8_t *>(std::calloc(g_n, 1));
    for (size_t i = 0; i < g_n; ++i) start[i] = uint32_t(i + 1);
}

__attribute__((no_sanitize("thread", "coverage"))) void __sanitizer_cov_pcs_init(const uintptr_t *pcs_beg, const uintptr_t *pcs_end) {
    g_pcs_beg = pcs_beg;
    g_pcs_end = pcs_end;
}

__attribute__((no_sanitize("thread", "coverage"))) void __sanitizer_cov_trace_pc_guard(uint32_t *guard) {
    const uint32_t g = __atomic_load_n(guard, __ATOMIC_RELAXED);
    if (!g) return;
    __atomic_store_n(&g_hit[g - 1], uint8_t(1), __ATOMIC_RELAXED);
    __atomic_store_n(guard, 0u, __ATOMIC_RELAXED); /* 1ª execução basta: as próximas saem no teste acima */
}

__attribute__((no_sanitize("thread", "coverage"))) void sc_cov_dump(void) {
    const char *out = std::getenv("SC_TSAN_COV_OUT");
    if (!out || !*out || !g_hit) return;
    FILE *f = std::fopen(out, "w");
    if (!f) return;
    const intptr_t slide = _dyld_get_image_vmaddr_slide(0);
    const size_t npcs = g_pcs_beg ? size_t(g_pcs_end - g_pcs_beg) / 2 : 0;
    size_t hits = 0;
    for (size_t i = 0; i < g_n && i < npcs; ++i) {
        const uintptr_t pc = g_pcs_beg[2 * i] - uintptr_t(slide);
        const int h = __atomic_load_n(&g_hit[i], __ATOMIC_RELAXED);
        hits += size_t(h);
        std::fprintf(f, "%lx %d\n", static_cast<unsigned long>(pc), h);
    }
    std::fclose(f);
    std::fprintf(stderr, "sc_tsan_cov: %zu/%zu funções instrumentadas executadas → %s\n", hits, g_n, out);
}

} // extern "C"
