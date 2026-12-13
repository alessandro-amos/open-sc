// sc_runtime.cpp — pilha virtual (D6), tabela de shims e dispatch D4 (ver sc_runtime.h).
#include "sc_runtime.h"

#include <sys/mman.h>

#include <algorithm>
#include <cerrno>
#include <cinttypes>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "sc_loader.h"

ScDispatchState g_sc_dispatch;

namespace {

constexpr uint64_t kPage = 0x4000;

__attribute__((format(printf, 1, 2))) std::string fmt(const char *f, ...) {
    char buf[512];
    va_list ap;
    va_start(ap, f);
    std::vsnprintf(buf, sizeof buf, f, ap);
    va_end(ap);
    return buf;
}

bool set_err(std::string *error, std::string msg) {
    if (error) *error = std::move(msg);
    return false;
}

}  // namespace

// ---- ScVirtualStack ----------------------------------------------------------------------------

std::unique_ptr<ScVirtualStack> ScVirtualStack::create(size_t size, uint64_t mmap_hint, std::string *error) {
    if (size == 0 || size % kPage) {
        set_err(error, fmt("ScVirtualStack: tamanho %zu não é múltiplo positivo de 16 KB", size));
        return nullptr;
    }
    if (mmap_hint % kPage) {
        set_err(error, fmt("ScVirtualStack: mmap_hint 0x%" PRIx64 " não é múltiplo de 16 KB", mmap_hint));
        return nullptr;
    }
    const size_t total = size + kGuardSize;
    void *p = ::mmap(reinterpret_cast<void *>(mmap_hint), total, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (p == MAP_FAILED) {
        set_err(error, fmt("ScVirtualStack: mmap(%zu B): %s", total, std::strerror(errno)));
        return nullptr;
    }
    if (mmap_hint && reinterpret_cast<uint64_t>(p) != mmap_hint) {
        ::munmap(p, total);
        set_err(error, fmt("ScVirtualStack: SO não honrou mmap_hint 0x%" PRIx64 " (devolveu %p) — rodada abortada (D9)",
                           mmap_hint, p));
        return nullptr;
    }
    if (::mprotect(p, kGuardSize, PROT_NONE) != 0) {
        const int e = errno;
        ::munmap(p, total);
        set_err(error, fmt("ScVirtualStack: mprotect(guard): %s", std::strerror(e)));
        return nullptr;
    }
    std::unique_ptr<ScVirtualStack> s(new ScVirtualStack());
    s->map_base_ = reinterpret_cast<uint64_t>(p);
    s->size_ = size;
    if (error) error->clear();
    return s;
}

ScVirtualStack::~ScVirtualStack() {
    if (map_base_) ::munmap(reinterpret_cast<void *>(map_base_), size_ + kGuardSize);
}

// ---- ScRuntime ---------------------------------------------------------------------------------

std::unique_ptr<ScRuntime> ScRuntime::create(ScLoader *loader, const ScDispatchTables &tables, std::string *error) {
    if (!loader) {
        set_err(error, "ScRuntime: loader nulo");
        return nullptr;
    }
    if (std::string e = loader->check_dispatch_tables(tables); !e.empty()) {
        set_err(error, "ScRuntime: tabelas de dispatch não batem com fixups.bin: " + e);
        return nullptr;
    }
    const ScfxHeader &h = loader->header();
    std::unique_ptr<ScRuntime> rt(new ScRuntime());
    rt->loader_ = loader;
    rt->tables_ = tables;
    rt->func_slots_ = h.import_func_count;
    rt->shims_.assign(size_t(h.import_func_count) + h.import_dlsym_slots, nullptr);
    rt->slot_import_id_.assign(h.import_func_count, -1);
    const uint64_t region = loader->import_region_host();
    for (uint32_t id = 0; id < loader->import_count(); ++id) {
        if (loader->import_is_data(id)) continue;
        const uint64_t slot = (loader->import_slot_host(id) - region) / h.import_slot_size;
        if (slot >= h.import_func_count || rt->slot_import_id_[slot] != -1) {
            set_err(error, fmt("ScRuntime: import %u com slot %" PRIu64 " inválido/duplicado", id, slot));
            return nullptr;
        }
        rt->slot_import_id_[slot] = static_cast<int32_t>(id);
    }
    if (error) error->clear();
    return rt;
}

ScRuntime::~ScRuntime() {
    if (installed()) g_sc_dispatch = ScDispatchState{};
}

void ScRuntime::install() {
    ScDispatchState d;
    d.text_lo = loader_->text_base_host();
    d.text_hi = loader_->text_end_host();
    d.import_lo = loader_->import_region_host();
    d.import_hi = d.import_lo + uint64_t(shims_.size()) * loader_->header().import_slot_size;
    d.base_host = loader_->base_host();
    d.slide = loader_->slide();
    d.text_table = tables_.text_table;
    d.text_table_len = tables_.text_table_len;
    d.unaligned = tables_.unaligned;
    d.unaligned_count = tables_.unaligned_count;
    d.import_slots = static_cast<uint32_t>(shims_.size());
    d.import_shims = shims_.data();
    d.runtime = this;
    g_sc_dispatch = d;
}

bool ScRuntime::register_import(uint32_t import_id, ScFn fn, std::string *error) {
    if (!fn) return set_err(error, fmt("register_import(%u): shim nulo", import_id));
    if (import_id >= loader_->import_count()) return set_err(error, fmt("register_import: id %u inexistente", import_id));
    if (loader_->import_is_data(import_id))
        return set_err(error, fmt("register_import: '%.*s' é import de dado", int(loader_->import_name(import_id).size()),
                                  loader_->import_name(import_id).data()));
    const int64_t slot = import_slot_of(loader_->import_slot_host(import_id));
    if (slot < 0 || slot >= int64_t(func_slots_)) return set_err(error, fmt("register_import: id %u sem slot", import_id));
    shims_[size_t(slot)] = fn;
    return true;
}

bool ScRuntime::register_import(std::string_view name, ScFn fn, std::string *error) {
    for (uint32_t id = 0; id < loader_->import_count(); ++id)
        if (loader_->import_name(id) == name) return register_import(id, fn, error);
    return set_err(error, fmt("register_import: import '%.*s' não existe", int(name.size()), name.data()));
}

bool ScRuntime::register_dlsym_slot(uint32_t dlsym_index, ScFn fn, std::string *error) {
    if (!fn) return set_err(error, "register_dlsym_slot: shim nulo");
    if (size_t(func_slots_) + dlsym_index >= shims_.size())
        return set_err(error, fmt("register_dlsym_slot: índice %u >= %zu slots de dlsym", dlsym_index, shims_.size() - func_slots_));
    shims_[size_t(func_slots_) + dlsym_index] = fn;
    return true;
}

int64_t ScRuntime::import_slot_of(uint64_t host_addr) const {
    const uint64_t lo = loader_->import_region_host();
    const uint64_t ss = loader_->header().import_slot_size;
    if (host_addr < lo) return -1;
    const uint64_t rel = host_addr - lo;
    if (rel % ss || rel / ss >= shims_.size()) return -1;
    return int64_t(rel / ss);
}

std::string ScRuntime::import_slot_name(uint32_t slot) const {
    if (slot < func_slots_) {
        const int32_t id = slot_import_id_[slot];
        return id < 0 ? std::string("?") : std::string(loader_->import_name(uint32_t(id)));
    }
    if (slot < shims_.size()) {
        std::string n = loader_->dlsym_slot_name(int32_t(slot - func_slots_));
        return n.empty() ? fmt("dlsym#%u (não alocado)", slot - func_slots_) : "dlsym:" + n;
    }
    return "?";
}

// ---- dispatch ----------------------------------------------------------------------------------

extern "C" [[noreturn]] void sc_dispatch_fail(CpuCtx *ctx, uint64_t addr, const char *why) {
    const ScDispatchState &d = g_sc_dispatch;
    std::fprintf(stderr, "sc: dispatch falhou: %s\n", why ? why : "?");
    if (d.runtime) {
        const uint64_t guest = addr - d.slide;
        std::fprintf(stderr, "    endereço host=0x%" PRIx64 " guest=0x%" PRIx64, addr, guest);
        if (addr >= d.base_host && addr < d.import_hi)
            std::fprintf(stderr, " image_offset=0x%" PRIx64, addr - d.base_host);
        if (addr >= d.text_lo && addr < d.text_hi) std::fprintf(stderr, " text_offset=0x%" PRIx64, addr - d.text_lo);
        std::fprintf(stderr, "\n");
    } else {
        std::fprintf(stderr, "    endereço=0x%" PRIx64 " (nenhum ScRuntime instalado)\n", addr);
    }
    if (ctx) {
        std::fprintf(stderr, "    chamador: ctx->rip=0x%" PRIx64 " (guest 0x%" PRIx64 ") rsp=0x%" PRIx64 " rdi=0x%" PRIx64 "\n",
                     ctx->rip, ctx->rip - d.slide, ctx->rsp, ctx->rdi);
    }
    std::fflush(stderr);
    std::abort();
}

extern "C" ScFn sc_dispatch_slow(CpuCtx *ctx, uint64_t addr) {
    const ScDispatchState &d = g_sc_dispatch;
    if (!d.runtime) sc_dispatch_fail(ctx, addr, "ScRuntime não instalado");

    // 1. faixa de imports
    if (addr >= d.import_lo && addr < d.import_hi) {
        const uint64_t rel = addr - d.import_lo;
        if (rel & 0xF) sc_dispatch_fail(ctx, addr, "endereço no meio de um slot da faixa de imports");
        const uint32_t slot = static_cast<uint32_t>(rel >> 4);
        if (const ScFn f = d.import_shims[slot]) return f;
        const std::string name = d.runtime->import_slot_name(slot);
        const std::string why = fmt("import '%s' (slot %u) sem shim registrado", name.c_str(), slot);
        sc_dispatch_fail(ctx, addr, why.c_str());
    }

    // 2./3. __text
    if (addr >= d.text_lo && addr < d.text_hi) {
        if ((addr & 0xF) == 0) {
            const uint64_t i = (addr - d.text_lo) >> 4;
            if (i < d.text_table_len && d.text_table[i]) return d.text_table[i];
            sc_dispatch_fail(ctx, addr, "entrada vazia na tabela direta de __text (não é início de função)");
        }
        const uint64_t off = addr - d.base_host;
        const ScUnalignedEntry *end = d.unaligned + d.unaligned_count;
        const ScUnalignedEntry *it =
            std::lower_bound(d.unaligned, end, off, [](const ScUnalignedEntry &e, uint64_t o) { return e.image_offset < o; });
        if (it != end && it->image_offset == off && it->fn) return it->fn;
        sc_dispatch_fail(ctx, addr, "endereço desalinhado em __text que não é um dos inícios desalinhados conhecidos");
    }

    // 4.
    sc_dispatch_fail(ctx, addr, "endereço fora de __text e da faixa de imports");
}

// ---- armadilhas do código levantado -------------------------------------------------------------

namespace {
[[noreturn]] void trap(CpuCtx *ctx, const char *what, uint64_t guest, const char *extra) {
    std::fprintf(stderr, "sc: %s em guest 0x%" PRIx64 "%s%s\n", what, guest, extra ? ": " : "", extra ? extra : "");
    if (ctx) {
        std::fprintf(stderr,
                     "    rax=0x%" PRIx64 " rcx=0x%" PRIx64 " rdx=0x%" PRIx64 " rsp=0x%" PRIx64 " rbp=0x%" PRIx64
                     " rdi=0x%" PRIx64 " rsi=0x%" PRIx64 "\n",
                     ctx->rax, ctx->rcx, ctx->rdx, ctx->rsp, ctx->rbp, ctx->rdi, ctx->rsi);
    }
    std::fflush(stderr);
    std::abort();
}
} // namespace

extern "C" [[noreturn]] void sc_trap_invalid_switch(CpuCtx *ctx, uint64_t guest_site, uint64_t value) {
    const std::string v = fmt("valor 0x%" PRIx64 " fora da jump table", value);
    trap(ctx, "switch inválido (jump table)", guest_site, v.c_str());
}
extern "C" [[noreturn]] void sc_trap_ud2(CpuCtx *ctx, uint64_t guest_addr) { trap(ctx, "ud2", guest_addr, nullptr); }
extern "C" [[noreturn]] void sc_trap_int3(CpuCtx *ctx, uint64_t guest_addr) { trap(ctx, "int3", guest_addr, nullptr); }
extern "C" [[noreturn]] void sc_trap_noreturn(CpuCtx *ctx, uint64_t guest_call_site) {
    trap(ctx, "chamada a função noreturn voltou", guest_call_site, nullptr);
}
extern "C" [[noreturn]] void sc_trap_divide(CpuCtx *ctx, uint64_t guest_addr) {
    trap(ctx, "#DE (divisão por zero ou quociente fora da faixa)", guest_addr, nullptr);
}
extern "C" [[noreturn]] void sc_trap_unsupported(CpuCtx *ctx, uint64_t guest_addr, const char *insn) {
    trap(ctx, "instrução não suportada pelo lifter", guest_addr, insn);
}
