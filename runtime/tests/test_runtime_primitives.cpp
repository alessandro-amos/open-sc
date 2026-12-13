// test_runtime_primitives — sc_mem.h, sc_fp.h, sc_flags.h, ScVirtualStack e sc_dispatch (Fase 2).
//
// Variantes no ctest (mesmo fonte): -O3 -DSC_TSO=1, -O3 -DSC_TSO=0, -O3 -DSC_MEM_PLAIN=1 e UBSan
// (-fsanitize=undefined -fno-sanitize-recover=all -DSC_TSO=1). Os três modos de memória são
// exercitados em todas as variantes (templates sc_mem_load<ScMemMode::X>); a macro só escolhe o
// modo de sc_load32 & cia., conferido em test_mem_default_mode().
//
// No x86_64 (Rosetta 2) há ainda uma verificação cruzada contra as instruções x86 de verdade
// (asm inline). Não é a referência de D2 (essa é o runner Intel da Fase 2), só um alarme extra.
//
// Uso: test_runtime_primitives [SimCitysub] [fixups.bin]
#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>

#include <array>
#include <cfloat>
#include <cinttypes>
#include <cstdarg>
#include <cmath>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <limits>
#include <random>
#include <string>
#include <utility>
#include <vector>

#include "sc_lift_rt.h"
#include "sc_loader.h"

#if defined(__x86_64__)
#include <immintrin.h>
#endif

namespace {

int g_fail = 0;
int g_checks = 0;

#define CHECK(c)                                                                \
    do {                                                                        \
        ++g_checks;                                                             \
        if (!(c)) {                                                             \
            ++g_fail;                                                           \
            std::fprintf(stderr, "FALHOU %s:%d: %s\n", __FILE__, __LINE__, #c); \
        }                                                                       \
    } while (0)

#define CHECK_EQ(a, b)                                                                                            \
    do {                                                                                                          \
        ++g_checks;                                                                                               \
        const auto va_ = (a);                                                                                     \
        const auto vb_ = (b);                                                                                     \
        if (!(va_ == vb_)) {                                                                                      \
            ++g_fail;                                                                                             \
            std::fprintf(stderr, "FALHOU %s:%d: %s == %s (0x%" PRIx64 " != 0x%" PRIx64 ")\n", __FILE__, __LINE__, \
                         #a, #b, static_cast<uint64_t>(va_), static_cast<uint64_t>(vb_));                         \
        }                                                                                                         \
    } while (0)

// Laços grandes: conta 1 verificação por laço e reporta só as primeiras falhas.
struct Bulk {
    const char *name;
    uint64_t n = 0, bad = 0;
    explicit Bulk(const char *nm) : name(nm) {}
    __attribute__((format(printf, 2, 3))) void fail(const char *f, ...) {
        if (bad++ < 8) {
            std::fprintf(stderr, "FALHOU [%s] ", name);
            va_list ap;
            va_start(ap, f);
            std::vfprintf(stderr, f, ap);
            va_end(ap);
            std::fprintf(stderr, "\n");
        }
    }
    void ok() { ++n; }
    ~Bulk() {
        ++g_checks;
        if (bad) {
            ++g_fail;
            std::fprintf(stderr, "FALHOU [%s]: %" PRIu64 " de %" PRIu64 " casos\n", name, bad, n + bad);
        }
    }
};

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;

uint64_t addr_of(const void *p) { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(p)); }
uint32_t fb(float f) { return sc_f32_bits(f); }
uint64_t db(double d) { return sc_f64_bits(d); }
float bf(uint32_t u) { return sc_f32_from(u); }
double bd(uint64_t u) { return sc_f64_from(u); }

// ---- processo filho (abort / SIGSEGV) ----------------------------------------------------------

constexpr int kExitAbort = 200;
constexpr int kExitSegv = 201;

struct ChildResult {
    int exit_code = -1; // -1 = morto por sinal não tratado
    std::string err;
};

void on_abort(int) { ::_exit(kExitAbort); }
void on_segv(int) { ::_exit(kExitSegv); }

template <class F>
ChildResult run_child(F f) {
    int p[2];
    if (::pipe(p) != 0) std::abort();
    std::fflush(stdout);
    std::fflush(stderr);
    const pid_t pid = ::fork();
    if (pid == 0) {
        ::dup2(p[1], 2);
        ::close(p[0]);
        ::close(p[1]);
        // Tratar os sinais evita o ReportCrash do macOS (lento) e distingue abort de SIGSEGV.
        std::signal(SIGABRT, on_abort);
        std::signal(SIGSEGV, on_segv);
        std::signal(SIGBUS, on_segv);
        f();
        ::_exit(0);
    }
    ::close(p[1]);
    ChildResult r;
    char buf[4096];
    for (;;) {
        const ssize_t n = ::read(p[0], buf, sizeof buf);
        if (n <= 0) break;
        r.err.append(buf, static_cast<size_t>(n));
    }
    ::close(p[0]);
    int st = 0;
    ::waitpid(pid, &st, 0);
    r.exit_code = WIFEXITED(st) ? WEXITSTATUS(st) : -1;
    return r;
}

// abort() com `want` no stderr e sem relato de UBSan.
template <class F>
void expect_abort(const char *label, const std::string &want, F f) {
    const ChildResult r = run_child(f);
    const bool ok = r.exit_code == kExitAbort && r.err.find(want) != std::string::npos &&
                    r.err.find("runtime error") == std::string::npos;
    ++g_checks;
    if (!ok) {
        ++g_fail;
        std::fprintf(stderr, "FALHOU [%s]: exit=%d, esperado abort com \"%s\"; stderr:\n%s\n", label, r.exit_code,
                     want.c_str(), r.err.c_str());
    }
}

// ================================================================================================
// sc_mem.h
// ================================================================================================

template <ScMemMode M, class T>
void mem_case(Bulk &b, uint8_t *buf, size_t buflen) {
    std::mt19937_64 rng(0x5C00 + sizeof(T) * 7 + static_cast<unsigned>(M));
    std::vector<uint8_t> ref(buflen);
    for (unsigned off = 0; off < 40; ++off) { // 0..15 pedidos; até 39 para cruzar 16 e 32 B
        for (int rep = 0; rep < 4; ++rep) {
            for (size_t i = 0; i < buflen; ++i) buf[i] = static_cast<uint8_t>(rng());
            std::memcpy(ref.data(), buf, buflen);
            const uint64_t a = addr_of(buf + 16 + off);
            // leitura de padrão já presente
            T want;
            std::memcpy(&want, ref.data() + 16 + off, sizeof(T));
            const T got = sc_mem_load<M, T>(a);
            if (got != want) b.fail("load off=%u size=%zu", off, sizeof(T));
            // escrita: só os sizeof(T) bytes mudam
            const T v = static_cast<T>(rng());
            sc_mem_store<M, T>(a, v);
            std::memcpy(ref.data() + 16 + off, &v, sizeof(T));
            if (std::memcmp(ref.data(), buf, buflen) != 0) b.fail("store off=%u size=%zu", off, sizeof(T));
            if (sc_mem_load<M, T>(a) != v) b.fail("roundtrip off=%u size=%zu", off, sizeof(T));
            b.ok();
        }
    }
}

template <ScMemMode M>
void mem_case128(Bulk &b, uint8_t *buf, size_t buflen) {
    std::mt19937_64 rng(0x128 + static_cast<unsigned>(M));
    std::vector<uint8_t> ref(buflen);
    for (unsigned off = 0; off < 40; ++off) {
        for (size_t i = 0; i < buflen; ++i) buf[i] = static_cast<uint8_t>(rng());
        std::memcpy(ref.data(), buf, buflen);
        const uint64_t a = addr_of(buf + 16 + off);
        ScXmm got = sc_mem_load128<M>(a);
        if (std::memcmp(&got, ref.data() + 16 + off, 16) != 0) b.fail("load128 off=%u", off);
        ScXmm v;
        v.u64[0] = rng();
        v.u64[1] = rng();
        sc_mem_store128<M>(a, v);
        std::memcpy(ref.data() + 16 + off, &v, 16);
        if (std::memcmp(ref.data(), buf, buflen) != 0) b.fail("store128 off=%u", off);
        b.ok();
    }
}

template <ScMemMode M>
void mem_mode(const char *name) {
    alignas(64) uint8_t buf[96];
    std::string n = std::string("sc_mem ") + name;
    Bulk b(n.c_str());
    mem_case<M, uint8_t>(b, buf, sizeof buf);
    mem_case<M, uint16_t>(b, buf, sizeof buf);
    mem_case<M, uint32_t>(b, buf, sizeof buf);
    mem_case<M, uint64_t>(b, buf, sizeof buf);
    mem_case128<M>(b, buf, sizeof buf);
}

void test_mem_default_mode() {
#if SC_MEM_PLAIN
    CHECK(kScMemMode == ScMemMode::Plain);
#elif SC_TSO || defined(__x86_64__)
    CHECK(kScMemMode == ScMemMode::Tso);
#else
    CHECK(kScMemMode == ScMemMode::Relaxed);
#endif
}

void test_mem() {
    mem_mode<ScMemMode::Tso>("TSO");
    mem_mode<ScMemMode::Relaxed>("relaxed");
    mem_mode<ScMemMode::Plain>("plain");
    test_mem_default_mode();

    // API da unidade + pilha + float/double + 128, em todos os offsets 0..23
    alignas(64) uint8_t buf[64];
    Bulk b("sc_mem API da unidade");
    for (unsigned off = 0; off < 24; ++off) {
        std::memset(buf, 0xEE, sizeof buf);
        const uint64_t a = addr_of(buf + 8 + off);
        sc_store8(a, 0x81);
        if (sc_load8(a) != 0x81 || sc_load_stack8(a) != 0x81) b.fail("8 off=%u", off);
        sc_store16(a, 0x8382);
        if (sc_load16(a) != 0x8382 || sc_load_stack16(a) != 0x8382) b.fail("16 off=%u", off);
        sc_store32(a, 0x87868584u);
        if (sc_load32(a) != 0x87868584u || sc_load_stack32(a) != 0x87868584u) b.fail("32 off=%u", off);
        sc_store64(a, 0x8F8E8D8C8B8A8988ull);
        if (sc_load64(a) != 0x8F8E8D8C8B8A8988ull || sc_load_stack64(a) != 0x8F8E8D8C8B8A8988ull) b.fail("64 off=%u", off);
        if (buf[8 + off - 1 + (off == 0 ? 1 : 0)] != (off == 0 ? 0x88 : 0xEE) || buf[8 + off + 8] != 0xEE)
            b.fail("vizinhos off=%u", off);
        sc_store_stack64(a, 0x1122334455667788ull);
        if (sc_load64(a) != 0x1122334455667788ull) b.fail("stack64 off=%u", off);
        sc_store_stack32(a, 0xA1A2A3A4u);
        sc_store_stack16(a + 4, 0xB1B2);
        sc_store_stack8(a + 6, 0xC1);
        if (sc_load64(a) != 0x11C1B1B2A1A2A3A4ull) b.fail("stack mix off=%u", off);
        // SNaN e payloads atravessam load/store sem alteração (só bit_cast)
        sc_store_f32(a, bf(0x7F800001u));
        if (fb(sc_load_f32(a)) != 0x7F800001u) b.fail("f32 snan off=%u", off);
        sc_store_f64(a, bd(0xFFF0000000000003ull));
        if (db(sc_load_f64(a)) != 0xFFF0000000000003ull) b.fail("f64 snan off=%u", off);
        ScXmm x;
        for (int i = 0; i < 16; ++i) x.u8[i] = static_cast<uint8_t>(0x40 + i);
        sc_store128(a, x);
        ScXmm y = sc_load128(a), z = sc_load_stack128(a);
        if (std::memcmp(&x, &y, 16) || std::memcmp(&x, &z, 16)) b.fail("128 off=%u", off);
        sc_store_stack128(a, z);
        if (std::memcmp(buf + 8 + off, &x, 16)) b.fail("stack128 off=%u", off);
        b.ok();
    }

    // push/pop
    alignas(16) uint8_t stk[64] = {};
    CpuCtx c;
    c.rsp = addr_of(stk + 64);
    sc_push64(&c, 0x1111222233334444ull);
    sc_push64_stack(&c, 0x5555666677778888ull);
    CHECK_EQ(c.rsp, addr_of(stk + 48));
    uint64_t w0, w1;
    std::memcpy(&w0, stk + 56, 8);
    std::memcpy(&w1, stk + 48, 8);
    CHECK_EQ(w0, 0x1111222233334444ull);
    CHECK_EQ(w1, 0x5555666677778888ull);
    CHECK_EQ(sc_pop64(&c), 0x5555666677778888ull);
    CHECK_EQ(sc_pop64_stack(&c), 0x1111222233334444ull);
    CHECK_EQ(c.rsp, addr_of(stk + 64));
    // rsp desalinhado (push depois de sub rsp, 4): caminho memcpy
    c.rsp = addr_of(stk + 60);
    sc_push64(&c, 0xDEADBEEFCAFEF00Dull);
    CHECK_EQ(c.rsp, addr_of(stk + 52));
    CHECK_EQ(sc_pop64(&c), 0xDEADBEEFCAFEF00Dull);
}

// ================================================================================================
// sc_fp.h
// ================================================================================================

constexpr uint32_t MX = SC_MXCSR_DEFAULT;     // 0x1F80
constexpr uint32_t MX_FTZ = 0x9F80;           // FTZ
constexpr uint32_t MX_DAZ = 0x1FC0;           // DAZ
constexpr uint32_t MX_FTZ_DAZ = 0x9FC0;       // FTZ + DAZ
constexpr uint32_t kFltMin = 0x00800000u;
constexpr uint32_t kOneMinusUlp = 0x3F7FFFFFu; // 1 - 2^-24

// Referência independente de FTZ para float: arredonda a 24 bits com expoente ilimitado
// escalando por 2^200 (vira normal em double→float) e compara com FLT_MIN·2^200.
bool ref_tiny_f32(double exact) {
    if (exact == 0.0 || !std::isfinite(exact)) return false;
    const float scaled = static_cast<float>(std::ldexp(std::fabs(exact), 100)); // ~2^-26: normal
    return static_cast<double>(scaled) < std::ldexp(static_cast<double>(FLT_MIN), 100);
}
// Idem para double: (a·2^k)·b na faixa normal = arredondamento com expoente ilimitado.
bool ref_tiny_f64_mul(double a, double b) {
    if (a == 0.0 || b == 0.0 || !std::isfinite(a) || !std::isfinite(b)) return false;
    int ea, eb;
    std::frexp(a, &ea);
    std::frexp(b, &eb);
    const int k = -(ea + eb) - 1; // leva o produto para ~2^-1 (normal, sem overflow)
    const int ka = k / 2, kb = k - ka;
    const double p = std::ldexp(a, ka) * std::ldexp(b, kb);
    return std::fabs(p) < std::ldexp(DBL_MIN, k);
}

void test_fp_ftz_f32() {
    // (1 - 2^-24)·FLT_MIN: x86 com FTZ → ±0; sem FTZ → 0x00800000 (arredonda para FLT_MIN).
    CHECK_EQ(fb(sc_mulss(bf(kOneMinusUlp), bf(kFltMin), MX_FTZ)), 0x00000000u);
    CHECK_EQ(fb(sc_mulss(bf(kOneMinusUlp | 0x80000000u), bf(kFltMin), MX_FTZ)), 0x80000000u);
    CHECK_EQ(fb(sc_mulss(bf(kOneMinusUlp), bf(kFltMin | 0x80000000u), MX_FTZ)), 0x80000000u);
    CHECK_EQ(fb(sc_mulss(bf(kOneMinusUlp), bf(kFltMin), MX)), kFltMin);
    CHECK_EQ(fb(sc_ftz_f32_exact(static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, FLT_MIN, MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_ftz_f32_exact(-static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, -FLT_MIN, MX_FTZ)), 0x80000000u);
    CHECK_EQ(fb(sc_ftz_f32_exact(static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, FLT_MIN, MX)), kFltMin);
    // Ponto médio exato (2^25 - 1)·2^-151 = 18631·2^-75 × 1801·2^-76: arredonda (par) para FLT_MIN com
    // expoente ilimitado → não é tiny → FLT_MIN (também medido no Rosetta 2).
    const float x = std::ldexp(18631.0f, -75), y = std::ldexp(1801.0f, -76);
    CHECK_EQ(fb(sc_mulss(x, y, MX_FTZ)), kFltMin);
    CHECK_EQ(fb(sc_mulss(-x, y, MX_FTZ)), kFltMin | 0x80000000u);
    // FLT_MIN / (1 + 2^-23) ≈ FLT_MIN·(1 - 2^-23): tiny; arredondado na grade denormal = FLT_MIN - 2^-149.
    CHECK_EQ(fb(sc_divss(bf(kFltMin), bf(0x3F800001u), MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_divss(bf(kFltMin), bf(0x3F800001u), MX)), 0x007FFFFFu);
    // Denormal produzido por subtração: FTZ zera, sem FTZ fica
    CHECK_EQ(fb(sc_subss(bf(0x00800001u), bf(0x00800000u), MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_subss(bf(0x00800001u), bf(0x00800000u), MX)), 1u);
    CHECK_EQ(fb(sc_subss(bf(0x00800000u), bf(0x00800001u), MX_FTZ)), 0x80000000u);
    CHECK_EQ(fb(sc_addss(bf(0x00800000u), bf(0x80000001u), MX_FTZ)), 0u); // FLT_MIN - min_denorm
    CHECK_EQ(fb(sc_addss(bf(0x00400000u), bf(0x00400000u), MX_FTZ)), kFltMin); // denorm+denorm = FLT_MIN
    // FTZ não afeta entradas denormais (isso é DAZ): denorm·1 com FTZ → resultado tiny → 0
    CHECK_EQ(fb(sc_mulss(bf(0x00000005u), 1.0f, MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_mulss(bf(0x00000005u), 1.0f, MX)), 5u);
    CHECK_EQ(fb(sc_mulss(bf(0x00000005u), 0x1p30f, MX_FTZ)), fb(5 * 0x1p-149f * 0x1p30f));
    // underflow total para zero mantém sinal com ou sem FTZ
    CHECK_EQ(fb(sc_mulss(-FLT_MIN, FLT_MIN, MX)), 0x80000000u);
    CHECK_EQ(fb(sc_mulss(-FLT_MIN, FLT_MIN, MX_FTZ)), 0x80000000u);
    // cvtsd2ss com FTZ
    CHECK_EQ(fb(sc_cvtsd2ss(static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_cvtsd2ss(-static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, MX_FTZ)), 0x80000000u);
    CHECK_EQ(fb(sc_cvtsd2ss(static_cast<double>(bf(kOneMinusUlp)) * FLT_MIN, MX)), kFltMin);
    CHECK_EQ(fb(sc_cvtsd2ss(0x1.ffffffp-127, MX_FTZ)), kFltMin);       // ponto médio → FLT_MIN
    CHECK_EQ(fb(sc_cvtsd2ss(0x1.fffffefffffffp-127, MX_FTZ)), 0u);     // logo abaixo → 0
    CHECK_EQ(fb(sc_cvtsd2ss(1e-40, MX)), fb(1e-40f));
    CHECK_EQ(fb(sc_cvtsd2ss(1e-40, MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_cvtsd2ss(1e-300, MX_FTZ)), 0u);
    CHECK_EQ(fb(sc_cvtsd2ss(-1e-300, MX)), 0x80000000u);

    // Varredura aleatória de mul/div/add em torno de FLT_MIN contra a referência escalada.
    Bulk b("FTZ f32 aleatório vs referência escalada");
    std::mt19937_64 rng(42);
    for (int i = 0; i < 400000; ++i) {
        const int op = static_cast<int>(rng() % 4);
        const uint32_t ma = static_cast<uint32_t>(rng()) & 0x807FFFFFu, mb = static_cast<uint32_t>(rng()) & 0x807FFFFFu;
        int e1 = static_cast<int>(rng() % 120) + 4; // expoente bruto 4..123
        int e2;
        if (op == 2) e2 = 128 - e1 + 1 - static_cast<int>(rng() % 3); // a·b ≈ 2^-126
        else if (op == 3) e2 = e1 + 126 - static_cast<int>(rng() % 3) + 1;
        else e2 = e1;
        if (e2 < 1 || e2 > 254) continue;
        float a = bf(ma | (static_cast<uint32_t>(e1) << 23)), c = bf(mb | (static_cast<uint32_t>(e2) << 23));
        if (op <= 1) { // soma/subtração tiny: a e c perto de FLT_MIN
            a = bf((static_cast<uint32_t>(rng()) & 0x80FFFFFFu));
            c = bf((static_cast<uint32_t>(rng()) & 0x80FFFFFFu));
        }
        double ex;
        float got, native;
        switch (op) {
        case 0: ex = double(a) + double(c); got = sc_addss(a, c, MX_FTZ); native = a + c; break;
        case 1: ex = double(a) - double(c); got = sc_subss(a, c, MX_FTZ); native = a - c; break;
        case 2: ex = double(a) * double(c); got = sc_mulss(a, c, MX_FTZ); native = a * c; break;
        default: ex = double(a) / double(c); got = sc_divss(a, c, MX_FTZ); native = a / c; break;
        }
        const uint32_t want = ref_tiny_f32(ex) ? (std::signbit(ex) ? 0x80000000u : 0u) : fb(native);
        if (fb(got) != want) b.fail("op=%d a=%08x c=%08x got=%08x want=%08x", op, fb(a), fb(c), fb(got), want);
        else b.ok();
        // sem FTZ: idêntico ao IEEE nativo
        float g0;
        switch (op) {
        case 0: g0 = sc_addss(a, c, MX); break;
        case 1: g0 = sc_subss(a, c, MX); break;
        case 2: g0 = sc_mulss(a, c, MX); break;
        default: g0 = sc_divss(a, c, MX); break;
        }
        if (fb(g0) != fb(native)) b.fail("sem FTZ op=%d a=%08x c=%08x", op, fb(a), fb(c));
    }
}

void test_fp_ftz_f64() {
    const double dmin = DBL_MIN;
    const double one_minus = bd(0x3FEFFFFFFFFFFFFFull); // 1 - 2^-53
    CHECK_EQ(db(sc_mulsd(one_minus, dmin, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_mulsd(-one_minus, dmin, MX_FTZ)), 0x8000000000000000ull);
    CHECK_EQ(db(sc_mulsd(one_minus, dmin, MX)), db(dmin)); // arredonda para DBL_MIN na grade denormal
    CHECK_EQ(db(sc_mulsd(0.5, dmin, MX)), 0x0008000000000000ull);
    CHECK_EQ(db(sc_mulsd(0.5, dmin, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_mulsd(-0.5, dmin, MX_FTZ)), 0x8000000000000000ull);
    CHECK_EQ(db(sc_divsd(dmin, 2.0, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_divsd(dmin, bd(0x3FF0000000000001ull), MX_FTZ)), 0ull); // tiny, arredonda p/ DBL_MIN - ulp
    CHECK_EQ(db(sc_divsd(dmin, bd(0x3FF0000000000001ull), MX)), 0x000FFFFFFFFFFFFFull);
    CHECK_EQ(db(sc_divsd(dmin, 1.0, MX_FTZ)), db(dmin));
    CHECK_EQ(db(sc_mulsd(dmin, 1.0, MX_FTZ)), db(dmin));
    CHECK_EQ(db(sc_subsd(bd(0x0010000000000001ull), dmin, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_subsd(bd(0x0010000000000001ull), dmin, MX)), 1ull);
    CHECK_EQ(db(sc_subsd(dmin, bd(0x0010000000000001ull), MX_FTZ)), 0x8000000000000000ull);
    CHECK_EQ(db(sc_addsd(bd(0x0008000000000000ull), bd(0x0008000000000000ull), MX_FTZ)), db(dmin));
    CHECK_EQ(db(sc_addsd(bd(1), bd(1), MX)), 2ull);
    CHECK_EQ(db(sc_addsd(bd(1), bd(1), MX_FTZ)), 0ull);
    // denormal · grande → normal (sem flush)
    CHECK_EQ(db(sc_mulsd(bd(3), 0x1p100, MX_FTZ)), db(3 * 0x1p-1074 * 0x1p100));
    // grande · minúsculo (frexp evita overflow intermediário)
    CHECK_EQ(db(sc_mulsd(0x1p20, 0x1p-1050, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_mulsd(0x1p20, 0x1p-1050, MX)), db(0x1p-1030));
    CHECK_EQ(db(sc_mulsd(0x1p48, 0x1p-1070, MX_FTZ)), db(0x1p-1022));
    CHECK_EQ(db(sc_mulsd(0x1p1000, bd(1), MX_FTZ)), db(0x1p-74));
    // sc_ftz_f64_from_op direto
    CHECK_EQ(db(sc_ftz_f64_from_op(ScFpOp::Mul, one_minus, dmin, dmin, MX_FTZ)), 0ull);
    CHECK_EQ(db(sc_ftz_f64_from_op(ScFpOp::Mul, one_minus, dmin, dmin, MX)), db(dmin));
    CHECK_EQ(db(sc_ftz_f64_from_op(ScFpOp::Add, 1.0, 2.0, 3.0, MX_FTZ)), db(3.0));

    Bulk b("FTZ f64 mul/div aleatório vs referência escalada");
    std::mt19937_64 rng(7);
    for (int i = 0; i < 400000; ++i) {
        const bool div = rng() & 1;
        const uint64_t ma = rng() & 0x800FFFFFFFFFFFFFull, mb = rng() & 0x800FFFFFFFFFFFFFull;
        const int e1 = static_cast<int>(rng() % 1500) + 280;
        int e2 = div ? e1 + 1022 + 1 - static_cast<int>(rng() % 3) : 1023 + 1023 - 1022 - e1 + static_cast<int>(rng() % 3) - 1;
        if (e1 < 1 || e1 > 2046 || e2 < 1 || e2 > 2046) continue;
        const double a = bd(ma | (uint64_t(e1) << 52)), c = bd(mb | (uint64_t(e2) << 52));
        double got, native;
        bool tiny;
        if (div) {
            got = sc_divsd(a, c, MX_FTZ);
            native = a / c;
            // quociente: a/c tiny ⇔ (a·2^k)/c < DBL_MIN·2^k
            int ea, ec;
            std::frexp(a, &ea);
            std::frexp(c, &ec);
            const int k = -(ea - ec);
            const double q = std::ldexp(a, k) / c;
            tiny = native != 0.0 && std::fabs(q) < std::ldexp(DBL_MIN, k);
        } else {
            got = sc_mulsd(a, c, MX_FTZ);
            native = a * c;
            tiny = native != 0.0 && ref_tiny_f64_mul(a, c);
        }
        const uint64_t want = tiny ? (std::signbit(native) ? 0x8000000000000000ull : 0ull) : db(native);
        if (db(got) != want) b.fail("div=%d a=%016" PRIx64 " c=%016" PRIx64 " got=%016" PRIx64 " want=%016" PRIx64, div, db(a), db(c), db(got), want);
        else b.ok();
    }
}

void test_fp_daz() {
    const float dn = bf(0x00000123u), ndn = bf(0x80000123u);
    CHECK_EQ(fb(sc_daz_f32(dn, MX_DAZ)), 0u);
    CHECK_EQ(fb(sc_daz_f32(ndn, MX_DAZ)), 0x80000000u);
    CHECK_EQ(fb(sc_daz_f32(dn, MX)), 0x123u);
    CHECK_EQ(fb(sc_daz_f32(FLT_MIN, MX_DAZ)), kFltMin);
    CHECK_EQ(fb(sc_daz_f32(bf(0x7F800001u), MX_DAZ)), 0x7F800001u);
    CHECK_EQ(db(sc_daz_f64(bd(0x8000000000000001ull), MX_DAZ)), 0x8000000000000000ull);
    CHECK_EQ(db(sc_daz_f64(bd(0x000FFFFFFFFFFFFFull), MX_DAZ)), 0ull);
    CHECK_EQ(db(sc_daz_f64(bd(0x000FFFFFFFFFFFFFull), MX)), 0x000FFFFFFFFFFFFFull);
    CHECK_EQ(db(sc_daz_f64(DBL_MIN, MX_DAZ)), db(DBL_MIN));
    // nas operações
    CHECK_EQ(fb(sc_addss(dn, 0.0f, MX)), 0x123u);
    CHECK_EQ(fb(sc_addss(dn, 0.0f, MX_DAZ)), 0u);
    CHECK_EQ(fb(sc_addss(ndn, -0.0f, MX_DAZ)), 0x80000000u); // -0 + -0 = -0
    CHECK_EQ(fb(sc_mulss(dn, 0x1p100f, MX_DAZ)), 0u);
    CHECK_EQ(fb(sc_mulss(ndn, 0x1p100f, MX_DAZ)), 0x80000000u);
    CHECK_EQ(fb(sc_mulss(dn, 0x1p100f, MX)), fb(0x123 * 0x1p-149f * 0x1p100f));
    CHECK_EQ(fb(sc_divss(1.0f, dn, MX_DAZ)), 0x7F800000u);   // 1/+0 = +inf
    CHECK_EQ(fb(sc_divss(1.0f, ndn, MX_DAZ)), 0xFF800000u);  // 1/-0 = -inf
    CHECK_EQ(fb(sc_divss(dn, dn, MX_DAZ)), SC_QNAN_F32);     // 0/0
    CHECK_EQ(fb(sc_sqrtss(ndn, MX_DAZ)), 0x80000000u);      // √-0 = -0
    CHECK_EQ(fb(sc_sqrtss(ndn, MX)), SC_QNAN_F32);          // √negativo
    CHECK_EQ(db(sc_addsd(bd(5), 0.0, MX_DAZ)), 0ull);
    CHECK_EQ(db(sc_mulsd(bd(5), 0x1p200, MX_DAZ)), 0ull);
    CHECK_EQ(db(sc_cvtss2sd(dn, MX)), db(static_cast<double>(dn)));
    CHECK_EQ(db(sc_cvtss2sd(dn, MX_DAZ)), 0ull);
    CHECK_EQ(db(sc_cvtss2sd(ndn, MX_DAZ)), 0x8000000000000000ull);
    CHECK_EQ(fb(sc_cvtsd2ss(bd(0x8000000000000007ull), MX_DAZ)), 0x80000000u);
    // ucomiss: denormal == 0 só com DAZ
    CHECK_EQ(sc_ucomiss(dn, 0.0f, MX), SC_FPCMP_GREATER);
    CHECK_EQ(sc_ucomiss(dn, 0.0f, MX_DAZ), SC_FPCMP_EQUAL);
    CHECK_EQ(sc_ucomisd(bd(1), -0.0, MX_DAZ), SC_FPCMP_EQUAL);
    // FTZ + DAZ juntos
    CHECK_EQ(fb(sc_addss(dn, FLT_MIN, MX_FTZ_DAZ)), kFltMin);
    CHECK_EQ(fb(sc_subss(FLT_MIN, bf(0x00000001u), MX_FTZ)), 0u);  // 2^-126 - 2^-149: tiny
    CHECK_EQ(fb(sc_subss(FLT_MIN, bf(0x00000001u), MX_FTZ_DAZ)), kFltMin);
}

void test_fp_nan_minmax() {
    const float qn = bf(0x7FC00002u), sn = bf(0x7F800001u), nqn = bf(0xFF800005u);
    // canônico x86
    CHECK_EQ(fb(sc_addss(INFINITY, -INFINITY, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_subss(INFINITY, INFINITY, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_mulss(0.0f, INFINITY, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_divss(0.0f, 0.0f, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_divss(INFINITY, -INFINITY, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_sqrtss(-1.0f, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_sqrtss(-INFINITY, MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_sqrtss(-0.0f, MX)), 0x80000000u);
    CHECK_EQ(fb(sc_sqrtss(INFINITY, MX)), 0x7F800000u);
    CHECK_EQ(db(sc_addsd(INFINITY, -INFINITY, MX)), 0xFFF8000000000000ull);
    CHECK_EQ(db(sc_mulsd(-0.0, INFINITY, MX)), 0xFFF8000000000000ull);
    CHECK_EQ(db(sc_divsd(0.0, -0.0, MX)), 0xFFF8000000000000ull);
    CHECK_EQ(db(sc_sqrtsd(-2.0, MX)), 0xFFF8000000000000ull);
    // propagação do 1º NaN, SNaN aquietado
    CHECK_EQ(fb(sc_addss(sn, qn, MX)), 0x7FC00001u);
    CHECK_EQ(fb(sc_addss(qn, sn, MX)), 0x7FC00002u);
    CHECK_EQ(fb(sc_mulss(1.0f, nqn, MX)), 0xFFC00005u);
    CHECK_EQ(fb(sc_divss(nqn, 0.0f, MX)), 0xFFC00005u);
    CHECK_EQ(fb(sc_subss(INFINITY, sn, MX)), 0x7FC00001u);
    CHECK_EQ(fb(sc_sqrtss(sn, MX)), 0x7FC00001u);
    CHECK_EQ(db(sc_addsd(bd(0x7FF0000000000001ull), bd(0x7FF8000000000002ull), MX)), 0x7FF8000000000001ull);
    CHECK_EQ(db(sc_subsd(2.0, bd(0xFFF0000000000009ull), MX)), 0xFFF8000000000009ull);
    CHECK_EQ(db(sc_sqrtsd(bd(0x7FF0000000000009ull), MX)), 0x7FF8000000000009ull);
    // cvt de NaN: payload truncado/estendido e aquietado
    CHECK_EQ(db(sc_cvtss2sd(sn, MX)), 0x7FF8000020000000ull);
    CHECK_EQ(db(sc_cvtss2sd(bf(0xFFC00000u), MX)), 0xFFF8000000000000ull);
    CHECK_EQ(fb(sc_cvtsd2ss(bd(0xFFF8000000000000ull), MX)), 0xFFC00000u);
    CHECK_EQ(fb(sc_cvtsd2ss(bd(0x7FF0000020000000ull), MX)), 0x7FC00001u);
    CHECK_EQ(fb(sc_cvtsd2ss(bd(0x7FF0000000000001ull), MX)), 0x7FC00000u);

    // min/max: a < b ? a : b; NaN ou ±0 → 2º operando intacto (SNaN não aquietado)
    CHECK_EQ(fb(sc_minss(1.0f, 2.0f, MX)), fb(1.0f));
    CHECK_EQ(fb(sc_minss(2.0f, 1.0f, MX)), fb(1.0f));
    CHECK_EQ(fb(sc_maxss(1.0f, 2.0f, MX)), fb(2.0f));
    CHECK_EQ(fb(sc_minss(qn, 1.0f, MX)), fb(1.0f));
    CHECK_EQ(fb(sc_minss(1.0f, qn, MX)), 0x7FC00002u);
    CHECK_EQ(fb(sc_minss(1.0f, sn, MX)), 0x7F800001u);
    CHECK_EQ(fb(sc_maxss(sn, 1.0f, MX)), fb(1.0f));
    CHECK_EQ(fb(sc_maxss(1.0f, sn, MX)), 0x7F800001u);
    CHECK_EQ(fb(sc_minss(sn, qn, MX)), 0x7FC00002u);
    CHECK_EQ(fb(sc_minss(0.0f, -0.0f, MX)), 0x80000000u);
    CHECK_EQ(fb(sc_minss(-0.0f, 0.0f, MX)), 0x00000000u);
    CHECK_EQ(fb(sc_maxss(0.0f, -0.0f, MX)), 0x80000000u);
    CHECK_EQ(fb(sc_maxss(-0.0f, 0.0f, MX)), 0x00000000u);
    CHECK_EQ(fb(sc_minss(-INFINITY, INFINITY, MX)), 0xFF800000u);
    CHECK_EQ(db(sc_minsd(0.0, -0.0, MX)), 0x8000000000000000ull);
    CHECK_EQ(db(sc_maxsd(-0.0, 0.0, MX)), 0ull);
    CHECK_EQ(db(sc_minsd(1.0, bd(0x7FF0000000000001ull), MX)), 0x7FF0000000000001ull);
    CHECK_EQ(db(sc_maxsd(bd(0x7FF0000000000001ull), -5.0, MX)), db(-5.0));
    CHECK_EQ(db(sc_minsd(-1.0, -2.0, MX)), db(-2.0));
    // min/max sem FTZ: denormal sai intacto com FTZ ligado
    CHECK_EQ(fb(sc_minss(bf(0x00000003u), 1.0f, MX_FTZ)), 3u);
    CHECK_EQ(db(sc_maxsd(bd(3), -1.0, MX_FTZ)), 3ull);
    // DAZ na entrada: denormal vira ±0 e a regra de ±0 vale
    CHECK_EQ(fb(sc_minss(bf(0x00000003u), 1.0f, MX_DAZ)), 0u);
    CHECK_EQ(fb(sc_minss(bf(0x80000003u), 0.0f, MX_DAZ)), 0u);       // -0 vs +0 → 2º
    CHECK_EQ(fb(sc_minss(0.0f, bf(0x80000003u), MX_DAZ)), 0x80000000u);
    CHECK_EQ(fb(sc_minss(bf(0x80000003u), 0.0f, MX)), 0x80000003u);  // sem DAZ: -denorm < 0
    CHECK_EQ(db(sc_maxsd(bd(0x8000000000000003ull), -1.0, MX_DAZ)), 0x8000000000000000ull);

    // empacotadas: semântica por lane
    ScXmm a, b;
    const float la[4] = {bf(kOneMinusUlp), qn, 0.0f, 3.0f};
    const float lb[4] = {FLT_MIN, 1.0f, -0.0f, bf(0x00000002u)};
    std::memcpy(&a, la, 16);
    std::memcpy(&b, lb, 16);
    ScXmm r = sc_mulps(a, b, MX_FTZ);
    CHECK_EQ(r.u32[0], 0u);
    CHECK_EQ(r.u32[1], 0x7FC00002u);
    CHECK_EQ(r.u32[2], 0x80000000u);
    CHECK_EQ(r.u32[3], 0u); // 3·2^-148 é denormal → FTZ
    r = sc_mulps(a, b, MX);
    CHECK_EQ(r.u32[0], kFltMin);
    r = sc_minps(a, b, MX);
    CHECK_EQ(r.u32[0], fb(FLT_MIN));
    CHECK_EQ(r.u32[1], fb(1.0f));
    CHECK_EQ(r.u32[2], 0x80000000u);
    CHECK_EQ(r.u32[3], 2u);
    r = sc_maxps(a, b, MX_DAZ);
    CHECK_EQ(r.u32[0], kOneMinusUlp);
    CHECK_EQ(r.u32[3], fb(3.0f));
    r = sc_addps(a, b, MX);
    CHECK_EQ(r.u32[1], 0x7FC00002u);
    CHECK_EQ(r.u32[2], 0u); // +0 + -0 = +0
    r = sc_subps(a, b, MX);
    CHECK_EQ(r.u32[2], 0u);
    r = sc_divps(a, b, MX);
    CHECK_EQ(r.u32[2], SC_QNAN_F32);
    r = sc_sqrtps(b, MX);
    CHECK_EQ(r.u32[1], fb(1.0f));
    CHECK_EQ(r.u32[2], 0x80000000u);
    ScXmm pa, pb;
    const double da[2] = {bd(0x3FEFFFFFFFFFFFFFull), INFINITY};
    const double dbv[2] = {DBL_MIN, -INFINITY};
    std::memcpy(&pa, da, 16);
    std::memcpy(&pb, dbv, 16);
    ScXmm pr = sc_mulpd(pa, pb, MX_FTZ);
    CHECK_EQ(pr.u64[0], 0ull);
    CHECK_EQ(pr.u64[1], 0xFFF0000000000000ull);
    pr = sc_addpd(pa, pb, MX);
    CHECK_EQ(pr.u64[1], SC_QNAN_F64);
    pr = sc_subpd(pa, pb, MX);
    CHECK_EQ(pr.u64[1], 0x7FF0000000000000ull);
    pr = sc_divpd(pa, pb, MX);
    CHECK_EQ(pr.u64[1], SC_QNAN_F64);
    pr = sc_minpd(pa, pb, MX);
    CHECK_EQ(pr.u64[0], db(DBL_MIN));
    CHECK_EQ(pr.u64[1], 0xFFF0000000000000ull);
    pr = sc_maxpd(pa, pb, MX);
    CHECK_EQ(pr.u64[0], 0x3FEFFFFFFFFFFFFFull);
    pr = sc_sqrtpd(pa, MX);
    CHECK_EQ(pr.u64[1], 0x7FF0000000000000ull);
}

void test_fp_cvt_cmp() {
    // cvtt*2si: truncamento; NaN/overflow → INT_MIN
    CHECK_EQ(sc_cvttss2si32(1.9f, MX), 1);
    CHECK_EQ(sc_cvttss2si32(-1.9f, MX), -1);
    CHECK_EQ(sc_cvttss2si32(2147483520.0f, MX), 2147483520);
    CHECK_EQ(sc_cvttss2si32(2147483648.0f, MX), INT32_MIN);
    CHECK_EQ(sc_cvttss2si32(-2147483648.0f, MX), INT32_MIN); // válido e igual ao indefinido
    CHECK_EQ(sc_cvttss2si32(-2147483904.0f, MX), INT32_MIN);
    CHECK_EQ(sc_cvttss2si32(bf(0x7FC00000u), MX), INT32_MIN);
    CHECK_EQ(sc_cvttss2si32(INFINITY, MX), INT32_MIN);
    CHECK_EQ(sc_cvttss2si32(-INFINITY, MX), INT32_MIN);
    CHECK_EQ(sc_cvttss2si64(9223371487098961920.0f, MX), INT64_C(9223371487098961920));
    CHECK_EQ(sc_cvttss2si64(9223372036854775808.0f, MX), INT64_MIN);
    CHECK_EQ(sc_cvttss2si64(-9223372036854775808.0f, MX), INT64_MIN);
    CHECK_EQ(sc_cvttss2si64(bf(0xFF800001u), MX), INT64_MIN);
    CHECK_EQ(sc_cvttsd2si32(2147483647.9, MX), 2147483647);
    CHECK_EQ(sc_cvttsd2si32(2147483648.0, MX), INT32_MIN);
    CHECK_EQ(sc_cvttsd2si32(-2147483648.9, MX), INT32_MIN); // trunca para -2^31: válido
    CHECK_EQ(sc_cvttsd2si32(-2147483647.9, MX), -2147483647);
    CHECK_EQ(sc_cvttsd2si32(-2147483649.0, MX), INT32_MIN);
    CHECK_EQ(sc_cvttsd2si32(1e300, MX), INT32_MIN);
    CHECK_EQ(sc_cvttsd2si32(bd(0x7FF8000000000000ull), MX), INT32_MIN);
    CHECK_EQ(sc_cvttsd2si64(9223372036854774784.0, MX), INT64_C(9223372036854774784));
    CHECK_EQ(sc_cvttsd2si64(9223372036854775808.0, MX), INT64_MIN);
    CHECK_EQ(sc_cvttsd2si64(-9223372036854777856.0, MX), INT64_MIN);
    CHECK_EQ(sc_cvttsd2si64(-1.5, MX), -1);
    CHECK_EQ(sc_cvttsd2si64(bd(1), MX), 0);
    // cvt*2si: nearest-even
    CHECK_EQ(sc_cvtss2si32(2.5f, MX), 2);
    CHECK_EQ(sc_cvtss2si32(3.5f, MX), 4);
    CHECK_EQ(sc_cvtss2si32(-1.5f, MX), -2);
    CHECK_EQ(sc_cvtss2si32(-0.5f, MX), 0);
    CHECK_EQ(sc_cvtss2si32(2147483648.0f, MX), INT32_MIN);
    CHECK_EQ(sc_cvtss2si32(bf(0x7F800001u), MX), INT32_MIN);
    CHECK_EQ(sc_cvtss2si64(-2.5f, MX), -2);
    CHECK_EQ(sc_cvtss2si64(1e19f, MX), INT64_MIN);
    CHECK_EQ(sc_cvtsd2si32(2147483647.4, MX), 2147483647);
    CHECK_EQ(sc_cvtsd2si32(2147483647.5, MX), INT32_MIN); // arredonda para 2^31: fora
    CHECK_EQ(sc_cvtsd2si32(-2147483648.5, MX), INT32_MIN); // empate → -2^31 (par): válido
    CHECK_EQ(sc_cvtsd2si32(-2147483649.5, MX), INT32_MIN);
    CHECK_EQ(sc_cvtsd2si32(0.5, MX), 0);
    CHECK_EQ(sc_cvtsd2si32(1.5, MX), 2);
    CHECK_EQ(sc_cvtsd2si64(4503599627370497.5, MX), INT64_C(4503599627370498)); // não representável: .5 já arredondou
    CHECK_EQ(sc_cvtsd2si64(-9223372036854775808.0, MX), INT64_MIN);
    CHECK_EQ(sc_cvtsd2si64(9223372036854775808.0, MX), INT64_MIN);
    CHECK_EQ(sc_cvtsd2si64(bd(0xFFF0000000000000ull), MX), INT64_MIN);
    CHECK_EQ(sc_cvtsd2si64(123456789012.5, MX), INT64_C(123456789012));
    // int → fp
    CHECK_EQ(fb(sc_cvtsi2ss32(16777217)), fb(16777216.0f));
    CHECK_EQ(fb(sc_cvtsi2ss32(INT32_MIN)), fb(-2147483648.0f));
    CHECK_EQ(fb(sc_cvtsi2ss64(INT64_MAX)), fb(9223372036854775808.0f));
    CHECK_EQ(fb(sc_cvtsi2ss64(INT64_C(-9007199791611905))), fb(-9007199791611905.0f));
    CHECK_EQ(db(sc_cvtsi2sd32(-7)), db(-7.0));
    CHECK_EQ(db(sc_cvtsi2sd64(INT64_C(9007199254740993))), db(9007199254740992.0));
    CHECK_EQ(db(sc_cvtss2sd(1.5f, MX)), db(1.5));
    CHECK_EQ(fb(sc_cvtsd2ss(1.0000000596046448, MX)), fb(1.0f)); // empate → par
    CHECK_EQ(fb(sc_cvtsd2ss(1e39, MX)), 0x7F800000u);

    // ucomis*/comis*
    const float qn = bf(0x7FC00000u), sn = bf(0x7F800001u);
    CHECK_EQ(sc_ucomiss(1.0f, 2.0f, MX), SC_CF);
    CHECK_EQ(sc_ucomiss(2.0f, 1.0f, MX), 0ull);
    CHECK_EQ(sc_ucomiss(2.0f, 2.0f, MX), SC_ZF);
    CHECK_EQ(sc_ucomiss(0.0f, -0.0f, MX), SC_ZF);
    CHECK_EQ(sc_ucomiss(qn, 1.0f, MX), SC_ZF | SC_PF | SC_CF);
    CHECK_EQ(sc_ucomiss(1.0f, sn, MX), SC_ZF | SC_PF | SC_CF);
    CHECK_EQ(sc_ucomiss(-INFINITY, INFINITY, MX), SC_CF);
    CHECK_EQ(sc_comiss(qn, qn, MX), SC_ZF | SC_PF | SC_CF);
    CHECK_EQ(sc_comiss(3.0f, -3.0f, MX), 0ull);
    CHECK_EQ(sc_ucomisd(1.0, 2.0, MX), SC_CF);
    CHECK_EQ(sc_ucomisd(-0.0, 0.0, MX), SC_ZF);
    CHECK_EQ(sc_ucomisd(bd(0x7FF8000000000000ull), 0.0, MX), SC_ZF | SC_PF | SC_CF);
    CHECK_EQ(sc_comisd(5.0, 4.0, MX), 0ull);
    CHECK_EQ(sc_comisd(4.0, 4.0, MX), SC_ZF);
    // merge zera OF/SF/AF e preserva o resto
    CHECK_EQ(sc_flags_merge(0xFFFull | SC_OF, sc_ucomiss(1.0f, 2.0f, MX)), (0xFFFull & ~SC_STATUS_FLAGS) | SC_CF);

    // ldmxcsr
    CpuCtx c;
    sc_ldmxcsr(&c, 0x9F80);
    CHECK_EQ(c.mxcsr, 0x9F80u);
    CHECK_EQ(sc_stmxcsr(&c), 0x9F80u);
    sc_ldmxcsr(&c, 0x1FC0);
    CHECK_EQ(c.mxcsr, 0x1FC0u);
    sc_ldmxcsr(&c, 0x1F80);
    for (uint32_t rc : {0x2000u, 0x4000u, 0x6000u}) {
        char lbl[64];
        std::snprintf(lbl, sizeof lbl, "ldmxcsr RC=0x%x", rc);
        expect_abort(lbl, "arredondamento != nearest", [rc] {
            CpuCtx k;
            k.rip = 0x10002A000;
            sc_ldmxcsr(&k, 0x1F80 | rc);
        });
    }
    expect_abort("ldmxcsr rip no diagnóstico", "rip=0x10002a000", [] {
        CpuCtx k;
        k.rip = 0x10002A000;
        sc_ldmxcsr(&k, 0x7F80);
    });
    expect_abort("ldmxcsr bits reservados", "bits reservados", [] {
        CpuCtx k;
        sc_ldmxcsr(&k, 0x11F80);
    });
}

// ================================================================================================
// sc_fp.h — x87 soft-f80 (fld m64 / fldz / fstp m80 / fstp st(i)), D2
// ================================================================================================

struct F80Case {
    uint64_t d, mant;
    uint16_t se;
    const char *what;
};

// Inverso exato (só para valores vindos de double): f80 finito → bits do double.
uint64_t ref_f80_to_f64(const ScF80 &v) {
    const bool neg = v.se & 0x8000u;
    const int e = v.se & 0x7FFF;
    if (v.mant == 0) return neg ? 0x8000000000000000ull : 0;
    // valor = mant · 2^(e − 16383 − 63); mant tem os 11 bits baixos zerados (veio de double)
    const double m = static_cast<double>(v.mant >> 11);
    const double x = std::ldexp(m, e - 16383 - 52);
    return db(neg ? -x : x);
}

void test_f80() {
    const F80Case cases[] = {
        {0x0000000000000000ull, 0, 0x0000, "+0"},
        {0x8000000000000000ull, 0, 0x8000, "-0"},
        {db(1.0), 0x8000000000000000ull, 0x3FFF, "1.0"},
        {db(-2.5), 0xA000000000000000ull, 0xC000, "-2.5"},
        {db(0.1), 0xCCCCCCCCCCCCD000ull, 0x3FFB, "0.1 (fração exata do double, sem reamostrar)"},
        {0x7FEFFFFFFFFFFFFFull, 0xFFFFFFFFFFFFF800ull, 0x43FE, "DBL_MAX"},
        {0x0010000000000000ull, 0x8000000000000000ull, 0x3C01, "DBL_MIN (menor normal)"},
        {0x000FFFFFFFFFFFFFull, 0xFFFFFFFFFFFFF000ull, 0x3C00, "maior denormal"},
        {0x0008000000000000ull, 0x8000000000000000ull, 0x3C00, "denormal 2^-1023"},
        {0x0000000000000001ull, 0x8000000000000000ull, 0x3BCD, "menor denormal 2^-1074"},
        {0x8000000000000003ull, 0xC000000000000000ull, 0xBBCE, "-3·2^-1074"},
        {0x0000000000000005ull, 0xA000000000000000ull, 0x3BCF, "5·2^-1074"},
        {0x7FF0000000000000ull, 0x8000000000000000ull, 0x7FFF, "+inf"},
        {0xFFF0000000000000ull, 0x8000000000000000ull, 0xFFFF, "-inf"},
        {0x7FF8000000000000ull, 0xC000000000000000ull, 0x7FFF, "QNaN"},
        {0xFFF8000000000000ull, 0xC000000000000000ull, 0xFFFF, "QNaN indefinido → real indefinido"},
        {0x7FF8000000000001ull, 0xC000000000000800ull, 0x7FFF, "QNaN com payload"},
        {0x7FF0000000000001ull, 0xC000000000000800ull, 0x7FFF, "SNaN → aquietado, payload preservado"},
        {0xFFF4000000000000ull, 0xE000000000000000ull, 0xFFFF, "SNaN negativo"},
        {0x7FFFFFFFFFFFFFFFull, 0xFFFFFFFFFFFFF800ull, 0x7FFF, "NaN com fração cheia"},
    };
    for (const F80Case &c : cases) {
        const ScF80 v = sc_f64_to_f80(c.d);
        if (v.mant != c.mant || v.se != c.se || v.pad[0] || v.pad[1] || v.pad[2])
            std::fprintf(stderr, "  f80 [%s]: 0x%04x:%016" PRIx64 " (esperado 0x%04x:%016" PRIx64 ")\n", c.what, v.se, v.mant, c.se, c.mant);
        CHECK_EQ(v.mant, c.mant);
        CHECK_EQ(v.se, c.se);
    }
    // Ida e volta exata em todos os expoentes (normais e denormais) + 1M aleatórios.
    Bulk b("f64→f80 ida e volta");
    std::mt19937_64 rng(0x5C80F80);
    auto one = [&](uint64_t d) {
        const ScF80 v = sc_f64_to_f80(d);
        const unsigned e = static_cast<unsigned>((d >> 52) & 0x7FF);
        if (e == 0x7FF) return;
        const bool normalized = v.mant == 0 || (v.mant >> 63) == 1; // bit inteiro explícito
        if (!normalized || ref_f80_to_f64(v) != d) b.fail("0x%016" PRIx64 " → 0x%04x:%016" PRIx64, d, v.se, v.mant);
        else b.ok();
    };
    for (uint64_t e = 0; e < 0x7FF; ++e)
        for (uint64_t f : {0ull, 1ull, 0x000FFFFFFFFFFFFFull, 0x0008000000000000ull, 0x0000000080000001ull}) {
            one((e << 52) | f);
            one(0x8000000000000000ull | (e << 52) | f);
        }
    for (uint64_t k = 0; k < 64; ++k) one(1ull << k & 0x000FFFFFFFFFFFFFull); // denormais de 1 bit
    for (int i = 0; i < 1000000; ++i) {
        const uint64_t d = rng();
        one(i % 4 == 0 ? (d & 0x800FFFFFFFFFFFFFull) : d); // 25% denormais
    }
}

void test_x87_stack() {
    CpuCtx c;
    CHECK_EQ(c.x87_top, 0);
    CHECK_EQ(c.x87_tag, 0);
    // fld 1.5 → TOP 7, R7 ocupado
    sc_fld_m64(&c, db(1.5));
    CHECK_EQ(c.x87_top, 7);
    CHECK_EQ(c.x87_tag, 0x80);
    CHECK_EQ(sc_x87_get(&c, 0).mant, 0xC000000000000000ull);
    CHECK_EQ(sc_x87_get(&c, 0).se, 0x3FFF);
    // fldz → ST0 = +0, ST1 = 1.5
    sc_fldz(&c);
    CHECK_EQ(c.x87_top, 6);
    CHECK_EQ(c.x87_tag, 0xC0);
    CHECK_EQ(sc_x87_get(&c, 0).mant, 0);
    CHECK_EQ(sc_x87_get(&c, 0).se, 0);
    CHECK_EQ(sc_x87_get(&c, 1).se, 0x3FFF);
    // fstp st(1): ST1 ← ST0 (+0), pop → ST0 = +0, pilha com 1 elemento
    sc_fstp_sti(&c, 1);
    CHECK_EQ(c.x87_top, 7);
    CHECK_EQ(c.x87_tag, 0x80);
    CHECK_EQ(sc_x87_get(&c, 0).mant, 0);
    CHECK_EQ(sc_x87_get(&c, 0).se, 0);
    // fstp st(0): só desempilha
    sc_fstp_sti(&c, 0);
    CHECK_EQ(c.x87_top, 0);
    CHECK_EQ(c.x87_tag, 0);
    // esvaziamento: ST0 vazio → real indefinido (IM mascarado)
    CHECK_EQ(sc_x87_get(&c, 0).mant, SC_F80_INDEFINITE_MANT);
    CHECK_EQ(sc_x87_get(&c, 0).se, SC_F80_INDEFINITE_SE);
    sc_fstp_sti(&c, 3); // ST3 ← indefinido, pop de vazio
    CHECK_EQ(c.x87_top, 1);
    CHECK_EQ(c.x87_tag, 0x08); // R(0+3) = R3 marcado ocupado
    c = CpuCtx{};
    // estouro: 8 empilhamentos ocupam R0..R7; o 9º grava o real indefinido
    for (int i = 0; i < 8; ++i) sc_fld_m64(&c, db(static_cast<double>(i + 1)));
    CHECK_EQ(c.x87_tag, 0xFF);
    CHECK_EQ(c.x87_top, 0);
    CHECK_EQ(sc_x87_get(&c, 0).se, 0x4002); // 8.0
    CHECK_EQ(sc_x87_get(&c, 7).se, 0x3FFF); // 1.0
    sc_fldz(&c);
    CHECK_EQ(c.x87_top, 7);
    CHECK_EQ(sc_x87_get(&c, 0).mant, SC_F80_INDEFINITE_MANT);
    CHECK_EQ(sc_x87_get(&c, 0).se, SC_F80_INDEFINITE_SE);
    // a sequência real de VscanfCore (%Lf): fld m64; fstp m80; fldz; fstp st(0) → pilha vazia
    c = CpuCtx{};
    alignas(16) uint8_t mem[32] = {};
    const uint64_t x = db(-123.456);
    std::memcpy(mem, &x, 8);
    sc_fld_m64(&c, sc_load64(addr_of(mem)));
    const ScF80 st0 = sc_x87_get(&c, 0);
    sc_store64(addr_of(mem + 16), st0.mant);
    sc_store16(addr_of(mem + 24), st0.se);
    sc_x87_pop(&c);
    sc_fldz(&c);
    sc_fstp_sti(&c, 0);
    CHECK_EQ(c.x87_top, 0);
    CHECK_EQ(c.x87_tag, 0);
    // −123.456 = −1,929 · 2^6 → se = 0xC005; significando 0xF6E978D4FDF3B800 (double 0x405EDD2F1A9FBE77)
    uint64_t mant = 0;
    std::memcpy(&mant, mem + 16, 8);
    CHECK_EQ(mant, 0xF6E978D4FDF3B800ull);
    CHECK_EQ(mem[24], 0x05);
    CHECK_EQ(mem[25], 0xC0);
    CHECK_EQ(mem[26], 0); // só 10 bytes escritos
}

// ================================================================================================
// sc_lift_ops.h — MMX (mm0..mm7 como uint64_t), D2
// ================================================================================================

void test_mmx() {
    // vetores fixos
    CHECK_EQ(sc_mmx_pminub(0x00FF7F8001FE1080ull, 0xFF00807F02FD2070ull), 0x00007F7F01FD1070ull);
    CHECK_EQ(sc_mmx_pmaxub(0x00FF7F8001FE1080ull, 0xFF00807F02FD2070ull), 0xFFFF808002FE2080ull);
    CHECK_EQ(sc_mmx_paddw(0xFFFF7FFF00010000ull, 0x0001000100020000ull), 0x0000800000030000ull);
    // packsswb: words de a (0..3) e de b (0..3) → bytes com saturação com sinal
    CHECK_EQ(sc_mmx_packsswb(0x8000007F0080FF80ull, 0x7FFFFF7F0001FFFFull), 0x7F8001FF807F7F80ull);
    // packuswb: saturação sem sinal a partir de word com sinal
    CHECK_EQ(sc_mmx_packuswb(0x8000007F0100FF80ull, 0x7FFF00FF0001FFFFull), 0xFFFF0100007FFF00ull);
    CHECK_EQ(sc_mmx_punpcklbw(0x8877665544332211ull, 0xFFEEDDCCBBAA9988ull), 0xBB44AA3399228811ull);
    CHECK_EQ(sc_mmx_punpckhbw(0x8877665544332211ull, 0xFFEEDDCCBBAA9988ull), 0xFF88EE77DD66CC55ull);
    CHECK_EQ(sc_mmx_punpckhdq(0x8877665544332211ull, 0xFFEEDDCCBBAA9988ull), 0xFFEEDDCC88776655ull);
    // punpcklbw mm, m32: só os 32 bits baixos da fonte importam
    CHECK_EQ(sc_mmx_punpcklbw(0x8877665544332211ull, 0x00000000BBAA9988ull), sc_mmx_punpcklbw(0x8877665544332211ull, 0x12345678BBAA9988ull));
    // unpack com zero (UnpackBlock_MMX do VP6): bytes → words
    CHECK_EQ(sc_mmx_punpcklbw(0x0807060504030201ull, 0), 0x0004000300020001ull);
    CHECK_EQ(sc_mmx_punpckhbw(0x0807060504030201ull, 0), 0x0008000700060005ull);
    // Referência cruzada com as versões XMM (já validadas no teste por instrução da Fase 2).
    Bulk b("MMX vs XMM");
    std::mt19937_64 rng(0x5C33);
    for (int i = 0; i < 200000; ++i) {
        uint64_t a = rng(), c = rng();
        if (i % 3 == 0) a &= 0x00FF00FF80FF7F00ull; // valores de borda para a saturação
        if (i % 5 == 0) c |= 0x8000800000000000ull;
        const ScXmm xa = sc_xmm_u64x2(a, 0), xc = sc_xmm_u64x2(c, 0), xac = sc_xmm_u64x2(a, c);
        const bool ok = sc_mmx_pminub(a, c) == sc_xu64(sc_pminub(xa, xc), 0) && sc_mmx_pmaxub(a, c) == sc_xu64(sc_pmaxub(xa, xc), 0) &&
                        sc_mmx_paddw(a, c) == sc_xu64(sc_paddw(xa, xc), 0) &&
                        sc_mmx_packsswb(a, c) == sc_xu64(sc_packsswb(xac, xac), 0) &&
                        sc_mmx_packuswb(a, c) == sc_xu64(sc_packuswb(xac, xac), 0) &&
                        sc_mmx_punpcklbw(a, c) == sc_xu64(sc_punpcklbw(xa, xc), 0) &&
                        sc_mmx_punpckhbw(a, c) == sc_xu64(sc_punpcklbw(xa, xc), 1) &&
                        sc_mmx_punpckhdq(a, c) == sc_xu64(sc_punpckldq(xa, xc), 1) && (a ^ c) == sc_xu64(sc_pxor(xa, xc), 0);
        if (ok) b.ok();
        else b.fail("a=0x%016" PRIx64 " b=0x%016" PRIx64, a, c);
    }
}

// ================================================================================================
// sc_rcp_rsqrt.h / sc_fp.h — rcpss/rcpps/rsqrtss/rsqrtps (D2)
// ================================================================================================

uint32_t rcp_u(uint32_t u, uint32_t m = SC_MXCSR_DEFAULT) { return fb(sc_rcpss_f32(bf(u), m)); }
uint32_t rsq_u(uint32_t u, uint32_t m = SC_MXCSR_DEFAULT) { return fb(sc_rsqrtss_f32(bf(u), m)); }

void test_rcp_rsqrt_special() {
    // Casos especiais do SDM (valem para qualquer tabela medida que siga o SDM; a Rosetta é
    // conferida pela ferramenta de medição, entrada por entrada).
    for (uint32_t m : SC_RCP_MODE_MXCSR) {
        CHECK_EQ(rcp_u(0x00000000u, m), 0x7F800000u);
        CHECK_EQ(rcp_u(0x80000000u, m), 0xFF800000u);
        CHECK_EQ(rcp_u(0x7F800000u, m), 0x00000000u);
        CHECK_EQ(rcp_u(0xFF800000u, m), 0x80000000u);
        CHECK_EQ(rsq_u(0x00000000u, m), 0x7F800000u);
        CHECK_EQ(rsq_u(0x80000000u, m), 0xFF800000u); // rsqrt(−0) = −∞
        CHECK_EQ(rsq_u(0x7F800000u, m), 0x00000000u);
    }
    if (std::strcmp(SC_RCP_LUT_SOURCE, "analytic_sdm_placeholder") != 0) return;
    for (uint32_t m : SC_RCP_MODE_MXCSR) {
        CHECK_EQ(rsq_u(0xFF800000u, m), SC_QNAN_F32); // rsqrt(−∞)
        CHECK_EQ(rsq_u(0xBF800000u, m), SC_QNAN_F32); // rsqrt(−1)
        CHECK_EQ(rsq_u(0x80000001u, m), 0xFF800000u); // denormal negativo = −0 → −∞
        CHECK_EQ(rcp_u(0x00000001u, m), 0x7F800000u); // denormal = 0 → ∞ (com ou sem DAZ)
        CHECK_EQ(rcp_u(0x807FFFFFu, m), 0xFF800000u);
        CHECK_EQ(rsq_u(0x007FFFFFu, m), 0x7F800000u);
        CHECK_EQ(rcp_u(0x7F800001u, m), 0x7FC00001u); // SNaN → QNaN da fonte
        CHECK_EQ(rcp_u(0xFFC12345u, m), 0xFFC12345u); // QNaN intacto
        CHECK_EQ(rsq_u(0x7FA00000u, m), 0x7FE00000u);
        CHECK_EQ(rsq_u(0xFF800001u, m), 0xFFC00001u);
        CHECK_EQ(rcp_u(0x7F000000u, m), 0x00000000u); // 1/2^127 é tiny → +0 (com ou sem FTZ)
        CHECK_EQ(rcp_u(0xFE800000u, m), 0x80800000u); // −1/2^126 = −FLT_MIN: normal, não tiny
        CHECK_EQ(rcp_u(0xFF000000u, m), 0x80000000u); // −1/2^127 é tiny → −0
        CHECK_EQ(rcp_u(0x7F7FFFFFu, m), 0x00000000u);
    }
    // Tabela analítica: valores de referência e erro relativo ≤ 1,5·2⁻¹² (limite da Intel).
    CHECK_EQ(rcp_u(fb(1.0f)), 0x3F800000u);
    CHECK_EQ(rcp_u(fb(2.0f)), 0x3F000000u);
    CHECK_EQ(rcp_u(fb(-4.0f)), 0xBE800000u);
    CHECK_EQ(rsq_u(fb(4.0f)), 0x3F000000u);
    Bulk b("rcp/rsqrt analítico: erro ≤ 1,5·2⁻¹², escala por expoente e só 12 bits altos");
    const double lim = 1.5 * std::ldexp(1.0, -12);
    for (uint32_t e : {127u, 128u}) {
        for (uint32_t f = 0; f < (1u << 23); ++f) {
            const uint32_t u = (e << 23) | f;
            const double x = bf(u);
            const double r1 = bf(rcp_u(u)), r2 = bf(rsq_u(u));
            const double e1 = std::fabs(r1 * x - 1.0), e2 = std::fabs(r2 * std::sqrt(x) - 1.0);
            const uint32_t g = u & ~((1u << 11) - 1); // mesmo grupo de 12 bits altos
            const bool same = rcp_u(u) == rcp_u(g) && rsq_u(u) == rsq_u(g);
            if (e1 <= lim && e2 <= lim && same) b.ok();
            else b.fail("u=0x%08" PRIx32 " rcp=0x%08" PRIx32 " (%.3g) rsqrt=0x%08" PRIx32 " (%.3g)", u, rcp_u(u), e1, rsq_u(u), e2);
        }
    }
    std::mt19937 rng(0x5C9C);
    for (int i = 0; i < 1000000; ++i) {
        const uint32_t f = rng() & 0x007FFFFFu;
        const uint32_t e = 1 + rng() % 252; // resultados normais em rcp
        const uint32_t u = (e << 23) | f;
        // rcp(x·2^k) = rcp(x)·2^−k; rsqrt(x·4^k) = rsqrt(x)·2^−k
        const uint32_t base = (127u << 23) | f;
        const int32_t sh = static_cast<int32_t>(e) - 127;
        const uint32_t want_r = static_cast<uint32_t>(static_cast<int32_t>(rcp_u(base)) - sh * (1 << 23));
        const uint32_t pb = (static_cast<uint32_t>(sh) & 1u) ? 128u : 127u;
        const uint32_t want_s = static_cast<uint32_t>(static_cast<int32_t>(rsq_u((pb << 23) | f)) - ((sh - static_cast<int32_t>(pb - 127)) / 2) * (1 << 23));
        if (rcp_u(u) == want_r && rsq_u(u) == want_s && rcp_u(u | 0x80000000u) == (want_r | 0x80000000u)) b.ok();
        else b.fail("escala u=0x%08" PRIx32, u);
    }
}

void test_rcp_rsqrt_model() {
    // Mecânica do modelo (independente da tabela gerada): LUT de 2 bits, exceções, políticas
    // "como valor" / "denormal truncado" / NaN fixo — o que uma tabela medida pode usar.
    static const uint32_t lut_r[4] = {0x3F7F0000u, 0x3F4C0000u, 0x3F2A0000u, 0x3F120000u};
    static const uint32_t lut_s[8] = {0x3F7E0000u, 0x3F650000u, 0x3F520000u, 0x3F440000u,
                                      0x3F350000u, 0x3F220000u, 0x3F150000u, 0x3F0A0000u};
    static const ScRcpRun runs[] = {
        {0u, 0x40400000u, 0x404FFFFFu, 0x12345678u}, // 3.0..3.25 no modo 0
        {2u, 0x3F800000u, 0x3F800000u, 0x0BADF00Du}, // 1.0 só no modo FTZ
        {4u, 0u, 0u, 0u},
    };
    ScRcpModel r{};
    r.kind = SC_RCP_KIND_RCP;
    r.bits = 2;
    r.nan_mode = SC_RCP_NAN_FIXED;
    r.nan_fixed = 0x7FC00000u;
    r.neg_out = 0;
    r.den_in[0] = r.den_in[2] = SC_RCP_DEN_AS_VALUE; // sem DAZ: denormal como valor
    r.tiny_out[0] = r.tiny_out[1] = SC_RCP_TINY_DENORMAL_TRUNC; // sem FTZ: denormal truncado
    r.lut = lut_r;
    r.runs = runs;
    r.nruns = 2;
    auto ev = [](const ScRcpModel &m, uint32_t u, uint32_t mx) { return sc_rcp_model_eval(m, u, mx); };
    CHECK_EQ(sc_rcp_mode(0x1F80u), 0u);
    CHECK_EQ(sc_rcp_mode(0x1FC0u), 1u);
    CHECK_EQ(sc_rcp_mode(0x9F80u), 2u);
    CHECK_EQ(sc_rcp_mode(0x9FC0u), 3u);
    CHECK_EQ(ev(r, 0x3F800000u, 0x1F80u), 0x3F7F0000u);         // 1.0 → lut[0]
    CHECK_EQ(ev(r, 0x3F800000u, 0x9F80u), 0x0BADF00Du);         // exceção do modo 2
    CHECK_EQ(ev(r, 0x3FA00000u, 0x1F80u), 0x3F4C0000u);         // 1.25 → lut[1]
    CHECK_EQ(ev(r, 0x40200000u, 0x1F80u), 0x3ECC0000u);         // 2.5 → lut[1]·2^-1
    CHECK_EQ(ev(r, 0x40400000u, 0x1F80u), 0x12345678u);         // exceção (início)
    CHECK_EQ(ev(r, 0x404FFFFFu, 0x1F80u), 0x12345678u);         // exceção (fim)
    CHECK_EQ(ev(r, 0x40500000u, 0x1F80u), 0x3EAA0000u);         // fora da faixa: 3.25 → lut[2]·2^-1
    CHECK_EQ(ev(r, 0x40400000u, 0x9F80u), 0x3EAA0000u);         // exceção só vale no modo 0
    CHECK_EQ(ev(r, 0x7F800001u, 0x1F80u), 0x7FC00000u);         // NaN fixo
    CHECK_EQ(ev(r, 0xC0000000u, 0x1F80u), 0xBEFF0000u);         // −2 → −lut[0]·2^-1
    // tiny: 2^126·1.0 → e_out = 126 − 126 = 0 → truncado: (1.f) >> 1
    CHECK_EQ(ev(r, 0x7E800000u, 0x1F80u), (0x00800000u | 0x7F0000u) >> 1);
    CHECK_EQ(ev(r, 0x7F000000u, 0x1F80u), (0x00800000u | 0x7F0000u) >> 2);
    CHECK_EQ(ev(r, 0x7E800000u, 0x9F80u), 0u);                  // modo FTZ: flush
    // denormal como valor: 2^-149 → E = -22; rcp = lut[0] · 2^149 → estoura → +∞
    CHECK_EQ(ev(r, 0x00000001u, 0x1F80u), 0x7F800000u);
    // 0x00200000 = 2^-128: normalizado 1.0·2^-128 (E = −1) → lut[0]·2^128 → expoente 126 + 128 = 254
    CHECK_EQ(ev(r, 0x00200000u, 0x1F80u), (254u << 23) | 0x7F0000u);
    CHECK_EQ(ev(r, 0x00200000u, 0x1FC0u), 0x7F800000u);         // modo DAZ: como zero → +∞
    ScRcpModel s = r;
    s.kind = SC_RCP_KIND_RSQRT;
    s.lut = lut_s;
    s.neg_out = 0xFFC00000u;
    s.nruns = 0;
    CHECK_EQ(ev(s, 0x3F800000u, 0x1F80u), 0x3F7E0000u);         // 1.0 → lut[0]
    CHECK_EQ(ev(s, 0x40000000u, 0x1F80u), 0x3F350000u);         // 2.0 → lut[4] (paridade 1)
    CHECK_EQ(ev(s, 0x40800000u, 0x1F80u), 0x3EFE0000u);         // 4.0 → lut[0]·2^-1
    CHECK_EQ(ev(s, 0x3F000000u, 0x1F80u), 0x3FB50000u);         // 0.5 = 2·2^-2 → lut[4]·2
    CHECK_EQ(ev(s, 0xBF800000u, 0x1F80u), 0xFFC00000u);         // negativo
    CHECK_EQ(ev(s, 0xFF800000u, 0x1F80u), 0xFFC00000u);         // −∞
    CHECK_EQ(ev(s, 0x80000000u, 0x1F80u), 0xFF800000u);         // −0 → −∞
    // denormal como valor: 2^-148 (0x2) → E = -21, paridade de −148 = 0 → lut[0]·2^74
    CHECK_EQ(ev(s, 0x00000002u, 0x1F80u), ((126u + 74u) << 23) | 0x7E0000u);
    CHECK_EQ(ev(s, 0x80000002u, 0x1F80u), 0xFFC00000u);         // denormal negativo como valor
    // empacotadas = escalar por lane
    const ScXmm x = sc_xmm_u64x2(0x40000000BF800000ull, 0x7F80000000000001ull);
    const ScXmm pr = sc_rcpps(x, 0x1F80u), ps = sc_rsqrtps(x, 0x9FC0u);
    for (unsigned i = 0; i < 4; ++i) {
        CHECK_EQ(sc_xu32(pr, i), rcp_u(sc_xu32(x, i), 0x1F80u));
        CHECK_EQ(sc_xu32(ps, i), rsq_u(sc_xu32(x, i), 0x9FC0u));
    }
}

// ================================================================================================
// sc_flags.h — referência independente (aritmética larga com sinal / simulação bit a bit)
// ================================================================================================

__extension__ typedef __int128 i128;
__extension__ typedef unsigned __int128 u128;

template <class T>
constexpr unsigned W = sizeof(T) * 8;

template <class T>
uint64_t ref_szp(T r) {
    uint64_t f = 0;
    if (r == 0) f |= SC_ZF;
    if ((r >> (W<T> - 1)) & 1) f |= SC_SF;
    int bits = 0;
    for (int i = 0; i < 8; ++i) bits += (static_cast<uint64_t>(r) >> i) & 1;
    if (bits % 2 == 0) f |= SC_PF;
    return f;
}
template <class T>
i128 sx(T v) { // sign-extend
    return static_cast<i128>(static_cast<std::make_signed_t<T>>(v));
}
template <class T>
uint64_t ref_add(T a, T b, unsigned cin) {
    const u128 ur = u128(a) + u128(b) + cin;
    const i128 sr = sx(a) + sx(b) + cin;
    const T r = static_cast<T>(ur);
    uint64_t f = ref_szp(r);
    if (ur >> W<T>) f |= SC_CF;
    if (sr != sx(r)) f |= SC_OF;
    if (((a & 0xF) + (b & 0xF) + cin) > 0xF) f |= SC_AF;
    return f;
}
template <class T>
uint64_t ref_sub(T a, T b, unsigned bin) {
    const i128 sr = sx(a) - sx(b) - bin;
    const T r = static_cast<T>(static_cast<u128>(a) - b - bin);
    uint64_t f = ref_szp(r);
    if (u128(a) < u128(b) + bin) f |= SC_CF;
    if (sr != sx(r)) f |= SC_OF;
    if ((a & 0xF) < (b & 0xF) + bin) f |= SC_AF;
    return f;
}
// Simula shl/shr/sar/rol/ror um bit por vez (count já mascarado, != 0).
template <class T>
std::pair<T, uint64_t> ref_shift(int kind, T a, unsigned c) {
    constexpr unsigned N = W<T>;
    const T msbm = static_cast<T>(T(1) << (N - 1));
    T r = a;
    unsigned cf = 0;
    for (unsigned i = 0; i < c; ++i) {
        switch (kind) {
        case 0: cf = (r & msbm) ? 1 : 0; r = static_cast<T>(r << 1); break;                 // shl
        case 1: cf = r & 1; r = static_cast<T>(r >> 1); break;                              // shr
        case 2: cf = r & 1; r = static_cast<T>((r >> 1) | (r & msbm)); break;               // sar
        case 3: cf = (r & msbm) ? 1 : 0; r = static_cast<T>((r << 1) | cf); break;          // rol
        default: cf = r & 1; r = static_cast<T>((r >> 1) | (cf ? msbm : 0)); break;         // ror
        }
    }
    uint64_t f = cf ? SC_CF : 0;
    const unsigned msb = (r & msbm) ? 1 : 0;
    unsigned of = 0;
    switch (kind) {
    case 0: of = msb ^ cf; break;
    case 1: of = (a & msbm) ? 1 : 0; break;
    case 2: of = 0; break;
    case 3: of = msb ^ (r & 1); break;
    default: of = msb ^ ((r >> (N - 2)) & 1); break;
    }
    if (of) f |= SC_OF;
    return {r, f};
}

template <class T>
void flags_width_random(const char *name, int iters) {
    Bulk b(name);
    std::mt19937_64 rng(sizeof(T) * 1000 + 3);
    constexpr unsigned N = W<T>;
    const T edges[] = {T(0), T(1), T(2), T(0xF), T(0x10), static_cast<T>(T(1) << (N - 1)),
                       static_cast<T>((T(1) << (N - 1)) - 1), static_cast<T>(~T(0)), static_cast<T>(~T(0) - 1),
                       static_cast<T>((T(1) << (N - 1)) + 1)};
    auto pick = [&]() -> T {
        const uint64_t s = rng();
        if ((s & 3) == 0) return edges[(s >> 2) % (sizeof edges / sizeof edges[0])];
        return static_cast<T>(rng());
    };
    for (int i = 0; i < iters; ++i) {
        const T a = pick(), c = pick();
        const unsigned cin = rng() & 1;
        const uint64_t old = rng() & SC_STATUS_FLAGS;
        if (sc_flags_add<T>(a, c) != ref_add<T>(a, c, 0)) b.fail("add %llx %llx", (unsigned long long)a, (unsigned long long)c);
        if (sc_flags_adc<T>(a, c, cin) != ref_add<T>(a, c, cin)) b.fail("adc %llx %llx %u", (unsigned long long)a, (unsigned long long)c, cin);
        if (sc_flags_sub<T>(a, c) != ref_sub<T>(a, c, 0)) b.fail("sub %llx %llx", (unsigned long long)a, (unsigned long long)c);
        if (sc_flags_sbb<T>(a, c, cin) != ref_sub<T>(a, c, cin)) b.fail("sbb %llx %llx %u", (unsigned long long)a, (unsigned long long)c, cin);
        if (sc_flags_neg<T>(a) != ref_sub<T>(T(0), a, 0)) b.fail("neg %llx", (unsigned long long)a);
        if (sc_flags_logic<T>(static_cast<T>(a & c)) != ref_szp<T>(static_cast<T>(a & c))) b.fail("and");
        if (sc_flags_inc<T>(a, old) != ((ref_add<T>(a, 1, 0) & ~SC_CF) | (old & SC_CF))) b.fail("inc %llx", (unsigned long long)a);
        if (sc_flags_dec<T>(a, old) != ((ref_sub<T>(a, 1, 0) & ~SC_CF) | (old & SC_CF))) b.fail("dec %llx", (unsigned long long)a);
        // individuais
        if (sc_add_cf<T>(a, c) != (ref_add<T>(a, c, 0) & SC_CF) || sc_add_of<T>(a, c) != (ref_add<T>(a, c, 0) & SC_OF) ||
            sc_af_add<T>(a, c) != (ref_add<T>(a, c, 0) & SC_AF) || sc_sub_cf<T>(a, c) != (ref_sub<T>(a, c, 0) & SC_CF) ||
            sc_sub_of<T>(a, c) != (ref_sub<T>(a, c, 0) & SC_OF) || sc_af_sub<T>(a, c) != (ref_sub<T>(a, c, 0) & SC_AF))
            b.fail("individuais %llx %llx", (unsigned long long)a, (unsigned long long)c);
        // imul / mul
        const i128 sp = sx(a) * sx(c);
        const uint64_t imul_ov = sp != sx(static_cast<T>(static_cast<u128>(sp))) ? (SC_CF | SC_OF) : 0;
        if ((sc_flags_imul<T>(a, c) & (SC_CF | SC_OF)) != imul_ov) b.fail("imul %llx %llx", (unsigned long long)a, (unsigned long long)c);
        if (sc_imul_trunc<T>(a, c) != static_cast<T>(static_cast<u128>(sp))) b.fail("imul trunc");
        const u128 up = u128(a) * u128(c);
        if ((sc_flags_mul<T>(a, c) & (SC_CF | SC_OF)) != ((up >> N) ? (SC_CF | SC_OF) : 0)) b.fail("mul");
        // shifts / rotates
        const unsigned cnt = static_cast<unsigned>(rng() % 70);
        const unsigned mc = cnt & (N == 64 ? 63u : 31u);
        for (int k = 0; k < 5; ++k) {
            uint64_t got;
            T res;
            switch (k) {
            case 0: got = sc_flags_shl<T>(a, cnt, old); res = sc_shl<T>(a, cnt); break;
            case 1: got = sc_flags_shr<T>(a, cnt, old); res = sc_shr<T>(a, cnt); break;
            case 2: got = sc_flags_sar<T>(a, cnt, old); res = sc_sar<T>(a, cnt); break;
            case 3: got = sc_flags_rol<T>(a, cnt, old); res = sc_rol<T>(a, cnt); break;
            default: got = sc_flags_ror<T>(a, cnt, old); res = sc_ror<T>(a, cnt); break;
            }
            if (mc == 0) {
                if (got != old || res != a) b.fail("shift k=%d count0", k);
                continue;
            }
            const auto [rr, rf] = ref_shift<T>(k, a, mc);
            uint64_t want_mask = SC_CF | SC_OF;
            uint64_t want = rf;
            if (k <= 2) {
                want |= ref_szp<T>(rr);
                want_mask |= SC_ZF | SC_SF | SC_PF;
                if (mc != 1) want_mask &= ~SC_OF;                        // OF indefinida
                if (k <= 1 && mc >= N) want_mask &= ~SC_CF;              // CF indefinida (shl/shr)
            } else {
                want |= old & ~(SC_CF | SC_OF);
                want_mask = SC_STATUS_FLAGS;
                if (mc != 1) want_mask &= ~SC_OF;
            }
            if (res != rr) b.fail("shift k=%d a=%llx c=%u res=%llx want=%llx", k, (unsigned long long)a, cnt,
                                  (unsigned long long)res, (unsigned long long)rr);
            if ((got & want_mask) != (want & want_mask))
                b.fail("shift k=%d a=%llx c=%u flags=%llx want=%llx", k, (unsigned long long)a, cnt, (unsigned long long)got,
                       (unsigned long long)want);
            // OF calculada também acima de 1 (indefinida, mas determinística): só precisa não vazar bits
            if (got & ~SC_STATUS_FLAGS) b.fail("bits extras");
        }
        b.ok();
    }
}

void test_flags_exhaustive8() {
    Bulk b("flags 8 bits exaustivo");
    for (unsigned a = 0; a < 256; ++a) {
        for (unsigned c = 0; c < 256; ++c) {
            const uint8_t x = uint8_t(a), y = uint8_t(c);
            for (unsigned cin = 0; cin < 2; ++cin) {
                if (sc_flags_adc8(x, y, cin) != ref_add<uint8_t>(x, y, cin)) b.fail("adc8 %02x %02x %u", a, c, cin);
                if (sc_flags_sbb8(x, y, cin) != ref_sub<uint8_t>(x, y, cin)) b.fail("sbb8 %02x %02x %u", a, c, cin);
            }
            if (sc_flags_add8(x, y) != ref_add<uint8_t>(x, y, 0)) b.fail("add8 %02x %02x", a, c);
            if (sc_flags_sub8(x, y) != ref_sub<uint8_t>(x, y, 0)) b.fail("sub8 %02x %02x", a, c);
            if (sc_flags_cmp8(x, y) != ref_sub<uint8_t>(x, y, 0)) b.fail("cmp8");
            const int sp = int(int8_t(x)) * int(int8_t(y));
            if ((sc_flags_imul8(x, y) & (SC_CF | SC_OF)) != (sp != int8_t(sp) ? (SC_CF | SC_OF) : 0)) b.fail("imul8 %02x %02x", a, c);
            if ((sc_flags_mul8(x, y) & (SC_CF | SC_OF)) != ((a * c) > 255 ? (SC_CF | SC_OF) : 0)) b.fail("mul8");
            b.ok();
        }
        const uint8_t x = uint8_t(a);
        for (uint64_t old : {uint64_t(0), SC_CF, SC_STATUS_FLAGS}) {
            if (sc_flags_inc8(x, old) != ((ref_add<uint8_t>(x, 1, 0) & ~SC_CF) | (old & SC_CF))) b.fail("inc8 %02x", a);
            if (sc_flags_dec8(x, old) != ((ref_sub<uint8_t>(x, 1, 0) & ~SC_CF) | (old & SC_CF))) b.fail("dec8 %02x", a);
        }
        if (sc_flags_neg8(x) != ref_sub<uint8_t>(0, x, 0)) b.fail("neg8 %02x", a);
        if (sc_flags_logic8(x) != ref_szp<uint8_t>(x)) b.fail("logic8 %02x", a);
        if (sc_parity8(x) != ((ref_szp<uint8_t>(x) & SC_PF) ? 1u : 0u)) b.fail("parity8 %02x", a);
    }
}

void test_flags_edges() {
    // add
    CHECK_EQ(sc_flags_add32(0x7FFFFFFFu, 1), SC_OF | SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_add32(0xFFFFFFFFu, 1), SC_CF | SC_ZF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_add64(0x8000000000000000ull, 0x8000000000000000ull), SC_CF | SC_OF | SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_add8(0x0F, 0x01), SC_AF);
    CHECK_EQ(sc_flags_add16(0xFFFF, 0xFFFF), SC_CF | SC_SF | SC_AF);
    CHECK_EQ(sc_flags_adc32(0xFFFFFFFFu, 0, true), SC_CF | SC_ZF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_adc64(0x7FFFFFFFFFFFFFFFull, 0, true), SC_OF | SC_SF | SC_AF | SC_PF);
    // sub / cmp
    CHECK_EQ(sc_flags_sub32(0, 1), SC_CF | SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_cmp32(5, 5), SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_sub32(0x80000000u, 1), SC_OF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_sub64(0x8000000000000000ull, 1), SC_OF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_cmp8(0x10, 0x01), SC_AF | SC_PF);
    CHECK_EQ(sc_flags_sbb32(0, 0, true), SC_CF | SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_sbb16(0x8000, 0x7FFF, true), SC_ZF | SC_OF | SC_AF | SC_PF);
    // neg
    CHECK_EQ(sc_flags_neg32(0), SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_neg32(1), SC_CF | SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_neg32(0x80000000u), SC_CF | SC_OF | SC_SF | SC_PF);
    CHECK_EQ(sc_flags_neg64(0x8000000000000000ull), SC_CF | SC_OF | SC_SF | SC_PF);
    // logic
    CHECK_EQ(sc_flags_logic32(0), SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_logic64(0x8000000000000001ull), SC_SF);
    // inc/dec preservam CF
    CHECK_EQ(sc_flags_inc32(0x7FFFFFFFu, SC_CF), SC_CF | SC_OF | SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_inc32(0xFFFFFFFFu, 0), SC_ZF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_dec32(0, 0), SC_SF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_dec32(0x80000000u, SC_CF), SC_CF | SC_OF | SC_AF | SC_PF);
    CHECK_EQ(sc_flags_dec64(1, SC_CF), SC_CF | SC_ZF | SC_PF);
    // shl / shr / sar
    const uint64_t old = SC_CF | SC_AF | SC_OF;
    CHECK_EQ(sc_flags_shl32(0x12345678u, 0, old), old);
    CHECK_EQ(sc_flags_shl32(0x12345678u, 32, old), old); // & 31 → 0
    CHECK_EQ(sc_flags_shl64(0x12345678u, 64, old), old); // & 63 → 0
    CHECK_EQ(sc_shl<uint32_t>(0x12345678u, 32), 0x12345678u);
    CHECK_EQ(sc_shl<uint64_t>(1, 63), 0x8000000000000000ull);
    CHECK_EQ(sc_shl<uint64_t>(1, 64), 1ull);
    CHECK_EQ(sc_flags_shl32(0x80000000u, 1, 0), SC_CF | SC_OF | SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_shl32(0x40000000u, 1, 0), SC_OF | SC_SF | SC_PF);
    CHECK_EQ(sc_flags_shl32(0xC0000000u, 1, 0), SC_CF | SC_SF | SC_PF);
    CHECK_EQ(sc_shl<uint8_t>(0xFF, 9), 0);
    CHECK_EQ(sc_flags_shl8(0x01, 8, 0) & SC_CF, SC_CF); // bit 0 é o último a sair
    CHECK_EQ(sc_flags_shr32(0x00000001u, 1, 0), SC_CF | SC_ZF | SC_PF);
    CHECK_EQ(sc_flags_shr32(0x80000000u, 1, 0), SC_OF | SC_PF);
    CHECK_EQ(sc_flags_shr64(0x8000000000000000ull, 63, 0), SC_OF); // r = 1, CF = bit 62 = 0, OF (indef.) = msb(a)
    CHECK_EQ(sc_shr<uint64_t>(0x8000000000000000ull, 63), 1ull);
    CHECK_EQ(sc_flags_sar32(0x80000000u, 1, SC_OF), SC_SF | SC_PF);
    CHECK_EQ(sc_sar<uint32_t>(0x80000000u, 31), 0xFFFFFFFFu);
    CHECK_EQ(sc_sar<uint8_t>(0x80, 31), 0xFF);
    CHECK_EQ(sc_flags_sar8(0x80, 20, 0), SC_CF | SC_SF | SC_PF);
    CHECK_EQ(sc_sar<uint64_t>(0x8000000000000000ull, 63), ~0ull);
    CHECK_EQ(sc_flags_sar64(0x8000000000000000ull, 63, 0), SC_SF | SC_PF); // CF = bit 62 = 0
    CHECK_EQ(sc_flags_sar32(0xFFFFFFFFu, 1, 0), SC_CF | SC_SF | SC_PF);
    // rol / ror: só CF/OF
    const uint64_t keep = SC_ZF | SC_SF | SC_PF | SC_AF;
    CHECK_EQ(sc_rol<uint32_t>(0x80000001u, 1), 0x00000003u);
    CHECK_EQ(sc_flags_rol32(0x80000001u, 1, keep), keep | SC_CF | SC_OF);
    CHECK_EQ(sc_flags_rol32(0x40000000u, 1, 0), SC_OF);
    CHECK_EQ(sc_flags_rol32(0x12345678u, 0, keep | SC_OF), keep | SC_OF);
    CHECK_EQ(sc_rol<uint8_t>(0x81, 8), 0x81);
    CHECK_EQ(sc_flags_rol8(0x81, 8, 0) & SC_CF, SC_CF); // masked != 0 → CF = LSB
    CHECK_EQ(sc_flags_rol8(0x80, 16, SC_CF) & SC_CF, 0ull);
    CHECK_EQ(sc_ror<uint32_t>(0x00000001u, 1), 0x80000000u);
    CHECK_EQ(sc_flags_ror32(0x00000001u, 1, 0), SC_CF | SC_OF);
    CHECK_EQ(sc_flags_ror32(0x80000001u, 1, 0), SC_CF); // r = 0xC0000000
    CHECK_EQ(sc_ror<uint16_t>(0x1234, 20), 0x4123);
    CHECK_EQ(sc_rol<uint64_t>(0x8000000000000000ull, 65), 1ull); // & 63 = 1
    CHECK_EQ(sc_ror<uint64_t>(1, 64), 1ull);
    // imul / mul
    CHECK_EQ(sc_flags_imul32(0x7FFFFFFFu, 2) & (SC_CF | SC_OF), SC_CF | SC_OF);
    CHECK_EQ(sc_flags_imul32(0xFFFFFFFFu, 0xFFFFFFFFu) & (SC_CF | SC_OF), 0ull); // -1·-1 = 1
    CHECK_EQ(sc_flags_imul32(0x80000000u, 0xFFFFFFFFu) & (SC_CF | SC_OF), SC_CF | SC_OF); // MIN·-1
    CHECK_EQ(sc_flags_imul64(0x8000000000000000ull, 1) & (SC_CF | SC_OF), 0ull);
    CHECK_EQ(sc_flags_imul64(0x4000000000000000ull, 2) & (SC_CF | SC_OF), SC_CF | SC_OF);
    CHECK_EQ(sc_flags_imul16(0xFF80, 0x0100) & (SC_CF | SC_OF), 0ull);          // -128·256 = -32768 cabe
    CHECK_EQ(sc_flags_imul16(0xFF7F, 0x0100) & (SC_CF | SC_OF), SC_CF | SC_OF); // -129·256 não cabe
    CHECK_EQ(sc_imul_trunc<uint16_t>(0xFFFF, 0xFFFF), 1);
    CHECK_EQ(sc_flags_mul32(0x10000u, 0x10000u) & (SC_CF | SC_OF), SC_CF | SC_OF);
    CHECK_EQ(sc_flags_mul64(0xFFFFFFFFull, 0xFFFFFFFFull) & (SC_CF | SC_OF), 0ull);
    // merge
    CHECK_EQ(sc_flags_merge(0x202 | SC_CF | SC_DF, SC_ZF), uint64_t(0x202 | SC_DF | SC_ZF));
    CHECK_EQ(sc_parity8(0), 1ull);
    CHECK_EQ(sc_parity8(1), 0ull);
    CHECK_EQ(sc_parity8(3), 1ull);
    CHECK_EQ(sc_parity8(0xFF), 1ull);
}

void test_flags() {
    test_flags_edges();
    test_flags_exhaustive8();
    flags_width_random<uint8_t>("flags 8 aleatório", 200000);
    flags_width_random<uint16_t>("flags 16 aleatório", 200000);
    flags_width_random<uint32_t>("flags 32 aleatório", 200000);
    flags_width_random<uint64_t>("flags 64 aleatório", 200000);
}

// ================================================================================================
// x86_64 (Rosetta 2): instruções reais como verificação cruzada
// ================================================================================================
#if defined(__x86_64__)

#define REF_ASM_PRE "sub $128, %%rsp\n\tpush %[old]\n\tpopfq\n\t"
#define REF_ASM_POST "\n\tpushfq\n\tpop %[f]\n\tadd $128, %%rsp"

#define REF_BIN(NAME, T, INSN, M)                                                                   \
    uint64_t NAME(T a, T b, uint64_t old, T *out) {                                                  \
        uint64_t f;                                                                                  \
        __asm__ volatile(REF_ASM_PRE INSN " %" M "[b], %" M "[a]" REF_ASM_POST                       \
                         : [a] "+q"(a), [f] "=&r"(f)                                                 \
                         : [b] "q"(b), [old] "r"(old | 2)                                            \
                         : "cc", "memory");                                                          \
        *out = a;                                                                                    \
        return f & SC_STATUS_FLAGS;                                                                  \
    }
#define REF_UN(NAME, T, INSN, M)                                                                    \
    uint64_t NAME(T a, uint64_t old, T *out) {                                                       \
        uint64_t f;                                                                                  \
        __asm__ volatile(REF_ASM_PRE INSN " %" M "[a]" REF_ASM_POST                                  \
                         : [a] "+q"(a), [f] "=&r"(f)                                                 \
                         : [old] "r"(old | 2)                                                        \
                         : "cc", "memory");                                                          \
        *out = a;                                                                                    \
        return f & SC_STATUS_FLAGS;                                                                  \
    }
#define REF_SH(NAME, T, INSN, M)                                                                    \
    uint64_t NAME(T a, uint8_t c, uint64_t old, T *out) {                                            \
        uint64_t f;                                                                                  \
        __asm__ volatile(REF_ASM_PRE INSN " %%cl, %" M "[a]" REF_ASM_POST                            \
                         : [a] "+r"(a), [f] "=&r"(f)                                                 \
                         : "c"(c), [old] "r"(old | 2)                                                \
                         : "cc", "memory");                                                          \
        *out = a;                                                                                    \
        return f & SC_STATUS_FLAGS;                                                                  \
    }

#define REF_WIDTH(SFX, T, M)                     \
    REF_BIN(ref_add##SFX, T, "add", M)           \
    REF_BIN(ref_adc##SFX, T, "adc", M)           \
    REF_BIN(ref_sub##SFX, T, "sub", M)           \
    REF_BIN(ref_sbb##SFX, T, "sbb", M)           \
    REF_BIN(ref_and##SFX, T, "and", M)           \
    REF_BIN(ref_xor##SFX, T, "xor", M)           \
    REF_UN(ref_inc##SFX, T, "inc", M)            \
    REF_UN(ref_dec##SFX, T, "dec", M)            \
    REF_UN(ref_neg##SFX, T, "neg", M)            \
    REF_SH(ref_shl##SFX, T, "shl", M)            \
    REF_SH(ref_shr##SFX, T, "shr", M)            \
    REF_SH(ref_sar##SFX, T, "sar", M)            \
    REF_SH(ref_rol##SFX, T, "rol", M)            \
    REF_SH(ref_ror##SFX, T, "ror", M)

REF_WIDTH(8, uint8_t, "b")
REF_WIDTH(16, uint16_t, "w")
REF_WIDTH(32, uint32_t, "k")
REF_WIDTH(64, uint64_t, "q")

// imul de 2 operandos (16/32/64) e de 1 operando (8)
uint64_t ref_imul8(uint8_t a, uint8_t b) {
    uint64_t f;
    uint16_t ax = a;
    __asm__ volatile("imulb %b[b]\n\tlea -128(%%rsp), %%rsp\n\tpushfq\n\tpop %[f]\n\tlea 128(%%rsp), %%rsp"
                     : "+a"(ax), [f] "=&r"(f)
                     : [b] "q"(b)
                     : "cc", "memory");
    return f;
}
#define REF_IMUL(NAME, T, M)                                                                                      \
    uint64_t NAME(T a, T b) {                                                                                     \
        uint64_t f;                                                                                               \
        __asm__ volatile("sub $128, %%rsp\n\timul %" M "[b], %" M "[a]\n\tpushfq\n\tpop %[f]\n\tadd $128, %%rsp" \
                         : [a] "+r"(a), [f] "=&r"(f)                                                              \
                         : [b] "r"(b)                                                                             \
                         : "cc", "memory");                                                                       \
        return f;                                                                                                 \
    }
REF_IMUL(ref_imul16, uint16_t, "w")
REF_IMUL(ref_imul32, uint32_t, "k")
REF_IMUL(ref_imul64, uint64_t, "q")

template <class T, class FA, class FB>
void x86_flags_width(const char *name, FA bins, FB others, int iters) {
    Bulk b(name);
    std::mt19937_64 rng(sizeof(T) * 77 + 1);
    constexpr unsigned N = W<T>;
    const T edges[] = {T(0), T(1), T(0xF), T(0x10), static_cast<T>(T(1) << (N - 1)), static_cast<T>((T(1) << (N - 1)) - 1),
                       static_cast<T>(~T(0))};
    auto pick = [&]() -> T {
        const uint64_t s = rng();
        if ((s & 3) == 0) return edges[(s >> 2) % (sizeof edges / sizeof edges[0])];
        return static_cast<T>(rng());
    };
    for (int i = 0; i < iters; ++i) {
        T a = pick(), c = pick();
        if (sizeof(T) == 1 && iters == 65536) {
            a = static_cast<T>(i & 0xFF);
            c = static_cast<T>(i >> 8);
        }
        const uint64_t old = rng() & SC_STATUS_FLAGS;
        bins(b, a, c, old);
        others(b, a, c, old, static_cast<uint8_t>(rng() % 70));
        b.ok();
    }
}

#define X86_BIN_CHECKS(SFX, T)                                                                                     \
    [](Bulk &b, T a, T c, uint64_t old) {                                                                          \
        T r;                                                                                                       \
        if (ref_add##SFX(a, c, old, &r) != sc_flags_add##SFX(a, c)) b.fail("add a=%llx c=%llx", (unsigned long long)a, (unsigned long long)c); \
        if (ref_adc##SFX(a, c, old, &r) != sc_flags_adc##SFX(a, c, old & SC_CF)) b.fail("adc a=%llx c=%llx", (unsigned long long)a, (unsigned long long)c); \
        if (ref_sub##SFX(a, c, old, &r) != sc_flags_sub##SFX(a, c)) b.fail("sub a=%llx c=%llx", (unsigned long long)a, (unsigned long long)c); \
        if (ref_sbb##SFX(a, c, old, &r) != sc_flags_sbb##SFX(a, c, old & SC_CF)) b.fail("sbb a=%llx c=%llx", (unsigned long long)a, (unsigned long long)c); \
        const uint64_t lm = SC_STATUS_FLAGS & ~SC_AF;                                                              \
        if ((ref_and##SFX(a, c, old, &r) & lm) != (sc_flags_logic##SFX(static_cast<T>(a & c)) & lm)) b.fail("and"); \
        if ((ref_xor##SFX(a, c, old, &r) & lm) != (sc_flags_logic##SFX(static_cast<T>(a ^ c)) & lm)) b.fail("xor"); \
        if (ref_inc##SFX(a, old, &r) != sc_flags_inc##SFX(a, old)) b.fail("inc a=%llx", (unsigned long long)a);   \
        if (ref_dec##SFX(a, old, &r) != sc_flags_dec##SFX(a, old)) b.fail("dec a=%llx", (unsigned long long)a);   \
        if (ref_neg##SFX(a, old, &r) != sc_flags_neg##SFX(a)) b.fail("neg a=%llx", (unsigned long long)a);        \
    }

#define X86_SH_CHECKS(SFX, T)                                                                                      \
    [](Bulk &b, T a, T c, uint64_t old, uint8_t cnt) {                                                             \
        (void)c;                                                                                                   \
        constexpr unsigned N = W<T>;                                                                               \
        const unsigned mc = cnt & (N == 64 ? 63u : 31u);                                                           \
        T r;                                                                                                       \
        for (int k = 0; k < 5; ++k) {                                                                              \
            uint64_t hw, sw;                                                                                       \
            T res;                                                                                                 \
            switch (k) {                                                                                           \
            case 0: hw = ref_shl##SFX(a, cnt, old, &r); sw = sc_flags_shl##SFX(a, cnt, old); res = sc_shl<T>(a, cnt); break; \
            case 1: hw = ref_shr##SFX(a, cnt, old, &r); sw = sc_flags_shr##SFX(a, cnt, old); res = sc_shr<T>(a, cnt); break; \
            case 2: hw = ref_sar##SFX(a, cnt, old, &r); sw = sc_flags_sar##SFX(a, cnt, old); res = sc_sar<T>(a, cnt); break; \
            case 3: hw = ref_rol##SFX(a, cnt, old, &r); sw = sc_flags_rol##SFX(a, cnt, old); res = sc_rol<T>(a, cnt); break; \
            default: hw = ref_ror##SFX(a, cnt, old, &r); sw = sc_flags_ror##SFX(a, cnt, old); res = sc_ror<T>(a, cnt); break; \
            }                                                                                                      \
            uint64_t m = SC_STATUS_FLAGS;                                                                          \
            if (mc != 0) {                                                                                         \
                if (k <= 2) m &= ~SC_AF;                                                                           \
                if (mc != 1) m &= ~SC_OF;                                                                          \
                if (k <= 1 && mc >= N) m &= ~SC_CF;                                                                \
            }                                                                                                      \
            if (res != r) b.fail("res k=%d a=%llx cnt=%u hw=%llx sw=%llx", k, (unsigned long long)a, cnt, (unsigned long long)r, (unsigned long long)res); \
            if ((hw & m) != (sw & m)) b.fail("flags k=%d a=%llx cnt=%u hw=%llx sw=%llx", k, (unsigned long long)a, cnt, (unsigned long long)hw, (unsigned long long)sw); \
        }                                                                                                          \
    }

void test_x86_flags() {
    x86_flags_width<uint8_t>("x86 flags 8 (exaustivo a×c)", X86_BIN_CHECKS(8, uint8_t), X86_SH_CHECKS(8, uint8_t), 65536);
    x86_flags_width<uint16_t>("x86 flags 16", X86_BIN_CHECKS(16, uint16_t), X86_SH_CHECKS(16, uint16_t), 100000);
    x86_flags_width<uint32_t>("x86 flags 32", X86_BIN_CHECKS(32, uint32_t), X86_SH_CHECKS(32, uint32_t), 100000);
    x86_flags_width<uint64_t>("x86 flags 64", X86_BIN_CHECKS(64, uint64_t), X86_SH_CHECKS(64, uint64_t), 100000);
    Bulk b("x86 imul/mul CF/OF");
    std::mt19937_64 rng(99);
    const uint64_t co = SC_CF | SC_OF;
    for (int i = 0; i < 65536; ++i) {
        const uint8_t a8 = uint8_t(i), c8 = uint8_t(i >> 8);
        if ((ref_imul8(a8, c8) & co) != (sc_flags_imul8(a8, c8) & co)) b.fail("imul8 %02x %02x", a8, c8);
        const uint16_t a16 = uint16_t(rng()), c16 = uint16_t(rng() >> (rng() % 16));
        if ((ref_imul16(a16, c16) & co) != (sc_flags_imul16(a16, c16) & co)) b.fail("imul16");
        const uint32_t a32 = uint32_t(rng() >> (rng() % 32)), c32 = uint32_t(rng() >> (rng() % 32));
        if ((ref_imul32(a32, c32) & co) != (sc_flags_imul32(a32, c32) & co)) b.fail("imul32 %x %x", a32, c32);
        const uint64_t a64 = rng() >> (rng() % 64), c64 = rng() >> (rng() % 64);
        const uint64_t na64 = (rng() & 1) ? ~a64 : a64;
        if ((ref_imul64(na64, c64) & co) != (sc_flags_imul64(na64, c64) & co)) b.fail("imul64");
        b.ok();
    }
}

// --- FP: ldmxcsr + instrução + ldmxcsr restaurando, num único bloco asm ------------------------
#define REF_SSE(NAME, INSN, CT, CVT_IN, CVT_OUT, OUT_T)                                              \
    OUT_T NAME(CT a, CT b, uint32_t mx) {                                                             \
        __m128i va = CVT_IN(a), vb = CVT_IN(b);                                                       \
        uint32_t sv = 0x1F80;                                                                         \
        __asm__ volatile("stmxcsr %[sv]\n\tldmxcsr %[mx]\n\t" INSN " %[vb], %[va]\n\tldmxcsr %[sv]" \
                         : [va] "+x"(va), [sv] "+m"(sv)                                               \
                         : [vb] "x"(vb), [mx] "m"(mx));                                               \
        return static_cast<OUT_T>(CVT_OUT(va));                                                       \
    }
#define I32(x) _mm_cvtsi32_si128(static_cast<int>(x))
#define I64(x) _mm_cvtsi64_si128(static_cast<long long>(x))
#define O32(v) static_cast<uint32_t>(_mm_cvtsi128_si32(v))
#define O64(v) static_cast<uint64_t>(_mm_cvtsi128_si64(v))
REF_SSE(rx_addss, "addss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_subss, "subss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_mulss, "mulss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_divss, "divss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_minss, "minss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_maxss, "maxss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_sqrtss, "sqrtss", uint32_t, I32, O32, uint32_t)
REF_SSE(rx_cvtss2sd, "cvtss2sd", uint32_t, I32, O64, uint64_t)
REF_SSE(rx_addsd, "addsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_subsd, "subsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_mulsd, "mulsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_divsd, "divsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_minsd, "minsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_maxsd, "maxsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_sqrtsd, "sqrtsd", uint64_t, I64, O64, uint64_t)
REF_SSE(rx_cvtsd2ss, "cvtsd2ss", uint64_t, I64, O32, uint32_t)

#define REF_CVT2SI(NAME, INSN, CT, CVT_IN, R, M)                                                         \
    R NAME(CT a, uint32_t mx) {                                                                           \
        __m128i va = CVT_IN(a);                                                                           \
        uint32_t sv = 0x1F80;                                                                             \
        R r;                                                                                              \
        __asm__ volatile("stmxcsr %[sv]\n\tldmxcsr %[mx]\n\t" INSN " %[va], %" M "[r]\n\tldmxcsr %[sv]" \
                         : [r] "=r"(r), [sv] "+m"(sv)                                                     \
                         : [va] "x"(va), [mx] "m"(mx));                                                   \
        return r;                                                                                         \
    }
REF_CVT2SI(rx_cvttss2si32, "cvttss2si", uint32_t, I32, int32_t, "k")
REF_CVT2SI(rx_cvttss2si64, "cvttss2si", uint32_t, I32, int64_t, "q")
REF_CVT2SI(rx_cvtss2si32, "cvtss2si", uint32_t, I32, int32_t, "k")
REF_CVT2SI(rx_cvtss2si64, "cvtss2si", uint32_t, I32, int64_t, "q")
REF_CVT2SI(rx_cvttsd2si32, "cvttsd2si", uint64_t, I64, int32_t, "k")
REF_CVT2SI(rx_cvttsd2si64, "cvttsd2si", uint64_t, I64, int64_t, "q")
REF_CVT2SI(rx_cvtsd2si32, "cvtsd2si", uint64_t, I64, int32_t, "k")
REF_CVT2SI(rx_cvtsd2si64, "cvtsd2si", uint64_t, I64, int64_t, "q")

#define REF_UCOMI(NAME, INSN, CT, CVT_IN)                                                                       \
    uint64_t NAME(CT a, CT b, uint32_t mx) {                                                                     \
        __m128i va = CVT_IN(a), vb = CVT_IN(b);                                                                  \
        uint32_t sv = 0x1F80;                                                                                    \
        uint64_t f;                                                                                              \
        __asm__ volatile("stmxcsr %[sv]\n\tldmxcsr %[mx]\n\t" INSN " %[vb], %[va]\n\tlea -128(%%rsp), %%rsp\n\t"   \
                         "pushfq\n\tpop %[f]\n\tlea 128(%%rsp), %%rsp\n\tldmxcsr %[sv]"                          \
                         : [f] "=&r"(f), [sv] "+m"(sv)                                                           \
                         : [va] "x"(va), [vb] "x"(vb), [mx] "m"(mx)                                              \
                         : "cc", "memory");                                                                      \
        return f & SC_STATUS_FLAGS;                                                                              \
    }
REF_UCOMI(rx_ucomiss, "ucomiss", uint32_t, I32)
REF_UCOMI(rx_comiss, "comiss", uint32_t, I32)
REF_UCOMI(rx_ucomisd, "ucomisd", uint64_t, I64)
REF_UCOMI(rx_comisd, "comisd", uint64_t, I64)

uint32_t gen_f32(std::mt19937_64 &rng) {
    static const uint32_t sp[] = {0x00000000u, 0x80000000u, 0x00000001u, 0x80000001u, 0x007FFFFFu, 0x807FFFFFu,
                                  0x00800000u, 0x80800000u, 0x00800001u, 0x3F7FFFFFu, 0xBF7FFFFFu, 0x3F800000u,
                                  0xBF800000u, 0x3F800001u, 0x7F7FFFFFu, 0x7F800000u, 0xFF800000u, 0x7FC00000u,
                                  0xFFC00000u, 0x7F800001u, 0xFF800123u, 0x7FC01234u, 0x4F000000u, 0xCF000000u,
                                  0x5F000000u, 0xDF000000u, 0x3F000000u, 0x3FC00000u, 0x40200000u};
    const uint64_t s = rng();
    switch (s % 6) {
    case 0: return sp[(s >> 8) % (sizeof sp / sizeof sp[0])];
    case 1: return static_cast<uint32_t>(rng()) & 0x80FFFFFFu;                         // ~FLT_MIN, denormais
    case 2: return (static_cast<uint32_t>(rng()) & 0x807FFFFFu) | ((static_cast<uint32_t>(rng() % 30) + 50) << 23); // 2^-77..2^-48
    case 3: return (static_cast<uint32_t>(rng()) & 0x807FFFFFu) | ((static_cast<uint32_t>(rng() % 20) + 150) << 23); // grandes, cvt overflow
    default: return static_cast<uint32_t>(rng());
    }
}
uint64_t gen_f64(std::mt19937_64 &rng) {
    static const uint64_t sp[] = {0, 0x8000000000000000ull, 1, 0x8000000000000001ull, 0x000FFFFFFFFFFFFFull,
                                  0x0010000000000000ull, 0x8010000000000000ull, 0x0010000000000001ull,
                                  0x3FEFFFFFFFFFFFFFull, 0x3FF0000000000000ull, 0x3FF0000000000001ull,
                                  0x7FF0000000000000ull, 0xFFF0000000000000ull, 0x7FF8000000000000ull,
                                  0xFFF8000000000000ull, 0x7FF0000000000001ull, 0xFFF0000000001234ull,
                                  0x41E0000000000000ull, 0xC1E0000000000000ull, 0x41DFFFFFFFE00000ull,
                                  0xC1E0000000100000ull, 0x43E0000000000000ull, 0xC3E0000000000000ull,
                                  0x3FE0000000000000ull, 0x3FF8000000000000ull, 0x4004000000000000ull,
                                  0x380FFFFFE0000000ull, 0x380FFFFFF0000000ull, 0x36A0000000000000ull};
    const uint64_t s = rng();
    switch (s % 6) {
    case 0: return sp[(s >> 8) % (sizeof sp / sizeof sp[0])];
    case 1: return rng() & 0x801FFFFFFFFFFFFFull;
    case 2: return (rng() & 0x800FFFFFFFFFFFFFull) | ((rng() % 60 + 480) << 52); // ~2^-543..2^-484
    case 3: return (rng() & 0x800FFFFFFFFFFFFFull) | ((rng() % 40 + 1040) << 52); // ~2^17..2^56
    default: return rng();
    }
}

void test_x86_fp() {
    const uint32_t mxs[] = {MX, MX_FTZ, MX_DAZ, MX_FTZ_DAZ};
    std::mt19937_64 rng(2013);
    Bulk b32("x86 SSE float (Rosetta)"), b64("x86 SSE double (Rosetta)"), bc("x86 cvt/ucomi (Rosetta)");
    for (int i = 0; i < 300000; ++i) {
        const uint32_t mx = mxs[i % 4];
        const uint32_t a = gen_f32(rng), c = (i & 8) ? gen_f32(rng) : static_cast<uint32_t>(rng() % 2 ? 0x00800000u : 0x3F7FFFFFu) ^ (static_cast<uint32_t>(rng()) & 0x80000003u);
        struct {
            const char *n;
            uint32_t hw, sw;
        } f32[] = {
            {"addss", rx_addss(a, c, mx), fb(sc_addss(bf(a), bf(c), mx))},
            {"subss", rx_subss(a, c, mx), fb(sc_subss(bf(a), bf(c), mx))},
            {"mulss", rx_mulss(a, c, mx), fb(sc_mulss(bf(a), bf(c), mx))},
            {"divss", rx_divss(a, c, mx), fb(sc_divss(bf(a), bf(c), mx))},
            {"minss", rx_minss(a, c, mx), fb(sc_minss(bf(a), bf(c), mx))},
            {"maxss", rx_maxss(a, c, mx), fb(sc_maxss(bf(a), bf(c), mx))},
            {"sqrtss", rx_sqrtss(0, c, mx), fb(sc_sqrtss(bf(c), mx))},
            {"cvttss2si32", uint32_t(rx_cvttss2si32(a, mx)), uint32_t(sc_cvttss2si32(bf(a), mx))},
            {"cvtss2si32", uint32_t(rx_cvtss2si32(a, mx)), uint32_t(sc_cvtss2si32(bf(a), mx))},
            {"ucomiss", uint32_t(rx_ucomiss(a, c, mx)), uint32_t(sc_ucomiss(bf(a), bf(c), mx))},
            {"comiss", uint32_t(rx_comiss(a, c, mx)), uint32_t(sc_comiss(bf(a), bf(c), mx))},
        };
        for (auto &t : f32) {
            if (t.hw != t.sw) b32.fail("%s mx=%04x a=%08x c=%08x hw=%08x sw=%08x", t.n, mx, a, c, t.hw, t.sw);
        }
        if (uint64_t(rx_cvttss2si64(a, mx)) != uint64_t(sc_cvttss2si64(bf(a), mx)) ||
            uint64_t(rx_cvtss2si64(a, mx)) != uint64_t(sc_cvtss2si64(bf(a), mx)))
            bc.fail("cvt(t)ss2si64 mx=%04x a=%08x", mx, a);
        if (rx_cvtss2sd(0, a, mx) != db(sc_cvtss2sd(bf(a), mx))) bc.fail("cvtss2sd mx=%04x a=%08x", mx, a);
        b32.ok();

        const uint64_t x = gen_f64(rng), y = (i & 8) ? gen_f64(rng) : ((rng() % 2 ? 0x0010000000000000ull : 0x3FEFFFFFFFFFFFFFull) ^ (rng() & 0x8000000000000003ull));
        struct {
            const char *n;
            uint64_t hw, sw;
        } f64[] = {
            {"addsd", rx_addsd(x, y, mx), db(sc_addsd(bd(x), bd(y), mx))},
            {"subsd", rx_subsd(x, y, mx), db(sc_subsd(bd(x), bd(y), mx))},
            {"mulsd", rx_mulsd(x, y, mx), db(sc_mulsd(bd(x), bd(y), mx))},
            {"divsd", rx_divsd(x, y, mx), db(sc_divsd(bd(x), bd(y), mx))},
            {"minsd", rx_minsd(x, y, mx), db(sc_minsd(bd(x), bd(y), mx))},
            {"maxsd", rx_maxsd(x, y, mx), db(sc_maxsd(bd(x), bd(y), mx))},
            {"sqrtsd", rx_sqrtsd(0, y, mx), db(sc_sqrtsd(bd(y), mx))},
            {"cvttsd2si32", uint32_t(rx_cvttsd2si32(x, mx)), uint32_t(sc_cvttsd2si32(bd(x), mx))},
            {"cvtsd2si32", uint32_t(rx_cvtsd2si32(x, mx)), uint32_t(sc_cvtsd2si32(bd(x), mx))},
            {"cvttsd2si64", uint64_t(rx_cvttsd2si64(x, mx)), uint64_t(sc_cvttsd2si64(bd(x), mx))},
            {"cvtsd2si64", uint64_t(rx_cvtsd2si64(x, mx)), uint64_t(sc_cvtsd2si64(bd(x), mx))},
            {"cvtsd2ss", rx_cvtsd2ss(0, x, mx), fb(sc_cvtsd2ss(bd(x), mx))},
            {"ucomisd", rx_ucomisd(x, y, mx), sc_ucomisd(bd(x), bd(y), mx)},
            {"comisd", rx_comisd(x, y, mx), sc_comisd(bd(x), bd(y), mx)},
        };
        for (auto &t : f64) {
            if (t.hw != t.sw)
                b64.fail("%s mx=%04x a=%016" PRIx64 " c=%016" PRIx64 " hw=%016" PRIx64 " sw=%016" PRIx64, t.n, mx, x, y, t.hw, t.sw);
        }
        b64.ok();
        bc.ok();
    }
}
#endif // __x86_64__

// ================================================================================================
// ScVirtualStack
// ================================================================================================

void test_stack() {
    std::string err;
    auto s = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    CHECK(s != nullptr);
    if (!s) {
        std::fprintf(stderr, "%s\n", err.c_str());
        return;
    }
    CHECK_EQ(s->size(), size_t(8) << 20);
    CHECK_EQ(s->top() % 16, 0ull);
    CHECK_EQ(s->top(), s->base() + s->size());
    CHECK_EQ(s->base() - s->guard_base(), uint64_t(ScVirtualStack::kGuardSize));
    CHECK(s->contains(s->base()) && s->contains(s->top() - 1) && !s->contains(s->top()) && !s->contains(s->guard_base()));
    // leitura/escrita nas pontas e no meio via helpers
    sc_store64(s->top() - 8, 0x0123456789ABCDEFull);
    sc_store64(s->base(), 0xFEDCBA9876543210ull);
    sc_store32(s->base() + s->size() / 2 + 3, 0xA5A5A5A5u);
    CHECK_EQ(sc_load64(s->top() - 8), 0x0123456789ABCDEFull);
    CHECK_EQ(sc_load64(s->base()), 0xFEDCBA9876543210ull);
    CHECK_EQ(sc_load32(s->base() + s->size() / 2 + 3), 0xA5A5A5A5u);
    // CpuCtx com rsp no topo: push/pop alinhados
    CpuCtx c;
    c.rsp = s->top();
    sc_push64(&c, 42);
    CHECK_EQ(c.rsp % 16, 8ull); // depois do `call`: rsp ≡ 8 (mod 16), como na ABI SysV
    CHECK_EQ(sc_pop64(&c), 42ull);
    // guard page: escrever logo abaixo de base() derruba o processo (SIGSEGV/SIGBUS)
    const uint64_t g = s->base() - 8;
    ChildResult r = run_child([g] { sc_store64(g, 1); });
    CHECK_EQ(r.exit_code, kExitSegv);
    r = run_child([g] {
        volatile uint8_t sink = sc_load8(g + 7 - ScVirtualStack::kGuardSize + 8); // leitura não pode sumir
        (void)sink;
    });
    CHECK_EQ(r.exit_code, kExitSegv);
    // tamanho inválido
    CHECK(ScVirtualStack::create(1000, 0, &err) == nullptr && !err.empty());
    CHECK(ScVirtualStack::create(0, 0, &err) == nullptr);
    CHECK(ScVirtualStack::create(0x4000, 0x1234, &err) == nullptr);
    // pilha pequena + hint (D9): ≥ 0x8000000000 é honrado em arm64 e x86_64/Rosetta
    const uint64_t hint = 0x9000000000ull;
    auto h = ScVirtualStack::create(0x40000, hint, &err);
    CHECK(h != nullptr);
    if (h) {
        CHECK_EQ(h->guard_base(), hint);
        CHECK_EQ(h->top(), hint + ScVirtualStack::kGuardSize + 0x40000);
        // o mesmo hint de novo: ocupado → o SO devolve outro endereço → erro
        auto h2 = ScVirtualStack::create(0x40000, hint, &err);
        CHECK(h2 == nullptr);
        CHECK(err.find("não honrou") != std::string::npos);
    }
    h.reset(); // RAII: munmap → o hint volta a ficar livre
    auto h3 = ScVirtualStack::create(0x40000, hint, &err);
    CHECK(h3 != nullptr && h3->guard_base() == hint);
}

// ================================================================================================
// sc_dispatch
// ================================================================================================

int g_hit = -1;
uint64_t g_hit_rdi = 0;

template <int I>
void unaligned_fn(CpuCtx *ctx) {
    g_hit = I;
    g_hit_rdi = ctx->rdi;
}
template <size_t... I>
constexpr std::array<ScFn, sizeof...(I)> make_unaligned_fns(std::index_sequence<I...>) {
    return {{&unaligned_fn<static_cast<int>(I)>...}};
}
constexpr auto kUnalignedFns = make_unaligned_fns(std::make_index_sequence<737>{});

void aligned_decoy(CpuCtx *) { g_hit = 10000; }
void aligned_a(CpuCtx *) { g_hit = 10001; }
void aligned_b(CpuCtx *) { g_hit = 10002; }
void aligned_last(CpuCtx *) { g_hit = 10003; }
void import_shim(CpuCtx *ctx) {
    g_hit = 20000;
    g_hit_rdi = ctx->rdi;
    ctx->rax = ctx->rdi * 2;
    ctx->rsp += 8; // emula `ret` (D6)
}
void dlsym_shim(CpuCtx *) { g_hit = 30000; }
void guest_ret(CpuCtx *ctx) { // função guest mínima: lê o endereço de retorno e faz `ret`
    g_hit = 40000;
    g_hit_rdi = sc_load64(ctx->rsp);
    ctx->rsp += 8;
}
void tail_caller(CpuCtx *ctx) { // jmp indireto com musttail
    [[clang::musttail]] return sc_dispatch_resolve(ctx, ctx->r11)(ctx);
}

void test_dispatch() {
    ScLoadOptions o;
    o.binary_path = g_binary;
    o.fixups_path = g_fixups;
    std::string err;
    auto l = ScLoader::load(o, &err);
    CHECK(l != nullptr);
    if (!l) {
        std::fprintf(stderr, "%s\n", err.c_str());
        return;
    }
    const ScfxHeader &h = l->header();
    CHECK_EQ(l->stats().unaligned_funcs, 737u);

    const uint64_t n = (h.text_size + 15) / 16;
    std::vector<ScFn> text(n, nullptr);
    std::vector<ScUnalignedEntry> un;
    for (uint32_t i = 0; i < 737; ++i) un.push_back({l->unaligned_offsets()[i], kUnalignedFns[i]});
    // Toda célula de 16 B que contém um início desalinhado recebe um "decoy" na tabela direta:
    // se o dispatch desalinhado olhasse a tabela direta, cairia nele.
    const uint64_t text_off = h.text_vmaddr - h.image_base;
    for (uint32_t i = 0; i < 737; ++i) text[(un[i].image_offset - text_off) >> 4] = &aligned_decoy;
    constexpr uint64_t kFnv1 = 0x1b5960; // EA::StdC::FNV1 (offset de imagem)
    text[0] = &aligned_a;
    text[(kFnv1 - text_off) >> 4] = &aligned_b;
    text[n - 1] = &aligned_last;

    ScDispatchTables dt;
    dt.text_table = text.data();
    dt.text_table_len = text.size();
    dt.unaligned = un.data();
    dt.unaligned_count = 737;

    // tabelas inconsistentes são recusadas
    {
        ScDispatchTables bad = dt;
        bad.unaligned_count = 736;
        CHECK(ScRuntime::create(l.get(), bad, &err) == nullptr && err.find("fixups") != std::string::npos);
        CHECK(ScRuntime::create(nullptr, dt, &err) == nullptr);
    }
    auto rt = ScRuntime::create(l.get(), dt, &err);
    CHECK(rt != nullptr);
    if (!rt) {
        std::fprintf(stderr, "%s\n", err.c_str());
        return;
    }
    CHECK_EQ(rt->import_slot_count(), h.import_func_count + h.import_dlsym_slots);

    // antes de install(): qualquer dispatch aborta
    expect_abort("dispatch sem runtime", "ScRuntime não instalado", [&] {
        CpuCtx c;
        sc_dispatch(&c, l->text_base_host());
    });
    rt->install();
    CHECK(rt->installed());

    CpuCtx c;
    c.rip = l->guest_to_host(0x100123450);
    // alinhado
    CHECK(sc_dispatch_resolve(&c, l->text_base_host()) == &aligned_a);
    CHECK(sc_dispatch_resolve(&c, l->base_host() + kFnv1) == &aligned_b);
    CHECK(sc_dispatch_resolve(&c, l->text_base_host() + (n - 1) * 16) == &aligned_last);
    g_hit = -1;
    sc_dispatch(&c, l->base_host() + kFnv1);
    CHECK_EQ(g_hit, 10002);
    // os 737 desalinhados: busca binária, nunca o decoy da tabela direta
    {
        Bulk b("dispatch 737 desalinhados");
        uint32_t shared = 0;
        for (uint32_t i = 0; i < 737; ++i) {
            const uint64_t a = l->base_host() + un[i].image_offset;
            g_hit = -1;
            c.rdi = 0x1000 + i;
            sc_dispatch(&c, a);
            if (sc_dispatch_resolve(&c, a) != kUnalignedFns[i] || g_hit != int(i) || g_hit_rdi != 0x1000 + i)
                b.fail("unaligned[%u] = 0x%" PRIx64, i, un[i].image_offset);
            // a célula alinhada correspondente resolve para o decoy (tabela direta intacta)
            if (sc_dispatch_resolve(&c, a & ~uint64_t(15)) != &aligned_decoy) b.fail("célula alinhada de [%u]", i);
            if ((a & 15) == 0) b.fail("[%u] alinhado?", i);
            ++shared;
            b.ok();
        }
        CHECK_EQ(shared, 737u);
    }
    // import: registro por id e por nome; chamada via dispatch emula `ret`
    int32_t fid = -1;
    for (uint32_t id = 0; id < l->import_count(); ++id)
        if (!l->import_is_data(id)) {
            fid = int32_t(id);
            break;
        }
    CHECK(fid >= 0);
    int32_t did = -1;
    for (uint32_t id = 0; id < l->import_count(); ++id)
        if (l->import_is_data(id)) {
            did = int32_t(id);
            break;
        }
    const uint64_t slot_addr = l->import_slot_host(uint32_t(fid));
    const std::string fname(l->import_name(uint32_t(fid)));
    expect_abort("import sem shim", "import '" + fname + "'", [&] {
        CpuCtx k;
        sc_dispatch(&k, slot_addr);
    });
    CHECK(rt->register_import(uint32_t(fid), &import_shim, &err));
    CHECK(!rt->register_import(uint32_t(fid), nullptr, &err));
    CHECK(did < 0 || !rt->register_import(uint32_t(did), &import_shim, &err));
    CHECK(!rt->register_import("_nao_existe_xyz", &import_shim, &err));
    CHECK(sc_dispatch_resolve(&c, slot_addr) == &import_shim);
    {
        alignas(16) uint8_t stk[256];
        CpuCtx k;
        k.rsp = addr_of(stk + 256);
        k.rdi = 21;
        sc_call_guest(&k, slot_addr);
        CHECK_EQ(g_hit, 20000);
        CHECK_EQ(k.rax, 42ull);
        CHECK_EQ(k.rsp, addr_of(stk + 256));
    }
    // por nome: um import de função conhecido
    int32_t mid = -1;
    for (uint32_t id = 0; id < l->import_count(); ++id)
        if (l->import_name(id) == "_malloc") mid = int32_t(id);
    CHECK(mid >= 0);
    CHECK(rt->register_import("_malloc", &dlsym_shim, &err));
    if (mid >= 0) CHECK(sc_dispatch_resolve(&c, l->import_slot_host(uint32_t(mid))) == &dlsym_shim);
    CHECK_EQ(rt->import_slot_of(slot_addr), int64_t((slot_addr - l->import_region_host()) / 16));
    CHECK_EQ(rt->import_slot_of(slot_addr + 4), int64_t(-1));
    // dlsym
    const uint64_t ds = l->alloc_dlsym_slot("EAWebKitFoo");
    CHECK(ds != 0);
    expect_abort("dlsym sem shim", "dlsym:EAWebKitFoo", [&] {
        CpuCtx k;
        sc_dispatch(&k, ds);
    });
    CHECK(rt->register_dlsym_slot(0, &dlsym_shim, &err));
    CHECK(!rt->register_dlsym_slot(h.import_dlsym_slots, &dlsym_shim, &err));
    CHECK(sc_dispatch_resolve(&c, ds) == &dlsym_shim);
    // tail call com musttail + sc_call_guest para função de __text
    {
        alignas(16) uint8_t stk[256];
        CpuCtx k;
        k.rsp = addr_of(stk + 256);
        text[5] = &guest_ret;
        k.r11 = l->text_base_host() + 5 * 16;
        sc_push64(&k, 0x1234);
        tail_caller(&k);
        CHECK_EQ(g_hit, 40000);
        CHECK_EQ(g_hit_rdi, 0x1234ull);
        CHECK_EQ(k.rsp, addr_of(stk + 256));
        k.rsp = addr_of(stk + 256);
        sc_call_guest(&k, l->text_base_host() + 5 * 16);
        CHECK_EQ(g_hit_rdi, kScGuestReturnSentinel);
        CHECK_EQ(k.rsp, addr_of(stk + 256));
        text[5] = nullptr;
    }

    // falhas: abort com endereço guest, offset e rip
    char want[128];
    uint64_t empty_i = 8;
    while (text[empty_i]) ++empty_i;
    const uint64_t empty = l->text_base_host() + empty_i * 16; // célula alinhada vazia
    std::snprintf(want, sizeof want, "guest=0x%" PRIx64 " image_offset=0x%" PRIx64, l->host_to_guest(empty), empty - l->base_host());
    expect_abort("dispatch entrada vazia", "entrada vazia", [&] {
        CpuCtx k;
        k.rip = l->guest_to_host(0x1000ABCD0);
        sc_dispatch(&k, empty);
    });
    expect_abort("dispatch diagnóstico guest/offset", want, [&] {
        CpuCtx k;
        sc_dispatch(&k, empty);
    });
    expect_abort("dispatch diagnóstico rip", "guest 0x1000abcd0", [&] {
        CpuCtx k;
        k.rip = l->guest_to_host(0x1000ABCD0);
        sc_dispatch(&k, empty);
    });
    // desalinhado que não é início conhecido: aborta mesmo com a célula alinhada preenchida
    uint64_t bad_un = 0;
    for (uint64_t off = l->base_host() + kFnv1 + 3;; off += 16) {
        if (!l->is_unaligned_func(off)) {
            bad_un = off;
            break;
        }
    }
    expect_abort("dispatch desalinhado desconhecido", "desalinhado em __text", [&] {
        CpuCtx k;
        sc_dispatch(&k, bad_un);
    });
    expect_abort("dispatch meio de slot de import", "meio de um slot", [&] {
        CpuCtx k;
        sc_dispatch(&k, slot_addr + 8);
    });
    expect_abort("dispatch fora da imagem", "fora de __text e da faixa de imports", [&] {
        CpuCtx k;
        sc_dispatch(&k, addr_of(&k));
    });
    expect_abort("dispatch __DATA", "fora de __text", [&] {
        CpuCtx k;
        sc_dispatch(&k, l->text_end_host() + 0x100000);
    });
    expect_abort("dispatch nulo", "fora de __text", [&] {
        CpuCtx k;
        sc_dispatch(&k, 0);
    });
    expect_abort("dispatch slot de dlsym não alocado", "dlsym#", [&] {
        CpuCtx k;
        sc_dispatch(&k, ds + 16 * 3);
    });
    rt.reset();
    CHECK(g_sc_dispatch.runtime == nullptr);
}

} // namespace

int main(int argc, char **argv) {
    if (argc > 1) g_binary = argv[1];
    if (argc > 2) g_fixups = argv[2];
#if defined(__x86_64__)
    const char *arch = "x86_64";
#else
    const char *arch = "arm64";
#endif
    const char *mode = kScMemMode == ScMemMode::Tso ? "TSO" : kScMemMode == ScMemMode::Relaxed ? "relaxed" : "plain";
#if defined(__has_feature)
#if __has_feature(undefined_behavior_sanitizer)
    const char *san = " +UBSan";
#else
    const char *san = "";
#endif
#else
    const char *san = "";
#endif
    std::printf("test_runtime_primitives (%s, SC_TSO=%d SC_MEM_PLAIN=%d → modo %s%s)\n", arch, SC_TSO, SC_MEM_PLAIN, mode, san);
    test_mem();
    test_fp_ftz_f32();
    test_fp_ftz_f64();
    test_fp_daz();
    test_fp_nan_minmax();
    test_fp_cvt_cmp();
    test_f80();
    test_x87_stack();
    test_mmx();
    test_rcp_rsqrt_special();
    test_rcp_rsqrt_model();
    test_flags();
#if defined(__x86_64__)
    test_x86_flags();
    test_x86_fp();
#endif
    test_stack();
    test_dispatch();
    std::printf("%s: %d verificações, %d falhas\n", g_fail ? "FALHOU" : "OK", g_checks, g_fail);
    return g_fail ? 1 : 0;
}
