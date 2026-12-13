// sc_eh.cpp — ABI C++ guest sobre exceções C++ nativas do host (D7). Ver sc_eh.h.
#include "sc_eh.h"

#include <atomic>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>

#include "sc_runtime.h"

namespace {

std::atomic<uint64_t> g_guest_new{0};
std::atomic<uint64_t> g_guest_delete{0};

thread_local ScGuestException *t_caught_top = nullptr;
thread_local uint32_t t_caught_depth = 0;

[[noreturn]] void eh_fatal(CpuCtx *ctx, const char *what, uint64_t value) {
    std::fprintf(stderr, "sc: exceção guest (D7): %s (0x%" PRIx64 ")\n", what, value);
    if (ctx) {
        std::fprintf(stderr, "    rax=0x%" PRIx64 " rdx=0x%" PRIx64 " rdi=0x%" PRIx64 " rsi=0x%" PRIx64 " rsp=0x%" PRIx64 "\n",
                     ctx->rax, ctx->rdx, ctx->rdi, ctx->rsi, ctx->rsp);
    }
    std::fflush(stderr);
    std::abort();
}

ScGuestException *header_of(CpuCtx *ctx, uint64_t obj, const char *who) {
    if (obj == 0 || (obj & 15) != 0) eh_fatal(ctx, who, obj);
    auto *ex = reinterpret_cast<ScGuestException *>(static_cast<uintptr_t>(obj - kScEhHeaderSize));
    if (ex->magic != kScEhMagic || ex->obj != obj) eh_fatal(ctx, who, obj);
    return ex;
}

/* Chama operator new/delete guest preservando nada além do que a ABI exige: o shim é, para o
 * guest, a própria chamada a ___cxa_*, que pode destruir registradores caller-saved. */
uint64_t guest_new(CpuCtx *ctx, uint64_t fn, uint64_t size) {
    ctx->rdi = size;
    sc_call_guest(ctx, fn);
    return ctx->rax;
}

void guest_delete(CpuCtx *ctx, uint64_t fn, uint64_t p) {
    ctx->rdi = p;
    sc_call_guest(ctx, fn);
}

void destroy(CpuCtx *ctx, ScGuestException *ex) {
    if (ex->dtor) {
        ctx->rdi = ex->obj;
        sc_call_guest(ctx, ex->dtor);
    }
    sc_cxa_free_exception(ctx, ex->obj);
}

} // namespace

void sc_eh_set_guest_allocator(uint64_t operator_new_host, uint64_t operator_delete_host) {
    g_guest_new.store(operator_new_host, std::memory_order_relaxed);
    g_guest_delete.store(operator_delete_host, std::memory_order_relaxed);
}

uint64_t sc_cxa_allocate_exception(CpuCtx *ctx, uint64_t size) {
    // [folga de alinhamento | cabeçalho de 64 B | objeto], objeto alinhado a 16 B (Itanium ABI).
    const uint64_t total = size + kScEhHeaderSize + 16;
    if (total < size) eh_fatal(ctx, "___cxa_allocate_exception: tamanho absurdo", size);
    const uint64_t fn_new = g_guest_new.load(std::memory_order_relaxed);
    uint64_t base;
    uint32_t kind;
    if (fn_new != 0 && ctx != nullptr) {
        base = guest_new(ctx, fn_new, total);
        kind = kScEhAllocGuest;
    } else {
        base = static_cast<uint64_t>(reinterpret_cast<uintptr_t>(std::calloc(1, total)));
        kind = kScEhAllocHost;
    }
    if (base == 0) {
        std::fprintf(stderr, "sc: ___cxa_allocate_exception(%" PRIu64 "): sem memória\n", size);
        std::terminate();
    }
    const uint64_t obj = (base + kScEhHeaderSize + 15) & ~uint64_t(15);
    std::memset(reinterpret_cast<void *>(static_cast<uintptr_t>(obj - kScEhHeaderSize)), 0,
                static_cast<size_t>(kScEhHeaderSize + size));
    auto *ex = reinterpret_cast<ScGuestException *>(static_cast<uintptr_t>(obj - kScEhHeaderSize));
    ex->obj = obj;
    ex->alloc_base = base;
    ex->alloc_kind = kind;
    ex->magic = kScEhMagic;
    return obj;
}

void sc_cxa_free_exception(CpuCtx *ctx, uint64_t obj) {
    ScGuestException *ex = header_of(ctx, obj, "___cxa_free_exception: objeto inválido");
    const uint64_t base = ex->alloc_base;
    const uint32_t kind = ex->alloc_kind;
    ex->magic = 0;
    if (kind == kScEhAllocGuest) {
        const uint64_t fn_delete = g_guest_delete.load(std::memory_order_relaxed);
        if (fn_delete == 0 || ctx == nullptr) eh_fatal(ctx, "___cxa_free_exception: operator delete guest ausente", obj);
        guest_delete(ctx, fn_delete, base);
    } else {
        std::free(reinterpret_cast<void *>(static_cast<uintptr_t>(base)));
    }
}

void sc_cxa_throw(CpuCtx *ctx, uint64_t obj, uint64_t type_info, uint64_t dtor) {
    ScGuestException *ex = header_of(ctx, obj, "___cxa_throw: objeto não veio de ___cxa_allocate_exception");
    ex->type_info = type_info;
    ex->dtor = dtor;
    ex->catch_count = 0;
    ex->rethrown = 0;
    ex->next_caught = nullptr;
    throw ScGuestExceptionHandle{ex};
}

ScGuestException *sc_eh_from_control(CpuCtx *ctx, uint64_t control_ptr, const char *who) {
    if (control_ptr == 0 || (control_ptr & 15) != 0) eh_fatal(ctx, who, control_ptr);
    auto *ex = reinterpret_cast<ScGuestException *>(static_cast<uintptr_t>(control_ptr));
    if (ex->magic != kScEhMagic || ex->obj != control_ptr + kScEhHeaderSize) eh_fatal(ctx, who, control_ptr);
    return ex;
}

uint64_t sc_cxa_begin_catch(CpuCtx *ctx, uint64_t control_ptr) {
    ScGuestException *ex = sc_eh_from_control(ctx, control_ptr, "___cxa_begin_catch: ponteiro de controle inválido");
    ex->rethrown = 0;
    ++ex->catch_count;
    if (t_caught_top != ex) {
        ex->next_caught = t_caught_top;
        t_caught_top = ex;
        ++t_caught_depth;
    }
    return ex->obj;
}

void sc_cxa_end_catch(CpuCtx *ctx) {
    ScGuestException *ex = t_caught_top;
    if (!ex) eh_fatal(ctx, "___cxa_end_catch sem exceção capturada", 0);
    if (ex->catch_count == 0) eh_fatal(ctx, "___cxa_end_catch: catch_count já é 0", ex->obj);
    if (--ex->catch_count != 0) return;
    t_caught_top = ex->next_caught;
    --t_caught_depth;
    ex->next_caught = nullptr;
    // Relançada por ___cxa_rethrow: continua em voo; quem destrói é o end_catch do próximo catch.
    if (ex->rethrown) return;
    destroy(ctx, ex);
}

void sc_cxa_rethrow(CpuCtx *ctx) {
    ScGuestException *ex = t_caught_top;
    if (!ex) {
        std::fprintf(stderr, "sc: ___cxa_rethrow sem exceção capturada → std::terminate\n");
        (void)ctx;
        std::terminate();
    }
    ex->rethrown = 1;
    throw ScGuestExceptionHandle{ex};
}

void sc_unwind_resume(CpuCtx *ctx, uint64_t control_ptr) {
    ScGuestException *ex = sc_eh_from_control(ctx, control_ptr, "_Unwind_Resume: ponteiro de controle inválido");
    throw ScGuestExceptionHandle{ex};
}

void sc_cxa_call_unexpected(CpuCtx *ctx, uint64_t control_ptr) {
    ScGuestException *ex = sc_eh_from_control(ctx, control_ptr, "___cxa_call_unexpected: ponteiro de controle inválido");
    const uint64_t slide = g_sc_dispatch.slide;
    std::fprintf(stderr,
                 "sc: exceção guest violou uma especificação de exceção (throw(...)) → ___cxa_call_unexpected → "
                 "std::terminate\n    objeto=0x%" PRIx64 " type_info=0x%" PRIx64 " (guest 0x%" PRIx64 ") dtor=0x%" PRIx64 "\n",
                 ex->obj, ex->type_info, ex->type_info ? ex->type_info - slide : 0, ex->dtor);
    std::fflush(stderr);
    std::terminate();
}

uint64_t sc_cxa_get_exception_ptr(CpuCtx *ctx, uint64_t control_ptr) {
    return sc_eh_from_control(ctx, control_ptr, "___cxa_get_exception_ptr: ponteiro de controle inválido")->obj;
}

uint64_t sc_cxa_current_exception_type() { return t_caught_top ? t_caught_top->type_info : 0; }

ScGuestException *sc_eh_caught_top() { return t_caught_top; }
uint32_t sc_eh_caught_depth() { return t_caught_depth; }

// ---- shims ---------------------------------------------------------------------------------------

extern "C" void sc_shim_cxa_allocate_exception(CpuCtx *ctx) {
    ctx->rax = sc_cxa_allocate_exception(ctx, ctx->rdi);
    ctx->rsp += 8;
}
extern "C" void sc_shim_cxa_free_exception(CpuCtx *ctx) {
    sc_cxa_free_exception(ctx, ctx->rdi);
    ctx->rsp += 8;
}
extern "C" void sc_shim_cxa_throw(CpuCtx *ctx) { sc_cxa_throw(ctx, ctx->rdi, ctx->rsi, ctx->rdx); }
extern "C" void sc_shim_cxa_begin_catch(CpuCtx *ctx) {
    ctx->rax = sc_cxa_begin_catch(ctx, ctx->rdi);
    ctx->rsp += 8;
}
extern "C" void sc_shim_cxa_end_catch(CpuCtx *ctx) {
    sc_cxa_end_catch(ctx);
    ctx->rsp += 8;
}
extern "C" void sc_shim_cxa_rethrow(CpuCtx *ctx) { sc_cxa_rethrow(ctx); }
extern "C" void sc_shim_unwind_resume(CpuCtx *ctx) { sc_unwind_resume(ctx, ctx->rdi); }
extern "C" void sc_shim_cxa_call_unexpected(CpuCtx *ctx) { sc_cxa_call_unexpected(ctx, ctx->rdi); }
extern "C" void sc_shim_cxa_get_exception_ptr(CpuCtx *ctx) {
    ctx->rax = sc_cxa_get_exception_ptr(ctx, ctx->rdi);
    ctx->rsp += 8;
}
extern "C" void sc_shim_cxa_current_exception_type(CpuCtx *ctx) {
    ctx->rax = sc_cxa_current_exception_type();
    ctx->rsp += 8;
}
