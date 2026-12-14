// test_diff_fn — testes do harness diferencial por função da Fase 5 (sc_diff_fn).
//
//   test_diff_fn [SimCitysub] [fixups.bin]
//
// 1. Grafo de objetos com arenas em bases diferentes (A 0x8100000000, B 0x8300000000, layout relativo
//    também diferente): lista encadeada com ciclo + ponteiros compartilhados + vptrs da imagem +
//    ponteiro interior + vetor begin/end (um-além-do-fim) → isomorfo; mutação de 1 byte num nó
//    profundo, quebra de aliasing, vptr trocado e nulo-vs-ciclo → divergência com o caminho exato.
// 2. Funções REAIS levantadas (src/recomp) vs C++20 limpo, 10.000 casos × MXCSR {0x1F80, 0x9F80}:
//    GB::RegionIsValid e EA::StdC::FNV1_String8 → 0 divergências; mutações (1 bit no retorno, limite
//    off-by-one, 1 bit num span, escrita fora do objeto, extensão de sinal) → acusadas na hora.
// 3. Método real com chamadas virtuais: GB::cEcoGameEffect::SetIntParams levantado vs C++ migrado,
//    `this+0x60` → mock de GB::cEcoGame cuja vtable (na arena) tem spies nos slots 30/31/34
//    (CreateUnit/DestroyUnit/RefFromUnitSlot) → 10.000 × 2 sem divergência; ordem trocada, argumento
//    errado, ponteiro interior errado, estado esquecido e slot errado → acusados.
// 4. Heap por lado: função estilo-levantada que chama o import _malloc pelo dispatch (D4) vs C++
//    migrado; os blocos novos nascem em arenas diferentes e são casados pela bijeção (retorno
//    ponteiro + lista) → 0 divergências; tamanho/estado errados → acusados.
// 5. Fortaleza (auditoria adversária P0-3/P1-6): H1 (__DATA vigiado por página, restaurado entre A e B,
//    ponteiros para a arena guardados em global casados pela bijeção), H2 (sequência malloc/free +
//    saldo de blocos vivos) e política xmm obrigatória. Positivos com 0 divergências e 3 mutações
//    DETECTADAS: (a) escrita silenciosa num global de __bss, (b) alocação extra/vazamento de heap,
//    (c) 1 ulp em xmm0 — cada uma também rodada com a checagem desligada para provar que o furo era real.
#include "sc_diff_fn.h"

#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <string>
#include <utility>
#include <vector>

#ifndef SC_TEST_BINARY_PATH
#define SC_TEST_BINARY_PATH "/Applications/SimCity.app/Contents/MacOS/SimCitysub"
#endif
#ifndef SC_TEST_FIXUPS_PATH
#define SC_TEST_FIXUPS_PATH "out/phase1/fixups.bin"
#endif

extern "C" const ScLiftedFnEntry sc_diff_fn_lifted_fns[];
extern "C" const uint32_t sc_diff_fn_lifted_fns_count;
extern "C" void sc_fn_100396230(CpuCtx *ctx); /* GB::RegionIsValid */
extern "C" void sc_fn_1001b5990(CpuCtx *ctx); /* EA::StdC::FNV1_String8 */
extern "C" void sc_fn_100920440(CpuCtx *ctx); /* GB::cEcoGameEffect::SetIntParams */

namespace {

int g_checks = 0, g_failures = 0;
#define CHECK(c)                                                                                                       \
    do {                                                                                                               \
        ++g_checks;                                                                                                    \
        if (!(c)) {                                                                                                    \
            ++g_failures;                                                                                              \
            std::fprintf(stderr, "FALHOU %s:%d: %s\n", __FILE__, __LINE__, #c);                                        \
        }                                                                                                              \
    } while (0)

bool contains(const std::vector<std::string> &v, const std::string &needle) {
    for (const std::string &s : v)
        if (s.find(needle) != std::string::npos) return true;
    return false;
}
void dump(const char *title, const std::vector<std::string> &v, size_t max = 3) {
    for (size_t i = 0; i < v.size() && i < max; ++i) std::printf("    %s: %s\n", title, v[i].c_str());
}

using scdiff::load;
using scdiff::store;

/* vptrs reais da imagem (vtable + 0x10) */
constexpr uint64_t kEcoGameVptrGuest = 0x100f625f0ull + 0x10;   /* __ZTVN2GB8cEcoGameE */
constexpr uint64_t kEcoEffectVptrGuest = 0x100f7db58ull + 0x10; /* __ZTVN2GB14cEcoGameEffectE */

/* =================================================================================================
 * Teste 1 — grafo de objetos
 * ================================================================================================= */

constexpr uint32_t kNodePtrs[] = {0x00, 0x08, 0x10};
constexpr ScTypeDesc kNodeT{"Node", kNodePtrs, 3, false};
constexpr ScTypeDesc kSharedT{"Shared", nullptr, 0, true}; /* conservador: acha vptr/back/interior sozinho */
constexpr ScTypeDesc kBlobT{"Blob", nullptr, 0, false};
constexpr uint32_t kVecPtrs[] = {0x00, 0x08, 0x10};
constexpr ScTypeDesc kVecT{"Vec", kVecPtrs, 3, false};
constexpr ScTypeDesc kArrT{"Arr", nullptr, 0, false};
constexpr ScTypeDesc kPadT{"Pad", nullptr, 0, false};

struct ListMut {
    int byte_node = -1;      /* B: nó cujo byte +0x2b é alterado */
    bool split_alias = false; /* B: nó 2 aponta para uma CÓPIA do Shared */
    bool wrong_vptr = false;  /* B: nó 1 com vptr de outra classe */
    bool null_next = false;   /* B: nó 5 com next nulo em vez do ciclo */
    bool vec_end = false;     /* B: end do vetor um elemento antes */
};

struct ListRoots {
    uint64_t head, vec;
};

ListRoots build_list(ScDiffEnv &env, int side, const ListMut &m) {
    ScDiffArena &a = env.arena(side);
    a.reset(0);
    const bool b = side == kScSideB;
    auto pad = [&](uint64_t n) {
        if (b) a.alloc(n, 16, &kPadT); /* B: layout relativo diferente (blocos inalcançáveis no meio) */
    };
    pad(0x30);
    uint64_t node[6];
    for (int i = 0; i < 6; ++i) {
        node[i] = a.alloc(0x40, 16, &kNodeT);
        pad(0x10 + 0x18 * uint64_t(i));
    }
    const uint64_t shared = a.alloc(0x30, 16, &kSharedT);
    pad(0x50);
    const uint64_t blob = a.alloc(0x20, 8, &kBlobT);
    const uint64_t arr = a.alloc(16, 4, &kArrT);
    pad(0x8);
    const uint64_t vec = a.alloc(24, 8, &kVecT);
    const uint64_t shared2 = m.split_alias && b ? a.alloc(0x30, 16, &kSharedT) : 0;

    for (int i = 0; i < 6; ++i) {
        const uint64_t n = node[i];
        store<uint64_t>(n + 0x00, env.img(m.wrong_vptr && b && i == 1 ? kEcoEffectVptrGuest : kEcoGameVptrGuest));
        store<uint64_t>(n + 0x08, i < 5 ? node[i + 1] : (m.null_next && b ? 0 : node[2])); /* ciclo 5 → 2 */
        store<uint64_t>(n + 0x10, (i % 2 == 0) ? shared : 0);
        store<uint64_t>(n + 0x18, 0x1000 + uint64_t(i));
        for (int k = 0; k < 0x20; ++k) store<uint8_t>(n + 0x20 + uint64_t(k), uint8_t(i * 37 + k * 7));
        if (b && i == m.byte_node) store<uint8_t>(n + 0x2b, uint8_t(load<uint8_t>(n + 0x2b) ^ 0x01));
    }
    for (uint64_t s : {shared, shared2}) {
        if (!s) continue;
        store<uint64_t>(s + 0x00, env.img(kEcoEffectVptrGuest));
        store<uint64_t>(s + 0x08, node[0]);  /* back pointer → ciclo */
        store<uint64_t>(s + 0x10, blob + 8); /* ponteiro interior */
        store<uint64_t>(s + 0x18, 0xA5A5A5A5ull);
        store<uint64_t>(s + 0x20, 0);
        store<uint64_t>(s + 0x28, 0x77);
    }
    if (shared2) store<uint64_t>(node[2] + 0x10, shared2);
    for (int k = 0; k < 0x20; ++k) store<uint8_t>(blob + uint64_t(k), uint8_t(0x40 + k));
    for (int k = 0; k < 4; ++k) store<uint32_t>(arr + 4ull * uint64_t(k), 0xC0DE0000u + uint32_t(k));
    store<uint64_t>(vec + 0x00, arr);
    store<uint64_t>(vec + 0x08, arr + (m.vec_end && b ? 12 : 16)); /* um-além-do-fim */
    store<uint64_t>(vec + 0x10, arr + 16);
    return {node[0], vec};
}

ScGraphDiff compare_lists(ScDiffEnv &env, const ListMut &m) {
    const ListRoots ra = build_list(env, kScSideA, m);
    const ListRoots rb = build_list(env, kScSideB, m);
    ScObjectGraph A, B;
    A.space = env.space(kScSideA);
    B.space = env.space(kScSideB);
    A.add_value("arg0", ra.head);
    A.add_value("arg1", ra.vec);
    B.add_value("arg0", rb.head);
    B.add_value("arg1", rb.vec);
    ScGraphDiff d;
    sc_diff_compare_graphs(A, B, &d);
    return d;
}

void test_graph(ScDiffEnv &env) {
    std::printf("[1] grafo de objetos: arena A 0x%" PRIx64 " vs arena B 0x%" PRIx64 "\n", env.arena(0).base(), env.arena(1).base());
    CHECK(env.arena(0).base() == kScDiffArenaA);
    CHECK(env.arena(1).base() == kScDiffArenaB);

    /* classificação */
    const ScGraphSpace sa = env.space(kScSideA);
    CHECK(sc_diff_classify(sa, 0).cls == ScPtrClass::Null);
    CHECK(sc_diff_classify(sa, env.img(kEcoGameVptrGuest)).cls == ScPtrClass::Image);
    CHECK(sc_diff_classify(sa, env.img(kEcoGameVptrGuest)).off == kEcoGameVptrGuest - 0x100000000ull);
    CHECK(sc_diff_classify(sa, env.stack().top() - 8).cls == ScPtrClass::Stack);
    CHECK(sc_diff_classify(sa, 0x1234).cls == ScPtrClass::Other);

    {
        const ListRoots ra = build_list(env, kScSideA, {});
        const ListRoots rb = build_list(env, kScSideB, {});
        CHECK(ra.head != rb.head);
        CHECK(ra.head - env.arena(0).base() != rb.head - env.arena(1).base()); /* layout relativo diferente */
        std::printf("    head A=0x%" PRIx64 " (arena+0x%" PRIx64 ")  head B=0x%" PRIx64 " (arena+0x%" PRIx64 ")\n", ra.head,
                    ra.head - env.arena(0).base(), rb.head, rb.head - env.arena(1).base());
    }
    {
        const ScGraphDiff d = compare_lists(env, {});
        std::printf("    isomorfo: equal=%d nós=%" PRIu64 " ponteiros=%" PRIu64 "\n", d.equal, d.nodes, d.pointers);
        dump("inesperado", d.diags);
        CHECK(d.equal);
        CHECK(d.nodes == 10); /* 6 nós + Shared + Blob + Vec + Arr (Pad inalcançável) */
    }
    {
        ListMut m;
        m.byte_node = 4;
        const ScGraphDiff d = compare_lists(env, m);
        dump("byte", d.diags, 1);
        CHECK(!d.equal);
        CHECK(contains(d.diags, "arg0(+0x8)->Node(+0x8)->Node(+0x8)->Node(+0x8)->Node+0x2b: byte mismatch 0x"));
    }
    {
        ListMut m;
        m.split_alias = true;
        const ScGraphDiff d = compare_lists(env, m);
        dump("alias", d.diags, 1);
        CHECK(!d.equal);
        CHECK(contains(d.diags, "aliasing mismatch (A: mesmo nó que arg0(+0x10)->Shared; B: nó distinto)"));
    }
    {
        ListMut m;
        m.wrong_vptr = true;
        const ScGraphDiff d = compare_lists(env, m);
        dump("vptr", d.diags, 1);
        CHECK(!d.equal);
        CHECK(contains(d.diags, "arg0(+0x8)->Node+0x0: imagem offset mismatch imagem+0xf62600 vs imagem+0xf7db68"));
    }
    {
        ListMut m;
        m.null_next = true;
        const ScGraphDiff d = compare_lists(env, m);
        dump("nulo", d.diags, 1);
        CHECK(!d.equal);
        CHECK(contains(d.diags, "+0x8: pointer class mismatch arena blk#"));
        CHECK(contains(d.diags, "vs null"));
    }
    {
        ListMut m;
        m.vec_end = true;
        const ScGraphDiff d = compare_lists(env, m);
        dump("vec.end", d.diags, 1);
        CHECK(!d.equal);
        CHECK(contains(d.diags, "arg1+0x8: interior offset mismatch"));
    }

    /* arena: red zones e snapshot/restore */
    {
        ScDiffArena &a = env.arena(kScSideA);
        a.reset(0);
        const uint64_t p = a.alloc(24, 8);
        const uint64_t q = a.alloc(8, 8);
        CHECK(a.check_red_zones().empty());
        CHECK(a.find_block(p + 24) == 0); /* um-além-do-fim pertence ao bloco p, não a q */
        CHECK(a.find_block(q) == 1);
        const ScDiffArena::Snapshot s = a.snapshot();
        store<uint8_t>(p + 24, 0x00); /* estouro de 1 byte */
        CHECK(!a.check_red_zones().empty());
        a.alloc(64);
        a.restore(s);
        CHECK(a.check_red_zones().empty());
        CHECK(a.block_count() == 2);
    }
}

/* =================================================================================================
 * Teste 2a — GB::RegionIsValid(const cEcoCellRegion&)  (eastl::vector de spans {y, x0, x1})
 * ================================================================================================= */

constexpr uint32_t kRegionPtrs[] = {0x00, 0x08, 0x10};
constexpr ScTypeDesc kRegionT{"cEcoCellRegion", kRegionPtrs, 3, false};
constexpr ScTypeDesc kSpansT{"spans", nullptr, 0, false};

struct Span {
    int32_t y, x0, x1;
};

/* Região: bem formada (spans em ordem, sem sobreposição) ou com defeitos plantados. */
uint64_t make_region(ScDiffBuilder &b, bool well_formed) {
    ScDiffRng &r = b.rng();
    const uint64_t reg = b.alloc(24, 8, &kRegionT);
    uint32_t n;
    std::vector<Span> sp;
    const uint32_t idx = b.case_index();
    if (b.edge()) {
        /* casos de borda determinísticos */
        switch (idx % 12) {
        case 0: break;
        case 1: sp = {{0, 0, 1}}; break;
        case 2: sp = {{0, 3, 3}}; break;                     /* x0 == x1 */
        case 3: sp = {{0, 0, 4}, {0, 4, 8}}; break;          /* encostados: x0 == prev.x1 → inválida */
        case 4: sp = {{0, 0, 4}, {0, 5, 8}}; break;          /* folga de 1 → válida */
        case 5: sp = {{1, 0, 4}, {0, 0, 4}}; break;          /* y decrescente */
        case 6: sp = {{0, 0, 4}, {1, -9, 2}, {1, 2, 3}}; break;
        case 7: sp = {{0, 5, 9}, {0, 1, 3}}; break;          /* mesma linha fora de ordem */
        case 8: sp = {{-5, -100, 100}}; break;
        case 9: sp = {{0, 0x7FFFFFFE, 0x7FFFFFFF}, {0, -0x7FFFFFFF - 1, 0}}; break;
        case 10: sp = {{2, 0, 1}, {2, 1, 2}}; break;
        default: sp = {{0, 0, 1}, {1, 0, 1}, {2, 0, 1}, {3, 0, 1}}; break;
        }
        n = static_cast<uint32_t>(sp.size());
    } else {
        n = r.pct(8) ? 0 : 1 + r.below(r.pct(70) ? 6 : 14);
        int32_t y = r.range(-6, 6);
        for (uint32_t i = 0; i < n; ++i) {
            int32_t x0 = r.range(-8, 16), x1 = x0 + r.range(1, 12);
            if (!well_formed && r.pct(12)) std::swap(x0, x1);
            if (!well_formed && r.pct(8)) x1 = x0;
            if (i && well_formed && sp.back().y == y && x0 <= sp.back().x1) {
                const int32_t w = x1 - x0;
                x0 = sp.back().x1 + (r.pct(15) ? 0 : 1 + r.range(0, 2)); /* 15%: encostado (inválido) */
                x1 = x0 + w;
            }
            sp.push_back({y, x0, x1});
            const uint32_t step = r.below(100);
            if (well_formed) y += step < 30 ? 0 : step < 85 ? 1 : 2;
            else y += step < 10 ? -1 : step < 35 ? 0 : 1;
        }
    }
    const uint64_t spans = b.alloc(12 * uint64_t(n ? n : 1), 4, &kSpansT);
    for (uint32_t i = 0; i < n; ++i) {
        b.put<int32_t>(spans + 12 * i + 0, sp[i].y);
        b.put<int32_t>(spans + 12 * i + 4, sp[i].x0);
        b.put<int32_t>(spans + 12 * i + 8, sp[i].x1);
    }
    const uint64_t beg = (n || r.pct(50)) ? spans : 0;
    b.put<uint64_t>(reg + 0, beg);
    b.put<uint64_t>(reg + 8, beg + 12 * uint64_t(n));
    b.put<uint64_t>(reg + 16, beg + 12 * uint64_t(n));
    return reg;
}

void build_region_is_valid(ScDiffBuilder &b) { b.arg64(0, make_region(b, b.rng().pct(50))); }

/* ---- C++20 migrado (limpo) ---- */
namespace migrated {

bool RegionIsValid(const Span *s, size_t n) {
    for (size_t i = 0; i < n; ++i) {
        if (s[i].x0 >= s[i].x1) return false;
        if (i == 0) continue;
        const Span &p = s[i - 1];
        if (s[i].y < p.y) return false;
        if (s[i].y == p.y && s[i].x0 <= p.x1) return false;
    }
    return true;
}

enum class RegionBug { None, TouchingAllowed, FlipSpanBit, WritePastRegion };
template <RegionBug Bug> void RegionIsValidWrapper(CpuCtx *c) {
    const uint64_t reg = c->rdi;
    const uint64_t beg = load<uint64_t>(reg), end = load<uint64_t>(reg + 8);
    const int64_t bytes = int64_t(end - beg);
    std::vector<Span> v(bytes > 0 ? size_t(bytes) / sizeof(Span) : 0);
    for (size_t i = 0; i < v.size(); ++i) v[i] = load<Span>(beg + 12 * i);
    bool ok;
    if constexpr (Bug == RegionBug::TouchingAllowed) {
        ok = true;
        for (size_t i = 0; i < v.size() && ok; ++i) {
            if (v[i].x0 >= v[i].x1) ok = false;
            else if (i && (v[i].y < v[i - 1].y || (v[i].y == v[i - 1].y && v[i].x0 < v[i - 1].x1))) ok = false; /* < em vez de <= */
        }
    } else {
        ok = RegionIsValid(v.data(), v.size());
    }
    if constexpr (Bug == RegionBug::FlipSpanBit)
        if (!v.empty()) store<int32_t>(beg + 8, v[0].x1 ^ 1);
    if constexpr (Bug == RegionBug::WritePastRegion) store<uint8_t>(reg + 24, 0);
    scdiff::ret(c, ok ? 1 : 0);
}

/* ---- EA::StdC::FNV1_String8(const char*, uint32_t, CharCase) ---- */
enum CharCase : uint32_t { kCharCaseAny = 0, kCharCaseLower = 1, kCharCaseUpper = 2 };
constexpr uint32_t kFnvPrime = 0x01000193u;
constexpr uint8_t ascii_lower(uint8_t c) { return (c >= 'A' && c <= 'Z') ? uint8_t(c + 32) : c; }
constexpr uint8_t ascii_upper(uint8_t c) { return (c >= 'a' && c <= 'z') ? uint8_t(c - 32) : c; }

template <bool ZeroExtendBug> uint32_t FNV1_String8(const uint8_t *s, uint32_t h, uint32_t cc) {
    /* EA mapeia por tabela e devolve `char` (com sinal): o XOR usa o valor estendido com sinal. */
    auto widen = [](uint8_t c) -> uint32_t {
        if constexpr (ZeroExtendBug) return c;
        else return static_cast<uint32_t>(static_cast<int32_t>(static_cast<int8_t>(c)));
    };
    switch (cc) {
    case kCharCaseAny:
        for (; *s; ++s) h = (h * kFnvPrime) ^ *s;
        return h;
    case kCharCaseLower:
        for (; *s; ++s) h = (h * kFnvPrime) ^ widen(ascii_lower(*s));
        return h;
    case kCharCaseUpper:
        for (; *s; ++s) h = (h * kFnvPrime) ^ widen(ascii_upper(*s));
        return h;
    default: return h; /* CharCase desconhecido: hash inicial intacto */
    }
}
template <bool Bug> void FNV1_String8Wrapper(CpuCtx *c) {
    scdiff::ret(c, FNV1_String8<Bug>(reinterpret_cast<const uint8_t *>(c->rdi), uint32_t(c->rsi), uint32_t(c->rdx)));
}

} // namespace migrated

constexpr ScTypeDesc kStrT{"str", nullptr, 0, false};

void build_fnv(ScDiffBuilder &b) {
    ScDiffRng &r = b.rng();
    std::string s;
    uint32_t h = 0x811C9DC5u, cc = 0;
    if (b.edge()) {
        static const char *const kEdge[] = {"", "A", "z", "SimCity", "GlassBox", "\x80", "\xC3\xA9lan", "\xFF\xFE\x80\x7F",
                                            "MiXeD_cAsE-123", "@[`{"};
        const uint32_t i = b.case_index();
        s = kEdge[i % 10];
        cc = (i / 10) % 4; /* Any, Lower, Upper, desconhecido */
        h = (i / 40) % 2 ? 0 : 0x811C9DC5u;
    } else {
        const uint32_t len = r.pct(8) ? 0 : r.pct(70) ? r.below(24) : r.below(160);
        for (uint32_t i = 0; i < len; ++i) {
            const uint32_t k = r.below(100);
            uint8_t ch;
            if (k < 30) ch = uint8_t('a' + r.below(26));
            else if (k < 55) ch = uint8_t('A' + r.below(26));
            else if (k < 65) ch = uint8_t('0' + r.below(10));
            else if (k < 80) ch = uint8_t(0x80 + r.below(0x80)); /* bytes altos: extensão de sinal */
            else ch = uint8_t(1 + r.below(0x7F));
            s.push_back(char(ch));
        }
        h = r.pct(40) ? 0x811C9DC5u : r.u32();
        cc = r.pct(95) ? r.below(3) : r.u32();
    }
    const uint64_t p = b.alloc(s.size() + 1, 16, &kStrT, r.below(16)); /* desalinhada */
    b.write(p, s.c_str(), s.size() + 1);
    b.arg64(0, p);
    b.arg32(1, h);
    b.arg32(2, cc);
}

ScDiffCase region_case(ScFn migrated) {
    ScDiffCase c;
    c.name = "GB::RegionIsValid";
    c.ret.xmm = ScXmmPolicy::Scratch; /* retorno inteiro: xmm voláteis, declarado */
    c.recomp_fn = &sc_fn_100396230;
    c.migrated_fn = migrated;
    c.build = build_region_is_valid;
    c.int_args = 1;
    c.ret.rax = ScRetKind::Scalar;
    c.ret.rax_mask = 0xFF; /* bool em al; bits altos de rax: lixo do imul no original */
    c.edge_cases = 48;
    c.seed = 0x2E6104ull;
    return c;
}

ScDiffCase fnv_case(ScFn migrated) {
    ScDiffCase c;
    c.name = "EA::StdC::FNV1_String8";
    c.ret.xmm = ScXmmPolicy::Scratch; /* retorno inteiro: xmm voláteis, declarado */
    c.recomp_fn = &sc_fn_1001b5990;
    c.migrated_fn = migrated;
    c.build = build_fnv;
    c.int_args = 3;
    c.arg_mask[1] = c.arg_mask[2] = 0xFFFFFFFFull;
    c.ret.rax = ScRetKind::Scalar;
    c.ret.rax_mask = 0xFFFFFFFFull;
    c.edge_cases = 80;
    c.seed = 0xF4F1ull;
    return c;
}

void report(const ScDiffReport &r) {
    std::printf("    %s\n", r.summary().c_str());
    dump("diag", r.diags, 2);
}

/* Roda a mutação até a 1ª divergência; exige detecção cedo e o diagnóstico esperado. */
void expect_detected(ScDiffCase c, const char *label, const std::string &needle, int64_t max_first_case) {
    c.stop_after = 1;
    ScDiffReport r;
    const bool ok = sc_diff_run_suite(c, &r);
    std::printf("    mutação %-34s → %s no caso %" PRId64 " (MXCSR 0x%04X): %s\n", label, ok ? "NÃO DETECTADA" : "detectada",
                r.first_divergent_case, r.first_divergent_mxcsr, r.diags.empty() ? "-" : r.diags[0].c_str());
    CHECK(!ok);
    CHECK(r.divergences >= 1);
    CHECK(r.first_divergent_case >= 0 && r.first_divergent_case <= max_first_case);
    CHECK(contains(r.diags, needle));
}

void test_real_pure(ScDiffEnv &) {
    std::printf("[2] funções reais levantadas vs C++20 limpo (10.000 × MXCSR 0x1F80/0x9F80)\n");
    using migrated::RegionBug;
    {
        ScDiffReport r;
        const bool ok = sc_diff_run_suite(region_case(&migrated::RegionIsValidWrapper<RegionBug::None>), &r);
        report(r);
        CHECK(ok);
        CHECK(r.cases_run == 20000);
        CHECK(r.divergences == 0);
        CHECK(r.determinism_checked == 32 && r.determinism_failures == 0);
        CHECK(r.nodes_compared >= 20000);
    }
    {
        ScDiffCase c = region_case(&migrated::RegionIsValidWrapper<RegionBug::None>);
        c.mutate_b = [](uint32_t idx, CpuCtx &out, ScDiffEnv &) {
            if (idx == 123) out.rax ^= 1; /* 1 bit no retorno do caso 123 */
        };
        expect_detected(c, "1 bit em rax no caso 123", "ret rax: 0x", 123);
        ScDiffReport r;
        c.stop_after = 0;
        c.cases = 400;
        sc_diff_run_suite(c, &r);
        CHECK(r.divergences == 2); /* exatamente o caso 123 nos dois MXCSR */
        CHECK(r.first_divergent_case == 123);
    }
    expect_detected(region_case(&migrated::RegionIsValidWrapper<RegionBug::TouchingAllowed>), "limite off-by-one (< vs <=)",
                    "ret rax: 0x", 48);
    expect_detected(region_case(&migrated::RegionIsValidWrapper<RegionBug::FlipSpanBit>), "1 bit em spans[0].x1",
                    "arg0(+0x0)->spans+0x8: byte mismatch", 4);
    expect_detected(region_case(&migrated::RegionIsValidWrapper<RegionBug::WritePastRegion>), "escrita 1 B além do objeto",
                    "heap lado B: red zone depois do bloco", 2);
    {
        ScDiffReport r;
        const bool ok = sc_diff_run_suite(fnv_case(&migrated::FNV1_String8Wrapper<false>), &r);
        report(r);
        CHECK(ok);
        CHECK(r.cases_run == 20000);
        CHECK(r.divergences == 0);
    }
    expect_detected(fnv_case(&migrated::FNV1_String8Wrapper<true>), "extensão de sinal (movsx→movzx)", "ret rax: 0x", 80);
}

/* =================================================================================================
 * Teste 3 — GB::cEcoGameEffect::SetIntParams(tIntParamType, const int*, int) com mock de cEcoGame
 * ================================================================================================= */

/* Layout lido do código (0x100920440): +0x20 bool válido, +0x28 cSPTransform, +0x60 cEcoGame*,
 * +0x68 int slot da unidade, +0x6c cSlotRef (8 B, desalinhado). Tipos 6/7 = slot / ref de unidade. */
constexpr uint64_t kOffValid = 0x20, kOffTransform = 0x28, kOffEcoGame = 0x60, kOffUnitSlot = 0x68, kOffUnitRef = 0x6c;
constexpr uint64_t kTransformSize = kOffEcoGame - kOffTransform;
constexpr uint32_t kSlotCreateUnit = 30, kSlotDestroyUnit = 31, kSlotUpgradeUnit = 32, kSlotRefFromUnitSlot = 34;
constexpr uint32_t kEcoGameSlots = 165;
constexpr uint32_t kParamUnitSlot = 6, kParamUnitRef = 7;

constexpr uint32_t kEffectPtrs[] = {0x00, uint32_t(kOffEcoGame)};
constexpr ScTypeDesc kEffectT{"cEcoGameEffect", kEffectPtrs, 2, false};
constexpr uint32_t kEcoPtrs[] = {0x00};
constexpr ScTypeDesc kEcoT{"cEcoGame(mock)", kEcoPtrs, 1, false};
constexpr ScTypeDesc kVtblT{"vtable(mock)", nullptr, 0, true};
constexpr ScTypeDesc kParamsT{"params", nullptr, 0, false};

uint64_t g_spy_create = 0, g_spy_destroy = 0, g_spy_ref = 0, g_spy_unexpected = 0;

uint64_t unit_ref(uint64_t slot, uint32_t seq, uint64_t salt) {
    uint64_t z = (slot & 0xFFFFFFFFull) * 0x9E3779B97F4A7C15ull ^ (uint64_t(seq) << 32) ^ salt;
    z = (z ^ (z >> 31)) * 0xBF58476D1CE4E5B9ull;
    return z ^ (z >> 29); /* metade com bit 31 ligado → setns exercitado nos dois sentidos */
}

void install_spies(ScDiffEnv &env) {
    ScCallRecorder &rec = env.recorder();
    std::string err;
    ScSpyDesc create;
    create.name = "cEcoGame::CreateUnit";
    create.gpr_args = 4; /* this, uint32 slot, const cSPTransform&, uint32 flags */
    create.gpr_mask[1] = create.gpr_mask[3] = 0xFFFFFFFFull;
    create.deref_bytes[2] = uint32_t(kTransformSize);
    create.ret = [](const ScSpyCall &c) { return unit_ref(c.gpr[1], c.seq, 0xC1EA7E); };
    g_spy_create = rec.add_spy(create, &err);
    ScSpyDesc destroy;
    destroy.name = "cEcoGame::DestroyUnit";
    destroy.gpr_args = 2; /* this, const cSlotRef& */
    destroy.deref_bytes[1] = 8;
    g_spy_destroy = rec.add_spy(destroy, &err);
    ScSpyDesc ref;
    ref.name = "cEcoGame::RefFromUnitSlot";
    ref.gpr_args = 2; /* this, int */
    ref.gpr_mask[1] = 0xFFFFFFFFull;
    ref.ret = [](const ScSpyCall &c) { return unit_ref(c.gpr[1], c.seq, 0x5EF); };
    g_spy_ref = rec.add_spy(ref, &err);
    ScSpyDesc unexpected;
    unexpected.name = "cEcoGame::<slot inesperado>";
    unexpected.gpr_args = 1;
    unexpected.ret_const = 0xBAD;
    g_spy_unexpected = rec.add_spy(unexpected, &err);
    if (!g_spy_create || !g_spy_destroy || !g_spy_ref || !g_spy_unexpected) std::fprintf(stderr, "add_spy: %s\n", err.c_str());
    CHECK(g_spy_create && g_spy_destroy && g_spy_ref && g_spy_unexpected);
}

void build_set_int_params(ScDiffBuilder &b) {
    ScDiffRng &r = b.rng();
    /* mock cEcoGame: vtable na arena (vptr = vtable + 0x10, ponteiro interior), spies nos slots */
    const uint64_t vt = b.alloc(8ull * (2 + kEcoGameSlots), 16, &kVtblT);
    b.put<uint64_t>(vt, 0);
    b.put<uint64_t>(vt + 8, 0);
    for (uint32_t s = 0; s < kEcoGameSlots; ++s) {
        uint64_t f = g_spy_unexpected;
        if (s == kSlotCreateUnit) f = g_spy_create;
        else if (s == kSlotDestroyUnit) f = g_spy_destroy;
        else if (s == kSlotRefFromUnitSlot) f = g_spy_ref;
        b.put<uint64_t>(vt + 16 + 8ull * s, f);
    }
    const uint64_t eco = b.alloc(0x20, 16, &kEcoT);
    b.put<uint64_t>(eco, vt + 16);
    for (uint64_t o = 8; o < 0x20; o += 8) b.put<uint64_t>(eco + o, r.u64());

    const uint64_t self = b.alloc(0x78, 16, &kEffectT);
    for (uint64_t o = 0; o < 0x78; o += 8) b.put<uint64_t>(self + o, r.u64() & 0x00FFFFFFFFFFFFFFull);
    b.put<uint64_t>(self, b.img(kEcoEffectVptrGuest));
    b.put<uint8_t>(self + kOffValid, uint8_t(r.below(2)));
    for (uint64_t o = 0; o < kTransformSize; o += 4) b.put<uint32_t>(self + kOffTransform + o, r.u32());
    b.put<uint64_t>(self + kOffEcoGame, r.pct(6) ? 0 : eco);
    const int32_t cur = r.pct(30) ? 0 : r.range(-5, 40);
    b.put<int32_t>(self + kOffUnitSlot, cur);
    b.put<uint64_t>(self + kOffUnitRef, r.u64());

    uint32_t type;
    const uint32_t k = r.below(100);
    if (k < 45) type = kParamUnitSlot;
    else if (k < 90) type = kParamUnitRef;
    else type = r.pct(50) ? r.below(12) : r.u32();
    int32_t p0;
    if (type == kParamUnitSlot) p0 = r.pct(25) ? cur : r.range(-3, 60);
    else p0 = r.pct(30) ? r.range(-100, -1) : r.range(0, 60);
    const uint64_t params = b.alloc(16, 4, &kParamsT);
    b.put<int32_t>(params, p0);
    b.put<int32_t>(params + 4, r.range(-9, 9));
    b.put<uint64_t>(params + 8, r.u64());

    b.arg64(0, self);
    b.arg32(1, type);
    b.arg64(2, params);
    b.arg32(3, r.below(4));
}

/* ---- C++ migrado: GB::cEcoGameEffect::SetIntParams ---- */
namespace migrated {

enum class FxBug { None, SwapOrder, WrongFlags, WrongTransform, ForgetSlot, WrongSlot };

/* chamada virtual guest sobre o cEcoGame (ainda não migrado) */
uint64_t eco_call(CpuCtx *c, uint64_t eco, uint32_t slot, uint64_t a1, uint64_t a2 = 0, uint64_t a3 = 0) {
    c->rdi = eco;
    c->rsi = a1;
    c->rdx = a2;
    c->rcx = a3;
    return scdiff::vcall(c, eco, slot);
}

template <FxBug Bug> bool SetIntParams(CpuCtx *c, uint64_t self, uint32_t type, uint64_t params) {
    const uint32_t destroy_slot = Bug == FxBug::WrongSlot ? kSlotUpgradeUnit : kSlotDestroyUnit;
    auto store_ref = [&](uint64_t ref) {
        store<uint64_t>(self + kOffUnitRef, ref);
        store<uint8_t>(self + kOffValid, static_cast<int32_t>(ref) >= 0 ? 1 : 0);
    };
    if (type == kParamUnitRef) {
        if (!load<uint64_t>(self + kOffEcoGame)) return true;
        if (load<int32_t>(params) < 0) return true;
        if (load<int32_t>(self + kOffUnitSlot) != 0)
            eco_call(c, load<uint64_t>(self + kOffEcoGame), destroy_slot, self + kOffUnitRef);
        store<int32_t>(self + kOffUnitSlot, 0);
        store_ref(eco_call(c, load<uint64_t>(self + kOffEcoGame), kSlotRefFromUnitSlot, uint32_t(load<int32_t>(params))));
        return true;
    }
    if (type != kParamUnitSlot) return false;
    const int32_t slot = load<int32_t>(params);
    const int32_t cur = load<int32_t>(self + kOffUnitSlot);
    if (slot == cur) return true;
    const uint64_t eco = load<uint64_t>(self + kOffEcoGame);
    if (!eco) return true;
    const uint64_t xform = self + (Bug == FxBug::WrongTransform ? kOffTransform + 4 : kOffTransform);
    const uint64_t flags = Bug == FxBug::WrongFlags ? 1 : 0;
    if constexpr (Bug == FxBug::SwapOrder) {
        const uint64_t ref = eco_call(c, eco, kSlotCreateUnit, uint32_t(slot), xform, flags);
        if (cur != 0) eco_call(c, eco, destroy_slot, self + kOffUnitRef);
        store<int32_t>(self + kOffUnitSlot, slot);
        store_ref(ref);
        return true;
    }
    if (cur != 0) eco_call(c, eco, destroy_slot, self + kOffUnitRef);
    if constexpr (Bug != FxBug::ForgetSlot) store<int32_t>(self + kOffUnitSlot, slot);
    store_ref(eco_call(c, load<uint64_t>(self + kOffEcoGame), kSlotCreateUnit, uint32_t(slot), xform, flags));
    return true;
}

template <FxBug Bug> void SetIntParamsWrapper(CpuCtx *c) {
    const bool r = SetIntParams<Bug>(c, c->rdi, uint32_t(c->rsi), c->rdx);
    scdiff::ret(c, r ? 1 : 0);
}

} // namespace migrated

ScDiffCase fx_case(ScFn migrated) {
    ScDiffCase c;
    c.name = "GB::cEcoGameEffect::SetIntParams";
    c.ret.xmm = ScXmmPolicy::Scratch; /* retorno inteiro: xmm voláteis, declarado */
    c.recomp_fn = &sc_fn_100920440;
    c.migrated_fn = migrated;
    c.build = build_set_int_params;
    c.int_args = 3;
    c.arg_mask[1] = 0xFFFFFFFFull;
    c.ret.rax = ScRetKind::Scalar;
    c.ret.rax_mask = 0xFF; /* `mov r14b, 1; mov eax, r14d`: bits 8..31 são lixo de r14 */
    c.seed = 0xEC0E77ull;
    return c;
}

void test_virtual_calls(ScDiffEnv &env) {
    std::printf("[3] GB::cEcoGameEffect::SetIntParams real + mock cEcoGame (spies nos slots 30/31/34)\n");
    install_spies(env);
    using migrated::FxBug;
    {
        ScDiffReport r;
        const bool ok = sc_diff_run_suite(fx_case(&migrated::SetIntParamsWrapper<FxBug::None>), &r);
        report(r);
        CHECK(ok);
        CHECK(r.cases_run == 20000);
        CHECK(r.divergences == 0);
        CHECK(r.calls_compared > 10000);
        CHECK(r.nodes_compared > 20000 * 3);
    }
    {
        /* um caso conhecido: a sequência gravada é exatamente Destroy → Create, com this+0x6c/this+0x28 */
        ScDiffCase c = fx_case(&migrated::SetIntParamsWrapper<FxBug::None>);
        uint32_t seen_pair = 0, seen_ref = 0;
        for (uint32_t i = 0; i < 400; ++i) {
            std::vector<std::string> d;
            CHECK(sc_diff_run_case(c, i, 0x1F80, &d));
            const auto &ca = env.recorder().calls(kScSideA), &cb = env.recorder().calls(kScSideB);
            CHECK(ca.size() == cb.size());
            if (ca.size() == 2 && ca[0].spy == uint32_t(env.recorder().find_spy("cEcoGame::DestroyUnit")) &&
                ca[1].spy == uint32_t(env.recorder().find_spy("cEcoGame::CreateUnit"))) {
                ++seen_pair;
                /* mesmos offsets relativos nos dois lados, endereços crus diferentes */
                CHECK(ca[1].gpr[2] != cb[1].gpr[2]);
                CHECK(ca[1].gpr[2] - env.arena(0).base() < env.arena(0).size());
                CHECK(cb[1].gpr[2] - env.arena(1).base() < env.arena(1).size());
            }
            if (ca.size() >= 1 && ca.back().spy == uint32_t(env.recorder().find_spy("cEcoGame::RefFromUnitSlot"))) ++seen_ref;
        }
        std::printf("    400 casos: %u com Destroy→Create, %u com RefFromUnitSlot\n", seen_pair, seen_ref);
        CHECK(seen_pair > 10);
        CHECK(seen_ref > 10);
    }
    expect_detected(fx_case(&migrated::SetIntParamsWrapper<FxBug::SwapOrder>), "ordem Create/Destroy trocada",
                    "call#0: alvo A=cEcoGame::DestroyUnit B=cEcoGame::CreateUnit", 64);
    expect_detected(fx_case(&migrated::SetIntParamsWrapper<FxBug::WrongFlags>), "CreateUnit(flags=1)",
                    "cEcoGame::CreateUnit rcx: value mismatch 0x0 vs 0x1", 64);
    expect_detected(fx_case(&migrated::SetIntParamsWrapper<FxBug::WrongTransform>), "&transform+4",
                    "cEcoGame::CreateUnit rdx: interior offset mismatch", 64);
    expect_detected(fx_case(&migrated::SetIntParamsWrapper<FxBug::ForgetSlot>), "esquece this->unitSlot",
                    "arg0+0x68: byte mismatch", 64);
    expect_detected(fx_case(&migrated::SetIntParamsWrapper<FxBug::WrongSlot>), "slot 32 em vez de 31",
                    "B=cEcoGame::<slot inesperado>", 64);
}

/* =================================================================================================
 * Teste 4 — heap por lado: _malloc guest em arenas diferentes, casado pela bijeção
 * ================================================================================================= */

constexpr uint32_t kListPtrs[] = {0x00};
constexpr ScTypeDesc kListT{"List", kListPtrs, 1, false};
constexpr uint32_t kPreNodePtrs[] = {0x00};
constexpr ScTypeDesc kPreNodeT{"Node", kPreNodePtrs, 1, false};
uint64_t g_malloc_slot = 0;

/* Estilo código levantado (lado A): `call _malloc` pelo slot do import + dispatch D4.
 *   Node *push_front(List *l, int v) { Node *n = malloc(24); n->next = l->head; n->v = v; n->pad = 0;
 *                                      l->head = n; ++l->count; return n; } */
void push_front_liftedish(CpuCtx *c) {
    const uint64_t l = c->rdi;
    const uint32_t v = uint32_t(c->rsi);
    c->rdi = 24;
    sc_push64(c, kScGuestReturnSentinel);
    sc_dispatch(c, g_malloc_slot);
    const uint64_t n = c->rax;
    store<uint64_t>(n, load<uint64_t>(l));
    store<uint32_t>(n + 8, v);
    store<uint32_t>(n + 12, 0);
    store<uint64_t>(n + 16, 0);
    store<uint64_t>(l, n);
    store<uint32_t>(l + 8, load<uint32_t>(l + 8) + 1);
    c->rsp += 8;
}
template <int Bug> void push_front_migrated(CpuCtx *c) {
    const uint64_t l = c->rdi;
    const uint32_t v = uint32_t(c->rsi);
    c->rdi = Bug == 1 ? 32 : 24;
    sc_call_guest(c, g_malloc_slot);
    const uint64_t n = c->rax;
    store<uint64_t>(n, load<uint64_t>(l));
    store<uint32_t>(n + 8, v);
    store<uint32_t>(n + 12, 0);
    store<uint64_t>(n + 16, 0);
    for (uint64_t o = 24; o < (Bug == 1 ? 32u : 24u); ++o) store<uint8_t>(n + o, 0);
    store<uint64_t>(l, n);
    if constexpr (Bug != 2) store<uint32_t>(l + 8, load<uint32_t>(l + 8) + 1);
    if constexpr (Bug == 3) c->rbx ^= 0x40; /* viola a ABI: rbx é callee-saved */
    scdiff::ret(c, n);
}

void build_push_front(ScDiffBuilder &b) {
    ScDiffRng &r = b.rng();
    const uint64_t list = b.alloc(16, 8, &kListT);
    const uint32_t n = r.below(5);
    uint64_t head = 0;
    for (uint32_t i = 0; i < n; ++i) {
        const uint64_t node = b.alloc(24, 16, &kPreNodeT);
        b.put<uint64_t>(node, head);
        b.put<uint32_t>(node + 8, r.u32());
        b.put<uint32_t>(node + 12, 0);
        b.put<uint64_t>(node + 16, 0);
        head = node;
    }
    b.put<uint64_t>(list, head);
    b.put<uint32_t>(list + 8, n);
    b.put<uint32_t>(list + 12, 0);
    b.arg64(0, list);
    b.arg32(1, r.u32());
}

ScDiffCase push_case(ScFn migrated) {
    ScDiffCase c;
    c.name = "push_front (malloc guest por lado)";
    c.ret.xmm = ScXmmPolicy::Scratch; /* retorno inteiro: xmm voláteis, declarado */
    c.recomp_fn = &push_front_liftedish;
    c.migrated_fn = migrated;
    c.build = build_push_front;
    c.int_args = 2;
    c.arg_mask[1] = 0xFFFFFFFFull;
    c.ret.rax = ScRetKind::Pointer;
    c.cases = 2000;
    c.seed = 0x9F00ull;
    return c;
}

void test_guest_heap(ScDiffEnv &env) {
    std::printf("[4] heap por lado: _malloc guest → arena A / arena B, retorno ponteiro casado pela bijeção\n");
    ScLoader &l = env.loader();
    for (uint32_t id = 0; id < l.import_count(); ++id)
        if (l.import_name(id) == "_malloc") g_malloc_slot = l.import_slot_host(id);
    CHECK(g_malloc_slot != 0);
    if (!g_malloc_slot) return;
    {
        std::vector<std::string> d;
        CHECK(sc_diff_run_case(push_case(&push_front_migrated<0>), 7, 0x1F80, &d));
        dump("inesperado", d);
        /* o bloco novo de cada lado está na arena do próprio lado */
        const ScDiffArena &a = env.arena(0), &bb = env.arena(1);
        CHECK(a.block(a.block_count() - 1).guest && bb.block(bb.block_count() - 1).guest);
        CHECK(env.side_state(0).mallocs == 1 && env.side_state(1).mallocs == 1);
    }
    ScDiffReport r;
    const bool ok = sc_diff_run_suite(push_case(&push_front_migrated<0>), &r);
    report(r);
    CHECK(ok);
    CHECK(r.cases_run == 4000);
    expect_detected(push_case(&push_front_migrated<1>), "malloc(32) em vez de malloc(24)", "size mismatch 0x18 vs 0x20", 0);
    expect_detected(push_case(&push_front_migrated<2>), "esquece ++count", "arg0+0x8: byte mismatch", 0);
    expect_detected(push_case(&push_front_migrated<3>), "clobber de rbx (callee-saved)", "ABI lado B: rbx não preservado", 0);
    {
        /* autoteste do gerador: estado dependente do lado/endereço é recusado antes de executar */
        ScDiffCase c = push_case(&push_front_migrated<0>);
        c.build = [](ScDiffBuilder &b) {
            build_push_front(b);
            b.put<uint32_t>(b.ctx().rdi + 12, uint32_t(b.side()));
        };
        ScDiffReport r;
        c.stop_after = 1;
        CHECK(!sc_diff_run_suite(c, &r));
        std::printf("    gerador dependente do lado → %s\n", r.diags.empty() ? "-" : r.diags[0].c_str());
        CHECK(r.input_mismatches == 1);
        CHECK(contains(r.diags, "ENTRADA não isomórfica entre A e B (gerador depende do endereço?): arg0+0xc: byte mismatch 0x00 vs 0x01"));
    }
}

/* =================================================================================================
 * Teste 5 — H1 (__DATA), H2 (sequência do alocador) e política xmm obrigatória
 * ================================================================================================= */

constexpr uint64_t kCounterGuest = 0x101200000ull; /* __common: contador + ponteiro guardado (H1 positivo) */
constexpr uint64_t kSilentGuest = 0x100fbc100ull;  /* __bss: alvo da escrita silenciosa (mutação a) */
constexpr uint64_t kImageBaseGuest = 0x100000000ull;

uint64_t gimg(const CpuCtx *c, uint64_t guest) { return reinterpret_cast<uint64_t>(c->image_base_host) + (guest - kImageBaseGuest); }

/* Estilo levantado: uint32 bump(uint32 v) { g_count += v; g_last = malloc(16); g_last->v = v; return g_count; }
 * (g_count/g_last em __common; malloc pelo slot do import + dispatch D4). */
void bump_liftedish(CpuCtx *c) {
    const uint64_t g = gimg(c, kCounterGuest);
    const uint32_t v = uint32_t(c->rsi);
    const uint32_t cnt = load<uint32_t>(g) + v;
    store<uint32_t>(g, cnt);
    c->rdi = 16;
    sc_push64(c, kScGuestReturnSentinel);
    sc_dispatch(c, g_malloc_slot);
    const uint64_t n = c->rax;
    store<uint64_t>(n, v);
    store<uint64_t>(n + 8, cnt);
    store<uint64_t>(g + 8, n); /* ponteiro para a arena guardado num global */
    c->rax = cnt;
    c->rsp += 8;
}
/* Bug 1: escrita silenciosa em __bss; Bug 2: malloc(16) extra descartado (vazamento); Bug 3: ++ em vez de += v. */
template <int Bug> void bump_migrated(CpuCtx *c) {
    const uint64_t g = gimg(c, kCounterGuest);
    const uint32_t v = uint32_t(c->rsi);
    const uint32_t cnt = load<uint32_t>(g) + (Bug == 3 ? 1u : v);
    store<uint32_t>(g, cnt);
    c->rdi = 16;
    sc_call_guest(c, g_malloc_slot);
    const uint64_t n = c->rax;
    store<uint64_t>(n, v);
    store<uint64_t>(n + 8, cnt);
    store<uint64_t>(g + 8, n);
    if constexpr (Bug == 1) store<uint8_t>(gimg(c, kSilentGuest), 1);
    if constexpr (Bug == 2) {
        c->rdi = 16;
        sc_call_guest(c, g_malloc_slot); /* bloco nunca guardado: o grafo alcançável não o vê */
    }
    scdiff::ret(c, cnt);
}

void build_bump(ScDiffBuilder &b) { b.arg32(1, b.rng().below(1000)); }

ScDiffCase bump_case(ScFn migrated) {
    ScDiffCase c;
    c.name = "bump (global __common + malloc guardado)";
    c.recomp_fn = &bump_liftedish;
    c.migrated_fn = migrated;
    c.build = build_bump;
    c.int_args = 0;
    c.ret.rax = ScRetKind::Scalar;
    c.ret.rax_mask = 0xFFFFFFFFull;
    c.ret.xmm = ScXmmPolicy::Scratch;
    c.cases = 2000;
    c.seed = 0xB0B0ull;
    return c;
}

/* Estilo levantado: float lerp(float a, float b, float t) = a + t*(b - a), xmm0..xmm2 → xmm0 (lane 0),
 * com xmm3 de rascunho (como o código compilado faria). */
float f32(const ScXmm &x) {
    float f;
    std::memcpy(&f, &x.u32[0], 4);
    return f;
}
void set_f32(ScXmm &x, float f) { std::memcpy(&x.u32[0], &f, 4); }
void lerp_liftedish(CpuCtx *c) {
    const float a = f32(c->xmm[0]), b = f32(c->xmm[1]), t = f32(c->xmm[2]);
    const float d = b - a;
    set_f32(c->xmm[3], d);
    set_f32(c->xmm[0], a + t * d);
    c->rsp += 8;
}
/* Bug 1: 1 ulp a mais no resultado quando t > 0,5. */
template <int Bug> void lerp_migrated(CpuCtx *c) {
    const float a = f32(c->xmm[0]), b = f32(c->xmm[1]), t = f32(c->xmm[2]);
    float r = a + t * (b - a);
    if (Bug == 1 && t > 0.5f) {
        uint32_t u;
        std::memcpy(&u, &r, 4);
        ++u;
        std::memcpy(&r, &u, 4);
    }
    set_f32(c->xmm[0], r);
    scdiff::ret(c, c->rax);
}
void build_lerp(ScDiffBuilder &b) {
    ScDiffRng &r = b.rng();
    auto f = [&](float lo, float hi) { return lo + (hi - lo) * float(r.below(1u << 24)) / float(1u << 24); };
    float a = f(-1000, 1000), bb = f(-1000, 1000), t = f(0, 1);
    if (b.edge()) {
        static const float kEdge[][3] = {{0, 0, 0}, {1, 2, 0.5f}, {-0.0f, 0.0f, 1}, {1e-40f, 2e-40f, 0.75f}, {3.4e38f, -3.4e38f, 0.6f}};
        const auto &e = kEdge[b.case_index() % 5];
        a = e[0], bb = e[1], t = e[2];
    }
    uint32_t u;
    std::memcpy(&u, &a, 4);
    b.argf32(0, u);
    std::memcpy(&u, &bb, 4);
    b.argf32(1, u);
    std::memcpy(&u, &t, 4);
    b.argf32(2, u);
}
ScDiffCase lerp_case(ScFn migrated, ScXmmPolicy pol) {
    ScDiffCase c;
    c.name = "lerp (retorno float em xmm0)";
    c.recomp_fn = &lerp_liftedish;
    c.migrated_fn = migrated;
    c.build = build_lerp;
    c.ret.rax = ScRetKind::None;
    c.ret.xmm = pol;
    if (pol == ScXmmPolicy::Masked) c.ret.xmm0_mask[0] = kScMaskF32;
    c.cases = 2000;
    c.edge_cases = 5;
    c.seed = 0x1E4Bull;
    return c;
}

void test_fortress(ScDiffEnv &env) {
    std::printf("[5] fortaleza: H1 __DATA (%zu páginas de %" PRIu64 " B vigiadas, seções %zu), H2 alocador, xmm obrigatória\n",
                env.image_watch().pages(), env.image_watch().page_size(), env.image_sections().size());
    CHECK(env.image_watch().ready());
    CHECK(env.image_watch().pages() >= 100);
    CHECK(env.describe_image(env.img(kSilentGuest)).rfind("__bss+0x40", 0) == 0);
    CHECK(env.describe_image(env.img(kCounterGuest)).rfind("__common+", 0) == 0);
    /* ---- H1/H2 positivo: global escrito + ponteiro para a arena guardado em global, 0 divergências ---- */
    {
        ScDiffReport r;
        const bool ok = sc_diff_run_suite(bump_case(&bump_migrated<0>), &r);
        report(r);
        CHECK(ok);
        CHECK(r.cases_run == 4000);
        CHECK(r.divergences == 0);
        CHECK(r.image_pages_dirty >= 2 * 4000); /* A e B escrevem a página do contador em todo caso */
        CHECK(r.alloc_events == 4000);
        CHECK(r.determinism_checked == 32 && r.determinism_failures == 0);
        CHECK(load<uint32_t>(env.img(kCounterGuest)) == 0); /* imagem de volta à linha de base */
        CHECK(load<uint64_t>(env.img(kCounterGuest) + 8) == 0);
    }
    expect_detected(bump_case(&bump_migrated<3>), "global += 1 em vez de += v", "ret rax: 0x", 4);
    /* ---- mutação (a): escrita silenciosa em __bss ---- */
    expect_detected(bump_case(&bump_migrated<1>), "(a) escrita silenciosa em __bss",
                    "imagem __bss+0x40 (guest 0x100fbc100): byte mismatch 0x00 vs 0x01 (base 0x00 — escrita só no lado B", 0);
    {
        ScDiffCase c = bump_case(&bump_migrated<1>);
        c.compare_image_data = false; /* o sc_diff_fn de antes: cego */
        ScDiffReport r;
        CHECK(sc_diff_run_suite(c, &r));
        std::printf("    (a) com H1 desligado: %" PRIu64 " divergências em %" PRIu64 " execuções (furo que o H1 fecha)\n", r.divergences,
                    r.cases_run);
        CHECK(r.divergences == 0);
        CHECK(load<uint8_t>(env.img(kSilentGuest)) == 0); /* restaurada mesmo sem comparar */
        c.compare_image_data = true;
        c.image_ignore = {{"volátil", kSilentGuest, 1}}; /* região declarada volátil: ignorada */
        CHECK(sc_diff_run_suite(c, &r));
        CHECK(load<uint8_t>(env.img(kSilentGuest)) == 0);
    }
    /* ---- mutação (b): alocação extra / vazamento ---- */
    expect_detected(bump_case(&bump_migrated<2>), "(b) malloc(16) extra (vazamento)",
                    "heap: A fez 1 eventos de alocação, B fez 2 (1º sobrando em B: malloc(16)→blk#", 0);
    {
        ScDiffCase c = bump_case(&bump_migrated<2>);
        c.stop_after = 1;
        ScDiffReport r;
        sc_diff_run_suite(c, &r);
        CHECK(contains(r.diags, "heap: blocos guest vivos ao fim A=1 (16 B) vs B=2 (32 B) — vazamento ou alocação extra"));
        CHECK(r.alloc_mismatches == 1);
        c.compare_alloc_sequence = false; /* o sc_diff_fn de antes: cego */
        c.stop_after = 0;
        CHECK(sc_diff_run_suite(c, &r));
        std::printf("    (b) com H2 desligado: %" PRIu64 " divergências em %" PRIu64 " execuções (furo que o H2 fecha)\n", r.divergences,
                    r.cases_run);
        CHECK(r.divergences == 0);
    }
    /* ---- xmm: retorno float ---- */
    {
        ScDiffReport r;
        const bool ok = sc_diff_run_suite(lerp_case(&lerp_migrated<0>, ScXmmPolicy::Masked), &r);
        report(r);
        CHECK(ok);
        CHECK(r.cases_run == 4000);
    }
    expect_detected(lerp_case(&lerp_migrated<1>, ScXmmPolicy::Masked), "(c) 1 ulp em xmm0 (Masked F32)", "ret xmm0[lane64 0]: 0x", 8);
    {
        ScDiffReport r;
        CHECK(!sc_diff_run_suite(lerp_case(&lerp_migrated<1>, ScXmmPolicy::Unspecified), &r));
        std::printf("    (c) política xmm não declarada → %s\n", r.diags.empty() ? "-" : r.diags[0].c_str());
        CHECK(r.cases_run == 0);
        CHECK(contains(r.diags, "incompleta: declare ret.xmm"));
        CHECK(sc_diff_run_suite(lerp_case(&lerp_migrated<1>, ScXmmPolicy::Scratch), &r)); /* declarado volátil: não compara */
        CHECK(r.divergences == 0);
        ScDiffCase c = lerp_case(&lerp_migrated<0>, ScXmmPolicy::Masked);
        c.ret.xmm0_mask[0] = 0;
        CHECK(!sc_diff_run_suite(c, &r)); /* Masked sem máscara */
        CHECK(contains(r.diags, "Masked sem nenhuma máscara"));
    }
    /* Strict: o rascunho em xmm3 do "levantado" também é comparado (o migrado não o escreve) */
    expect_detected(lerp_case(&lerp_migrated<0>, ScXmmPolicy::Strict), "Strict: xmm3 de rascunho", "ret xmm3[lane64 0]: 0x", 0);
}

} // namespace

int main(int argc, char **argv) {
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    ScDiffEnvOptions o;
    o.binary_path = argc > 1 ? argv[1] : SC_TEST_BINARY_PATH;
    o.fixups_path = argc > 2 ? argv[2] : SC_TEST_FIXUPS_PATH;
    o.lifted = sc_diff_fn_lifted_fns;
    o.lifted_count = sc_diff_fn_lifted_fns_count;
    std::string err;
    auto env = ScDiffEnv::create(o, &err);
    if (!env) {
        std::fprintf(stderr, "test_diff_fn: ScDiffEnv: %s\n", err.c_str());
        return 2;
    }
    std::printf("test_diff_fn: imagem 0x%" PRIx64 ", pilha 0x%" PRIx64 ", arenas A 0x%" PRIx64 " / B 0x%" PRIx64
                ", %u funções levantadas reais\n",
                env->image_base(), env->stack().guard_base(), env->arena(0).base(), env->arena(1).base(), sc_diff_fn_lifted_fns_count);
    test_graph(*env);
    test_real_pure(*env);
    test_virtual_calls(*env);
    test_guest_heap(*env);
    test_fortress(*env);
    std::printf("test_diff_fn: %d checks, %d falhas\n", g_checks, g_failures);
    return g_failures ? 1 : 0;
}
