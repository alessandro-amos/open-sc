/*
 * sc_flags.h — RFLAGS aritméticas do x86 para o código levantado (D2), sem UB:
 * aritmética só em inteiros sem sinal, shifts mascarados como no x86 (& 31 / & 63),
 * conversões unsigned→signed só onde o C++20 as define (módulo 2^N).
 *
 * Convenção
 *  - Os helpers sc_flags_* devolvem o valor das 6 flags de status (CF PF AF ZF SF OF) como
 *    bits RFLAGS. Quando a instrução preserva alguma flag (inc/dec preservam CF; contagem 0
 *    de shift/rotate não altera nada; rotate só mexe em CF/OF), o helper recebe `old`
 *    (o RFLAGS anterior) e devolve as 6 flags já mescladas. Para gravar no ctx:
 *        ctx->rflags = sc_flags_merge(ctx->rflags, sc_flags_add32(a, b));
 *  - Flags que a Intel declara *indefinidas* recebem um valor determinístico documentado;
 *    o teste por instrução (D2) as exclui da comparação.
 *  - Helpers individuais (sc_add_cf, sc_sub_of, sc_af, sc_zf…) existem para o lifter emitir
 *    apenas as flags vivas (liveness de D2); os sc_flags_* são a composição deles.
 */
#ifndef SC_FLAGS_H
#define SC_FLAGS_H

#include <cstdint>
#include <type_traits>

#ifndef SC_ALWAYS_INLINE
#define SC_ALWAYS_INLINE inline __attribute__((always_inline))
#endif

inline constexpr uint64_t SC_CF = 1ull << 0;
inline constexpr uint64_t SC_PF = 1ull << 2;
inline constexpr uint64_t SC_AF = 1ull << 4;
inline constexpr uint64_t SC_ZF = 1ull << 6;
inline constexpr uint64_t SC_SF = 1ull << 7;
inline constexpr uint64_t SC_DF = 1ull << 10;
inline constexpr uint64_t SC_OF = 1ull << 11;
inline constexpr uint64_t SC_STATUS_FLAGS = SC_CF | SC_PF | SC_AF | SC_ZF | SC_SF | SC_OF;

/* Substitui as flags de status de `rflags` por `flags` (bits fora de `mask` ficam). */
SC_ALWAYS_INLINE uint64_t sc_flags_merge(uint64_t rflags, uint64_t flags, uint64_t mask = SC_STATUS_FLAGS) {
    return (rflags & ~mask) | (flags & mask);
}

/* PF: 1 se o byte baixo tem número PAR de bits 1. */
SC_ALWAYS_INLINE uint64_t sc_parity8(uint8_t v) { return static_cast<uint64_t>(!__builtin_parity(v)); }

namespace sc_detail {
template <class T>
inline constexpr unsigned kBits = sizeof(T) * 8;
template <class T>
SC_ALWAYS_INLINE uint64_t msb(T v) {
    static_assert(std::is_unsigned_v<T>);
    return static_cast<uint64_t>(v >> (kBits<T> - 1)) & 1u;
}
template <class T>
using Signed = std::make_signed_t<T>;
} // namespace sc_detail

/* ---- helpers individuais (T = uint8_t/uint16_t/uint32_t/uint64_t) ----------------------- */

template <class T> SC_ALWAYS_INLINE uint64_t sc_zf(T r) { return r == 0 ? SC_ZF : 0; }
template <class T> SC_ALWAYS_INLINE uint64_t sc_sf(T r) { return sc_detail::msb(r) ? SC_SF : 0; }
template <class T> SC_ALWAYS_INLINE uint64_t sc_pf(T r) { return sc_parity8(static_cast<uint8_t>(r)) ? SC_PF : 0; }
/* AF: vai-um/empresta-um do bit 3 para o bit 4 (mesma fórmula para soma e subtração). */
template <class T> SC_ALWAYS_INLINE uint64_t sc_af(T a, T b, T r) { return ((a ^ b ^ r) & 0x10u) ? SC_AF : 0; }
template <class T> SC_ALWAYS_INLINE uint64_t sc_af_add(T a, T b) { return sc_af<T>(a, b, static_cast<T>(a + b)); }
template <class T> SC_ALWAYS_INLINE uint64_t sc_af_sub(T a, T b) { return sc_af<T>(a, b, static_cast<T>(a - b)); }
/* ZF|SF|PF do resultado. */
template <class T> SC_ALWAYS_INLINE uint64_t sc_szp(T r) { return sc_zf<T>(r) | sc_sf<T>(r) | sc_pf<T>(r); }

/* r = a + b + cin. CF = vai-um do bit N-1; OF = estouro com sinal. */
template <class T> SC_ALWAYS_INLINE uint64_t sc_add_cf_r(T a, T b, T r) {
    return sc_detail::msb(static_cast<T>((a & b) | ((a | b) & static_cast<T>(~r)))) ? SC_CF : 0;
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_add_of_r(T a, T b, T r) {
    return sc_detail::msb(static_cast<T>((a ^ r) & (b ^ r))) ? SC_OF : 0;
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_add_cf(T a, T b) { return static_cast<T>(a + b) < a ? SC_CF : 0; }
template <class T> SC_ALWAYS_INLINE uint64_t sc_add_of(T a, T b) { return sc_add_of_r<T>(a, b, static_cast<T>(a + b)); }

/* r = a - b - bin. CF = empresta-um (a < b sem sinal para bin=0). */
template <class T> SC_ALWAYS_INLINE uint64_t sc_sub_cf_r(T a, T b, T r) {
    return sc_detail::msb(static_cast<T>((static_cast<T>(~a) & b) | ((static_cast<T>(~a) | b) & r))) ? SC_CF : 0;
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_sub_of_r(T a, T b, T r) {
    return sc_detail::msb(static_cast<T>((a ^ b) & (a ^ r))) ? SC_OF : 0;
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_sub_cf(T a, T b) { return a < b ? SC_CF : 0; }
template <class T> SC_ALWAYS_INLINE uint64_t sc_sub_of(T a, T b) { return sc_sub_of_r<T>(a, b, static_cast<T>(a - b)); }

/* ---- add / adc / sub / sbb / cmp / neg ------------------------------------------------------ */

template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_add(T a, T b) {
    const T r = static_cast<T>(a + b);
    return sc_add_cf_r<T>(a, b, r) | sc_add_of_r<T>(a, b, r) | sc_af<T>(a, b, r) | sc_szp<T>(r);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_adc(T a, T b, bool cin) {
    const T r = static_cast<T>(a + b + static_cast<T>(cin));
    return sc_add_cf_r<T>(a, b, r) | sc_add_of_r<T>(a, b, r) | sc_af<T>(a, b, r) | sc_szp<T>(r);
}
/* sub e cmp: a - b. */
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_sub(T a, T b) {
    const T r = static_cast<T>(a - b);
    return sc_sub_cf_r<T>(a, b, r) | sc_sub_of_r<T>(a, b, r) | sc_af<T>(a, b, r) | sc_szp<T>(r);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_sbb(T a, T b, bool bin) {
    const T r = static_cast<T>(a - b - static_cast<T>(bin));
    return sc_sub_cf_r<T>(a, b, r) | sc_sub_of_r<T>(a, b, r) | sc_af<T>(a, b, r) | sc_szp<T>(r);
}
/* neg a = 0 - a: CF = (a != 0), OF = (a == MIN). */
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_neg(T a) { return sc_flags_sub<T>(T(0), a); }

/* and/or/xor/test: CF = OF = 0; AF indefinida (0). */
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_logic(T r) { return sc_szp<T>(r); }

/* inc/dec: como add/sub com 1, CF preservado de `old`. */
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_inc(T a, uint64_t old) {
    return (sc_flags_add<T>(a, T(1)) & ~SC_CF) | (old & SC_CF);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_dec(T a, uint64_t old) {
    return (sc_flags_sub<T>(a, T(1)) & ~SC_CF) | (old & SC_CF);
}

/* ---- shifts e rotates ------------------------------------------------------------------------
 * Contagem mascarada como no x86: & 63 para 64 bits, & 31 para 8/16/32. Contagem mascarada 0 →
 * flags inalteradas (devolve `old`). OF só é definida para contagem 1 (indefinida acima: aqui
 * usamos a mesma fórmula). AF indefinida em shifts (0). Em shl/shr de 8/16 bits com contagem >=
 * largura, CF é indefinida (aqui: o bit que sairia num registrador de 64 bits, i.e., 0 em shl
 * quando contagem > largura). */

template <class T> SC_ALWAYS_INLINE unsigned sc_shift_mask(unsigned count) { return count & (sizeof(T) == 8 ? 63u : 31u); }

template <class T> SC_ALWAYS_INLINE T sc_shl(T a, unsigned count) {
    const unsigned c = sc_shift_mask<T>(count);
    return static_cast<T>(static_cast<uint64_t>(a) << c);
}
template <class T> SC_ALWAYS_INLINE T sc_shr(T a, unsigned count) {
    const unsigned c = sc_shift_mask<T>(count);
    return static_cast<T>(static_cast<uint64_t>(a) >> c);
}
template <class T> SC_ALWAYS_INLINE T sc_sar(T a, unsigned count) {
    const unsigned c = sc_shift_mask<T>(count);
    const int64_t s = static_cast<sc_detail::Signed<T>>(a); /* C++20: conversão módulo 2^N */
    return static_cast<T>(static_cast<uint64_t>(s >> c));   /* C++20: >> aritmético */
}
template <class T> SC_ALWAYS_INLINE T sc_rol(T a, unsigned count) {
    constexpr unsigned N = sc_detail::kBits<T>;
    const unsigned c = sc_shift_mask<T>(count) % N;
    if (c == 0) return a;
    return static_cast<T>(static_cast<T>(a << c) | static_cast<T>(a >> (N - c)));
}
template <class T> SC_ALWAYS_INLINE T sc_ror(T a, unsigned count) {
    constexpr unsigned N = sc_detail::kBits<T>;
    const unsigned c = sc_shift_mask<T>(count) % N;
    if (c == 0) return a;
    return static_cast<T>(static_cast<T>(a >> c) | static_cast<T>(a << (N - c)));
}

template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_shl(T a, unsigned count, uint64_t old) {
    constexpr unsigned N = sc_detail::kBits<T>;
    const unsigned c = sc_shift_mask<T>(count);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_shl<T>(a, c);
    /* último bit que saiu: bit (N - c) de a; c <= 31 < 64, então cabe em uint64_t. */
    const uint64_t cf = c <= N ? (static_cast<uint64_t>(a) >> (N - c)) & 1u : 0u;
    const uint64_t of = sc_detail::msb(r) ^ cf;
    return (cf ? SC_CF : 0) | (of ? SC_OF : 0) | sc_szp<T>(r);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_shr(T a, unsigned count, uint64_t old) {
    const unsigned c = sc_shift_mask<T>(count);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_shr<T>(a, c);
    const uint64_t cf = (static_cast<uint64_t>(a) >> (c - 1)) & 1u; /* c-1 <= 62 */
    const uint64_t of = sc_detail::msb(a);
    return (cf ? SC_CF : 0) | (of ? SC_OF : 0) | sc_szp<T>(r);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_sar(T a, unsigned count, uint64_t old) {
    const unsigned c = sc_shift_mask<T>(count);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_sar<T>(a, c);
    const int64_t s = static_cast<sc_detail::Signed<T>>(a);
    const uint64_t cf = static_cast<uint64_t>(s >> (c - 1)) & 1u; /* c >= N: bit de sinal */
    return (cf ? SC_CF : 0) | sc_szp<T>(r); /* OF = 0 */
}
/* rol/ror: só CF e OF; o resto vem de `old`. CF/OF mudam com contagem mascarada != 0, mesmo
 * quando a rotação efetiva (mod N) é 0 (ex.: rol r8, 8). */
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_rol(T a, unsigned count, uint64_t old) {
    const unsigned c = sc_shift_mask<T>(count);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_rol<T>(a, c);
    const uint64_t cf = static_cast<uint64_t>(r) & 1u;
    const uint64_t of = sc_detail::msb(r) ^ cf;
    return (old & SC_STATUS_FLAGS & ~(SC_CF | SC_OF)) | (cf ? SC_CF : 0) | (of ? SC_OF : 0);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_ror(T a, unsigned count, uint64_t old) {
    constexpr unsigned N = sc_detail::kBits<T>;
    const unsigned c = sc_shift_mask<T>(count);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_ror<T>(a, c);
    const uint64_t cf = sc_detail::msb(r);
    const uint64_t of = cf ^ ((static_cast<uint64_t>(r) >> (N - 2)) & 1u);
    return (old & SC_STATUS_FLAGS & ~(SC_CF | SC_OF)) | (cf ? SC_CF : 0) | (of ? SC_OF : 0);
}

/* ---- mul / imul -------------------------------------------------------------------------------
 * imul (1, 2 ou 3 operandos): CF = OF = 1 quando o produto com sinal não cabe em N bits (o
 * truncamento perde informação). SF/ZF/AF/PF indefinidas: aqui SF/ZF/PF do produto truncado,
 * AF = 0. mul (sem sinal): CF = OF = (metade alta != 0). */

template <class T> SC_ALWAYS_INLINE T sc_imul_trunc(T a, T b) {
    if constexpr (sizeof(T) < 4) {
        return static_cast<T>(static_cast<uint32_t>(a) * static_cast<uint32_t>(b));
    } else {
        return static_cast<T>(a * b); /* uint32/uint64: aritmética modular */
    }
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_imul_overflow(T a, T b) {
    using S = sc_detail::Signed<T>;
    S out;
    return __builtin_mul_overflow(static_cast<S>(a), static_cast<S>(b), &out) ? 1u : 0u;
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_imul(T a, T b) {
    const uint64_t ov = sc_imul_overflow<T>(a, b);
    return (ov ? (SC_CF | SC_OF) : 0) | sc_szp<T>(sc_imul_trunc<T>(a, b));
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_mul(T a, T b) {
    T out;
    const bool ov = __builtin_mul_overflow(a, b, &out);
    return (ov ? (SC_CF | SC_OF) : 0) | sc_szp<T>(out);
}

/* ---- nomes por largura (o lifter emite estes) ----------------------------------------------- */

#define SC_FLAGS_WIDTH(N)                                                                                         \
    SC_ALWAYS_INLINE uint64_t sc_flags_add##N(uint##N##_t a, uint##N##_t b) { return sc_flags_add<uint##N##_t>(a, b); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_adc##N(uint##N##_t a, uint##N##_t b, bool c) {                             \
        return sc_flags_adc<uint##N##_t>(a, b, c);                                                                \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_sub##N(uint##N##_t a, uint##N##_t b) { return sc_flags_sub<uint##N##_t>(a, b); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_sbb##N(uint##N##_t a, uint##N##_t b, bool c) {                             \
        return sc_flags_sbb<uint##N##_t>(a, b, c);                                                                \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_cmp##N(uint##N##_t a, uint##N##_t b) { return sc_flags_sub<uint##N##_t>(a, b); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_neg##N(uint##N##_t a) { return sc_flags_neg<uint##N##_t>(a); }               \
    SC_ALWAYS_INLINE uint64_t sc_flags_logic##N(uint##N##_t r) { return sc_flags_logic<uint##N##_t>(r); }           \
    SC_ALWAYS_INLINE uint64_t sc_flags_inc##N(uint##N##_t a, uint64_t old) { return sc_flags_inc<uint##N##_t>(a, old); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_dec##N(uint##N##_t a, uint64_t old) { return sc_flags_dec<uint##N##_t>(a, old); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_shl##N(uint##N##_t a, unsigned c, uint64_t old) {                          \
        return sc_flags_shl<uint##N##_t>(a, c, old);                                                              \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_shr##N(uint##N##_t a, unsigned c, uint64_t old) {                          \
        return sc_flags_shr<uint##N##_t>(a, c, old);                                                              \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_sar##N(uint##N##_t a, unsigned c, uint64_t old) {                          \
        return sc_flags_sar<uint##N##_t>(a, c, old);                                                              \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_rol##N(uint##N##_t a, unsigned c, uint64_t old) {                          \
        return sc_flags_rol<uint##N##_t>(a, c, old);                                                              \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_ror##N(uint##N##_t a, unsigned c, uint64_t old) {                          \
        return sc_flags_ror<uint##N##_t>(a, c, old);                                                              \
    }                                                                                                             \
    SC_ALWAYS_INLINE uint64_t sc_flags_imul##N(uint##N##_t a, uint##N##_t b) { return sc_flags_imul<uint##N##_t>(a, b); } \
    SC_ALWAYS_INLINE uint64_t sc_flags_mul##N(uint##N##_t a, uint##N##_t b) { return sc_flags_mul<uint##N##_t>(a, b); }

SC_FLAGS_WIDTH(8)
SC_FLAGS_WIDTH(16)
SC_FLAGS_WIDTH(32)
SC_FLAGS_WIDTH(64)
#undef SC_FLAGS_WIDTH

#endif /* SC_FLAGS_H */
