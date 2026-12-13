/*
 * sc_cpu_ctx.h — estado guest x86_64 (CpuCtx) compartilhado por sc-runtime, código gerado
 * (src/recomp/), src/manual e sc-oracle.
 *
 *  - GPRs na ordem de codificação x86 (rax, rcx, rdx, rbx, rsp, rbp, rsi, rdi, r8..r15).
 *  - xmm[16] alinhados a 16 B; mm[8] são os registradores MMX próprios (D2, sem aliasing x87).
 *  - mxcsr nasce 0x1F80 e x87_cw 0x037F (estado de thread nova, D2).
 *  - O trampolim do oráculo (runtime/src/sc_oracle_bridge.S) usa os offsets SC_CTX_OFF_* abaixo;
 *    os static_assert garantem que batem com a struct.
 *
 * Este arquivo também é incluído por assembly (.S): só macros fora de __ASSEMBLER__.
 */
#ifndef SC_CPU_CTX_H
#define SC_CPU_CTX_H

#define SC_CTX_OFF_RAX 0
#define SC_CTX_OFF_RCX 8
#define SC_CTX_OFF_RDX 16
#define SC_CTX_OFF_RBX 24
#define SC_CTX_OFF_RSP 32
#define SC_CTX_OFF_RBP 40
#define SC_CTX_OFF_RSI 48
#define SC_CTX_OFF_RDI 56
#define SC_CTX_OFF_R8 64
#define SC_CTX_OFF_R9 72
#define SC_CTX_OFF_R10 80
#define SC_CTX_OFF_R11 88
#define SC_CTX_OFF_R12 96
#define SC_CTX_OFF_R13 104
#define SC_CTX_OFF_R14 112
#define SC_CTX_OFF_R15 120
#define SC_CTX_OFF_RIP 128
#define SC_CTX_OFF_RFLAGS 136
#define SC_CTX_OFF_XMM 144 /* 16 × 16 B */
#define SC_CTX_OFF_MM 400  /* 8 × 8 B */
#define SC_CTX_OFF_MXCSR 464
#define SC_CTX_OFF_X87CW 468
#define SC_CTX_OFF_IMAGE_BASE 472
#define SC_CTX_OFF_JMPBUFS 480
#define SC_CTX_SIZE 496

#define SC_MXCSR_DEFAULT 0x1F80
#define SC_X87CW_DEFAULT 0x037F

#ifndef __ASSEMBLER__

#include <cstddef>
#include <cstdint>

/* Registrador XMM (128 bits). Código gerado deve ler/escrever lanes via memcpy, não por
 * type punning entre membros. */
union alignas(16) ScXmm {
    uint8_t u8[16];
    uint16_t u16[8];
    uint32_t u32[4];
    uint64_t u64[2];
    float f32[4];
    double f64[2];
};
static_assert(sizeof(ScXmm) == 16 && alignof(ScXmm) == 16, "ScXmm");

/* Tabela lateral por thread de jmp_buf host indexada pelo endereço do jmp_buf guest (D6).
 * Opaca aqui; definida pelo sc-runtime. */
struct ScJmpBufTable;

struct alignas(16) CpuCtx {
    uint64_t rax = 0, rcx = 0, rdx = 0, rbx = 0, rsp = 0, rbp = 0, rsi = 0, rdi = 0;
    uint64_t r8 = 0, r9 = 0, r10 = 0, r11 = 0, r12 = 0, r13 = 0, r14 = 0, r15 = 0;
    uint64_t rip = 0;    /* endereço guest (host = guest + slide) da instrução/função corrente */
    uint64_t rflags = 0x202;
    ScXmm xmm[16] = {};
    uint64_t mm[8] = {};
    uint32_t mxcsr = SC_MXCSR_DEFAULT;
    uint16_t x87_cw = SC_X87CW_DEFAULT;
    uint16_t pad0 = 0;
    uint8_t *image_base_host = nullptr; /* base_host da imagem carregada (D3) */
    ScJmpBufTable *jmp_bufs = nullptr;  /* tabela de jmp_buf da thread (D6) */
};

static_assert(offsetof(CpuCtx, rax) == SC_CTX_OFF_RAX, "CpuCtx.rax");
static_assert(offsetof(CpuCtx, rsp) == SC_CTX_OFF_RSP, "CpuCtx.rsp");
static_assert(offsetof(CpuCtx, rdi) == SC_CTX_OFF_RDI, "CpuCtx.rdi");
static_assert(offsetof(CpuCtx, r8) == SC_CTX_OFF_R8, "CpuCtx.r8");
static_assert(offsetof(CpuCtx, r15) == SC_CTX_OFF_R15, "CpuCtx.r15");
static_assert(offsetof(CpuCtx, rip) == SC_CTX_OFF_RIP, "CpuCtx.rip");
static_assert(offsetof(CpuCtx, rflags) == SC_CTX_OFF_RFLAGS, "CpuCtx.rflags");
static_assert(offsetof(CpuCtx, xmm) == SC_CTX_OFF_XMM, "CpuCtx.xmm");
static_assert(offsetof(CpuCtx, mm) == SC_CTX_OFF_MM, "CpuCtx.mm");
static_assert(offsetof(CpuCtx, mxcsr) == SC_CTX_OFF_MXCSR, "CpuCtx.mxcsr");
static_assert(offsetof(CpuCtx, x87_cw) == SC_CTX_OFF_X87CW, "CpuCtx.x87_cw");
static_assert(offsetof(CpuCtx, image_base_host) == SC_CTX_OFF_IMAGE_BASE, "CpuCtx.image_base_host");
static_assert(offsetof(CpuCtx, jmp_bufs) == SC_CTX_OFF_JMPBUFS, "CpuCtx.jmp_bufs");
static_assert(sizeof(CpuCtx) == SC_CTX_SIZE && alignof(CpuCtx) == 16, "CpuCtx");

/* Função recompilada, shim de import ou override manual: estado inteiro no CpuCtx. */
using ScFn = void (*)(CpuCtx *ctx);

/* Início de função desalinhado (addr & 0xF != 0); `image_offset` relativo a image_base. */
struct ScUnalignedEntry {
    uint64_t image_offset;
    ScFn fn;
};

/* Função `manual` do overrides.toml. No oráculo, o loader desvia `image_offset` (relativo a
 * image_base, nunca endereço guest absoluto) com um jmp de 12 bytes para `manual_fn`. */
struct ScOracleOverride {
    uint64_t image_offset;
    ScFn manual_fn;
    const char *reason;
};

#endif /* __ASSEMBLER__ */
#endif /* SC_CPU_CTX_H */
