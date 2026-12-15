// sc_manual_sdl3.cpp — overrides `manual` da Fase 4 (D8), etapa 4/6. Ver sc_manual_sdl3.h e
// out/phase4/window_boot_analysis.md (§1 janela/loop, §2 input, §3 EAWebKit, §4 lista fechada).
//
// Convenção (igual a sc_manual_d8.cpp): extern "C" void sc_fn_<addr>(CpuCtx*), argumentos SysV no
// CpuCtx, retorno em rax/xmm0, `ret` emulado (rsp += 8). Chamadas de volta ao jogo (SendCanvasEvent,
// SendInputEvent, GLViewRender) com sc_call_guest e as estruturas (CanvasEvent, EA::Input::Event,
// CanvasMoveEvent) na pilha guest, com rsp alinhado a 16 antes do push do sentinela.
//
// Fatos do binário usados aqui (conferidos no disassembly do SimCitysub):
//   EA::App::Canvas (0x48 B, C2 0x100232560): +0 vptr, +8 EA::Messaging::Server*, +0x10 RectT<int>
//     {left, top, right, bottom} (viewport), +0x20 eastl::basic_string<char> (caption — NÃO é rect),
//     +0x40 u32 options, +0x44 bool cursor visível.
//   CanvasEvent {u32 id @0; Canvas* @8; void* data @0x10}; SendCanvasEvent(this, ev) = server->vt+0x30
//     (ev->id, ev, 0). CanvasMoveEvent {u32 flags; RectT<int> @+4}: cSimCityApp::HandleMessage só
//     redimensiona o renderer (SP::Renderer()->vt+0x38(0, w, h, -1, -1)) com flags == 0x22.
//   Strings `const wchar_t*` do jogo são UTF-16LE (-fshort-wchar; SetupDirAppData termina em
//     cStringUsingEncoding:NSUTF16LittleEndianStringEncoding 0x94000100).
//   GetNativeResolution(int*, int*, float*) é estático (sem this). ConvertRect* devolvem RectT por sret.
//   LoadResizeUpDownCursor (0x1002336e0) também chama ObjC e é chamado em 0x10089bdd0: entra na lista
//     (o §4 da análise listou 17 dos 18 cursores).
#include <sys/stat.h>
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cinttypes>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <iterator>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "sc_manual.h"
#include "sc_manual_sdl3.h"
#include "sc_runtime.h"
#include "sc_shims.h"

#if defined(SC_HAVE_SDL3)
#ifndef GL_SILENCE_DEPRECATION
#define GL_SILENCE_DEPRECATION 1
#endif
#include <OpenGL/gl3.h>
#include <SDL3/SDL.h>
#if defined(__APPLE__)
#include <objc/message.h>
#include <objc/objc.h>
#endif

#include "sc_gl_backend.h"
#include "sc_ui_overlay.h"
#endif

/* backend do EAWebKit (sc_manual_sdl3_set_webkit_backend; nulo = corte neutro) */
static ScWebkitBackendResolver g_webkit_backend = nullptr;

namespace {

constexpr uint64_t kImageBase = 0x100000000ull;

/* ---- endereços guest (window_boot_analysis.md §1–§2) ------------------------------------------ */
constexpr uint64_t kSCanvas = 0x100fc7358;        /* (anon)::sCanvas de CanvasController.mm */
constexpr uint64_t kSendCanvasEvent = 0x100231170; /* EA::App::Canvas::SendCanvasEvent(CanvasEvent const*) */
[[maybe_unused]] constexpr uint64_t kSendInputEvent = 0x100231890;  /* (anon)::SendInputEvent(EA::Input::Event*) */
constexpr uint64_t kGLViewRender = 0x100233960;    /* GLViewRender() → CanvasEvent 0x1ee100a */
constexpr uint64_t kCurrentCursor = 0x100fc7408;   /* (anon)::sCurrentCursor */
constexpr uint64_t kSpCanvas = 0x10047d6a0, kSpApp = 0x10047d730; /* SP::Canvas(), SP::App() */
constexpr uint64_t kGAppProperties = 0x1011d5668; /* SP::gAppProperties (cDirectPropertyList*; +0x50 = int[] por id) */
constexpr uint32_t kPropFrameCapMs = 0x2c;         /* lido por cSimCityApp::PreInputTick (0x100005410) */

/* (0x1ee1001 = input: o jogo o gera sozinho a partir de SendInputEvent) */
constexpr uint32_t kEvMove = 0x1ee1003, kEvInit = 0x1ee1004, kEvShutdown = 0x1ee1005, kEvQuit = 0x1ee1009, kEvUpdate = 0x1ee1020;
[[maybe_unused]] constexpr uint32_t kEvMinimized = 0x1ee1008, kEvActivate = 0x1ee100e, kEvDeactivate = 0x1ee100f;
constexpr uint32_t kMoveResizeRenderer = 0x22; /* CanvasMoveEvent.flags que redimensiona o renderer */

/* ---- memória guest -------------------------------------------------------------------------------- */
inline uint64_t img(const CpuCtx *ctx, uint64_t guest) {
    return reinterpret_cast<uint64_t>(ctx->image_base_host) + (guest - kImageBase);
}
template <class T>
inline T ld(uint64_t a) {
    T v;
    std::memcpy(&v, reinterpret_cast<const void *>(static_cast<uintptr_t>(a)), sizeof v);
    return v;
}
template <class T>
inline void st(uint64_t a, T v) {
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(a)), &v, sizeof v);
}
inline void ret(CpuCtx *ctx) { ctx->rsp += 8; }

/* SP::AppProperties()->IntProp(id) sem chamar o guest (cDirectPropertyList::IntProp 0x1000055d0:
 * [[this+0x50] + 4*id]). -1 se a lista ainda não existe. */
int32_t app_int_prop(const CpuCtx *ctx, uint32_t id) {
    const uint64_t list = ld<uint64_t>(img(ctx, kGAppProperties));
    if (!list) return -1;
    const uint64_t arr = ld<uint64_t>(list + 0x50);
    return arr ? ld<int32_t>(arr + 4 * uint64_t(id)) : -1;
}
inline void ret_bool(CpuCtx *ctx, bool v) {
    ctx->rax = v ? 1 : 0;
    ret(ctx);
}

/* Escopo de chamadas guest a partir de um override: aloca estruturas na pilha guest abaixo do rsp de
 * entrada (o endereço de retorno fica intacto em [rsp]) e chama funções guest com rsp ≡ 0 (mod 16)
 * antes do push do sentinela (o chamado vê rsp ≡ 8, como depois de um `call`). Restaura rsp no fim. */
class GuestScope {
public:
    explicit GuestScope(CpuCtx *ctx) : ctx_(ctx), saved_(ctx->rsp) { ctx_->rsp = (ctx_->rsp - 8) & ~uint64_t(15); }
    ~GuestScope() { ctx_->rsp = saved_; }
    GuestScope(const GuestScope &) = delete;
    GuestScope &operator=(const GuestScope &) = delete;

    uint64_t alloc(size_t n) {
        ctx_->rsp -= (n + 15) & ~size_t(15);
        std::memset(reinterpret_cast<void *>(static_cast<uintptr_t>(ctx_->rsp)), 0, n);
        return ctx_->rsp;
    }
    uint64_t call(uint64_t host_fn, uint64_t a0 = 0, uint64_t a1 = 0, uint64_t a2 = 0, uint64_t a3 = 0, uint64_t a4 = 0) {
        ctx_->rdi = a0;
        ctx_->rsi = a1;
        ctx_->rdx = a2;
        ctx_->rcx = a3;
        ctx_->r8 = a4;
        ctx_->rax = 0;
        const uint64_t sp = ctx_->rsp;
        sc_call_guest(ctx_, host_fn);
        if (ctx_->rsp != sp) {
            std::fprintf(stderr, "sc: manual sdl3: pilha guest desequilibrada após 0x%" PRIx64 " (0x%" PRIx64 " != 0x%" PRIx64 ")\n",
                         host_fn - (reinterpret_cast<uint64_t>(ctx_->image_base_host) - kImageBase), ctx_->rsp, sp);
            std::abort();
        }
        return ctx_->rax;
    }
    CpuCtx *ctx() const { return ctx_; }

private:
    CpuCtx *ctx_;
    uint64_t saved_;
};

/* UTF-8 → UTF-16LE estável (memória host = memória guest; o jogo guarda o ponteiro). */
std::vector<uint16_t> utf16(const std::string &s) {
    std::vector<uint16_t> u;
    for (size_t i = 0; i < s.size();) {
        const auto c = static_cast<uint8_t>(s[i]);
        uint32_t cp = 0xFFFD;
        size_t n = 1;
        if (c < 0x80) cp = c;
        else if ((c >> 5) == 6 && i + 1 < s.size()) cp = (c & 0x1Fu) << 6 | (uint8_t(s[i + 1]) & 0x3Fu), n = 2;
        else if ((c >> 4) == 14 && i + 2 < s.size())
            cp = (c & 0x0Fu) << 12 | (uint8_t(s[i + 1]) & 0x3Fu) << 6 | (uint8_t(s[i + 2]) & 0x3Fu), n = 3;
        else if ((c >> 3) == 30 && i + 3 < s.size())
            cp = (c & 0x07u) << 18 | (uint8_t(s[i + 1]) & 0x3Fu) << 12 | (uint8_t(s[i + 2]) & 0x3Fu) << 6 | (uint8_t(s[i + 3]) & 0x3Fu),
            n = 4;
        i += n;
        if (cp >= 0x10000) {
            cp -= 0x10000;
            u.push_back(uint16_t(0xD800 | (cp >> 10)));
            u.push_back(uint16_t(0xDC00 | (cp & 0x3FF)));
        } else {
            u.push_back(uint16_t(cp));
        }
    }
    u.push_back(0);
    return u;
}

/* ---- estado ---------------------------------------------------------------------------------------- */
struct Shared {
    std::mutex mu;
    ScManualSdl3Config cfg;
    std::vector<uint16_t> w_appdata, w_temp, w_locale;
    std::atomic<uint64_t> webview_calls{0};
    bool logged_webkit = false, logged_alert = false, logged_movie = false;
};
Shared &G() {
    static Shared s;
    return s;
}

void ensure_dir(const std::string &d) {
    std::string cur;
    for (size_t i = 0; i <= d.size(); ++i) {
        if ((i == d.size() || d[i] == '/') && !cur.empty()) ::mkdir(cur.c_str(), 0755);
        if (i < d.size()) cur.push_back(d[i]);
    }
}

std::string with_slash(std::string s) {
    if (s.empty() || s.back() != '/') s.push_back('/');
    return s;
}

void refresh_strings_locked(Shared &g) {
    if (g.cfg.app_data_dir.empty()) {
        char cwd[1024];
        g.cfg.app_data_dir = std::string(::getcwd(cwd, sizeof cwd) ? cwd : ".") + "/sc_appdata/";
    }
    if (g.cfg.temp_dir.empty()) g.cfg.temp_dir = "/tmp/sc_simcity/";
    g.cfg.app_data_dir = with_slash(g.cfg.app_data_dir);
    g.cfg.temp_dir = with_slash(g.cfg.temp_dir);
    g.w_appdata = utf16(g.cfg.app_data_dir);
    g.w_temp = utf16(g.cfg.temp_dir);
    g.w_locale = utf16(g.cfg.locale);
}

void log_once(bool &flag, const char *fmt, const char *a = "", const char *b = "") {
    if (flag) return;
    flag = true;
    std::fprintf(stderr, "sc: manual sdl3: ");
    std::fprintf(stderr, fmt, a, b);
    std::fputc('\n', stderr);
}

/* strncpy com terminador (n = capacidade). */
void copy_cstr(uint64_t dst, size_t n, const std::string &s) {
    if (!dst || !n) return;
    const size_t c = std::min(s.size(), n - 1);
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(dst)), s.data(), c);
    st<char>(dst + c, 0);
}

/* Estado da cidade lido do jogo (ver read_city_state). */
constexpr uint64_t kGameUI = 0x1009ae180;
struct CityState {
    uint64_t active_city = 0;
    uint32_t ui_loading = 0;
    uint8_t ui_finalized = 0;
    bool operator!=(const CityState &o) const {
        return (active_city != 0) != (o.active_city != 0) || ui_loading != o.ui_loading || ui_finalized != o.ui_finalized;
    }
};

/* ---- Canvas: estado comum (real e headless) ------------------------------------------------------ */
struct CanvasState {
    uint64_t canvas = 0;   /* EA::App::Canvas* guest (sCanvas) */
    bool quit = false;     /* Canvas::Quit / janela fechada / limite de automação */
    bool quit_sent = false;
    bool shutting_down = false;
    bool active = true, visible = true, minimized = false, fullscreen = false;
    bool want_high_dpi = false;
    bool vsync = false;
    int pw = 0, ph = 0;     /* tamanho do framebuffer em pixels */
    bool resize_pending = true;
    uint64_t ticks = 0, render_events = 0, input_events = 0, canvas_events = 0, sdl_events = 0, ui_captured = 0;
    uint64_t game_swaps = 0, own_swaps = 0, overlay_frames = 0;
    std::chrono::steady_clock::time_point t_first{}, t_last{};
    bool have_first = false;
    double frame_ms_max = 0.0;
    uint64_t draw_base = 0, draw_last_total = 0, draw_last_frame = 0, draw_max_frame = 0, frames_with_draws = 0;
    uint64_t gl_errors = 0;
    uint32_t last_gl_error = 0;
    std::string quit_reason;
    int city_requests = 0;
    std::string city_status;
    bool city_auto_done = false;
    uint64_t cursor_next = 1;
    int32_t frame_cap_ms = -2; /* AppProperties 0x2c visto no último Tick (-2 = ainda não lido) */
    uint32_t frame_cap_changes = 0;
    uint64_t tick_calls = 0;
    CityState city{};
    bool city_ready = false;          /* ActiveCity != 0 e cGameUI::IsLoadingFinalized (fim da carga da região/cidade) */
    uint64_t city_ready_frame = 0;
};
CanvasState &C() {
    static CanvasState s;
    return s;
}

void write_rect(uint64_t at, int l, int t, int r, int b) {
    st<int32_t>(at + 0, l);
    st<int32_t>(at + 4, t);
    st<int32_t>(at + 8, r);
    st<int32_t>(at + 12, b);
}

/* SendCanvasEvent(canvas, {id, canvas, data}). */
void send_canvas_event(CpuCtx *ctx, uint32_t id, uint64_t data = 0) {
    CanvasState &c = C();
    if (!c.canvas) return;
    GuestScope g(ctx);
    const uint64_t ev = g.alloc(0x18);
    st<uint32_t>(ev, id);
    st<uint64_t>(ev + 8, c.canvas);
    st<uint64_t>(ev + 0x10, data);
    g.call(img(ctx, kSendCanvasEvent), c.canvas, ev);
    ++c.canvas_events;
}

/* CanvasEvent 0x1ee1003 com CanvasMoveEvent{flags, RectT(0,0,w,h)}. */
void send_move_event(CpuCtx *ctx, uint32_t flags, int w, int h) {
    CanvasState &c = C();
    if (!c.canvas) return;
    write_rect(c.canvas + 0x10, 0, 0, w, h);
    GuestScope g(ctx);
    const uint64_t mv = g.alloc(0x14);
    st<uint32_t>(mv, flags);
    write_rect(mv + 4, 0, 0, w, h);
    const uint64_t ev = g.alloc(0x18);
    st<uint32_t>(ev, kEvMove);
    st<uint64_t>(ev + 8, c.canvas);
    st<uint64_t>(ev + 0x10, mv);
    g.call(img(ctx, kSendCanvasEvent), c.canvas, ev);
    ++c.canvas_events;
}

/* CanvasEvent 0x1ee1020 {id; canvas; float dt @+0x10}. */
void send_update_event(CpuCtx *ctx, float dt) {
    CanvasState &c = C();
    if (!c.canvas) return;
    GuestScope g(ctx);
    const uint64_t ev = g.alloc(0x18);
    st<uint32_t>(ev, kEvUpdate);
    st<uint64_t>(ev + 8, c.canvas);
    st<float>(ev + 0x10, dt);
    g.call(img(ctx, kSendCanvasEvent), c.canvas, ev);
    ++c.canvas_events;
}

void request_quit(CpuCtx *ctx, const char *why) {
    CanvasState &c = C();
    if (!c.quit) {
        c.quit = true;
        c.quit_reason = why;
        if (G().cfg.verbose) std::fprintf(stderr, "sc: canvas: saída pedida (%s)\n", why);
    }
    if (!c.quit_sent && ctx) {
        c.quit_sent = true;
        send_canvas_event(ctx, kEvQuit); /* cSimCityApp posta 0x153c326 (pedido de saída do app) */
    }
}

/* ---- carga de cidade offline (o mesmo caminho da UI HTML offline, sem JS) ---------------------------
 * Os .egb de SimCityData/Cities são templates de box: city_<n>_<instance>_<type>_<group>.egb é a
 * ResourceMan::Key do box (GB::cLocalSaveManager::CreateFilesForGame formata L"%s/Cities/city_%d_%u_%u_%u.egb"
 * com GetBoxKeyFromBoxUID). Fluxo:
 *   1. GB::LocalTemplateManager()->GetTemplateIds(ids); para cada id: cLocalGameTemplate::Init(id) +
 *      GetBoxData(n, keys, uids) → template e box UID cuja Key bate com o arquivo; GetMetaData()["key"]
 *      → id do template (o int de cLocalTemplateManager::GetTemplate/CreateGame).
 *   2. LocalSaveManager()->CreateGame(tid, nome, false, &gameId) (vt+0x120): os boxes recebem ids
 *      sequenciais do contador this+0x64, na ordem de GetBoxUIDs → boxId = contador_antes + índice.
 *   0. SC::cNetUIManager::SetOfflineGameState(1) (AppProperties 0x10638016, exigida por RegionLoadUpdate).
 *   3. ClaimBox(gameId, boxId, nome) (vt+0xb0) e SC::GameAppMode(SP::App())->vt+0xb0
 *      RequestLoadRegionGameOffline(boxId) — o que `loadgame/<boxId>` faz no modo offline.
 * O box de UID 0 (instância 1949944732, presente em todo template) é o da REGIÃO: CreateGameMetaData o
 * omite de "boxes" e ClaimBox falharia; pedido esse arquivo, reivindica-se o 1º box de cidade da região.
 * Requer os scripts GlassBox em <AppData>/EcoGame/ (sc_simcity os semeia) e grava o jogo em
 * $HOME/Documents/SimCityMedia/Games/ (sc_simcity aponta HOME para --user-data-dir). */
constexpr uint64_t kGameAppMode = 0x100ca97f0, kLocalSaveManager = 0x10098b0f0, kLocalTemplateManager = 0x100989a60;
constexpr uint64_t kVecUintCtor = 0x100010320, kVecUintDtor = 0x10000e450, kGetTemplateIds = 0x100988de0;
constexpr uint64_t kTmplCtor = 0x100988e10, kTmplDtor = 0x100988f70, kTmplInit = 0x100988e20, kTmplGetBoxData = 0x1009894d0,
                   kTmplGetBoxUIDs = 0x1009895b0, kTmplGetMetaData = 0x100988eb0;
constexpr uint64_t kJsonCtor = 0x1004e4310, kJsonDtor = 0x1004e4320, kJsonIndex = 0x1004e5af0, kJsonAsInt = 0x1004e5030,
                   kStrKey = 0x100e737c4 /* "key" */;
constexpr uint64_t kAllocatorCtor = 0x100003170, kStringCtor = 0x10004a130, kStringDtor = 0x100005b30;
/* SC::NetUIManager() / cNetUIManager::SetOfflineGameState(int): 1 → AppProperties 0x10638016 = true, que
 * cGameAppMode::RegionLoadUpdate exige para consumir o pedido offline (+0x254). */
constexpr uint64_t kNetUIManager = 0x100daad30, kSetOfflineGameState = 0x100dab190;

bool parse_box_key(const std::string &path, uint32_t key[3]) {
    const size_t slash = path.find_last_of('/');
    const std::string f = slash == std::string::npos ? path : path.substr(slash + 1);
    unsigned long long n = 0, a = 0, b = 0, c = 0;
    char tail[8] = {0};
    if (std::sscanf(f.c_str(), "city_%llu_%llu_%llu_%llu.%7s", &n, &a, &b, &c, tail) != 5 || std::strcmp(tail, "egb") != 0) return false;
    key[0] = uint32_t(a);
    key[1] = uint32_t(b);
    key[2] = uint32_t(c);
    return true;
}

/* Devolve o boxId pedido (> 0) ou 0 com o motivo em `why`. */
uint32_t load_city_offline(CpuCtx *ctx, const std::string &path, std::string *why) {
    uint32_t want[3];
    if (!parse_box_key(path, want)) {
        *why = "não é um template de box (esperado Cities/city_<n>_<instance>_<type>_<group>.egb)";
        return 0;
    }
    GuestScope g(ctx);
    const uint64_t app = g.call(img(ctx, kSpApp));
    const uint64_t gam = app ? g.call(img(ctx, kGameAppMode), app) : 0;
    const uint64_t lsm = g.call(img(ctx, kLocalSaveManager));
    const uint64_t ltm = g.call(img(ctx, kLocalTemplateManager));
    if (!gam || !lsm || !ltm) {
        *why = "cGameAppMode/LocalSaveManager/LocalTemplateManager ainda nulos";
        return 0;
    }
    /* 0. modo offline (o que "jogar offline" da UI faz) */
    const uint64_t netui = g.call(img(ctx, kNetUIManager));
    g.call(img(ctx, kSetOfflineGameState), netui, 1);
    /* 1. template + box */
    const uint64_t ids = g.alloc(0x80);
    g.call(img(ctx, kVecUintCtor), ids);
    if (g.call(img(ctx, kGetTemplateIds), ltm, ids) & 0xFFFFFFFF) {
        *why = "GetTemplateIds falhou";
        return 0;
    }
    const uint64_t ids_begin = ld<uint64_t>(ids), ids_end = ld<uint64_t>(ids + 8);
    const uint64_t tmpl = g.alloc(0x100), outn = g.alloc(16), outkeys = g.alloc(16), outuids = g.alloc(16), json = g.alloc(0x80);
    int32_t template_key = -1, box_uid = 0;
    const size_t ntemplates = size_t((ids_end - ids_begin) / 4);
    for (size_t i = 0; i < ntemplates && template_key < 0; ++i) {
        const uint32_t tid = ld<uint32_t>(ids_begin + 4 * i);
        g.call(img(ctx, kTmplCtor), tmpl);
        if ((g.call(img(ctx, kTmplInit), tmpl, tid) & 0xFFFFFFFF) == 0 &&
            (g.call(img(ctx, kTmplGetBoxData), tmpl, outn, outkeys, outuids) & 0xFF) == 0) {
            const int32_t n = ld<int32_t>(outn);
            const uint64_t keys = ld<uint64_t>(outkeys), uids = ld<uint64_t>(outuids);
            for (int32_t k = 0; k < n; ++k) {
                if (ld<uint32_t>(keys + 12 * uint64_t(k)) == want[0] && ld<uint32_t>(keys + 12 * uint64_t(k) + 4) == want[1] &&
                    ld<uint32_t>(keys + 12 * uint64_t(k) + 8) == want[2]) {
                    box_uid = ld<int32_t>(uids + 4 * uint64_t(k));
                    g.call(img(ctx, kJsonCtor), json, 0);
                    if ((g.call(img(ctx, kTmplGetMetaData), tmpl, json) & 0xFFFFFFFF) == 0) {
                        const uint64_t v = g.call(img(ctx, kJsonIndex), json, img(ctx, kStrKey));
                        if (v) template_key = int32_t(g.call(img(ctx, kJsonAsInt), v));
                    }
                    g.call(img(ctx, kJsonDtor), json);
                    break;
                }
            }
        }
        if (template_key < 0) g.call(img(ctx, kTmplDtor), tmpl);
    }
    if (template_key < 0) {
        g.call(img(ctx, kVecUintDtor), ids);
        char b[160];
        std::snprintf(b, sizeof b, "box %u_%u_%u não encontrado em %zu templates", want[0], want[1], want[2], ntemplates);
        *why = b;
        return 0;
    }
    /* índice do box na ordem de GetBoxUIDs (a de CreateGame). O UID 0 é o box da REGIÃO (instância 1949944732,
     * presente em todo template): CreateGameMetaData não o põe em "boxes" (pula UID 0), logo não é reivindicável.
     * Pedido o arquivo da região, carrega-se a região reivindicando o seu primeiro box de cidade (UID != 0). */
    int32_t box_index = -1;
    const bool region_box = box_uid == 0;
    if ((g.call(img(ctx, kTmplGetBoxUIDs), tmpl, outn, outuids) & 0xFFFFFFFF) == 0) {
        const int32_t n = ld<int32_t>(outn);
        const uint64_t uids = ld<uint64_t>(outuids);
        for (int32_t k = 0; k < n && box_index < 0; ++k) {
            const int32_t u = ld<int32_t>(uids + 4 * uint64_t(k));
            if (region_box ? u != 0 : u == box_uid) {
                box_index = k;
                box_uid = u;
            }
        }
    }
    g.call(img(ctx, kTmplDtor), tmpl);
    g.call(img(ctx, kVecUintDtor), ids);
    if (box_index < 0) {
        *why = "box UID fora de GetBoxUIDs";
        return 0;
    }
    /* 2. CreateGame */
    const uint64_t alloc = g.alloc(0x20), name = g.alloc(0x40), out_game = g.alloc(16);
    const char *kName = "sc-runtime";
    const uint64_t gname = g.alloc(16);
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(gname)), kName, std::strlen(kName) + 1);
    g.call(img(ctx, kAllocatorCtor), alloc, 0);
    g.call(img(ctx, kStringCtor), name, gname, alloc);
    st<int32_t>(out_game, -1);
    const uint32_t box_base = ld<uint32_t>(lsm + 0x64);
    const uint64_t vt = ld<uint64_t>(lsm);
    const uint32_t rc_create = uint32_t(g.call(ld<uint64_t>(vt + 0x120), lsm, uint32_t(template_key), name, 0, out_game));
    const int32_t game_id = ld<int32_t>(out_game);
    if (rc_create != 0 || game_id < 0) {
        g.call(img(ctx, kStringDtor), name);
        char b[160];
        std::snprintf(b, sizeof b, "CreateGame(template %d) falhou (rc %u)", template_key, rc_create);
        *why = b;
        return 0;
    }
    const uint32_t box_id = box_base + uint32_t(box_index);
    /* 3. ClaimBox + RequestLoadRegionGameOffline */
    const uint32_t rc_claim = uint32_t(g.call(ld<uint64_t>(vt + 0xb0), lsm, uint32_t(game_id), box_id, name));
    g.call(img(ctx, kStringDtor), name);
    const bool req = (g.call(ld<uint64_t>(ld<uint64_t>(gam) + 0xb0), gam, box_id) & 0xFF) != 0;
    char b[256];
    std::snprintf(b, sizeof b, "template %d, %sbox UID %d (índice %d) → jogo %d, box %u, ClaimBox rc %u, RequestLoadRegionGameOffline %s",
                  template_key, region_box ? "região → 1º " : "", box_uid, box_index, game_id, box_id, rc_claim,
                  req ? "aceito" : "recusado");
    *why = b;
    return req ? box_id : 0;
}

/* Estado da cidade lido do jogo (sem efeitos colaterais): SC::cGameAppMode::ActiveCity() 0x1009c8df0 =
 * AutoRefCount<GB::cIEcoGame> em +0x268 (não nulo depois que a cidade ativa foi criada pela carga) e
 * SC::GameUI() 0x1009ae180 → cGameUI::IsLoading() 0x100c3cbd0 (+0xd4 != 0) / IsLoadingFinalized() (+0xd8). */
CityState read_city_state(CpuCtx *ctx) {
    CityState r;
    GuestScope g(ctx);
    const uint64_t app = g.call(img(ctx, kSpApp));
    const uint64_t gam = app ? g.call(img(ctx, kGameAppMode), app) : 0;
    if (gam) r.active_city = ld<uint64_t>(gam + 0x268);
    const uint64_t ui = g.call(img(ctx, kGameUI));
    if (ui) {
        r.ui_loading = ld<uint32_t>(ui + 0xd4);
        r.ui_finalized = ld<uint8_t>(ui + 0xd8);
    }
    return r;
}

void city_load_step(CpuCtx *ctx, const std::string &path) {
    CanvasState &c = C();
    ++c.city_requests;
    std::string why;
    const uint32_t box = load_city_offline(ctx, path, &why);
    c.city_status = (box ? "pedido: " : "falhou: ") + why;
    std::fprintf(stderr, "sc: cidade %s: %s\n", path.c_str(), c.city_status.c_str());
}

/* Contadores GL por frame (sem SDL3: sempre 0). */
void account_frame(double frame_ms);

} // namespace

/* =================================================================================================== */
/* Implementação de janela: SDL3 + OpenGL real + Dear ImGui                                             */
/* =================================================================================================== */
#if defined(SC_HAVE_SDL3)
namespace {

struct Window {
    ScGlWindow win;
    SDL_Window *sdl = nullptr;
    std::unique_ptr<ScUiOverlay> overlay;
    ScUiState ui;
    ScUiActions actions;
    bool actions_pending = false;
    ScUiFpsWindow fps60{60.0};
    ScUiFlythroughRecorder fly{60.0};
    std::chrono::steady_clock::time_point t_prev{};
    bool have_prev = false;
    std::string gl_version, gl_renderer, glsl_version;
    /* captura */
    bool screenshot_done = false;
    std::string screenshot_file, screenshot_overlay_file;
    uint64_t shot_nonblack = 0, shot_pixels = 0, shot_unique = 0;
    double shot_luma = 0.0;
    bool want_shot_this_frame = false;
    std::vector<std::string> pending_shots; /* screenshots do percurso a capturar no próximo pré-swap */
    std::vector<std::string> shots_done;
    uint64_t frame_gl_errors = 0;        /* glGetError drenado 1x por frame no pré-swap */
    uint32_t frame_last_gl_error = 0;
    uint64_t swaps_at_tick_start = 0;
    bool in_tick = false;
    CpuCtx *tick_ctx = nullptr;
    std::vector<SDL_Cursor *> cursors;
};
Window &W() {
    static Window w;
    return w;
}

/* SDL_Scancode → tecla EA (= virtual key do Win32, kKeyCodeConversion 0x100dd97d0). */
uint32_t vk_of(SDL_Scancode sc) {
    if (sc >= SDL_SCANCODE_A && sc <= SDL_SCANCODE_Z) return 0x41 + (sc - SDL_SCANCODE_A);
    if (sc >= SDL_SCANCODE_1 && sc <= SDL_SCANCODE_9) return 0x31 + (sc - SDL_SCANCODE_1);
    if (sc == SDL_SCANCODE_0) return 0x30;
    if (sc >= SDL_SCANCODE_F1 && sc <= SDL_SCANCODE_F12) return 0x70 + (sc - SDL_SCANCODE_F1);
    if (sc >= SDL_SCANCODE_F13 && sc <= SDL_SCANCODE_F19) return 0x7C + (sc - SDL_SCANCODE_F13);
    if (sc >= SDL_SCANCODE_KP_1 && sc <= SDL_SCANCODE_KP_9) return 0x61 + (sc - SDL_SCANCODE_KP_1);
    switch (sc) {
    case SDL_SCANCODE_RETURN: return 0x0D;
    case SDL_SCANCODE_ESCAPE: return 0x1B;
    case SDL_SCANCODE_BACKSPACE: return 0x08;
    case SDL_SCANCODE_TAB: return 0x09;
    case SDL_SCANCODE_SPACE: return 0x20;
    case SDL_SCANCODE_MINUS: return 0xBD;
    case SDL_SCANCODE_EQUALS: return 0xBB;
    case SDL_SCANCODE_LEFTBRACKET: return 0xDB;
    case SDL_SCANCODE_RIGHTBRACKET: return 0xDD;
    case SDL_SCANCODE_BACKSLASH: return 0xDC;
    case SDL_SCANCODE_SEMICOLON: return 0xBA;
    case SDL_SCANCODE_APOSTROPHE: return 0xDE;
    case SDL_SCANCODE_GRAVE: return 0xC0;
    case SDL_SCANCODE_COMMA: return 0xBC;
    case SDL_SCANCODE_PERIOD: return 0xBE;
    case SDL_SCANCODE_SLASH: return 0xBF;
    case SDL_SCANCODE_CAPSLOCK: return 0x14;
    case SDL_SCANCODE_HOME: return 0x24;
    case SDL_SCANCODE_END: return 0x23;
    case SDL_SCANCODE_PAGEUP: return 0x21;
    case SDL_SCANCODE_PAGEDOWN: return 0x22;
    case SDL_SCANCODE_DELETE: return 0x2E;
    case SDL_SCANCODE_INSERT: return 0x2D;
    case SDL_SCANCODE_HELP: return 0x2F;
    case SDL_SCANCODE_RIGHT: return 0x27;
    case SDL_SCANCODE_LEFT: return 0x25;
    case SDL_SCANCODE_DOWN: return 0x28;
    case SDL_SCANCODE_UP: return 0x26;
    case SDL_SCANCODE_KP_0: return 0x60;
    case SDL_SCANCODE_KP_PERIOD: return 0x6E;
    case SDL_SCANCODE_KP_MULTIPLY: return 0x6A;
    case SDL_SCANCODE_KP_PLUS: return 0x6B;
    case SDL_SCANCODE_KP_MINUS: return 0x6D;
    case SDL_SCANCODE_KP_DIVIDE: return 0x6F;
    case SDL_SCANCODE_KP_ENTER: return 0x0E;
    case SDL_SCANCODE_KP_EQUALS: return 0x92;
    case SDL_SCANCODE_NUMLOCKCLEAR: return 0x0C;
    case SDL_SCANCODE_LSHIFT:
    case SDL_SCANCODE_RSHIFT: return 0x10;
    case SDL_SCANCODE_LCTRL:
    case SDL_SCANCODE_RCTRL: return 0x11;
    case SDL_SCANCODE_LALT:
    case SDL_SCANCODE_RALT: return 0x12;
    case SDL_SCANCODE_LGUI: return 0x5B;
    case SDL_SCANCODE_RGUI: return 0x5C;
    case SDL_SCANCODE_MUTE: return 0xAD;
    case SDL_SCANCODE_VOLUMEDOWN: return 0xAE;
    case SDL_SCANCODE_VOLUMEUP: return 0xAF;
    default: return 0;
    }
}

uint8_t ea_mods(SDL_Keymod m) {
    uint8_t r = 0;
    if (m & SDL_KMOD_SHIFT) r |= 0x01;
    if (m & SDL_KMOD_CTRL) r |= 0x02;
    if (m & SDL_KMOD_ALT) r |= 0x04;
    if (m & SDL_KMOD_GUI) r |= 0x10;
    if (m & SDL_KMOD_CAPS) r |= 0x20;
    return r;
}

float pixel_density() {
    Window &w = W();
    if (!w.sdl) return 1.0f;
    const float d = SDL_GetWindowPixelDensity(w.sdl);
    return d > 0.0f ? d : 1.0f;
}

/* EA::Input::Event (0x28 B) na pilha guest → SendInputEvent. */
void send_input(CpuCtx *ctx, const uint8_t (&ev)[0x28]) {
    CanvasState &c = C();
    if (!c.canvas) return;
    GuestScope g(ctx);
    const uint64_t p = g.alloc(0x28);
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(p)), ev, 0x28);
    g.call(img(ctx, kSendInputEvent), p);
    ++c.input_events;
}

template <class T>
void put(uint8_t (&ev)[0x28], size_t off, T v) {
    std::memcpy(ev + off, &v, sizeof v);
}

void base_event(uint8_t (&ev)[0x28], uint32_t device, int64_t id, uint32_t type) {
    std::memset(ev, 0, sizeof ev);
    put<uint32_t>(ev, 0x00, device);
    put<int64_t>(ev, 0x08, id);
    put<uint32_t>(ev, 0x10, type);
}

float g_wheel_acc = 0.0f;

void translate_event(CpuCtx *ctx, const SDL_Event &e) {
    CanvasState &c = C();
    const float dens = c.want_high_dpi ? pixel_density() : 1.0f;
    uint8_t ev[0x28];
    switch (e.type) {
    case SDL_EVENT_MOUSE_BUTTON_DOWN:
    case SDL_EVENT_MOUSE_BUTTON_UP: {
        uint32_t b = e.button.button == SDL_BUTTON_LEFT ? 0 : e.button.button == SDL_BUTTON_MIDDLE ? 1 : 2;
        const uint8_t mods = ea_mods(SDL_GetModState());
        if (b == 0 && (mods & 0x02)) b = 2; /* ctrl+clique → direito (MakeMouseButtonEvent) */
        base_event(ev, 2, -1, 5);
        put<uint32_t>(ev, 0x14, 1000 + b);
        put<uint8_t>(ev, 0x18, e.type == SDL_EVENT_MOUSE_BUTTON_DOWN ? 1 : 0);
        put<int32_t>(ev, 0x1c, int32_t(e.button.x * dens));
        put<int32_t>(ev, 0x20, int32_t(e.button.y * dens));
        put<uint8_t>(ev, 0x24, mods);
        send_input(ctx, ev);
        break;
    }
    case SDL_EVENT_MOUSE_MOTION:
        base_event(ev, 2, -1, 7);
        put<int32_t>(ev, 0x14, int32_t(e.motion.x * dens));
        put<int32_t>(ev, 0x18, int32_t(e.motion.y * dens));
        put<int32_t>(ev, 0x1c, int32_t(e.motion.xrel * dens));
        put<int32_t>(ev, 0x20, int32_t(-e.motion.yrel * dens)); /* MakeMouseMoveEvent grava −dy */
        put<uint8_t>(ev, 0x24, ea_mods(SDL_GetModState()));
        send_input(ctx, ev);
        break;
    case SDL_EVENT_MOUSE_WHEEL: {
        /* MakeMouseWheelEvent 0x100235160: acumula deltaY×120 (não preciso), envia a parte inteira,
         * +0x18 = inteiro/40. */
        float dy = e.wheel.y;
        if (e.wheel.direction == SDL_MOUSEWHEEL_FLIPPED) dy = -dy;
        g_wheel_acc += dy * 120.0f;
        const int whole = int(std::fabs(g_wheel_acc));
        if (whole <= 0) break;
        const int d = g_wheel_acc >= 0 ? whole : -whole;
        g_wheel_acc -= float(d);
        base_event(ev, 2, -1, 6);
        put<int32_t>(ev, 0x14, d);
        put<float>(ev, 0x18, float(d / 40));
        put<int32_t>(ev, 0x1c, int32_t(e.wheel.mouse_x * dens));
        put<int32_t>(ev, 0x20, int32_t(e.wheel.mouse_y * dens));
        put<uint8_t>(ev, 0x24, ea_mods(SDL_GetModState()));
        send_input(ctx, ev);
        break;
    }
    case SDL_EVENT_KEY_DOWN:
    case SDL_EVENT_KEY_UP: {
        const uint32_t vk = vk_of(e.key.scancode);
        if (!vk) break;
        base_event(ev, 4, -1, 1);
        put<uint32_t>(ev, 0x14, vk);
        put<uint8_t>(ev, 0x18, ea_mods(e.key.mod));
        put<uint8_t>(ev, 0x19, e.type == SDL_EVENT_KEY_DOWN ? 1 : 0);
        put<uint16_t>(ev, 0x1a, e.key.repeat ? 1 : 0);
        send_input(ctx, ev);
        break;
    }
    case SDL_EVENT_TEXT_INPUT: {
        const std::vector<uint16_t> u = utf16(e.text.text ? e.text.text : "");
        for (size_t i = 0; i + 1 < u.size(); ++i) {
            base_event(ev, 4, 0, 2);
            put<uint16_t>(ev, 0x14, u[i]);
            send_input(ctx, ev);
        }
        break;
    }
    case SDL_EVENT_WINDOW_PIXEL_SIZE_CHANGED:
        c.pw = e.window.data1;
        c.ph = e.window.data2;
        if (c.canvas) write_rect(c.canvas + 0x10, 0, 0, c.pw, c.ph);
        if (!c.fullscreen) c.resize_pending = true;
        break;
    case SDL_EVENT_WINDOW_ENTER_FULLSCREEN:
        c.fullscreen = true;
        c.resize_pending = false;
        break;
    case SDL_EVENT_WINDOW_LEAVE_FULLSCREEN:
        c.fullscreen = false;
        break;
    case SDL_EVENT_WINDOW_FOCUS_GAINED:
        c.active = true;
        send_canvas_event(ctx, kEvActivate);
        break;
    case SDL_EVENT_WINDOW_FOCUS_LOST:
        c.active = false;
        send_canvas_event(ctx, kEvDeactivate);
        break;
    case SDL_EVENT_WINDOW_MINIMIZED:
        c.minimized = true;
        send_canvas_event(ctx, kEvMinimized);
        break;
    case SDL_EVENT_WINDOW_RESTORED:
    case SDL_EVENT_WINDOW_MAXIMIZED: c.minimized = false; break;
    case SDL_EVENT_WINDOW_SHOWN: c.visible = true; break;
    case SDL_EVENT_WINDOW_HIDDEN:
        if (G().cfg.verbose) std::fprintf(stderr, "sc: canvas: SDL_EVENT_WINDOW_HIDDEN (frame %" PRIu64 ")\n", c.ticks);
        c.visible = false;
        break;
    case SDL_EVENT_WINDOW_CLOSE_REQUESTED:
    case SDL_EVENT_QUIT: request_quit(ctx, "janela fechada"); break;
    default: break;
    }
}

/* ---- captura do back buffer (frame do jogo, antes do overlay) ------------------------------------- */
bool capture_ppm(const std::string &path, bool stats) {
    CanvasState &c = C();
    Window &w = W();
    const int pw = c.pw, ph = c.ph;
    if (pw <= 0 || ph <= 0) return false;
    GLint prev_read_fb = 0, prev_pack_buf = 0, prev_pack_align = 0, prev_read_buf = 0;
    glGetIntegerv(GL_READ_FRAMEBUFFER_BINDING, &prev_read_fb);
    glGetIntegerv(GL_PIXEL_PACK_BUFFER_BINDING, &prev_pack_buf);
    glGetIntegerv(GL_PACK_ALIGNMENT, &prev_pack_align);
    glBindFramebuffer(GL_READ_FRAMEBUFFER, 0);
    glGetIntegerv(GL_READ_BUFFER, &prev_read_buf);
    glBindBuffer(GL_PIXEL_PACK_BUFFER, 0);
    glPixelStorei(GL_PACK_ALIGNMENT, 1);
    glReadBuffer(GL_BACK);
    std::vector<uint8_t> px(size_t(pw) * size_t(ph) * 3);
    glReadPixels(0, 0, pw, ph, GL_RGB, GL_UNSIGNED_BYTE, px.data());
    glReadBuffer(GLenum(prev_read_buf));
    glPixelStorei(GL_PACK_ALIGNMENT, prev_pack_align);
    glBindBuffer(GL_PIXEL_PACK_BUFFER, GLuint(prev_pack_buf));
    glBindFramebuffer(GL_READ_FRAMEBUFFER, GLuint(prev_read_fb));
    FILE *f = std::fopen(path.c_str(), "wb");
    if (!f) return false;
    std::fprintf(f, "P6\n%d %d\n255\n", pw, ph);
    for (int y = ph - 1; y >= 0; --y) std::fwrite(px.data() + size_t(y) * size_t(pw) * 3, 1, size_t(pw) * 3, f);
    std::fclose(f);
    if (stats) {
        uint64_t nonblack = 0;
        double luma = 0;
        std::vector<uint32_t> colors;
        colors.reserve(size_t(pw) * size_t(ph) / 16 + 1);
        for (size_t i = 0; i < px.size(); i += 3) {
            const uint8_t r = px[i], gg = px[i + 1], b = px[i + 2];
            if (r > 8 || gg > 8 || b > 8) ++nonblack;
            luma += 0.2126 * r + 0.7152 * gg + 0.0722 * b;
            if ((i / 3) % 16 == 0) colors.push_back(uint32_t(r) << 16 | uint32_t(gg) << 8 | b);
        }
        std::sort(colors.begin(), colors.end());
        w.shot_unique = uint64_t(std::unique(colors.begin(), colors.end()) - colors.begin());
        w.shot_nonblack = nonblack;
        w.shot_pixels = uint64_t(pw) * uint64_t(ph);
        w.shot_luma = luma / double(w.shot_pixels);
    }
    return true;
}

void fill_ui_state() {
    CanvasState &c = C();
    Window &w = W();
    ScUiState &u = w.ui;
    u.fps_avg_60s = w.fps60.avg_fps();
    u.fps_min_60s = w.fps60.min_fps();
    u.fps_window_covered_s = w.fps60.covered_s();
    u.gl.draw_calls_per_frame = uint32_t(c.draw_last_frame);
    u.gl.total_draw_calls = c.draw_last_total - c.draw_base;
    w.fly.fill(u, 30.0);
    char buf[256];
    std::snprintf(buf, sizeof buf, "frame %" PRIu64 " | draw calls/frame %" PRIu64 " | GL %s", c.ticks, c.draw_last_frame,
                  w.gl_version.c_str());
    u.status_line = buf;
    if (!c.city_status.empty()) u.status_line += " | cidade: " + c.city_status;
}

/* Hook pré-swap: frame do jogo pronto no back buffer → captura (opcional) → overlay → (swap). */
void pre_swap_hook(void *) {
    CanvasState &c = C();
    Window &w = W();
    ++c.game_swaps;
    const ScManualSdl3Config &cfg = G().cfg;
    /* Erros GL do frame do jogo: 1 glGetError por frame (o flag é pegajoso até ser lido), antes do overlay.
     * Os que o próprio jogo leu já estão em ScGlStats::gl_errors. */
    for (int i = 0; i < 8; ++i) {
        const GLenum e = glGetError();
        if (e == GL_NO_ERROR) break;
        ++w.frame_gl_errors;
        w.frame_last_gl_error = e;
    }
    for (const std::string &shot : w.pending_shots) {
        if (capture_ppm(shot, false)) w.shots_done.push_back(shot);
        else std::fprintf(stderr, "sc: percurso: falha ao gravar %s\n", shot.c_str());
    }
    w.pending_shots.clear();
    if (w.want_shot_this_frame && !w.screenshot_done && !cfg.screenshot_path.empty()) {
        w.screenshot_done = capture_ppm(cfg.screenshot_path, true);
        if (w.screenshot_done) w.screenshot_file = cfg.screenshot_path;
    }
    if (w.overlay && w.overlay->initialized()) {
        fill_ui_state();
        w.overlay->begin_frame();
        ScUiActions act;
        w.overlay->draw(w.ui, &act);
        w.overlay->end_frame_and_render();
        ++c.overlay_frames;
        if (act.any()) {
            w.actions = act;
            w.actions_pending = true;
        }
        if (w.want_shot_this_frame && w.screenshot_done && w.screenshot_overlay_file.empty()) {
            std::string p = cfg.screenshot_path;
            const size_t dot = p.rfind('.');
            p = (dot == std::string::npos ? p : p.substr(0, dot)) + "_overlay.ppm";
            if (capture_ppm(p, false)) w.screenshot_overlay_file = p;
        }
    }
}

void apply_actions(CpuCtx *ctx);

/* ---- percurso gravado de câmera ----------------------------------------------------------------------
 * Roteiro determinístico em função do progresso p ∈ [0, 1) (escala com --flythrough-seconds). Cada
 * segmento segura teclas de câmera (EA::Input key down/up com a VK do Win32 — os mesmos eventos do teclado
 * real, via SendInputEvent), gira a roda do mouse (notches/s; + = aproximar) e/ou arrasta com um botão
 * (px/s). A vista inicial da cidade já é o afastamento máximo (roda para trás não muda nada ali). Mapeamento
 * medido no jogo (out/phase4/flythrough_analysis.md §3, diferença entre screenshots de
 * cada segmento): W/A/S/D e setas deslocam, Q/E giram, Z/X e a roda aproximam/afastam, arrasto com o botão
 * direito orbita (horizontal) e inclina (vertical); R/F não fazem nada. O controlador WASD bloqueia a
 * órbita do mouse enquanto o deslocamento por teclado ainda tem inércia: arrastos vêm depois de um
 * segmento parado. */
struct FlySeg {
    double p0, p1;
    const char *keys;   /* letras/setas: "W", "AD", "<" (←), ">" (→), "^" (↑), "v" (↓) */
    double wheel_per_s; /* notches/s (1 notch = 120 unidades EA) */
    double drag_dx_per_s, drag_dy_per_s;
    const char *what;
    char button = 'R'; /* botão do arrasto: 'L', 'M' ou 'R' */
};
constexpr FlySeg kFlyScript[] = {
    {0.000, 0.100, "", 1.5, 0, 0, "aproxima (roda) — borda da cidade e montanhas"},
    {0.100, 0.220, "W", 0, 0, 0, "avança (W) sobre o terreno"},
    {0.220, 0.320, "E", 0, 0, 0, "gira (E)"},
    {0.320, 0.340, "", 0, 0, 0, "pausa (inércia do WASD)"},
    {0.340, 0.440, "", 0, 150, 0, "orbita (arrasto com botão direito →)"},
    {0.440, 0.540, "D", 1.0, 0, 0, "desloca à direita (D) + aproxima"},
    {0.540, 0.640, "S", 0, 0, 0, "recua (S)"},
    {0.640, 0.660, "", 0, 0, 0, "pausa (inércia do WASD)"},
    {0.660, 0.740, "", 0, 0, 80, "inclina (arrasto com botão direito ↓)"},
    {0.740, 0.840, "Q", 0, 0, 0, "gira (Q)"},
    {0.840, 0.920, "A<", 0, 0, 0, "desloca à esquerda (A + ←)"},
    {0.920, 1.001, "", -3.0, 0, 0, "afasta (roda) — visão geral"},
};

/* SC_FLY_SCRIPT (diagnóstico, para validar o mapeamento de controles): segmentos iguais separados por ';',
 * cada um "teclas,roda/s,dx/s,dy/s,botão" (ex.: "W,0,0,0,R;,0,150,0,M"). Vazio = roteiro padrão. */
struct FlyScript {
    std::vector<FlySeg> segs;
    std::vector<std::string> keys_store;
};
const std::vector<FlySeg> &fly_script() {
    static FlyScript sc = [] {
        FlyScript r;
        const char *env = std::getenv("SC_FLY_SCRIPT");
        if (!env || !*env) {
            r.segs.assign(std::begin(kFlyScript), std::end(kFlyScript));
            return r;
        }
        std::vector<std::string> parts;
        std::string cur;
        for (const char *q = env;; ++q) {
            if (*q == ';' || !*q) {
                parts.push_back(cur);
                cur.clear();
                if (!*q) break;
            } else {
                cur.push_back(*q);
            }
        }
        r.keys_store.reserve(parts.size());
        for (size_t i = 0; i < parts.size(); ++i) {
            char keys[32] = {0}, btn = 'R';
            double wh = 0, dx = 0, dy = 0;
            const std::string &pt = parts[i];
            const size_t c1 = pt.find(',');
            std::snprintf(keys, sizeof keys, "%s", pt.substr(0, c1).c_str());
            if (c1 != std::string::npos) std::sscanf(pt.c_str() + c1 + 1, "%lf,%lf,%lf,%c", &wh, &dx, &dy, &btn);
            r.keys_store.emplace_back(keys);
            FlySeg sg{double(i) / double(parts.size()), double(i + 1) / double(parts.size()) + (i + 1 == parts.size() ? 0.001 : 0.0),
                      nullptr, wh, dx, dy, "SC_FLY_SCRIPT", btn};
            r.segs.push_back(sg);
        }
        for (size_t i = 0; i < r.segs.size(); ++i) r.segs[i].keys = r.keys_store[i].c_str();
        return r;
    }();
    return sc.segs;
}

SDL_Scancode fly_scancode(char k) {
    switch (k) {
    case '<': return SDL_SCANCODE_LEFT;
    case '>': return SDL_SCANCODE_RIGHT;
    case '^': return SDL_SCANCODE_UP;
    case 'v': return SDL_SCANCODE_DOWN;
    default: return (k >= 'A' && k <= 'Z') ? SDL_Scancode(SDL_SCANCODE_A + (k - 'A')) : SDL_SCANCODE_UNKNOWN;
    }
}

struct Fly {
    enum Phase { Off, WaitLoad, Running, Done } phase = Off;
    std::chrono::steady_clock::time_point t_request{}, t_last_slow{}, t0{};
    bool saw_load_frame = false, have_slow = false;
    double duration = 0.0;
    int seg = -1;
    std::string keys_down;     /* teclas seguradas agora */
    bool rdrag = false;
    char drag_button = 'R';
    double drag_x = 0, drag_y = 0, wheel_acc = 0.0;
    std::vector<double> frame_ms;
    std::vector<uint64_t> draws;
    uint64_t gl_err_game0 = 0, gl_err_frame0 = 0, input0 = 0, input_sent = 0;
    int next_shot = 0;         /* 0..3 → p = 0, 1/3, 2/3, 1 */
    ScFlythroughReport rep;
};
Fly &F() {
    static Fly f;
    return f;
}

std::string fly_shot_path(const char *tag) {
    const ScManualSdl3Config &cfg = G().cfg;
    if (cfg.flythrough_dir.empty()) return {};
    return with_slash(cfg.flythrough_dir) + "flythrough_" + tag + ".ppm";
}

void fly_send(CpuCtx *ctx, const SDL_Event &e) {
    translate_event(ctx, e);
    ++F().input_sent;
}
void fly_key(CpuCtx *ctx, char k, bool down) {
    SDL_Event e{};
    e.type = down ? SDL_EVENT_KEY_DOWN : SDL_EVENT_KEY_UP;
    e.key.scancode = fly_scancode(k);
    e.key.mod = SDL_KMOD_NONE;
    e.key.down = down;
    fly_send(ctx, e);
}
void fly_rbutton(CpuCtx *ctx, bool down, float x, float y) {
    SDL_Event e{};
    e.type = down ? SDL_EVENT_MOUSE_BUTTON_DOWN : SDL_EVENT_MOUSE_BUTTON_UP;
    const char b = F().drag_button;
    e.button.button = b == 'L' ? SDL_BUTTON_LEFT : b == 'M' ? SDL_BUTTON_MIDDLE : SDL_BUTTON_RIGHT;
    e.button.down = down;
    e.button.x = x;
    e.button.y = y;
    fly_send(ctx, e);
}
void fly_motion(CpuCtx *ctx, float x, float y, float dx, float dy) {
    SDL_Event e{};
    e.type = SDL_EVENT_MOUSE_MOTION;
    e.motion.x = x;
    e.motion.y = y;
    e.motion.xrel = dx;
    e.motion.yrel = dy;
    e.motion.state = !F().rdrag ? 0 : F().drag_button == 'L' ? SDL_BUTTON_LMASK : F().drag_button == 'M' ? SDL_BUTTON_MMASK : SDL_BUTTON_RMASK;
    fly_send(ctx, e);
}
void fly_wheel(CpuCtx *ctx, float notches, float x, float y) {
    SDL_Event e{};
    e.type = SDL_EVENT_MOUSE_WHEEL;
    e.wheel.y = notches;
    e.wheel.direction = SDL_MOUSEWHEEL_NORMAL;
    e.wheel.mouse_x = x;
    e.wheel.mouse_y = y;
    fly_send(ctx, e);
}

/* Solta tudo o que o roteiro segura. */
void fly_release(CpuCtx *ctx) {
    Fly &f = F();
    for (char k : f.keys_down) fly_key(ctx, k, false);
    f.keys_down.clear();
    if (f.rdrag) {
        fly_rbutton(ctx, false, float(f.drag_x), float(f.drag_y));
        f.rdrag = false;
    }
}

/* Aplica o segmento do roteiro para o progresso p (chamado 1x por frame, antes do update/render). */
void fly_drive(CpuCtx *ctx, double p, double dt) {
    Fly &f = F();
    const ScManualSdl3Config &cfg = G().cfg;
    const std::vector<FlySeg> &script = fly_script();
    int seg = -1;
    for (int i = 0; i < int(script.size()); ++i)
        if (p >= script[i].p0 && p < script[i].p1) seg = i;
    const float cx = float(cfg.width) * 0.5f, cy = float(cfg.height) * 0.5f;
    if (seg != f.seg) {
        if (f.seg >= 0 && cfg.flythrough_segment_shots) {
            char tag[32];
            std::snprintf(tag, sizeof tag, "seg%02d", f.seg);
            const std::string path = fly_shot_path(tag);
            if (!path.empty()) {
                f.rep.screenshots.push_back(path);
                W().pending_shots.push_back(path);
            }
        }
        fly_release(ctx);
        f.seg = seg;
        f.wheel_acc = 0.0;
        if (seg >= 0) {
            const FlySeg &s = script[size_t(seg)];
            if (cfg.verbose) std::fprintf(stderr, "sc: percurso: p=%.3f segmento %d: %s\n", p, seg, s.what);
            for (const char *k = s.keys; *k; ++k) {
                fly_key(ctx, *k, true);
                f.keys_down.push_back(*k);
            }
            if (s.drag_dx_per_s != 0.0 || s.drag_dy_per_s != 0.0) {
                /* começa deslocado para o arrasto inteiro caber na janela */
                const double secs = (s.p1 - s.p0) * f.duration;
                f.drag_x = std::clamp(double(cx) - s.drag_dx_per_s * secs * 0.5, 8.0, double(cfg.width) - 8.0);
                f.drag_y = std::clamp(double(cy) - s.drag_dy_per_s * secs * 0.5, 8.0, double(cfg.height) - 8.0);
                f.drag_button = s.button;
                fly_motion(ctx, float(f.drag_x), float(f.drag_y), 0, 0);
                fly_rbutton(ctx, true, float(f.drag_x), float(f.drag_y));
                f.rdrag = true;
            }
        }
    }
    if (seg < 0) return;
    const FlySeg &s = script[size_t(seg)];
    if (f.rdrag) {
        const double nx = std::clamp(f.drag_x + s.drag_dx_per_s * dt, 1.0, double(cfg.width) - 1.0);
        const double ny = std::clamp(f.drag_y + s.drag_dy_per_s * dt, 1.0, double(cfg.height) - 1.0);
        const float dx = float(std::lround(nx) - std::lround(f.drag_x)), dy = float(std::lround(ny) - std::lround(f.drag_y));
        f.drag_x = nx;
        f.drag_y = ny;
        if (dx != 0.0f || dy != 0.0f) fly_motion(ctx, float(std::lround(nx)), float(std::lround(ny)), dx, dy);
    }
    if (s.wheel_per_s != 0.0) {
        f.wheel_acc += s.wheel_per_s * dt;
        /* notches inteiros (como um mouse real): o resto fica para o próximo frame */
        const double whole = std::trunc(f.wheel_acc);
        if (whole != 0.0) {
            f.wheel_acc -= whole;
            fly_wheel(ctx, float(whole), cx, cy);
        }
    }
}

double fly_percentile(std::vector<double> v, double q) {
    if (v.empty()) return 0.0;
    std::sort(v.begin(), v.end());
    const size_t i = std::min(v.size() - 1, size_t(std::ceil(q * double(v.size()))) - (q > 0 ? 1 : 0));
    return v[i];
}

void fly_finish(CpuCtx *ctx, std::chrono::steady_clock::time_point now) {
    Fly &f = F();
    Window &w = W();
    CanvasState &c = C();
    const ScManualSdl3Config &cfg = G().cfg;
    fly_release(ctx);
    f.phase = Fly::Done;
    ScFlythroughReport &r = f.rep;
    r.completed = w.fly.completed();
    r.elapsed_s = std::chrono::duration<double>(now - f.t0).count();
    r.frames = f.frame_ms.size();
    double sum = 0.0;
    for (double m : f.frame_ms) sum += m;
    r.frame_ms_avg = r.frames ? sum / double(r.frames) : 0.0;
    r.fps_avg = r.elapsed_s > 0 ? double(r.frames) / r.elapsed_s : 0.0;
    std::vector<double> sorted = f.frame_ms;
    std::sort(sorted.begin(), sorted.end(), std::greater<double>());
    const size_t n1 = std::max<size_t>(1, sorted.size() / 100);
    double worst = 0.0;
    for (size_t i = 0; i < n1 && i < sorted.size(); ++i) worst += sorted[i];
    r.fps_p1_low = sorted.empty() ? 0.0 : 1000.0 / (worst / double(std::min(n1, sorted.size())));
    r.frame_ms_max = sorted.empty() ? 0.0 : sorted.front();
    r.fps_min = r.frame_ms_max > 0 ? 1000.0 / r.frame_ms_max : 0.0;
    r.frame_ms_p50 = fly_percentile(f.frame_ms, 0.50);
    r.frame_ms_p99 = fly_percentile(f.frame_ms, 0.99);
    uint64_t dsum = 0, dmin = UINT64_MAX, dmax = 0;
    for (uint64_t d : f.draws) {
        dsum += d;
        dmin = std::min(dmin, d);
        dmax = std::max(dmax, d);
    }
    r.draw_calls_avg = f.draws.empty() ? 0.0 : double(dsum) / double(f.draws.size());
    r.draw_calls_min = f.draws.empty() ? 0 : dmin;
    r.draw_calls_max = dmax;
    const ScGlStats gs = sc_gl_real_stats();
    r.gl_errors_game = gs.gl_errors - f.gl_err_game0;
    r.gl_errors_frame = w.frame_gl_errors - f.gl_err_frame0;
    r.last_gl_error = r.gl_errors_frame ? w.frame_last_gl_error : (r.gl_errors_game ? gs.last_gl_error : 0);
    r.input_events = f.input_sent;
    r.frame_cap_ms = c.frame_cap_ms;
    if (!cfg.flythrough_dir.empty()) {
        r.csv = with_slash(cfg.flythrough_dir) + "flythrough_frames.csv";
        if (FILE *out = std::fopen(r.csv.c_str(), "w")) {
            std::fprintf(out, "frame,t_ms,frame_ms,draw_calls\n");
            double t = 0.0;
            for (size_t i = 0; i < f.frame_ms.size(); ++i) {
                t += f.frame_ms[i];
                std::fprintf(out, "%zu,%.3f,%.3f,%" PRIu64 "\n", i + 1, t, f.frame_ms[i], i < f.draws.size() ? f.draws[i] : 0);
            }
            std::fclose(out);
        } else {
            r.csv.clear();
        }
    }
    std::fprintf(stderr,
                 "sc: percurso: fim em %.2f s: %" PRIu64 " frames, %.2f fps médio, 1%% low %.2f fps, %.2f ms/frame (p99 %.2f), "
                 "%.1f draw calls/frame, gl_errors %" PRIu64 "+%" PRIu64 ", %" PRIu64 " eventos de input\n",
                 r.elapsed_s, r.frames, r.fps_avg, r.fps_p1_low, r.frame_ms_avg, r.frame_ms_p99, r.draw_calls_avg, r.gl_errors_game,
                 r.gl_errors_frame, r.input_events);
    if (cfg.flythrough_seconds > 0.0 && cfg.flythrough_quit) request_quit(ctx, "--flythrough-seconds");
}

void fly_start(CpuCtx *ctx, std::chrono::steady_clock::time_point now, double duration, bool timeout) {
    Fly &f = F();
    Window &w = W();
    CanvasState &c = C();
    (void)ctx;
    f.phase = Fly::Running;
    f.t0 = now;
    f.duration = duration;
    f.seg = -1;
    f.frame_ms.clear();
    f.draws.clear();
    f.frame_ms.reserve(size_t(duration * 120) + 16);
    f.draws.reserve(size_t(duration * 120) + 16);
    f.gl_err_game0 = sc_gl_real_stats().gl_errors;
    f.gl_err_frame0 = w.frame_gl_errors;
    f.input_sent = 0;
    f.next_shot = 0;
    f.rep = ScFlythroughReport{};
    f.rep.requested = f.rep.started = true;
    f.rep.load_timeout = timeout;
    f.rep.duration_s = duration;
    f.rep.start_after_boot_s = std::chrono::duration<double>(now - c.t_first).count();
    f.rep.load_wait_s = std::chrono::duration<double>(now - f.t_request).count();
    w.fly = ScUiFlythroughRecorder(duration);
    w.fly.start(std::chrono::duration<double>(now - c.t_first).count());
    std::fprintf(stderr, "sc: percurso: início (%.0f s) no frame %" PRIu64 ", %.2f s após o boot%s; AppProperties[0x2c] = %d ms\n", duration,
                 c.ticks, f.rep.start_after_boot_s, timeout ? " (timeout da carga!)" : "", c.frame_cap_ms);
}

/* Chamado no começo de cada frame (depois do SDL_PollEvent): estado de espera, medição do frame anterior,
 * screenshots e input do roteiro. frame_ms = duração do frame anterior. */
void fly_frame_begin(CpuCtx *ctx, std::chrono::steady_clock::time_point now, double frame_ms) {
    Fly &f = F();
    CanvasState &c = C();
    Window &w = W();
    const ScManualSdl3Config &cfg = G().cfg;
    if (f.phase == Fly::Off) {
        if (cfg.flythrough_seconds <= 0.0) return;
        f.phase = Fly::WaitLoad;
        f.t_request = now;
        f.saw_load_frame = cfg.auto_load_city.empty(); /* sem cidade: só o settle a partir do boot */
        f.rep.requested = true;
    }
    if (f.phase == Fly::WaitLoad) {
        if (c.city_ready) f.saw_load_frame = true;
        if (!f.saw_load_frame || frame_ms > cfg.flythrough_slow_frame_ms) {
            f.t_last_slow = now;
            f.have_slow = true;
        }
        const double since_slow = f.have_slow ? std::chrono::duration<double>(now - f.t_last_slow).count() : 1e9;
        const double waited = std::chrono::duration<double>(now - f.t_request).count();
        if (f.saw_load_frame && since_slow >= cfg.flythrough_settle_s) fly_start(ctx, now, cfg.flythrough_seconds, false);
        else if (waited >= cfg.flythrough_load_timeout_s) fly_start(ctx, now, cfg.flythrough_seconds, true);
        else return;
        /* frame de início: screenshot t00, input do 1º segmento */
        const std::string t00 = fly_shot_path("t00");
        if (!t00.empty()) {
            w.pending_shots.push_back(t00);
            f.rep.screenshots.push_back(t00);
        }
        f.next_shot = 1;
        fly_drive(ctx, 0.0, 0.0);
        return;
    }
    if (f.phase != Fly::Running) return;
    f.frame_ms.push_back(frame_ms);
    const double t = std::chrono::duration<double>(now - f.t0).count();
    const bool done = w.fly.on_frame(std::chrono::duration<double>(now - c.t_first).count());
    const double p = std::min(1.0, t / f.duration);
    /* screenshots em p = 1/3, 2/3 (t20/t40 em 60 s) e 1 (t60) */
    while (f.next_shot <= 3 && p >= double(f.next_shot) / 3.0) {
        char tag[16];
        std::snprintf(tag, sizeof tag, "t%02.0f", f.duration * double(f.next_shot) / 3.0);
        const std::string path = fly_shot_path(tag);
        if (!path.empty()) {
            w.pending_shots.push_back(path);
            f.rep.screenshots.push_back(path);
        }
        ++f.next_shot;
    }
    if (done) {
        fly_finish(ctx, now);
        return;
    }
    fly_drive(ctx, p, frame_ms / 1000.0);
}

/* Fim do frame: draw calls do frame (account_frame já rodou). */
void fly_frame_end() {
    Fly &f = F();
    if (f.phase == Fly::Running) f.draws.push_back(C().draw_last_frame);
}

/* Popula CGDisplayCopyAllDisplayModes + CGDisplayCopyDisplayMode com as resoluções reais do monitor.
 * Importante: `current` (CGDisplayCopyDisplayMode) DEVE ser a resolução nativa do monitor (desktop),
 * nunca o tamanho da janela inicial (1280x720), senão SPAppConfigManager filtra todas as resoluções
 * maiores do menu Opções -> Gráficos. */
void populate_display_modes(SDL_DisplayID d, bool high_dpi) {
    if (!d) d = SDL_GetPrimaryDisplay();
    const SDL_DisplayMode *desk = d ? SDL_GetDesktopDisplayMode(d) : nullptr;
    const double hz = (desk && desk->refresh_rate > 0.0f) ? double(desk->refresh_rate) : 60.0;
    const float desk_scale = (desk && desk->pixel_density > 1.0f) ? desk->pixel_density : 1.0f;
    const uint32_t desk_w = desk ? uint32_t(desk->w * (high_dpi ? desk_scale : 1.0f)) : 1920u;
    const uint32_t desk_h = desk ? uint32_t(desk->h * (high_dpi ? desk_scale : 1.0f)) : 1080u;
    uint32_t max_w = desk ? uint32_t(desk->w * desk_scale) : 1920u;
    uint32_t max_h = desk ? uint32_t(desk->h * desk_scale) : 1080u;

    std::vector<ScDisplayMode> modes;
    auto add_mode = [&](uint32_t mw, uint32_t mh, double mhz) {
        if (mw < 1024 || mh < 720) return;
        for (const auto &e : modes)
            if (e.width == mw && e.height == mh) return;
        modes.push_back({mw, mh, mhz > 0.0 ? mhz : hz});
    };
    int n_fs = 0;
    if (SDL_DisplayMode **fs = d ? SDL_GetFullscreenDisplayModes(d, &n_fs) : nullptr) {
        for (int i = 0; i < n_fs; ++i) {
            if (!fs[i]) continue;
            const double mhz = fs[i]->refresh_rate > 0.0f ? double(fs[i]->refresh_rate) : hz;
            add_mode(uint32_t(fs[i]->w), uint32_t(fs[i]->h), mhz);
            if (fs[i]->pixel_density > 1.0f) {
                const uint32_t pw2 = uint32_t(fs[i]->w * fs[i]->pixel_density);
                const uint32_t ph2 = uint32_t(fs[i]->h * fs[i]->pixel_density);
                add_mode(pw2, ph2, mhz);
                if (pw2 > max_w) max_w = pw2;
                if (ph2 > max_h) max_h = ph2;
            }
        }
        SDL_free(fs);
    }
    if (desk) {
        add_mode(uint32_t(desk->w), uint32_t(desk->h), hz);
        if (desk_scale > 1.0f) add_mode(uint32_t(desk->w * desk_scale), uint32_t(desk->h * desk_scale), hz);
    }
    static constexpr uint32_t kCommon[][2] = {
        {1024, 768}, {1280, 720}, {1280, 800}, {1440, 900}, {1600, 900}, {1680, 1050},
        {1920, 1080}, {1920, 1200}, {2560, 1440}, {2560, 1600}, {3840, 2160},
    };
    for (const auto &r : kCommon)
        if (r[0] <= max_w && r[1] <= max_h) add_mode(r[0], r[1], hz);
    std::sort(modes.begin(), modes.end(), [](const ScDisplayMode &a, const ScDisplayMode &b) {
        return a.width != b.width ? a.width < b.width : a.height < b.height;
    });
    add_mode(desk_w, desk_h, hz);
    sc_shims_set_display_modes(modes.data(), modes.size(), {desk_w, desk_h, hz});
}

/* Seleciona o melhor SDL_DisplayMode exclusivo para Direct-to-Display no macOS (sem Spaces).
 * Se nenhum modo exclusivo bater ou SDL recusar, usa fullscreen borderless nativo (nullptr), que
 * no macOS moderno também entra em Direct-to-Display / Game Mode sem voltar para janela. */
void apply_fullscreen_mode(SDL_Window *sdl, int target_pw, int target_ph, bool high_dpi) {
    if (!sdl) return;
    const SDL_DisplayID d = SDL_GetDisplayForWindow(sdl);
    const SDL_DisplayMode *desk = d ? SDL_GetDesktopDisplayMode(d) : nullptr;
    const float desk_dens = (desk && desk->pixel_density > 0.0f) ? desk->pixel_density : 1.0f;
    const int desk_pw = desk ? int(desk->w * desk_dens) : 0;
    const int desk_ph = desk ? int(desk->h * desk_dens) : 0;

    /* Se pediu a resolução nativa do desktop (em pontos ou pixels), fullscreen desktop (nullptr)
     * entra instantaneamente em Direct-to-Display sem piscar o monitor nem falhar em telas ProMotion. */
    const bool matches_desk =
        desk && ((target_pw == desk->w && target_ph == desk->h) || (target_pw == desk_pw && target_ph == desk_ph));
    bool set_exclusive = false;
    if (!matches_desk && d && target_pw > 0 && target_ph > 0) {
        SDL_DisplayMode chosen{};
        bool found = false;
        int n_fs = 0;
        if (SDL_DisplayMode **fs = SDL_GetFullscreenDisplayModes(d, &n_fs)) {
            for (int i = 0; i < n_fs; ++i) {
                if (!fs[i]) continue;
                const float fd = fs[i]->pixel_density > 0.0f ? fs[i]->pixel_density : 1.0f;
                const int pw = int(fs[i]->w * fd);
                const int ph = int(fs[i]->h * fd);
                if ((pw == target_pw && ph == target_ph) || (fs[i]->w == target_pw && fs[i]->h == target_ph)) {
                    chosen = *fs[i];
                    found = true;
                    break;
                }
            }
            SDL_free(fs);
        }
        if (!found) {
            const float dens = high_dpi ? pixel_density() : 1.0f;
            const int lw = std::max(320, int(target_pw / (dens > 0.0f ? dens : 1.0f)));
            const int lh = std::max(240, int(target_ph / (dens > 0.0f ? dens : 1.0f)));
            found = SDL_GetClosestFullscreenDisplayMode(d, lw, lh, 0.0f, high_dpi, &chosen);
        }
        if (found) set_exclusive = SDL_SetWindowFullscreenMode(sdl, &chosen);
    }
    if (!set_exclusive) SDL_SetWindowFullscreenMode(sdl, nullptr);
    if (!SDL_SetWindowFullscreen(sdl, true) && set_exclusive) {
        SDL_SetWindowFullscreenMode(sdl, nullptr);
        SDL_SetWindowFullscreen(sdl, true);
    }
    SDL_SyncWindow(sdl);
}

#if defined(__APPLE__)
void cocoa_set_best_resolution_surface(SDL_Window *sdl, bool enabled) {
    if (!sdl) return;
    id nswin = reinterpret_cast<id>(SDL_GetPointerProperty(SDL_GetWindowProperties(sdl), SDL_PROP_WINDOW_COCOA_WINDOW_POINTER, nullptr));
    if (!nswin) return;
    id view = reinterpret_cast<id (*)(id, SEL)>(objc_msgSend)(nswin, sel_registerName("contentView"));
    if (!view) return;
    SEL setSel = sel_registerName("setWantsBestResolutionOpenGLSurface:");
    if (reinterpret_cast<BOOL (*)(id, SEL, SEL)>(objc_msgSend)(view, sel_registerName("respondsToSelector:"), setSel)) {
        reinterpret_cast<void (*)(id, SEL, BOOL)>(objc_msgSend)(view, setSel, enabled ? YES : NO);
    }
}
#endif

bool window_init(CpuCtx *ctx, uint64_t self) {
    (void)ctx;
    CanvasState &c = C();
    Window &w = W();
    const ScManualSdl3Config &cfg = G().cfg;
    if (!w.sdl) {
        ScGlWindowConfig wc;
        wc.width = cfg.width;
        wc.height = cfg.height;
        wc.title = "SimCity (sc-runtime, arm64)";
        wc.hidden = cfg.hidden;
        wc.core_profile = true;
        wc.depth_bits = 24;
        wc.stencil_bits = 8;
        wc.swap_interval = cfg.vsync ? 1 : 0;
        wc.high_pixel_density = cfg.high_dpi;
        std::string err;
        if (!sc_gl_real_create_window(wc, &w.win, &err)) {
            std::fprintf(stderr, "sc: Canvas::Init: %s\n", err.c_str());
            return false;
        }
        w.sdl = static_cast<SDL_Window *>(w.win.sdl_window);
        const char *v = reinterpret_cast<const char *>(glGetString(GL_VERSION));
        const char *r = reinterpret_cast<const char *>(glGetString(GL_RENDERER));
        const char *s = reinterpret_cast<const char *>(glGetString(GL_SHADING_LANGUAGE_VERSION));
        w.gl_version = v ? v : "?";
        w.gl_renderer = r ? r : "?";
        w.glsl_version = s ? s : "?";
        std::fprintf(stderr, "sc: Canvas::Init: janela %dx%d%s, GL_VERSION \"%s\", GL_RENDERER \"%s\", GLSL \"%s\"\n", cfg.width,
                     cfg.height, cfg.hidden ? " (oculta)" : "", w.gl_version.c_str(), w.gl_renderer.c_str(), w.glsl_version.c_str());
        if (cfg.overlay) {
            w.overlay = std::make_unique<ScUiOverlay>();
            ScUiOverlayConfig oc;
            oc.start_visible = cfg.overlay_visible;
            oc.enable_tab_toggle = cfg.overlay_tab_toggle;
            oc.force_default_framebuffer = true;
            if (!w.overlay->init(w.sdl, static_cast<SDL_GLContext>(w.win.sdl_gl_context), "#version 150", oc)) {
                std::fprintf(stderr, "sc: Canvas::Init: ScUiOverlay::init falhou (seguindo sem overlay)\n");
                w.overlay.reset();
            } else {
                w.ui.cities = sc_ui_discover_cities(cfg.data_dir, cfg.ref_city_save);
                w.ui.sim_paused = false;
            }
        }
        if (!cfg.hidden) {
            SDL_ShowWindow(w.sdl);
            SDL_RaiseWindow(w.sdl);
            SDL_PumpEvents();
            SDL_StartTextInput(w.sdl);
            populate_display_modes(SDL_GetDisplayForWindow(w.sdl), cfg.high_dpi);
        }
        sc_gl_real_set_pre_swap_hook(&pre_swap_hook, nullptr);
    }
    int pw = cfg.width, ph = cfg.height;
    SDL_GetWindowSizeInPixels(w.sdl, &pw, &ph);
    c.pw = pw;
    c.ph = ph;
    c.vsync = cfg.vsync;
    c.want_high_dpi = cfg.high_dpi;
    c.visible = true; /* oculta para o SO (--hidden), mas o jogo desenha normalmente */
    write_rect(self + 0x10, 0, 0, pw, ph);
    return true;
}

void window_tick_events(CpuCtx *ctx) {
    CanvasState &c = C();
    Window &w = W();
    SDL_Event e;
    while (SDL_PollEvent(&e)) {
        ++c.sdl_events;
        if (w.overlay && w.overlay->initialized() && w.overlay->process_event(&e)) {
            ++c.ui_captured;
            if (e.type == SDL_EVENT_QUIT || e.type == SDL_EVENT_WINDOW_CLOSE_REQUESTED) translate_event(ctx, e);
            continue;
        }
        translate_event(ctx, e);
    }
}

void window_shutdown() {
    Window &w = W();
    sc_gl_real_set_pre_swap_hook(nullptr, nullptr);
    if (w.overlay) {
        w.overlay->shutdown();
        w.overlay.reset();
    }
    for (SDL_Cursor *cur : w.cursors)
        if (cur) SDL_DestroyCursor(cur);
    w.cursors.clear();
    if (w.sdl) {
        sc_gl_real_destroy_window(&w.win);
        w.sdl = nullptr;
    }
}

SDL_SystemCursor sys_cursor_for(int idx) {
    static const SDL_SystemCursor k[] = {
        SDL_SYSTEM_CURSOR_DEFAULT,     /* Arrow */
        SDL_SYSTEM_CURSOR_DEFAULT,     /* ContextualMenu */
        SDL_SYSTEM_CURSOR_MOVE,        /* ClosedHand */
        SDL_SYSTEM_CURSOR_CROSSHAIR,   /* CrossHair */
        SDL_SYSTEM_CURSOR_NOT_ALLOWED, /* DisappearingItem */
        SDL_SYSTEM_CURSOR_DEFAULT,     /* DragCopy */
        SDL_SYSTEM_CURSOR_DEFAULT,     /* DragLink */
        SDL_SYSTEM_CURSOR_TEXT,        /* IBeam */
        SDL_SYSTEM_CURSOR_POINTER,     /* OpenHand */
        SDL_SYSTEM_CURSOR_NOT_ALLOWED, /* OperationNotAllowed */
        SDL_SYSTEM_CURSOR_POINTER,     /* PointingHand */
        SDL_SYSTEM_CURSOR_S_RESIZE,    /* ResizeDown */
        SDL_SYSTEM_CURSOR_W_RESIZE,    /* ResizeLeft */
        SDL_SYSTEM_CURSOR_EW_RESIZE,   /* ResizeLeftRight */
        SDL_SYSTEM_CURSOR_E_RESIZE,    /* ResizeRight */
        SDL_SYSTEM_CURSOR_N_RESIZE,    /* ResizeUp */
        SDL_SYSTEM_CURSOR_NS_RESIZE,   /* ResizeUpDown */
        SDL_SYSTEM_CURSOR_TEXT,        /* IBeamForVerticalLayout */
    };
    return idx >= 0 && idx < int(std::size(k)) ? k[idx] : SDL_SYSTEM_CURSOR_DEFAULT;
}

} // namespace
#endif /* SC_HAVE_SDL3 */

/* =================================================================================================== */
/* Comum: telemetria, automação, ações                                                                  */
/* =================================================================================================== */
namespace {

void account_frame(double frame_ms) {
    CanvasState &c = C();
    if (frame_ms > c.frame_ms_max && c.ticks > 3) c.frame_ms_max = frame_ms;
#if defined(SC_HAVE_SDL3)
    const ScGlStats gs = sc_gl_real_stats();
    if (c.ticks == 1) c.draw_base = gs.draw_calls - 0;
    c.draw_last_frame = gs.draw_calls - c.draw_last_total;
    if (c.ticks == 1) c.draw_last_frame = gs.draw_calls; /* inclui o boot até o 1º frame */
    c.draw_last_total = gs.draw_calls;
    if (c.ticks > 1 && c.draw_last_frame > c.draw_max_frame) c.draw_max_frame = c.draw_last_frame;
    if (c.draw_last_frame) ++c.frames_with_draws;
    c.gl_errors = gs.gl_errors;
    c.last_gl_error = gs.last_gl_error;
#endif
}

#if defined(SC_HAVE_SDL3)
void apply_actions(CpuCtx *ctx) {
    Window &w = W();
    CanvasState &c = C();
    if (!w.actions_pending) return;
    w.actions_pending = false;
    const ScUiActions a = w.actions;
    const double now = std::chrono::duration<double>(std::chrono::steady_clock::now() - c.t_first).count();
    (void)now;
    if (a.start_flythrough_60s && F().phase != Fly::Running) {
        F().t_request = std::chrono::steady_clock::now();
        fly_start(ctx, std::chrono::steady_clock::now(), 60.0, false);
        fly_drive(ctx, 0.0, 0.0);
    }
    if (a.stop_flythrough && F().phase == Fly::Running) fly_finish(ctx, std::chrono::steady_clock::now());
    if (a.toggle_pause) w.ui.sim_paused = !w.ui.sim_paused;
    if (a.set_speed >= 1) w.ui.sim_speed = a.set_speed;
    if (a.request_load_city) {
        city_load_step(ctx, a.city_path);
        if (c.city_status.rfind("pedido", 0) == 0) w.ui.loaded_city = a.city_path;
    }
}
#endif

} // namespace

/* =================================================================================================== */
/* API pública                                                                                          */
/* =================================================================================================== */
void sc_manual_sdl3_configure(const ScManualSdl3Config &cfg) {
    {
        Shared &g = G();
        std::lock_guard<std::mutex> lk(g.mu);
        g.cfg = cfg;
        refresh_strings_locked(g);
    }
#if defined(SC_HAVE_SDL3)
    /* Popula lista de resoluções do monitor ANTES do _main rodar: SPAppConfigManager consulta
     * CGDisplayCopyAllDisplayModes e GetNativeResolution antes mesmo de Canvas::Init criar a janela. */
    if (!cfg.hidden) {
        SDL_SetHint(SDL_HINT_VIDEO_MAC_FULLSCREEN_SPACES, "0");
        if (SDL_WasInit(SDL_INIT_VIDEO) || SDL_InitSubSystem(SDL_INIT_VIDEO)) {
            populate_display_modes(SDL_GetPrimaryDisplay(), cfg.high_dpi);
        }
    }
#endif
}

const ScManualSdl3Config &sc_manual_sdl3_config() { return G().cfg; }

void sc_manual_sdl3_set_webkit_backend(ScWebkitBackendResolver resolve) { g_webkit_backend = resolve; }

bool sc_manual_sdl3_has_window() {
#if defined(SC_HAVE_SDL3)
    return true;
#else
    return false;
#endif
}

ScManualSdl3Stats sc_manual_sdl3_stats() {
    const CanvasState &c = C();
    ScManualSdl3Stats s;
    s.canvas_initialized = c.canvas != 0 || c.ticks > 0;
    s.ticks = c.ticks;
    s.render_events = c.render_events;
    s.game_swaps = c.game_swaps;
    s.own_swaps = c.own_swaps;
    s.overlay_frames = c.overlay_frames;
    s.input_events = c.input_events;
    s.canvas_events = c.canvas_events;
    s.sdl_events = c.sdl_events;
    s.ui_captured_events = c.ui_captured;
    s.draw_calls_total = c.draw_last_total;
    s.draw_calls_last_frame = c.draw_last_frame;
    s.draw_calls_max_frame = c.draw_max_frame;
    s.frames_with_draws = c.frames_with_draws;
    s.gl_errors = c.gl_errors;
    s.last_gl_error = c.last_gl_error;
    if (c.have_first) s.elapsed_s = std::chrono::duration<double>(c.t_last - c.t_first).count();
    s.fps_avg = s.elapsed_s > 0 && c.ticks > 1 ? double(c.ticks - 1) / s.elapsed_s : 0.0;
    s.frame_ms_max = c.frame_ms_max;
    s.quit_requested = c.quit;
    s.quit_reason = c.quit_reason;
    s.city_load_requests = c.city_requests;
    s.city_load_status = c.city_status;
    s.webview_calls = G().webview_calls.load();
    s.frame_cap_ms = c.frame_cap_ms;
    s.frame_cap_changes = c.frame_cap_changes;
    s.vsync = c.vsync;
    s.canvas_tick_calls = c.tick_calls;
#if defined(SC_HAVE_SDL3)
    const Window &w = W();
    s.gl_errors_frame_check = w.frame_gl_errors;
    s.flythrough = F().rep;
    s.window_created = w.sdl != nullptr;
    s.overlay_initialized = w.overlay && w.overlay->initialized();
    s.gl_version = w.gl_version;
    s.gl_renderer = w.gl_renderer;
    s.glsl_version = w.glsl_version;
    s.fps_avg_60s = w.fps60.avg_fps();
    s.screenshot_written = w.screenshot_done;
    s.screenshot_file = w.screenshot_file;
    s.screenshot_nonblack = w.shot_nonblack;
    s.screenshot_pixels = w.shot_pixels;
    s.screenshot_unique_colors = w.shot_unique;
    s.screenshot_mean_luma = w.shot_luma;
    s.screenshot_overlay_file = w.screenshot_overlay_file;
#endif
    return s;
}

void sc_manual_sdl3_shutdown() {
#if defined(SC_HAVE_SDL3)
    window_shutdown();
#endif
}

/* =================================================================================================== */
/* Overrides                                                                                            */
/* =================================================================================================== */
extern "C" {

/* ==== EA::App::Canvas (44) =========================================================================== */

/* bool Canvas::Init() — janela + contexto GL 3.2 Core corrente na thread principal (antes de
 * cRenderer::InitGraphics), overlay, sCanvas = this, viewport +0x10, CanvasEvent 0x1ee1004. */
void sc_fn_100232630(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    CanvasState &c = C();
    const uint64_t scanvas = img(ctx, kSCanvas);
    if (ld<uint64_t>(scanvas) != 0) { /* original: segundo Init com sCanvas preenchido → false */
        ret_bool(ctx, false);
        return;
    }
#if defined(SC_HAVE_SDL3)
    if (!window_init(ctx, self)) {
        ret_bool(ctx, false);
        return;
    }
#else
    c.pw = G().cfg.width;
    c.ph = G().cfg.height;
    write_rect(self + 0x10, 0, 0, c.pw, c.ph);
#endif
    st<uint64_t>(scanvas, self);
    c.canvas = self;
    c.quit = c.quit_sent = false;
    c.resize_pending = true;
    send_canvas_event(ctx, kEvInit);
    ret_bool(ctx, true);
}

/* bool Canvas::Shutdown() — CanvasEvent 0x1ee1005, server = 0, sCanvas = 0. A janela/contexto ficam
 * vivos até sc_manual_sdl3_shutdown (o renderer ainda libera objetos GL depois). */
void sc_fn_1002327e0(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    CanvasState &c = C();
    if (c.canvas == self) send_canvas_event(ctx, kEvShutdown);
    st<uint64_t>(self + 8, 0);
    st<uint64_t>(img(ctx, kSCanvas), 0);
    if (c.canvas == self) c.canvas = 0;
    ret_bool(ctx, true);
}

/* Um frame do laço do Canvas (o que o run loop Cocoa fazia por frame do CVDisplayLink). Devolve !quit. */
static bool canvas_frame(CpuCtx *ctx) {
    CanvasState &c = C();
    const ScManualSdl3Config &cfg = G().cfg;
    const auto now = std::chrono::steady_clock::now();
    ++c.ticks;
    if (!c.have_first) {
        c.have_first = true;
        c.t_first = now;
    }
    double dt = 1.0 / 30.0;
#if defined(SC_HAVE_SDL3)
    Window &w = W();
    if (w.have_prev) dt = std::chrono::duration<double>(now - w.t_prev).count();
    w.t_prev = now;
    w.have_prev = true;
    window_tick_events(ctx);
#endif
    const double frame_ms = dt * 1000.0;
#if defined(SC_HAVE_SDL3)
    if (c.ticks > 1) fly_frame_begin(ctx, now, frame_ms);
#endif
    if (dt > cfg.dt_max) dt = cfg.dt_max;
    if (dt < 0) dt = 0;

    if (c.canvas && c.resize_pending && !c.fullscreen && c.pw > 0 && c.ph > 0) {
        c.resize_pending = false;
        send_move_event(ctx, kMoveResizeRenderer, c.pw, c.ph);
    }
    if (c.canvas) send_update_event(ctx, float(dt));
    {
        const int32_t cap = app_int_prop(ctx, kPropFrameCapMs);
        if (cap != c.frame_cap_ms) {
            if (c.frame_cap_ms != -2) ++c.frame_cap_changes;
            std::fprintf(stderr, "sc: canvas: frame %" PRIu64 ": AppProperties[0x2c] (teto de frame do PreInputTick) = %d ms\n", c.ticks, cap);
            c.frame_cap_ms = cap;
        }
    }
    if (c.city_requests > 0) {
        const CityState cs = read_city_state(ctx);
        if (cs != c.city || c.ticks == 1) {
            if (cfg.verbose)
                std::fprintf(stderr, "sc: canvas: frame %" PRIu64 ": cidade ativa=%s, GameUI IsLoading=%u Finalized=%u\n", c.ticks,
                             cs.active_city ? "sim" : "não", cs.ui_loading, unsigned(cs.ui_finalized));
        }
        c.city = cs;
        if (!c.city_ready && cs.active_city && cs.ui_finalized) {
            c.city_ready = true;
            c.city_ready_frame = c.ticks;
            std::fprintf(stderr, "sc: canvas: frame %" PRIu64 ": cidade carregada (ActiveCity != 0, cGameUI::IsLoadingFinalized)\n", c.ticks);
        }
    }
    if (!c.city_auto_done && !cfg.auto_load_city.empty() && c.ticks >= cfg.auto_load_after_frames) {
        c.city_auto_done = true;
        city_load_step(ctx, cfg.auto_load_city);
    }

#if defined(SC_HAVE_SDL3)
    const uint64_t frame_target = cfg.screenshot_frame ? cfg.screenshot_frame : (cfg.max_frames ? cfg.max_frames : 30);
    w.want_shot_this_frame = !cfg.screenshot_path.empty() && c.ticks >= frame_target;
    const uint64_t swaps0 = c.game_swaps;
#endif
    if (c.canvas && !c.minimized) {
        GuestScope g(ctx);
        g.call(img(ctx, kGLViewRender));
        ++c.render_events;
    }
#if defined(SC_HAVE_SDL3)
    if (w.sdl && c.game_swaps == swaps0) {
        /* o jogo não apresentou neste frame: o Tick desenha o overlay e troca os buffers */
        if (w.overlay || w.want_shot_this_frame) {
            pre_swap_hook(nullptr);
            --c.game_swaps;
            SDL_GL_SwapWindow(w.sdl);
            ++c.own_swaps;
        }
    }
    apply_actions(ctx);
    if (c.ticks > 1) w.fps60.push(std::chrono::duration<double>(now - c.t_first).count(), frame_ms / 1000.0);
    w.ui.fps = frame_ms > 0 ? 1000.0 / frame_ms : 0.0;
    w.ui.frame_ms = frame_ms;
#endif
    c.t_last = std::chrono::steady_clock::now();
    account_frame(frame_ms);
#if defined(SC_HAVE_SDL3)
    fly_frame_end();
#endif
    if (cfg.verbose && (c.ticks <= 5 || c.ticks % 60 == 0 || frame_ms > 250.0))
        std::fprintf(stderr, "sc: canvas: frame %" PRIu64 " dt=%.2f ms draws=%" PRIu64 " swaps(jogo)=%" PRIu64 "\n", c.ticks, frame_ms,
                     c.draw_last_frame, c.game_swaps);

    if (cfg.max_frames && c.ticks >= cfg.max_frames) request_quit(ctx, "--max-frames");
    if (cfg.benchmark_seconds > 0 &&
        std::chrono::duration<double>(c.t_last - c.t_first).count() >= cfg.benchmark_seconds)
        request_quit(ctx, "--benchmark-seconds");
    if (c.quit) request_quit(ctx, c.quit_reason.c_str()); /* garante 0x1ee1009 uma vez */
    return !c.quit;
}

/* bool Canvas::Tick() — o original é `[sApp run]; return false` (0x1002331e0): o run loop Cocoa não volta
 * enquanto o app roda e bombeia todos os frames (CVDisplayLink → update 0x1ee1020; drawView → GLViewRender
 * → cSimCityApp::Tick(true)). Aqui o laço de frames roda dentro do Tick e só devolve false na saída, como o
 * original — cSimCityApp::Run (0x1000052e0) então sai do seu laço. Devolver a cada frame faria Run chamar
 * também cSimCityApp::Tick(drawFlag) por frame (Run toma esse caminho com a janela "invisível": o jogo chama
 * Canvas::SetVisible(false) no boot e nunca SetVisible(true) sem a UI HTML) → dois PreInputTick por frame,
 * cada um dormindo até AppProperties[0x2c] ms. Chamada reentrante (alguém bombeando o Canvas de dentro de
 * um frame): um frame só, devolvendo !quit. */
static int g_tick_depth = 0;
void sc_fn_1002331e0(CpuCtx *ctx) {
    CanvasState &c = C();
    ++c.tick_calls;
    if (g_tick_depth > 0) {
        if (G().cfg.verbose) std::fprintf(stderr, "sc: canvas: Canvas::Tick reentrante (frame %" PRIu64 ")\n", c.ticks);
        ret_bool(ctx, canvas_frame(ctx));
        return;
    }
    ++g_tick_depth;
    while (canvas_frame(ctx)) {
    }
    --g_tick_depth;
    ret_bool(ctx, false);
}



/* void Canvas::Quit() — próximo Tick devolve false. */
void sc_fn_100233210(CpuCtx *ctx) {
    CanvasState &c = C();
    if (!c.quit) {
        c.quit = true;
        c.quit_reason = "Canvas::Quit";
    }
    c.quit_sent = true; /* o próprio jogo pediu: não reenviar 0x1ee1009 */
    ret(ctx);
}

/* void Canvas::SetInShuttingDown() */
void sc_fn_100233910(CpuCtx *ctx) {
    C().shutting_down = true;
    ret(ctx);
}

/* void Canvas::SetClientArea(int x, int y, int w, int h, int)
 * IMPORTANTE (provado no disassembly 0x100232940 e SP::cRenderer::Flip 0x1007bf730):
 * O próprio SimCity já divide w,h por 2 quando Canvas::HasHighDPI() == true antes de chamar
 * SetClientArea — logo (w, h) chegam SEMPRE em pontos lógicos (NSSize), nunca dividir por dens de novo! */
void sc_fn_100232940(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    const int w = int(int32_t(ctx->rcx)), h = int(int32_t(ctx->r8));
    CanvasState &c = C();
#if defined(SC_HAVE_SDL3)
    Window &win = W();
    if (win.sdl && w > 0 && h > 0) {
        if (c.fullscreen) {
            if (!G().cfg.hidden) {
                const float dens = c.want_high_dpi ? pixel_density() : 1.0f;
                const int tpw = int(std::lround(w * (dens > 0.0f ? dens : 1.0f)));
                const int tph = int(std::lround(h * (dens > 0.0f ? dens : 1.0f)));
                apply_fullscreen_mode(win.sdl, tpw, tph, c.want_high_dpi);
            }
        } else {
            const int lw = std::max(640, w);
            const int lh = std::max(480, h);
            SDL_SetWindowSize(win.sdl, lw, lh);
            if (!G().cfg.hidden) SDL_SetWindowPosition(win.sdl, SDL_WINDOWPOS_CENTERED, SDL_WINDOWPOS_CENTERED);
            SDL_SyncWindow(win.sdl);
        }
        int pw = w, ph = h;
        SDL_GetWindowSizeInPixels(win.sdl, &pw, &ph);
        if (pw > 0 && ph > 0) {
            c.pw = pw;
            c.ph = ph;
        }
        /* Não marcar resize_pending aqui: SetClientArea já é chamado de dentro de SP::cRenderer::Flip!
         * Reenviar CanvasMoveEvent(0x22) faria cSimCityApp::HandleMessage chamar Flip(fullscreen=false),
         * expulsando o jogo do modo fullscreen no frame seguinte. */
        c.resize_pending = false;
    }
#else
    if (w > 0 && h > 0) {
        c.pw = w;
        c.ph = h;
    }
#endif
    write_rect(self + 0x10, 0, 0, c.pw, c.ph);
    ret(ctx);
}

/* RectT<int> Canvas::ConvertRectFromBacking(RectT<int> const&) — sret: rdi destino, rsi this, rdx rect. */
static void convert_rect(CpuCtx *ctx, bool to_backing) {
    const uint64_t dst = ctx->rdi, src = ctx->rdx;
    float d = 1.0f;
#if defined(SC_HAVE_SDL3)
    if (C().want_high_dpi) d = pixel_density();
#endif
    const float k = to_backing ? d : 1.0f / d;
    const int32_t l = ld<int32_t>(src), t = ld<int32_t>(src + 4), r = ld<int32_t>(src + 8), b = ld<int32_t>(src + 12);
    const double x = l * double(k), y = t * double(k), w = (r - l) * double(k), h = (b - t) * double(k);
    write_rect(dst, int(x), int(y), int(x + w), int(y + h));
    ctx->rax = dst;
    ret(ctx);
}
void sc_fn_100232c80(CpuCtx *ctx) { convert_rect(ctx, false); }
void sc_fn_100232da0(CpuCtx *ctx) { convert_rect(ctx, true); }

/* bool IsActive() const / void SetActive(bool) */
void sc_fn_100232ec0(CpuCtx *ctx) { ret_bool(ctx, C().active); }
void sc_fn_100232ee0(CpuCtx *ctx) {
#if defined(SC_HAVE_SDL3)
    if ((ctx->rsi & 0xFF) == 0 && W().sdl && !G().cfg.hidden) SDL_RaiseWindow(W().sdl); /* original: só com false */
#endif
    ret(ctx);
}

/* bool GetVisible() const / void SetVisible(bool) — com --hidden o jogo continua "visível" (desenha).
 * No boot o jogo chama SetVisible(false) 3× esperando o EAWebKit mostrar a janela depois; como o
 * EAWebKit é cortado (D8), em modo janela visível (!hidden) nunca escondemos a janela SDL3. */
void sc_fn_100232f50(CpuCtx *ctx) { ret_bool(ctx, C().canvas != 0 && C().visible); }
void sc_fn_100232fa0(CpuCtx *ctx) {
    const bool v = (ctx->rsi & 0xFF) != 0;
#if defined(SC_HAVE_SDL3)
    if (W().sdl && !G().cfg.hidden && v) {
        SDL_ShowWindow(W().sdl);
        SDL_RaiseWindow(W().sdl);
    }
#endif
    if (G().cfg.verbose) std::fprintf(stderr, "sc: canvas: SetVisible(%d) (frame %" PRIu64 ")\n", int(v), C().ticks);
    C().visible = G().cfg.hidden ? v : true;
    ret(ctx);
}

/* bool IsFullscreen() const / void SetFullscreen(bool) */
void sc_fn_100233000(CpuCtx *ctx) { ret_bool(ctx, C().fullscreen); }
void sc_fn_100233030(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    const bool v = (ctx->rsi & 0xFF) != 0;
    CanvasState &c = C();
#if defined(SC_HAVE_SDL3)
    if (W().sdl && !G().cfg.hidden && v != c.fullscreen) {
        c.fullscreen = v;
        if (v) {
            apply_fullscreen_mode(W().sdl, c.pw, c.ph, c.want_high_dpi);
        } else {
            SDL_SetWindowFullscreen(W().sdl, false);
            SDL_SetWindowFullscreenMode(W().sdl, nullptr);
            SDL_SyncWindow(W().sdl);
        }
        int pw = c.pw, ph = c.ph;
        SDL_GetWindowSizeInPixels(W().sdl, &pw, &ph);
        if (pw > 0 && ph > 0) {
            c.pw = pw;
            c.ph = ph;
        }
        /* Nunca disparar CanvasMoveEvent(0x22) ao entrar/sair de fullscreen (evita Flip(false) no frame seguinte). */
        c.resize_pending = false;
        write_rect(self + 0x10, 0, 0, c.pw, c.ph);
    }
#else
    (void)self;
#endif
    c.fullscreen = v;
    ret(ctx);
}

/* bool IsForegroundWindow() const / void SetForegroundWindow() */
void sc_fn_1002330f0(CpuCtx *ctx) { ret_bool(ctx, C().active); }
void sc_fn_100233110(CpuCtx *ctx) {
#if defined(SC_HAVE_SDL3)
    if (W().sdl && !G().cfg.hidden) SDL_RaiseWindow(W().sdl);
#endif
    ret(ctx);
}

/* bool IsMinimized() const */
void sc_fn_1002330c0(CpuCtx *ctx) { ret_bool(ctx, C().minimized); }

/* void SetVsync(bool) */
void sc_fn_100233060(CpuCtx *ctx) {
    const bool v = (ctx->rsi & 0xFF) != 0;
    C().vsync = v;
#if defined(SC_HAVE_SDL3)
    if (W().sdl) SDL_GL_SetSwapInterval(v ? 1 : 0);
#endif
    ret(ctx);
}

/* void SetSystemCursorVisible(bool) — campo +0x44 como o original. */
void sc_fn_100233190(CpuCtx *ctx) {
    const uint8_t v = uint8_t(ctx->rsi & 0xFF) ? 1 : 0;
    if (ld<uint8_t>(ctx->rdi + 0x44) != v) {
        st<uint8_t>(ctx->rdi + 0x44, v);
#if defined(SC_HAVE_SDL3)
        if (W().sdl) {
            if (v) SDL_ShowCursor();
            else SDL_HideCursor();
        }
#endif
    }
    ret(ctx);
}

/* Cursores: handle opaco = índice+1 (só SetCursor o consome). */
static void load_cursor(CpuCtx *ctx, int idx) {
#if defined(SC_HAVE_SDL3)
    Window &w = W();
    if (w.cursors.size() < 19) w.cursors.resize(19, nullptr);
    if (idx >= 0 && idx < 18 && !w.cursors[size_t(idx)] && w.sdl) w.cursors[size_t(idx)] = SDL_CreateSystemCursor(sys_cursor_for(idx));
#endif
    ctx->rax = uint64_t(idx + 1);
    ret(ctx);
}
/* void *LoadCursor(const unsigned short *path, unsigned long) / LoadCursorFromData(void*, unsigned long):
 * cursor de imagem → seta do sistema (handle 1). */
void sc_fn_1002333a0(CpuCtx *ctx) { load_cursor(ctx, 0); }
void sc_fn_100233440(CpuCtx *ctx) { load_cursor(ctx, 0); }
void sc_fn_1002334e0(CpuCtx *ctx) { load_cursor(ctx, 0); }  // LoadArrowCursor
void sc_fn_100233500(CpuCtx *ctx) { load_cursor(ctx, 1); }  // LoadContextualMenuCursor
void sc_fn_100233520(CpuCtx *ctx) { load_cursor(ctx, 2); }  // LoadClosedHandCursor
void sc_fn_100233540(CpuCtx *ctx) { load_cursor(ctx, 3); }  // LoadCrossHairCursor
void sc_fn_100233560(CpuCtx *ctx) { load_cursor(ctx, 4); }  // LoadDisappearingItemCursor
void sc_fn_100233580(CpuCtx *ctx) { load_cursor(ctx, 5); }  // LoadDragCopyCursor
void sc_fn_1002335a0(CpuCtx *ctx) { load_cursor(ctx, 6); }  // LoadDragLinkCursor
void sc_fn_1002335c0(CpuCtx *ctx) { load_cursor(ctx, 7); }  // LoadIBeamCursor
void sc_fn_1002335e0(CpuCtx *ctx) { load_cursor(ctx, 8); }  // LoadOpenHandCursor
void sc_fn_100233600(CpuCtx *ctx) { load_cursor(ctx, 9); }  // LoadOperationNotAllowedCursor
void sc_fn_100233620(CpuCtx *ctx) { load_cursor(ctx, 10); } // LoadPointingHandCursor
void sc_fn_100233640(CpuCtx *ctx) { load_cursor(ctx, 11); } // LoadResizeDownCursor
void sc_fn_100233660(CpuCtx *ctx) { load_cursor(ctx, 12); } // LoadResizeLeftCursor
void sc_fn_100233680(CpuCtx *ctx) { load_cursor(ctx, 13); } // LoadResizeLeftRightCursor
void sc_fn_1002336a0(CpuCtx *ctx) { load_cursor(ctx, 14); } // LoadResizeRightCursor
void sc_fn_1002336c0(CpuCtx *ctx) { load_cursor(ctx, 15); } // LoadResizeUpCursor
void sc_fn_1002336e0(CpuCtx *ctx) { load_cursor(ctx, 16); } // LoadResizeUpDownCursor
void sc_fn_100233700(CpuCtx *ctx) { load_cursor(ctx, 17); } // LoadIBeamCursorForVerticalLayoutCursor

/* void SetCursor(void*) — sCurrentCursor = handle. */
void sc_fn_100233720(CpuCtx *ctx) {
    const uint64_t h = ctx->rsi;
#if defined(SC_HAVE_SDL3)
    Window &w = W();
    if (h >= 1 && h <= 18 && w.cursors.size() > h - 1 && w.cursors[h - 1]) SDL_SetCursor(w.cursors[h - 1]);
#endif
    st<uint64_t>(img(ctx, kCurrentCursor), h);
    ret(ctx);
}

/* bool HasHighDPI() const / bool CanSetHighDPI() const / void SetHighDPI(bool)
 * Disassembly 0x100233750/7a0/7f0: CanSetHighDPI = backingScaleFactor > 1;
 * SetHighDPI(bool) chama [contentView setWantsBestResolutionOpenGLSurface:v];
 * HasHighDPI() = CanSetHighDPI() && wantsBestResolutionOpenGLSurface. */
void sc_fn_100233750(CpuCtx *ctx) {
    bool r = false;
#if defined(SC_HAVE_SDL3)
    r = C().want_high_dpi && pixel_density() > 1.0f;
#endif
    ret_bool(ctx, r);
}
void sc_fn_1002337a0(CpuCtx *ctx) {
    bool r = false;
#if defined(SC_HAVE_SDL3)
    if (W().sdl) r = SDL_GetWindowDisplayScale(W().sdl) > 1.0f && G().cfg.high_dpi;
#endif
    ret_bool(ctx, r);
}
void sc_fn_1002337f0(CpuCtx *ctx) {
    const bool v = (ctx->rsi & 0xFF) != 0;
#if defined(SC_HAVE_SDL3)
    CanvasState &c = C();
    const bool allow = W().sdl && G().cfg.high_dpi && SDL_GetWindowDisplayScale(W().sdl) > 1.0f;
    const bool target = allow && v;
    if (target != c.want_high_dpi) {
        c.want_high_dpi = target;
#if defined(__APPLE__)
        cocoa_set_best_resolution_surface(W().sdl, target);
        SDL_SyncWindow(W().sdl);
        int pw = c.pw, ph = c.ph;
        SDL_GetWindowSizeInPixels(W().sdl, &pw, &ph);
        if (pw > 0 && ph > 0 && (pw != c.pw || ph != c.ph)) {
            c.pw = pw;
            c.ph = ph;
            c.resize_pending = true;
        }
#endif
    }
#else
    (void)v;
#endif
    ret(ctx);
}

/* static void GetNativeResolution(int *w, int *h, float *scale) */
void sc_fn_100233830(CpuCtx *ctx) {
    const uint64_t pw = ctx->rdi, ph = ctx->rsi, ps = ctx->rdx;
    int w = G().cfg.width, h = G().cfg.height;
    float s = 1.0f;
#if defined(SC_HAVE_SDL3)
    if (SDL_WasInit(SDL_INIT_VIDEO)) {
        const SDL_DisplayID d = W().sdl ? SDL_GetDisplayForWindow(W().sdl) : SDL_GetPrimaryDisplay();
        if (const SDL_DisplayMode *m = SDL_GetDesktopDisplayMode(d)) {
            w = m->w;
            h = m->h;
            s = m->pixel_density > 0 ? m->pixel_density : 1.0f;
        }
    }
#endif
    if (pw) st<int32_t>(pw, w);
    if (ph) st<int32_t>(ph, h);
    if (ps) st<float>(ps, s);
    ret(ctx);
}

/* Backend opcional (sc_manual_ultralight.cpp, só no sc_simcity com o SDK): quando registrado e ele
 * resolve o endereço, o override delega por inteiro; sem backend, o corte neutro abaixo (sc_headless,
 * sc_oracle e testes ficam idênticos). */
#define SC_WEBKIT_BACKEND(addr)                                     \
    do {                                                            \
        if (g_webkit_backend)                                       \
            if (const ScFn sc_be_fn_ = g_webkit_backend(addr)) {    \
                sc_be_fn_(ctx);                                     \
                return;                                             \
            }                                                       \
    } while (0)

/* ==== EAWebKit (D8, 3 + 21 de cEAWebKitWebView abaixo) =============================================================================== */

/* bool SP::InitWebKit() — corte: true sem carregar EAWebKit.so (senão cSimCityApp::Init aborta). */
void sc_fn_1008a6170(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a6170);
    log_once(G().logged_webkit, "SP::InitWebKit: EAWebKit cortado (D8) — UI HTML substituída pelo overlay ImGui");
    ret_bool(ctx, true);
}
/* bool SP::cEAWebKitWebView::Init(bool, bool) — view inerte. */
void sc_fn_1008a75f0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a75f0);
    G().webview_calls.fetch_add(1, std::memory_order_relaxed);
    ret_bool(ctx, false);
}
/* void SP::ShutdownWebKit() */
void sc_fn_1008a6ad0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a6ad0); ret(ctx); }

/* int rw::core::arena::Arena::DestructNext(ArenaIterator*) — mesma lógica do original (0x1005c34e0),
 * mas tolerante a tipo rw já desregistrado: cSimCityApp::Shutdown → cGraphicsSystem::Shutdown →
 * cRenderer::ShutdownArenaSystem → rwArenaClose desregistra os tipos ANTES de
 * ResourceMan::Manager::Shutdown destruir o cRegistry do cache (SP::ShutdownCacheSystem nunca é chamado),
 * que ainda segura arenas de modelos RW4 (0x2F4E681B). O original faz rw_FindTypeReg(id)->dtor sem checar
 * o registro nulo (SIGSEGV em [0x30]). Sem registro, não há o que destruir (renderer já desligado). */
constexpr uint64_t kRwFindTypeReg = 0x1005bf030; /* rw::core::arena::rw_FindTypeReg(unsigned) */
void sc_fn_1005c34e0(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    uint64_t result = 0;
    for (;;) {
        uint32_t n = ld<uint32_t>(self + 0x2ec);
        if (n == 0) break;
        --n;
        st<uint32_t>(self + 0x2ec, n);
        const uint64_t entry = ld<uint64_t>(ld<uint64_t>(self + 0x2c8) + 0x30) + uint64_t(n) * 32;
        const uint32_t type_id = ld<uint32_t>(entry + 0x1c);
        if (type_id == 0) continue;
        GuestScope g(ctx);
        const uint64_t reg = g.call(img(ctx, kRwFindTypeReg), type_id);
        const uint64_t dtor = reg ? ld<uint64_t>(reg + 0x30) : 0;
        if (dtor) g.call(dtor, ld<uint64_t>(entry));
        result = 1;
        break;
    }
    ctx->rax = result;
    ret(ctx);
}

/* void SP::cUIManager::Activate(const char *page) — sem views HTML (D8). O original cria o
 * cEAWebKitWebView da página (SP::CreateWebView → AddView → SetFocusedWebView) e a partir daí
 * cUIManager::Update/MinimalUpdate constroem cWebViewJavaScriptValueRef(view) a cada frame, que exige
 * cEAWebKitJavaScriptBindings (criado só por um Init bem-sucedido) e EAWebKitLib (GetEAWebKitLibInstance
 * == nulo). Sem views, IsActive (vt+0x30 = !views.empty()) é false e os laços de views ficam vazios. */
void sc_fn_10089ff70(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x10089ff70);
    static bool logged = false;
    const char *page = ctx->rsi ? reinterpret_cast<const char *>(static_cast<uintptr_t>(ctx->rsi)) : "";
    if (!logged || G().cfg.verbose) std::fprintf(stderr, "sc: manual sdl3: cUIManager::Activate(\"%s\") ignorado (D8: sem UI HTML)\n", page);
    logged = true;
    G().webview_calls.fetch_add(1, std::memory_order_relaxed);
    ret(ctx);
}

/* void SC::cUpdateAppMode::HandleSimulationUpdate(float, float) — modo "launcher/atualizador": shard,
 * NetUserManager, UpdateManager e UI web (cUIManager vt+0x90 = view em foco, nula sem EAWebKit). Offline
 * e sem UI HTML, vai direto ao final do fluxo original (0x100cef6e7): SP::Canvas()->vt+0xa0(0) e
 * SP::App()->vt+0x58(0x797444b) = troca para SC::cGameAppMode (id de RegisterAppMode_SCcGameAppMode). */
constexpr uint32_t kGameAppModeId = 0x797444b;
void sc_fn_100cef460(CpuCtx *ctx) {
    static bool switched = false;
    if (!switched) {
        switched = true;
        GuestScope g(ctx);
        const uint64_t canvas = g.call(img(ctx, kSpCanvas));
        if (canvas) g.call(ld<uint64_t>(ld<uint64_t>(canvas) + 0xa0), canvas, 0);
        const uint64_t app = g.call(img(ctx, kSpApp));
        if (app) g.call(ld<uint64_t>(ld<uint64_t>(app) + 0x58), app, kGameAppModeId);
        std::fprintf(stderr, "sc: manual sdl3: cUpdateAppMode pulado (offline, sem UI HTML) → cGameAppMode (0x%x)\n", kGameAppModeId);
    }
    ret(ctx);
}

/* ---- SP::cEAWebKitWebView com view nula (21) -------------------------------------------------------
 * Com Init == false, this+0xe8 (EA::WebKit::View*) fica nulo, e estes métodos o desreferenciam sem
 * checar (auditoria do disassembly: Update/UpdateRaster/ExecuteJavaScriptImpl/OnMouseWheel/Shutdown
 * checam e ficam levantados). Achado no boot real: cUIManager::Activate → AddView → SetFocusedWebView →
 * OnFocusChange → SIGSEGV. Neutros: "não tratado" (o input segue para o jogo 3D), sem página. */
static void webview_ret(CpuCtx *ctx, uint64_t rax) {
    G().webview_calls.fetch_add(1, std::memory_order_relaxed);
    ctx->rax = rax;
    ret(ctx);
}
constexpr uint64_t kWebViewBaseResize = 0x1008b46c0; /* SP::cWebView::Resize(int, int) */
const char kEmptyUrl[1] = {0};

void sc_fn_1008a7ab0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a7ab0); webview_ret(ctx, 0); } // ImageUpdate(void*, int, bool, bool, RectT<int>*)
void sc_fn_1008a7d60(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a7d60); webview_ret(ctx, 0); } // InputUpdate()
void sc_fn_1008a7fb0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a7fb0);                        // Resize(int, int): só a base cWebView
    {
        GuestScope g(ctx);
        g.call(img(ctx, kWebViewBaseResize), ctx->rdi, ctx->rsi, ctx->rdx);
    }
    webview_ret(ctx, 0);
}
void sc_fn_1008a8000(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8000); webview_ret(ctx, 0); } // SetZoomFactor(float)
void sc_fn_1008a8060(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8060);                        // GetZoomFactor() const → 1.0f
    const float one = 1.0f;
    std::memset(&ctx->xmm[0], 0, sizeof ctx->xmm[0]);
    std::memcpy(&ctx->xmm[0], &one, sizeof one);
    webview_ret(ctx, 0);
}
void sc_fn_1008a82e0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a82e0); webview_ret(ctx, 0); } // ExecuteJavascript(...) → false
void sc_fn_1008a8380(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8380); webview_ret(ctx, 0); } // OnChar(int)
void sc_fn_1008a8430(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8430);                        // OnFocusChange(bool): só o campo de foco
    st<uint8_t>(ctx->rdi + 0x178, uint8_t(ctx->rsi & 0xFF));
    webview_ret(ctx, 0);
}
void sc_fn_1008a8470(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8470); webview_ret(ctx, 0); } // OnKeyDown(unsigned, unsigned)
void sc_fn_1008a84b0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a84b0); webview_ret(ctx, 0); } // OnKeyUp(unsigned, unsigned)
void sc_fn_1008a84f0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a84f0); webview_ret(ctx, 0); } // OnMouseDown(unsigned, float, float, unsigned)
void sc_fn_1008a8680(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8680); webview_ret(ctx, 0); } // OnMouseUp(unsigned, float, float, unsigned)
void sc_fn_1008a8730(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8730); webview_ret(ctx, 0); } // OnMouseMove(float, float, unsigned)
void sc_fn_1008a88d0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a88d0); webview_ret(ctx, 0); } // OnMouseLeave()
void sc_fn_1008a8930(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8930); webview_ret(ctx, 1); } // LoadURL(const char*) → true (original: true)
void sc_fn_1008a8970(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8970); webview_ret(ctx, 1); } // LoadFile(const char*) → true
void sc_fn_1008a8d60(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8d60);                        // GetURL() → ""
    webview_ret(ctx, reinterpret_cast<uint64_t>(kEmptyUrl));
}
void sc_fn_1008a8de0(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8de0); webview_ret(ctx, 0); } // Refresh()
void sc_fn_1008a8e20(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8e20); webview_ret(ctx, 0); } // ShowInspector(bool)
void sc_fn_1008a8e80(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a8e80); webview_ret(ctx, 0); } // HideInspector()
void sc_fn_1008a9780(CpuCtx *ctx) { SC_WEBKIT_BACKEND(0x1008a9780); webview_ret(ctx, 0); } // SetDebugRendering(bool)

/* ==== boot: EAMain / cAppSystem::PreInit / SPSystemInfo (15) ====================================== */

/* bool GetFullScreenMode() / void SetFullScreenMode(bool) — preferência em NSUserDefaults no original
 * (OriginMac.mm); sincronizado com CanvasState::fullscreen. */
static bool g_fullscreen_pref = false;
void sc_fn_10004f5d0(CpuCtx *ctx) { ret_bool(ctx, g_fullscreen_pref || C().fullscreen); }
void sc_fn_10004f610(CpuCtx *ctx) {
    g_fullscreen_pref = (ctx->rdi & 0xFF) != 0;
    ret(ctx);
}

/* bool validateReceipt() */
void sc_fn_10004f060(CpuCtx *ctx) { ret_bool(ctx, true); }

/* bool AlertMsg(const char *a, const char *b) — stderr. */
void sc_fn_1004de040(CpuCtx *ctx) {
    const char *a = ctx->rdi ? reinterpret_cast<const char *>(static_cast<uintptr_t>(ctx->rdi)) : "";
    const char *b = ctx->rsi ? reinterpret_cast<const char *>(static_cast<uintptr_t>(ctx->rsi)) : "";
    std::fprintf(stderr, "sc: AlertMsg(\"%s\", \"%s\")\n", a, b);
    ret_bool(ctx, true);
}

/* const wchar_t *SetupDirAppData() / SetupDirTemp() — UTF-16LE estáveis; cria os diretórios. */
void sc_fn_10004fa50(CpuCtx *ctx) {
    Shared &g = G();
    std::lock_guard<std::mutex> lk(g.mu);
    if (g.w_appdata.empty()) refresh_strings_locked(g);
    ensure_dir(g.cfg.app_data_dir);
    ctx->rax = reinterpret_cast<uint64_t>(g.w_appdata.data());
    ret(ctx);
}
void sc_fn_10004fb70(CpuCtx *ctx) {
    Shared &g = G();
    std::lock_guard<std::mutex> lk(g.mu);
    if (g.w_temp.empty()) refresh_strings_locked(g);
    ensure_dir(g.cfg.temp_dir);
    ctx->rax = reinterpret_cast<uint64_t>(g.w_temp.data());
    ret(ctx);
}

/* const wchar_t *GetSystemLocale() — fixo (D9; fallback do original também é L"en-us"). */
void sc_fn_10004f680(CpuCtx *ctx) {
    Shared &g = G();
    std::lock_guard<std::mutex> lk(g.mu);
    if (g.w_locale.empty()) refresh_strings_locked(g);
    ctx->rax = reinterpret_cast<uint64_t>(g.w_locale.data());
    ret(ctx);
}

/* void GetInstallerLanguageSelection(eastl::string &) — sem seleção do instalador: string intacta. */
void sc_fn_1004ddb20(CpuCtx *ctx) { ret(ctx); }

/* bool GetComputerName(char *buf, int n) */
void sc_fn_1004dc7d0(CpuCtx *ctx) {
    const int n = int(int32_t(ctx->rsi));
    const std::string &s = G().cfg.computer_name;
    if (n <= 0 || size_t(n) <= s.size()) {
        ret_bool(ctx, false);
        return;
    }
    copy_cstr(ctx->rdi, size_t(n), s);
    ret_bool(ctx, true);
}

/* bool GetUserName(wchar_t *buf, int n) — UTF-16, com terminador. */
void sc_fn_1004dc8a0(CpuCtx *ctx) {
    const uint64_t buf = ctx->rdi;
    const int n = int(int32_t(ctx->rsi));
    const std::vector<uint16_t> u = utf16(G().cfg.user_name);
    if (buf && n > 0) {
        const size_t c = std::min(u.size() - 1, size_t(n) - 1);
        for (size_t i = 0; i < c; ++i) st<uint16_t>(buf + 2 * i, u[i]);
        st<uint16_t>(buf + 2 * c, 0);
    }
    ret_bool(ctx, true);
}

/* void GetMemInfo(float *physMB, float *userMB, float *swapTotalMB, float *swapAvailMB) — fixos (D9). */
void sc_fn_1004dcdb0(CpuCtx *ctx) {
    const ScManualSdl3Config &c = G().cfg;
    if (ctx->rdi) st<float>(ctx->rdi, c.mem_total_mb);
    if (ctx->rsi) st<float>(ctx->rsi, c.mem_user_mb);
    if (ctx->rdx) st<float>(ctx->rdx, c.swap_total_mb);
    if (ctx->rcx) st<float>(ctx->rcx, c.swap_avail_mb);
    ret(ctx);
}

/* unsigned GetGfxCardVendorIDFromSys() / GetGfxCardDeviceIDFromSys(int) */
void sc_fn_1004dd0b0(CpuCtx *ctx) {
    ctx->rax = G().cfg.gfx_vendor_id;
    ret(ctx);
}
void sc_fn_1004dd220(CpuCtx *ctx) {
    ctx->rax = G().cfg.gfx_device_id;
    ret(ctx);
}

/* void GetGfxCardDriverVersionStrFromSys(char *buf, int n) */
void sc_fn_1004dd400(CpuCtx *ctx) {
    const int n = int(int32_t(ctx->rsi));
    if (n > 0) copy_cstr(ctx->rdi, size_t(n), G().cfg.gfx_driver_version);
    ret(ctx);
}

/* void GetDPI(int *x, int *y, bool) — NSDeviceResolution × escala no original; fixo aqui. */
void sc_fn_1004dd6f0(CpuCtx *ctx) {
    const int d = G().cfg.dpi;
    if (ctx->rdi) st<int32_t>(ctx->rdi, d);
    if (ctx->rsi) st<int32_t>(ctx->rsi, d);
    ret(ctx);
}

/* void GetMacSerialString(char *buf, int n) */
void sc_fn_1004dd8c0(CpuCtx *ctx) {
    const int n = int(int32_t(ctx->rsi));
    if (n > 0) copy_cstr(ctx->rdi, size_t(n), G().cfg.mac_serial);
    ret(ctx);
}

/* bool SP::PlayAVMovieGL(const char *path, float, unsigned, bool *skipped) — logo da Aspyr pulado. */
void sc_fn_10017ca20(CpuCtx *ctx) {
    log_once(G().logged_movie, "SP::PlayAVMovieGL(\"%s\") pulado (D8)",
             ctx->rdi ? reinterpret_cast<const char *>(static_cast<uintptr_t>(ctx->rdi)) : "");
    if (ctx->rdx) st<uint8_t>(ctx->rdx, 0);
    ctx->rax = 0;
    ret(ctx);
}

} // extern "C"

/* =================================================================================================== */
/* Tabela (ordem de endereço; nomes/motivos idênticos a overrides.toml)                                 */
/* =================================================================================================== */
namespace {

#define R_CANVAS "D8: EA::App::Canvas sobre SDL3 + OpenGL real + Dear ImGui (CanvasController.mm sem ObjC)"
#define R_WEBKIT "D8: EAWebKit cortado (UI HTML substituida pelo overlay ImGui)"
#define R_WEBVIEW "D8: EAWebKit cortado - cEAWebKitWebView com view nula (this+0xe8) neutro"
#define R_UIMGR "D8: EAWebKit cortado - cUIManager sem views HTML (overlay ImGui no lugar)"
#define R_UPDMODE "D8: offline sem UI HTML - cUpdateAppMode (launcher/atualizador) pulado para cGameAppMode"
#define R_ARENA "Fase 4: Arena::DestructNext tolerante a tipo rw ja desregistrado (rwArenaClose antes do cache no Shutdown)"
#define R_BOOT "D8: helper de plataforma do boot sem ObjC (valores fixos, D9)"
constexpr ScManualOverride kOverrides[] = {
    {0x10004f060, "__Z15validateReceiptv", sc_fn_10004f060, R_BOOT},
    {0x10004f5d0, "__Z17GetFullScreenModev", sc_fn_10004f5d0, R_BOOT},
    {0x10004f610, "__Z17SetFullScreenModeb", sc_fn_10004f610, R_BOOT},
    {0x10004f680, "__Z15GetSystemLocalev", sc_fn_10004f680, R_BOOT},
    {0x10004fa50, "__Z15SetupDirAppDatav", sc_fn_10004fa50, R_BOOT},
    {0x10004fb70, "__Z12SetupDirTempv", sc_fn_10004fb70, R_BOOT},
    {0x10017ca20, "__ZN2SP13PlayAVMovieGLEPKcfjPb", sc_fn_10017ca20, R_BOOT},
    {0x100232630, "__ZN2EA3App6Canvas4InitEv", sc_fn_100232630, R_CANVAS},
    {0x1002327e0, "__ZN2EA3App6Canvas8ShutdownEv", sc_fn_1002327e0, R_CANVAS},
    {0x100232940, "__ZN2EA3App6Canvas13SetClientAreaEiiiii", sc_fn_100232940, R_CANVAS},
    {0x100232c80, "__ZN2EA3App6Canvas22ConvertRectFromBackingERKNS_5RectTIiEE", sc_fn_100232c80, R_CANVAS},
    {0x100232da0, "__ZN2EA3App6Canvas20ConvertRectToBackingERKNS_5RectTIiEE", sc_fn_100232da0, R_CANVAS},
    {0x100232ec0, "__ZNK2EA3App6Canvas8IsActiveEv", sc_fn_100232ec0, R_CANVAS},
    {0x100232ee0, "__ZN2EA3App6Canvas9SetActiveEb", sc_fn_100232ee0, R_CANVAS},
    {0x100232f50, "__ZNK2EA3App6Canvas10GetVisibleEv", sc_fn_100232f50, R_CANVAS},
    {0x100232fa0, "__ZN2EA3App6Canvas10SetVisibleEb", sc_fn_100232fa0, R_CANVAS},
    {0x100233000, "__ZNK2EA3App6Canvas12IsFullscreenEv", sc_fn_100233000, R_CANVAS},
    {0x100233030, "__ZN2EA3App6Canvas13SetFullscreenEb", sc_fn_100233030, R_CANVAS},
    {0x100233060, "__ZN2EA3App6Canvas8SetVsyncEb", sc_fn_100233060, R_CANVAS},
    {0x1002330c0, "__ZNK2EA3App6Canvas11IsMinimizedEv", sc_fn_1002330c0, R_CANVAS},
    {0x1002330f0, "__ZNK2EA3App6Canvas18IsForegroundWindowEv", sc_fn_1002330f0, R_CANVAS},
    {0x100233110, "__ZN2EA3App6Canvas19SetForegroundWindowEv", sc_fn_100233110, R_CANVAS},
    {0x100233190, "__ZN2EA3App6Canvas22SetSystemCursorVisibleEb", sc_fn_100233190, R_CANVAS},
    {0x1002331e0, "__ZN2EA3App6Canvas4TickEv", sc_fn_1002331e0, R_CANVAS},
    {0x100233210, "__ZN2EA3App6Canvas4QuitEv", sc_fn_100233210, R_CANVAS},
    {0x1002333a0, "__ZN2EA3App6Canvas10LoadCursorEPKtm", sc_fn_1002333a0, R_CANVAS},
    {0x100233440, "__ZN2EA3App6Canvas18LoadCursorFromDataEPvm", sc_fn_100233440, R_CANVAS},
    {0x1002334e0, "__ZN2EA3App6Canvas15LoadArrowCursorEv", sc_fn_1002334e0, R_CANVAS},
    {0x100233500, "__ZN2EA3App6Canvas24LoadContextualMenuCursorEv", sc_fn_100233500, R_CANVAS},
    {0x100233520, "__ZN2EA3App6Canvas20LoadClosedHandCursorEv", sc_fn_100233520, R_CANVAS},
    {0x100233540, "__ZN2EA3App6Canvas19LoadCrossHairCursorEv", sc_fn_100233540, R_CANVAS},
    {0x100233560, "__ZN2EA3App6Canvas26LoadDisappearingItemCursorEv", sc_fn_100233560, R_CANVAS},
    {0x100233580, "__ZN2EA3App6Canvas18LoadDragCopyCursorEv", sc_fn_100233580, R_CANVAS},
    {0x1002335a0, "__ZN2EA3App6Canvas18LoadDragLinkCursorEv", sc_fn_1002335a0, R_CANVAS},
    {0x1002335c0, "__ZN2EA3App6Canvas15LoadIBeamCursorEv", sc_fn_1002335c0, R_CANVAS},
    {0x1002335e0, "__ZN2EA3App6Canvas18LoadOpenHandCursorEv", sc_fn_1002335e0, R_CANVAS},
    {0x100233600, "__ZN2EA3App6Canvas29LoadOperationNotAllowedCursorEv", sc_fn_100233600, R_CANVAS},
    {0x100233620, "__ZN2EA3App6Canvas22LoadPointingHandCursorEv", sc_fn_100233620, R_CANVAS},
    {0x100233640, "__ZN2EA3App6Canvas20LoadResizeDownCursorEv", sc_fn_100233640, R_CANVAS},
    {0x100233660, "__ZN2EA3App6Canvas20LoadResizeLeftCursorEv", sc_fn_100233660, R_CANVAS},
    {0x100233680, "__ZN2EA3App6Canvas25LoadResizeLeftRightCursorEv", sc_fn_100233680, R_CANVAS},
    {0x1002336a0, "__ZN2EA3App6Canvas21LoadResizeRightCursorEv", sc_fn_1002336a0, R_CANVAS},
    {0x1002336c0, "__ZN2EA3App6Canvas18LoadResizeUpCursorEv", sc_fn_1002336c0, R_CANVAS},
    {0x1002336e0, "__ZN2EA3App6Canvas22LoadResizeUpDownCursorEv", sc_fn_1002336e0, R_CANVAS},
    {0x100233700, "__ZN2EA3App6Canvas38LoadIBeamCursorForVerticalLayoutCursorEv", sc_fn_100233700, R_CANVAS},
    {0x100233720, "__ZN2EA3App6Canvas9SetCursorEPv", sc_fn_100233720, R_CANVAS},
    {0x100233750, "__ZNK2EA3App6Canvas10HasHighDPIEv", sc_fn_100233750, R_CANVAS},
    {0x1002337a0, "__ZNK2EA3App6Canvas13CanSetHighDPIEv", sc_fn_1002337a0, R_CANVAS},
    {0x1002337f0, "__ZN2EA3App6Canvas10SetHighDPIEb", sc_fn_1002337f0, R_CANVAS},
    {0x100233830, "__ZN2EA3App6Canvas19GetNativeResolutionEPiS2_Pf", sc_fn_100233830, R_CANVAS},
    {0x100233910, "__ZN2EA3App6Canvas17SetInShuttingDownEv", sc_fn_100233910, R_CANVAS},
    {0x1004dc7d0, "__Z15GetComputerNamePci", sc_fn_1004dc7d0, R_BOOT},
    {0x1004dc8a0, "__Z11GetUserNamePwi", sc_fn_1004dc8a0, R_BOOT},
    {0x1004dcdb0, "__Z10GetMemInfoPfS_S_S_", sc_fn_1004dcdb0, R_BOOT},
    {0x1004dd0b0, "__Z25GetGfxCardVendorIDFromSysv", sc_fn_1004dd0b0, R_BOOT},
    {0x1004dd220, "__Z25GetGfxCardDeviceIDFromSysi", sc_fn_1004dd220, R_BOOT},
    {0x1004dd400, "__Z33GetGfxCardDriverVersionStrFromSysPci", sc_fn_1004dd400, R_BOOT},
    {0x1004dd6f0, "__Z6GetDPIPiS_b", sc_fn_1004dd6f0, R_BOOT},
    {0x1004dd8c0, "__Z18GetMacSerialStringPci", sc_fn_1004dd8c0, R_BOOT},
    {0x1004ddb20, "__Z29GetInstallerLanguageSelectionRN5eastl12basic_stringIcNS_9allocatorEEE", sc_fn_1004ddb20, R_BOOT},
    {0x1004de040, "__Z8AlertMsgPKcS0_", sc_fn_1004de040, R_BOOT},
    {0x1005c34e0, "__ZN2rw4core5arena5Arena12DestructNextEPNS1_13ArenaIteratorE", sc_fn_1005c34e0, R_ARENA},
    {0x10089ff70, "__ZN2SP10cUIManager8ActivateEPKc", sc_fn_10089ff70, R_UIMGR},
    {0x1008a6170, "__ZN2SP10InitWebKitEv", sc_fn_1008a6170, R_WEBKIT},
    {0x1008a6ad0, "__ZN2SP14ShutdownWebKitEv", sc_fn_1008a6ad0, R_WEBKIT},
    {0x1008a75f0, "__ZN2SP16cEAWebKitWebView4InitEbb", sc_fn_1008a75f0, R_WEBKIT},
    {0x1008a7ab0, "__ZN2SP16cEAWebKitWebView11ImageUpdateEPvibbPN2EA5RectTIiEE", sc_fn_1008a7ab0, R_WEBVIEW},
    {0x1008a7d60, "__ZN2SP16cEAWebKitWebView11InputUpdateEv", sc_fn_1008a7d60, R_WEBVIEW},
    {0x1008a7fb0, "__ZN2SP16cEAWebKitWebView6ResizeEii", sc_fn_1008a7fb0, R_WEBVIEW},
    {0x1008a8000, "__ZN2SP16cEAWebKitWebView13SetZoomFactorEf", sc_fn_1008a8000, R_WEBVIEW},
    {0x1008a8060, "__ZNK2SP16cEAWebKitWebView13GetZoomFactorEv", sc_fn_1008a8060, R_WEBVIEW},
    {0x1008a82e0, "__ZN2SP16cEAWebKitWebView17ExecuteJavascriptEPNS_26cWebViewJavaScriptValueRefES2_S2_", sc_fn_1008a82e0, R_WEBVIEW},
    {0x1008a8380, "__ZN2SP16cEAWebKitWebView6OnCharEi", sc_fn_1008a8380, R_WEBVIEW},
    {0x1008a8430, "__ZN2SP16cEAWebKitWebView13OnFocusChangeEb", sc_fn_1008a8430, R_WEBVIEW},
    {0x1008a8470, "__ZN2SP16cEAWebKitWebView9OnKeyDownEjj", sc_fn_1008a8470, R_WEBVIEW},
    {0x1008a84b0, "__ZN2SP16cEAWebKitWebView7OnKeyUpEjj", sc_fn_1008a84b0, R_WEBVIEW},
    {0x1008a84f0, "__ZN2SP16cEAWebKitWebView11OnMouseDownEjffj", sc_fn_1008a84f0, R_WEBVIEW},
    {0x1008a8680, "__ZN2SP16cEAWebKitWebView9OnMouseUpEjffj", sc_fn_1008a8680, R_WEBVIEW},
    {0x1008a8730, "__ZN2SP16cEAWebKitWebView11OnMouseMoveEffj", sc_fn_1008a8730, R_WEBVIEW},
    {0x1008a88d0, "__ZN2SP16cEAWebKitWebView12OnMouseLeaveEv", sc_fn_1008a88d0, R_WEBVIEW},
    {0x1008a8930, "__ZN2SP16cEAWebKitWebView7LoadURLEPKc", sc_fn_1008a8930, R_WEBVIEW},
    {0x1008a8970, "__ZN2SP16cEAWebKitWebView8LoadFileEPKc", sc_fn_1008a8970, R_WEBVIEW},
    {0x1008a8d60, "__ZN2SP16cEAWebKitWebView6GetURLEv", sc_fn_1008a8d60, R_WEBVIEW},
    {0x1008a8de0, "__ZN2SP16cEAWebKitWebView7RefreshEv", sc_fn_1008a8de0, R_WEBVIEW},
    {0x1008a8e20, "__ZN2SP16cEAWebKitWebView13ShowInspectorEb", sc_fn_1008a8e20, R_WEBVIEW},
    {0x1008a8e80, "__ZN2SP16cEAWebKitWebView13HideInspectorEv", sc_fn_1008a8e80, R_WEBVIEW},
    {0x1008a9780, "__ZN2SP16cEAWebKitWebView17SetDebugRenderingEb", sc_fn_1008a9780, R_WEBVIEW},
    {0x100cef460, "__ZN2SC14cUpdateAppMode22HandleSimulationUpdateEff", sc_fn_100cef460, R_UPDMODE},
};
#undef R_CANVAS
#undef R_WEBKIT
#undef R_WEBVIEW
#undef R_UIMGR
#undef R_UPDMODE
#undef R_ARENA
#undef R_BOOT
static_assert(std::size(kOverrides) == 88, "88 overrides da etapa 4/6 da Fase 4");

} // namespace

std::span<const ScManualOverride> sc_manual_sdl3_overrides() { return kOverrides; }
