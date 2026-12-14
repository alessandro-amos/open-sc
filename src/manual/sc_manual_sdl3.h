/*
 * sc_manual_sdl3.h — Fase 4 (D8), etapa 4/6: overrides `manual` da janela (EA::App::Canvas sobre SDL3 +
 * OpenGL real + Dear ImGui), do corte do EAWebKit e dos helpers de plataforma do boot (SPSystemInfo,
 * diretórios, locale, recibo, filme da Aspyr). Ver out/phase4/window_boot_analysis.md §1–§4.
 *
 * Portabilidade (D9): o MESMO fonte compila em arm64 e x86_64.
 *   - Os 25 overrides do corte do EAWebKit (3 + 21 de cEAWebKitWebView com view nula +
 *     cUIManager::Activate), cUpdateAppMode::HandleSimulationUpdate, os 17 de boot (15 helpers de
 *     plataforma + Get/SetFullScreenMode) e rw::core::arena::Arena::DestructNext não dependem de SDL3
 *     (iguais nos dois lados).
 *   - Os 44 de EA::App::Canvas têm a implementação real só com SC_HAVE_SDL3 (alvo sc_manual_window,
 *     arm64: janela SDL3 + contexto OpenGL 3.2 Core via sc_gl_real_* + ScUiOverlay). Sem SDL3 (sc_manual
 *     de sc_headless/sc_oracle_headless/testes) o Canvas é headless: sem janela, mesmos eventos de
 *     Canvas para o jogo (0x1ee1004/0x1ee1020/0x1ee100a), GL no-op.
 *
 * Canvas::Tick (0x1002331e0) original = [NSApp run]; return false: NÃO volta enquanto o app roda, e todos os
 * frames vêm do CVDisplayLink → GLViewRender → cSimCityApp::Tick(true). O override faz o mesmo: o laço de
 * frames roda DENTRO do Tick e ele só devolve false na saída. (Um Tick por frame faria cSimCityApp::Run
 * chamar também cSimCityApp::Tick(false) a cada frame — o caminho "janela invisível" de Run, já que o jogo
 * chama SetVisible(false) no boot — e cada um dos dois PreInputTick dormiria até AppProperties[0x2c] =
 * 33 ms: 66 ms/frame, ~14 fps. Ver out/phase4/flythrough_analysis.md §1.)
 *
 * Fluxo de um frame (dentro de Canvas::Tick, com SDL3):
 *   SDL_PollEvent → ScUiOverlay::process_event → (não capturado) EA::Input::Event → SendInputEvent
 *   / CanvasEvent (resize 0x1ee1003 flags 0x22, foco 0x1ee100e/f, minimizar 0x1ee1008, sair 0x1ee1009)
 *   → CanvasEvent 0x1ee1020 (update, dt real com teto) → GLViewRender() (0x1ee100a → cSimCityApp::Tick
 *   → Draw → CGLFlushDrawable) → hook pré-swap (sc_gl_real_set_pre_swap_hook): captura de tela opcional
 *   do frame do jogo + overlay ImGui por cima → SDL_GL_SwapWindow → ScUiActions → telemetria →
 *   --max-frames / --benchmark-seconds → al = !quit.
 */
#ifndef SC_MANUAL_SDL3_H
#define SC_MANUAL_SDL3_H

#include <cstdint>
#include <span>
#include <string>
#include <vector>

#include "sc_manual.h"

struct ScManualSdl3Config {
    /* ---- boot (portável) ---- */
    std::string app_data_dir;    /* SetupDirAppData (padrão: <cwd>/sc_appdata/) */
    std::string temp_dir;        /* SetupDirTemp (padrão: /tmp/sc_simcity/) */
    std::string locale = "en-us";  /* GetSystemLocale (D9: fixo) */
    std::string computer_name = "sc-runtime";
    std::string user_name = "SimCity";
    std::string mac_serial = "SC0000000000";
    std::string gfx_driver_version = "4.1 Metal";
    uint32_t gfx_vendor_id = 0x106B;  /* Apple */
    uint32_t gfx_device_id = 0x0;
    float mem_total_mb = 16384.0f, mem_user_mb = 12288.0f, swap_total_mb = 0.0f, swap_avail_mb = 0.0f;
    int dpi = 72;

    /* ---- janela (SC_HAVE_SDL3) ---- */
    int width = 1280, height = 720;
    bool hidden = false;
    bool vsync = false;          /* o jogo pede swap interval 0; Canvas::SetVsync muda depois */
    bool high_dpi = false;       /* SDL_WINDOW_HIGH_PIXEL_DENSITY */
    bool overlay = true;         /* Dear ImGui por cima do frame */
    bool overlay_visible = true; /* começa com o painel aberto (F1/Tab alterna) */
    bool overlay_tab_toggle = true; /* Tab também alterna o painel (desligado com a UI HTML: Tab é do jogo) */
    std::string data_dir;        /* SimCityData: lista de cidades do overlay (<data-dir>/Cities) */
    std::string ref_city_save;   /* tests/ref-city.save (opcional, topo da lista) */

    /* ---- automação ---- */
    uint64_t max_frames = 0;          /* 0 = sem limite */
    double benchmark_seconds = 0.0;   /* 0 = sem limite (conta a partir do 1º frame) */
    std::string screenshot_path;      /* .ppm do frame do jogo (antes do overlay); "" = não */
    uint64_t screenshot_frame = 0;    /* 0 = último frame (max_frames) ou 30 */
    std::string auto_load_city;       /* --city: pedido de carga após o boot */
    uint64_t auto_load_after_frames = 2;
    double dt_max = 0.25;             /* teto do dt de 0x1ee1020 (s) */
    bool verbose = false;

    /* ---- percurso gravado de câmera (gate da Fase 4; só com SC_HAVE_SDL3) ----
     * Com flythrough_seconds > 0: depois que a cidade termina de carregar (o jogo cria a cidade ativa —
     * cGameAppMode::ActiveCity — e cGameUI::IsLoadingFinalized vira 1, logo depois da carga síncrona) e de
     * mais flythrough_settle_s s sem frame > flythrough_slow_frame_ms (streaming e animação de entrada da
     * câmera); sem --city, settle a partir do boot), roda um roteiro determinístico em função do progresso p = t/S (teclas de câmera, roda do
     * mouse e arrasto com botão direito, via SendInputEvent) por S s reais, mede frame a frame e
     * pede a saída ao terminar. Screenshots do frame do jogo em p = 0, 1/3, 2/3, 1
     * (<flythrough_dir>/flythrough_tNN.ppm, NN = segundos) e CSV por frame. */
    double flythrough_seconds = 0.0;
    double flythrough_settle_s = 4.0;
    double flythrough_load_timeout_s = 180.0;
    double flythrough_slow_frame_ms = 250.0;  /* frame "lento" que reinicia o settle (TSan: frames de segundos) */
    std::string flythrough_dir;        /* "" = sem screenshots/CSV */
    bool flythrough_segment_shots = false; /* + 1 screenshot no fim de cada segmento do roteiro */
    bool flythrough_quit = true;       /* pede a saída do jogo ao terminar */
};

/* Resultado do percurso gravado (ver ScManualSdl3Config::flythrough_*). */
struct ScFlythroughReport {
    bool requested = false, started = false, completed = false;
    bool load_timeout = false;       /* começou por timeout (carga não detectada) */
    double start_after_boot_s = 0.0; /* do 1º Tick ao início do percurso */
    double load_wait_s = 0.0;        /* do pedido da cidade ao início (inclui a carga e o settle) */
    double duration_s = 0.0, elapsed_s = 0.0;
    uint64_t frames = 0;             /* frames inteiros dentro do percurso */
    double fps_avg = 0.0;            /* frames / elapsed */
    double fps_p1_low = 0.0;         /* 1000 / média do 1% de frames mais lentos */
    double fps_min = 0.0;            /* 1000 / pior frame */
    double frame_ms_avg = 0.0, frame_ms_p50 = 0.0, frame_ms_p99 = 0.0, frame_ms_max = 0.0;
    double draw_calls_avg = 0.0;
    uint64_t draw_calls_min = 0, draw_calls_max = 0;
    uint64_t gl_errors_game = 0;     /* glGetError != 0 vistos pelo jogo (ou --gl-check) no percurso */
    uint64_t gl_errors_frame = 0;    /* glGetError drenado 1x por frame pelo hook pré-swap no percurso */
    uint32_t last_gl_error = 0;
    uint64_t input_events = 0;       /* EA::Input::Event enviados pelo roteiro */
    int32_t frame_cap_ms = -1;       /* AppProperties[0x2c] durante o percurso */
    std::vector<std::string> screenshots;
    std::string csv;
};

/* Configura antes do boot (antes de rodar __mod_init_func/main). Pode ser chamada de novo. */
void sc_manual_sdl3_configure(const ScManualSdl3Config &cfg);
const ScManualSdl3Config &sc_manual_sdl3_config();

/* 88 overrides em ordem de endereço: 44 EA::App::Canvas, 3 EAWebKit + 21 cEAWebKitWebView +
 * cUIManager::Activate, cUpdateAppMode::HandleSimulationUpdate, 17 boot e Arena::DestructNext. */
std::span<const ScManualOverride> sc_manual_sdl3_overrides();

/* Backend do EAWebKit (D8). Por padrão os 25 overrides do corte (SP::InitWebKit/ShutdownWebKit,
 * cUIManager::Activate e 22 de cEAWebKitWebView) são neutros. Um resolver registrado aqui (ex.:
 * sc_manual_ultralight.cpp no sc_simcity) recebe o endereço guest do override e, se devolver uma função,
 * ela trata a chamada inteira. nullptr = volta ao corte neutro. */
using ScWebkitBackendResolver = ScFn (*)(uint64_t guest_addr);
void sc_manual_sdl3_set_webkit_backend(ScWebkitBackendResolver resolve);

/* true quando compilado com SC_HAVE_SDL3 (janela real). */
bool sc_manual_sdl3_has_window();

struct ScManualSdl3Stats {
    bool canvas_initialized = false;
    bool window_created = false;
    bool overlay_initialized = false;
    std::string gl_version, gl_renderer, glsl_version;
    uint64_t ticks = 0;             /* Canvas::Tick */
    uint64_t render_events = 0;     /* GLViewRender() chamado (0x1ee100a) */
    uint64_t game_swaps = 0;        /* CGLFlushDrawable do jogo (hook pré-swap) */
    uint64_t own_swaps = 0;         /* frames em que o jogo não trocou buffers e o Tick apresentou o overlay */
    uint64_t overlay_frames = 0;
    uint64_t input_events = 0;      /* EA::Input::Event enviados */
    uint64_t canvas_events = 0;     /* CanvasEvents enviados pelo override */
    uint64_t sdl_events = 0;
    uint64_t ui_captured_events = 0;
    uint64_t draw_calls_total = 0;  /* glDraw* do jogo desde o 1º Tick */
    uint64_t draw_calls_last_frame = 0;
    uint64_t draw_calls_max_frame = 0;
    uint64_t frames_with_draws = 0;
    uint64_t gl_errors = 0;         /* glGetError != 0 vistos pelo jogo */
    uint32_t last_gl_error = 0;
    double elapsed_s = 0.0;         /* do 1º ao último Tick */
    double fps_avg = 0.0;           /* frames / elapsed */
    double fps_avg_60s = 0.0;
    double frame_ms_max = 0.0;
    bool quit_requested = false;
    std::string quit_reason;
    bool screenshot_written = false;
    std::string screenshot_file;
    uint64_t screenshot_nonblack = 0, screenshot_pixels = 0, screenshot_unique_colors = 0;
    double screenshot_mean_luma = 0.0;
    std::string screenshot_overlay_file;
    int city_load_requests = 0;
    std::string city_load_status;
    uint64_t webview_calls = 0;     /* chamadas aos overrides de cEAWebKitWebView */
    int32_t frame_cap_ms = -1;      /* AppProperties[0x2c] (teto de frame de cSimCityApp::PreInputTick) no último Tick */
    uint32_t frame_cap_changes = 0;
    bool vsync = false;             /* swap interval efetivo (último Canvas::SetVsync, ex.: OptionVsync do jogo) */
    uint64_t gl_errors_frame_check = 0; /* glGetError drenado 1x por frame (hook pré-swap), boot inteiro */
    uint64_t canvas_tick_calls = 0; /* chamadas do jogo a Canvas::Tick (= iterações de cSimCityApp::Run) */
    ScFlythroughReport flythrough;
};
ScManualSdl3Stats sc_manual_sdl3_stats();

/* Fecha overlay, janela e contexto (depois de o jogo terminar). Idempotente. */
void sc_manual_sdl3_shutdown();

#endif /* SC_MANUAL_SDL3_H */
