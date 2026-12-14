/*
 * sc_simcity.cpp — Fase 4 (etapas 4–6/6): o jogo inteiro, arm64 nativo, com janela.
 *
 * ScLoader (SimCitysub + fixups.bin) → ScRuntime (tabelas de libsc_recomp_game.a) → 889 shims headless,
 * sobrescritos por 337 OpenGL reais (SDL3, sc_shims_gl_real) e 19 de áudio (SDL3 Audio) → operator
 * new/delete guest → 374 __mod_init_func → _main(argc, argv) da imagem: EAMain → cSimCityApp::Init →
 * Run (laço de Canvas::Tick, override `manual` de src/manual/sc_manual_sdl3.cpp) → Shutdown.
 *
 *   out/build-arm64/sc_simcity --hidden --silent-audio --max-frames 30 --screenshot out/phase4/boot_frame.ppm
 *   out/build-arm64/sc_simcity --city Cities/city_1_1949944732_134646509_4226517216.egb
 *   out/build-arm64/sc_simcity --city Cities/city_1_1949944732_134646509_4226517216.egb --hidden --silent-audio \
 *       --flythrough-seconds 60                  (percurso gravado de câmera do gate; relatório flythrough.*)
 *
 * --framerate-cap N grava a opção do jogo OptionFramerateCap (menu Gráficos) em
 * <user-data-dir>/ApplicationSupport/SimCity/Preferences/Preferences.prop antes do boot, como o menu de
 * opções faria: 0 = sem teto (AppProperties[0x2c] = 0), 1 = 60 fps (17 ms), 2 = 30 fps (33 ms, padrão de
 * uma instalação nova do jogo). Sem a opção, grava 0 a cada execução (com OptionVsync 1 o swap espera o vsync:
 * ~60 fps suaves desde o boot), para o teto não depender de execuções anteriores (o jogo regrava o
 * arquivo); --framerate-cap keep não mexe. O relatório sempre mostra o teto efetivo (loop.frame_cap_ms).
 * --game-vsync 0|1|keep faz o mesmo com OptionVsync (padrão 1, o do jogo): o jogo a aplica chamando
 * Canvas::SetVsync → SDL_GL_SetSwapInterval, por cima de --vsync. Com 1, o swap espera o vsync (60 Hz).
 *
 * Diretórios (nunca sujar o bundle nem ~/Library): cSimCityApp::Init (sem -devDirs) regrava
 * 0xa02151 = <dir do executável>/../Resources/SimCityUserData e 0xa02149 = <dir>/../SimCityData. O
 * diretório do executável vem de _NSGetExecutablePath (ScShimConfig::executable_path), então o runtime
 * aponta para um bundle-sombra em <user-data-dir>/SimCity.app:
 *   Contents/MacOS/SimCitysub              → symlink para --bin
 *   Contents/Resources/SimCityData         → symlink para --data-dir (só leitura)
 *   Contents/Resources/SimCityUserData/    → clone APFS (cp -c) do SimCityUserData do bundle (19 MB)
 * AppData = <user-data-dir>/ApplicationSupport/SimCity/, temp = <user-data-dir>/tmp/, HOME = <user-data-dir>/home
 * (saves offline em $HOME/Documents/SimCityMedia/Games/, via EA::IO::GetSpecialDirectory); AppData/EcoGame/ é
 * semeado com os scripts GlassBox embarcados (ver seed_ecogame_scripts).
 */
#include <copyfile.h>
#include <dirent.h>
#include <signal.h>
#include <sys/stat.h>
#include <unistd.h>

#include <chrono>
#include <cinttypes>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <memory>
#include <string>
#include <vector>

#include "sc_audio_sdl3.h"
#include "sc_eh.h"
#include "sc_gl_backend.h"
#include "sc_loader.h"
#include "sc_manual_sdl3.h"
#if defined(SC_HAVE_ULTRALIGHT)
#include "sc_manual_ultralight.h"
#endif
#include "sc_recomp.h"
#include "sc_runtime.h"
#include "sc_shims.h"

#if defined(__x86_64__)
#error "sc_simcity executa código levantado (arm64)"
#endif

#ifndef SC_SIMCITY_REPO_ROOT
#define SC_SIMCITY_REPO_ROOT "."
#endif

/* Cobertura de funções do build diagnóstico TSan (runtime/tools/sc_tsan_cov.cpp define a versão forte). */
extern "C" __attribute__((weak)) void sc_cov_dump(void) {}

namespace {

constexpr uint64_t kMain = 0x100005680;           /* _main(int, char**) */
constexpr uint64_t kOperatorNew = 0x100005bc0;    /* __Znwm */
constexpr uint64_t kOperatorDelete = 0x100001c70; /* __ZdlPv */

/* --deterministic (D9): os mesmos hints do sc_headless (honrados ou erro). */
constexpr uint64_t kDetImageHint = 0x8000000000ull;
constexpr uint64_t kDetArenaHint = 0x8100000000ull;
constexpr uint64_t kDetArenaSize = 2048ull << 20;
constexpr uint64_t kDetStackHint = 0x8200000000ull;
constexpr uint64_t kDetFrameNs = 16666667ull; /* 1/60 s por troca de buffer */

/* Shim real de _CGLFlushDrawable (gl_real) embrulhado: avança o relógio determinístico 1 frame e
 * repassa. Fica entre o jogo e o shim, então o relógio guest é função do nº de frames do jogo, não
 * do tempo de parede do host. */
ScFn g_det_real_flush = nullptr;
uint64_t g_det_flushes = 0;
void s_det_CGLFlushDrawable(CpuCtx *ctx) {
    ++g_det_flushes;
    sc_shims_det_advance_clock(kDetFrameNs);
    g_det_real_flush(ctx);
}

struct Options {
    std::string bin = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    std::string fixups = SC_SIMCITY_REPO_ROOT "/out/phase1/fixups.bin";
    std::string data_dir = "/Applications/SimCity.app/Contents/Resources/SimCityData";
    std::string user_data_dir = SC_SIMCITY_REPO_ROOT "/out/phase4/userdata";
    int width = 1280, height = 720;
    bool hidden = false, silent_audio = false, no_audio = false, vsync = false;
    int high_dpi = -1; /* -1 = auto (ativo em janela interativa; desligado em --hidden/--deterministic) */
    bool no_overlay = false, overlay_hidden = false, verbose = false, quiet = false, gl_check = false;
    std::string city;
    uint64_t max_frames = 0;
    double benchmark_seconds = 0;
    std::string screenshot;
    uint64_t screenshot_frame = 0;
    uint32_t cpus = 1;
    uint32_t stack_mb = 64;
    double flythrough_seconds = 0, flythrough_settle = 4.0, flythrough_slow_ms = 250.0, flythrough_load_timeout = 180.0;
    std::string flythrough_dir = SC_SIMCITY_REPO_ROOT "/out/phase4";
    bool flythrough_segment_shots = false, no_png = false;
    int framerate_cap = 0; /* sem teto (o vsync do jogo limita a 60 Hz); -1 (--framerate-cap keep) = não mexe */
    int game_vsync = 1;    /* OptionVsync; padrão de instalação nova do jogo; -1 (keep) = não mexe */
    std::vector<std::string> game_args;
    /* UI HTML original via Ultralight (só com SC_HAVE_ULTRALIGHT): ligada por padrão; o overlay ImGui
     * começa fechado (F1 abre) a menos que --imgui. */
    bool no_ultralight = false, imgui = false;
    /* D9 (auditoria P1-4): imagem/arena/pilha em endereços fixos, 1 CPU, RNG fixo e relógio guest
     * determinístico que avança exatamente 1/60 s a cada troca de buffer do jogo (+ o passo por
     * leitura dos shims). Desligado por padrão. */
    bool deterministic = false;
    /* Passo do relógio determinístico POR LEITURA. 0 (padrão): o tempo guest só anda na troca de
     * buffer — leituras de outras threads guest (carregamento, áudio) não perturbam o relógio da
     * thread principal. Com 1000 (padrão dos shims) o nº de leituras concorrentes vaza para o
     * relógio e 2 execuções divergem (medido: 15–253 pixels ±1 no frame 30). */
    double det_clock_step_ns = 0;
#if defined(SC_HAVE_ULTRALIGHT)
    std::string ultralight_sdk = SC_ULTRALIGHT_SDK_DIR;
#else
    std::string ultralight_sdk;
#endif
    std::string ultralight_log_dir = SC_SIMCITY_REPO_ROOT "/out/ultralight_poc";
    std::string ultralight_inject;
    bool ultralight_no_offline_session = false;
    double ultralight_snapshots = 0;
    std::string gl_census_path;
    std::string dump_shaders_dir;
};

void usage() {
    std::fprintf(stderr,
                 "uso: sc_simcity [--bin SimCitysub] [--fixups fixups.bin] [--data-dir SimCityData]\n"
                 "                [--user-data-dir DIR] [--width W] [--height H] [--hidden] [--vsync] [--high-dpi]\n"
                 "                [--silent-audio | --no-audio] [--no-overlay] [--overlay-hidden]\n"
                 "                [--city <egb|save>] [--max-frames N] [--benchmark-seconds S]\n"
                 "                [--screenshot|--dump-frame out.ppm] [--screenshot-frame N] [--cpus N] [--stack-mb N]\n"
                 "                [--deterministic]  (D9: imagem 0x8000000000, arena 0x8100000000 2 GB, pilha 0x8200000000,\n"
                 "                                    1 CPU, RNG fixo, relógio +1/60 s por troca de buffer do jogo)\n"
                 "                [--det-clock-step-ns N]  (passo do relógio determinístico por leitura; padrão 0)\n"
                 "                [--flythrough-seconds S] [--flythrough-settle S] [--flythrough-dir DIR]\n"
                 "                [--flythrough-slow-ms MS] [--flythrough-load-timeout S] [--flythrough-segment-shots]\n"
                 "                [--no-png] [--framerate-cap 0|1|2|keep] [--game-vsync 0|1|keep]\n"
                 "                [--no-ultralight] [--imgui] [--ultralight-sdk DIR] [--ultralight-log-dir DIR]\n"
                 "                [--ultralight-inject file.js] [--ultralight-no-offline-session]\n"
                 "                [--ultralight-snapshots S]\n"
                 "                [--gl-check] [--gl-census FILE] [--dump-shaders DIR]\n"
                 "                [--verbose] [--quiet] [-- <argumentos do jogo>]\n");
}

bool parse(int argc, char **argv, Options *o) {
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto val = [&](std::string *out) {
            if (i + 1 >= argc) {
                std::fprintf(stderr, "sc_simcity: %s precisa de valor\n", a.c_str());
                return false;
            }
            *out = argv[++i];
            return true;
        };
        std::string v;
        if (a == "--") {
            for (++i; i < argc; ++i) o->game_args.push_back(argv[i]);
        } else if (a == "--bin") { if (!val(&o->bin)) return false; }
        else if (a == "--fixups") { if (!val(&o->fixups)) return false; }
        else if (a == "--data-dir") { if (!val(&o->data_dir)) return false; }
        else if (a == "--user-data-dir") { if (!val(&o->user_data_dir)) return false; }
        else if (a == "--city") { if (!val(&o->city)) return false; }
        else if (a == "--screenshot" || a == "--dump-frame") { if (!val(&o->screenshot)) return false; }
        else if (a == "--flythrough-dir") { if (!val(&o->flythrough_dir)) return false; }
        else if ((a == "--framerate-cap" || a == "--game-vsync") && i + 1 < argc && std::string(argv[i + 1]) == "keep") {
            (a == "--framerate-cap" ? o->framerate_cap : o->game_vsync) = -1;
            ++i;
        }
        else if (a == "--width" || a == "--height" || a == "--max-frames" || a == "--screenshot-frame" || a == "--cpus" ||
                 a == "--stack-mb" || a == "--benchmark-seconds" || a == "--flythrough-seconds" || a == "--flythrough-settle" ||
                 a == "--flythrough-slow-ms" || a == "--flythrough-load-timeout" || a == "--framerate-cap" ||
                 a == "--game-vsync" || a == "--det-clock-step-ns") {
            if (!val(&v)) return false;
            char *end = nullptr;
            const double d = std::strtod(v.c_str(), &end);
            if (!end || *end || d < 0) {
                std::fprintf(stderr, "sc_simcity: valor inválido para %s: %s\n", a.c_str(), v.c_str());
                return false;
            }
            if (a == "--width") o->width = int(d);
            else if (a == "--height") o->height = int(d);
            else if (a == "--max-frames") o->max_frames = uint64_t(d);
            else if (a == "--screenshot-frame") o->screenshot_frame = uint64_t(d);
            else if (a == "--cpus") o->cpus = uint32_t(d);
            else if (a == "--stack-mb") o->stack_mb = uint32_t(d);
            else if (a == "--det-clock-step-ns") o->det_clock_step_ns = d;
            else if (a == "--flythrough-seconds") o->flythrough_seconds = d;
            else if (a == "--flythrough-settle") o->flythrough_settle = d;
            else if (a == "--flythrough-slow-ms") o->flythrough_slow_ms = d;
            else if (a == "--flythrough-load-timeout") o->flythrough_load_timeout = d;
            else if (a == "--framerate-cap") {
                if (d != 0 && d != 1 && d != 2) {
                    std::fprintf(stderr, "sc_simcity: --framerate-cap aceita 0, 1 ou 2\n");
                    return false;
                }
                o->framerate_cap = int(d);
            } else if (a == "--game-vsync") {
                if (d != 0 && d != 1) {
                    std::fprintf(stderr, "sc_simcity: --game-vsync aceita 0, 1 ou keep\n");
                    return false;
                }
                o->game_vsync = int(d);
            } else o->benchmark_seconds = d;
        } else if (a == "--hidden") o->hidden = true;
        else if (a == "--silent-audio") o->silent_audio = true;
        else if (a == "--no-audio") o->no_audio = true;
        else if (a == "--vsync") o->vsync = true;
        else if (a == "--high-dpi") o->high_dpi = 1;
        else if (a == "--no-high-dpi") o->high_dpi = 0;
        else if (a == "--no-overlay") o->no_overlay = true;
        else if (a == "--overlay-hidden") o->overlay_hidden = true;
        else if (a == "--no-ultralight") o->no_ultralight = true;
        else if (a == "--deterministic") o->deterministic = true;
        else if (a == "--imgui") o->imgui = true;
        else if (a == "--ultralight-sdk") { if (!val(&o->ultralight_sdk)) return false; }
        else if (a == "--ultralight-log-dir") { if (!val(&o->ultralight_log_dir)) return false; }
        else if (a == "--ultralight-inject") { if (!val(&o->ultralight_inject)) return false; }
        else if (a == "--ultralight-no-offline-session") o->ultralight_no_offline_session = true;
        else if (a == "--ultralight-snapshots") {
            std::string v;
            if (!val(&v)) return false;
            o->ultralight_snapshots = std::atof(v.c_str());
        }
        else if (a == "--gl-check") o->gl_check = true;
        else if (a == "--gl-census") { if (!val(&o->gl_census_path)) return false; }
        else if (a == "--dump-shaders") { if (!val(&o->dump_shaders_dir)) return false; }
        else if (a == "--flythrough-segment-shots") o->flythrough_segment_shots = true;
        else if (a == "--no-png") o->no_png = true;
        else if (a == "--verbose" || a == "-v") o->verbose = true;
        else if (a == "--quiet") o->quiet = true;
        else if (a == "--help" || a == "-h") {
            usage();
            std::exit(0);
        } else {
            std::fprintf(stderr, "sc_simcity: opção desconhecida: %s\n", a.c_str());
            usage();
            return false;
        }
    }
    if (o->width < 320 || o->height < 200 || o->cpus < 1 || o->cpus > 64 || o->stack_mb < 8) {
        std::fprintf(stderr, "sc_simcity: --width/--height/--cpus/--stack-mb fora da faixa\n");
        return false;
    }
    return true;
}

/* ---- progresso para os tratadores de sinal ----------------------------------------------------- */
char g_progress[512] = "início";
void set_progress(const char *fmt, ...) __attribute__((format(printf, 1, 2)));
void set_progress(const char *fmt, ...) {
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(g_progress, sizeof g_progress, fmt, ap);
    va_end(ap);
}
extern "C" void simcity_fatal_signal(int sig) {
    char buf[700];
    const int n = std::snprintf(buf, sizeof buf, "\nsc_simcity: sinal %d (%s) durante: %s\n", sig, strsignal(sig), g_progress);
    if (n > 0) (void)!::write(2, buf, size_t(n) < sizeof buf ? size_t(n) : sizeof buf - 1);
    ::signal(sig, SIG_DFL);
    ::raise(sig);
}
void install_signal_handlers() {
    static std::vector<char> alt(1 << 16);
    stack_t ss{};
    ss.ss_sp = alt.data();
    ss.ss_size = alt.size();
    sigaltstack(&ss, nullptr);
    for (int s : {SIGSEGV, SIGBUS, SIGILL, SIGFPE, SIGABRT, SIGTRAP}) {
        struct sigaction sa{};
        sa.sa_handler = simcity_fatal_signal;
        sigemptyset(&sa.sa_mask);
        sa.sa_flags = SA_RESETHAND | SA_ONSTACK;
        sigaction(s, &sa, nullptr);
    }
}

[[noreturn]] void die(const std::string &m) {
    std::fprintf(stderr, "sc_simcity: erro: %s\n", m.c_str());
    std::fflush(stderr);
    std::_Exit(2);
}

/* ---- arquivos ------------------------------------------------------------------------------------ */
bool is_dir(const std::string &p) {
    struct stat sb{};
    return ::stat(p.c_str(), &sb) == 0 && S_ISDIR(sb.st_mode);
}
bool exists(const std::string &p) {
    struct stat sb{};
    return ::lstat(p.c_str(), &sb) == 0;
}
void mkdirs(const std::string &d) {
    std::string cur;
    for (size_t i = 0; i <= d.size(); ++i) {
        if ((i == d.size() || d[i] == '/') && !cur.empty() && !is_dir(cur)) ::mkdir(cur.c_str(), 0755);
        if (i < d.size()) cur.push_back(d[i]);
    }
}
std::string absolute(const std::string &p) {
    char buf[PATH_MAX];
    if (::realpath(p.c_str(), buf)) return buf;
    if (!p.empty() && p[0] == '/') return p;
    char cwd[PATH_MAX];
    return std::string(::getcwd(cwd, sizeof cwd) ? cwd : ".") + "/" + p;
}
std::string dirname_of(const std::string &p) {
    const size_t s = p.find_last_of('/');
    return s == std::string::npos ? "." : p.substr(0, s);
}
void ensure_symlink(const std::string &target, const std::string &link) {
    char buf[PATH_MAX];
    const ssize_t n = ::readlink(link.c_str(), buf, sizeof buf - 1);
    if (n >= 0) {
        buf[n] = 0;
        if (target == buf) return;
        ::unlink(link.c_str());
    } else if (exists(link)) {
        die("bundle-sombra: " + link + " existe e não é symlink");
    }
    if (::symlink(target.c_str(), link.c_str()) != 0) die("symlink " + link + " → " + target + ": " + std::strerror(errno));
}

std::string shell_quote(const std::string &s) {
    std::string r = "'";
    for (char c : s) {
        if (c == '\'') r += "'\\''";
        else r += c;
    }
    return r + "'";
}

/* Scripts GlassBox: GB::InitGameVersions (0x10042c490, chamado por cSimCityApp::Init) monta
 * (anon)::sGameToVersionInfoMap a partir de GetDirFromID(0x8f03c82) = <AppData>/EcoGame/ (*.package). No jogo
 * real esse diretório é povoado pelo updater online (GB::cUpdateManager::StartGameDownloads), que não roda
 * offline (cUpdateAppMode é pulado, ver sc_manual_sdl3.cpp). Sem scripts, cEcoGame::Read falha em
 * SwitchToScriptsVersion e nenhuma cidade carrega. Semeia-se com os pacotes embarcados no bundle
 * (SimCityUserData/EcoGame/, X-Scripts_<versão>.package — a mesma fonte do estágio B7 do sc_headless), por
 * clone APFS; os já presentes não são tocados. */
void seed_ecogame_scripts(const std::string &src, const std::string &dst) {
    DIR *d = ::opendir(src.c_str());
    if (!d) return;
    mkdirs(dst);
    int cloned = 0;
    while (const dirent *e = ::readdir(d)) {
        const std::string name = e->d_name;
        if (name.size() < 9 || name.compare(name.size() - 8, 8, ".package") != 0) continue;
        const std::string to = dst + "/" + name;
        if (exists(to)) continue;
        if (::copyfile((src + "/" + name).c_str(), to.c_str(), nullptr, COPYFILE_ALL | COPYFILE_CLONE) != 0)
            die("não consegui copiar " + src + "/" + name + " para " + dst);
        ++cloned;
    }
    ::closedir(d);
    if (cloned) std::fprintf(stderr, "sc_simcity: %d pacotes de scripts GlassBox semeados em %s\n", cloned, dst.c_str());
}

/* Uma opção do jogo em Preferences.prop (texto "Nome valor" por linha, o formato que o próprio jogo grava).
 * OptionFramerateCap (Properties.txt 0x0f1e2951): SP::cConfigManager::ApplyOption a converte em
 * AppProperties[0x2c] = 0/17/33 ms (níveis 0/1/2), o teto que cSimCityApp::PreInputTick (0x100005410) impõe
 * dormindo. OptionVsync: Canvas::SetVsync. */
void write_game_pref(const std::string &udd, const std::string &name, int level) {
    const std::string dir = udd + "/ApplicationSupport/SimCity/Preferences";
    const std::string path = dir + "/Preferences.prop";
    mkdirs(dir);
    std::string text, line;
    if (FILE *f = std::fopen(path.c_str(), "rb")) {
        char buf[4096];
        size_t n;
        while ((n = std::fread(buf, 1, sizeof buf, f)) > 0) text.append(buf, n);
        std::fclose(f);
    }
    std::string out;
    bool replaced = false;
    size_t pos = 0;
    while (pos < text.size()) {
        size_t nl = text.find('\n', pos);
        if (nl == std::string::npos) nl = text.size();
        line = text.substr(pos, nl - pos);
        if (line.rfind(name + " ", 0) == 0) {
            line = name + " " + std::to_string(level);
            replaced = true;
        }
        out += line;
        out += '\n';
        pos = nl + 1;
    }
    if (!replaced) out += name + " " + std::to_string(level) + "\n";
    FILE *f = std::fopen(path.c_str(), "wb");
    if (!f || std::fwrite(out.data(), 1, out.size(), f) != out.size()) die("não consegui gravar " + path);
    std::fclose(f);
    std::fprintf(stderr, "sc_simcity: %s %d gravado em %s\n", name.c_str(), level, path.c_str());
}

/* PPM → PNG com sips (inspeção visual). */
void ppm_to_png(const std::string &ppm) {
    const size_t dot = ppm.rfind('.');
    const std::string png = (dot == std::string::npos ? ppm : ppm.substr(0, dot)) + ".png";
    const std::string cmd = "/usr/bin/sips -s format png " + shell_quote(ppm) + " --out " + shell_quote(png) + " >/dev/null 2>&1";
    if (std::system(cmd.c_str()) != 0) std::fprintf(stderr, "sc_simcity: sips falhou para %s\n", ppm.c_str());
}

/* Bundle-sombra (ver cabeçalho). Devolve o caminho do executável-sombra. */
std::string make_shadow_bundle(const Options &o) {
    const std::string udd = absolute(o.user_data_dir);
    const std::string bin = absolute(o.bin), data = absolute(o.data_dir);
    const std::string app = udd + "/SimCity.app/Contents";
    mkdirs(app + "/MacOS");
    mkdirs(app + "/Resources");
    ensure_symlink(bin, app + "/MacOS/SimCitysub");
    ensure_symlink(data, app + "/Resources/SimCityData");
    const std::string ud = app + "/Resources/SimCityUserData";
    if (!is_dir(ud)) {
        /* SimCityUserData do bundle real: irmão do SimCityData. Clone APFS (copy-on-write). */
        const std::string src = dirname_of(data) + "/SimCityUserData";
        if (is_dir(src)) {
            const std::string cmd = "/bin/cp -cR " + shell_quote(src) + " " + shell_quote(ud) + " 2>/dev/null || /bin/cp -R " +
                                    shell_quote(src) + " " + shell_quote(ud);
            if (std::system(cmd.c_str()) != 0 || !is_dir(ud)) die("não consegui copiar " + src + " para " + ud);
        } else {
            mkdirs(ud);
        }
    }
    mkdirs(udd + "/ApplicationSupport/SimCity");
    mkdirs(udd + "/tmp");
    mkdirs(udd + "/home/Documents");
    seed_ecogame_scripts(ud + "/EcoGame", udd + "/ApplicationSupport/SimCity/EcoGame");
    return app + "/MacOS/SimCitysub";
}

} // namespace

int main(int argc, char **argv) {
    Options o;
    if (!parse(argc, argv, &o)) return 2;
    install_signal_handlers();
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    const auto t_start = std::chrono::steady_clock::now();
    auto ms_since = [](std::chrono::steady_clock::time_point t) {
        return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t).count();
    };

    if (!exists(o.bin)) die("--bin não existe: " + o.bin);
    if (!exists(o.fixups)) die("--fixups não existe: " + o.fixups);
    if (!is_dir(o.data_dir)) die("--data-dir não existe: " + o.data_dir);
    set_progress("bundle-sombra");
    const std::string shadow_exe = make_shadow_bundle(o);
    const std::string udd = absolute(o.user_data_dir);
    std::fprintf(stderr, "sc_simcity: bundle-sombra %s\n", shadow_exe.c_str());
    /* HOME/TMPDIR do processo → dentro de --user-data-dir. O getenv do guest é repassado ao host e
     * EA::IO::GetSpecialDirectory (0x1001de6e0) monta "$HOME/Documents/" — é ali que o
     * cLocalSaveManager grava os jogos offline (SimCityMedia/Games/<usuário>/<jogo>/<box>/state_file_*.egb).
     * Sem isto, --city escreveria em ~/Documents/SimCityMedia do usuário real. */
    if (o.framerate_cap >= 0) write_game_pref(udd, "OptionFramerateCap", o.framerate_cap);
    if (o.game_vsync >= 0) write_game_pref(udd, "OptionVsync", o.game_vsync);
    ::setenv("HOME", (udd + "/home").c_str(), 1);
    ::setenv("TMPDIR", (udd + "/tmp/").c_str(), 1);

    std::string city = o.city;
    if (!city.empty() && city[0] != '/') {
        const std::string in_data = o.data_dir + "/" + city;
        city = exists(in_data) ? absolute(in_data) : absolute(city);
    }
    if (!city.empty() && !exists(city)) die("--city não existe: " + city);

    /* ---- overrides `manual` da janela ---- */
    ScManualSdl3Config mc;
    mc.app_data_dir = udd + "/ApplicationSupport/SimCity/";
    mc.temp_dir = udd + "/tmp/";
    mc.width = o.width;
    mc.height = o.height;
    mc.hidden = o.hidden;
    mc.vsync = o.vsync;
    mc.high_dpi = (o.high_dpi >= 0) ? (o.high_dpi != 0) : (!o.hidden && !o.deterministic);
    mc.overlay = !o.no_overlay;
    mc.overlay_visible = !o.overlay_hidden;
#if defined(SC_HAVE_ULTRALIGHT)
    const bool want_ultralight = !o.no_ultralight;
#else
    const bool want_ultralight = false;
#endif
    if (want_ultralight) {
        /* a UI do jogo é a HTML: ImGui fechado (F1 abre; --imgui abre já), Tab fica para o jogo */
        mc.overlay_visible = o.imgui && !o.overlay_hidden;
        mc.overlay_tab_toggle = false;
    }
    mc.data_dir = absolute(o.data_dir);
    mc.ref_city_save = std::string(SC_SIMCITY_REPO_ROOT) + "/tests/ref-city.save";
    mc.max_frames = o.max_frames;
    mc.benchmark_seconds = o.benchmark_seconds;
    mc.screenshot_path = o.screenshot;
    mc.screenshot_frame = o.screenshot_frame;
    mc.auto_load_city = city;
    mc.verbose = o.verbose;
    mc.flythrough_seconds = o.flythrough_seconds;
    mc.flythrough_settle_s = o.flythrough_settle;
    mc.flythrough_slow_frame_ms = o.flythrough_slow_ms;
    mc.flythrough_load_timeout_s = o.flythrough_load_timeout;
    mc.flythrough_segment_shots = o.flythrough_segment_shots;
    if (o.flythrough_seconds > 0 && !o.flythrough_dir.empty()) {
        mkdirs(o.flythrough_dir);
        mc.flythrough_dir = absolute(o.flythrough_dir);
    }
    sc_manual_sdl3_configure(mc);

    /* ---- shims + imagem ---- */
    ScShimConfig cfg;
    cfg.deterministic = o.deterministic;
    cfg.cpu_count = o.deterministic ? 1 : o.cpus;
    if (o.deterministic) {
        if (o.cpus != 1) std::fprintf(stderr, "sc_simcity: --deterministic força --cpus 1 (pedido %u)\n", o.cpus);
        cfg.arena_hint = kDetArenaHint;
        cfg.arena_size = kDetArenaSize;
        cfg.clock_step_ns = uint64_t(o.det_clock_step_ns);
    }
    cfg.executable_path = shadow_exe.c_str();
    cfg.quiet = !o.verbose;
    std::string err;
    set_progress("sc_shims_init");
    if (!sc_shims_init(cfg, &err)) die("sc_shims_init: " + err);

    ScLoadOptions lo;
    lo.binary_path = o.bin.c_str();
    lo.fixups_path = o.fixups.c_str();
    lo.oracle_mode = false;
    lo.mmap_hint = o.deterministic ? kDetImageHint : 0;
    lo.data_resolver = sc_make_data_resolver(cfg);
    set_progress("ScLoader::load");
    std::unique_ptr<ScLoader> loader = ScLoader::load(lo, &err);
    if (!loader) die("ScLoader::load: " + err);
    if (o.deterministic && loader->base_host() != kDetImageHint) die("--deterministic: hint da imagem não honrado (D9)");

    const ScDispatchTables tables = sc_generated_dispatch_tables();
    const std::string terr = loader->check_dispatch_tables(tables);
    if (!terr.empty()) die("libsc_recomp_game.a não corresponde a fixups.bin: " + terr);
    set_progress("ScRuntime::create");
    std::unique_ptr<ScRuntime> rt = ScRuntime::create(loader.get(), tables, &err);
    if (!rt) die("ScRuntime::create: " + err);
    set_progress("shims");
    if (!sc_register_all_headless_shims(*rt, cfg, &err)) die("sc_register_all_headless_shims: " + err);
    if (!sc_register_gl_real_shims(*rt, &err)) die("sc_register_gl_real_shims: " + err);
    if (o.deterministic) {
        for (uint32_t slot = 0; slot < rt->import_slot_count(); ++slot)
            if (rt->import_slot_name(slot) == "_CGLFlushDrawable") g_det_real_flush = rt->import_shim(slot);
        if (!g_det_real_flush) die("--deterministic: shim de _CGLFlushDrawable não encontrado");
        if (!rt->register_import("_CGLFlushDrawable", s_det_CGLFlushDrawable, &err))
            die("--deterministic: _CGLFlushDrawable: " + err);
    }
    ScGlRealOptions glo;
    glo.check_errors = o.gl_check;
    glo.quiet = !o.verbose;
    glo.enable_census = !o.gl_census_path.empty();
    glo.dump_shaders_dir = o.dump_shaders_dir;
    sc_gl_real_set_options(glo);
    if (!o.no_audio) {
        ScAudioSdl3Config ac;
        ac.silent_device = o.silent_audio;
        /* 1024 frames @ 48 kHz (21.3 ms) casa exatamente com o bloco interno do Wwise (evita
         * starvation/stuttering em velocidade Cheetah com múltiplos voices DSP ativos). */
        if (!o.silent_audio) {
            ac.device_sample_frames = 1024;
            ac.max_pull_frames = 1024;
        }
        if (!sc_register_audio_sdl3_shims(*rt, ac, &err)) die("sc_register_audio_sdl3_shims: " + err);
    }
    const std::vector<std::string> missing = sc_shims_unregistered_imports(*rt);
    if (!missing.empty()) die(std::to_string(missing.size()) + " imports de função sem shim (primeiro: " + missing[0] + ")");
    rt->install();
#if defined(SC_HAVE_ULTRALIGHT)
    if (want_ultralight) {
        ScUltralightConfig uc;
        uc.sdk_dir = o.ultralight_sdk;
        uc.data_dir = absolute(o.data_dir);
        uc.user_data_dir = udd + "/SimCityUserData";
        uc.locale = mc.locale;
        if (!o.ultralight_log_dir.empty()) {
            mkdirs(o.ultralight_log_dir);
            uc.log_dir = absolute(o.ultralight_log_dir);
        }
        uc.verbose = o.verbose;
        if (!o.ultralight_inject.empty()) uc.inject_js = absolute(o.ultralight_inject);
        uc.cookie_file = udd + "/ultralight_cookies.txt";
        uc.cache_dir = udd + "/UltralightCache"; /* Session persistente do Ultralight (nunca o diretório corrente) */
        uc.offline_session = !o.ultralight_no_offline_session;
        uc.snapshot_every_s = o.ultralight_snapshots;
        set_progress("ultralight");
        std::string uerr;
        if (sc_ultralight_enable(uc, loader.get(), rt.get(), &uerr))
            std::fprintf(stderr, "sc_simcity: UI HTML via Ultralight ligada (logs em %s)\n", uc.log_dir.c_str());
        else
            std::fprintf(stderr, "sc_simcity: Ultralight indisponível (%s) - seguindo com o corte do EAWebKit\n", uerr.c_str());
    }
#endif
    std::fprintf(stderr, "sc_simcity: imagem em 0x%" PRIx64 " (slide 0x%" PRIx64 "), %u imports, %u __mod_init_func\n",
                 loader->base_host(), loader->slide(), loader->stats().imports, loader->stats().init_funcs);

    set_progress("pilha guest");
    std::unique_ptr<ScVirtualStack> stack =
        ScVirtualStack::create(size_t(o.stack_mb) << 20, o.deterministic ? kDetStackHint : 0, &err);
    if (!stack) die("pilha guest: " + err);
    CpuCtx ctx{};
    ctx.rsp = stack->top() - 512;
    ctx.image_base_host = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(loader->base_host()));
    ctx.mxcsr = SC_MXCSR_DEFAULT;
    sc_shims_bind_thread(&ctx, stack.get());

    const uint64_t onew = loader->guest_to_host(kOperatorNew), odel = loader->guest_to_host(kOperatorDelete);
    sc_shims_set_guest_operator_new(onew, odel);
    sc_eh_set_guest_allocator(onew, odel);

    /* ---- 374 __mod_init_func ---- */
    const auto t_init = std::chrono::steady_clock::now();
    const uint32_t total = static_cast<uint32_t>(loader->init_func_addrs().size());
    uint32_t done = 0;
    loader->run_init_funcs([&](uint64_t addr, uint32_t idx) {
        set_progress("__mod_init_func #%u/%u guest=0x%" PRIx64, idx, total, loader->host_to_guest(addr));
        ctx.rax = ctx.rcx = ctx.rdx = ctx.rsi = ctx.rdi = ctx.r8 = ctx.r9 = ctx.r10 = ctx.r11 = 0;
        const uint64_t sp = ctx.rsp;
        sc_call_guest(&ctx, addr);
        if (ctx.rsp != sp) die("__mod_init_func #" + std::to_string(idx) + ": pilha desequilibrada");
        ++done;
    });
    std::fprintf(stderr, "sc_simcity: %u/%u __mod_init_func em %.0f ms\n", done, total, ms_since(t_init));

    /* ---- argv na memória guest ---- */
    std::vector<std::string> args = {shadow_exe};
    for (const std::string &a : o.game_args) args.push_back(a);
    const uint64_t gargv = sc_guest_calloc(args.size() + 1, 8);
    for (size_t i = 0; i < args.size(); ++i) {
        const uint64_t s = sc_guest_malloc(args[i].size() + 1);
        std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(s)), args[i].c_str(), args[i].size() + 1);
        std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(gargv + 8 * i)), &s, 8);
    }

    /* ---- _main(argc, argv): EAMain → cSimCityApp::Init/Run/Shutdown ---- */
    set_progress("_main (EAMain → cSimCityApp::Init/Run/Shutdown)");
    const auto t_main = std::chrono::steady_clock::now();
    ctx.rdi = args.size();
    ctx.rsi = gargv;
    ctx.rax = 0;
    ctx.rsp = (ctx.rsp & ~uint64_t(15));
    const uint64_t sp = ctx.rsp;
    sc_call_guest(&ctx, loader->guest_to_host(kMain));
    if (ctx.rsp != sp) die("_main: pilha desequilibrada");
    const int rc = int(int32_t(ctx.rax));
    const double main_ms = ms_since(t_main);
    set_progress("relatório");

    /* ---- relatório ---- */
    const ScManualSdl3Stats s = sc_manual_sdl3_stats();
    const ScGlStats gs = sc_gl_real_stats();
    if (!o.gl_census_path.empty()) {
        const bool ok = sc_gl_real_write_census(o.gl_census_path);
        std::printf("gl.census=%s ok=%d\n", o.gl_census_path.c_str(), ok ? 1 : 0);
    }
    std::printf("simcity.main_rc=%d\n", rc);
    if (o.deterministic)
        std::printf("deterministic=sim (imagem 0x%" PRIx64 ", arena 0x%" PRIx64 ", pilha hint 0x%" PRIx64
                    ", 1 CPU) det_flushes=%" PRIu64 " det_clock_ns=%" PRIu64 "\n",
                    loader->base_host(), kDetArenaHint, kDetStackHint, g_det_flushes, sc_shims_det_clock_peek());
    else
        std::printf("deterministic=não\n");
    std::printf("simcity.main_ms=%.0f\n", main_ms);
    std::printf("simcity.total_ms=%.0f\n", ms_since(t_start));
    std::printf("canvas.initialized=%d window=%d overlay=%d\n", s.canvas_initialized, s.window_created, s.overlay_initialized);
    std::printf("gl.version=%s\ngl.renderer=%s\ngl.glsl=%s\n", s.gl_version.c_str(), s.gl_renderer.c_str(), s.glsl_version.c_str());
    std::printf("frames.ticks=%" PRIu64 " render_events=%" PRIu64 " game_swaps=%" PRIu64 " own_swaps=%" PRIu64
                " overlay_frames=%" PRIu64 "\n",
                s.ticks, s.render_events, s.game_swaps, s.own_swaps, s.overlay_frames);
    std::printf("frames.fps_avg=%.1f fps_avg_last60s=%.1f frame_ms_max=%.1f elapsed_s=%.2f\n", s.fps_avg, s.fps_avg_60s, s.frame_ms_max,
                s.elapsed_s);
    std::printf("gl.draw_calls_total=%" PRIu64 " last_frame=%" PRIu64 " max_frame=%" PRIu64 " frames_with_draws=%" PRIu64 "\n",
                gs.draw_calls, s.draw_calls_last_frame, s.draw_calls_max_frame, s.frames_with_draws);
    std::printf("gl.calls=%" PRIu64 " swaps=%" PRIu64 " errors=%" PRIu64 " last_error=0x%x fallback_noop=%" PRIu64
                " unsupported=%" PRIu64 "\n",
                gs.calls, gs.swap_count, gs.gl_errors, gs.last_gl_error, gs.fallback_noop_calls, gs.unsupported_calls);
    std::printf("input.events=%" PRIu64 " sdl_events=%" PRIu64 " ui_captured=%" PRIu64 " canvas_events=%" PRIu64 "\n", s.input_events,
                s.sdl_events, s.ui_captured_events, s.canvas_events);
    std::printf("quit=%d reason=%s\n", s.quit_requested, s.quit_reason.c_str());
    std::printf("loop.canvas_tick_calls=%" PRIu64 " frame_cap_ms=%d frame_cap_changes=%u vsync=%d gl_errors_frame_check=%" PRIu64 "\n",
                s.canvas_tick_calls, s.frame_cap_ms, s.frame_cap_changes, s.vsync ? 1 : 0, s.gl_errors_frame_check);
    if (s.flythrough.requested) {
        const ScFlythroughReport &f = s.flythrough;
        std::printf("flythrough.started=%d completed=%d load_timeout=%d start_after_boot_s=%.2f load_wait_s=%.2f\n", f.started,
                    f.completed, f.load_timeout, f.start_after_boot_s, f.load_wait_s);
        std::printf("flythrough.duration_s=%.0f elapsed_s=%.3f frames=%" PRIu64 " frame_cap_ms=%d\n", f.duration_s, f.elapsed_s, f.frames,
                    f.frame_cap_ms);
        std::printf("flythrough.fps_avg=%.2f fps_p1=%.2f fps_min=%.2f\n", f.fps_avg, f.fps_p1_low, f.fps_min);
        std::printf("flythrough.frame_ms_avg=%.2f p50=%.2f p99=%.2f max=%.2f\n", f.frame_ms_avg, f.frame_ms_p50, f.frame_ms_p99,
                    f.frame_ms_max);
        std::printf("flythrough.draw_calls_avg=%.1f min=%" PRIu64 " max=%" PRIu64 "\n", f.draw_calls_avg, f.draw_calls_min,
                    f.draw_calls_max);
        std::printf("flythrough.gl_errors=%" PRIu64 " (jogo %" PRIu64 ", dreno por frame %" PRIu64 ") last=0x%x input_events=%" PRIu64 "\n",
                    f.gl_errors_game + f.gl_errors_frame, f.gl_errors_game, f.gl_errors_frame, f.last_gl_error, f.input_events);
        for (const std::string &p : f.screenshots) {
            if (!o.no_png && exists(p)) ppm_to_png(p);
            std::printf("flythrough.screenshot=%s%s\n", p.c_str(), exists(p) ? "" : " (não gravado)");
        }
        if (!f.csv.empty()) std::printf("flythrough.csv=%s\n", f.csv.c_str());
        std::printf("flythrough.gate_30fps=%s\n", f.completed && f.fps_avg >= 30.0 ? "PASSA" : "NÃO PASSA");
    }
    if (s.screenshot_written)
        std::printf("screenshot=%s nonblack=%" PRIu64 "/%" PRIu64 " (%.1f%%) unique_colors=%" PRIu64 " mean_luma=%.1f overlay=%s\n",
                    s.screenshot_file.c_str(), s.screenshot_nonblack, s.screenshot_pixels,
                    s.screenshot_pixels ? 100.0 * double(s.screenshot_nonblack) / double(s.screenshot_pixels) : 0.0,
                    s.screenshot_unique_colors, s.screenshot_mean_luma, s.screenshot_overlay_file.c_str());
    else if (!o.screenshot.empty())
        std::printf("screenshot=não gravado\n");
    std::printf("city.requests=%d status=%s\n", s.city_load_requests, s.city_load_status.c_str());
    std::printf("webview.calls=%" PRIu64 " dlsym_neutral=%" PRIu64 "\n", s.webview_calls, sc_shims_dlsym_neutral_calls_total());
#if defined(SC_HAVE_ULTRALIGHT)
    {
        const ScUltralightStats u = sc_ultralight_stats();
        std::printf("ultralight.enabled=%d views=%" PRIu64 " child_views=%" PRIu64 " updates=%" PRIu64 " image_updates=%" PRIu64
                    " input_events=%" PRIu64 "\n",
                    u.enabled ? 1 : 0, u.views_created, u.child_views, u.frames_updated, u.image_updates, u.input_events);
        std::printf("ultralight.client_calls=%" PRIu64 " unhandled=%" PRIu64 " js_evals=%" PRIu64 " js_calls=%" PRIu64
                    " console=%" PRIu64 " console_errors=%" PRIu64 " fs_opened=%" PRIu64 " fs_missing=%" PRIu64 " unknown_slots=%" PRIu64
                    " main_url=%s\n",
                    u.client_calls, u.client_calls_unhandled, u.js_evals, u.js_calls, u.console_messages, u.console_errors, u.fs_opened,
                    u.fs_missing, u.unknown_slot_calls, u.main_url.c_str());
    }
#else
    std::printf("ultralight.enabled=0 (sem SDK no build)\n");
#endif
    if (!o.no_audio) {
        const ScAudioSdl3Stats as = sc_audio_sdl3_stats();
        std::printf("audio.driver=%s graphs_running=%u guest_calls=%" PRIu64 " frames=%" PRIu64 " errors=%" PRIu64 "\n",
                    sc_audio_sdl3_driver().c_str(), as.graphs_running, as.guest_calls, as.frames_rendered, as.guest_errors);
    }
    std::fflush(stdout);

    /* Sem destrutores estáticos/atexit guest (threads guest podem continuar vivas): fecha janela e
     * áudio e sai. */
    sc_cov_dump();
    if (!o.no_audio) sc_audio_sdl3_shutdown();
    sc_manual_sdl3_shutdown();
    std::fflush(stderr);
    std::_Exit(s.ticks > 0 || rc == 0 ? 0 : 1);
}
