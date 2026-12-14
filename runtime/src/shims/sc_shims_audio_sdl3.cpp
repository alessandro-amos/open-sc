// sc_shims_audio_sdl3.cpp — Fase 4 (D8): os 19 imports de áudio do SimCitysub (AudioToolbox 11,
// AudioUnit 4, CoreAudio 4) sobre SDL3. Contrato e formato do Wwise em include/sc_audio_sdl3.h.
//
// Estrutura:
//   - Estado (grafos, unidades, HAL virtual) sob um mutex global `mu`, NUNCA mantido enquanto o
//     guest roda nem enquanto se espera o callback do SDL (o guest pode chamar estes shims de dentro
//     do render; parar um stream espera o callback em andamento).
//   - Player = um grafo em execução: fonte (inputProc/refcon/bus), StreamFormat do guest, buffers do
//     AudioBufferList e o SDL_AudioStream. O callback do SDL3 só toca o Player (por ponteiro bruto,
//     mantido vivo por shared_ptr até depois de SDL_DestroyAudioStream).
//   - Thread de áudio: CpuCtx + ScVirtualStack (8 MB) thread_local criados sob demanda (D4/D6).
#include <SDL3/SDL.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cinttypes>
#include <cmath>
#include <condition_variable>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <vector>

#include "sc_audio_sdl3.h"
#include "sc_eh.h"
#include "sc_loader.h"
#include "sc_shims_common.h"

namespace {

using sc_shim::a0;
using sc_shim::a1;
using sc_shim::a2;
using sc_shim::a3;
using sc_shim::a4;
using sc_shim::a5;
using sc_shim::i32;
using sc_shim::load;
using sc_shim::ptr;
using sc_shim::store;
using sc_shim::u32;
using Lock = std::lock_guard<std::mutex>;

/* ---- constantes CoreAudio ----------------------------------------------------------------------- */

constexpr uint32_t fourcc(const char (&s)[5]) {
    return (uint32_t(uint8_t(s[0])) << 24) | (uint32_t(uint8_t(s[1])) << 16) | (uint32_t(uint8_t(s[2])) << 8) |
           uint32_t(uint8_t(s[3]));
}

constexpr int32_t kNoErr = 0;
constexpr int32_t kParamErr = -50;
constexpr int32_t kAudioUnitErr_InvalidProperty = -10879;
constexpr int32_t kAudioUnitErr_InvalidPropertyValue = -10851;
constexpr int32_t kAudioUnitErr_FormatNotSupported = -10868;
constexpr int32_t kAudioUnitErr_Uninitialized = -10867;
constexpr int32_t kAUGraphErr_NodeNotFound = -10860;
constexpr int32_t kAUGraphErr_InvalidConnection = -10861;
constexpr int32_t kAUGraphErr_OutputNodeErr = -10862;
constexpr int32_t kAUGraphErr_CannotDoInCurrentContext = -10863;
constexpr int32_t kAudioHardwareBadObjectError = static_cast<int32_t>(fourcc("!obj"));

constexpr uint32_t kAudioUnitProperty_StreamFormat = 8;
constexpr uint32_t kAudioUnitProperty_ElementCount = 11;
constexpr uint32_t kAudioUnitProperty_MaximumFramesPerSlice = 14;
constexpr uint32_t kAudioUnitProperty_AudioChannelLayout = 19;
constexpr uint32_t kAudioUnitProperty_SetRenderCallback = 23;
constexpr uint32_t kAudioOutputUnitProperty_CurrentDevice = 2000;

constexpr uint32_t kAudioUnitScope_Global = 0;
constexpr uint32_t kAudioUnitScope_Input = 1;
constexpr uint32_t kAudioUnitScope_Output = 2;

constexpr uint32_t kFmtFlagIsFloat = 1u << 0;
constexpr uint32_t kFmtFlagIsBigEndian = 1u << 1;
constexpr uint32_t kFmtFlagIsSignedInteger = 1u << 2;
constexpr uint32_t kFmtFlagIsNonInterleaved = 1u << 5;

constexpr uint32_t kAudioObjectSystemObject = 1;
constexpr uint32_t kVirtualAudioDevice = 0x5C; /* mesmo ID da Fase 3 */

constexpr uint32_t kChannelLayoutTag_Stereo = (101u << 16) | 2;  /* 0x650002 */
constexpr uint32_t kChannelLayoutTag_AU_5_1 = (121u << 16) | 6;  /* 0x790006: CAkSink → máscara 0x3F */

constexpr uint32_t kMaxGuestChannels = 64;
constexpr uint32_t kHardMaxPull = 4096;
constexpr uint32_t kComponentTypeOutput = fourcc("auou");

/* AudioStreamBasicDescription (40 B, igual em x86_64 e arm64). */
struct Asbd {
    double rate;
    uint32_t format_id, format_flags, bytes_per_packet, frames_per_packet, bytes_per_frame, channels, bits, reserved;
};
static_assert(sizeof(Asbd) == 40, "AudioStreamBasicDescription");

/* AudioTimeStamp (64 B): mSampleTime f64, mHostTime u64, mRateScalar f64, mWordClockTime u64,
 * SMPTETime (24 B), mFlags u32, mReserved u32. */
constexpr size_t kAudioTimeStampSize = 64;
constexpr uint32_t kAudioTimeStampSampleTimeValid = 1u << 0;
constexpr uint32_t kAudioTimeStampRateScalarValid = 1u << 2;

constexpr std::string_view kNames[19] = {
    // AudioToolbox (11)
    "_NewAUGraph", "_DisposeAUGraph", "_AUGraphAddNode", "_AUGraphNodeInfo", "_AUGraphOpen", "_AUGraphInitialize",
    "_AUGraphStart", "_AUGraphStop", "_AUGraphClose", "_AUGraphConnectNodeInput", "_AUGraphSetNodeInputCallback",
    // AudioUnit (4)
    "_AudioUnitSetProperty", "_AudioUnitSetParameter", "_AudioUnitUninitialize", "_AudioOutputUnitStop",
    // CoreAudio (4)
    "_AudioObjectGetPropertyDataSize", "_AudioObjectGetPropertyData", "_AudioObjectSetPropertyData",
    "_AudioDeviceSetProperty"};

/* ---- estado ------------------------------------------------------------------------------------- */

struct Player;

struct Unit {
    uint32_t desc[5] = {};
    uint64_t graph = 0;
    int32_t node = 0;
    std::map<uint32_t, Asbd> in_fmt, out_fmt; /* por elemento */
    uint64_t render_proc = 0, render_refcon = 0;
    uint32_t current_device = 0;
    uint32_t in_elements = 1, out_elements = 1;
    uint32_t max_frames_per_slice = 0;
    uint64_t params_set = 0;
    bool initialized = false;
};

struct Node {
    uint32_t desc[5] = {};
    uint64_t unit = 0;
    uint64_t input_proc = 0, input_refcon = 0;
    uint32_t input_bus = 0;
    bool has_input_cb = false;
};

struct Conn {
    int32_t src;
    uint32_t src_out;
    int32_t dst;
    uint32_t dst_in;
};

struct Graph {
    int32_t next_node = 0;
    bool open = false, initialized = false, running = false;
    std::map<int32_t, Node> nodes;
    std::vector<Conn> conns;
    std::shared_ptr<Player> player;
};

struct Player {
    uint64_t proc = 0, refcon = 0;
    uint32_t bus = 0;
    Asbd fmt{};
    uint32_t in_ch = 0, sample_bytes = 0;
    bool non_interleaved = false, is_float = false;
    uint32_t out_ch = 0, max_pull = 0;
    bool silent_gain0 = false;
    SDL_AudioStream *stream = nullptr;
    std::atomic<bool> active{false};
    /* tocados só no callback (serializado pelo lock do stream) */
    double sample_time = 0;
    std::vector<uint64_t> data;  /* buffers do AudioBufferList (8 B de alinhamento) */
    std::vector<uint64_t> abl;   /* AudioBufferList: 8 + 16·nbuf bytes */
    uint64_t io_flags[1] = {0};
    uint64_t timestamp[kAudioTimeStampSize / 8] = {};
    std::vector<float> planar, out;
};

struct State {
    std::mutex mu;
    ScAudioSdl3Config cfg;
    bool configured = false;
    ScRuntime *rt = nullptr;
    uint64_t image_base = 0;
    std::map<uint64_t, std::unique_ptr<Graph>> graphs;
    std::map<uint64_t, std::unique_ptr<Unit>> units;
    double hw_rate_requested = 0;
    uint64_t run_loop = 0;
    bool have_last_fmt = false;
    ScAudioSdl3Format last_fmt;
    std::vector<std::shared_ptr<Player>> deferred; /* parados de dentro do próprio callback */
};
/* Intencionalmente sem destrutor: threads do SDL podem sobreviver aos estáticos no exit. */
State &S() {
    static State *s = new State;
    return *s;
}

struct Counters {
    std::atomic<uint64_t> sdl_callbacks{0}, sdl_bytes{0}, guest_calls{0}, guest_errors{0}, frames_rendered{0},
        frames_put{0}, nonfinite{0}, clipped{0}, audio_threads{0}, tap_dropped{0};
    std::atomic<uint32_t> streams_open{0};
};
Counters &C() {
    static Counters *c = new Counters;
    return *c;
}

/* SDL: referência do subsistema de áudio (só este módulo a devolve). */
struct SdlState {
    std::mutex mu;
    int refs = 0;
    std::string driver;
};
SdlState &SDLS() {
    static SdlState *s = new SdlState;
    return *s;
}

/* Tap de inspeção: guarda os PRIMEIROS frames (descarta os novos quando cheio), para o teste comparar
 * a partir da amostra 0 de forma determinística. */
struct Tap {
    std::mutex mu;
    std::condition_variable cv;
    std::vector<float> buf;
    size_t cap_frames = 0, channels = 0;
    size_t head = 0, count = 0; /* em frames */
};
Tap &TAP() {
    static Tap *t = new Tap;
    return *t;
}

void tap_configure(size_t frames, uint32_t channels) {
    Tap &t = TAP();
    Lock g(t.mu);
    if (t.cap_frames == frames && t.channels == channels) return;
    t.cap_frames = frames;
    t.channels = channels;
    t.buf.assign(frames * channels, 0.0f);
    t.head = t.count = 0;
}

void tap_push(const float *src, size_t frames) {
    Tap &t = TAP();
    {
        Lock g(t.mu);
        if (t.cap_frames == 0) return;
        const size_t room = t.cap_frames - t.count;
        const size_t n = std::min(room, frames);
        for (size_t i = 0; i < n; ++i) {
            const size_t slot = (t.head + t.count + i) % t.cap_frames;
            std::memcpy(&t.buf[slot * t.channels], src + i * t.channels, t.channels * sizeof(float));
        }
        t.count += n;
        if (n < frames) C().tap_dropped += frames - n;
    }
    t.cv.notify_all();
}

/* ---- utilidades --------------------------------------------------------------------------------- */

inline void ret_i32(CpuCtx *ctx, int32_t v) {
    ctx->rax = static_cast<uint32_t>(v);
    sc_shim::ret(ctx);
}

Graph *graph_of(uint64_t h) {
    auto it = S().graphs.find(h);
    return it == S().graphs.end() ? nullptr : it->second.get();
}
Unit *unit_of(uint64_t h) {
    auto it = S().units.find(h);
    return it == S().units.end() ? nullptr : it->second.get();
}

std::string fourcc_str(uint32_t v) {
    char s[5] = {char(v >> 24), char(v >> 16), char(v >> 8), char(v), 0};
    for (char &c : s)
        if (c && (c < 32 || c > 126)) c = '?';
    return s;
}

/* Formato suportado para o ioData: lpcm, little-endian, float32 / int16 / int32, packed. */
bool asbd_supported(const Asbd &a, uint32_t *sample_bytes) {
    if (a.format_id != fourcc("lpcm") || (a.format_flags & kFmtFlagIsBigEndian)) return false;
    if (a.channels == 0 || a.channels > kMaxGuestChannels || a.frames_per_packet != 1) return false;
    if (!(a.rate >= 8000.0 && a.rate <= 384000.0)) return false;
    const bool fl = (a.format_flags & kFmtFlagIsFloat) != 0;
    if (fl && a.bits != 32) return false;
    if (!fl && (!(a.format_flags & kFmtFlagIsSignedInteger) || (a.bits != 16 && a.bits != 32))) return false;
    const uint32_t sb = a.bits / 8;
    const bool ni = (a.format_flags & kFmtFlagIsNonInterleaved) != 0;
    if (a.bytes_per_frame != (ni ? sb : sb * a.channels)) return false;
    *sample_bytes = sb;
    return true;
}

/* ---- thread de áudio: CpuCtx + pilha guest sob demanda (D4/D6) ---------------------------------- */

struct AudioThreadGuest {
    std::unique_ptr<ScVirtualStack> stack;
    CpuCtx ctx{};
};
thread_local std::unique_ptr<AudioThreadGuest> t_guest;
thread_local const Player *t_in_callback = nullptr;

AudioThreadGuest *audio_thread_guest() {
    if (t_guest) return t_guest.get();
    std::string err;
    auto g = std::make_unique<AudioThreadGuest>();
    g->stack = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!g->stack) {
        sc_shim::log_once("audio-sdl3-stack", "audio SDL3: pilha guest da thread de áudio: %s (silêncio)", err.c_str());
        return nullptr;
    }
    g->ctx = CpuCtx{};
    g->ctx.mxcsr = SC_MXCSR_DEFAULT; /* D2: thread nova não herda MXCSR */
    g->ctx.x87_cw = SC_X87CW_DEFAULT;
    g->ctx.image_base_host = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(S().image_base));
    g->ctx.rsp = g->stack->top();
    /* pthread_get_stack*_np / fixed_compat_allocator::is_on_stack enxergam a pilha guest da thread */
    if (!sc_shims_thread_ctx()) sc_shims_bind_thread(&g->ctx, g->stack.get());
    t_guest = std::move(g);
    ++C().audio_threads;
    return t_guest.get();
}

/* ---- render: monta o AudioBufferList, chama inputProc e converte ------------------------------- */

void player_prepare(Player &p) {
    const size_t nbuf = p.non_interleaved ? p.in_ch : 1;
    p.abl.assign((8 + 16 * nbuf + 7) / 8, 0);
    p.data.assign((size_t(p.max_pull) * p.in_ch * p.sample_bytes + 7) / 8 + 2, 0);
    p.planar.assign(size_t(p.max_pull) * p.in_ch, 0.0f);
    p.out.assign(size_t(p.max_pull) * p.out_ch, 0.0f);
}

float sample_to_float(const Player &p, uint64_t addr) {
    if (p.is_float) return load<float>(addr);
    if (p.sample_bytes == 2) return float(load<int16_t>(addr)) * (1.0f / 32768.0f);
    return float(double(load<int32_t>(addr)) * (1.0 / 2147483648.0));
}

/* Converte frames × in_ch (planar) em frames × out_ch intercalado (ordem de canais do Wwise:
 * L R C LFE BL BR SL SR). */
void map_channels(Player &p, uint32_t frames) {
    const uint32_t ic = p.in_ch, oc = p.out_ch;
    const float *in = p.planar.data();
    float *out = p.out.data();
    constexpr float k = 0.70710678f;
    for (uint32_t i = 0; i < frames; ++i) {
        auto s = [&](uint32_t c) { return c < ic ? in[size_t(c) * frames + i] : 0.0f; };
        float *o = out + size_t(i) * oc;
        if (ic == oc) {
            for (uint32_t c = 0; c < oc; ++c) o[c] = s(c);
        } else if (ic == 1) {
            for (uint32_t c = 0; c < oc; ++c) o[c] = s(0);
        } else if (oc == 1) {
            o[0] = 0.5f * (s(0) + s(1));
        } else if (oc == 2) { /* downmix ITU sem LFE */
            o[0] = s(0) + k * s(2) + k * s(4) + k * s(6);
            o[1] = s(1) + k * s(2) + k * s(5) + k * s(7);
        } else {
            for (uint32_t c = 0; c < oc; ++c) o[c] = s(c);
        }
    }
    uint64_t nonfinite = 0, clipped = 0;
    for (size_t j = 0, n = size_t(frames) * oc; j < n; ++j) {
        if (!std::isfinite(out[j])) {
            out[j] = 0.0f;
            ++nonfinite;
        } else if (std::fabs(out[j]) > 1.0f) {
            ++clipped;
        }
    }
    if (nonfinite) C().nonfinite += nonfinite;
    if (clipped) C().clipped += clipped;
}

/* Uma chamada de inputProc para `frames` (≤ max_pull) e conversão para p.out. */
void render_once(Player &p, uint32_t frames) {
    const uint32_t nbuf = p.non_interleaved ? p.in_ch : 1;
    const uint32_t buf_bytes = p.non_interleaved ? frames * p.sample_bytes : frames * p.sample_bytes * p.in_ch;
    uint8_t *data = reinterpret_cast<uint8_t *>(p.data.data());
    std::memset(data, 0, size_t(frames) * p.in_ch * p.sample_bytes);
    const uint64_t abl = sc_shim::addr(p.abl.data());
    store<uint32_t>(abl, nbuf);
    store<uint32_t>(abl + 4, 0);
    for (uint32_t b = 0; b < nbuf; ++b) {
        const uint64_t e = abl + 8 + 16 * uint64_t(b);
        store<uint32_t>(e, p.non_interleaved ? 1u : p.in_ch);
        store<uint32_t>(e + 4, buf_bytes);
        store<uint64_t>(e + 8, sc_shim::addr(data + size_t(b) * buf_bytes));
    }
    p.io_flags[0] = 0;
    const uint64_t ts = sc_shim::addr(p.timestamp);
    std::memset(p.timestamp, 0, sizeof p.timestamp);
    store<double>(ts + 0, p.sample_time);
    store<double>(ts + 16, 1.0);
    store<uint32_t>(ts + 56, kAudioTimeStampSampleTimeValid | kAudioTimeStampRateScalarValid);

    bool ok = false;
    if (AudioThreadGuest *g = audio_thread_guest()) {
        CpuCtx &ctx = g->ctx;
        ctx.rsp = (g->stack->top() - 256) & ~uint64_t(15); /* alinhado antes do `call` (D6) */
        const uint64_t rsp0 = ctx.rsp;
        ctx.rdi = p.refcon;
        ctx.rsi = sc_shim::addr(p.io_flags);
        ctx.rdx = ts;
        ctx.rcx = p.bus;
        ctx.r8 = frames;
        ctx.r9 = abl;
        ctx.rax = 0;
        ++C().guest_calls;
        t_in_callback = &p;
        try {
            sc_call_guest(&ctx, p.proc);
            ok = true;
        } catch (const ScGuestExceptionHandle &e) {
            sc_shim::log_once("audio-sdl3-exc", "audio SDL3: exceção guest não capturada no inputProc (obj 0x%" PRIx64 ") → silêncio",
                              e.ex ? e.ex->obj : 0);
        } catch (...) {
            sc_shim::log_once("audio-sdl3-exc2", "audio SDL3: exceção host no inputProc → silêncio");
        }
        t_in_callback = nullptr;
        if (ok && ctx.rsp != rsp0) {
            sc_shim::log_once("audio-sdl3-rsp", "audio SDL3: inputProc desbalanceou rsp (0x%" PRIx64 " → 0x%" PRIx64 ")", rsp0, ctx.rsp);
            ok = false;
        }
        if (ok && i32(ctx.rax) != kNoErr) {
            sc_shim::log_once("audio-sdl3-status", "audio SDL3: inputProc devolveu OSStatus %d → silêncio", i32(ctx.rax));
            ok = false;
        }
    }
    if (!ok) ++C().guest_errors;

    /* Lê de volta o ioData (o render pode trocar mData/mDataByteSize, como no CoreAudio). */
    std::fill(p.planar.begin(), p.planar.begin() + ptrdiff_t(size_t(frames) * p.in_ch), 0.0f);
    if (ok) {
        const uint32_t nb = std::min(load<uint32_t>(abl), nbuf);
        for (uint32_t b = 0; b < nb; ++b) {
            const uint64_t e = abl + 8 + 16 * uint64_t(b);
            const uint32_t bytes = load<uint32_t>(e + 4);
            const uint64_t base = load<uint64_t>(e + 8);
            if (!base) continue;
            if (p.non_interleaved) {
                const uint32_t n = std::min(frames, bytes / p.sample_bytes);
                for (uint32_t i = 0; i < n; ++i) p.planar[size_t(b) * frames + i] = sample_to_float(p, base + uint64_t(i) * p.sample_bytes);
            } else {
                const uint32_t n = std::min(frames, bytes / (p.sample_bytes * p.in_ch));
                for (uint32_t i = 0; i < n; ++i)
                    for (uint32_t c = 0; c < p.in_ch; ++c)
                        p.planar[size_t(c) * frames + i] = sample_to_float(p, base + (uint64_t(i) * p.in_ch + c) * p.sample_bytes);
            }
        }
    }
    map_channels(p, frames);
    p.sample_time += frames;
    C().frames_rendered += frames;
}

/* Callback de stream do SDL3 (thread do dispositivo, stream travado). */
void SDLCALL stream_cb(void *userdata, SDL_AudioStream *stream, int additional_amount, int /*total_amount*/) {
    Player *p = static_cast<Player *>(userdata);
    ++C().sdl_callbacks;
    if (additional_amount <= 0) return;
    C().sdl_bytes += uint64_t(additional_amount);
    const uint32_t fb = p->out_ch * uint32_t(sizeof(float));
    uint32_t need = (uint32_t(additional_amount) + fb - 1) / fb;
    while (need > 0 && p->active.load(std::memory_order_acquire)) {
        const uint32_t n = std::min(need, p->max_pull);
        render_once(*p, n);
        if (!SDL_PutAudioStreamData(stream, p->out.data(), int(n * fb))) {
            sc_shim::log_once("audio-sdl3-put", "audio SDL3: SDL_PutAudioStreamData: %s", SDL_GetError());
            break;
        }
        tap_push(p->out.data(), n);
        C().frames_put += n;
        need -= n;
    }
}

/* ---- SDL: subsistema e streams ------------------------------------------------------------------ */

bool sdl_audio_acquire(const ScAudioSdl3Config &cfg, std::string *why) {
    SdlState &s = SDLS();
    Lock g(s.mu);
    if (s.refs > 0) return true;
    bool forced_dummy = false;
    if (!SDL_WasInit(SDL_INIT_AUDIO)) {
        if (cfg.silent_device) forced_dummy = SDL_SetHint(SDL_HINT_AUDIO_DRIVER, "dummy");
        if (cfg.device_sample_frames) SDL_SetHint(SDL_HINT_AUDIO_DEVICE_SAMPLE_FRAMES, std::to_string(cfg.device_sample_frames).c_str());
    }
    const bool ok = SDL_InitSubSystem(SDL_INIT_AUDIO);
    if (forced_dummy) SDL_ResetHint(SDL_HINT_AUDIO_DRIVER); /* o driver já foi escolhido */
    if (!ok) {
        *why = SDL_GetError();
        return false;
    }
    const char *d = SDL_GetCurrentAudioDriver();
    s.driver = d ? d : "";
    s.refs = 1;
    return true;
}

void sdl_audio_release() {
    SdlState &s = SDLS();
    Lock g(s.mu);
    if (s.refs == 0) return;
    s.refs = 0;
    SDL_QuitSubSystem(SDL_INIT_AUDIO);
}

bool player_open(Player &p, const ScAudioSdl3Config &cfg, std::string *why) {
    if (!sdl_audio_acquire(cfg, why)) return false;
    const SDL_AudioSpec dev{SDL_AUDIO_F32, int(p.out_ch), int(cfg.sample_rate)};
    SDL_AudioStream *s = SDL_OpenAudioDeviceStream(SDL_AUDIO_DEVICE_DEFAULT_PLAYBACK, &dev, stream_cb, &p);
    if (!s) {
        *why = SDL_GetError();
        return false;
    }
    const int guest_rate = int(std::lround(p.fmt.rate));
    if (guest_rate != int(cfg.sample_rate)) {
        const SDL_AudioSpec src{SDL_AUDIO_F32, int(p.out_ch), guest_rate};
        if (!SDL_SetAudioStreamFormat(s, &src, nullptr)) {
            *why = SDL_GetError();
            SDL_DestroyAudioStream(s);
            return false;
        }
    }
    if (cfg.silent_device && SDLS().driver != "dummy") {
        SDL_SetAudioStreamGain(s, 0.0f);
        p.silent_gain0 = true;
    }
    p.stream = s;
    p.active.store(true, std::memory_order_release);
    ++C().streams_open;
    if (!SDL_ResumeAudioStreamDevice(s)) {
        *why = SDL_GetError();
        p.active.store(false);
        SDL_DestroyAudioStream(s);
        p.stream = nullptr;
        --C().streams_open;
        return false;
    }
    return true;
}

/* Para o player: depois de voltar, o guest não é mais chamado por este stream. Nunca chamar com `mu`. */
void player_stop(const std::shared_ptr<Player> &p) {
    if (!p || !p->stream) {
        if (p) p->active.store(false);
        return;
    }
    if (t_in_callback == p.get()) {
        /* AUGraphStop de dentro do próprio render: não dá para esperar o callback em que estamos. */
        p->active.store(false, std::memory_order_release);
        Lock g(S().mu);
        S().deferred.push_back(p);
        return;
    }
    SDL_LockAudioStream(p->stream); /* espera um callback em andamento */
    p->active.store(false, std::memory_order_release);
    SDL_UnlockAudioStream(p->stream);
    SDL_DestroyAudioStream(p->stream); /* fecha o dispositivo aberto por SDL_OpenAudioDeviceStream */
    p->stream = nullptr;
    --C().streams_open;
}

void reap_deferred() {
    if (t_in_callback) return;
    std::vector<std::shared_ptr<Player>> v;
    {
        Lock g(S().mu);
        v.swap(S().deferred);
    }
    for (auto &p : v) player_stop(p);
}

/* ---- AudioToolbox (11) -------------------------------------------------------------------------- */

/* OSStatus NewAUGraph(AUGraph *outGraph) */
void s_NewAUGraph(CpuCtx *ctx) {
    if (!a0(ctx)) return ret_i32(ctx, kParamErr);
    auto g = std::make_unique<Graph>();
    const uint64_t h = sc_shim::addr(g.get());
    {
        Lock l(S().mu);
        S().graphs.emplace(h, std::move(g));
    }
    store<uint64_t>(a0(ctx), h);
    ret_i32(ctx, kNoErr);
}

/* Para o grafo `h` (se rodando) sem segurar `mu` durante a espera. */
int32_t graph_stop(uint64_t h) {
    std::shared_ptr<Player> p;
    {
        Lock l(S().mu);
        Graph *g = graph_of(h);
        if (!g) return kParamErr;
        g->running = false;
        p = std::move(g->player);
    }
    player_stop(p);
    reap_deferred();
    return kNoErr;
}

/* OSStatus DisposeAUGraph(AUGraph) */
void s_DisposeAUGraph(CpuCtx *ctx) {
    const uint64_t h = a0(ctx);
    if (graph_stop(h) != kNoErr) return ret_i32(ctx, kParamErr);
    {
        Lock l(S().mu);
        Graph *g = graph_of(h);
        if (g) {
            for (auto &kv : g->nodes) S().units.erase(kv.second.unit);
            S().graphs.erase(h);
        }
    }
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphAddNode(AUGraph, const AudioComponentDescription *, AUNode *outNode) */
void s_AUGraphAddNode(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_i32(ctx, kParamErr);
    int32_t node = 0;
    {
        Lock l(S().mu);
        Graph *g = graph_of(a0(ctx));
        if (!g) return ret_i32(ctx, kParamErr);
        auto u = std::make_unique<Unit>();
        const uint64_t uh = sc_shim::addr(u.get());
        node = ++g->next_node;
        Node &n = g->nodes[node];
        std::memcpy(n.desc, ptr<const void>(a1(ctx)), sizeof n.desc);
        std::memcpy(u->desc, n.desc, sizeof n.desc);
        u->graph = a0(ctx);
        u->node = node;
        n.unit = uh;
        S().units.emplace(uh, std::move(u));
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), node);
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphNodeInfo(AUGraph, AUNode, AudioComponentDescription *outDesc, AudioUnit *outUnit) */
void s_AUGraphNodeInfo(CpuCtx *ctx) {
    Lock l(S().mu);
    Graph *g = graph_of(a0(ctx));
    if (!g) return ret_i32(ctx, kParamErr);
    auto it = g->nodes.find(i32(a1(ctx)));
    if (it == g->nodes.end()) return ret_i32(ctx, kAUGraphErr_NodeNotFound);
    if (a2(ctx)) std::memcpy(ptr<void>(a2(ctx)), it->second.desc, sizeof it->second.desc);
    if (a3(ctx)) store<uint64_t>(a3(ctx), it->second.unit);
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphOpen(AUGraph) */
void s_AUGraphOpen(CpuCtx *ctx) {
    Lock l(S().mu);
    Graph *g = graph_of(a0(ctx));
    if (!g) return ret_i32(ctx, kParamErr);
    g->open = true;
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphInitialize(AUGraph) */
void s_AUGraphInitialize(CpuCtx *ctx) {
    Lock l(S().mu);
    Graph *g = graph_of(a0(ctx));
    if (!g) return ret_i32(ctx, kParamErr);
    if (!g->open) return ret_i32(ctx, kAUGraphErr_CannotDoInCurrentContext);
    g->initialized = true;
    for (auto &kv : g->nodes)
        if (Unit *u = unit_of(kv.second.unit)) u->initialized = true;
    ret_i32(ctx, kNoErr);
}

/* Fonte de áudio do grafo: nó com AUGraphSetNodeInputCallback (menor AUNode), senão unidade com
 * kAudioUnitProperty_SetRenderCallback. Formato = StreamFormat de entrada daquele elemento. */
int32_t plan_player(Graph &g, const ScAudioSdl3Config &cfg, std::shared_ptr<Player> *out, ScAudioSdl3Format *fmt_out) {
    const Node *out_node = nullptr;
    for (auto &kv : g.nodes)
        if (kv.second.desc[0] == kComponentTypeOutput) out_node = &kv.second;
    if (!out_node) return kAUGraphErr_OutputNodeErr;

    uint64_t proc = 0, refcon = 0, unit_h = 0;
    uint32_t bus = 0;
    bool via_render = false;
    for (auto &kv : g.nodes)
        if (kv.second.has_input_cb && kv.second.input_proc) {
            proc = kv.second.input_proc;
            refcon = kv.second.input_refcon;
            bus = kv.second.input_bus;
            unit_h = kv.second.unit;
            break;
        }
    if (!proc)
        for (auto &kv : g.nodes)
            if (Unit *u = unit_of(kv.second.unit); u && u->render_proc) {
                proc = u->render_proc;
                refcon = u->render_refcon;
                unit_h = kv.second.unit;
                via_render = true;
                break;
            }
    if (!proc) return kNoErr; /* sem fonte: roda "vazio" (o HAL tocaria silêncio) */

    Asbd fmt{double(cfg.sample_rate), fourcc("lpcm"), kFmtFlagIsFloat | 8u | kFmtFlagIsNonInterleaved, 4, 1, 4, cfg.channels, 32, 0};
    Unit *u = unit_of(unit_h);
    if (u && u->in_fmt.count(bus)) fmt = u->in_fmt.at(bus);
    else if (u && u->out_fmt.count(0)) fmt = u->out_fmt.at(0);
    else if (Unit *ou = unit_of(out_node->unit); ou && ou->in_fmt.count(0)) fmt = ou->in_fmt.at(0);

    auto p = std::make_shared<Player>();
    if (!asbd_supported(fmt, &p->sample_bytes)) {
        sc_shim::log_once("audio-sdl3-fmt",
                          "audio SDL3: StreamFormat não suportado: %.0f Hz '%s' flags 0x%x bpf %u ch %u bits %u", fmt.rate,
                          fourcc_str(fmt.format_id).c_str(), fmt.format_flags, fmt.bytes_per_frame, fmt.channels, fmt.bits);
        return kAudioUnitErr_FormatNotSupported;
    }
    p->proc = proc;
    p->refcon = refcon;
    p->bus = bus;
    p->fmt = fmt;
    p->in_ch = fmt.channels;
    p->is_float = (fmt.format_flags & kFmtFlagIsFloat) != 0;
    p->non_interleaved = (fmt.format_flags & kFmtFlagIsNonInterleaved) != 0;
    p->out_ch = cfg.channels;
    p->max_pull = std::clamp<uint32_t>(cfg.max_pull_frames, 1, kHardMaxPull);
    if (u && u->max_frames_per_slice) p->max_pull = std::min(p->max_pull, u->max_frames_per_slice);
    player_prepare(*p);

    fmt_out->sample_rate = fmt.rate;
    fmt_out->format_id = fmt.format_id;
    fmt_out->format_flags = fmt.format_flags;
    fmt_out->bytes_per_frame = fmt.bytes_per_frame;
    fmt_out->channels = fmt.channels;
    fmt_out->bits = fmt.bits;
    fmt_out->is_float = p->is_float;
    fmt_out->non_interleaved = p->non_interleaved;
    fmt_out->out_channels = cfg.channels;
    fmt_out->out_rate = cfg.sample_rate;
    fmt_out->input_proc = proc;
    fmt_out->input_refcon = refcon;
    fmt_out->input_bus = bus;
    fmt_out->via_render_callback = via_render;
    *out = std::move(p);
    return kNoErr;
}

/* OSStatus AUGraphStart(AUGraph) */
void s_AUGraphStart(CpuCtx *ctx) {
    const uint64_t h = a0(ctx);
    reap_deferred();
    std::shared_ptr<Player> p;
    ScAudioSdl3Config cfg;
    {
        Lock l(S().mu);
        Graph *g = graph_of(h);
        if (!g) return ret_i32(ctx, kParamErr);
        if (!g->initialized) return ret_i32(ctx, kAudioUnitErr_Uninitialized);
        if (g->running) return ret_i32(ctx, kNoErr);
        cfg = S().cfg;
        ScAudioSdl3Format f;
        const int32_t st = plan_player(*g, cfg, &p, &f);
        if (st != kNoErr) return ret_i32(ctx, st);
        if (!p) {
            g->running = true;
            return ret_i32(ctx, kNoErr);
        }
        S().last_fmt = f;
        S().have_last_fmt = true;
    }
    /* Abre o SDL sem `mu` (SDL_OpenAudioDeviceStream pode esperar o lock do dispositivo, que a thread
     * de áudio segura enquanto roda o guest, que pode chamar estes shims). */
    std::string why;
    if (!player_open(*p, cfg, &why)) {
        sc_shim::log_once("audio-sdl3-open", "audio SDL3: não abriu o dispositivo de saída: %s", why.c_str());
        return ret_i32(ctx, kAUGraphErr_CannotDoInCurrentContext);
    }
    bool attached = false;
    {
        Lock l(S().mu);
        Graph *g = graph_of(h);
        if (g && !g->running) {
            g->running = true;
            g->player = p;
            attached = true;
        }
    }
    if (!attached) { /* grafo destruído ou iniciado por outra thread no meio-tempo */
        player_stop(p);
        return ret_i32(ctx, graph_of(h) ? kNoErr : kParamErr);
    }
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphStop(AUGraph) */
void s_AUGraphStop(CpuCtx *ctx) { ret_i32(ctx, graph_stop(a0(ctx))); }

/* OSStatus AUGraphClose(AUGraph) */
void s_AUGraphClose(CpuCtx *ctx) {
    const uint64_t h = a0(ctx);
    if (graph_stop(h) != kNoErr) return ret_i32(ctx, kParamErr);
    Lock l(S().mu);
    if (Graph *g = graph_of(h)) g->open = g->initialized = false;
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphConnectNodeInput(AUGraph, AUNode src, UInt32 srcOut, AUNode dst, UInt32 dstIn) */
void s_AUGraphConnectNodeInput(CpuCtx *ctx) {
    Lock l(S().mu);
    Graph *g = graph_of(a0(ctx));
    if (!g) return ret_i32(ctx, kParamErr);
    const int32_t src = i32(a1(ctx)), dst = i32(a3(ctx));
    if (!g->nodes.count(src) || !g->nodes.count(dst)) return ret_i32(ctx, kAUGraphErr_NodeNotFound);
    if (src == dst) return ret_i32(ctx, kAUGraphErr_InvalidConnection);
    g->conns.push_back({src, u32(a2(ctx)), dst, u32(a4(ctx))});
    ret_i32(ctx, kNoErr);
}

/* OSStatus AUGraphSetNodeInputCallback(AUGraph, AUNode, UInt32 inDestInputNumber,
 *                                      const AURenderCallbackStruct *inInputCallback) */
void s_AUGraphSetNodeInputCallback(CpuCtx *ctx) {
    Lock l(S().mu);
    Graph *g = graph_of(a0(ctx));
    if (!g) return ret_i32(ctx, kParamErr);
    auto it = g->nodes.find(i32(a1(ctx)));
    if (it == g->nodes.end()) return ret_i32(ctx, kAUGraphErr_NodeNotFound);
    if (!a3(ctx)) return ret_i32(ctx, kParamErr);
    Node &n = it->second;
    n.input_proc = load<uint64_t>(a3(ctx));
    n.input_refcon = load<uint64_t>(a3(ctx) + 8);
    n.input_bus = u32(a2(ctx));
    n.has_input_cb = n.input_proc != 0;
    ret_i32(ctx, kNoErr);
}

/* ---- AudioUnit (4) ------------------------------------------------------------------------------ */

/* OSStatus AudioUnitSetProperty(AudioUnit, AudioUnitPropertyID, AudioUnitScope, AudioUnitElement,
 *                               const void *inData, UInt32 inDataSize) */
void s_AudioUnitSetProperty(CpuCtx *ctx) {
    const uint32_t id = u32(a1(ctx)), scope = u32(a2(ctx)), elem = u32(a3(ctx)), size = u32(a5(ctx));
    const uint64_t data = a4(ctx);
    Lock l(S().mu);
    Unit *u = unit_of(a0(ctx));
    if (!u) return ret_i32(ctx, kParamErr);
    switch (id) {
    case kAudioUnitProperty_StreamFormat: {
        if (!data || size < sizeof(Asbd)) return ret_i32(ctx, kAudioUnitErr_InvalidPropertyValue);
        const Asbd a = load<Asbd>(data);
        if (scope == kAudioUnitScope_Input) u->in_fmt[elem] = a;
        else if (scope == kAudioUnitScope_Output || scope == kAudioUnitScope_Global) u->out_fmt[elem] = a;
        else return ret_i32(ctx, kAudioUnitErr_InvalidProperty);
        break;
    }
    case kAudioUnitProperty_SetRenderCallback:
        if (size < 16) return ret_i32(ctx, kAudioUnitErr_InvalidPropertyValue);
        u->render_proc = data ? load<uint64_t>(data) : 0;
        u->render_refcon = data ? load<uint64_t>(data + 8) : 0;
        break;
    case kAudioUnitProperty_ElementCount:
        if (!data || size < 4) return ret_i32(ctx, kAudioUnitErr_InvalidPropertyValue);
        (scope == kAudioUnitScope_Input ? u->in_elements : u->out_elements) = load<uint32_t>(data);
        break;
    case kAudioUnitProperty_MaximumFramesPerSlice:
        if (!data || size < 4) return ret_i32(ctx, kAudioUnitErr_InvalidPropertyValue);
        u->max_frames_per_slice = load<uint32_t>(data);
        break;
    case kAudioOutputUnitProperty_CurrentDevice:
        if (!data || size < 4) return ret_i32(ctx, kAudioUnitErr_InvalidPropertyValue);
        u->current_device = load<uint32_t>(data);
        break;
    case kAudioUnitProperty_AudioChannelLayout: break; /* o downmix é o fixo de map_channels */
    default:
        sc_shim::log_once(("audio-sdl3-prop-" + std::to_string(id)).c_str(), "audio SDL3: AudioUnitSetProperty(%u) ignorada (noErr)", id);
        break;
    }
    ret_i32(ctx, kNoErr);
}

/* OSStatus AudioUnitSetParameter(AudioUnit, AudioUnitParameterID, AudioUnitScope, AudioUnitElement,
 *                                AudioUnitParameterValue (xmm0), UInt32 inBufferOffsetInFrames).
 * Volumes da Matrix Mixer do CAkSinkCoreAudio::SetMatrixMixerVolumes: aceitos (matriz identidade). */
void s_AudioUnitSetParameter(CpuCtx *ctx) {
    Lock l(S().mu);
    Unit *u = unit_of(a0(ctx));
    if (!u) return ret_i32(ctx, kParamErr);
    ++u->params_set;
    ret_i32(ctx, kNoErr);
}

/* Grafo do qual a unidade é o nó de saída (ou 0). Com `mu`. */
uint64_t graph_of_output_unit(uint64_t uh) {
    Unit *u = unit_of(uh);
    if (!u || u->desc[0] != kComponentTypeOutput) return 0;
    return u->graph;
}

/* OSStatus AudioUnitUninitialize(AudioUnit) */
void s_AudioUnitUninitialize(CpuCtx *ctx) {
    uint64_t gh = 0;
    {
        Lock l(S().mu);
        Unit *u = unit_of(a0(ctx));
        if (!u) return ret_i32(ctx, kParamErr);
        u->initialized = false;
        gh = graph_of_output_unit(a0(ctx));
    }
    if (gh) graph_stop(gh);
    ret_i32(ctx, kNoErr);
}

/* OSStatus AudioOutputUnitStop(AudioUnit) */
void s_AudioOutputUnitStop(CpuCtx *ctx) {
    uint64_t gh = 0;
    {
        Lock l(S().mu);
        if (!unit_of(a0(ctx))) return ret_i32(ctx, kParamErr);
        gh = graph_of_output_unit(a0(ctx));
    }
    if (gh) graph_stop(gh);
    ret_i32(ctx, kNoErr);
}

/* ---- CoreAudio HAL (4): um dispositivo de saída virtual com o formato do ScAudioSdl3Config ------- */

std::vector<uint8_t> hal_property(uint32_t selector) {
    const ScAudioSdl3Config &cfg = S().cfg;
    auto u32v = [](uint32_t v) {
        std::vector<uint8_t> b(4);
        std::memcpy(b.data(), &v, 4);
        return b;
    };
    switch (selector) {
    case fourcc("dOut"): /* kAudioHardwarePropertyDefaultOutputDevice */
    case fourcc("sOut"): /* kAudioHardwarePropertyDefaultSystemOutputDevice */
    case fourcc("dev#"): /* kAudioHardwarePropertyDevices (1) */
        return u32v(kVirtualAudioDevice);
    case fourcc("dIn "): return u32v(0);
    case fourcc("nsrt"): { /* kAudioDevicePropertyNominalSampleRate */
        const double r = double(cfg.sample_rate);
        std::vector<uint8_t> b(8);
        std::memcpy(b.data(), &r, 8);
        return b;
    }
    case fourcc("fsiz"): return u32v(cfg.device_sample_frames ? cfg.device_sample_frames : 512);
    case fourcc("ltnc"): return u32v(0);
    case fourcc("sfmt"):   /* kAudioDevicePropertyStreamFormat */
    case fourcc("pft "): { /* kAudioStreamPropertyPhysicalFormat: float32 intercalado */
        const Asbd a{double(cfg.sample_rate), fourcc("lpcm"), kFmtFlagIsFloat | 8u, 4 * cfg.channels, 1, 4 * cfg.channels, cfg.channels, 32, 0};
        std::vector<uint8_t> b(sizeof a);
        std::memcpy(b.data(), &a, sizeof a);
        return b;
    }
    case fourcc("srnd"): { /* kAudioDevicePropertyPreferredChannelLayout (CAkSink::ProbeUserSpeakerSetup) */
        std::vector<uint8_t> b(32, 0); /* sizeof(AudioChannelLayout) com 1 descrição; nº de descrições 0 */
        const uint32_t tag = cfg.channels == 6 ? kChannelLayoutTag_AU_5_1 : kChannelLayoutTag_Stereo;
        std::memcpy(b.data(), &tag, 4);
        return b;
    }
    case fourcc("goin"): return u32v(1); /* kAudioDevicePropertyDeviceIsAlive */
    case fourcc("jack"): return u32v(1);
    default: return {};
    }
}

bool hal_object_ok(uint32_t obj) { return obj == kAudioObjectSystemObject || obj == kVirtualAudioDevice; }

/* OSStatus AudioObjectGetPropertyDataSize(AudioObjectID, const AudioObjectPropertyAddress *,
 *                                         UInt32 qualSize, const void *qual, UInt32 *outDataSize) */
void s_AudioObjectGetPropertyDataSize(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_i32(ctx, kParamErr);
    if (!hal_object_ok(u32(a0(ctx)))) return ret_i32(ctx, kAudioHardwareBadObjectError);
    const uint32_t sel = load<uint32_t>(a1(ctx));
    std::vector<uint8_t> v;
    {
        Lock l(S().mu);
        v = hal_property(sel);
    }
    if (v.empty()) sc_shim::log_once(("audio-sdl3-hal-" + fourcc_str(sel)).c_str(), "audio SDL3: HAL '%s' desconhecida (zeros)", fourcc_str(sel).c_str());
    if (a4(ctx)) store<uint32_t>(a4(ctx), v.empty() ? 4u : static_cast<uint32_t>(v.size()));
    ret_i32(ctx, kNoErr);
}

/* OSStatus AudioObjectGetPropertyData(AudioObjectID, const AudioObjectPropertyAddress *,
 *                                     UInt32 qualSize, const void *qual, UInt32 *ioDataSize, void *outData) */
void s_AudioObjectGetPropertyData(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_i32(ctx, kParamErr);
    if (!hal_object_ok(u32(a0(ctx)))) return ret_i32(ctx, kAudioHardwareBadObjectError);
    const uint32_t sel = load<uint32_t>(a1(ctx));
    std::vector<uint8_t> v;
    {
        Lock l(S().mu);
        v = hal_property(sel);
    }
    const uint64_t io = a4(ctx), out = a5(ctx);
    if (io) {
        const uint32_t cap = load<uint32_t>(io);
        const uint32_t n = std::min<uint32_t>(cap, v.empty() ? cap : static_cast<uint32_t>(v.size()));
        if (out && n) {
            std::memset(ptr<void>(out), 0, n);
            if (!v.empty()) std::memcpy(ptr<void>(out), v.data(), n);
        }
        store<uint32_t>(io, n);
    }
    ret_i32(ctx, kNoErr);
}

/* OSStatus AudioObjectSetPropertyData(AudioObjectID, const AudioObjectPropertyAddress *,
 *                                     UInt32 qualSize, const void *qual, UInt32 dataSize, const void *data) */
void s_AudioObjectSetPropertyData(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_i32(ctx, kParamErr);
    if (!hal_object_ok(u32(a0(ctx)))) return ret_i32(ctx, kAudioHardwareBadObjectError);
    const uint32_t sel = load<uint32_t>(a1(ctx)), size = u32(a4(ctx));
    const uint64_t data = a5(ctx);
    Lock l(S().mu);
    if (sel == fourcc("rnlp") && data && size >= 8) S().run_loop = load<uint64_t>(data); /* kAudioHardwarePropertyRunLoop */
    else if (sel == fourcc("nsrt") && data && size >= 8) S().hw_rate_requested = load<double>(data);
    ret_i32(ctx, kNoErr);
}

/* OSStatus AudioDeviceSetProperty(AudioDeviceID, const AudioTimeStamp *when, UInt32 channel,
 *     Boolean isInput, AudioDevicePropertyID, UInt32 size, const void *data)  — data é o 7º (pilha) */
void s_AudioDeviceSetProperty(CpuCtx *ctx) {
    sc_shim::ArgCursor c(ctx);
    for (int i = 0; i < 4; ++i) (void)c.next_gp();
    const uint32_t prop = u32(c.next_gp()), size = u32(c.next_gp());
    const uint64_t data = c.next_gp();
    if (!hal_object_ok(u32(a0(ctx)))) return ret_i32(ctx, kAudioHardwareBadObjectError);
    Lock l(S().mu);
    if (prop == fourcc("nsrt") && data && size >= 8) S().hw_rate_requested = load<double>(data);
    ret_i32(ctx, kNoErr);
}

constexpr ScFn kFns[19] = {
    s_NewAUGraph,          s_DisposeAUGraph,          s_AUGraphAddNode,
    s_AUGraphNodeInfo,     s_AUGraphOpen,             s_AUGraphInitialize,
    s_AUGraphStart,        s_AUGraphStop,             s_AUGraphClose,
    s_AUGraphConnectNodeInput, s_AUGraphSetNodeInputCallback,
    s_AudioUnitSetProperty, s_AudioUnitSetParameter,  s_AudioUnitUninitialize,
    s_AudioOutputUnitStop,
    s_AudioObjectGetPropertyDataSize, s_AudioObjectGetPropertyData, s_AudioObjectSetPropertyData,
    s_AudioDeviceSetProperty};

bool same_cfg(const ScAudioSdl3Config &a, const ScAudioSdl3Config &b) {
    return a.silent_device == b.silent_device && a.sample_rate == b.sample_rate && a.channels == b.channels &&
           a.device_sample_frames == b.device_sample_frames && a.max_pull_frames == b.max_pull_frames && a.tap_frames == b.tap_frames;
}

} // namespace

/* ---- API pública -------------------------------------------------------------------------------- */

std::span<const std::string_view> sc_audio_sdl3_import_names() { return kNames; }

ScFn sc_audio_sdl3_find(std::string_view import_name) {
    for (size_t i = 0; i < std::size(kNames); ++i)
        if (kNames[i] == import_name) return kFns[i];
    return nullptr;
}

bool sc_register_audio_sdl3_shims(ScRuntime &rt, const ScAudioSdl3Config &cfg, std::string *err) {
    auto fail = [&](std::string m) {
        if (err) *err = "sc_register_audio_sdl3_shims: " + m;
        return false;
    };
    if (cfg.channels < 1 || cfg.channels > 8) return fail("channels fora de 1..8");
    if (cfg.sample_rate < 8000 || cfg.sample_rate > 384000) return fail("sample_rate fora de 8000..384000");
    if (cfg.max_pull_frames < 1 || cfg.max_pull_frames > kHardMaxPull) return fail("max_pull_frames fora de 1..4096");
    const ScLoader *l = rt.loader();
    if (!l) return fail("runtime sem loader");
    {
        Lock g(S().mu);
        if (S().configured && !same_cfg(S().cfg, cfg) && !S().graphs.empty())
            return fail("grafos de áudio vivos com outra configuração (chame sc_audio_sdl3_shutdown antes)");
        S().cfg = cfg;
        S().configured = true;
        S().rt = &rt;
        S().image_base = l->base_host();
    }
    tap_configure(cfg.tap_frames, cfg.channels);
    std::string missing;
    for (size_t i = 0; i < std::size(kNames); ++i) {
        bool found = false;
        for (uint32_t id = 0; id < l->import_count() && !found; ++id)
            if (!l->import_is_data(id) && l->import_name(id) == kNames[i]) {
                std::string e;
                if (!rt.register_import(id, kFns[i], &e)) return fail(e);
                found = true;
            }
        if (!found) missing += " " + std::string(kNames[i]);
    }
    if (!missing.empty()) return fail("imports de áudio ausentes no loader:" + missing);
    if (err) err->clear();
    return true;
}

ScAudioSdl3Stats sc_audio_sdl3_stats() {
    ScAudioSdl3Stats s;
    Counters &c = C();
    s.sdl_callbacks = c.sdl_callbacks;
    s.sdl_bytes_requested = c.sdl_bytes;
    s.guest_calls = c.guest_calls;
    s.guest_errors = c.guest_errors;
    s.frames_rendered = c.frames_rendered;
    s.frames_put = c.frames_put;
    s.nonfinite_samples = c.nonfinite;
    s.clipped_samples = c.clipped;
    s.audio_threads = c.audio_threads;
    s.tap_dropped_frames = c.tap_dropped;
    s.streams_open = c.streams_open;
    Lock g(S().mu);
    s.graphs_alive = static_cast<uint32_t>(S().graphs.size());
    for (auto &kv : S().graphs) s.graphs_running += kv.second->running ? 1 : 0;
    return s;
}

bool sc_audio_sdl3_last_format(ScAudioSdl3Format *out) {
    Lock g(S().mu);
    if (!S().have_last_fmt || !out) return false;
    *out = S().last_fmt;
    return true;
}

std::string sc_audio_sdl3_driver() {
    Lock g(SDLS().mu);
    return SDLS().driver;
}

size_t sc_audio_sdl3_tap_available() {
    Lock g(TAP().mu);
    return TAP().count;
}

size_t sc_audio_sdl3_tap_read(float *dst, size_t max_frames) {
    Tap &t = TAP();
    Lock g(t.mu);
    const size_t n = std::min(max_frames, t.count);
    for (size_t i = 0; i < n; ++i) {
        const size_t slot = (t.head + i) % t.cap_frames;
        std::memcpy(dst + i * t.channels, &t.buf[slot * t.channels], t.channels * sizeof(float));
    }
    if (n) {
        t.head = (t.head + n) % t.cap_frames;
        t.count -= n;
    }
    return n;
}

bool sc_audio_sdl3_wait_tap(size_t frames, uint32_t timeout_ms) {
    Tap &t = TAP();
    std::unique_lock<std::mutex> g(t.mu);
    return t.cv.wait_for(g, std::chrono::milliseconds(timeout_ms), [&] { return t.count >= frames; });
}

void sc_audio_sdl3_shutdown() {
    std::vector<std::shared_ptr<Player>> players;
    {
        Lock g(S().mu);
        for (auto &kv : S().graphs)
            if (kv.second->player) players.push_back(std::move(kv.second->player));
        S().graphs.clear();
        S().units.clear();
        S().have_last_fmt = false;
    }
    for (auto &p : players) player_stop(p);
    reap_deferred();
    sdl_audio_release();
}
