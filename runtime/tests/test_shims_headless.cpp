// test_shims_headless — Fase 3, etapa 4/6: GL no-op (337), plataforma headless (ObjC/CF/áudio/CG/CV/
// Foundation/IOKit/Security/SystemConfiguration), 100% dos 889 imports do SimCitysub (803 função +
// 86 dado), dlsym D8 (EAWebKit/gglibsteam_api) e overrides `manual` D8 (src/manual/sc_manual_d8.cpp).
//
// Variantes no ctest (mesmo fonte): -O2 -DSC_TSO=1 e UBSan. Os shims são chamados pela faixa de
// imports REAL (ScLoader + ScRuntime sobre o SimCitysub), como o código levantado chama; os overrides
// manuais entram na tabela direta de dispatch no endereço da função original, como o
// dispatch_table.cpp gerado faz. "Funções guest" auxiliares (callbacks, construtores eastl chamados
// pelos overrides) são escritas à mão no formato do código levantado.
//
// Uso: test_shims_headless [SimCitysub] [fixups.bin]     (interno: --det-child)
#include <signal.h>
#include <spawn.h>
#include <sys/wait.h>
#include <unistd.h>

#include <atomic>
#include <cinttypes>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <set>
#include <sstream>
#include <string>
#include <algorithm>
#include <vector>

#if defined(__APPLE__)
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach.h>
#endif
#if defined(SC_TEST_HAVE_SQLITE)
#include <sqlite3.h>
#endif

#include "sc_lift_rt.h"
#include "sc_recomp.h"
#include "sc_loader.h"
#include "sc_manual.h"
#include "sc_manual_sdl3.h"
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
constexpr uint64_t kRet = 0x5C5C000000000000ull;
constexpr uint64_t kImageBase = 0x100000000ull;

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
    bool all_registered = false;
    std::string register_err;
};
Env g;
CpuCtx g_main;

void unaligned_dummy(CpuCtx *) { std::abort(); }

uint64_t imp(const char *name) {
    auto it = g.imp.find(name);
    if (it != g.imp.end()) return it->second;
    for (uint32_t id = 0; id < g.l->import_count(); ++id)
        if (!g.l->import_is_data(id) && g.l->import_name(id) == name) {
            const uint64_t a = g.l->import_slot_host(id);
            g.imp[name] = a;
            return a;
        }
    std::fprintf(stderr, "import %s inexistente\n", name);
    std::exit(1);
}

uint64_t host(uint64_t guest) { return g.l->guest_to_host(guest); }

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

void reset_ctx(CpuCtx &c) {
    c = CpuCtx{};
    c.image_base_host = P<uint8_t>(g.l->base_host());
    c.mxcsr = 0x1F80;
    c.rsp = (g.st->top() - 16384) & ~uint64_t(15); // rsp alinhado antes do `call`
}

/* "call" guest: empurra o retorno fictício, despacha e confere a emulação do `ret`. */
void call(CpuCtx *c, uint64_t addr) {
    const uint64_t rsp = c->rsp;
    sc_push64(c, kRet);
    sc_dispatch(c, addr);
    CHECK_EQ(c->rsp, rsp);
}
void callf(CpuCtx *c, const char *name) { call(c, imp(name)); }

/* Chamada SysV com até 6 inteiros em registradores e o resto na pilha (ordem). */
void args(CpuCtx &c, std::initializer_list<uint64_t> gp) {
    reset_ctx(c);
    uint64_t *regs[6] = {&c.rdi, &c.rsi, &c.rdx, &c.rcx, &c.r8, &c.r9};
    size_t i = 0;
    std::vector<uint64_t> stack;
    for (uint64_t v : gp) {
        if (i < 6) *regs[i] = v;
        else stack.push_back(v);
        ++i;
    }
    for (size_t k = 0; k < stack.size(); ++k) st<uint64_t>(c.rsp + 8 * k, stack[k]);
}

uint64_t callr(const char *name, std::initializer_list<uint64_t> gp) {
    CpuCtx c;
    args(c, gp);
    callf(&c, name);
    return c.rax;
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

#if defined(__APPLE__)
uint32_t thread_count() {
    thread_act_array_t list = nullptr;
    mach_msg_type_number_t n = 0;
    if (task_threads(mach_task_self(), &list, &n) != KERN_SUCCESS) return 0;
    for (mach_msg_type_number_t i = 0; i < n; ++i) mach_port_deallocate(mach_task_self(), list[i]);
    vm_deallocate(mach_task_self(), reinterpret_cast<vm_address_t>(list), n * sizeof(thread_act_t));
    return n;
}
#endif

/* ---- "funções guest" auxiliares dos overrides (formato do código levantado) ------------------------ */

struct GuestLog {
    std::vector<std::pair<uint64_t, uint64_t>> atomic_ctor; // (this, valor)
    std::vector<uint64_t> fstr_ctor, fstr_dtor;
    bool aligned = true; // toda entrada guest com rsp ≡ 8 (mod 16)
    uint64_t cb_arg = 0;
    int cb_calls = 0;
    uint64_t cb_throw_obj = 0;
};
GuestLog g_glog;

void note_alignment(const CpuCtx *c) {
    if ((c->rsp & 15) != 8) g_glog.aligned = false;
}
/* EA::Thread::AtomicInt<int>::AtomicInt(int) (0x1000074d0): grava o valor. */
void fake_atomic_ctor(CpuCtx *c) {
    note_alignment(c);
    g_glog.atomic_ctor.push_back({c->rdi, c->rsi});
    st<uint32_t>(c->rdi, static_cast<uint32_t>(c->rsi));
    c->rsp += 8;
}
/* eastl::fixed_string<char,128,true>::fixed_string() (0x1000ff910): begin = end = buffer (+0x28). */
void fake_fstr_ctor(CpuCtx *c) {
    note_alignment(c);
    g_glog.fstr_ctor.push_back(c->rdi);
    st<uint64_t>(c->rdi, c->rdi + 0x28);
    st<uint64_t>(c->rdi + 8, c->rdi + 0x28);
    st<uint64_t>(c->rdi + 0x10, c->rdi + 0xa8);
    st<uint8_t>(c->rdi + 0x28, 0);
    c->rsp += 8;
}
void fake_fstr_dtor(CpuCtx *c) {
    note_alignment(c);
    g_glog.fstr_dtor.push_back(c->rdi);
    c->rsp += 8;
}
/* Callback de RunTrapped: void fn(void *ctx). */
void guest_trap_cb(CpuCtx *c) {
    note_alignment(c);
    g_glog.cb_arg = c->rdi;
    ++g_glog.cb_calls;
    c->rsp += 8;
}
/* Callback que "captura uma exceção": chama HandleCaughtCPPException(obj, e) pelo dispatch. */
void guest_trap_cb_caught(CpuCtx *c) {
    note_alignment(c);
    ++g_glog.cb_calls;
    const uint64_t rsp = c->rsp;
    c->rdi = g_glog.cb_throw_obj;
    c->rsi = 0;
    c->rsp -= 8;
    sc_call_guest(c, host(0x100100700));
    c->rsp = rsp + 8;
}

/* ============================================================================================ 1 ===== */

void test_coverage() {
    std::printf("[1] cobertura: 889 imports do SimCitysub (803 função + 86 dado)\n");
    if (!g.all_registered) std::fprintf(stderr, "sc_register_all_headless_shims: %s\n", g.register_err.c_str());
    CHECK(g.all_registered);
    const ScLoadStats &s = g.l->stats();
    CHECK_EQ(s.data_imports, 86u);
    CHECK_EQ(s.data_imports_resolved, 86u);
    CHECK_EQ(s.data_imports_dummy, 0u);
    CHECK_EQ(s.function_imports, 803u);
    CHECK_EQ(s.imports, 889u);

    // todo slot de função da faixa de imports tem shim não nulo
    const uint32_t nfunc = g.l->header().import_func_count;
    CHECK_EQ(nfunc, 803u);
    CHECK(g.rt->import_slot_count() >= nfunc);
    uint32_t filled = 0;
    for (uint32_t slot = 0; slot < nfunc; ++slot) {
        if (g.rt->import_shim(slot)) ++filled;
        else std::fprintf(stderr, "FALTANDO shim no slot %u: %s\n", slot, g.rt->import_slot_name(slot).c_str());
    }
    CHECK_EQ(filled, 803u);
    CHECK(sc_shims_unregistered_imports(*g.rt).empty());

    // por biblioteca, a partir de out/phase0/imports.tsv
    const auto rows = read_tsv(std::string(g_phase0) + "/imports.tsv");
    std::map<std::string, std::pair<uint32_t, uint32_t>> fn_cnt, data_cnt;
    uint32_t fn_ok = 0, fn_total = 0, data_ok = 0, data_total = 0;
    for (const auto &r : rows) {
        if (r.size() < 3) continue;
        const std::string &name = r[0], &lib = r[1], &kind = r[2];
        if (kind == "funcao") {
            ++fn_total;
            auto &c = fn_cnt[lib];
            ++c.second;
            const int64_t slot = g.rt->import_slot_of(imp(name.c_str()));
            if (slot >= 0 && g.rt->import_shim(static_cast<uint32_t>(slot))) {
                ++c.first;
                ++fn_ok;
            } else {
                std::fprintf(stderr, "FALTANDO shim: %s (%s)\n", name.c_str(), lib.c_str());
            }
        } else {
            ++data_total;
            auto &c = data_cnt[lib];
            ++c.second;
            if (g.resolver(name, 0) != 0) {
                ++c.first;
                ++data_ok;
            } else {
                std::fprintf(stderr, "FALTANDO dado: %s (%s)\n", name.c_str(), lib.c_str());
            }
        }
    }
    for (const auto &[lib, c] : fn_cnt) {
        std::printf("    %-20s função %3u/%-3u\n", lib.c_str(), c.first, c.second);
        CHECK_EQ(c.first, c.second);
    }
    CHECK_EQ(fn_cnt["OpenGL"].second, 337u);
    CHECK_EQ(fn_cnt["libobjc.A.dylib"].second, 42u);
    CHECK_EQ(fn_total, 803u);
    CHECK_EQ(fn_ok, 803u);
    CHECK_EQ(data_total, 86u);
    CHECK_EQ(data_ok, 86u);
    std::printf("    função %u/%u + dado %u/%u = %u/%u imports\n", fn_ok, fn_total, data_ok, data_total, fn_ok + data_ok,
                fn_total + data_total);
}

/* ============================================================================================ 2 ===== */

void test_gl() {
    std::printf("[2] OpenGL no-op (IDs, consultas, buffers mapeáveis, CGL)\n");
    sc_gl_noop_reset();
    // geradores: monotônicos, > 0, distintos
    uint32_t tex[4] = {}, buf[3] = {};
    callr("_glGenTextures", {4, A(tex)});
    callr("_glGenBuffers", {3, A(buf)});
    std::set<uint32_t> ids(tex, tex + 4);
    CHECK_EQ(ids.size(), size_t(4));
    for (int i = 0; i < 4; ++i) CHECK(tex[i] > 0);
    for (int i = 1; i < 4; ++i) CHECK(tex[i] > tex[i - 1]);
    CHECK_EQ(tex[0], 1u);
    CHECK_EQ(buf[0], 1u); // contador por tipo de objeto
    CHECK(buf[1] > buf[0] && buf[2] > buf[1]);
    const uint32_t vs = static_cast<uint32_t>(callr("_glCreateShader", {0x8B31}));
    const uint32_t fs = static_cast<uint32_t>(callr("_glCreateShader", {0x8B30}));
    const uint32_t prog = static_cast<uint32_t>(callr("_glCreateProgram", {}));
    CHECK(vs > 0 && fs > vs && prog > fs);
    CHECK_EQ(callr("_glIsShader", {vs}), 1u);
    CHECK_EQ(callr("_glIsProgram", {prog}), 1u);
    CHECK_EQ(callr("_glIsProgram", {vs}), 0u);
    CHECK_EQ(callr("_glIsTexture", {tex[2]}), 1u);
    CHECK_EQ(callr("_glIsTexture", {999}), 0u);
    CHECK(callr("_glFenceSync", {0x9117, 0}) != 0);

    // erros, framebuffer, compilação/link
    CHECK_EQ(callr("_glGetError", {}), 0u);
    CHECK_EQ(callr("_glCheckFramebufferStatus", {0x8D40}), 0x8CD5u);
    const char *src = "void main(){}";
    const uint64_t srcs[1] = {A(src)};
    callr("_glShaderSource", {vs, 1, A(srcs), 0});
    callr("_glCompileShader", {vs});
    int32_t iv = -7;
    callr("_glGetShaderiv", {vs, 0x8B81, A(&iv)});
    CHECK_EQ(iv, 1);
    callr("_glGetShaderiv", {vs, 0x8B84, A(&iv)});
    CHECK_EQ(iv, 0);
    callr("_glGetShaderiv", {vs, 0x8B4F, A(&iv)});
    CHECK_EQ(iv, 0x8B31);
    callr("_glGetShaderiv", {vs, 0x8B88, A(&iv)});
    CHECK_EQ(iv, int32_t(std::strlen(src) + 1));
    callr("_glAttachShader", {prog, vs});
    callr("_glAttachShader", {prog, fs});
    callr("_glLinkProgram", {prog});
    callr("_glGetProgramiv", {prog, 0x8B82, A(&iv)});
    CHECK_EQ(iv, 1);
    callr("_glGetProgramiv", {prog, 0x8B83, A(&iv)});
    CHECK_EQ(iv, 1);
    callr("_glGetProgramiv", {prog, 0x8B85, A(&iv)});
    CHECK_EQ(iv, 2);
    char logbuf[16];
    std::memset(logbuf, 'x', sizeof logbuf);
    int32_t len = 99;
    callr("_glGetShaderInfoLog", {vs, sizeof logbuf, A(&len), A(logbuf)});
    CHECK_EQ(len, 0);
    CHECK_EQ(logbuf[0], 0);
    len = 99;
    callr("_glGetProgramInfoLog", {prog, sizeof logbuf, A(&len), A(logbuf)});
    CHECK_EQ(len, 0);
    // locations >= 0, estáveis por nome
    const int32_t u1 = int32_t(uint32_t(callr("_glGetUniformLocation", {prog, A("uMVP")})));
    const int32_t u2 = int32_t(uint32_t(callr("_glGetUniformLocation", {prog, A("uColor")})));
    const int32_t u1b = int32_t(uint32_t(callr("_glGetUniformLocation", {prog, A("uMVP")})));
    CHECK(u1 >= 0 && u2 >= 0 && u1 != u2 && u1 == u1b);
    const int32_t a1 = int32_t(uint32_t(callr("_glGetAttribLocation", {prog, A("aPos")})));
    CHECK(a1 >= 0 && a1 < 16);
    callr("_glBindAttribLocation", {prog, 7, A("aNormal")});
    CHECK_EQ(int32_t(uint32_t(callr("_glGetAttribLocation", {prog, A("aNormal")}))), 7);
    // uniforms gravados → glGetUniform*
    callr("_glUseProgram", {prog});
    {
        CpuCtx c;
        args(c, {uint64_t(u2)});
        c.xmm[0].f32[0] = 0.25f;
        c.xmm[1].f32[0] = 0.5f;
        c.xmm[2].f32[0] = 0.75f;
        c.xmm[3].f32[0] = 1.0f;
        callf(&c, "_glUniform4f");
        float got[4] = {};
        callr("_glGetUniformfv", {prog, uint64_t(u2), A(got)});
        CHECK(got[0] == 0.25f && got[1] == 0.5f && got[2] == 0.75f && got[3] == 1.0f);
    }

    // strings
    const uint64_t ver = callr("_glGetString", {0x1F02});
    CHECK(ver != 0);
    if (ver) CHECK_STR(P<const char>(ver), "3.3 Core Profile");
    CHECK_STR(P<const char>(callr("_glGetString", {0x1F00})), "SC Headless");
    CHECK_STR(P<const char>(callr("_glGetString", {0x1F01})), "SC Headless OpenGL");
    CHECK_STR(P<const char>(callr("_glGetString", {0x8B8C})), "3.30");
    const std::string ext = P<const char>(callr("_glGetString", {0x1F03}));
    CHECK(ext.find("GL_EXT_texture_compression_s3tc") != std::string::npos);
    CHECK(ext.find("GL_APPLE_vertex_array_object") != std::string::npos);
    int32_t next = 0;
    callr("_glGetIntegerv", {0x821D, A(&next)});
    CHECK_EQ(next, 10);
    CHECK_STR(P<const char>(callr("_glGetStringi", {0x1F03, 0})), "GL_ARB_vertex_buffer_object");
    CHECK_EQ(callr("_glGetStringi", {0x1F03, uint64_t(next)}), 0u);

    // limites
    int32_t v4[4] = {-1, -1, -1, -1};
    callr("_glGetIntegerv", {0x0D33, A(v4)});
    CHECK(v4[0] >= 4096);
    callr("_glGetIntegerv", {0x8073, A(v4)});
    CHECK_EQ(v4[0], 512);
    callr("_glGetIntegerv", {0x8869, A(v4)});
    CHECK_EQ(v4[0], 16);
    callr("_glGetIntegerv", {0x8CDF, A(v4)});
    CHECK_EQ(v4[0], 8);
    callr("_glGetIntegerv", {0x0D3A, A(v4)});
    CHECK(v4[0] == 4096 && v4[1] == 4096);
    callr("_glGetIntegerv", {0x0BA2, A(v4)});
    CHECK(v4[0] == 0 && v4[1] == 0 && v4[2] == 1280 && v4[3] == 720);
    callr("_glGetIntegerv", {0x821B, A(v4)});
    CHECK_EQ(v4[0], 3);
    callr("_glGetIntegerv", {0x821C, A(v4)});
    CHECK_EQ(v4[0], 3);
    v4[0] = -1;
    callr("_glGetIntegerv", {0xBEEF, A(v4)}); // desconhecida → 0 limpo
    CHECK_EQ(v4[0], 0);
    float fv = 0;
    callr("_glGetFloatv", {0x0D33, A(&fv)});
    CHECK(fv == 4096.0f);
    double dv = 0;
    callr("_glGetDoublev", {0x84E8, A(&dv)});
    CHECK(dv == 4096.0);
    uint8_t bv = 7;
    callr("_glGetBooleanv", {0x0D33, A(&bv)});
    CHECK_EQ(bv, 1);
    int64_t i64 = 0;
    callr("_glGetInteger64v", {0x8D57, A(&i64)});
    CHECK_EQ(i64, 8);
    // estado rastreado
    callr("_glEnable", {0x0BE2});
    CHECK_EQ(callr("_glIsEnabled", {0x0BE2}), 1u);
    callr("_glDisable", {0x0BE2});
    CHECK_EQ(callr("_glIsEnabled", {0x0BE2}), 0u);
    CHECK_EQ(callr("_glIsEnabled", {0x0BD0}), 1u); // GL_DITHER ligado por padrão
    callr("_glViewport", {10, 20, 640, 360});
    callr("_glGetIntegerv", {0x0BA2, A(v4)});
    CHECK(v4[0] == 10 && v4[1] == 20 && v4[2] == 640 && v4[3] == 360);
    callr("_glBindTexture", {0x0DE1, tex[1]});
    callr("_glTexImage2D", {0x0DE1, 0, 0x8058, 256, 128, 0, 0x1908, 0x1401, 0});
    callr("_glGetTexLevelParameteriv", {0x0DE1, 0, 0x1000, A(&iv)});
    CHECK_EQ(iv, 256);
    callr("_glGetTexLevelParameteriv", {0x0DE1, 0, 0x1001, A(&iv)});
    CHECK_EQ(iv, 128);
    callr("_glGetIntegerv", {0x8069, A(&iv)});
    CHECK_EQ(uint32_t(iv), tex[1]);

    // buffers: bind + data + map gravável + unmap + delete
    callr("_glBindBuffer", {0x8892, buf[0]});
    CHECK_EQ(callr("_glIsBuffer", {buf[0]}), 1u);
    const uint8_t init[8] = {1, 2, 3, 4, 5, 6, 7, 8};
    callr("_glBufferData", {0x8892, 1024, A(init), 0x88E8});
    int32_t bsz = 0;
    callr("_glGetBufferParameteriv", {0x8892, 0x8764, A(&bsz)});
    CHECK_EQ(bsz, 1024);
    const uint64_t mp = callr("_glMapBuffer", {0x8892, 0x88B9});
    CHECK(mp != 0);
    if (mp) {
        CHECK_EQ(ld<uint8_t>(mp + 3), 4);
        std::memset(P<void>(mp), 0xAB, 1024); // grava o buffer inteiro
        int32_t mapped = 0;
        callr("_glGetBufferParameteriv", {0x8892, 0x88BC, A(&mapped)});
        CHECK_EQ(mapped, 1);
    }
    CHECK_EQ(callr("_glUnmapBuffer", {0x8892}), 1u);
    uint8_t back[4] = {};
    callr("_glGetBufferSubData", {0x8892, 1020, 4, A(back)});
    CHECK(back[0] == 0xAB && back[3] == 0xAB);
    const uint64_t mr = callr("_glMapBufferRange", {0x8892, 512, 2048, 0x2});
    CHECK(mr != 0);
    if (mr) std::memset(P<void>(mr), 0xCD, 2048); // cresce o armazenamento: escrita válida
    CHECK_EQ(callr("_glUnmapBuffer", {0x8892}), 1u);
    callr("_glDeleteBuffers", {1, A(&buf[0])});
    CHECK_EQ(callr("_glIsBuffer", {buf[0]}), 0u);
    int32_t binding = -1;
    callr("_glGetIntegerv", {0x8894, A(&binding)});
    CHECK_EQ(binding, 0);
    // sem buffer ligado: glMapBuffer nunca devolve nullptr
    const uint64_t scratch = callr("_glMapBuffer", {0x8893, 0x88B9});
    CHECK(scratch != 0);
    if (scratch) st<uint64_t>(scratch, 0x1122334455667788ull);
    callr("_glDeleteTextures", {4, A(tex)});
    CHECK_EQ(callr("_glIsTexture", {tex[2]}), 0u);
    callr("_glDeleteProgram", {prog});
    CHECK_EQ(callr("_glIsProgram", {prog}), 0u);

    // no-op de draw/estado: só o `ret`
    callr("_glDrawElements", {4, 6, 0x1403, 0});
    callr("_glClear", {0x4100});
    {
        CpuCtx c;
        args(c, {});
        callf(&c, "_glClearColor");
    }
    // D9: reset volta os geradores a 1
    sc_gl_noop_reset();
    uint32_t again[2] = {};
    callr("_glGenTextures", {2, A(again)});
    CHECK(again[0] == 1 && again[1] == 2);

    // CGL
    uint64_t rend = 0;
    int32_t nrend = 0;
    CHECK_EQ(callr("_CGLQueryRendererInfo", {1, A(&rend), A(&nrend)}), 0u);
    CHECK(rend != 0 && nrend == 1);
    int32_t vram = 0;
    CHECK_EQ(callr("_CGLDescribeRenderer", {rend, 0, 131, A(&vram)}), 0u);
    CHECK(vram >= 512);
    CHECK_EQ(callr("_CGLDestroyRendererInfo", {rend}), 0u);
    const uint64_t cur = callr("_CGLGetCurrentContext", {});
    CHECK(cur != 0);
    CHECK_EQ(callr("_CGLSetCurrentContext", {cur}), 0u);
    CHECK_EQ(callr("_CGLGetCurrentContext", {}), cur);
    CHECK_EQ(callr("_CGLFlushDrawable", {cur}), 0u);
    CHECK_EQ(callr("_CGLLockContext", {cur}), 0u);
    CHECK_EQ(callr("_CGLUnlockContext", {cur}), 0u);
    int32_t swap = 0;
    CHECK_EQ(callr("_CGLGetParameter", {cur, 222, A(&swap)}), 0u);
    CHECK_EQ(swap, 1);
}

/* ============================================================================================ 3 ===== */

/* Roda `fn` num filho via fork(); devolve (morreu por SIGABRT, stderr do filho). */
std::pair<bool, std::string> run_forked(void (*fn)()) {
    int pfd[2];
    if (::pipe(pfd) != 0) return {false, ""};
    std::fflush(nullptr);
    const pid_t pid = ::fork();
    if (pid == 0) {
        ::dup2(pfd[1], 2);
        ::close(pfd[0]);
        ::close(pfd[1]);
        fn();
        std::_Exit(0); // não deveria voltar
    }
    ::close(pfd[1]);
    std::string out;
    char b[1024];
    ssize_t n;
    while ((n = ::read(pfd[0], b, sizeof b)) > 0) out.append(b, static_cast<size_t>(n));
    ::close(pfd[0]);
    int status = 0;
    ::waitpid(pid, &status, 0);
    return {WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT, out};
}

void child_msgSend() {
    const uint64_t sel = callr("_sel_getUid", {A("applicationDidFinishLaunching:")});
    callr("_objc_msgSend", {0xDEAD0000, sel, 0});
}
void child_msgSendSuper2() {
    uint64_t sup[2] = {0xBEEF0000, 0};
    callr("_objc_msgSendSuper2", {A(sup), A("windowWillClose:")});
}
void child_msgSend_stret() {
    uint8_t retbuf[64];
    callr("_objc_msgSend_stret", {A(retbuf), 0xCAFE0000, A("frame")});
}
void child_msgSend_badsel() { callr("_objc_msgSend", {0x1, 0x10}); }

void test_objc() {
    std::printf("[3] ObjC (D8): objc_msgSend sem override aborta com o seletor\n");
    // sel_getUid interna: mesmo nome → mesmo ponteiro, conteúdo igual
    std::string tmp = "applicationDidFinishLaunching:";
    const uint64_t s1 = callr("_sel_getUid", {A(tmp.c_str())});
    tmp[0] = 'X';
    const uint64_t s2 = callr("_sel_getUid", {A("applicationDidFinishLaunching:")});
    CHECK(s1 != 0 && s1 == s2);
    CHECK_STR(P<const char>(s1), "applicationDidFinishLaunching:");

    auto [abrt, err] = run_forked(child_msgSend);
    CHECK(abrt);
    CHECK(err.find("objc_msgSend") != std::string::npos);
    CHECK(err.find("\"applicationDidFinishLaunching:\"") != std::string::npos);
    CHECK(err.find("receptor=0xdead0000") != std::string::npos);
    if (!abrt || err.find("applicationDidFinishLaunching:") == std::string::npos) std::fprintf(stderr, "stderr do filho:\n%s", err.c_str());
    auto [abrt2, err2] = run_forked(child_msgSendSuper2);
    CHECK(abrt2 && err2.find("objc_msgSendSuper2") != std::string::npos && err2.find("\"windowWillClose:\"") != std::string::npos);
    CHECK(err2.find("receptor=0xbeef0000") != std::string::npos);
    auto [abrt3, err3] = run_forked(child_msgSend_stret);
    CHECK(abrt3 && err3.find("objc_msgSend_stret") != std::string::npos && err3.find("\"frame\"") != std::string::npos);
    auto [abrt4, err4] = run_forked(child_msgSend_badsel); // SEL ilegível: diagnóstico sem SIGSEGV
    CHECK(abrt4 && err4.find("SEL ilegível") != std::string::npos);

    // demais funções ObjC: seguras
    CHECK_EQ(callr("_objc_autoreleasePoolPush", {}) != 0, true);
    CHECK_EQ(callr("_objc_retain", {0x1234560}), 0x1234560u);
    CHECK_EQ(callr("_objc_getClass", {A("NSApplication")}), 0u);
    CHECK_EQ(callr("_objc_lookUpClass", {A("NSWindow")}), 0u);
    CHECK_EQ(callr("_objc_getRequiredClass", {A("NSView")}), 0u);
    CHECK_STR(P<const char>(callr("_class_getName", {0})), "nil");
    CHECK_STR(P<const char>(callr("_protocol_getName", {0})), "nil");
    CHECK_EQ(callr("_class_respondsToSelector", {0, s1}), 0u);
    uint32_t cnt = 77;
    CHECK_EQ(callr("_objc_copyClassNamesForImage", {A("x"), A(&cnt)}), 0u);
    CHECK_EQ(cnt, 0u);
    uint8_t a[8] = {1, 2, 3, 4, 5, 6, 7, 8}, b[8] = {};
    callr("_objc_copyStruct", {A(b), A(a), 8, 1, 0});
    CHECK(std::memcmp(a, b, 8) == 0);
    CpuCtx c;
    args(c, {0, s1, 1, 1});
    c.rdx = 0x77;
    callf(&c, "_protocol_getMethodDescription");
    CHECK(c.rax == 0 && c.rdx == 0);
}

/* ============================================================================================ 4 ===== */

void test_platform() {
    std::printf("[4] plataforma headless (CF, áudio sem threads, display 1280×720, IOKit, Security)\n");
#if defined(__APPLE__)
    // CoreFoundation passthrough (+ __cfstring da imagem, D3)
    const uint64_t s = callr("_CFStringCreateWithCString", {0, A("SimCity"), kCFStringEncodingUTF8});
    CHECK(s != 0);
    CHECK_EQ(callr("_CFGetTypeID", {s}), uint64_t(CFStringGetTypeID()));
    const uint64_t cp = callr("_CFStringGetCStringPtr", {s, kCFStringEncodingUTF8});
    if (cp) CHECK_STR(P<const char>(cp), "SimCity");
    const uint64_t s2 = callr("_CFStringCreateWithBytes", {0, A("SimCity"), 7, kCFStringEncodingUTF8, 0});
    CHECK_EQ(callr("_CFStringCompare", {s, s2, 0}), 0u);
    CHECK_EQ(int64_t(callr("_CFStringCompare", {0, s2, 0})), int64_t(-1));
    const uint64_t cfs = host(0x100f8e750); // 1ª entrada de __DATA,__cfstring
    CHECK_EQ(callr("_CFGetTypeID", {cfs}), uint64_t(CFStringGetTypeID()));
    CHECK(CFStringGetLength(reinterpret_cast<CFStringRef>(cfs)) == static_cast<CFIndex>(ld<uint64_t>(cfs + 24)));
    const uint64_t vals[2] = {s, s2};
    const uint64_t arr = callr("_CFArrayCreate", {0, A(vals), 2, A(&kCFTypeArrayCallBacks)});
    CHECK_EQ(callr("_CFArrayGetCount", {arr}), 2u);
    CHECK_EQ(callr("_CFArrayGetValueAtIndex", {arr, 1}), s2);
    CHECK_EQ(callr("_CFArrayGetValueAtIndex", {arr, 2}), 0u); // fora do intervalo: 0, sem abort do CF
    CHECK_EQ(callr("_CFArrayGetCount", {0}), 0u);
    CHECK_EQ(callr("_CFDictionaryGetValue", {0, s}), 0u);
    CHECK_EQ(callr("_CFDataGetTypeID", {}), uint64_t(CFDataGetTypeID()));
    callr("_CFRelease", {arr});
    callr("_CFRelease", {s2});
    callr("_CFRelease", {s});
    callr("_CFRelease", {0}); // NULL: protegido
    // CFUserNotificationDisplayAlert: 11 argumentos (4 na pilha), loga e não trava
    {
        const uint64_t hdr = A(CFSTR("Aviso"));
        const uint64_t msg = A(CFSTR("Teste headless"));
        uint64_t resp = 99;
        CpuCtx c;
        args(c, {0, 0, 0, 0, hdr, msg, 0, 0, 0, A(&resp)});
        c.xmm[0].f64[0] = 0.0;
        callf(&c, "_CFUserNotificationDisplayAlert");
        CHECK_EQ(int32_t(c.rax), 0);
        CHECK_EQ(resp, 0u);
    }
#endif

    // Áudio: noErr, handles não nulos, nenhuma thread nova
#if defined(__APPLE__)
    const uint32_t threads0 = thread_count();
#endif
    uint64_t graph = 0;
    CHECK_EQ(int32_t(callr("_NewAUGraph", {A(&graph)})), 0);
    CHECK(graph != 0);
    const uint32_t desc[5] = {0x61756f75 /* 'auou' */, 0x64656620 /* 'def ' */, 0x6170706c, 0, 0};
    int32_t node = 0, node2 = 0;
    CHECK_EQ(int32_t(callr("_AUGraphAddNode", {graph, A(desc), A(&node)})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphAddNode", {graph, A(desc), A(&node2)})), 0);
    CHECK(node > 0 && node2 > node);
    CHECK_EQ(int32_t(callr("_AUGraphOpen", {graph})), 0);
    uint32_t desc_out[5] = {};
    uint64_t unit = 0;
    CHECK_EQ(int32_t(callr("_AUGraphNodeInfo", {graph, uint64_t(node), A(desc_out), A(&unit)})), 0);
    CHECK(unit != 0 && desc_out[0] == desc[0] && desc_out[1] == desc[1]);
    const uint64_t cb[2] = {0x1000, 0x2000};
    CHECK_EQ(int32_t(callr("_AUGraphSetNodeInputCallback", {graph, uint64_t(node), 0, A(cb)})), 0);
    CHECK_EQ(int32_t(callr("_AudioUnitSetProperty", {unit, 23, 1, 0, A(cb), 16})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphConnectNodeInput", {graph, uint64_t(node2), 0, uint64_t(node), 0})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphInitialize", {graph})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphStart", {graph})), 0);
    CHECK_EQ(int32_t(callr("_AudioUnitSetParameter", {unit, 0, 0, 0, 0})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphStop", {graph})), 0);
    CHECK_EQ(int32_t(callr("_AudioOutputUnitStop", {unit})), 0);
    CHECK_EQ(int32_t(callr("_AudioUnitUninitialize", {unit})), 0);
    CHECK_EQ(int32_t(callr("_AUGraphClose", {graph})), 0);
    CHECK_EQ(int32_t(callr("_DisposeAUGraph", {graph})), 0);
    // CoreAudio HAL
    const uint32_t addr_dout[3] = {0x644F7574 /* 'dOut' */, 0x676C6F62 /* 'glob' */, 0};
    uint32_t sz = 0;
    CHECK_EQ(int32_t(callr("_AudioObjectGetPropertyDataSize", {1, A(addr_dout), 0, 0, A(&sz)})), 0);
    CHECK_EQ(sz, 4u);
    uint32_t dev = 0;
    sz = 4;
    CHECK_EQ(int32_t(callr("_AudioObjectGetPropertyData", {1, A(addr_dout), 0, 0, A(&sz), A(&dev)})), 0);
    CHECK(dev != 0 && sz == 4);
    const uint32_t addr_rate[3] = {0x6E737274 /* 'nsrt' */, 0x676C6F62, 0};
    double rate = 0;
    sz = 8;
    CHECK_EQ(int32_t(callr("_AudioObjectGetPropertyData", {dev, A(addr_rate), 0, 0, A(&sz), A(&rate)})), 0);
    CHECK(rate == 48000.0);
    CHECK_EQ(int32_t(callr("_AudioObjectSetPropertyData", {dev, A(addr_rate), 0, 0, 8, A(&rate)})), 0);
    CHECK_EQ(int32_t(callr("_AudioDeviceSetProperty", {dev, 0, 0, 0, 0x6E737274, 8, A(&rate)})), 0);

    // CoreGraphics: display virtual
    CHECK_EQ(callr("_CGMainDisplayID", {}), 1u);
    uint32_t displays[4] = {}, ndisp = 0;
    CHECK_EQ(int32_t(callr("_CGGetActiveDisplayList", {4, A(displays), A(&ndisp)})), 0);
    CHECK(ndisp == 1 && displays[0] == 1);
    const uint64_t mode = callr("_CGDisplayCopyDisplayMode", {1});
    CHECK(mode != 0);
    CHECK_EQ(callr("_CGDisplayModeGetWidth", {mode}), 1280u);
    CHECK_EQ(callr("_CGDisplayModeGetHeight", {mode}), 720u);
    {
        CpuCtx c;
        args(c, {mode});
        callf(&c, "_CGDisplayModeGetRefreshRate");
        CHECK(c.xmm[0].f64[0] == 60.0);
    }
#if defined(__APPLE__)
    const uint64_t enc = callr("_CGDisplayModeCopyPixelEncoding", {mode});
    CHECK(enc != 0);
    callr("_CFRelease", {enc});
    callr("_CFRelease", {mode}); // CGDisplayModeRef é um objeto CF real
    const uint64_t modes = callr("_CGDisplayCopyAllDisplayModes", {1, 0});
    CHECK_EQ(callr("_CFArrayGetCount", {modes}), 1u);
    const uint64_t m0 = callr("_CFArrayGetValueAtIndex", {modes, 0});
    CHECK_EQ(callr("_CGDisplayModeGetWidth", {m0}), 1280u);
    callr("_CFRelease", {modes});
#endif
    {
        CpuCtx c;
        args(c, {1});
        c.xmm[0].f64[0] = c.xmm[1].f64[0] = -1;
        callf(&c, "_CGDisplayScreenSize");
        CHECK(c.xmm[0].f64[0] == 338.0);
        CHECK(c.xmm[1].f64[0] == 190.0);
    }
    CHECK_EQ(callr("_CGDisplayUsesOpenGLAcceleration", {1}), 1u);
    CHECK_EQ(callr("_CGDisplayIDToOpenGLDisplayMask", {1}), 1u);
    uint32_t token = 0;
    CHECK_EQ(int32_t(callr("_CGAcquireDisplayFadeReservation", {A(&token)})), 0);
    CHECK(token != 0);
    CHECK_EQ(int32_t(callr("_CGDisplayFade", {token, 0})), 0);
    CHECK_EQ(int32_t(callr("_CGReleaseDisplayFadeReservation", {token})), 0);

    // CoreVideo: display link sem thread
    uint64_t link = 0;
    CHECK_EQ(int32_t(callr("_CVDisplayLinkCreateWithActiveCGDisplays", {A(&link)})), 0);
    CHECK(link != 0);
    CHECK_EQ(int32_t(callr("_CVDisplayLinkSetOutputCallback", {link, 0x4000, 0x5000})), 0);
    CHECK_EQ(int32_t(callr("_CVDisplayLinkSetCurrentCGDisplayFromOpenGLContext", {link, 1, 1})), 0);
    CHECK_EQ(int32_t(callr("_CVDisplayLinkStart", {link})), 0);
    CHECK_EQ(callr("_CVDisplayLinkIsRunning", {link}), 1u);
    {
        CpuCtx c;
        args(c, {link});
        callf(&c, "_CVDisplayLinkGetNominalOutputVideoRefreshPeriod");
        CHECK_EQ(c.rax, 1u);              // timeValue
        CHECK_EQ(uint32_t(c.rdx), 60u);    // timeScale
        CHECK_EQ(uint32_t(c.rdx >> 32), 0u); // flags
        args(c, {link});
        callf(&c, "_CVDisplayLinkGetActualOutputVideoRefreshPeriod");
        CHECK(std::fabs(c.xmm[0].f64[0] - 1.0 / 60.0) < 1e-12);
    }
#if defined(__APPLE__)
    CHECK_EQ(thread_count(), threads0); // nem áudio nem display link criaram threads
#endif
    CHECK_EQ(int32_t(callr("_CVDisplayLinkStop", {link})), 0);
    CHECK_EQ(callr("_CVDisplayLinkIsRunning", {link}), 0u);
    callr("_CVDisplayLinkRelease", {link});
    uint64_t link2 = 0;
    CHECK_EQ(int32_t(callr("_CVDisplayLinkCreateWithCGDisplay", {1, A(&link2)})), 0);
    callr("_CVDisplayLinkRelease", {link2});
    CHECK_EQ(callr("_CVPixelBufferGetBaseAddress", {0x10}), 0u);
    CHECK_EQ(int32_t(callr("_CVPixelBufferLockBaseAddress", {0x10, 0})), 0);
    CHECK_EQ(int32_t(callr("_CVPixelBufferUnlockBaseAddress", {0x10, 0})), 0);
    callr("_CVBufferRelease", {0x10});

    // Foundation
#if defined(__APPLE__)
    const uint64_t user = callr("_NSUserName", {});
    CHECK(user != 0 && CFGetTypeID(reinterpret_cast<CFTypeRef>(user)) == CFStringGetTypeID());
    CHECK_EQ(callr("_NSUserName", {}), user); // estável
    const uint64_t paths = callr("_NSSearchPathForDirectoriesInDomains", {14, 1, 1});
    CHECK_EQ(callr("_CFArrayGetCount", {paths}), 1u);
    callr("_NSLog", {A(CFSTR("NSLog headless %@"))});
#endif
    CHECK_EQ(callr("_NSClassFromString", {0}), 0u);

    // IOKit: nada encontrado, sem travar
    uint32_t master = 77;
    CHECK_EQ(int32_t(callr("_IOMasterPort", {0, A(&master)})), 0);
    CHECK_EQ(master, 0u);
    const uint64_t match = callr("_IOServiceMatching", {A("IOPlatformExpertDevice")});
#if defined(__APPLE__)
    CHECK(match != 0);
#endif
    CHECK_EQ(callr("_IOServiceGetMatchingService", {0, match}), 0u); // consome match
    uint32_t iter = 0;
    CHECK_EQ(int32_t(callr("_IOServiceGetMatchingServices", {0, callr("_IOBSDNameMatching", {0, 0, A("en0")}), A(&iter)})), 0);
    CHECK_EQ(callr("_IOIteratorNext", {iter}), 0u);
    CHECK_EQ(int32_t(callr("_IOObjectRelease", {iter})), 0);
    CHECK_EQ(callr("_IORegistryEntryCreateCFProperty", {0, 0, 0, 0}), 0u);
    uint64_t props = 0;
    callr("_IORegistryEntryCreateCFProperties", {0, A(&props), 0, 0});
#if defined(__APPLE__)
    CHECK(props != 0);
    callr("_CFRelease", {props});
#endif
    char ioname[128];
    std::memset(ioname, 'x', sizeof ioname);
    CHECK_EQ(int32_t(callr("_IORegistryEntryGetName", {0, A(ioname)})), 0);
    CHECK_EQ(ioname[0], 0);
    uint32_t parent = 5;
    CHECK(int32_t(callr("_IORegistryEntryGetParentEntry", {0, A("IOService"), A(&parent)})) != 0);
    CHECK_EQ(parent, 0u);

    // Security: Keychain nunca aberto
    uint64_t kc = 1;
    CHECK_EQ(int32_t(callr("_SecKeychainOpen", {A("/nao/existe"), A(&kc)})), -25294);
    CHECK_EQ(kc, 0u);
    uint64_t search = 1;
    CHECK_EQ(int32_t(callr("_SecKeychainSearchCreateFromAttributes", {0, 0, 0, A(&search)})), -25300);
    CHECK_EQ(search, 0u);
    uint64_t item = 1;
    CHECK_EQ(int32_t(callr("_SecKeychainSearchCopyNext", {0, A(&item)})), -25300);
    CHECK_EQ(item, 0u);
    uint32_t clen = 9;
    uint64_t cdata = 9;
    CHECK_EQ(int32_t(callr("_SecKeychainItemCopyContent", {0, 0, 0, A(&clen), A(&cdata)})), -25300);
    CHECK(clen == 0 && cdata == 0);
    CHECK_EQ(int32_t(callr("_SecKeychainItemFreeContent", {0, 0})), 0);
    uint64_t cssm[2] = {5, 5};
    CHECK(int32_t(callr("_SecCertificateGetData", {0, A(cssm)})) != 0);
    CHECK(cssm[0] == 0 && cssm[1] == 0);
#if defined(__APPLE__)
    const uint64_t hostname = callr("_SCDynamicStoreCopyLocalHostName", {0});
    CHECK(hostname != 0);
    callr("_CFRelease", {hostname});
#endif
}

/* ============================================================================================ 5 ===== */

int g_registered_calls = 0;
void steam_init_handler(CpuCtx *c) {
    ++g_registered_calls;
    c->rax = 1;
    c->rsp += 8;
}

void test_dlsym() {
    std::printf("[5] dlsym D8: EAWebKit / gglibsteam_api → slots estáveis com stub neutro contado\n");
    const uint64_t eaw = callr("_dlopen", {A("EAWebKit.so"), 1});
    CHECK(eaw != 0);
    const uint64_t s1 = callr("_dlsym", {eaw, A("CreateEAWebkitInstance")});
    const uint64_t s1b = callr("_dlsym", {eaw, A("CreateEAWebkitInstance")});
    CHECK(s1 != 0 && s1 == s1b);
    CHECK(g.rt->import_slot_of(s1) >= int64_t(g.l->header().import_func_count));
    const uint64_t total0 = sc_shims_dlsym_neutral_calls_total();
    CHECK_EQ(sc_shims_dlsym_neutral_calls("CreateEAWebkitInstance"), 0u);
    CpuCtx c;
    args(c, {0x1234, 0x5678});
    c.rax = 0x99;
    call(&c, s1);
    CHECK_EQ(c.rax, 0u);
    call(&c, s1);
    CHECK_EQ(sc_shims_dlsym_neutral_calls("CreateEAWebkitInstance"), 2u);
    const uint64_t steam = callr("_dlopen", {A("gglibsteam_api.dylib"), 1});
    CHECK(steam != 0 && steam != eaw);
    const uint64_t s2 = callr("_dlsym", {steam, A("CFriendsIsFollowing_t_SetCallResult")});
    CHECK(s2 != 0 && s2 != s1);
    args(c, {});
    call(&c, s2);
    CHECK_EQ(c.rax, 0u);
    CHECK_EQ(sc_shims_dlsym_neutral_calls("CFriendsIsFollowing_t_SetCallResult"), 1u);
    CHECK_EQ(sc_shims_dlsym_neutral_calls_total(), total0 + 3);
    // callback específico (Etapa 5)
    sc_shims_dlsym_register("SteamAPI_Init", steam_init_handler);
    const uint64_t s3 = callr("_dlsym", {steam, A("SteamAPI_Init")});
    args(c, {});
    call(&c, s3);
    CHECK_EQ(c.rax, 1u);
    CHECK_EQ(g_registered_calls, 1);
    CHECK_EQ(sc_shims_dlsym_neutral_calls("SteamAPI_Init"), 0u);
    sc_shims_dlsym_register("SteamAPI_Init", nullptr);
    // símbolo GL por dlsym → o shim GL no-op (via faixa de imports)
    CHECK_EQ(callr("_dlsym", {0xFFFFFFFFFFFFFFFEull, A("glGetError")}), imp("_glGetError"));
}

/* ============================================================================================ 6 ===== */

struct TomlOverride {
    uint64_t addr = 0;
    std::string mode, name, reason;
};

std::string unquote(const std::string &v) {
    const size_t a = v.find('"'), b = v.rfind('"');
    return a == std::string::npos || b <= a ? std::string() : v.substr(a + 1, b - a - 1);
}

std::vector<TomlOverride> read_overrides_toml(const char *path) {
    std::vector<TomlOverride> out;
    std::ifstream f(path);
    std::string line;
    bool in_fn = false;
    while (std::getline(f, line)) {
        const size_t hash = line.find('#');
        std::string l = line;
        if (hash != std::string::npos && line.find('"') == std::string::npos) l = line.substr(0, hash);
        if (l.rfind("[[", 0) == 0) {
            in_fn = l.rfind("[[function]]", 0) == 0;
            if (in_fn) out.emplace_back();
            continue;
        }
        if (!in_fn) continue;
        const size_t eq = l.find('=');
        if (eq == std::string::npos) continue;
        std::string k = l.substr(0, eq);
        k.erase(k.find_last_not_of(" \t") + 1);
        const std::string v = l.substr(eq + 1);
        if (k == "addr") out.back().addr = std::strtoull(v.c_str(), nullptr, 0);
        else if (k == "mode") out.back().mode = unquote(v);
        else if (k == "name") out.back().name = unquote(v);
        else if (k == "reason") out.back().reason = unquote(v);
    }
    return out;
}

// d8 (Fase 1/3: ExceptionHandlerApple, OriginSDK, ARCLite) + sdl3 (Fase 4: Canvas, EAWebKit, boot),
// mesclados em ordem de endereço (a ordem de oracle_overrides.cpp/overrides.toml).
std::vector<ScManualOverride> all_manual_overrides() {
    std::vector<ScManualOverride> v;
    for (const ScManualOverride &o : sc_manual_d8_overrides()) v.push_back(o);
    for (const ScManualOverride &o : sc_manual_sdl3_overrides()) v.push_back(o);
    std::sort(v.begin(), v.end(), [](const ScManualOverride &a, const ScManualOverride &b) { return a.addr < b.addr; });
    return v;
}

void test_manual_overrides() {
    std::printf("[6] overrides D8 (src/manual/sc_manual_{d8,sdl3}.cpp, overrides.toml, Gate 1(e))\n");
    const std::vector<ScManualOverride> ovs = all_manual_overrides();
    CHECK_EQ(sc_manual_d8_overrides().size(), size_t(59));
    CHECK_EQ(sc_manual_sdl3_overrides().size(), size_t(88));
    const auto toml = read_overrides_toml(SC_TEST_OVERRIDES_TOML);
    std::map<uint64_t, const TomlOverride *> by_addr;
    for (const auto &t : toml)
        if (t.mode == "manual") by_addr[t.addr] = &t;
    CHECK_EQ(ovs.size(), size_t(147));
    CHECK_EQ(by_addr.size(), ovs.size());
    uint32_t eha = 0, origin = 0, arclite = 0, canvas = 0, webkit = 0, boot = 0;
    uint64_t prev = 0;
    for (const ScManualOverride &o : ovs) {
        CHECK(o.addr > prev); // ordem de endereço
        prev = o.addr;
        auto it = by_addr.find(o.addr);
        CHECK(it != by_addr.end());
        if (it != by_addr.end()) {
            CHECK_STR(it->second->name, o.name);
            CHECK_STR(it->second->reason, o.reason);
        }
        const std::string n = o.name;
        eha += n.find("ExceptionHandlerApple") != std::string::npos;
        origin += n.find("Origin") != std::string::npos || n.find("ValidateReceipt") != std::string::npos;
        arclite += n.find("ARCLite") != std::string::npos;
        const std::string r = o.reason;
        canvas += r.find("EA::App::Canvas") != std::string::npos;
        webkit += r.find("EAWebKit cortado") != std::string::npos;
        boot += r.find("helper de plataforma do boot") != std::string::npos;
    }
    CHECK_EQ(eha, 26u);
    CHECK_EQ(origin, 32u);
    CHECK_EQ(arclite, 1u);
    CHECK_EQ(canvas, 44u);
    CHECK_EQ(webkit, 25u); // 3 (InitWebKit/ShutdownWebKit/Init) + 21 de cEAWebKitWebView + cUIManager::Activate
    CHECK_EQ(boot, 17u);
    std::printf("    %zu overrides manual: ExceptionHandlerApple %u, OriginSDK %u, ARCLite %u, Canvas %u, EAWebKit %u, boot %u\n",
                ovs.size(), eha, origin, arclite, canvas, webkit, boot);

    // tamanhos (>= 12) e nomes conferidos em symbols.sqlite
    std::map<uint64_t, uint64_t> sizes;
#if defined(SC_TEST_HAVE_SQLITE)
    sqlite3 *db = nullptr;
    if (sqlite3_open_v2(SC_TEST_SYMBOLS_DB, &db, SQLITE_OPEN_READONLY, nullptr) == SQLITE_OK) {
        sqlite3_stmt *q = nullptr;
        sqlite3_prepare_v2(db, "select size, name from functions where addr = ?", -1, &q, nullptr);
        for (const ScManualOverride &o : ovs) {
            sqlite3_reset(q);
            sqlite3_bind_int64(q, 1, static_cast<sqlite3_int64>(o.addr));
            CHECK(sqlite3_step(q) == SQLITE_ROW);
            const uint64_t sz = static_cast<uint64_t>(sqlite3_column_int64(q, 0));
            const char *nm = reinterpret_cast<const char *>(sqlite3_column_text(q, 1));
            sizes[o.addr - kImageBase] = sz;
            CHECK(sz >= kScOraclePatchSize);
            CHECK_STR(nm ? nm : "", o.name);
        }
        sqlite3_finalize(q);
        sqlite3_close(db);
    } else {
        std::fprintf(stderr, "symbols.sqlite ausente: %s\n", SC_TEST_SYMBOLS_DB);
        CHECK(false);
    }
#endif

#if defined(SC_TEST_HAVE_ORACLE_OVERRIDES)
    // src/recomp/oracle_overrides.cpp (sc-recomp skeleton) == tabela manual, e o ScLoader aceita
    CHECK_EQ(g_sc_oracle_override_count, uint32_t(ovs.size()));
    for (uint32_t i = 0; i < g_sc_oracle_override_count && i < ovs.size(); ++i) {
        CHECK_EQ(g_sc_oracle_overrides[i].image_offset, ovs[i].addr - kImageBase);
        CHECK(g_sc_oracle_overrides[i].manual_fn == ovs[i].fn);
        CHECK_STR(g_sc_oracle_overrides[i].reason, ovs[i].reason);
    }
    ScLoadOptions o;
    o.binary_path = g_binary;
    o.fixups_path = g_fixups;
    o.oracle_mode = true;
    o.overrides = g_sc_oracle_overrides;
    o.override_count = g_sc_oracle_override_count;
    if (!sizes.empty())
        o.function_size = [&](uint64_t off) -> uint64_t {
            auto it = sizes.find(off);
            return it == sizes.end() ? 0 : it->second;
        };
    std::string err;
    auto ol = ScLoader::load(o, &err);
    CHECK(ol != nullptr);
    if (!ol) std::fprintf(stderr, "ScLoader(oracle_mode, g_sc_oracle_overrides): %s\n", err.c_str());
    if (ol) {
        CHECK_EQ(ol->stats().oracle_overrides, uint32_t(ovs.size()));
        CHECK_EQ(ol->applied_oracle_overrides().size(), ovs.size());
        for (const ScManualOverride &m : ovs) {
            const uint64_t p = ol->base_host() + (m.addr - kImageBase);
            CHECK(ld<uint8_t>(p) == 0x48 && ld<uint8_t>(p + 1) == 0xB8 && ld<uint8_t>(p + 10) == 0xFF && ld<uint8_t>(p + 11) == 0xE0);
        }
    }
    std::printf("    oracle_overrides.cpp: %u desvios aceitos pelo ScLoader (oracle_mode)\n", g_sc_oracle_override_count);
#else
    std::printf("    (src/recomp/oracle_overrides.cpp ausente: rode `sc-recomp skeleton` para conferir o ScLoader)\n");
#endif

    // ---- execução dos overrides pelo dispatch (tabela direta, como o dispatch_table.cpp gerado) ----
    std::vector<uint8_t> objbuf(0x800, 0xEE);
    const uint64_t obj = (A(objbuf.data()) + 15) & ~uint64_t(15);
    const uint64_t owner = 0;
    CpuCtx c;
    const uint64_t mpThis = host(0x1011a3c70);
    // construtor (C1 → mesma lógica do C2)
    args(c, {obj, owner});
    call(&c, host(0x1000ff970));
    CHECK_EQ(ld<uint64_t>(obj), owner);
    CHECK_EQ(ld<uint8_t>(obj + 8), 0);
    CHECK_EQ(ld<uint8_t>(obj + 9), 0);
    CHECK_EQ(ld<uint32_t>(obj + 0xc), 3u); // SetMode(4) → 3
    CHECK_EQ(ld<uint32_t>(obj + 0x10), 3u);
    CHECK_EQ(ld<uint32_t>(obj + 0x14), 0xFFFFFFFFu);
    CHECK_EQ(ld<uint8_t>(obj + 0x6dc), 1);
    CHECK_EQ(ld<uint32_t>(obj + 0x654), 0u);
    CHECK_EQ(ld<uint64_t>(mpThis), obj);
    CHECK_EQ(g_glog.atomic_ctor.size(), size_t(1));
    if (!g_glog.atomic_ctor.empty()) CHECK(g_glog.atomic_ctor[0].first == obj + 0x18 && g_glog.atomic_ctor[0].second == 0);
    CHECK_EQ(g_glog.fstr_ctor.size(), size_t(1));
    if (!g_glog.fstr_ctor.empty()) CHECK_EQ(g_glog.fstr_ctor[0], obj + 0xc8);
    bool zero_ctx = true;
    for (uint64_t i = 0; i < 0x4d1; ++i) zero_ctx = zero_ctx && ld<uint8_t>(obj + 0x180 + i) == 0;
    CHECK(zero_ctx);
    // SetEnabled / IsEnabled / InitMachHandler (sem Mach)
#if defined(__APPLE__)
    const uint32_t th0 = thread_count();
#endif
    args(c, {obj, 1});
    call(&c, host(0x1000ff9d0));
    CHECK_EQ(c.rax, 1u);
    args(c, {obj});
    call(&c, host(0x1000ffcb0));
    CHECK_EQ(c.rax, 1u);
    args(c, {obj});
    call(&c, host(0x1000ffa90));
    CHECK_EQ(c.rax, 1u);
#if defined(__APPLE__)
    CHECK_EQ(thread_count(), th0); // nenhuma thread Mach criada
#endif
    args(c, {obj, 3});
    call(&c, host(0x1000ff930)); // SetMode com o handler ligado → false
    CHECK_EQ(c.rax, 0u);
    args(c, {obj});
    call(&c, host(0x1000ffa70)); // InitSignalHandler → false
    CHECK_EQ(c.rax, 0u);
    // SetAction / GetAction
    args(c, {obj, 1, 42});
    call(&c, host(0x1001004a0));
    int32_t rc = 0;
    args(c, {obj, A(&rc)});
    call(&c, host(0x1001004b0));
    CHECK(c.rax == 1 && rc == 42);
    args(c, {obj});
    call(&c, host(0x1001008d0));
    CHECK_EQ(c.rax, obj + 0x180);
    // GetExceptionDescription com string vazia → literal da imagem
    char desc[64];
    args(c, {obj, A(desc), sizeof desc});
    call(&c, host(0x100100920));
    const std::string lit = P<const char>(host(0x100e778ab));
    CHECK_STR(desc, lit);
    CHECK_EQ(c.rax, lit.size());
    // GetExceptionThreadId
    st<uint64_t>(obj + 0x98, 0x1111);
    st<uint64_t>(obj + 0xa0, 0x2222);
    std::memcpy(P<void>(obj + 0xa8), "main-thread", 12);
    uint64_t pth = 0;
    char tname[5];
    args(c, {obj, A(&pth), A(tname), sizeof tname});
    call(&c, host(0x1001008e0));
    CHECK(c.rax == 0x1111 && pth == 0x2222);
    CHECK_STR(tname, "main");
    // RunTrapped(obj, fn, ctx): chama o callback guest e devolve mbExceptionOccurred
    const uint64_t cb = guest_slot("test:run_trapped_cb", guest_trap_cb);
    const uint64_t calls0 = sc_manual_d8_run_trapped_calls();
    st<uint8_t>(obj + 9, 1);
    args(c, {obj, cb, 0xC0FFEE});
    c.rax = 0x77;
    call(&c, host(0x100100640));
    CHECK_EQ(c.rax, 0u);
    CHECK_EQ(g_glog.cb_arg, 0xC0FFEEu);
    CHECK_EQ(g_glog.cb_calls, 1);
    CHECK_EQ(ld<uint8_t>(obj + 9), 0);
    CHECK_EQ(sc_manual_d8_run_trapped_calls(), calls0 + 1);
    const uint64_t cb2 = guest_slot("test:run_trapped_cb_caught", guest_trap_cb_caught);
    g_glog.cb_throw_obj = obj;
    args(c, {obj, cb2, 0});
    call(&c, host(0x100100640));
    CHECK_EQ(c.rax, 1u); // HandleCaughtCPPException marcou mbExceptionOccurred
    CHECK_EQ(g_glog.cb_calls, 2);
    CHECK(g_glog.aligned); // toda chamada guest a partir dos overrides com rsp ≡ 8 (mod 16)
    // Mach: HandleMachException / ForwardMachException → KERN_FAILURE; MachThreadFunction → 0
    args(c, {obj, 0, 0, 0, 0, 0, 0, 0});
    call(&c, host(0x1000ff560));
    CHECK_EQ(c.rax, 5u);
    args(c, {obj, 0, 0, 0, 0, 0});
    call(&c, host(0x1000ffcd0));
    CHECK_EQ(c.rax, 5u);
    args(c, {obj});
    call(&c, host(0x1000ff730));
    CHECK_EQ(c.rax, 0u);
    // OldExceptionPorts C1/C2: bzero de 0x84
    std::memset(P<void>(obj + 0x658), 0x5A, 0x84);
    args(c, {obj + 0x658});
    call(&c, host(0x1000ffcc0));
    bool zero_ports = true;
    for (uint64_t i = 0; i < 0x84; ++i) zero_ports = zero_ports && ld<uint8_t>(obj + 0x658 + i) == 0;
    CHECK(zero_ports);
    // demais no-ops: só o `ret`
    for (uint64_t a : {0x1000ffa80ull, 0x1000ffbf0ull, 0x1000ffed0ull, 0x1001001b0ull, 0x1001004d0ull}) {
        args(c, {obj, 0, 0});
        call(&c, host(a));
    }
    // destrutor D1: SetEnabled(false), mpThis = 0, ~fixed_string
    args(c, {obj});
    call(&c, host(0x1000ffa60));
    CHECK_EQ(ld<uint8_t>(obj + 8), 0);
    CHECK_EQ(ld<uint64_t>(mpThis), 0u);
    CHECK_EQ(g_glog.fstr_dtor.size(), size_t(1));
    if (!g_glog.fstr_dtor.empty()) CHECK_EQ(g_glog.fstr_dtor[0], obj + 0xc8);

    // OriginSDK offline
    for (const ScManualOverride &m : ovs) {
        const std::string n = m.name;
        if (n.rfind("_Origin", 0) != 0) continue;
        args(c, {0x1, 0x2, 0x3, 0x4});
        c.rax = 0x99;
        call(&c, host(m.addr));
        if (n == "_OriginGetErrorDescription" || n == "_OriginGetErrorInfo") {
            CHECK(c.rax >= g.l->base_host() && c.rax < g.l->image_end_host());
            CHECK_EQ(ld<char>(c.rax), 0);
        } else {
            CHECK_EQ(c.rax, 0u);
        }
    }
    args(c, {});
    call(&c, host(0x10004fc30)); // ValidateReceipt: recibo aceito, sem exit(173)
    args(c, {});
    call(&c, host(0x100dbebc0)); // __ARCLite__load: no-op
}

/* ============================================================================================ 7 ===== */

/* Filho determinístico (D9): shims direto da tabela (sem loader), mesma config nos dois processos. */
int det_child() {
    ScShimConfig cfg;
    cfg.deterministic = true;
    cfg.arena_hint = 0x8200000000ull;
    cfg.arena_size = 16ull << 20;
    cfg.quiet = true;
    std::string err;
    if (!sc_shims_init(cfg, &err)) {
        std::printf("ERRO %s\n", err.c_str());
        return 1;
    }
    auto stk = ScVirtualStack::create(1 << 20, 0, &err);
    CpuCtx c{};
    auto callx = [&](const char *name, std::initializer_list<uint64_t> gp) {
        c.rsp = stk->top() - 256;
        uint64_t *regs[6] = {&c.rdi, &c.rsi, &c.rdx, &c.rcx, &c.r8, &c.r9};
        size_t i = 0;
        for (uint64_t v : gp) *regs[i++] = v;
        const ScFn f = sc_shims_find(name);
        if (!f) {
            std::printf("ERRO shim %s\n", name);
            std::exit(1);
        }
        sc_push64(&c, kRet);
        f(&c);
    };
    std::string out;
    char line[256];
    // CFAbsoluteTimeGetCurrent = (initial_clock_ns + T) / 1e9 − 978307200 (T avança a cada leitura)
    for (int i = 0; i < 3; ++i) {
        callx("_CFAbsoluteTimeGetCurrent", {});
        const double v = c.xmm[0].f64[0];
        const double expect = static_cast<double>(cfg.initial_clock_ns + sc_shims_det_clock_peek()) / 1e9 - 978307200.0;
        std::snprintf(line, sizeof line, "cfabs=%.9f ok=%d\n", v, v == expect ? 1 : 0);
        out += line;
    }
    // GL: IDs reproduzíveis desde o reset
    sc_gl_noop_reset();
    uint32_t ids[3] = {};
    callx("_glGenBuffers", {3, A(ids)});
    callx("_glCreateProgram", {});
    std::snprintf(line, sizeof line, "gl=%u,%u,%u prog=%u\n", ids[0], ids[1], ids[2], static_cast<uint32_t>(c.rax));
    out += line;
#if defined(__APPLE__)
    auto cfs = [](uint64_t s) {
        char b[128] = {};
        if (s) CFStringGetCString(reinterpret_cast<CFStringRef>(s), b, sizeof b, kCFStringEncodingUTF8);
        return std::string(b);
    };
    callx("_NSUserName", {});
    out += "user=" + cfs(c.rax) + "\n";
    callx("_SCDynamicStoreCopyLocalHostName", {0});
    out += "host=" + cfs(c.rax) + "\n";
#endif
    std::fputs(out.c_str(), stdout);
    return 0;
}

std::string run_det_child(const char *self) {
    int pfd[2];
    if (::pipe(pfd) != 0) return "";
    posix_spawn_file_actions_t fa;
    posix_spawn_file_actions_init(&fa);
    posix_spawn_file_actions_adddup2(&fa, pfd[1], 1);
    posix_spawn_file_actions_addclose(&fa, pfd[0]);
    char a0[] = "test_shims_headless", a1[] = "--det-child";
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
    std::printf("[7] D9: CFAbsoluteTimeGetCurrent, IDs GL e nomes estáveis (2 processos)\n");
    const std::string r1 = run_det_child(self), r2 = run_det_child(self);
    CHECK(!r1.empty());
    CHECK(r1 == r2);
    CHECK(r1.find("ERRO") == std::string::npos && r1.find("STATUS_RUIM") == std::string::npos);
    CHECK(r1.find("ok=0") == std::string::npos);
    CHECK(r1.find("ok=1") != std::string::npos);
    CHECK(r1.find("gl=1,2,3 prog=1\n") != std::string::npos);
#if defined(__APPLE__)
    CHECK(r1.find("user=sc_user\n") != std::string::npos);
    CHECK(r1.find("host=sc_host\n") != std::string::npos);
#endif
    if (r1 != r2 || r1.find("ok=1") == std::string::npos) std::fprintf(stderr, "--- 1ª ---\n%s--- 2ª ---\n%s", r1.c_str(), r2.c_str());
}

/* ---- setup ---------------------------------------------------------------------------------------- */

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
    // overrides manuais na tabela direta (como o dispatch_table.cpp gerado) + funções guest auxiliares
    auto put = [&](uint64_t guest, ScFn fn) {
        if ((guest & 15) || guest < h.text_vmaddr || guest - h.text_vmaddr >= h.text_size) {
            std::fprintf(stderr, "endereço fora da tabela direta: 0x%" PRIx64 "\n", guest);
            std::exit(1);
        }
        g.text[(guest - h.text_vmaddr) >> 4] = fn;
    };
    for (const ScManualOverride &m : all_manual_overrides()) put(m.addr, m.fn);
    put(0x1000074d0, fake_atomic_ctor);
    put(0x1000ff910, fake_fstr_ctor);
    put(0x1000ff960, fake_fstr_dtor);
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
    g.all_registered = sc_register_all_headless_shims(*g.rt, cfg, &g.register_err);
    g.rt->install();
    g.st = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!g.st) return false;
    reset_ctx(g_main);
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
    std::printf("test_shims_headless (%s%s)\n", arch, san);
    if (!setup_runtime()) {
        std::printf("FALHOU: runtime não carregou\n");
        return 1;
    }
    test_coverage();
    test_gl();
    test_objc();
    test_platform();
    test_dlsym();
    test_manual_overrides();
    test_deterministic(argv[0]);
    std::printf("%d verificações, %d falhas\n", g_checks.load(), g_fail.load());
    return g_fail != 0;
}
