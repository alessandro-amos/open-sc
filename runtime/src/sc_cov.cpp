// sc_cov.cpp — callbacks de -fsanitize-coverage=trace-pc-guard,pc-table sem TSan (ver sc_cov.h).
// Compilar SEM -fsanitize-coverage (senão os próprios callbacks seriam instrumentados).
#include "sc_cov.h"

#include <mach-o/dyld.h>

#include <atomic>
#include <cstdio>
#include <cstdlib>
#include <cstring>

namespace {
uint32_t *g_guard_beg = nullptr, *g_guard_end = nullptr;
const uintptr_t *g_pcs_beg = nullptr, *g_pcs_end = nullptr;
uint32_t *g_hits = nullptr; /* contador por guard (índice = guard - 1) */
size_t g_n = 0;
bool g_counts = false;

const char *out_path() {
    const char *p = std::getenv("SC_COV_OUT");
    if (!p || !*p) p = std::getenv("SC_TSAN_COV_OUT");
    return (p && *p) ? p : nullptr;
}
} // namespace

extern "C" {

__attribute__((no_sanitize("coverage"))) void __sanitizer_cov_trace_pc_guard_init(uint32_t *start, uint32_t *stop) {
    if (start == stop || *start) return; /* já inicializado (um só módulo: o executável) */
    g_guard_beg = start;
    g_guard_end = stop;
    g_n = size_t(stop - start);
    g_hits = static_cast<uint32_t *>(std::calloc(g_n, sizeof(uint32_t)));
    const char *c = std::getenv("SC_COV_COUNTS");
    g_counts = c && *c && *c != '0';
    for (size_t i = 0; i < g_n; ++i) start[i] = uint32_t(i + 1);
}

__attribute__((no_sanitize("coverage"))) void __sanitizer_cov_pcs_init(const uintptr_t *pcs_beg, const uintptr_t *pcs_end) {
    g_pcs_beg = pcs_beg;
    g_pcs_end = pcs_end;
}

__attribute__((no_sanitize("coverage"))) void __sanitizer_cov_trace_pc_guard(uint32_t *guard) {
    const uint32_t g = __atomic_load_n(guard, __ATOMIC_RELAXED);
    if (!g) return;
    if (g_counts) {
        uint32_t *h = &g_hits[g - 1];
        if (__atomic_load_n(h, __ATOMIC_RELAXED) != UINT32_MAX) __atomic_fetch_add(h, 1u, __ATOMIC_RELAXED);
        return;
    }
    __atomic_store_n(&g_hits[g - 1], 1u, __ATOMIC_RELAXED);
    __atomic_store_n(guard, 0u, __ATOMIC_RELAXED); /* 1ª execução basta */
}

__attribute__((no_sanitize("coverage"))) size_t sc_cov_functions(void) { return g_n; }

__attribute__((no_sanitize("coverage"))) size_t sc_cov_hit_functions(void) {
    size_t n = 0;
    for (size_t i = 0; i < g_n; ++i) n += __atomic_load_n(&g_hits[i], __ATOMIC_RELAXED) ? 1 : 0;
    return n;
}

__attribute__((no_sanitize("coverage"))) void sc_cov_reset(void) {
    for (size_t i = 0; i < g_n; ++i) {
        __atomic_store_n(&g_hits[i], 0u, __ATOMIC_RELAXED);
        __atomic_store_n(&g_guard_beg[i], uint32_t(i + 1), __ATOMIC_RELAXED);
    }
}

__attribute__((no_sanitize("coverage"))) void sc_cov_dump(void) {
    const char *out = out_path();
    if (!out || !g_hits) return;
    FILE *f = std::fopen(out, "w");
    if (!f) {
        std::fprintf(stderr, "sc_cov: não consegui abrir %s\n", out);
        return;
    }
    const intptr_t slide = _dyld_get_image_vmaddr_slide(0);
    const size_t npcs = g_pcs_beg ? size_t(g_pcs_end - g_pcs_beg) / 2 : 0; /* pares (pc, flags) */
    size_t hits = 0;
    for (size_t i = 0; i < g_n && i < npcs; ++i) {
        const uintptr_t pc = g_pcs_beg[2 * i] - uintptr_t(slide);
        const uint32_t h = __atomic_load_n(&g_hits[i], __ATOMIC_RELAXED);
        hits += h ? 1 : 0;
        std::fprintf(f, "%lx %u\n", static_cast<unsigned long>(pc), h);
    }
    std::fclose(f);
    std::fprintf(stderr, "sc_cov: %zu/%zu funções instrumentadas executadas → %s\n", hits, g_n, out);
}

} // extern "C"
