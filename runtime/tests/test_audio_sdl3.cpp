// test_audio_sdl3 — Fase 4 (D8): áudio Wwise → SDL3 (runtime/src/shims/sc_shims_audio_sdl3.cpp).
//
// Carrega o SimCitysub real (ScLoader + ScRuntime, faixa de imports real), registra 100% dos shims
// headless e por cima os 19 de áudio SDL3; confere 19/19 contra out/phase0/imports.tsv. Depois roda
// a sequência EXATA do CAkSinkCoreAudio::Init (0x1004f9cf0) + Play (0x1004fa400) + Term (0x1004fab30)
// pelos slots de import, com uma "função guest" de render (formato do código levantado: lê SysV do
// CpuCtx, emula o `ret`) que preenche senoides conhecidas no AudioBufferList e, como o InputProc
// real, chama pthread_mutex_lock/unlock pela faixa de imports. Com silent_device = true (driver
// "dummy" do SDL3: mesma thread de dispositivo e mesmo callback, sem alto-falante) o tap de inspeção
// captura os frames enviados a SDL_PutAudioStreamData, comparados bit a bit com a senoide esperada.
//
// Cenários: (1) Wwise float32 não intercalado 48 kHz estéreo, restart e Term; (2) render callback
// direto na unidade de saída (kAudioUnitProperty_SetRenderCallback) com int16 intercalado e
// DisposeAUGraph com o grafo rodando; (3) OSStatus de erro → silêncio; (4) AUGraphStop de dentro do
// próprio render (sem deadlock); (5) handles destruídos e erros de API.
//
// Uso: test_audio_sdl3 [SimCitysub] [fixups.bin]
#include <pthread.h>
#include <unistd.h>

#include <atomic>
#include <chrono>
#include <cinttypes>
#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <memory>
#include <set>
#include <sstream>
#include <string>
#include <thread>
#include <vector>

#include "sc_audio_sdl3.h"
#include "sc_loader.h"
#include "sc_runtime.h"
#include "sc_shims.h"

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

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;
const char *g_phase0 = SC_TEST_PHASE0_DIR;
constexpr uint64_t kRet = 0x5C5C000000000000ull;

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
constexpr uint32_t fourcc(const char (&s)[5]) {
    return (uint32_t(uint8_t(s[0])) << 24) | (uint32_t(uint8_t(s[1])) << 16) | (uint32_t(uint8_t(s[2])) << 8) |
           uint32_t(uint8_t(s[3]));
}

struct Env {
    std::unique_ptr<ScLoader> l;
    std::unique_ptr<ScRuntime> rt;
    std::unique_ptr<ScVirtualStack> st;
    std::vector<ScFn> text;
    std::vector<ScUnalignedEntry> un;
    ScDataResolver resolver;
    bool all_registered = false;
    std::string register_err;
};
Env g;
CpuCtx g_main;
pthread_t g_main_thread;

void unaligned_dummy(CpuCtx *) { std::abort(); }

uint64_t imp(const char *name) {
    for (uint32_t id = 0; id < g.l->import_count(); ++id)
        if (!g.l->import_is_data(id) && g.l->import_name(id) == name) return g.l->import_slot_host(id);
    std::fprintf(stderr, "import %s inexistente\n", name);
    std::exit(1);
}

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
    c.rsp = (g.st->top() - 16384) & ~uint64_t(15);
}

/* "call" guest pela faixa de imports, com até 7 inteiros (o 7º na pilha, acima do retorno). */
uint64_t callr(const char *name, std::initializer_list<uint64_t> gp, float xmm0 = 0.0f) {
    CpuCtx c;
    reset_ctx(c);
    uint64_t *regs[6] = {&c.rdi, &c.rsi, &c.rdx, &c.rcx, &c.r8, &c.r9};
    size_t i = 0;
    std::vector<uint64_t> stack;
    for (uint64_t v : gp) {
        if (i < 6) *regs[i] = v;
        else stack.push_back(v);
        ++i;
    }
    c.rsp -= 16 * ((stack.size() + 1) / 2);
    for (size_t k = 0; k < stack.size(); ++k) st<uint64_t>(c.rsp + 8 * k, stack[k]);
    std::memcpy(&c.xmm[0], &xmm0, 4);
    const uint64_t rsp = c.rsp;
    sc_push64(&c, kRet);
    sc_dispatch(&c, imp(name));
    CHECK_EQ(c.rsp, rsp);
    return c.rax;
}
int32_t callst(const char *name, std::initializer_list<uint64_t> gp, float xmm0 = 0.0f) {
    return static_cast<int32_t>(static_cast<uint32_t>(callr(name, gp, xmm0)));
}

/* Chamada guest→import de dentro de uma "função guest" (preserva o rsp do chamador). */
uint64_t inner_call(CpuCtx *c, const char *name, uint64_t rdi) {
    const uint64_t rsp = c->rsp;
    c->rsp = (c->rsp - 64) & ~uint64_t(15);
    c->rdi = rdi;
    sc_push64(c, kRet);
    sc_dispatch(c, imp(name));
    const uint64_t r = c->rax;
    c->rsp = rsp;
    return r;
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
        std::string col;
        while (std::getline(ss, col, '\t')) cols.push_back(col);
        if (!cols.empty()) rows.push_back(cols);
    }
    return rows;
}

/* ---- "funções guest" de render ------------------------------------------------------------------- */

constexpr double kRate = 48000.0;
constexpr double kTwoPi = 6.283185307179586476925286766559;
/* Canal 0: 0,5·sen(2π·440·n/48000); canal 1: 0,25·sen(2π·660·n/48000). */
float sine_value(uint32_t ch, uint64_t n) {
    const double f = ch == 0 ? 440.0 : 660.0, amp = ch == 0 ? 0.5 : 0.25;
    return static_cast<float>(amp * std::sin(kTwoPi * f * static_cast<double>(n) / kRate));
}
int16_t sine_i16(uint32_t ch, uint64_t n) { return static_cast<int16_t>(std::lround(sine_value(ch, n) * 32767.0f)); }

constexpr uint64_t kRefcon = 0xC0FFEE0000AC51CBull; /* "this" do CAkSinkCoreAudio */

struct RenderLog {
    std::atomic<uint64_t> calls{0}, frames{0};
    std::atomic<uint64_t> bad_abi{0}, bad_abl{0}, bad_ts{0}, bad_thread{0}, bad_stack{0}, bad_mutex{0};
    std::atomic<uint64_t> max_frames{0}, min_frames{~uint64_t(0)};
    std::atomic<uint64_t> stack_size{0};
    std::atomic<int32_t> status{0};        /* OSStatus devolvido */
    std::atomic<uint64_t> stop_graph{0};   /* != 0: chama AUGraphStop(graph) de dentro do render */
    std::atomic<uint64_t> inner_stop_rc{~uint64_t(0)};
    uint64_t counter = 0;    /* só na thread de áudio */
    double expect_ts = 0.0;  /* mSampleTime esperado: contínuo dentro de uma execução, 0 ao (re)iniciar */
    std::set<uint64_t> threads;
    std::atomic<uint64_t> thread_count{0};
    void reset() {
        calls = frames = bad_abi = bad_abl = bad_ts = bad_thread = bad_stack = bad_mutex = 0;
        max_frames = 0;
        min_frames = ~uint64_t(0);
        status = 0;
        stop_graph = 0;
        inner_stop_rc = ~uint64_t(0);
        counter = 0;
        expect_ts = 0.0;
        threads.clear();
        thread_count = 0;
    }
};
RenderLog g_r;
alignas(16) uint8_t g_guest_mutex[64]; /* pthread_mutex_t x86_64 (64 B), inicializado pelo shim */

/* Confere o contrato D4/D6 na entrada e devolve false se algo estiver errado. */
bool check_entry(CpuCtx *c) {
    bool ok = true;
    if ((c->rsp & 15) != 8 || ld<uint64_t>(c->rsp) != kScGuestReturnSentinel) ok = false;
    if (c->mxcsr != 0x1F80 || c->image_base_host != P<uint8_t>(g.l->base_host())) ok = false;
    if (c->rdi != kRefcon || c->rcx != 0) ok = false;
    if (!ok) ++g_r.bad_abi;
    if (pthread_equal(pthread_self(), g_main_thread)) ++g_r.bad_thread;
    const uint64_t me = A(pthread_self());
    if (g_r.threads.insert(me).second) ++g_r.thread_count;
    return ok;
}

/* OSStatus/int de 32 bits devolvido em eax. */
uint64_t callee_status(uint64_t v) { return static_cast<uint32_t>(v); }

/* Como o CAkSinkCoreAudio::InputProc: lock do mutex do sink pela faixa de imports + pilha guest. */
void wwise_like_prologue(CpuCtx *c) {
    const CpuCtx saved = *c;
    if (callee_status(inner_call(c, "_pthread_mutex_lock", A(g_guest_mutex))) != 0) ++g_r.bad_mutex;
    const uint64_t self = inner_call(c, "_pthread_self", 0);
    const uint64_t top = inner_call(c, "_pthread_get_stackaddr_np", self);
    const uint64_t size = inner_call(c, "_pthread_get_stacksize_np", self);
    g_r.stack_size = size;
    if (size != ScVirtualStack::kDefaultSize || !(saved.rsp < top && saved.rsp > top - size)) ++g_r.bad_stack;
    if (callee_status(inner_call(c, "_pthread_mutex_unlock", A(g_guest_mutex))) != 0) ++g_r.bad_mutex;
    if (const uint64_t gr = g_r.stop_graph.exchange(0)) g_r.inner_stop_rc = callee_status(inner_call(c, "_AUGraphStop", gr));
    const uint64_t rsp = c->rsp;
    *c = saved;
    c->rsp = rsp;
}

/* OSStatus InputProc(void *inRefCon, AudioUnitRenderActionFlags *ioActionFlags,
 *                    const AudioTimeStamp *inTimeStamp, UInt32 inBusNumber, UInt32 inNumberFrames,
 *                    AudioBufferList *ioData) — float32 NÃO intercalado (StreamFormat do Wwise, 0x29). */
void guest_render_f32_ni(CpuCtx *c) {
    check_entry(c);
    const uint64_t flags = c->rsi, ts = c->rdx, abl = c->r9;
    const uint32_t frames = static_cast<uint32_t>(c->r8);
    wwise_like_prologue(c);
    if (!flags || ld<uint32_t>(flags) != 0) ++g_r.bad_abi;
    const double t = ld<double>(ts);
    if ((t != g_r.expect_ts && t != 0.0) || (ld<uint32_t>(ts + 56) & 1u) == 0) ++g_r.bad_ts;
    g_r.expect_ts = t + frames;
    const uint32_t nbuf = ld<uint32_t>(abl);
    if (nbuf != 2) ++g_r.bad_abl;
    for (uint32_t b = 0; b < nbuf && b < 2; ++b) {
        const uint64_t e = abl + 8 + 16 * b; /* mBuffers[b]: +0 mNumberChannels, +4 mDataByteSize, +8 mData */
        if (ld<uint32_t>(e) != 1 || ld<uint32_t>(e + 4) != frames * 4 || ld<uint64_t>(e + 8) == 0) {
            ++g_r.bad_abl;
            continue;
        }
        const uint64_t data = ld<uint64_t>(e + 8);
        for (uint32_t i = 0; i < frames; ++i) {
            if (ld<float>(data + 4ull * i) != 0.0f) ++g_r.bad_abl; /* o shim entrega o buffer zerado */
            st<float>(data + 4ull * i, sine_value(b, g_r.counter + i));
        }
    }
    g_r.counter += frames;
    g_r.frames += frames;
    ++g_r.calls;
    if (frames > g_r.max_frames) g_r.max_frames = frames;
    if (frames < g_r.min_frames) g_r.min_frames = frames;
    c->rax = static_cast<uint32_t>(g_r.status.load());
    c->rsp += 8;
}

/* Mesmo protótipo, int16 INTERCALADO num único AudioBuffer (render callback da unidade de saída). */
void guest_render_i16_il(CpuCtx *c) {
    check_entry(c);
    const uint64_t abl = c->r9;
    const uint32_t frames = static_cast<uint32_t>(c->r8);
    wwise_like_prologue(c);
    if (ld<uint32_t>(abl) != 1 || ld<uint32_t>(abl + 8) != 2 || ld<uint32_t>(abl + 12) != frames * 4) {
        ++g_r.bad_abl;
    } else {
        const uint64_t data = ld<uint64_t>(abl + 16);
        for (uint32_t i = 0; i < frames; ++i)
            for (uint32_t ch = 0; ch < 2; ++ch) st<int16_t>(data + 4ull * i + 2ull * ch, sine_i16(ch, g_r.counter + i));
    }
    g_r.counter += frames;
    g_r.frames += frames;
    ++g_r.calls;
    c->rax = static_cast<uint32_t>(g_r.status.load());
    c->rsp += 8;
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
    g_main_thread = pthread_self();
    return true;
}

ScAudioSdl3Config test_cfg() {
    ScAudioSdl3Config c;
    c.silent_device = true;
    c.sample_rate = 48000;
    c.channels = 2;
    c.device_sample_frames = 512;
    c.max_pull_frames = 1024;
    c.tap_frames = 1u << 16;
    return c;
}

void drain_tap() {
    std::vector<float> junk(4096 * 2);
    while (sc_audio_sdl3_tap_read(junk.data(), 4096) > 0) {
    }
}

/* ---- 19/19 -------------------------------------------------------------------------------------- */

void test_registration() {
    CHECK(g.all_registered);
    if (!g.all_registered) std::fprintf(stderr, "headless: %s\n", g.register_err.c_str());
    std::string err;
    const bool ok = sc_register_audio_sdl3_shims(*g.rt, test_cfg(), &err);
    CHECK(ok);
    if (!ok) std::fprintf(stderr, "%s\n", err.c_str());

    // os 19 de out/phase0/imports.tsv (AudioToolbox 11 + AudioUnit 4 + CoreAudio 4)
    std::set<std::string> tsv;
    int n_tb = 0, n_au = 0, n_ca = 0;
    for (const auto &r : read_tsv(std::string(g_phase0) + "/imports.tsv")) {
        if (r.size() < 3 || r[2] != "funcao") continue;
        if (r[1] == "AudioToolbox") ++n_tb;
        else if (r[1] == "AudioUnit") ++n_au;
        else if (r[1] == "CoreAudio") ++n_ca;
        else continue;
        tsv.insert(r[0]);
    }
    CHECK_EQ(n_tb, 11);
    CHECK_EQ(n_au, 4);
    CHECK_EQ(n_ca, 4);
    std::set<std::string> ours;
    for (std::string_view s : sc_audio_sdl3_import_names()) ours.insert(std::string(s));
    CHECK_EQ(ours.size(), size_t(19));
    CHECK(ours == tsv);

    int registered = 0;
    for (std::string_view s : sc_audio_sdl3_import_names()) {
        const std::string name(s);
        const int64_t slot = g.rt->import_slot_of(imp(name.c_str()));
        CHECK(slot >= 0);
        const ScFn now = slot >= 0 ? g.rt->import_shim(static_cast<uint32_t>(slot)) : nullptr;
        const ScFn audio = sc_audio_sdl3_find(name);
        const ScFn headless = sc_shims_find(name);
        CHECK(audio != nullptr && headless != nullptr && audio != headless);
        if (now == audio) ++registered;
        else std::fprintf(stderr, "FALHOU: %s não aponta para o shim SDL3\n", name.c_str());
    }
    CHECK_EQ(registered, 19);
    CHECK(sc_shims_unregistered_imports(*g.rt).empty());
    std::printf("  imports de áudio SDL3: %d/19 registrados (AudioToolbox %d, AudioUnit %d, CoreAudio %d)\n", registered, n_tb, n_au, n_ca);

    // configuração inválida
    ScAudioSdl3Config bad = test_cfg();
    bad.channels = 0;
    CHECK(!sc_register_audio_sdl3_shims(*g.rt, bad, &err));
    CHECK(sc_register_audio_sdl3_shims(*g.rt, test_cfg(), &err));
}

/* ---- cenário 1: CAkSinkCoreAudio::Init/Play/Term exatos, float32 não intercalado ----------------- */

struct WwiseSink {
    uint64_t graph = 0;
    int32_t out_node = 0, mix_node = 0;
    uint64_t out_unit = 0, mix_unit = 0;
    uint32_t device = 0;
};

/* CAkSinkCoreAudio::Init (0x1004f9cf0) + SetupStreamFormat (0x1004fa690), na ordem do binário. */
bool wwise_init(WwiseSink &s, uint64_t input_proc) {
    bool ok = true;
    auto need = [&](int32_t st, const char *what) {
        if (st != 0) {
            std::fprintf(stderr, "FALHOU: %s → %d\n", what, st);
            ok = false;
        }
        CHECK_EQ(st, 0);
    };
    need(callst("_NewAUGraph", {A(&s.graph)}), "NewAUGraph");
    need(callst("_AUGraphOpen", {s.graph}), "AUGraphOpen");
    const uint32_t out_desc[5] = {fourcc("auou"), fourcc("ahal"), fourcc("appl"), 0, 0};
    need(callst("_AUGraphAddNode", {s.graph, A(out_desc), A(&s.out_node)}), "AUGraphAddNode(auou/ahal)");
    need(callst("_AUGraphNodeInfo", {s.graph, uint64_t(s.out_node), 0, A(&s.out_unit)}), "AUGraphNodeInfo(out)");
    const uint32_t mix_desc[5] = {fourcc("aumx"), fourcc("mxmx"), fourcc("appl"), 0, 0};
    need(callst("_AUGraphAddNode", {s.graph, A(mix_desc), A(&s.mix_node)}), "AUGraphAddNode(aumx/mxmx)");
    uint32_t desc_back[5] = {};
    need(callst("_AUGraphNodeInfo", {s.graph, uint64_t(s.mix_node), A(desc_back), A(&s.mix_unit)}), "AUGraphNodeInfo(mix)");
    CHECK(std::memcmp(desc_back, mix_desc, sizeof mix_desc) == 0);
    CHECK(s.out_unit != 0 && s.mix_unit != 0 && s.out_unit != s.mix_unit);

    // thePropertyAddress {'dOut','glob',0} (0x100e0a984) no kAudioObjectSystemObject
    const uint32_t dout[3] = {fourcc("dOut"), fourcc("glob"), 0};
    uint32_t sz = 4;
    need(callst("_AudioObjectGetPropertyData", {1, A(dout), 0, 0, A(&sz), A(&s.device)}), "GetPropertyData(dOut)");
    CHECK_EQ(sz, 4u);
    CHECK(s.device != 0);
    // kAudioHardwarePropertyRunLoop = NULL
    const uint32_t rnlp[3] = {fourcc("rnlp"), fourcc("glob"), 0};
    uint64_t null_rl = 0;
    need(callst("_AudioObjectSetPropertyData", {1, A(rnlp), 0, 0, 8, A(&null_rl)}), "SetPropertyData(rnlp)");
    // AudioDeviceSetProperty(device, NULL, 0, 0, 'nsrt', 8, &48000.0) — 7º argumento na pilha
    const double rate = 48000.0;
    (void)callst("_AudioDeviceSetProperty", {s.device, 0, 0, 0, fourcc("nsrt"), 8, A(&rate)});
    // kAudioOutputUnitProperty_CurrentDevice (2000) na unidade de saída
    need(callst("_AudioUnitSetProperty", {s.out_unit, 2000, 0, 0, A(&s.device), 4}), "SetProperty(CurrentDevice)");
    // CAkSink::ProbeUserSpeakerSetup: 'srnd'/'outp' → AudioChannelLayout (tag estéreo → máscara 0x3)
    const uint32_t srnd[3] = {fourcc("srnd"), fourcc("outp"), 0};
    uint32_t lsz = 0;
    need(callst("_AudioObjectGetPropertyDataSize", {s.device, A(srnd), 0, 0, A(&lsz)}), "GetPropertyDataSize(srnd)");
    CHECK(lsz >= 12);
    std::vector<uint8_t> layout(lsz + 16, 0xAB);
    need(callst("_AudioObjectGetPropertyData", {s.device, A(srnd), 0, 0, A(&lsz), A(layout.data())}), "GetPropertyData(srnd)");
    uint32_t tag = 0;
    std::memcpy(&tag, layout.data(), 4);
    CHECK_EQ(tag, 0x650002u); /* kAudioChannelLayoutTag_Stereo */
    // kAudioUnitProperty_ElementCount (11) do mixer: entrada popcount(0x3) = 2, saída this+0x90 = 2
    const uint32_t two = 2;
    (void)callst("_AudioUnitSetProperty", {s.mix_unit, 11, 1, 0, A(&two), 4});
    (void)callst("_AudioUnitSetProperty", {s.mix_unit, 11, 2, 0, A(&two), 4});
    // AURenderCallbackStruct { InputProc, this } na entrada 0 do mixer
    const uint64_t cb[2] = {input_proc, kRefcon};
    need(callst("_AUGraphSetNodeInputCallback", {s.graph, uint64_t(s.mix_node), 0, A(cb)}), "AUGraphSetNodeInputCallback");
    // SetupStreamFormat: { 48000, 'lpcm', 0x29, 4, 1, 4, ch, 32, 0 } — HAL entrada, mixer entrada/saída
    struct {
        double rate;
        uint32_t id, flags, bpp, fpp, bpf, ch, bits, res;
    } asbd{48000.0, fourcc("lpcm"), 0x29, 4, 1, 4, 2, 32, 0};
    static_assert(sizeof asbd == 40);
    (void)callst("_AudioUnitSetProperty", {s.out_unit, 8, 1, 0, A(&asbd), 40});
    (void)callst("_AudioUnitSetProperty", {s.mix_unit, 8, 1, 0, A(&asbd), 40});
    (void)callst("_AudioUnitSetProperty", {s.mix_unit, 8, 2, 0, A(&asbd), 40});
    need(callst("_AUGraphConnectNodeInput", {s.graph, uint64_t(s.mix_node), 0, uint64_t(s.out_node), 0}), "AUGraphConnectNodeInput");
    // SetChannelLayout: kAudioUnitProperty_AudioChannelLayout (19) na entrada do mixer
    uint8_t acl[0x34] = {};
    (void)callst("_AudioUnitSetProperty", {s.mix_unit, 19, 1, 0, A(acl), sizeof acl});
    need(callst("_AUGraphInitialize", {s.graph}), "AUGraphInitialize");
    // SetMatrixMixerVolumes: volume mestre (elemento 0xFFFFFFFF) e pontos de cruzamento
    need(callst("_AudioUnitSetParameter", {s.mix_unit, 0, 0, 0xFFFFFFFFu, 0}, 1.0f), "AudioUnitSetParameter(master)");
    need(callst("_AudioUnitSetParameter", {s.mix_unit, 0, 0, 0x00000000u, 0}, 1.0f), "AudioUnitSetParameter(0,0)");
    need(callst("_AudioUnitSetParameter", {s.mix_unit, 0, 0, 0x00010001u, 0}, 1.0f), "AudioUnitSetParameter(1,1)");
    return ok;
}

/* CAkSinkCoreAudio::Term (0x1004fab30). */
void wwise_term(WwiseSink &s) {
    CHECK_EQ(callst("_AUGraphStop", {s.graph}), 0);
    CHECK_EQ(callst("_AudioOutputUnitStop", {s.out_unit}), 0);
    CHECK_EQ(callst("_AudioUnitUninitialize", {s.out_unit}), 0);
    CHECK_EQ(callst("_AUGraphClose", {s.graph}), 0);
    CHECK_EQ(callst("_DisposeAUGraph", {s.graph}), 0);
}

bool compare_tap_sine_f32(size_t frames, const char *label) {
    std::vector<float> got(frames * 2);
    const size_t n = sc_audio_sdl3_tap_read(got.data(), frames);
    CHECK_EQ(n, frames);
    size_t mism = 0, nonfinite = 0;
    float peak = 0.0f;
    double energy0 = 0, energy1 = 0;
    for (size_t i = 0; i < n; ++i)
        for (uint32_t ch = 0; ch < 2; ++ch) {
            const float v = got[2 * i + ch];
            if (!std::isfinite(v)) ++nonfinite;
            peak = std::max(peak, std::fabs(v));
            (ch ? energy1 : energy0) += double(v) * v;
            const float e = sine_value(ch, i);
            if (std::memcmp(&v, &e, 4) != 0) {
                if (mism++ < 4) std::fprintf(stderr, "  %s: frame %zu canal %u: %.9g != %.9g\n", label, i, ch, double(v), double(e));
            }
        }
    CHECK_EQ(mism, size_t(0));
    CHECK_EQ(nonfinite, size_t(0));
    CHECK(peak <= 0.5f && peak > 0.49f);
    // RMS de uma senoide = amp/√2
    const double rms0 = std::sqrt(energy0 / double(n)), rms1 = std::sqrt(energy1 / double(n));
    CHECK(std::fabs(rms0 - 0.5 / std::sqrt(2.0)) < 1e-3);
    CHECK(std::fabs(rms1 - 0.25 / std::sqrt(2.0)) < 1e-3);
    std::printf("  %s: %zu frames bit a bit idênticos à senoide (440 Hz/0,5 + 660 Hz/0,25), pico %.6f, RMS %.6f/%.6f, NaN 0\n", label, n,
                double(peak), rms0, rms1);
    return mism == 0;
}

void test_wwise_f32_noninterleaved() {
    g_r.reset();
    drain_tap();
    CHECK_EQ(callst("_pthread_mutex_init", {A(g_guest_mutex), 0}), 0);
    const uint64_t proc = guest_slot("test::CAkSinkCoreAudio::InputProc", guest_render_f32_ni);
    WwiseSink s;
    if (!wwise_init(s, proc)) return;

    const ScAudioSdl3Stats before = sc_audio_sdl3_stats();
    const auto t0 = std::chrono::steady_clock::now();
    // CAkSinkCoreAudio::Play (0x1004fa400): AUGraphStart
    CHECK_EQ(callst("_AUGraphStart", {s.graph}), 0);
    CHECK_EQ(callst("_AUGraphStart", {s.graph}), 0); /* idempotente */
    CHECK(sc_audio_sdl3_driver() == "dummy");
    ScAudioSdl3Format f;
    CHECK(sc_audio_sdl3_last_format(&f));
    CHECK_EQ(f.sample_rate, 48000.0);
    CHECK_EQ(f.format_flags, 0x29u);
    CHECK(f.is_float && f.non_interleaved && !f.via_render_callback);
    CHECK_EQ(f.channels, 2u);
    CHECK_EQ(f.bits, 32u);
    CHECK_EQ(f.input_proc, proc);
    CHECK_EQ(f.input_refcon, kRefcon);

    constexpr size_t kFrames = 24000; /* 0,5 s em tempo real no driver dummy */
    const bool got = sc_audio_sdl3_wait_tap(kFrames, 10000);
    CHECK(got);
    const double ms = std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - t0).count();
    const ScAudioSdl3Stats mid = sc_audio_sdl3_stats();
    CHECK_EQ(mid.streams_open, 1u);
    CHECK_EQ(mid.graphs_running, 1u);
    CHECK(mid.sdl_callbacks > before.sdl_callbacks);
    CHECK(mid.guest_calls > before.guest_calls);

    // Term exato (AUGraphStop → AudioOutputUnitStop → AudioUnitUninitialize → AUGraphClose → Dispose),
    // mas antes um restart: Stop + Start de novo no mesmo grafo.
    CHECK_EQ(callst("_AUGraphStop", {s.graph}), 0);
    const uint64_t calls_after_stop = g_r.calls.load();
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    CHECK_EQ(g_r.calls.load(), calls_after_stop); /* nenhum render depois de AUGraphStop voltar */
    CHECK_EQ(sc_audio_sdl3_stats().streams_open, 0u);
    if (got) compare_tap_sine_f32(kFrames, "Wwise f32 não intercalado");
    CHECK_EQ(sc_audio_sdl3_stats().tap_dropped_frames, 0u);

    drain_tap();
    CHECK_EQ(callst("_AUGraphStart", {s.graph}), 0); /* restart */
    CHECK(sc_audio_sdl3_wait_tap(2048, 10000));
    wwise_term(s);
    const uint64_t calls_after_term = g_r.calls.load();
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    CHECK_EQ(g_r.calls.load(), calls_after_term);

    const ScAudioSdl3Stats after = sc_audio_sdl3_stats();
    CHECK_EQ(after.streams_open, 0u);
    CHECK_EQ(after.graphs_alive, 0u);
    CHECK_EQ(after.nonfinite_samples, 0u);
    CHECK_EQ(after.clipped_samples, 0u);
    CHECK_EQ(after.guest_errors, before.guest_errors);
    CHECK(after.audio_threads >= 1);
    CHECK_EQ(g_r.bad_abi.load(), 0u);
    CHECK_EQ(g_r.bad_abl.load(), 0u);
    CHECK_EQ(g_r.bad_ts.load(), 0u);
    CHECK_EQ(g_r.bad_thread.load(), 0u);
    CHECK_EQ(g_r.bad_stack.load(), 0u);
    CHECK_EQ(g_r.bad_mutex.load(), 0u);
    CHECK_EQ(g_r.stack_size.load(), uint64_t(ScVirtualStack::kDefaultSize));
    CHECK(g_r.max_frames.load() <= 1024);
    std::printf("  CAkSinkCoreAudio Init/Play/Term: %" PRIu64 " callbacks SDL3, %" PRIu64 " inputProc (%" PRIu64 "–%" PRIu64
                " frames), 1ª meta de %zu frames em %.0f ms, thread(s) de áudio %" PRIu64 ", pilha guest %" PRIu64 " MB, driver %s\n",
                after.sdl_callbacks - before.sdl_callbacks, g_r.calls.load(), g_r.min_frames.load(), g_r.max_frames.load(), kFrames, ms,
                g_r.thread_count.load(), g_r.stack_size.load() >> 20, sc_audio_sdl3_driver().c_str());
}

/* ---- cenário 2: render callback na unidade de saída, int16 intercalado, Dispose rodando ---------- */

void test_render_callback_i16_interleaved() {
    g_r.reset();
    drain_tap();
    const uint64_t proc = guest_slot("test::render_i16", guest_render_i16_il);
    uint64_t graph = 0, unit = 0;
    int32_t node = 0;
    CHECK_EQ(callst("_NewAUGraph", {A(&graph)}), 0);
    const uint32_t out_desc[5] = {fourcc("auou"), fourcc("def "), fourcc("appl"), 0, 0};
    CHECK_EQ(callst("_AUGraphAddNode", {graph, A(out_desc), A(&node)}), 0);
    CHECK_EQ(callst("_AUGraphOpen", {graph}), 0);
    CHECK_EQ(callst("_AUGraphNodeInfo", {graph, uint64_t(node), 0, A(&unit)}), 0);
    struct {
        double rate;
        uint32_t id, flags, bpp, fpp, bpf, ch, bits, res;
    } asbd{48000.0, fourcc("lpcm"), 0x4 | 0x8, 4, 1, 4, 2, 16, 0}; /* SignedInteger|Packed, intercalado */
    CHECK_EQ(callst("_AudioUnitSetProperty", {unit, 8, 1, 0, A(&asbd), 40}), 0);
    const uint32_t mfps = 256; /* kAudioUnitProperty_MaximumFramesPerSlice */
    CHECK_EQ(callst("_AudioUnitSetProperty", {unit, 14, 0, 0, A(&mfps), 4}), 0);
    const uint64_t cb[2] = {proc, kRefcon};
    CHECK_EQ(callst("_AudioUnitSetProperty", {unit, 23, 0, 0, A(cb), 16}), 0);
    CHECK_EQ(callst("_AUGraphStart", {graph}), int32_t(-10867)); /* kAudioUnitErr_Uninitialized */
    CHECK_EQ(callst("_AUGraphInitialize", {graph}), 0);
    CHECK_EQ(callst("_AUGraphStart", {graph}), 0);
    ScAudioSdl3Format f;
    CHECK(sc_audio_sdl3_last_format(&f));
    CHECK(f.via_render_callback && !f.is_float && !f.non_interleaved);
    CHECK_EQ(f.bits, 16u);

    constexpr size_t kFrames = 4800;
    const bool got = sc_audio_sdl3_wait_tap(kFrames, 10000);
    CHECK(got);
    // DisposeAUGraph com o grafo rodando: para (esperando o callback) e libera sem UAF
    CHECK_EQ(callst("_DisposeAUGraph", {graph}), 0);
    const uint64_t calls = g_r.calls.load();
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    CHECK_EQ(g_r.calls.load(), calls);
    CHECK_EQ(sc_audio_sdl3_stats().streams_open, 0u);
    CHECK(g_r.max_frames.load() <= 256);

    std::vector<float> v(kFrames * 2);
    const size_t n = sc_audio_sdl3_tap_read(v.data(), kFrames);
    CHECK_EQ(n, kFrames);
    size_t mism = 0;
    for (size_t i = 0; i < n; ++i)
        for (uint32_t ch = 0; ch < 2; ++ch) {
            const float e = float(sine_i16(ch, i)) * (1.0f / 32768.0f);
            if (v[2 * i + ch] != e && mism++ < 4)
                std::fprintf(stderr, "  i16: frame %zu canal %u: %.9g != %.9g\n", i, ch, double(v[2 * i + ch]), double(e));
        }
    CHECK_EQ(mism, size_t(0));
    CHECK_EQ(g_r.bad_abi.load(), 0u);
    CHECK_EQ(g_r.bad_abl.load(), 0u);
    CHECK_EQ(g_r.bad_stack.load(), 0u);
    // handle destruído
    CHECK_EQ(callst("_AUGraphStart", {graph}), -50);
    CHECK_EQ(callst("_AudioUnitSetProperty", {unit, 8, 1, 0, A(&asbd), 40}), -50);
    std::printf("  render callback (kAudioUnitProperty_SetRenderCallback) int16 intercalado: %zu frames exatos, Dispose rodando ok\n", n);
}

/* ---- cenário 3/4: OSStatus de erro → silêncio; AUGraphStop de dentro do render ------------------ */

void test_errors_and_inner_stop() {
    g_r.reset();
    drain_tap();
    const uint64_t proc = guest_slot("test::CAkSinkCoreAudio::InputProc", guest_render_f32_ni);
    WwiseSink s;
    if (!wwise_init(s, proc)) return;
    const uint64_t errs0 = sc_audio_sdl3_stats().guest_errors;
    g_r.status = -1;
    CHECK_EQ(callst("_AUGraphStart", {s.graph}), 0);
    CHECK(sc_audio_sdl3_wait_tap(2048, 10000));
    CHECK_EQ(callst("_AUGraphStop", {s.graph}), 0);
    std::vector<float> v(2048 * 2, 1.0f);
    CHECK_EQ(sc_audio_sdl3_tap_read(v.data(), 2048), size_t(2048));
    size_t nonzero = 0;
    for (float x : v) nonzero += x != 0.0f;
    CHECK_EQ(nonzero, size_t(0)); /* OSStatus != 0 → silêncio */
    CHECK(sc_audio_sdl3_stats().guest_errors > errs0);

    // AUGraphStop chamado pelo guest de dentro do render (thread de áudio): sem deadlock
    g_r.status = 0;
    drain_tap();
    CHECK_EQ(callst("_AUGraphStart", {s.graph}), 0);
    CHECK(sc_audio_sdl3_wait_tap(1024, 10000));
    g_r.stop_graph = s.graph;
    const auto t0 = std::chrono::steady_clock::now();
    while (g_r.inner_stop_rc.load() == ~uint64_t(0) && std::chrono::steady_clock::now() - t0 < std::chrono::seconds(5))
        std::this_thread::sleep_for(std::chrono::milliseconds(2));
    CHECK_EQ(g_r.inner_stop_rc.load(), 0u);
    std::this_thread::sleep_for(std::chrono::milliseconds(30));
    const uint64_t calls = g_r.calls.load();
    std::this_thread::sleep_for(std::chrono::milliseconds(60));
    CHECK(g_r.calls.load() <= calls + 1); /* no máximo o render em que o Stop aconteceu */
    wwise_term(s);
    CHECK_EQ(sc_audio_sdl3_stats().streams_open, 0u);
    std::printf("  OSStatus de erro → silêncio; AUGraphStop dentro do render → sem deadlock\n");
}

void test_api_errors() {
    CHECK_EQ(callst("_NewAUGraph", {0}), -50);
    CHECK_EQ(callst("_AUGraphOpen", {0x1234}), -50);
    CHECK_EQ(callst("_AUGraphStop", {0x1234}), -50);
    CHECK_EQ(callst("_DisposeAUGraph", {0x1234}), -50);
    uint64_t graph = 0;
    CHECK_EQ(callst("_NewAUGraph", {A(&graph)}), 0);
    CHECK_EQ(callst("_AUGraphNodeInfo", {graph, 77, 0, 0}), -10860);
    CHECK_EQ(callst("_AUGraphInitialize", {graph}), -10863); /* não aberto */
    CHECK_EQ(callst("_AUGraphOpen", {graph}), 0);
    CHECK_EQ(callst("_AUGraphInitialize", {graph}), 0);
    CHECK_EQ(callst("_AUGraphStart", {graph}), -10862); /* sem nó de saída */
    CHECK_EQ(callst("_DisposeAUGraph", {graph}), 0);
    const uint32_t nsrt[3] = {fourcc("nsrt"), fourcc("glob"), 0};
    double rate = 0;
    uint32_t sz = 8;
    CHECK_EQ(callst("_AudioObjectGetPropertyData", {0x5C, A(nsrt), 0, 0, A(&sz), A(&rate)}), 0);
    CHECK_EQ(rate, 48000.0);
    CHECK(callst("_AudioObjectGetPropertyData", {0x777, A(nsrt), 0, 0, A(&sz), A(&rate)}) != 0); /* objeto inválido */
}

} // namespace

int main(int argc, char **argv) {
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
#elif __has_feature(thread_sanitizer)
    const char *san = " +TSan";
#elif __has_feature(address_sanitizer)
    const char *san = " +ASan";
#else
    const char *san = "";
#endif
#else
    const char *san = "";
#endif
    std::printf("test_audio_sdl3 (%s%s)\n", arch, san);
    if (!setup_runtime()) {
        std::printf("FALHOU: runtime não carregou\n");
        return 1;
    }
    test_registration();
    test_wwise_f32_noninterleaved();
    test_render_callback_i16_interleaved();
    test_errors_and_inner_stop();
    test_api_errors();
    sc_audio_sdl3_shutdown();
    sc_audio_sdl3_shutdown(); /* idempotente */
    const ScAudioSdl3Stats s = sc_audio_sdl3_stats();
    CHECK_EQ(s.graphs_alive, 0u);
    CHECK_EQ(s.streams_open, 0u);
    std::printf("%d verificações, %d falhas\n", g_checks.load(), g_fail.load());
    return g_fail != 0;
}
