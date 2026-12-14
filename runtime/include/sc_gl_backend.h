/*
 * sc_gl_backend.h — Fase 4 (D8): passthrough OpenGL REAL para os 337 imports de OpenGL.framework do
 * SimCitysub (328 gl* + 9 CGL*), sobre SDL3 + o OpenGL nativo do macOS (arm64, Apple Silicon).
 *
 * Substitui os shims no-op de sc_shims_gl_noop.cpp: sc_register_gl_real_shims() sobrescreve os 337
 * slots da faixa de imports depois de sc_register_all_headless_shims().
 *
 * Perfil exigido pelo SimCitysub — OpenGL 3.2 CORE (forward-compatible):
 *   - nenhum import de pipeline fixo (glBegin/glMatrixMode/glVertexPointer/ARB_vertex_program…);
 *   - usa a superfície GL 3.x pelo nome core: VAO sem sufixo (glGenVertexArrays/glBindVertexArray),
 *     UBO (glGetUniformBlockIndex/glUniformBlockBinding), glTexBuffer, glFenceSync/glClientWaitSync,
 *     glDrawElementsInstancedBaseVertex, glTexImage2DMultisample/glSampleMaski (3.2), glQueryCounter/
 *     glGetQueryObjecti64v (3.3), glGetStringi, glClearBuffer*, glMapBufferRange;
 *   - extensões: glVertexAttribDivisorARB (ARB_instanced_arrays, anunciada no Core do macOS) e os 8 de
 *     GL_APPLE_fence (não anunciada no Core, mas os pontos de entrada funcionam: medido no M1 Max).
 *   No macOS, pedir 3.2 Core devolve o contexto 4.1 (GL_VERSION "4.1 Metal - xx"): as 328 gl* são de
 *   GL <= 3.3 e as 337 funcionam nele.
 *   O perfil Legacy 2.1 (compatibilidade) também é suportado para diagnóstico: 201 gl* nativas de
 *   GL <= 2.1 + 9 CGL, 104 por alias de extensão anunciada (ARB_framebuffer_object, ARB_sync,
 *   ARB_draw_elements_base_vertex, ARB_provoking_vertex, ARB_draw_instanced, ARB_instanced_arrays,
 *   ARB_color_buffer_float, APPLE_vertex_array_object, APPLE_flush_buffer_range, APPLE_fence,
 *   EXT_gpu_shader4, EXT_transform_feedback, EXT_draw_buffers2, EXT_texture_integer,
 *   EXT_geometry_shader4, EXT_timer_query, NV_conditional_render — ex. glGenVertexArrays →
 *   glGenVertexArraysAPPLE, glUniform1ui → glUniform1uiEXT) e 23 sem caminho (UBO, glTexBuffer,
 *   glClearBuffer*, glMapBufferRange, glGetStringi, multisample textures, glQueryCounter…): essas
 *   logam uma vez e viram no-op neutro (rax = 0).
 *
 * Resolução: os pontos de entrada saem de dlopen(OpenGL.framework) + dlsym (fallback
 * SDL_GL_GetProcAddress), numa tabela preenchida na vinculação do contexto (ou preguiçosamente na
 * primeira chamada com contexto corrente). As assinaturas vêm dos protótipos do SDK (decltype), então
 * a leitura SysV AMD64 (D6) de cada função é a do header: inteiros/ponteiros em rdi..r9 e depois na
 * pilha guest (rsp + 8…; ex. glTexImage2D tem 9 argumentos → format/type/pixels na pilha), float/
 * double em xmm0..7, retorno em rax (inteiros curtos zero-estendidos) e `ret` emulado.
 *
 * Sem contexto GL corrente na thread (e sem janela vinculada), chamar o OpenGL real derrubaria o
 * processo (dispatch nulo): por padrão a chamada cai no shim no-op correspondente (contado em
 * ScGlStats::fallback_noop_calls).
 *
 * CGL*: CGLGetCurrentContext/CGLSetCurrentContext gerenciam o contexto SDL3 vinculado (um handle não
 * real vindo da plataforma, ex. -[NSOpenGLContext CGLContextObj] headless, vira apelido do contexto
 * SDL3 na thread); CGLFlushDrawable → SDL_GL_SwapWindow; CGLGetParameter/CGLSetParameter
 * (kCGLCPSwapInterval) → SDL_GL_GetSwapInterval/SDL_GL_SetSwapInterval; CGLLock/UnlockContext no
 * CGLContextObj real do SDL3; CGLQueryRendererInfo/CGLDescribeRenderer/CGLDestroyRendererInfo reais.
 * CGLSetParameter não é import do SimCitysub: fica disponível por dlsym ("CGLSetParameter").
 */
#ifndef SC_GL_BACKEND_H
#define SC_GL_BACKEND_H

#include <cstddef>
#include <cstdint>
#include <string>
#include <string_view>

#include "sc_cpu_ctx.h"
#include "sc_runtime.h"

/* Janela SDL3 + contexto GL (sc_gl_real_create_window). */
struct ScGlWindowConfig {
    int width = 1280;
    int height = 720;
    const char *title = "SimCity (sc-runtime)";
    bool hidden = false;
    /* true: OpenGL 3.2 Core forward-compatible (o que o SimCitysub exige; o macOS devolve 4.1).
     * false: Legacy 2.1 (compatibilidade) — diagnóstico, com 23 funções sem caminho (no-op). */
    bool core_profile = true;
    int depth_bits = 24;
    int stencil_bits = 8;
    int msaa_samples = 0; /* 0 = sem multisample no framebuffer padrão */
    int swap_interval = 1;
    bool high_pixel_density = false;
};

enum class ScGlProfile : uint32_t {
    None = 0,     /* nenhum contexto resolvido ainda */
    Legacy21 = 1, /* GL_VERSION 2.x */
    Core = 2,     /* GL_VERSION >= 3.2 (macOS: 4.1) */
};

struct ScGlWindow {
    void *sdl_window = nullptr;     /* SDL_Window* */
    void *sdl_gl_context = nullptr; /* SDL_GLContext */
    ScGlProfile profile = ScGlProfile::None;
};

/* Contadores de diagnóstico (instantâneo; atômicos internamente). */
struct ScGlStats {
    uint64_t calls = 0;               /* chamadas a shims gl* com passthrough real */
    uint64_t draw_calls = 0;          /* glDraw* / glMultiDraw* (11 funções) */
    uint64_t swap_count = 0;          /* CGLFlushDrawable → SDL_GL_SwapWindow (ou CGLFlushDrawable real) */
    uint64_t gl_errors = 0;           /* glGetError != 0 devolvido ao guest (+ check_errors) */
    uint32_t last_gl_error = 0;
    uint64_t fallback_noop_calls = 0; /* sem contexto corrente → shim no-op */
    uint64_t unsupported_calls = 0;   /* função sem ponto de entrada no perfil (no-op neutro) */
    uint64_t context_binds = 0;       /* CGLSetCurrentContext / sc_gl_real_set_sdl_window */
};

/* Resultado da última resolução da tabela (por perfil). */
struct ScGlProfileReport {
    ScGlProfile profile = ScGlProfile::None;
    uint32_t total = 0;           /* 337 */
    uint32_t cgl = 0;             /* 9 (sempre reais) */
    uint32_t native = 0;          /* gl* resolvidas pelo próprio nome no perfil */
    uint32_t via_extension = 0;   /* gl* resolvidas por alias/extensão (Legacy 2.1) */
    uint32_t unsupported = 0;     /* gl* sem caminho no perfil (no-op neutro) */
    uint32_t legacy_native_max = 0;   /* tabela estática: gl* de GL <= 2.1 (201) */
    uint32_t legacy_ext_max = 0;      /* tabela estática: gl* com alias de extensão no 2.1 (104) */
    uint32_t core_max_version = 0;    /* maior versão GL exigida entre as 328 (33 = 3.3) */
};

struct ScGlRealOptions {
    /* Sem contexto corrente nem janela → shim no-op (true) ou abort com o nome (false). */
    bool fallback_noop_without_context = true;
    /* Depois de cada gl* (exceto glGetError): glGetError real; erro → log + gl_errors. Consome o
     * erro (o guest não o verá) — só para depuração. */
    bool check_errors = false;
    bool quiet = false;
    /* M0 wgpu: conta chamadas por função gl* (para sc_gl_real_write_census). */
    bool enable_census = false;
    /* M0 wgpu: se não vazio, grava todo glShaderSource + manifest de programas vinculados. */
    std::string dump_shaders_dir;
};

/* Cria janela SDL3 (SDL_WINDOW_OPENGL [| SDL_WINDOW_HIDDEN]) + contexto GL do perfil pedido, torna-o
 * corrente, aplica o swap interval e chama sc_gl_real_set_sdl_window. Inicializa o subsistema de
 * vídeo do SDL3 se preciso. */
bool sc_gl_real_create_window(const ScGlWindowConfig &cfg, ScGlWindow *out, std::string *err = nullptr);
/* Desvincula (se for a janela vinculada), destrói contexto e janela. */
void sc_gl_real_destroy_window(ScGlWindow *w);

/* Vincula o contexto SDL3 GL ativo (SDL_Window*, SDL_GLContext): torna-o corrente nesta thread,
 * registra o CGLContextObj real dele e resolve a tabela para o perfil do contexto. nullptr/nullptr
 * desvincula (CGL* e gl* sem contexto voltam ao fallback). */
void sc_gl_real_set_sdl_window(void *sdl_window, void *sdl_gl_context);
ScGlProfile sc_gl_real_profile();

/* Hook pré-swap: chamado por CGLFlushDrawable (janela SDL3 vinculada) imediatamente antes de
 * SDL_GL_SwapWindow, na thread dona do contexto, com o frame do jogo já desenhado no back buffer —
 * é onde o overlay Dear ImGui (e a captura de tela) entram por cima do frame 3D. nullptr remove. */
using ScGlPreSwapHook = void (*)(void *user_data);
void sc_gl_real_set_pre_swap_hook(ScGlPreSwapHook fn, void *user_data);

/* Registra os 337/337 imports de OpenGL (sobrescreve os no-op). Falha se algum dos 337 nomes não
 * existir no loader ou se o runtime tiver import de OpenGL fora da tabela. Também registra
 * "CGLSetParameter" no dlsym (sc_shims_dlsym_register). */
bool sc_register_gl_real_shims(ScRuntime &rt, std::string *err = nullptr);

/* Os 337 nomes de import (com '_'), em ordem de out/phase0/imports.tsv. */
size_t sc_gl_real_import_count();
const char *sc_gl_real_import_name(size_t i);
/* Shim real pelo nome do import ("_glTexImage2D", "_CGLFlushDrawable") ou "CGLSetParameter". */
ScFn sc_gl_real_find(std::string_view import_name);

void sc_gl_real_set_options(const ScGlRealOptions &opts);
ScGlStats sc_gl_real_stats();
void sc_gl_real_reset_stats();
ScGlProfileReport sc_gl_real_profile_report();
bool sc_gl_real_write_census(const std::string &path);

#endif /* SC_GL_BACKEND_H */
