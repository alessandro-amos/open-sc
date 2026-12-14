/*
 * sc_typed_rt.h — helpers inline do código emitido por `sc-recomp emit --typed` (Fase 5, Passo 5.2).
 *
 * Açúcar sintático puro sobre os helpers do lifter (sc_lift_rt.h): cada função aqui expande para
 * exatamente as mesmas chamadas que o emissor clássico escreveria por extenso, então a semântica
 * (D5 TSO, D2 flags/FP, D6 pilha) não muda:
 *
 *   sc::get<T>(a) / sc::set<T>(a, v)                → sc_load{8,16,32,64}(a) / sc_store{8,16,32,64}(a, v)
 *   sc::field_get<T>(base, off)                     → sc::get<T>(base + off)
 *   sc::field_set<T>(base, off, v)                  → sc::set<T>(base + off, v)
 *   sc::call(ctx, sc_fn_X, ret)                     → sc_push64_stack(ctx, sc_img(ctx, ret)); sc_fn_X(ctx);
 *   sc::icall(ctx, alvo, ret)                       → sc_push64_stack(ctx, sc_img(ctx, ret)); sc_dispatch(ctx, alvo);
 *   sc::vcall(ctx, vtbl, slot_off, ret)             → alvo = sc_load64(vtbl + slot_off); depois como icall
 *   (variantes *_tso: sc_push64 em vez de sc_push64_stack, para frames que escapam — D5)
 *   return sc::ret(ctx[, n]);                       → ctx->rsp += n (8 + imm16 do `ret`); return;   (D6)
 *   sc::push(ctx, a, b, ...) / sc::pop(ctx, a, b, ...) → sc_push64_stack(ctx, a); sc_push64_stack(ctx, b); ... /
 *                                                    a = sc_pop64_stack(ctx); b = sc_pop64_stack(ctx); ...   (Passo 5.3)
 *   (variantes *_tso: sc_push64 / sc_pop64)
 *   sc::EhSnap sc_eh; sc_eh.save(ctx) / sc_eh.restore(ctx) → sc_eh_rsp = ctx->rsp; ... / ctx->rsp = sc_eh_rsp; ... (D7, Passo 5.3)
 *   sc::jcc_<cc>(rflags)                            → predicado x86 do Jcc sobre um valor RFLAGS exato
 *                                                    (ex.: sc::jcc_ne(sc_ucomiss(a, b, mxcsr)) = ZF == 0,
 *                                                     falso em NaN porque ucomiss não ordenado dá ZF=PF=CF=1)
 *
 * Compilar com as mesmas flags do código levantado (D2): -std=c++20 -fno-strict-aliasing -fwrapv
 * -ffp-contract=off -DSC_TSO=0|1 (nunca -ffast-math).
 */
#ifndef SC_TYPED_RT_H
#define SC_TYPED_RT_H

#include "sc_lift_rt.h"

#include <type_traits>

namespace sc {

using FnPtr = void (*)(CpuCtx *);

template <class T>
SC_ALWAYS_INLINE T get(uint64_t a) {
    static_assert(std::is_unsigned_v<T> && sizeof(T) <= 8, "sc::get: uint8..uint64");
    if constexpr (sizeof(T) == 1) {
        return sc_load8(a);
    } else if constexpr (sizeof(T) == 2) {
        return sc_load16(a);
    } else if constexpr (sizeof(T) == 4) {
        return sc_load32(a);
    } else {
        return sc_load64(a);
    }
}

template <class T>
SC_ALWAYS_INLINE void set(uint64_t a, T v) {
    static_assert(std::is_unsigned_v<T> && sizeof(T) <= 8, "sc::set: uint8..uint64");
    if constexpr (sizeof(T) == 1) {
        sc_store8(a, v);
    } else if constexpr (sizeof(T) == 2) {
        sc_store16(a, v);
    } else if constexpr (sizeof(T) == 4) {
        sc_store32(a, v);
    } else {
        sc_store64(a, v);
    }
}

/* Campo de objeto guest: `base` = this (endereço guest), `off` = sc_off::<Classe>::<campo>. */
template <class T>
SC_ALWAYS_INLINE T field_get(uint64_t base, uint64_t off) {
    return get<T>(base + off);
}
template <class T>
SC_ALWAYS_INLINE void field_set(uint64_t base, uint64_t off, std::type_identity_t<T> v) {
    set<T>(base + off, v);
}

/* `call` guest (D6): empurra o endereço de retorno guest (offset de imagem) e chama. */
SC_ALWAYS_INLINE void call(CpuCtx *ctx, FnPtr fn, uint64_t ret_off) {
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    fn(ctx);
}
SC_ALWAYS_INLINE void call_tso(CpuCtx *ctx, FnPtr fn, uint64_t ret_off) {
    sc_push64(ctx, sc_img(ctx, ret_off));
    fn(ctx);
}
/* `call` indireto / import (D4): alvo já calculado (avaliado antes do push, como no x86). */
SC_ALWAYS_INLINE void icall(CpuCtx *ctx, uint64_t target, uint64_t ret_off) {
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}
SC_ALWAYS_INLINE void icall_tso(CpuCtx *ctx, uint64_t target, uint64_t ret_off) {
    sc_push64(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}
/* `call qword ptr [vtbl + slot_off]`: a carga do slot acontece antes do push (D5: sc_load64 TSO). */
SC_ALWAYS_INLINE void vcall(CpuCtx *ctx, uint64_t vtbl, uint64_t slot_off, uint64_t ret_off) {
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}
SC_ALWAYS_INLINE void vcall_tso(CpuCtx *ctx, uint64_t vtbl, uint64_t slot_off, uint64_t ret_off) {
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}

/* `push r1; push r2; ...` consecutivos (Passo 5.3): os valores (registradores guest, nunca rsp) são
 * lidos na chamada — `push` só altera rsp e a pilha — e empurrados na mesma ordem do x86. */
template <class... V>
SC_ALWAYS_INLINE void push(CpuCtx *ctx, V... v) {
    static_assert((std::is_same_v<V, uint64_t> && ...), "sc::push: uint64_t");
    (sc_push64_stack(ctx, v), ...);
}
template <class... V>
SC_ALWAYS_INLINE void push_tso(CpuCtx *ctx, V... v) {
    static_assert((std::is_same_v<V, uint64_t> && ...), "sc::push_tso: uint64_t");
    (sc_push64(ctx, v), ...);
}
/* `pop r1; pop r2; ...` consecutivos: um pop por registrador, da esquerda para a direita (fold de vírgula). */
template <class... R>
SC_ALWAYS_INLINE void pop(CpuCtx *ctx, R &...r) {
    static_assert((std::is_same_v<R, uint64_t> && ...), "sc::pop: uint64_t&");
    ((r = sc_pop64_stack(ctx)), ...);
}
template <class... R>
SC_ALWAYS_INLINE void pop_tso(CpuCtx *ctx, R &...r) {
    static_assert((std::is_same_v<R, uint64_t> && ...), "sc::pop_tso: uint64_t&");
    ((r = sc_pop64(ctx)), ...);
}

/* Snapshot D7 do call site (Passo 5.3): os mesmos 7 registradores, na mesma ordem, dos locais
 * `sc_eh_*` do emissor clássico; `save` antes do `try`, `restore` no `catch` (antes do landing pad). */
struct EhSnap {
    uint64_t rsp = 0, rbp = 0, rbx = 0, r12 = 0, r13 = 0, r14 = 0, r15 = 0;
    SC_ALWAYS_INLINE void save(const CpuCtx *ctx) {
        rsp = ctx->rsp;
        rbp = ctx->rbp;
        rbx = ctx->rbx;
        r12 = ctx->r12;
        r13 = ctx->r13;
        r14 = ctx->r14;
        r15 = ctx->r15;
    }
    SC_ALWAYS_INLINE void restore(CpuCtx *ctx) const {
        ctx->rsp = rsp;
        ctx->rbp = rbp;
        ctx->rbx = rbx;
        ctx->r12 = r12;
        ctx->r13 = r13;
        ctx->r14 = r14;
        ctx->r15 = r15;
    }
};

/* `ret` / `ret imm16` guest (D6): o endereço de retorno empurrado pelo chamador é descartado. */
SC_ALWAYS_INLINE void ret(CpuCtx *ctx, uint64_t n = 8) {
    ctx->rsp += n;
}

/* Predicados dos 16 Jcc sobre um valor RFLAGS (mesma tabela de InsnCx::cond no lifter). */
SC_ALWAYS_INLINE bool jcc_o(uint64_t f) { return (f & SC_OF) != 0; }
SC_ALWAYS_INLINE bool jcc_no(uint64_t f) { return (f & SC_OF) == 0; }
SC_ALWAYS_INLINE bool jcc_b(uint64_t f) { return (f & SC_CF) != 0; }
SC_ALWAYS_INLINE bool jcc_ae(uint64_t f) { return (f & SC_CF) == 0; }
SC_ALWAYS_INLINE bool jcc_e(uint64_t f) { return (f & SC_ZF) != 0; }
SC_ALWAYS_INLINE bool jcc_ne(uint64_t f) { return (f & SC_ZF) == 0; }
SC_ALWAYS_INLINE bool jcc_be(uint64_t f) { return (f & (SC_CF | SC_ZF)) != 0; }
SC_ALWAYS_INLINE bool jcc_a(uint64_t f) { return (f & (SC_CF | SC_ZF)) == 0; }
SC_ALWAYS_INLINE bool jcc_s(uint64_t f) { return (f & SC_SF) != 0; }
SC_ALWAYS_INLINE bool jcc_ns(uint64_t f) { return (f & SC_SF) == 0; }
SC_ALWAYS_INLINE bool jcc_p(uint64_t f) { return (f & SC_PF) != 0; }
SC_ALWAYS_INLINE bool jcc_np(uint64_t f) { return (f & SC_PF) == 0; }
SC_ALWAYS_INLINE bool jcc_l(uint64_t f) { return ((f & SC_SF) != 0) != ((f & SC_OF) != 0); }
SC_ALWAYS_INLINE bool jcc_ge(uint64_t f) { return ((f & SC_SF) != 0) == ((f & SC_OF) != 0); }
SC_ALWAYS_INLINE bool jcc_le(uint64_t f) { return (f & SC_ZF) != 0 || ((f & SC_SF) != 0) != ((f & SC_OF) != 0); }
SC_ALWAYS_INLINE bool jcc_g(uint64_t f) { return (f & SC_ZF) == 0 && ((f & SC_SF) != 0) == ((f & SC_OF) != 0); }

} // namespace sc

#endif /* SC_TYPED_RT_H */
