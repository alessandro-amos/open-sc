/*
 * sc_rcp_rsqrt.h — modelo de rcpss/rcpps/rsqrtss/rsqrtps (D2) parametrizado por tabela.
 *
 * O resultado dessas 4 instruções é aproximado e muda entre Intel, AMD e Rosetta 2; a referência
 * única (D2) é o comportamento sob Rosetta 2, medido uma vez sobre TODAS as 2^32 entradas float e
 * guardado como tabela comprimida em sc_rcp_rsqrt_lut_data.h (gerado por
 * runtime/tools/sc_rcp_rsqrt_measure.cpp). Este header só tem o formato da tabela e o avaliador,
 * usado igualmente pelo runtime (sc_fp.h) e pela ferramenta de medição (que confere o modelo
 * contra o hardware, entrada por entrada).
 *
 * Modelo (entrada u = bits do float; s = sinal, e = expoente com viés, m = fração de 23 bits):
 *   0. Exceções: `runs` (ordenado por (mode, lo)) mapeia faixas [lo, hi] de entradas, por modo de
 *      MXCSR, para uma saída fixa. Cobrem tudo o que o modelo abaixo não reproduz; a ferramenta
 *      garante 0 divergência nas 2^32 entradas × 4 modos.
 *   1. NaN → `nan_mode` QUIET_SRC (u | bit quieto, como o SDM) ou FIXED (`nan_fixed`).
 *   2. ±0 → ±∞. ±∞: rcp → ±0; rsqrt(+∞) → +0, rsqrt(−∞) → `neg_out`.
 *   3. rsqrt de negativo não-zero (inclui denormal negativo tratado como valor) → `neg_out`
 *      (SDM: QNaN indefinido 0xFFC00000).
 *   4. Denormal: `den_in[mode]` AS_ZERO (SDM: tratado como ±0 → ±∞, com ou sem DAZ) ou AS_VALUE
 *      (normalizado e avaliado como os normais, com expoente efetivo < 1).
 *   5. Normal (ou denormal normalizado), expoente efetivo E: o resultado só depende dos `bits`
 *      bits altos da fração (e, no rsqrt, da paridade de E − 127). `lut[idx]` = bits do resultado
 *      para a entrada com o mesmo índice e expoente 127 (rsqrt: 127 + p, p = paridade). O expoente
 *      escala exatamente: rcp → e_out = e_lut − (E − 127); rsqrt → e_out = e_lut − (E − 127 − p)/2.
 *      rcp com e_out ≥ 255 → ±∞; e_out ≤ 0 (resultado tiny) → `tiny_out[mode]` FLUSH (±0, SDM:
 *      "tiny results are always flushed to 0.0") ou DENORMAL_TRUNC ((1.f_lut) >> (1 − e_out)).
 *
 * mode = (MXCSR.DAZ ? 1 : 0) | (MXCSR.FTZ ? 2 : 0). Tudo em inteiros: sem UB, sem FP do host.
 */
#ifndef SC_RCP_RSQRT_H
#define SC_RCP_RSQRT_H

#include <cstdint>

#ifndef SC_ALWAYS_INLINE
#define SC_ALWAYS_INLINE inline __attribute__((always_inline))
#endif

enum : uint8_t { SC_RCP_KIND_RCP = 0, SC_RCP_KIND_RSQRT = 1 };
enum : uint8_t { SC_RCP_NAN_QUIET_SRC = 0, SC_RCP_NAN_FIXED = 1 };
enum : uint8_t { SC_RCP_DEN_AS_ZERO = 0, SC_RCP_DEN_AS_VALUE = 1 };
enum : uint8_t { SC_RCP_TINY_FLUSH = 0, SC_RCP_TINY_DENORMAL_TRUNC = 1 };

inline constexpr uint32_t SC_RCP_MXCSR_DAZ = 0x0040u;
inline constexpr uint32_t SC_RCP_MXCSR_FTZ = 0x8000u;
/* MXCSR de cada modo medido (máscaras de exceção ligadas, arredondamento nearest). */
inline constexpr uint32_t SC_RCP_MODE_MXCSR[4] = {0x1F80u, 0x1FC0u, 0x9F80u, 0x9FC0u};

/* Faixa de exceção: entradas lo..hi (inclusivo) no modo `mode` → `out`. */
struct ScRcpRun {
    uint32_t mode, lo, hi, out;
};

struct ScRcpModel {
    uint8_t kind;         /* SC_RCP_KIND_* */
    uint8_t bits;         /* bits altos da fração que indexam a LUT (1..16) */
    uint8_t nan_mode;     /* SC_RCP_NAN_* */
    uint8_t den_in[4];    /* SC_RCP_DEN_*, por modo */
    uint8_t tiny_out[4];  /* SC_RCP_TINY_*, por modo (só rcp) */
    uint32_t nan_fixed;   /* saída de NaN com SC_RCP_NAN_FIXED */
    uint32_t neg_out;     /* rsqrt de negativo não-zero e de −∞ */
    const uint32_t *lut;  /* (rsqrt ? 2 : 1) << bits entradas */
    const ScRcpRun *runs; /* `nruns` faixas ordenadas por (mode, lo), sem sobreposição */
    uint32_t nruns;
};

SC_ALWAYS_INLINE unsigned sc_rcp_mode(uint32_t mxcsr) {
    return ((mxcsr & SC_RCP_MXCSR_DAZ) ? 1u : 0u) | ((mxcsr & SC_RCP_MXCSR_FTZ) ? 2u : 0u);
}

/* Busca binária nas exceções; devolve true e grava `out` se `u` cai numa faixa do modo. */
inline bool sc_rcp_find_run(const ScRcpModel &m, unsigned mode, uint32_t u, uint32_t *out) {
    uint32_t lo = 0, hi = m.nruns; /* primeiro índice com (mode, lo) > (mode, u) */
    while (lo < hi) {
        const uint32_t mid = lo + (hi - lo) / 2;
        const ScRcpRun &r = m.runs[mid];
        if (r.mode < mode || (r.mode == mode && r.lo <= u))
            lo = mid + 1;
        else
            hi = mid;
    }
    if (lo == 0) return false;
    const ScRcpRun &r = m.runs[lo - 1];
    if (r.mode != mode || u < r.lo || u > r.hi) return false;
    *out = r.out;
    return true;
}

/* Avalia o modelo sem as exceções (passo 0). Usado pela ferramenta para achar as exceções. */
inline uint32_t sc_rcp_model_eval_base(const ScRcpModel &m, uint32_t u, unsigned mode) {
    const uint32_t s = u & 0x80000000u;
    const uint32_t e = (u >> 23) & 0xFFu;
    uint32_t f = u & 0x007FFFFFu;
    const bool rsqrt = m.kind == SC_RCP_KIND_RSQRT;
    if (e == 0xFFu) {
        if (f != 0) return m.nan_mode == SC_RCP_NAN_QUIET_SRC ? (u | 0x00400000u) : m.nan_fixed;
        if (!rsqrt) return s;           /* rcp(±∞) = ±0 */
        return s ? m.neg_out : 0u;      /* rsqrt(+∞) = +0 */
    }
    if (e == 0 && f == 0) return s | 0x7F800000u; /* ±0 → ±∞ */
    if (e == 0 && m.den_in[mode] == SC_RCP_DEN_AS_ZERO) return s | 0x7F800000u;
    if (rsqrt && s) return m.neg_out;
    /* Expoente efetivo E (com viés) e fração normalizada. */
    int32_t E = static_cast<int32_t>(e);
    if (e == 0) {
        int p = 22; /* bit mais alto de f (f != 0) */
        while (!(f & (1u << p))) --p;
        f = (f << (23 - p)) & 0x007FFFFFu;
        E = p - 22; /* 1.f · 2^(p − 149) → viés: p − 149 + 127 */
    }
    const unsigned sh = 23u - m.bits;
    if (rsqrt) {
        const uint32_t par = static_cast<uint32_t>(E - 127) & 1u;
        const uint32_t ent = m.lut[(par << m.bits) | (f >> sh)];
        const int32_t k = (E - 127 - static_cast<int32_t>(par)) / 2; /* exato: numerador par */
        const int32_t eo = static_cast<int32_t>((ent >> 23) & 0xFFu) - k;
        /* |E − 127| ≤ 149 → eo ∈ [~50, ~200] para qualquer entrada finita positiva. */
        return (static_cast<uint32_t>(eo) << 23) | (ent & 0x007FFFFFu);
    }
    const uint32_t ent = m.lut[f >> sh];
    const int32_t eo = static_cast<int32_t>((ent >> 23) & 0xFFu) - (E - 127);
    if (eo >= 255) return s | 0x7F800000u;
    if (eo <= 0) {
        if (m.tiny_out[mode] == SC_RCP_TINY_FLUSH) return s;
        const int32_t shift = 1 - eo;
        if (shift > 24) return s;
        return s | ((0x00800000u | (ent & 0x007FFFFFu)) >> shift);
    }
    return s | (static_cast<uint32_t>(eo) << 23) | (ent & 0x007FFFFFu);
}

/* Resultado de rcpss/rsqrtss para a entrada `u` com o MXCSR dado (bits float). */
SC_ALWAYS_INLINE uint32_t sc_rcp_model_eval(const ScRcpModel &m, uint32_t u, uint32_t mxcsr) {
    const unsigned mode = sc_rcp_mode(mxcsr);
    uint32_t r;
    if (m.nruns != 0 && sc_rcp_find_run(m, mode, u, &r)) return r;
    return sc_rcp_model_eval_base(m, u, mode);
}

#endif /* SC_RCP_RSQRT_H */
