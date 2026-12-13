// test_loader — testa o carregador D3 contra o SimCitysub e o out/phase1/fixups.bin reais.
// Uso: test_loader [SimCitysub] [fixups.bin]   (padrão: caminhos fixados pelo CMake)
#include <fcntl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <sys/stat.h>
#include <sys/wait.h>
#include <unistd.h>

#include <algorithm>
#include <csignal>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "sc_loader.h"
#include "sc_recomp.h"

namespace {

int g_fail = 0;
int g_checks = 0;

#define CHECK(c)                                                                  \
    do {                                                                          \
        ++g_checks;                                                               \
        if (!(c)) {                                                               \
            ++g_fail;                                                             \
            std::fprintf(stderr, "FALHOU %s:%d: %s\n", __FILE__, __LINE__, #c);   \
        }                                                                         \
    } while (0)

#define CHECK_EQ(a, b)                                                                                          \
    do {                                                                                                        \
        ++g_checks;                                                                                             \
        const auto va_ = (a);                                                                                   \
        const auto vb_ = (b);                                                                                   \
        if (!(va_ == vb_)) {                                                                                    \
            ++g_fail;                                                                                           \
            std::fprintf(stderr, "FALHOU %s:%d: %s == %s (0x%" PRIx64 " != 0x%" PRIx64 ")\n", __FILE__, __LINE__, \
                         #a, #b, static_cast<uint64_t>(va_), static_cast<uint64_t>(vb_));                       \
        }                                                                                                       \
    } while (0)

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;
std::vector<uint8_t> g_bin;   // SimCitysub inteiro
std::vector<uint64_t> g_fx;   // fixups.bin (alinhado a 8)
uint64_t g_fx_size = 0;

constexpr uint64_t kImageBase = 0x100000000ULL;
constexpr uint64_t kHint = 0x8000000000ULL;
// Endereços verificados no disassembly (otool -tV) e em symbols.sqlite.
constexpr uint64_t kFnv1 = 0x1b5960;          // EA::StdC::FNV1(const void*, size_t, uint32_t) — folha
[[maybe_unused]] constexpr uint64_t kCrc32 = 0x1b5500;         // EA::StdC::CRC32(const void*, size_t, uint32_t, bool) — lê crc32Table
constexpr uint64_t kCrc32Reverse = 0x1b5550;  // alvo de override (272 B)
constexpr uint64_t kFnv1Str8 = 0x1b5990;      // alvo de override (176 B)
constexpr uint64_t kFnv1Str16 = 0x1b5a40;     // alvo de override (192 B)
constexpr uint64_t kClassTypeInfoSlot = 0xF3D508;  // __ZTVN10__cxxabiv117__class_type_infoE + 0x10

bool read_file(const char *path, void *dst_vec_u8, std::vector<uint64_t> *dst_vec_u64, uint64_t *size) {
    int fd = ::open(path, O_RDONLY);
    if (fd < 0) return false;
    struct stat st {};
    ::fstat(fd, &st);
    const auto n = static_cast<size_t>(st.st_size);
    void *p;
    if (dst_vec_u64) {
        dst_vec_u64->assign((n + 7) / 8, 0);
        p = dst_vec_u64->data();
    } else {
        auto *v = static_cast<std::vector<uint8_t> *>(dst_vec_u8);
        v->resize(n);
        p = v->data();
    }
    size_t got = 0;
    while (got < n) {
        ssize_t r = ::read(fd, static_cast<uint8_t *>(p) + got, n - got);
        if (r <= 0) break;
        got += static_cast<size_t>(r);
    }
    ::close(fd);
    if (size) *size = n;
    return got == n;
}

const ScfxHeader &H() { return *reinterpret_cast<const ScfxHeader *>(g_fx.data()); }
template <class T>
const T *tab(ScfxTableId t) {
    return static_cast<const T *>(scfx_table(&H(), t));
}
uint32_t cnt(ScfxTableId t) { return H().tables[t].count; }
const ScfxSegment &seg(bool text) {
    const auto *s = tab<ScfxSegment>(SCFX_TABLE_SEGMENTS);
    for (uint32_t i = 0; i < cnt(SCFX_TABLE_SEGMENTS); ++i)
        if (s[i].is_text == (text ? 1 : 0)) return s[i];
    std::abort();
}
uint64_t rd64(uint64_t addr) {
    uint64_t v;
    std::memcpy(&v, reinterpret_cast<const void *>(addr), 8);
    return v;
}
uint64_t file_u64_at_image_offset(uint64_t off) {
    const ScfxSegment *s = tab<ScfxSegment>(SCFX_TABLE_SEGMENTS);
    for (uint32_t i = 0; i < cnt(SCFX_TABLE_SEGMENTS); ++i) {
        const uint64_t lo = s[i].vmaddr - kImageBase;
        if (off >= lo && off + 8 <= lo + s[i].filesize) {
            uint64_t v;
            std::memcpy(&v, g_bin.data() + s[i].fileoff + (off - lo), 8);
            return v;
        }
    }
    return 0;
}

// Proteção de toda a faixa [lo, hi) igual a `want` (sem buracos).
bool range_prot_is(uint64_t lo, uint64_t hi, int want) {
    uint64_t addr = lo;
    while (addr < hi) {
        mach_vm_address_t a = addr;
        mach_vm_size_t sz = 0;
        vm_region_basic_info_data_64_t info{};
        mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64;
        mach_port_t obj = MACH_PORT_NULL;
        kern_return_t kr = mach_vm_region(mach_task_self(), &a, &sz, VM_REGION_BASIC_INFO_64,
                                          reinterpret_cast<vm_region_info_t>(&info), &count, &obj);
        if (kr != KERN_SUCCESS || a > addr) {
            std::fprintf(stderr, "  região ausente em 0x%" PRIx64 "\n", addr);
            return false;
        }
        if (info.protection != want) {
            std::fprintf(stderr, "  prot 0x%x != 0x%x em [0x%" PRIx64 ", 0x%" PRIx64 ")\n", info.protection, want,
                         static_cast<uint64_t>(a), static_cast<uint64_t>(a + sz));
            return false;
        }
        addr = a + sz;
    }
    return true;
}

// ---- resolver de dados de teste: endereço distinto por import, chamadas registradas -----------
alignas(64) uint8_t g_fake_data[1024][64];
std::vector<std::pair<uint32_t, std::string>> g_resolver_calls;
uintptr_t test_resolver(std::string_view name, uint32_t id) {
    g_resolver_calls.emplace_back(id, std::string(name));
    return id < 1024 ? reinterpret_cast<uintptr_t>(&g_fake_data[id][0]) : 0;
}

ScLoadOptions base_opts() {
    ScLoadOptions o;
    o.binary_path = g_binary;
    o.fixups_path = g_fixups;
    return o;
}

[[maybe_unused]] uint32_t ref_fnv1(const uint8_t *p, size_t n, uint32_t h) {
    for (size_t i = 0; i < n; ++i) h = (h * 0x1000193u) ^ p[i];
    return h;
}
[[maybe_unused]] uint32_t ref_crc32(const uint8_t *p, size_t n, uint32_t crc, bool fin) {
    uint32_t table[256];
    for (uint32_t i = 0; i < 256; ++i) {
        uint32_t c = i << 24;
        for (int k = 0; k < 8; ++k) c = (c & 0x80000000u) ? (c << 1) ^ 0x04C11DB7u : c << 1;
        table[i] = c;
    }
    for (size_t i = 0; i < n; ++i) crc = (crc << 8) ^ table[(crc >> 24) ^ p[i]];
    return fin ? ~crc : crc;
}

// Imagem esperada inteira, calculada pelo teste a partir do arquivo (independente do loader).
std::vector<uint8_t> expected_image(uint64_t base, const ScLoader &l) {
    const ScfxHeader &h = H();
    std::vector<uint8_t> img(h.image_span, 0);
    const auto *s = tab<ScfxSegment>(SCFX_TABLE_SEGMENTS);
    for (uint32_t i = 0; i < cnt(SCFX_TABLE_SEGMENTS); ++i)
        std::memcpy(img.data() + (s[i].vmaddr - kImageBase), g_bin.data() + s[i].fileoff, s[i].filesize);
    const uint64_t slide = base - kImageBase;
    auto put = [&](uint64_t off, uint64_t v) { std::memcpy(img.data() + off, &v, 8); };
    auto get = [&](uint64_t off) {
        uint64_t v;
        std::memcpy(&v, img.data() + off, 8);
        return v;
    };
    const auto *r = tab<ScfxRebase>(SCFX_TABLE_REBASES);
    for (uint32_t i = 0; i < cnt(SCFX_TABLE_REBASES); ++i) put(r[i].offset, get(r[i].offset) + slide);
    const auto *im = tab<ScfxImport>(SCFX_TABLE_IMPORTS);
    for (ScfxTableId t : {SCFX_TABLE_BINDS, SCFX_TABLE_LAZY_BINDS}) {
        const auto *b = tab<ScfxBind>(t);
        for (uint32_t i = 0; i < cnt(t); ++i) {
            const ScfxImport &m = im[b[i].import_id];
            const uint64_t tgt = m.is_data ? l.data_import_address(b[i].import_id) : base + uint64_t(m.synth_offset);
            put(b[i].offset, tgt + uint64_t(b[i].addend));
        }
    }
    return img;
}

// =============================================================================================
void test_runtime_mode() {
    std::printf("[runtime_mode, mmap_hint=0]\n");
    g_resolver_calls.clear();
    ScLoadOptions o = base_opts();
    o.data_resolver = test_resolver;
    std::string err;
    auto l = ScLoader::load(o, &err);
    if (!l) {
        std::fprintf(stderr, "load falhou: %s\n", err.c_str());
        ++g_fail;
        return;
    }
    const ScLoadStats &st = l->stats();
    CHECK_EQ(st.rebases, 35070u);
    CHECK_EQ(st.binds, 3548u);
    CHECK_EQ(st.lazy_binds, 789u);
    CHECK_EQ(st.weak_binds_ignored, 64u);
    CHECK_EQ(st.init_funcs, 374u);
    CHECK_EQ(l->init_func_addrs().size(), size_t{374});
    CHECK_EQ(st.unaligned_funcs, 737u);
    CHECK_EQ(st.imports, 889u);
    CHECK_EQ(st.function_imports, 803u);
    CHECK_EQ(st.data_imports, 86u);
    CHECK_EQ(st.segments, 2u);
    CHECK_EQ(st.oracle_overrides, 0u);
    CHECK(l->applied_oracle_overrides().empty());

    const uint64_t base = l->base_host();
    std::printf("  base_host=0x%" PRIx64 " slide=0x%" PRIx64 "\n", base, l->slide());
    CHECK_EQ(base % 0x4000, 0u);
    CHECK_EQ(l->slide(), base - kImageBase);
    CHECK_EQ(l->text_base_host(), base + 0x1bd0);
    CHECK_EQ(l->text_end_host(), base + 0x1bd0 + 0xdc1660);
    CHECK_EQ(l->text_segment_host(), base);
    CHECK_EQ(l->text_segment_end_host(), base + 0xf30000);
    CHECK_EQ(l->image_end_host(), base + 0x121c000);
    CHECK_EQ(l->import_region_host(), base + 0x121c000);
    CHECK_EQ(l->import_region_end_host(), base + 0x121c000 + 0x13230);
    CHECK_EQ(l->reservation_size(), uint64_t{0x1230000});
    CHECK_EQ(l->guest_to_host(0x100001bd0), l->text_base_host());
    CHECK_EQ(l->host_to_guest(l->text_base_host()), uint64_t{0x100001bd0});

    // proteções: __TEXT só leitura, __DATA RW, faixa de imports só leitura
    CHECK(range_prot_is(l->text_segment_host(), l->text_segment_end_host(), VM_PROT_READ));
    const ScfxSegment &d = seg(false);
    CHECK(range_prot_is(base + (d.vmaddr - kImageBase), base + (d.vmaddr - kImageBase) + d.vmsize, VM_PROT_READ | VM_PROT_WRITE));
    CHECK(range_prot_is(l->import_region_host(), base + l->reservation_size(), VM_PROT_READ));

    // __TEXT preserva os bytes originais (inteiro, inclusive tabelas embutidas em __text)
    const ScfxSegment &t = seg(true);
    CHECK(std::memcmp(reinterpret_cast<const void *>(base), g_bin.data() + t.fileoff, t.vmsize) == 0);

    // imagem inteira = cópia + rebases + binds/lazy (weak não aplicados), calculada à parte
    {
        std::vector<uint8_t> want = expected_image(base, *l);
        CHECK(std::memcmp(reinterpret_cast<const void *>(base), want.data(), want.size()) == 0);
    }

    // bind com addend != 0: __ZTVN10__cxxabiv117__class_type_infoE + 0x10 em 0x100F3D508
    {
        const auto *b = tab<ScfxBind>(SCFX_TABLE_BINDS);
        const ScfxBind *hit = nullptr;
        for (uint32_t i = 0; i < cnt(SCFX_TABLE_BINDS); ++i)
            if (b[i].offset == kClassTypeInfoSlot) hit = &b[i];
        CHECK(hit != nullptr);
        if (hit) {
            CHECK(l->import_name(hit->import_id) == "__ZTVN10__cxxabiv117__class_type_infoE");
            CHECK_EQ(hit->addend, int64_t{0x10});
            CHECK(l->import_is_data(hit->import_id));
            const uintptr_t obj = reinterpret_cast<uintptr_t>(&g_fake_data[hit->import_id][0]);
            CHECK_EQ(l->data_import_address(hit->import_id), obj);
            CHECK_EQ(rd64(base + kClassTypeInfoSlot), obj + 0x10);
            std::printf("  bind 0x100F3D508 = %s + 0x10 -> 0x%" PRIx64 "\n", std::string(l->import_name(hit->import_id)).c_str(),
                        rd64(base + kClassTypeInfoSlot));
        }
    }

    // resolver chamado uma vez por import de dado usado, com o nome certo
    {
        std::vector<uint32_t> ids;
        bool names_ok = true;
        for (auto &[id, name] : g_resolver_calls) {
            ids.push_back(id);
            names_ok &= (l->import_name(id) == name) && l->import_is_data(id);
        }
        std::vector<uint32_t> sorted = ids;
        std::sort(sorted.begin(), sorted.end());
        CHECK(std::adjacent_find(sorted.begin(), sorted.end()) == sorted.end());
        CHECK(names_ok);
        CHECK_EQ(st.data_imports_resolved, static_cast<uint32_t>(ids.size()));
        CHECK(ids.size() > 0 && ids.size() <= 86);
        std::printf("  data_resolver: %zu imports de dado resolvidos\n", ids.size());
    }

    // lazy binds: slot rebaseado para __stub_helper e sobrescrito pela faixa de imports
    {
        const auto *lz = tab<ScfxBind>(SCFX_TABLE_LAZY_BINDS);
        const auto *rb = tab<ScfxRebase>(SCFX_TABLE_REBASES);
        const uint32_t nrb = cnt(SCFX_TABLE_REBASES);
        uint32_t over_stub = 0;
        for (uint32_t i = 0; i < cnt(SCFX_TABLE_LAZY_BINDS); ++i) {
            const uint64_t off = lz[i].offset;
            const bool rebased = std::binary_search(rb, rb + nrb, ScfxRebase{off, 0, {}},
                                                    [](const ScfxRebase &a, const ScfxRebase &b) { return a.offset < b.offset; });
            const uint64_t orig = file_u64_at_image_offset(off);
            const bool orig_in_text = orig >= kImageBase && orig < kImageBase + t.vmsize;
            const uint64_t now = rd64(base + off);
            const uint64_t want = l->import_slot_host(lz[i].import_id) + uint64_t(lz[i].addend);
            if (rebased && orig_in_text && now == want && now != orig + l->slide() && now >= l->import_region_host() &&
                now < l->import_region_end_host() && l->resolve_import_slot(now) == int32_t(lz[i].import_id))
                ++over_stub;
            if (i == 0)
                std::printf("  lazy[0] @0x%" PRIx64 ": arquivo 0x%" PRIx64 " (__stub_helper) -> %s em 0x%" PRIx64 "\n",
                            off + kImageBase, orig, std::string(l->import_name(lz[i].import_id)).c_str(), now);
        }
        CHECK_EQ(over_stub, 789u);
    }

    // resolve_import_slot / import_slot_host
    {
        uint32_t ok = 0;
        for (uint32_t id = 0; id < l->import_count(); ++id) {
            if (l->import_is_data(id)) {
                ok += l->import_slot_host(id) == 0;
                continue;
            }
            const uint64_t a = l->import_slot_host(id);
            ok += l->resolve_import_slot(a) == int32_t(id) && l->resolve_import_slot(a + 1) == -1 &&
                  l->resolve_import_slot(a + 8) == -1;
        }
        CHECK_EQ(ok, 889u);
        CHECK_EQ(l->resolve_import_slot(base), -1);
        CHECK_EQ(l->resolve_import_slot(l->import_region_host() - 16), -1);
        CHECK_EQ(l->resolve_import_slot(l->import_region_host() + 803 * 16), -1);  // 1º slot de dlsym
        CHECK_EQ(l->resolve_import_slot(l->import_region_end_host()), -1);
        CHECK_EQ(l->import_slot_host(889), 0u);
    }

    // alloc_dlsym_slot
    {
        const uint64_t first = l->import_region_host() + 803 * 16;
        const uint64_t a = l->alloc_dlsym_slot("EAWebKitCreateView");
        const uint64_t b = l->alloc_dlsym_slot("EAWebKitDestroyView");
        CHECK_EQ(a, first);
        CHECK_EQ(b, first + 16);
        CHECK_EQ(l->alloc_dlsym_slot("EAWebKitCreateView"), a);
        CHECK_EQ(l->resolve_dlsym_slot(a), 0);
        CHECK_EQ(l->resolve_dlsym_slot(b), 1);
        CHECK_EQ(l->resolve_dlsym_slot(b + 16), -1);  // ainda não alocado
        CHECK_EQ(l->resolve_dlsym_slot(a + 4), -1);
        CHECK(l->dlsym_slot_name(1) == "EAWebKitDestroyView");
        CHECK_EQ(l->resolve_import_slot(a), -1);
        CHECK_EQ(l->alloc_dlsym_slot(""), 0u);
        CHECK_EQ(l->alloc_dlsym_slot(nullptr), 0u);
        uint64_t last = 0;
        for (uint32_t i = 2; i < 4096; ++i) last = l->alloc_dlsym_slot(("sym" + std::to_string(i)).c_str());
        CHECK_EQ(last, l->import_region_end_host() - 16);
        CHECK_EQ(l->dlsym_slots_used(), 4096u);
        CHECK_EQ(l->alloc_dlsym_slot("um_a_mais"), 0u);
        CHECK_EQ(l->alloc_dlsym_slot("sym4095"), last);
    }

    // is_unaligned_func
    {
        const uint64_t *u = l->unaligned_offsets();
        uint32_t ok = 0;
        for (uint32_t i = 0; i < 737; ++i) {
            ok += l->is_unaligned_func(base + u[i]) && l->is_unaligned_offset(u[i]);
            const bool next_is_neighbor = i + 1 < 737 && u[i + 1] == u[i] + 1;
            if (!next_is_neighbor) ok += !l->is_unaligned_func(base + u[i] + 1) ? 0 : 1000;
        }
        CHECK_EQ(ok, 737u);
        CHECK(l->is_unaligned_func(base + 0xdc0b78));
        CHECK(!l->is_unaligned_func(l->text_base_host()));
        CHECK(!l->is_unaligned_func(base + kFnv1));
        CHECK(!l->is_unaligned_func(0x100000000ULL + u[0]) || base == 0);  // endereço guest cru não é host
    }

    // init_func_addrs: endereço host, em ordem de seção, nada executado
    {
        const auto *init = tab<uint64_t>(SCFX_TABLE_INIT_FUNCS);
        bool ok = true;
        for (uint32_t i = 0; i < 374; ++i) ok &= l->init_func_addrs()[i] == base + init[i];
        CHECK(ok);
        CHECK_EQ(l->init_func_addrs()[0], base + 0xa040);
        uint32_t seen = 0;
        bool order = true;
        l->run_init_funcs([&](uint64_t a, uint32_t idx) {
            order &= idx == seen && a == l->init_func_addrs()[idx];
            ++seen;
        });
        CHECK_EQ(seen, 374u);
        CHECK(order);
    }

    // check_dispatch_tables
    {
        std::vector<ScFn> text((0xdc1660 + 15) / 16, nullptr);
        std::vector<ScUnalignedEntry> un;
        auto dummy = [](CpuCtx *) {};
        for (uint32_t i = 0; i < 737; ++i) un.push_back({l->unaligned_offsets()[i], +dummy});
        ScDispatchTables dt;
        dt.text_table = text.data();
        dt.text_table_len = text.size();
        dt.unaligned = un.data();
        dt.unaligned_count = 737;
        CHECK(l->check_dispatch_tables(dt).empty());
        dt.text_table_len--;
        CHECK(!l->check_dispatch_tables(dt).empty());
        dt.text_table_len++;
        un[5].image_offset++;
        CHECK(!l->check_dispatch_tables(dt).empty());
    }

    // CpuCtx: estado inicial
    {
        CpuCtx c;
        CHECK_EQ(c.mxcsr, 0x1F80u);
        CHECK_EQ(c.x87_cw, 0x037Fu);
        CHECK(reinterpret_cast<uintptr_t>(&c.xmm[0]) % 16 == 0);
        CHECK(c.image_base_host == nullptr && c.jmp_bufs == nullptr);
    }
}

// =============================================================================================
void test_hint() {
    std::printf("[runtime_mode, mmap_hint=0x%" PRIx64 "]\n", kHint);
    ScLoadOptions o = base_opts();
    o.mmap_hint = kHint;
    std::string err;
    auto l = ScLoader::load(o, &err);
    CHECK(l != nullptr);
    if (!l) {
        std::fprintf(stderr, "  load com hint falhou: %s\n", err.c_str());
        return;
    }
    std::printf("  base_host=0x%" PRIx64 " (SO honrou o hint)\n", l->base_host());
    CHECK_EQ(l->base_host(), kHint);
    CHECK_EQ(l->slide(), kHint - kImageBase);
    CHECK_EQ(l->text_base_host(), kHint + 0x1bd0);
    CHECK_EQ(l->stats().data_imports_dummy, l->stats().data_imports_resolved);  // fallback dummy
    CHECK(range_prot_is(l->text_segment_host(), l->text_segment_end_host(), VM_PROT_READ));
    {
        std::vector<uint8_t> want = expected_image(kHint, *l);
        CHECK(std::memcmp(reinterpret_cast<const void *>(kHint), want.data(), want.size()) == 0);
    }
    // imports de dado dummy: blocos distintos, zerados
    {
        std::vector<uintptr_t> addrs;
        bool zero = true;
        for (uint32_t id = 0; id < l->import_count(); ++id) {
            const uintptr_t a = l->data_import_address(id);
            if (!a) continue;
            addrs.push_back(a);
            for (int k = 0; k < 64; ++k) zero &= reinterpret_cast<const uint8_t *>(a)[k] == 0;
        }
        std::sort(addrs.begin(), addrs.end());
        CHECK(std::adjacent_find(addrs.begin(), addrs.end()) == addrs.end());
        CHECK(zero);
    }
    // hint ocupado → SO devolve outro endereço → erro (D9: a rodada aborta)
    auto l2 = ScLoader::load(o, &err);
    CHECK(l2 == nullptr);
    CHECK(err.find("não honrou") != std::string::npos);
    std::printf("  hint ocupado: %s\n", err.c_str());
    ScLoadOptions bad = base_opts();
    bad.mmap_hint = kHint + 0x1000;
    CHECK(ScLoader::load(bad, &err) == nullptr && err.find("16 KB") != std::string::npos);
}

// =============================================================================================
// Overrides manuais de teste (recebem CpuCtx pelo trampolim do oráculo)
struct SeenCtx {
    uint64_t rip, image_base, rsp_mod16, ret_addr;
    uint32_t mxcsr;
    uint16_t x87_cw;
    int calls;
} g_seen{};

void manual_mul3(CpuCtx *c) {
    g_seen = {c->rip, reinterpret_cast<uint64_t>(c->image_base_host), c->rsp % 16, rd64(c->rsp), c->mxcsr, c->x87_cw, g_seen.calls + 1};
    c->rax = c->rdi * 3 + c->rsi;
    c->rsp += 8;  // emula o `ret`
}
void manual_sum7(CpuCtx *c) {
    const uint64_t arg7 = rd64(c->rsp + 8);  // 1º argumento de pilha, acima do retorno
    c->rax = c->rdi + c->rsi + c->rdx + c->rcx + c->r8 + c->r9 + arg7 * 1000;
    c->rsp += 8;
}
void manual_half(CpuCtx *c) {
    double x;
    std::memcpy(&x, &c->xmm[0], 8);
    const double r = static_cast<double>(c->rdi) * 0.5 + x;
    std::memcpy(&c->xmm[0], &r, 8);
    c->rsp += 8;
}

void test_oracle_mode() {
    std::printf("[oracle_mode]\n");
    // fora de ordem de propósito: applied_oracle_overrides() devolve ordenado
    const ScOracleOverride ov[] = {{kFnv1Str8, manual_sum7, "teste: 7 args"},
                                   {kCrc32Reverse, manual_mul3, "teste: GPR"},
                                   {kFnv1Str16, manual_half, "teste: xmm0"}};
    ScLoadOptions o = base_opts();
    o.oracle_mode = true;
    o.overrides = ov;
    o.override_count = 3;
    std::string err;
    auto l = ScLoader::load(o, &err);
    CHECK(l != nullptr);
    if (!l) {
        std::fprintf(stderr, "  load oracle falhou: %s\n", err.c_str());
        return;
    }
    const uint64_t base = l->base_host();
    std::printf("  base_host=0x%" PRIx64 "\n", base);
    const std::vector<uint64_t> want_applied = {kCrc32Reverse, kFnv1Str8, kFnv1Str16};
    CHECK(l->applied_oracle_overrides() == want_applied);
    CHECK_EQ(l->stats().oracle_overrides, 3u);
    CHECK(range_prot_is(l->text_segment_host(), l->text_segment_end_host(), VM_PROT_READ | VM_PROT_EXECUTE));
    CHECK(range_prot_is(l->import_region_host(), base + l->reservation_size(), VM_PROT_READ | VM_PROT_EXECUTE));
    CHECK_EQ(*reinterpret_cast<const uint8_t *>(l->import_slot_host(0)), 0xCCu);

    // bytes do desvio: 48 B8 <imm64> FF E0, imm64 → descritor (jmp [rip+2]; ...; manual_fn; base; pc)
    for (const ScOracleOverride &x : ov) {
        const auto *p = reinterpret_cast<const uint8_t *>(base + x.image_offset);
        CHECK(p[0] == 0x48 && p[1] == 0xB8 && p[10] == 0xFF && p[11] == 0xE0);
        uint64_t desc;
        std::memcpy(&desc, p + 2, 8);
        const auto *dp = reinterpret_cast<const uint8_t *>(desc);
        CHECK(dp[0] == 0xFF && dp[1] == 0x25 && dp[2] == 0x02);
        CHECK_EQ(rd64(desc + 16), reinterpret_cast<uint64_t>(x.manual_fn));
        CHECK_EQ(rd64(desc + 24), base);
        CHECK_EQ(rd64(desc + 32), base + x.image_offset);
    }
    // resto do __TEXT intacto
    {
        const ScfxSegment &t = seg(true);
        std::vector<uint8_t> want(g_bin.begin() + long(t.fileoff), g_bin.begin() + long(t.fileoff + t.vmsize));
        for (const ScOracleOverride &x : ov) std::memcpy(want.data() + x.image_offset, reinterpret_cast<const void *>(base + x.image_offset), 12);
        CHECK(std::memcmp(reinterpret_cast<const void *>(base), want.data(), want.size()) == 0);
        uint32_t diff = 0;
        for (uint64_t i = 0; i < t.vmsize; ++i) diff += want[i] != g_bin[t.fileoff + i];
        CHECK(diff > 0 && diff <= 36);
    }

#if defined(__x86_64__)
    // Execução real do __text original sob Rosetta 2.
    static const char kMsg[] = "SimCity GlassBox: cEcoGame tick 0001";
    const auto *msg = reinterpret_cast<const uint8_t *>(kMsg);
    using Fnv1Fn = uint32_t (*)(const void *, size_t, uint32_t);
    using Crc32Fn = uint32_t (*)(const void *, size_t, uint32_t, bool);
    const uint32_t fnv = reinterpret_cast<Fnv1Fn>(base + kFnv1)(kMsg, sizeof kMsg - 1, 0x811C9DC5u);
    CHECK_EQ(fnv, ref_fnv1(msg, sizeof kMsg - 1, 0x811C9DC5u));
    const uint32_t crc = reinterpret_cast<Crc32Fn>(base + kCrc32)(kMsg, sizeof kMsg - 1, 0xFFFFFFFFu, true);
    CHECK_EQ(crc, ref_crc32(msg, sizeof kMsg - 1, 0xFFFFFFFFu, true));
    std::printf("  guest FNV1=0x%08x CRC32=0x%08x (iguais à referência host)\n", fnv, crc);

    // Desvios: guest chama o endereço original → 12 B → descritor → sc_oracle_enter → manual_fn(ctx)
    using Mul3Fn = uint64_t (*)(uint64_t, uint64_t);
    using Sum7Fn = uint64_t (*)(uint64_t, uint64_t, uint64_t, uint64_t, uint64_t, uint64_t, uint64_t);
    using HalfFn = double (*)(uint64_t, double);
    g_seen = {};
    CHECK_EQ(reinterpret_cast<Mul3Fn>(base + kCrc32Reverse)(7, 5), uint64_t{26});
    CHECK_EQ(g_seen.calls, 1);
    CHECK_EQ(g_seen.rip, base + kCrc32Reverse);
    CHECK_EQ(g_seen.image_base, base);
    CHECK_EQ(g_seen.rsp_mod16, uint64_t{8});
    CHECK(g_seen.ret_addr != 0);
    CHECK_EQ(g_seen.mxcsr, 0x1F80u);
    CHECK_EQ(g_seen.x87_cw, 0x037Fu);
    CHECK_EQ(reinterpret_cast<Sum7Fn>(base + kFnv1Str8)(1, 2, 3, 4, 5, 6, 7), uint64_t{21 + 7000});
    CHECK(reinterpret_cast<HalfFn>(base + kFnv1Str16)(9, 0.25) == 4.75);
    // função folha ainda intacta depois dos desvios
    CHECK_EQ(reinterpret_cast<Fnv1Fn>(base + kFnv1)(kMsg, 4, 1), ref_fnv1(msg, 4, 1));
    std::printf("  overrides executados via trampolim: mul3=26 sum7=7021 half=4.75\n");

    // Override que esquece de emular o `ret` → trampolim aborta (processo filho).
    {
        const ScOracleOverride bad[] = {{kCrc32Reverse, [](CpuCtx *c) { c->rax = 1; }, "teste: sem ret"}};
        ScLoadOptions ob = base_opts();
        ob.oracle_mode = true;
        ob.overrides = bad;
        ob.override_count = 1;
        auto lb = ScLoader::load(ob, &err);
        CHECK(lb != nullptr);
        std::fflush(nullptr);
        const pid_t pid = lb ? ::fork() : -1;
        if (pid == 0) {
            ::dup2(::open("/dev/null", O_WRONLY), 2);
            reinterpret_cast<Mul3Fn>(lb->base_host() + kCrc32Reverse)(1, 2);
            ::_exit(0);
        }
        int status = 0;
        if (pid > 0) ::waitpid(pid, &status, 0);
        CHECK(pid > 0 && WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT);
        std::printf("  override sem `ret` emulado: filho terminou com sinal %d (SIGABRT esperado)\n",
                    WIFSIGNALED(status) ? WTERMSIG(status) : 0);
    }
#else
    std::printf("  (host arm64: código x86 não é executado; só bytes/proteções conferidos)\n");
#endif
}

// =============================================================================================
void test_override_validation() {
    std::printf("[validação de overrides]\n");
    auto try_load = [](std::vector<ScOracleOverride> ov, bool oracle, std::function<uint64_t(uint64_t)> fsz = {}) {
        ScLoadOptions o = base_opts();
        o.oracle_mode = oracle;
        o.overrides = ov.data();
        o.override_count = static_cast<uint32_t>(ov.size());
        o.function_size = std::move(fsz);
        std::string err;
        auto l = ScLoader::load(o, &err);
        return l ? std::string() : err;
    };
    auto fn = [](CpuCtx *c) { c->rsp += 8; };
    ScFn f = +fn;
    const auto *init = tab<uint64_t>(SCFX_TABLE_INIT_FUNCS);
    const auto *un = tab<uint64_t>(SCFX_TABLE_UNALIGNED_FUNCS);
    // alvo de rebase em __text (início de função conhecido)
    uint64_t rebase_target = 0;
    const auto *rb = tab<ScfxRebase>(SCFX_TABLE_REBASES);
    for (uint32_t i = 0; i < cnt(SCFX_TABLE_REBASES) && !rebase_target; ++i) {
        const uint64_t v = file_u64_at_image_offset(rb[i].offset) - kImageBase;
        if (v >= 0x10000 && v < 0x1bd0 + 0xdc1660 && (v & 0xF) == 0) rebase_target = v;
    }
    CHECK(rebase_target != 0);
    struct Case {
        const char *what;
        std::string err;
        const char *needle;
    } cases[] = {
        {"runtime_mode com overrides", try_load({{kCrc32Reverse, f, "x"}}, false), "oracle_mode"},
        {"endereço guest absoluto", try_load({{kImageBase + kCrc32Reverse, f, "x"}}, true), "absoluto"},
        {"fora de __text", try_load({{0x10, f, "x"}}, true), "fora de __text"},
        {"sobrepostos", try_load({{kCrc32Reverse, f, "a"}, {kCrc32Reverse + 8, f, "b"}}, true), "sobrepostos"},
        {"duplicados", try_load({{kCrc32Reverse, f, "a"}, {kCrc32Reverse, f, "b"}}, true), "sobrepostos"},
        {"sem manual_fn", try_load({{kCrc32Reverse, nullptr, "x"}}, true), "sem manual_fn"},
        {"invade init_func", try_load({{init[0] - 4, f, "x"}}, true), "invade"},
        {"invade alvo de rebase", try_load({{rebase_target - 6, f, "x"}}, true), "invade"},
        {"invade desalinhada", try_load({{un[0] - 3, f, "x"}}, true), "invade"},
        {"função < 12 B", try_load({{kCrc32Reverse, f, "x"}}, true, [](uint64_t) { return uint64_t{8}; }), "< 12"},
    };
    for (auto &c : cases) {
        const bool ok = !c.err.empty() && c.err.find(c.needle) != std::string::npos;
        CHECK(ok);
        std::printf("  %-26s -> %s\n", c.what, c.err.empty() ? "(carregou!)" : c.err.c_str());
    }
    CHECK(try_load({{kCrc32Reverse, f, "x"}}, true, [](uint64_t off) { return off == kCrc32Reverse ? uint64_t{272} : 0; }).empty());
}

// =============================================================================================
std::string tmp_path() {
    const char *td = std::getenv("TMPDIR");
    std::string p = std::string(td && *td ? td : "/tmp") + "/sc_test_fixups_XXXXXX";
    int fd = ::mkstemp(p.data());
    if (fd >= 0) ::close(fd);
    return p;
}

void test_bad_fixups() {
    std::printf("[fixups.bin corrompido / caminhos inválidos]\n");
    const std::string path = tmp_path();
    auto run = [&](const char *what, const char *needle, auto mutate, size_t trunc = 0) {
        std::vector<uint8_t> buf(reinterpret_cast<const uint8_t *>(g_fx.data()),
                                 reinterpret_cast<const uint8_t *>(g_fx.data()) + g_fx_size);
        auto *h = reinterpret_cast<ScfxHeader *>(buf.data());
        mutate(buf, h);
        if (trunc) buf.resize(buf.size() - trunc);
        FILE *f = std::fopen(path.c_str(), "wb");
        std::fwrite(buf.data(), 1, buf.size(), f);
        std::fclose(f);
        ScLoadOptions o = base_opts();
        o.fixups_path = path.c_str();
        std::string err;
        auto l = ScLoader::load(o, &err);
        const bool ok = !l && err.find(needle) != std::string::npos;
        CHECK(ok);
        std::printf("  %-28s -> %s\n", what, l ? "(carregou!)" : err.c_str());
    };
    using B = std::vector<uint8_t>;
    auto at = [](B &b, ScfxHeader *h, ScfxTableId t) { return b.data() + h->tables[t].offset; };
    run("magic", "magic", [](B &, ScfxHeader *h) { h->magic[0] = 'X'; });
    run("version", "versão", [](B &, ScfxHeader *h) { h->version = 2; });
    run("header_size", "header_size", [](B &, ScfxHeader *h) { h->header_size = 239; });
    run("table_count", "table_count", [](B &, ScfxHeader *h) { h->table_count = 8; });
    run("file_size", "file_size", [](B &, ScfxHeader *h) { h->file_size += 8; });
    run("arquivo truncado", "file_size", [](B &, ScfxHeader *) {}, 8);
    run("tabela desalinhada", "alinhado a 8", [](B &, ScfxHeader *h) { h->tables[SCFX_TABLE_REBASES].offset += 4; });
    run("tabela fora do arquivo", "fora do arquivo", [](B &, ScfxHeader *h) { h->tables[SCFX_TABLE_BINDS].count = 0x7FFFFFFF; });
    run("entry_size", "entry_size", [](B &, ScfxHeader *h) { h->tables[SCFX_TABLE_IMPORTS].entry_size = 16; });
    run("import_id fora", "import_id", [&](B &b, ScfxHeader *h) { reinterpret_cast<ScfxBind *>(at(b, h, SCFX_TABLE_BINDS))[0].import_id = 889; });
    run("synth_offset em dlsym", "fora dos slots de função", [&](B &b, ScfxHeader *h) {
        auto *im = reinterpret_cast<ScfxImport *>(at(b, h, SCFX_TABLE_IMPORTS));
        for (uint32_t i = 0; i < h->tables[SCFX_TABLE_IMPORTS].count; ++i)
            if (!im[i].is_data) {
                im[i].synth_offset = int64_t(h->import_region_offset + uint64_t(h->import_func_count) * 16);
                break;
            }
    });
    run("bind de função fora da faixa", "fora da faixa de imports", [&](B &b, ScfxHeader *h) {
        auto *bd = reinterpret_cast<ScfxBind *>(at(b, h, SCFX_TABLE_LAZY_BINDS));
        bd[0].addend = 0x100000;
    });
    run("rebase fora dos segmentos", "fora dos segmentos", [&](B &b, ScfxHeader *h) {
        reinterpret_cast<ScfxRebase *>(at(b, h, SCFX_TABLE_REBASES))[0].offset = h->image_span;
    });
    run("unaligned alinhada", "unaligned_func", [&](B &b, ScfxHeader *h) {
        reinterpret_cast<uint64_t *>(at(b, h, SCFX_TABLE_UNALIGNED_FUNCS))[0] &= ~uint64_t{0xF};
    });
    run("strings sem NUL", "strings", [&](B &b, ScfxHeader *h) {
        b[h->tables[SCFX_TABLE_STRINGS].offset + h->tables[SCFX_TABLE_STRINGS].count - 1] = 'x';
    });
    ::unlink(path.c_str());

    std::string err;
    ScLoadOptions o = base_opts();
    o.binary_path = "/nao/existe/SimCitysub";
    CHECK(!ScLoader::load(o, &err) && err.find("não abriu binário") != std::string::npos);
    o = base_opts();
    o.fixups_path = "/nao/existe/fixups.bin";
    CHECK(!ScLoader::load(o, &err) && err.find("não abriu fixups") != std::string::npos);
}

}  // namespace

int main(int argc, char **argv) {
    if (argc > 1) g_binary = argv[1];
    if (argc > 2) g_fixups = argv[2];
#if defined(__x86_64__)
    const char *arch = "x86_64";
#else
    const char *arch = "arm64";
#endif
    std::printf("test_loader (%s)\n  binário: %s\n  fixups:  %s\n", arch, g_binary, g_fixups);
    if (!read_file(g_binary, &g_bin, nullptr, nullptr) || !read_file(g_fixups, nullptr, &g_fx, &g_fx_size) ||
        g_fx_size < sizeof(ScfxHeader)) {
        std::fprintf(stderr, "não leu binário/fixups\n");
        return 1;
    }
    test_runtime_mode();
    test_hint();
    test_oracle_mode();
    test_override_validation();
    test_bad_fixups();
    std::printf("%s: %d verificações, %d falhas\n", g_fail ? "FALHOU" : "OK", g_checks, g_fail);
    return g_fail ? 1 : 0;
}
