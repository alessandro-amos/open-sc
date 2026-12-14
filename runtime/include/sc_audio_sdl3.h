/*
 * sc_audio_sdl3.h — Fase 4 (D8): saída de áudio real do Wwise via SDL3 (3.4.x).
 *
 * Substitui os 19 stubs silenciosos da Fase 3 (sc_shims_platform.cpp) pelos imports de áudio do
 * SimCitysub (out/phase0/imports.tsv): AudioToolbox (11: NewAUGraph, DisposeAUGraph, AUGraphAddNode,
 * AUGraphNodeInfo, AUGraphOpen, AUGraphInitialize, AUGraphStart, AUGraphStop, AUGraphClose,
 * AUGraphConnectNodeInput, AUGraphSetNodeInputCallback), AudioUnit (4: AudioUnitSetProperty,
 * AudioUnitSetParameter, AudioUnitUninitialize, AudioOutputUnitStop) e CoreAudio (4:
 * AudioObjectGetPropertyDataSize, AudioObjectGetPropertyData, AudioObjectSetPropertyData,
 * AudioDeviceSetProperty).
 *
 * O que o Wwise do SimCitysub faz (CAkSinkCoreAudio::Init 0x1004f9cf0, SetupStreamFormat 0x1004fa690,
 * InputProc 0x1004fa4a0, Play 0x1004fa400, Term 0x1004fab30 — ver out/phase4/window_boot_analysis.md §0):
 *   - grafo de 2 nós: saída HAL {'auou','ahal','appl'} ← Matrix Mixer {'aumx','mxmx','appl'};
 *   - AURenderCallbackStruct { CAkSinkCoreAudio::InputProc, this } na entrada 0 do mixer
 *     (AUGraphSetNodeInputCallback);
 *   - kAudioUnitProperty_StreamFormat (8) = { 48000.0 (AkAudioLibSettings::g_pipelineCoreFrequency),
 *     'lpcm', 0x29 = Float|Packed|NonInterleaved, 4, 1, 4, canais, 32 } nas entradas do HAL e do
 *     mixer e na saída do mixer → float32 NÃO intercalado, um AudioBuffer por canal;
 *   - nº de canais = popcount(máscara) de CAkSink::ProbeUserSpeakerSetup, que lê
 *     kAudioDevicePropertyPreferredChannelLayout ('srnd'/'outp'): tag 0x790006 (AU 5.1) → 0x3F,
 *     qualquer outra → estéreo 0x3;
 *   - InputProc copia `inNumberFrames` (qualquer valor) do anel do sink para ioData->mBuffers[c].mData
 *     (+0x10 + 16·c) sob pthread_mutex_lock e devolve 0; não usa ioActionFlags nem inTimeStamp.
 *
 * Contrato D4/D6 da thread de áudio: o callback do SDL3 roda numa thread do SO/SDL. Na primeira vez,
 * a thread ganha um ScVirtualStack de 8 MB + CpuCtx (mxcsr 0x1F80, image_base_host) thread_local,
 * ligado por sc_shims_bind_thread (pthread_get_stack*_np e fixed_compat_allocator enxergam a pilha
 * guest). Cada pedido do SDL vira chamadas sc_call_guest(ctx, inputProc) com (inRefCon,
 * ioActionFlags*, inTimeStamp*, inBusNumber, inNumberFrames, ioData*) em rdi, rsi, rdx, rcx, r8, r9;
 * o AudioBufferList é montado no formato exato do StreamFormat configurado (intercalado ou não,
 * float32/int16/int32), convertido para float32 intercalado com `channels` canais e enviado por
 * SDL_PutAudioStreamData. Stop/Dispose esperam o callback em andamento (SDL_LockAudioStream) antes de
 * destruir o stream: nenhuma chamada guest acontece depois que AUGraphStop/AudioOutputUnitStop/
 * DisposeAUGraph retornam.
 *
 * silent_device: força o driver "dummy" do SDL3 (mesma thread de dispositivo, mesmo callback e mesmo
 * ritmo de tempo real, sem alto-falante) quando é este módulo que inicializa o áudio do SDL; se o
 * subsistema de áudio já estava ativo com outro driver, abre o dispositivo padrão com ganho 0.
 */
#ifndef SC_AUDIO_SDL3_H
#define SC_AUDIO_SDL3_H

#include <cstddef>
#include <cstdint>
#include <span>
#include <string>
#include <string_view>

#include "sc_cpu_ctx.h"
#include "sc_runtime.h"

struct ScAudioSdl3Config {
    /* true: sem alto-falante real (CI/testes), ainda pelo callback SDL3 e pelo buffer do stream. */
    bool silent_device = false;
    /* Formato do SDL_AudioStream/dispositivo (float32 intercalado). Se o StreamFormat do guest tiver
     * outra taxa, o SDL3 reamostra. channels: 1..8 (CAkSink recebe estéreo, ou 5.1 se channels == 6). */
    uint32_t sample_rate = 48000;
    uint32_t channels = 2;
    /* SDL_HINT_AUDIO_DEVICE_SAMPLE_FRAMES ao inicializar o áudio do SDL (0 = padrão do SDL) e valor de
     * kAudioDevicePropertyBufferFrameSize ('fsiz') devolvido ao guest. */
    uint32_t device_sample_frames = 512;
    /* Máximo de frames por chamada de inputProc (o pedido do SDL é fatiado). 1..4096. */
    uint32_t max_pull_frames = 1024;
    /* Capacidade do tap de inspeção em frames (cópia exata do que vai para SDL_PutAudioStreamData,
     * float32 intercalado com `channels` canais). 0 = desligado. */
    size_t tap_frames = 0;
};

struct ScAudioSdl3Stats {
    uint64_t sdl_callbacks = 0;    /* chamadas do callback de stream do SDL3 */
    uint64_t sdl_bytes_requested = 0;
    uint64_t guest_calls = 0;      /* chamadas a inputProc */
    uint64_t guest_errors = 0;     /* OSStatus != 0, rsp desbalanceado ou exceção guest */
    uint64_t frames_rendered = 0;  /* frames pedidos ao guest */
    uint64_t frames_put = 0;       /* frames enviados a SDL_PutAudioStreamData */
    uint64_t nonfinite_samples = 0; /* NaN/Inf trocados por 0 */
    uint64_t clipped_samples = 0;  /* |x| > 1 (contados, não alterados) */
    uint64_t audio_threads = 0;    /* threads que criaram CpuCtx + pilha guest de áudio */
    uint64_t tap_dropped_frames = 0;
    uint32_t streams_open = 0;
    uint32_t graphs_alive = 0;
    uint32_t graphs_running = 0;
};

/* Formato efetivo do último grafo iniciado (o StreamFormat que o guest recebe no ioData). */
struct ScAudioSdl3Format {
    double sample_rate = 0;
    uint32_t format_id = 0, format_flags = 0, bytes_per_frame = 0, channels = 0, bits = 0;
    bool is_float = false, non_interleaved = false;
    uint32_t out_channels = 0, out_rate = 0; /* lado SDL */
    uint64_t input_proc = 0, input_refcon = 0;
    uint32_t input_bus = 0;
    bool via_render_callback = false; /* kAudioUnitProperty_SetRenderCallback em vez de AUGraphSetNodeInputCallback */
};

/* Os 19 nomes de import (com '_'), na ordem AudioToolbox, AudioUnit, CoreAudio. */
std::span<const std::string_view> sc_audio_sdl3_import_names();
/* Shim SDL3 de um desses imports; nullptr para outro nome. */
ScFn sc_audio_sdl3_find(std::string_view import_name);

/* Registra (sobrescrevendo) os 19 shims no runtime. Falha se algum dos 19 não existir entre os imports
 * de função do loader, se a configuração for inválida ou se houver grafo vivo com outra configuração. */
bool sc_register_audio_sdl3_shims(ScRuntime &rt, const ScAudioSdl3Config &cfg, std::string *err = nullptr);

ScAudioSdl3Stats sc_audio_sdl3_stats();
bool sc_audio_sdl3_last_format(ScAudioSdl3Format *out);
/* Driver de áudio do SDL em uso ("dummy" no modo silencioso), ou "" antes do primeiro AUGraphStart. */
std::string sc_audio_sdl3_driver();

/* Tap: frames disponíveis, leitura (consome; float32 intercalado) e espera com timeout. */
size_t sc_audio_sdl3_tap_available();
size_t sc_audio_sdl3_tap_read(float *dst, size_t max_frames);
bool sc_audio_sdl3_wait_tap(size_t frames, uint32_t timeout_ms);

/* Para todos os grafos (sem chamar o guest depois de voltar), destrói grafos/unidades e devolve a
 * referência do subsistema de áudio do SDL. Idempotente. */
void sc_audio_sdl3_shutdown();

#endif /* SC_AUDIO_SDL3_H */
