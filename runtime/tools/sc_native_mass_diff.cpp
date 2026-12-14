/*
 * sc_native_mass_diff.cpp — Onda 2A (P1-1 da auditoria adversária): diferencial em massa
 * `--typed` × `--native-sig` função a função, sobre o harness endurecido `sc_diff_fn` (H1 __DATA, H2
 * heap, política xmm obrigatória).
 *
 * Lado A (oráculo) = sc_fn_<addr> emitido com `sc-recomp emit --typed` (sem --native-sig), extraído do TU
 * com o fecho intra-TU e renomeado A_sc_fn_<addr>. Lado B (candidato) = o MESMO endereço emitido com
 * `--typed --native-sig` (adaptador + corpo nativo estático + estáticas do TU), renomeado B_sc_fn_<addr>.
 * Chamados fora do TU resolvem nos dois lados para a mesma libsc_recomp_game.a oficial (link direto e
 * dispatch D4 pela g_sc_text_table), então A e B só diferem no código sob teste.
 * Gerado/compilado por out/phase5/wave2a/native_mass_diff/run.sh (specs.inc vem de gen.py).
 *
 * Entradas (gerador genérico guiado pela assinatura [5.1]): argumentos inteiros pelo tipo C++ (ponteiro →
 * objeto do pool; inteiros com bordas 0/1/-1/MIN/MAX e aleatórios), floats/doubles em xmm (0, -0, ±1, NaN
 * quieto/sinalizador, ±Inf, subnormais, FLT_MAX, aleatórios). O pool é um grafo aleatório de objetos da
 * arena (palavras = ponteiro para outro objeto, inteiros pequenos, pares de float, zero ou bits
 * aleatórios; palavra 0 = vtable mock cujos slots são spies que gravam a chamada e devolvem inteiros
 * pequenos). Cada caso roda em MXCSR 0x1F80 e 0x9F80.
 *
 * Controle A×A (corrige falso positivo da 1ª rodada, 48/88 "divergências"): sc_diff_fn põe o lado A na
 * arena 0x81_0000_0000 e o lado B na 0x83_0000_0000, e o pool aleatório tem ~30% de palavras-ponteiro.
 * Código que lê uma palavra-ponteiro como dado (float, soma, bits altos) vê 0x81 vs 0x83 e "diverge"
 * mesmo sendo o MESMO código (ex.: RestartMS, idêntico nos dois extratos). Por isso cada caso × MXCSR
 * roda 2 pares com as MESMAS entradas: controle (A na arena A × A na arena B) e teste (A × B na arena
 * B). Cada par roda num fork PRÓPRIO a partir do mesmo estado de processo: a arena do shim (0x84…), o
 * estado do alocador guest em __bss e outros globais do processo NÃO são restaurados por sc_diff_fn entre
 * execuções, então a N-ésima execução de um processo vê o rastro das anteriores (2ª correção: 17 "só B
 * falhou" em vector<cMDBoneTransform>::resize eram B rodando em 4º lugar e pedindo 16 MB à arena; com
 * --dbg-pair os 4 pareamentos AA/AB/BA/BB dão o mesmo resultado). Como o lado 1 roda na mesma arena B com
 * o mesmo snapshot e o mesmo estado de processo nos dois pares, B ≡ A ⇔ o par de teste
 * produz EXATAMENTE o mesmo veredito, os mesmos contadores e os mesmos diagnósticos (até 64, com os
 * valores de B) do controle. Casos com controle limpo ("estritos") exigem A×B limpo; casos com controle
 * sujo ("vazamento de ponteiro") exigem igualdade com o controle. Os dois números saem no JSON.
 *
 * Comparação (sc_diff_run_case): rax (64 bits, inclusive os bits altos preservados do retorno estreito
 * uint8_t), rdx quando a assinatura nativa o devolve, xmm0..xmm7 em modo Strict (128 bits: o corpo
 * nativo nunca torna xmm local), rsp e rbx/rbp/r12–r15, MXCSR de controle, grafo alcançável dos
 * argumentos, escritas em __DATA (H1), sequência malloc/free (H2), red zones e log de spies.
 *
 * Isolamento de falhas: entradas aleatórias podem fazer o código seguir ponteiros inválidos. Cada função
 * roda em processos-filho (fork); um sinal (SEGV/BUS/ILL/FPE/ABRT/TRAP) ou estouro de tempo mata só o
 * filho, que registra o caso e o lado. Se o lado A falha, o caso é refeito só com B (B×B): falha nos dois
 * = "entrada inválida" (consistente, não conta como execução válida); falha só num lado = DIVERGÊNCIA.
 *
 *   sc_native_mass_diff --list
 *   sc_native_mass_diff --fn <addr hex> [--cases 2000] [--max-attempts 20000] [--timeout-s 2]
 *                       [--bin SimCitysub] [--fixups fixups.bin] [--start N]  → 1 linha JSON em stdout
 */
#include <signal.h>
#include <sys/mman.h>
#include <sys/wait.h>
#include <unistd.h>

#include <cerrno>
#include <cinttypes>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "sc_diff_fn.h"
#include "sc_recomp.h"

namespace {

enum RetKind : uint8_t { kRetVoid = 0, kRetRax = 1, kRetU8 = 2 };

struct NmdSpec {
    uint64_t addr;
    const char *name;
    const char *module;
    const char *cat;   /* folha sem CpuCtx / folha / com chamadas */
    const char *mut;   /* "" = função real; senão nome da mutação deliberada no lado B */
    ScFn a, b;
    const char *ints;  /* "p64,i32,…" (rdi, rsi, …) */
    const char *flts;  /* "f32,f64,…" (xmm0, xmm1, …) */
    uint8_t ret;
    uint8_t rdx;
    uint32_t objsize;
};

} // namespace

#include "specs.inc" /* gerado: extern "C" A_/B_/Mx_ + static const NmdSpec kSpecs[] */

namespace {

/* ---- memória compartilhada pai/filho ------------------------------------------------------------- */
enum CaseStatus : uint8_t { kNotRun = 0, kEqual, kDiverge, kFaultBoth, kFaultOnlyA, kFaultOnlyB };
constexpr uint32_t kMaxAttempts = 60000;
struct Shm {
    volatile uint32_t phase;     /* 0 harness, 1 lado A, 2 lado B */
    volatile int32_t cur_case;
    volatile uint32_t cur_mx;
    volatile uint32_t fault_sig; /* sinal que matou o filho (SIGALRM = tempo) */
    volatile uint32_t valid;     /* casos válidos (A e B sem falha, os 2 MXCSR) */
    volatile uint32_t next;      /* próximo caso a tentar */
    uint8_t status[kMaxAttempts];
    /* agregados de ScDiffReport (só casos válidos) */
    uint64_t strict_cases, leak_cases; /* casos válidos com controle A×A limpo / sujo (vazamento de ponteiro) */
    uint64_t cases_run, divergences, ret_mm, graph_mm, call_mm, abi_mm, heap_mm, image_mm, alloc_mm, det_fail, det_checked,
        nodes, pointers, calls, pages_dirty, alloc_events, input_mm;
    int64_t first_div_case;
    uint32_t first_div_mx;
    uint64_t fault_both, fault_only_a, fault_only_b, timeouts, forks;
    char fault_diag[1024];
    char diags[8192];
    /* saída de um par (escrita pelo neto que roda sc_diff_run_case) */
    struct Pair {
        uint32_t ok;
        uint64_t cnt[16];
        uint32_t ndiag;
        char diag[16384]; /* diagnósticos separados por \x1e */
    } pair;
};
Shm *g_shm = nullptr;
const NmdSpec *g_spec = nullptr;
bool g_probe_b = false; /* filho de prova B×B */

void wrap_a(CpuCtx *c) {
    g_shm->phase = g_probe_b ? 2 : 1;
    (g_probe_b ? g_spec->b : g_spec->a)(c);
    g_shm->phase = 0;
}
void wrap_a_side1(CpuCtx *c) { /* controle: A no lado 1 (arena B) */
    g_shm->phase = 3;
    g_spec->a(c);
    g_shm->phase = 0;
}
void wrap_b(CpuCtx *c) {
    g_shm->phase = 2;
    g_spec->b(c);
    g_shm->phase = 0;
}

extern "C" void nmd_fault(int sig, siginfo_t *, void *) {
    if (g_shm) g_shm->fault_sig = uint32_t(sig);
    _exit(77);
}
void install_fault_handlers() {
    for (int s : {SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT, SIGTRAP, SIGALRM}) {
        struct sigaction sa;
        std::memset(&sa, 0, sizeof sa);
        sa.sa_sigaction = nmd_fault;
        sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
        sigemptyset(&sa.sa_mask);
        sigaction(s, &sa, nullptr);
    }
    static std::vector<char> alt(1 << 16);
    stack_t ss{};
    ss.ss_sp = alt.data();
    ss.ss_size = alt.size();
    sigaltstack(&ss, nullptr);
}

/* ---- spies (vtable mock) ------------------------------------------------------------------------- */
constexpr uint32_t kVSlots = 48;
uint64_t g_vspy[kVSlots];
void install_spies(ScDiffEnv &env) {
    ScCallRecorder &rec = env.recorder();
    for (uint32_t k = 0; k < kVSlots; ++k) {
        ScSpyDesc d;
        d.name = "vslot" + std::to_string(k);
        d.gpr_args = 1; /* this (ponteiro: bijeção); demais args variam por assinatura desconhecida */
        d.ret = [k](const ScSpyCall &c) { return uint64_t((c.seq * 7 + k) % 5 == 0 ? 0 : (c.seq + k) % 4); };
        std::string err;
        g_vspy[k] = rec.add_spy(d, &err);
        if (!g_vspy[k]) {
            std::fprintf(stderr, "add_spy: %s\n", err.c_str());
            std::exit(2);
        }
    }
}

/* ---- gerador ------------------------------------------------------------------------------------- */
constexpr ScTypeDesc kObjT{"obj", nullptr, 0, true};
constexpr ScTypeDesc kVtblT{"vtable(mock)", nullptr, 0, true};

uint32_t f32_bits(float f) {
    uint32_t u;
    std::memcpy(&u, &f, 4);
    return u;
}
uint64_t f64_bits(double d) {
    uint64_t u;
    std::memcpy(&u, &d, 8);
    return u;
}
uint32_t gen_f32(ScDiffRng &r) {
    switch (r.below(20)) {
    case 0: return 0;
    case 1: return 0x80000000u;
    case 2: return f32_bits(1.0f);
    case 3: return f32_bits(-1.0f);
    case 4: return 0x7FC00000u;                /* qNaN */
    case 5: return 0x7FA00001u;                /* sNaN */
    case 6: return 0x7F800000u;                /* +Inf */
    case 7: return 0xFF800000u;                /* -Inf */
    case 8: return 0x00000001u;                /* menor subnormal */
    case 9: return 0x807FFFFFu;                /* maior subnormal negativo */
    case 10: return 0x7F7FFFFFu;               /* FLT_MAX */
    case 11: return r.u32();                   /* bits aleatórios */
    case 12: return f32_bits(0.5f);
    default: return f32_bits(float(int32_t(r.u32() % 2000001) - 1000000) / 997.0f);
    }
}
uint64_t gen_f64(ScDiffRng &r) {
    switch (r.below(20)) {
    case 0: return 0;
    case 1: return 0x8000000000000000ull;
    case 2: return f64_bits(1.0);
    case 3: return f64_bits(-1.0);
    case 4: return 0x7FF8000000000000ull;
    case 5: return 0x7FF4000000000001ull;
    case 6: return 0x7FF0000000000000ull;
    case 7: return 0xFFF0000000000000ull;
    case 8: return 1;
    case 9: return 0x800FFFFFFFFFFFFFull;
    case 10: return 0x7FEFFFFFFFFFFFFFull;
    case 11: return r.u64();
    default: return f64_bits(double(int64_t(r.u64() % 20000001) - 10000000) / 9973.0);
    }
}
uint64_t gen_int(ScDiffRng &r, unsigned bits, bool edge, uint32_t idx) {
    const uint64_t mask = bits >= 64 ? ~0ull : ((1ull << bits) - 1);
    static const uint64_t kEdges[] = {0, 1, ~0ull, 2, 0x7F, 0x80, 0xFF, 0x7FFF, 0x8000, 0xFFFF, 0x7FFFFFFF, 0x80000000ull,
                                      0xFFFFFFFFull, 0x7FFFFFFFFFFFFFFFull, 0x8000000000000000ull, 3, 4, 7, 8, 16};
    constexpr uint32_t kN = sizeof kEdges / sizeof kEdges[0];
    if (edge) return kEdges[(idx + r.below(kN)) % kN] & mask;
    switch (r.below(10)) {
    case 0: case 1: case 2: case 3: return r.below(16) & mask;
    case 4: case 5: return kEdges[r.below(kN)] & mask;
    case 6: return (uint64_t(int64_t(-1) - int64_t(r.below(8)))) & mask;
    default: return r.u64() & mask;
    }
}

struct CaseGen {
    std::vector<unsigned> ints_bits;
    std::vector<bool> ints_ptr;
    std::vector<unsigned> flts_bits;
    uint32_t objsize = 0x400;
};
CaseGen g_gen;

void parse_kinds(const NmdSpec &s) {
    g_gen = CaseGen{};
    g_gen.objsize = s.objsize;
    auto each = [](const char *list, auto fn) {
        std::string cur;
        for (const char *p = list;; ++p) {
            if (*p == ',' || *p == 0) {
                if (!cur.empty() && cur != "-") fn(cur);
                cur.clear();
                if (!*p) break;
            } else {
                cur.push_back(*p);
            }
        }
    };
    each(s.ints, [](const std::string &k) {
        g_gen.ints_ptr.push_back(k[0] == 'p');
        g_gen.ints_bits.push_back(unsigned(std::atoi(k.c_str() + 1)));
    });
    each(s.flts, [](const std::string &k) { g_gen.flts_bits.push_back(unsigned(std::atoi(k.c_str() + 1))); });
}

/* Mesma sequência de PRNG e de alocações nos dois lados → mesmo grafo lógico. */
void build_case(ScDiffBuilder &b) {
    ScDiffRng &r = b.rng();
    const uint32_t mode = b.edge() ? 0 : 1 + r.below(3); /* 0 zeros, 1 inteiros pequenos, 2/3 misto */
    /* vtable mock */
    const uint64_t vt = b.alloc(8ull * (kVSlots + 2), 16, &kVtblT);
    b.put<uint64_t>(vt, 0);
    b.put<uint64_t>(vt + 8, 0);
    for (uint32_t k = 0; k < kVSlots; ++k) b.put<uint64_t>(vt + 16 + 8ull * k, g_vspy[k]);
    /* pool */
    const uint32_t npool = 6 + r.below(7);
    const uint64_t osz = g_gen.objsize;
    std::vector<uint64_t> pool(npool);
    for (uint32_t i = 0; i < npool; ++i) pool[i] = b.alloc(osz, 16, &kObjT);
    for (uint32_t i = 0; i < npool; ++i) {
        const uint64_t o = pool[i];
        for (uint64_t w = 0; w < osz; w += 8) {
            uint64_t v = 0;
            if (mode == 0) {
                v = 0;
            } else {
                const uint32_t k = r.below(100);
                if (mode == 1) {
                    v = k < 70 ? r.below(6) : (k < 85 ? uint64_t(r.below(4)) << 32 | r.below(4) : 0);
                } else if (k < 30) {
                    v = pool[r.below(npool)] + (r.pct(85) ? 0 : 8ull * r.below(8));
                } else if (k < 60) {
                    v = uint64_t(r.below(5)) | uint64_t(r.below(5)) << 32;
                } else if (k < 75) {
                    v = uint64_t(f32_bits(float(r.range(-64, 64)) / 8.0f)) | uint64_t(f32_bits(float(r.range(-64, 64)) / 4.0f)) << 32;
                } else if (k < 90) {
                    v = 0;
                } else {
                    v = r.u64();
                }
            }
            b.put<uint64_t>(o + w, v);
        }
        if (r.pct(mode == 0 ? 100 : 60)) b.put<uint64_t>(o, vt + 16); /* vptr */
    }
    /* argumentos inteiros */
    for (unsigned i = 0; i < g_gen.ints_bits.size() && i < 6; ++i) {
        if (g_gen.ints_ptr[i]) {
            const uint32_t k = r.below(100);
            const uint64_t p = (!b.edge() && k < 4) ? 0 : pool[r.below(npool)];
            b.arg64(i, p);
        } else {
            const unsigned bits = g_gen.ints_bits[i];
            const uint64_t v = gen_int(r, bits, b.edge(), b.case_index() + i);
            if (bits <= 32) b.arg32(i, uint32_t(v));
            else b.arg64(i, v);
        }
    }
    /* floats */
    for (unsigned i = 0; i < g_gen.flts_bits.size() && i < 8; ++i) {
        if (g_gen.flts_bits[i] == 32) b.argf32(i, gen_f32(r));
        else b.argf64(i, gen_f64(r));
    }
}

ScDiffCase make_case(const NmdSpec &s, bool probe_b) {
    ScDiffCase c;
    c.name = s.name;
    c.recomp_fn = wrap_a;
    c.migrated_fn = probe_b ? wrap_a : wrap_b;
    c.build = build_case;
    c.int_args = uint32_t(g_gen.ints_bits.size() > 6 ? 6 : g_gen.ints_bits.size());
    for (unsigned i = 0; i < c.int_args; ++i) {
        const unsigned bits = g_gen.ints_bits[i];
        c.arg_mask[i] = bits >= 64 ? ~0ull : ((1ull << bits) - 1);
    }
    c.ret.rax = s.ret == kRetVoid ? ScRetKind::None : ScRetKind::Auto;
    c.ret.rax_mask = ~0ull; /* 64 bits: inclui os bits altos preservados do retorno estreito */
    c.ret.rdx_mask = s.rdx ? ~0ull : 0;
    c.ret.xmm = ScXmmPolicy::Strict;
    c.edge_cases = 64;
    c.seed = 0x2A0E5000ull ^ s.addr;
    c.max_diags = 64;
    c.determinism_checks = 16;
    return c;
}

void append_diags(const std::vector<std::string> &d, const char *prefix) {
    size_t len = std::strlen(g_shm->diags);
    for (const std::string &s : d) {
        const int n = std::snprintf(g_shm->diags + len, sizeof g_shm->diags - len, "%s%s%s", len ? " || " : "", prefix, s.c_str());
        if (n <= 0 || size_t(n) >= sizeof g_shm->diags - len) return;
        len += size_t(n);
    }
}

/* Filho: roda casos a partir de g_shm->next até `target` válidos ou `max_att` tentativas. */
/* fork + espera; devolve (sinal ou 0). */
int run_forked(const std::function<void()> &body);

struct PairRes {
    int sig = 0;        /* 0 = terminou; senão sinal (SIGALRM = tempo) */
    uint32_t phase = 0; /* lado que estava rodando quando falhou: 1 A@arenaA, 2 B@arenaB, 3 A@arenaB */
    bool ok = false;
    std::vector<uint64_t> cnt;
    std::vector<std::string> diags;
};
/* Roda 1 par (caso i, MXCSR mx) num neto: todo par parte do MESMO estado de processo. */
PairRes run_pair(const ScDiffCase &c, uint32_t i, uint32_t mx, uint32_t timeout_s, bool probe_b) {
    PairRes r;
    g_shm->forks += 1;
    g_shm->phase = 0;
    r.sig = run_forked([&] {
        g_probe_b = probe_b;
        alarm(timeout_s);
        std::vector<std::string> d;
        ScDiffReport rep;
        const bool ok = sc_diff_run_case(c, i, mx, &d, &rep);
        alarm(0);
        auto &P = g_shm->pair;
        P.ok = ok;
        const uint64_t v[16] = {rep.divergences, rep.input_mismatches, rep.abi_violations, rep.ret_mismatches, rep.graph_mismatches,
                                rep.call_mismatches, rep.heap_violations, rep.image_mismatches, rep.alloc_mismatches,
                                rep.image_pages_dirty, rep.alloc_events, rep.determinism_failures, rep.determinism_checked,
                                rep.nodes_compared, rep.pointers_compared, rep.calls_compared};
        std::memcpy(P.cnt, v, sizeof v);
        size_t len = 0;
        P.ndiag = 0;
        for (const std::string &x : d) {
            if (len + x.size() + 2 >= sizeof P.diag) break;
            std::memcpy(P.diag + len, x.data(), x.size());
            len += x.size();
            P.diag[len++] = '\x1e';
            ++P.ndiag;
        }
        P.diag[len] = 0;
        _exit(0);
    });
    r.phase = g_shm->phase;
    if (r.sig) return r;
    const auto &P = g_shm->pair;
    r.ok = P.ok;
    r.cnt.assign(P.cnt, P.cnt + 12); /* contadores de veredito (sem os de volume) */
    std::string cur;
    for (const char *q = P.diag; *q; ++q) {
        if (*q == '\x1e') r.diags.push_back(cur), cur.clear();
        else cur.push_back(*q);
    }
    /* volume (só do par de teste interessa; o chamador decide) */
    r.cnt.push_back(P.cnt[12]);
    r.cnt.push_back(P.cnt[13]);
    r.cnt.push_back(P.cnt[14]);
    r.cnt.push_back(P.cnt[15]);
    return r;
}

void add_fault_diag(const std::string &m) {
    const size_t len = std::strlen(g_shm->fault_diag);
    if (len + m.size() + 1 < sizeof g_shm->fault_diag) std::memcpy(g_shm->fault_diag + len, m.c_str(), m.size() + 1);
}

/* Filho: roda casos a partir de g_shm->next até `target` válidos ou `max_att` tentativas. */
[[noreturn]] void child_run(const NmdSpec &s, uint32_t target, uint32_t max_att, uint32_t timeout_s) {
    const ScDiffCase c = make_case(s, false); /* teste: A (arena A) × B (arena B) */
    ScDiffCase ctl = make_case(s, false);     /* controle: A (arena A) × A (arena B) */
    ctl.migrated_fn = wrap_a_side1;
    const ScDiffCase bb = make_case(s, true); /* prova B×B (falha de A) */
    static const uint32_t kMx[2] = {0x1F80, 0x9F80};
    for (uint32_t i = g_shm->next; i < max_att && g_shm->valid < target; ++i) {
        g_shm->next = i;
        g_shm->cur_case = int32_t(i);
        bool eq = true, leak = false;
        CaseStatus fault = kNotRun;
        std::vector<std::string> diags;
        uint64_t vol[4] = {0, 0, 0, 0};
        uint64_t agg[12] = {0};
        for (uint32_t m = 0; m < 2 && fault == kNotRun; ++m) {
            g_shm->cur_mx = kMx[m];
            PairRes rc = run_pair(ctl, i, kMx[m], timeout_s, false);
            if (rc.sig == SIGALRM) { /* estouro de tempo sob carga ≠ falha: refaz com 10× o prazo antes de classificar */
                g_shm->timeouts += 1;
                rc = run_pair(ctl, i, kMx[m], timeout_s * 10, false);
            }
            if (rc.sig) { /* A falhou (arena A ou B) com estas entradas: B sozinho também falha? */
                if (rc.sig == SIGALRM) g_shm->timeouts += 1;
                const PairRes rb = run_pair(bb, i, kMx[m], timeout_s * 10, true);
                if (rb.sig) {
                    fault = kFaultBoth;
                } else {
                    fault = kFaultOnlyA;
                    add_fault_diag("caso " + std::to_string(i) + ": só A falhou (sinal " + std::to_string(rc.sig) + ", fase " +
                                   std::to_string(rc.phase) + "); ");
                }
                break;
            }
            PairRes rt = run_pair(c, i, kMx[m], timeout_s, false);
            if (rt.sig == SIGALRM) {
                g_shm->timeouts += 1;
                rt = run_pair(c, i, kMx[m], timeout_s * 10, false);
            }
            if (rt.sig) {
                if (rt.sig == SIGALRM) g_shm->timeouts += 1;
                fault = rt.phase == 2 ? kFaultOnlyB : kFaultOnlyA; /* fase 1 aqui = A não determinístico */
                add_fault_diag("caso " + std::to_string(i) + ": " + (rt.phase == 2 ? "só B" : "A (não determinístico)") +
                               " falhou (sinal " + std::to_string(rt.sig) + ", mxcsr " + std::to_string(kMx[m]) + "); ");
                break;
            }
            if (!rc.ok) leak = true;
            for (int k = 0; k < 12; ++k) agg[k] += rt.cnt[size_t(k)];
            agg[11] += rc.cnt[11]; /* falhas de determinismo do controle também contam */
            for (int k = 0; k < 4; ++k) vol[k] += rt.cnt[size_t(12 + k)];
            const bool same = rt.ok == rc.ok && rt.diags == rc.diags &&
                              std::equal(rt.cnt.begin(), rt.cnt.begin() + 12, rc.cnt.begin());
            if (!same) {
                eq = false;
                if (g_shm->first_div_case < 0) {
                    g_shm->first_div_case = i;
                    g_shm->first_div_mx = kMx[m];
                }
                if (diags.size() < 6) {
                    char hdr[96];
                    std::snprintf(hdr, sizeof hdr, "teste(ok=%d,%zu diags) vs controle(ok=%d,%zu diags)", int(rt.ok), rt.diags.size(),
                                  int(rc.ok), rc.diags.size());
                    diags.push_back(hdr);
                    for (size_t k = 0; k < rt.diags.size() && k < 3; ++k)
                        if (k >= rc.diags.size() || rt.diags[k] != rc.diags[k])
                            diags.push_back("T: " + rt.diags[k] + (k < rc.diags.size() ? " | C: " + rc.diags[k] : ""));
                }
            }
        }
        if (fault != kNotRun) {
            g_shm->status[i] = uint8_t(fault);
            if (fault == kFaultBoth) g_shm->fault_both += 1;
            else if (fault == kFaultOnlyA) g_shm->fault_only_a += 1;
            else g_shm->fault_only_b += 1;
            g_shm->next = i + 1;
            continue;
        }
        g_shm->status[i] = eq ? kEqual : kDiverge;
        g_shm->valid = g_shm->valid + 1;
        (leak ? g_shm->leak_cases : g_shm->strict_cases) += 1;
        g_shm->cases_run += 2; /* 1 execução pareada A×B por MXCSR (+ 1 controle A×A) */
        g_shm->divergences += eq ? 0 : 1;
        g_shm->input_mm += agg[1];
        g_shm->abi_mm += agg[2];
        g_shm->ret_mm += agg[3];
        g_shm->graph_mm += agg[4];
        g_shm->call_mm += agg[5];
        g_shm->heap_mm += agg[6];
        g_shm->image_mm += agg[7];
        g_shm->alloc_mm += agg[8];
        g_shm->pages_dirty += agg[9];
        g_shm->alloc_events += agg[10];
        g_shm->det_fail += agg[11];
        g_shm->det_checked += vol[0];
        g_shm->nodes += vol[1];
        g_shm->pointers += vol[2];
        g_shm->calls += vol[3];
        if (!eq && std::strlen(g_shm->diags) < 2000) {
            char pfx[64];
            std::snprintf(pfx, sizeof pfx, "caso %u: ", i);
            append_diags(diags, pfx);
        }
        g_shm->next = i + 1;
    }
    std::fflush(stdout);
    _exit(0);
}

/* fork + espera; devolve (sinal ou 0). */
int run_forked(const std::function<void()> &body) {
    g_shm->fault_sig = 0;
    std::fflush(stdout);
    std::fflush(stderr);
    const pid_t pid = fork();
    if (pid < 0) {
        std::perror("fork");
        std::exit(2);
    }
    if (pid == 0) {
        body();
        _exit(0);
    }
    int st = 0;
    while (waitpid(pid, &st, 0) < 0 && errno == EINTR) {
    }
    if (WIFEXITED(st) && WEXITSTATUS(st) == 0) return 0;
    if (WIFEXITED(st) && WEXITSTATUS(st) == 77) return int(g_shm->fault_sig ? g_shm->fault_sig : 1);
    if (WIFSIGNALED(st)) return WTERMSIG(st);
    return 1000 + (WIFEXITED(st) ? WEXITSTATUS(st) : 0);
}

std::string jesc(const char *s) {
    std::string o;
    for (; *s; ++s) {
        const unsigned char ch = static_cast<unsigned char>(*s);
        if (ch == '"' || ch == '\\') o += '\\', o += char(ch);
        else if (ch < 0x20) o += ' ';
        else o += char(ch);
    }
    return o;
}

} // namespace

int main(int argc, char **argv) {
    std::string bin = "/Applications/SimCity.app/Contents/MacOS/SimCitysub", fixups = "out/phase1/fixups.bin", want;
    uint32_t cases = 2000, max_att = 20000, timeout_s = 2, start = 0;
    std::string dbg_pair;
    bool list = false;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto val = [&]() -> std::string { return i + 1 < argc ? argv[++i] : std::string(); };
        if (a == "--list") list = true;
        else if (a == "--fn") want = val();
        else if (a == "--cases") cases = uint32_t(std::strtoul(val().c_str(), nullptr, 0));
        else if (a == "--max-attempts") max_att = uint32_t(std::strtoul(val().c_str(), nullptr, 0));
        else if (a == "--dbg-pair") dbg_pair = val(); /* depuração: "AB", "BA", "AA", "BB" num caso, sem fork */
        else if (a == "--start") start = uint32_t(std::strtoul(val().c_str(), nullptr, 0)); /* depuração: 1º caso */
        else if (a == "--timeout-s") timeout_s = uint32_t(std::strtoul(val().c_str(), nullptr, 0));
        else if (a == "--bin") bin = val();
        else if (a == "--fixups") fixups = val();
        else {
            std::fprintf(stderr, "argumento desconhecido: %s\n", a.c_str());
            return 2;
        }
    }
    constexpr size_t kN = sizeof kSpecs / sizeof kSpecs[0];
    if (list) {
        for (size_t i = 0; i < kN; ++i)
            std::printf("%s%" PRIx64 "\t%s\t%s\t%s\n", kSpecs[i].mut[0] ? kSpecs[i].mut : "", kSpecs[i].addr, kSpecs[i].module,
                        kSpecs[i].cat, kSpecs[i].name);
        return 0;
    }
    if (max_att > kMaxAttempts) max_att = kMaxAttempts;
    const NmdSpec *spec = nullptr;
    for (size_t i = 0; i < kN; ++i) {
        char key[96];
        std::snprintf(key, sizeof key, "%s%" PRIx64, kSpecs[i].mut, kSpecs[i].addr);
        if (want == key) spec = &kSpecs[i];
    }
    if (!spec) {
        std::fprintf(stderr, "--fn %s: sem spec (use --list)\n", want.c_str());
        return 2;
    }
    g_spec = spec;
    parse_kinds(*spec);

    void *m = mmap(nullptr, sizeof(Shm), PROT_READ | PROT_WRITE, MAP_SHARED | MAP_ANON, -1, 0);
    if (m == MAP_FAILED) return 2;
    g_shm = static_cast<Shm *>(m);
    std::memset(g_shm, 0, sizeof(Shm));
    g_shm->first_div_case = -1;
    g_shm->next = start;
    install_fault_handlers(); /* antes do ScDiffEnv: o vigia H1 encadeia SEGV/BUS para cá */

    /* dispatch D4: a tabela direta inteira da libsc_recomp_game.a oficial (mesmos chamados nos dois lados) */
    std::vector<ScLiftedFnEntry> lifted;
    lifted.reserve(130000);
    for (uint64_t i = 0; i < g_sc_text_table_len; ++i)
        if (g_sc_text_table[i]) lifted.push_back({0x1bd0ull + 16 * i, g_sc_text_table[i], ""});
    ScDiffEnvOptions o;
    o.binary_path = bin.c_str();
    o.fixups_path = fixups.c_str();
    o.lifted = lifted.data();
    o.lifted_count = uint32_t(lifted.size());
    std::string err;
    auto env = ScDiffEnv::create(o, &err);
    if (!env) {
        std::fprintf(stderr, "ScDiffEnv: %s\n", err.c_str());
        return 2;
    }
    install_spies(*env);

    if (dbg_pair.size() == 2) { /* depuração: lado 0 = dbg_pair[0] (arena A), lado 1 = dbg_pair[1] (arena B) */
        static char x0, x1;
        x0 = dbg_pair[0];
        x1 = dbg_pair[1];
        ScDiffCase c = make_case(*spec, false);
        c.recomp_fn = [](CpuCtx *ctx) { g_shm->phase = 1; (x0 == 'B' ? g_spec->b : g_spec->a)(ctx); g_shm->phase = 0; };
        c.migrated_fn = [](CpuCtx *ctx) { g_shm->phase = 2; (x1 == 'B' ? g_spec->b : g_spec->a)(ctx); g_shm->phase = 0; };
        for (uint32_t mx : {0x1F80u, 0x9F80u}) {
            const int sig = run_forked([&] {
                std::vector<std::string> d;
                const bool ok = sc_diff_run_case(c, start, mx, &d, nullptr);
                std::printf("%s caso %u mxcsr 0x%04X: %s\n", dbg_pair.c_str(), start, mx, ok ? "IGUAL" : "DIVERGE");
                for (const std::string &l : d) std::printf("  %s\n", l.c_str());
                std::fflush(stdout);
                _exit(0);
            });
            if (sig) std::printf("%s caso %u mxcsr 0x%04X: FALHA sinal %d no lado %u\n", dbg_pair.c_str(), start, mx, sig, g_shm->phase == 2 ? 1u : 0u);
        }
        return 0;
    }

    /* O filho trata falhas de A/B por par (netos). Ele só morre por erro do próprio harness: conta como
     * erro (pass=false) e recomeça no caso seguinte. */
    uint64_t harness_errors = 0;
    while (g_shm->valid < cases && g_shm->next < max_att) {
        g_shm->forks += 1;
        const int sig = run_forked([&] { child_run(*spec, cases, max_att, timeout_s); });
        if (sig == 0) break;
        ++harness_errors;
        add_fault_diag("caso " + std::to_string(g_shm->cur_case) + ": filho do harness morreu (sinal " + std::to_string(sig) + "); ");
        g_shm->next = uint32_t(g_shm->cur_case) + 1;
    }
    const uint64_t fault_both = g_shm->fault_both, fault_only_a = g_shm->fault_only_a, fault_only_b = g_shm->fault_only_b,
                   timeouts = g_shm->timeouts, forks = g_shm->forks;
    const std::string fault_diag = g_shm->fault_diag;
    const uint64_t divergent = g_shm->divergences + fault_only_a + fault_only_b;
    const bool pass = divergent == 0 && harness_errors == 0 && g_shm->valid >= cases && g_shm->det_fail == 0;
    std::printf("{\"addr\":\"0x%" PRIx64 "\",\"mut\":\"%s\",\"name\":\"%s\",\"module\":\"%s\",\"cat\":\"%s\",\"ints\":\"%s\",\"flts\":\"%s\","
                "\"ret\":%u,\"rdx\":%u,\"pass\":%s,\"valid_cases\":%u,\"strict_cases\":%" PRIu64 ",\"leak_cases\":%" PRIu64 ",\"attempts\":%u,\"executions\":%" PRIu64 ",\"divergent_cases\":%" PRIu64
                ",\"value_divergences\":%" PRIu64 ",\"fault_both\":%" PRIu64 ",\"fault_only_a\":%" PRIu64 ",\"fault_only_b\":%" PRIu64
                ",\"timeouts\":%" PRIu64 ",\"harness_errors\":%" PRIu64 ",\"forks\":%" PRIu64 ",\"ret_mm\":%" PRIu64 ",\"graph_mm\":%" PRIu64 ",\"call_mm\":%" PRIu64
                ",\"abi_mm\":%" PRIu64 ",\"heap_mm\":%" PRIu64 ",\"image_mm\":%" PRIu64 ",\"alloc_mm\":%" PRIu64 ",\"input_mm\":%" PRIu64
                ",\"det_checked\":%" PRIu64 ",\"det_fail\":%" PRIu64 ",\"nodes\":%" PRIu64 ",\"pointers\":%" PRIu64 ",\"calls\":%" PRIu64
                ",\"pages_dirty\":%" PRIu64 ",\"alloc_events\":%" PRIu64 ",\"first_div_case\":%" PRId64 ",\"first_div_mxcsr\":\"0x%04X\","
                "\"diags\":\"%s%s\"}\n",
                spec->addr, spec->mut, jesc(spec->name).c_str(), spec->module, spec->cat, spec->ints, spec->flts, spec->ret, spec->rdx,
                pass ? "true" : "false", g_shm->valid, g_shm->strict_cases, g_shm->leak_cases, g_shm->next, g_shm->cases_run, divergent, g_shm->divergences, fault_both,
                fault_only_a, fault_only_b, timeouts, harness_errors, forks, g_shm->ret_mm, g_shm->graph_mm, g_shm->call_mm, g_shm->abi_mm, g_shm->heap_mm,
                g_shm->image_mm, g_shm->alloc_mm, g_shm->input_mm, g_shm->det_checked, g_shm->det_fail, g_shm->nodes, g_shm->pointers,
                g_shm->calls, g_shm->pages_dirty, g_shm->alloc_events, g_shm->first_div_case, g_shm->first_div_mx,
                jesc(fault_diag.c_str()).c_str(), jesc(g_shm->diags).c_str());
    std::fflush(stdout);
    _exit(pass ? 0 : 1);
}
