/*
 * sc_diff_fn.h — Fase 5: harness diferencial POR FUNÇÃO (`sc_diff_fn`).
 *
 *   "versão recompilada vs C++ migrado, com shims controlados (D9), alocador determinístico (arena
 *    com endereços reproduzíveis) e comparação do grafo de objetos alcançável a partir dos
 *    argumentos (não dos endereços)."                                   — ARCHITECTURE_AND_PLAN.md
 *
 * Peças:
 *
 *   ScDiffEnv      Processo de teste: SimCitysub carregado pelo ScLoader (D3, sc_make_data_resolver,
 *                  mmap_hint fixo), ScRuntime com sc_register_all_headless_shims em modo
 *                  determinístico (D9: arena_hint, RNG e relógio fixos), ScVirtualStack em hint fixo e
 *                  DUAS arenas de caso (ScDiffArena) em bases diferentes: lado A (oráculo = função
 *                  recompilada) em arena_a e lado B (candidato = C++ migrado) em arena_b. Durante a
 *                  execução de um lado, os imports de alocação (_malloc/_calloc/_realloc/_free…),
 *                  RNG (_rand/_srand) e relógio (_mach_absolute_time/_time/_gettimeofday/
 *                  _clock_gettime) são desviados para estado POR LADO, zerado antes de cada execução:
 *                  o `operator new` guest (da imagem, chama _malloc) aloca na arena do lado.
 *
 *   ScDiffArena    Alocador bump com red zones (16 B de 0xFD entre blocos), tabela de blocos
 *                  (endereço, tamanho, descritor de tipo opcional, freed), snapshot/restore e reset
 *                  determinístico. Endereços reproduzíveis: o mesmo gerador produz o mesmo layout
 *                  RELATIVO em qualquer base.
 *
 *   ScObjectGraph  Raízes (valores de registrador, regiões declaradas, globais vigiados) + espaço de
 *   sc_diff_compare_graphs
 *                  endereços de um lado. A comparação é um BFS simultâneo A↔B: bytes não-ponteiro
 *                  iguais; ponteiros classificados (nulo / imagem / pilha / bloco de arena / arena
 *                  crua / outro): imagem e pilha exigem o MESMO offset; blocos de arena exigem
 *                  bijeção bloco_a↔bloco_b (ciclos e aliasing tratados) e o mesmo offset interno,
 *                  e o destino é comparado recursivamente. Divergência → caminho exato no grafo:
 *                      arg0(+0x60)->+0x10: byte mismatch 0x01 vs 0x02
 *                      arg0(+0x8)->(+0x18): aliasing mismatch (A: mesmo nó que arg0(+0x10)->; B: nó distinto)
 *
 *   ScCallRecorder Spies leves em slots sintéticos da faixa de imports (slots de dlsym, D8): um
 *                  endereço guest chamável (ex.: entrada de vtable de um mock de GB::cEcoGame) que
 *                  grava (spy, rdi..r9, xmm0..3, bytes apontados), emula o `ret` e devolve um valor
 *                  determinístico configurável. A sequência de chamadas de A e B é comparada
 *                  (ordem, alvo, argumentos — ponteiros pela mesma bijeção do grafo).
 *
 *   sc_diff_run_suite
 *                  N casos (padrão 10.000: borda + PRNG determinístico) × MXCSR {0x1F80, 0x9F80}.
 *                  Por caso: gerador roda nos dois lados com o mesmo PRNG → confere isomorfismo da
 *                  ENTRADA → executa A e B → compara ABI (rsp e rbx/rbp/r12–r15), retorno
 *                  (rax/rdx com máscara, xmm0/xmm1 bit a bit com máscara), MXCSR, grafo alcançável,
 *                  globais vigiados, red zones e log de chamadas. Nos primeiros casos o oráculo
 *                  roda DUAS vezes a partir do mesmo snapshot (prova de determinismo do lado A).
 *
 *   Fortaleza (auditoria adversária pré-Rust, P0-3/P1-6):
 *   H1  __DATA inteiro (= __data/__bss/__common/… da imagem mapeada) é vigiado por página: antes de cada
 *       lado as páginas graváveis da imagem ficam PROT_READ; a 1ª escrita (SIGBUS/SIGSEGV) marca a página
 *       suja e a libera. Depois de A, as páginas sujas são salvas e RESTAURADAS da linha de base; B roda
 *       sobre a mesma imagem que A viu; as páginas sujas de A ∪ B são comparadas byte a byte (palavras de
 *       8 B que são ponteiros para arena/pilha passam pela mesma bijeção do grafo) e restauradas. Faixas
 *       voláteis podem ser ignoradas (ScDiffCase::image_ignore). Custo: ~4 mprotect por caso + 1 falta por
 *       página escrita — sem copiar os 3 MB de __DATA.
 *   H2  a sequência de malloc/calloc/realloc/free de cada lado (tipo, tamanho, bloco) é gravada e
 *       comparada evento a evento, junto com o saldo de blocos guest vivos (pega vazamento / alocação
 *       extra que o grafo alcançável não vê).
 *   xmm o retorno em xmm é OBRIGATORIAMENTE declarado (ScDiffRetSpec::xmm): Scratch (retorno inteiro,
 *       xmm voláteis), Masked (xmm0..xmm7 com máscara) ou Strict (xmm0..xmm7 completos). Spec sem
 *       declaração é recusada — nunca mais "retorno float não comparado" em silêncio.
 *
 * Endereços são host (= guest + slide, D3). Não é thread-safe: um ScDiffEnv por processo (ele
 * instala o runtime em g_sc_dispatch).
 */
#ifndef SC_DIFF_FN_H
#define SC_DIFF_FN_H

#include <cstddef>
#include <cstdint>
#include <cstring>
#include <functional>
#include <memory>
#include <string>
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_loader.h"
#include "sc_runtime.h"
#include "sc_shims.h"

/* ---- layout padrão (D9) ----------------------------------------------------------------------- */
inline constexpr uint64_t kScDiffImageHint = 0x8000000000ull;
inline constexpr uint64_t kScDiffArenaA = 0x8100000000ull;
inline constexpr uint64_t kScDiffStackHint = 0x8200000000ull;
inline constexpr uint64_t kScDiffArenaB = 0x8300000000ull;
inline constexpr uint64_t kScDiffShimArena = 0x8400000000ull; /* arena do shim de malloc (fora das execuções) */
inline constexpr uint64_t kScDiffArenaSize = 16ull << 20;

enum ScDiffSide : int { kScSideA = 0, kScSideB = 1 };

/* ---- descritor de nó / região ----------------------------------------------------------------- */

/* Nó do grafo: [addr, addr+size). Ponteiros conhecidos em ptr_offsets (qualquer alinhamento, 8 B
 * cada; sempre tratados como ponteiro, inclusive nulos); com `conservative`, toda palavra de 8 B
 * alinhada (relativa ao início) que não sobreponha um offset declarado e que, em A ou em B, aponte
 * para imagem/pilha/arena também é tratada como ponteiro. `ptr_offsets` precisa sobreviver ao caso
 * (use arrays static/constexpr). */
struct ScRegionDesc {
    uint64_t addr = 0;
    uint64_t size = 0;
    const uint32_t *ptr_offsets = nullptr;
    uint32_t ptr_count = 0;
    bool conservative = true;
    const char *name = nullptr;
};

/* Tipo de um bloco (o addr/size vêm da alocação). */
struct ScTypeDesc {
    const char *name = nullptr;
    const uint32_t *ptr_offsets = nullptr;
    uint32_t ptr_count = 0;
    bool conservative = true;
};

struct ScArenaBlock {
    uint64_t addr = 0;
    uint64_t size = 0;
    const ScTypeDesc *type = nullptr; /* nullptr = conservador, sem nome */
    bool freed = false;
    bool guest = false; /* alocado pelo código guest (malloc/new) durante a execução */
};

/* ---- arena determinística ----------------------------------------------------------------------- */

class ScDiffArena {
public:
    static constexpr uint64_t kRedZone = 16;
    static constexpr uint8_t kRedZoneByte = 0xFD;
    static constexpr uint8_t kGuestMallocByte = 0xCD; /* conteúdo inicial de malloc guest */

    /* hint != 0: mapeada exatamente ali (múltiplo de 16 KB) ou falha (D9). */
    static std::unique_ptr<ScDiffArena> create(uint64_t hint, uint64_t size, std::string *err = nullptr);
    ~ScDiffArena();
    ScDiffArena(const ScDiffArena &) = delete;
    ScDiffArena &operator=(const ScDiffArena &) = delete;

    uint64_t base() const { return base_; }
    uint64_t size() const { return size_; }
    uint64_t end() const { return base_ + size_; }
    bool contains(uint64_t a) const { return a - base_ < size_; }
    uint64_t used() const { return bump_ + kRedZone; } /* [base, base+used) contém blocos e red zones */

    /* Esquece os blocos e volta o bump ao início; [base, base+high_water) recebe `fill`. */
    void reset(uint8_t fill = 0);
    /* Bloco novo: início = alinhado a `align` + `misalign`; red zones de 16 B (0xFD) antes e depois.
     * 0 se esgotada. */
    uint64_t alloc(uint64_t size, uint64_t align = 16, const ScTypeDesc *type = nullptr, bool guest = false,
                   uint64_t misalign = 0);
    /* free/realloc do guest: só para início de bloco vivo. false = ponteiro desconhecido. */
    bool free_block(uint64_t addr);
    /* Bloco com addr ∈ [início, início+size] (um-além-do-fim incluso). -1 se nenhum. */
    int64_t find_block(uint64_t addr, uint64_t *offset = nullptr) const;
    /* Índice do bloco que começa exatamente em addr (vivo); -1 se não houver. */
    int64_t block_at(uint64_t addr) const;
    size_t block_count() const { return blocks_.size(); }
    const ScArenaBlock &block(size_t i) const { return blocks_[i]; }
    /* "" se todas as red zones estão intactas; senão a primeira violação. */
    std::string check_red_zones() const;

    struct Snapshot {
        std::vector<uint8_t> bytes;
        std::vector<ScArenaBlock> blocks;
        uint64_t bump = 0;
    };
    Snapshot snapshot() const;
    void restore(const Snapshot &s);

    uint8_t *host(uint64_t addr) const { return reinterpret_cast<uint8_t *>(addr); }

private:
    ScDiffArena() = default;
    uint64_t base_ = 0, size_ = 0, bump_ = 0, high_water_ = 0;
    uint8_t fill_ = 0;
    std::vector<ScArenaBlock> blocks_;
};

/* ---- espaço de endereços e classificação de ponteiros ------------------------------------------- */

struct ScGraphSpace {
    uint64_t image_lo = 0, image_hi = 0; /* reserva do loader: imagem + faixa de imports (+ dlsym) */
    uint64_t image_base = 0;             /* base_host: offsets de imagem relativos a ela */
    uint64_t stack_lo = 0, stack_hi = 0;
    const ScDiffArena *arena = nullptr;
};

enum class ScPtrClass : uint8_t { Null, Image, Stack, Arena, ArenaRaw, Other };
const char *sc_ptr_class_name(ScPtrClass c);

struct ScPtrInfo {
    ScPtrClass cls = ScPtrClass::Null;
    uint64_t off = 0;   /* Image: v-image_base; Stack: v-stack_lo; Arena: offset no bloco; ArenaRaw: v-arena; Other: v */
    int64_t block = -1; /* Arena: índice do bloco */
};
ScPtrInfo sc_diff_classify(const ScGraphSpace &s, uint64_t v);
/* "image+0xf62600", "arena blk#3+0x10", "stack+0x20", "null", "0x1234" (diagnóstico). */
std::string sc_diff_describe(const ScGraphSpace &s, uint64_t v);
inline bool sc_ptr_class_is_pointer(ScPtrClass c) {
    return c == ScPtrClass::Image || c == ScPtrClass::Stack || c == ScPtrClass::Arena || c == ScPtrClass::ArenaRaw;
}

/* ---- grafo de objetos ----------------------------------------------------------------------------- */

struct ScGraphRoot {
    enum Kind : uint8_t { kValue, kRegion };
    std::string name;
    Kind kind = kValue;
    uint64_t value = 0;           /* kValue: valor do registrador / ponteiro */
    uint64_t mask = ~0ull;        /* kValue: bits significativos (escalar de 32 bits: 0xFFFFFFFF) */
    ScRegionDesc region;          /* kRegion */
    const uint8_t *data = nullptr; /* kRegion: bytes capturados (overlay) em vez da memória viva */
};

struct ScObjectGraph {
    ScGraphSpace space;
    std::vector<ScGraphRoot> roots;
    void add_value(std::string name, uint64_t v, uint64_t mask = ~0ull);
    void add_region(std::string name, const ScRegionDesc &r, const uint8_t *data = nullptr);
};

struct ScGraphDiffOptions {
    uint32_t max_diags = 8;      /* diagnósticos guardados (a contagem continua) */
    uint64_t max_nodes = 1u << 20; /* proteção contra grafos degenerados */
};

struct ScGraphDiff {
    bool equal = true;
    uint64_t mismatches = 0;
    uint64_t nodes = 0;   /* pares de nós comparados */
    uint64_t pointers = 0; /* pares de ponteiros conferidos */
    std::vector<std::string> diags;
};

/* Comparador incremental (BFS simultâneo + bijeção). Útil para comparar ponteiros extras (args
 * de chamadas interceptadas) com a MESMA bijeção do grafo. */
class ScGraphMatcher {
public:
    ScGraphMatcher(const ScGraphSpace &a, const ScGraphSpace &b, ScGraphDiff *out, const ScGraphDiffOptions &opt = {});
    ~ScGraphMatcher();
    ScGraphMatcher(const ScGraphMatcher &) = delete;
    ScGraphMatcher &operator=(const ScGraphMatcher &) = delete;

    /* Raiz em cada lado (mesmo tipo); enfileira o que for alcançável. */
    void add_root_pair(const ScGraphRoot &ra, const ScGraphRoot &rb);
    /* Compara dois valores (mascarados) num contexto `where`; ponteiros de arena entram na bijeção
     * e são enfileirados. Devolve false se divergiram. */
    bool match_value(uint64_t va, uint64_t vb, const std::string &where, uint64_t mask = ~0ull);
    /* Processa a fila até esvaziar. */
    void run();

private:
    struct Impl;
    std::unique_ptr<Impl> impl_;
};

/* Compara os grafos (raízes pareadas por posição; nomes/tipos têm de bater). */
bool sc_diff_compare_graphs(const ScObjectGraph &a, const ScObjectGraph &b, ScGraphDiff *out,
                            const ScGraphDiffOptions &opt = {});

/* ---- chamadas interceptadas ----------------------------------------------------------------------- */

struct ScSpyCall {
    uint32_t spy = 0;            /* id do spy */
    uint32_t seq = 0;            /* nº da chamada neste spy, no lado */
    uint64_t target_offset = 0;  /* endereço do spy relativo a image_base (igual nos dois lados) */
    uint64_t gpr[6] = {};        /* rdi, rsi, rdx, rcx, r8, r9 */
    ScXmm xmm[4] = {};
    uint64_t ret = 0;            /* rax devolvido */
    uint64_t deref_addr[6] = {};
    std::vector<uint8_t> deref[6]; /* deref_bytes[i] bytes em gpr[i] no momento da chamada */
};

struct ScSpyDesc {
    std::string name;
    uint32_t gpr_args = 6; /* quantos de rdi..r9 são comparados */
    uint64_t gpr_mask[6] = {~0ull, ~0ull, ~0ull, ~0ull, ~0ull, ~0ull};
    uint32_t xmm_args = 0;
    uint32_t xmm_bytes = 16;       /* bytes baixos comparados de cada xmm arg */
    uint32_t deref_bytes[6] = {};  /* capturar N bytes apontados por gpr[i] */
    uint64_t ret_const = 0;
    /* Valor devolvido em rax (não dependa de ponteiros crus: difere entre A e B). */
    std::function<uint64_t(const ScSpyCall &)> ret;
    bool clobber_volatiles = true; /* rcx/rdx/rsi/rdi/r8–r11 recebem lixo fixo ao voltar */
};

class ScDiffEnv;

class ScCallRecorder {
public:
    static constexpr uint32_t kMaxSpies = 64;
    explicit ScCallRecorder(ScDiffEnv &env) : env_(env) {}

    /* Registra o spy num slot sintético da faixa de imports; devolve o endereço host chamável
     * (mesmo valor nos dois lados) ou 0 em erro. Mesmo nome → mesmo spy (desc atualizada). */
    uint64_t add_spy(const ScSpyDesc &d, std::string *err = nullptr);
    uint32_t spy_count() const { return static_cast<uint32_t>(spies_.size()); }
    uint64_t spy_addr(uint32_t id) const { return id < addrs_.size() ? addrs_[id] : 0; }
    const ScSpyDesc &spy(uint32_t id) const { return spies_[id]; }
    int64_t find_spy(const std::string &name) const;

    void clear();
    void begin(int side); /* zera o log do lado e passa a gravar nele */
    void end();
    const std::vector<ScSpyCall> &calls(int side) const { return log_[side & 1]; }

    /* chamado pelos trampolins */
    void on_call(uint32_t id, CpuCtx *ctx);

private:
    ScDiffEnv &env_;
    std::vector<ScSpyDesc> spies_;
    std::vector<uint64_t> addrs_;
    std::vector<ScSpyCall> log_[2];
    std::vector<uint32_t> seq_[2];
    int side_ = -1;
};

/* Compara os logs de A e B: quantidade, ordem, alvo, args (ponteiros via matcher), bytes
 * apontados. Divergências vão para `out` (mesmo formato do grafo). */
bool sc_diff_compare_calls(const ScCallRecorder &rec, ScGraphMatcher &m, ScGraphDiff *out, const ScGraphSpace &sa,
                           const ScGraphSpace &sb);

/* ---- ambiente --------------------------------------------------------------------------------------- */

struct ScDiffEnvOptions {
    const char *binary_path = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    const char *fixups_path = "out/phase1/fixups.bin";
    uint64_t image_hint = kScDiffImageHint;
    uint64_t arena_a = kScDiffArenaA;
    uint64_t arena_b = kScDiffArenaB;
    uint64_t arena_size = kScDiffArenaSize;
    uint64_t stack_hint = kScDiffStackHint;
    size_t stack_size = size_t(1) << 20;
    uint64_t shim_arena_hint = kScDiffShimArena;
    uint64_t shim_arena_size = 64ull << 20;
    uint64_t rng_seed = 0x5C0D371234567890ull;
    uint64_t initial_clock_ns = 1700000000000000000ull;
    uint64_t clock_step_ns = 1000;
    /* Funções levantadas que entram na tabela direta de dispatch (D4). Demais: abort. */
    const ScLiftedFnEntry *lifted = nullptr;
    uint32_t lifted_count = 0;
    /* Desvia malloc/RNG/relógio para estado por lado durante as execuções (D9). */
    bool route_controlled_imports = true;
    /* H1: instala o vigia de escrita de __DATA (SIGBUS/SIGSEGV encadeados aos tratadores anteriores). */
    bool image_write_watch = true;
};

/* ---- H1: vigia de escrita das páginas graváveis da imagem ---------------------------------------- */

/* Seção gravável da imagem (do Mach-O): diagnóstico "__bss+0x1234". */
struct ScImageSection {
    std::string name;
    uint64_t lo = 0, hi = 0; /* host */
};

/* Páginas de [lo, hi) (host, alinhadas à página do host) sob proteção de escrita entre arm() e
 * disarm(); cada página escrita é registrada uma vez e liberada. Um por processo (o do ScDiffEnv). */
class ScImageWatch {
public:
    bool init(uint64_t lo, uint64_t hi, std::string *err);
    bool ready() const { return lo_ != 0; }
    uint64_t lo() const { return lo_; }
    uint64_t hi() const { return hi_; }
    uint64_t page_size() const { return page_; }
    size_t pages() const { return npages_; }
    void arm();    /* limpa as marcas e protege tudo */
    void disarm(); /* desprotege tudo */
    bool armed() const { return armed_; }
    /* páginas escritas desde o último arm() (índices, em ordem de 1ª escrita) */
    const uint32_t *dirty() const { return dirty_list_.data(); }
    size_t dirty_count() const { return ndirty_; }
    uint64_t page_addr(uint32_t i) const { return lo_ + uint64_t(i) * page_; }
    /* chamado pelo tratador de sinal: true se a falta era nossa (página liberada) */
    bool on_fault(uint64_t addr);

private:
    uint64_t lo_ = 0, hi_ = 0, page_ = 0;
    size_t npages_ = 0;
    std::vector<uint8_t> mark_;
    std::vector<uint32_t> dirty_list_;
    volatile size_t ndirty_ = 0;
    volatile bool armed_ = false;
};

/* Faixa da imagem a ignorar na comparação H1 (guest = endereço original 0x1000xxxxx). */
struct ScImageRange {
    const char *name = nullptr;
    uint64_t guest = 0;
    uint64_t size = 0;
};

/* H2: um evento do alocador guest de um lado. */
enum class ScAllocKind : uint8_t { Malloc, Calloc, Realloc, Free, BadFree };
const char *sc_alloc_kind_name(ScAllocKind k);
struct ScAllocEvent {
    ScAllocKind kind = ScAllocKind::Malloc;
    uint64_t size = 0;   /* tamanho pedido (free: tamanho do bloco liberado) */
    int64_t block = -1;  /* bloco da arena criado (malloc/calloc/realloc) ou liberado (free); -1 = falhou */
    int64_t old_block = -1; /* realloc: bloco antigo */
};

class ScDiffEnv {
public:
    static std::unique_ptr<ScDiffEnv> create(const ScDiffEnvOptions &o, std::string *err = nullptr);
    static ScDiffEnv *current(); /* o env vivo (um por processo) */
    ~ScDiffEnv();
    ScDiffEnv(const ScDiffEnv &) = delete;
    ScDiffEnv &operator=(const ScDiffEnv &) = delete;

    ScLoader &loader() { return *loader_; }
    ScRuntime &runtime() { return *rt_; }
    ScVirtualStack &stack() { return *stack_; }
    ScDiffArena &arena(int side) { return side ? *arena_b_ : *arena_a_; }
    const ScDiffArena &arena(int side) const { return side ? *arena_b_ : *arena_a_; }
    ScCallRecorder &recorder() { return *rec_; }
    const ScDiffEnvOptions &options() const { return opt_; }

    uint64_t image_base() const;
    uint64_t img(uint64_t guest) const { return image_base() + (guest - 0x100000000ull); }
    ScGraphSpace space(int side) const;

    /* Lado ativo para os imports controlados (-1 = nenhum: delega aos shims D9). `seed` reinicia o
     * RNG/relógio do lado. */
    void set_active_side(int side, uint64_t seed = 0);
    int active_side() const { return active_; }

    /* CpuCtx com lixo determinístico (GPR/XMM do PRNG), rsp = topo da pilha, MXCSR dado. */
    CpuCtx fresh_ctx(uint32_t mxcsr, uint64_t seed) const;
    /* Chama `fn` como `call`: empurra o retorno sentinela, liga a thread ao ctx e executa. Com
     * fn == nullptr despacha `guest_addr` (host) pelo dispatch D4. */
    void call(CpuCtx &ctx, ScFn fn, uint64_t guest_addr = 0);

    /* estado por lado dos imports controlados (usado pelos shims internos) */
    struct SideState {
        uint64_t rng = 0;
        uint64_t clock_ns = 0;
        uint64_t mallocs = 0, frees = 0, alloc_failures = 0;
        std::vector<ScAllocEvent> allocs; /* H2: sequência completa do lado */
    };
    SideState &side_state(int side) { return st_[side & 1]; }

    /* H1 */
    ScImageWatch &image_watch() { return watch_; }
    const std::vector<ScImageSection> &image_sections() const { return sections_; }
    /* "__bss+0x1234" (ou "imagem+0x…" fora das seções conhecidas) */
    std::string describe_image(uint64_t host_addr) const;

private:
    ScDiffEnv() = default;
    ScDiffEnvOptions opt_;
    ScDataResolver resolver_;
    std::unique_ptr<ScLoader> loader_;
    std::vector<ScFn> text_;
    std::vector<ScUnalignedEntry> unaligned_;
    std::unique_ptr<ScRuntime> rt_;
    std::unique_ptr<ScVirtualStack> stack_;
    std::unique_ptr<ScDiffArena> arena_a_, arena_b_;
    std::unique_ptr<ScCallRecorder> rec_;
    SideState st_[2];
    int active_ = -1;
    CpuCtx bind_ctx_{};
    ScImageWatch watch_;
    std::vector<ScImageSection> sections_;
};

/* ---- PRNG e gerador de casos ----------------------------------------------------------------------- */

class ScDiffRng {
public:
    ScDiffRng(uint64_t seed, uint64_t idx);
    uint64_t u64();
    uint32_t u32() { return static_cast<uint32_t>(u64() >> 32); }
    uint32_t below(uint32_t n) { return n ? static_cast<uint32_t>((u64() >> 33) % n) : 0; }
    int32_t range(int32_t lo, int32_t hi) { return lo + static_cast<int32_t>(below(static_cast<uint32_t>(int64_t(hi) - lo + 1))); }
    bool pct(uint32_t p) { return below(100) < p; }

private:
    uint64_t s_[4];
};

/* Entregue ao gerador UMA VEZ POR LADO, com o mesmo PRNG: o gerador tem de montar o mesmo estado
 * lógico (layout relativo, conteúdo, argumentos) sem depender da base da arena. */
class ScDiffBuilder {
public:
    ScDiffBuilder(ScDiffEnv &env, int side, CpuCtx &ctx, uint64_t seed, uint32_t case_index, bool edge)
        : env_(env), side_(side), ctx_(ctx), rng_(seed, case_index), idx_(case_index), edge_(edge) {}

    ScDiffEnv &env() { return env_; }
    int side() const { return side_; }
    ScDiffArena &arena() { return env_.arena(side_); }
    CpuCtx &ctx() { return ctx_; }
    ScDiffRng &rng() { return rng_; }
    uint32_t case_index() const { return idx_; }
    bool edge() const { return edge_; } /* caso de borda (case_index < edge_cases) */

    uint64_t alloc(uint64_t size, uint64_t align = 16, const ScTypeDesc *type = nullptr, uint64_t misalign = 0);
    template <class T> void put(uint64_t addr, T v) { std::memcpy(reinterpret_cast<void *>(addr), &v, sizeof v); }
    template <class T> T get(uint64_t addr) const {
        T v;
        std::memcpy(&v, reinterpret_cast<const void *>(addr), sizeof v);
        return v;
    }
    void write(uint64_t addr, const void *p, size_t n) { std::memcpy(reinterpret_cast<void *>(addr), p, n); }
    uint64_t cstr(const char *s, uint64_t misalign = 0);
    uint64_t img(uint64_t guest) const { return env_.img(guest); }

    /* argumentos inteiros i = 0..5 (rdi, rsi, rdx, rcx, r8, r9); 32 bits: bits altos = lixo. */
    void arg64(unsigned i, uint64_t v);
    void arg32(unsigned i, uint32_t v);
    void argf32(unsigned xmm, uint32_t bits) { ctx_.xmm[xmm].u32[0] = bits; }
    void argf64(unsigned xmm, uint64_t bits) { ctx_.xmm[xmm].u64[0] = bits; }

    /* Raiz extra do grafo (ex.: buffer de saída não apontado por argumento). */
    void root(const char *name, uint64_t addr, uint64_t size, const ScTypeDesc *type = nullptr);
    /* Valor inicial de um global vigiado (guest = endereço original 0x1000xxxxx). */
    void seed_global(uint64_t guest, const void *p, size_t n);

    struct ExtraRoot {
        std::string name;
        uint64_t addr, size;
        const ScTypeDesc *type;
    };
    struct GlobalSeed {
        uint64_t guest;
        std::vector<uint8_t> bytes;
    };
    const std::vector<ExtraRoot> &extra_roots() const { return roots_; }
    const std::vector<GlobalSeed> &global_seeds() const { return seeds_; }

private:
    ScDiffEnv &env_;
    int side_;
    CpuCtx &ctx_;
    ScDiffRng rng_;
    uint32_t idx_;
    bool edge_;
    std::vector<ExtraRoot> roots_;
    std::vector<GlobalSeed> seeds_;
};

/* ---- especificação e relatório --------------------------------------------------------------------- */

enum class ScRetKind : uint8_t { None, Scalar, Pointer, Auto };

/* Política de comparação dos xmm na saída (obrigatória). */
enum class ScXmmPolicy : uint8_t {
    Unspecified, /* spec recusada (a menos que xmm0_mask/xmm1_mask/xmm_mask tenham algum bit: = Masked) */
    Scratch,     /* retorno/efeito não-float DECLARADO: xmm0..xmm15 são voláteis e não são comparados */
    Masked,      /* xmm0..xmm7 comparados com as máscaras (pelo menos uma não nula) */
    Strict,      /* xmm0..xmm7 comparados nos 128 bits */
};
const char *sc_xmm_policy_name(ScXmmPolicy p);

struct ScDiffRetSpec {
    ScRetKind rax = ScRetKind::Auto;
    uint64_t rax_mask = ~0ull; /* bool: 0xFF; int32: 0xFFFFFFFF */
    uint64_t rdx_mask = 0;     /* 2º registrador de retorno (0 = não compara) */
    ScXmmPolicy xmm = ScXmmPolicy::Unspecified;
    uint64_t xmm0_mask[2] = {0, 0}; /* bits comparados (lane baixa, lane alta) — atalhos de xmm_mask[0/1] */
    uint64_t xmm1_mask[2] = {0, 0};
    uint64_t xmm_mask[8][2] = {};   /* Masked: máscara por registrador xmm0..xmm7 */
};
inline constexpr uint64_t kScMaskF32 = 0xFFFFFFFFull;
inline constexpr uint64_t kScMaskF64 = ~0ull;

struct ScWatchedGlobal {
    const char *name;
    uint64_t guest; /* endereço original 0x1000xxxxx */
    uint64_t size;
    const uint32_t *ptr_offsets = nullptr;
    uint32_t ptr_count = 0;
    bool conservative = true;
};

struct ScDiffCase {
    const char *name = "?";
    ScDiffEnv *env = nullptr; /* nullptr → ScDiffEnv::current() */
    /* Lado A (oráculo): função recompilada; se nula, despacha recomp_guest (endereço guest
     * original 0x1000xxxxx) pela tabela D4. */
    ScFn recomp_fn = nullptr;
    uint64_t recomp_guest = 0;
    /* Lado B (candidato): C++ migrado com ABI SysV no CpuCtx (emula o `ret`: rsp += 8). */
    ScFn migrated_fn = nullptr;
    std::function<void(ScDiffBuilder &)> build;
    /* Argumentos inteiros (rdi..) que são raízes do grafo / conferidos na entrada. */
    uint32_t int_args = 0;
    uint64_t arg_mask[6] = {~0ull, ~0ull, ~0ull, ~0ull, ~0ull, ~0ull};
    ScDiffRetSpec ret;
    std::vector<ScWatchedGlobal> globals;
    uint32_t cases = 10000;
    uint32_t edge_cases = 0;
    uint64_t seed = 0x5CD1FF00ull;
    std::vector<uint32_t> mxcsr = {0x1F80, 0x9F80};
    uint32_t mxcsr_mask = 0xFFC0; /* controle (RC/FTZ/DAZ/máscaras); flags sticky ignoradas */
    bool compare_calls = true;
    uint32_t determinism_checks = 16; /* primeiros N casos: oráculo 2× do mesmo snapshot */
    uint32_t max_diags = 8;
    uint32_t stop_after = 0; /* parar após N casos divergentes (0 = rodar tudo) */
    /* H1: compara as escritas em __DATA (páginas vigiadas) entre A e B; os `globals` declarados acima
     * são comparados pelo grafo e ficam fora desta comparação. A restauração de __DATA entre os lados
     * (e depois de cada caso) acontece sempre, mesmo com a comparação desligada. */
    bool compare_image_data = true;
    std::vector<ScImageRange> image_ignore; /* faixas voláteis (ex.: estado interno de um alocador) */
    /* H2: compara a sequência de eventos do alocador guest e o saldo de blocos vivos. */
    bool compare_alloc_sequence = true;
    /* Gancho de teste do próprio harness: altera o resultado de B após a execução. */
    std::function<void(uint32_t case_index, CpuCtx &ctx_b, ScDiffEnv &env)> mutate_b;
};

struct ScDiffReport {
    std::string name;
    uint64_t cases_run = 0;   /* execuções pareadas (caso × MXCSR) */
    uint64_t divergences = 0; /* casos com qualquer divergência */
    uint64_t input_mismatches = 0;
    uint64_t abi_violations = 0;
    uint64_t ret_mismatches = 0;
    uint64_t graph_mismatches = 0;
    uint64_t call_mismatches = 0;
    uint64_t heap_violations = 0;
    uint64_t image_mismatches = 0;  /* H1: casos com escrita em __DATA divergente */
    uint64_t alloc_mismatches = 0;  /* H2: casos com sequência de alocação / saldo divergente */
    uint64_t image_pages_dirty = 0; /* H1: páginas de __DATA escritas (soma dos lados, todos os casos) */
    uint64_t alloc_events = 0;      /* H2: eventos de alocação comparados (lado A) */
    uint64_t determinism_failures = 0;
    uint64_t determinism_checked = 0;
    uint64_t nodes_compared = 0;
    uint64_t pointers_compared = 0;
    uint64_t calls_compared = 0;
    int64_t first_divergent_case = -1;
    uint32_t first_divergent_mxcsr = 0;
    double seconds = 0;
    std::vector<std::string> diags;
    bool ok() const { return divergences == 0 && cases_run > 0; }
    std::string summary() const;
};

/* Um caso: devolve true se A ≡ B. Diagnósticos em *diags (opcional). Atualiza `rep` se não nulo. */
bool sc_diff_run_case(const ScDiffCase &spec, uint32_t case_index, uint32_t mxcsr, std::vector<std::string> *diags,
                      ScDiffReport *rep = nullptr);
/* N casos × MXCSR. true se 0 divergências. */
bool sc_diff_run_suite(const ScDiffCase &spec, ScDiffReport *out);

/* ---- utilitários para wrappers migrados (ABI SysV sobre o CpuCtx) ---------------------------------- */
namespace scdiff {
inline uint64_t arg(const CpuCtx *c, unsigned i) {
    switch (i) {
    case 0: return c->rdi;
    case 1: return c->rsi;
    case 2: return c->rdx;
    case 3: return c->rcx;
    case 4: return c->r8;
    default: return c->r9;
    }
}
template <class T> inline T load(uint64_t addr) {
    T v;
    std::memcpy(&v, reinterpret_cast<const void *>(addr), sizeof v);
    return v;
}
template <class T> inline void store(uint64_t addr, T v) { std::memcpy(reinterpret_cast<void *>(addr), &v, sizeof v); }
/* Emula o `ret` da função migrada com rax = v. */
inline void ret(CpuCtx *c, uint64_t rax) {
    c->rax = rax;
    c->rsp += 8;
}
/* Chamada virtual guest a partir de C++ migrado: alvo = [[obj] + 8*slot]; os argumentos já devem
 * estar em rdi.. (rdi = obj). Devolve rax. */
inline uint64_t vcall(CpuCtx *c, uint64_t obj, uint32_t slot) {
    const uint64_t vptr = load<uint64_t>(obj);
    const uint64_t target = load<uint64_t>(vptr + 8ull * slot);
    sc_call_guest(c, target);
    return c->rax;
}
} // namespace scdiff

#endif /* SC_DIFF_FN_H */
