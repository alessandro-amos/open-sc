// sc_shims_cxx.cpp — imports de libc++.1.dylib (D3): reimplementados com layout guest, nunca
// repassados ao libc++ do host. Alocação pelo operator new/delete guest (__Znwm/__ZdlPv da imagem,
// via dispatch) quando instalado, senão pelo malloc guest (arena D9 ou host).
//
//  - ___cxa_guard_acquire/release/abort (Itanium C++ ABI §3.3.2): byte 0 do guard = inicializado
//    (o código guest testa inline com acquire); "em andamento" + dono numa tabela lateral, mutex +
//    condvar globais; inicialização recursiva na mesma thread → abort (o libc++abi também aborta).
//  - std::exception / std::runtime_error: objetos com vptr para vtables sintéticas cujos slots
//    (+0x10: D1, D0, what) são endereços da faixa de imports; runtime_error guarda o
//    __libcpp_refstring do libc++ ({len, cap, count} + chars, ponteiro para os chars em +8).
//  - std::__1::basic_string<char> (libc++ ABI v1, x86_64 little-endian, 24 B), conferido no
//    disassembly de SimCitysub (__is_long = byte[0] & 1; __get_long_cap = qword[0] & ~1;
//    __get_long_pointer = qword[2]; __zero zera os 3 qwords):
//      curto: byte[0] = size << 1 (bit 0 = 0), chars em byte[1..22] + NUL (até 22 chars);
//      longo: qword[0] = cap_alloc | 1 (cap_alloc = capacidade + 1, múltiplo de 16),
//             qword[1] = size, qword[2] = ponteiro para os chars.
//    Crescimento exatamente como o libc++ (__recommend / __grow_by_and_replace).
#include <cxxabi.h>

#include <atomic>
#include <cinttypes>
#include <condition_variable>
#include <map>
#include <mutex>
#include <thread>

#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_shims_common.h"

namespace sc_shim {
namespace {

std::atomic<uint64_t> g_op_new{0};
std::atomic<uint64_t> g_op_delete{0};

/* ---- guards de inicialização estática ---------------------------------------------------------- */

std::mutex g_guard_mu;
std::condition_variable g_guard_cv;
std::map<uint64_t, std::thread::id> g_guard_busy;

/* int __cxa_guard_acquire(uint64_t *guard): 1 = o chamador inicializa; 0 = já inicializado. */
void s_guard_acquire(CpuCtx *ctx) {
    const uint64_t g = a0(ctx);
    if (__atomic_load_n(ptr<uint8_t>(g), __ATOMIC_ACQUIRE)) {
        set_ret(ctx, 0);
        ret(ctx);
        return;
    }
    std::unique_lock<std::mutex> lk(g_guard_mu);
    for (;;) {
        if (__atomic_load_n(ptr<uint8_t>(g), __ATOMIC_ACQUIRE)) {
            set_ret(ctx, 0);
            break;
        }
        auto it = g_guard_busy.find(g);
        if (it == g_guard_busy.end()) {
            g_guard_busy.emplace(g, std::this_thread::get_id());
            set_ret(ctx, 1);
            break;
        }
        if (it->second == std::this_thread::get_id())
            fatal(ctx, "___cxa_guard_acquire: inicialização estática recursiva (guard 0x%" PRIx64 ")", g);
        g_guard_cv.wait(lk);
    }
    lk.unlock();
    ret(ctx);
}
/* void __cxa_guard_release(uint64_t *guard) */
void s_guard_release(CpuCtx *ctx) {
    const uint64_t g = a0(ctx);
    {
        std::lock_guard<std::mutex> lk(g_guard_mu);
        __atomic_store_n(ptr<uint8_t>(g), uint8_t(1), __ATOMIC_RELEASE);
        g_guard_busy.erase(g);
    }
    g_guard_cv.notify_all();
    ret(ctx);
}
/* void __cxa_guard_abort(uint64_t *guard) */
void s_guard_abort(CpuCtx *ctx) {
    {
        std::lock_guard<std::mutex> lk(g_guard_mu);
        g_guard_busy.erase(a0(ctx));
    }
    g_guard_cv.notify_all();
    ret(ctx);
}

/* ---- terminate / pure virtual / personality ---------------------------------------------------- */

void s_pure_virtual(CpuCtx *ctx) { fatal(ctx, "___cxa_pure_virtual: pure virtual function called"); }
void s_terminate(CpuCtx *ctx) { fatal(ctx, "std::terminate() chamado pelo guest"); }
void s_personality(CpuCtx *ctx) {
    fatal(ctx, "___gxx_personality_v0 chamado: o código guest nunca é desenrolado pelo unwinder (D7)");
}

/* char *__cxa_demangle(const char *mangled, char *buf, size_t *length, int *status) */
void s_cxa_demangle(CpuCtx *ctx) {
    const uint64_t buf = a1(ctx), lenp = a2(ctx), stp = a3(ctx);
    if (!a0(ctx) || (buf && !lenp)) {
        if (stp) store<int32_t>(stp, -3); // argumento inválido
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    int st = 0;
    char *r = abi::__cxa_demangle(ptr<const char>(a0(ctx)), nullptr, nullptr, &st);
    if (!r) {
        if (stp) store<int32_t>(stp, st);
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    const uint64_t n = std::strlen(r) + 1;
    uint64_t out = buf;
    if (!out) out = sc_guest_malloc(n);
    else if (load<uint64_t>(lenp) < n) out = sc_guest_realloc(buf, n);
    if (out) {
        std::memcpy(ptr<void>(out), r, n);
        if (lenp) store<uint64_t>(lenp, n);
    }
    std::free(r);
    if (stp) store<int32_t>(stp, out ? 0 : -1);
    ctx->rax = out;
    ret(ctx);
}

/* ---- std::exception / std::runtime_error ------------------------------------------------------- */

constexpr uint64_t kRefstringHeader = 24; // {size_t len; size_t cap; int count;} do libc++

/* std::exception::~exception() (D1): trivial. */
void s_exception_d1(CpuCtx *ctx) { ret(ctx); }
/* ~exception() D0 (sintético): D1 + operator delete(this). */
void s_exception_d0(CpuCtx *ctx) {
    const uint64_t self = a0(ctx), rsp = ctx->rsp;
    guest_operator_delete(ctx, self);
    ctx->rsp = rsp;
    ret(ctx);
}
/* const char *std::exception::what() const (sintético). */
void s_exception_what(CpuCtx *ctx) {
    static const char kWhat[] = "std::exception";
    ctx->rax = addr(kWhat);
    ret(ctx);
}

/* std::runtime_error::runtime_error(const char *msg) (C1) */
void s_runtime_error_c1(CpuCtx *ctx) {
    const uint64_t self = a0(ctx);
    const char *msg = ptr<const char>(a1(ctx));
    const uint64_t len = std::strlen(msg);
    const uint64_t rsp = ctx->rsp;
    const uint64_t rep = guest_operator_new(ctx, kRefstringHeader + len + 1);
    ctx->rsp = rsp;
    if (!rep) fatal(ctx, "std::runtime_error: operator new(%" PRIu64 ") devolveu nulo", kRefstringHeader + len + 1);
    store<uint64_t>(rep, len);
    store<uint64_t>(rep + 8, len);
    store<int32_t>(rep + 16, 0);
    std::memcpy(ptr<void>(rep + kRefstringHeader), msg, len + 1);
    store<uint64_t>(self, addr(vtable_std_runtime_error() + 2));
    store<uint64_t>(self + 8, rep + kRefstringHeader);
    ret(ctx);
}
void runtime_error_destroy(CpuCtx *ctx, uint64_t self) {
    const uint64_t data = load<uint64_t>(self + 8);
    if (data) {
        const uint64_t rep = data - kRefstringHeader;
        if (__atomic_add_fetch(ptr<int32_t>(rep + 16), -1, __ATOMIC_SEQ_CST) < 0) guest_operator_delete(ctx, rep);
    }
}
/* std::runtime_error::~runtime_error() (D1) */
void s_runtime_error_d1(CpuCtx *ctx) {
    const uint64_t rsp = ctx->rsp;
    runtime_error_destroy(ctx, a0(ctx));
    ctx->rsp = rsp;
    ret(ctx);
}
/* ~runtime_error() D0 (sintético) */
void s_runtime_error_d0(CpuCtx *ctx) {
    const uint64_t self = a0(ctx), rsp = ctx->rsp;
    runtime_error_destroy(ctx, self);
    guest_operator_delete(ctx, self);
    ctx->rsp = rsp;
    ret(ctx);
}
/* const char *std::runtime_error::what() const (sintético) */
void s_runtime_error_what(CpuCtx *ctx) {
    ctx->rax = load<uint64_t>(a0(ctx) + 8);
    ret(ctx);
}
/* Virtuais de type_info (nunca chamadas: -fno-rtti, seleção de exceção por endereço, D7). */
void s_type_info_virtual(CpuCtx *ctx) { fatal(ctx, "virtual de __cxxabiv1::__class_type_info chamada (RTTI não suportado, D7)"); }

/* ---- std::__1::basic_string<char> (ABI v1) ----------------------------------------------------- */

constexpr uint64_t kMinCap = 23; // __min_cap (inclui o NUL)
constexpr uint64_t kMaxSize = (~uint64_t(0) >> 1) - 16;

struct Str {
    uint64_t self;
    bool is_long() const { return load<uint8_t>(self) & 1; }
    uint64_t size() const { return is_long() ? load<uint64_t>(self + 8) : uint64_t(load<uint8_t>(self) >> 1); }
    uint64_t cap() const { return is_long() ? (load<uint64_t>(self) & ~uint64_t(1)) - 1 : kMinCap - 1; }
    uint64_t data() const { return is_long() ? load<uint64_t>(self + 16) : self + 1; }
    void set_size(uint64_t n) const {
        if (is_long()) store<uint64_t>(self + 8, n);
        else store<uint8_t>(self, static_cast<uint8_t>(n << 1));
    }
};

uint64_t recommend(uint64_t s) {
    if (s < kMinCap) return kMinCap - 1;
    uint64_t g = ((s + 1 + 15) & ~uint64_t(15)) - 1;
    if (g == kMinCap) ++g;
    return g;
}

/* __grow_by_and_replace(old_cap, delta_cap, old_sz, n_copy, n_del, n_add, p_new) */
void grow_by_and_replace(CpuCtx *ctx, Str s, uint64_t old_cap, uint64_t delta_cap, uint64_t old_sz, uint64_t n_copy, uint64_t n_del,
                         uint64_t n_add, const char *p_new) {
    if (delta_cap > kMaxSize - old_cap - 1) fatal(ctx, "basic_string: length_error (capacidade %" PRIu64 " + %" PRIu64 ")", old_cap, delta_cap);
    const uint64_t old_p = s.data();
    const bool was_long = s.is_long();
    const uint64_t cap = old_cap < kMaxSize / 2 - 16 ? recommend(std::max(old_cap + delta_cap, 2 * old_cap)) : kMaxSize - 1;
    const uint64_t rsp = ctx->rsp;
    const uint64_t p = guest_operator_new(ctx, cap + 1);
    ctx->rsp = rsp;
    if (!p) fatal(ctx, "basic_string: operator new(%" PRIu64 ") devolveu nulo", cap + 1);
    if (n_copy) std::memcpy(ptr<void>(p), ptr<const void>(old_p), n_copy);
    if (n_add) std::memcpy(ptr<void>(p + n_copy), p_new, n_add);
    const uint64_t sec = old_sz - n_del - n_copy;
    if (sec) std::memcpy(ptr<void>(p + n_copy + n_add), ptr<const void>(old_p + n_copy + n_del), sec);
    if (was_long) {
        guest_operator_delete(ctx, old_p);
        ctx->rsp = rsp;
    }
    const uint64_t new_sz = n_copy + n_add + sec;
    store<uint64_t>(s.self + 16, p);
    store<uint64_t>(s.self, (cap + 1) | 1);
    store<uint64_t>(s.self + 8, new_sz);
    store<uint8_t>(p + new_sz, 0);
}

/* basic_string &append(const char *s, size_t n) */
void s_string_append(CpuCtx *ctx) {
    const Str s{a0(ctx)};
    const uint64_t n = a2(ctx);
    // cópia da fonte: ela pode morar dentro da própria string, que será realocada
    std::string src(ptr<const char>(a1(ctx)), n);
    const uint64_t cap = s.cap(), sz = s.size();
    if (cap - sz >= n) {
        if (n) {
            const uint64_t p = s.data();
            std::memcpy(ptr<void>(p + sz), src.data(), n);
            s.set_size(sz + n);
            store<uint8_t>(p + sz + n, 0);
        }
    } else {
        grow_by_and_replace(ctx, s, cap, sz + n - cap, sz, sz, 0, n, src.data());
    }
    ctx->rax = s.self;
    ret(ctx);
}

/* basic_string &assign(const char *s) */
void s_string_assign(CpuCtx *ctx) {
    const Str s{a0(ctx)};
    const std::string src(ptr<const char>(a1(ctx)));
    const uint64_t n = src.size();
    const uint64_t cap = s.cap();
    if (cap >= n) {
        const uint64_t p = s.data();
        std::memmove(ptr<void>(p), src.data(), n);
        store<uint8_t>(p + n, 0);
        s.set_size(n);
    } else {
        const uint64_t sz = s.size();
        grow_by_and_replace(ctx, s, cap, n - cap, sz, 0, sz, n, src.data());
    }
    ctx->rax = s.self;
    ret(ctx);
}

/* basic_string::~basic_string() */
void s_string_d1(CpuCtx *ctx) {
    const Str s{a0(ctx)};
    if (s.is_long()) {
        const uint64_t rsp = ctx->rsp;
        guest_operator_delete(ctx, load<uint64_t>(s.self + 16));
        ctx->rsp = rsp;
    }
    ret(ctx);
}

constexpr const char *kAppend = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6appendEPKcm";
constexpr const char *kAssign = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6assignEPKc";
constexpr const char *kDtor = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEED1Ev";

constexpr Entry kTable[] = {
    SC_SHIM("___cxa_guard_acquire", s_guard_acquire),
    SC_SHIM("___cxa_guard_release", s_guard_release),
    SC_SHIM("___cxa_guard_abort", s_guard_abort),
    SC_SHIM("___cxa_pure_virtual", s_pure_virtual),
    SC_SHIM("__ZSt9terminatev", s_terminate),
    SC_SHIM("___gxx_personality_v0", s_personality),
    SC_SHIM("___cxa_demangle", s_cxa_demangle),
    SC_SHIM("__ZNSt9exceptionD1Ev", s_exception_d1),
    SC_SHIM("__ZNSt9exceptionD2Ev", s_exception_d1),
    SC_SHIM("__ZNSt13runtime_errorC1EPKc", s_runtime_error_c1),
    SC_SHIM("__ZNSt13runtime_errorD1Ev", s_runtime_error_d1),
    SC_SHIM(kAppend, s_string_append),
    SC_SHIM(kAssign, s_string_assign),
    SC_SHIM(kDtor, s_string_d1),
    // ABI C++ de exceções (sc_eh.h, Etapa 2): mesmos shims que sc_register_eh_setjmp_shims registra
    SC_SHIM("___cxa_allocate_exception", sc_shim_cxa_allocate_exception),
    SC_SHIM("___cxa_free_exception", sc_shim_cxa_free_exception),
    SC_SHIM("___cxa_throw", sc_shim_cxa_throw),
    SC_SHIM("___cxa_begin_catch", sc_shim_cxa_begin_catch),
    SC_SHIM("___cxa_end_catch", sc_shim_cxa_end_catch),
    SC_SHIM("___cxa_rethrow", sc_shim_cxa_rethrow),
    SC_SHIM("___cxa_call_unexpected", sc_shim_cxa_call_unexpected),
    SC_SHIM("___cxa_get_exception_ptr", sc_shim_cxa_get_exception_ptr),
    SC_SHIM("___cxa_current_exception_type", sc_shim_cxa_current_exception_type),
    SC_SHIM("__Unwind_Resume", sc_shim_unwind_resume),
};

} // namespace

std::span<const Entry> table_cxx() { return kTable; }

uint64_t guest_operator_new(CpuCtx *ctx, uint64_t size) {
    const uint64_t fn = g_op_new.load(std::memory_order_relaxed);
    if (fn && ctx) {
        ctx->rdi = size;
        call_guest_sync(ctx, fn);
        return ctx->rax;
    }
    return sc_guest_malloc(size ? size : 1);
}

void guest_operator_delete(CpuCtx *ctx, uint64_t p) {
    if (!p) return;
    const uint64_t fn = g_op_delete.load(std::memory_order_relaxed);
    if (fn && ctx) {
        ctx->rdi = p;
        call_guest_sync(ctx, fn);
        return;
    }
    sc_guest_free(p);
}

/* Preenche as vtables sintéticas (slots a partir de +0x10 = índice 2) com endereços da faixa de
 * imports: o import homônimo quando existe, senão um slot de dlsym ligado ao shim sintético. */
bool cxx_fill_vtables(std::string *err) {
    auto slot = [&](const char *import, const char *synth_name, ScFn fn) -> uint64_t {
        if (import)
            if (const uint64_t s = import_slot_by_name(import)) return s;
        const uint64_t s = synth_slot(synth_name, fn);
        if (!s && err) *err = std::string("slot sintético esgotado para ") + synth_name;
        return s;
    };
    uint64_t *ve = vtable_std_exception();
    ve[0] = 0; // offset_to_top
    ve[1] = 0; // type_info (-fno-rtti: nunca lido)
    ve[2] = slot("__ZNSt9exceptionD1Ev", "sc:std::exception::~exception(D1)", s_exception_d1);
    ve[3] = slot(nullptr, "sc:std::exception::~exception(D0)", s_exception_d0);
    ve[4] = slot(nullptr, "sc:std::exception::what", s_exception_what);
    uint64_t *vr = vtable_std_runtime_error();
    vr[0] = 0;
    vr[1] = 0;
    vr[2] = slot("__ZNSt13runtime_errorD1Ev", "sc:std::runtime_error::~runtime_error(D1)", s_runtime_error_d1);
    vr[3] = slot(nullptr, "sc:std::runtime_error::~runtime_error(D0)", s_runtime_error_d0);
    vr[4] = slot(nullptr, "sc:std::runtime_error::what", s_runtime_error_what);
    uint64_t *vt = vtable_class_type_info();
    vt[0] = 0;
    vt[1] = 0;
    const uint64_t tv = slot(nullptr, "sc:__cxxabiv1::__class_type_info::<virtual>", s_type_info_virtual);
    for (size_t i = 2; i < kVtableClassTypeInfoSlots; ++i) vt[i] = tv;
    for (uint64_t v : {ve[2], ve[3], ve[4], vr[2], vr[3], vr[4], tv})
        if (!v) return false;
    return true;
}

} // namespace sc_shim

void sc_shims_set_guest_operator_new(uint64_t operator_new_host, uint64_t operator_delete_host) {
    sc_shim::g_op_new.store(operator_new_host, std::memory_order_relaxed);
    sc_shim::g_op_delete.store(operator_delete_host, std::memory_order_relaxed);
    sc_eh_set_guest_allocator(operator_new_host, operator_delete_host);
}
