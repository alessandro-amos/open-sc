// sc_loader.cpp — carregador D3 (ver sc_loader.h). Nunca interpreta Mach-O: só fixups.bin.
#include "sc_loader.h"

#include <fcntl.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

#include <algorithm>
#include <cerrno>
#include <cinttypes>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>

#include "sc_oracle_bridge.h"

namespace {

constexpr uint64_t kPage = 0x4000;  // 16 KB: maior página entre arm64 e x86_64 (múltiplo de 4 KB)
constexpr uint64_t kDummyDataBlock = 0x4000;

__attribute__((format(printf, 1, 2))) std::string fmt(const char *f, ...) {
    char buf[512];
    va_list ap;
    va_start(ap, f);
    std::vsnprintf(buf, sizeof buf, f, ap);
    va_end(ap);
    return buf;
}

uint64_t align_up(uint64_t v, uint64_t a) { return (v + a - 1) & ~(a - 1); }

// [off, off + len) dentro de [0, limit), sem overflow.
bool range_ok(uint64_t off, uint64_t len, uint64_t limit) { return off <= limit && len <= limit - off; }

struct Fd {
    int fd = -1;
    ~Fd() {
        if (fd >= 0) ::close(fd);
    }
};

bool read_all(int fd, void *dst, uint64_t len, uint64_t off) {
    auto *p = static_cast<uint8_t *>(dst);
    while (len) {
        const size_t chunk = static_cast<size_t>(std::min<uint64_t>(len, 1u << 30));
        const ssize_t n = ::pread(fd, p, chunk, static_cast<off_t>(off));
        if (n < 0 && errno == EINTR) continue;
        if (n <= 0) return false;
        p += n;
        off += static_cast<uint64_t>(n);
        len -= static_cast<uint64_t>(n);
    }
    return true;
}

uint64_t load_u64(uint64_t addr) {
    uint64_t v;
    std::memcpy(&v, reinterpret_cast<const void *>(addr), 8);
    return v;
}

void store_u64(uint64_t addr, uint64_t v) { std::memcpy(reinterpret_cast<void *>(addr), &v, 8); }

}  // namespace

extern "C" [[noreturn]] void sc_oracle_bad_return(CpuCtx *ctx) {
    std::fprintf(stderr,
                 "sc-oracle: override manual em rip=0x%" PRIx64
                 " não emulou o `ret` (ctx->rsp=0x%" PRIx64 "; esperado rsp de entrada + 8)\n",
                 ctx->rip, ctx->rsp);
    std::abort();
}

std::unique_ptr<ScLoader> ScLoader::load(const ScLoadOptions &opts, std::string *error) {
    std::unique_ptr<ScLoader> l(new ScLoader());
    std::string err;
    if (!l->do_load(opts, err)) {
        if (error) *error = "sc_loader: " + err;
        return nullptr;
    }
    if (error) error->clear();
    return l;
}

ScLoader::~ScLoader() {
    if (base_) ::munmap(reinterpret_cast<void *>(base_), reserve_size_);
    if (dummy_data_) ::munmap(dummy_data_, dummy_data_size_);
    if (stub_page_) ::munmap(stub_page_, stub_page_size_);
}

bool ScLoader::do_load(const ScLoadOptions &opts, std::string &err) {
    oracle_mode_ = opts.oracle_mode;
    if (!opts.binary_path || !opts.fixups_path) return err = "binary_path/fixups_path nulos", false;
    if (opts.override_count && !opts.overrides) return err = "override_count > 0 com overrides nulo", false;
    if (opts.override_count && !opts.oracle_mode) return err = "desvios `manual` só existem em oracle_mode", false;

    // ---- fixups.bin: leitura e validação completa antes de tocar memória ---------------------
    {
        Fd f;
        f.fd = ::open(opts.fixups_path, O_RDONLY | O_CLOEXEC);
        if (f.fd < 0) return err = fmt("não abriu fixups '%s': %s", opts.fixups_path, std::strerror(errno)), false;
        struct stat st {};
        if (::fstat(f.fd, &st) != 0) return err = "fstat(fixups)", false;
        const uint64_t n = static_cast<uint64_t>(st.st_size);
        if (n < sizeof(ScfxHeader)) return err = fmt("fixups com %" PRIu64 " B < header", n), false;
        if (n % 8 != 0) return err = fmt("tamanho de fixups (%" PRIu64 ") não é múltiplo de 8", n), false;
        fixups_.resize(n / 8);
        if (!read_all(f.fd, fixups_.data(), n, 0)) return err = "leitura curta de fixups", false;
    }
    const uint64_t fsize = fixups_.size() * 8;
    hdr_ = reinterpret_cast<const ScfxHeader *>(fixups_.data());
    const ScfxHeader &h = *hdr_;
    if (std::memcmp(h.magic, SCFX_MAGIC, 8) != 0) return err = "magic != SCFX0001", false;
    if (h.version != SCFX_VERSION) return err = fmt("versão %u (esperado %u)", h.version, SCFX_VERSION), false;
    if (h.flags != 0) return err = fmt("flags 0x%x != 0", h.flags), false;
    if (h.header_size != SCFX_HEADER_SIZE) return err = fmt("header_size %u", h.header_size), false;
    if (h.table_count != SCFX_TABLE_COUNT) return err = fmt("table_count %u", h.table_count), false;
    if (h.file_size != fsize) return err = fmt("file_size %" PRIu64 " != %" PRIu64, h.file_size, fsize), false;

    static const uint32_t kEntry[SCFX_TABLE_COUNT] = {sizeof(ScfxSegment), sizeof(ScfxRebase), sizeof(ScfxBind),
                                                      sizeof(ScfxBind),    sizeof(ScfxWeakBind), sizeof(ScfxImport),
                                                      8,                   8,                    1};
    for (uint32_t t = 0; t < SCFX_TABLE_COUNT; ++t) {
        const ScfxTable &d = h.tables[t];
        if (d.entry_size != kEntry[t]) return err = fmt("tabela %u: entry_size %u (esperado %u)", t, d.entry_size, kEntry[t]), false;
        if (d.offset % 8 != 0) return err = fmt("tabela %u: offset 0x%" PRIx64 " não alinhado a 8", t, d.offset), false;
        if (d.offset < SCFX_HEADER_SIZE || !range_ok(d.offset, uint64_t(d.count) * d.entry_size, fsize))
            return err = fmt("tabela %u fora do arquivo (offset 0x%" PRIx64 ", %u × %u)", t, d.offset, d.count, d.entry_size), false;
        for (uint32_t u = 0; u < t; ++u) {
            const ScfxTable &e = h.tables[u];
            const uint64_t a0 = d.offset, a1 = d.offset + uint64_t(d.count) * d.entry_size;
            const uint64_t b0 = e.offset, b1 = e.offset + uint64_t(e.count) * e.entry_size;
            if (a0 < b1 && b0 < a1) return err = fmt("tabelas %u e %u se sobrepõem", u, t), false;
        }
    }
    const uint64_t ib = h.image_base;
    if (h.image_span == 0 || h.image_span % kPage) return err = fmt("image_span 0x%" PRIx64 " não alinhado a 16 KB", h.image_span), false;
    if (h.import_slot_size != 16) return err = fmt("import_slot_size %u != 16", h.import_slot_size), false;
    if (h.import_region_size != (uint64_t(h.import_func_count) + h.import_dlsym_slots) * h.import_slot_size)
        return err = "import_region_size != (func + dlsym) * slot", false;
    if (h.import_region_offset < h.image_span || h.import_region_offset % kPage)
        return err = fmt("import_region_offset 0x%" PRIx64 " sobrepõe a imagem ou não é múltiplo de 16 KB", h.import_region_offset), false;
    if (h.text_vmaddr < ib || h.text_vmaddr % 16 || h.text_size == 0 || !range_ok(h.text_vmaddr - ib, h.text_size, h.image_span))
        return err = "__text fora da imagem ou desalinhado", false;

    // strings
    const uint32_t nstr = h.tables[SCFX_TABLE_STRINGS].count;
    strings_ = static_cast<const char *>(scfx_table(hdr_, SCFX_TABLE_STRINGS));
    if (nstr == 0 || strings_[nstr - 1] != 0) return err = "tabela de strings vazia ou sem NUL final", false;
    auto name_ok = [&](uint32_t off, uint32_t len) { return uint64_t(off) + len < nstr && strings_[off + len] == 0; };

    // segmentos
    const auto *segs = static_cast<const ScfxSegment *>(scfx_table(hdr_, SCFX_TABLE_SEGMENTS));
    const uint32_t nseg = h.tables[SCFX_TABLE_SEGMENTS].count;
    uint32_t ntext = 0;
    for (uint32_t i = 0; i < nseg; ++i) {
        const ScfxSegment &s = segs[i];
        if (s.vmaddr < ib || !range_ok(s.vmaddr - ib, s.vmsize, h.image_span) || s.filesize > s.vmsize)
            return err = fmt("segmento %.16s fora da imagem", s.name), false;
        if ((s.vmaddr - ib) % kPage || s.vmsize % kPage) return err = fmt("segmento %.16s não alinhado a 16 KB", s.name), false;
        for (uint32_t j = 0; j < i; ++j)
            if (s.vmaddr < segs[j].vmaddr + segs[j].vmsize && segs[j].vmaddr < s.vmaddr + s.vmsize)
                return err = fmt("segmentos %.16s e %.16s se sobrepõem", segs[j].name, s.name), false;
        if (s.is_text > 1) return err = "is_text inválido", false;
        if (s.is_text) {
            ++ntext;
            text_seg_off_ = s.vmaddr - ib;
            text_seg_size_ = s.vmsize;
            if (h.text_vmaddr < s.vmaddr || h.text_vmaddr + h.text_size > s.vmaddr + s.vmsize)
                return err = "__text fora do segmento __TEXT", false;
        }
    }
    if (ntext != 1) return err = fmt("%u segmentos com is_text (esperado 1)", ntext), false;
    auto in_segment = [&](uint64_t off, uint64_t len) {
        for (uint32_t i = 0; i < nseg; ++i)
            if (off >= segs[i].vmaddr - ib && range_ok(off - (segs[i].vmaddr - ib), len, segs[i].vmsize)) return true;
        return false;
    };
    const uint64_t text_lo = h.text_vmaddr - ib, text_hi = text_lo + h.text_size;

    // imports
    imports_ = static_cast<const ScfxImport *>(scfx_table(hdr_, SCFX_TABLE_IMPORTS));
    nimports_ = h.tables[SCFX_TABLE_IMPORTS].count;
    slot_to_import_.assign(h.import_func_count, -1);
    data_addr_.assign(nimports_, 0);
    for (uint32_t i = 0; i < nimports_; ++i) {
        const ScfxImport &im = imports_[i];
        if (im.id != i) return err = fmt("import %u com id %u", i, im.id), false;
        if (im.is_data > 1 || im.has_callback > 1) return err = fmt("import %u: flags inválidas", i), false;
        if (!name_ok(im.name_off, im.name_len)) return err = fmt("import %u: nome fora da tabela de strings", i), false;
        if (im.is_data) {
            if (im.synth_offset != -1) return err = fmt("import de dado %u com synth_offset != -1", i), false;
            ++stats_.data_imports;
            continue;
        }
        const int64_t rel = im.synth_offset - static_cast<int64_t>(h.import_region_offset);
        if (rel < 0 || rel % h.import_slot_size || uint64_t(rel / h.import_slot_size) >= h.import_func_count)
            return err = fmt("import de função %u (%s): synth_offset 0x%" PRIx64 " fora dos slots de função", i,
                             strings_ + im.name_off, static_cast<uint64_t>(im.synth_offset)), false;
        int32_t &slot = slot_to_import_[static_cast<size_t>(rel / h.import_slot_size)];
        if (slot != -1) return err = fmt("imports %d e %u no mesmo slot", slot, i), false;
        slot = static_cast<int32_t>(i);
        ++stats_.function_imports;
    }
    if (stats_.function_imports != h.import_func_count)
        return err = fmt("%u imports de função != import_func_count %u", stats_.function_imports, h.import_func_count), false;
    stats_.imports = nimports_;

    // rebases / binds / weak binds (estrutura; valores conferidos depois da cópia)
    const auto *reb = static_cast<const ScfxRebase *>(scfx_table(hdr_, SCFX_TABLE_REBASES));
    const uint32_t nreb = h.tables[SCFX_TABLE_REBASES].count;
    for (uint32_t i = 0; i < nreb; ++i) {
        if (reb[i].kind != SCFX_REBASE_TYPE_POINTER) return err = fmt("rebase %u: kind %u", i, reb[i].kind), false;
        if (!in_segment(reb[i].offset, 8)) return err = fmt("rebase %u em 0x%" PRIx64 " fora dos segmentos", i, reb[i].offset), false;
    }
    const ScfxBind *bind_tabs[2] = {static_cast<const ScfxBind *>(scfx_table(hdr_, SCFX_TABLE_BINDS)),
                                    static_cast<const ScfxBind *>(scfx_table(hdr_, SCFX_TABLE_LAZY_BINDS))};
    const uint32_t bind_counts[2] = {h.tables[SCFX_TABLE_BINDS].count, h.tables[SCFX_TABLE_LAZY_BINDS].count};
    const uint64_t func_lo = h.import_region_offset;
    // Gate 1(b): bind de função cai nos slots de função; [func_hi, fim da faixa) é só de dlsym.
    const uint64_t func_hi = func_lo + uint64_t(h.import_func_count) * h.import_slot_size;
    std::vector<uint8_t> data_needed(nimports_, 0);            // bit0: usado; bit1: algum bind não-weak
    for (int lz = 0; lz < 2; ++lz) {
        for (uint32_t i = 0; i < bind_counts[lz]; ++i) {
            const ScfxBind &b = bind_tabs[lz][i];
            const char *tab = lz ? "lazy bind" : "bind";
            if (b.kind != (lz ? SCFX_BIND_KIND_LAZY : SCFX_BIND_KIND_NORMAL)) return err = fmt("%s %u: kind %u", tab, i, b.kind), false;
            if (b.bind_type != SCFX_BIND_TYPE_POINTER) return err = fmt("%s %u: bind_type %u", tab, i, b.bind_type), false;
            if (b.import_id >= nimports_) return err = fmt("%s %u: import_id %u >= %u", tab, i, b.import_id, nimports_), false;
            const ScfxImport &im = imports_[b.import_id];
            if (b.is_data != im.is_data) return err = fmt("%s %u: is_data diverge do import %u", tab, i, b.import_id), false;
            if (!in_segment(b.offset, 8)) return err = fmt("%s %u em 0x%" PRIx64 " fora dos segmentos", tab, i, b.offset), false;
            if (!im.is_data) {
                const uint64_t tgt = static_cast<uint64_t>(im.synth_offset + b.addend);
                if (tgt < func_lo || tgt >= func_hi)
                    return err = fmt("%s %u: alvo de função 0x%" PRIx64 " fora da faixa de imports", tab, i, tgt), false;
            } else {
                data_needed[b.import_id] |= 1;
                if (!(b.flags & SCFX_BIND_SYMBOL_FLAGS_WEAK_IMPORT)) data_needed[b.import_id] |= 2;
            }
        }
    }
    const auto *weak = static_cast<const ScfxWeakBind *>(scfx_table(hdr_, SCFX_TABLE_WEAK_BINDS));
    const uint32_t nweak = h.tables[SCFX_TABLE_WEAK_BINDS].count;
    for (uint32_t i = 0; i < nweak; ++i) {
        if (!name_ok(weak[i].name_off, weak[i].name_len)) return err = fmt("weak bind %u: nome inválido", i), false;
        if (weak[i].import_id != SCFX_NO_IMPORT && weak[i].import_id >= nimports_) return err = fmt("weak bind %u: import_id", i), false;
    }

    // init funcs / funções desalinhadas
    const auto *init = static_cast<const uint64_t *>(scfx_table(hdr_, SCFX_TABLE_INIT_FUNCS));
    const uint32_t ninit = h.tables[SCFX_TABLE_INIT_FUNCS].count;
    for (uint32_t i = 0; i < ninit; ++i)
        if (init[i] < text_lo || init[i] >= text_hi) return err = fmt("init_func %u (0x%" PRIx64 ") fora de __text", i, init[i]), false;
    unaligned_ = static_cast<const uint64_t *>(scfx_table(hdr_, SCFX_TABLE_UNALIGNED_FUNCS));
    nunaligned_ = h.tables[SCFX_TABLE_UNALIGNED_FUNCS].count;
    for (uint32_t i = 0; i < nunaligned_; ++i) {
        const uint64_t u = unaligned_[i];
        if (u < text_lo || u >= text_hi || (u & 0xF) == 0 || (i && u <= unaligned_[i - 1]))
            return err = fmt("unaligned_func %u (0x%" PRIx64 ") inválida/fora de ordem", i, u), false;
    }

    // ---- binário: só bytes crus nos offsets de fixups.bin ------------------------------------
    Fd bin;
    bin.fd = ::open(opts.binary_path, O_RDONLY | O_CLOEXEC);
    if (bin.fd < 0) return err = fmt("não abriu binário '%s': %s", opts.binary_path, std::strerror(errno)), false;
    struct stat bst {};
    if (::fstat(bin.fd, &bst) != 0) return err = "fstat(binário)", false;
    for (uint32_t i = 0; i < nseg; ++i)
        if (!range_ok(segs[i].fileoff, segs[i].filesize, static_cast<uint64_t>(bst.st_size)))
            return err = fmt("segmento %.16s além do fim do binário (%lld B)", segs[i].name, static_cast<long long>(bst.st_size)), false;

    // ---- 1. reserva ---------------------------------------------------------------------------
    reserve_size_ = align_up(std::max(h.image_span, h.import_region_offset + h.import_region_size), kPage);
    if (opts.mmap_hint) {
        if (opts.mmap_hint % kPage) return err = fmt("mmap_hint 0x%" PRIx64 " não é múltiplo de 16 KB", opts.mmap_hint), false;
        void *p = ::mmap(reinterpret_cast<void *>(opts.mmap_hint), reserve_size_, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (p == MAP_FAILED) return err = fmt("mmap(hint 0x%" PRIx64 "): %s", opts.mmap_hint, std::strerror(errno)), false;
        if (reinterpret_cast<uint64_t>(p) != opts.mmap_hint) {
            ::munmap(p, reserve_size_);
            return err = fmt("SO não honrou mmap_hint 0x%" PRIx64 " (devolveu %p) — rodada abortada (D9)", opts.mmap_hint, p), false;
        }
        base_ = opts.mmap_hint;
    } else {
        const uint64_t over = reserve_size_ + kPage;
        void *p = ::mmap(nullptr, over, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (p == MAP_FAILED) return err = fmt("mmap(%" PRIu64 " B): %s", over, std::strerror(errno)), false;
        const uint64_t raw = reinterpret_cast<uint64_t>(p);
        const uint64_t al = align_up(raw, kPage);
        if (al > raw) ::munmap(p, al - raw);
        if (raw + over > al + reserve_size_) ::munmap(reinterpret_cast<void *>(al + reserve_size_), raw + over - (al + reserve_size_));
        base_ = al;
    }

    // ---- 2. segmentos -------------------------------------------------------------------------
    for (uint32_t i = 0; i < nseg; ++i) {
        const ScfxSegment &s = segs[i];
        if (!read_all(bin.fd, reinterpret_cast<void *>(base_ + (s.vmaddr - ib)), s.filesize, s.fileoff))
            return err = fmt("leitura curta do segmento %.16s", s.name), false;
    }
    stats_.segments = nseg;

    // ---- 3. rebases ---------------------------------------------------------------------------
    const uint64_t sl = slide();
    std::vector<uint64_t> text_targets;  // inícios de função conhecidos (alvos de rebase em __text)
    for (uint32_t i = 0; i < nreb; ++i) {
        const uint64_t at = base_ + reb[i].offset;
        const uint64_t v = load_u64(at);
        if (v < ib || v - ib > h.image_span)
            return err = fmt("rebase %u em 0x%" PRIx64 ": valor 0x%" PRIx64 " fora da imagem", i, reb[i].offset, v), false;
        if (v - ib >= text_lo && v - ib < text_hi) text_targets.push_back(v - ib);
        store_u64(at, v + sl);
    }
    stats_.rebases = nreb;

    // ---- 4. binds e lazy binds (depois dos rebases) -------------------------------------------
    uint32_t ndummy = 0;
    for (uint32_t i = 0; i < nimports_; ++i)
        if (data_needed[i] && !opts.data_resolver) ++ndummy;
    if (ndummy) {
        dummy_data_size_ = uint64_t(ndummy) * kDummyDataBlock;
        dummy_data_ = ::mmap(nullptr, dummy_data_size_, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (dummy_data_ == MAP_FAILED) {
            dummy_data_ = nullptr;
            return err = "mmap dos blocos dummy de imports de dado", false;
        }
    }
    for (uint32_t i = 0, k = 0; i < nimports_; ++i) {
        if (!data_needed[i]) continue;
        uintptr_t a;
        if (opts.data_resolver) {
            a = opts.data_resolver(std::string_view(strings_ + imports_[i].name_off, imports_[i].name_len), i);
        } else {
            a = reinterpret_cast<uintptr_t>(dummy_data_) + uint64_t(k++) * kDummyDataBlock;
            ++stats_.data_imports_dummy;
        }
        ++stats_.data_imports_resolved;
        if (a == 0 && (data_needed[i] & 2))
            return err = fmt("import de dado %u (%s) não resolvido", i, strings_ + imports_[i].name_off), false;
        data_addr_[i] = a;
    }
    for (int lz = 0; lz < 2; ++lz) {
        for (uint32_t i = 0; i < bind_counts[lz]; ++i) {
            const ScfxBind &b = bind_tabs[lz][i];
            const ScfxImport &im = imports_[b.import_id];
            uint64_t v;
            if (!im.is_data) {
                v = base_ + static_cast<uint64_t>(im.synth_offset) + static_cast<uint64_t>(b.addend);
            } else if (data_addr_[b.import_id] == 0) {
                v = 0;  // weak import ausente
                ++stats_.data_binds_weak_null;
            } else {
                v = data_addr_[b.import_id] + static_cast<uint64_t>(b.addend);
            }
            store_u64(base_ + b.offset, v);
        }
    }
    stats_.binds = bind_counts[0];
    stats_.lazy_binds = bind_counts[1];

    // ---- 5. weak binds: não aplicados ---------------------------------------------------------
    stats_.weak_binds_ignored = nweak;

    init_funcs_.reserve(ninit);
    for (uint32_t i = 0; i < ninit; ++i) init_funcs_.push_back(base_ + init[i]);
    stats_.init_funcs = ninit;
    stats_.unaligned_funcs = nunaligned_;

    // ---- 6. desvios do oráculo + proteções ----------------------------------------------------
    if (opts.override_count) {
        std::vector<const ScOracleOverride *> ov;
        for (uint32_t i = 0; i < opts.override_count; ++i) ov.push_back(&opts.overrides[i]);
        std::sort(ov.begin(), ov.end(), [](auto *a, auto *b) { return a->image_offset < b->image_offset; });
        std::vector<uint64_t> starts = text_targets;
        starts.insert(starts.end(), init, init + ninit);
        starts.insert(starts.end(), unaligned_, unaligned_ + nunaligned_);
        std::sort(starts.begin(), starts.end());
        starts.erase(std::unique(starts.begin(), starts.end()), starts.end());
        for (size_t i = 0; i < ov.size(); ++i) {
            const ScOracleOverride &o = *ov[i];
            const char *why = o.reason ? o.reason : "";
            if (o.image_offset >= ib && ib != 0)
                return err = fmt("override 0x%" PRIx64 " (%s): parece endereço guest absoluto; use offset de imagem", o.image_offset, why), false;
            if (!o.manual_fn) return err = fmt("override 0x%" PRIx64 " sem manual_fn", o.image_offset), false;
            if (o.image_offset < text_lo || !range_ok(o.image_offset - text_lo, kScOraclePatchSize, h.text_size))
                return err = fmt("override 0x%" PRIx64 " (%s) fora de __text", o.image_offset, why), false;
            if (i && o.image_offset < ov[i - 1]->image_offset + kScOraclePatchSize)
                return err = fmt("overrides 0x%" PRIx64 " e 0x%" PRIx64 " duplicados/sobrepostos", ov[i - 1]->image_offset, o.image_offset), false;
            auto it = std::upper_bound(starts.begin(), starts.end(), o.image_offset);
            if (it != starts.end() && *it < o.image_offset + kScOraclePatchSize)
                return err = fmt("override 0x%" PRIx64 " (%s): desvio de 12 B invade a função em 0x%" PRIx64, o.image_offset, why, *it), false;
            if (opts.function_size) {
                const uint64_t fs = opts.function_size(o.image_offset);
                if (fs < kScOraclePatchSize)
                    return err = fmt("override 0x%" PRIx64 " (%s): função com %" PRIu64 " B (< 12 ou desconhecida)", o.image_offset, why, fs), false;
            }
        }
        stub_page_size_ = align_up(uint64_t(ov.size()) * SC_ORACLE_DESC_SIZE, kPage);
        stub_page_ = ::mmap(nullptr, stub_page_size_, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
        if (stub_page_ == MAP_FAILED) {
            stub_page_ = nullptr;
            return err = "mmap da página de descritores do oráculo", false;
        }
#if defined(__x86_64__)
        const uint64_t enter = reinterpret_cast<uint64_t>(&sc_oracle_enter);
#else
        const uint64_t enter = 0;  // bytes x86 nunca executados fora de x86_64
#endif
        for (size_t i = 0; i < ov.size(); ++i) {
            const ScOracleOverride &o = *ov[i];
            auto *d = static_cast<uint8_t *>(stub_page_) + i * SC_ORACLE_DESC_SIZE;
            static const uint8_t kJmpRip[8] = {0xFF, 0x25, 0x02, 0x00, 0x00, 0x00, 0x0F, 0x0B};
            std::memcpy(d, kJmpRip, 8);
            const uint64_t fields[5] = {enter, reinterpret_cast<uint64_t>(o.manual_fn), base_, base_ + o.image_offset, o.image_offset};
            std::memcpy(d + SC_ORACLE_DESC_ENTER, fields, sizeof fields);
            uint8_t patch[kScOraclePatchSize] = {0x48, 0xB8, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF, 0xE0};
            const uint64_t desc = reinterpret_cast<uint64_t>(d);
            std::memcpy(patch + 2, &desc, 8);
            std::memcpy(reinterpret_cast<void *>(base_ + o.image_offset), patch, sizeof patch);
            applied_overrides_.push_back(o.image_offset);
        }
#if defined(__x86_64__)
        const int stub_prot = PROT_READ | PROT_EXEC;
#else
        const int stub_prot = PROT_READ;
#endif
        if (::mprotect(stub_page_, stub_page_size_, stub_prot) != 0)
            return err = fmt("mprotect(descritores): %s", std::strerror(errno)), false;
        stats_.oracle_overrides = static_cast<uint32_t>(ov.size());
    }

    const uint64_t region_page = base_ + h.import_region_offset;
    const uint64_t region_len = base_ + reserve_size_ - region_page;
    if (oracle_mode_) {
        // Slots de import ainda sem trampolim: int3, para chamada guest acidental parar na hora.
        std::memset(reinterpret_cast<void *>(region_page), 0xCC, h.import_region_size);
    }
    const int text_prot = oracle_mode_ ? (PROT_READ | PROT_EXEC) : PROT_READ;
    if (::mprotect(reinterpret_cast<void *>(text_segment_host()), text_seg_size_, text_prot) != 0)
        return err = fmt("mprotect(__TEXT, %s): %s", oracle_mode_ ? "R|X" : "R", std::strerror(errno)), false;
    if (::mprotect(reinterpret_cast<void *>(region_page), region_len, text_prot) != 0)
        return err = fmt("mprotect(faixa de imports): %s", std::strerror(errno)), false;
    return true;
}

void ScLoader::run_init_funcs(const std::function<void(uint64_t, uint32_t)> &fn) const {
    for (size_t i = 0; i < init_funcs_.size(); ++i) fn(init_funcs_[i], static_cast<uint32_t>(i));
}

int32_t ScLoader::resolve_import_slot(uint64_t host_addr) const {
    const uint64_t lo = import_region_host();
    if (host_addr < lo) return -1;
    const uint64_t rel = host_addr - lo;
    if (rel % hdr_->import_slot_size) return -1;
    const uint64_t slot = rel / hdr_->import_slot_size;
    if (slot >= slot_to_import_.size()) return -1;
    return slot_to_import_[slot];
}

uint64_t ScLoader::import_slot_host(uint32_t id) const {
    if (id >= nimports_ || imports_[id].is_data) return 0;
    return base_ + static_cast<uint64_t>(imports_[id].synth_offset);
}

uint64_t ScLoader::alloc_dlsym_slot(const char *name) {
    if (!name || !*name) return 0;
    const uint64_t first = import_region_host() + uint64_t(hdr_->import_func_count) * hdr_->import_slot_size;
    std::lock_guard<std::mutex> g(dlsym_mu_);
    auto it = dlsym_by_name_.find(std::string_view(name));
    if (it != dlsym_by_name_.end()) return first + uint64_t(it->second) * hdr_->import_slot_size;
    if (dlsym_names_.size() >= hdr_->import_dlsym_slots) return 0;
    const auto idx = static_cast<uint32_t>(dlsym_names_.size());
    dlsym_names_.emplace_back(name);
    dlsym_by_name_.emplace(dlsym_names_.back(), idx);
    return first + uint64_t(idx) * hdr_->import_slot_size;
}

int32_t ScLoader::resolve_dlsym_slot(uint64_t host_addr) const {
    const uint64_t first = import_region_host() + uint64_t(hdr_->import_func_count) * hdr_->import_slot_size;
    if (host_addr < first) return -1;
    const uint64_t rel = host_addr - first;
    if (rel % hdr_->import_slot_size) return -1;
    const uint64_t idx = rel / hdr_->import_slot_size;
    std::lock_guard<std::mutex> g(dlsym_mu_);
    return idx < dlsym_names_.size() ? static_cast<int32_t>(idx) : -1;
}

std::string ScLoader::dlsym_slot_name(int32_t index) const {
    std::lock_guard<std::mutex> g(dlsym_mu_);
    if (index < 0 || static_cast<size_t>(index) >= dlsym_names_.size()) return {};
    return dlsym_names_[static_cast<size_t>(index)];
}

uint32_t ScLoader::dlsym_slots_used() const {
    std::lock_guard<std::mutex> g(dlsym_mu_);
    return static_cast<uint32_t>(dlsym_names_.size());
}

std::string_view ScLoader::import_name(uint32_t id) const {
    if (id >= nimports_) return {};
    return {strings_ + imports_[id].name_off, imports_[id].name_len};
}

bool ScLoader::import_is_data(uint32_t id) const { return id < nimports_ && imports_[id].is_data; }
bool ScLoader::import_has_callback(uint32_t id) const { return id < nimports_ && imports_[id].has_callback; }
uintptr_t ScLoader::data_import_address(uint32_t id) const { return id < nimports_ ? data_addr_[id] : 0; }

bool ScLoader::is_unaligned_offset(uint64_t image_offset) const {
    return std::binary_search(unaligned_, unaligned_ + nunaligned_, image_offset);
}

bool ScLoader::is_unaligned_func(uint64_t host_addr) const {
    if (host_addr < text_base_host() || host_addr >= text_end_host()) return false;
    return is_unaligned_offset(host_addr - base_);
}

std::string ScLoader::check_dispatch_tables(const ScDispatchTables &t) const {
    const ScfxHeader &h = *hdr_;
    const uint64_t want_len = (h.text_size + 15) / 16;
    if (!t.text_table || t.text_table_len != want_len)
        return fmt("text_table_len %" PRIu64 " != %" PRIu64 " (= ceil(text_size/16))", t.text_table_len, want_len);
    if (t.unaligned_count != nunaligned_ || (t.unaligned_count && !t.unaligned))
        return fmt("unaligned_count %u != %u de fixups.bin", t.unaligned_count, nunaligned_);
    for (uint32_t i = 0; i < nunaligned_; ++i) {
        if (t.unaligned[i].image_offset != unaligned_[i])
            return fmt("unaligned[%u] = 0x%" PRIx64 " != 0x%" PRIx64, i, t.unaligned[i].image_offset, unaligned_[i]);
        if (!t.unaligned[i].fn) return fmt("unaligned[%u] (0x%" PRIx64 ") sem fn", i, unaligned_[i]);
    }
    const uint64_t text_lo = h.text_vmaddr - h.image_base;
    for (uint32_t i = 0; i < t.override_count; ++i) {
        const uint64_t o = t.overrides[i].image_offset;
        if (o < text_lo || o - text_lo >= h.text_size) return fmt("override[%u] 0x%" PRIx64 " fora de __text", i, o);
        if (i && o <= t.overrides[i - 1].image_offset) return fmt("overrides fora de ordem em %u", i);
        if (!t.overrides[i].manual_fn) return fmt("override[%u] 0x%" PRIx64 " sem manual_fn", i, o);
    }
    return {};
}
