// test_gl_real — Fase 4 (D8): passthrough OpenGL real (sc_shims_gl_real.cpp) na GPU do Mac.
//
//   [1] cobertura: os 337 imports de OpenGL de out/phase0/imports.tsv registrados por
//       sc_register_gl_real_shims (sobrescrevendo os no-op de sc_register_all_headless_shims);
//   [2] sem contexto GL: gl* caem no shim no-op (sem derrubar o processo);
//   [3] janela SDL3 oculta (SDL_WINDOW_OPENGL | SDL_WINDOW_HIDDEN), contexto 3.2 Core (o que o
//       SimCitysub exige; o macOS devolve 4.1), vinculado por sc_gl_real_set_sdl_window; todas as
//       chamadas GL passam pela faixa de imports REAL do SimCitysub (CpuCtx + sc_call_guest, como o
//       código levantado): strings, buffers (glBufferData/glMapBuffer/glUnmapBuffer), shaders e
//       programa, glTexImage2D (9 argumentos: 3 na pilha guest), FBO completo, glClearColor (xmm0..3)
//       + glClear + glReadPixels (7 argumentos: 1 na pilha), desenho com uniform (glUniform4f em
//       xmm), CGL* (contexto, apelido, swap interval, renderer info) e CGLFlushDrawable;
//   [4] perfil Legacy 2.1 (diagnóstico): aliases de extensão (glGenVertexArrays → APPLE) e funções
//       sem caminho (no-op neutro).
//
// Uso: test_gl_real [SimCitysub] [fixups.bin]
#define GL_SILENCE_DEPRECATION 1
#include <OpenGL/OpenGL.h>
#include <OpenGL/gl3.h>
#include <SDL3/SDL.h>

#include <bit>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <map>
#include <set>
#include <sstream>
#include <string>
#include <vector>

#include "sc_gl_backend.h"
#include "sc_lift_rt.h"
#include "sc_loader.h"
#include "sc_recomp.h"
#include "sc_shims.h"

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

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;
const char *g_phase0 = SC_TEST_PHASE0_DIR;
constexpr uint64_t kRet = 0x5C5C000000000000ull;
/* Lixo nos 32 bits altos de argumentos de 32 bits (GLenum/GLuint/GLint/GLsizei): o shim tem de
 * truncar, como o callee x86 que só lê edi/esi/…. */
constexpr uint64_t kHi = 0xDEADBEEF00000000ull;

uint64_t A(const void *p) { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(p)); }
template <class T = void>
T *P(uint64_t v) {
    return reinterpret_cast<T *>(static_cast<uintptr_t>(v));
}

struct Env {
    std::unique_ptr<ScLoader> l;
    std::unique_ptr<ScRuntime> rt;
    std::unique_ptr<ScVirtualStack> st;
    std::vector<ScFn> text;
    std::vector<ScUnalignedEntry> un;
    ScDataResolver resolver;
    std::map<std::string, uint64_t> imp;
    bool headless_ok = false, real_ok = false;
    std::string headless_err, real_err;
};
Env g;
CpuCtx g_main;

void unaligned_dummy(CpuCtx *) { std::abort(); }

uint64_t imp(const std::string &name) {
    auto it = g.imp.find(name);
    if (it != g.imp.end()) return it->second;
    for (uint32_t id = 0; id < g.l->import_count(); ++id)
        if (!g.l->import_is_data(id) && g.l->import_name(id) == name) {
            const uint64_t a = g.l->import_slot_host(id);
            g.imp[name] = a;
            return a;
        }
    std::fprintf(stderr, "import %s inexistente\n", name.c_str());
    std::exit(1);
}

/* ---- chamada guest SysV AMD64 --------------------------------------------------------------------- */

/* Argumento SSE: 64 bits baixos do xmm (float: bits nos 32 baixos e lixo nos altos). */
uint64_t F(float v) { return 0x7FC0DEAD00000000ull | std::bit_cast<uint32_t>(v); }
uint64_t D(double v) { return std::bit_cast<uint64_t>(v); }

struct Result {
    uint64_t rax;
    uint64_t rsp_delta; /* rsp depois − rsp antes (0 = `ret` emulado corretamente) */
};

/* gp: inteiros/ponteiros na ordem (os 6 primeiros em rdi..r9, o resto na pilha guest a partir de
 * rsp + 8 depois do push do endereço de retorno); fp: xmm0..7. */
Result gcall_r(uint64_t addr, std::initializer_list<uint64_t> gp, std::initializer_list<uint64_t> fp = {}) {
    CpuCtx c{};
    c.image_base_host = P<uint8_t>(g.l->base_host());
    c.mxcsr = 0x1F80;
    c.rsp = (g.st->top() - 65536) & ~uint64_t(15);
    uint64_t *regs[6] = {&c.rdi, &c.rsi, &c.rdx, &c.rcx, &c.r8, &c.r9};
    std::vector<uint64_t> stack;
    size_t i = 0;
    for (uint64_t v : gp) {
        if (i < 6) *regs[i] = v;
        else stack.push_back(v);
        ++i;
    }
    // rsp alinhado a 16 no `call`: área de argumentos de pilha arredondada a 16 B
    const uint64_t area = (stack.size() * 8 + 15) & ~uint64_t(15);
    c.rsp -= area;
    for (size_t k = 0; k < stack.size(); ++k) std::memcpy(P<void>(c.rsp + 8 * k), &stack[k], 8);
    i = 0;
    for (uint64_t v : fp) {
        c.xmm[i].u64[0] = v;
        c.xmm[i].u64[1] = 0xA5A5A5A5A5A5A5A5ull;
        ++i;
    }
    for (; i < 8; ++i) c.xmm[i].u64[0] = c.xmm[i].u64[1] = 0xBADBADBADBADBADBull;
    c.rax = 0xFEEDFACECAFEBEEFull;
    const uint64_t rsp0 = c.rsp;
    sc_push64(&c, kRet);
    sc_dispatch(&c, addr);
    return {c.rax, c.rsp - rsp0};
}

uint64_t gcall(const char *name, std::initializer_list<uint64_t> gp, std::initializer_list<uint64_t> fp = {}) {
    const Result r = gcall_r(imp(name), gp, fp);
    if (r.rsp_delta != 0) {
        ++g_fail;
        std::fprintf(stderr, "FALHOU: %s não emulou o `ret` (Δrsp = %" PRId64 ")\n", name, static_cast<int64_t>(r.rsp_delta));
    }
    ++g_checks;
    return r.rax;
}
uint32_t gcall32(const char *name, std::initializer_list<uint64_t> gp, std::initializer_list<uint64_t> fp = {}) {
    const uint64_t r = gcall(name, gp, fp);
    // retorno de 32 bits ou menos: zero-estendido (como `mov eax, …`)
    if ((r >> 32) != 0) {
        ++g_fail;
        std::fprintf(stderr, "FALHOU: %s devolveu rax=0x%016" PRIx64 " sem zero-extend\n", name, r);
    }
    ++g_checks;
    return static_cast<uint32_t>(r);
}
uint32_t gl_error() { return gcall32("_glGetError", {}); }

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

bool near(int a, int b) { return a - b <= 1 && b - a <= 1; }

/* ============================================================================================ 1 ===== */

void test_coverage() {
    std::printf("[1] cobertura: imports de OpenGL de out/phase0/imports.tsv × sc_register_gl_real_shims\n");
    if (!g.headless_ok) std::fprintf(stderr, "sc_register_all_headless_shims: %s\n", g.headless_err.c_str());
    if (!g.real_ok) std::fprintf(stderr, "sc_register_gl_real_shims: %s\n", g.real_err.c_str());
    CHECK(g.headless_ok);
    CHECK(g.real_ok);
    CHECK_EQ(sc_gl_real_import_count(), 337u);

    const auto rows = read_tsv(std::string(g_phase0) + "/imports.tsv");
    std::set<std::string> tsv;
    uint32_t total = 0, real = 0, cgl = 0;
    for (const auto &r : rows) {
        if (r.size() < 3 || r[1] != "OpenGL" || r[2] != "funcao") continue;
        ++total;
        tsv.insert(r[0]);
        if (r[0].starts_with("_CGL")) ++cgl;
        const int64_t slot = g.rt->import_slot_of(imp(r[0]));
        const ScFn cur = slot >= 0 ? g.rt->import_shim(static_cast<uint32_t>(slot)) : nullptr;
        const ScFn want = sc_gl_real_find(r[0]);
        const ScFn noop = sc_shims_find(r[0]);
        if (cur && want && cur == want && cur != noop) ++real;
        else std::fprintf(stderr, "FALTANDO shim real: %s (slot %" PRId64 ")\n", r[0].c_str(), slot);
    }
    std::set<std::string> table;
    for (size_t i = 0; i < sc_gl_real_import_count(); ++i) table.insert(sc_gl_real_import_name(i));
    CHECK(tsv == table);
    CHECK_EQ(total, 337u);
    CHECK_EQ(cgl, 9u);
    CHECK_EQ(real, 337u);
    CHECK(sc_shims_unregistered_imports(*g.rt).empty());
    CHECK(sc_gl_real_find("CGLSetParameter") != nullptr);
    std::printf("    OpenGL %u/%u registrados com passthrough real (%u gl* + %u CGL*), 0 faltando\n", real, total, total - cgl, cgl);
}

/* ============================================================================================ 2 ===== */

void test_no_context() {
    std::printf("[2] sem contexto GL corrente: fallback no-op\n");
    sc_gl_real_reset_stats();
    CHECK(CGLGetCurrentContext() == nullptr);
    uint32_t id = 0;
    gcall("_glGenBuffers", {kHi | 1, A(&id)});
    CHECK(id != 0); // ID do no-op
    CHECK(gcall("_CGLGetCurrentContext", {}) != 0); // contexto virtual do no-op
    CHECK_EQ(gl_error(), 0u);
    const ScGlStats s = sc_gl_real_stats();
    CHECK(s.fallback_noop_calls >= 3);
    CHECK_EQ(s.calls, 0u);
    std::printf("    %" PRIu64 " chamadas desviadas ao no-op, 0 chamadas reais\n", s.fallback_noop_calls);
}

/* ============================================================================================ 3 ===== */

constexpr int kTex = 64;

const char *kVs = "#version 150 core\n"
                  "in vec2 pos;\n"
                  "void main() { gl_Position = vec4(pos, 0.0, 1.0); }\n";
const char *kFs = "#version 150 core\n"
                  "uniform vec4 color;\n"
                  "out vec4 frag;\n"
                  "void main() { frag = color; }\n";

uint32_t compile(uint32_t type, const char *src) {
    const uint32_t sh = gcall32("_glCreateShader", {kHi | type});
    CHECK(sh != 0);
    const char *srcs[1] = {src};
    gcall("_glShaderSource", {kHi | sh, kHi | 1, A(srcs), 0});
    gcall("_glCompileShader", {kHi | sh});
    int32_t status = -1;
    gcall("_glGetShaderiv", {kHi | sh, kHi | GL_COMPILE_STATUS, A(&status)});
    CHECK_EQ(status, 1);
    if (status != 1) {
        char log[1024] = {};
        int32_t len = 0;
        gcall("_glGetShaderInfoLog", {sh, sizeof log, A(&len), A(log)});
        std::fprintf(stderr, "shader: %s\n", log);
    }
    return sh;
}

void test_real_core() {
    std::printf("[3] janela SDL3 oculta + contexto 3.2 Core real (GPU) pela faixa de imports\n");
    if (!SDL_InitSubSystem(SDL_INIT_VIDEO)) {
        std::fprintf(stderr, "SDL_InitSubSystem: %s\n", SDL_GetError());
        CHECK(false);
        return;
    }
    SDL_GL_ResetAttributes();
    SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
    SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
    SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 2);
    SDL_GL_SetAttribute(SDL_GL_CONTEXT_FLAGS, SDL_GL_CONTEXT_FORWARD_COMPATIBLE_FLAG);
    SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);
    SDL_GL_SetAttribute(SDL_GL_DEPTH_SIZE, 24);
    SDL_GL_SetAttribute(SDL_GL_STENCIL_SIZE, 8);
    const ScGlWindowConfig wc; // 1280×720, Core
    SDL_Window *win = SDL_CreateWindow("test_gl_real", wc.width, wc.height, SDL_WINDOW_OPENGL | SDL_WINDOW_HIDDEN);
    CHECK(win != nullptr);
    if (!win) return;
    SDL_GLContext glc = SDL_GL_CreateContext(win);
    CHECK(glc != nullptr);
    if (!glc) {
        std::fprintf(stderr, "SDL_GL_CreateContext: %s\n", SDL_GetError());
        SDL_DestroyWindow(win);
        return;
    }
    sc_gl_real_set_sdl_window(win, glc);
    sc_gl_real_reset_stats();
    CHECK(sc_gl_real_profile() == ScGlProfile::Core);
    const ScGlProfileReport rep = sc_gl_real_profile_report();
    CHECK_EQ(rep.total, 337u);
    CHECK_EQ(rep.cgl, 9u);
    CHECK_EQ(rep.native, 328u);
    CHECK_EQ(rep.unsupported, 0u);
    CHECK_EQ(rep.legacy_native_max, 201u);
    CHECK_EQ(rep.legacy_ext_max, 104u);
    CHECK_EQ(rep.core_max_version, 33u);
    std::printf("    perfil Core: %u/%u funções com ponto de entrada (%u gl* + %u CGL*), maior versão exigida GL %u.%u\n",
                rep.native + rep.cgl, rep.total, rep.native, rep.cgl, rep.core_max_version / 10, rep.core_max_version % 10);

    // ---- strings
    const char *vendor = P<const char>(gcall("_glGetString", {kHi | GL_VENDOR}));
    const char *renderer = P<const char>(gcall("_glGetString", {kHi | GL_RENDERER}));
    const char *version = P<const char>(gcall("_glGetString", {kHi | GL_VERSION}));
    const char *glsl = P<const char>(gcall("_glGetString", {GL_SHADING_LANGUAGE_VERSION}));
    CHECK(vendor && renderer && version && glsl);
    if (!vendor || !renderer || !version || !glsl) return;
    std::printf("    GL_VENDOR=\"%s\" GL_RENDERER=\"%s\" GL_VERSION=\"%s\" GLSL=\"%s\"\n", vendor, renderer, version, glsl);
    CHECK(std::atoi(version) >= 4 || std::strncmp(version, "3.2", 3) >= 0);
    CHECK(std::strstr(renderer, "Apple") != nullptr);
    int32_t major = 0, minor = 0, next = 0;
    gcall("_glGetIntegerv", {kHi | GL_MAJOR_VERSION, A(&major)});
    gcall("_glGetIntegerv", {kHi | GL_MINOR_VERSION, A(&minor)});
    gcall("_glGetIntegerv", {kHi | GL_NUM_EXTENSIONS, A(&next)});
    CHECK(major * 10 + minor >= 32);
    CHECK(next > 0);
    CHECK(gcall("_glGetStringi", {GL_EXTENSIONS, 0}) != 0);
    CHECK_EQ(gl_error(), 0u);

    // ---- buffers: glGenBuffers / glBindBuffer / glBufferData / glMapBuffer / glUnmapBuffer
    uint32_t buf = 0;
    gcall("_glGenBuffers", {kHi | 1, A(&buf)});
    CHECK(buf != 0);
    gcall("_glBindBuffer", {kHi | GL_ARRAY_BUFFER, kHi | buf});
    uint8_t data[96];
    for (int i = 0; i < 96; ++i) data[i] = static_cast<uint8_t>(i * 7 + 3);
    gcall("_glBufferData", {kHi | GL_ARRAY_BUFFER, 96 /* GLsizeiptr: 64 bits */, A(data), kHi | GL_DYNAMIC_DRAW});
    int32_t size = 0, usage = 0;
    gcall("_glGetBufferParameteriv", {GL_ARRAY_BUFFER, GL_BUFFER_SIZE, A(&size)});
    gcall("_glGetBufferParameteriv", {GL_ARRAY_BUFFER, GL_BUFFER_USAGE, A(&usage)});
    CHECK_EQ(size, 96);
    CHECK_EQ(usage, static_cast<int32_t>(GL_DYNAMIC_DRAW));
    CHECK_EQ(gcall32("_glIsBuffer", {kHi | buf}), 1u);
    const uint64_t mapped = gcall("_glMapBuffer", {kHi | GL_ARRAY_BUFFER, kHi | GL_READ_WRITE});
    CHECK(mapped != 0);
    if (mapped) {
        CHECK(std::memcmp(P<void>(mapped), data, 96) == 0);
        for (int i = 0; i < 96; ++i) P<uint8_t>(mapped)[i] = static_cast<uint8_t>(255 - i);
    }
    CHECK_EQ(gcall32("_glUnmapBuffer", {kHi | GL_ARRAY_BUFFER}), 1u);
    uint8_t back[96] = {};
    gcall("_glGetBufferSubData", {GL_ARRAY_BUFFER, 16, 32, A(back)});
    bool sub_ok = true;
    for (int i = 0; i < 32; ++i) sub_ok &= back[i] == static_cast<uint8_t>(255 - (16 + i));
    CHECK(sub_ok);
    CHECK_EQ(gl_error(), 0u);

    // ---- shaders e programa
    const uint32_t vs = compile(GL_VERTEX_SHADER, kVs);
    const uint32_t fs = compile(GL_FRAGMENT_SHADER, kFs);
    const uint32_t prog = gcall32("_glCreateProgram", {});
    CHECK(prog != 0);
    gcall("_glAttachShader", {kHi | prog, kHi | vs});
    gcall("_glAttachShader", {kHi | prog, kHi | fs});
    gcall("_glBindAttribLocation", {kHi | prog, kHi | 0, A("pos")});
    gcall("_glBindFragDataLocation", {kHi | prog, kHi | 0, A("frag")});
    gcall("_glLinkProgram", {kHi | prog});
    int32_t linked = -1;
    gcall("_glGetProgramiv", {kHi | prog, kHi | GL_LINK_STATUS, A(&linked)});
    CHECK_EQ(linked, 1);
    const int32_t loc = static_cast<int32_t>(gcall32("_glGetUniformLocation", {kHi | prog, A("color")}));
    CHECK(loc >= 0);
    CHECK_EQ(static_cast<int32_t>(gcall32("_glGetUniformLocation", {prog, A("nao_existe")})), -1);
    CHECK_EQ(static_cast<int32_t>(gcall32("_glGetAttribLocation", {prog, A("pos")})), 0);
    gcall("_glUseProgram", {kHi | prog});
    gcall("_glUniform4f", {kHi | static_cast<uint32_t>(loc)}, {F(1.0f), F(0.0f), F(0.5f), F(1.0f)});
    float u[4] = {-1, -1, -1, -1};
    gcall("_glGetUniformfv", {prog, static_cast<uint32_t>(loc), A(u)});
    CHECK(u[0] == 1.0f && u[1] == 0.0f && u[2] == 0.5f && u[3] == 1.0f);
    CHECK_EQ(gl_error(), 0u);

    // ---- textura: glTexImage2D com 9 argumentos (format, type, pixels na pilha guest)
    std::vector<uint8_t> pix(kTex * kTex * 4);
    for (int y = 0; y < kTex; ++y)
        for (int x = 0; x < kTex; ++x) {
            uint8_t *p = &pix[(y * kTex + x) * 4];
            p[0] = static_cast<uint8_t>(x * 4);
            p[1] = static_cast<uint8_t>(y * 4);
            p[2] = static_cast<uint8_t>((x ^ y) * 3);
            p[3] = 255;
        }
    uint32_t tex = 0;
    gcall("_glGenTextures", {kHi | 1, A(&tex)});
    CHECK(tex != 0);
    gcall("_glBindTexture", {kHi | GL_TEXTURE_2D, kHi | tex});
    gcall("_glTexParameteri", {GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST});
    gcall("_glTexParameteri", {GL_TEXTURE_2D, GL_TEXTURE_MAG_FILTER, GL_NEAREST});
    gcall("_glPixelStorei", {GL_UNPACK_ALIGNMENT, 1});
    gcall("_glTexImage2D", {kHi | GL_TEXTURE_2D, kHi | 0, kHi | GL_RGBA8, kHi | kTex, kHi | kTex, kHi | 0,
                            /* pilha: */ kHi | GL_RGBA, kHi | GL_UNSIGNED_BYTE, A(pix.data())});
    CHECK_EQ(gl_error(), 0u);
    int32_t tw = 0, th = 0, tfmt = 0;
    gcall("_glGetTexLevelParameteriv", {GL_TEXTURE_2D, 0, GL_TEXTURE_WIDTH, A(&tw)});
    gcall("_glGetTexLevelParameteriv", {GL_TEXTURE_2D, 0, GL_TEXTURE_HEIGHT, A(&th)});
    gcall("_glGetTexLevelParameteriv", {GL_TEXTURE_2D, 0, GL_TEXTURE_INTERNAL_FORMAT, A(&tfmt)});
    CHECK_EQ(tw, kTex);
    CHECK_EQ(th, kTex);
    CHECK_EQ(tfmt, static_cast<int32_t>(GL_RGBA8));
    std::vector<uint8_t> tback(pix.size(), 0);
    gcall("_glGetTexImage", {GL_TEXTURE_2D, 0, GL_RGBA, GL_UNSIGNED_BYTE, A(tback.data())});
    CHECK(tback == pix);
    // glTexSubImage2D (9 argumentos): um bloco 2×2 em (5, 7)
    const uint8_t blk[16] = {9, 8, 7, 255, 6, 5, 4, 255, 3, 2, 1, 255, 11, 22, 33, 255};
    gcall("_glTexSubImage2D", {GL_TEXTURE_2D, 0, kHi | 5, kHi | 7, kHi | 2, kHi | 2, kHi | GL_RGBA, kHi | GL_UNSIGNED_BYTE, A(blk)});
    for (int y = 0; y < 2; ++y) std::memcpy(&pix[((7 + y) * kTex + 5) * 4], &blk[y * 8], 8);

    // ---- FBO com a textura
    uint32_t fbo = 0;
    gcall("_glGenFramebuffers", {kHi | 1, A(&fbo)});
    CHECK(fbo != 0);
    gcall("_glBindFramebuffer", {kHi | GL_FRAMEBUFFER, kHi | fbo});
    gcall("_glFramebufferTexture2D", {kHi | GL_FRAMEBUFFER, kHi | GL_COLOR_ATTACHMENT0, kHi | GL_TEXTURE_2D, kHi | tex, kHi | 0});
    CHECK_EQ(gcall32("_glCheckFramebufferStatus", {kHi | GL_FRAMEBUFFER}), static_cast<uint32_t>(GL_FRAMEBUFFER_COMPLETE));
    CHECK_EQ(gcall32("_glIsFramebuffer", {fbo}), 1u);

    // glReadPixels (7 argumentos: pixels na pilha) devolve o que glTexImage2D/glTexSubImage2D subiram
    gcall("_glPixelStorei", {GL_PACK_ALIGNMENT, 1});
    std::vector<uint8_t> rb(pix.size(), 0);
    gcall("_glReadPixels", {kHi | 0, kHi | 0, kHi | kTex, kHi | kTex, kHi | GL_RGBA, kHi | GL_UNSIGNED_BYTE, /* pilha: */ A(rb.data())});
    CHECK(rb == pix);
    uint8_t one[4] = {};
    gcall("_glReadPixels", {kHi | 6, kHi | 8, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, A(one)});
    CHECK(std::memcmp(one, &pix[(8 * kTex + 6) * 4], 4) == 0);
    CHECK(std::memcmp(one, &blk[12], 4) == 0); // (6, 8) = 4º texel do bloco
    CHECK_EQ(gl_error(), 0u);

    // glClearColor (xmm0..3) + glClear + glReadPixels: a cor limpa volta da GPU
    gcall("_glViewport", {0, 0, kHi | kTex, kHi | kTex});
    gcall("_glClearColor", {}, {F(0.25f), F(0.5f), F(0.75f), F(1.0f)});
    float cc[4] = {};
    gcall("_glGetFloatv", {GL_COLOR_CLEAR_VALUE, A(cc)});
    CHECK(cc[0] == 0.25f && cc[1] == 0.5f && cc[2] == 0.75f && cc[3] == 1.0f);
    gcall("_glClear", {kHi | GL_COLOR_BUFFER_BIT});
    std::fill(rb.begin(), rb.end(), 0);
    gcall("_glReadPixels", {0, 0, kTex, kTex, GL_RGBA, GL_UNSIGNED_BYTE, A(rb.data())});
    bool clear_ok = true;
    for (int i = 0; i < kTex * kTex; ++i)
        clear_ok &= near(rb[i * 4], 64) && near(rb[i * 4 + 1], 128) && near(rb[i * 4 + 2], 191) && rb[i * 4 + 3] == 255;
    CHECK(clear_ok);
    std::printf("    glClearColor(0.25, 0.5, 0.75, 1) → glReadPixels = (%u, %u, %u, %u) em %d×%d pixels\n", rb[0], rb[1], rb[2],
                rb[3], kTex, kTex);
    CHECK_EQ(gl_error(), 0u);

    // desenho: VAO + glVertexAttribPointer (6 argumentos) + glDrawArrays com a cor do glUniform4f
    uint32_t vao = 0, vbo = 0;
    gcall("_glGenVertexArrays", {1, A(&vao)});
    gcall("_glBindVertexArray", {kHi | vao});
    CHECK_EQ(gcall32("_glIsVertexArray", {vao}), 1u);
    gcall("_glGenBuffers", {1, A(&vbo)});
    gcall("_glBindBuffer", {GL_ARRAY_BUFFER, vbo});
    const float tri[6] = {-1.f, -1.f, 3.f, -1.f, -1.f, 3.f};
    gcall("_glBufferData", {GL_ARRAY_BUFFER, sizeof tri, A(tri), GL_STATIC_DRAW});
    gcall("_glVertexAttribPointer", {kHi | 0, kHi | 2, kHi | GL_FLOAT, 0xFFFFFF00ull | GL_FALSE, kHi | 0, 0});
    gcall("_glEnableVertexAttribArray", {kHi | 0});
    gcall("_glVertexAttribDivisorARB", {0, 0});
    const uint64_t draws0 = sc_gl_real_stats().draw_calls;
    gcall("_glDrawArrays", {kHi | GL_TRIANGLES, kHi | 0, kHi | 3});
    CHECK_EQ(sc_gl_real_stats().draw_calls - draws0, 1u);
    std::fill(rb.begin(), rb.end(), 0);
    gcall("_glReadPixels", {0, 0, kTex, kTex, GL_RGBA, GL_UNSIGNED_BYTE, A(rb.data())});
    bool draw_ok = true;
    for (int i = 0; i < kTex * kTex; ++i)
        draw_ok &= rb[i * 4] == 255 && rb[i * 4 + 1] == 0 && near(rb[i * 4 + 2], 128) && rb[i * 4 + 3] == 255;
    CHECK(draw_ok);
    std::printf("    glUniform4f(1, 0, 0.5, 1) + glDrawArrays → glReadPixels = (%u, %u, %u, %u)\n", rb[0], rb[1], rb[2], rb[3]);
    CHECK_EQ(gl_error(), 0u);

    // sync (3.2) e APPLE_fence (passthrough no Core)
    const uint64_t sync = gcall("_glFenceSync", {GL_SYNC_GPU_COMMANDS_COMPLETE, 0});
    CHECK(sync != 0);
    const uint32_t wr = gcall32("_glClientWaitSync", {sync, GL_SYNC_FLUSH_COMMANDS_BIT, 1000000000ull});
    CHECK(wr == GL_ALREADY_SIGNALED || wr == GL_CONDITION_SATISFIED);
    CHECK_EQ(gcall32("_glIsSync", {sync}), 1u);
    gcall("_glDeleteSync", {sync});
    uint32_t fence = 0;
    gcall("_glGenFencesAPPLE", {1, A(&fence)});
    CHECK(fence != 0);
    gcall("_glSetFenceAPPLE", {fence});
    gcall("_glFinishFenceAPPLE", {fence});
    CHECK_EQ(gcall32("_glTestFenceAPPLE", {fence}), 1u);
    gcall("_glDeleteFencesAPPLE", {1, A(&fence)});
    // double em xmm0/xmm1 (glClearDepth / glDepthRange) e float (glPolygonOffset, glLineWidth)
    gcall("_glClearDepth", {}, {D(0.75)});
    double depth_range[2] = {};
    gcall("_glDepthRange", {}, {D(0.125), D(0.875)});
    gcall("_glGetDoublev", {GL_DEPTH_RANGE, A(depth_range)});
    CHECK(depth_range[0] == 0.125 && depth_range[1] == 0.875);
    double cd = 0;
    gcall("_glGetDoublev", {GL_DEPTH_CLEAR_VALUE, A(&cd)});
    CHECK(cd == 0.75);
    gcall("_glPolygonOffset", {}, {F(1.5f), F(-2.0f)});
    float po[2] = {};
    gcall("_glGetFloatv", {GL_POLYGON_OFFSET_FACTOR, A(&po[0])});
    gcall("_glGetFloatv", {GL_POLYGON_OFFSET_UNITS, A(&po[1])});
    CHECK(po[0] == 1.5f && po[1] == -2.0f);
    // GLint64 de retorno por ponteiro e GLboolean em GPR (glColorMask com lixo nos bits altos)
    int64_t max_size = 0;
    gcall("_glGetInteger64v", {GL_MAX_TEXTURE_SIZE, A(&max_size)});
    CHECK(max_size >= 4096);
    gcall("_glColorMask", {0xFFFFFF01ull, 0xFFFFFF00ull, 0xFFFFFF01ull, 0xFFFFFF01ull});
    uint8_t cm[4] = {9, 9, 9, 9};
    gcall("_glGetBooleanv", {GL_COLOR_WRITEMASK, A(cm)});
    CHECK(cm[0] == 1 && cm[1] == 0 && cm[2] == 1 && cm[3] == 1);
    gcall("_glColorMask", {1, 1, 1, 1});
    CHECK_EQ(gl_error(), 0u);

    // ---- CGL ligados ao contexto SDL3
    const uint64_t cur = gcall("_CGLGetCurrentContext", {});
    CHECK(cur != 0);
    CHECK_EQ(cur, A(CGLGetCurrentContext()));
    const uint64_t fake = 0x5C0FFEE000ull; // ex. -[NSOpenGLContext CGLContextObj] da plataforma headless
    CHECK_EQ(gcall32("_CGLSetCurrentContext", {fake}), 0u);
    CHECK_EQ(gcall("_CGLGetCurrentContext", {}), fake);
    CHECK_EQ(gl_error(), 0u); // o GL continua no contexto SDL3
    CHECK_EQ(gcall32("_CGLLockContext", {fake}), 0u);
    CHECK_EQ(gcall32("_CGLUnlockContext", {fake}), 0u);
    CHECK_EQ(gcall32("_CGLSetCurrentContext", {cur}), 0u);
    CHECK_EQ(gcall("_CGLGetCurrentContext", {}), cur);
    int32_t sdl_si = -7, si = -9;
    SDL_GL_GetSwapInterval(&sdl_si);
    CHECK_EQ(gcall32("_CGLGetParameter", {cur, kHi | kCGLCPSwapInterval, A(&si)}), 0u);
    CHECK_EQ(si, sdl_si);
    // CGLSetParameter (não é import): pelo dlsym guest → slot de dlsym → SDL_GL_SetSwapInterval
    const uint64_t set_param = gcall("_dlsym", {static_cast<uint64_t>(-2) /* RTLD_DEFAULT */, A("CGLSetParameter")});
    CHECK(set_param != 0);
    if (set_param) {
        const int32_t zero = 0, one_i = 1;
        CHECK_EQ(static_cast<uint32_t>(gcall_r(set_param, {cur, kCGLCPSwapInterval, A(&zero)}).rax), 0u);
        CHECK_EQ(gcall32("_CGLGetParameter", {cur, kCGLCPSwapInterval, A(&si)}), 0u);
        CHECK_EQ(si, 0);
        SDL_GL_GetSwapInterval(&sdl_si);
        CHECK_EQ(sdl_si, 0);
        CHECK_EQ(static_cast<uint32_t>(gcall_r(set_param, {cur, kCGLCPSwapInterval, A(&one_i)}).rax), 0u);
        SDL_GL_GetSwapInterval(&sdl_si);
        CHECK_EQ(sdl_si, 1);
    }
    uint64_t rend = 0;
    int32_t nrend = 0;
    CHECK_EQ(gcall32("_CGLQueryRendererInfo", {kHi | 1, A(&rend), A(&nrend)}), 0u);
    CHECK(rend != 0 && nrend >= 1);
    int32_t accel = 0, vram = 0, rid = 0, glmaj = 0;
    for (int32_t r = 0; r < nrend; ++r) {
        int32_t a = 0;
        if (gcall32("_CGLDescribeRenderer", {rend, static_cast<uint32_t>(r), kCGLRPAccelerated, A(&a)}) == 0 && a) {
            accel = 1;
            gcall32("_CGLDescribeRenderer", {rend, static_cast<uint32_t>(r), kCGLRPVideoMemoryMegabytes, A(&vram)});
            gcall32("_CGLDescribeRenderer", {rend, static_cast<uint32_t>(r), kCGLRPRendererID, A(&rid)});
            gcall32("_CGLDescribeRenderer", {rend, static_cast<uint32_t>(r), kCGLRPMajorGLVersion, A(&glmaj)});
            break;
        }
    }
    CHECK_EQ(accel, 1);
    CHECK(vram > 0);
    CHECK_EQ(gcall32("_CGLDestroyRendererInfo", {rend}), 0u);
    std::printf("    CGL: %d renderer(s), acelerado id=0x%08X VRAM=%d MB GL major=%d; apelido de contexto OK; swap interval via SDL3\n",
                nrend, static_cast<uint32_t>(rid), vram, glmaj);

    // ---- CGLFlushDrawable → SDL_GL_SwapWindow
    gcall("_glBindFramebuffer", {GL_FRAMEBUFFER, 0});
    gcall("_glViewport", {0, 0, static_cast<uint32_t>(wc.width), static_cast<uint32_t>(wc.height)});
    gcall("_glClearColor", {}, {F(0.1f), F(0.2f), F(0.3f), F(1.0f)});
    gcall("_glClear", {GL_COLOR_BUFFER_BIT});
    const uint64_t swaps0 = sc_gl_real_stats().swap_count;
    CHECK_EQ(gcall32("_CGLFlushDrawable", {cur}), 0u);
    CHECK_EQ(sc_gl_real_stats().swap_count - swaps0, 1u);
    CHECK_EQ(sc_gl_real_stats().swap_count, 1u);

    // ---- limpeza (pelo guest) e erro final
    gcall("_glDeleteFramebuffers", {1, A(&fbo)});
    gcall("_glDeleteTextures", {1, A(&tex)});
    gcall("_glDeleteBuffers", {1, A(&buf)});
    gcall("_glDeleteBuffers", {1, A(&vbo)});
    gcall("_glDeleteVertexArrays", {1, A(&vao)});
    gcall("_glUseProgram", {0});
    gcall("_glDeleteProgram", {prog});
    gcall("_glDeleteShader", {vs});
    gcall("_glDeleteShader", {fs});
    CHECK_EQ(gcall32("_glIsTexture", {tex}), 0u);
    CHECK_EQ(gl_error(), 0u);
    const ScGlStats s = sc_gl_real_stats();
    CHECK_EQ(s.gl_errors, 0u);
    CHECK_EQ(s.unsupported_calls, 0u);
    CHECK_EQ(s.fallback_noop_calls, 0u);
    CHECK_EQ(s.draw_calls, 1u);
    std::printf("    stats: %" PRIu64 " chamadas GL reais, %" PRIu64 " draw, %" PRIu64 " swap, %" PRIu64 " erros GL, glGetError() = 0\n",
                s.calls, s.draw_calls, s.swap_count, s.gl_errors);

    sc_gl_real_set_sdl_window(nullptr, nullptr);
    SDL_GL_MakeCurrent(win, nullptr);
    SDL_GL_DestroyContext(glc);
    SDL_DestroyWindow(win);
    CHECK(CGLGetCurrentContext() == nullptr);
}

/* ============================================================================================ 4 ===== */

void test_legacy() {
    std::printf("[4] perfil Legacy 2.1 (diagnóstico): aliases de extensão e funções sem caminho\n");
    ScGlWindowConfig cfg;
    cfg.width = 64;
    cfg.height = 64;
    cfg.hidden = true;
    cfg.core_profile = false;
    ScGlWindow w;
    std::string err;
    const bool ok = sc_gl_real_create_window(cfg, &w, &err);
    if (!ok) std::fprintf(stderr, "sc_gl_real_create_window: %s\n", err.c_str());
    CHECK(ok);
    if (!ok) return;
    CHECK(w.profile == ScGlProfile::Legacy21);
    const ScGlProfileReport r = sc_gl_real_profile_report();
    std::printf("    GL_VERSION=\"%s\": %u nativas (GL <= 2.1) + %u por extensão + %u sem caminho (+ %u CGL) = %u/337 utilizáveis\n",
                P<const char>(gcall("_glGetString", {GL_VERSION})), r.native, r.via_extension, r.unsupported, r.cgl,
                r.native + r.via_extension + r.cgl);
    CHECK_EQ(r.native, 201u);
    CHECK_EQ(r.via_extension, 104u);
    CHECK_EQ(r.unsupported, 23u);
    CHECK(std::strncmp(P<const char>(gcall("_glGetString", {GL_VERSION})), "2.1", 3) == 0);
    sc_gl_real_reset_stats();
    // glGenVertexArrays → glGenVertexArraysAPPLE (APPLE_vertex_array_object)
    uint32_t vao = 0;
    gcall("_glGenVertexArrays", {1, A(&vao)});
    CHECK(vao != 0);
    gcall("_glBindVertexArray", {vao});
    CHECK_EQ(gcall32("_glIsVertexArray", {vao}), 1u);
    // FBO (ARB_framebuffer_object, mesmo nome) + clear + readback
    uint32_t tex = 0, fbo = 0;
    gcall("_glGenTextures", {1, A(&tex)});
    gcall("_glBindTexture", {GL_TEXTURE_2D, tex});
    gcall("_glTexImage2D", {GL_TEXTURE_2D, 0, GL_RGBA8, 8, 8, 0, GL_RGBA, GL_UNSIGNED_BYTE, 0});
    gcall("_glGenFramebuffers", {1, A(&fbo)});
    gcall("_glBindFramebuffer", {GL_FRAMEBUFFER, fbo});
    gcall("_glFramebufferTexture2D", {GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, tex, 0});
    CHECK_EQ(gcall32("_glCheckFramebufferStatus", {GL_FRAMEBUFFER}), static_cast<uint32_t>(GL_FRAMEBUFFER_COMPLETE));
    gcall("_glViewport", {0, 0, 8, 8});
    gcall("_glClearColor", {}, {F(1.0f), F(0.0f), F(0.0f), F(1.0f)});
    gcall("_glClear", {GL_COLOR_BUFFER_BIT});
    uint8_t px[4] = {};
    gcall("_glReadPixels", {3, 3, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, A(px)});
    CHECK(px[0] == 255 && px[1] == 0 && px[2] == 0 && px[3] == 255);
    CHECK_EQ(gl_error(), 0u);
    // sem caminho no 2.1: glGetStringi → no-op neutro (rax = 0)
    CHECK_EQ(gcall("_glGetStringi", {GL_EXTENSIONS, 0}), 0u);
    CHECK_EQ(sc_gl_real_stats().unsupported_calls, 1u);
    gcall("_glDeleteFramebuffers", {1, A(&fbo)});
    gcall("_glDeleteTextures", {1, A(&tex)});
    gcall("_glDeleteVertexArrays", {1, A(&vao)});
    CHECK_EQ(gl_error(), 0u);
    std::printf("    glGenVertexArrays→APPLE id=%u, FBO ARB completo, glReadPixels = (%u, %u, %u, %u), glGetStringi → no-op\n", vao,
                px[0], px[1], px[2], px[3]);
    sc_gl_real_destroy_window(&w);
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
    g.headless_ok = sc_register_all_headless_shims(*g.rt, cfg, &g.headless_err);
    g.real_ok = sc_register_gl_real_shims(*g.rt, &g.real_err);
    g.rt->install();
    g.st = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!g.st) return false;
    g_main = CpuCtx{};
    g_main.image_base_host = P<uint8_t>(g.l->base_host());
    g_main.mxcsr = 0x1F80;
    g_main.rsp = g.st->top() - 16384;
    sc_shims_bind_thread(&g_main, g.st.get());
    ScGlRealOptions opts;
    opts.quiet = true;
    sc_gl_real_set_options(opts);
    return true;
}

} // namespace

int main(int argc, char **argv) {
    if (argc > 1) g_binary = argv[1];
    if (argc > 2) g_fixups = argv[2];
    std::printf("test_gl_real (%s)\n",
#if defined(__x86_64__)
                "x86_64"
#else
                "arm64"
#endif
    );
    if (!setup_runtime()) {
        std::printf("FALHOU: runtime não carregou\n");
        return 1;
    }
    test_coverage();
    test_no_context();
    test_real_core();
    test_legacy();
    SDL_Quit();
    std::printf("%d verificações, %d falhas\n", g_checks, g_fail);
    return g_fail != 0;
}
