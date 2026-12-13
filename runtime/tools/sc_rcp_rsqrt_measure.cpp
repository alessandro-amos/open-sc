// sc_rcp_rsqrt_measure — gera runtime/include/sc_rcp_rsqrt_lut_data.h (D2: rcp*/rsqrt*).
//
// Modos:
//   --analytic --out H        (qualquer arquitetura) tabela analítica de 12 bits com a semântica de
//                             casos especiais do SDM; SC_RCP_LUT_SOURCE = "analytic_sdm_placeholder".
//                             Erro relativo ≤ 1,5·2⁻¹² (o limite documentado pela Intel), mas NÃO é
//                             bit a bit igual a nenhum hardware: só ocupa o lugar até a medição.
//   --measure --out H         (só x86_64; rodar sob Rosetta 2 = referência de D2) mede rcpps/rsqrtps
//                             em TODAS as 2^32 entradas × 4 modos de MXCSR (0x1F80, DAZ, FTZ, FTZ+DAZ),
//                             exige rcpss == rcpps (e rsqrtss == rsqrtps) lane a lane, ajusta o modelo
//                             de sc_rcp_rsqrt.h (LUT pelos bits altos da fração + políticas de
//                             NaN/denormal/tiny), registra como exceções (faixas) tudo o que o modelo
//                             não reproduz e confere o modelo final contra o hardware nas 2^32 × 4
//                             entradas: 0 divergência ou falha. Saída determinística (sem data/host).
//   --verify-runtime          (só x86_64) confere sc_rcpss_f32/sc_rsqrtss_f32 compilados (a tabela
//                             de sc_rcp_rsqrt_lut_data.h em uso) contra o hardware, 2^32 × 4 modos.
//   --threads N               paralelismo das varreduras (padrão: núcleos do host).
//
// Depois de --measure sob Rosetta 2: copiar o header gerado para runtime/include/ e rodar
// --verify-runtime no mesmo host (ctest sc_rcp_rsqrt_verify_runtime em out/build-x86_64).
#include <algorithm>
#include <atomic>
#include <cinttypes>
#include <cmath>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <map>
#include <string>
#include <thread>
#include <vector>

#include "sc_fp.h"
#include "sc_rcp_rsqrt.h"

#if defined(__x86_64__)
#include <immintrin.h>
#include <sys/sysctl.h>
#endif

namespace {

constexpr unsigned kAnalyticBits = 12;
const char *const kOpName[2] = {"rcp", "rsqrt"};

[[noreturn]] void die(const char *fmt, const char *a = "", const char *b = "") {
    std::fprintf(stderr, "sc_rcp_rsqrt_measure: ");
    std::fprintf(stderr, fmt, a, b);
    std::fprintf(stderr, "\n");
    std::exit(2);
}

/* Modelo em construção (dados próprios; ScRcpModel aponta para eles). */
struct OpModel {
    uint8_t kind = 0, bits = 0, nan_mode = SC_RCP_NAN_QUIET_SRC;
    uint8_t den_in[4] = {0, 0, 0, 0}, tiny_out[4] = {0, 0, 0, 0};
    uint32_t nan_fixed = SC_QNAN_F32, neg_out = SC_QNAN_F32;
    std::vector<uint32_t> lut;
    std::vector<ScRcpRun> runs;
    uint64_t hash[4] = {0, 0, 0, 0}; /* FNV-1a das 2^32 saídas medidas, por modo */
    ScRcpModel view() const {
        ScRcpModel m{};
        m.kind = kind;
        m.bits = bits;
        m.nan_mode = nan_mode;
        for (int i = 0; i < 4; ++i) {
            m.den_in[i] = den_in[i];
            m.tiny_out[i] = tiny_out[i];
        }
        m.nan_fixed = nan_fixed;
        m.neg_out = neg_out;
        m.lut = lut.data();
        m.runs = runs.data();
        m.nruns = static_cast<uint32_t>(runs.size());
        return m;
    }
};

/* ---- tabela analítica (placeholder) ---------------------------------------------------------- */

/* Arredonda c > 0 para 12 bits significativos (nearest-even) e devolve os bits float. */
uint32_t round12(double c) {
    int ex = 0;
    const double mm = std::frexp(c, &ex);              /* [0.5, 1) */
    const double q = std::nearbyint(std::ldexp(mm, 12)); /* [2048, 4096] */
    return sc_f32_bits(static_cast<float>(std::ldexp(q, ex - 12)));
}

OpModel analytic(uint8_t kind) {
    OpModel o;
    o.kind = kind;
    o.bits = kAnalyticBits;
    const unsigned n = 1u << kAnalyticBits;
    for (unsigned p = 0; p < (kind == SC_RCP_KIND_RSQRT ? 2u : 1u); ++p) {
        for (unsigned i = 0; i < n; ++i) {
            /* Intervalo [lo, hi) da entrada; c minimiza max |c·g(x) − 1| em [lo, hi]. */
            const double lo = std::ldexp(1.0 + std::ldexp(static_cast<double>(i), -static_cast<int>(kAnalyticBits)), static_cast<int>(p));
            const double hi = std::ldexp(1.0 + std::ldexp(static_cast<double>(i + 1), -static_cast<int>(kAnalyticBits)), static_cast<int>(p));
            const double c = kind == SC_RCP_KIND_RCP ? 2.0 / (lo + hi) : 2.0 / (std::sqrt(lo) + std::sqrt(hi));
            o.lut.push_back(round12(c));
        }
    }
    /* SDM: denormal de entrada = ±0 (com ou sem DAZ), resultado tiny → ±0 (com ou sem FTZ),
     * NaN → QNaN da fonte, rsqrt(negativo) → QNaN indefinido. */
    o.nan_mode = SC_RCP_NAN_QUIET_SRC;
    o.neg_out = SC_QNAN_F32;
    return o;
}

/* ---- header ------------------------------------------------------------------------------------ */

void emit_u32_array(std::string &s, const char *name, const std::vector<uint32_t> &v) {
    char buf[96];
    std::snprintf(buf, sizeof buf, "inline constexpr uint32_t %s[%zu] = {\n", name, v.size());
    s += buf;
    for (size_t i = 0; i < v.size(); ++i) {
        std::snprintf(buf, sizeof buf, "%s0x%08" PRIx32 "u,%s", i % 8 == 0 ? "    " : " ", v[i], i % 8 == 7 || i + 1 == v.size() ? "\n" : "");
        s += buf;
    }
    s += "};\n";
}

void emit_model(std::string &s, const OpModel &o) {
    const char *nm = kOpName[o.kind];
    char buf[256];
    emit_u32_array(s, (std::string("sc_") + nm + "_lut_data").c_str(), o.lut);
    std::snprintf(buf, sizeof buf, "/* %zu faixas de exceção + sentinela (mode 4 nunca casa). */\n", o.runs.size());
    s += buf;
    std::snprintf(buf, sizeof buf, "inline constexpr ScRcpRun sc_%s_runs_data[%zu] = {\n", nm, o.runs.size() + 1);
    s += buf;
    for (const ScRcpRun &r : o.runs) {
        std::snprintf(buf, sizeof buf, "    {%" PRIu32 "u, 0x%08" PRIx32 "u, 0x%08" PRIx32 "u, 0x%08" PRIx32 "u},\n", r.mode, r.lo, r.hi, r.out);
        s += buf;
    }
    s += "    {4u, 0u, 0u, 0u},\n};\n";
    std::snprintf(buf, sizeof buf,
                  "inline constexpr ScRcpModel sc_%s_model = {%u, %u, %u, {%u, %u, %u, %u}, {%u, %u, %u, %u}, 0x%08" PRIx32
                  "u, 0x%08" PRIx32 "u,\n                                          sc_%s_lut_data, sc_%s_runs_data, %zuu};\n",
                  nm, o.kind, o.bits, o.nan_mode, o.den_in[0], o.den_in[1], o.den_in[2], o.den_in[3], o.tiny_out[0], o.tiny_out[1],
                  o.tiny_out[2], o.tiny_out[3], o.nan_fixed, o.neg_out, nm, nm, o.runs.size());
    s += buf;
    std::snprintf(buf, sizeof buf,
                  "inline constexpr uint64_t sc_%s_measure_hash[4] = {0x%016" PRIx64 "ull, 0x%016" PRIx64 "ull, 0x%016" PRIx64
                  "ull, 0x%016" PRIx64 "ull};\n\n",
                  nm, o.hash[0], o.hash[1], o.hash[2], o.hash[3]);
    s += buf;
}

std::string render_header(const char *source, const char *how, const OpModel &rcp, const OpModel &rsqrt) {
    std::string s;
    s += "/*\n * sc_rcp_rsqrt_lut_data.h — GERADO por runtime/tools/sc_rcp_rsqrt_measure.cpp. NÃO EDITAR.\n *\n";
    s += std::string(" * ") + how + "\n";
    s += " * Formato e avaliador: sc_rcp_rsqrt.h. sc_*_measure_hash = FNV-1a das 2^32 saídas medidas por modo\n";
    s += " * (MXCSR 0x1F80, 0x1FC0, 0x9F80, 0x9FC0); 0 = não medido.\n */\n";
    s += "#ifndef SC_RCP_RSQRT_LUT_DATA_H\n#define SC_RCP_RSQRT_LUT_DATA_H\n\n#include \"sc_rcp_rsqrt.h\"\n\n";
    s += std::string("#define SC_RCP_LUT_SOURCE \"") + source + "\"\n\n";
    emit_model(s, rcp);
    emit_model(s, rsqrt);
    s += "#endif /* SC_RCP_RSQRT_LUT_DATA_H */\n";
    return s;
}

void write_file(const std::string &path, const std::string &s) {
    FILE *f = std::fopen(path.c_str(), "wb");
    if (!f) die("não consegui abrir %s", path.c_str());
    if (std::fwrite(s.data(), 1, s.size(), f) != s.size() || std::fclose(f) != 0) die("erro gravando %s", path.c_str());
}

/* ---- medição (x86_64) -------------------------------------------------------------------------- */

#if defined(__x86_64__)

constexpr uint32_t kMaxRuns = 2000000;

uint64_t fnv1a(const void *p, size_t n, uint64_t h) {
    const auto *b = static_cast<const uint8_t *>(p);
    for (size_t i = 0; i < n; ++i) {
        h ^= b[i];
        h *= 0x100000001b3ull;
    }
    return h;
}

/* 4 entradas consecutivas a partir de u (u ≡ 0 mod 4): saída empacotada e escalar por lane. */
struct Hw {
    uint32_t ps[4], ss[4];
};
__attribute__((noinline)) void hw4(uint8_t kind, uint32_t u, Hw &h) {
    const __m128 v = _mm_castsi128_ps(_mm_setr_epi32(static_cast<int>(u), static_cast<int>(u + 1), static_cast<int>(u + 2), static_cast<int>(u + 3)));
    const __m128 rp = kind == SC_RCP_KIND_RCP ? _mm_rcp_ps(v) : _mm_rsqrt_ps(v);
    _mm_storeu_si128(reinterpret_cast<__m128i *>(h.ps), _mm_castps_si128(rp));
    for (int i = 0; i < 4; ++i) {
        /* rcpss: lane 0 da fonte; lanes altas do destino (aqui lixo conhecido) não interessam. */
        const __m128 s = _mm_castsi128_ps(_mm_cvtsi32_si128(static_cast<int>(u + static_cast<uint32_t>(i))));
        const __m128 rs = kind == SC_RCP_KIND_RCP ? _mm_rcp_ss(s) : _mm_rsqrt_ss(s);
        h.ss[i] = static_cast<uint32_t>(_mm_cvtsi128_si32(_mm_castps_si128(rs)));
    }
}

/* Uma saída isolada (setcsr no próprio thread). */
uint32_t hw1(uint8_t kind, uint32_t u, unsigned mode) {
    const unsigned old = _mm_getcsr();
    _mm_setcsr(SC_RCP_MODE_MXCSR[mode]);
    Hw h;
    hw4(kind, u & ~3u, h);
    _mm_setcsr(old);
    return h.ps[u & 3u];
}

unsigned g_threads = 0;

struct ChunkOut {
    std::vector<ScRcpRun> runs;
    uint64_t hash = 0, mismatch = 0, ss_ps = 0;
    uint32_t ss_ps_first = 0;
};

/* Varre as 2^32 entradas de um modo: hash das saídas, divergências contra `m` (base sem exceções
 * se `with_runs` = false) agrupadas em faixas, e rcpss vs rcpps. */
void sweep(uint8_t kind, unsigned mode, const ScRcpModel &m, bool with_runs, std::vector<ChunkOut> &out) {
    constexpr unsigned kChunks = 256; /* 2^24 entradas cada */
    out.assign(kChunks, ChunkOut{});
    std::atomic<unsigned> next{0};
    auto worker = [&] {
        _mm_setcsr(SC_RCP_MODE_MXCSR[mode]);
        for (;;) {
            const unsigned c = next.fetch_add(1);
            if (c >= kChunks) break;
            ChunkOut &co = out[c];
            uint64_t h = 0xcbf29ce484222325ull;
            const uint32_t base = c << 24;
            Hw hw;
            for (uint32_t k = 0; k < (1u << 24); k += 4) {
                const uint32_t u0 = base + k;
                hw4(kind, u0, hw);
                h = fnv1a(hw.ps, sizeof hw.ps, h);
                for (uint32_t i = 0; i < 4; ++i) {
                    const uint32_t u = u0 + i, r = hw.ps[i];
                    if (hw.ss[i] != r && co.ss_ps++ == 0) co.ss_ps_first = u;
                    const uint32_t mo = with_runs ? sc_rcp_model_eval(m, u, SC_RCP_MODE_MXCSR[mode]) : sc_rcp_model_eval_base(m, u, mode);
                    if (mo == r) continue;
                    ++co.mismatch;
                    if (!co.runs.empty() && co.runs.back().hi + 1 == u && co.runs.back().out == r)
                        co.runs.back().hi = u;
                    else
                        co.runs.push_back(ScRcpRun{mode, u, u, r});
                }
            }
            co.hash = h;
        }
        _mm_setcsr(SC_MXCSR_DEFAULT);
    };
    std::vector<std::thread> ts;
    for (unsigned t = 0; t < g_threads; ++t) ts.emplace_back(worker);
    for (auto &t : ts) t.join();
}

uint64_t combine_hash(const std::vector<ChunkOut> &co) {
    uint64_t h = 0xcbf29ce484222325ull;
    for (const ChunkOut &c : co) h = fnv1a(&c.hash, sizeof c.hash, h);
    return h;
}

/* Conta divergências do modelo base num subconjunto de entradas. */
template <class Pred>
uint64_t count_mismatch(uint8_t kind, unsigned mode, const OpModel &o, Pred in_subset, uint32_t lo, uint32_t hi) {
    const ScRcpModel m = o.view();
    uint64_t bad = 0;
    for (uint64_t u = lo; u <= hi; ++u)
        if (in_subset(static_cast<uint32_t>(u)) && hw1(kind, static_cast<uint32_t>(u), mode) != sc_rcp_model_eval_base(m, static_cast<uint32_t>(u), mode)) ++bad;
    return bad;
}

OpModel measure(uint8_t kind) {
    OpModel o;
    o.kind = kind;
    /* 1. LUT: entradas de expoente 127 (rsqrt também 128), modo 0x1F80. Menor K tal que a saída
     *    só depende dos K bits altos da fração. */
    const unsigned halves = kind == SC_RCP_KIND_RSQRT ? 2u : 1u;
    std::vector<uint32_t> ref(halves << 23);
    for (unsigned p = 0; p < halves; ++p)
        for (uint32_t f = 0; f < (1u << 23); f += 4) {
            const unsigned old = _mm_getcsr();
            _mm_setcsr(SC_RCP_MODE_MXCSR[0]);
            Hw h;
            hw4(kind, ((127u + p) << 23) | f, h);
            _mm_setcsr(old);
            std::memcpy(&ref[(p << 23) | f], h.ps, sizeof h.ps);
        }
    unsigned K = 0;
    for (unsigned k = 1; k <= 16 && !K; ++k) {
        bool ok = true;
        const uint32_t g = 1u << (23 - k);
        for (size_t i = 0; i < ref.size() && ok; ++i) ok = ref[i] == ref[i & ~static_cast<size_t>(g - 1)];
        if (ok) K = k;
    }
    if (!K) die("%s: a saída em [1, 2) depende de mais de 16 bits da fração; o modelo de sc_rcp_rsqrt.h não serve", kOpName[kind]);
    o.bits = static_cast<uint8_t>(K);
    for (unsigned p = 0; p < halves; ++p)
        for (uint32_t i = 0; i < (1u << K); ++i) o.lut.push_back(ref[(p << 23) | (i << (23 - K))]);
    std::printf("%s: LUT de %u bits (%zu entradas); %s(1.0) = 0x%08" PRIx32 "\n", kOpName[kind], K, o.lut.size(), kOpName[kind], ref[0]);
    /* 2. NaN e negativos (globais, modo 0). */
    o.neg_out = hw1(kind, 0xBF800000u, 0);
    o.nan_fixed = hw1(kind, 0x7F800001u, 0);
    auto is_nan = [](uint32_t u) { return (u & 0x7F800000u) == 0x7F800000u && (u & 0x007FFFFFu) != 0; };
    /* Política de NaN pela menor quantidade de divergências (empate → QNaN da fonte, como o SDM). */
    uint64_t nan_bad[2];
    for (uint8_t nm = 0; nm < 2; ++nm) {
        o.nan_mode = nm;
        nan_bad[nm] = count_mismatch(kind, 0, o, is_nan, 0x7F800001u, 0x7FFFFFFFu) + count_mismatch(kind, 0, o, is_nan, 0xFF800001u, 0xFFFFFFFFu);
    }
    o.nan_mode = nan_bad[SC_RCP_NAN_FIXED] < nan_bad[SC_RCP_NAN_QUIET_SRC] ? SC_RCP_NAN_FIXED : SC_RCP_NAN_QUIET_SRC;
    /* 3. Políticas por modo: denormal de entrada e (rcp) resultado tiny. */
    auto is_den = [](uint32_t u) { return (u & 0x7F800000u) == 0 && (u & 0x007FFFFFu) != 0; };
    auto all = [](uint32_t) { return true; };
    for (unsigned md = 0; md < 4; ++md) {
        uint64_t c[2];
        for (uint8_t d = 0; d < 2; ++d) {
            o.den_in[md] = d;
            c[d] = count_mismatch(kind, md, o, is_den, 0x00000001u, 0x007FFFFFu) + count_mismatch(kind, md, o, is_den, 0x80000001u, 0x807FFFFFu);
        }
        o.den_in[md] = c[1] < c[0] ? SC_RCP_DEN_AS_VALUE : SC_RCP_DEN_AS_ZERO;
        if (kind == SC_RCP_KIND_RCP) {
            for (uint8_t t = 0; t < 2; ++t) {
                o.tiny_out[md] = t;
                c[t] = count_mismatch(kind, md, o, all, 250u << 23, 0x7F7FFFFFu) + count_mismatch(kind, md, o, all, 0x80000000u | (250u << 23), 0xFF7FFFFFu);
            }
            o.tiny_out[md] = c[1] < c[0] ? SC_RCP_TINY_DENORMAL_TRUNC : SC_RCP_TINY_FLUSH;
        }
        std::printf("%s modo %u (MXCSR 0x%04" PRIx32 "): denormal %s, tiny %s\n", kOpName[kind], md, SC_RCP_MODE_MXCSR[md],
                    o.den_in[md] ? "como valor" : "como zero", o.tiny_out[md] ? "denormal truncado" : "flush");
    }
    std::printf("%s: NaN %s (0x%08" PRIx32 "), negativo → 0x%08" PRIx32 "\n", kOpName[kind], o.nan_mode ? "fixo" : "QNaN da fonte", o.nan_fixed, o.neg_out);
    /* 4. Exceções: varredura completa de cada modo contra o modelo base. */
    for (unsigned md = 0; md < 4; ++md) {
        std::vector<ChunkOut> co;
        const OpModel base = o;
        sweep(kind, md, base.view(), false, co);
        uint64_t mism = 0, ssps = 0;
        for (const ChunkOut &c : co) {
            mism += c.mismatch;
            if (c.ss_ps && !ssps) std::fprintf(stderr, "%s modo %u: %sss != %sps em 0x%08" PRIx32 "\n", kOpName[kind], md, kOpName[kind], kOpName[kind], c.ss_ps_first);
            ssps += c.ss_ps;
            for (const ScRcpRun &r : c.runs) {
                if (!o.runs.empty() && o.runs.back().mode == r.mode && o.runs.back().hi + 1 == r.lo && o.runs.back().out == r.out)
                    o.runs.back().hi = r.hi;
                else
                    o.runs.push_back(r);
            }
        }
        if (ssps) die("%s: a forma escalar e a empacotada divergem neste host; o modelo único não serve", kOpName[kind]);
        o.hash[md] = combine_hash(co);
        std::printf("%s modo %u: %" PRIu64 " entradas fora do modelo base; %zu faixas acumuladas; hash 0x%016" PRIx64 "\n", kOpName[kind], md, mism,
                    o.runs.size(), o.hash[md]);
        if (o.runs.size() > kMaxRuns) die("%s: exceções demais; o modelo de sc_rcp_rsqrt.h não descreve este hardware", kOpName[kind]);
    }
    /* 5. Prova: o modelo final (com as exceções) reproduz as 2^32 × 4 saídas. */
    for (unsigned md = 0; md < 4; ++md) {
        std::vector<ChunkOut> co;
        sweep(kind, md, o.view(), true, co);
        uint64_t mism = 0;
        for (const ChunkOut &c : co) mism += c.mismatch;
        if (mism || combine_hash(co) != o.hash[md]) die("%s: o modelo final ainda diverge do hardware (ou a medição não é determinística)", kOpName[kind]);
    }
    std::printf("%s: modelo final confere com o hardware em 4 × 2^32 entradas (0 divergência)\n", kOpName[kind]);
    return o;
}

int verify_runtime() {
    const ScRcpModel *ms[2] = {&sc_rcp_model, &sc_rsqrt_model};
    uint64_t total = 0;
    for (uint8_t kind = 0; kind < 2; ++kind)
        for (unsigned md = 0; md < 4; ++md) {
            std::vector<ChunkOut> co;
            sweep(kind, md, *ms[kind], true, co);
            uint64_t mism = 0, ssps = 0;
            for (const ChunkOut &c : co) {
                mism += c.mismatch;
                ssps += c.ss_ps;
            }
            /* confere também os wrappers do runtime numa amostra (mesma função, outro caminho) */
            const uint32_t probe[] = {0x3F800000u, 0x40000000u, 0x00000001u, 0x7F7FFFFFu, 0xBF800000u, 0x7FA00000u, 0x80000000u};
            for (uint32_t u : probe) {
                const float r = kind == SC_RCP_KIND_RCP ? sc_rcpss_f32(sc_f32_from(u), SC_RCP_MODE_MXCSR[md]) : sc_rsqrtss_f32(sc_f32_from(u), SC_RCP_MODE_MXCSR[md]);
                if (sc_f32_bits(r) != hw1(kind, u, md)) ++mism;
            }
            std::printf("verify-runtime %s modo %u (MXCSR 0x%04" PRIx32 "): %" PRIu64 " divergências, %" PRIu64 " ss≠ps\n", kOpName[kind], md,
                        SC_RCP_MODE_MXCSR[md], mism, ssps);
            total += mism + ssps;
        }
    std::printf("verify-runtime (tabela \"%s\"): %s\n", SC_RCP_LUT_SOURCE, total ? "FALHOU" : "OK");
    return total ? 1 : 0;
}

bool translated() {
    int v = 0;
    size_t n = sizeof v;
    return ::sysctlbyname("sysctl.proc_translated", &v, &n, nullptr, 0) == 0 && v == 1;
}

#endif /* __x86_64__ */

[[noreturn]] void usage() {
    std::fprintf(stderr,
                 "uso: sc_rcp_rsqrt_measure --analytic --out sc_rcp_rsqrt_lut_data.h\n"
                 "     sc_rcp_rsqrt_measure --measure --out sc_rcp_rsqrt_lut_data.h [--threads N]   (x86_64; Rosetta 2)\n"
                 "     sc_rcp_rsqrt_measure --verify-runtime [--threads N]                        (x86_64)\n");
    std::exit(2);
}

} // namespace

int main(int argc, char **argv) {
    std::string mode, out;
    unsigned threads = std::max(1u, std::thread::hardware_concurrency());
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        if (a == "--analytic" || a == "--measure" || a == "--verify-runtime")
            mode = a;
        else if (a == "--out" && i + 1 < argc)
            out = argv[++i];
        else if (a == "--threads" && i + 1 < argc)
            threads = static_cast<unsigned>(std::max(1, std::atoi(argv[++i])));
        else
            usage();
    }
    (void)threads;
    if (mode == "--analytic") {
        if (out.empty()) usage();
        const OpModel rcp = analytic(SC_RCP_KIND_RCP), rsq = analytic(SC_RCP_KIND_RSQRT);
        write_file(out, render_header("analytic_sdm_placeholder",
                                      "Tabela ANALÍTICA provisória (--analytic): LUT de 12 bits (centro ótimo do intervalo, arredondado\n"
                                      " * para 12 bits significativos; erro relativo ≤ 1,5·2⁻¹²) + casos especiais do SDM (denormal → ±0,\n"
                                      " * tiny → ±0, NaN → QNaN da fonte, rsqrt(negativo) → 0xFFC00000). NÃO é bit a bit igual a Intel,\n"
                                      " * AMD nem Rosetta 2; a referência de D2 é a medição sob Rosetta 2 (--measure).",
                                      rcp, rsq));
        std::printf("sc_rcp_rsqrt_measure: %s gravado (analytic_sdm_placeholder, %u bits)\n", out.c_str(), kAnalyticBits);
        return 0;
    }
#if defined(__x86_64__)
    g_threads = threads;
    if (mode == "--verify-runtime") return verify_runtime();
    if (mode == "--measure") {
        if (out.empty()) usage();
        const bool rosetta = translated();
        std::printf("sc_rcp_rsqrt_measure: medindo %s, %u threads\n", rosetta ? "sob Rosetta 2" : "em x86_64 NATIVO (não é a referência de D2)", g_threads);
        const OpModel rcp = measure(SC_RCP_KIND_RCP), rsq = measure(SC_RCP_KIND_RSQRT);
        write_file(out, render_header(rosetta ? "rosetta2_measured" : "x86_64_native_measured",
                                      rosetta ? "Medido sob Rosetta 2 (--measure): referência de D2; exaustivo em 2^32 entradas × 4 modos de MXCSR."
                                              : "Medido em x86_64 nativo (--measure): NÃO é a referência de D2 (essa é a Rosetta 2).",
                                      rcp, rsq));
        std::printf("sc_rcp_rsqrt_measure: %s gravado\n", out.c_str());
        return 0;
    }
#else
    if (mode == "--measure" || mode == "--verify-runtime") die("%s só existe em x86_64 (rodar sob Rosetta 2)", mode.c_str());
#endif
    usage();
}
