// scfx_dump — valida e resume um fixups.bin usando só sc_fixups_format.h.
// Uso: scfx_dump fixups.bin
// O teste `header_c_sincronizado` do sc-analyze compila este arquivo e compara a saída com o
// resumo calculado em Rust: qualquer divergência de layout entre o header e fixups_bin.rs falha.
#include "sc_fixups_format.h"

#include <cinttypes>
#include <cstdio>
#include <cstring>
#include <string_view>
#include <vector>

namespace {

int fail(const char *msg) {
    std::fprintf(stderr, "scfx_dump: %s\n", msg);
    return 1;
}

}  // namespace

int main(int argc, char **argv) {
    if (argc != 2) return fail("uso: scfx_dump fixups.bin");
    std::FILE *f = std::fopen(argv[1], "rb");
    if (!f) return fail("não abriu o arquivo");
    std::fseek(f, 0, SEEK_END);
    long n = std::ftell(f);
    std::fseek(f, 0, SEEK_SET);
    if (n < static_cast<long>(sizeof(ScfxHeader))) return fail("arquivo menor que o header");
    std::vector<uint64_t> buf((static_cast<size_t>(n) + 7) / 8);  // alinhado a 8
    if (std::fread(buf.data(), 1, static_cast<size_t>(n), f) != static_cast<size_t>(n)) return fail("leitura curta");
    std::fclose(f);

    const auto *h = reinterpret_cast<const ScfxHeader *>(buf.data());
    if (std::memcmp(h->magic, SCFX_MAGIC, 8) != 0) return fail("magic");
    if (h->version != SCFX_VERSION || h->flags != 0) return fail("versão/flags");
    if (h->header_size != SCFX_HEADER_SIZE || h->table_count != SCFX_TABLE_COUNT) return fail("header_size/table_count");
    if (h->file_size != static_cast<uint64_t>(n)) return fail("file_size");
    const uint32_t sizes[SCFX_TABLE_COUNT] = {sizeof(ScfxSegment), sizeof(ScfxRebase), sizeof(ScfxBind),
                                              sizeof(ScfxBind),    sizeof(ScfxWeakBind), sizeof(ScfxImport),
                                              8,                   8,                    1};
    for (unsigned t = 0; t < SCFX_TABLE_COUNT; ++t) {
        const ScfxTable &d = h->tables[t];
        if (d.entry_size != sizes[t]) return fail("entry_size");
        if (d.offset % 8 != 0 || d.offset + uint64_t(d.count) * d.entry_size > h->file_size) return fail("tabela fora do arquivo");
    }
    if (h->import_region_size != (uint64_t(h->import_func_count) + h->import_dlsym_slots) * h->import_slot_size)
        return fail("import_region_size");

    const auto *segs = static_cast<const ScfxSegment *>(scfx_table(h, SCFX_TABLE_SEGMENTS));
    const auto *reb = static_cast<const ScfxRebase *>(scfx_table(h, SCFX_TABLE_REBASES));
    const auto *binds = static_cast<const ScfxBind *>(scfx_table(h, SCFX_TABLE_BINDS));
    const auto *lazy = static_cast<const ScfxBind *>(scfx_table(h, SCFX_TABLE_LAZY_BINDS));
    const auto *weak = static_cast<const ScfxWeakBind *>(scfx_table(h, SCFX_TABLE_WEAK_BINDS));
    const auto *imps = static_cast<const ScfxImport *>(scfx_table(h, SCFX_TABLE_IMPORTS));
    const auto *init = static_cast<const uint64_t *>(scfx_table(h, SCFX_TABLE_INIT_FUNCS));
    const auto *unal = static_cast<const uint64_t *>(scfx_table(h, SCFX_TABLE_UNALIGNED_FUNCS));
    const auto *strs = static_cast<const char *>(scfx_table(h, SCFX_TABLE_STRINGS));
    const uint32_t nstr = h->tables[SCFX_TABLE_STRINGS].count;
    auto name = [&](uint32_t off, uint32_t len) -> std::string_view {
        if (uint64_t(off) + len >= nstr || strs[off + len] != 0) return "<inválido>";
        return {strs + off, len};
    };

    std::printf("version=%u\nfile_size=%" PRIu64 "\n", h->version, h->file_size);
    std::printf("image_base=0x%" PRIx64 "\nimage_span=0x%" PRIx64 "\n", h->image_base, h->image_span);
    std::printf("text=0x%" PRIx64 "+0x%" PRIx64 "\n", h->text_vmaddr, h->text_size);
    std::printf("import_region=0x%" PRIx64 "+0x%" PRIx64 " slot=%u func=%u dlsym=%u\n", h->import_region_offset,
                h->import_region_size, h->import_slot_size, h->import_func_count, h->import_dlsym_slots);
    for (uint32_t i = 0; i < h->tables[SCFX_TABLE_SEGMENTS].count; ++i) {
        const ScfxSegment &s = segs[i];
        std::printf("segment=%.16s vm=0x%" PRIx64 "+0x%" PRIx64 " file=0x%" PRIx64 "+0x%" PRIx64 " prot=%u/%u text=%u\n",
                    s.name, s.vmaddr, s.vmsize, s.fileoff, s.filesize, s.initprot, s.maxprot, s.is_text);
    }
    uint64_t sum = 0;
    bool sorted = true;
    for (uint32_t i = 0; i < h->tables[SCFX_TABLE_REBASES].count; ++i) {
        sum += reb[i].offset * 31 + reb[i].kind;
        if (i && reb[i].offset < reb[i - 1].offset) sorted = false;
    }
    std::printf("rebases=%u hash=0x%" PRIx64 " sorted=%d\n", h->tables[SCFX_TABLE_REBASES].count, sum, sorted);
    const uint32_t nimp = h->tables[SCFX_TABLE_IMPORTS].count;
    const int64_t lo = static_cast<int64_t>(h->import_region_offset);
    const int64_t hi = lo + int64_t(h->import_func_count) * h->import_slot_size;
    for (int lz = 0; lz < 2; ++lz) {
        const ScfxBind *b = lz ? lazy : binds;
        const uint32_t cnt = h->tables[lz ? SCFX_TABLE_LAZY_BINDS : SCFX_TABLE_BINDS].count;
        uint64_t hsh = 0;
        uint32_t bad = 0;
        for (uint32_t i = 0; i < cnt; ++i) {
            hsh += b[i].offset * 31 + uint64_t(b[i].addend) * 7 + b[i].import_id + b[i].flags + b[i].bind_type;
            if (b[i].import_id >= nimp || b[i].kind != (lz ? SCFX_BIND_KIND_LAZY : SCFX_BIND_KIND_NORMAL) ||
                b[i].is_data != imps[b[i].import_id].is_data) {
                ++bad;
                continue;
            }
            const ScfxImport &im = imps[b[i].import_id];
            if (!im.is_data && (im.synth_offset < lo || im.synth_offset >= hi)) ++bad;
        }
        std::printf("%s=%u hash=0x%" PRIx64 " bad=%u\n", lz ? "lazy_binds" : "binds", cnt, hsh, bad);
    }
    uint64_t wh = 0;
    uint32_t wno = 0;
    for (uint32_t i = 0; i < h->tables[SCFX_TABLE_WEAK_BINDS].count; ++i) {
        wh += weak[i].offset * 31 + uint64_t(weak[i].addend) + weak[i].flags + name(weak[i].name_off, weak[i].name_len).size();
        if (weak[i].import_id == SCFX_NO_IMPORT) ++wno;
    }
    std::printf("weak_binds=%u hash=0x%" PRIx64 " no_import=%u\n", h->tables[SCFX_TABLE_WEAK_BINDS].count, wh, wno);
    uint32_t ndata = 0, ncb = 0, idbad = 0;
    for (uint32_t i = 0; i < nimp; ++i) {
        ndata += imps[i].is_data;
        ncb += imps[i].has_callback;
        if (imps[i].id != i) ++idbad;
    }
    std::printf("imports=%u data=%u callbacks=%u id_bad=%u", nimp, ndata, ncb, idbad);
    if (nimp) {
        const ScfxImport &a = imps[0];
        const ScfxImport &z = imps[nimp - 1];
        std::printf(" first=%.*s@%" PRId64 " last=%.*s@%" PRId64, int(name(a.name_off, a.name_len).size()),
                    name(a.name_off, a.name_len).data(), a.synth_offset, int(name(z.name_off, z.name_len).size()),
                    name(z.name_off, z.name_len).data(), z.synth_offset);
    }
    std::printf("\n");
    const uint32_t ninit = h->tables[SCFX_TABLE_INIT_FUNCS].count;
    std::printf("init_funcs=%u first=0x%" PRIx64 "\n", ninit, ninit ? init[0] : 0);
    const uint32_t nun = h->tables[SCFX_TABLE_UNALIGNED_FUNCS].count;
    std::printf("unaligned_funcs=%u last=0x%" PRIx64 "\n", nun, nun ? unal[nun - 1] : 0);
    return 0;
}
