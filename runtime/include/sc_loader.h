/*
 * sc_loader.h — carregador D3 compartilhado por sc-runtime (arm64) e sc-oracle (x86_64/Rosetta 2).
 *
 * Consome só fixups.bin (sc_fixups_format.h) e bytes crus do binário: nunca interpreta Mach-O.
 * Ordem de carga (D3):
 *   1. reserva image_span + faixa de imports (alinhada a 16 KB) via mmap sem MAP_FIXED; com
 *      mmap_hint != 0 o endereço devolvido tem de ser exatamente o hint (D9), senão erro;
 *   2. copia cada segmento (fileoff/filesize → base_host + vmaddr - image_base; resto zero);
 *   3. rebases (+= slide);
 *   4. binds e lazy binds (função → slot sintético na faixa de imports; dado → data_resolver),
 *      somando addend;
 *   5. weak binds ignorados (só contados);
 *   6. oráculo: desvios `manual` (48 B8 imm64 FF E0) + __TEXT PROT_READ|PROT_EXEC;
 *      runtime: __TEXT PROT_READ.
 *
 * Convenção de endereços: "host" = guest + slide (o valor que ponteiros guest têm na memória
 * carregada); "image_offset" = relativo a image_base (0x100000000), como em fixups.bin.
 */
#ifndef SC_LOADER_H
#define SC_LOADER_H

#include <cstdint>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <vector>

#include "sc_cpu_ctx.h"
#include "sc_fixups_format.h"
#include "sc_recomp.h"

/* Resolve import de dado para o endereço de um objeto host com layout x86_64. 0 = não resolvido
 * (erro, exceto se todo bind do import for BIND_SYMBOL_FLAGS_WEAK_IMPORT → grava 0). */
using ScDataResolver = std::function<uintptr_t(std::string_view name, uint32_t import_id)>;

struct ScLoadOptions {
    const char *binary_path = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    const char *fixups_path = "out/phase1/fixups.bin";
    /* false: __TEXT PROT_READ (runtime). true: __TEXT PROT_READ|PROT_EXEC após os desvios. */
    bool oracle_mode = false;
    /* 0 = onde o SO der. != 0: múltiplo de 16 KB (ex. 0x8000000000); o SO tem de honrar. */
    uint64_t mmap_hint = 0;
    /* Vazio → cada import de dado aponta para um bloco zerado próprio de 16 KB (testes/Fase 1). */
    ScDataResolver data_resolver;
    /* Desvios `manual` (só com oracle_mode). Ordem livre; duplicatas/sobreposição são erro. */
    const ScOracleOverride *overrides = nullptr;
    uint32_t override_count = 0;
    /* Opcional: tamanho da função que começa em image_offset (0 = início desconhecido). Se
     * fornecido, todo desvio exige função conhecida com >= 12 bytes. Sem ele, o loader ainda
     * recusa desvio cuja janela de 12 B contenha outro início conhecido (alvo de rebase em
     * __text, init_func ou função desalinhada). */
    std::function<uint64_t(uint64_t image_offset)> function_size;
};

struct ScLoadStats {
    uint32_t segments = 0;
    uint32_t rebases = 0;
    uint32_t binds = 0;
    uint32_t lazy_binds = 0;
    uint32_t weak_binds_ignored = 0;
    uint32_t imports = 0;
    uint32_t function_imports = 0;
    uint32_t data_imports = 0;
    uint32_t data_imports_resolved = 0; /* chamadas ao data_resolver (ou blocos dummy) */
    uint32_t data_imports_dummy = 0;
    uint32_t data_binds_weak_null = 0;
    uint32_t init_funcs = 0;
    uint32_t unaligned_funcs = 0;
    uint32_t oracle_overrides = 0;
};

/* Tamanho de um desvio do oráculo: movabs rax, imm64 (10 B) + jmp rax (2 B). */
inline constexpr uint32_t kScOraclePatchSize = 12;

class ScLoader {
public:
    /* nullptr em erro, com diagnóstico em *error (se não nulo). */
    static std::unique_ptr<ScLoader> load(const ScLoadOptions &opts, std::string *error);

    ~ScLoader();
    ScLoader(const ScLoader &) = delete;
    ScLoader &operator=(const ScLoader &) = delete;

    const ScfxHeader &header() const { return *hdr_; }
    bool oracle_mode() const { return oracle_mode_; }
    const ScLoadStats &stats() const { return stats_; }

    uint64_t base_host() const { return base_; }
    uint64_t slide() const { return base_ - hdr_->image_base; } /* módulo 2^64 */
    uint64_t reservation_size() const { return reserve_size_; }
    uint64_t image_end_host() const { return base_ + hdr_->image_span; }
    /* __TEXT,__text (seção de código) */
    uint64_t text_base_host() const { return base_ + (hdr_->text_vmaddr - hdr_->image_base); }
    uint64_t text_end_host() const { return text_base_host() + hdr_->text_size; }
    /* segmento __TEXT inteiro (o que recebe PROT_READ / PROT_READ|PROT_EXEC) */
    uint64_t text_segment_host() const { return base_ + text_seg_off_; }
    uint64_t text_segment_end_host() const { return base_ + text_seg_off_ + text_seg_size_; }
    uint64_t import_region_host() const { return base_ + hdr_->import_region_offset; }
    uint64_t import_region_end_host() const { return import_region_host() + hdr_->import_region_size; }
    uint64_t host_to_guest(uint64_t host) const { return host - slide(); }
    uint64_t guest_to_host(uint64_t guest) const { return guest + slide(); }

    /* Endereços host dos __mod_init_func, em ordem de seção. Nada roda sozinho. */
    const std::vector<uint64_t> &init_func_addrs() const { return init_funcs_; }
    void run_init_funcs(const std::function<void(uint64_t host_addr, uint32_t index)> &fn) const;

    /* Slot de import de função exatamente em host_addr → import_id; senão -1. */
    int32_t resolve_import_slot(uint64_t host_addr) const;
    /* Endereço host do slot do import de função `id` (0 se dado ou id inválido). */
    uint64_t import_slot_host(uint32_t id) const;
    /* Slot sintético de dlsym (D8). Mesmo nome → mesmo slot. 0 se esgotado ou nome vazio. */
    uint64_t alloc_dlsym_slot(const char *name);
    /* Índice do slot de dlsym exatamente em host_addr; senão -1. */
    int32_t resolve_dlsym_slot(uint64_t host_addr) const;
    std::string dlsym_slot_name(int32_t index) const;
    uint32_t dlsym_slots_used() const;

    uint32_t import_count() const { return nimports_; }
    std::string_view import_name(uint32_t id) const;
    bool import_is_data(uint32_t id) const;
    bool import_has_callback(uint32_t id) const;
    /* Endereço resolvido de um import de dado (0 se não usado por bind ou não for dado). */
    uintptr_t data_import_address(uint32_t id) const;

    /* host_addr é início de função desalinhado (busca binária em UNALIGNED_FUNCS). */
    bool is_unaligned_func(uint64_t host_addr) const;
    bool is_unaligned_offset(uint64_t image_offset) const;
    const uint64_t *unaligned_offsets() const { return unaligned_; }

    /* image_offset dos desvios aplicados no oráculo, ordenados (Gate 1(e)). */
    const std::vector<uint64_t> &applied_oracle_overrides() const { return applied_overrides_; }

    /* Confere tabelas geradas contra fixups.bin: "" se ok, senão o primeiro problema. */
    std::string check_dispatch_tables(const ScDispatchTables &t) const;

private:
    ScLoader() = default;
    bool do_load(const ScLoadOptions &opts, std::string &err);

    std::vector<uint64_t> fixups_; /* fixups.bin inteiro, alinhado a 8 */
    const ScfxHeader *hdr_ = nullptr;
    const ScfxImport *imports_ = nullptr;
    const char *strings_ = nullptr;
    const uint64_t *unaligned_ = nullptr;
    uint32_t nimports_ = 0;
    uint32_t nunaligned_ = 0;
    bool oracle_mode_ = false;

    uint64_t base_ = 0;
    uint64_t reserve_size_ = 0;
    uint64_t text_seg_off_ = 0;
    uint64_t text_seg_size_ = 0;
    void *dummy_data_ = nullptr;
    uint64_t dummy_data_size_ = 0;
    void *stub_page_ = nullptr;
    uint64_t stub_page_size_ = 0;

    std::vector<uint64_t> init_funcs_;
    std::vector<int32_t> slot_to_import_;
    std::vector<uintptr_t> data_addr_;
    std::vector<uint64_t> applied_overrides_;
    ScLoadStats stats_;

    mutable std::mutex dlsym_mu_;
    std::map<std::string, uint32_t, std::less<>> dlsym_by_name_;
    std::vector<std::string> dlsym_names_;
};

#endif /* SC_LOADER_H */
