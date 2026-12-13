/*
 * sc_lift_ops.h — helpers inline do código levantado pelo lifter (sc-recomp lift, Fase 2).
 *
 * Complementa sc_mem.h (memória, D5), sc_fp.h (FP/MXCSR, D2), sc_flags.h (RFLAGS, D2) e
 * sc_runtime.h (dispatch/pilha, D4/D6). Tudo aqui é sem UB:
 *  - lanes de XMM só por memcpy (nunca type punning entre membros da union ScXmm);
 *  - aritmética inteira em tipos sem sinal; conversões unsigned→signed só onde o C++20 as define
 *    (módulo 2^N); divisões testam #DE antes de dividir (nunca INT_MIN / -1);
 *  - 128 bits via __int128 marcado com __extension__ (passa -Wpedantic).
 *
 * Endereços RIP-relativos: o lifter emite sc_img(ctx, off) = ctx->image_base_host + off, com
 * `off` relativo a image_base (0x100000000), como em fixups.bin (D3).
 */
#ifndef SC_LIFT_OPS_H
#define SC_LIFT_OPS_H

#include <cstdint>
#include <cstring>
#include <type_traits>

#include "sc_cpu_ctx.h"
#include "sc_flags.h"
#include "sc_fp.h"
#include "sc_mem.h"
#include "sc_runtime.h"

__extension__ typedef unsigned __int128 sc_u128;
__extension__ typedef __int128 sc_i128;

/* ---- endereço da imagem (D3) ------------------------------------------------------------------ */

SC_ALWAYS_INLINE uint64_t sc_img(const CpuCtx *ctx, uint64_t image_offset) {
    return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ctx->image_base_host)) + image_offset;
}

/* ---- RFLAGS a partir dos locais do código levantado -------------------------------------------- */

SC_ALWAYS_INLINE uint64_t sc_flags_pack(bool cf, bool pf, bool af, bool zf, bool sf, bool of) {
    return (cf ? SC_CF : 0) | (pf ? SC_PF : 0) | (af ? SC_AF : 0) | (zf ? SC_ZF : 0) | (sf ? SC_SF : 0) | (of ? SC_OF : 0);
}

/* ---- sinal --------------------------------------------------------------------------------------- */

SC_ALWAYS_INLINE uint16_t sc_sext8_16(uint8_t v) { return static_cast<uint16_t>(static_cast<int16_t>(static_cast<int8_t>(v))); }
SC_ALWAYS_INLINE uint32_t sc_sext8_32(uint8_t v) { return static_cast<uint32_t>(static_cast<int32_t>(static_cast<int8_t>(v))); }
SC_ALWAYS_INLINE uint64_t sc_sext8_64(uint8_t v) { return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int8_t>(v))); }
SC_ALWAYS_INLINE uint32_t sc_sext16_32(uint16_t v) { return static_cast<uint32_t>(static_cast<int32_t>(static_cast<int16_t>(v))); }
SC_ALWAYS_INLINE uint64_t sc_sext16_64(uint16_t v) { return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int16_t>(v))); }
SC_ALWAYS_INLINE uint64_t sc_sext32_64(uint32_t v) { return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int32_t>(v))); }

/* ---- bswap / bsf / bsr ------------------------------------------------------------------------- */

SC_ALWAYS_INLINE uint32_t sc_bswap32(uint32_t v) { return __builtin_bswap32(v); }
SC_ALWAYS_INLINE uint64_t sc_bswap64(uint64_t v) { return __builtin_bswap64(v); }
/* Fonte 0: destino inalterado (comportamento AMD/Intel observado; Intel documenta "indefinido"). */
template <class T> SC_ALWAYS_INLINE T sc_bsf(T src, T old) {
    return src == 0 ? old : static_cast<T>(__builtin_ctzll(static_cast<uint64_t>(src)));
}
template <class T> SC_ALWAYS_INLINE T sc_bsr(T src, T old) {
    return src == 0 ? old : static_cast<T>(63 - __builtin_clzll(static_cast<uint64_t>(src)));
}

/* ---- shld / shrd (32/64 bits; contagem & 31 / & 63) ------------------------------------------------
 * Contagem mascarada 0: destino e flags inalterados. CF = último bit que saiu do destino;
 * OF = mudança do bit de sinal (definida só para contagem 1; aqui a mesma fórmula); AF = 0. */
template <class T> SC_ALWAYS_INLINE T sc_shld(T d, T s, unsigned count) {
    static_assert(sizeof(T) >= 4, "shld de 16 bits não suportado");
    constexpr unsigned N = sizeof(T) * 8;
    const unsigned c = count & (N == 64 ? 63u : 31u);
    if (c == 0) return d;
    return static_cast<T>((static_cast<uint64_t>(d) << c) | (static_cast<uint64_t>(s) >> (N - c)));
}
template <class T> SC_ALWAYS_INLINE T sc_shrd(T d, T s, unsigned count) {
    static_assert(sizeof(T) >= 4, "shrd de 16 bits não suportado");
    constexpr unsigned N = sizeof(T) * 8;
    const unsigned c = count & (N == 64 ? 63u : 31u);
    if (c == 0) return d;
    return static_cast<T>((static_cast<uint64_t>(d) >> c) | (static_cast<uint64_t>(s) << (N - c)));
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_shld(T d, T s, unsigned count, uint64_t old) {
    constexpr unsigned N = sizeof(T) * 8;
    const unsigned c = count & (N == 64 ? 63u : 31u);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_shld<T>(d, s, c);
    const uint64_t cf = (static_cast<uint64_t>(d) >> (N - c)) & 1u;
    const uint64_t of = ((static_cast<uint64_t>(r) ^ static_cast<uint64_t>(d)) >> (N - 1)) & 1u;
    return (cf ? SC_CF : 0) | (of ? SC_OF : 0) | sc_szp<T>(r);
}
template <class T> SC_ALWAYS_INLINE uint64_t sc_flags_shrd(T d, T s, unsigned count, uint64_t old) {
    constexpr unsigned N = sizeof(T) * 8;
    const unsigned c = count & (N == 64 ? 63u : 31u);
    if (c == 0) return old & SC_STATUS_FLAGS;
    const T r = sc_shrd<T>(d, s, c);
    const uint64_t cf = (static_cast<uint64_t>(d) >> (c - 1)) & 1u;
    const uint64_t of = ((static_cast<uint64_t>(r) ^ static_cast<uint64_t>(d)) >> (N - 1)) & 1u;
    return (cf ? SC_CF : 0) | (of ? SC_OF : 0) | sc_szp<T>(r);
}

/* ---- mul / imul de um operando (metade alta) ---------------------------------------------------- */

SC_ALWAYS_INLINE uint64_t sc_mulhi_u64(uint64_t a, uint64_t b) {
    return static_cast<uint64_t>((static_cast<sc_u128>(a) * static_cast<sc_u128>(b)) >> 64);
}
SC_ALWAYS_INLINE uint64_t sc_mulhi_s64(uint64_t a, uint64_t b) {
    /* produto com sinal de 128 bits sem overflow: |a·b| ≤ 2^126 */
    const sc_i128 p = static_cast<sc_i128>(static_cast<int64_t>(a)) * static_cast<sc_i128>(static_cast<int64_t>(b));
    return static_cast<uint64_t>(static_cast<sc_u128>(p) >> 64);
}
SC_ALWAYS_INLINE uint64_t sc_mul_s32_wide(uint32_t a, uint32_t b) {
    return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int32_t>(a)) * static_cast<int64_t>(static_cast<int32_t>(b)));
}
SC_ALWAYS_INLINE uint32_t sc_mul_s16_wide(uint16_t a, uint16_t b) {
    return static_cast<uint32_t>(static_cast<int32_t>(static_cast<int16_t>(a)) * static_cast<int32_t>(static_cast<int16_t>(b)));
}
SC_ALWAYS_INLINE uint16_t sc_mul_s8_wide(uint8_t a, uint8_t b) {
    return static_cast<uint16_t>(static_cast<int32_t>(static_cast<int8_t>(a)) * static_cast<int32_t>(static_cast<int8_t>(b)));
}

/* ---- div / idiv (#DE → sc_trap_divide) ----------------------------------------------------------
 * Dividendo = hi:lo (2N bits), divisor N bits. Grava quociente/resto nos ponteiros. */

SC_ALWAYS_INLINE void sc_div_u8(CpuCtx *ctx, uint64_t site, uint16_t n, uint8_t d, uint8_t *q, uint8_t *r) {
    if (d == 0 || n / d > 0xFFu) sc_trap_divide(ctx, site);
    *q = static_cast<uint8_t>(n / d);
    *r = static_cast<uint8_t>(n % d);
}
SC_ALWAYS_INLINE void sc_div_u16(CpuCtx *ctx, uint64_t site, uint16_t hi, uint16_t lo, uint16_t d, uint16_t *q, uint16_t *r) {
    const uint32_t n = (static_cast<uint32_t>(hi) << 16) | lo;
    if (d == 0 || n / d > 0xFFFFu) sc_trap_divide(ctx, site);
    *q = static_cast<uint16_t>(n / d);
    *r = static_cast<uint16_t>(n % d);
}
SC_ALWAYS_INLINE void sc_div_u32(CpuCtx *ctx, uint64_t site, uint32_t hi, uint32_t lo, uint32_t d, uint32_t *q, uint32_t *r) {
    const uint64_t n = (static_cast<uint64_t>(hi) << 32) | lo;
    if (d == 0 || n / d > 0xFFFFFFFFull) sc_trap_divide(ctx, site);
    *q = static_cast<uint32_t>(n / d);
    *r = static_cast<uint32_t>(n % d);
}
SC_ALWAYS_INLINE void sc_div_u64(CpuCtx *ctx, uint64_t site, uint64_t hi, uint64_t lo, uint64_t d, uint64_t *q, uint64_t *r) {
    const sc_u128 n = (static_cast<sc_u128>(hi) << 64) | lo;
    if (d == 0 || hi >= d) sc_trap_divide(ctx, site); /* hi >= d ⇔ quociente >= 2^64 */
    *q = static_cast<uint64_t>(n / d);
    *r = static_cast<uint64_t>(n % d);
}
SC_ALWAYS_INLINE void sc_idiv_s8(CpuCtx *ctx, uint64_t site, uint16_t nu, uint8_t du, uint8_t *q, uint8_t *r) {
    const int32_t n = static_cast<int16_t>(nu), d = static_cast<int8_t>(du);
    if (d == 0) sc_trap_divide(ctx, site);
    const int32_t qq = n / d; /* int32: sem overflow para |n| ≤ 2^15 */
    if (qq < -128 || qq > 127) sc_trap_divide(ctx, site);
    *q = static_cast<uint8_t>(qq);
    *r = static_cast<uint8_t>(n % d);
}
SC_ALWAYS_INLINE void sc_idiv_s16(CpuCtx *ctx, uint64_t site, uint16_t hi, uint16_t lo, uint16_t du, uint16_t *q, uint16_t *r) {
    const int64_t n = static_cast<int32_t>((static_cast<uint32_t>(hi) << 16) | lo);
    const int64_t d = static_cast<int16_t>(du);
    if (d == 0) sc_trap_divide(ctx, site);
    const int64_t qq = n / d;
    if (qq < -32768 || qq > 32767) sc_trap_divide(ctx, site);
    *q = static_cast<uint16_t>(qq);
    *r = static_cast<uint16_t>(n % d);
}
SC_ALWAYS_INLINE void sc_idiv_s32(CpuCtx *ctx, uint64_t site, uint32_t hi, uint32_t lo, uint32_t du, uint32_t *q, uint32_t *r) {
    const int64_t n = static_cast<int64_t>((static_cast<uint64_t>(hi) << 32) | lo);
    const int64_t d = static_cast<int32_t>(du);
    if (d == 0 || (d == -1 && n == INT64_MIN)) sc_trap_divide(ctx, site);
    const int64_t qq = n / d;
    if (qq < INT32_MIN || qq > INT32_MAX) sc_trap_divide(ctx, site);
    *q = static_cast<uint32_t>(qq);
    *r = static_cast<uint32_t>(n % d);
}
SC_ALWAYS_INLINE void sc_idiv_s64(CpuCtx *ctx, uint64_t site, uint64_t hi, uint64_t lo, uint64_t du, uint64_t *q, uint64_t *r) {
    const sc_u128 nu = (static_cast<sc_u128>(hi) << 64) | lo;
    const sc_i128 n = static_cast<sc_i128>(nu);
    const sc_i128 d = static_cast<int64_t>(du);
    if (d == 0 || (d == -1 && nu == (static_cast<sc_u128>(1) << 127))) sc_trap_divide(ctx, site);
    const sc_i128 qq = n / d;
    if (qq < INT64_MIN || qq > INT64_MAX) sc_trap_divide(ctx, site);
    *q = static_cast<uint64_t>(static_cast<int64_t>(qq));
    *r = static_cast<uint64_t>(static_cast<int64_t>(n % d));
}

/* ---- lanes de XMM (memcpy) ---------------------------------------------------------------------- */

SC_ALWAYS_INLINE uint8_t sc_xu8(const ScXmm &x, unsigned i) { return x.u8[i & 15]; }
SC_ALWAYS_INLINE uint16_t sc_xu16(const ScXmm &x, unsigned i) { uint16_t v; std::memcpy(&v, x.u8 + 2 * (i & 7), 2); return v; }
SC_ALWAYS_INLINE uint32_t sc_xu32(const ScXmm &x, unsigned i) { uint32_t v; std::memcpy(&v, x.u8 + 4 * (i & 3), 4); return v; }
SC_ALWAYS_INLINE uint64_t sc_xu64(const ScXmm &x, unsigned i) { uint64_t v; std::memcpy(&v, x.u8 + 8 * (i & 1), 8); return v; }
SC_ALWAYS_INLINE float sc_xf32(const ScXmm &x, unsigned i) { float v; std::memcpy(&v, x.u8 + 4 * (i & 3), 4); return v; }
SC_ALWAYS_INLINE double sc_xf64(const ScXmm &x, unsigned i) { double v; std::memcpy(&v, x.u8 + 8 * (i & 1), 8); return v; }

SC_ALWAYS_INLINE ScXmm sc_xset_u8(ScXmm x, unsigned i, uint8_t v) { x.u8[i & 15] = v; return x; }
SC_ALWAYS_INLINE ScXmm sc_xset_u16(ScXmm x, unsigned i, uint16_t v) { std::memcpy(x.u8 + 2 * (i & 7), &v, 2); return x; }
SC_ALWAYS_INLINE ScXmm sc_xset_u32(ScXmm x, unsigned i, uint32_t v) { std::memcpy(x.u8 + 4 * (i & 3), &v, 4); return x; }
SC_ALWAYS_INLINE ScXmm sc_xset_u64(ScXmm x, unsigned i, uint64_t v) { std::memcpy(x.u8 + 8 * (i & 1), &v, 8); return x; }
SC_ALWAYS_INLINE ScXmm sc_xset_f32(ScXmm x, unsigned i, float v) { std::memcpy(x.u8 + 4 * (i & 3), &v, 4); return x; }
SC_ALWAYS_INLINE ScXmm sc_xset_f64(ScXmm x, unsigned i, double v) { std::memcpy(x.u8 + 8 * (i & 1), &v, 8); return x; }

SC_ALWAYS_INLINE ScXmm sc_xmm_u64x2(uint64_t lo, uint64_t hi) {
    ScXmm x;
    std::memcpy(x.u8, &lo, 8);
    std::memcpy(x.u8 + 8, &hi, 8);
    return x;
}
SC_ALWAYS_INLINE ScXmm sc_xmm_from_u32(uint32_t lo) { return sc_xmm_u64x2(lo, 0); } /* zera bits 32..127 */
SC_ALWAYS_INLINE ScXmm sc_xmm_from_u64(uint64_t lo) { return sc_xmm_u64x2(lo, 0); } /* zera bits 64..127 */

/* ---- lógica 128 bits ----------------------------------------------------------------------------- */

SC_ALWAYS_INLINE ScXmm sc_pand(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 0) & sc_xu64(b, 0), sc_xu64(a, 1) & sc_xu64(b, 1)); }
SC_ALWAYS_INLINE ScXmm sc_por(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 0) | sc_xu64(b, 0), sc_xu64(a, 1) | sc_xu64(b, 1)); }
SC_ALWAYS_INLINE ScXmm sc_pxor(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 0) ^ sc_xu64(b, 0), sc_xu64(a, 1) ^ sc_xu64(b, 1)); }
/* andn: (~a) & b (a = destino) */
SC_ALWAYS_INLINE ScXmm sc_pandn(ScXmm a, ScXmm b) { return sc_xmm_u64x2(~sc_xu64(a, 0) & sc_xu64(b, 0), ~sc_xu64(a, 1) & sc_xu64(b, 1)); }

/* ---- shuffles / unpack (a = destino, b = fonte) -------------------------------------------------- */

SC_ALWAYS_INLINE ScXmm sc_pshufd(ScXmm b, uint8_t imm) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u32(r, i, sc_xu32(b, (imm >> (2 * i)) & 3u));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_pshuflw(ScXmm b, uint8_t imm) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u16(r, i, sc_xu16(b, (imm >> (2 * i)) & 3u));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_pshufhw(ScXmm b, uint8_t imm) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u16(r, 4 + i, sc_xu16(b, 4 + ((imm >> (2 * i)) & 3u)));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_shufps(ScXmm a, ScXmm b, uint8_t imm) {
    ScXmm r = a;
    r = sc_xset_u32(r, 0, sc_xu32(a, imm & 3u));
    r = sc_xset_u32(r, 1, sc_xu32(a, (imm >> 2) & 3u));
    r = sc_xset_u32(r, 2, sc_xu32(b, (imm >> 4) & 3u));
    r = sc_xset_u32(r, 3, sc_xu32(b, (imm >> 6) & 3u));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_shufpd(ScXmm a, ScXmm b, uint8_t imm) { return sc_xmm_u64x2(sc_xu64(a, imm & 1u), sc_xu64(b, (imm >> 1) & 1u)); }
SC_ALWAYS_INLINE ScXmm sc_unpcklps(ScXmm a, ScXmm b) {
    ScXmm r = a;
    r = sc_xset_u32(r, 0, sc_xu32(a, 0));
    r = sc_xset_u32(r, 1, sc_xu32(b, 0));
    r = sc_xset_u32(r, 2, sc_xu32(a, 1));
    r = sc_xset_u32(r, 3, sc_xu32(b, 1));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_unpckhps(ScXmm a, ScXmm b) {
    ScXmm r = a;
    r = sc_xset_u32(r, 0, sc_xu32(a, 2));
    r = sc_xset_u32(r, 1, sc_xu32(b, 2));
    r = sc_xset_u32(r, 2, sc_xu32(a, 3));
    r = sc_xset_u32(r, 3, sc_xu32(b, 3));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_unpcklpd(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 0), sc_xu64(b, 0)); }
SC_ALWAYS_INLINE ScXmm sc_unpckhpd(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 1), sc_xu64(b, 1)); }
SC_ALWAYS_INLINE ScXmm sc_movlhps(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(a, 0), sc_xu64(b, 0)); }
SC_ALWAYS_INLINE ScXmm sc_movhlps(ScXmm a, ScXmm b) { return sc_xmm_u64x2(sc_xu64(b, 1), sc_xu64(a, 1)); }
SC_ALWAYS_INLINE ScXmm sc_movsldup(ScXmm b) {
    ScXmm r = b;
    r = sc_xset_u32(r, 1, sc_xu32(b, 0));
    r = sc_xset_u32(r, 3, sc_xu32(b, 2));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_movshdup(ScXmm b) {
    ScXmm r = b;
    r = sc_xset_u32(r, 0, sc_xu32(b, 1));
    r = sc_xset_u32(r, 2, sc_xu32(b, 3));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_movddup(uint64_t lo) { return sc_xmm_u64x2(lo, lo); }

/* punpckl/h{bw,wd,dq,qdq}: intercala as metades baixas/altas de a e b. */
#define SC_PUNPCK(name, get, set, n, half)                                    \
    SC_ALWAYS_INLINE ScXmm name(ScXmm a, ScXmm b) {                           \
        ScXmm r = a;                                                          \
        for (unsigned i = 0; i < (n) / 2; ++i) {                              \
            r = set(r, 2 * i, get(a, (half) * ((n) / 2) + i));                \
            r = set(r, 2 * i + 1, get(b, (half) * ((n) / 2) + i));            \
        }                                                                     \
        return r;                                                             \
    }
SC_PUNPCK(sc_punpcklbw, sc_xu8, sc_xset_u8, 16, 0)
SC_PUNPCK(sc_punpckhbw, sc_xu8, sc_xset_u8, 16, 1)
SC_PUNPCK(sc_punpcklwd, sc_xu16, sc_xset_u16, 8, 0)
SC_PUNPCK(sc_punpckhwd, sc_xu16, sc_xset_u16, 8, 1)
SC_PUNPCK(sc_punpckldq, sc_xu32, sc_xset_u32, 4, 0)
SC_PUNPCK(sc_punpckhdq, sc_xu32, sc_xset_u32, 4, 1)
SC_PUNPCK(sc_punpcklqdq, sc_xu64, sc_xset_u64, 2, 0)
SC_PUNPCK(sc_punpckhqdq, sc_xu64, sc_xset_u64, 2, 1)
#undef SC_PUNPCK

/* ---- inteiros empacotados --------------------------------------------------------------------- */

#define SC_PLANES(name, get, set, T, n, expr)                                 \
    SC_ALWAYS_INLINE ScXmm name(ScXmm a, ScXmm b) {                           \
        ScXmm r = a;                                                          \
        for (unsigned i = 0; i < (n); ++i) {                                  \
            const T x = get(a, i), y = get(b, i);                             \
            r = set(r, i, static_cast<T>(expr));                              \
        }                                                                     \
        return r;                                                             \
    }
SC_PLANES(sc_paddb, sc_xu8, sc_xset_u8, uint8_t, 16, x + y)
SC_PLANES(sc_paddw, sc_xu16, sc_xset_u16, uint16_t, 8, x + y)
SC_PLANES(sc_paddd, sc_xu32, sc_xset_u32, uint32_t, 4, x + y)
SC_PLANES(sc_paddq, sc_xu64, sc_xset_u64, uint64_t, 2, x + y)
SC_PLANES(sc_psubb, sc_xu8, sc_xset_u8, uint8_t, 16, x - y)
SC_PLANES(sc_psubw, sc_xu16, sc_xset_u16, uint16_t, 8, x - y)
SC_PLANES(sc_psubd, sc_xu32, sc_xset_u32, uint32_t, 4, x - y)
SC_PLANES(sc_psubq, sc_xu64, sc_xset_u64, uint64_t, 2, x - y)
SC_PLANES(sc_pcmpeqb, sc_xu8, sc_xset_u8, uint8_t, 16, x == y ? 0xFFu : 0u)
SC_PLANES(sc_pcmpeqw, sc_xu16, sc_xset_u16, uint16_t, 8, x == y ? 0xFFFFu : 0u)
SC_PLANES(sc_pcmpeqd, sc_xu32, sc_xset_u32, uint32_t, 4, x == y ? 0xFFFFFFFFu : 0u)
SC_PLANES(sc_pcmpgtb, sc_xu8, sc_xset_u8, uint8_t, 16, static_cast<int8_t>(x) > static_cast<int8_t>(y) ? 0xFFu : 0u)
SC_PLANES(sc_pcmpgtw, sc_xu16, sc_xset_u16, uint16_t, 8, static_cast<int16_t>(x) > static_cast<int16_t>(y) ? 0xFFFFu : 0u)
SC_PLANES(sc_pcmpgtd, sc_xu32, sc_xset_u32, uint32_t, 4, static_cast<int32_t>(x) > static_cast<int32_t>(y) ? 0xFFFFFFFFu : 0u)
SC_PLANES(sc_pminub, sc_xu8, sc_xset_u8, uint8_t, 16, x < y ? x : y)
SC_PLANES(sc_pmaxub, sc_xu8, sc_xset_u8, uint8_t, 16, x > y ? x : y)
SC_PLANES(sc_pmullw, sc_xu16, sc_xset_u16, uint16_t, 8, static_cast<uint32_t>(x) * static_cast<uint32_t>(y))
SC_PLANES(sc_pmulhw, sc_xu16, sc_xset_u16, uint16_t, 8, sc_mul_s16_wide(x, y) >> 16)
#undef SC_PLANES

template <class S, class U>
SC_ALWAYS_INLINE U sc_sat_signed(int32_t v) {
    constexpr int32_t lo = sizeof(S) == 1 ? -128 : -32768;
    constexpr int32_t hi = sizeof(S) == 1 ? 127 : 32767;
    return static_cast<U>(static_cast<S>(v < lo ? lo : (v > hi ? hi : v)));
}
SC_ALWAYS_INLINE ScXmm sc_paddsw(ScXmm a, ScXmm b) {
    ScXmm r = a;
    for (unsigned i = 0; i < 8; ++i)
        r = sc_xset_u16(r, i, sc_sat_signed<int16_t, uint16_t>(int32_t(int16_t(sc_xu16(a, i))) + int32_t(int16_t(sc_xu16(b, i)))));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_psubsw(ScXmm a, ScXmm b) {
    ScXmm r = a;
    for (unsigned i = 0; i < 8; ++i)
        r = sc_xset_u16(r, i, sc_sat_signed<int16_t, uint16_t>(int32_t(int16_t(sc_xu16(a, i))) - int32_t(int16_t(sc_xu16(b, i)))));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_packsswb(ScXmm a, ScXmm b) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    for (unsigned i = 0; i < 8; ++i) r = sc_xset_u8(r, i, sc_sat_signed<int8_t, uint8_t>(int16_t(sc_xu16(a, i))));
    for (unsigned i = 0; i < 8; ++i) r = sc_xset_u8(r, 8 + i, sc_sat_signed<int8_t, uint8_t>(int16_t(sc_xu16(b, i))));
    return r;
}
SC_ALWAYS_INLINE uint8_t sc_sat_u8(int32_t v) { return static_cast<uint8_t>(v < 0 ? 0 : (v > 255 ? 255 : v)); }
SC_ALWAYS_INLINE ScXmm sc_packuswb(ScXmm a, ScXmm b) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    for (unsigned i = 0; i < 8; ++i) r = sc_xset_u8(r, i, sc_sat_u8(int16_t(sc_xu16(a, i))));
    for (unsigned i = 0; i < 8; ++i) r = sc_xset_u8(r, 8 + i, sc_sat_u8(int16_t(sc_xu16(b, i))));
    return r;
}

/* Shifts por lane; contagem = 64 bits baixos da fonte (xmm/m128) ou imm8. Contagem >= largura:
 * lógico → 0; aritmético → bit de sinal replicado. */
#define SC_PSHIFT(name, get, set, T, n, bits, op)                                         \
    SC_ALWAYS_INLINE ScXmm name(ScXmm a, uint64_t count) {                                \
        ScXmm r = a;                                                                      \
        for (unsigned i = 0; i < (n); ++i) r = set(r, i, op(get(a, i), count, bits));     \
        return r;                                                                         \
    }
template <class T> SC_ALWAYS_INLINE T sc_lane_shl(T v, uint64_t c, unsigned bits) {
    return c >= bits ? T(0) : static_cast<T>(static_cast<uint64_t>(v) << c);
}
template <class T> SC_ALWAYS_INLINE T sc_lane_shr(T v, uint64_t c, unsigned bits) {
    return c >= bits ? T(0) : static_cast<T>(static_cast<uint64_t>(v) >> c);
}
template <class T> SC_ALWAYS_INLINE T sc_lane_sar(T v, uint64_t c, unsigned bits) {
    const int64_t s = static_cast<std::make_signed_t<T>>(v);
    return static_cast<T>(static_cast<uint64_t>(s >> (c >= bits ? bits - 1 : c)));
}
SC_PSHIFT(sc_psllw, sc_xu16, sc_xset_u16, uint16_t, 8, 16, sc_lane_shl)
SC_PSHIFT(sc_pslld, sc_xu32, sc_xset_u32, uint32_t, 4, 32, sc_lane_shl)
SC_PSHIFT(sc_psllq, sc_xu64, sc_xset_u64, uint64_t, 2, 64, sc_lane_shl)
SC_PSHIFT(sc_psrlw, sc_xu16, sc_xset_u16, uint16_t, 8, 16, sc_lane_shr)
SC_PSHIFT(sc_psrld, sc_xu32, sc_xset_u32, uint32_t, 4, 32, sc_lane_shr)
SC_PSHIFT(sc_psrlq, sc_xu64, sc_xset_u64, uint64_t, 2, 64, sc_lane_shr)
SC_PSHIFT(sc_psraw, sc_xu16, sc_xset_u16, uint16_t, 8, 16, sc_lane_sar)
SC_PSHIFT(sc_psrad, sc_xu32, sc_xset_u32, uint32_t, 4, 32, sc_lane_sar)
#undef SC_PSHIFT
/* pshufb (SSSE3): r[i] = b[i] & 0x80 ? 0 : a[b[i] & 15]. */
SC_ALWAYS_INLINE ScXmm sc_pshufb(ScXmm a, ScXmm b) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    for (unsigned i = 0; i < 16; ++i) r.u8[i] = (b.u8[i] & 0x80u) ? 0 : a.u8[b.u8[i] & 15u];
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_pslldq(ScXmm a, uint8_t n) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    for (unsigned i = 0; i < 16; ++i) r.u8[i] = (n > 15 || i < n) ? 0 : a.u8[i - n];
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_psrldq(ScXmm a, uint8_t n) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    for (unsigned i = 0; i < 16; ++i) r.u8[i] = (n > 15 || i + n > 15) ? 0 : a.u8[i + n];
    return r;
}
SC_ALWAYS_INLINE uint32_t sc_pmovmskb(ScXmm a) {
    uint32_t m = 0;
    for (unsigned i = 0; i < 16; ++i) m |= static_cast<uint32_t>(a.u8[i] >> 7) << i;
    return m;
}
SC_ALWAYS_INLINE uint32_t sc_movmskps(ScXmm a) {
    uint32_t m = 0;
    for (unsigned i = 0; i < 4; ++i) m |= (sc_xu32(a, i) >> 31) << i;
    return m;
}
SC_ALWAYS_INLINE uint32_t sc_movmskpd(ScXmm a) {
    return static_cast<uint32_t>((sc_xu64(a, 0) >> 63) | ((sc_xu64(a, 1) >> 63) << 1));
}

/* ---- comparações FP com predicado (cmpss/cmpsd/cmpps/cmppd), imm8 & 7 ---------------------------
 * 0 eq, 1 lt, 2 le, 3 unord, 4 neq, 5 nlt, 6 nle, 7 ord; DAZ aplicado às entradas. */
template <class F> SC_ALWAYS_INLINE bool sc_fp_pred(F a, F b, uint8_t imm) {
    switch (imm & 7u) {
    case 0: return a == b;
    case 1: return a < b;
    case 2: return a <= b;
    case 3: return a != a || b != b;
    case 4: return !(a == b);
    case 5: return !(a < b);
    case 6: return !(a <= b);
    default: return a == a && b == b;
    }
}
SC_ALWAYS_INLINE uint32_t sc_cmpss_mask(float a, float b, uint8_t imm, uint32_t m) {
    return sc_fp_pred(sc_daz_f32(a, m), sc_daz_f32(b, m), imm) ? 0xFFFFFFFFu : 0u;
}
SC_ALWAYS_INLINE uint64_t sc_cmpsd_mask(double a, double b, uint8_t imm, uint32_t m) {
    return sc_fp_pred(sc_daz_f64(a, m), sc_daz_f64(b, m), imm) ? ~0ull : 0ull;
}
SC_ALWAYS_INLINE ScXmm sc_cmpps(ScXmm a, ScXmm b, uint8_t imm, uint32_t m) {
    ScXmm r = a;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u32(r, i, sc_cmpss_mask(sc_xf32(a, i), sc_xf32(b, i), imm, m));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_cmppd(ScXmm a, ScXmm b, uint8_t imm, uint32_t m) {
    return sc_xmm_u64x2(sc_cmpsd_mask(sc_xf64(a, 0), sc_xf64(b, 0), imm, m), sc_cmpsd_mask(sc_xf64(a, 1), sc_xf64(b, 1), imm, m));
}

/* ---- conversões empacotadas -------------------------------------------------------------------- */

SC_ALWAYS_INLINE ScXmm sc_cvtdq2ps(ScXmm b) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_f32(r, i, sc_cvtsi2ss32(static_cast<int32_t>(sc_xu32(b, i))));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_cvttps2dq(ScXmm b, uint32_t m) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u32(r, i, static_cast<uint32_t>(sc_cvttss2si32(sc_xf32(b, i), m)));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_cvtps2dq(ScXmm b, uint32_t m) {
    ScXmm r = b;
    for (unsigned i = 0; i < 4; ++i) r = sc_xset_u32(r, i, static_cast<uint32_t>(sc_cvtss2si32(sc_xf32(b, i), m)));
    return r;
}
/* cvtps2pd xmm, xmm/m64: entrada = 2 floats baixos (u64). */
SC_ALWAYS_INLINE ScXmm sc_cvtps2pd(uint64_t lo2, uint32_t m) {
    float f[2];
    std::memcpy(f, &lo2, 8);
    ScXmm r = sc_xmm_u64x2(0, 0);
    r = sc_xset_f64(r, 0, sc_cvtss2sd(f[0], m));
    r = sc_xset_f64(r, 1, sc_cvtss2sd(f[1], m));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_cvtpd2ps(ScXmm b, uint32_t m) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    r = sc_xset_f32(r, 0, sc_cvtsd2ss(sc_xf64(b, 0), m));
    r = sc_xset_f32(r, 1, sc_cvtsd2ss(sc_xf64(b, 1), m));
    return r;
}
SC_ALWAYS_INLINE ScXmm sc_cvtdq2pd(uint64_t lo2) {
    ScXmm r = sc_xmm_u64x2(0, 0);
    r = sc_xset_f64(r, 0, sc_cvtsi2sd32(static_cast<int32_t>(static_cast<uint32_t>(lo2))));
    r = sc_xset_f64(r, 1, sc_cvtsi2sd32(static_cast<int32_t>(static_cast<uint32_t>(lo2 >> 32))));
    return r;
}

/* ---- MMX (D2: mm0..mm7 = CpuCtx::mm[], 64 bits sem aliasing com a pilha x87) --------------------
 * Lanes de um uint64_t por deslocamento (little-endian: lane 0 = bits baixos), sem UB. `a` é o
 * destino (1º operando), `b` a fonte. Formas presentes no binário: VP6/RWMovie e SPGraphics. */

SC_ALWAYS_INLINE uint64_t sc_mm_lane(uint64_t x, unsigned bits, unsigned i) {
    return (x >> (bits * i)) & (bits == 64 ? ~0ull : ((1ull << bits) - 1u));
}
SC_ALWAYS_INLINE uint64_t sc_mm_put(uint64_t r, unsigned bits, unsigned i, uint64_t v) {
    const uint64_t m = (bits == 64 ? ~0ull : ((1ull << bits) - 1u)) << (bits * i);
    return (r & ~m) | ((v << (bits * i)) & m);
}
SC_ALWAYS_INLINE uint64_t sc_mmx_pminub(uint64_t a, uint64_t b) {
    uint64_t r = 0;
    for (unsigned i = 0; i < 8; ++i) {
        const uint64_t x = sc_mm_lane(a, 8, i), y = sc_mm_lane(b, 8, i);
        r = sc_mm_put(r, 8, i, x < y ? x : y);
    }
    return r;
}
SC_ALWAYS_INLINE uint64_t sc_mmx_pmaxub(uint64_t a, uint64_t b) {
    uint64_t r = 0;
    for (unsigned i = 0; i < 8; ++i) {
        const uint64_t x = sc_mm_lane(a, 8, i), y = sc_mm_lane(b, 8, i);
        r = sc_mm_put(r, 8, i, x > y ? x : y);
    }
    return r;
}
/* paddw: soma modular por lane de 16 bits. */
SC_ALWAYS_INLINE uint64_t sc_mmx_paddw(uint64_t a, uint64_t b) {
    uint64_t r = 0;
    for (unsigned i = 0; i < 4; ++i) r = sc_mm_put(r, 16, i, sc_mm_lane(a, 16, i) + sc_mm_lane(b, 16, i));
    return r;
}
/* packsswb / packuswb: 4 words de a → bytes 0..3, 4 words de b → bytes 4..7, com saturação
 * com sinal (−128..127) / sem sinal (0..255) a partir do word com sinal. */
SC_ALWAYS_INLINE uint64_t sc_mmx_packsswb(uint64_t a, uint64_t b) {
    uint64_t r = 0;
    for (unsigned i = 0; i < 4; ++i) {
        r = sc_mm_put(r, 8, i, sc_sat_signed<int8_t, uint8_t>(int16_t(uint16_t(sc_mm_lane(a, 16, i)))));
        r = sc_mm_put(r, 8, 4 + i, sc_sat_signed<int8_t, uint8_t>(int16_t(uint16_t(sc_mm_lane(b, 16, i)))));
    }
    return r;
}
SC_ALWAYS_INLINE uint64_t sc_mmx_packuswb(uint64_t a, uint64_t b) {
    uint64_t r = 0;
    for (unsigned i = 0; i < 4; ++i) {
        r = sc_mm_put(r, 8, i, sc_sat_u8(int16_t(uint16_t(sc_mm_lane(a, 16, i)))));
        r = sc_mm_put(r, 8, 4 + i, sc_sat_u8(int16_t(uint16_t(sc_mm_lane(b, 16, i)))));
    }
    return r;
}
/* punpckl/h{bw,wd,dq}: intercala as metades baixas (lanes 0..n/2−1) ou altas de a e b.
 * punpckl*: a fonte m32 (forma `mm, mm/m32`) só fornece a metade baixa; o lifter passa os 32
 * bits lidos em `b` (bits altos nunca usados). */
SC_ALWAYS_INLINE uint64_t sc_mmx_punpck(uint64_t a, uint64_t b, unsigned bits, unsigned high) {
    const unsigned half = 32 / bits;
    uint64_t r = 0;
    for (unsigned i = 0; i < half; ++i) {
        r = sc_mm_put(r, bits, 2 * i, sc_mm_lane(a, bits, high * half + i));
        r = sc_mm_put(r, bits, 2 * i + 1, sc_mm_lane(b, bits, high * half + i));
    }
    return r;
}
SC_ALWAYS_INLINE uint64_t sc_mmx_punpcklbw(uint64_t a, uint64_t b) { return sc_mmx_punpck(a, b, 8, 0); }
SC_ALWAYS_INLINE uint64_t sc_mmx_punpckhbw(uint64_t a, uint64_t b) { return sc_mmx_punpck(a, b, 8, 1); }
SC_ALWAYS_INLINE uint64_t sc_mmx_punpckhdq(uint64_t a, uint64_t b) { return sc_mmx_punpck(a, b, 32, 1); }

#endif /* SC_LIFT_OPS_H */
