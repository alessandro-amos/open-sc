// sc_shims_math_fp.cpp — libm (as funções presentes nos imports e as irmãs usuais), helpers do
// compilador (___powidf2, ___sincosf_stret, ___isnand…) e ambiente de ponto flutuante (D2).
//
// MXCSR do guest: o host roda sempre em nearest sem flush. Os shims de libm aplicam DAZ às
// entradas e FTZ ao resultado conforme ctx->mxcsr (o efeito observável do libm x86 sob FTZ/DAZ nas
// fronteiras da chamada; arredondamentos internos do libm do host não são emulados).
//
// fenv_t do Darwin x86_64 (16 B): { uint16 __control (x87 CW); uint16 __status (x87 SW);
// uint32 __mxcsr; char __reserved[8]; } — traduzido de/para ctx->x87_cw / ctx->x87_top / ctx->mxcsr.
// Modo de arredondamento != nearest (no CW x87 ou no MXCSR) → abort com diagnóstico (D2).
#include <cfenv>
#include <cinttypes>
#include <cmath>

#include "sc_fp.h"
#include "sc_shims_common.h"

namespace sc_shim {
namespace {

/* ---- DAZ/FTZ nas fronteiras ------------------------------------------------------------------- */

template <class T>
T fp_in(const CpuCtx *ctx, T v) {
    if constexpr (std::is_same_v<T, float>) return sc_daz_f32(v, ctx->mxcsr);
    else if constexpr (std::is_same_v<T, double>) return sc_daz_f64(v, ctx->mxcsr);
    else return v;
}
template <class T>
T fp_out(const CpuCtx *ctx, T v) {
    if constexpr (std::is_same_v<T, float> || std::is_same_v<T, double>) {
        if ((ctx->mxcsr & SC_MXCSR_FTZ) && std::fpclassify(v) == FP_SUBNORMAL) return std::copysign(T(0), v);
    }
    return v;
}

/* MathWrap<&f>: como Wrap, mas com DAZ nas entradas FP e FTZ no retorno FP. */
template <auto F>
struct MathWrap;
template <class R, class... A, R (*F)(A...)>
struct MathWrap<F> {
    static void fn(CpuCtx *ctx) {
        ArgCursor c(ctx);
        std::tuple<A...> args{fp_in(ctx, next_arg<A>(c))...};
        set_ret(ctx, fp_out(ctx, std::apply(F, args)));
        ret(ctx);
    }
};
#define SC_MATH(name, f) sc_shim::Entry { name, &MathWrap<f>::fn }

/* Funções de libm com assinatura C única (o <cmath> do C++ sobrecarrega os nomes). */
#define SC_M1(n, T) T m_##n(T x) { return std::n(x); }
#define SC_M2(n, T) T m_##n(T x, T y) { return std::n(x, y); }
SC_M1(sin, double) SC_M1(cos, double) SC_M1(tan, double) SC_M1(asin, double) SC_M1(acos, double) SC_M1(atan, double)
SC_M1(sinh, double) SC_M1(cosh, double) SC_M1(tanh, double) SC_M1(exp, double) SC_M1(exp2, double) SC_M1(expm1, double)
SC_M1(log, double) SC_M1(log2, double) SC_M1(log10, double) SC_M1(log1p, double) SC_M1(sqrt, double) SC_M1(cbrt, double)
SC_M1(ceil, double) SC_M1(floor, double) SC_M1(trunc, double) SC_M1(round, double) SC_M1(rint, double)
SC_M1(nearbyint, double) SC_M1(fabs, double)
SC_M2(atan2, double) SC_M2(pow, double) SC_M2(fmod, double) SC_M2(hypot, double) SC_M2(copysign, double)
SC_M2(fmin, double) SC_M2(fmax, double)
float m_sinf(float x) { return std::sin(x); }
float m_cosf(float x) { return std::cos(x); }
float m_tanf(float x) { return std::tan(x); }
float m_asinf(float x) { return std::asin(x); }
float m_acosf(float x) { return std::acos(x); }
float m_atanf(float x) { return std::atan(x); }
float m_sinhf(float x) { return std::sinh(x); }
float m_coshf(float x) { return std::cosh(x); }
float m_tanhf(float x) { return std::tanh(x); }
float m_expf(float x) { return std::exp(x); }
float m_exp2f(float x) { return std::exp2(x); }
float m_logf(float x) { return std::log(x); }
float m_log2f(float x) { return std::log2(x); }
float m_log10f(float x) { return std::log10(x); }
float m_sqrtf(float x) { return std::sqrt(x); }
float m_cbrtf(float x) { return std::cbrt(x); }
float m_ceilf(float x) { return std::ceil(x); }
float m_floorf(float x) { return std::floor(x); }
float m_truncf(float x) { return std::trunc(x); }
float m_roundf(float x) { return std::round(x); }
float m_rintf(float x) { return std::rint(x); }
float m_nearbyintf(float x) { return std::nearbyint(x); }
float m_fabsf(float x) { return std::fabs(x); }
float m_atan2f(float y, float x) { return std::atan2(y, x); }
float m_powf(float x, float y) { return std::pow(x, y); }
float m_fmodf(float x, float y) { return std::fmod(x, y); }
float m_hypotf(float x, float y) { return std::hypot(x, y); }
float m_copysignf(float x, float y) { return std::copysign(x, y); }
float m_fminf(float x, float y) { return std::fmin(x, y); }
float m_fmaxf(float x, float y) { return std::fmax(x, y); }
double m_ldexp(double x, int e) { return std::ldexp(x, e); }
float m_ldexpf(float x, int e) { return std::ldexp(x, e); }
double m_frexp(double x, int *e) { return std::frexp(x, e); }
float m_frexpf(float x, int *e) { return std::frexp(x, e); }
double m_modf(double x, double *ip) { return std::modf(x, ip); }
float m_modff(float x, float *ip) { return std::modf(x, ip); }
long m_lround(double x) { return std::lround(x); }
long m_lroundf(float x) { return std::lround(x); }
long m_lrint(double x) { return std::lrint(x); }
long m_lrintf(float x) { return std::lrint(x); }
#undef SC_M1
#undef SC_M2

/* Classificação (math.h do Darwin chama estes por baixo de isnan/isinf…). */
int m_isnand(double x) { return std::isnan(x) ? 1 : 0; }
int m_isnanf(float x) { return std::isnan(x) ? 1 : 0; }
int m_isinfd(double x) { return std::isinf(x) ? 1 : 0; }
int m_isinff(float x) { return std::isinf(x) ? 1 : 0; }
int m_isfinited(double x) { return std::isfinite(x) ? 1 : 0; }
int m_isfinitef(float x) { return std::isfinite(x) ? 1 : 0; }
int m_isnormald(double x) { return std::isnormal(x) ? 1 : 0; }
int m_isnormalf(float x) { return std::isnormal(x) ? 1 : 0; }
int m_signbitd(double x) { return std::signbit(x) ? 1 : 0; }
int m_signbitf(float x) { return std::signbit(x) ? 1 : 0; }
/* FP_* do Darwin: NAN 1, INFINITE 2, ZERO 3, NORMAL 4, SUBNORMAL 5 (iguais em arm64/x86_64). */
int darwin_fpclass(int c) {
    switch (c) {
    case FP_NAN: return 1;
    case FP_INFINITE: return 2;
    case FP_ZERO: return 3;
    case FP_NORMAL: return 4;
    default: return 5;
    }
}
int m_fpclassifyd(double x) { return darwin_fpclass(std::fpclassify(x)); }
int m_fpclassifyf(float x) { return darwin_fpclass(std::fpclassify(x)); }

/* double __powidf2(double a, int b) — mesmo algoritmo do compiler-rt (resultado bit a bit igual). */
double m_powidf2(double a, int b) {
    const bool recip = b < 0;
    double r = 1;
    while (true) {
        if (b & 1) r *= a;
        b /= 2;
        if (b == 0) break;
        a *= a;
    }
    return recip ? 1 / r : r;
}
float m_powisf2(float a, int b) {
    const bool recip = b < 0;
    float r = 1;
    while (true) {
        if (b & 1) r *= a;
        b /= 2;
        if (b == 0) break;
        a *= a;
    }
    return recip ? 1 / r : r;
}

/* struct { float sin, cos; } __sincosf_stret(float): classe SSE → xmm0 lanes 0 e 1. */
void s_sincosf_stret(CpuCtx *ctx) {
    const float x = fp_in(ctx, f32_arg(ctx, 0));
    const float s = fp_out(ctx, std::sin(x)), c = fp_out(ctx, std::cos(x));
    ctx->xmm[0] = ScXmm{};
    ctx->xmm[0].f32[0] = s;
    ctx->xmm[0].f32[1] = c;
    ret(ctx);
}
/* struct { double sin, cos; } __sincos_stret(double): SSE, SSE → xmm0, xmm1. */
void s_sincos_stret(CpuCtx *ctx) {
    const double x = fp_in(ctx, f64_arg(ctx, 0));
    const double s = fp_out(ctx, std::sin(x)), c = fp_out(ctx, std::cos(x));
    ctx->xmm[0] = ScXmm{};
    ctx->xmm[1] = ScXmm{};
    ctx->xmm[0].f64[0] = s;
    ctx->xmm[1].f64[0] = c;
    ret(ctx);
}

/* ---- fenv (D2) --------------------------------------------------------------------------------- */

struct GuestFenv {
    uint16_t control;
    uint16_t status;
    uint32_t mxcsr;
    uint8_t reserved[8];
};
static_assert(sizeof(GuestFenv) == 16 && offsetof(GuestFenv, mxcsr) == 4, "fenv_t Darwin x86_64");
#if defined(__APPLE__) && defined(__x86_64__)
/* No oráculo (x86_64) o layout é conferido contra o fenv_t real do SDK. */
static_assert(sizeof(fenv_t) == sizeof(GuestFenv), "fenv_t");
static_assert(offsetof(fenv_t, __control) == 0 && offsetof(fenv_t, __status) == 2 && offsetof(fenv_t, __mxcsr) == 4, "fenv_t");
#endif

constexpr uint16_t kX87RcMask = 0x0C00;
constexpr uint32_t kGFeRoundMask = 0x0C00; /* FE_* do Darwin x86_64: 0 nearest, 0x400 down, 0x800 up, 0xC00 zero */

const char *rc_name(uint32_t rc) {
    switch (rc & 3u) {
    case 0: return "nearest";
    case 1: return "down (-inf)";
    case 2: return "up (+inf)";
    default: return "toward zero";
    }
}

[[noreturn]] void rounding_fatal(CpuCtx *ctx, const char *who, const char *where, uint32_t rc) {
    fatal(ctx,
          "%s pediu arredondamento %s no %s. Só nearest é suportado (D2); consequência fixa: recompilar as unidades "
          "afetadas com -ffp-model=strict e copiar o modo para FPCR.RMode",
          who, rc_name(rc), where);
}

/* int fegetenv(fenv_t *envp) */
void s_fegetenv(CpuCtx *ctx) {
    GuestFenv e{};
    e.control = ctx->x87_cw;
    e.status = static_cast<uint16_t>((ctx->x87_top & 7u) << 11);
    e.mxcsr = ctx->mxcsr;
    store(a0(ctx), e);
    set_ret(ctx, 0);
    ret(ctx);
}

void apply_env(CpuCtx *ctx, const GuestFenv &e, const char *who) {
    if (e.control & kX87RcMask) rounding_fatal(ctx, who, "control word x87", (e.control & kX87RcMask) >> 10);
    if (e.mxcsr & SC_MXCSR_RC_MASK) rounding_fatal(ctx, who, "MXCSR", (e.mxcsr & SC_MXCSR_RC_MASK) >> 13);
    sc_ldmxcsr(ctx, e.mxcsr); // bits reservados → abort (#GP)
    ctx->x87_cw = e.control;
    ctx->x87_top = static_cast<uint8_t>((e.status >> 11) & 7u);
}

/* int fesetenv(const fenv_t *envp) */
void s_fesetenv(CpuCtx *ctx) {
    apply_env(ctx, load<GuestFenv>(a0(ctx)), "fesetenv");
    set_ret(ctx, 0);
    ret(ctx);
}
/* int feholdexcept(fenv_t *envp): salva e "mascara" (flags não são acumuladas, sc_fp.h). */
void s_feholdexcept(CpuCtx *ctx) {
    s_fegetenv(ctx);
}
/* int feupdateenv(const fenv_t *envp) */
void s_feupdateenv(CpuCtx *ctx) {
    apply_env(ctx, load<GuestFenv>(a0(ctx)), "feupdateenv");
    set_ret(ctx, 0);
    ret(ctx);
}
/* int fegetround(void) */
void s_fegetround(CpuCtx *ctx) {
    set_ret(ctx, static_cast<int32_t>(ctx->x87_cw & kX87RcMask));
    ret(ctx);
}
/* int fesetround(int round) */
void s_fesetround(CpuCtx *ctx) {
    const uint32_t r = u32(a0(ctx));
    if (r & ~kGFeRoundMask) {
        set_ret(ctx, 1); // valor inválido: falha sem mudar nada
        ret(ctx);
        return;
    }
    if (r != 0) rounding_fatal(ctx, "fesetround", "argumento", r >> 10);
    set_ret(ctx, 0);
    ret(ctx);
}
/* Flags de exceção não são acumuladas pelo runtime (sc_fp.h): clear/raise são no-op, test → 0. */
void s_fe_ok0(CpuCtx *ctx) {
    set_ret(ctx, 0);
    ret(ctx);
}

constexpr Entry kTable[] = {
    SC_MATH("_sin", m_sin),
    SC_MATH("_cos", m_cos),
    SC_MATH("_tan", m_tan),
    SC_MATH("_asin", m_asin),
    SC_MATH("_acos", m_acos),
    SC_MATH("_atan", m_atan),
    SC_MATH("_atan2", m_atan2),
    SC_MATH("_sinh", m_sinh),
    SC_MATH("_cosh", m_cosh),
    SC_MATH("_tanh", m_tanh),
    SC_MATH("_exp", m_exp),
    SC_MATH("_exp2", m_exp2),
    SC_MATH("_expm1", m_expm1),
    SC_MATH("_log", m_log),
    SC_MATH("_log2", m_log2),
    SC_MATH("_log10", m_log10),
    SC_MATH("_log1p", m_log1p),
    SC_MATH("_pow", m_pow),
    SC_MATH("_sqrt", m_sqrt),
    SC_MATH("_cbrt", m_cbrt),
    SC_MATH("_hypot", m_hypot),
    SC_MATH("_fmod", m_fmod),
    SC_MATH("_ceil", m_ceil),
    SC_MATH("_floor", m_floor),
    SC_MATH("_trunc", m_trunc),
    SC_MATH("_round", m_round),
    SC_MATH("_rint", m_rint),
    SC_MATH("_nearbyint", m_nearbyint),
    SC_MATH("_fabs", m_fabs),
    SC_MATH("_copysign", m_copysign),
    SC_MATH("_fmin", m_fmin),
    SC_MATH("_fmax", m_fmax),
    SC_MATH("_ldexp", m_ldexp),
    SC_MATH("_frexp", m_frexp),
    SC_MATH("_modf", m_modf),
    SC_MATH("_lround", m_lround),
    SC_MATH("_lrint", m_lrint),
    SC_MATH("_sinf", m_sinf),
    SC_MATH("_cosf", m_cosf),
    SC_MATH("_tanf", m_tanf),
    SC_MATH("_asinf", m_asinf),
    SC_MATH("_acosf", m_acosf),
    SC_MATH("_atanf", m_atanf),
    SC_MATH("_atan2f", m_atan2f),
    SC_MATH("_sinhf", m_sinhf),
    SC_MATH("_coshf", m_coshf),
    SC_MATH("_tanhf", m_tanhf),
    SC_MATH("_expf", m_expf),
    SC_MATH("_exp2f", m_exp2f),
    SC_MATH("_logf", m_logf),
    SC_MATH("_log2f", m_log2f),
    SC_MATH("_log10f", m_log10f),
    SC_MATH("_powf", m_powf),
    SC_MATH("_sqrtf", m_sqrtf),
    SC_MATH("_cbrtf", m_cbrtf),
    SC_MATH("_hypotf", m_hypotf),
    SC_MATH("_fmodf", m_fmodf),
    SC_MATH("_ceilf", m_ceilf),
    SC_MATH("_floorf", m_floorf),
    SC_MATH("_truncf", m_truncf),
    SC_MATH("_roundf", m_roundf),
    SC_MATH("_rintf", m_rintf),
    SC_MATH("_nearbyintf", m_nearbyintf),
    SC_MATH("_fabsf", m_fabsf),
    SC_MATH("_copysignf", m_copysignf),
    SC_MATH("_fminf", m_fminf),
    SC_MATH("_fmaxf", m_fmaxf),
    SC_MATH("_ldexpf", m_ldexpf),
    SC_MATH("_frexpf", m_frexpf),
    SC_MATH("_modff", m_modff),
    SC_MATH("_lroundf", m_lroundf),
    SC_MATH("_lrintf", m_lrintf),
    SC_MATH("___powidf2", m_powidf2),
    SC_MATH("___powisf2", m_powisf2),
    SC_SHIM("___sincosf_stret", s_sincosf_stret),
    SC_SHIM("___sincos_stret", s_sincos_stret),
    SC_WRAP("___isnand", m_isnand),
    SC_WRAP("___isnanf", m_isnanf),
    SC_WRAP("___isinfd", m_isinfd),
    SC_WRAP("___isinff", m_isinff),
    SC_WRAP("___isfinited", m_isfinited),
    SC_WRAP("___isfinitef", m_isfinitef),
    SC_WRAP("___isnormald", m_isnormald),
    SC_WRAP("___isnormalf", m_isnormalf),
    SC_WRAP("___signbitd", m_signbitd),
    SC_WRAP("___signbitf", m_signbitf),
    SC_WRAP("___fpclassifyd", m_fpclassifyd),
    SC_WRAP("___fpclassifyf", m_fpclassifyf),
    SC_SHIM("_fegetenv", s_fegetenv),
    SC_SHIM("_fesetenv", s_fesetenv),
    SC_SHIM("_feholdexcept", s_feholdexcept),
    SC_SHIM("_feupdateenv", s_feupdateenv),
    SC_SHIM("_fegetround", s_fegetround),
    SC_SHIM("_fesetround", s_fesetround),
    SC_SHIM("_feclearexcept", s_fe_ok0),
    SC_SHIM("_feraiseexcept", s_fe_ok0),
    SC_SHIM("_fetestexcept", s_fe_ok0),
};

} // namespace

std::span<const Entry> table_math_fp() { return kTable; }

} // namespace sc_shim
