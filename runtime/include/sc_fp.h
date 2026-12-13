/*
 * sc_fp.h — semântica SSE/SSE2 escalar e empacotada com MXCSR por thread (D2).
 *
 * Exige -fno-strict-aliasing -fwrapv -ffp-contract=off e NUNCA -ffast-math. O host roda com
 * arredondamento nearest e sem flush (FPCR.FZ = 0 no arm64; MXCSR 0x1F80 no x86_64): FTZ e DAZ
 * do guest são emulados aqui, por operação e por lane.
 *
 * Semântica x86 implementada (Intel SDM vol. 1 §4.8.3.5, §4.9.1.5, §10.2.3.3–4, §11.5.2.2):
 *  - DAZ (MXCSR bit 6, 0x0040): entradas denormais viram ±0 (sinal preservado) antes da operação,
 *    em toda instrução aritmética, de comparação, min/max e conversão de FP.
 *  - NaN de entrada: se a é NaN → QNaN(a), senão se b é NaN → QNaN(b) (SNaN vira QNaN ligando o
 *    bit quieto; payload preservado). a = destino/1º operando, b = fonte/2º operando.
 *  - Operação inválida sem NaN de entrada (∞−∞, 0·∞, 0/0, ∞/∞, √negativo) → QNaN "indefinido"
 *    x86: 0xFFC00000 (float) / 0xFFF8000000000000 (double).
 *  - FTZ (MXCSR bit 15, 0x8000): resultado *tiny* vira zero com o sinal do resultado verdadeiro.
 *    O x86 detecta tininess DEPOIS de arredondar para a precisão de destino com expoente
 *    ilimitado (SDM §4.9.1.5), não depois de arredondar para a grade denormal. Logo:
 *      float:  tiny ⇔ |round24(exato)| < FLT_MIN ⇔ |exato| < FLT_MIN·(1 − 2⁻²⁵) = 0x1.ffffffp-127
 *              (no ponto médio exato o empate vai para o par, FLT_MIN, que não é tiny).
 *              (1 − 2⁻²⁴)·FLT_MIN → ±0 (o teste ingênuo sobre o resultado arredondado daria
 *              0x00800000). Medido também no Rosetta 2: (2²⁵−1)·2⁻¹⁵¹ → 0x00800000.
 *              O valor "exato" vem da mesma operação em double: produto e soma de floats são
 *              exatos em double; quociente e raiz ficam a ≥ 2⁻⁴⁹ relativos de qualquer número de
 *              25 bits, então o arredondamento em double nunca cruza o limiar.
 *      double: tiny ⇔ round53(exato)·2^E < DBL_MIN, calculado com mantissas normalizadas
 *              (frexp): ma·mb e ma/mb ficam na faixa normal, onde o arredondamento do host é
 *              exatamente o "arredondamento com expoente ilimitado"; o resíduo do TwoProd
 *              (fma) / TwoSum confirma exatidão. Soma/subtração com resultado tiny é sempre
 *              exata (Hauser), então basta 0 < |hi| < DBL_MIN.
 *      √ nunca produz resultado tiny (√(2⁻¹⁰⁷⁴) = 2⁻⁵³⁷), então sqrt* não passa pelo flush.
 *  - min* e max*: a < b ? a : b / a > b ? a : b, comparando depois do DAZ; NaN em qualquer
 *    operando ou ±0 iguais → devolve b intacto (SNaN NÃO é aquietado). Sem FTZ.
 *  - cvt*2si: NaN ou fora do intervalo → INT32_MIN / INT64_MIN ("integer indefinite").
 *    cvtt* trunca; cvt* usa o modo do MXCSR (só nearest é suportado, ver sc_ldmxcsr).
 *  - ucomis* e comis*: unordered → ZF=PF=CF=1; < → CF=1; == → ZF=1; > → 0; OF=SF=AF=0.
 *  - Flags de exceção do MXCSR (bits 0..5) não são acumuladas (nenhuma função do binário as lê
 *    pelo caminho do lifter; fegetenv é shim, D2).
 *
 * Arredondamento: o código gerado assume nearest. sc_ldmxcsr com RC != 0 aborta (D2).
 *
 * rcpss/rcpps/rsqrtss/rsqrtps (D2): pelo modelo + tabela de sc_rcp_rsqrt.h /
 * sc_rcp_rsqrt_lut_data.h (referência = Rosetta 2, ver SC_RCP_LUT_SOURCE).
 *
 * x87 soft-f80 mínimo (D2; as 24 instruções do binário, todas em EA::StdC::ScanfLocal::VscanfCore):
 * fld m64, fldz, fstp m80, fstp st(i) sobre CpuCtx::x87_st/x87_top/x87_tag. Só cópia/conversão
 * exata (sem aritmética): o controle de precisão/arredondamento do x87_cw não influi. Exceções
 * x87 mascaradas (x87_cw padrão 0x037F): estouro/esvaziamento da pilha produzem o "real
 * indefinido" (QNaN 0xFFFF:C000000000000000), como o hardware com IM = 1.
 */
#ifndef SC_FP_H
#define SC_FP_H

#include <bit>
#include <cfloat>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "sc_cpu_ctx.h"
#include "sc_rcp_rsqrt_lut_data.h"

#ifndef SC_ALWAYS_INLINE
#define SC_ALWAYS_INLINE inline __attribute__((always_inline))
#endif

inline constexpr uint32_t SC_MXCSR_DAZ = 0x0040u;
inline constexpr uint32_t SC_MXCSR_FTZ = 0x8000u;
inline constexpr uint32_t SC_MXCSR_RC_MASK = 0x6000u;
inline constexpr uint32_t SC_MXCSR_EXC_MASKS = 0x1F80u;
inline constexpr uint32_t SC_MXCSR_RESERVED = 0xFFFF0000u;

inline constexpr uint32_t SC_QNAN_F32 = 0xFFC00000u;
inline constexpr uint64_t SC_QNAN_F64 = 0xFFF8000000000000ull;

/* Limiar de tininess do float (round-to-nearest-even com expoente ilimitado): FLT_MIN·(1−2⁻²⁵). */
inline constexpr double SC_F32_TINY_LIMIT = 0x1.ffffffp-127;

/* ---- bits ------------------------------------------------------------------------------------ */

SC_ALWAYS_INLINE uint32_t sc_f32_bits(float f) { return std::bit_cast<uint32_t>(f); }
SC_ALWAYS_INLINE uint64_t sc_f64_bits(double d) { return std::bit_cast<uint64_t>(d); }
SC_ALWAYS_INLINE float sc_f32_from(uint32_t u) { return std::bit_cast<float>(u); }
SC_ALWAYS_INLINE double sc_f64_from(uint64_t u) { return std::bit_cast<double>(u); }

SC_ALWAYS_INLINE bool sc_isnan_f32(float f) { return (sc_f32_bits(f) & 0x7FFFFFFFu) > 0x7F800000u; }
SC_ALWAYS_INLINE bool sc_isnan_f64(double d) { return (sc_f64_bits(d) & 0x7FFFFFFFFFFFFFFFull) > 0x7FF0000000000000ull; }
SC_ALWAYS_INLINE float sc_quiet_f32(float f) { return sc_f32_from(sc_f32_bits(f) | 0x00400000u); }
SC_ALWAYS_INLINE double sc_quiet_f64(double d) { return sc_f64_from(sc_f64_bits(d) | 0x0008000000000000ull); }

/* Propagação x86 do 1º NaN (chamar só se a ou b for NaN). */
SC_ALWAYS_INLINE float sc_nan_prop_f32(float a, float b) { return sc_quiet_f32(sc_isnan_f32(a) ? a : b); }
SC_ALWAYS_INLINE double sc_nan_prop_f64(double a, double b) { return sc_quiet_f64(sc_isnan_f64(a) ? a : b); }

/* ---- DAZ ------------------------------------------------------------------------------------- */

SC_ALWAYS_INLINE float sc_daz_f32(float f, uint32_t mxcsr) {
    const uint32_t u = sc_f32_bits(f);
    if ((mxcsr & SC_MXCSR_DAZ) && (u & 0x7F800000u) == 0 && (u & 0x007FFFFFu) != 0) return sc_f32_from(u & 0x80000000u);
    return f;
}
SC_ALWAYS_INLINE double sc_daz_f64(double d, uint32_t mxcsr) {
    const uint64_t u = sc_f64_bits(d);
    if ((mxcsr & SC_MXCSR_DAZ) && (u & 0x7FF0000000000000ull) == 0 && (u & 0x000FFFFFFFFFFFFFull) != 0)
        return sc_f64_from(u & 0x8000000000000000ull);
    return d;
}

/* ---- FTZ --------------------------------------------------------------------------------------- */

/* `exact_val`: resultado da operação em double (exato ou a ≥ 2⁻⁴⁹ relativos do limiar, ver topo);
 * `rounded`: o mesmo resultado arredondado para float pelo host (grade denormal IEEE). */
SC_ALWAYS_INLINE float sc_ftz_f32_exact(double exact_val, float rounded, uint32_t mxcsr) {
    if ((mxcsr & SC_MXCSR_FTZ) && exact_val != 0.0 && std::fabs(exact_val) < SC_F32_TINY_LIMIT)
        return std::signbit(exact_val) ? -0.0f : 0.0f;
    return rounded;
}

enum class ScFpOp : uint8_t { Add, Sub, Mul, Div };

namespace sc_fp_detail {
/* Expoente E tal que |x| = m·2^E com m ∈ [0.5, 1) (x finito, != 0). */
SC_ALWAYS_INLINE int exp_of(double x) {
    int e;
    (void)std::frexp(x, &e);
    return e;
}
} // namespace sc_fp_detail

/* Decide FTZ para resultado double de `a op b` (entradas já com DAZ, não-NaN). `rounded` é o
 * resultado do host. Só trabalha quando 0 < |rounded| <= DBL_MIN (resultado tiny arredonda para
 * no máximo DBL_MIN; tiny que arredonda para ±0 já tem o sinal certo). */
inline double sc_ftz_f64_from_op(ScFpOp op, double a, double b, double rounded, uint32_t mxcsr) {
    if (!(mxcsr & SC_MXCSR_FTZ)) return rounded;
    const double ar = std::fabs(rounded);
    if (!(ar > 0.0 && ar <= DBL_MIN)) return rounded; /* 0, normal > DBL_MIN, ∞, NaN */
    const double zero = std::signbit(rounded) ? -0.0 : 0.0;
    switch (op) {
    case ScFpOp::Add:
    case ScFpOp::Sub: {
        /* TwoSum: com |hi| < DBL_MIN o resíduo é 0 (soma tiny é exata); com |hi| == DBL_MIN o
         * exato é >= DBL_MIN ou arredondou para cima a partir da binade normal → não tiny. */
        const double bb = op == ScFpOp::Add ? b : -b;
        const double hi = a + bb;
        const double z = hi - a;
        const double lo = (a - (hi - z)) + (bb - z);
        if (std::fabs(hi) < DBL_MIN && lo == 0.0) return zero;
        return rounded;
    }
    case ScFpOp::Mul:
    case ScFpOp::Div: {
        int ea, eb;
        const double ma = std::frexp(a, &ea); /* |ma| ∈ [0.5, 1), exato (também para denormal) */
        const double mb = std::frexp(b, &eb);
        /* q = round53(ma op mb), na faixa normal → arredondamento com expoente ilimitado. */
        const double q = op == ScFpOp::Mul ? ma * mb : ma / mb;
        const int e = (op == ScFpOp::Mul ? ea + eb : ea - eb) + sc_fp_detail::exp_of(q);
        /* |valor| = m·2^e, m ∈ [0.5, 1); DBL_MIN = 0.5·2^-1021 → tiny ⇔ e < -1021. */
        return e < -1021 ? zero : rounded;
    }
    }
    return rounded;
}

/* ---- aritmética escalar ---------------------------------------------------------------------- */

namespace sc_fp_detail {
SC_ALWAYS_INLINE float f32_binop(ScFpOp op, float a, float b, uint32_t mxcsr) {
    a = sc_daz_f32(a, mxcsr);
    b = sc_daz_f32(b, mxcsr);
    if (sc_isnan_f32(a) || sc_isnan_f32(b)) return sc_nan_prop_f32(a, b);
    float r;
    switch (op) {
    case ScFpOp::Add: r = a + b; break;
    case ScFpOp::Sub: r = a - b; break;
    case ScFpOp::Mul: r = a * b; break;
    default: r = a / b; break;
    }
    if (sc_isnan_f32(r)) return sc_f32_from(SC_QNAN_F32);
    if (mxcsr & SC_MXCSR_FTZ) {
        const float ar = std::fabs(r);
        if (ar > 0.0f && ar <= FLT_MIN) {
            const double da = a, db = b;
            double ex;
            switch (op) {
            case ScFpOp::Add: ex = da + db; break;
            case ScFpOp::Sub: ex = da - db; break;
            case ScFpOp::Mul: ex = da * db; break;
            default: ex = da / db; break;
            }
            r = sc_ftz_f32_exact(ex, r, mxcsr);
        }
    }
    return r;
}

SC_ALWAYS_INLINE double f64_binop(ScFpOp op, double a, double b, uint32_t mxcsr) {
    a = sc_daz_f64(a, mxcsr);
    b = sc_daz_f64(b, mxcsr);
    if (sc_isnan_f64(a) || sc_isnan_f64(b)) return sc_nan_prop_f64(a, b);
    double r;
    switch (op) {
    case ScFpOp::Add: r = a + b; break;
    case ScFpOp::Sub: r = a - b; break;
    case ScFpOp::Mul: r = a * b; break;
    default: r = a / b; break;
    }
    if (sc_isnan_f64(r)) return sc_f64_from(SC_QNAN_F64);
    return sc_ftz_f64_from_op(op, a, b, r, mxcsr);
}

SC_ALWAYS_INLINE float f32_sqrt(float b, uint32_t mxcsr) {
    b = sc_daz_f32(b, mxcsr);
    if (sc_isnan_f32(b)) return sc_quiet_f32(b);
    if (b < 0.0f) return sc_f32_from(SC_QNAN_F32); /* -0 não entra: -0 < 0 é falso */
    return std::sqrt(b);
}
SC_ALWAYS_INLINE double f64_sqrt(double b, uint32_t mxcsr) {
    b = sc_daz_f64(b, mxcsr);
    if (sc_isnan_f64(b)) return sc_quiet_f64(b);
    if (b < 0.0) return sc_f64_from(SC_QNAN_F64);
    return std::sqrt(b);
}

/* min/max x86: compara depois do DAZ e devolve os bits do operando escolhido (sem aquietar). */
SC_ALWAYS_INLINE float f32_min(float a, float b, uint32_t mxcsr) {
    a = sc_daz_f32(a, mxcsr);
    b = sc_daz_f32(b, mxcsr);
    return sc_f32_from(a < b ? sc_f32_bits(a) : sc_f32_bits(b));
}
SC_ALWAYS_INLINE float f32_max(float a, float b, uint32_t mxcsr) {
    a = sc_daz_f32(a, mxcsr);
    b = sc_daz_f32(b, mxcsr);
    return sc_f32_from(a > b ? sc_f32_bits(a) : sc_f32_bits(b));
}
SC_ALWAYS_INLINE double f64_min(double a, double b, uint32_t mxcsr) {
    a = sc_daz_f64(a, mxcsr);
    b = sc_daz_f64(b, mxcsr);
    return sc_f64_from(a < b ? sc_f64_bits(a) : sc_f64_bits(b));
}
SC_ALWAYS_INLINE double f64_max(double a, double b, uint32_t mxcsr) {
    a = sc_daz_f64(a, mxcsr);
    b = sc_daz_f64(b, mxcsr);
    return sc_f64_from(a > b ? sc_f64_bits(a) : sc_f64_bits(b));
}

template <class F>
SC_ALWAYS_INLINE ScXmm map_ps(const ScXmm &a, const ScXmm &b, F f) {
    float fa[4], fb[4], fr[4];
    std::memcpy(fa, &a, 16);
    std::memcpy(fb, &b, 16);
    for (int i = 0; i < 4; ++i) fr[i] = f(fa[i], fb[i]);
    ScXmm r;
    std::memcpy(&r, fr, 16);
    return r;
}
template <class F>
SC_ALWAYS_INLINE ScXmm map_pd(const ScXmm &a, const ScXmm &b, F f) {
    double fa[2], fb[2], fr[2];
    std::memcpy(fa, &a, 16);
    std::memcpy(fb, &b, 16);
    for (int i = 0; i < 2; ++i) fr[i] = f(fa[i], fb[i]);
    ScXmm r;
    std::memcpy(&r, fr, 16);
    return r;
}
} // namespace sc_fp_detail

/* Escalares: a = destino (1º operando), b = fonte. O lifter monta as lanes altas. */
SC_ALWAYS_INLINE float sc_addss(float a, float b, uint32_t m) { return sc_fp_detail::f32_binop(ScFpOp::Add, a, b, m); }
SC_ALWAYS_INLINE float sc_subss(float a, float b, uint32_t m) { return sc_fp_detail::f32_binop(ScFpOp::Sub, a, b, m); }
SC_ALWAYS_INLINE float sc_mulss(float a, float b, uint32_t m) { return sc_fp_detail::f32_binop(ScFpOp::Mul, a, b, m); }
SC_ALWAYS_INLINE float sc_divss(float a, float b, uint32_t m) { return sc_fp_detail::f32_binop(ScFpOp::Div, a, b, m); }
SC_ALWAYS_INLINE float sc_sqrtss(float b, uint32_t m) { return sc_fp_detail::f32_sqrt(b, m); }
SC_ALWAYS_INLINE double sc_addsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_binop(ScFpOp::Add, a, b, m); }
SC_ALWAYS_INLINE double sc_subsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_binop(ScFpOp::Sub, a, b, m); }
SC_ALWAYS_INLINE double sc_mulsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_binop(ScFpOp::Mul, a, b, m); }
SC_ALWAYS_INLINE double sc_divsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_binop(ScFpOp::Div, a, b, m); }
SC_ALWAYS_INLINE double sc_sqrtsd(double b, uint32_t m) { return sc_fp_detail::f64_sqrt(b, m); }

SC_ALWAYS_INLINE float sc_minss(float a, float b, uint32_t m) { return sc_fp_detail::f32_min(a, b, m); }
SC_ALWAYS_INLINE float sc_maxss(float a, float b, uint32_t m) { return sc_fp_detail::f32_max(a, b, m); }
SC_ALWAYS_INLINE double sc_minsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_min(a, b, m); }
SC_ALWAYS_INLINE double sc_maxsd(double a, double b, uint32_t m) { return sc_fp_detail::f64_max(a, b, m); }

/* Empacotadas: mesma semântica por lane (FTZ/DAZ/NaN por lane). */
#define SC_FP_PACKED(name, map, fn)                                                    \
    SC_ALWAYS_INLINE ScXmm name(ScXmm a, ScXmm b, uint32_t m) {                        \
        return sc_fp_detail::map(a, b, [m](auto x, auto y) { return fn(x, y, m); });   \
    }
SC_FP_PACKED(sc_addps, map_ps, sc_addss)
SC_FP_PACKED(sc_subps, map_ps, sc_subss)
SC_FP_PACKED(sc_mulps, map_ps, sc_mulss)
SC_FP_PACKED(sc_divps, map_ps, sc_divss)
SC_FP_PACKED(sc_minps, map_ps, sc_minss)
SC_FP_PACKED(sc_maxps, map_ps, sc_maxss)
SC_FP_PACKED(sc_addpd, map_pd, sc_addsd)
SC_FP_PACKED(sc_subpd, map_pd, sc_subsd)
SC_FP_PACKED(sc_mulpd, map_pd, sc_mulsd)
SC_FP_PACKED(sc_divpd, map_pd, sc_divsd)
SC_FP_PACKED(sc_minpd, map_pd, sc_minsd)
SC_FP_PACKED(sc_maxpd, map_pd, sc_maxsd)
#undef SC_FP_PACKED

SC_ALWAYS_INLINE ScXmm sc_sqrtps(ScXmm b, uint32_t m) {
    return sc_fp_detail::map_ps(b, b, [m](float x, float) { return sc_sqrtss(x, m); });
}
SC_ALWAYS_INLINE ScXmm sc_sqrtpd(ScXmm b, uint32_t m) {
    return sc_fp_detail::map_pd(b, b, [m](double x, double) { return sc_sqrtsd(x, m); });
}

/* ---- conversões FP ↔ FP ------------------------------------------------------------------------ */

SC_ALWAYS_INLINE double sc_cvtss2sd(float f, uint32_t mxcsr) {
    f = sc_daz_f32(f, mxcsr);
    if (sc_isnan_f32(f)) {
        const uint32_t u = sc_f32_bits(f);
        return sc_f64_from((uint64_t(u & 0x80000000u) << 32) | 0x7FF8000000000000ull | (uint64_t(u & 0x003FFFFFu) << 29));
    }
    return static_cast<double>(f); /* exato; nunca tiny em double */
}

SC_ALWAYS_INLINE float sc_cvtsd2ss(double d, uint32_t mxcsr) {
    d = sc_daz_f64(d, mxcsr);
    if (sc_isnan_f64(d)) {
        const uint64_t u = sc_f64_bits(d);
        return sc_f32_from(uint32_t(u >> 32 & 0x80000000u) | 0x7FC00000u | uint32_t((u >> 29) & 0x003FFFFFu));
    }
    return sc_ftz_f32_exact(d, static_cast<float>(d), mxcsr); /* d é o valor exato */
}

/* ---- conversões inteiro → FP (arredondamento nearest) ---------------------------------------- */

SC_ALWAYS_INLINE float sc_cvtsi2ss32(int32_t v) { return static_cast<float>(v); }
SC_ALWAYS_INLINE float sc_cvtsi2ss64(int64_t v) { return static_cast<float>(v); }
SC_ALWAYS_INLINE double sc_cvtsi2sd32(int32_t v) { return static_cast<double>(v); }
SC_ALWAYS_INLINE double sc_cvtsi2sd64(int64_t v) { return static_cast<double>(v); }

/* ---- conversões FP → inteiro ----------------------------------------------------------------
 * Faixa válida do valor já truncado/arredondado t: [-2^31, 2^31) e [-2^63, 2^63). Os limites são
 * potências de 2 exatas em float/double; o teste vem antes do cast (sem UB, passa
 * -fsanitize=float-cast-overflow). NaN falha nas duas comparações. */

namespace sc_fp_detail {
template <class I, class F>
SC_ALWAYS_INLINE I to_int_checked(F t) {
    constexpr F lo = -static_cast<F>(sizeof(I) == 4 ? 0x1p31 : 0x1p63);
    constexpr F hi = static_cast<F>(sizeof(I) == 4 ? 0x1p31 : 0x1p63);
    if (t >= lo && t < hi) return static_cast<I>(t);
    return sizeof(I) == 4 ? static_cast<I>(INT32_MIN) : static_cast<I>(INT64_MIN);
}
} // namespace sc_fp_detail

SC_ALWAYS_INLINE int32_t sc_cvttss2si32(float f, uint32_t m) { return sc_fp_detail::to_int_checked<int32_t>(std::trunc(sc_daz_f32(f, m))); }
SC_ALWAYS_INLINE int64_t sc_cvttss2si64(float f, uint32_t m) { return sc_fp_detail::to_int_checked<int64_t>(std::trunc(sc_daz_f32(f, m))); }
SC_ALWAYS_INLINE int32_t sc_cvttsd2si32(double d, uint32_t m) { return sc_fp_detail::to_int_checked<int32_t>(std::trunc(sc_daz_f64(d, m))); }
SC_ALWAYS_INLINE int64_t sc_cvttsd2si64(double d, uint32_t m) { return sc_fp_detail::to_int_checked<int64_t>(std::trunc(sc_daz_f64(d, m))); }
/* nearbyint: modo corrente do host = nearest-even (o único aceito por sc_ldmxcsr). */
SC_ALWAYS_INLINE int32_t sc_cvtss2si32(float f, uint32_t m) { return sc_fp_detail::to_int_checked<int32_t>(std::nearbyint(sc_daz_f32(f, m))); }
SC_ALWAYS_INLINE int64_t sc_cvtss2si64(float f, uint32_t m) { return sc_fp_detail::to_int_checked<int64_t>(std::nearbyint(sc_daz_f32(f, m))); }
SC_ALWAYS_INLINE int32_t sc_cvtsd2si32(double d, uint32_t m) { return sc_fp_detail::to_int_checked<int32_t>(std::nearbyint(sc_daz_f64(d, m))); }
SC_ALWAYS_INLINE int64_t sc_cvtsd2si64(double d, uint32_t m) { return sc_fp_detail::to_int_checked<int64_t>(std::nearbyint(sc_daz_f64(d, m))); }

/* ---- comparações → RFLAGS ---------------------------------------------------------------------
 * Devolvem só ZF/PF/CF (bits RFLAGS 6/2/0). OF, SF e AF são zeradas pela instrução: o lifter
 * grava com sc_flags_merge(rflags, r) (máscara das 6 flags de status). comis* difere de ucomis*
 * só na sinalização de exceção (QNaN → #I), que não é modelada. */

inline constexpr uint64_t SC_FPCMP_UNORDERED = (1u << 6) | (1u << 2) | (1u << 0);
inline constexpr uint64_t SC_FPCMP_LESS = (1u << 0);
inline constexpr uint64_t SC_FPCMP_EQUAL = (1u << 6);
inline constexpr uint64_t SC_FPCMP_GREATER = 0;

template <class F>
SC_ALWAYS_INLINE uint64_t sc_fp_cmp_flags(F a, F b) {
    if (a < b) return SC_FPCMP_LESS;
    if (a > b) return SC_FPCMP_GREATER;
    if (a == b) return SC_FPCMP_EQUAL;
    return SC_FPCMP_UNORDERED;
}
SC_ALWAYS_INLINE uint64_t sc_ucomiss(float a, float b, uint32_t m) { return sc_fp_cmp_flags(sc_daz_f32(a, m), sc_daz_f32(b, m)); }
SC_ALWAYS_INLINE uint64_t sc_ucomisd(double a, double b, uint32_t m) { return sc_fp_cmp_flags(sc_daz_f64(a, m), sc_daz_f64(b, m)); }
SC_ALWAYS_INLINE uint64_t sc_comiss(float a, float b, uint32_t m) { return sc_ucomiss(a, b, m); }
SC_ALWAYS_INLINE uint64_t sc_comisd(double a, double b, uint32_t m) { return sc_ucomisd(a, b, m); }

/* ---- MXCSR ------------------------------------------------------------------------------------- */

[[noreturn]] inline void sc_mxcsr_fatal(const CpuCtx *ctx, uint32_t val, const char *why) {
    std::fprintf(stderr,
                 "sc: ldmxcsr 0x%08x rejeitado (%s) em rip=0x%llx. Consequência fixa (D2): recompilar as "
                 "unidades afetadas com -ffp-model=strict e copiar o modo para FPCR.RMode.\n",
                 val, why, ctx ? static_cast<unsigned long long>(ctx->rip) : 0ull);
    std::fflush(stderr);
    std::abort();
}

/* ldmxcsr / shim de fesetenv. RC != nearest → abort (D2). Bits reservados → abort (#GP no x86). */
inline void sc_ldmxcsr(CpuCtx *ctx, uint32_t val) {
    if (val & SC_MXCSR_RESERVED) sc_mxcsr_fatal(ctx, val, "bits reservados 16..31 (#GP no x86)");
    if (val & SC_MXCSR_RC_MASK) sc_mxcsr_fatal(ctx, val, "arredondamento != nearest");
    ctx->mxcsr = val;
}
SC_ALWAYS_INLINE uint32_t sc_stmxcsr(const CpuCtx *ctx) { return ctx->mxcsr; }

/* ---- rcp / rsqrt (D2: tabela medida sob Rosetta 2) --------------------------------------------- */

SC_ALWAYS_INLINE float sc_rcpss_f32(float b, uint32_t mxcsr) { return sc_f32_from(sc_rcp_model_eval(sc_rcp_model, sc_f32_bits(b), mxcsr)); }
SC_ALWAYS_INLINE float sc_rsqrtss_f32(float b, uint32_t mxcsr) { return sc_f32_from(sc_rcp_model_eval(sc_rsqrt_model, sc_f32_bits(b), mxcsr)); }
SC_ALWAYS_INLINE ScXmm sc_rcpps(ScXmm b, uint32_t m) {
    return sc_fp_detail::map_ps(b, b, [m](float x, float) { return sc_rcpss_f32(x, m); });
}
SC_ALWAYS_INLINE ScXmm sc_rsqrtps(ScXmm b, uint32_t m) {
    return sc_fp_detail::map_ps(b, b, [m](float x, float) { return sc_rsqrtss_f32(x, m); });
}

/* ---- x87 soft-f80 (D2) -------------------------------------------------------------------------- */

inline constexpr uint16_t SC_F80_EXP_BIAS = 16383;
/* "Real indefinido" (QNaN negativo de 80 bits): resposta mascarada a operação inválida/pilha. */
inline constexpr uint64_t SC_F80_INDEFINITE_MANT = 0xC000000000000000ull;
inline constexpr uint16_t SC_F80_INDEFINITE_SE = 0xFFFF;

SC_ALWAYS_INLINE ScF80 sc_f80_make(uint64_t mant, uint16_t se) {
    ScF80 r;
    r.mant = mant;
    r.se = se;
    return r;
}
SC_ALWAYS_INLINE ScF80 sc_f80_indefinite() { return sc_f80_make(SC_F80_INDEFINITE_MANT, SC_F80_INDEFINITE_SE); }

/* double (bits IEEE 754 binary64) → estendido de 80 bits, exato (Intel SDM vol. 1 §4.2.2, §8.2;
 * FLD m64fp):
 *   ±0         → mant 0, expoente 0;
 *   normal     → mant = 1·f·2¹¹ (bit inteiro explícito), expoente e − 1023 + 16383;
 *   denormal   → normalizado (o x87 não tem DAZ; #D mascarado): o valor f·2⁻¹⁰⁷⁴ vira
 *                mant = f << lz (bit 63 ligado), expoente 16383 − 1074 + 63 − lz;
 *   ±∞         → mant 0x8000000000000000, expoente 0x7FFF;
 *   NaN        → mant = 1·f·2¹¹ com o bit quieto (62) ligado: SNaN vira QNaN (#IA mascarado),
 *                payload preservado. */
SC_ALWAYS_INLINE ScF80 sc_f64_to_f80(uint64_t d) {
    const uint16_t s = static_cast<uint16_t>((d >> 48) & 0x8000u);
    const uint32_t e = static_cast<uint32_t>((d >> 52) & 0x7FFu);
    const uint64_t f = d & 0x000FFFFFFFFFFFFFull;
    if (e == 0x7FFu) {
        if (f == 0) return sc_f80_make(0x8000000000000000ull, static_cast<uint16_t>(s | 0x7FFFu));
        return sc_f80_make(0xC000000000000000ull | (f << 11), static_cast<uint16_t>(s | 0x7FFFu));
    }
    if (e == 0) {
        if (f == 0) return sc_f80_make(0, s);
        const int lz = __builtin_clzll(f); /* 12..63 */
        return sc_f80_make(f << lz, static_cast<uint16_t>(s | static_cast<uint16_t>(SC_F80_EXP_BIAS - 1074 + 63 - lz)));
    }
    return sc_f80_make(0x8000000000000000ull | (f << 11), static_cast<uint16_t>(s | static_cast<uint16_t>(e - 1023u + SC_F80_EXP_BIAS)));
}

/* Registrador físico de ST(i). */
SC_ALWAYS_INLINE unsigned sc_x87_phys(const CpuCtx *ctx, unsigned i) { return (ctx->x87_top + i) & 7u; }
SC_ALWAYS_INLINE bool sc_x87_empty(const CpuCtx *ctx, unsigned i) { return !((ctx->x87_tag >> sc_x87_phys(ctx, i)) & 1u); }

/* Leitura de ST(i); registrador vazio → esvaziamento da pilha (#IS mascarado) → real indefinido. */
SC_ALWAYS_INLINE ScF80 sc_x87_get(const CpuCtx *ctx, unsigned i) {
    if (sc_x87_empty(ctx, i)) return sc_f80_indefinite();
    return ctx->x87_st[sc_x87_phys(ctx, i)];
}
/* Escrita de ST(i) (marca ocupado). */
SC_ALWAYS_INLINE void sc_x87_set(CpuCtx *ctx, unsigned i, ScF80 v) {
    const unsigned p = sc_x87_phys(ctx, i);
    ctx->x87_st[p] = v;
    ctx->x87_tag = static_cast<uint8_t>(ctx->x87_tag | (1u << p));
}
/* Empilha: TOP − 1. Destino ocupado → estouro da pilha (#IS mascarado) → real indefinido. */
SC_ALWAYS_INLINE void sc_x87_push(CpuCtx *ctx, ScF80 v) {
    ctx->x87_top = static_cast<uint8_t>((ctx->x87_top - 1u) & 7u);
    sc_x87_set(ctx, 0, ((ctx->x87_tag >> ctx->x87_top) & 1u) ? sc_f80_indefinite() : v);
}
/* Desempilha: marca ST(0) vazio, TOP + 1. */
SC_ALWAYS_INLINE void sc_x87_pop(CpuCtx *ctx) {
    ctx->x87_tag = static_cast<uint8_t>(ctx->x87_tag & ~(1u << ctx->x87_top));
    ctx->x87_top = static_cast<uint8_t>((ctx->x87_top + 1u) & 7u);
}

/* FLD m64fp (bits do double lidos da memória guest pelo lifter). */
SC_ALWAYS_INLINE void sc_fld_m64(CpuCtx *ctx, uint64_t d) { sc_x87_push(ctx, sc_f64_to_f80(d)); }
/* FLDZ: +0.0. */
SC_ALWAYS_INLINE void sc_fldz(CpuCtx *ctx) { sc_x87_push(ctx, sc_f80_make(0, 0)); }
/* FSTP ST(i): ST(i) ← ST(0) e desempilha (i = 0: só desempilha, o valor some junto). */
SC_ALWAYS_INLINE void sc_fstp_sti(CpuCtx *ctx, unsigned i) {
    sc_x87_set(ctx, i & 7u, sc_x87_get(ctx, 0));
    sc_x87_pop(ctx);
}
/* FSTP m80fp: o lifter grava sc_x87_get(ctx, 0) (mant em ea, se em ea + 8) e chama sc_x87_pop. */

#endif /* SC_FP_H */
