/*
 * sc_oracle_bridge.S — trampolim genérico do oráculo (D9): registradores guest ↔ CpuCtx.
 * Só existe em x86_64 (sc-oracle sob Rosetta 2). Contrato em sc_oracle_bridge.h.
 *
 * Entrada: rax = descritor do desvio, [rsp] = retorno guest, rsp ≡ 8 (mod 16).
 */
#if defined(__x86_64__)
#include "sc_cpu_ctx.h"
#include "sc_oracle_bridge.h"

    .intel_syntax noprefix
    .text
    .globl _sc_oracle_enter
    .p2align 4
_sc_oracle_enter:
    pushfq                                   /* rsp ≡ 0 (mod 16) */
    sub     rsp, SC_ORACLE_FRAME             /* CpuCtx em [rsp], alinhado a 16 */

    mov     qword ptr [rsp + SC_CTX_OFF_RCX], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_RDX], rdx
    mov     qword ptr [rsp + SC_CTX_OFF_RBX], rbx
    mov     qword ptr [rsp + SC_CTX_OFF_RBP], rbp
    mov     qword ptr [rsp + SC_CTX_OFF_RSI], rsi
    mov     qword ptr [rsp + SC_CTX_OFF_RDI], rdi
    mov     qword ptr [rsp + SC_CTX_OFF_R8], r8
    mov     qword ptr [rsp + SC_CTX_OFF_R9], r9
    mov     qword ptr [rsp + SC_CTX_OFF_R10], r10
    mov     qword ptr [rsp + SC_CTX_OFF_R11], r11
    mov     qword ptr [rsp + SC_CTX_OFF_R12], r12
    mov     qword ptr [rsp + SC_CTX_OFF_R13], r13
    mov     qword ptr [rsp + SC_CTX_OFF_R14], r14
    mov     qword ptr [rsp + SC_CTX_OFF_R15], r15

    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 0*16], xmm0
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 1*16], xmm1
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 2*16], xmm2
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 3*16], xmm3
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 4*16], xmm4
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 5*16], xmm5
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 6*16], xmm6
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 7*16], xmm7
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 8*16], xmm8
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 9*16], xmm9
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 10*16], xmm10
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 11*16], xmm11
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 12*16], xmm12
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 13*16], xmm13
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 14*16], xmm14
    movaps  xmmword ptr [rsp + SC_CTX_OFF_XMM + 15*16], xmm15
    stmxcsr dword ptr [rsp + SC_CTX_OFF_MXCSR]
    fnstcw  word ptr [rsp + SC_CTX_OFF_X87CW]

    xor     ecx, ecx
    mov     word ptr [rsp + SC_CTX_OFF_X87CW + 2], cx
    mov     qword ptr [rsp + SC_CTX_OFF_RAX], rcx      /* rax consumido pelo desvio */
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 0*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 1*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 2*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 3*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 4*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 5*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 6*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_MM + 7*8], rcx
    mov     qword ptr [rsp + SC_CTX_OFF_JMPBUFS], rcx
    /* Pilha x87 do soft-f80 vazia (FNINIT: TOP = 0, todos os tags vazios). */
    .irp    q, 0,1,2,3,4,5,6,7,8,9,10,11,12,13,14,15,16,17
    mov     qword ptr [rsp + SC_CTX_OFF_X87_ST + \q*8], rcx
    .endr

    mov     rcx, qword ptr [rax + SC_ORACLE_DESC_IMAGE_BASE]
    mov     qword ptr [rsp + SC_CTX_OFF_IMAGE_BASE], rcx
    mov     rcx, qword ptr [rax + SC_ORACLE_DESC_GUEST_PC]
    mov     qword ptr [rsp + SC_CTX_OFF_RIP], rcx
    mov     rcx, qword ptr [rax + SC_ORACLE_DESC_FN]
    mov     qword ptr [rsp + SC_ORACLE_FN_SLOT], rcx
    mov     rcx, qword ptr [rsp + SC_ORACLE_FLAGS_SLOT]
    mov     qword ptr [rsp + SC_CTX_OFF_RFLAGS], rcx
    lea     rcx, [rsp + SC_ORACLE_RET_SLOT]
    mov     qword ptr [rsp + SC_CTX_OFF_RSP], rcx

    cld
    mov     rdi, rsp
    call    qword ptr [rsp + SC_ORACLE_FN_SLOT]

    /* O shim/override tem de emular o `ret`: ctx->rsp == rsp de entrada + 8. */
    lea     rcx, [rsp + SC_ORACLE_RET_SLOT + 8]
    cmp     qword ptr [rsp + SC_CTX_OFF_RSP], rcx
    jne     Lsc_oracle_bad

    ldmxcsr dword ptr [rsp + SC_CTX_OFF_MXCSR]
    fldcw   word ptr [rsp + SC_CTX_OFF_X87CW]
    movaps  xmm0, xmmword ptr [rsp + SC_CTX_OFF_XMM + 0*16]
    movaps  xmm1, xmmword ptr [rsp + SC_CTX_OFF_XMM + 1*16]
    movaps  xmm2, xmmword ptr [rsp + SC_CTX_OFF_XMM + 2*16]
    movaps  xmm3, xmmword ptr [rsp + SC_CTX_OFF_XMM + 3*16]
    movaps  xmm4, xmmword ptr [rsp + SC_CTX_OFF_XMM + 4*16]
    movaps  xmm5, xmmword ptr [rsp + SC_CTX_OFF_XMM + 5*16]
    movaps  xmm6, xmmword ptr [rsp + SC_CTX_OFF_XMM + 6*16]
    movaps  xmm7, xmmword ptr [rsp + SC_CTX_OFF_XMM + 7*16]
    movaps  xmm8, xmmword ptr [rsp + SC_CTX_OFF_XMM + 8*16]
    movaps  xmm9, xmmword ptr [rsp + SC_CTX_OFF_XMM + 9*16]
    movaps  xmm10, xmmword ptr [rsp + SC_CTX_OFF_XMM + 10*16]
    movaps  xmm11, xmmword ptr [rsp + SC_CTX_OFF_XMM + 11*16]
    movaps  xmm12, xmmword ptr [rsp + SC_CTX_OFF_XMM + 12*16]
    movaps  xmm13, xmmword ptr [rsp + SC_CTX_OFF_XMM + 13*16]
    movaps  xmm14, xmmword ptr [rsp + SC_CTX_OFF_XMM + 14*16]
    movaps  xmm15, xmmword ptr [rsp + SC_CTX_OFF_XMM + 15*16]

    /* Só flags aritméticas + DF voltam do ctx (nunca TF/AC); bit 1 e IF ligados. */
    mov     rcx, qword ptr [rsp + SC_CTX_OFF_RFLAGS]
    and     rcx, 0xCD5
    or      rcx, 0x202
    mov     qword ptr [rsp + SC_ORACLE_FLAGS_SLOT], rcx

    mov     rax, qword ptr [rsp + SC_CTX_OFF_RAX]
    mov     rdx, qword ptr [rsp + SC_CTX_OFF_RDX]
    mov     rbx, qword ptr [rsp + SC_CTX_OFF_RBX]
    mov     rbp, qword ptr [rsp + SC_CTX_OFF_RBP]
    mov     rsi, qword ptr [rsp + SC_CTX_OFF_RSI]
    mov     rdi, qword ptr [rsp + SC_CTX_OFF_RDI]
    mov     r8, qword ptr [rsp + SC_CTX_OFF_R8]
    mov     r9, qword ptr [rsp + SC_CTX_OFF_R9]
    mov     r10, qword ptr [rsp + SC_CTX_OFF_R10]
    mov     r11, qword ptr [rsp + SC_CTX_OFF_R11]
    mov     r12, qword ptr [rsp + SC_CTX_OFF_R12]
    mov     r13, qword ptr [rsp + SC_CTX_OFF_R13]
    mov     r14, qword ptr [rsp + SC_CTX_OFF_R14]
    mov     r15, qword ptr [rsp + SC_CTX_OFF_R15]
    mov     rcx, qword ptr [rsp + SC_CTX_OFF_RCX]
    add     rsp, SC_ORACLE_FRAME
    popfq
    ret

Lsc_oracle_bad:
    mov     rdi, rsp
    call    _sc_oracle_bad_return
    ud2

#endif /* __x86_64__ */
