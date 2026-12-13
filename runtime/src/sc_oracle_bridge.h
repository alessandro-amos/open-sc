/*
 * sc_oracle_bridge.h — descritor de desvio do oráculo (privado ao loader; incluído pelo .S).
 *
 * O desvio de 12 B no __text faz `movabs rax, &desc; jmp rax`. O descritor começa com código
 * (`jmp [rip+2]` → sc_oracle_enter) e segue com os dados que o trampolim lê via rax:
 *
 *   +0  FF 25 02 00 00 00   jmp qword ptr [rip+2]   (lê +8)
 *   +6  0F 0B               ud2
 *   +8  endereço de sc_oracle_enter (0 fora de x86_64: nunca executado)
 *   +16 ScFn manual_fn
 *   +24 image_base_host
 *   +32 endereço host da função desviada (vira ctx->rip)
 *   +40 image_offset (auditoria)
 *
 * Contrato do trampolim (x86_64): monta um CpuCtx na pilha com os registradores guest (rax = 0:
 * foi consumido pelo desvio, logo `al` de função variádica se perde), ctx->rsp aponta para o
 * endereço de retorno guest, chama manual_fn(ctx), exige ctx->rsp == entrada + 8 (o shim emula o
 * `ret`, D6), restaura GPRs/xmm/mxcsr/x87_cw/flags aritméticas do ctx e retorna ao chamador guest.
 */
#ifndef SC_ORACLE_BRIDGE_H
#define SC_ORACLE_BRIDGE_H

#define SC_ORACLE_DESC_ENTER 8
#define SC_ORACLE_DESC_FN 16
#define SC_ORACLE_DESC_IMAGE_BASE 24
#define SC_ORACLE_DESC_GUEST_PC 32
#define SC_ORACLE_DESC_IMAGE_OFFSET 40
#define SC_ORACLE_DESC_SIZE 48

/* Quadro do trampolim (relativo a rsp após `pushfq; sub rsp, FRAME`). */
#define SC_ORACLE_FRAME 512
#define SC_ORACLE_FN_SLOT 496    /* SC_CTX_SIZE */
#define SC_ORACLE_FLAGS_SLOT 512 /* rflags do pushfq */
#define SC_ORACLE_RET_SLOT 520   /* endereço de retorno guest = ctx->rsp na entrada */

#ifndef __ASSEMBLER__
#include <cstdint>

#include "sc_cpu_ctx.h"

static_assert(SC_ORACLE_FN_SLOT >= SC_CTX_SIZE, "quadro do trampolim pequeno para CpuCtx");

extern "C" {
#if defined(__x86_64__)
void sc_oracle_enter();
#endif
[[noreturn]] void sc_oracle_bad_return(CpuCtx *ctx);
}
#endif

#endif /* SC_ORACLE_BRIDGE_H */
