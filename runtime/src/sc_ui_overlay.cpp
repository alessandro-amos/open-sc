// sc_ui_overlay.cpp — overlay Dear ImGui + SDL3 + OpenGL da Fase 4 (D8). Ver sc_ui_overlay.h.
#include "sc_ui_overlay.h"

#include "imgui.h"
#include "imgui_impl_opengl2.h"
#include "imgui_impl_opengl3.h"
#include "imgui_impl_sdl3.h"

#include <SDL3/SDL.h>

#if defined(__APPLE__)
#ifndef GL_SILENCE_DEPRECATION
#define GL_SILENCE_DEPRECATION 1
#endif
#include <OpenGL/gl3.h>
#else
#ifndef GL_GLEXT_PROTOTYPES
#define GL_GLEXT_PROTOTYPES 1
#endif
#include <SDL3/SDL_opengl.h>
#endif

#ifndef GL_CLIENT_ACTIVE_TEXTURE
#define GL_CLIENT_ACTIVE_TEXTURE 0x84E1  // legacy (2.1); ausente de gl3.h
#endif

#include <algorithm>
#include <array>
#include <cctype>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <filesystem>
#include <system_error>

namespace fs = std::filesystem;

// ============================================================== descoberta de cidades

std::vector<ScUiCity> sc_ui_discover_cities(const std::string &data_dir,
                                            const std::string &extra_save_path) {
    std::vector<ScUiCity> out;
    std::error_code ec;

    if (!extra_save_path.empty() && fs::is_regular_file(extra_save_path, ec)) {
        ScUiCity c;
        c.path = fs::absolute(extra_save_path, ec).string();
        if (ec) c.path = extra_save_path;
        c.name = fs::path(extra_save_path).stem().string();
        c.size_bytes = static_cast<std::uint64_t>(fs::file_size(extra_save_path, ec));
        if (ec) c.size_bytes = 0;
        c.is_reference = true;
        out.push_back(std::move(c));
    }

    if (data_dir.empty()) return out;
    const fs::path dir = fs::path(data_dir) / "Cities";
    if (!fs::is_directory(dir, ec)) return out;

    std::vector<ScUiCity> found;
    for (fs::directory_iterator it(dir, fs::directory_options::skip_permission_denied, ec), end;
         !ec && it != end; it.increment(ec)) {
        std::error_code e2;
        if (!it->is_regular_file(e2)) continue;
        std::string ext = it->path().extension().string();
        std::transform(ext.begin(), ext.end(), ext.begin(),
                       [](unsigned char ch) { return static_cast<char>(std::tolower(ch)); });
        if (ext != ".egb") continue;
        ScUiCity c;
        c.path = it->path().string();
        c.name = it->path().stem().string();
        c.size_bytes = static_cast<std::uint64_t>(it->file_size(e2));
        if (e2) c.size_bytes = 0;
        found.push_back(std::move(c));
    }
    std::sort(found.begin(), found.end(),
              [](const ScUiCity &a, const ScUiCity &b) { return a.name < b.name; });
    out.insert(out.end(), std::make_move_iterator(found.begin()),
               std::make_move_iterator(found.end()));
    return out;
}

// ============================================================== telemetria

void ScUiFpsWindow::push(double now_s, double frame_dt_s) {
    if (!(frame_dt_s > 0.0)) return;
    samples_.push_back({now_s, frame_dt_s});
    sum_dt_ += frame_dt_s;
    // Mantém só os quadros que terminaram dentro de (now - window, now].
    while (!samples_.empty() && samples_.front().t <= now_s - window_s_) {
        sum_dt_ -= samples_.front().dt;
        samples_.pop_front();
    }
    if (samples_.empty()) sum_dt_ = 0.0;
}

void ScUiFpsWindow::clear() {
    samples_.clear();
    sum_dt_ = 0.0;
}

double ScUiFpsWindow::avg_fps() const {
    return sum_dt_ > 0.0 ? double(samples_.size()) / sum_dt_ : 0.0;
}

double ScUiFpsWindow::min_fps() const {
    double worst = 0.0;
    for (const Sample &s : samples_) worst = std::max(worst, s.dt);
    return worst > 0.0 ? 1.0 / worst : 0.0;
}

void ScUiFlythroughRecorder::start(double now_s) {
    t0_ = now_s;
    elapsed_ = 0.0;
    frames_ = 0;
    active_ = true;
    completed_ = false;
}

void ScUiFlythroughRecorder::stop(double now_s) {
    if (!active_) return;
    elapsed_ = std::max(0.0, now_s - t0_);
    active_ = false;
}

bool ScUiFlythroughRecorder::on_frame(double now_s) {
    if (!active_) return false;
    ++frames_;
    elapsed_ = std::max(0.0, now_s - t0_);
    if (elapsed_ >= duration_s_) {
        active_ = false;
        completed_ = true;
        return true;
    }
    return false;
}

void ScUiFlythroughRecorder::fill(ScUiState &st, double gate_fps) const {
    st.flythrough_active = active_;
    st.flythrough_completed = completed_;
    st.flythrough_elapsed_s = elapsed_;
    st.flythrough_duration_s = duration_s_;
    st.flythrough_avg_fps = avg_fps();
    st.gate_fps = gate_fps;
}

// ============================================================== guarda de estado GL

namespace {

// Complementa o backup do backend ImGui (ver contrato no header). Só toca estado que o backend
// não salva e que, se o jogo deixar num valor não neutro, apagaria ou distorceria o overlay.
class ScGlStateGuard {
public:
    ScGlStateGuard(bool core, bool force_default_fb) : core_(core), force_fb_(force_default_fb) {
        glGetBooleanv(GL_COLOR_WRITEMASK, color_mask_.data());
        glGetBooleanv(GL_DEPTH_WRITEMASK, &depth_mask_);
        glGetIntegerv(GL_DRAW_FRAMEBUFFER_BINDING, &draw_fbo_);
        if (!core_) {
            // imgui_impl_opengl2 desenha com client arrays + pipeline fixo e NÃO zera programa,
            // buffers ligados nem a unidade de textura ativa (ver comentário no topo do backend):
            // com um programa/VBO do jogo ligado, o overlay sairia invisível ou lixo.
            glGetIntegerv(GL_CURRENT_PROGRAM, &program_);
            glGetIntegerv(GL_ARRAY_BUFFER_BINDING, &array_buf_);
            glGetIntegerv(GL_ELEMENT_ARRAY_BUFFER_BINDING, &elem_buf_);
            glGetIntegerv(GL_ACTIVE_TEXTURE, &active_tex_);
            client_active_tex_fn_ = reinterpret_cast<ClientActiveTextureFn>(
                SDL_GL_GetProcAddress("glClientActiveTexture"));
            if (client_active_tex_fn_) glGetIntegerv(GL_CLIENT_ACTIVE_TEXTURE, &client_active_tex_);
        }
        if (core_) {
            srgb_ = glIsEnabled(GL_FRAMEBUFFER_SRGB);
            discard_ = glIsEnabled(GL_RASTERIZER_DISCARD);
            logic_op_ = glIsEnabled(GL_COLOR_LOGIC_OP);
            a2c_ = glIsEnabled(GL_SAMPLE_ALPHA_TO_COVERAGE);
            glGetFloatv(GL_BLEND_COLOR, blend_color_.data());
        }
        // Estado neutro para o overlay.
        glColorMask(GL_TRUE, GL_TRUE, GL_TRUE, GL_TRUE);
        glDepthMask(GL_FALSE);
        if (force_fb_) glBindFramebuffer(GL_DRAW_FRAMEBUFFER, 0);
        if (!core_) {
            glUseProgram(0);
            glBindBuffer(GL_ARRAY_BUFFER, 0);
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, 0);
            glActiveTexture(GL_TEXTURE0);
            if (client_active_tex_fn_) client_active_tex_fn_(GL_TEXTURE0);
        }
        if (core_) {
            glDisable(GL_FRAMEBUFFER_SRGB);
            glDisable(GL_RASTERIZER_DISCARD);
            glDisable(GL_COLOR_LOGIC_OP);
            glDisable(GL_SAMPLE_ALPHA_TO_COVERAGE);
        }
    }
    ~ScGlStateGuard() {
        glColorMask(color_mask_[0], color_mask_[1], color_mask_[2], color_mask_[3]);
        glDepthMask(depth_mask_);
        if (force_fb_) glBindFramebuffer(GL_DRAW_FRAMEBUFFER, static_cast<GLuint>(draw_fbo_));
        if (!core_) {
            glUseProgram(static_cast<GLuint>(program_));
            glBindBuffer(GL_ARRAY_BUFFER, static_cast<GLuint>(array_buf_));
            glBindBuffer(GL_ELEMENT_ARRAY_BUFFER, static_cast<GLuint>(elem_buf_));
            glActiveTexture(static_cast<GLenum>(active_tex_));
            if (client_active_tex_fn_) client_active_tex_fn_(static_cast<GLenum>(client_active_tex_));
        }
        if (core_) {
            set_cap(GL_FRAMEBUFFER_SRGB, srgb_);
            set_cap(GL_RASTERIZER_DISCARD, discard_);
            set_cap(GL_COLOR_LOGIC_OP, logic_op_);
            set_cap(GL_SAMPLE_ALPHA_TO_COVERAGE, a2c_);
            glBlendColor(blend_color_[0], blend_color_[1], blend_color_[2], blend_color_[3]);
        }
    }
    ScGlStateGuard(const ScGlStateGuard &) = delete;
    ScGlStateGuard &operator=(const ScGlStateGuard &) = delete;

private:
    static void set_cap(GLenum cap, GLboolean on) {
        if (on) glEnable(cap);
        else glDisable(cap);
    }
    using ClientActiveTextureFn = void (*)(GLenum);
    bool core_;
    bool force_fb_;
    GLint program_ = 0, array_buf_ = 0, elem_buf_ = 0;
    GLint active_tex_ = GL_TEXTURE0, client_active_tex_ = GL_TEXTURE0;
    ClientActiveTextureFn client_active_tex_fn_ = nullptr;
    std::array<GLboolean, 4> color_mask_{};
    GLboolean depth_mask_ = GL_TRUE;
    GLint draw_fbo_ = 0;
    GLboolean srgb_ = GL_FALSE, discard_ = GL_FALSE, logic_op_ = GL_FALSE, a2c_ = GL_FALSE;
    std::array<GLfloat, 4> blend_color_{};
};

int parse_glsl_version(const char *s) {
    int v = 0;
    if (s && std::sscanf(s, "#version %d", &v) == 1) return v;
    return 0;
}

int context_major_version() {
    const auto *ver = reinterpret_cast<const char *>(glGetString(GL_VERSION));
    if (!ver) return 0;
    return std::atoi(ver);  // "4.1 Metal - 89.4" / "2.1 Metal - 89.4"
}

bool is_mouse_event(Uint32 t) {
    return t == SDL_EVENT_MOUSE_MOTION || t == SDL_EVENT_MOUSE_BUTTON_DOWN ||
           t == SDL_EVENT_MOUSE_BUTTON_UP || t == SDL_EVENT_MOUSE_WHEEL;
}

bool is_keyboard_event(Uint32 t) {
    return t == SDL_EVENT_KEY_DOWN || t == SDL_EVENT_KEY_UP || t == SDL_EVENT_TEXT_INPUT ||
           t == SDL_EVENT_TEXT_EDITING;
}

bool contains_icase(const std::string &hay, const char *needle) {
    if (!needle || !*needle) return true;
    const std::size_t n = std::strlen(needle);
    if (n > hay.size()) return false;
    for (std::size_t i = 0; i + n <= hay.size(); ++i) {
        std::size_t j = 0;
        while (j < n && std::tolower(static_cast<unsigned char>(hay[i + j])) ==
                            std::tolower(static_cast<unsigned char>(needle[j])))
            ++j;
        if (j == n) return true;
    }
    return false;
}

const ImVec4 kGood{0.35f, 0.85f, 0.40f, 1.0f};
const ImVec4 kBad{0.95f, 0.35f, 0.30f, 1.0f};
const ImVec4 kDim{0.65f, 0.65f, 0.65f, 1.0f};

}  // namespace

// ============================================================== overlay

struct ScUiOverlay::Impl {
    ImGuiContext *ctx = nullptr;
    SDL_Window *win = nullptr;
    ScUiOverlayConfig cfg;
    ScUiGlBackend backend = ScUiGlBackend::GL3;
    bool in_frame = false;
    bool visible = true;
    int selected = -1;

    // Ações vindas de process_event, entregues no próximo draw().
    ScUiActions pending;
    int pending_nav = 0;
    bool pending_enter = false;
    bool scroll_to_selected = false;
    int pending_tab = -1;

    // Retângulo (coords de janela, em pontos) da janela principal no último frame desenhado:
    // teste exato de clique sem a latência de 1 frame do io.WantCaptureMouse (que é calculado
    // no NewFrame a partir das janelas ativas no frame anterior).
    bool main_rect_valid = false;
    float main_x0 = 0, main_y0 = 0, main_x1 = 0, main_y1 = 0;
    bool hit_main(float x, float y) const {
        return main_rect_valid && x >= main_x0 && x < main_x1 && y >= main_y0 && y < main_y1;
    }

    char filter[128] = {};
    std::array<float, 240> frame_hist{};
    int frame_hist_pos = 0;

    std::uint32_t overlay_draw_calls = 0;
    unsigned gl_error = 0;
    unsigned preexisting_gl_error = 0;

    void bind() const { ImGui::SetCurrentContext(ctx); }

    void draw_hud(const ScUiState &st);
    void draw_main(const ScUiState &st, ScUiActions &act);
    void tab_cities(const ScUiState &st, ScUiActions &act);
    void tab_sim(const ScUiState &st, ScUiActions &act);
    void tab_telemetry(const ScUiState &st, ScUiActions &act);
    void tab_platform(const ScUiState &st);
    void apply_keyboard_nav(const ScUiState &st, ScUiActions &act);
    bool city_matches(const ScUiCity &c) const { return contains_icase(c.name, filter); }
};

ScUiOverlay::ScUiOverlay() = default;
ScUiOverlay::~ScUiOverlay() { shutdown(); }

bool ScUiOverlay::init(SDL_Window *win, SDL_GLContext gl_ctx, const char *glsl_version,
                       const ScUiOverlayConfig &cfg) {
    if (impl_) shutdown();
    if (!win || !gl_ctx) {
        SDL_Log("sc_ui_overlay: init sem janela/contexto GL");
        return false;
    }
    if (!glsl_version) glsl_version = "#version 150";

    auto impl = std::make_unique<Impl>();
    impl->win = win;
    impl->cfg = cfg;
    impl->visible = cfg.start_visible;

    ScUiGlBackend be = cfg.backend;
    if (be == ScUiGlBackend::Auto) {
        const int glsl = parse_glsl_version(glsl_version);
        const int major = context_major_version();
        be = (glsl > 0 && glsl < 130) || (major > 0 && major < 3) ? ScUiGlBackend::GL2
                                                                  : ScUiGlBackend::GL3;
    }
    impl->backend = be;

    IMGUI_CHECKVERSION();
    ImGuiContext *prev = ImGui::GetCurrentContext();
    impl->ctx = ImGui::CreateContext();
    ImGui::SetCurrentContext(impl->ctx);
    ImGuiIO &io = ImGui::GetIO();
    io.IniFilename = nullptr;  // não escrever imgui.ini no cwd do jogo
    io.LogFilename = nullptr;

    float scale = cfg.ui_scale;
    if (!(scale > 0.0f)) scale = SDL_GetDisplayContentScale(SDL_GetDisplayForWindow(win));
    if (!(scale > 0.0f)) scale = 1.0f;
    ImGui::StyleColorsDark();
    ImGuiStyle &style = ImGui::GetStyle();
    style.WindowRounding = 4.0f;
    style.FrameRounding = 3.0f;
    style.GrabRounding = 3.0f;
    style.ScaleAllSizes(scale);
    style.FontScaleDpi = scale;

    bool ok = ImGui_ImplSDL3_InitForOpenGL(win, gl_ctx);
    if (ok) {
        ok = be == ScUiGlBackend::GL2 ? ImGui_ImplOpenGL2_Init() : ImGui_ImplOpenGL3_Init(glsl_version);
        if (!ok) ImGui_ImplSDL3_Shutdown();
    }
    if (!ok) {
        SDL_Log("sc_ui_overlay: falha ao iniciar backend ImGui (%s, %s)",
                be == ScUiGlBackend::GL2 ? "GL2" : "GL3", glsl_version);
        ImGui::DestroyContext(impl->ctx);
        ImGui::SetCurrentContext(prev);
        return false;
    }
    impl_ = std::move(impl);
    return true;
}

void ScUiOverlay::shutdown() {
    if (!impl_) return;
    impl_->bind();
    if (impl_->in_frame) ImGui::EndFrame();
    if (impl_->backend == ScUiGlBackend::GL2) ImGui_ImplOpenGL2_Shutdown();
    else ImGui_ImplOpenGL3_Shutdown();
    ImGui_ImplSDL3_Shutdown();
    ImGui::DestroyContext(impl_->ctx);
    impl_.reset();
}

bool ScUiOverlay::initialized() const { return impl_ != nullptr; }

bool ScUiOverlay::process_event(const SDL_Event *ev) {
    if (!impl_ || !ev) return false;
    Impl &m = *impl_;
    m.bind();
    const ImGuiIO &io = ImGui::GetIO();

    // Atalhos do overlay são tratados antes e NÃO são repassados ao ImGui quando consumidos
    // (ele não usa navegação por teclado; repassá-los só enfileiraria eventos — o ImGui processa
    // 1 transição por tecla por frame — atrasando mouse/texto que vierem depois na fila).
    if (ev->type == SDL_EVENT_KEY_DOWN) {
        const SDL_Keycode key = ev->key.key;
        if (key == SDLK_F1 && !ev->key.repeat) {
            m.visible = !m.visible;
            m.pending.toggle_overlay = true;
            return true;
        }
        if (key == SDLK_TAB && m.cfg.enable_tab_toggle && !ev->key.repeat && !io.WantTextInput &&
            (ev->key.mod & (SDL_KMOD_CTRL | SDL_KMOD_ALT | SDL_KMOD_GUI)) == 0) {
            m.visible = !m.visible;
            m.pending.toggle_overlay = true;
            return true;
        }
        if (m.visible && !io.WantTextInput) {
            switch (key) {
            case SDLK_UP: --m.pending_nav; return true;
            case SDLK_DOWN: ++m.pending_nav; return true;
            case SDLK_RETURN:
            case SDLK_KP_ENTER:
                if (!ev->key.repeat) m.pending_enter = true;
                return true;
            case SDLK_SPACE:
                if (!ev->key.repeat) m.pending.toggle_pause = true;
                return true;
            case SDLK_PERIOD:
                m.pending.step_one_tick = true;
                return true;
            default: break;
            }
        }
    }

    ImGui_ImplSDL3_ProcessEvent(ev);
    if (!m.visible) return false;
    if (ev->type == SDL_EVENT_MOUSE_MOTION)
        return io.WantCaptureMouse || m.hit_main(ev->motion.x, ev->motion.y);
    if (ev->type == SDL_EVENT_MOUSE_BUTTON_DOWN || ev->type == SDL_EVENT_MOUSE_BUTTON_UP)
        return io.WantCaptureMouse || m.hit_main(ev->button.x, ev->button.y);
    if (ev->type == SDL_EVENT_MOUSE_WHEEL)
        return io.WantCaptureMouse || m.hit_main(ev->wheel.mouse_x, ev->wheel.mouse_y);
    if (is_mouse_event(ev->type)) return io.WantCaptureMouse;
    if (is_keyboard_event(ev->type)) return io.WantCaptureKeyboard || io.WantTextInput;
    return false;
}

void ScUiOverlay::begin_frame() {
    if (!impl_ || impl_->in_frame) return;
    impl_->bind();
    if (impl_->backend == ScUiGlBackend::GL2) ImGui_ImplOpenGL2_NewFrame();
    else ImGui_ImplOpenGL3_NewFrame();
    ImGui_ImplSDL3_NewFrame();
    ImGui::NewFrame();
    impl_->in_frame = true;
}

void ScUiOverlay::Impl::apply_keyboard_nav(const ScUiState &st, ScUiActions &act) {
    const int n = static_cast<int>(st.cities.size());
    if (selected >= n) selected = n - 1;
    // Cada passo pula para a próxima/anterior cidade que passa no filtro (para na borda).
    for (; pending_nav != 0 && n > 0; pending_nav += pending_nav > 0 ? -1 : 1) {
        const int dir = pending_nav > 0 ? 1 : -1;
        int i = selected < 0 ? (dir > 0 ? -1 : n) : selected;
        for (i += dir; i >= 0 && i < n; i += dir) {
            if (city_matches(st.cities[static_cast<std::size_t>(i)])) {
                selected = i;
                scroll_to_selected = true;
                break;
            }
        }
    }
    pending_nav = 0;
    if (pending_enter && selected >= 0 && selected < n) {
        act.request_load_city = true;
        act.city_path = st.cities[static_cast<std::size_t>(selected)].path;
    }
    pending_enter = false;
}

void ScUiOverlay::draw(const ScUiState &state, ScUiActions *out_actions) {
    ScUiActions local;
    ScUiActions &act = out_actions ? *out_actions : local;
    act.reset();
    if (!impl_) return;
    Impl &m = *impl_;
    if (!m.in_frame) begin_frame();
    m.bind();

    act = m.pending;
    m.pending.reset();
    m.frame_hist[static_cast<std::size_t>(m.frame_hist_pos)] = static_cast<float>(state.frame_ms);
    m.frame_hist_pos = (m.frame_hist_pos + 1) % static_cast<int>(m.frame_hist.size());
    m.main_rect_valid = false;

    if (m.visible) {
        m.apply_keyboard_nav(state, act);
        m.draw_main(state, act);
    } else {
        m.pending_nav = 0;
        m.pending_enter = false;
        if (m.cfg.show_hud_when_hidden) m.draw_hud(state);
    }
}

void ScUiOverlay::Impl::draw_hud(const ScUiState &st) {
    char l0[128], l1[96], l2[96];
    std::snprintf(l0, sizeof l0, "%.1f fps  (%.2f ms)  media 60 s: %.1f", st.fps, st.frame_ms, st.fps_avg_60s);
    std::snprintf(l1, sizeof l1, "ticks %llu%s  x%d", static_cast<unsigned long long>(st.sim_ticks),
                  st.sim_paused ? " [pausado]" : "", st.sim_speed);
    l2[0] = 0;
    if (st.flythrough_active)
        std::snprintf(l2, sizeof l2, "percurso %.1f / %.0f s  (%.1f fps)", st.flythrough_elapsed_s,
                      st.flythrough_duration_s, st.flythrough_avg_fps);
    const char *l3 = "F1: menu";
    const char *lines[] = {l0, l1, l2[0] ? l2 : nullptr, l3};

    // Tamanho explícito: janelas auto-dimensionadas ficam ocultas no 1º frame em que aparecem.
    const ImGuiStyle &style = ImGui::GetStyle();
    float w = 0.0f;
    int n = 0;
    for (const char *l : lines)
        if (l) { w = std::max(w, ImGui::CalcTextSize(l).x); ++n; }
    const ImVec2 size(w + style.WindowPadding.x * 2.0f + 2.0f,
                      static_cast<float>(n) * ImGui::GetTextLineHeightWithSpacing() - style.ItemSpacing.y +
                          style.WindowPadding.y * 2.0f);

    const ImGuiViewport *vp = ImGui::GetMainViewport();
    ImGui::SetNextWindowPos(ImVec2(vp->WorkPos.x + 8.0f, vp->WorkPos.y + 8.0f), ImGuiCond_Always);
    ImGui::SetNextWindowSize(size, ImGuiCond_Always);
    ImGui::SetNextWindowBgAlpha(0.35f);
    const ImGuiWindowFlags f = ImGuiWindowFlags_NoDecoration | ImGuiWindowFlags_NoSavedSettings |
                               ImGuiWindowFlags_NoFocusOnAppearing | ImGuiWindowFlags_NoNav |
                               ImGuiWindowFlags_NoInputs;
    if (ImGui::Begin("##sc_hud", nullptr, f)) {
        for (const char *l : lines) {
            if (!l) continue;
            if (l == l3) ImGui::TextColored(kDim, "%s", l);
            else ImGui::TextUnformatted(l);
        }
    }
    ImGui::End();
}

void ScUiOverlay::Impl::draw_main(const ScUiState &st, ScUiActions &act) {
    const float s = ImGui::GetStyle().FontScaleDpi;
    ImGui::SetNextWindowPos(ImVec2(12.0f * s, 12.0f * s), ImGuiCond_FirstUseEver);
    ImGui::SetNextWindowSize(ImVec2(560.0f * s, 520.0f * s), ImGuiCond_FirstUseEver);
    bool open = true;
    const bool expanded = ImGui::Begin("SimCity - arm64 (Fase 4)###sc_overlay", &open, ImGuiWindowFlags_NoSavedSettings);
    {
        const ImVec2 p = ImGui::GetWindowPos(), sz = ImGui::GetWindowSize();
        main_rect_valid = true;
        main_x0 = p.x; main_y0 = p.y; main_x1 = p.x + sz.x; main_y1 = p.y + sz.y;
    }
    if (expanded) {
        if (ImGui::BeginTabBar("##tabs")) {
            auto tab_flags = [this](ScUiTab t) {
                return pending_tab == static_cast<int>(t) ? ImGuiTabItemFlags_SetSelected
                                                          : ImGuiTabItemFlags_None;
            };
            if (ImGui::BeginTabItem("Cidades", nullptr, tab_flags(ScUiTab::Cities))) {
                tab_cities(st, act);
                ImGui::EndTabItem();
            }
            if (ImGui::BeginTabItem("Simulacao", nullptr, tab_flags(ScUiTab::Simulation))) {
                tab_sim(st, act);
                ImGui::EndTabItem();
            }
            if (ImGui::BeginTabItem("Telemetria", nullptr, tab_flags(ScUiTab::Telemetry))) {
                tab_telemetry(st, act);
                ImGui::EndTabItem();
            }
            if (ImGui::BeginTabItem("Plataforma", nullptr, tab_flags(ScUiTab::Platform))) {
                tab_platform(st);
                ImGui::EndTabItem();
            }
            pending_tab = -1;
            ImGui::EndTabBar();
        }
        if (!st.status_line.empty()) {
            ImGui::Separator();
            ImGui::TextUnformatted(st.status_line.c_str());
        }
    }
    ImGui::End();
    if (!open) {
        visible = false;
        act.toggle_overlay = true;
    }
}

void ScUiOverlay::Impl::tab_cities(const ScUiState &st, ScUiActions &act) {
    ImGui::SetNextItemWidth(-FLT_MIN);
    if (ImGui::InputTextWithHint("##filter", "filtrar cidades...", filter, sizeof filter))
        scroll_to_selected = true;

    std::vector<int> visible_idx;
    visible_idx.reserve(st.cities.size());
    for (std::size_t i = 0; i < st.cities.size(); ++i)
        if (city_matches(st.cities[i])) visible_idx.push_back(static_cast<int>(i));
    ImGui::TextColored(kDim, "%zu cidades (%zu visiveis)  -  setas: escolher, Enter: carregar",
                       st.cities.size(), visible_idx.size());

    const float footer = ImGui::GetFrameHeightWithSpacing() * 2.0f + ImGui::GetStyle().ItemSpacing.y;
    if (ImGui::BeginChild("##list", ImVec2(0, -footer), ImGuiChildFlags_Borders)) {
        int sel_row = -1;
        for (std::size_t r = 0; r < visible_idx.size(); ++r)
            if (visible_idx[r] == selected) sel_row = static_cast<int>(r);
        ImGuiListClipper clip;
        clip.Begin(static_cast<int>(visible_idx.size()));
        if (scroll_to_selected && sel_row >= 0) clip.IncludeItemByIndex(sel_row);
        while (clip.Step()) {
            for (int r = clip.DisplayStart; r < clip.DisplayEnd; ++r) {
                const int i = visible_idx[static_cast<std::size_t>(r)];
                const ScUiCity &c = st.cities[static_cast<std::size_t>(i)];
                const bool loaded = !st.loaded_city.empty() && c.path == st.loaded_city;
                ImGui::PushID(i);
                char label[320];
                std::snprintf(label, sizeof label, "%s%s%s", c.is_reference ? "[ref] " : "",
                              c.name.c_str(), loaded ? "  (carregada)" : "");
                if (ImGui::Selectable(label, i == selected, ImGuiSelectableFlags_AllowDoubleClick)) {
                    selected = i;
                    if (ImGui::IsMouseDoubleClicked(ImGuiMouseButton_Left)) {
                        act.request_load_city = true;
                        act.city_path = c.path;
                    }
                }
                if (i == selected && scroll_to_selected) {
                    ImGui::SetScrollHereY(0.5f);
                    scroll_to_selected = false;
                }
                ImGui::PopID();
            }
        }
    }
    ImGui::EndChild();

    const bool has_sel = selected >= 0 && selected < static_cast<int>(st.cities.size());
    if (has_sel) {
        const ScUiCity &c = st.cities[static_cast<std::size_t>(selected)];
        ImGui::TextColored(kDim, "%.2f MB  %s", double(c.size_bytes) / (1024.0 * 1024.0), c.path.c_str());
    } else {
        ImGui::TextColored(kDim, "nenhuma cidade selecionada");
    }
    ImGui::BeginDisabled(!has_sel);
    if (ImGui::Button("Carregar cidade") && has_sel) {
        act.request_load_city = true;
        act.city_path = st.cities[static_cast<std::size_t>(selected)].path;
    }
    ImGui::EndDisabled();
}

void ScUiOverlay::Impl::tab_sim(const ScUiState &st, ScUiActions &act) {
    ImGui::Text("Cidade: %s", st.loaded_city.empty() ? "(nenhuma)" : st.loaded_city.c_str());
    ImGui::Text("SimTicks: %llu", static_cast<unsigned long long>(st.sim_ticks));
    ImGui::Text("Estado: %s", st.sim_paused ? "pausado" : "rodando");
    ImGui::Separator();
    if (ImGui::Button(st.sim_paused ? "Retomar (Espaco)" : "Pausar (Espaco)")) act.toggle_pause = true;
    ImGui::SameLine();
    ImGui::BeginDisabled(!st.sim_paused);
    if (ImGui::Button("Avancar 1 tick (.)")) act.step_one_tick = true;
    ImGui::EndDisabled();
    ImGui::TextUnformatted("Velocidade:");
    static const char *const kSpeeds[] = {"1 tartaruga", "2 lhama", "3 guepardo"};
    for (int sp = 1; sp <= 3; ++sp) {
        ImGui::SameLine();
        if (ImGui::RadioButton(kSpeeds[sp - 1], st.sim_speed == sp) && st.sim_speed != sp)
            act.set_speed = sp;
    }
    ImGui::Text("Custo do tick: %.3f ms", st.tick_ms);
}

void ScUiOverlay::Impl::tab_telemetry(const ScUiState &st, ScUiActions &act) {
    ImGui::Text("Agora: %.1f fps  (%.2f ms/frame)   tick: %.3f ms", st.fps, st.frame_ms, st.tick_ms);
    const bool gate_ok = st.fps_avg_60s >= st.gate_fps;
    ImGui::Text("Media movel 60 s:");
    ImGui::SameLine();
    ImGui::TextColored(gate_ok ? kGood : kBad, "%.1f fps", st.fps_avg_60s);
    ImGui::SameLine();
    ImGui::TextColored(kDim, "(min %.1f, gate >= %.0f)", st.fps_min_60s, st.gate_fps);
    char cov[64];
    std::snprintf(cov, sizeof cov, "janela %.1f / 60 s", st.fps_window_covered_s);
    ImGui::ProgressBar(static_cast<float>(std::clamp(st.fps_window_covered_s / 60.0, 0.0, 1.0)),
                       ImVec2(-FLT_MIN, 0), cov);

    float hi = 1.0f;
    for (float v : frame_hist) hi = std::max(hi, v);
    ImGui::PlotLines("##frame_ms", frame_hist.data(), static_cast<int>(frame_hist.size()),
                     frame_hist_pos, "ms/frame", 0.0f, hi * 1.1f,
                     ImVec2(-FLT_MIN, 70.0f * ImGui::GetStyle().FontScaleDpi));

    ImGui::SeparatorText("Percurso de camera gravado (gate da Fase 4)");
    const double dur = st.flythrough_duration_s > 0.0 ? st.flythrough_duration_s : 60.0;
    char prog[96];
    std::snprintf(prog, sizeof prog, "%.1f / %.0f s  -  %.1f fps", st.flythrough_elapsed_s, dur,
                  st.flythrough_avg_fps);
    ImGui::ProgressBar(static_cast<float>(std::clamp(st.flythrough_elapsed_s / dur, 0.0, 1.0)),
                       ImVec2(-FLT_MIN, 0), prog);
    ImGui::BeginDisabled(st.flythrough_active);
    if (ImGui::Button("Iniciar percurso de 60 s")) act.start_flythrough_60s = true;
    ImGui::EndDisabled();
    ImGui::SameLine();
    ImGui::BeginDisabled(!st.flythrough_active);
    if (ImGui::Button("Parar")) act.stop_flythrough = true;
    ImGui::EndDisabled();
    if (st.flythrough_completed) {
        const bool pass = st.flythrough_avg_fps >= st.gate_fps;
        ImGui::TextColored(pass ? kGood : kBad, "Resultado: %.2f fps de media em %.1f s - %s",
                           st.flythrough_avg_fps, st.flythrough_elapsed_s,
                           pass ? "PASSOU" : "ABAIXO DO GATE (aplicar D5)");
    }
}

void ScUiOverlay::Impl::tab_platform(const ScUiState &st) {
    ImGui::SeparatorText("OpenGL");
    ImGui::Text("draw calls/frame (jogo): %u   mudancas de estado: %u", st.gl.draw_calls_per_frame,
                st.gl.state_changes_per_frame);
    ImGui::Text("draw calls totais: %llu   overlay: %u",
                static_cast<unsigned long long>(st.gl.total_draw_calls), overlay_draw_calls);
    ImGui::Text("backend: %s", backend == ScUiGlBackend::GL2 ? "imgui_impl_opengl2 (2.1)"
                                                             : "imgui_impl_opengl3 (Core)");

    ImGui::SeparatorText("dlsym (EAWebKit / gglibsteam_api)");
    const ImGuiTableFlags tf = ImGuiTableFlags_RowBg | ImGuiTableFlags_Borders |
                               ImGuiTableFlags_ScrollY | ImGuiTableFlags_SizingStretchProp;
    if (ImGui::BeginTable("##dlsym", 4, tf, ImVec2(0, -FLT_MIN))) {
        ImGui::TableSetupScrollFreeze(0, 1);
        ImGui::TableSetupColumn("biblioteca", ImGuiTableColumnFlags_WidthStretch, 1.0f);
        ImGui::TableSetupColumn("simbolo", ImGuiTableColumnFlags_WidthStretch, 2.5f);
        ImGui::TableSetupColumn("chamadas", ImGuiTableColumnFlags_WidthStretch, 0.7f);
        ImGui::TableSetupColumn("stub", ImGuiTableColumnFlags_WidthStretch, 0.5f);
        ImGui::TableHeadersRow();
        // Mais recentes primeiro.
        ImGuiListClipper clip;
        clip.Begin(static_cast<int>(st.dlsym_log.size()));
        while (clip.Step()) {
            for (int r = clip.DisplayStart; r < clip.DisplayEnd; ++r) {
                const ScUiDlsymEntry &e = st.dlsym_log[st.dlsym_log.size() - 1 - static_cast<std::size_t>(r)];
                ImGui::TableNextRow();
                ImGui::TableNextColumn(); ImGui::TextUnformatted(e.library.c_str());
                ImGui::TableNextColumn(); ImGui::TextUnformatted(e.symbol.c_str());
                ImGui::TableNextColumn(); ImGui::Text("%u", e.calls);
                ImGui::TableNextColumn(); ImGui::TextColored(e.stubbed ? kDim : kGood, "%s", e.stubbed ? "sim" : "nao");
            }
        }
        ImGui::EndTable();
    }
}

void ScUiOverlay::end_frame_and_render() {
    if (!impl_ || !impl_->in_frame) return;
    Impl &m = *impl_;
    m.bind();
    ImGui::Render();
    m.in_frame = false;
    ImDrawData *dd = ImGui::GetDrawData();

    std::uint32_t calls = 0;
    if (dd) {
        for (const ImDrawList *dl : dd->CmdLists)
            for (const ImDrawCmd &cmd : dl->CmdBuffer)
                if (!cmd.UserCallback && cmd.ElemCount > 0) ++calls;
    }
    m.overlay_draw_calls = calls;

    if (m.cfg.check_gl_errors) {
        m.preexisting_gl_error = 0;
        for (int i = 0; i < 32; ++i) {
            const GLenum e = glGetError();
            if (e == GL_NO_ERROR) break;
            if (!m.preexisting_gl_error) m.preexisting_gl_error = e;
        }
    }
    {
        ScGlStateGuard guard(m.backend == ScUiGlBackend::GL3, m.cfg.force_default_framebuffer);
        if (m.backend == ScUiGlBackend::GL2) ImGui_ImplOpenGL2_RenderDrawData(dd);
        else ImGui_ImplOpenGL3_RenderDrawData(dd);
    }
    if (m.cfg.check_gl_errors) m.gl_error = glGetError();
}

bool ScUiOverlay::visible() const { return impl_ && impl_->visible; }
void ScUiOverlay::set_visible(bool v) {
    if (impl_) impl_->visible = v;
}
ScUiGlBackend ScUiOverlay::active_backend() const {
    return impl_ ? impl_->backend : ScUiGlBackend::Auto;
}
void ScUiOverlay::show_tab(ScUiTab tab) {
    if (impl_) impl_->pending_tab = static_cast<int>(tab);
}
int ScUiOverlay::selected_city() const { return impl_ ? impl_->selected : -1; }
void ScUiOverlay::set_selected_city(int idx) {
    if (!impl_) return;
    impl_->selected = idx;
    impl_->scroll_to_selected = true;
}
bool ScUiOverlay::wants_mouse() const {
    if (!impl_) return false;
    impl_->bind();
    return ImGui::GetIO().WantCaptureMouse;
}
bool ScUiOverlay::wants_keyboard() const {
    if (!impl_) return false;
    impl_->bind();
    return ImGui::GetIO().WantCaptureKeyboard;
}
std::uint32_t ScUiOverlay::last_overlay_draw_calls() const {
    return impl_ ? impl_->overlay_draw_calls : 0;
}
unsigned ScUiOverlay::last_gl_error() const { return impl_ ? impl_->gl_error : 0; }
unsigned ScUiOverlay::last_preexisting_gl_error() const {
    return impl_ ? impl_->preexisting_gl_error : 0;
}
