/*
 * sc_shims.h — camada de shims do sistema (Fase 3, etapas 3/6 e 4/6): libSystem.B.dylib, libc++.1.dylib
 * e imports de dado, com o modo determinístico de D9 (etapa 3); OpenGL no-op e plataforma headless
 * (ObjC/CoreFoundation/áudio/CoreGraphics/CoreVideo/Foundation/IOKit/Security/SystemConfiguration,
 * D8) fechando 100% dos imports de função do SimCitysub (etapa 4).
 *
 * Convenção (D6): todo shim é `void shim(CpuCtx *ctx)`, lê os argumentos pela System V AMD64
 * (rdi, rsi, rdx, rcx, r8, r9; xmm0..7; pilha guest a partir de ctx->rsp + 8, acima do endereço de
 * retorno empurrado pelo `call`) e emula o `ret` (ctx->rsp += 8) ao voltar. Exceções: os noreturn
 * (exit, _exit, abort, pthread_exit, longjmp, ___cxa_throw, ___stack_chk_fail…).
 *
 * D9 — o MESMO fonte compila no sc-runtime (arm64) e no sc-oracle (x86_64 sob Rosetta 2) e os dois
 * usam esta tabela de shims para todos os imports. Com ScShimConfig::deterministic, alocação
 * (malloc/calloc/realloc/free/posix_memalign/valloc/strdup/asprintf/mmap anônimo), relógio
 * (mach_absolute_time/gettimeofday/time/clock/clock_gettime/CFAbsoluteTimeGetCurrent), RNG
 * (rand/srand/random/srandom/arc4random*) e informação do sistema (nº de CPUs, memória, página,
 * uname, hostname, pid) passam por estado controlado, reproduzível entre os dois processos.
 *
 * O guest é Darwin x86_64: o shim apresenta sempre essa ABI (página de 4 KB, timebase 1/1 em ns,
 * hw.machine = "x86_64", struct stat64/dirent64/statvfs traduzidas campo a campo, fenv_t de 16 B).
 */
#ifndef SC_SHIMS_H
#define SC_SHIMS_H

#include <cstddef>
#include <cstdint>
#include <functional>
#include <string>
#include <string_view>
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_loader.h"
#include "sc_runtime.h"

struct ScShimConfig {
    /* D9: estado controlado (arena, relógio, RNG, sistema). false → delega ao host. */
    bool deterministic = false;
    /* != 0: a arena é mapeada exatamente aqui (múltiplo de 16 KB, ex. 0x8100000000) ou a
     * inicialização falha (D9: o SO tem de honrar o hint). 0 = onde o SO der. */
    uint64_t arena_hint = 0;
    uint64_t arena_size = 256ull << 20;
    /* Relógio determinístico: parede = initial_clock_ns + T; monotônico = T. Cada leitura avança T
     * em clock_step_ns (0 → só sc_shims_det_advance_clock). */
    uint64_t initial_clock_ns = 1700000000000000000ull;
    uint64_t clock_step_ns = 1000;
    uint64_t rng_seed = 0x5C0D371234567890ull;
    /* sysconf(_SC_NPROCESSORS_*), sysctl hw.ncpu/logicalcpu/physicalcpu/activecpu, host_info. */
    uint32_t cpu_count = 1;
    /* hw.memsize / _SC_PHYS_PAGES no modo determinístico. */
    uint64_t memsize = 16ull << 30;
    /* _NSGetExecutablePath / dladdr (nullptr → caminho do processo host). */
    const char *executable_path = nullptr;
    /* Silencia o log de stubs neutros (dlsym, _dyld_register_func_for_add_image…). */
    bool quiet = false;
};

/* Handler de símbolo devolvido por dlsym (Etapa 4: EAWebKit/gglibsteam_api). nullptr → stub neutro
 * logado (rax = 0, xmm0 = 0). */
using ScDlsymHandler = std::function<ScFn(std::string_view symbol)>;

/* Inicializa o estado global dos shims (idempotente com a mesma configuração; outra configuração
 * depois da primeira → erro). Chamada por sc_register_core_shims e sc_make_data_resolver. */
bool sc_shims_init(const ScShimConfig &cfg, std::string *err = nullptr);

/* Registra todos os shims de função de libSystem.B.dylib e libc++.1.dylib presentes nos imports do
 * runtime (inclui sc_register_eh_setjmp_shims) e preenche as vtables sintéticas de libc++. */
bool sc_register_core_shims(ScRuntime &rt, const ScShimConfig &cfg, std::string *err = nullptr);

/* Resolver para ScLoadOptions::data_resolver: os 86 imports de dado de out/phase0/data_imports.tsv
 * com objetos válidos de layout x86_64 (0 para nome desconhecido → erro do loader). */
ScDataResolver sc_make_data_resolver(const ScShimConfig &cfg);

/* Shim pelo nome do import ("_malloc", "___cxa_guard_acquire"…); nullptr se não houver. */
ScFn sc_shims_find(std::string_view import_name);
/* Nº de entradas da tabela de shims (diagnóstico). */
size_t sc_shims_table_size();

/* Liga a thread atual a um CpuCtx/pilha guest (thread principal; as criadas por pthread_create já
 * nascem ligadas). Usado pelos callbacks assíncronos (sinais) e por _pthread_get_stack*_np. */
void sc_shims_bind_thread(CpuCtx *ctx, const ScVirtualStack *stack);
CpuCtx *sc_shims_thread_ctx();

/* Alocador guest (o do shim de malloc: arena D9 ou host). Endereços host como uint64_t. */
uint64_t sc_guest_malloc(uint64_t size);
uint64_t sc_guest_calloc(uint64_t n, uint64_t size);
uint64_t sc_guest_realloc(uint64_t p, uint64_t size);
void sc_guest_free(uint64_t p);
uint64_t sc_guest_memalign(uint64_t align, uint64_t size);
/* Tamanho utilizável de um bloco do alocador guest (0 se desconhecido). */
uint64_t sc_guest_malloc_size(uint64_t p);
/* p pertence à arena determinística? */
bool sc_guest_in_arena(uint64_t p);

/* operator new/delete guest (__Znwm/__ZdlPv da imagem, D3) para os imports de runtime C++
 * (basic_string, runtime_error, exceções). 0/0 → alocador guest de malloc. Repassa a sc_eh. */
void sc_shims_set_guest_operator_new(uint64_t operator_new_host, uint64_t operator_delete_host);

void sc_shims_set_dlsym_handler(ScDlsymHandler handler);

/* Relógio determinístico: avança T (ticks do jogo); leitura sem avançar (diagnóstico). */
void sc_shims_det_advance_clock(uint64_t ns);
uint64_t sc_shims_det_clock_peek();

/* Roda os destrutores registrados por ___cxa_atexit (ordem inversa), como o exit do guest. */
void sc_shims_run_atexit(CpuCtx *ctx);

/* ---- Etapa 4/6: OpenGL no-op, plataforma headless e dlsym (D8) ---------------------------------- */

/* Os 337 imports de OpenGL (gl* e CGL*): estado mínimo coerente (IDs monotônicos >= 1, buffers com
 * armazenamento real para glMapBuffer*, consultas de OpenGL 3.3 Core, compilação/link sempre OK). */
bool sc_register_gl_noop_shims(ScRuntime &rt, const ScShimConfig &cfg, std::string *err = nullptr);

/* Os imports de função restantes (libobjc, CoreFoundation, AudioToolbox/AudioUnit/CoreAudio,
 * CoreGraphics/CoreVideo, Foundation, IOKit, Security, SystemConfiguration). objc_msgSend* sem
 * override → abort com o nome do seletor (D8). */
bool sc_register_platform_headless_shims(ScRuntime &rt, const ScShimConfig &cfg, std::string *err = nullptr);

/* core + GL no-op + plataforma. Falha (com a lista em *err) se sobrar import de função sem shim. */
bool sc_register_all_headless_shims(ScRuntime &rt, const ScShimConfig &cfg, std::string *err = nullptr);

/* Modos de exibição reportados por CGDisplayCopyDisplayMode / CGDisplayCopyAllDisplayModes.
 * Padrão (headless / determinístico): modo virtual único 1280x720 @ 60 Hz. */
struct ScDisplayMode {
    uint32_t width = 1280;
    uint32_t height = 720;
    double refresh_hz = 60.0;
};
void sc_shims_set_display_modes(const ScDisplayMode *modes, size_t count, ScDisplayMode current);

/* Imports de função do loader do runtime ainda sem shim registrado (vazio = 100%). */
std::vector<std::string> sc_shims_unregistered_imports(const ScRuntime &rt);

/* D9: zera o estado do GL no-op (geradores de ID voltam a 1, buffers/shaders/bindings somem) e o
 * estado de handles da plataforma headless (grafos de áudio, display links, seletores internados
 * continuam válidos). */
void sc_gl_noop_reset();
void sc_platform_headless_reset();

/* Símbolo de dlsym tratado por um ScFn específico (EAWebKit/gglibsteam_api, Etapa 5). Consultado
 * depois do ScDlsymHandler e antes da tabela de shims; nullptr remove. */
void sc_shims_dlsym_register(std::string_view symbol, ScFn fn);
/* Diagnóstico do stub neutro de dlsym: nº de chamadas executadas no slot de `symbol` (0 se o
 * símbolo nunca passou por dlsym ou não caiu no stub neutro) e total de chamadas neutras. */
uint64_t sc_shims_dlsym_neutral_calls(std::string_view symbol);
uint64_t sc_shims_dlsym_neutral_calls_total();

#endif /* SC_SHIMS_H */
