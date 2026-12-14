/*
 * sc_vptr_trace.cpp — contadores (call_site, vptr) do build de diagnóstico SC_TRACE_VCALL
 * (ver sc_vptr_trace.h). Fora do build normal: só entra no executável de trace.
 */
#include "sc_vptr_trace.h"

#include <algorithm>
#include <atomic>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <vector>

#if defined(__APPLE__)
#include <mach/mach.h>
#include <mach/mach_vm.h>
#endif

namespace {

constexpr uint64_t kGuestImageBase = 0x100000000ull;
constexpr uint32_t kSlotsLog2 = 20; /* 1 Mi pares: ~16 MB em BSS */
constexpr uint64_t kSlots = 1ull << kSlotsLog2;

struct Slot {
    std::atomic<uint64_t> key; /* (site_off << 32) | vptr_off; 0 = vazio (site_off > 0 sempre) */
    std::atomic<uint64_t> count;
};

Slot g_slots[kSlots];
std::atomic<uint64_t> g_calls{0}, g_recorded{0}, g_rejected{0}, g_dropped{0}, g_pairs{0};
std::atomic<uint64_t> g_data_off{0xf30000ull}, g_image_span{0x121c000ull};
std::atomic<bool> g_env_dumped{false};

inline uint64_t mix(uint64_t k) {
    k ^= k >> 33;
    k *= 0xff51afd7ed558ccdull;
    k ^= k >> 33;
    k *= 0xc4ceb9fe1a85ec53ull;
    k ^= k >> 33;
    return k;
}

void record(uint64_t site_off, uint64_t vptr_off) {
    const uint64_t key = (site_off << 32) | vptr_off;
    uint64_t i = mix(key) & (kSlots - 1);
    for (uint64_t probe = 0; probe < kSlots; ++probe, i = (i + 1) & (kSlots - 1)) {
        Slot &s = g_slots[i];
        uint64_t k = s.key.load(std::memory_order_acquire);
        if (k == 0) {
            uint64_t expected = 0;
            if (s.key.compare_exchange_strong(expected, key, std::memory_order_acq_rel)) {
                g_pairs.fetch_add(1, std::memory_order_relaxed);
                k = key;
            } else {
                k = expected;
            }
        }
        if (k == key) {
            s.count.fetch_add(1, std::memory_order_relaxed);
            g_recorded.fetch_add(1, std::memory_order_relaxed);
            return;
        }
    }
    g_dropped.fetch_add(1, std::memory_order_relaxed);
}

/* vptr_host em __DATA da imagem e alinhado a 8 → conta; senão rejeita. */
void consider(const CpuCtx *ctx, uint64_t site, uint64_t vptr_host) {
    const uint64_t base = static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ctx->image_base_host));
    const uint64_t off = vptr_host - base;
    const uint64_t site_off = site - kGuestImageBase;
    if (base == 0 || (vptr_host & 7) != 0 || off < g_data_off.load(std::memory_order_relaxed) ||
        off >= g_image_span.load(std::memory_order_relaxed) || site_off == 0 || site_off >= (1ull << 32)) {
        g_rejected.fetch_add(1, std::memory_order_relaxed);
        return;
    }
    record(site_off, off);
}

/* Lê 8 bytes de `addr` sem risco de SIGSEGV: dentro da imagem, direto; fora, via vm_read. */
bool safe_read64(const CpuCtx *ctx, uint64_t addr, uint64_t *out) {
    if (addr < 4096 || (addr & 7) != 0) return false;
    const uint64_t base = static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ctx->image_base_host));
    if (base != 0 && addr - base < g_image_span.load(std::memory_order_relaxed)) {
        std::memcpy(out, reinterpret_cast<const void *>(static_cast<uintptr_t>(addr)), 8);
        return true;
    }
#if defined(__APPLE__)
    mach_vm_size_t got = 0;
    const kern_return_t kr = mach_vm_read_overwrite(mach_task_self(), addr, 8, reinterpret_cast<mach_vm_address_t>(out), &got);
    return kr == KERN_SUCCESS && got == 8;
#else
    (void)out;
    return false;
#endif
}

struct EnvAtExit {
    EnvAtExit() {
        if (std::getenv("SC_VPTR_TRACE_OUT") != nullptr) std::atexit([] { (void)sc_vptr_trace_dump_env(); });
    }
} g_env_at_exit;

} // namespace

extern "C" void sc_trace_vcall_vptr(const CpuCtx *ctx, uint64_t guest_call_site, uint64_t vptr_host) {
    g_calls.fetch_add(1, std::memory_order_relaxed);
    consider(ctx, guest_call_site, vptr_host);
}

extern "C" void sc_trace_vcall(const CpuCtx *ctx, uint64_t guest_call_site) {
    g_calls.fetch_add(1, std::memory_order_relaxed);
    uint64_t vptr = 0;
    if (!safe_read64(ctx, ctx->rdi, &vptr)) {
        g_rejected.fetch_add(1, std::memory_order_relaxed);
        return;
    }
    consider(ctx, guest_call_site, vptr);
}

extern "C" void sc_vptr_trace_configure(uint64_t data_off, uint64_t image_span) {
    g_data_off.store(data_off, std::memory_order_relaxed);
    g_image_span.store(image_span, std::memory_order_relaxed);
}

extern "C" ScVptrTraceStats sc_vptr_trace_stats(void) {
    ScVptrTraceStats s;
    s.calls = g_calls.load();
    s.recorded = g_recorded.load();
    s.rejected = g_rejected.load();
    s.dropped = g_dropped.load();
    s.pairs = g_pairs.load();
    return s;
}

extern "C" int64_t sc_vptr_trace_dump(const char *path) {
    if (path == nullptr || *path == 0) return -1;
    struct Row {
        uint64_t key, count;
    };
    std::vector<Row> rows;
    rows.reserve(g_pairs.load() + 16);
    for (uint64_t i = 0; i < kSlots; ++i) {
        const uint64_t k = g_slots[i].key.load(std::memory_order_acquire);
        if (k != 0) rows.push_back({k, g_slots[i].count.load(std::memory_order_relaxed)});
    }
    std::sort(rows.begin(), rows.end(), [](const Row &a, const Row &b) { return a.key < b.key; });
    std::FILE *f = std::fopen(path, "w");
    if (f == nullptr) return -1;
    for (const Row &r : rows) {
        std::fprintf(f, "0x%" PRIx64 "\t0x%" PRIx64 "\t%" PRIu64 "\n", (r.key >> 32) + kGuestImageBase,
                     (r.key & 0xffffffffull) + kGuestImageBase, r.count);
    }
    const bool ok = std::fclose(f) == 0;
    const ScVptrTraceStats s = sc_vptr_trace_stats();
    std::fprintf(stderr,
                 "sc_vptr_trace: %zu pares (call_site, vptr) em %s | chamadas %" PRIu64 ", contadas %" PRIu64
                 ", rejeitadas %" PRIu64 ", descartadas %" PRIu64 "\n",
                 rows.size(), path, s.calls, s.recorded, s.rejected, s.dropped);
    return ok ? static_cast<int64_t>(rows.size()) : -1;
}

extern "C" int64_t sc_vptr_trace_dump_env(void) {
    const char *p = std::getenv("SC_VPTR_TRACE_OUT");
    if (p == nullptr) return 0;
    bool expected = false;
    if (!g_env_dumped.compare_exchange_strong(expected, true)) return 0;
    return sc_vptr_trace_dump(p);
}
