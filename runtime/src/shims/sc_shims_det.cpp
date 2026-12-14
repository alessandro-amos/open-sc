// sc_shims_det.cpp — modo determinístico D9: arena de alocação, relógio e RNG controlados, e os
// shims que dependem deles (família malloc, mmap anônimo, relógio, rand/random/arc4random).
//
// Com ScShimConfig::deterministic = false tudo delega ao host (malloc nativo, relógio real, rand do
// libc). Com true, os endereços de heap, o tempo e as sequências aleatórias dependem só da
// configuração e da ordem das chamadas — iguais no sc-runtime (arm64) e no sc-oracle (x86_64).
//
// Alocador da arena (determinístico e thread-safe, um mutex):
//   bloco = [cabeçalho 16 B | dados], dados alinhados a 16 (ou a `align` em posix_memalign/valloc)
//   cabeçalho = { uint32 magic; uint32 pad (do início do bloco até o cabeçalho); uint64 tamanho }
//   pequenos (≤ 4 KB de dados, alinhamento 16): listas LIFO exatas por classe de 16 B;
//   grandes: first-fit numa lista ordenada por endereço com coalescência, senão "bump" no topo;
//   blocos grandes livres colados ao topo devolvem o topo.
// Ponteiros fora da arena (memória que o host alocou, ex. getcwd(NULL)/backtrace_symbols) são
// liberados/realocados pelo host.
#include <sys/mman.h>
#include <sys/time.h>
#include <time.h>
#include <unistd.h>

#if defined(__APPLE__)
#include <malloc/malloc.h>
#include <mach/mach_time.h>
#else
#include <malloc.h>
#endif

#include <atomic>
#include <cinttypes>
#include <map>
#include <mutex>

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

constexpr uint32_t kMagicSmall = 0x5CA11C5Au;
constexpr uint32_t kMagicLarge = 0x5CA11C1Bu;
constexpr uint32_t kMagicFree = 0x5CF4EE00u;
constexpr uint64_t kHeader = 16;
constexpr uint64_t kSmallMax = 4096; // dados
constexpr uint64_t kSmallClasses = kSmallMax / 16 + 1;
constexpr uint64_t kMinSplit = 64;

struct Header {
    uint32_t magic;
    uint32_t pad;
    uint64_t block_size;
};
static_assert(sizeof(Header) == kHeader, "Header");

uint64_t round_up(uint64_t v, uint64_t a) { return (v + a - 1) & ~(a - 1); }

class Arena {
public:
    bool init(uint64_t hint, uint64_t size, std::string *err) {
        if (size == 0 || size % 0x4000) {
            if (err) *err = "arena_size precisa ser múltiplo positivo de 16 KB";
            return false;
        }
        if (hint % 0x4000) {
            if (err) *err = "arena_hint precisa ser múltiplo de 16 KB";
            return false;
        }
        void *p = ::mmap(ptr<void>(hint), size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (p == MAP_FAILED) {
            if (err) *err = std::string("mmap da arena determinística: ") + std::strerror(errno);
            return false;
        }
        if (hint && addr(p) != hint) {
            ::munmap(p, size);
            char buf[160];
            std::snprintf(buf, sizeof buf, "SO não honrou arena_hint 0x%" PRIx64 " (devolveu %p) — rodada abortada (D9)", hint, p);
            if (err) *err = buf;
            return false;
        }
        base_ = addr(p);
        size_ = size;
        top_ = base_;
        return true;
    }

    bool contains(uint64_t p) const { return base_ && p >= base_ && p < base_ + size_; }
    uint64_t base() const { return base_; }

    uint64_t alloc(uint64_t n, uint64_t align) {
        if (align < 16) align = 16;
        const uint64_t need = round_up(n ? n : 1, 16);
        if (need < n) return 0; // overflow
        std::lock_guard<std::mutex> g(mu_);
        if (align == 16 && need <= kSmallMax) {
            const uint64_t cls = need / 16;
            if (const uint64_t blk = small_free_[cls]) {
                small_free_[cls] = load<uint64_t>(blk + kHeader);
                write_header(blk + kHeader, kMagicSmall, 0, need + kHeader);
                return blk + kHeader;
            }
            const uint64_t blk = bump(need + kHeader);
            if (!blk) return 0;
            write_header(blk + kHeader, kMagicSmall, 0, need + kHeader);
            return blk + kHeader;
        }
        const uint64_t extra = align > 16 ? align : 0;
        const uint64_t total = round_up(need + kHeader + extra, 16);
        if (total < need) return 0;
        uint64_t blk = 0, bsize = 0;
        for (auto it = large_free_.begin(); it != large_free_.end(); ++it) {
            if (it->second < total) continue;
            blk = it->first;
            bsize = it->second;
            large_free_.erase(it);
            if (bsize - total >= kMinSplit) {
                large_free_.emplace(blk + total, bsize - total);
                bsize = total;
            }
            break;
        }
        if (!blk) {
            blk = bump(total);
            if (!blk) return 0;
            bsize = total;
        }
        const uint64_t user = round_up(blk + kHeader, align);
        write_header(user, kMagicLarge, static_cast<uint32_t>(user - kHeader - blk), bsize);
        return user;
    }

    /* Tamanho utilizável; 0 se p não é bloco vivo. */
    uint64_t usable(uint64_t p) const {
        const Header h = load<Header>(p - kHeader);
        if (h.magic == kMagicSmall) return h.block_size - kHeader;
        if (h.magic == kMagicLarge) return h.block_size - h.pad - kHeader;
        return 0;
    }

    void free(CpuCtx *ctx, uint64_t p) {
        std::lock_guard<std::mutex> g(mu_);
        if ((p & 15) != 0 || p < base_ + kHeader) fatal(ctx, "free(0x%" PRIx64 "): ponteiro desalinhado na arena", p);
        const Header h = load<Header>(p - kHeader);
        if (h.magic == kMagicSmall) {
            const uint64_t blk = p - kHeader;
            const uint64_t cls = (h.block_size - kHeader) / 16;
            store<uint32_t>(p - kHeader, kMagicFree);
            store<uint64_t>(p, small_free_[cls]);
            small_free_[cls] = blk;
            return;
        }
        if (h.magic != kMagicLarge)
            fatal(ctx, "free(0x%" PRIx64 "): bloco inválido ou liberado duas vezes (magic 0x%08x)", p, h.magic);
        uint64_t blk = p - kHeader - h.pad;
        uint64_t size = h.block_size;
        store<uint32_t>(p - kHeader, kMagicFree);
        auto next = large_free_.lower_bound(blk);
        if (next != large_free_.end() && blk + size == next->first) {
            size += next->second;
            next = large_free_.erase(next);
        }
        if (next != large_free_.begin()) {
            auto prev = std::prev(next);
            if (prev->first + prev->second == blk) {
                blk = prev->first;
                size += prev->second;
                large_free_.erase(prev);
            }
        }
        if (blk + size == top_) {
            top_ = blk;
        } else {
            large_free_.emplace(blk, size);
        }
    }

private:
    static void write_header(uint64_t user, uint32_t magic, uint32_t pad, uint64_t bsize) {
        store<Header>(user - kHeader, Header{magic, pad, bsize});
    }
    uint64_t bump(uint64_t n) {
        if (n > base_ + size_ - top_) {
            std::fprintf(stderr, "sc: arena determinística esgotada (%" PRIu64 " B pedidos, %" PRIu64 " livres no topo)\n", n,
                         base_ + size_ - top_);
            return 0;
        }
        const uint64_t r = top_;
        top_ += n;
        return r;
    }

    std::mutex mu_;
    uint64_t base_ = 0, size_ = 0, top_ = 0;
    uint64_t small_free_[kSmallClasses] = {};
    std::map<uint64_t, uint64_t> large_free_;
};

Arena g_arena;
std::atomic<uint64_t> g_ticks{0};

/* RNG determinístico: LCG de 64 bits (Knuth MMIX) para rand/random; splitmix64 para arc4random. */
std::mutex g_rng_mu;
uint64_t g_rand_state = 0;
uint64_t g_random_state = 0;
uint64_t g_arc4_state = 0;

uint64_t lcg_next(uint64_t &s) {
    s = s * 6364136223846793005ull + 1442695040888963407ull;
    return s;
}
uint64_t splitmix_next(uint64_t &s) {
    uint64_t z = (s += 0x9E3779B97F4A7C15ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}
uint32_t det_rand31(uint64_t &s) { return static_cast<uint32_t>(lcg_next(s) >> 33) & 0x7FFFFFFFu; }
uint64_t det_seed_mix(uint64_t s) { return s * 0x9E3779B97F4A7C15ull ^ globals().cfg.rng_seed; }

uint64_t host_mono_ns() {
#if defined(__APPLE__)
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
#else
    struct timespec ts;
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return uint64_t(ts.tv_sec) * 1000000000ull + uint64_t(ts.tv_nsec);
#endif
}
uint64_t host_wall_ns() {
    struct timespec ts;
    clock_gettime(CLOCK_REALTIME, &ts);
    return uint64_t(ts.tv_sec) * 1000000000ull + uint64_t(ts.tv_nsec);
}

uint64_t host_malloc_size(void *p) {
#if defined(__APPLE__)
    return malloc_size(p);
#else
    return malloc_usable_size(p);
#endif
}

} // namespace

/* ---- inicialização e relógio ------------------------------------------------------------------ */

bool det_init(const ScShimConfig &cfg, std::string *err) {
    if (!cfg.deterministic) return true;
    if (!g_arena.init(cfg.arena_hint, cfg.arena_size, err)) return false;
    g_ticks.store(0, std::memory_order_relaxed);
    g_rand_state = cfg.rng_seed;
    g_random_state = cfg.rng_seed ^ 0xA5A5A5A5A5A5A5A5ull;
    g_arc4_state = cfg.rng_seed ^ 0x0A4C4A4C4A4C4A4Cull;
    return true;
}

uint64_t det_clock_monotonic_ns() {
    const uint64_t step = globals().cfg.clock_step_ns;
    return g_ticks.fetch_add(step, std::memory_order_relaxed) + step;
}
uint64_t det_clock_wall_ns() { return globals().cfg.initial_clock_ns + det_clock_monotonic_ns(); }
uint64_t det_clock_peek_wall_ns() { return globals().cfg.initial_clock_ns + g_ticks.load(std::memory_order_relaxed); }

uint64_t det_arena_mmap(uint64_t len) {
    const uint64_t n = round_up(len, kGuestPageSize);
    const uint64_t p = g_arena.alloc(n, kGuestPageSize);
    if (p) std::memset(ptr<void>(p), 0, n);
    return p;
}
bool det_arena_munmap(uint64_t p, uint64_t) {
    if (!g_arena.contains(p) || g_arena.usable(p) == 0) return false;
    g_arena.free(nullptr, p);
    return true;
}

namespace {

/* ---- relógio (monotônico em ns com timebase 1/1, como o x86_64 sob Rosetta) ------------------- */

uint64_t mono_ns() { return det() ? det_clock_monotonic_ns() : host_mono_ns(); }
uint64_t wall_ns() { return det() ? det_clock_wall_ns() : host_wall_ns(); }

void s_mach_absolute_time(CpuCtx *ctx) {
    ctx->rax = mono_ns();
    ret(ctx);
}

/* kern_return_t mach_timebase_info(mach_timebase_info_t info): sempre 1/1 (ns). */
void s_mach_timebase_info(CpuCtx *ctx) {
    if (a0(ctx)) {
        store<uint32_t>(a0(ctx), 1);
        store<uint32_t>(a0(ctx) + 4, 1);
    }
    set_ret(ctx, 0);
    ret(ctx);
}

/* int gettimeofday(struct timeval *tv, void *tz): timeval guest = { long tv_sec; int tv_usec; } (16 B). */
void s_gettimeofday(CpuCtx *ctx) {
    const uint64_t ns = wall_ns();
    if (a0(ctx)) {
        store<int64_t>(a0(ctx), static_cast<int64_t>(ns / 1000000000ull));
        store<int32_t>(a0(ctx) + 8, static_cast<int32_t>((ns % 1000000000ull) / 1000));
        store<int32_t>(a0(ctx) + 12, 0);
    }
    if (a1(ctx)) { // struct timezone { int tz_minuteswest; int tz_dsttime; }
        store<int32_t>(a1(ctx), 0);
        store<int32_t>(a1(ctx) + 4, 0);
    }
    set_ret(ctx, 0);
    ret(ctx);
}

void s_time(CpuCtx *ctx) {
    const int64_t t = static_cast<int64_t>(wall_ns() / 1000000000ull);
    if (a0(ctx)) store<int64_t>(a0(ctx), t);
    ctx->rax = static_cast<uint64_t>(t);
    ret(ctx);
}

/* clock_t clock(void): CLOCKS_PER_SEC = 1000000 no Darwin. */
void s_clock(CpuCtx *ctx) {
    if (det()) {
        ctx->rax = det_clock_monotonic_ns() / 1000;
    } else {
        ctx->rax = static_cast<uint64_t>(::clock());
    }
    ret(ctx);
}

/* int clock_gettime(clockid_t, struct timespec *): ids do Darwin (guest). */
enum : uint32_t {
    kGClockRealtime = 0,
    kGClockMonotonicRaw = 4,
    kGClockMonotonicRawApprox = 5,
    kGClockMonotonic = 6,
    kGClockUptimeRaw = 8,
    kGClockUptimeRawApprox = 9,
    kGClockProcessCpu = 12,
    kGClockThreadCpu = 16,
};
void s_clock_gettime(CpuCtx *ctx) {
    const uint32_t id = u32(a0(ctx));
    uint64_t ns;
    switch (id) {
    case kGClockRealtime: ns = wall_ns(); break;
    case kGClockMonotonicRaw:
    case kGClockMonotonicRawApprox:
    case kGClockMonotonic:
    case kGClockUptimeRaw:
    case kGClockUptimeRawApprox: ns = mono_ns(); break;
    case kGClockProcessCpu:
    case kGClockThreadCpu:
        if (det()) {
            ns = det_clock_monotonic_ns();
        } else {
            struct timespec ts;
            ::clock_gettime(id == kGClockProcessCpu ? CLOCK_PROCESS_CPUTIME_ID : CLOCK_THREAD_CPUTIME_ID, &ts);
            ns = uint64_t(ts.tv_sec) * 1000000000ull + uint64_t(ts.tv_nsec);
        }
        break;
    default:
        errno = EINVAL;
        set_ret(ctx, -1);
        ret(ctx);
        return;
    }
    if (a1(ctx)) {
        store<int64_t>(a1(ctx), static_cast<int64_t>(ns / 1000000000ull));
        store<int64_t>(a1(ctx) + 8, static_cast<int64_t>(ns % 1000000000ull));
    }
    set_ret(ctx, 0);
    ret(ctx);
}

/* CFAbsoluteTime CFAbsoluteTimeGetCurrent(void): segundos desde 2001-01-01 (gancho de D9). */
void s_cf_absolute_time(CpuCtx *ctx) {
    const double s = static_cast<double>(wall_ns()) / 1e9 - 978307200.0;
    set_ret_f64(ctx, s);
    ret(ctx);
}

/* ---- sleep: no modo determinístico o relógio virtual avança o tempo pedido (e dorme de verdade,
 * para não transformar laços de espera em busy-wait). --------------------------------------------- */

void advance_for_sleep(uint64_t ns) {
    if (det()) g_ticks.fetch_add(ns, std::memory_order_relaxed);
}
void s_usleep(CpuCtx *ctx) {
    const uint32_t us = u32(a0(ctx));
    advance_for_sleep(uint64_t(us) * 1000);
    set_ret(ctx, ::usleep(us));
    ret(ctx);
}
void s_sleep(CpuCtx *ctx) {
    const uint32_t s = u32(a0(ctx));
    advance_for_sleep(uint64_t(s) * 1000000000ull);
    set_ret(ctx, ::sleep(s));
    ret(ctx);
}
/* int nanosleep(const struct timespec *req, struct timespec *rem) — timespec {long, long}. */
void s_nanosleep(CpuCtx *ctx) {
    struct timespec req = {}, rem = {};
    if (a0(ctx)) {
        req.tv_sec = load<int64_t>(a0(ctx));
        req.tv_nsec = load<int64_t>(a0(ctx) + 8);
    }
    if (req.tv_sec >= 0 && req.tv_nsec >= 0) advance_for_sleep(uint64_t(req.tv_sec) * 1000000000ull + uint64_t(req.tv_nsec));
    const int r = ::nanosleep(a0(ctx) ? &req : nullptr, &rem);
    if (a1(ctx)) {
        store<int64_t>(a1(ctx), rem.tv_sec);
        store<int64_t>(a1(ctx) + 8, rem.tv_nsec);
    }
    set_ret(ctx, r);
    ret(ctx);
}

/* ---- RNG ----------------------------------------------------------------------------------------- */

void s_rand(CpuCtx *ctx) {
    if (det()) {
        std::lock_guard<std::mutex> g(g_rng_mu);
        set_ret(ctx, static_cast<int32_t>(det_rand31(g_rand_state)));
    } else {
        set_ret(ctx, ::rand());
    }
    ret(ctx);
}
void s_srand(CpuCtx *ctx) {
    if (det()) {
        std::lock_guard<std::mutex> g(g_rng_mu);
        g_rand_state = det_seed_mix(u32(a0(ctx)));
    } else {
        ::srand(u32(a0(ctx)));
    }
    ret(ctx);
}
void s_random(CpuCtx *ctx) {
    if (det()) {
        std::lock_guard<std::mutex> g(g_rng_mu);
        ctx->rax = det_rand31(g_random_state);
    } else {
        ctx->rax = static_cast<uint64_t>(::random());
    }
    ret(ctx);
}
void s_srandom(CpuCtx *ctx) {
    if (det()) {
        std::lock_guard<std::mutex> g(g_rng_mu);
        g_random_state = det_seed_mix(u32(a0(ctx))) ^ 0xA5A5A5A5A5A5A5A5ull;
    } else {
        ::srandom(u32(a0(ctx)));
    }
    ret(ctx);
}

uint32_t arc4_u32() {
    if (det()) {
        std::lock_guard<std::mutex> g(g_rng_mu);
        return static_cast<uint32_t>(splitmix_next(g_arc4_state) >> 32);
    }
    return ::arc4random();
}
void s_arc4random(CpuCtx *ctx) {
    set_ret(ctx, arc4_u32());
    ret(ctx);
}
/* Mesma rejeição do OpenBSD/Darwin: descarta valores < 2^32 mod n. */
void s_arc4random_uniform(CpuCtx *ctx) {
    const uint32_t n = u32(a0(ctx));
    uint32_t r = 0;
    if (n >= 2) {
        const uint32_t min = static_cast<uint32_t>(-n) % n;
        do {
            r = arc4_u32();
        } while (r < min);
        r %= n;
    }
    set_ret(ctx, r);
    ret(ctx);
}
void s_arc4random_buf(CpuCtx *ctx) {
    uint8_t *p = ptr<uint8_t>(a0(ctx));
    uint64_t n = a1(ctx);
    while (n) {
        const uint32_t v = arc4_u32();
        const uint64_t k = n < 4 ? n : 4;
        std::memcpy(p, &v, k);
        p += k;
        n -= k;
    }
    ret(ctx);
}

/* ---- família malloc ---------------------------------------------------------------------------- */

void s_malloc(CpuCtx *ctx) {
    ctx->rax = sc_guest_malloc(a0(ctx));
    ret(ctx);
}
void s_calloc(CpuCtx *ctx) {
    ctx->rax = sc_guest_calloc(a0(ctx), a1(ctx));
    ret(ctx);
}
void s_realloc(CpuCtx *ctx) {
    ctx->rax = sc_guest_realloc(a0(ctx), a1(ctx));
    ret(ctx);
}
void s_free(CpuCtx *ctx) {
    sc_guest_free(a0(ctx));
    ret(ctx);
}
void s_valloc(CpuCtx *ctx) {
    ctx->rax = sc_guest_memalign(kGuestPageSize, a0(ctx));
    ret(ctx);
}
/* int posix_memalign(void **memptr, size_t alignment, size_t size) */
void s_posix_memalign(CpuCtx *ctx) {
    const uint64_t al = a1(ctx);
    if (al < 8 || (al & (al - 1)) != 0) {
        set_ret(ctx, EINVAL);
        ret(ctx);
        return;
    }
    const uint64_t p = sc_guest_memalign(al, a2(ctx));
    if (!p) {
        set_ret(ctx, ENOMEM);
        ret(ctx);
        return;
    }
    store<uint64_t>(a0(ctx), p);
    set_ret(ctx, 0);
    ret(ctx);
}
void s_malloc_size(CpuCtx *ctx) {
    ctx->rax = sc_guest_malloc_size(a0(ctx));
    ret(ctx);
}

/* ---- mmap/munmap: anônimo sem MAP_FIXED vai para a arena no modo determinístico ---------------- */

constexpr int kGMapFixed = 0x0010;
constexpr int kGMapAnon = 0x1000;

void s_mmap(CpuCtx *ctx) {
    const uint64_t want = a0(ctx), len = a1(ctx);
    const int prot = i32(a2(ctx)), flags = i32(a3(ctx)), fd = i32(a4(ctx));
    const int64_t off = static_cast<int64_t>(a5(ctx));
    if (det() && (flags & kGMapAnon) && !(flags & kGMapFixed) && fd == -1 && want == 0 && len != 0) {
        const uint64_t p = det_arena_mmap(len);
        if (p) {
            ctx->rax = p;
            ret(ctx);
            return;
        }
        errno = ENOMEM;
        ctx->rax = ~uint64_t(0); // MAP_FAILED
        ret(ctx);
        return;
    }
#if defined(__aarch64__)
    /* W^X do macOS arm64: mapeamento RWX sem MAP_JIT falha (EA::Allocator::GeneralAllocator pede o
     * core de 16 MB com PROT_READ|PROT_WRITE|PROT_EXEC). O código guest nunca executa nativamente
     * aqui (só levantado), então PROT_EXEC não tem efeito e é descartado. */
    constexpr int kGProtExec = 0x4;
    int host_prot = prot & ~kGProtExec;
#else
    int host_prot = prot;
#endif
    void *r = ::mmap(ptr<void>(want), len, host_prot, flags, fd, off);
    ctx->rax = addr(r);
    ret(ctx);
}

void s_munmap(CpuCtx *ctx) {
    if (det() && sc_guest_in_arena(a0(ctx))) {
        const bool ok = det_arena_munmap(a0(ctx), a1(ctx));
        if (!ok) errno = EINVAL;
        set_ret(ctx, ok ? 0 : -1);
        ret(ctx);
        return;
    }
    set_ret(ctx, ::munmap(ptr<void>(a0(ctx)), a1(ctx)));
    ret(ctx);
}

constexpr Entry kTable[] = {
    SC_SHIM("_mach_absolute_time", s_mach_absolute_time),
    SC_SHIM("_mach_timebase_info", s_mach_timebase_info),
    SC_SHIM("_gettimeofday", s_gettimeofday),
    SC_SHIM("_time", s_time),
    SC_SHIM("_clock", s_clock),
    SC_SHIM("_clock_gettime", s_clock_gettime),
    SC_SHIM("_CFAbsoluteTimeGetCurrent", s_cf_absolute_time),
    SC_SHIM("_usleep", s_usleep),
    SC_SHIM("_sleep", s_sleep),
    SC_SHIM("_nanosleep", s_nanosleep),
    SC_SHIM("_rand", s_rand),
    SC_SHIM("_srand", s_srand),
    SC_SHIM("_random", s_random),
    SC_SHIM("_srandom", s_srandom),
    SC_SHIM("_arc4random", s_arc4random),
    SC_SHIM("_arc4random_uniform", s_arc4random_uniform),
    SC_SHIM("_arc4random_buf", s_arc4random_buf),
    SC_SHIM("_malloc", s_malloc),
    SC_SHIM("_calloc", s_calloc),
    SC_SHIM("_realloc", s_realloc),
    SC_SHIM("_free", s_free),
    SC_SHIM("_valloc", s_valloc),
    SC_SHIM("_posix_memalign", s_posix_memalign),
    SC_SHIM("_malloc_size", s_malloc_size),
    SC_SHIM("_mmap", s_mmap),
    SC_SHIM("_munmap", s_munmap),
};

} // namespace

std::span<const Entry> table_det() { return kTable; }

} // namespace sc_shim

using namespace sc_shim;

/* ---- API pública do alocador guest -------------------------------------------------------------- */

uint64_t sc_guest_malloc(uint64_t size) {
    if (det()) {
        const uint64_t p = g_arena.alloc(size, 16);
        if (!p) errno = ENOMEM;
        return p;
    }
    return addr(std::malloc(size));
}

uint64_t sc_guest_calloc(uint64_t n, uint64_t size) {
    if (size && n > UINT64_MAX / size) {
        errno = ENOMEM;
        return 0;
    }
    if (det()) {
        const uint64_t p = g_arena.alloc(n * size, 16);
        if (!p) {
            errno = ENOMEM;
            return 0;
        }
        std::memset(ptr<void>(p), 0, n * size);
        return p;
    }
    return addr(std::calloc(n, size));
}

uint64_t sc_guest_malloc_size(uint64_t p) {
    if (!p) return 0;
    if (g_arena.contains(p)) return g_arena.usable(p);
    return host_malloc_size(ptr<void>(p));
}

bool sc_guest_in_arena(uint64_t p) { return g_arena.contains(p); }

uint64_t sc_guest_realloc(uint64_t p, uint64_t size) {
    if (!det()) return addr(std::realloc(ptr<void>(p), size));
    if (p == 0) return sc_guest_malloc(size);
    if (g_arena.contains(p)) {
        const uint64_t have = g_arena.usable(p);
        if (have == 0) fatal(nullptr, "realloc(0x%" PRIx64 "): bloco inválido na arena", p);
        if (size <= have && size + 4096 > have) return p; // cabe e não desperdiça demais
        const uint64_t q = g_arena.alloc(size, 16);
        if (!q) {
            errno = ENOMEM;
            return 0;
        }
        std::memcpy(ptr<void>(q), ptr<void>(p), have < size ? have : size);
        g_arena.free(nullptr, p);
        return q;
    }
    // bloco do host (getcwd(NULL), backtrace_symbols…): migra para a arena
    const uint64_t have = host_malloc_size(ptr<void>(p));
    const uint64_t q = g_arena.alloc(size, 16);
    if (!q) {
        errno = ENOMEM;
        return 0;
    }
    std::memcpy(ptr<void>(q), ptr<void>(p), have < size ? have : size);
    std::free(ptr<void>(p));
    return q;
}

void sc_guest_free(uint64_t p) {
    if (!p) return;
    if (g_arena.contains(p)) {
        g_arena.free(nullptr, p);
        return;
    }
    std::free(ptr<void>(p));
}

uint64_t sc_guest_memalign(uint64_t align, uint64_t size) {
    if (align < 16) align = 16;
    if (det()) {
        const uint64_t p = g_arena.alloc(size, align);
        if (!p) errno = ENOMEM;
        return p;
    }
    void *r = nullptr;
    if (::posix_memalign(&r, align, size ? size : 1) != 0) {
        errno = ENOMEM;
        return 0;
    }
    return addr(r);
}

void sc_shims_det_advance_clock(uint64_t ns) { g_ticks.fetch_add(ns, std::memory_order_relaxed); }
uint64_t sc_shims_det_clock_peek() { return g_ticks.load(std::memory_order_relaxed); }
