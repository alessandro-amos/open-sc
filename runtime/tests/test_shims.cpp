// test_shims — camada de shims do sistema (Fase 3, etapa 3/6): libSystem.B.dylib, libc++.1.dylib,
// imports de dado e modo determinístico D9.
//
// Variantes no ctest (mesmo fonte): -O2 -DSC_TSO=1 e UBSan (-O1 -fsanitize=undefined
// -fno-sanitize-recover=all). Os shims são chamados pela faixa de imports REAL (ScLoader + ScRuntime
// sobre o SimCitysub, dados pelo sc_make_data_resolver), como o código levantado chama: empurra o
// endereço de retorno e despacha; toda chamada confere que o shim emulou o `ret` (rsp restaurado).
// "Funções guest" (comparadores, start_routine, destrutores, operator new/delete) são escritas à
// mão no formato do código levantado e vivem em slots de dlsym.
//
// Uso: test_shims [SimCitysub] [fixups.bin]      (interno: test_shims --det-child)
#include <fcntl.h>
#include <signal.h>
#include <sys/ioctl.h>
#include <spawn.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cinttypes>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "sc_fp.h"
#include "sc_lift_rt.h"
#include "sc_loader.h"
#include "sc_shims.h"

extern char **environ;

namespace {

std::atomic<int> g_fail{0};
std::atomic<int> g_checks{0};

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

#define CHECK_STR(a, b)                                                                                          \
    do {                                                                                                         \
        ++g_checks;                                                                                              \
        const std::string va_ = (a);                                                                             \
        const std::string vb_ = (b);                                                                             \
        if (va_ != vb_) {                                                                                        \
            ++g_fail;                                                                                            \
            std::fprintf(stderr, "FALHOU %s:%d: \"%s\" != \"%s\"\n", __FILE__, __LINE__, va_.c_str(), vb_.c_str()); \
        }                                                                                                        \
    } while (0)

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;
const char *g_phase0 = SC_TEST_PHASE0_DIR;
constexpr uint64_t kRet = 0x5C5C000000000000ull; // endereço de retorno fictício empurrado pelos "call"

uint64_t A(const void *p) { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(p)); }
template <class T = void>
T *P(uint64_t v) {
    return reinterpret_cast<T *>(static_cast<uintptr_t>(v));
}
template <class T>
T ld(uint64_t a) {
    T v;
    std::memcpy(&v, P<const void>(a), sizeof v);
    return v;
}
template <class T>
void st(uint64_t a, T v) {
    std::memcpy(P<void>(a), &v, sizeof v);
}

struct Env {
    std::unique_ptr<ScLoader> l;
    std::unique_ptr<ScRuntime> rt;
    std::unique_ptr<ScVirtualStack> st;
    std::vector<ScFn> text;
    std::vector<ScUnalignedEntry> un;
    ScDataResolver resolver;
    std::map<std::string, uint64_t> imp;
};
Env g;
CpuCtx g_main;

void unaligned_dummy(CpuCtx *) { std::abort(); }

uint64_t imp_opt(const char *name) {
    auto it = g.imp.find(name);
    if (it != g.imp.end()) return it->second;
    uint64_t a = 0;
    for (uint32_t id = 0; id < g.l->import_count(); ++id)
        if (!g.l->import_is_data(id) && g.l->import_name(id) == name) a = g.l->import_slot_host(id);
    if (a) g.imp[name] = a;
    return a;
}
uint64_t imp(const char *name) {
    const uint64_t a = imp_opt(name);
    if (!a) {
        std::fprintf(stderr, "import %s inexistente\n", name);
        std::exit(1);
    }
    return a;
}

uint64_t guest_slot(const char *name, ScFn fn) {
    const uint64_t a = g.l->alloc_dlsym_slot(name);
    const int32_t idx = g.l->resolve_dlsym_slot(a);
    std::string err;
    if (a == 0 || idx < 0 || !g.rt->register_dlsym_slot(static_cast<uint32_t>(idx), fn, &err)) {
        std::fprintf(stderr, "dlsym slot %s: %s\n", name, err.c_str());
        std::exit(1);
    }
    return a;
}

/* "call" guest: empurra o retorno fictício, despacha e confere a emulação do `ret`. */
void call(CpuCtx *c, uint64_t addr) {
    const uint64_t rsp = c->rsp;
    sc_push64(c, kRet);
    sc_dispatch(c, addr);
    CHECK_EQ(c->rsp, rsp);
}
/* Import do binário pela faixa de imports; shim fora dela (ex.: _dlerror, alcançável por dlsym) direto. */
void callf(CpuCtx *c, const char *name) {
    if (const uint64_t a = imp_opt(name)) return call(c, a);
    const ScFn f = sc_shims_find(name);
    if (!f) {
        std::fprintf(stderr, "shim %s inexistente\n", name);
        std::exit(1);
    }
    const uint64_t rsp = c->rsp;
    sc_push64(c, kRet);
    f(c);
    CHECK_EQ(c->rsp, rsp);
}

void init_ctx(CpuCtx &c, uint64_t top) {
    c = CpuCtx{};
    c.image_base_host = g.l ? reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(g.l->base_host())) : nullptr;
    c.rsp = (top - 4096) & ~uint64_t(15);
}
void reset_main() {
    const uint64_t top = g.st->top();
    const uint32_t mx = g_main.mxcsr;
    init_ctx(g_main, top);
    g_main.mxcsr = mx;
}

std::vector<std::vector<std::string>> read_tsv(const std::string &path) {
    std::vector<std::vector<std::string>> rows;
    std::ifstream f(path);
    std::string line;
    bool header = true;
    while (std::getline(f, line)) {
        if (header) {
            header = false;
            continue;
        }
        std::vector<std::string> cols;
        std::stringstream ss(line);
        std::string c;
        while (std::getline(ss, c, '\t')) cols.push_back(c);
        if (!cols.empty()) rows.push_back(cols);
    }
    return rows;
}

/* ---- argumentos de chamada (direta e va_list) ---------------------------------------------------- */

struct VArg {
    int kind; // 0 INTEGER, 1 SSE (double), 2 X87 (long double, valor em d)
    uint64_t u;
    double d;
};
VArg I(uint64_t v) { return {0, v, 0}; }
VArg Pt(const void *p) { return {0, A(p), 0}; }
VArg D(double d) { return {1, 0, d}; }
VArg LD(double d) { return {2, 0, d}; }

void set_gpr(CpuCtx &c, unsigned i, uint64_t v) {
    switch (i) {
    case 0: c.rdi = v; break;
    case 1: c.rsi = v; break;
    case 2: c.rdx = v; break;
    case 3: c.rcx = v; break;
    case 4: c.r8 = v; break;
    default: c.r9 = v; break;
    }
}
void store_f80(uint64_t a, double d) {
    const ScF80 f = sc_f64_to_f80(std::bit_cast<uint64_t>(d));
    st<uint64_t>(a, f.mant);
    st<uint16_t>(a + 8, f.se);
    st<uint16_t>(a + 10, 0);
    st<uint32_t>(a + 12, 0);
}

/* Prepara uma chamada direta SysV: GPR/XMM e a área de argumentos de pilha em rsp (antes do call). */
void setup_call(CpuCtx &c, const std::vector<VArg> &args) {
    reset_main();
    c = g_main;
    const uint64_t S = (g.st->top() - 16384) & ~uint64_t(15);
    uint64_t off = 0;
    unsigned gi = 0, fi = 0;
    for (const VArg &a : args) {
        if (a.kind == 0) {
            if (gi < 6) set_gpr(c, gi++, a.u);
            else {
                st<uint64_t>(S + off, a.u);
                off += 8;
            }
        } else if (a.kind == 1) {
            if (fi < 8) {
                c.xmm[fi] = ScXmm{};
                c.xmm[fi++].f64[0] = a.d;
            } else {
                st<double>(S + off, a.d);
                off += 8;
            }
        } else {
            off = (off + 15) & ~uint64_t(15);
            store_f80(S + off, a.d);
            off += 16;
        }
    }
    c.rsp = S;
    c.rax = fi;
}

/* va_list x86_64 de 24 B na memória guest + reg_save_area (176 B) + overflow_arg_area. */
struct alignas(16) GuestVa {
    uint8_t reg_save[176];
    uint64_t overflow[64];
    uint8_t va[24];
    uint32_t gp_offset() const { return ld<uint32_t>(A(va)); }
    uint32_t fp_offset() const { return ld<uint32_t>(A(va) + 4); }
    uint64_t overflow_area() const { return ld<uint64_t>(A(va) + 8); }
};
/* gp_fixed/fp_fixed: registradores já usados pelos argumentos fixos da função variádica guest. */
uint64_t build_va(GuestVa &v, unsigned gp_fixed, unsigned fp_fixed, const std::vector<VArg> &args) {
    std::memset(&v, 0xEE, sizeof v);
    unsigned gp = gp_fixed, fp = fp_fixed;
    uint64_t off = 0;
    for (const VArg &a : args) {
        if (a.kind == 0) {
            if (gp < 6) st<uint64_t>(A(v.reg_save) + gp++ * 8, a.u);
            else {
                st<uint64_t>(A(v.overflow) + off, a.u);
                off += 8;
            }
        } else if (a.kind == 1) {
            if (fp < 8) st<double>(A(v.reg_save) + 48 + fp++ * 16, a.d);
            else {
                st<double>(A(v.overflow) + off, a.d);
                off += 8;
            }
        } else {
            off = (off + 15) & ~uint64_t(15);
            store_f80(A(v.overflow) + off, a.d);
            off += 16;
        }
    }
    st<uint32_t>(A(v.va), gp_fixed * 8);
    st<uint32_t>(A(v.va) + 4, 48 + fp_fixed * 16);
    st<uint64_t>(A(v.va) + 8, A(v.overflow));
    st<uint64_t>(A(v.va) + 16, A(v.reg_save));
    return off; // bytes de overflow usados
}

/* ======================================================================================== 1 ===== */

void test_coverage() {
    std::printf("[1] cobertura de registro no SimCitysub real\n");
    const ScLoadStats &s = g.l->stats();
    CHECK_EQ(s.data_imports_dummy, 0u);
    CHECK_EQ(s.data_imports_resolved, s.data_imports);
    CHECK_EQ(s.data_imports, 86u);

    // 86/86 imports de dado de data_imports.tsv resolvidos com objeto
    const auto data = read_tsv(std::string(g_phase0) + "/data_imports.tsv");
    uint32_t data_ok = 0;
    for (const auto &r : data) {
        if (g.resolver(r[0], 0) != 0) ++data_ok;
        else std::fprintf(stderr, "FALTANDO dado: %s\n", r[0].c_str());
    }
    CHECK_EQ(data.size(), size_t(86));
    CHECK_EQ(data_ok, 86u);

    // 100% dos imports de libSystem.B.dylib e libc++.1.dylib
    const auto rows = read_tsv(std::string(g_phase0) + "/imports.tsv");
    std::map<std::string, std::pair<uint32_t, uint32_t>> fn_cnt, data_cnt; // lib → (registrados, total)
    for (const auto &r : rows) {
        if (r.size() < 3) continue;
        const std::string &name = r[0], &lib = r[1], &kind = r[2];
        if (lib != "libSystem.B.dylib" && lib != "libc++.1.dylib") continue;
        if (kind == "funcao") {
            auto &c = fn_cnt[lib];
            ++c.second;
            const uint64_t a = imp(name.c_str());
            const int64_t slot = g.rt->import_slot_of(a);
            if (slot >= 0 && g.rt->import_shim(static_cast<uint32_t>(slot)) != nullptr) ++c.first;
            else std::fprintf(stderr, "FALTANDO shim: %s (%s)\n", name.c_str(), lib.c_str());
        } else {
            auto &c = data_cnt[lib];
            ++c.second;
            if (g.resolver(name, 0) != 0) ++c.first;
            else std::fprintf(stderr, "FALTANDO dado: %s (%s)\n", name.c_str(), lib.c_str());
        }
    }
    for (const char *lib : {"libSystem.B.dylib", "libc++.1.dylib"}) {
        const auto f = fn_cnt[lib], d = data_cnt[lib];
        std::printf("    %-18s função %u/%u + dado %u/%u = %u/%u\n", lib, f.first, f.second, d.first, d.second, f.first + d.first,
                    f.second + d.second);
        CHECK_EQ(f.first, f.second);
        CHECK_EQ(d.first, d.second);
    }
    CHECK_EQ(fn_cnt["libSystem.B.dylib"].second + data_cnt["libSystem.B.dylib"].second, 334u);
    CHECK_EQ(fn_cnt["libc++.1.dylib"].second + data_cnt["libc++.1.dylib"].second, 21u);
    std::printf("    dados: %u/86; tabela de shims: %zu entradas\n", data_ok, sc_shims_table_size());

    // vtables sintéticas: slot +0x10 na faixa de imports (D3)
    const uint64_t vte = g.resolver("__ZTVSt9exception", 0);
    CHECK_EQ(ld<uint64_t>(vte + 0x10), imp("__ZNSt9exceptionD1Ev"));
    const uint64_t lo = g.l->import_region_host(), hi = g.l->import_region_end_host();
    for (int i = 2; i < 5; ++i) CHECK(ld<uint64_t>(vte + 8 * i) >= lo && ld<uint64_t>(vte + 8 * i) < hi);
    const uint64_t vtc = g.resolver("__ZTVN10__cxxabiv117__class_type_infoE", 0);
    CHECK(ld<uint64_t>(vtc + 0x10) >= lo && ld<uint64_t>(vtc + 0x10) < hi);
    // dados resolvidos pelo loader = objetos do resolver
    for (uint32_t id = 0; id < g.l->import_count(); ++id) {
        if (!g.l->import_is_data(id)) continue;
        const std::string n(g.l->import_name(id));
        if (g.l->data_import_address(id)) CHECK_EQ(g.l->data_import_address(id), g.resolver(n, id));
    }
    CHECK_EQ(ld<uint64_t>(g.resolver("___stack_chk_guard", 0)), 0x5C57AC0C0DE12345ull);
    CHECK(ld<FILE *>(g.resolver("___stdoutp", 0)) == stdout);
    CHECK(ld<FILE *>(g.resolver("___stderrp", 0)) == stderr);
    CHECK(ld<FILE *>(g.resolver("___stdinp", 0)) == stdin);
    // ctype inline do guest: __runetype['7'] tem _CTYPE_D (0x400)
    CHECK((ld<uint32_t>(g.resolver("__DefaultRuneLocale", 0) + 60 + 4 * '7') & 0x400u) != 0);
}

/* ======================================================================================== 2 ===== */

std::string cstr(uint64_t p) { return std::string(P<const char>(p)); }

void test_variadic() {
    std::printf("[2] variádicos portáteis (D6)\n");
    CpuCtx c;
    char buf[512];

    // snprintf direto: > 6 GPR e > 8 XMM (spill na pilha), mistura e posicionais
    {
        const char *fmt = "%d|%5.2f|%-6s|%x|%lld|%c|%%|%08.3e|%hhd|%hu|%zu|%+d|%#o|%.3s|%g|%f|%f|%f|%f|%f|%f|%Lf";
        std::memset(buf, 0, sizeof buf);
        setup_call(c, {Pt(buf), I(sizeof buf), Pt(fmt), I(uint64_t(int64_t(-42))), D(3.14159), Pt("ab"), I(0xBEEF),
                       I(uint64_t(-1234567890123ll)), I('Z'), D(12345.678), I(0x1FF), I(0x12345), I(77), I(5), I(8), Pt("xyzw"),
                       D(0.0001), D(1.5), D(2.5), D(3.5), D(4.5), D(5.5), D(6.5), LD(3.25)});
        callf(&c, "_snprintf");
        char exp[512];
        std::snprintf(exp, sizeof exp, fmt, -42, 3.14159, "ab", 0xBEEF, -1234567890123ll, 'Z', 12345.678, static_cast<signed char>(0x1FF),
                      static_cast<unsigned short>(0x12345), size_t(77), 5, 8, "xyzw", 0.0001, 1.5, 2.5, 3.5, 4.5, 5.5, 6.5, 3.25L);
        CHECK_STR(buf, exp);
        CHECK_EQ(int32_t(c.rax), int32_t(std::strlen(exp)));
    }
    // posicionais, * e .*
    {
        const char *fmt = "%2$s-%1$d-%3$*4$d|";
        setup_call(c, {Pt(buf), I(sizeof buf), Pt(fmt), I(7), Pt("sete"), I(9), I(5)});
        callf(&c, "_snprintf");
        CHECK_STR(buf, "sete-7-    9|");
        setup_call(c, {Pt(buf), I(sizeof buf), Pt("[%*d][%-*d][%.*f]"), I(6), I(42), I(4), I(7), I(3), D(2.0 / 3.0)});
        callf(&c, "_snprintf");
        CHECK_STR(buf, "[    42][7   ][0.667]");
    }
    // truncamento do snprintf
    {
        std::memset(buf, 'Q', 16);
        setup_call(c, {Pt(buf), I(5), Pt("%s"), Pt("abcdefgh")});
        callf(&c, "_snprintf");
        CHECK_EQ(int32_t(c.rax), 8);
        CHECK_STR(buf, "abcd");
    }
    // sprintf com %n e %ls / %p / NULL
    {
        int n = -1;
        const wchar_t *w = L"wide";
        setup_call(c, {Pt(buf), Pt("abc%n|%ls|%p|%s"), Pt(&n), Pt(w), Pt(reinterpret_cast<void *>(0x1234)), Pt(nullptr)});
        callf(&c, "_sprintf");
        CHECK_EQ(n, 3);
        char exp[128];
        std::snprintf(exp, sizeof exp, "abc|wide|%p|(null)", reinterpret_cast<void *>(0x1234));
        CHECK_STR(buf, exp);
    }
    // asprintf pelo malloc guest
    {
        uint64_t out = 0;
        setup_call(c, {Pt(&out), Pt("%s=%d"), Pt("resposta"), I(42)});
        callf(&c, "_asprintf");
        CHECK_EQ(int32_t(c.rax), 11);
        CHECK(out != 0);
        if (out) {
            CHECK_STR(cstr(out), "resposta=42");
            sc_guest_free(out);
        }
    }
    // vsnprintf com va_list x86_64 real (24 B) na memória guest, > 6 GPR + > 8 XMM + long double
    {
        GuestVa v;
        std::vector<VArg> args;
        for (int i = 1; i <= 8; ++i) args.push_back(I(uint64_t(i)));
        for (int i = 0; i < 10; ++i) args.push_back(D(1.5 + i));
        args.push_back(Pt("fim"));
        args.push_back(LD(2.5));
        const uint64_t ov = build_va(v, 3, 0, args);
        const char *fmt = "%d %d %d %d %d %d %d %d | %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f %.1f | %s %Lf";
        setup_call(c, {Pt(buf), I(sizeof buf), Pt(fmt), Pt(v.va)});
        callf(&c, "_vsnprintf");
        CHECK_STR(buf, "1 2 3 4 5 6 7 8 | 1.5 2.5 3.5 4.5 5.5 6.5 7.5 8.5 9.5 10.5 | fim 2.500000");
        // a va_list foi atualizada como pelo libc x86
        CHECK_EQ(v.gp_offset(), 48u);
        CHECK_EQ(v.fp_offset(), 176u);
        CHECK_EQ(v.overflow_area(), A(v.overflow) + ov);
    }
    // vfprintf para um FILE do host
    {
        FILE *f = std::tmpfile();
        GuestVa v;
        build_va(v, 2, 0, {I(123), D(0.5), Pt("ok")});
        setup_call(c, {Pt(f), Pt("%d %.2f %s\n"), Pt(v.va)});
        callf(&c, "_vfprintf");
        CHECK_EQ(int32_t(c.rax), 12);
        std::rewind(f);
        char line[64] = {};
        CHECK(std::fgets(line, sizeof line, f) != nullptr);
        CHECK_STR(line, "123 0.50 ok\n");
        std::fclose(f);
    }
    // sscanf direto: 7 ponteiros (4 em registrador, 3 na pilha)
    {
        int i = 0;
        long l = 0;
        double d = 0;
        char s[32] = {};
        unsigned x = 0;
        float fl = 0;
        char ch = 0;
        setup_call(c, {Pt("42 -7 3.5 hello 0x1f 2.25 x"), Pt("%d %ld %lf %s %x %f %c"), Pt(&i), Pt(&l), Pt(&d), Pt(s), Pt(&x),
                       Pt(&fl), Pt(&ch)});
        callf(&c, "_sscanf");
        CHECK_EQ(int32_t(c.rax), 7);
        CHECK_EQ(i, 42);
        CHECK_EQ(l, -7);
        CHECK(d == 3.5);
        CHECK_STR(s, "hello");
        CHECK_EQ(x, 0x1Fu);
        CHECK(fl == 2.25f);
        CHECK_EQ(ch, 'x');
    }
    // supressão, conjunto, %n, falha de casamento e EOF
    {
        int a = 0, n = 0;
        char w[16] = {};
        setup_call(c, {Pt("  99 77abc;rest"), Pt("%*d %d%[a-z]%n"), Pt(&a), Pt(w), Pt(&n)});
        callf(&c, "_sscanf");
        CHECK_EQ(int32_t(c.rax), 2);
        CHECK_EQ(a, 77);
        CHECK_STR(w, "abc");
        CHECK_EQ(n, 10);
        setup_call(c, {Pt("12 zz"), Pt("%d %d"), Pt(&a), Pt(&n)});
        callf(&c, "_sscanf");
        CHECK_EQ(int32_t(c.rax), 1);
        setup_call(c, {Pt("   "), Pt("%d"), Pt(&a)});
        callf(&c, "_sscanf");
        CHECK_EQ(int32_t(c.rax), -1);
        long double ldv = 0;
        uint8_t f80[16] = {};
        setup_call(c, {Pt("6.5"), Pt("%Lf"), Pt(f80)});
        callf(&c, "_sscanf");
        CHECK_EQ(int32_t(c.rax), 1);
        const ScF80 e = sc_f64_to_f80(std::bit_cast<uint64_t>(6.5));
        CHECK_EQ(ld<uint64_t>(A(f80)), e.mant);
        CHECK_EQ(ld<uint16_t>(A(f80) + 8), e.se);
        (void)ldv;
    }
    // vsscanf com va_list (ponteiros em registrador salvo e no overflow)
    {
        int v1 = 0, v2 = 0, v3 = 0, v4 = 0, v5 = 0, v6 = 0;
        GuestVa v;
        build_va(v, 2, 0, {Pt(&v1), Pt(&v2), Pt(&v3), Pt(&v4), Pt(&v5), Pt(&v6)});
        setup_call(c, {Pt("1 2 3 4 5 6"), Pt("%d %d %d %d %d %d"), Pt(v.va)});
        callf(&c, "_vsscanf");
        CHECK_EQ(int32_t(c.rax), 6);
        CHECK(v1 == 1 && v2 == 2 && v3 == 3 && v4 == 4 && v5 == 5 && v6 == 6);
        CHECK_EQ(v.gp_offset(), 48u);
        CHECK_EQ(v.overflow_area(), A(v.overflow) + 16);
    }
    // open (modo em edx) / fcntl / ioctl (argumento opcional em rdx)
    {
        char path[] = "/tmp/sc_shims_open_XXXXXX";
        const int tfd = ::mkstemp(path);
        ::close(tfd);
        ::unlink(path);
        setup_call(c, {Pt(path), I(O_CREAT | O_RDWR | O_EXCL), I(0640)});
        callf(&c, "_open");
        const int fd = int32_t(c.rax);
        CHECK(fd >= 0);
        struct stat sb;
        CHECK(::fstat(fd, &sb) == 0 && (sb.st_mode & 0777) == 0640);
        setup_call(c, {I(uint64_t(fd)), I(F_SETFD), I(FD_CLOEXEC)});
        callf(&c, "_fcntl");
        CHECK_EQ(int32_t(c.rax), 0);
        setup_call(c, {I(uint64_t(fd)), I(F_GETFD)});
        callf(&c, "_fcntl");
        CHECK_EQ(int32_t(c.rax), FD_CLOEXEC);
        int avail = -1;
        setup_call(c, {I(uint64_t(fd)), I(FIONREAD), Pt(&avail)});
        callf(&c, "_ioctl");
        CHECK_EQ(int32_t(c.rax), 0);
        CHECK_EQ(avail, 0);
        ::close(fd);
        ::unlink(path);
    }
}

/* ======================================================================================== 3 ===== */

void test_osatomic() {
    std::printf("[3] OSAtomic* seq_cst (D5)\n");
    alignas(8) int32_t v32 = 0;
    alignas(8) int64_t v64 = 0;
    CpuCtx c;
    setup_call(c, {I(5), Pt(&v32)});
    callf(&c, "_OSAtomicAdd32");
    CHECK_EQ(int32_t(c.rax), 5); // devolve o valor NOVO
    setup_call(c, {I(uint64_t(-2)), Pt(&v32)});
    callf(&c, "_OSAtomicAdd32Barrier");
    CHECK_EQ(int32_t(c.rax), 3);
    CHECK_EQ(c.rax >> 32, 0u); // int em eax, 32 bits altos zerados
    setup_call(c, {I(0x100000000ull), Pt(&v64)});
    callf(&c, "_OSAtomicAdd64");
    CHECK_EQ(c.rax, 0x100000000ull);
    setup_call(c, {I(3), I(10), Pt(&v32)});
    callf(&c, "_OSAtomicCompareAndSwap32");
    CHECK_EQ(c.rax, 1u);
    CHECK_EQ(v32, 10);
    setup_call(c, {I(3), I(11), Pt(&v32)});
    callf(&c, "_OSAtomicCompareAndSwap32");
    CHECK_EQ(c.rax, 0u);
    setup_call(c, {I(0x100000000ull), I(7), Pt(&v64)});
    callf(&c, "_OSAtomicCompareAndSwap64");
    CHECK_EQ(c.rax, 1u);
    CHECK_EQ(v64, 7);

    // 4 threads × 50.000 de cada operação, cada uma com seu CpuCtx e pilha
    constexpr int kThreads = 4, kIters = 50000;
    alignas(8) int32_t add32 = 0, add32b = 0, cas32 = 0;
    alignas(8) int64_t add64 = 0, cas64 = 0;
    const uint64_t f_add32 = imp("_OSAtomicAdd32"), f_add32b = imp("_OSAtomicAdd32Barrier"), f_add64 = imp("_OSAtomicAdd64"),
                   f_cas32 = imp("_OSAtomicCompareAndSwap32"), f_cas64 = imp("_OSAtomicCompareAndSwap64");
    std::vector<std::thread> ts;
    std::atomic<int> bad{0};
    for (int t = 0; t < kThreads; ++t) {
        ts.emplace_back([&] {
            alignas(16) uint64_t stk[256];
            CpuCtx tc{};
            for (int i = 0; i < kIters; ++i) {
                tc.rsp = A(&stk[200]);
                tc.rdi = 1, tc.rsi = A(&add32);
                sc_push64(&tc, kRet);
                sc_dispatch(&tc, f_add32);
                tc.rdi = 1, tc.rsi = A(&add32b);
                sc_push64(&tc, kRet);
                sc_dispatch(&tc, f_add32b);
                tc.rdi = 1, tc.rsi = A(&add64);
                sc_push64(&tc, kRet);
                sc_dispatch(&tc, f_add64);
                for (;;) {
                    const int32_t old = __atomic_load_n(&cas32, __ATOMIC_RELAXED);
                    tc.rdi = uint32_t(old), tc.rsi = uint32_t(old + 1), tc.rdx = A(&cas32);
                    sc_push64(&tc, kRet);
                    sc_dispatch(&tc, f_cas32);
                    if (tc.rax == 1) break;
                    if (tc.rax != 0) ++bad;
                }
                for (;;) {
                    const int64_t old = __atomic_load_n(&cas64, __ATOMIC_RELAXED);
                    tc.rdi = uint64_t(old), tc.rsi = uint64_t(old + 1), tc.rdx = A(&cas64);
                    sc_push64(&tc, kRet);
                    sc_dispatch(&tc, f_cas64);
                    if (tc.rax == 1) break;
                    if (tc.rax != 0) ++bad;
                }
                if (tc.rsp != A(&stk[200])) ++bad;
            }
        });
    }
    for (auto &t : ts) t.join();
    CHECK_EQ(add32, kThreads * kIters);
    CHECK_EQ(add32b, kThreads * kIters);
    CHECK_EQ(add64, int64_t(kThreads) * kIters);
    CHECK_EQ(cas32, kThreads * kIters);
    CHECK_EQ(cas64, int64_t(kThreads) * kIters);
    CHECK_EQ(bad.load(), 0);
    std::printf("    %d threads × %d: Add32=%d Add32Barrier=%d Add64=%lld CAS32=%d CAS64=%lld\n", kThreads, kIters, add32, add32b,
                static_cast<long long>(add64), cas32, static_cast<long long>(cas64));
}

/* ======================================================================================== 4 ===== */

std::atomic<uint32_t> g_thr_mxcsr{0};
std::atomic<uint64_t> g_thr_arg{0}, g_thr_stackaddr{0}, g_thr_stacksize{0}, g_thr_rsp{0}, g_thr_x87{0};
std::atomic<uint64_t> g_key{0}, g_dtor_value{0};
std::atomic<int> g_dtor_calls{0};
std::atomic<uint32_t> g_dtor_mxcsr{0};

// start_routine guest: lê estado, consulta a pilha guest e TSD pelos shims, devolve rax.
void guest_thread_main(CpuCtx *c) {
    g_thr_mxcsr = c->mxcsr;
    g_thr_x87 = c->x87_cw;
    g_thr_arg = c->rdi;
    g_thr_rsp = c->rsp;
    callf(c, "_pthread_self");
    const uint64_t self = c->rax;
    c->rdi = self;
    callf(c, "_pthread_get_stackaddr_np");
    g_thr_stackaddr = c->rax;
    c->rdi = self;
    callf(c, "_pthread_get_stacksize_np");
    g_thr_stacksize = c->rax;
    c->rdi = g_key.load();
    c->rsi = 0xD00DFEEDull;
    callf(c, "_pthread_setspecific");
    c->mxcsr = 0x9F80; // a thread pode mudar o próprio MXCSR (o destrutor vê o da thread)
    c->rax = 0x1234ABCDull;
    c->rsp += 8;
}
void guest_key_dtor(CpuCtx *c) {
    ++g_dtor_calls;
    g_dtor_value = c->rdi;
    g_dtor_mxcsr = c->mxcsr;
    c->rsp += 8;
}
void guest_thread_exit(CpuCtx *c) {
    g_thr_rsp = c->rsp;
    c->rdi = 0x55;
    callf(c, "_pthread_exit");
    std::abort(); // não volta
}

void test_threads() {
    std::printf("[4] pthread_create com CpuCtx/pilha guest (D6/D2)\n");
    const uint64_t start = guest_slot("test:thread_main", guest_thread_main);
    const uint64_t dtor = guest_slot("test:key_dtor", guest_key_dtor);
    const uint64_t texit = guest_slot("test:thread_exit", guest_thread_exit);
    CpuCtx c;
    uint64_t key = 0;
    setup_call(c, {Pt(&key), I(dtor)});
    callf(&c, "_pthread_key_create");
    CHECK_EQ(int32_t(c.rax), 0);
    g_key = key;

    // pai com FTZ+DAZ (0x9F80): a thread nova nasce com 0x1F80 (D2)
    uint64_t tid = 0, retv = 0;
    setup_call(c, {Pt(&tid), I(0), I(start), I(0x77)});
    c.mxcsr = 0x9F80;
    callf(&c, "_pthread_create");
    CHECK_EQ(int32_t(c.rax), 0);
    CHECK_EQ(c.mxcsr, 0x9F80u);
    setup_call(c, {I(tid), Pt(&retv)});
    callf(&c, "_pthread_join");
    CHECK_EQ(int32_t(c.rax), 0);
    CHECK_EQ(retv, 0x1234ABCDull);
    CHECK_EQ(g_thr_mxcsr.load(), 0x1F80u);
    CHECK_EQ(g_thr_x87.load(), 0x037Fu);
    CHECK_EQ(g_thr_arg.load(), 0x77u);
    CHECK_EQ(g_thr_stacksize.load(), uint64_t(ScVirtualStack::kDefaultSize));
    CHECK(g_thr_rsp < g_thr_stackaddr && g_thr_rsp >= g_thr_stackaddr - g_thr_stacksize);
    CHECK_EQ(g_thr_stackaddr - g_thr_rsp, 8u); // topo - endereço de retorno empurrado
    CHECK_EQ(g_dtor_calls.load(), 1);
    CHECK_EQ(g_dtor_value.load(), 0xD00DFEEDull);
    CHECK_EQ(g_dtor_mxcsr.load(), 0x9F80u);

    // pthread_attr_setstack: a pilha guest é a memória dada pelo guest (página de 4 KB do guest)
    alignas(16) static uint8_t attr[64];
    const size_t gsz = 256 * 1024;
    void *gstack = ::mmap(nullptr, gsz, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    setup_call(c, {Pt(attr)});
    callf(&c, "_pthread_attr_init");
    setup_call(c, {Pt(attr), I(64 * 1024 + 4096)}); // múltiplo de 4 KB (válido no guest, não em 16 KB)
    callf(&c, "_pthread_attr_setstacksize");
    CHECK_EQ(int32_t(c.rax), 0);
    setup_call(c, {Pt(attr), I(1000)});
    callf(&c, "_pthread_attr_setstacksize");
    CHECK_EQ(int32_t(c.rax), EINVAL);
    setup_call(c, {Pt(attr), Pt(gstack), I(gsz)});
    callf(&c, "_pthread_attr_setstack");
    CHECK_EQ(int32_t(c.rax), 0);
    g_dtor_calls = 0;
    setup_call(c, {Pt(&tid), Pt(attr), I(start), I(0x88)});
    callf(&c, "_pthread_create");
    CHECK_EQ(int32_t(c.rax), 0);
    setup_call(c, {I(tid), Pt(&retv)});
    callf(&c, "_pthread_join");
    CHECK_EQ(retv, 0x1234ABCDull);
    CHECK_EQ(g_thr_arg.load(), 0x88u);
    CHECK_EQ(g_thr_stackaddr.load(), A(gstack) + gsz);
    CHECK_EQ(g_thr_stacksize.load(), uint64_t(gsz));
    CHECK(g_thr_rsp >= A(gstack) && g_thr_rsp < A(gstack) + gsz);
    CHECK_EQ(g_dtor_calls.load(), 1);
    setup_call(c, {Pt(attr)});
    callf(&c, "_pthread_attr_destroy");
    ::munmap(gstack, gsz);

    // pthread_exit dentro da thread guest → valor no join
    setup_call(c, {Pt(&tid), I(0), I(texit), I(0)});
    callf(&c, "_pthread_create");
    setup_call(c, {I(tid), Pt(&retv)});
    callf(&c, "_pthread_join");
    CHECK_EQ(retv, 0x55u);

    // a thread principal (ligada por sc_shims_bind_thread) vê a própria pilha guest
    setup_call(c, {});
    callf(&c, "_pthread_self");
    const uint64_t self = c.rax;
    setup_call(c, {I(self)});
    callf(&c, "_pthread_get_stackaddr_np");
    CHECK_EQ(c.rax, g.st->top());

    setup_call(c, {I(key)});
    callf(&c, "_pthread_key_delete");
    CHECK_EQ(int32_t(c.rax), 0);
}

/* ======================================================================================== 5 ===== */

std::atomic<uint64_t> g_cmp_calls{0};
void guest_cmp_int(CpuCtx *c) {
    ++g_cmp_calls;
    const int32_t a = ld<int32_t>(c->rdi), b = ld<int32_t>(c->rsi);
    c->rax = uint32_t(a < b ? -1 : a > b ? 1 : 0);
    c->rcx = c->rdx = c->r8 = 0xBADBADull; // suja caller-saved
    c->rsp += 8;
}
std::atomic<uint64_t> g_replaced{0};
void guest_replace(CpuCtx *c) {
    g_replaced = c->rdi;
    c->rsp += 8;
}
std::atomic<int> g_sig_calls{0};
std::atomic<uint64_t> g_sig_rdi{0}, g_sig_rsp{0};
void guest_sig_handler(CpuCtx *c) {
    ++g_sig_calls;
    g_sig_rdi = c->rdi;
    g_sig_rsp = c->rsp;
    c->rax = 0x5151;
    c->rsp += 8;
}
void stage4_symbol(CpuCtx *c) {
    c->rax = 0xE4E4;
    c->rsp += 8;
}
std::atomic<int> g_copy_calls{0}, g_dispose_calls{0};
std::atomic<uint64_t> g_copy_dst{0}, g_copy_src{0};
void guest_block_copy(CpuCtx *c) {
    ++g_copy_calls;
    g_copy_dst = c->rdi;
    g_copy_src = c->rsi;
    c->rsp += 8;
}
void guest_block_dispose(CpuCtx *c) {
    ++g_dispose_calls;
    c->rsp += 8;
}

void test_callbacks() {
    std::printf("[5] callbacks (D4): qsort, guards, dlsym, hash_search, sinais, blocks\n");
    CpuCtx c;
    // qsort com comparador guest
    std::vector<int32_t> arr(1000);
    uint32_t seed = 12345;
    for (auto &x : arr) {
        seed = seed * 1103515245u + 12345u;
        x = int32_t(seed >> 8) - (1 << 22);
    }
    std::vector<int32_t> exp = arr;
    std::sort(exp.begin(), exp.end());
    const uint64_t cmp = guest_slot("test:cmp_int", guest_cmp_int);
    setup_call(c, {Pt(arr.data()), I(arr.size()), I(4), I(cmp)});
    const uint64_t rbx = c.rbx = 0x1111, r12 = c.r12 = 0x2222;
    callf(&c, "_qsort");
    CHECK(arr == exp);
    CHECK(g_cmp_calls.load() > 1000);
    CHECK_EQ(c.rbx, rbx);
    CHECK_EQ(c.r12, r12);
    // qsort com o import strcmp (na faixa de imports): função host direto, sem passar pelo guest
    char names[6][8] = {"pera", "uva", "abacate", "kiwi", "banana", "caju"};
    const uint64_t before = g_cmp_calls.load();
    setup_call(c, {Pt(names), I(6), I(8), I(imp("_strcmp"))});
    callf(&c, "_qsort");
    CHECK_STR(names[0], "abacate");
    CHECK_STR(names[1], "banana");
    CHECK_STR(names[5], "uva");
    CHECK_EQ(g_cmp_calls.load(), before);

    // ___cxa_guard_acquire/release sob concorrência
    {
        alignas(8) static uint64_t guard = 0;
        std::atomic<int> winners{0}, inits{0}, saw_init{0}, go{0};
        const uint64_t f_acq = imp("___cxa_guard_acquire"), f_rel = imp("___cxa_guard_release");
        std::vector<std::thread> ts;
        for (int t = 0; t < 8; ++t) {
            ts.emplace_back([&] {
                alignas(16) uint64_t stk[256];
                CpuCtx tc{};
                tc.rsp = A(&stk[200]);
                while (!go.load()) std::this_thread::yield();
                tc.rdi = A(&guard);
                sc_push64(&tc, kRet);
                sc_dispatch(&tc, f_acq);
                if (uint32_t(tc.rax) == 1) {
                    ++winners;
                    std::this_thread::sleep_for(std::chrono::milliseconds(30));
                    ++inits;
                    tc.rdi = A(&guard);
                    sc_push64(&tc, kRet);
                    sc_dispatch(&tc, f_rel);
                } else if (inits.load() == 1) {
                    ++saw_init;
                }
            });
        }
        go = 1;
        for (auto &t : ts) t.join();
        CHECK_EQ(winners.load(), 1);
        CHECK_EQ(inits.load(), 1);
        CHECK_EQ(saw_init.load(), 7);
        CHECK_EQ(guard & 0xFF, 1u);
        setup_call(c, {Pt(&guard)});
        callf(&c, "___cxa_guard_acquire");
        CHECK_EQ(uint32_t(c.rax), 0u);
        alignas(8) static uint64_t g2 = 0;
        setup_call(c, {Pt(&g2)});
        callf(&c, "___cxa_guard_acquire");
        CHECK_EQ(uint32_t(c.rax), 1u);
        setup_call(c, {Pt(&g2)});
        callf(&c, "___cxa_guard_abort");
        setup_call(c, {Pt(&g2)});
        callf(&c, "___cxa_guard_acquire");
        CHECK_EQ(uint32_t(c.rax), 1u); // abortado → outro inicializa
        setup_call(c, {Pt(&g2)});
        callf(&c, "___cxa_guard_release");
        CHECK_EQ(g2 & 0xFF, 1u);
    }

    // dlopen/dlsym: slots sintéticos estáveis na faixa de imports
    {
        const uint64_t lo = g.l->import_region_host(), hi = g.l->import_region_end_host();
        setup_call(c, {Pt("EAWebKit.so"), I(1)});
        callf(&c, "_dlopen");
        const uint64_t h = c.rax;
        CHECK(h != 0);
        setup_call(c, {I(h), Pt("EAWebKitCreateView")});
        callf(&c, "_dlsym");
        const uint64_t s1 = c.rax;
        CHECK(s1 >= lo && s1 < hi);
        setup_call(c, {I(h), Pt("EAWebKitCreateView")});
        callf(&c, "_dlsym");
        CHECK_EQ(c.rax, s1);
        setup_call(c, {I(1), I(2)});
        c.rax = 0x777;
        call(&c, s1); // stub neutro
        CHECK_EQ(c.rax, 0u);
        setup_call(c, {I(h), Pt("strlen")});
        callf(&c, "_dlsym");
        CHECK_EQ(c.rax, imp("_strlen"));
        sc_shims_set_dlsym_handler([](std::string_view s) -> ScFn { return s == "gglib_stage4" ? stage4_symbol : nullptr; });
        setup_call(c, {I(h), Pt("gglib_stage4")});
        callf(&c, "_dlsym");
        const uint64_t s2 = c.rax;
        CHECK(s2 >= lo && s2 < hi && s2 != s1);
        setup_call(c, {});
        call(&c, s2);
        CHECK_EQ(c.rax, 0xE4E4u);
        sc_shims_set_dlsym_handler(nullptr);
        setup_call(c, {Pt("/nao/existe/libx.dylib"), I(1)});
        callf(&c, "_dlopen");
        CHECK_EQ(c.rax, 0u);
        setup_call(c, {});
        callf(&c, "_dlerror");
        CHECK(c.rax != 0);
    }

    // hash_create/hash_search (replace_func guest)
    {
        setup_call(c, {I(64)});
        callf(&c, "_hash_create");
        const uint64_t t = c.rax;
        setup_call(c, {I(t), Pt("chave"), I(0), I(0)});
        callf(&c, "_hash_search");
        CHECK_EQ(c.rax, 0u);
        setup_call(c, {I(t), Pt("chave"), I(0xAAAA), I(0)});
        callf(&c, "_hash_search");
        CHECK_EQ(c.rax, 0xAAAAu);
        setup_call(c, {I(t), Pt("chave"), I(0), I(0)});
        callf(&c, "_hash_search");
        CHECK_EQ(c.rax, 0xAAAAu);
        const uint64_t rep = guest_slot("test:replace", guest_replace);
        setup_call(c, {I(t), Pt("chave"), I(0xBBBB), I(rep)});
        callf(&c, "_hash_search");
        CHECK_EQ(c.rax, 0xBBBBu);
        CHECK_EQ(g_replaced.load(), 0xAAAAu);
    }

    // signal: o kernel recebe o trampolim; o handler guest roda num CpuCtx separado
    {
        const uint64_t hnd = guest_slot("test:sig", guest_sig_handler);
        setup_call(c, {I(SIGUSR1), I(hnd)});
        callf(&c, "_signal");
        CHECK_EQ(c.rax, 0u); // SIG_DFL anterior
        g_main.rax = 0xA0A0;
        const uint64_t main_rsp = g_main.rsp;
        ::raise(SIGUSR1);
        CHECK_EQ(g_sig_calls.load(), 1);
        CHECK_EQ(g_sig_rdi.load(), uint64_t(SIGUSR1));
        CHECK(g_sig_rsp.load() < main_rsp - 128); // abaixo da red zone do ctx da thread
        CHECK_EQ(g_main.rax, 0xA0A0u);            // o ctx ligado à thread não foi tocado
        uint8_t oact[16] = {};
        setup_call(c, {I(SIGUSR1), I(0), Pt(oact)});
        callf(&c, "_sigaction");
        CHECK_EQ(int32_t(c.rax), 0);
        CHECK_EQ(ld<uint64_t>(A(oact)), hnd);
        setup_call(c, {I(SIGUSR1), I(0)});
        callf(&c, "_signal");
        CHECK_EQ(c.rax, hnd);
    }

    // blocks: _Block_copy de stack block com helpers guest, refcount, dispose
    {
        const uint64_t cp = guest_slot("test:block_copy", guest_block_copy);
        const uint64_t dp = guest_slot("test:block_dispose", guest_block_dispose);
        alignas(16) uint64_t desc[4] = {0, 40, cp, dp};
        alignas(16) uint8_t blk[40] = {};
        st<uint64_t>(A(blk), g.resolver("__NSConcreteStackBlock", 0));
        st<int32_t>(A(blk) + 8, 1 << 25); // BLOCK_HAS_COPY_DISPOSE
        st<uint64_t>(A(blk) + 16, 0x1234);
        st<uint64_t>(A(blk) + 24, A(desc));
        st<uint64_t>(A(blk) + 32, 0xCAFE);
        setup_call(c, {Pt(blk)});
        callf(&c, "__Block_copy");
        const uint64_t heap = c.rax;
        CHECK(heap != 0 && heap != A(blk));
        CHECK_EQ(ld<uint64_t>(heap + 32), 0xCAFEu);
        CHECK_EQ(ld<int32_t>(heap + 8) & 0xfffe, 2);
        CHECK((ld<int32_t>(heap + 8) & (1 << 24)) != 0);
        CHECK(ld<uint64_t>(heap) != g.resolver("__NSConcreteStackBlock", 0));
        CHECK_EQ(g_copy_calls.load(), 1);
        CHECK_EQ(g_copy_dst.load(), heap);
        CHECK_EQ(g_copy_src.load(), A(blk));
        setup_call(c, {I(heap)});
        callf(&c, "__Block_copy");
        CHECK_EQ(c.rax, heap);
        CHECK_EQ(ld<int32_t>(heap + 8) & 0xfffe, 4);
        uint64_t field = 0;
        setup_call(c, {Pt(&field), I(heap), I(7)}); // BLOCK_FIELD_IS_BLOCK
        callf(&c, "__Block_object_assign");
        CHECK_EQ(field, heap);
        CHECK_EQ(ld<int32_t>(heap + 8) & 0xfffe, 6);
        setup_call(c, {I(heap), I(7)});
        callf(&c, "__Block_object_dispose");
        const ScFn rel = sc_shims_find("__Block_release");
        CHECK(rel != nullptr);
        for (int i = 0; i < 2; ++i) {
            setup_call(c, {I(heap)});
            const uint64_t rsp = c.rsp;
            sc_push64(&c, kRet);
            rel(&c);
            CHECK_EQ(c.rsp, rsp);
        }
        CHECK_EQ(g_dispose_calls.load(), 1);
    }

    // ___cxa_atexit + exit (filho): destrutores guest em ordem inversa, status preservado
    {
        int pfd[2];
        CHECK(::pipe(pfd) == 0);
        std::fflush(nullptr);
        const pid_t pid = ::fork();
        if (pid == 0) {
            ::close(pfd[0]);
            static int wfd;
            wfd = pfd[1];
            const uint64_t fa = guest_slot("test:atexit_a", [](CpuCtx *cc) {
                const char ch = char('A' + cc->rdi);
                (void)!::write(wfd, &ch, 1);
                cc->rsp += 8;
            });
            CpuCtx cc;
            setup_call(cc, {I(fa), I(0), I(0)});
            callf(&cc, "___cxa_atexit");
            setup_call(cc, {I(fa), I(1), I(0)});
            callf(&cc, "___cxa_atexit");
            setup_call(cc, {I(7)});
            sc_push64(&cc, kRet);
            sc_dispatch(&cc, imp("_exit"));
            ::_exit(99);
        }
        ::close(pfd[1]);
        char out[8] = {};
        ssize_t n = 0, r;
        while (n < ssize_t(sizeof out) && (r = ::read(pfd[0], out + n, sizeof out - size_t(n))) > 0) n += r;
        ::close(pfd[0]);
        int status = 0;
        ::waitpid(pid, &status, 0);
        if (!(WIFEXITED(status) && WEXITSTATUS(status) == 7))
            std::fprintf(stderr, "filho exit: status=0x%x exited=%d code=%d signaled=%d sig=%d\n", status, WIFEXITED(status),
                         WEXITSTATUS(status), WIFSIGNALED(status), WTERMSIG(status));
        CHECK(WIFEXITED(status) && WEXITSTATUS(status) == 7);
        CHECK_EQ(n, ssize_t(2));
        CHECK_STR(std::string(out, n > 0 ? size_t(n) : 0), "BA");
    }
}

/* ======================================================================================== 6 ===== */

std::atomic<int> g_new_calls{0}, g_delete_calls{0};
std::atomic<uint64_t> g_last_new_size{0}, g_last_delete{0};
std::map<uint64_t, uint64_t> g_live; // ponteiro → tamanho
void guest_op_new(CpuCtx *c) {
    ++g_new_calls;
    g_last_new_size = c->rdi;
    void *p = std::malloc(c->rdi ? c->rdi : 1);
    std::memset(p, 0xA5, c->rdi);
    g_live[A(p)] = c->rdi;
    c->rax = A(p);
    c->rsp += 8;
}
void guest_op_delete(CpuCtx *c) {
    ++g_delete_calls;
    g_last_delete = c->rdi;
    if (g_live.erase(c->rdi) != 1) ++g_fail; // delete de ponteiro que não veio do new
    std::free(P<void>(c->rdi));
    c->rsp += 8;
}

struct GStr {
    alignas(8) uint8_t b[24] = {};
    uint64_t self() { return A(b); }
    bool is_long() { return b[0] & 1; }
    uint64_t size() { return is_long() ? ld<uint64_t>(self() + 8) : uint64_t(b[0] >> 1); }
    uint64_t cap() { return is_long() ? (ld<uint64_t>(self()) & ~1ull) - 1 : 22; }
    std::string str() {
        const uint64_t d = is_long() ? ld<uint64_t>(self() + 16) : self() + 1;
        CHECK_EQ(ld<uint8_t>(d + size()), 0u); // NUL
        return std::string(P<const char>(d), size());
    }
};

const char *kAppend = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6appendEPKcm";
const char *kAssign = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEE6assignEPKc";
const char *kDtor = "__ZNSt3__112basic_stringIcNS_11char_traitsIcEENS_9allocatorIcEEED1Ev";

void str_append(GStr &s, const char *p, size_t n) {
    CpuCtx c;
    setup_call(c, {I(s.self()), Pt(p), I(n)});
    callf(&c, kAppend);
    CHECK_EQ(c.rax, s.self());
}
void str_assign(GStr &s, const char *p) {
    CpuCtx c;
    setup_call(c, {I(s.self()), Pt(p)});
    callf(&c, kAssign);
    CHECK_EQ(c.rax, s.self());
}
void str_dtor(GStr &s) {
    CpuCtx c;
    setup_call(c, {I(s.self())});
    callf(&c, kDtor);
}

void test_basic_string() {
    std::printf("[6] std::__1::basic_string (layout ABI v1, D3) e runtime_error\n");
    const uint64_t onew = guest_slot("test:operator_new", guest_op_new);
    const uint64_t odel = guest_slot("test:operator_delete", guest_op_delete);
    sc_shims_set_guest_operator_new(onew, odel);
    {
        GStr s; // __zero(): 24 bytes zerados = string curta vazia
        str_assign(s, "hello");
        CHECK(!s.is_long());
        CHECK_EQ(s.b[0], 10u);
        CHECK_STR(s.str(), "hello");
        str_append(s, " world!!", 8);
        CHECK_STR(s.str(), "hello world!!");
        str_append(s, "123456789", 9); // 22 chars: ainda curta
        CHECK(!s.is_long());
        CHECK_EQ(s.size(), 22u);
        CHECK_EQ(g_new_calls.load(), 0);
        str_append(s, "X", 1); // 23 → longa: __recommend(max(23, 44)) = 47, aloca 48
        CHECK(s.is_long());
        CHECK_EQ(g_new_calls.load(), 1);
        CHECK_EQ(g_last_new_size.load(), 48u);
        CHECK_EQ(ld<uint64_t>(s.self()), 49u); // cap_alloc | 1
        CHECK_EQ(s.cap(), 47u);
        CHECK_STR(s.str(), "hello world!!123456789X");
        str_append(s, "abcdefghij", 10); // cabe (33 ≤ 47): sem alocar
        CHECK_EQ(g_new_calls.load(), 1);
        // append da própria string (aliasing) que força realocação: 33 + 33 = 66 > 47
        const uint64_t data = ld<uint64_t>(s.self() + 16);
        str_append(s, P<const char>(data), 33);
        CHECK_EQ(g_new_calls.load(), 2);
        CHECK_EQ(g_last_new_size.load(), 96u); // __recommend(max(66, 94)) = 95
        CHECK_EQ(g_delete_calls.load(), 1);
        CHECK_EQ(g_last_delete.load(), data);
        CHECK_STR(s.str(), "hello world!!123456789Xabcdefghijhello world!!123456789Xabcdefghij");
        str_assign(s, "curta"); // longa continua longa (capacidade preservada)
        CHECK(s.is_long());
        CHECK_EQ(s.size(), 5u);
        CHECK_STR(s.str(), "curta");
        const std::string big(200, 'z');
        str_assign(s, big.c_str()); // __recommend(max(200, 190)) = 207
        CHECK_EQ(g_last_new_size.load(), 208u);
        CHECK_STR(s.str(), big);
        str_dtor(s);
        CHECK_EQ(g_new_calls.load(), g_delete_calls.load());
        CHECK(g_live.empty());
        GStr e; // destruir string curta não libera nada
        str_assign(e, "x");
        str_dtor(e);
        CHECK_EQ(g_new_calls.load(), g_delete_calls.load());
    }
    // runtime_error: refstring do libc++ alocado pelo operator new guest, vtable sintética
    {
        alignas(16) uint8_t obj[16] = {};
        CpuCtx c;
        setup_call(c, {Pt(obj), Pt("boom")});
        callf(&c, "__ZNSt13runtime_errorC1EPKc");
        const uint64_t vptr = ld<uint64_t>(A(obj));
        CHECK_EQ(ld<uint64_t>(vptr), imp("__ZNSt13runtime_errorD1Ev")); // slot 0 (= vtable + 0x10)
        setup_call(c, {Pt(obj)});
        call(&c, ld<uint64_t>(vptr + 16)); // what()
        CHECK_STR(cstr(c.rax), "boom");
        CHECK_EQ(ld<uint64_t>(c.rax - 24), 4u); // __libcpp_refstring: len
        setup_call(c, {Pt(obj)});
        call(&c, ld<uint64_t>(vptr)); // ~runtime_error (D1)
        CHECK_EQ(g_new_calls.load(), g_delete_calls.load());
        CHECK(g_live.empty());
    }
    // ___cxa_demangle com saída pelo malloc guest
    {
        CpuCtx c;
        int32_t status = 99;
        uint64_t len = 0;
        setup_call(c, {Pt("_ZN2EA9ArgScript6cErrorD1Ev"), I(0), Pt(&len), Pt(&status)});
        callf(&c, "___cxa_demangle");
        CHECK_EQ(status, 0);
        CHECK(c.rax != 0);
        if (c.rax) {
            CHECK_STR(cstr(c.rax), "EA::ArgScript::cError::~cError()");
            CHECK_EQ(len, std::strlen("EA::ArgScript::cError::~cError()") + 1);
            sc_guest_free(c.rax);
        }
    }
    sc_shims_set_guest_operator_new(0, 0);
}

/* ======================================================================================== 7 ===== */

struct GuestFenv {
    uint16_t control, status;
    uint32_t mxcsr;
    uint8_t reserved[8];
};

/* fork + chamada que tem de abortar (D2); stderr do filho vai para /dev/null. */
bool dies_with_abort(const std::vector<VArg> &args, const char *fn) {
    std::fflush(nullptr);
    const pid_t pid = ::fork();
    if (pid == 0) {
        std::freopen("/dev/null", "w", stderr);
        CpuCtx c;
        setup_call(c, args);
        sc_push64(&c, kRet);
        sc_dispatch(&c, imp(fn));
        ::_exit(0);
    }
    int status = 0;
    ::waitpid(pid, &status, 0);
    return WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT;
}

void test_fenv() {
    std::printf("[7] fegetenv/fesetenv (fenv_t x86_64 de 16 B, D2)\n");
    static_assert(sizeof(GuestFenv) == 16, "fenv_t");
    GuestFenv env{};
    std::memset(&env, 0xCC, sizeof env);
    CpuCtx c;
    setup_call(c, {Pt(&env)});
    c.mxcsr = 0x9F80;
    c.x87_cw = 0x037F;
    callf(&c, "_fegetenv");
    CHECK_EQ(int32_t(c.rax), 0);
    CHECK_EQ(env.control, 0x037Fu);
    CHECK_EQ(env.mxcsr, 0x9F80u);
    CHECK_EQ(env.status & 0x3800, 0u);
    env.mxcsr = 0x1F80;
    setup_call(c, {Pt(&env)});
    c.mxcsr = 0x9F80;
    callf(&c, "_fesetenv");
    CHECK_EQ(int32_t(c.rax), 0);
    CHECK_EQ(c.mxcsr, 0x1F80u);
    env.mxcsr = 0x9F80;
    env.control = 0x027F; // precisão 53 bits (EA::SetFPUControls), arredondamento nearest
    const uint32_t mx_before = c.mxcsr;
    setup_call(c, {Pt(&env)});
    c.mxcsr = mx_before;
    callf(&c, "_fesetenv");
    CHECK_EQ(c.mxcsr, 0x9F80u);
    CHECK_EQ(c.x87_cw, 0x027Fu);
    GuestFenv back{};
    const uint16_t cw = c.x87_cw;
    const uint32_t mx = c.mxcsr;
    setup_call(c, {Pt(&back)});
    c.x87_cw = cw;
    c.mxcsr = mx;
    callf(&c, "_fegetenv");
    CHECK_EQ(back.control, 0x027Fu);
    CHECK_EQ(back.mxcsr, 0x9F80u);
    // modo de arredondamento != nearest → abort com diagnóstico (D2)
    GuestFenv down = env;
    down.control = 0x077F; // RC = down no CW x87 (EA::SetFPURounding)
    CHECK(dies_with_abort({Pt(&down)}, "_fesetenv"));
    GuestFenv up = env;
    up.control = 0x037F;
    up.mxcsr = 0x5F80; // RC = up no MXCSR
    CHECK(dies_with_abort({Pt(&up)}, "_fesetenv"));
}

/* ======================================================================================== 8 ===== */

/* Processo filho do teste D9: só o estado dos shims (sem loader), chamadas pelos ScFn da tabela. */
int det_child() {
    ScShimConfig cfg;
    cfg.deterministic = true;
    cfg.arena_hint = 0x8100000000ull;
    cfg.arena_size = 16ull << 20;
    cfg.cpu_count = 3;
    cfg.quiet = true;
    std::string err;
    if (!sc_shims_init(cfg, &err)) {
        std::printf("ERRO %s\n", err.c_str());
        return 1;
    }
    auto st_ = ScVirtualStack::create(1 << 20, 0, &err);
    CpuCtx c{};
    auto callx = [&](const char *name, std::initializer_list<uint64_t> gp) -> uint64_t {
        c.rsp = st_->top() - 256;
        unsigned i = 0;
        for (uint64_t v : gp) set_gpr(c, i++, v);
        const ScFn f = sc_shims_find(name);
        if (!f) {
            std::printf("ERRO shim %s\n", name);
            std::exit(1);
        }
        sc_push64(&c, kRet);
        f(&c);
        return c.rax;
    };
    std::string out;
    char line[256];
    auto emit = [&](const char *k, uint64_t v) {
        std::snprintf(line, sizeof line, "%s=0x%" PRIx64 "\n", k, v);
        out += line;
    };
    const uint64_t lo = cfg.arena_hint, hi = cfg.arena_hint + cfg.arena_size;
    bool in_arena = true;
    std::vector<uint64_t> ptrs;
    for (uint64_t n : {1ull, 24ull, 100ull, 5000ull, 70000ull, 16ull, 4096ull, 300000ull}) {
        const uint64_t p = callx("_malloc", {n});
        ptrs.push_back(p);
        emit("malloc", p);
        in_arena = in_arena && p >= lo && p < hi && (p & 15) == 0;
    }
    callx("_free", {ptrs[1]});
    callx("_free", {ptrs[4]});
    emit("malloc_reuse_small", callx("_malloc", {20}));
    emit("malloc_reuse_large", callx("_malloc", {60000}));
    const uint64_t z = callx("_calloc", {10, 10});
    emit("calloc", z);
    bool zero = true;
    for (int i = 0; i < 100; ++i) zero = zero && ld<uint8_t>(z + uint64_t(i)) == 0;
    emit("realloc", callx("_realloc", {ptrs[0], 500}));
    uint64_t pm = 0;
    callx("_posix_memalign", {A(&pm), 4096, 1000});
    emit("posix_memalign", pm);
    const bool aligned4k = (pm & 4095) == 0;
    emit("strdup", callx("_strdup", {A("determinismo")}));
    emit("mmap", callx("_mmap", {0, 20000, PROT_READ | PROT_WRITE, 0x1002 /* MAP_ANON|MAP_PRIVATE */, uint64_t(-1), 0}));
    emit("rand0", callx("_rand", {}));
    emit("rand1", callx("_rand", {}));
    callx("_srand", {1234});
    emit("rand_s0", callx("_rand", {}));
    emit("rand_s1", callx("_rand", {}));
    emit("arc4", callx("_arc4random", {}));
    emit("arc4u", callx("_arc4random_uniform", {1000}));
    const uint64_t m0 = callx("_mach_absolute_time", {});
    const uint64_t m1 = callx("_mach_absolute_time", {});
    emit("mach0", m0);
    emit("mach1", m1);
    uint8_t tv[16];
    callx("_gettimeofday", {A(tv), 0});
    emit("tv_sec", ld<uint64_t>(A(tv)));
    emit("tv_usec", ld<uint32_t>(A(tv) + 8));
    emit("time", callx("_time", {0}));
    uint8_t ts[16];
    callx("_clock_gettime", {6, A(ts)});
    emit("mono_ns", ld<uint64_t>(A(ts) + 8));
    int32_t ncpu = 0;
    uint64_t len = 4;
    callx("_sysctlbyname", {A("hw.ncpu"), A(&ncpu), A(&len), 0, 0});
    emit("hw.ncpu", uint64_t(ncpu));
    emit("sysconf_nproc", callx("_sysconf", {58}));
    emit("pagesize", callx("_getpagesize", {}));
    emit("getpid", callx("_getpid", {}));
    std::printf("%s", out.c_str());
    std::printf("CHECK in_arena=%d zero=%d aligned4k=%d mach_step=%d ncpu=%d\n", in_arena, zero, aligned4k,
                m0 == 1000 && m1 == 2000, ncpu == 3);
    return 0;
}

std::string run_det_child(const char *self) {
    int pfd[2];
    if (::pipe(pfd) != 0) return "";
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, pfd[1], 1);
    posix_spawn_file_actions_addclose(&fa, pfd[0]);
    char a0[] = "test_shims", a1[] = "--det-child";
    char *argv[] = {a0, a1, nullptr};
    pid_t pid = 0;
    const int r = posix_spawn(&pid, self, &fa, nullptr, argv, environ);
    posix_spawn_file_actions_destroy(&fa);
    ::close(pfd[1]);
    std::string out;
    if (r == 0) {
        char buf[4096];
        ssize_t n;
        while ((n = ::read(pfd[0], buf, sizeof buf)) > 0) out.append(buf, size_t(n));
        int status = 0;
        ::waitpid(pid, &status, 0);
        if (!WIFEXITED(status) || WEXITSTATUS(status) != 0) out += "\nSTATUS_RUIM";
    }
    ::close(pfd[0]);
    return out;
}

void test_deterministic(const char *self) {
    std::printf("[8] modo determinístico D9 (2 processos, mesma seed e arena_hint)\n");
    const std::string r1 = run_det_child(self), r2 = run_det_child(self);
    CHECK(!r1.empty());
    CHECK(r1.find("ERRO") == std::string::npos && r1.find("STATUS_RUIM") == std::string::npos);
    CHECK(r1 == r2);
    CHECK(r1.find("CHECK in_arena=1 zero=1 aligned4k=1 mach_step=1 ncpu=1") != std::string::npos);
    CHECK(r1.find("malloc=0x8100000010\n") != std::string::npos); // primeiro bloco logo após o cabeçalho
    CHECK(r1.find("hw.ncpu=0x3\n") != std::string::npos && r1.find("sysconf_nproc=0x3\n") != std::string::npos);
    CHECK(r1.find("pagesize=0x1000\n") != std::string::npos);
    CHECK(r1.find("tv_sec=0x" ) != std::string::npos);
    if (r1 != r2 || r1.empty()) std::fprintf(stderr, "--- 1ª ---\n%s--- 2ª ---\n%s", r1.c_str(), r2.c_str());
    size_t lines = 0;
    for (char ch : r1) lines += ch == '\n';
    std::printf("    %zu linhas idênticas entre as 2 execuções\n", lines);
}

/* ======================================================================================== 9 ===== */

void test_io_misc() {
    std::printf("[9] I/O e sistema (stat64, dirent64, uname, sysctl, getcwd, strings)\n");
    CpuCtx c;
    uint8_t gst[144];
    setup_call(c, {Pt(g_binary), Pt(gst)});
    callf(&c, "_stat$INODE64");
    CHECK_EQ(int32_t(c.rax), 0);
    struct stat hs;
    ::stat(g_binary, &hs);
    CHECK_EQ(ld<int64_t>(A(gst) + 96), int64_t(hs.st_size));
    CHECK_EQ(ld<uint64_t>(A(gst) + 8), uint64_t(hs.st_ino));
    CHECK_EQ(ld<uint16_t>(A(gst) + 4), uint16_t(hs.st_mode));
    // opendir/readdir$INODE64 (dirent64 de 1048 B) sobre out/phase0
    setup_call(c, {Pt(g_phase0)});
    callf(&c, "_opendir$INODE64");
    const uint64_t dir = c.rax;
    CHECK(dir != 0);
    bool found = false;
    for (int i = 0; i < 1000 && dir; ++i) {
        setup_call(c, {I(dir)});
        callf(&c, "_readdir$INODE64");
        if (!c.rax) break;
        const std::string name(P<const char>(c.rax + 21));
        if (name == "imports.tsv") {
            found = true;
            CHECK_EQ(ld<uint16_t>(c.rax + 18), uint16_t(name.size()));
        }
    }
    CHECK(found);
    setup_call(c, {I(dir)});
    callf(&c, "_closedir");
    CHECK_EQ(int32_t(c.rax), 0);
    uint8_t uts[5 * 256];
    setup_call(c, {Pt(uts)});
    callf(&c, "_uname");
    CHECK_STR(P<const char>(A(uts) + 4 * 256), "x86_64");
    char mach[32] = {};
    uint64_t len = sizeof mach;
    setup_call(c, {Pt("hw.machine"), Pt(mach), Pt(&len), I(0), I(0)});
    callf(&c, "_sysctlbyname");
    CHECK_STR(mach, "x86_64");
    int32_t sse41 = -1;
    len = 4;
    setup_call(c, {Pt("hw.optional.sse4_1"), Pt(&sse41), Pt(&len), I(0), I(0)});
    callf(&c, "_sysctlbyname");
    CHECK_EQ(sse41, 0);
    setup_call(c, {I(0), I(0)});
    callf(&c, "_getcwd");
    CHECK(c.rax != 0);
    if (c.rax) {
        char cwd[4096];
        CHECK_STR(cstr(c.rax), ::getcwd(cwd, sizeof cwd));
        sc_guest_free(c.rax);
    }
    setup_call(c, {Pt("duplicada")});
    callf(&c, "_strdup");
    CHECK_STR(cstr(c.rax), "duplicada");
    sc_guest_free(c.rax);
    setup_call(c, {});
    callf(&c, "___error");
    CHECK_EQ(c.rax, A(&errno));
    // ___memcpy_chk que estoura → abort
    char small[4];
    CHECK(dies_with_abort({Pt(small), Pt("abcdefgh"), I(8), I(4)}, "___memcpy_chk"));
    // libm com FTZ: resultado subnormal vira ±0 conforme o MXCSR guest
    setup_call(c, {I(uint64_t(-1030))});
    c.xmm[0].f64[0] = 1.0;
    c.mxcsr = 0x1F80;
    callf(&c, "_ldexpf"); // ldexpf(1.0f, -1030) → 0 em float de qualquer jeito; usa double:
    double sub = std::ldexp(1.0, -1030);
    setup_call(c, {});
    c.xmm[0].f64[0] = sub;
    c.mxcsr = 0x1F80;
    callf(&c, "_floor");
    CHECK(c.xmm[0].f64[0] == 0.0); // floor(subnormal positivo) = 0 sem FTZ também
    setup_call(c, {});
    c.xmm[0].f64[0] = sub;
    c.xmm[1].f64[0] = 1.0;
    c.mxcsr = 0x1F80;
    callf(&c, "_fmod");
    CHECK(c.xmm[0].f64[0] == sub);
    setup_call(c, {});
    c.xmm[0].f64[0] = sub;
    c.xmm[1].f64[0] = 1.0;
    c.mxcsr = 0x9F80;
    callf(&c, "_fmod");
    CHECK(c.xmm[0].f64[0] == 0.0); // DAZ zera a entrada
    // __sincosf_stret: sin e cos nas lanes 0 e 1 de xmm0
    setup_call(c, {});
    c.xmm[0].f32[0] = 0.5f;
    callf(&c, "___sincosf_stret");
    CHECK(c.xmm[0].f32[0] == std::sin(0.5f) && c.xmm[0].f32[1] == std::cos(0.5f));
    setup_call(c, {I(10)});
    c.xmm[0].f64[0] = 2.0;
    callf(&c, "___powidf2");
    CHECK(c.xmm[0].f64[0] == 1024.0);
}

bool setup_runtime() {
    ScShimConfig cfg;
    cfg.quiet = true;
    ScLoadOptions o;
    o.binary_path = g_binary;
    o.fixups_path = g_fixups;
    g.resolver = sc_make_data_resolver(cfg);
    o.data_resolver = g.resolver;
    std::string err;
    g.l = ScLoader::load(o, &err);
    if (!g.l) {
        std::fprintf(stderr, "load: %s\n", err.c_str());
        return false;
    }
    const ScfxHeader &h = g.l->header();
    g.text.assign((h.text_size + 15) / 16, nullptr);
    for (uint32_t i = 0; i < g.l->stats().unaligned_funcs; ++i) g.un.push_back({g.l->unaligned_offsets()[i], &unaligned_dummy});
    ScDispatchTables dt;
    dt.text_table = g.text.data();
    dt.text_table_len = g.text.size();
    dt.unaligned = g.un.data();
    dt.unaligned_count = static_cast<uint32_t>(g.un.size());
    g.rt = ScRuntime::create(g.l.get(), dt, &err);
    if (!g.rt) {
        std::fprintf(stderr, "runtime: %s\n", err.c_str());
        return false;
    }
    if (!sc_register_core_shims(*g.rt, cfg, &err)) {
        std::fprintf(stderr, "shims: %s\n", err.c_str());
        return false;
    }
    g.rt->install();
    g.st = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!g.st) return false;
    init_ctx(g_main, g.st->top());
    sc_shims_bind_thread(&g_main, g.st.get());
    return true;
}

} // namespace

int main(int argc, char **argv) {
    if (argc > 1 && std::strcmp(argv[1], "--det-child") == 0) return det_child();
    if (argc > 1) g_binary = argv[1];
    if (argc > 2) g_fixups = argv[2];
#if defined(__x86_64__)
    const char *arch = "x86_64";
#else
    const char *arch = "arm64";
#endif
#if defined(__has_feature)
#if __has_feature(undefined_behavior_sanitizer)
    const char *san = " +UBSan";
#else
    const char *san = "";
#endif
#else
    const char *san = "";
#endif
    std::printf("test_shims (%s%s)\n", arch, san);
    if (!setup_runtime()) {
        std::printf("FALHOU: runtime não carregou\n");
        return 1;
    }
    test_coverage();
    test_variadic();
    test_osatomic();
    test_threads();
    test_callbacks();
    test_basic_string();
    test_fenv();
    test_io_misc();
    test_deterministic(argv[0]);
    std::printf("%d verificações, %d falhas\n", g_checks.load(), g_fail.load());
    return g_fail != 0;
}
