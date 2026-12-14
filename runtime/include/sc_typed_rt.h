/*
 * sc_typed_rt.h — helpers inline do código emitido por `sc-recomp emit --typed [--native-sig]` (Fase 5,
 * Passos 5.2, 5.3 e 5.2b).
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
 *   Passo 5.2b (`--native-sig`), argumentos inteiros SysV opcionais e valor de retorno:
 *   rax = sc::call(ctx, sc_fn_X, ret, a0, a1, ...)   → ctx->rdi = a0; ctx->rsi = a1; ...; como sc::call; return ctx->rax;
 *   rax = sc::icall(ctx, alvo, ret, a0, ...)         → idem com sc_dispatch
 *   rax = sc::vcall(ctx, obj, slot_off, ret, a0, ...) → argumentos; vtbl = sc_load64(obj); ctx->rax = vtbl;
 *                                                    alvo = sc_load64(vtbl + slot_off); push; sc_dispatch; return ctx->rax;
 *                                                    (carga da vtable dobrada: mesma ordem D5 do `mov rax, [obj]; call [rax+slot]`)
 *   Acabamento visual (`self->campo`): `struct ScView_<Classe>` (namespace anônimo do .cpp) com um
 *   sc::FieldAt<T, Off> / sc::AddrAt<Off> por campo usado; `self` é a visão do `this` guest:
 *   self->campo                                     → sc::field_get<T>(self, Off)      (T = largura do campo)
 *   self->campo = v;                                → sc::field_set<T>(self, Off, v);
 *   self->campo.get<U>() / .set<U>(v)               → sc::field_get<U> / field_set<U> (largura U ≠ T)
 *   self->campo.addr()                              → self + Off  (endereço guest do campo)
 *   (uint64_t)self                                  → endereço guest do objeto (conversão implícita)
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
inline namespace SC_MEM_ABI_NS {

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

/* Acabamento visual: campo `Off` (largura T) do objeto guest em `base`, com a sintaxe de membro.
 * Cada acesso expande para exatamente sc::field_get/field_set (mesma carga/armazenamento TSO, D5).
 * Sem estado além da base (8 bytes); sem cópia (um `FieldAt` nunca é carregado "depois": toda
 * leitura acontece no ponto da expressão, como antes); `operator=` const porque escreve na memória
 * guest, não no objeto C++. 100% padrão (sem union/type punning): cada membro da visão guarda a
 * própria cópia da base e o otimizador desfaz a struct (SROA). */
template <class T, uint32_t Off>
struct FieldAt {
    static_assert(std::is_unsigned_v<T> && sizeof(T) <= 8, "sc::FieldAt: uint8..uint64");
    uint64_t base;
    SC_ALWAYS_INLINE explicit constexpr FieldAt(uint64_t b) : base(b) {}
    FieldAt(const FieldAt &) = delete;
    SC_ALWAYS_INLINE operator T() const { return field_get<T>(base, Off); }
    template <class U = T>
    SC_ALWAYS_INLINE U get() const {
        return field_get<U>(base, Off);
    }
    SC_ALWAYS_INLINE void operator=(std::type_identity_t<T> v) const { field_set<T>(base, Off, v); }
    /* `self->a = self->a`: lê e grava o campo (nunca copia a base) */
    SC_ALWAYS_INLINE void operator=(const FieldAt &o) const { field_set<T>(base, Off, o.get()); }
    template <class U>
    SC_ALWAYS_INLINE void set(std::type_identity_t<U> v) const {
        field_set<U>(base, Off, v);
    }
    SC_ALWAYS_INLINE uint64_t addr() const { return base + Off; }
};

/* Campo sem largura escalar provada (objeto embutido, vetor, xmm): só endereço e acesso explícito. */
template <uint32_t Off>
struct AddrAt {
    uint64_t base;
    SC_ALWAYS_INLINE explicit constexpr AddrAt(uint64_t b) : base(b) {}
    AddrAt(const AddrAt &) = delete;
    AddrAt &operator=(const AddrAt &) = delete;
    template <class U>
    SC_ALWAYS_INLINE U get() const {
        return field_get<U>(base, Off);
    }
    template <class U>
    SC_ALWAYS_INLINE void set(std::type_identity_t<U> v) const {
        field_set<U>(base, Off, v);
    }
    SC_ALWAYS_INLINE uint64_t addr() const { return base + Off; }
};

namespace detail {
/* Passo 5.2b: argumentos inteiros SysV na ordem rdi, rsi, rdx, rcx, r8, r9 (valor de 64 bits do
 * registrador; quem chama passa o valor exato que o original deixava no registrador).
 * Por referência: um `self->campo` (sc::FieldAt) é lido aqui, na ordem dos argumentos. */
template <class... A>
SC_ALWAYS_INLINE void set_args(CpuCtx *ctx, const A &...a) {
    static_assert(sizeof...(A) <= 6, "sc::call: no máximo 6 argumentos em registrador");
    const uint64_t v[sizeof...(A) + 1] = {static_cast<uint64_t>(a)..., 0};
    if constexpr (sizeof...(A) > 0) ctx->rdi = v[0];
    if constexpr (sizeof...(A) > 1) ctx->rsi = v[1];
    if constexpr (sizeof...(A) > 2) ctx->rdx = v[2];
    if constexpr (sizeof...(A) > 3) ctx->rcx = v[3];
    if constexpr (sizeof...(A) > 4) ctx->r8 = v[4];
    if constexpr (sizeof...(A) > 5) ctx->r9 = v[5];
    (void)v;
}
} // namespace detail

/* `call` guest (D6): empurra o endereço de retorno guest (offset de imagem) e chama.
 * Passo 5.2b: argumentos opcionais (rdi, rsi, ...) gravados no ctx antes do push; devolve ctx->rax.
 * Sem argumentos: exatamente o helper do 5.2/5.3. */
template <class... A>
SC_ALWAYS_INLINE uint64_t call(CpuCtx *ctx, FnPtr fn, uint64_t ret_off, const A &...args) {
    detail::set_args(ctx, args...);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    fn(ctx);
    return ctx->rax;
}
template <class... A>
SC_ALWAYS_INLINE uint64_t call_tso(CpuCtx *ctx, FnPtr fn, uint64_t ret_off, const A &...args) {
    detail::set_args(ctx, args...);
    /* Tier 0a: slot de retorno abaixo de rsp é estritamente thread-local (nenhuma outra thread lê). */
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    fn(ctx);
    return ctx->rax;
}
/* `call` indireto / import (D4): alvo já calculado (avaliado antes do push, como no x86). */
template <class... A>
SC_ALWAYS_INLINE uint64_t icall(CpuCtx *ctx, uint64_t target, uint64_t ret_off, const A &...args) {
    detail::set_args(ctx, args...);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
    return ctx->rax;
}
template <class... A>
SC_ALWAYS_INLINE uint64_t icall_tso(CpuCtx *ctx, uint64_t target, uint64_t ret_off, const A &...args) {
    detail::set_args(ctx, args...);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
    return ctx->rax;
}
/* `call qword ptr [vtbl + slot_off]`: a carga do slot acontece antes do push (D5: sc_load64 TSO). */
SC_ALWAYS_INLINE void vcall(CpuCtx *ctx, uint64_t vtbl, uint64_t slot_off, uint64_t ret_off) {
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}
SC_ALWAYS_INLINE void vcall_tso(CpuCtx *ctx, uint64_t vtbl, uint64_t slot_off, uint64_t ret_off) {
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
}

/* Passo 5.2b (`--native-sig`), com 1+ argumentos: `mov rax, [obj]; call [rax + slot_off]` com a
 * carga da vtable dobrada. Ordem das operações de memória do x86 (D5): argumentos (registradores,
 * avaliados antes), carga da vtable, carga do slot, push do retorno. `ctx->rax` = vtable, como o
 * original deixava. Devolve ctx->rax do chamado. (A forma de 4 parâmetros acima recebe a vtable.) */
template <class... A>
SC_ALWAYS_INLINE uint64_t vcall(CpuCtx *ctx, uint64_t obj, uint64_t slot_off, uint64_t ret_off, uint64_t a0, const A &...rest) {
    detail::set_args(ctx, a0, rest...);
    const uint64_t vtbl = sc_load64(obj);
    ctx->rax = vtbl;
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
    return ctx->rax;
}
template <class... A>
SC_ALWAYS_INLINE uint64_t vcall_tso(CpuCtx *ctx, uint64_t obj, uint64_t slot_off, uint64_t ret_off, uint64_t a0, const A &...rest) {
    detail::set_args(ctx, a0, rest...);
    const uint64_t vtbl = sc_load64(obj);
    ctx->rax = vtbl;
    const uint64_t target = sc_load64(vtbl + slot_off);
    sc_push64_stack(ctx, sc_img(ctx, ret_off));
    sc_dispatch(ctx, target);
    return ctx->rax;
}

/* `push r1; push r2; ...` consecutivos (Passo 5.3): os valores (registradores guest, nunca rsp) são
 * lidos na chamada — `push` só altera rsp e a pilha — e empurrados na mesma ordem do x86. */
template <class... V>
SC_ALWAYS_INLINE void push(CpuCtx *ctx, const V &...v) {
    static_assert((std::is_convertible_v<V, uint64_t> && ...), "sc::push: uint64_t");
    (sc_push64_stack(ctx, static_cast<uint64_t>(v)), ...);
}
template <class... V>
SC_ALWAYS_INLINE void push_tso(CpuCtx *ctx, const V &...v) {
    static_assert((std::is_convertible_v<V, uint64_t> && ...), "sc::push_tso: uint64_t");
    (sc_push64(ctx, static_cast<uint64_t>(v)), ...);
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

} // namespace SC_MEM_ABI_NS
} // namespace sc

#endif /* SC_TYPED_RT_H */
