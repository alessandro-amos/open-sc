/*
 * sc_manual_ultralight.h — backend Ultralight 1.4 (arm64) do EAWebKit cortado (D8): os menus e o HUD HTML
 * originais do SimCity (SCRUI/GameEntryUI dos .package) dentro do sc_simcity.
 *
 * Desenho (ver out/ultralight_poc/INTEGRATION_REPORT.md):
 *   - Nada muda enquanto sc_ultralight_enable() não for chamado: sc_headless, sc_oracle e os testes seguem
 *     com os overrides neutros de sc_manual_sdl3.cpp (este arquivo nem entra em sc_manual).
 *   - Ligado, os 25 overrides do corte do EAWebKit (InitWebKit, ShutdownWebKit, 22 de cEAWebKitWebView,
 *     cUIManager::Activate) delegam para cá (sc_manual_sdl3_set_webkit_backend) e reproduzem o original
 *     (disassembly do SimCitysub), com uma "EAWebKit falsa" por baixo:
 *       * EA::WebKit::EAWebKitLib (gpEAWebkitLibInstance), EA::WebKit::View (cEAWebKitWebView+0xe8) e
 *         EA::WebKit::JavascriptValue (0x20 B) são objetos host com vtables de slots sintéticos (faixa de
 *         dlsym do runtime), então o código levantado (cEAWebKitJavaScriptBindings, cWebViewJavaScriptValueRef,
 *         cUIManager::Update/GetCachedJSFunction, cGameUI/cGameDataPlugin...) roda sem alteração;
 *       * cada View é uma ultralight::View offscreen (CPU, BitmapSurface BGRA premultiplicado) e o jogo
 *         compõe a UI ele mesmo (cEAWebKitWebView::Update → UpdateRaster → ImageUpdate → textura rw);
 *       * window.Client é o IJSBoundObject do jogo (cEAWebKitJavaScriptBindings): hasMethod/invokeMethod
 *         são chamados no guest (sc_call_guest), com conversão JSValueRef ↔ JavascriptValue;
 *       * recursos: game://localhost/resource/0xG!0xI.0xT → file:///_tgi/T/G/I.ext servido dos .package
 *         (DBPF v3, RefPack/zlib, FNV-1 32 do nome); XHR síncrono via __ulSyncRead (Ultralight 1.4 não tem).
 */
#ifndef SC_MANUAL_ULTRALIGHT_H
#define SC_MANUAL_ULTRALIGHT_H

#include <cstdint>
#include <string>

class ScLoader;
class ScRuntime;

struct ScUltralightConfig {
    std::string sdk_dir;        /* SDK do Ultralight (resources/icudt67l.dat, resources/cacert.pem) */
    std::string data_dir;       /* SimCityData (SimCity_App.package, Locale/<loc>/Data.package...) */
    std::string user_data_dir;  /* SimCityUserData (Packages/<nome>.package opcionais) */
    std::string locale = "en-us";
    std::string log_dir;        /* ul_console.log, live_sc_simcity_client.log, ul_events.log, ul_fs.log */
    std::string inject_js;      /* (dev) arquivo .js avaliado em todo window object novo, depois de window.Client */
    std::string cookie_file;    /* jar de cookies persistente (o EAWebKit original persistia; ex.: SCC de sessão) */
    std::string cache_dir;      /* ul::Config::cache_path (Session persistente: cookie.jar.db, localStorage); vazio →
                                 * <user_data_dir>/UltralightCache (ou <log_dir>/UltralightCache). Nunca o diretório
                                 * corrente: com cache_path "" o Ultralight criaria ./default/ onde o jogo foi aberto. */
    double snapshot_every_s = 0; /* >0: grava ul_view<N>_tSSS.png no log_dir a cada S s (diagnóstico) */
    bool offline_session = true; /* sem cookie SCC, semeia a sessão do usuário offline do jogo (UserData) */
    bool verbose = false;
};

struct ScUltralightStats {
    bool enabled = false;
    uint64_t views_created = 0, child_views = 0;
    uint64_t frames_updated = 0, image_updates = 0;
    uint64_t client_calls = 0, client_calls_unhandled = 0;
    uint64_t console_errors = 0, console_messages = 0;
    uint64_t fs_opened = 0, fs_missing = 0;
    uint64_t js_evals = 0, js_calls = 0;
    uint64_t unknown_slot_calls = 0;
    uint64_t input_events = 0;
    std::string main_url;
};

/* Liga o backend (antes de _main: registra slots sintéticos e o backend do EAWebKit em sc_manual_sdl3).
 * false (+ *error) se o SDK/pacotes não existirem: o jogo segue com o corte neutro. */
bool sc_ultralight_enable(const ScUltralightConfig &cfg, ScLoader *loader, ScRuntime *rt, std::string *error);
bool sc_ultralight_enabled();
ScUltralightStats sc_ultralight_stats();

#endif /* SC_MANUAL_ULTRALIGHT_H */
