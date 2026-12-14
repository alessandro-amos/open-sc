/*
 * sc_shadow.h — fronteira FFI segura + gravação de corpus + shadow execution (auditoria P0-6/P1-6).
 *
 * Três peças, pensadas para a migração função-a-função (C++ levantado → candidato reescrito, p.ex.
 * Rust via FFI) sem nunca trocar o resultado provado do jogo pelo do candidato:
 *
 *  1. sc_ffi_catch_guest(ctx, fn, err)
 *     Chama `fn` (ScFn, convenção do runtime: empurra o endereço de retorno sentinela, o `ret`
 *     guest desfaz) dentro de try/catch. NENHUMA exceção C++ atravessa a fronteira:
 *       - ScGuestExceptionHandle (exceção guest, D7) → status SC_FFI_GUEST_EXCEPTION; rsp e os
 *         callee-saved (rbx, rbp, r12–r15) voltam aos valores de entrada, rax = rdx = 0, e a
 *         exceção é destruída (dtor guest + ___cxa_free_exception) — a não ser que ainda esteja
 *         na pilha de capturadas da thread (catch_count > 0), caso em que só é reportada;
 *       - std::exception / qualquer outra → SC_FFI_HOST_EXCEPTION (mesma restauração).
 *     Para ser exportada a Rust (`extern "C"`), retorna int32_t e preenche ScFfiError.
 *
 *  2. sc_shadow_record(site, ctx, bufs, n)
 *     Grava a ENTRADA de uma chamada (registradores, xmm0..15, MXCSR e os buffers declarados) em
 *     formato binário determinístico "SCSHREC1" (ver abaixo) em <dir>/<site>/<hash>.bin, com
 *     amostragem determinística 1/k por site (a 1ª chamada é sempre gravada; depois 1 a cada k).
 *     O nome é o FNV-1a 64 do conteúdo (com `seq` zerado): entradas idênticas deduplicam. Serve de corpus para o
 *     sc_diff_fn e para `cargo fuzz` (o leitor sc_shadow_read_record é o mesmo nos dois lados).
 *
 *  3. sc_shadow_verify(site, original, candidate, ctx, bufs, n, res)
 *     Executa o ORIGINAL (levantado, provado pelo gate) e o CANDIDATO sobre a mesma entrada, em
 *     estado isolado: os buffers declarados são salvos antes, restaurados antes do candidato e,
 *     no fim, ficam com o efeito do ORIGINAL — o jogo sempre segue com o resultado provado.
 *     Compara byte a byte: status (exceção ou não), rax/rdx (máscara), xmm0/xmm1 (máscara), rsp,
 *     callee-saved e cada buffer. Divergência → grava <repro_dir>/<site>/<hash>.bin (a entrada,
 *     formato SCSHREC1) + <hash>.txt (diagnóstico) e incrementa os contadores. Se o original
 *     lançou exceção guest, ela é relançada intacta depois da comparação (comportamento do
 *     original preservado); o candidato roda sob sc_ffi_catch_guest.
 *     Limite honesto: só os buffers DECLARADOS são isolados; efeitos fora deles (heap, globais não
 *     declaradas) não são desfeitos para o candidato — o site tem que declarar tudo o que a
 *     função toca (o sc_diff_fn H1/H2 é a prova estática disso; o shadow é a vigia em produção).
 *
 * Formato SCSHREC1 (little-endian, sem padding implícito):
 *   0   char[8]  "SCSHREC1"
 *   8   u32      versão (1)
 *   12  u32      nbufs
 *   16  u64      guest_addr da função
 *   24  u32      mxcsr
 *   28  u32      tamanho do nome (sem NUL)
 *   32  u64      seq (índice da chamada no site)
 *   40  u64[18]  rax rcx rdx rbx rsp rbp rsi rdi r8..r15 rip rflags
 *   184 u8[256]  xmm0..xmm15
 *   440 u8[nome]
 *   …   por buffer: u64 addr, u32 size, u32 flags, u8[size]
 *   fim u64      FNV-1a 64 de todos os bytes anteriores
 */
#ifndef SC_SHADOW_H
#define SC_SHADOW_H

#include <cstdint>
#include <string>
#include <vector>

#include "sc_cpu_ctx.h"

/* ---- 1. fronteira FFI ------------------------------------------------------------------------- */

enum : int32_t {
    SC_FFI_OK = 0,
    SC_FFI_GUEST_EXCEPTION = 1, /* exceção guest (___cxa_throw / rethrow / _Unwind_Resume) */
    SC_FFI_HOST_EXCEPTION = 2,  /* exceção C++ do host (std::exception ou outra) */
};

struct ScFfiError {
    int32_t status = SC_FFI_OK;
    uint32_t still_caught = 0; /* 1: exceção guest ainda na pilha de capturadas (não destruída) */
    uint64_t type_info = 0;    /* host; 0 se não houver */
    uint64_t obj = 0;          /* objeto da exceção guest (já liberado se still_caught == 0) */
    char what[160] = {};
};

extern "C" int32_t sc_ffi_catch_guest(CpuCtx *ctx, ScFn fn, ScFfiError *err);

/* ---- buffers declarados ------------------------------------------------------------------------ */

enum : uint32_t {
    SC_SHADOW_IN = 1u,      /* lido pela função */
    SC_SHADOW_OUT = 2u,     /* escrito pela função (comparado) */
    SC_SHADOW_INOUT = 3u,
    SC_SHADOW_VOLATILE = 4u /* restaurado/isolado, mas não comparado (cache, contador de estatística) */
};

struct ScShadowBuf {
    uint64_t addr;  /* endereço como o guest o vê (gravado no corpus) */
    void *host;     /* onde os bytes moram agora */
    uint32_t size;
    uint32_t flags; /* SC_SHADOW_* */
};

/* ---- 2. gravação ------------------------------------------------------------------------------ */

struct ScShadowSite {
    const char *name;        /* identificador do site (vira diretório; [A-Za-z0-9_.-]) */
    uint64_t guest_addr;     /* função original */
    uint32_t sample_k = 1;   /* grava/verifica 1 a cada k chamadas (1 = todas, 0 = nunca) */
    uint64_t rax_mask = ~0ull, rdx_mask = 0;  /* bits comparados no retorno inteiro */
    uint64_t xmm_mask[2][2] = {{0, 0}, {0, 0}}; /* xmm0, xmm1: bits comparados (retorno float) */
    bool compare_callee_saved = true;          /* rsp, rbx, rbp, r12–r15 têm que voltar iguais */
    /* estado interno (contadores atômicos por site) */
    uint64_t seq = 0;
};

/* Diretórios (padrão: $SC_SHADOW_DIR ou "repro"). Corpus em <dir>/corpus, divergências em <dir>. */
void sc_shadow_set_dir(const std::string &dir);
std::string sc_shadow_dir();

/* Serializa a entrada; *path recebe o arquivo gravado. false se esta chamada não foi amostrada
 * (path vazio) ou em erro de E/S (path com a mensagem prefixada por "erro: "). */
bool sc_shadow_record(ScShadowSite *site, const CpuCtx &ctx, const ScShadowBuf *bufs, uint32_t n,
                      std::string *path = nullptr);

/* Imagem binária da gravação (sem tocar em disco) e seu hash — base de record e verify. */
std::vector<uint8_t> sc_shadow_serialize(const char *name, uint64_t guest_addr, uint64_t seq, const CpuCtx &ctx,
                                         const ScShadowBuf *bufs, uint32_t n);
uint64_t sc_shadow_fnv1a64(const uint8_t *p, size_t n, uint64_t h = 0xcbf29ce484222325ull);

struct ScShadowRecBuf {
    uint64_t addr;
    uint32_t size, flags;
    std::vector<uint8_t> bytes;
};
struct ScShadowRecord {
    std::string name;
    uint64_t guest_addr = 0, seq = 0;
    uint32_t mxcsr = 0;
    CpuCtx ctx;                       /* GPRs, rip, rflags, xmm, mxcsr preenchidos */
    std::vector<ScShadowRecBuf> bufs;
};

/* Lê e valida (magic, versão, tamanhos, checksum). */
bool sc_shadow_parse_record(const uint8_t *p, size_t n, ScShadowRecord *out, std::string *error = nullptr);
bool sc_shadow_read_record(const std::string &path, ScShadowRecord *out, std::string *error = nullptr);

/* ---- 3. shadow execution ---------------------------------------------------------------------- */

struct ScShadowResult {
    bool verified = false;    /* esta chamada foi amostrada e comparada */
    bool diverged = false;
    int32_t orig_status = SC_FFI_OK, cand_status = SC_FFI_OK;
    std::string diag;         /* primeira(s) diferença(s) */
    std::string repro_path;   /* .bin gravado (vazio se não divergiu) */
};

struct ScShadowStats {
    uint64_t calls, verified, divergences, repro_written, orig_exceptions, cand_exceptions;
};
ScShadowStats sc_shadow_stats();
void sc_shadow_reset_stats();

/* Roda original e candidato (ver cabeçalho). Retorna o status do ORIGINAL; com
 * `rethrow_original` (padrão) uma exceção guest do original é relançada depois da comparação.
 * Sem amostragem nesta chamada, roda só o original (res->verified = false). */
int32_t sc_shadow_verify(ScShadowSite *site, ScFn original, ScFn candidate, CpuCtx *ctx, const ScShadowBuf *bufs,
                         uint32_t n, ScShadowResult *res = nullptr, bool rethrow_original = true);

#endif /* SC_SHADOW_H */
