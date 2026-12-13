/*
 * sc_eh.h — exceções C++ guest (D7): exceção guest = exceção C++ nativa do host.
 *
 * Modelo:
 *  - ___cxa_allocate_exception aloca [cabeçalho ScGuestException (64 B) | objeto] pelo alocador
 *    guest (__Znwm/__ZdlPv via dispatch, D3) — ou std::calloc/std::free se nenhum alocador guest
 *    foi instalado (testes isolados). O objeto fica alinhado a 16 B e zerado.
 *  - ___cxa_throw preenche o cabeçalho e faz `throw ScGuestExceptionHandle{ex}`. O cabeçalho mora
 *    no mesmo bloco do objeto, então o ponteiro de controle (`&e`, o que o landing pad recebe em
 *    rax) é estável durante catch aninhado, rethrow e _Unwind_Resume, até o ___cxa_end_catch que
 *    zera catch_count (sem rethrow pendente) destruí-lo.
 *  - Código levantado: cada `call` coberto por call site com landing pad vira
 *        try { ... } catch (const ScGuestExceptionHandle &sc_ex) {
 *            int32_t sc_sel = 0;
 *            if (!sc_eh_select(sc_ex, cadeia, n, ctx->image_base_host, &sc_sel)) throw;
 *            <restaura rsp/rbp/rbx/r12–r15>; ctx->rax = sc_ex.control_ptr(); ctx->rdx = sc_sel;
 *            goto L_<landing pad>;
 *        }
 *    (cleanup puro, action == 0: sem seleção, rdx = 0).
 *  - Seleção (Itanium ABI): só há 2 type_info no binário (std::exception e EA::ArgScript::cError,
 *    __class_type_info sem herança entre si), comparados por endereço; entrada nula = catch(...);
 *    filtro negativo = especificação de exceção (exceção fora da lista → landing pad com o
 *    seletor negativo, que chama ___cxa_call_unexpected).
 *  - Estado por thread: pilha de exceções capturadas (___cxa_begin_catch empilha,
 *    ___cxa_end_catch desempilha), como no libc++abi.
 *
 * Shims (void(CpuCtx*), argumentos SysV, emulam `ret` com ctx->rsp += 8 quando retornam):
 * sc_shim_cxa_allocate_exception, _free_exception, _throw, _begin_catch, _end_catch, _rethrow,
 * _call_unexpected, _get_exception_ptr, _current_exception_type e sc_shim_unwind_resume.
 */
#ifndef SC_EH_H
#define SC_EH_H

#include <cstdint>
#include <string>

#include "sc_cpu_ctx.h"

class ScRuntime;

/* Cabeçalho da exceção guest, imediatamente antes do objeto (obj - kScEhHeaderSize). Os 4
 * primeiros campos são os de D7; o resto é estado do runtime. */
struct ScGuestException {
    uint64_t obj;         /* endereço (host) do objeto de exceção */
    uint64_t type_info;   /* endereço (host = guest + slide) do std::type_info, ou 0 */
    uint64_t dtor;        /* endereço (host) do destrutor guest, ou 0 */
    uint32_t catch_count; /* handlers ativos (catch aninhado do mesmo objeto) */
    uint32_t rethrown;    /* 1 entre ___cxa_rethrow e o próximo ___cxa_begin_catch */
    ScGuestException *next_caught; /* pilha de capturadas da thread */
    uint64_t alloc_base;  /* endereço devolvido pelo alocador (para liberar) */
    uint32_t alloc_kind;  /* kScEhAllocGuest / kScEhAllocHost */
    uint32_t magic;       /* kScEhMagic: confere ponteiros de controle vindos do guest */
    uint64_t reserved;
};

inline constexpr uint64_t kScEhHeaderSize = 64;
inline constexpr uint32_t kScEhMagic = 0x5C0EC0DEu;
inline constexpr uint32_t kScEhAllocGuest = 1;
inline constexpr uint32_t kScEhAllocHost = 2;
static_assert(sizeof(ScGuestException) <= kScEhHeaderSize && kScEhHeaderSize % 16 == 0, "ScGuestException");

/* O que o host lança/captura. Trivial: a exceção guest vive no bloco do objeto. */
struct ScGuestExceptionHandle {
    ScGuestException *ex;
    uint64_t control_ptr() const { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(ex)); }
};

/* Registro de uma cadeia da action table já resolvido pelo lifter (sc-recomp lift/eh.rs).
 *  filter > 0: catch; type_off = offset de imagem do type_info (0 = catch(...)).
 *  filter == 0: cleanup.
 *  filter < 0: especificação de exceção; spec[0..nspec) = offsets de imagem (nspec 0 = throw()). */
struct ScEhFilter {
    int32_t filter;
    uint32_t nspec;
    uint64_t type_off;
    const uint64_t *spec;
};

/* type_info `type_off` (offset de imagem) é o tipo de `e`? 0 = catch(...) casa com tudo. */
inline bool sc_eh_type_is(const ScGuestException &e, uint64_t type_off, const uint8_t *image_base) {
    if (type_off == 0) return true;
    return e.type_info == static_cast<uint64_t>(reinterpret_cast<uintptr_t>(image_base)) + type_off;
}

/* Um registro de action seleciona o landing pad? (> 0: tipo casa; < 0: tipo fora da
 * especificação; 0: cleanup nunca "seleciona" por si — ver sc_eh_select). */
inline bool sc_eh_match_action(const ScGuestException &e, const ScEhFilter &f, const uint8_t *image_base) {
    if (f.filter > 0) return sc_eh_type_is(e, f.type_off, image_base);
    if (f.filter < 0) {
        for (uint32_t i = 0; i < f.nspec; ++i)
            if (f.spec[i] != 0 && sc_eh_type_is(e, f.spec[i], image_base)) return false;
        return true;
    }
    return false;
}

/* Percorre a cadeia de action de um call site (Itanium ABI). true → entrar no landing pad com
 * rdx = *sel (o tfilter que casou, ou 0 se só houver cleanup); false → continuar desenrolando. */
inline bool sc_eh_select(const ScGuestExceptionHandle &h, const ScEhFilter *chain, uint32_t n, const uint8_t *image_base,
                         int32_t *sel) {
    bool cleanup = false;
    for (uint32_t i = 0; i < n; ++i) {
        if (chain[i].filter == 0) {
            cleanup = true;
            continue;
        }
        if (sc_eh_match_action(*h.ex, chain[i], image_base)) {
            *sel = chain[i].filter;
            return true;
        }
    }
    *sel = 0;
    return cleanup;
}

/* ---- ABI C++ guest (helpers diretos; os shims abaixo só leem registradores e chamam estes) ---- */

/* Alocador guest: endereços host de `operator new(size_t)` / `operator delete(void*)` da imagem
 * (__Znwm / __ZdlPv, definições fortes de EA::Allocator, D3). 0/0 → std::calloc/std::free. */
void sc_eh_set_guest_allocator(uint64_t operator_new_host, uint64_t operator_delete_host);

uint64_t sc_cxa_allocate_exception(CpuCtx *ctx, uint64_t size);
void sc_cxa_free_exception(CpuCtx *ctx, uint64_t obj);
[[noreturn]] void sc_cxa_throw(CpuCtx *ctx, uint64_t obj, uint64_t type_info, uint64_t dtor);
uint64_t sc_cxa_begin_catch(CpuCtx *ctx, uint64_t control_ptr);
void sc_cxa_end_catch(CpuCtx *ctx);
[[noreturn]] void sc_cxa_rethrow(CpuCtx *ctx);
[[noreturn]] void sc_unwind_resume(CpuCtx *ctx, uint64_t control_ptr);
[[noreturn]] void sc_cxa_call_unexpected(CpuCtx *ctx, uint64_t control_ptr);
uint64_t sc_cxa_get_exception_ptr(CpuCtx *ctx, uint64_t control_ptr);
uint64_t sc_cxa_current_exception_type(); /* type_info da capturada do topo, ou 0 */

/* Diagnóstico/testes: exceção capturada do topo da thread e profundidade da pilha. */
ScGuestException *sc_eh_caught_top();
uint32_t sc_eh_caught_depth();
/* Cabeçalho de um ponteiro de controle vindo do guest (aborta com diagnóstico se inválido). */
ScGuestException *sc_eh_from_control(CpuCtx *ctx, uint64_t control_ptr, const char *who);

extern "C" {
void sc_shim_cxa_allocate_exception(CpuCtx *ctx); /* rdi = size → rax = obj */
void sc_shim_cxa_free_exception(CpuCtx *ctx);     /* rdi = obj */
void sc_shim_cxa_throw(CpuCtx *ctx);              /* rdi = obj, rsi = type_info, rdx = dtor; não retorna */
void sc_shim_cxa_begin_catch(CpuCtx *ctx);        /* rdi = &e → rax = obj */
void sc_shim_cxa_end_catch(CpuCtx *ctx);
void sc_shim_cxa_rethrow(CpuCtx *ctx);            /* não retorna */
void sc_shim_unwind_resume(CpuCtx *ctx);          /* rdi = &e; não retorna */
void sc_shim_cxa_call_unexpected(CpuCtx *ctx);    /* rdi = &e; std::terminate */
void sc_shim_cxa_get_exception_ptr(CpuCtx *ctx);  /* rdi = &e → rax = obj */
void sc_shim_cxa_current_exception_type(CpuCtx *ctx); /* → rax = type_info */
}

/* Registra no runtime os shims de exceção (___cxa_*, __Unwind_Resume) e de setjmp/longjmp
 * (_longjmp como valor, D6) dos imports presentes. Definido em sc_eh_register.cpp. */
bool sc_register_eh_setjmp_shims(ScRuntime &rt, std::string *error = nullptr);

#endif /* SC_EH_H */
