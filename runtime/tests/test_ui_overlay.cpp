// test_ui_overlay.cpp — Fase 4 (D8): overlay Dear ImGui + SDL3 + OpenGL.
//
// 1. Telemetria pura: ScUiFpsWindow (média móvel de 60 s) e ScUiFlythroughRecorder (gate ≥ 30 fps).
// 2. Descoberta real de cidades em <SimCityData>/Cities (> 200 .egb) + save de referência.
// 3. Janela SDL3 oculta, contexto OpenGL 3.2 Core: init, 5 frames completos (lista de cidades,
//    seleção por teclado + Enter, overlay oculto/HUD via F1, Tab, telemetria de 60 s, plataforma,
//    captura de mouse), glGetError() == 0, estado GL do "jogo" restaurado e pixels desenhados num
//    FBO do "jogo" mesmo com glColorMask(0,0,0,0) + GL_RASTERIZER_DISCARD deixados ligados.
// 4. Bônus: contexto OpenGL 2.1 Legacy com "#version 120" → backend imgui_impl_opengl2.
//
// Saída 77 (SKIP) se não houver sessão gráfica para criar a janela.
#include "sc_ui_overlay.h"

#include <SDL3/SDL.h>

#define GL_SILENCE_DEPRECATION 1
#include <OpenGL/gl3.h>

#include <chrono>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <fstream>
#include <string>
#include <vector>

#include <unistd.h>

#ifndef SC_UI_TEST_DATA_DIR
#define SC_UI_TEST_DATA_DIR "/Applications/SimCity.app/Contents/Resources/SimCityData"
#endif
#ifndef SC_UI_TEST_REF_SAVE
#define SC_UI_TEST_REF_SAVE ""
#endif

namespace {

int g_fail = 0;
int g_checks = 0;

#define CHECK(cond)                                                                    \
    do {                                                                               \
        ++g_checks;                                                                    \
        if (!(cond)) {                                                                 \
            ++g_fail;                                                                  \
            std::fprintf(stderr, "FALHA %s:%d: %s\n", __FILE__, __LINE__, #cond);      \
        }                                                                              \
    } while (0)

bool near(double a, double b, double eps) { return std::fabs(a - b) <= eps; }

// ------------------------------------------------------------------ 1. telemetria

void test_telemetry() {
    ScUiFpsWindow w(60.0);
    double t = 0.0;
    for (int i = 0; i < 3600; ++i) { t += 1.0 / 60.0; w.push(t, 1.0 / 60.0); }
    CHECK(near(w.avg_fps(), 60.0, 0.01));
    CHECK(near(w.covered_s(), 60.0, 0.05));
    CHECK(near(w.min_fps(), 60.0, 0.01));
    // 30 s a 25 fps: janela = 30 s @60 (1800 quadros) + 30 s @25 (750) → 2550/60 = 42,5 fps
    for (int i = 0; i < 750; ++i) { t += 0.04; w.push(t, 0.04); }
    CHECK(near(w.avg_fps(), 42.5, 0.1));
    CHECK(near(w.min_fps(), 25.0, 0.01));
    // mais 60 s a 25 fps: só 25 fps na janela
    for (int i = 0; i < 1500; ++i) { t += 0.04; w.push(t, 0.04); }
    CHECK(near(w.avg_fps(), 25.0, 0.01));
    CHECK(w.frames() <= 1501);
    w.clear();
    CHECK(w.avg_fps() == 0.0 && w.frames() == 0);

    // Percurso de 60 s a ~33 fps: termina exatamente uma vez, média ≥ 30 → passa no gate.
    ScUiFlythroughRecorder fr(60.0);
    fr.start(100.0);
    double ft = 100.0;
    int done_count = 0;
    for (int i = 0; i < 5000 && fr.active(); ++i) { ft += 0.03; done_count += fr.on_frame(ft) ? 1 : 0; }
    CHECK(done_count == 1);
    CHECK(fr.completed() && !fr.active());
    CHECK(fr.elapsed_s() >= 60.0 && fr.elapsed_s() < 60.05);
    CHECK(near(fr.avg_fps(), 1.0 / 0.03, 0.05));
    ScUiState st;
    fr.fill(st, 30.0);
    CHECK(st.flythrough_completed && !st.flythrough_active && st.flythrough_avg_fps >= st.gate_fps);
    // Interrompido no meio: não completa.
    fr.start(0.0);
    fr.on_frame(1.0);
    fr.stop(2.0);
    CHECK(!fr.active() && !fr.completed() && near(fr.elapsed_s(), 2.0, 1e-9));

    ScUiActions a;
    CHECK(!a.any());
    a.set_speed = 2;
    CHECK(a.any());
    a.reset();
    CHECK(!a.any() && a.set_speed == -1);
    std::printf("telemetria: ok (janela deslizante de 60 s, percurso 60 s)\n");
}

// ------------------------------------------------------------------ 2. cidades

std::vector<ScUiCity> test_discovery() {
    const std::string data_dir = SC_UI_TEST_DATA_DIR;
    auto cities = sc_ui_discover_cities(data_dir, SC_UI_TEST_REF_SAVE);
    std::size_t egb = 0, refs = 0;
    for (const ScUiCity &c : cities) {
        if (c.is_reference) ++refs;
        else if (c.path.size() > 4 && c.path.compare(c.path.size() - 4, 4, ".egb") == 0 && c.size_bytes > 0) ++egb;
    }
    std::printf("cidades: %zu .egb em %s/Cities (ref-city.save: %s)\n", egb, data_dir.c_str(),
                refs ? "sim" : "ausente");
    CHECK(egb > 200);
    for (std::size_t i = refs + 1; i < cities.size(); ++i) CHECK(cities[i - 1].name <= cities[i].name);
    CHECK(!cities.empty() && cities.back().path.find("/Cities/") != std::string::npos);

    // Save extra sempre vai para o topo marcado como referência.
    const std::filesystem::path tmp =
        std::filesystem::temp_directory_path() / ("sc_ui_ref_city_" + std::to_string(::getpid()) + ".save");
    { std::ofstream(tmp) << "SCSAVE"; }
    auto with_ref = sc_ui_discover_cities(data_dir, tmp.string());
    CHECK(!with_ref.empty() && with_ref.front().is_reference && with_ref.front().size_bytes == 6);
    CHECK(with_ref.size() == egb + 1);
    std::filesystem::remove(tmp);
    CHECK(sc_ui_discover_cities("/nonexistent/sc", "").empty());
    CHECK(sc_ui_discover_cities("", "/nonexistent/x.save").empty());
    return cities;
}

// ------------------------------------------------------------------ 3. GL

struct GlSnapshot {
    GLint program, active_tex, tex0, vao, array_buf, draw_fbo, unpack_align, unpack_row;
    GLint viewport[4], scissor[4], blend_src, blend_dst;
    GLboolean blend, cull, depth, stencil, scissor_test, srgb, discard, logic, depth_mask;
    GLboolean color_mask[4];

    static GlSnapshot take(bool core) {
        GlSnapshot s{};
        glGetIntegerv(GL_CURRENT_PROGRAM, &s.program);
        glGetIntegerv(GL_ACTIVE_TEXTURE, &s.active_tex);
        glActiveTexture(GL_TEXTURE0);
        glGetIntegerv(GL_TEXTURE_BINDING_2D, &s.tex0);
        glActiveTexture(static_cast<GLenum>(s.active_tex));
        if (core) glGetIntegerv(GL_VERTEX_ARRAY_BINDING, &s.vao);
        glGetIntegerv(GL_ARRAY_BUFFER_BINDING, &s.array_buf);
        glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &s.draw_fbo);
        glGetIntegerv(GL_UNPACK_ALIGNMENT, &s.unpack_align);
        glGetIntegerv(GL_UNPACK_ROW_LENGTH, &s.unpack_row);
        glGetIntegerv(GL_VIEWPORT, s.viewport);
        glGetIntegerv(GL_SCISSOR_BOX, s.scissor);
        glGetIntegerv(GL_BLEND_SRC_RGB, &s.blend_src);
        glGetIntegerv(GL_BLEND_DST_RGB, &s.blend_dst);
        s.blend = glIsEnabled(GL_BLEND);
        s.cull = glIsEnabled(GL_CULL_FACE);
        s.depth = glIsEnabled(GL_DEPTH_TEST);
        s.stencil = glIsEnabled(GL_STENCIL_TEST);
        s.scissor_test = glIsEnabled(GL_SCISSOR_TEST);
        if (core) {
            s.srgb = glIsEnabled(GL_FRAMEBUFFER_SRGB);
            s.discard = glIsEnabled(GL_RASTERIZER_DISCARD);
            s.logic = glIsEnabled(GL_COLOR_LOGIC_OP);
        }
        glGetBooleanv(GL_DEPTH_WRITEMASK, &s.depth_mask);
        glGetBooleanv(GL_COLOR_WRITEMASK, s.color_mask);
        return s;
    }
    bool operator==(const GlSnapshot &) const = default;
};

struct GameGl {
    GLuint fbo = 0, color = 0, tex = 0, vao = 0, vbo = 0, prog = 0;
    int w = 0, h = 0;
    bool core = true;

    bool create(int pw, int ph, bool is_core) {
        w = pw; h = ph; core = is_core;
        glGenTextures(1, &color);
        glBindTexture(GL_TEXTURE_2D, color);
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, w, h, 0, GL_RGBA, GL_UNSIGNED_BYTE, nullptr);
        glTexParameteri(GL_TEXTURE_2D, GL_TEXTURE_MIN_FILTER, GL_NEAREST);
        glGenFramebuffers(1, &fbo);
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glFramebufferTexture2D(GL_FRAMEBUFFER, GL_COLOR_ATTACHMENT0, GL_TEXTURE_2D, color, 0);
        const bool ok = glCheckFramebufferStatus(GL_FRAMEBUFFER) == GL_FRAMEBUFFER_COMPLETE;
        glGenTextures(1, &tex);
        glBindTexture(GL_TEXTURE_2D, tex);
        const unsigned char px[4] = {1, 2, 3, 4};
        glTexImage2D(GL_TEXTURE_2D, 0, GL_RGBA8, 1, 1, 0, GL_RGBA, GL_UNSIGNED_BYTE, px);
        if (core) glGenVertexArrays(1, &vao);
        glGenBuffers(1, &vbo);
        // Programa trivial do "jogo" (só para ter um GL_CURRENT_PROGRAM != 0 a preservar).
        const char *vs_src = core ? "#version 150\nin vec2 p; void main(){ gl_Position = vec4(p,0,1); }"
                                  : "#version 120\nattribute vec2 p; void main(){ gl_Position = vec4(p,0,1); }";
        const char *fs_src = core ? "#version 150\nout vec4 c; void main(){ c = vec4(1); }"
                                  : "#version 120\nvoid main(){ gl_FragColor = vec4(1); }";
        GLuint vs = glCreateShader(GL_VERTEX_SHADER), fs = glCreateShader(GL_FRAGMENT_SHADER);
        glShaderSource(vs, 1, &vs_src, nullptr); glCompileShader(vs);
        glShaderSource(fs, 1, &fs_src, nullptr); glCompileShader(fs);
        prog = glCreateProgram();
        glAttachShader(prog, vs); glAttachShader(prog, fs);
        glLinkProgram(prog);
        glDeleteShader(vs); glDeleteShader(fs);
        GLint linked = 0;
        glGetProgramiv(prog, GL_LINK_STATUS, &linked);
        return ok && linked;
    }

    // Limpa o alvo e deixa estado "hostil" típico de um motor no meio do frame.
    void begin_game_frame() {
        glBindFramebuffer(GL_FRAMEBUFFER, fbo);
        glDisable(GL_SCISSOR_TEST);
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        if (core) glDisable(GL_RASTERIZER_DISCARD);
        glViewport(0, 0, w, h);
        glClearColor(0, 0, 0, 0);
        glClear(GL_COLOR_BUFFER_BIT);

        glUseProgram(prog);
        glActiveTexture(GL_TEXTURE0);
        glBindTexture(GL_TEXTURE_2D, tex);
        glActiveTexture(GL_TEXTURE3);
        if (core) glBindVertexArray(vao);
        glBindBuffer(GL_ARRAY_BUFFER, vbo);
        glEnable(GL_DEPTH_TEST);
        glEnable(GL_CULL_FACE);
        glDisable(GL_BLEND);
        glBlendFunc(GL_ONE, GL_ZERO);
        glEnable(GL_SCISSOR_TEST);
        glScissor(1, 2, 3, 4);
        glViewport(5, 6, 7, 8);
        glDepthMask(GL_TRUE);
        glPixelStorei(GL_UNPACK_ALIGNMENT, 8);
        glPixelStorei(GL_UNPACK_ROW_LENGTH, 17);
        glColorMask(GL_FALSE, GL_FALSE, GL_FALSE, GL_FALSE);
        if (core) {
            glEnable(GL_FRAMEBUFFER_SRGB);
            glEnable(GL_RASTERIZER_DISCARD);
        }
    }

    std::size_t count_drawn_pixels() {
        std::vector<unsigned char> buf(static_cast<std::size_t>(w) * static_cast<std::size_t>(h) * 4);
        GLint prev_read = 0, prev_pack = 0;
        glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &prev_read);
        glGetIntegerv(GL_PACK_ALIGNMENT, &prev_pack);
        glBindFramebuffer(GL_READ_FRAMEBUFFER, fbo);
        glPixelStorei(GL_PACK_ALIGNMENT, 1);
        glReadPixels(0, 0, w, h, GL_RGBA, GL_UNSIGNED_BYTE, buf.data());
        glPixelStorei(GL_PACK_ALIGNMENT, prev_pack);
        glBindFramebuffer(GL_READ_FRAMEBUFFER, static_cast<GLuint>(prev_read));
        std::size_t n = 0;
        for (std::size_t i = 0; i < buf.size(); i += 4)
            if (buf[i] | buf[i + 1] | buf[i + 2] | buf[i + 3]) ++n;
        return n;
    }

    void destroy() {
        glBindFramebuffer(GL_FRAMEBUFFER, 0);
        glUseProgram(0);
        if (core) { glBindVertexArray(0); glDeleteVertexArrays(1, &vao); }
        glDeleteBuffers(1, &vbo);
        glDeleteProgram(prog);
        glDeleteTextures(1, &tex);
        glDeleteTextures(1, &color);
        glDeleteFramebuffers(1, &fbo);
    }
};

SDL_Event key_event(SDL_Window *win, SDL_Keycode key, SDL_Scancode sc, bool down) {
    SDL_Event e;
    SDL_zero(e);
    e.type = down ? SDL_EVENT_KEY_DOWN : SDL_EVENT_KEY_UP;
    e.key.timestamp = SDL_GetTicksNS();
    e.key.windowID = SDL_GetWindowID(win);
    e.key.key = key;
    e.key.scancode = sc;
    e.key.down = down;
    return e;
}

// Pressiona e solta; retorna o retorno de process_event no KEY_DOWN.
bool press(ScUiOverlay &ov, SDL_Window *win, SDL_Keycode key, SDL_Scancode sc) {
    SDL_Event d = key_event(win, key, sc, true), u = key_event(win, key, sc, false);
    const bool cap = ov.process_event(&d);
    ov.process_event(&u);
    return cap;
}

SDL_Event mouse_motion(SDL_Window *win, float x, float y) {
    SDL_Event e;
    SDL_zero(e);
    e.type = SDL_EVENT_MOUSE_MOTION;
    e.motion.timestamp = SDL_GetTicksNS();
    e.motion.windowID = SDL_GetWindowID(win);
    e.motion.x = x;
    e.motion.y = y;
    return e;
}

SDL_Event mouse_button(SDL_Window *win, float x, float y, bool down) {
    SDL_Event e;
    SDL_zero(e);
    e.type = down ? SDL_EVENT_MOUSE_BUTTON_DOWN : SDL_EVENT_MOUSE_BUTTON_UP;
    e.button.timestamp = SDL_GetTicksNS();
    e.button.windowID = SDL_GetWindowID(win);
    e.button.button = SDL_BUTTON_LEFT;
    e.button.down = down;
    e.button.clicks = 1;
    e.button.x = x;
    e.button.y = y;
    return e;
}

struct Window {
    SDL_Window *win = nullptr;
    SDL_GLContext ctx = nullptr;
    bool open(bool core) {
        SDL_GL_ResetAttributes();
        if (core) {
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_FLAGS, SDL_GL_CONTEXT_FORWARD_COMPATIBLE_FLAG);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_CORE);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 3);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 2);
        } else {
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_PROFILE_MASK, SDL_GL_CONTEXT_PROFILE_COMPATIBILITY);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MAJOR_VERSION, 2);
            SDL_GL_SetAttribute(SDL_GL_CONTEXT_MINOR_VERSION, 1);
        }
        SDL_GL_SetAttribute(SDL_GL_DOUBLEBUFFER, 1);
        SDL_GL_SetAttribute(SDL_GL_DEPTH_SIZE, 24);
        SDL_GL_SetAttribute(SDL_GL_STENCIL_SIZE, 8);
        win = SDL_CreateWindow(core ? "sc_ui_overlay test (3.2 Core)" : "sc_ui_overlay test (2.1)", 1280, 800,
                               SDL_WINDOW_OPENGL | SDL_WINDOW_HIDDEN | SDL_WINDOW_HIGH_PIXEL_DENSITY);
        if (!win) return false;
        ctx = SDL_GL_CreateContext(win);
        if (!ctx) return false;
        return SDL_GL_MakeCurrent(win, ctx);
    }
    void close() {
        if (ctx) SDL_GL_DestroyContext(ctx);
        if (win) SDL_DestroyWindow(win);
        ctx = nullptr;
        win = nullptr;
    }
};

struct FrameResult {
    std::size_t pixels = 0;
    std::uint32_t draw_calls = 0;
    GLenum err = GL_NO_ERROR;
    bool state_ok = false;
};

// Um frame completo: estado hostil do jogo → overlay → verificações.
FrameResult run_frame(ScUiOverlay &ov, GameGl &game, const ScUiState &st, ScUiActions *act) {
    FrameResult r;
    SDL_Event ev;
    while (SDL_PollEvent(&ev)) ov.process_event(&ev);  // eventos reais do SO (se houver)
    game.begin_game_frame();
    while (glGetError() != GL_NO_ERROR) {}
    const GlSnapshot before = GlSnapshot::take(game.core);
    ov.begin_frame();
    ov.draw(st, act);
    ov.end_frame_and_render();
    const GlSnapshot after = GlSnapshot::take(game.core);
    r.err = glGetError();
    r.state_ok = before == after;
    r.draw_calls = ov.last_overlay_draw_calls();
    r.pixels = game.count_drawn_pixels();
    if (ov.last_gl_error() != 0) r.err = ov.last_gl_error();
    return r;
}

void report(int idx, const char *what, const FrameResult &r) {
    std::printf("  frame %d %-34s draw calls %3u  pixels %8zu  glGetError 0x%04x  estado GL %s\n", idx, what,
                r.draw_calls, r.pixels, r.err, r.state_ok ? "restaurado" : "ALTERADO");
    CHECK(r.err == GL_NO_ERROR);
    CHECK(r.state_ok);
    CHECK(r.draw_calls > 0);
    CHECK(r.pixels > 0);
}

int test_gl_core(const std::vector<ScUiCity> &cities) {
    Window w;
    if (!w.open(true)) {
        std::printf("SKIP: sem janela/contexto GL 3.2 Core: %s\n", SDL_GetError());
        w.close();
        return 77;
    }
    std::printf("GL 3.2 Core: %s | %s | GLSL %s\n", reinterpret_cast<const char *>(glGetString(GL_RENDERER)),
                reinterpret_cast<const char *>(glGetString(GL_VERSION)),
                reinterpret_cast<const char *>(glGetString(GL_SHADING_LANGUAGE_VERSION)));
    int pw = 0, ph = 0;
    SDL_GetWindowSizeInPixels(w.win, &pw, &ph);
    GameGl game;
    CHECK(game.create(pw, ph, true));

    ScUiOverlay ov;
    ScUiOverlayConfig cfg;
    cfg.check_gl_errors = true;
    CHECK(ov.init(w.win, w.ctx, "#version 150", cfg));
    CHECK(ov.initialized() && ov.active_backend() == ScUiGlBackend::GL3 && ov.visible());

    ScUiState st;
    st.cities = cities;
    st.sim_ticks = 206;
    st.sim_paused = true;
    st.sim_speed = 1;
    st.dlsym_log = {{"EAWebKit", "EA::WebKit::CreateView", 1, true},
                    {"EAWebKit", "EA::WebKit::GetEAWebKitInstance", 3, true},
                    {"gglibsteam_api", "SteamAPI_Init", 1, true}};
    st.gl.draw_calls_per_frame = 1234;
    st.status_line = "test_ui_overlay";
    ScUiActions act;

    // f0: lista de cidades, sem input → sem ações.
    FrameResult r = run_frame(ov, game, st, &act);
    report(0, "cidades (lista)", r);
    CHECK(!act.any());

    // f1: ↓↓↓↓ ↑ Enter → 0,1,2,3,2 → carrega cities[2].
    CHECK(press(ov, w.win, SDLK_DOWN, SDL_SCANCODE_DOWN));
    press(ov, w.win, SDLK_DOWN, SDL_SCANCODE_DOWN);
    press(ov, w.win, SDLK_DOWN, SDL_SCANCODE_DOWN);
    press(ov, w.win, SDLK_DOWN, SDL_SCANCODE_DOWN);
    press(ov, w.win, SDLK_UP, SDL_SCANCODE_UP);
    CHECK(press(ov, w.win, SDLK_RETURN, SDL_SCANCODE_RETURN));
    r = run_frame(ov, game, st, &act);
    report(1, "cidades (setas + Enter)", r);
    CHECK(ov.selected_city() == 2);
    CHECK(act.request_load_city && act.city_path == cities[2].path);
    std::printf("    -> request_load_city: %s\n", act.city_path.c_str());
    st.loaded_city = act.city_path;

    // f2: F1 → overlay oculto (só HUD, sem captura); percurso ativo no HUD.
    CHECK(press(ov, w.win, SDLK_F1, SDL_SCANCODE_F1));
    CHECK(!ov.visible());
    ScUiFlythroughRecorder fly(60.0);
    ScUiFpsWindow fpsw(60.0);
    double now = 0.0;
    fly.start(now);
    for (int i = 0; i < 600; ++i) { now += 1.0 / 45.0; fpsw.push(now, 1.0 / 45.0); fly.on_frame(now); }
    fly.fill(st);
    st.fps = 45.0; st.frame_ms = 1000.0 / 45.0; st.tick_ms = 16.1;
    st.fps_avg_60s = fpsw.avg_fps(); st.fps_min_60s = fpsw.min_fps(); st.fps_window_covered_s = fpsw.covered_s();
    r = run_frame(ov, game, st, &act);
    report(2, "oculto (HUD, F1)", r);
    CHECK(act.toggle_overlay && !act.request_load_city);
    {
        SDL_Event mv = mouse_motion(w.win, 100.0f, 200.0f), bd = mouse_button(w.win, 100.0f, 200.0f, true),
                  bu = mouse_button(w.win, 100.0f, 200.0f, false);
        CHECK(!ov.process_event(&mv));
        CHECK(!ov.process_event(&bd));  // oculto: clique vai para o jogo
        ov.process_event(&bu);
        SDL_Event k = key_event(w.win, SDLK_DOWN, SDL_SCANCODE_DOWN, true);
        CHECK(!ov.process_event(&k));   // oculto: setas vão para o jogo
    }

    // f3: Tab → visível; telemetria de 60 s completa (percurso termina, média ≥ 30 fps).
    CHECK(press(ov, w.win, SDLK_TAB, SDL_SCANCODE_TAB));
    CHECK(ov.visible());
    for (int i = 0; i < 3000 && fly.active(); ++i) { now += 1.0 / 45.0; fpsw.push(now, 1.0 / 45.0); fly.on_frame(now); }
    fly.fill(st);
    st.fps_avg_60s = fpsw.avg_fps(); st.fps_min_60s = fpsw.min_fps(); st.fps_window_covered_s = fpsw.covered_s();
    CHECK(st.flythrough_completed && near(st.flythrough_avg_fps, 45.0, 0.1) && near(st.fps_avg_60s, 45.0, 0.1));
    ov.show_tab(ScUiTab::Telemetry);
    SDL_Event mv = mouse_motion(w.win, 100.0f, 200.0f);  // sobre a janela do overlay
    ov.process_event(&mv);
    r = run_frame(ov, game, st, &act);
    report(3, "telemetria 60 s (Tab)", r);
    CHECK(act.toggle_overlay);
    std::printf("    -> percurso %.2f s, %.2f fps de media (gate %.0f: %s); janela 60 s: %.2f fps\n",
                st.flythrough_elapsed_s, st.flythrough_avg_fps, st.gate_fps,
                st.flythrough_avg_fps >= st.gate_fps ? "PASSA" : "FALHA", st.fps_avg_60s);

    // f4: aba Plataforma; clique sobre a UI é capturado (jogo não recebe); Espaço → pausa.
    SDL_Event bd = mouse_button(w.win, 100.0f, 200.0f, true), bu = mouse_button(w.win, 100.0f, 200.0f, false);
    CHECK(ov.process_event(&bd));
    ov.process_event(&bu);
    CHECK(press(ov, w.win, SDLK_SPACE, SDL_SCANCODE_SPACE));
    ov.show_tab(ScUiTab::Platform);
    r = run_frame(ov, game, st, &act);
    report(4, "plataforma (dlsym/GL, clique)", r);
    CHECK(act.toggle_pause && !act.toggle_overlay);
    {
        SDL_Event far_click = mouse_button(w.win, 1200.0f, 780.0f, true);
        CHECK(!ov.process_event(&far_click));  // fora da UI: vai para o jogo
        SDL_Event far_up = mouse_button(w.win, 1200.0f, 780.0f, false);
        ov.process_event(&far_up);
    }

    // Bônus: aba Simulação (não conta nos 5 frames) e shutdown idempotente.
    ov.show_tab(ScUiTab::Simulation);
    r = run_frame(ov, game, st, &act);
    CHECK(r.err == GL_NO_ERROR && r.state_ok);
    // io.WantCaptureMouse tem latência: o clique feito com o overlay oculto (dono = jogo) só é
    // solto no f4, e o clique do f4 sobre a janela entra aqui (o hit-test exato de process_event
    // já o capturou no f4 sem latência).
    CHECK(ov.wants_mouse());

    ov.shutdown();
    ov.shutdown();
    CHECK(!ov.initialized());
    game.destroy();
    CHECK(glGetError() == GL_NO_ERROR);
    w.close();
    return 0;
}

int test_gl_legacy(const std::vector<ScUiCity> &cities) {
    Window w;
    if (!w.open(false)) {
        std::printf("SKIP: sem contexto GL 2.1 Legacy: %s\n", SDL_GetError());
        w.close();
        return 0;
    }
    std::printf("GL 2.1 Legacy: %s | GLSL %s\n", reinterpret_cast<const char *>(glGetString(GL_VERSION)),
                reinterpret_cast<const char *>(glGetString(GL_SHADING_LANGUAGE_VERSION)));
    int pw = 0, ph = 0;
    SDL_GetWindowSizeInPixels(w.win, &pw, &ph);
    GameGl game;
    CHECK(game.create(pw, ph, false));
    ScUiOverlay ov;
    ScUiOverlayConfig cfg;
    cfg.check_gl_errors = true;
    CHECK(ov.init(w.win, w.ctx, "#version 120", cfg));
    CHECK(ov.active_backend() == ScUiGlBackend::GL2);
    ScUiState st;
    st.cities = cities;
    ScUiActions act;
    for (int i = 0; i < 2; ++i) {
        FrameResult r = run_frame(ov, game, st, &act);
        report(i, "GL2 legacy (#version 120)", r);
    }
    ov.shutdown();
    game.destroy();
    w.close();
    return 0;
}

}  // namespace

int main() {
    const auto t0 = std::chrono::steady_clock::now();
    test_telemetry();
    const std::vector<ScUiCity> cities = test_discovery();

    int rc = 0;
    if (!SDL_Init(SDL_INIT_VIDEO)) {
        std::printf("SKIP: SDL_Init(VIDEO): %s\n", SDL_GetError());
        rc = 77;
    } else {
        std::printf("SDL %d.%d.%d (driver %s)\n", SDL_VERSIONNUM_MAJOR(SDL_GetVersion()),
                    SDL_VERSIONNUM_MINOR(SDL_GetVersion()), SDL_VERSIONNUM_MICRO(SDL_GetVersion()),
                    SDL_GetCurrentVideoDriver());
        if (cities.size() < 3) {
            CHECK(cities.size() >= 3);
        } else {
            rc = test_gl_core(cities);
            if (rc == 0) test_gl_legacy(cities);
        }
        SDL_Quit();
    }
    const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
    if (g_fail) {
        std::printf("test_ui_overlay: %d/%d verificações FALHARAM (%.0f ms)\n", g_fail, g_checks, ms);
        return 1;
    }
    std::printf("test_ui_overlay: %d/%d verificações ok%s (%.0f ms)\n", g_checks, g_checks,
                rc == 77 ? " [GL SKIP]" : "", ms);
    return rc;
}
