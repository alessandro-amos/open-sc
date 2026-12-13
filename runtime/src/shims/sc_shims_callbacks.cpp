// sc_shims_callbacks.cpp — imports que recebem ponteiro de função guest (D4, out/phase0/callbacks.tsv)
// e o corte de dlsym (D8).
//
// Nenhum endereço guest chega ao SO: o shim guarda o endereço e passa um trampolim nativo fixo que
// chama o guest pelo dispatch.
//   - qsort: comparador na faixa de imports com equivalente host (strcmp, strcasecmp…) → função
//     host direto; senão trampolim com contexto thread_local (o ctx do próprio shim, síncrono);
//   - hash_search: replace_func chamada pelo dispatch;
//   - signal/sigaction: o kernel recebe o trampolim; o handler guest roda num CpuCtx separado
//     (cópia do ctx da thread com rsp abaixo da red zone, ou ctx/pilha próprios);
//   - ___cxa_atexit: vetor do runtime, rodado por exit()/sc_shims_run_atexit, nunca pelo atexit host;
//   - dlopen/dlsym: nenhuma biblioteca x86_64 é carregada; dlsym devolve o slot do import homônimo,
//     um slot sintético ligado ao handler da Etapa 4, a um shim conhecido, ou a um stub neutro logado;
//   - blocks (__Block_copy/_object_assign/_object_dispose): semântica do libclosure sobre o layout
//     x86_64 (idêntico em LP64), com helpers copy/dispose guest chamados pelo dispatch e memória
//     pelo malloc guest;
//   - _dyld_register_func_for_add_image: registrado e nunca chamado (hooks do ARCLite, D3).
#include <dlfcn.h>
#if defined(__APPLE__)
#include <mach-o/dyld.h>
#endif
#include <signal.h>
#include <unistd.h>

#include <array>
#include <atomic>
#include <cinttypes>
#include <map>
#include <mutex>
#include <unordered_map>
#include <utility>
#include <vector>

#include "sc_loader.h"
#include "sc_shims_common.h"

namespace sc_shim {
namespace {

/* ---- qsort ------------------------------------------------------------------------------------- */

struct QsortTls {
    CpuCtx *ctx = nullptr;
    uint64_t fn = 0;
};
thread_local QsortTls t_qsort;

int qsort_tramp(const void *a, const void *b) {
    CpuCtx *c = t_qsort.ctx;
    c->rdi = addr(a);
    c->rsi = addr(b);
    call_guest_sync(c, t_qsort.fn);
    return i32(c->rax);
}

using HostCmp = int (*)(const void *, const void *);
int cmp_strcmp(const void *a, const void *b) { return std::strcmp(static_cast<const char *>(a), static_cast<const char *>(b)); }
int cmp_strcasecmp(const void *a, const void *b) { return ::strcasecmp(static_cast<const char *>(a), static_cast<const char *>(b)); }
int cmp_strcoll(const void *a, const void *b) { return std::strcoll(static_cast<const char *>(a), static_cast<const char *>(b)); }
int cmp_wcscmp(const void *a, const void *b) { return std::wcscmp(static_cast<const wchar_t *>(a), static_cast<const wchar_t *>(b)); }

HostCmp host_comparator(uint64_t fn) {
    const std::string_view n = import_name_at(fn);
    if (n == "_strcmp") return cmp_strcmp;
    if (n == "_strcasecmp") return cmp_strcasecmp;
    if (n == "_strcoll") return cmp_strcoll;
    if (n == "_wcscmp") return cmp_wcscmp;
    return nullptr;
}

/* void qsort(void *base, size_t nel, size_t width, int (*compar)(const void *, const void *)) */
void s_qsort(CpuCtx *ctx) {
    void *base = ptr<void>(a0(ctx));
    const uint64_t nel = a1(ctx), width = a2(ctx), fn = a3(ctx);
    const uint64_t rsp = ctx->rsp;
    if (const HostCmp h = host_comparator(fn)) {
        std::qsort(base, nel, width, h);
    } else {
        const QsortTls saved = t_qsort; // reentrância (qsort dentro do comparador)
        t_qsort = {ctx, fn};
        std::qsort(base, nel, width, qsort_tramp);
        t_qsort = saved;
    }
    ctx->rsp = rsp;
    ret(ctx);
}

/* void *bsearch(const void *key, const void *base, size_t nel, size_t width, compar) */
void s_bsearch(CpuCtx *ctx) {
    const void *key = ptr<const void>(a0(ctx));
    const void *base = ptr<const void>(a1(ctx));
    const uint64_t nel = a2(ctx), width = a3(ctx), fn = a4(ctx);
    const uint64_t rsp = ctx->rsp;
    void *r;
    if (const HostCmp h = host_comparator(fn)) {
        r = std::bsearch(key, base, nel, width, h);
    } else {
        const QsortTls saved = t_qsort;
        t_qsort = {ctx, fn};
        r = std::bsearch(key, base, nel, width, qsort_tramp);
        t_qsort = saved;
    }
    ctx->rsp = rsp;
    ctx->rax = addr(r);
    ret(ctx);
}

/* ---- hash_create / hash_search (libc do Darwin, "hash.c" clássico) ----------------------------- */

struct HashTable {
    uint32_t magic = 0x5C4A5400u;
    std::mutex mu;
    std::unordered_map<std::string, uint64_t> map;
};

/* hash_table *hash_create(int size) */
void s_hash_create(CpuCtx *ctx) {
    ctx->rax = addr(new HashTable());
    ret(ctx);
}

/* void *hash_search(hash_table *t, char *key, void *datum, void (*replace_func)(void *)):
 * achou → se replace_func, chama replace_func(antigo) e grava datum; devolve o dado atual.
 * não achou → datum NULL devolve NULL; senão insere (cópia da chave) e devolve datum. */
void s_hash_search(CpuCtx *ctx) {
    HashTable *t = ptr<HashTable>(a0(ctx));
    if (!t || t->magic != 0x5C4A5400u) fatal(ctx, "hash_search: tabela inválida 0x%" PRIx64, a0(ctx));
    const std::string key = ptr<const char>(a1(ctx));
    const uint64_t datum = a2(ctx), replace = a3(ctx);
    const uint64_t rsp = ctx->rsp;
    uint64_t result = 0;
    std::unique_lock<std::mutex> lk(t->mu);
    auto it = t->map.find(key);
    if (it != t->map.end()) {
        if (replace) {
            const uint64_t old = it->second;
            it->second = datum;
            lk.unlock();
            ctx->rdi = old;
            call_guest_sync(ctx, replace);
            result = datum;
        } else {
            result = it->second;
        }
    } else if (datum) {
        t->map.emplace(key, datum);
        result = datum;
    }
    ctx->rsp = rsp;
    ctx->rax = result;
    ret(ctx);
}

/* ---- sinais ------------------------------------------------------------------------------------ */

constexpr int kMaxSig = 64;
std::atomic<uint64_t> g_sig_handler[kMaxSig];
std::atomic<uint32_t> g_sig_siginfo[kMaxSig];

constexpr uint64_t kSigDfl = 0, kSigIgn = 1, kSigHold = 5;
inline bool sig_special(uint64_t h) { return h == kSigDfl || h == kSigIgn || h == kSigHold || h == ~uint64_t(0); }

void sig_tramp(int sig) {
    const uint64_t h = g_sig_handler[sig].load(std::memory_order_acquire);
    if (sig_special(h)) return;
    AsyncCallCtx a;
    a.ctx.rdi = static_cast<uint32_t>(sig);
    sc_call_guest(&a.ctx, h);
}
void sig_tramp_info(int sig, siginfo_t *si, void *) {
    const uint64_t h = g_sig_handler[sig].load(std::memory_order_acquire);
    if (sig_special(h)) return;
    AsyncCallCtx a;
    a.ctx.rdi = static_cast<uint32_t>(sig);
    a.ctx.rsi = addr(si); // siginfo_t: mesmo layout (104 B) no Darwin arm64/x86_64
    a.ctx.rdx = 0;        // ucontext x86_64 não existe no host
    sc_call_guest(&a.ctx, h);
}

/* struct sigaction (usuário) do Darwin: { handler; sigset_t mask (u32); int flags; } = 16 B. */
struct GuestSigaction {
    uint64_t handler;
    uint32_t mask;
    int32_t flags;
};
static_assert(sizeof(GuestSigaction) == 16, "struct sigaction Darwin");
constexpr int32_t kGSaSiginfo = 0x40;

/* Instala no host; devolve a disposição anterior em termos guest. */
bool install(int sig, const GuestSigaction &g, GuestSigaction *old) {
    struct sigaction sa = {}, prev = {};
    const bool special = sig_special(g.handler);
    if (special) {
        sa.sa_handler = reinterpret_cast<void (*)(int)>(static_cast<intptr_t>(g.handler));
        sa.sa_flags = g.flags & ~kGSaSiginfo;
    } else if (g.flags & kGSaSiginfo) {
        sa.sa_sigaction = sig_tramp_info;
        sa.sa_flags = g.flags;
    } else {
        sa.sa_handler = sig_tramp;
        sa.sa_flags = g.flags;
    }
    std::memcpy(&sa.sa_mask, &g.mask, sizeof g.mask < sizeof sa.sa_mask ? sizeof g.mask : sizeof sa.sa_mask);
    const uint64_t prev_guest = g_sig_handler[sig].load(std::memory_order_acquire);
    const uint32_t prev_info = g_sig_siginfo[sig].load(std::memory_order_acquire);
    g_sig_handler[sig].store(g.handler, std::memory_order_release);
    g_sig_siginfo[sig].store((g.flags & kGSaSiginfo) ? 1u : 0u, std::memory_order_release);
    if (::sigaction(sig, &sa, &prev) != 0) {
        g_sig_handler[sig].store(prev_guest, std::memory_order_release);
        g_sig_siginfo[sig].store(prev_info, std::memory_order_release);
        return false;
    }
    if (old) {
        *old = GuestSigaction{};
        const bool prev_was_tramp = (prev.sa_flags & SA_SIGINFO) ? prev.sa_sigaction == sig_tramp_info : prev.sa_handler == sig_tramp;
        if (prev_was_tramp) {
            old->handler = prev_guest;
        } else {
            old->handler = static_cast<uint64_t>(reinterpret_cast<intptr_t>(prev.sa_handler));
        }
        std::memcpy(&old->mask, &prev.sa_mask, sizeof old->mask < sizeof prev.sa_mask ? sizeof old->mask : sizeof prev.sa_mask);
        old->flags = prev.sa_flags;
    }
    return true;
}

/* sig_t signal(int sig, sig_t handler): semântica BSD (SA_RESTART). */
void s_signal(CpuCtx *ctx) {
    const int sig = i32(a0(ctx));
    if (sig <= 0 || sig >= kMaxSig || sig == SIGKILL || sig == SIGSTOP) {
        errno = EINVAL;
        ctx->rax = ~uint64_t(0); // SIG_ERR
        ret(ctx);
        return;
    }
    GuestSigaction g{a1(ctx), 0, SA_RESTART}, old{};
    ctx->rax = install(sig, g, &old) ? old.handler : ~uint64_t(0);
    ret(ctx);
}

/* int sigaction(int sig, const struct sigaction *act, struct sigaction *oact) */
void s_sigaction(CpuCtx *ctx) {
    const int sig = i32(a0(ctx));
    if (sig <= 0 || sig >= kMaxSig) {
        errno = EINVAL;
        set_ret(ctx, -1);
        ret(ctx);
        return;
    }
    int r = 0;
    GuestSigaction old{};
    if (a1(ctx)) {
        r = install(sig, load<GuestSigaction>(a1(ctx)), &old) ? 0 : -1;
    } else {
        struct sigaction prev = {};
        r = ::sigaction(sig, nullptr, &prev);
        const uint64_t g = g_sig_handler[sig].load(std::memory_order_acquire);
        const bool tramp = (prev.sa_flags & SA_SIGINFO) ? prev.sa_sigaction == sig_tramp_info : prev.sa_handler == sig_tramp;
        old.handler = tramp ? g : static_cast<uint64_t>(reinterpret_cast<intptr_t>(prev.sa_handler));
        std::memcpy(&old.mask, &prev.sa_mask, sizeof old.mask < sizeof prev.sa_mask ? sizeof old.mask : sizeof prev.sa_mask);
        old.flags = prev.sa_flags;
    }
    if (r == 0 && a2(ctx)) store(a2(ctx), old);
    set_ret(ctx, r);
    ret(ctx);
}

/* ---- ___cxa_atexit ----------------------------------------------------------------------------- */

struct AtexitEntry {
    uint64_t fn, arg, dso;
};
std::mutex g_atexit_mu;
std::vector<AtexitEntry> g_atexit;

/* int __cxa_atexit(void (*func)(void *), void *arg, void *dso_handle) */
void s_cxa_atexit(CpuCtx *ctx) {
    {
        std::lock_guard<std::mutex> g(g_atexit_mu);
        g_atexit.push_back({a0(ctx), a1(ctx), a2(ctx)});
    }
    set_ret(ctx, 0);
    ret(ctx);
}

/* ---- dlopen / dlsym ---------------------------------------------------------------------------- */

struct DlHandle {
    uint32_t magic = 0x5CD10000u;
    std::string path;
};
DlHandle g_main_handle{0x5CD10000u, ""};
std::mutex g_dl_mu;
std::map<std::string, DlHandle *> g_dl_handles;
thread_local std::string t_dlerror;
thread_local bool t_dlerror_set = false;

std::mutex g_dlsym_handler_mu;
ScDlsymHandler g_dlsym_handler;

/* Etapa 4/6: símbolos de dlsym com tratamento específico (EAWebKit/gglibsteam_api). */
std::map<std::string, ScFn, std::less<>> g_dlsym_registry;

constexpr uint32_t kNeutralStubs = 4096;
std::array<std::atomic<bool>, kNeutralStubs> g_neutral_logged{};
std::array<std::atomic<uint64_t>, kNeutralStubs + 1> g_neutral_calls{}; // [kNeutralStubs] = transbordo
std::atomic<uint64_t> g_neutral_calls_total{0};

void neutral_stub_impl(CpuCtx *ctx, uint32_t idx) {
    g_neutral_calls[idx < kNeutralStubs ? idx : kNeutralStubs].fetch_add(1, std::memory_order_relaxed);
    g_neutral_calls_total.fetch_add(1, std::memory_order_relaxed);
    if (idx < kNeutralStubs && !g_neutral_logged[idx].exchange(true) && !globals().cfg.quiet) {
        const std::string n = globals().loader ? globals().loader->dlsym_slot_name(static_cast<int32_t>(idx)) : std::string("?");
        std::fprintf(stderr, "sc: stub neutro de dlsym chamado: '%s' (rax = 0, xmm0 = 0)\n", n.c_str());
    }
    ctx->rax = 0;
    ctx->xmm[0] = ScXmm{};
    ret(ctx);
}
template <uint32_t I>
void neutral_stub(CpuCtx *ctx) {
    neutral_stub_impl(ctx, I);
}
template <uint32_t... I>
constexpr std::array<ScFn, sizeof...(I)> make_neutral_stubs(std::integer_sequence<uint32_t, I...>) {
    return {{&neutral_stub<I>...}};
}
constexpr std::array<ScFn, kNeutralStubs> kNeutral = make_neutral_stubs(std::make_integer_sequence<uint32_t, kNeutralStubs>{});
void neutral_stub_overflow(CpuCtx *ctx) { neutral_stub_impl(ctx, kNeutralStubs); }

void set_dlerror(std::string msg) {
    t_dlerror = std::move(msg);
    t_dlerror_set = true;
}

/* void *dlopen(const char *path, int mode): nunca carrega código x86_64; caminho com '/' precisa
 * existir (como o dyld); NULL → o programa principal. */
void s_dlopen(CpuCtx *ctx) {
    const char *p = ptr<const char>(a0(ctx));
    if (!p) {
        ctx->rax = addr(&g_main_handle);
        ret(ctx);
        return;
    }
    if (std::strchr(p, '/') && ::access(p, F_OK) != 0) {
        set_dlerror(std::string("dlopen(") + p + "): image not found");
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    std::lock_guard<std::mutex> g(g_dl_mu);
    DlHandle *&h = g_dl_handles[p];
    if (!h) {
        h = new DlHandle();
        h->path = p;
        log_once(p, "dlopen(\"%s\"): handle sintético (nenhum código carregado; símbolos via dlsym)", p);
    }
    ctx->rax = addr(h);
    ret(ctx);
}

void s_dlclose(CpuCtx *ctx) {
    set_ret(ctx, 0);
    ret(ctx);
}

void s_dlerror(CpuCtx *ctx) {
    static thread_local std::string out;
    if (!t_dlerror_set) {
        ctx->rax = 0;
    } else {
        out = t_dlerror;
        t_dlerror_set = false;
        ctx->rax = addr(out.c_str());
    }
    ret(ctx);
}

/* void *dlsym(void *handle, const char *symbol) */
void s_dlsym(CpuCtx *ctx) {
    const char *sym = ptr<const char>(a1(ctx));
    if (!sym || !*sym) {
        set_dlerror("dlsym: símbolo vazio");
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    const std::string mangled = std::string("_") + sym;
    // 1. import de função homônimo (ex. dlsym(RTLD_DEFAULT, "strlen"))
    if (const uint64_t s = import_slot_by_name(mangled)) {
        ctx->rax = s;
        ret(ctx);
        return;
    }
    // 2. handler (ScDlsymHandler) / 2b. registro por símbolo (Etapa 4) / 3. shim conhecido / 4. stub neutro
    ScFn fn = nullptr;
    {
        std::lock_guard<std::mutex> g(g_dlsym_handler_mu);
        if (g_dlsym_handler) fn = g_dlsym_handler(sym);
        if (!fn) {
            auto it = g_dlsym_registry.find(std::string_view(sym));
            if (it != g_dlsym_registry.end()) fn = it->second;
        }
    }
    if (!fn) fn = sc_shims_find(mangled);
    ScLoader *l = globals().loader;
    ScRuntime *rt = globals().rt;
    if (!l || !rt) {
        set_dlerror("dlsym: runtime não registrado");
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    const uint64_t slot = l->alloc_dlsym_slot(sym);
    const int32_t idx = slot ? l->resolve_dlsym_slot(slot) : -1;
    if (idx < 0) {
        set_dlerror(std::string("dlsym(") + sym + "): slots sintéticos esgotados");
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    if (!rt->import_shim(rt->loader()->header().import_func_count + static_cast<uint32_t>(idx))) {
        if (!fn) {
            fn = static_cast<uint32_t>(idx) < kNeutralStubs ? kNeutral[static_cast<size_t>(idx)] : neutral_stub_overflow;
            // D8 (EAWebKit, gglibsteam_api…): o corte é aqui — registra de qual handle veio o símbolo.
            std::string from = "RTLD_DEFAULT";
            {
                std::lock_guard<std::mutex> g(g_dl_mu);
                for (const auto &kv : g_dl_handles)
                    if (addr(kv.second) == a0(ctx)) from = kv.first;
            }
            if (a0(ctx) == addr(&g_main_handle)) from = "(programa principal)";
            log_once((std::string("dlsym:") + sym).c_str(), "dlsym(\"%s\", \"%s\"): stub neutro registrado (D8; rax = 0)", from.c_str(),
                     sym);
        }
        rt->register_dlsym_slot(static_cast<uint32_t>(idx), fn);
    }
    ctx->rax = slot;
    ret(ctx);
}

/* int dladdr(const void *addr, Dl_info *info): Dl_info = { fname, fbase, sname, saddr } (32 B). */
void s_dladdr(CpuCtx *ctx) {
    const uint64_t a = a0(ctx);
    ScLoader *l = globals().loader;
    static std::string exe;
    static std::once_flag once;
    std::call_once(once, [] {
        if (const char *p = globals().cfg.executable_path) {
            exe = p;
        } else {
            char tmp[4096] = {};
#if defined(__APPLE__)
            uint32_t n = sizeof tmp;
            if (::_NSGetExecutablePath(tmp, &n) != 0) tmp[0] = 0;
#endif
            exe = tmp;
        }
    });
    if (!l || a < l->base_host() || a >= l->import_region_end_host()) {
        set_dlerror("dladdr: endereço fora da imagem");
        set_ret(ctx, 0);
        ret(ctx);
        return;
    }
    const uint64_t info = a1(ctx);
    store<uint64_t>(info, addr(exe.c_str()));
    store<uint64_t>(info + 8, l->base_host());
    store<uint64_t>(info + 16, 0);
    store<uint64_t>(info + 24, 0);
    set_ret(ctx, 1);
    ret(ctx);
}

/* uintptr_t _dyld_register_func_for_add_image(void (*func)(const struct mach_header *, intptr_t)) */
void s_dyld_register_add_image(CpuCtx *ctx) {
    log_once("_dyld_register_func_for_add_image",
             "_dyld_register_func_for_add_image(0x%" PRIx64 "): registrado, nunca chamado (sem imagens dinâmicas, D3)", a0(ctx));
    ret(ctx);
}

/* ---- blocks (libclosure) ----------------------------------------------------------------------- */

constexpr int32_t kBlockDeallocating = 0x0001;
constexpr int32_t kBlockRefcountMask = 0xfffe;
constexpr int32_t kBlockNeedsFree = 1 << 24;
constexpr int32_t kBlockHasCopyDispose = 1 << 25;
constexpr int32_t kBlockIsGlobal = 1 << 28;
constexpr int32_t kByrefLayoutExtended = 1 << 28;
constexpr int32_t kByrefNeedsFree = 1 << 24;
constexpr int32_t kByrefHasCopyDispose = 1 << 25;

constexpr int kFieldIsObject = 3, kFieldIsBlock = 7, kFieldIsByref = 8, kFieldIsWeak = 16, kByrefCaller = 128;

/* Block_layout: isa @0, flags @8, reserved @12, invoke @16, descriptor @24.
 * Block_descriptor: reserved @0, size @8, [copy @16, dispose @24]. */
int32_t *flags_of(uint64_t blk) { return ptr<int32_t>(blk + 8); }

void latching_incr(int32_t *where) {
    int32_t old = __atomic_load_n(where, __ATOMIC_RELAXED);
    for (;;) {
        if ((old & kBlockRefcountMask) == kBlockRefcountMask) return;
        if (__atomic_compare_exchange_n(where, &old, old + 2, false, __ATOMIC_SEQ_CST, __ATOMIC_RELAXED)) return;
    }
}
bool latching_decr_should_deallocate(int32_t *where) {
    int32_t old = __atomic_load_n(where, __ATOMIC_RELAXED);
    for (;;) {
        if ((old & kBlockRefcountMask) == kBlockRefcountMask) return false;
        if ((old & kBlockRefcountMask) == 0) return false;
        int32_t nv = old - 2;
        bool result = false;
        if ((old & (kBlockRefcountMask | kBlockDeallocating)) == 2) {
            nv = old - 1;
            result = true;
        }
        if (__atomic_compare_exchange_n(where, &old, nv, false, __ATOMIC_SEQ_CST, __ATOMIC_RELAXED)) return result;
    }
}

void call2(CpuCtx *ctx, uint64_t fn, uint64_t x, uint64_t y) {
    ctx->rdi = x;
    ctx->rsi = y;
    call_guest_sync(ctx, fn);
}

uint64_t block_copy(CpuCtx *ctx, uint64_t blk) {
    if (!blk) return 0;
    int32_t *fl = flags_of(blk);
    const int32_t f = __atomic_load_n(fl, __ATOMIC_RELAXED);
    if (f & kBlockNeedsFree) {
        latching_incr(fl);
        return blk;
    }
    if (f & kBlockIsGlobal) return blk;
    const uint64_t desc = load<uint64_t>(blk + 24);
    const uint64_t size = load<uint64_t>(desc + 8);
    const uint64_t res = sc_guest_malloc(size);
    if (!res) return 0;
    std::memmove(ptr<void>(res), ptr<const void>(blk), size);
    int32_t nf = f & ~(kBlockRefcountMask | kBlockDeallocating);
    nf |= kBlockNeedsFree | 2;
    store<int32_t>(res + 8, nf);
    store<uint64_t>(res, block_isa_malloc());
    if (f & kBlockHasCopyDispose) call2(ctx, load<uint64_t>(desc + 16), res, blk);
    return res;
}

void block_release(CpuCtx *ctx, uint64_t blk) {
    if (!blk) return;
    int32_t *fl = flags_of(blk);
    const int32_t f = __atomic_load_n(fl, __ATOMIC_RELAXED);
    if (f & kBlockIsGlobal) return;
    if (!(f & kBlockNeedsFree)) return;
    if (latching_decr_should_deallocate(fl)) {
        if (f & kBlockHasCopyDispose) {
            ctx->rdi = blk;
            call_guest_sync(ctx, load<uint64_t>(load<uint64_t>(blk + 24) + 24));
        }
        sc_guest_free(blk);
    }
}

/* Block_byref: isa @0, forwarding @8, flags @16, size @20, [keep @24, destroy @32, [layout @40]]. */
uint64_t byref_copy(CpuCtx *ctx, uint64_t src) {
    const uint64_t fwd = load<uint64_t>(src + 8);
    int32_t *ffl = ptr<int32_t>(fwd + 16);
    const int32_t fflags = __atomic_load_n(ffl, __ATOMIC_RELAXED);
    if ((fflags & kBlockRefcountMask) == 0) {
        const int32_t sflags = load<int32_t>(src + 16);
        const uint32_t size = load<uint32_t>(src + 20);
        const uint64_t copy = sc_guest_malloc(size);
        if (!copy) fatal(ctx, "_Block_byref_copy: malloc(%u) falhou", size);
        store<uint64_t>(copy, 0);
        store<int32_t>(copy + 16, sflags | kByrefNeedsFree | 4);
        store<uint64_t>(copy + 8, copy);
        store<uint64_t>(src + 8, copy);
        store<uint32_t>(copy + 20, size);
        if (sflags & kByrefHasCopyDispose) {
            store<uint64_t>(copy + 24, load<uint64_t>(src + 24));
            store<uint64_t>(copy + 32, load<uint64_t>(src + 32));
            if (sflags & kByrefLayoutExtended) store<uint64_t>(copy + 40, load<uint64_t>(src + 40));
            call2(ctx, load<uint64_t>(src + 24), copy, src);
        } else if (size > 24) {
            std::memmove(ptr<void>(copy + 24), ptr<const void>(src + 24), size - 24);
        }
    } else if ((fflags & kByrefNeedsFree) == kByrefNeedsFree) {
        latching_incr(ffl);
    }
    return load<uint64_t>(src + 8);
}

void byref_release(CpuCtx *ctx, uint64_t arg) {
    const uint64_t b = load<uint64_t>(arg + 8);
    int32_t *fl = ptr<int32_t>(b + 16);
    const int32_t f = __atomic_load_n(fl, __ATOMIC_RELAXED);
    if (!(f & kByrefNeedsFree)) return;
    if ((f & kBlockRefcountMask) == 0) fatal(ctx, "_Block_byref_release: refcount 0 em 0x%" PRIx64, b);
    if (latching_decr_should_deallocate(fl)) {
        if (f & kByrefHasCopyDispose) {
            ctx->rdi = b;
            call_guest_sync(ctx, load<uint64_t>(b + 32));
        }
        sc_guest_free(b);
    }
}

/* void *_Block_copy(const void *block) */
void s_block_copy(CpuCtx *ctx) {
    const uint64_t rsp = ctx->rsp;
    const uint64_t r = block_copy(ctx, a0(ctx));
    ctx->rsp = rsp;
    ctx->rax = r;
    ret(ctx);
}
/* void _Block_release(const void *block) */
void s_block_release(CpuCtx *ctx) {
    const uint64_t rsp = ctx->rsp;
    block_release(ctx, a0(ctx));
    ctx->rsp = rsp;
    ret(ctx);
}
/* void _Block_object_assign(void *destAddr, const void *object, const int flags) */
void s_block_object_assign(CpuCtx *ctx) {
    const uint64_t dest = a0(ctx), obj = a1(ctx);
    const int flags = i32(a2(ctx));
    const uint64_t rsp = ctx->rsp;
    switch (flags & (kFieldIsObject | kFieldIsBlock | kFieldIsByref | kFieldIsWeak | kByrefCaller)) {
    case kFieldIsObject:
        log_once("_Block_object_assign/object", "_Block_object_assign: objeto ObjC capturado (retain no-op, D8)");
        store<uint64_t>(dest, obj);
        break;
    case kFieldIsBlock: store<uint64_t>(dest, block_copy(ctx, obj)); break;
    case kFieldIsByref | kFieldIsWeak:
    case kFieldIsByref: store<uint64_t>(dest, byref_copy(ctx, obj)); break;
    default: store<uint64_t>(dest, obj); break; // BLOCK_BYREF_CALLER | …
    }
    ctx->rsp = rsp;
    ret(ctx);
}
/* void _Block_object_dispose(const void *object, const int flags) */
void s_block_object_dispose(CpuCtx *ctx) {
    const uint64_t obj = a0(ctx);
    const int flags = i32(a1(ctx));
    const uint64_t rsp = ctx->rsp;
    switch (flags & (kFieldIsObject | kFieldIsBlock | kFieldIsByref | kFieldIsWeak | kByrefCaller)) {
    case kFieldIsByref | kFieldIsWeak:
    case kFieldIsByref: byref_release(ctx, obj); break;
    case kFieldIsBlock: block_release(ctx, obj); break;
    default: break; // objeto (release no-op) e BLOCK_BYREF_CALLER
    }
    ctx->rsp = rsp;
    ret(ctx);
}

constexpr Entry kTable[] = {
    SC_SHIM("_qsort", s_qsort),
    SC_SHIM("_bsearch", s_bsearch),
    SC_SHIM("_hash_create", s_hash_create),
    SC_SHIM("_hash_search", s_hash_search),
    SC_SHIM("_signal", s_signal),
    SC_SHIM("_sigaction", s_sigaction),
    SC_SHIM("___cxa_atexit", s_cxa_atexit),
    SC_SHIM("_dlopen", s_dlopen),
    SC_SHIM("_dlclose", s_dlclose),
    SC_SHIM("_dlerror", s_dlerror),
    SC_SHIM("_dlsym", s_dlsym),
    SC_SHIM("_dladdr", s_dladdr),
    SC_SHIM("__dyld_register_func_for_add_image", s_dyld_register_add_image),
    SC_SHIM("__Block_copy", s_block_copy),
    SC_SHIM("__Block_release", s_block_release),
    SC_SHIM("__Block_object_assign", s_block_object_assign),
    SC_SHIM("__Block_object_dispose", s_block_object_dispose),
};

} // namespace

std::span<const Entry> table_callbacks() { return kTable; }

} // namespace sc_shim

using namespace sc_shim;

void sc_shims_set_dlsym_handler(ScDlsymHandler handler) {
    std::lock_guard<std::mutex> g(g_dlsym_handler_mu);
    g_dlsym_handler = std::move(handler);
}

void sc_shims_dlsym_register(std::string_view symbol, ScFn fn) {
    std::lock_guard<std::mutex> g(g_dlsym_handler_mu);
    if (fn) g_dlsym_registry[std::string(symbol)] = fn;
    else if (auto it = g_dlsym_registry.find(symbol); it != g_dlsym_registry.end()) g_dlsym_registry.erase(it);
}

uint64_t sc_shims_dlsym_neutral_calls(std::string_view symbol) {
    ScLoader *l = globals().loader;
    if (!l) return 0;
    const uint32_t n = l->dlsym_slots_used();
    for (uint32_t i = 0; i < n; ++i)
        if (l->dlsym_slot_name(static_cast<int32_t>(i)) == symbol)
            return g_neutral_calls[i < kNeutralStubs ? i : kNeutralStubs].load(std::memory_order_relaxed);
    return 0;
}

uint64_t sc_shims_dlsym_neutral_calls_total() { return g_neutral_calls_total.load(std::memory_order_relaxed); }

void sc_shims_run_atexit(CpuCtx *ctx) {
    for (;;) {
        AtexitEntry e;
        {
            std::lock_guard<std::mutex> g(g_atexit_mu);
            if (g_atexit.empty()) return;
            e = g_atexit.back();
            g_atexit.pop_back();
        }
        const uint64_t rsp = ctx->rsp;
        ctx->rdi = e.arg;
        call_guest_sync(ctx, e.fn);
        ctx->rsp = rsp;
    }
}
