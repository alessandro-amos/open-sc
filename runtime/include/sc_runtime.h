/*
 * sc_runtime.h — base do sc-runtime da Fase 2: pilha virtual (D6), tabela de shims de import e
 * dispatch exato de endereços guest (D4).
 *
 * Leve de propósito (incluído por todo .cpp levantado via sc_lift_rt.h): não puxa sc_loader.h.
 *
 * Endereços: o dispatch recebe o valor que o código guest tem em registrador/memória, ou seja,
 * o endereço "host" (guest + slide, D3/D4). A imagem é carregada alinhada a 16 KB, então
 * (host & 0xF) == (guest & 0xF).
 *
 * Dispatch (D4), em sc_dispatch_resolve():
 *   1. faixa de imports [import_lo, import_hi): slot de 16 B → shim registrado (slots de função
 *      e, depois deles, os de dlsym); não registrado ou desalinhado no slot → abort com o nome;
 *   2. __text, (addr & 0xF) == 0 → g_sc_text_table[(addr - text_base) >> 4];
 *   3. __text, (addr & 0xF) != 0 → busca binária em g_sc_unaligned_table (nunca a tabela direta);
 *   4. qualquer outro caso ou entrada nullptr → abort com endereço guest, offset e ctx->rip.
 */
#ifndef SC_RUNTIME_H
#define SC_RUNTIME_H

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>
#include <string_view>
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_mem.h"
#include "sc_recomp.h"

class ScLoader;
class ScRuntime;

/* ---- pilha virtual (D6) ------------------------------------------------------------------------ */

class ScVirtualStack {
public:
    static constexpr size_t kDefaultSize = size_t(8) << 20; /* 8 MB utilizáveis */
    static constexpr size_t kGuardSize = size_t(16) << 10;  /* 16 KB PROT_NONE abaixo */

    /* size: múltiplo de 16 KB. mmap_hint != 0 (D9): múltiplo de 16 KB; o SO tem de honrar
     * exatamente (endereço da guard page), senão falha. nullptr em erro, com *error. */
    static std::unique_ptr<ScVirtualStack> create(size_t size = kDefaultSize, uint64_t mmap_hint = 0,
                                                  std::string *error = nullptr);
    ~ScVirtualStack();
    ScVirtualStack(const ScVirtualStack &) = delete;
    ScVirtualStack &operator=(const ScVirtualStack &) = delete;

    uint64_t guard_base() const { return map_base_; }               /* início da guard page */
    uint64_t base() const { return map_base_ + kGuardSize; }        /* menor endereço utilizável */
    uint64_t top() const { return (base() + size_) & ~uint64_t(15); } /* rsp inicial, alinhado a 16 */
    size_t size() const { return size_; }
    bool contains(uint64_t addr) const { return addr >= base() && addr < base() + size_; }

private:
    ScVirtualStack() = default;
    uint64_t map_base_ = 0;
    size_t size_ = 0;
};

/* ---- estado do dispatch ------------------------------------------------------------------------ */

/* POD lido pelo caminho rápido inline; preenchido por ScRuntime::install(). */
struct ScDispatchState {
    uint64_t text_lo = 0, text_hi = 0;     /* [__text) host */
    uint64_t import_lo = 0, import_hi = 0; /* faixa de imports host (slots de função + dlsym) */
    uint64_t base_host = 0;                /* para image_offset e diagnóstico */
    uint64_t slide = 0;
    const ScFn *text_table = nullptr;
    uint64_t text_table_len = 0;
    const ScUnalignedEntry *unaligned = nullptr;
    uint32_t unaligned_count = 0;
    uint32_t import_slots = 0; /* import_func_count + import_dlsym_slots */
    const ScFn *import_shims = nullptr;
    const ScRuntime *runtime = nullptr;
};

extern ScDispatchState g_sc_dispatch;

/* Caminho lento: unaligned, falhas e diagnóstico. Devolve a função ou aborta. */
extern "C" ScFn sc_dispatch_slow(CpuCtx *ctx, uint64_t addr);
extern "C" [[noreturn]] void sc_dispatch_fail(CpuCtx *ctx, uint64_t addr, const char *why);

/* Armadilhas do código levantado (sc-recomp lift). Todas abortam com diagnóstico; os endereços
 * `guest_*` são os originais do binário (0x1000xxxxx), constantes no código gerado. */
extern "C" [[noreturn]] void sc_trap_invalid_switch(CpuCtx *ctx, uint64_t guest_site, uint64_t value);
extern "C" [[noreturn]] void sc_trap_ud2(CpuCtx *ctx, uint64_t guest_addr);
extern "C" [[noreturn]] void sc_trap_int3(CpuCtx *ctx, uint64_t guest_addr);
extern "C" [[noreturn]] void sc_trap_noreturn(CpuCtx *ctx, uint64_t guest_call_site); /* noreturn voltou */
extern "C" [[noreturn]] void sc_trap_divide(CpuCtx *ctx, uint64_t guest_addr);        /* #DE */
extern "C" [[noreturn]] void sc_trap_unsupported(CpuCtx *ctx, uint64_t guest_addr, const char *insn);

/* Resolve `addr` (host) para a função a chamar. Nunca devolve nullptr (aborta). */
SC_ALWAYS_INLINE ScFn sc_dispatch_resolve(CpuCtx *ctx, uint64_t addr) {
    const ScDispatchState &d = g_sc_dispatch;
    if ((addr & 0xF) == 0 && addr - d.text_lo < d.text_hi - d.text_lo) {
        const ScFn f = d.text_table[(addr - d.text_lo) >> 4];
        if (f) [[likely]]
            return f;
    }
    return sc_dispatch_slow(ctx, addr);
}

/* call/jmp indireto: chama a função guest em `addr`. Tail call no lifter:
 *     [[clang::musttail]] return sc_dispatch_resolve(ctx, target)(ctx);            */
SC_ALWAYS_INLINE void sc_dispatch(CpuCtx *ctx, uint64_t addr) { sc_dispatch_resolve(ctx, addr)(ctx); }

/* Endereço de retorno empurrado por sc_call_guest (o runtime chamando código guest). */
inline constexpr uint64_t kScGuestReturnSentinel = 0x5C5C5C5C5C5C5C50ull;

/* Runtime → guest: empurra o endereço de retorno sentinela e despacha. O `ret` guest desfaz o
 * push (D6), então ao voltar ctx->rsp é o de antes da chamada. */
inline void sc_call_guest(CpuCtx *ctx, uint64_t addr) {
    sc_push64_stack(ctx, kScGuestReturnSentinel);
    sc_dispatch(ctx, addr);
}

/* Entrada da tabela auxiliar emitida por `sc-recomp lift --table <nome>` (D4): as funções de uma
 * unidade levantada, em ordem de endereço, para preencher a tabela direta de dispatch (harness da
 * Fase 2) sem depender do esqueleto da Fase 1. */
struct ScLiftedFnEntry {
    uint64_t image_offset; /* relativo a image_base (0x100000000) */
    ScFn fn;
    const char *name; /* símbolo original (mangled) */
};

/* ---- runtime ----------------------------------------------------------------------------------- */

class ScRuntime {
public:
    /* `loader` precisa sobreviver ao runtime. As tabelas (geralmente
     * sc_generated_dispatch_tables()) são conferidas contra fixups.bin; erro → *error. */
    static std::unique_ptr<ScRuntime> create(ScLoader *loader, const ScDispatchTables &tables,
                                             std::string *error = nullptr);
    ~ScRuntime();
    ScRuntime(const ScRuntime &) = delete;
    ScRuntime &operator=(const ScRuntime &) = delete;

    /* Publica este runtime em g_sc_dispatch (antes de criar threads guest). */
    void install();
    bool installed() const { return g_sc_dispatch.runtime == this; }

    ScLoader *loader() const { return loader_; }
    const ScDispatchTables &tables() const { return tables_; }

    /* Shims, indexados por slot da faixa de imports: [0, import_func_count) = imports de função
     * (bijeção com os import_id de função), [import_func_count, + import_dlsym_slots) = dlsym. */
    uint32_t import_slot_count() const { return static_cast<uint32_t>(shims_.size()); }
    bool register_import(uint32_t import_id, ScFn fn, std::string *error = nullptr);
    bool register_import(std::string_view name, ScFn fn, std::string *error = nullptr);
    bool register_dlsym_slot(uint32_t dlsym_index, ScFn fn, std::string *error = nullptr);
    /* Slot (índice em shims) de um endereço host na faixa de imports; -1 se fora/desalinhado. */
    int64_t import_slot_of(uint64_t host_addr) const;
    ScFn import_shim(uint32_t slot) const { return slot < shims_.size() ? shims_[slot] : nullptr; }
    /* Nome do import / símbolo de dlsym do slot (diagnóstico). */
    std::string import_slot_name(uint32_t slot) const;

private:
    ScRuntime() = default;
    ScLoader *loader_ = nullptr;
    ScDispatchTables tables_;
    std::vector<ScFn> shims_;
    std::vector<int32_t> slot_import_id_; /* slot de função → import_id */
    uint32_t func_slots_ = 0;
};

#endif /* SC_RUNTIME_H */
