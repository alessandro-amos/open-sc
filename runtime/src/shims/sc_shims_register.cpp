// sc_shims_register.cpp — estado global, utilidades comuns e registro da tabela de shims no
// ScRuntime (sc_register_core_shims). A tabela é a união das tabelas temáticas; um nome repetido
// entre tabelas é erro de programação (detectado aqui).
#include <cinttypes>
#include <cstdarg>
#include <map>
#include <memory>
#include <mutex>
#include <set>

#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_setjmp.h"
#include "sc_shims_common.h"

namespace sc_shim {

Globals &globals() {
    static Globals g;
    return g;
}

ThreadBinding &thread_binding() {
    static thread_local ThreadBinding b;
    return b;
}

void fatal(CpuCtx *ctx, const char *fmt, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    std::fprintf(stderr, "sc: shim: %s\n", buf);
    if (ctx) {
        std::fprintf(stderr,
                     "    rax=0x%" PRIx64 " rdi=0x%" PRIx64 " rsi=0x%" PRIx64 " rdx=0x%" PRIx64 " rcx=0x%" PRIx64 " rsp=0x%" PRIx64
                     " mxcsr=0x%x\n",
                     ctx->rax, ctx->rdi, ctx->rsi, ctx->rdx, ctx->rcx, ctx->rsp, ctx->mxcsr);
    }
    std::fflush(nullptr);
    std::abort();
}

void log_once(const char *key, const char *fmt, ...) {
    if (globals().cfg.quiet) return;
    static std::mutex mu;
    static std::set<std::string> seen;
    {
        std::lock_guard<std::mutex> g(mu);
        if (!seen.insert(key).second) return;
    }
    char buf[512];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(buf, sizeof buf, fmt, ap);
    va_end(ap);
    std::fprintf(stderr, "sc: %s\n", buf);
}

void call_guest_sync(CpuCtx *ctx, uint64_t fn) {
    const uint64_t rsp = ctx->rsp;
    sc_call_guest(ctx, fn);
    ctx->rsp = rsp;
}

namespace {
thread_local CpuCtx *t_async_top = nullptr;
thread_local std::unique_ptr<ScVirtualStack> t_async_stack;
constexpr uint64_t kRedZoneGap = 512; // > 128 B de red zone do SysV + folga
} // namespace

AsyncCallCtx::AsyncCallCtx() {
    const ThreadBinding &b = thread_binding();
    const CpuCtx *base = t_async_top ? t_async_top : b.ctx;
    if (base) {
        ctx = *base;
        ctx.rsp = (base->rsp - kRedZoneGap) & ~uint64_t(15);
    } else {
        if (!t_async_stack) {
            std::string err;
            t_async_stack = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
            if (!t_async_stack) fatal(nullptr, "callback assíncrono: pilha guest: %s", err.c_str());
        }
        ctx = CpuCtx{};
        if (ScLoader *l = globals().loader) ctx.image_base_host = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(l->base_host()));
        ctx.rsp = t_async_stack->top();
    }
    prev_ = t_async_top;
    t_async_top = &ctx;
}

AsyncCallCtx::~AsyncCallCtx() { t_async_top = prev_; }

uint64_t import_slot_by_name(std::string_view name) {
    ScLoader *l = globals().loader;
    if (!l) return 0;
    for (uint32_t id = 0; id < l->import_count(); ++id)
        if (!l->import_is_data(id) && l->import_name(id) == name) return l->import_slot_host(id);
    return 0;
}

std::string_view import_name_at(uint64_t host_addr) {
    ScLoader *l = globals().loader;
    if (!l) return {};
    const int32_t id = l->resolve_import_slot(host_addr);
    return id < 0 ? std::string_view{} : l->import_name(static_cast<uint32_t>(id));
}

uint64_t synth_slot(const char *name, ScFn fn) {
    ScLoader *l = globals().loader;
    ScRuntime *rt = globals().rt;
    if (!l || !rt) return 0;
    const uint64_t s = l->alloc_dlsym_slot(name);
    const int32_t idx = s ? l->resolve_dlsym_slot(s) : -1;
    if (idx < 0 || !rt->register_dlsym_slot(static_cast<uint32_t>(idx), fn)) return 0;
    return s;
}

namespace {

/* dyld_stub_binder: os binds são aplicados de imediato pelo loader (D3); nunca é chamado. */
void s_dyld_stub_binder(CpuCtx *ctx) { fatal(ctx, "dyld_stub_binder chamado: binds lazy já aplicados pelo loader (D3)"); }

constexpr Entry kMisc[] = {
    SC_SHIM("dyld_stub_binder", s_dyld_stub_binder),
    SC_SHIM("_longjmp", sc_shim_longjmp),
    SC_SHIM("_siglongjmp", sc_shim_longjmp),
    SC_SHIM("_setjmp", sc_shim_setjmp),
    SC_SHIM("_sigsetjmp", sc_shim_setjmp),
};

struct Table {
    std::map<std::string, ScFn, std::less<>> by_name;
    std::string error;
};

const Table &table() {
    static const Table t = [] {
        Table r;
        const std::span<const Entry> parts[] = {table_mem_str(), table_math_fp(), table_variadic(), table_io_os(),
                                                table_callbacks(), table_mach(), table_threads(), table_det(),
                                                table_cxx(), table_misc()};
        for (const auto &part : parts)
            for (const Entry &e : part)
                if (!r.by_name.emplace(e.name, e.fn).second && r.error.empty())
                    r.error = std::string("shim duplicado entre tabelas: ") + e.name;
        return r;
    }();
    return t;
}

} // namespace

std::span<const Entry> table_misc() { return kMisc; }

} // namespace sc_shim

using namespace sc_shim;

bool sc_shims_init(const ScShimConfig &cfg, std::string *err) {
    static std::mutex mu;
    std::lock_guard<std::mutex> g(mu);
    Globals &G = globals();
    if (G.initialized) {
        const ScShimConfig &c = G.cfg;
        const bool same = c.deterministic == cfg.deterministic && c.arena_hint == cfg.arena_hint && c.arena_size == cfg.arena_size &&
                          c.initial_clock_ns == cfg.initial_clock_ns && c.clock_step_ns == cfg.clock_step_ns &&
                          c.rng_seed == cfg.rng_seed && c.cpu_count == cfg.cpu_count && c.memsize == cfg.memsize;
        if (!same) {
            if (err) *err = "sc_shims_init: estado dos shims já inicializado com outra configuração";
            return false;
        }
        return true;
    }
    G.cfg = cfg;
    if (cfg.executable_path) {
        G.executable_path = cfg.executable_path;
        G.cfg.executable_path = G.executable_path.c_str();
    }
    if (!det_init(G.cfg, err)) return false;
    if (!table().error.empty()) {
        if (err) *err = table().error;
        return false;
    }
    G.initialized = true;
    return true;
}

bool sc_register_core_shims(ScRuntime &rt, const ScShimConfig &cfg, std::string *err) {
    if (!sc_shims_init(cfg, err)) return false;
    Globals &G = globals();
    G.rt = &rt;
    G.loader = rt.loader();
    ScLoader *l = rt.loader();
    const Table &t = table();
    for (uint32_t id = 0; id < l->import_count(); ++id) {
        if (l->import_is_data(id)) continue;
        auto it = t.by_name.find(l->import_name(id));
        if (it == t.by_name.end()) continue;
        if (!rt.register_import(id, it->second, err)) return false;
    }
    if (!sc_register_eh_setjmp_shims(rt, err)) return false;
    if (!cxx_fill_vtables(err)) return false;
    if (err) err->clear();
    return true;
}

ScFn sc_shims_find(std::string_view import_name) {
    const Table &t = table();
    auto it = t.by_name.find(import_name);
    return it == t.by_name.end() ? nullptr : it->second;
}

size_t sc_shims_table_size() { return table().by_name.size(); }

void sc_shims_bind_thread(CpuCtx *ctx, const ScVirtualStack *stack) {
    ThreadBinding &b = thread_binding();
    b.ctx = ctx;
    b.stack_top = stack ? stack->top() : 0;
    b.stack_size = stack ? stack->size() : 0;
}

CpuCtx *sc_shims_thread_ctx() { return thread_binding().ctx; }
