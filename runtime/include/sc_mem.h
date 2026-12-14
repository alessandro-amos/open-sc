/*
 * sc_mem.h — acesso à memória guest pelo código levantado (D5). Endereços são "host"
 * (guest + slide, ou ponteiros nativos de heap/pilha), passados como uint64_t.
 *
 * Três modos, escolhidos por unidade de tradução:
 *   SC_TSO=1 (padrão)  alinhado natural  → __atomic_load_n ACQUIRE / __atomic_store_n RELEASE
 *                                          (ldapr/stlr no arm64 com +rcpc; mov no x86_64)
 *                      desalinhado       → memcpy + atomic_thread_fence(acquire) /
 *                                          atomic_thread_fence(release) + memcpy
 *   SC_TSO=0           alinhado natural  → __atomic_*_n RELAXED (ldr/str comuns)
 *                      desalinhado       → memcpy
 *   SC_MEM_PLAIN=1     memcpy puro (build diagnóstico do TSan, D5); vence SC_TSO.
 *
 * Regras que não podem ser quebradas (UB / UBSan / libcall ___atomic_load no Apple Clang):
 *   - __atomic_* só sobre ponteiro com alinhamento natural, testado com (addr & (size-1)) == 0;
 *   - nunca __atomic_* sobre ponteiro desalinhado nem sobre tipo aligned(1).
 *
 * 128 bits (movaps/movups/movdqa): o M1 não tem forma RCpc de 128 bits (sem LRCPC3), então
 * SC_TSO=1 usa memcpy + fence (ldr q + dmb ishld / dmb ish + str q).
 *
 * No alvo x86_64 a ordem é sempre acquire/release (custa um mov comum): SC_TSO=0 é ignorado lá.
 *
 * Pilha segura (sc_*_stack*): só emitidos pelo lifter para acessos relativos a rsp (ou rbp
 * provadamente igual a rsp) em função que não materializa endereço do próprio frame. Sem
 * barreira e sem __atomic: memcpy, que o Clang pode encaminhar store→load.
 *
 * Os três modos existem sempre como templates (sc_mem_load<ScMemMode::X, T>), para os testes
 * exercitarem todos num binário só; sc_load32 & cia. usam o modo da unidade (SC_MEM_DEFAULT_MODE).
 */
#ifndef SC_MEM_H
#define SC_MEM_H

#include <atomic>
#include <bit>
#include <cstdint>
#include <cstring>
#include <type_traits>

#include "sc_cpu_ctx.h"

#ifndef SC_TSO
#define SC_TSO 1
#endif
#ifndef SC_MEM_PLAIN
#define SC_MEM_PLAIN 0
#endif

#if SC_TSO != 0 && SC_TSO != 1
#error "SC_TSO precisa ser 0 ou 1"
#endif
#if SC_MEM_PLAIN != 0 && SC_MEM_PLAIN != 1
#error "SC_MEM_PLAIN precisa ser 0 ou 1"
#endif

#define SC_ALWAYS_INLINE inline __attribute__((always_inline))

enum class ScMemMode : uint8_t {
    Tso = 0,     /* acquire/release (SC_TSO=1) */
    Relaxed = 1, /* relaxed (SC_TSO=0) */
    Plain = 2,   /* memcpy puro (SC_MEM_PLAIN=1) */
};

#if SC_MEM_PLAIN
#define SC_MEM_DEFAULT_MODE ScMemMode::Plain
#define SC_MEM_ABI_NS sc_mem_plain
#elif SC_TSO || defined(__x86_64__)
#define SC_MEM_DEFAULT_MODE ScMemMode::Tso
#define SC_MEM_ABI_NS sc_mem_tso1
#else
#define SC_MEM_DEFAULT_MODE ScMemMode::Relaxed
#define SC_MEM_ABI_NS sc_mem_relaxed
#endif

/* Isola símbolos dependentes do modo em inline namespace distinto por modo (higiene ODR C++20
 * ao misturar TUs compiladas com SC_TSO=1 e SC_MEM_PLAIN=1 no mesmo binário). */
inline namespace SC_MEM_ABI_NS {
inline constexpr ScMemMode kScMemMode = SC_MEM_DEFAULT_MODE;
} // namespace SC_MEM_ABI_NS

/* ---- núcleo ------------------------------------------------------------------------------- */

template <ScMemMode M, class T>
SC_ALWAYS_INLINE T sc_mem_load(uint64_t addr) {
    static_assert(std::is_unsigned_v<T> && sizeof(T) <= 8, "sc_mem_load: uint8..uint64");
    const void *p = reinterpret_cast<const void *>(static_cast<uintptr_t>(addr));
    if constexpr (M == ScMemMode::Plain) {
        T v;
        std::memcpy(&v, p, sizeof v);
        return v;
    } else {
        if ((addr & (sizeof(T) - 1)) == 0) {
            return __atomic_load_n(static_cast<const T *>(p), M == ScMemMode::Tso ? __ATOMIC_ACQUIRE : __ATOMIC_RELAXED);
        }
        T v;
        std::memcpy(&v, p, sizeof v);
        if constexpr (M == ScMemMode::Tso) std::atomic_thread_fence(std::memory_order_acquire);
        return v;
    }
}

template <ScMemMode M, class T>
SC_ALWAYS_INLINE void sc_mem_store(uint64_t addr, T v) {
    static_assert(std::is_unsigned_v<T> && sizeof(T) <= 8, "sc_mem_store: uint8..uint64");
    void *p = reinterpret_cast<void *>(static_cast<uintptr_t>(addr));
    if constexpr (M == ScMemMode::Plain) {
        std::memcpy(p, &v, sizeof v);
    } else {
        if ((addr & (sizeof(T) - 1)) == 0) {
            __atomic_store_n(static_cast<T *>(p), v, M == ScMemMode::Tso ? __ATOMIC_RELEASE : __ATOMIC_RELAXED);
            return;
        }
        if constexpr (M == ScMemMode::Tso) std::atomic_thread_fence(std::memory_order_release);
        std::memcpy(p, &v, sizeof v);
    }
}

template <ScMemMode M>
SC_ALWAYS_INLINE ScXmm sc_mem_load128(uint64_t addr) {
    ScXmm v;
    std::memcpy(&v, reinterpret_cast<const void *>(static_cast<uintptr_t>(addr)), sizeof v);
    if constexpr (M == ScMemMode::Tso) std::atomic_thread_fence(std::memory_order_acquire);
    return v;
}

template <ScMemMode M>
SC_ALWAYS_INLINE void sc_mem_store128(uint64_t addr, const ScXmm &v) {
    if constexpr (M == ScMemMode::Tso) std::atomic_thread_fence(std::memory_order_release);
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(addr)), &v, sizeof v);
}

/* ---- API do código levantado (modo da unidade; isolada por SC_MEM_ABI_NS para ODR) -------- */

inline namespace SC_MEM_ABI_NS {

SC_ALWAYS_INLINE uint8_t sc_load8(uint64_t a) { return sc_mem_load<kScMemMode, uint8_t>(a); }
SC_ALWAYS_INLINE uint16_t sc_load16(uint64_t a) { return sc_mem_load<kScMemMode, uint16_t>(a); }
SC_ALWAYS_INLINE uint32_t sc_load32(uint64_t a) { return sc_mem_load<kScMemMode, uint32_t>(a); }
SC_ALWAYS_INLINE uint64_t sc_load64(uint64_t a) { return sc_mem_load<kScMemMode, uint64_t>(a); }
SC_ALWAYS_INLINE void sc_store8(uint64_t a, uint8_t v) { sc_mem_store<kScMemMode, uint8_t>(a, v); }
SC_ALWAYS_INLINE void sc_store16(uint64_t a, uint16_t v) { sc_mem_store<kScMemMode, uint16_t>(a, v); }
SC_ALWAYS_INLINE void sc_store32(uint64_t a, uint32_t v) { sc_mem_store<kScMemMode, uint32_t>(a, v); }
SC_ALWAYS_INLINE void sc_store64(uint64_t a, uint64_t v) { sc_mem_store<kScMemMode, uint64_t>(a, v); }

/* Escalar SSE: ldapr em GPR + fmov (D5). */
SC_ALWAYS_INLINE float sc_load_f32(uint64_t a) { return std::bit_cast<float>(sc_load32(a)); }
SC_ALWAYS_INLINE double sc_load_f64(uint64_t a) { return std::bit_cast<double>(sc_load64(a)); }
SC_ALWAYS_INLINE void sc_store_f32(uint64_t a, float v) { sc_store32(a, std::bit_cast<uint32_t>(v)); }
SC_ALWAYS_INLINE void sc_store_f64(uint64_t a, double v) { sc_store64(a, std::bit_cast<uint64_t>(v)); }

SC_ALWAYS_INLINE ScXmm sc_load128(uint64_t a) { return sc_mem_load128<kScMemMode>(a); }
SC_ALWAYS_INLINE void sc_store128(uint64_t a, ScXmm v) { sc_mem_store128<kScMemMode>(a, v); }

} // namespace SC_MEM_ABI_NS

/* ---- pilha segura (D5): sem barreira, sem __atomic, zero UB -------------------------------- */

SC_ALWAYS_INLINE uint8_t sc_load_stack8(uint64_t a) { return sc_mem_load<ScMemMode::Plain, uint8_t>(a); }
SC_ALWAYS_INLINE uint16_t sc_load_stack16(uint64_t a) { return sc_mem_load<ScMemMode::Plain, uint16_t>(a); }
SC_ALWAYS_INLINE uint32_t sc_load_stack32(uint64_t a) { return sc_mem_load<ScMemMode::Plain, uint32_t>(a); }
SC_ALWAYS_INLINE uint64_t sc_load_stack64(uint64_t a) { return sc_mem_load<ScMemMode::Plain, uint64_t>(a); }
SC_ALWAYS_INLINE void sc_store_stack8(uint64_t a, uint8_t v) { sc_mem_store<ScMemMode::Plain, uint8_t>(a, v); }
SC_ALWAYS_INLINE void sc_store_stack16(uint64_t a, uint16_t v) { sc_mem_store<ScMemMode::Plain, uint16_t>(a, v); }
SC_ALWAYS_INLINE void sc_store_stack32(uint64_t a, uint32_t v) { sc_mem_store<ScMemMode::Plain, uint32_t>(a, v); }
SC_ALWAYS_INLINE void sc_store_stack64(uint64_t a, uint64_t v) { sc_mem_store<ScMemMode::Plain, uint64_t>(a, v); }
SC_ALWAYS_INLINE ScXmm sc_load_stack128(uint64_t a) { return sc_mem_load128<ScMemMode::Plain>(a); }
SC_ALWAYS_INLINE void sc_store_stack128(uint64_t a, ScXmm v) { sc_mem_store128<ScMemMode::Plain>(a, v); }

/* ---- push/pop ------------------------------------------------------------------------------
 * sc_push64/sc_pop64 seguem a regra geral (função que escapa o frame); as variantes _stack são
 * para a pilha segura. `call` guest = sc_push64(ctx, endereço de retorno guest) + chamada C++;
 * `ret` guest = ctx->rsp += 8 + return C++ (D6). */

inline namespace SC_MEM_ABI_NS {
SC_ALWAYS_INLINE void sc_push64(CpuCtx *ctx, uint64_t v) {
    ctx->rsp -= 8;
    sc_store64(ctx->rsp, v);
}
SC_ALWAYS_INLINE uint64_t sc_pop64(CpuCtx *ctx) {
    const uint64_t v = sc_load64(ctx->rsp);
    ctx->rsp += 8;
    return v;
}
} // namespace SC_MEM_ABI_NS
SC_ALWAYS_INLINE void sc_push64_stack(CpuCtx *ctx, uint64_t v) {
    ctx->rsp -= 8;
    sc_store_stack64(ctx->rsp, v);
}
SC_ALWAYS_INLINE uint64_t sc_pop64_stack(CpuCtx *ctx) {
    const uint64_t v = sc_load_stack64(ctx->rsp);
    ctx->rsp += 8;
    return v;
}

#endif /* SC_MEM_H */
