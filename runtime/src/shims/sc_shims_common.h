/*
 * sc_shims_common.h — infraestrutura interna dos shims (D6): leitura de argumentos SysV AMD64,
 * escrita de retorno, empacotador tipado de funções host, tabela de registro e estado global.
 *
 * Só para os .cpp de runtime/src/shims/. Nada aqui depende da arquitetura do host: o guest é sempre
 * x86_64 (registradores no CpuCtx, pilha guest em memória nativa).
 */
#ifndef SC_SHIMS_COMMON_H
#define SC_SHIMS_COMMON_H

#include <bit>
#include <cerrno>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <span>
#include <string>
#include <string_view>
#include <tuple>
#include <type_traits>

#include "sc_cpu_ctx.h"
#include "sc_runtime.h"
#include "sc_shims.h"

class ScLoader;

/* Guest Darwin x86_64 é LP64 com wchar_t de 4 bytes; os shims passam ponteiros guest direto ao
 * host, então o host precisa ter os mesmos tamanhos (macOS arm64/x86_64, Linux x86_64/arm64). */
static_assert(sizeof(void *) == 8 && sizeof(long) == 8 && sizeof(int) == 4 && sizeof(short) == 2, "host LP64");
static_assert(sizeof(wchar_t) == 4 && sizeof(double) == 8 && sizeof(float) == 4, "host wchar_t/FP");

namespace sc_shim {

/* ---- utilidades ------------------------------------------------------------------------------- */

template <class T = void>
inline T *ptr(uint64_t v) {
    return reinterpret_cast<T *>(static_cast<uintptr_t>(v));
}
inline uint64_t addr(const void *p) { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(p)); }

/* Lê/grava memória guest (nativa) sem exigir alinhamento. */
template <class T>
inline T load(uint64_t a) {
    T v;
    std::memcpy(&v, ptr<const void>(a), sizeof v);
    return v;
}
template <class T>
inline void store(uint64_t a, T v) {
    std::memcpy(ptr<void>(a), &v, sizeof v);
}

[[noreturn]] void fatal(CpuCtx *ctx, const char *fmt, ...) __attribute__((format(printf, 2, 3)));
void log_once(const char *key, const char *fmt, ...) __attribute__((format(printf, 2, 3)));

/* ---- `ret` e retorno -------------------------------------------------------------------------- */

inline void ret(CpuCtx *ctx) { ctx->rsp += 8; }

/* Inteiros curtos viram 32 bits pela sinalização do tipo e então zero-extend em rax (como o
 * `mov r32` do x86, que zera os 32 bits altos). */
template <class T>
inline void set_ret(CpuCtx *ctx, T v) {
    if constexpr (std::is_pointer_v<T>) {
        ctx->rax = addr(v);
    } else if constexpr (std::is_same_v<T, float>) {
        ctx->xmm[0] = ScXmm{};
        ctx->xmm[0].u32[0] = std::bit_cast<uint32_t>(v);
    } else if constexpr (std::is_same_v<T, double>) {
        ctx->xmm[0] = ScXmm{};
        ctx->xmm[0].u64[0] = std::bit_cast<uint64_t>(v);
    } else if constexpr (std::is_enum_v<T>) {
        set_ret(ctx, static_cast<std::underlying_type_t<T>>(v));
    } else if constexpr (std::is_same_v<T, bool>) {
        ctx->rax = v ? 1u : 0u;
    } else {
        static_assert(std::is_integral_v<T>, "set_ret: tipo não suportado");
        if constexpr (sizeof(T) == 8) {
            ctx->rax = static_cast<uint64_t>(v);
        } else if constexpr (std::is_signed_v<T>) {
            ctx->rax = static_cast<uint32_t>(static_cast<int32_t>(v));
        } else {
            ctx->rax = static_cast<uint32_t>(v);
        }
    }
}
inline void set_ret_f32(CpuCtx *ctx, float v) { set_ret(ctx, v); }
inline void set_ret_f64(CpuCtx *ctx, double v) { set_ret(ctx, v); }

/* ---- argumentos (SysV AMD64) ------------------------------------------------------------------ */

/* Cursor de argumentos de uma chamada direta: GPRs na ordem rdi, rsi, rdx, rcx, r8, r9; xmm0..7;
 * o resto em ordem na pilha guest a partir de rsp + 8. Também serve de leitor variádico direto
 * (D6): começa depois dos argumentos fixos. */
struct ArgCursor {
    CpuCtx *ctx;
    unsigned gp = 0;
    unsigned fp = 0;
    uint64_t stack;

    explicit ArgCursor(CpuCtx *c, unsigned gp0 = 0, unsigned fp0 = 0) : ctx(c), gp(gp0), fp(fp0), stack(c->rsp + 8) {}

    uint64_t reg(unsigned i) const {
        switch (i) {
        case 0: return ctx->rdi;
        case 1: return ctx->rsi;
        case 2: return ctx->rdx;
        case 3: return ctx->rcx;
        case 4: return ctx->r8;
        default: return ctx->r9;
        }
    }
    uint64_t next_gp() {
        if (gp < 6) return reg(gp++);
        const uint64_t v = load<uint64_t>(stack);
        stack += 8;
        return v;
    }
    /* 64 bits baixos do próximo argumento SSE (float: 32 bits baixos). */
    uint64_t next_fp() {
        if (fp < 8) return ctx->xmm[fp++].u64[0];
        const uint64_t v = load<uint64_t>(stack);
        stack += 8;
        return v;
    }
    /* Argumento de classe MEMORY/X87 (long double: 16 B alinhados a 16 na pilha). */
    uint64_t next_mem(uint64_t size, uint64_t align) {
        stack = (stack + align - 1) & ~(align - 1);
        const uint64_t a = stack;
        stack += (size + 7) & ~uint64_t(7);
        return a;
    }
};

template <class T>
inline T next_arg(ArgCursor &c) {
    if constexpr (std::is_pointer_v<T>) {
        return reinterpret_cast<T>(static_cast<uintptr_t>(c.next_gp()));
    } else if constexpr (std::is_same_v<T, float>) {
        return std::bit_cast<float>(static_cast<uint32_t>(c.next_fp()));
    } else if constexpr (std::is_same_v<T, double>) {
        return std::bit_cast<double>(c.next_fp());
    } else if constexpr (std::is_enum_v<T>) {
        return static_cast<T>(next_arg<std::underlying_type_t<T>>(c));
    } else if constexpr (std::is_same_v<T, bool>) {
        return (c.next_gp() & 0xFF) != 0;
    } else {
        static_assert(std::is_integral_v<T>, "next_arg: tipo não suportado");
        return static_cast<T>(c.next_gp());
    }
}

/* Atalhos para shims escritos à mão. */
inline uint64_t a0(const CpuCtx *c) { return c->rdi; }
inline uint64_t a1(const CpuCtx *c) { return c->rsi; }
inline uint64_t a2(const CpuCtx *c) { return c->rdx; }
inline uint64_t a3(const CpuCtx *c) { return c->rcx; }
inline uint64_t a4(const CpuCtx *c) { return c->r8; }
inline uint64_t a5(const CpuCtx *c) { return c->r9; }
inline int32_t i32(uint64_t v) { return static_cast<int32_t>(static_cast<uint32_t>(v)); }
inline uint32_t u32(uint64_t v) { return static_cast<uint32_t>(v); }
inline double f64_arg(const CpuCtx *c, unsigned i) { return std::bit_cast<double>(c->xmm[i].u64[0]); }
inline float f32_arg(const CpuCtx *c, unsigned i) { return std::bit_cast<float>(c->xmm[i].u32[0]); }

/* ---- empacotador tipado ----------------------------------------------------------------------- */

/* Wrap<&f>::fn é o shim de uma função host C `R f(A...)` cujos argumentos são escalares/ponteiros
 * com o mesmo layout no guest: lê os argumentos pela classificação SysV (inteiros/ponteiros →
 * GPR, float/double → XMM, excedentes → pilha), chama, grava o retorno e emula o `ret`. */
template <auto F>
struct Wrap;

template <class R, class... A>
inline void wrap_call(CpuCtx *ctx, R (*f)(A...)) {
    ArgCursor c(ctx);
    std::tuple<A...> args{next_arg<A>(c)...}; // lista entre chaves: avaliação da esquerda p/ direita
    if constexpr (std::is_void_v<R>) {
        std::apply(f, args);
    } else {
        set_ret(ctx, std::apply(f, args));
    }
    ret(ctx);
}

template <class R, class... A, R (*F)(A...)>
struct Wrap<F> {
    static void fn(CpuCtx *ctx) { wrap_call<R, A...>(ctx, F); }
};
template <class R, class... A, R (*F)(A...) noexcept>
struct Wrap<F> {
    static void fn(CpuCtx *ctx) { wrap_call<R, A...>(ctx, static_cast<R (*)(A...)>(F)); }
};

/* ---- tabela de registro ----------------------------------------------------------------------- */

struct Entry {
    const char *name; /* nome do import (com o '_' do Mach-O) */
    ScFn fn;
};

#define SC_SHIM(name, fn) sc_shim::Entry { name, fn }
#define SC_WRAP(name, f) sc_shim::Entry { name, &sc_shim::Wrap<f>::fn }

std::span<const Entry> table_mem_str();
std::span<const Entry> table_math_fp();
std::span<const Entry> table_variadic();
std::span<const Entry> table_io_os();
std::span<const Entry> table_callbacks();
std::span<const Entry> table_mach();
std::span<const Entry> table_threads();
std::span<const Entry> table_det();
std::span<const Entry> table_cxx();
std::span<const Entry> table_misc();
/* Etapa 4/6 (fora da tabela core; registradas por sc_register_gl_noop_shims /
 * sc_register_platform_headless_shims, mas visíveis a sc_shims_find e portanto ao dlsym). */
std::span<const Entry> table_gl();
std::span<const Entry> table_platform();

/* ---- estado global ---------------------------------------------------------------------------- */

struct Globals {
    ScShimConfig cfg;
    std::string executable_path; /* cópia de cfg.executable_path */
    bool initialized = false;
    ScRuntime *rt = nullptr;
    ScLoader *loader = nullptr;
};
Globals &globals();
inline bool det() { return globals().cfg.deterministic; }

/* Página do guest (Darwin x86_64): sempre 4 KB, também em arm64 (16 KB), como sob Rosetta. */
inline constexpr uint64_t kGuestPageSize = 4096;

/* Guest atual da thread (sc_shims_bind_thread / pthread_create). */
struct ThreadBinding {
    CpuCtx *ctx = nullptr;
    uint64_t stack_top = 0;
    uint64_t stack_size = 0;
};
ThreadBinding &thread_binding();

/* Chama `fn` guest a partir de um shim síncrono (qsort, hash_search, helpers de block…): o ctx do
 * shim está numa fronteira de `call`, então registradores caller-saved estão mortos e abaixo de rsp
 * é área livre. Preserva o rsp do shim. */
void call_guest_sync(CpuCtx *ctx, uint64_t fn);

/* Callback assíncrono (sinal, destrutor de TSD, thread do SO): roda num CpuCtx separado — cópia
 * do ctx ligado à thread com rsp abaixo da red zone, ou um ctx/pilha próprio da thread. */
struct AsyncCallCtx {
    CpuCtx ctx;
    AsyncCallCtx();
    ~AsyncCallCtx();
    AsyncCallCtx(const AsyncCallCtx &) = delete;
    AsyncCallCtx &operator=(const AsyncCallCtx &) = delete;

private:
    CpuCtx *prev_ = nullptr;
};

/* Endereço do slot de import (faixa de imports) com este nome; 0 se não existe. */
uint64_t import_slot_by_name(std::string_view name);
/* Nome do import de função cujo slot é exatamente `host_addr`, ou vazio. */
std::string_view import_name_at(uint64_t host_addr);

/* Estado do alocador determinístico (sc_shims_det.cpp). */
bool det_init(const ScShimConfig &cfg, std::string *err);
uint64_t det_clock_monotonic_ns(); /* avança T */
uint64_t det_clock_wall_ns();      /* avança T */
uint64_t det_clock_peek_wall_ns(); /* não avança */
uint64_t det_arena_mmap(uint64_t len);
bool det_arena_munmap(uint64_t p, uint64_t len);

/* Sentinela de isa dos blocks (dados __NSConcreteStackBlock; sc_shims_data.cpp). */
uint64_t block_isa_stack();
uint64_t block_isa_malloc();
uint64_t block_isa_global();

/* Vtables sintéticas de libc++ (sc_shims_data.cpp guarda os arrays; sc_shims_cxx.cpp preenche). */
uint64_t *vtable_std_exception();         /* 5 entradas */
uint64_t *vtable_class_type_info();       /* 16 entradas */
uint64_t *vtable_std_runtime_error();     /* 5 entradas */
inline constexpr size_t kVtableClassTypeInfoSlots = 16;

/* Cópia segura (sem SIGSEGV) de uma string C de memória guest possivelmente inválida: no máximo
 * cap-1 bytes, sempre terminada; false se o ponteiro é nulo ou ilegível. */
bool safe_read_cstr(uint64_t p, char *out, size_t cap);

/* Aloca um slot de dlsym (faixa de imports) ligado a `fn`. 0 se esgotado ou sem runtime. */
uint64_t synth_slot(const char *name, ScFn fn);

/* Preenche as vtables sintéticas de libc++ (sc_shims_cxx.cpp). */
bool cxx_fill_vtables(std::string *err);

/* Chama operator new/delete guest (ou malloc guest) a partir de um shim de runtime C++. */
uint64_t guest_operator_new(CpuCtx *ctx, uint64_t size);
void guest_operator_delete(CpuCtx *ctx, uint64_t p);

} // namespace sc_shim

#endif /* SC_SHIMS_COMMON_H */
