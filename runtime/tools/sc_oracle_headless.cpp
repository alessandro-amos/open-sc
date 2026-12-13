/*
 * sc_oracle_headless.cpp — Fase 3 (D9): o mesmo harness headless de sc_headless.cpp, mas executando
 * o __text ORIGINAL do SimCitysub (x86_64 sob Rosetta 2) com os MESMOS shims, o mesmo alocador
 * determinístico e os mesmos hints. A saída determinística é comparável linha a linha com a do lado
 * levantado (arm64).
 *
 * Como o código x86 nativo e o mundo ScFn (shims, overrides `manual`, harness) se encontram:
 *
 *   ScFn → x86 nativo   Tabela de dispatch sintética: cada slot de 16 B de __text tem um thunk JIT
 *                       (`lea rsi,[rip-7]; jmp hub`) que calcula o alvo e entra em
 *                       sc_hh_oracle_call_native(ctx, alvo): carrega GPRs/xmm/mxcsr/x87cw do CpuCtx,
 *                       troca rsp para a pilha guest (ctx->rsp + 8: o `call` reescreve o endereço de
 *                       retorno no mesmo lugar) e chama; na volta salva o estado no ctx e emula o
 *                       `ret` (ctx->rsp = entrada + 8, contrato D6). As 737 funções desalinhadas
 *                       têm thunks próprios; slots com desvio `manual` apontam direto para manual_fn.
 *   x86 nativo → ScFn   (a) os desvios `manual` de 12 B que o loader escreve no __text
 *                       (ScLoadOptions::overrides = g_sc_oracle_overrides) → sc_oracle_enter;
 *                       (b) os 4.899 slots da faixa de imports (803 funções + 4.096 dlsym), que o
 *                       loader deixa em int3: aqui cada slot vira `movabs rax,&desc; jmp rax` com um
 *                       descritor do mesmo formato (sc_oracle_bridge.h) cujo ScFn despacha pelo D4
 *                       (sc_dispatch_resolve(ctx, slot)) → shim registrado.
 *   Reentrada           Um shim chamado pela ponte roda em C na própria pilha guest, abaixo do rsp
 *                       guest; se ele chamar o guest de volta (qsort, pthread_once, atexit, overrides
 *                       D8…), sc_hh_frame_push detecta o rsp host abaixo de ctx->rsp na mesma pilha
 *                       e executa o nativo numa área abaixo do quadro host, copiando até 128 B de
 *                       argumentos de pilha.
 *
 * __unwind_info/__eh_frame da imagem são registrados no libunwind do host
 * (__unw_add_find_dynamic_unwind_sections) para backtraces/depuradores atravessarem o código nativo.
 * Limitação conhecida (boot_analysis.md B2): exceções C++ guest em código nativo não são suportadas —
 * a personality do guest é o import ___gxx_personality_v0 (shim que aborta) e o quadro de
 * sc_hh_oracle_call_native não tem CFI. O caminho de boot medido não lança.
 *
 * NUNCA executar sem antes conferir o binário: roda x86 do jogo de verdade (sob Rosetta 2).
 */
#include <mach-o/loader.h>
#include <sys/mman.h>

#include <atomic>

#include "sc_headless_common.h"
#include "sc_oracle_bridge.h"
#include "sc_recomp.h"

#if !defined(__x86_64__)
#error "sc_oracle_headless executa o __text x86_64 original: compile com -arch x86_64 (Rosetta 2)"
#endif

/* ---- libunwind: registro dinâmico de seções (macOS 14+; não está nos headers públicos) --------- */
struct unw_dynamic_unwind_sections {
    uintptr_t dso_base;
    uintptr_t dwarf_section;
    size_t dwarf_section_length;
    uintptr_t compact_unwind_section;
    size_t compact_unwind_section_length;
};
typedef int (*unw_find_dynamic_unwind_sections)(uintptr_t addr, struct unw_dynamic_unwind_sections *info);
extern "C" int __unw_add_find_dynamic_unwind_sections(unw_find_dynamic_unwind_sections find) __attribute__((weak_import));

/* ---- ponte ScFn → x86 nativo ---------------------------------------------------------------------- */
/* Quadro host de sc_hh_oracle_call_native (em [rsp] depois do prólogo; 64 B + 8 de alinhamento). */
struct HhFrame {
    HhFrame *prev;      /* +0  */
    uint64_t host_rsp;  /* +8  endereço deste quadro */
    CpuCtx *ctx;        /* +16 */
    uint64_t target;    /* +24 endereço host do código nativo */
    uint64_t entry_rsp; /* +32 ctx->rsp na entrada (aponta para o endereço de retorno guest) */
    uint64_t run_rsp;   /* +40 rsp real antes do `call` */
    uint32_t mxcsr;     /* +48 mxcsr host */
    uint16_t x87cw;     /* +52 x87 cw host */
    uint16_t pad0;
    uint64_t pad1;      /* +56 */
};
static_assert(sizeof(HhFrame) == 64, "HhFrame");
static_assert(offsetof(HhFrame, ctx) == 16 && offsetof(HhFrame, target) == 24 && offsetof(HhFrame, run_rsp) == 40 &&
                  offsetof(HhFrame, mxcsr) == 48 && offsetof(HhFrame, x87cw) == 52,
              "HhFrame: offsets usados no asm");

#define SCHH_STR2(x) #x
#define SCHH_STR(x) SCHH_STR2(x)
#define SCHH_C(off) "[rax + " SCHH_STR(off) "]"
#define SCHH_S(off) "[rsp + " SCHH_STR(off) "]"
#define SCHH_XMM(i) SCHH_STR(SC_CTX_OFF_XMM) " + " #i " * 16]"

extern "C" {
void sc_hh_oracle_call_native(CpuCtx *ctx, uint64_t target);
void sc_hh_frame_push(HhFrame *f);
HhFrame *sc_hh_frame_pop_and_store(const CpuCtx *regs);
}

/* clang-format off */
asm(
    ".intel_syntax noprefix\n"
    ".text\n"
    ".private_extern _sc_hh_oracle_call_native\n"
    ".globl _sc_hh_oracle_call_native\n"
    ".p2align 4\n"
    "_sc_hh_oracle_call_native:\n"              /* rdi = ctx, rsi = alvo; rsp ≡ 8 (mod 16) */
    "    push rbp\n"
    "    mov rbp, rsp\n"
    "    push rbx\n"
    "    push r12\n"
    "    push r13\n"
    "    push r14\n"
    "    push r15\n"
    "    sub rsp, 72\n"                         /* HhFrame em [rsp]; rsp ≡ 0 (mod 16) */
    "    mov qword ptr [rsp + 16], rdi\n"
    "    mov qword ptr [rsp + 24], rsi\n"
    "    stmxcsr dword ptr [rsp + 48]\n"
    "    fnstcw word ptr [rsp + 52]\n"
    "    mov rdi, rsp\n"
    "    call _sc_hh_frame_push\n"
    "    mov rax, qword ptr [rsp + 16]\n"       /* ctx */
    "    mov r11, qword ptr [rsp + 24]\n"       /* alvo */
    "    mov r10, qword ptr [rsp + 40]\n"       /* run_rsp */
    "    ldmxcsr dword ptr " SCHH_C(SC_CTX_OFF_MXCSR) "\n"
    "    fldcw word ptr " SCHH_C(SC_CTX_OFF_X87CW) "\n"
    "    movaps xmm0, xmmword ptr [rax + " SCHH_XMM(0) "\n"
    "    movaps xmm1, xmmword ptr [rax + " SCHH_XMM(1) "\n"
    "    movaps xmm2, xmmword ptr [rax + " SCHH_XMM(2) "\n"
    "    movaps xmm3, xmmword ptr [rax + " SCHH_XMM(3) "\n"
    "    movaps xmm4, xmmword ptr [rax + " SCHH_XMM(4) "\n"
    "    movaps xmm5, xmmword ptr [rax + " SCHH_XMM(5) "\n"
    "    movaps xmm6, xmmword ptr [rax + " SCHH_XMM(6) "\n"
    "    movaps xmm7, xmmword ptr [rax + " SCHH_XMM(7) "\n"
    "    movaps xmm8, xmmword ptr [rax + " SCHH_XMM(8) "\n"
    "    movaps xmm9, xmmword ptr [rax + " SCHH_XMM(9) "\n"
    "    movaps xmm10, xmmword ptr [rax + " SCHH_XMM(10) "\n"
    "    movaps xmm11, xmmword ptr [rax + " SCHH_XMM(11) "\n"
    "    movaps xmm12, xmmword ptr [rax + " SCHH_XMM(12) "\n"
    "    movaps xmm13, xmmword ptr [rax + " SCHH_XMM(13) "\n"
    "    movaps xmm14, xmmword ptr [rax + " SCHH_XMM(14) "\n"
    "    movaps xmm15, xmmword ptr [rax + " SCHH_XMM(15) "\n"
    "    mov rcx, qword ptr " SCHH_C(SC_CTX_OFF_RCX) "\n"
    "    mov rdx, qword ptr " SCHH_C(SC_CTX_OFF_RDX) "\n"
    "    mov rbx, qword ptr " SCHH_C(SC_CTX_OFF_RBX) "\n"
    "    mov rbp, qword ptr " SCHH_C(SC_CTX_OFF_RBP) "\n"
    "    mov rsi, qword ptr " SCHH_C(SC_CTX_OFF_RSI) "\n"
    "    mov r8, qword ptr " SCHH_C(SC_CTX_OFF_R8) "\n"
    "    mov r9, qword ptr " SCHH_C(SC_CTX_OFF_R9) "\n"
    "    mov r12, qword ptr " SCHH_C(SC_CTX_OFF_R12) "\n"
    "    mov r13, qword ptr " SCHH_C(SC_CTX_OFF_R13) "\n"
    "    mov r14, qword ptr " SCHH_C(SC_CTX_OFF_R14) "\n"
    "    mov r15, qword ptr " SCHH_C(SC_CTX_OFF_R15) "\n"
    "    mov rsp, r10\n"                        /* pilha guest */
    "    mov r10, qword ptr " SCHH_C(SC_CTX_OFF_R10) "\n"
    "    mov rdi, qword ptr " SCHH_C(SC_CTX_OFF_RDI) "\n"
    "    mov rax, qword ptr " SCHH_C(SC_CTX_OFF_RAX) "\n"
    "    cld\n"
    "    call r11\n"
    /* Volta do nativo: rsp = run_rsp. Estado em layout CpuCtx numa área de rascunho abaixo. */
    "    push rax\n"
    "    lea rax, [rsp + 8]\n"                  /* rsp real depois do `ret` nativo */
    "    lea rsp, [rsp - 1016]\n"
    "    and rsp, -16\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RCX) ", rcx\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RDX) ", rdx\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RBX) ", rbx\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RBP) ", rbp\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RSI) ", rsi\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RDI) ", rdi\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R8) ", r8\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R9) ", r9\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R10) ", r10\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R11) ", r11\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R12) ", r12\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R13) ", r13\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R14) ", r14\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_R15) ", r15\n"
    "    mov rcx, qword ptr [rax - 8]\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RAX) ", rcx\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RSP) ", rax\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(0) ", xmm0\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(1) ", xmm1\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(2) ", xmm2\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(3) ", xmm3\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(4) ", xmm4\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(5) ", xmm5\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(6) ", xmm6\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(7) ", xmm7\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(8) ", xmm8\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(9) ", xmm9\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(10) ", xmm10\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(11) ", xmm11\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(12) ", xmm12\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(13) ", xmm13\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(14) ", xmm14\n"
    "    movaps xmmword ptr [rsp + " SCHH_XMM(15) ", xmm15\n"
    "    stmxcsr dword ptr " SCHH_S(SC_CTX_OFF_MXCSR) "\n"
    "    fnstcw word ptr " SCHH_S(SC_CTX_OFF_X87CW) "\n"
    "    pushfq\n"
    "    pop rcx\n"
    "    mov qword ptr " SCHH_S(SC_CTX_OFF_RFLAGS) ", rcx\n"
    "    mov rdi, rsp\n"
    "    call _sc_hh_frame_pop_and_store\n"     /* → HhFrame* (quadro host) */
    "    mov rsp, rax\n"
    "    ldmxcsr dword ptr [rsp + 48]\n"
    "    fldcw word ptr [rsp + 52]\n"
    "    add rsp, 72\n"
    "    pop r15\n"
    "    pop r14\n"
    "    pop r13\n"
    "    pop r12\n"
    "    pop rbx\n"
    "    pop rbp\n"
    "    ret\n"
    ".att_syntax prefix\n");
/* clang-format on */

namespace {

/* Mesma pilha: o rsp host está abaixo de ctx->rsp a menos desta distância (pilhas guest = 8 MB). */
constexpr uint64_t kSameStackWindow = uint64_t(64) << 20;
/* Folga entre o quadro host e a área onde o nativo reentrante roda. */
constexpr uint64_t kReentryGap = 4096;
/* Argumentos de pilha copiados numa reentrada (16 argumentos além dos 6 em registrador). */
constexpr uint64_t kReentryArgBytes = 128;

thread_local HhFrame *t_hh_top = nullptr;
std::atomic<uint64_t> g_native_calls{0}; /* diagnóstico (todas as threads) */
std::atomic<uint64_t> g_reentries{0};

[[noreturn]] void hh_fatal(const char *msg, const HhFrame *f) {
    std::fprintf(stderr,
                 "\n[sc_oracle_headless] %s: alvo 0x%" PRIx64 " entry_rsp 0x%" PRIx64 " run_rsp 0x%" PRIx64 " (durante: %s)\n",
                 msg, f ? f->target : 0, f ? f->entry_rsp : 0, f ? f->run_rsp : 0, schh::g_progress);
    std::abort();
}

} // namespace

extern "C" void sc_hh_frame_push(HhFrame *f) {
    f->prev = t_hh_top;
    t_hh_top = f;
    f->host_rsp = reinterpret_cast<uint64_t>(f);
    f->entry_rsp = f->ctx->rsp;
    uint64_t run = f->entry_rsp + 8;
    g_native_calls.fetch_add(1, std::memory_order_relaxed);
    if (f->host_rsp < f->entry_rsp && f->entry_rsp - f->host_rsp < kSameStackWindow) {
        /* Reentrada: há quadros host (ponte + shim) entre o rsp host e o rsp guest. O nativo roda
         * abaixo do quadro host; argumentos de pilha vão junto. O limite superior da cópia é o
         * run_rsp do quadro mais externo desta pilha (acima dele pode não haver mapeamento). */
        const uint64_t src = f->entry_rsp + 8;
        uint64_t limit = 0;
        for (const HhFrame *g = f->prev; g; g = g->prev)
            if (g->run_rsp >= src && g->run_rsp - src < kSameStackWindow) limit = g->run_rsp;
        const uint64_t n = limit > src ? std::min(kReentryArgBytes, limit - src) : 0;
        run = (f->host_rsp - kReentryGap) & ~uint64_t(15);
        if (n) std::memcpy(reinterpret_cast<void *>(run), reinterpret_cast<const void *>(src), n);
        g_reentries.fetch_add(1, std::memory_order_relaxed);
    }
    f->run_rsp = run;
}

extern "C" HhFrame *sc_hh_frame_pop_and_store(const CpuCtx *r) {
    HhFrame *f = t_hh_top;
    if (!f) hh_fatal("retorno nativo sem quadro", nullptr);
    if (r->rsp != f->run_rsp) hh_fatal("pilha desequilibrada no retorno do código nativo", f);
    t_hh_top = f->prev;
    CpuCtx *c = f->ctx;
    c->rax = r->rax;
    c->rcx = r->rcx;
    c->rdx = r->rdx;
    c->rbx = r->rbx;
    c->rbp = r->rbp;
    c->rsi = r->rsi;
    c->rdi = r->rdi;
    c->r8 = r->r8;
    c->r9 = r->r9;
    c->r10 = r->r10;
    c->r11 = r->r11;
    c->r12 = r->r12;
    c->r13 = r->r13;
    c->r14 = r->r14;
    c->r15 = r->r15;
    std::memcpy(c->xmm, r->xmm, sizeof c->xmm);
    c->mxcsr = r->mxcsr;
    c->x87_cw = r->x87_cw;
    c->rflags = (r->rflags & 0xCD5) | 0x202; /* só flags aritméticas + DF */
    c->rsp = f->entry_rsp + 8;              /* `ret` emulado (D6) */
    return f;
}

namespace {

/* ---- tabelas de dispatch sintéticas (thunks JIT) ---------------------------------------------- */
constexpr uint64_t kPage = 16384;
constexpr uint64_t kHubBytes = 4096;
constexpr uint64_t kUnalignedStride = 32;

uint64_t align_up(uint64_t v, uint64_t a) { return (v + a - 1) & ~(a - 1); }

std::vector<ScFn> g_text_table;
std::vector<ScUnalignedEntry> g_unaligned_table;
void *g_thunks = nullptr;
size_t g_thunks_size = 0;

template <class T> void put(uint8_t *&p, T v) {
    std::memcpy(p, &v, sizeof v);
    p += sizeof v;
}

ScFn as_fn(const void *code) { return reinterpret_cast<ScFn>(const_cast<void *>(code)); }

bool make_tables(schh::State &st, ScDispatchTables *out, std::string *err) {
    const ScLoader &L = *st.loader;
    const uint64_t text_lo = L.text_base_host();
    const uint64_t len = (L.header().text_size + 15) / 16;
    const uint32_t nun = L.header().tables[SCFX_TABLE_UNALIGNED_FUNCS].count;
    const uint64_t *un = L.unaligned_offsets();

    g_thunks_size = align_up(kHubBytes + len * 16 + uint64_t(nun) * kUnalignedStride, kPage);
    void *m = ::mmap(nullptr, g_thunks_size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (m == MAP_FAILED) {
        *err = schh::fmt("mmap dos thunks (%zu B): %s", g_thunks_size, std::strerror(errno));
        return false;
    }
    g_thunks = m;
    auto *base = static_cast<uint8_t *>(m);
    std::memset(base, 0xCC, g_thunks_size);
    uint8_t *const hub = base;
    uint8_t *const thunks = base + kHubBytes;
    uint8_t *const uthunks = thunks + len * 16;
    const uint64_t call_native = reinterpret_cast<uint64_t>(&sc_hh_oracle_call_native);

    /* hub: rsi = endereço do thunk → rsi = text_lo + (thunk - thunks); jmp call_native(rdi = ctx, rsi). */
    uint8_t *p = hub;
    put<uint8_t>(p, 0x48), put<uint8_t>(p, 0xB8), put<uint64_t>(p, text_lo - reinterpret_cast<uint64_t>(thunks));
    put<uint8_t>(p, 0x48), put<uint8_t>(p, 0x01), put<uint8_t>(p, 0xC6); /* add rsi, rax */
    put<uint8_t>(p, 0x48), put<uint8_t>(p, 0xB8), put<uint64_t>(p, call_native);
    put<uint8_t>(p, 0xFF), put<uint8_t>(p, 0xE0); /* jmp rax */

    g_text_table.assign(len, nullptr);
    for (uint64_t i = 0; i < len; ++i) {
        uint8_t *t = thunks + i * 16;
        p = t;
        static const uint8_t kLeaRsi[7] = {0x48, 0x8D, 0x35, 0xF9, 0xFF, 0xFF, 0xFF}; /* lea rsi, [rip - 7] */
        std::memcpy(p, kLeaRsi, sizeof kLeaRsi);
        p += sizeof kLeaRsi;
        put<uint8_t>(p, 0xE9);
        put<int32_t>(p, static_cast<int32_t>(hub - (t + 12)));
        g_text_table[i] = as_fn(t);
    }
    g_unaligned_table.resize(nun);
    for (uint32_t j = 0; j < nun; ++j) {
        uint8_t *t = uthunks + uint64_t(j) * kUnalignedStride;
        p = t;
        put<uint8_t>(p, 0x48), put<uint8_t>(p, 0xBE), put<uint64_t>(p, L.base_host() + un[j]); /* movabs rsi */
        put<uint8_t>(p, 0x48), put<uint8_t>(p, 0xB8), put<uint64_t>(p, call_native);
        put<uint8_t>(p, 0xFF), put<uint8_t>(p, 0xE0);
        g_unaligned_table[j] = {un[j], as_fn(t)};
    }
    /* Desvios `manual`: o ScFn direto (evita nativo → desvio → sc_oracle_enter). */
    uint32_t direct = 0;
    for (uint32_t k = 0; k < g_sc_oracle_override_count; ++k) {
        const ScOracleOverride &o = g_sc_oracle_overrides[k];
        const uint64_t h = L.base_host() + o.image_offset;
        if ((h & 0xF) == 0 && h >= text_lo && h - text_lo < len * 16) {
            g_text_table[(h - text_lo) >> 4] = o.manual_fn;
            ++direct;
        } else {
            for (auto &e : g_unaligned_table)
                if (e.image_offset == o.image_offset) e.fn = o.manual_fn, ++direct;
        }
    }
    if (::mprotect(m, g_thunks_size, PROT_READ | PROT_EXEC) != 0) {
        *err = schh::fmt("mprotect(thunks, R|X): %s", std::strerror(errno));
        return false;
    }
    out->text_table = g_text_table.data();
    out->text_table_len = len;
    out->unaligned = g_unaligned_table.data();
    out->unaligned_count = nun;
    out->overrides = g_sc_oracle_overrides;
    out->override_count = g_sc_oracle_override_count;
    schh::log(st, "oráculo: %" PRIu64 " thunks de __text + %u desalinhados (%zu KB), %u desvios manual diretos", len,
              nun, g_thunks_size >> 10, direct);
    return true;
}

/* ---- slots de import: x86 nativo → shim (D4) ---------------------------------------------------- */
void import_entry(CpuCtx *ctx) {
    /* ctx (montado por sc_oracle_enter) tem rip = slot host; a pilha guest aponta para o retorno. */
    if (!ctx->jmp_bufs)
        if (const CpuCtx *t = sc_shims_thread_ctx()) ctx->jmp_bufs = t->jmp_bufs;
    sc_dispatch_resolve(ctx, ctx->rip)(ctx);
}

void *g_import_desc = nullptr;

bool install_import_trampolines(schh::State &st, std::string *err) {
    const ScLoader &L = *st.loader;
    const uint64_t lo = L.import_region_host(), hi = L.import_region_end_host();
    const uint64_t nslots = (hi - lo) / 16;
    const size_t dsize = align_up(nslots * SC_ORACLE_DESC_SIZE, kPage);
    void *d = ::mmap(nullptr, dsize, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (d == MAP_FAILED) {
        *err = schh::fmt("mmap dos descritores de import: %s", std::strerror(errno));
        return false;
    }
    g_import_desc = d;
    const uint64_t page_lo = lo & ~(kPage - 1);
    const uint64_t page_hi = align_up(L.base_host() + L.reservation_size(), kPage);
    if (::mprotect(reinterpret_cast<void *>(page_lo), page_hi - page_lo, PROT_READ | PROT_WRITE) != 0) {
        *err = schh::fmt("mprotect(faixa de imports, RW): %s", std::strerror(errno));
        return false;
    }
    const uint64_t enter = reinterpret_cast<uint64_t>(&sc_oracle_enter);
    const uint64_t fn = reinterpret_cast<uint64_t>(&import_entry);
    for (uint64_t i = 0; i < nslots; ++i) {
        const uint64_t slot = lo + 16 * i;
        auto *desc = static_cast<uint8_t *>(d) + i * SC_ORACLE_DESC_SIZE;
        static const uint8_t kJmpRip[8] = {0xFF, 0x25, 0x02, 0x00, 0x00, 0x00, 0x0F, 0x0B}; /* jmp [rip+2]; ud2 */
        std::memcpy(desc, kJmpRip, sizeof kJmpRip);
        const uint64_t fields[5] = {enter, fn, L.base_host(), slot, slot - L.base_host()};
        std::memcpy(desc + SC_ORACLE_DESC_ENTER, fields, sizeof fields);
        uint8_t code[16] = {0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0, 0xCC, 0xCC, 0xCC, 0xCC};
        const uint64_t da = reinterpret_cast<uint64_t>(desc);
        std::memcpy(code + 2, &da, 8);
        std::memcpy(reinterpret_cast<void *>(slot), code, sizeof code);
    }
    if (::mprotect(d, dsize, PROT_READ | PROT_EXEC) != 0 ||
        ::mprotect(reinterpret_cast<void *>(page_lo), page_hi - page_lo, PROT_READ | PROT_EXEC) != 0) {
        *err = schh::fmt("mprotect(trampolins de import, R|X): %s", std::strerror(errno));
        return false;
    }
    schh::log(st, "oráculo: %" PRIu64 " slots de import com trampolim (%u funções + %u dlsym)", nslots,
              L.header().import_func_count, L.header().import_dlsym_slots);
    return true;
}

/* ---- unwind --------------------------------------------------------------------------------------- */
struct UnwindInfo {
    uint64_t text_lo = 0, text_hi = 0, dso_base = 0;
    uint64_t unwind_info = 0, unwind_info_size = 0;
    uint64_t eh_frame = 0, eh_frame_size = 0;
} g_unwind;

int find_unwind_sections(uintptr_t addr, struct unw_dynamic_unwind_sections *info) {
    if (addr < g_unwind.text_lo || addr >= g_unwind.text_hi) return 0;
    info->dso_base = g_unwind.dso_base;
    info->dwarf_section = g_unwind.eh_frame;
    info->dwarf_section_length = g_unwind.eh_frame_size;
    info->compact_unwind_section = g_unwind.unwind_info;
    info->compact_unwind_section_length = g_unwind.unwind_info_size;
    return 1;
}

/* Lê __TEXT,__unwind_info/__eh_frame dos load commands da própria imagem (mach header no offset 0). */
bool locate_unwind_sections(const ScLoader &L, std::string *err) {
    const uint64_t base = L.base_host(), slide = L.slide(), end = L.image_end_host();
    mach_header_64 mh;
    std::memcpy(&mh, schh::gptr(base), sizeof mh);
    if (mh.magic != MH_MAGIC_64 || mh.sizeofcmds > 0x10000) {
        *err = "imagem sem mach_header_64 no offset 0";
        return false;
    }
    uint64_t lc = base + sizeof(mach_header_64);
    for (uint32_t i = 0; i < mh.ncmds; ++i) {
        load_command cmd;
        std::memcpy(&cmd, schh::gptr(lc), sizeof cmd);
        if (cmd.cmdsize < sizeof cmd) break;
        if (cmd.cmd == LC_SEGMENT_64) {
            segment_command_64 seg;
            std::memcpy(&seg, schh::gptr(lc), sizeof seg);
            for (uint32_t s = 0; s < seg.nsects; ++s) {
                section_64 sec;
                std::memcpy(&sec, schh::gptr(lc + sizeof seg + s * sizeof(section_64)), sizeof sec);
                if (std::strncmp(sec.segname, "__TEXT", 16) != 0) continue;
                const uint64_t h = sec.addr + slide;
                if (h < base || h + sec.size > end) continue;
                if (std::strncmp(sec.sectname, "__unwind_info", 16) == 0) g_unwind.unwind_info = h, g_unwind.unwind_info_size = sec.size;
                if (std::strncmp(sec.sectname, "__eh_frame", 16) == 0) g_unwind.eh_frame = h, g_unwind.eh_frame_size = sec.size;
            }
        }
        lc += cmd.cmdsize;
    }
    if (!g_unwind.unwind_info && !g_unwind.eh_frame) {
        *err = "__TEXT,__unwind_info/__eh_frame não encontrados";
        return false;
    }
    g_unwind.dso_base = base;
    g_unwind.text_lo = L.text_base_host();
    g_unwind.text_hi = L.text_end_host();
    return true;
}

bool register_unwind(schh::State &st) {
    std::string e;
    if (!locate_unwind_sections(*st.loader, &e)) {
        schh::log(st, "aviso: unwind não registrado: %s", e.c_str());
        return false;
    }
    if (!__unw_add_find_dynamic_unwind_sections) {
        schh::log(st, "aviso: __unw_add_find_dynamic_unwind_sections indisponível (macOS < 14): sem unwind do __text");
        return false;
    }
    if (__unw_add_find_dynamic_unwind_sections(&find_unwind_sections) != 0) {
        schh::log(st, "aviso: __unw_add_find_dynamic_unwind_sections falhou");
        return false;
    }
    schh::log(st, "oráculo: unwind registrado (__unwind_info 0x%" PRIx64 " +0x%" PRIx64 ", __eh_frame 0x%" PRIx64 " +0x%" PRIx64 ")",
              g_unwind.unwind_info, g_unwind.unwind_info_size, g_unwind.eh_frame, g_unwind.eh_frame_size);
    return true;
}

bool after_install(schh::State &st, std::string *err) {
    if (!install_import_trampolines(st, err)) return false;
    register_unwind(st);
    return true;
}

void report(schh::State &st) {
    schh::log(st, "oráculo: %" PRIu64 " entradas no código nativo, %" PRIu64 " reentradas (shim → guest)",
              g_native_calls.load(), g_reentries.load());
}

const schh::Backend kBackend = {
    "sc_oracle_headless", "x86_64", /*oracle_mode=*/true, g_sc_oracle_overrides, g_sc_oracle_override_count,
    make_tables, after_install, report,
};

} // namespace

int main(int argc, char **argv) { return schh::run_main(argc, argv, kBackend); }
