// sc_ui_overlay.h — Fase 4 (D8): overlay Dear ImGui + SDL3 + OpenGL que substitui a UI
// de menu/carregamento do EAWebKit (cortada no shim de dlsym) por uma janela nativa arm64.
//
// Desacoplado do runtime guest: depende só de SDL3 + OpenGL (+ Dear ImGui, escondido no .cpp).
// O host (loop principal SDL3 da Fase 4) preenche ScUiState a cada frame e consome ScUiActions.
//
// Uso por frame (no thread dono do contexto GL, depois que o jogo desenhou):
//
//   SDL_Event ev;
//   while (SDL_PollEvent(&ev))
//       if (!overlay.process_event(&ev)) game_handle_event(ev);   // UI capturou → jogo não vê
//   game_render_frame();
//   overlay.begin_frame();
//   ScUiActions act;
//   overlay.draw(state, &act);
//   overlay.end_frame_and_render();
//   SDL_GL_SwapWindow(win);                                       // swap é do host
//   apply(act);
//
// CONTRATO DE ESTADO GL (end_frame_and_render)
//   O overlay desenha no framebuffer de desenho ligado no momento (GL_DRAW_FRAMEBUFFER_BINDING),
//   ou no framebuffer 0 se ScUiOverlayConfig::force_default_framebuffer. Ao retornar, o estado GL
//   é o mesmo de antes da chamada:
//   - imgui_impl_opengl3 (Core 3.2+) já salva/restaura: GL_ACTIVE_TEXTURE, programa, textura 2D
//     da unidade 0, sampler, GL_ARRAY_BUFFER, VAO (logo também GL_ELEMENT_ARRAY_BUFFER e atributos),
//     glPolygonMode, viewport, scissor box, blend func/equation (RGB e alpha), enable de
//     BLEND/CULL_FACE/DEPTH_TEST/STENCIL_TEST/SCISSOR_TEST/PRIMITIVE_RESTART, e
//     GL_UNPACK_ROW_LENGTH/GL_UNPACK_ALIGNMENT/GL_PIXEL_UNPACK_BUFFER nos uploads de textura.
//   - imgui_impl_opengl2 (2.1 legacy) usa glPushAttrib/glPopAttrib + matrizes e client state.
//   - Este módulo complementa (ScGlStateGuard no .cpp): glColorMask, glDepthMask,
//     GL_DRAW_FRAMEBUFFER_BINDING e, no Core, GL_FRAMEBUFFER_SRGB, GL_RASTERIZER_DISCARD,
//     GL_COLOR_LOGIC_OP, GL_SAMPLE_ALPHA_TO_COVERAGE, GL_BLEND_COLOR — que, se deixados pelo jogo
//     num estado "estranho", fariam o ImGui sumir/sair com cor errada; são forçados ao neutro
//     durante o render e restaurados depois.
//   - glGetError: por padrão o overlay não chama glGetError (não consome erros do jogo). Com
//     ScUiOverlayConfig::check_gl_errors, erros pendentes antes do render são drenados e expostos
//     em last_preexisting_gl_error(), e last_gl_error() reporta só o que o render do overlay gerou.
//
// Atalhos: F1 (sempre) e Tab (quando nenhum campo de texto está ativo) alternam o overlay.
// Com o overlay visível: ↑/↓ escolhem a cidade, Enter carrega, Espaço pausa, '.' avança 1 tick.
#pragma once

#include <SDL3/SDL_events.h>
#include <SDL3/SDL_video.h>

#include <cstdint>
#include <deque>
#include <memory>
#include <string>
#include <vector>

// ---------------------------------------------------------------- dados de exibição

struct ScUiCity {
    std::string path;             // caminho absoluto do .egb / .save
    std::string name;             // nome de exibição (arquivo sem extensão)
    std::uint64_t size_bytes = 0;
    bool is_reference = false;    // true para tests/ref-city.save (cidade do gate)
};

// Varre <data_dir>/Cities/*.egb (ordenado por nome) e acrescenta extra_save_path se existir
// (ex.: <repo>/tests/ref-city.save, que vai para o topo da lista marcado como referência).
// data_dir/extra_save_path podem ser vazios/nulos. Nunca lança.
std::vector<ScUiCity> sc_ui_discover_cities(const std::string &data_dir,
                                            const std::string &extra_save_path = {});

struct ScUiDlsymEntry {
    std::string library;          // "EAWebKit", "gglibsteam_api", ...
    std::string symbol;
    std::uint32_t calls = 0;
    bool stubbed = true;          // true = stub neutro da faixa de imports (D8)
};

struct ScUiGlStats {
    std::uint32_t draw_calls_per_frame = 0;   // chamadas glDraw* do jogo no último frame
    std::uint32_t state_changes_per_frame = 0;
    std::uint64_t total_draw_calls = 0;
    std::uint32_t overlay_draw_calls = 0;     // preenchido pelo próprio overlay (último frame)
};

struct ScUiState {
    // Cidades
    std::vector<ScUiCity> cities;
    std::string loaded_city;      // path da cidade carregada ("" = nenhuma)

    // Simulação
    std::uint64_t sim_ticks = 0;
    bool sim_paused = true;
    int sim_speed = 1;            // 1..3 (tartaruga/lhama/guepardo)

    // Telemetria em tempo real
    double fps = 0.0;             // instantâneo (1 / frame)
    double frame_ms = 0.0;
    double tick_ms = 0.0;         // custo médio do último tick de simulação
    double fps_avg_60s = 0.0;     // média móvel dos últimos 60 s (ScUiFpsWindow)
    double fps_min_60s = 0.0;     // pior frame da janela
    double fps_window_covered_s = 0.0;  // quanto da janela de 60 s já tem amostras

    // Percurso gravado de câmera (gate da Fase 4: 60 s a ≥ 30 fps de média)
    bool flythrough_active = false;
    bool flythrough_completed = false;
    double flythrough_elapsed_s = 0.0;
    double flythrough_duration_s = 60.0;
    double flythrough_avg_fps = 0.0;
    double gate_fps = 30.0;

    // Plataforma (D8)
    std::vector<ScUiDlsymEntry> dlsym_log;    // mais recentes no fim
    ScUiGlStats gl;
    std::string status_line;
};

struct ScUiActions {
    bool request_load_city = false;
    std::string city_path;
    bool toggle_pause = false;
    int set_speed = -1;           // -1 = sem mudança; senão 1..3
    bool step_one_tick = false;
    bool start_flythrough_60s = false;
    bool stop_flythrough = false;
    bool toggle_overlay = false;  // F1/Tab ou botão (o overlay já alternou a própria visibilidade)

    void reset() { *this = ScUiActions{}; }
    bool any() const {
        return request_load_city || toggle_pause || set_speed >= 0 || step_one_tick ||
               start_flythrough_60s || stop_flythrough || toggle_overlay;
    }
};

// ---------------------------------------------------------------- telemetria (sem GL; testável)

// Média móvel de fps sobre uma janela deslizante de tempo (padrão 60 s).
// fps médio = quadros na janela / soma das durações desses quadros (média harmônica correta,
// não média de fps instantâneos).
class ScUiFpsWindow {
public:
    explicit ScUiFpsWindow(double window_s = 60.0) : window_s_(window_s) {}
    void push(double now_s, double frame_dt_s);
    void clear();
    double avg_fps() const;
    double min_fps() const;       // 1 / maior frame_dt na janela
    double covered_s() const { return sum_dt_; }
    std::size_t frames() const { return samples_.size(); }
    double window_s() const { return window_s_; }

private:
    struct Sample { double t, dt; };
    std::deque<Sample> samples_;
    double window_s_;
    double sum_dt_ = 0.0;
};

// Gravador do percurso de câmera de duração fixa: conta quadros entre start() e
// start + duration; ao atingir a duração, fica completed() com avg_fps() congelado.
class ScUiFlythroughRecorder {
public:
    explicit ScUiFlythroughRecorder(double duration_s = 60.0) : duration_s_(duration_s) {}
    void start(double now_s);
    void stop(double now_s);      // interrompe (completed() continua false)
    // Retorna true no quadro em que o percurso termina.
    bool on_frame(double now_s);
    bool active() const { return active_; }
    bool completed() const { return completed_; }
    double elapsed_s() const { return elapsed_; }
    double duration_s() const { return duration_s_; }
    double avg_fps() const { return elapsed_ > 0.0 ? double(frames_) / elapsed_ : 0.0; }
    std::uint64_t frames() const { return frames_; }
    // Normaliza t (0..1) do percurso para quem anima a câmera.
    double progress() const { return duration_s_ > 0.0 ? elapsed_ / duration_s_ : 1.0; }
    void fill(ScUiState &st, double gate_fps = 30.0) const;

private:
    double duration_s_;
    double t0_ = 0.0;
    double elapsed_ = 0.0;
    std::uint64_t frames_ = 0;
    bool active_ = false;
    bool completed_ = false;
};

// ---------------------------------------------------------------- overlay

enum class ScUiGlBackend {
    Auto,   // GLSL < 130 ou contexto < 3.0 → GL2 (fixed pipeline); senão GL3
    GL3,    // imgui_impl_opengl3 (Core 3.2+, GLSL "#version 150")
    GL2,    // imgui_impl_opengl2 (OpenGL 2.1 Legacy, sem shaders)
};

enum class ScUiTab { Cities, Simulation, Telemetry, Platform };

struct ScUiOverlayConfig {
    bool start_visible = true;
    bool show_hud_when_hidden = true;      // mini-HUD de fps (não captura input)
    bool force_default_framebuffer = false;
    bool enable_tab_toggle = true;
    bool check_gl_errors = false;          // ver contrato GL acima (diagnóstico/teste)
    float ui_scale = 0.0f;                 // 0 = SDL_GetDisplayContentScale (Retina já vem
                                           //     pelo DisplayFramebufferScale do ImGui)
    ScUiGlBackend backend = ScUiGlBackend::Auto;
};

class ScUiOverlay {
public:
    ScUiOverlay();
    ~ScUiOverlay();
    ScUiOverlay(const ScUiOverlay &) = delete;
    ScUiOverlay &operator=(const ScUiOverlay &) = delete;

    // win/gl_ctx devem estar correntes. glsl_version: "#version 150" (Core 3.2) ou
    // "#version 120" (2.1 Legacy → backend GL2 em Auto). Retorna false (e loga via SDL_Log) em erro.
    bool init(SDL_Window *win, SDL_GLContext gl_ctx, const char *glsl_version = "#version 150",
              const ScUiOverlayConfig &cfg = {});
    void shutdown();                       // idempotente; também chamado pelo destrutor
    bool initialized() const;

    // Encaminha o evento ao ImGui. Retorna true se a UI capturou (mouse sobre janela ImGui,
    // campo de texto ativo, ou atalho do overlay consumido) — o jogo NÃO deve recebê-lo.
    bool process_event(const SDL_Event *ev);

    void begin_frame();
    // Monta a UI; *out_actions é zerado e preenchido (inclui ações vindas de atalhos de teclado).
    void draw(const ScUiState &state, ScUiActions *out_actions);
    void end_frame_and_render();

    bool visible() const;
    void set_visible(bool v);
    ScUiGlBackend active_backend() const;
    void show_tab(ScUiTab tab);            // seleciona a aba no próximo draw()
    int selected_city() const;             // índice em state.cities (-1 = nenhum)
    void set_selected_city(int idx);
    bool wants_mouse() const;              // io.WantCaptureMouse do último frame
    bool wants_keyboard() const;
    std::uint32_t last_overlay_draw_calls() const;
    unsigned last_gl_error() const;        // 0 = GL_NO_ERROR no último render (check_gl_errors)
    unsigned last_preexisting_gl_error() const;  // erro do host pendente antes do render

private:
    struct Impl;
    std::unique_ptr<Impl> impl_;
};
