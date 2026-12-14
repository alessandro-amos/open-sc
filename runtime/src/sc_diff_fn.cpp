// sc_diff_fn.cpp — Fase 5: harness diferencial por função (ver runtime/include/sc_diff_fn.h).
#include "sc_diff_fn.h"

#include <mach-o/fat.h>
#include <mach-o/loader.h>
#include <signal.h>
#include <sys/mman.h>
#include <unistd.h>

#include <algorithm>
#include <array>
#include <bit>
#include <chrono>
#include <cinttypes>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <utility>

namespace {

std::string fmt(const char *f, ...) __attribute__((format(printf, 1, 2)));
std::string fmt(const char *f, ...) {
    char buf[512];
    va_list ap;
    va_start(ap, f);
    std::vsnprintf(buf, sizeof buf, f, ap);
    va_end(ap);
    return buf;
}

bool set_err(std::string *e, const std::string &m) {
    if (e) *e = m;
    return false;
}

uint64_t splitmix64(uint64_t &s) {
    uint64_t z = (s += 0x9E3779B97F4A7C15ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

uint64_t mix(uint64_t a, uint64_t b) {
    uint64_t s = a ^ (b * 0xD6E8FEB86659FD93ull);
    return splitmix64(s);
}

std::string hex_off(int64_t v) {
    return v < 0 ? fmt("-0x%" PRIx64, uint64_t(-v)) : fmt("+0x%" PRIx64, uint64_t(v));
}

const char *const kArgName[6] = {"rdi", "rsi", "rdx", "rcx", "r8", "r9"};

uint64_t &gpr_arg(CpuCtx &c, unsigned i) {
    switch (i) {
    case 0: return c.rdi;
    case 1: return c.rsi;
    case 2: return c.rdx;
    case 3: return c.rcx;
    case 4: return c.r8;
    default: return c.r9;
    }
}

ScDiffEnv *g_env = nullptr;
ScCallRecorder *g_rec = nullptr;

/* ---- H1: tratador de SIGBUS/SIGSEGV do vigia de __DATA (encadeia os anteriores) ---- */
ScImageWatch *g_watch = nullptr;
struct sigaction g_old_bus, g_old_segv;
bool g_handlers_installed = false;

void watch_handler(int sig, siginfo_t *si, void *uc) {
    if (g_watch && si && g_watch->on_fault(reinterpret_cast<uint64_t>(si->si_addr))) return;
    const struct sigaction &old = sig == SIGBUS ? g_old_bus : g_old_segv;
    if ((old.sa_flags & SA_SIGINFO) && old.sa_sigaction) {
        old.sa_sigaction(sig, si, uc);
        return;
    }
    if (!(old.sa_flags & SA_SIGINFO) && old.sa_handler != SIG_DFL && old.sa_handler != SIG_IGN) {
        old.sa_handler(sig);
        return;
    }
    /* sem tratador anterior: ação padrão na re-execução da instrução */
    struct sigaction dfl;
    std::memset(&dfl, 0, sizeof dfl);
    dfl.sa_handler = SIG_DFL;
    sigemptyset(&dfl.sa_mask);
    sigaction(sig, &dfl, nullptr);
}

bool install_watch_handlers(std::string *err) {
    if (g_handlers_installed) return true;
    struct sigaction sa;
    std::memset(&sa, 0, sizeof sa);
    sa.sa_sigaction = watch_handler;
    sigemptyset(&sa.sa_mask);
    sa.sa_flags = SA_SIGINFO | SA_RESTART;
    if (sigaction(SIGBUS, &sa, &g_old_bus) != 0 || sigaction(SIGSEGV, &sa, &g_old_segv) != 0)
        return set_err(err, "sigaction(SIGBUS/SIGSEGV) falhou");
    g_handlers_installed = true;
    return true;
}

void uninstall_watch_handlers() {
    if (!g_handlers_installed) return;
    sigaction(SIGBUS, &g_old_bus, nullptr);
    sigaction(SIGSEGV, &g_old_segv, nullptr);
    g_handlers_installed = false;
}

/* Seções graváveis (segmentos com initprot & VM_PROT_WRITE) do Mach-O x86_64 (fino ou fat). */
bool read_writable_sections(const char *path, std::vector<std::pair<std::string, std::pair<uint64_t, uint64_t>>> *secs,
                            uint64_t *seg_lo, uint64_t *seg_hi) {
    FILE *f = std::fopen(path, "rb");
    if (!f) return false;
    std::vector<uint8_t> buf(1 << 16);
    const size_t n = std::fread(buf.data(), 1, buf.size(), f);
    uint64_t off = 0;
    uint32_t magic = 0;
    if (n >= 8) std::memcpy(&magic, buf.data(), 4);
    if (magic == FAT_CIGAM || magic == FAT_MAGIC) { /* fat: procura a fatia x86_64 (big-endian) */
        auto be32 = [&](size_t o) { return uint32_t(buf[o]) << 24 | uint32_t(buf[o + 1]) << 16 | uint32_t(buf[o + 2]) << 8 | buf[o + 3]; };
        const uint32_t na = be32(4);
        for (uint32_t i = 0; i < na && 8 + 20 * (i + 1) <= n; ++i)
            if (be32(8 + 20 * i) == uint32_t(CPU_TYPE_X86_64)) off = be32(8 + 20 * i + 8);
        if (!off) {
            std::fclose(f);
            return false;
        }
        std::fseek(f, long(off), SEEK_SET);
        const size_t m = std::fread(buf.data(), 1, buf.size(), f);
        buf.resize(m);
    } else {
        buf.resize(n);
    }
    std::fclose(f);
    if (buf.size() < sizeof(mach_header_64)) return false;
    mach_header_64 h;
    std::memcpy(&h, buf.data(), sizeof h);
    if (h.magic != MH_MAGIC_64) return false;
    size_t p = sizeof h;
    bool found = false;
    for (uint32_t c = 0; c < h.ncmds && p + sizeof(load_command) <= buf.size(); ++c) {
        load_command lc;
        std::memcpy(&lc, buf.data() + p, sizeof lc);
        if (lc.cmdsize < sizeof lc || p + lc.cmdsize > buf.size()) return false;
        if (lc.cmd == LC_SEGMENT_64) {
            segment_command_64 sg;
            std::memcpy(&sg, buf.data() + p, sizeof sg);
            if ((sg.initprot & VM_PROT_WRITE) && sg.vmsize) {
                if (!found) {
                    *seg_lo = sg.vmaddr;
                    *seg_hi = sg.vmaddr + sg.vmsize;
                    found = true;
                }
                for (uint32_t k = 0; k < sg.nsects; ++k) {
                    section_64 se;
                    const size_t so = p + sizeof sg + k * sizeof se;
                    if (so + sizeof se > buf.size()) break;
                    std::memcpy(&se, buf.data() + so, sizeof se);
                    char nm[17] = {};
                    std::memcpy(nm, se.sectname, 16);
                    secs->push_back({nm, {se.addr, se.addr + se.size}});
                }
            }
        }
        p += lc.cmdsize;
    }
    return found;
}

} // namespace

/* ================================================================================================
 * H1: ScImageWatch
 * ================================================================================================ */

bool ScImageWatch::init(uint64_t lo, uint64_t hi, std::string *err) {
    const uint64_t pg = uint64_t(::getpagesize());
    const uint64_t a = (lo + pg - 1) & ~(pg - 1), b = hi & ~(pg - 1); /* só páginas inteiras da faixa */
    if (b <= a) return set_err(err, "ScImageWatch: faixa vazia");
    lo_ = a;
    hi_ = b;
    page_ = pg;
    npages_ = size_t((b - a) / pg);
    mark_.assign(npages_, 0);
    dirty_list_.assign(npages_, 0);
    ndirty_ = 0;
    armed_ = false;
    return true;
}

void ScImageWatch::arm() {
    for (size_t i = 0; i < ndirty_; ++i) mark_[dirty_list_[i]] = 0;
    ndirty_ = 0;
    if (::mprotect(reinterpret_cast<void *>(lo_), hi_ - lo_, PROT_READ) != 0) {
        std::fprintf(stderr, "sc_diff_fn: mprotect(PROT_READ) de __DATA falhou\n");
        std::abort();
    }
    armed_ = true;
}

void ScImageWatch::disarm() {
    armed_ = false;
    if (::mprotect(reinterpret_cast<void *>(lo_), hi_ - lo_, PROT_READ | PROT_WRITE) != 0) {
        std::fprintf(stderr, "sc_diff_fn: mprotect(PROT_READ|PROT_WRITE) de __DATA falhou\n");
        std::abort();
    }
}

bool ScImageWatch::on_fault(uint64_t addr) {
    if (!armed_ || addr < lo_ || addr >= hi_) return false;
    const size_t p = size_t((addr - lo_) / page_);
    if (!mark_[p]) {
        mark_[p] = 1;
        const size_t k = ndirty_;
        dirty_list_[k] = uint32_t(p);
        ndirty_ = k + 1;
    }
    ::mprotect(reinterpret_cast<void *>(page_addr(uint32_t(p))), page_, PROT_READ | PROT_WRITE);
    return true;
}

const char *sc_alloc_kind_name(ScAllocKind k) {
    switch (k) {
    case ScAllocKind::Malloc: return "malloc";
    case ScAllocKind::Calloc: return "calloc";
    case ScAllocKind::Realloc: return "realloc";
    case ScAllocKind::Free: return "free";
    case ScAllocKind::BadFree: return "free(inválido)";
    }
    return "?";
}

const char *sc_xmm_policy_name(ScXmmPolicy p) {
    switch (p) {
    case ScXmmPolicy::Unspecified: return "não declarada";
    case ScXmmPolicy::Scratch: return "Scratch";
    case ScXmmPolicy::Masked: return "Masked";
    case ScXmmPolicy::Strict: return "Strict";
    }
    return "?";
}

/* ================================================================================================
 * ScDiffArena
 * ================================================================================================ */

std::unique_ptr<ScDiffArena> ScDiffArena::create(uint64_t hint, uint64_t size, std::string *err) {
    if (size == 0 || (size & 0x3FFF) || (hint & 0x3FFF)) {
        set_err(err, "ScDiffArena: hint/tamanho precisam ser múltiplos de 16 KB");
        return nullptr;
    }
    void *p = ::mmap(reinterpret_cast<void *>(hint), size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (p == MAP_FAILED) {
        set_err(err, fmt("ScDiffArena: mmap de %" PRIu64 " B falhou", size));
        return nullptr;
    }
    if (hint && reinterpret_cast<uint64_t>(p) != hint) {
        ::munmap(p, size);
        set_err(err, fmt("ScDiffArena: SO não honrou o hint 0x%" PRIx64 " (D9)", hint));
        return nullptr;
    }
    std::unique_ptr<ScDiffArena> a(new ScDiffArena());
    a->base_ = reinterpret_cast<uint64_t>(p);
    a->size_ = size;
    a->blocks_.reserve(256);
    return a;
}

ScDiffArena::~ScDiffArena() {
    if (base_) ::munmap(reinterpret_cast<void *>(base_), size_);
}

void ScDiffArena::reset(uint8_t fill) {
    const uint64_t hw = std::min(size_, std::max(high_water_, bump_ + kRedZone));
    std::memset(host(base_), fill, hw);
    blocks_.clear();
    bump_ = 0;
    high_water_ = 0;
    fill_ = fill;
}

uint64_t ScDiffArena::alloc(uint64_t size, uint64_t align, const ScTypeDesc *type, bool guest, uint64_t misalign) {
    if (align == 0 || (align & (align - 1))) align = 16;
    const uint64_t start = (bump_ + kRedZone + align - 1) & ~(align - 1);
    const uint64_t p = start + misalign;
    if (p < start || size > size_ || p + size + kRedZone > size_) return 0;
    std::memset(host(base_ + bump_), kRedZoneByte, p - bump_);        /* red zone (e folga) antes */
    std::memset(host(base_ + p + size), kRedZoneByte, kRedZone);      /* red zone depois */
    bump_ = p + size;
    high_water_ = std::max(high_water_, bump_ + kRedZone);
    ScArenaBlock b;
    b.addr = base_ + p;
    b.size = size;
    b.type = type;
    b.guest = guest;
    blocks_.push_back(b);
    return b.addr;
}

int64_t ScDiffArena::block_at(uint64_t addr) const {
    uint64_t off = 0;
    const int64_t i = find_block(addr, &off);
    return (i >= 0 && off == 0 && !blocks_[size_t(i)].freed) ? i : -1;
}

bool ScDiffArena::free_block(uint64_t addr) {
    const int64_t i = block_at(addr);
    if (i < 0) return false;
    blocks_[size_t(i)].freed = true;
    return true;
}

int64_t ScDiffArena::find_block(uint64_t addr, uint64_t *offset) const {
    if (blocks_.empty() || addr < blocks_.front().addr) return -1;
    /* blocos em ordem crescente de endereço (bump) */
    size_t lo = 0, hi = blocks_.size();
    while (hi - lo > 1) {
        const size_t mid = (lo + hi) / 2;
        if (blocks_[mid].addr <= addr) lo = mid;
        else hi = mid;
    }
    const ScArenaBlock &b = blocks_[lo];
    if (addr - b.addr > b.size) return -1; /* inclui um-além-do-fim; red zone separa do próximo */
    if (offset) *offset = addr - b.addr;
    return int64_t(lo);
}

std::string ScDiffArena::check_red_zones() const {
    uint64_t prev_end = base_;
    for (size_t i = 0; i < blocks_.size(); ++i) {
        const ScArenaBlock &b = blocks_[i];
        for (uint64_t a = prev_end; a < b.addr; ++a) {
            if (*host(a) == kRedZoneByte) continue;
            if (i > 0 && a - prev_end < kRedZone) { /* logo depois do bloco anterior: estouro para cima */
                const ScArenaBlock &p = blocks_[i - 1];
                return fmt("red zone depois do bloco #%zu (%s) corrompida em +0x%" PRIx64 ": 0x%02x", i - 1,
                           p.type && p.type->name ? p.type->name : "?", a - p.addr, *host(a));
            }
            return fmt("red zone antes do bloco #%zu (%s) corrompida em -0x%" PRIx64 ": 0x%02x", i,
                       b.type && b.type->name ? b.type->name : "?", b.addr - a, *host(a));
        }
        prev_end = b.addr + b.size;
    }
    if (!blocks_.empty()) {
        const ScArenaBlock &b = blocks_.back();
        for (uint64_t k = 0; k < kRedZone; ++k)
            if (*host(prev_end + k) != kRedZoneByte)
                return fmt("red zone depois do bloco #%zu (%s) corrompida em +0x%" PRIx64 ": 0x%02x", blocks_.size() - 1,
                           b.type && b.type->name ? b.type->name : "?", b.size + k, *host(prev_end + k));
    }
    return {};
}

ScDiffArena::Snapshot ScDiffArena::snapshot() const {
    Snapshot s;
    const uint64_t n = std::min(size_, used());
    s.bytes.assign(host(base_), host(base_) + n);
    s.blocks = blocks_;
    s.bump = bump_;
    return s;
}

void ScDiffArena::restore(const Snapshot &s) {
    const uint64_t cur = std::min(size_, std::max(high_water_, used()));
    if (cur > s.bytes.size()) std::memset(host(base_ + s.bytes.size()), fill_, cur - s.bytes.size());
    std::memcpy(host(base_), s.bytes.data(), s.bytes.size());
    blocks_ = s.blocks;
    bump_ = s.bump;
    high_water_ = std::max<uint64_t>(high_water_, s.bytes.size());
}

/* ================================================================================================
 * Classificação de ponteiros
 * ================================================================================================ */

const char *sc_ptr_class_name(ScPtrClass c) {
    switch (c) {
    case ScPtrClass::Null: return "null";
    case ScPtrClass::Image: return "imagem";
    case ScPtrClass::Stack: return "pilha";
    case ScPtrClass::Arena: return "arena";
    case ScPtrClass::ArenaRaw: return "arena-crua";
    case ScPtrClass::Other: return "outro";
    }
    return "?";
}

ScPtrInfo sc_diff_classify(const ScGraphSpace &s, uint64_t v) {
    ScPtrInfo r;
    if (v == 0) return r;
    if (v >= s.image_lo && v < s.image_hi) {
        r.cls = ScPtrClass::Image;
        r.off = v - s.image_base;
        return r;
    }
    if (v >= s.stack_lo && v < s.stack_hi) {
        r.cls = ScPtrClass::Stack;
        r.off = v - s.stack_lo;
        return r;
    }
    if (s.arena && s.arena->contains(v)) {
        uint64_t off = 0;
        const int64_t b = s.arena->find_block(v, &off);
        if (b >= 0) {
            r.cls = ScPtrClass::Arena;
            r.off = off;
            r.block = b;
        } else {
            r.cls = ScPtrClass::ArenaRaw;
            r.off = v - s.arena->base();
        }
        return r;
    }
    r.cls = ScPtrClass::Other;
    r.off = v;
    return r;
}

std::string sc_diff_describe(const ScGraphSpace &s, uint64_t v) {
    const ScPtrInfo i = sc_diff_classify(s, v);
    switch (i.cls) {
    case ScPtrClass::Null: return "null";
    case ScPtrClass::Image: return fmt("imagem+0x%" PRIx64, i.off);
    case ScPtrClass::Stack: return fmt("pilha+0x%" PRIx64, i.off);
    case ScPtrClass::Arena: {
        const ScArenaBlock &b = s.arena->block(size_t(i.block));
        return fmt("arena blk#%" PRId64 "%s%s+0x%" PRIx64, i.block, b.type && b.type->name ? ":" : "",
                   b.type && b.type->name ? b.type->name : "", i.off);
    }
    case ScPtrClass::ArenaRaw: return fmt("arena-crua+0x%" PRIx64, i.off);
    case ScPtrClass::Other: return fmt("0x%" PRIx64, v);
    }
    return "?";
}

/* ================================================================================================
 * Grafo de objetos
 * ================================================================================================ */

void ScObjectGraph::add_value(std::string name, uint64_t v, uint64_t mask) {
    ScGraphRoot r;
    r.name = std::move(name);
    r.kind = ScGraphRoot::kValue;
    r.value = v;
    r.mask = mask;
    roots.push_back(std::move(r));
}

void ScObjectGraph::add_region(std::string name, const ScRegionDesc &d, const uint8_t *data) {
    ScGraphRoot r;
    r.name = std::move(name);
    r.kind = ScGraphRoot::kRegion;
    r.region = d;
    r.data = data;
    roots.push_back(std::move(r));
}

struct ScGraphMatcher::Impl {
    struct Node {
        uint64_t a = 0, b = 0;           /* início do nó em cada lado */
        uint64_t size_a = 0, size_b = 0;
        const uint32_t *ptrs_a = nullptr, *ptrs_b = nullptr;
        uint32_t nptr_a = 0, nptr_b = 0;
        bool cons_a = true, cons_b = true;
        bool freed_a = false, freed_b = false;
        const char *name = nullptr;
        const uint8_t *da = nullptr, *db = nullptr;
        int64_t entry = 0;   /* offset de entrada (ponteiro interior): offsets impressos relativos a ele */
        int32_t parent = -1; /* nó pai (−1 = raiz) */
        int64_t slot = 0;    /* offset do ponteiro no pai (relativo à entrada do pai) */
        std::string root;    /* nome da raiz (parent == −1) */
    };

    const ScGraphSpace &sa, &sb;
    ScGraphDiff *out;
    ScGraphDiffOptions opt;
    std::vector<Node> nodes;
    size_t head = 0;
    std::vector<int64_t> ab, ba;       /* bijeção de blocos: ab[blk_a] = blk_b */
    std::vector<int32_t> node_a, node_b; /* nó criado para o bloco (para o diagnóstico de aliasing) */
    std::vector<uint8_t> mark;
    bool overflow = false;

    Impl(const ScGraphSpace &a, const ScGraphSpace &b, ScGraphDiff *o, const ScGraphDiffOptions &op)
        : sa(a), sb(b), out(o), opt(op) {
        const size_t na = a.arena ? a.arena->block_count() : 0, nb = b.arena ? b.arena->block_count() : 0;
        ab.assign(na, -1);
        node_a.assign(na, -1);
        ba.assign(nb, -1);
        node_b.assign(nb, -1);
    }

    void fail(const std::string &m) {
        out->equal = false;
        ++out->mismatches;
        if (out->diags.size() < opt.max_diags) out->diags.push_back(m);
    }

    std::string path(int32_t n) const {
        if (n < 0) return "?";
        const Node &x = nodes[size_t(n)];
        if (x.parent < 0) return x.root;
        std::string p = path(x.parent) + "(" + hex_off(x.slot) + ")->";
        if (x.name) p += x.name;
        return p;
    }
    std::string at(int32_t n, int64_t off) const { return path(n) + hex_off(off - nodes[size_t(n)].entry); }

    void push_block_node(int64_t blk_a, int64_t blk_b, int64_t entry, int32_t parent, int64_t slot, const std::string &root) {
        if (nodes.size() >= opt.max_nodes) {
            if (!overflow) fail(fmt("grafo com mais de %" PRIu64 " nós: comparação interrompida", opt.max_nodes));
            overflow = true;
            return;
        }
        const ScArenaBlock &A = sa.arena->block(size_t(blk_a));
        const ScArenaBlock &B = sb.arena->block(size_t(blk_b));
        Node n;
        n.a = A.addr;
        n.b = B.addr;
        n.size_a = A.size;
        n.size_b = B.size;
        if (A.type) {
            n.ptrs_a = A.type->ptr_offsets;
            n.nptr_a = A.type->ptr_count;
            n.cons_a = A.type->conservative;
            n.name = A.type->name;
        }
        if (B.type) {
            n.ptrs_b = B.type->ptr_offsets;
            n.nptr_b = B.type->ptr_count;
            n.cons_b = B.type->conservative;
        }
        n.freed_a = A.freed;
        n.freed_b = B.freed;
        n.da = reinterpret_cast<const uint8_t *>(A.addr);
        n.db = reinterpret_cast<const uint8_t *>(B.addr);
        n.entry = entry;
        n.parent = parent;
        n.slot = slot;
        n.root = root;
        node_a[size_t(blk_a)] = static_cast<int32_t>(nodes.size());
        node_b[size_t(blk_b)] = static_cast<int32_t>(nodes.size());
        nodes.push_back(std::move(n));
    }

    /* Compara (va, vb). `parent`/`slot` localizam o ponteiro no grafo; com parent < 0, `where`
     * descreve o contexto (raiz, argumento de chamada). */
    bool cmp(uint64_t va, uint64_t vb, uint64_t mask, int32_t parent, int64_t slot, const std::string *where) {
        ++out->pointers;
        va &= mask;
        vb &= mask;
        const ScPtrInfo ia = sc_diff_classify(sa, va), ib = sc_diff_classify(sb, vb);
        auto loc = [&]() -> std::string {
            if (where) return *where;
            return at(parent, slot + nodes[size_t(parent)].entry);
        };
        const bool pa = sc_ptr_class_is_pointer(ia.cls), pb = sc_ptr_class_is_pointer(ib.cls);
        if (!pa && !pb) {
            if (va != vb) {
                fail(loc() + fmt(": value mismatch 0x%" PRIx64 " vs 0x%" PRIx64, va, vb));
                return false;
            }
            return true;
        }
        if (ia.cls != ib.cls) {
            fail(loc() + ": pointer class mismatch " + sc_diff_describe(sa, va) + " vs " + sc_diff_describe(sb, vb));
            return false;
        }
        switch (ia.cls) {
        case ScPtrClass::Image:
        case ScPtrClass::Stack:
        case ScPtrClass::ArenaRaw:
            if (ia.off != ib.off) {
                fail(loc() + fmt(": %s offset mismatch ", sc_ptr_class_name(ia.cls)) + sc_diff_describe(sa, va) + " vs " +
                     sc_diff_describe(sb, vb));
                return false;
            }
            return true;
        case ScPtrClass::Arena: {
            if (ia.off != ib.off) {
                fail(loc() + ": interior offset mismatch " + sc_diff_describe(sa, va) + " vs " + sc_diff_describe(sb, vb));
                return false;
            }
            const int64_t ma = ab[size_t(ia.block)], mb = ba[size_t(ib.block)];
            if (ma < 0 && mb < 0) {
                ab[size_t(ia.block)] = ib.block;
                ba[size_t(ib.block)] = ia.block;
                push_block_node(ia.block, ib.block, int64_t(ia.off), parent, slot, where ? *where : std::string());
                return true;
            }
            if (ma == ib.block) return true; /* ciclo / alias consistente */
            std::string m = loc() + ": aliasing mismatch (A: ";
            m += ma >= 0 ? "mesmo nó que " + path(node_a[size_t(ia.block)]) : std::string("nó novo");
            m += "; B: ";
            m += mb >= 0 ? "mesmo nó que " + path(node_b[size_t(ib.block)]) : std::string("nó distinto");
            m += ")";
            fail(m);
            return false;
        }
        default: return true;
        }
    }

    static uint64_t rd64(const uint8_t *p) {
        uint64_t v;
        std::memcpy(&v, p, 8);
        return v;
    }

    void visit(int32_t ni) {
        ++out->nodes;
        const Node n = nodes[size_t(ni)]; /* cópia: nodes pode realocar */
        if (n.size_a != n.size_b) {
            fail(path(ni) + fmt(": size mismatch 0x%" PRIx64 " vs 0x%" PRIx64, n.size_a, n.size_b));
            return;
        }
        if (n.freed_a != n.freed_b) {
            fail(path(ni) + fmt(": freed mismatch (A %s, B %s)", n.freed_a ? "liberado" : "vivo", n.freed_b ? "liberado" : "vivo"));
            return;
        }
        if (n.freed_a) return; /* conteúdo de bloco liberado é indefinido */
        if (n.nptr_a != n.nptr_b || n.cons_a != n.cons_b ||
            (n.nptr_a && std::memcmp(n.ptrs_a, n.ptrs_b, n.nptr_a * sizeof(uint32_t)) != 0)) {
            fail(path(ni) + ": type mismatch (descritores de ponteiro diferentes)");
            return;
        }
        const uint64_t size = n.size_a;
        mark.assign(size, 0);
        for (uint32_t k = 0; k < n.nptr_a; ++k) {
            const uint64_t o = n.ptrs_a[k];
            if (o + 8 > size) continue;
            std::memset(mark.data() + o, 1, 8);
            cmp(rd64(n.da + o), rd64(n.db + o), ~0ull, ni, int64_t(o) - n.entry, nullptr);
        }
        if (n.cons_a) {
            for (uint64_t o = 0; o + 8 <= size; o += 8) {
                bool taken = false;
                for (uint64_t k = 0; k < 8; ++k) taken |= mark[o + k] != 0;
                if (taken) continue;
                const uint64_t va = rd64(n.da + o), vb = rd64(n.db + o);
                if (!sc_ptr_class_is_pointer(sc_diff_classify(sa, va).cls) && !sc_ptr_class_is_pointer(sc_diff_classify(sb, vb).cls))
                    continue;
                std::memset(mark.data() + o, 1, 8);
                cmp(va, vb, ~0ull, ni, int64_t(o) - n.entry, nullptr);
            }
        }
        uint64_t first = size, count = 0;
        for (uint64_t i = 0; i < size; ++i) {
            if (mark[i] || n.da[i] == n.db[i]) continue;
            if (first == size) first = i;
            ++count;
        }
        if (count) {
            std::string m = at(ni, int64_t(first)) + fmt(": byte mismatch 0x%02x vs 0x%02x", n.da[first], n.db[first]);
            if (count > 1) m += fmt(" (%" PRIu64 " bytes diferentes no nó)", count);
            fail(m);
        }
    }

    void run() {
        while (head < nodes.size()) visit(static_cast<int32_t>(head++));
    }
};

ScGraphMatcher::ScGraphMatcher(const ScGraphSpace &a, const ScGraphSpace &b, ScGraphDiff *out, const ScGraphDiffOptions &opt)
    : impl_(std::make_unique<Impl>(a, b, out, opt)) {}
ScGraphMatcher::~ScGraphMatcher() = default;

void ScGraphMatcher::add_root_pair(const ScGraphRoot &ra, const ScGraphRoot &rb) {
    Impl &m = *impl_;
    if (ra.kind != rb.kind || ra.name != rb.name) {
        m.fail("raiz " + ra.name + ": raízes não pareiam (A '" + ra.name + "' vs B '" + rb.name + "')");
        return;
    }
    if (ra.kind == ScGraphRoot::kValue) {
        m.cmp(ra.value, rb.value, ra.mask & rb.mask, -1, 0, &ra.name);
        return;
    }
    /* região declarada: nó próprio (sem identidade de bloco) */
    if (ra.region.size != rb.region.size) {
        m.fail(ra.name + fmt(": size mismatch 0x%" PRIx64 " vs 0x%" PRIx64, ra.region.size, rb.region.size));
        return;
    }
    Impl::Node n;
    n.a = ra.region.addr;
    n.b = rb.region.addr;
    n.size_a = ra.region.size;
    n.size_b = rb.region.size;
    n.ptrs_a = ra.region.ptr_offsets;
    n.nptr_a = ra.region.ptr_count;
    n.cons_a = ra.region.conservative;
    n.ptrs_b = rb.region.ptr_offsets;
    n.nptr_b = rb.region.ptr_count;
    n.cons_b = rb.region.conservative;
    n.name = nullptr;
    n.da = ra.data ? ra.data : reinterpret_cast<const uint8_t *>(ra.region.addr);
    n.db = rb.data ? rb.data : reinterpret_cast<const uint8_t *>(rb.region.addr);
    n.root = ra.name;
    m.nodes.push_back(std::move(n));
}

bool ScGraphMatcher::match_value(uint64_t va, uint64_t vb, const std::string &where, uint64_t mask) {
    return impl_->cmp(va, vb, mask, -1, 0, &where);
}

void ScGraphMatcher::run() { impl_->run(); }

bool sc_diff_compare_graphs(const ScObjectGraph &a, const ScObjectGraph &b, ScGraphDiff *out, const ScGraphDiffOptions &opt) {
    ScGraphDiff local;
    ScGraphDiff *d = out ? out : &local;
    ScGraphMatcher m(a.space, b.space, d, opt);
    if (a.roots.size() != b.roots.size()) {
        d->equal = false;
        ++d->mismatches;
        d->diags.push_back(fmt("nº de raízes diferente: %zu vs %zu", a.roots.size(), b.roots.size()));
    }
    const size_t n = std::min(a.roots.size(), b.roots.size());
    for (size_t i = 0; i < n; ++i) m.add_root_pair(a.roots[i], b.roots[i]);
    m.run();
    return d->equal;
}

/* ================================================================================================
 * Spies
 * ================================================================================================ */

namespace {
template <uint32_t K> void spy_trampoline(CpuCtx *ctx) {
    if (!g_rec) sc_dispatch_fail(ctx, ctx ? ctx->rip : 0, "spy do sc_diff_fn sem ScCallRecorder");
    g_rec->on_call(K, ctx);
}
template <uint32_t... K> constexpr std::array<ScFn, sizeof...(K)> make_trampolines(std::integer_sequence<uint32_t, K...>) {
    return {&spy_trampoline<K>...};
}
constexpr auto kTrampolines = make_trampolines(std::make_integer_sequence<uint32_t, ScCallRecorder::kMaxSpies>{});
} // namespace

int64_t ScCallRecorder::find_spy(const std::string &name) const {
    for (size_t i = 0; i < spies_.size(); ++i)
        if (spies_[i].name == name) return int64_t(i);
    return -1;
}

uint64_t ScCallRecorder::add_spy(const ScSpyDesc &d, std::string *err) {
    if (d.name.empty()) return set_err(err, "add_spy: nome vazio"), 0;
    if (const int64_t i = find_spy(d.name); i >= 0) {
        spies_[size_t(i)] = d;
        return addrs_[size_t(i)];
    }
    if (spies_.size() >= kMaxSpies) return set_err(err, fmt("add_spy: limite de %u spies", kMaxSpies)), 0;
    const std::string sym = "sc_diff_spy:" + d.name;
    const uint64_t addr = env_.loader().alloc_dlsym_slot(sym.c_str());
    if (!addr) return set_err(err, "add_spy: slots de dlsym esgotados"), 0;
    const int32_t idx = env_.loader().resolve_dlsym_slot(addr);
    std::string e;
    if (idx < 0 || !env_.runtime().register_dlsym_slot(uint32_t(idx), kTrampolines[spies_.size()], &e))
        return set_err(err, "add_spy: " + e), 0;
    spies_.push_back(d);
    addrs_.push_back(addr);
    return addr;
}

void ScCallRecorder::clear() {
    log_[0].clear();
    log_[1].clear();
    seq_[0].clear();
    seq_[1].clear();
    side_ = -1;
}

void ScCallRecorder::begin(int side) {
    side_ = side & 1;
    log_[side_].clear();
    seq_[side_].assign(spies_.size(), 0);
}

void ScCallRecorder::end() { side_ = -1; }

void ScCallRecorder::on_call(uint32_t id, CpuCtx *ctx) {
    const ScSpyDesc &d = spies_[id];
    ScSpyCall c;
    c.spy = id;
    c.target_offset = addrs_[id] - env_.image_base();
    for (unsigned i = 0; i < 6; ++i) c.gpr[i] = gpr_arg(*ctx, i);
    for (unsigned i = 0; i < 4; ++i) c.xmm[i] = ctx->xmm[i];
    if (side_ >= 0) {
        if (seq_[side_].size() < spies_.size()) seq_[side_].resize(spies_.size(), 0);
        c.seq = seq_[side_][id]++;
        const ScGraphSpace sp = env_.space(side_);
        for (unsigned i = 0; i < 6; ++i) {
            if (!d.deref_bytes[i]) continue;
            const uint64_t p = c.gpr[i] & d.gpr_mask[i];
            const ScPtrInfo pi = sc_diff_classify(sp, p);
            /* só lê memória que sabemos mapeada (arena/imagem/pilha) */
            bool ok = false;
            if (pi.cls == ScPtrClass::Arena || pi.cls == ScPtrClass::ArenaRaw) ok = p + d.deref_bytes[i] <= sp.arena->end();
            else if (pi.cls == ScPtrClass::Image) ok = p + d.deref_bytes[i] <= sp.image_hi;
            else if (pi.cls == ScPtrClass::Stack) ok = p + d.deref_bytes[i] <= sp.stack_hi;
            if (!ok) continue;
            c.deref_addr[i] = p;
            const auto *src = reinterpret_cast<const uint8_t *>(p);
            c.deref[i].assign(src, src + d.deref_bytes[i]);
        }
    }
    c.ret = d.ret ? d.ret(c) : d.ret_const;
    if (d.clobber_volatiles) {
        const uint64_t poison = 0x5C1BBE5C00000000ull | (uint64_t(id) << 16);
        ctx->rcx = poison | 1;
        ctx->rdx = poison | 2;
        ctx->rsi = poison | 3;
        ctx->rdi = poison | 4;
        ctx->r8 = poison | 5;
        ctx->r9 = poison | 6;
        ctx->r10 = poison | 7;
        ctx->r11 = poison | 8;
    }
    ctx->rax = c.ret;
    ctx->rsp += 8; /* emula o `ret` */
    if (side_ >= 0) log_[side_].push_back(std::move(c));
}

bool sc_diff_compare_calls(const ScCallRecorder &rec, ScGraphMatcher &m, ScGraphDiff *out, const ScGraphSpace &sa,
                           const ScGraphSpace &sb) {
    const std::vector<ScSpyCall> &ca = rec.calls(0), &cb = rec.calls(1);
    const uint64_t before = out->mismatches;
    auto fail = [&](const std::string &s) {
        out->equal = false;
        ++out->mismatches;
        if (out->diags.size() < 8) out->diags.push_back(s);
    };
    const size_t n = std::min(ca.size(), cb.size());
    for (size_t k = 0; k < n; ++k) {
        const ScSpyCall &a = ca[k], &b = cb[k];
        if (a.spy != b.spy) {
            fail(fmt("call#%zu: alvo A=%s B=%s", k, rec.spy(a.spy).name.c_str(), rec.spy(b.spy).name.c_str()));
            continue;
        }
        const ScSpyDesc &d = rec.spy(a.spy);
        const std::string where = fmt("call#%zu %s", k, d.name.c_str());
        if (a.target_offset != b.target_offset) fail(where + ": target_offset diferente");
        for (unsigned i = 0; i < d.gpr_args && i < 6; ++i) m.match_value(a.gpr[i], b.gpr[i], where + " " + kArgName[i], d.gpr_mask[i]);
        for (unsigned i = 0; i < d.xmm_args && i < 4; ++i) {
            const uint32_t nb = std::min<uint32_t>(16, d.xmm_bytes);
            if (std::memcmp(a.xmm[i].u8, b.xmm[i].u8, nb) != 0)
                fail(where + fmt(" xmm%u: mismatch %016" PRIx64 ":%016" PRIx64 " vs %016" PRIx64 ":%016" PRIx64, i, a.xmm[i].u64[1],
                                 a.xmm[i].u64[0], b.xmm[i].u64[1], b.xmm[i].u64[0]));
        }
        for (unsigned i = 0; i < 6; ++i) {
            if (!d.deref_bytes[i]) continue;
            const std::vector<uint8_t> &x = a.deref[i], &y = b.deref[i];
            if (x.size() != y.size()) {
                fail(where + fmt(" *%s: bytes apontados indisponíveis em um dos lados", kArgName[i]));
                continue;
            }
            const size_t sz = x.size();
            std::vector<uint8_t> mk(sz, 0);
            for (size_t o = 0; o + 8 <= sz; o += 8) {
                uint64_t va, vb;
                std::memcpy(&va, x.data() + o, 8);
                std::memcpy(&vb, y.data() + o, 8);
                if (!sc_ptr_class_is_pointer(sc_diff_classify(sa, va).cls) && !sc_ptr_class_is_pointer(sc_diff_classify(sb, vb).cls))
                    continue;
                std::memset(mk.data() + o, 1, 8);
                m.match_value(va, vb, where + fmt(" *%s+0x%zx", kArgName[i], o));
            }
            for (size_t o = 0; o < sz; ++o)
                if (!mk[o] && x[o] != y[o]) {
                    fail(where + fmt(" *%s+0x%zx: byte mismatch 0x%02x vs 0x%02x", kArgName[i], o, x[o], y[o]));
                    break;
                }
        }
        if (a.ret != b.ret) fail(where + fmt(": spy devolveu 0x%" PRIx64 " vs 0x%" PRIx64, a.ret, b.ret));
    }
    if (ca.size() != cb.size()) {
        const auto &longer = ca.size() > cb.size() ? ca : cb;
        fail(fmt("calls: A fez %zu chamadas, B fez %zu (primeira sobrando: call#%zu %s em %s)", ca.size(), cb.size(), n,
                 rec.spy(longer[n].spy).name.c_str(), ca.size() > cb.size() ? "A" : "B"));
    }
    m.run();
    return out->mismatches == before;
}

/* ================================================================================================
 * ScDiffEnv e imports controlados (D9 por lado)
 * ================================================================================================ */

namespace {

ScFn g_orig_malloc, g_orig_calloc, g_orig_realloc, g_orig_free, g_orig_rand, g_orig_srand, g_orig_mach_time, g_orig_time,
    g_orig_gettimeofday, g_orig_clock_gettime;

ScDiffArena *active_arena() {
    return (g_env && g_env->active_side() >= 0) ? &g_env->arena(g_env->active_side()) : nullptr;
}
ScDiffEnv::SideState &active_state() { return g_env->side_state(g_env->active_side()); }
void ret_shim(CpuCtx *c, uint64_t rax) {
    c->rax = rax;
    c->rsp += 8;
}
uint64_t guest_alloc(ScDiffArena &a, uint64_t n, uint8_t fill, ScAllocKind kind = ScAllocKind::Malloc, int64_t old_block = -1) {
    const uint64_t p = a.alloc(n, 16, nullptr, true);
    ScDiffEnv::SideState &st = active_state();
    ScAllocEvent ev;
    ev.kind = kind;
    ev.size = n;
    ev.old_block = old_block;
    if (!p) {
        ++st.alloc_failures;
        st.allocs.push_back(ev);
        return 0;
    }
    ++st.mallocs;
    ev.block = int64_t(a.block_count()) - 1;
    st.allocs.push_back(ev);
    std::memset(reinterpret_cast<void *>(p), fill, n);
    return p;
}

void d_malloc(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    if (!a) return g_orig_malloc(c);
    ret_shim(c, guest_alloc(*a, c->rdi, ScDiffArena::kGuestMallocByte));
}
void d_calloc(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    if (!a) return g_orig_calloc(c);
    uint64_t n = 0;
    if (__builtin_mul_overflow(c->rdi, c->rsi, &n)) return ret_shim(c, 0);
    ret_shim(c, guest_alloc(*a, n, 0, ScAllocKind::Calloc));
}
void d_free(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    const uint64_t p = c->rdi;
    if (!a || (p && !a->contains(p))) return g_orig_free(c);
    if (p) {
        const int64_t bi = a->block_at(p);
        ScAllocEvent ev;
        ev.block = bi;
        if (bi >= 0) ev.size = a->block(size_t(bi)).size;
        if (a->free_block(p)) {
            ++active_state().frees;
            ev.kind = ScAllocKind::Free;
        } else {
            ++active_state().alloc_failures; /* free inválido/duplo: conta como violação de heap */
            ev.kind = ScAllocKind::BadFree;
        }
        active_state().allocs.push_back(ev);
    }
    ret_shim(c, 0);
}
void d_realloc(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    const uint64_t p = c->rdi, n = c->rsi;
    if (!a || (p && !a->contains(p))) return g_orig_realloc(c);
    if (!p) return ret_shim(c, guest_alloc(*a, n, ScDiffArena::kGuestMallocByte, ScAllocKind::Realloc));
    const int64_t bi = a->block_at(p);
    if (bi < 0) {
        ++active_state().alloc_failures;
        ScAllocEvent ev;
        ev.kind = ScAllocKind::BadFree;
        ev.size = n;
        active_state().allocs.push_back(ev);
        return ret_shim(c, 0);
    }
    const uint64_t old = a->block(size_t(bi)).size;
    const uint64_t q = guest_alloc(*a, n, ScDiffArena::kGuestMallocByte, ScAllocKind::Realloc, bi);
    if (q) {
        std::memcpy(reinterpret_cast<void *>(q), reinterpret_cast<const void *>(p), std::min(old, n));
        a->free_block(p);
    }
    ret_shim(c, q);
}
uint64_t side_rng() {
    uint64_t &s = active_state().rng;
    return splitmix64(s);
}
uint64_t side_clock() {
    ScDiffEnv::SideState &st = active_state();
    st.clock_ns += g_env->options().clock_step_ns;
    return st.clock_ns;
}
void d_rand(CpuCtx *c) {
    if (!active_arena()) return g_orig_rand(c);
    ret_shim(c, side_rng() & 0x7FFFFFFFull);
}
void d_srand(CpuCtx *c) {
    if (!active_arena()) return g_orig_srand(c);
    active_state().rng = uint32_t(c->rdi);
    ret_shim(c, c->rax);
}
void d_mach_absolute_time(CpuCtx *c) {
    if (!active_arena()) return g_orig_mach_time(c);
    ret_shim(c, side_clock());
}
void d_time(CpuCtx *c) {
    if (!active_arena()) return g_orig_time(c);
    const uint64_t sec = (g_env->options().initial_clock_ns + side_clock()) / 1000000000ull;
    if (c->rdi) std::memcpy(reinterpret_cast<void *>(c->rdi), &sec, 8);
    ret_shim(c, sec);
}
void d_gettimeofday(CpuCtx *c) {
    if (!active_arena()) return g_orig_gettimeofday(c);
    const uint64_t ns = g_env->options().initial_clock_ns + side_clock();
    if (c->rdi) { /* struct timeval x86_64 Darwin: tv_sec (8 B), tv_usec (int32) */
        const uint64_t sec = ns / 1000000000ull;
        const uint32_t usec = uint32_t((ns / 1000ull) % 1000000ull);
        std::memcpy(reinterpret_cast<void *>(c->rdi), &sec, 8);
        std::memcpy(reinterpret_cast<void *>(c->rdi + 8), &usec, 4);
    }
    ret_shim(c, 0);
}
void d_clock_gettime(CpuCtx *c) {
    if (!active_arena()) return g_orig_clock_gettime(c);
    const uint64_t t = side_clock();
    const uint64_t ns = uint32_t(c->rdi) == 0 ? g_env->options().initial_clock_ns + t : t; /* CLOCK_REALTIME = 0 */
    if (c->rsi) {
        const uint64_t sec = ns / 1000000000ull, nsec = ns % 1000000000ull;
        std::memcpy(reinterpret_cast<void *>(c->rsi), &sec, 8);
        std::memcpy(reinterpret_cast<void *>(c->rsi + 8), &nsec, 8);
    }
    ret_shim(c, 0);
}

void not_lifted(CpuCtx *ctx) { sc_dispatch_fail(ctx, ctx ? ctx->rip : 0, "função fora das levantadas do sc_diff_fn"); }

} // namespace

ScDiffEnv *ScDiffEnv::current() { return g_env; }

std::unique_ptr<ScDiffEnv> ScDiffEnv::create(const ScDiffEnvOptions &o, std::string *err) {
    if (g_env) {
        set_err(err, "ScDiffEnv: já existe um ambiente neste processo");
        return nullptr;
    }
    std::unique_ptr<ScDiffEnv> e(new ScDiffEnv());
    e->opt_ = o;
    ScShimConfig cfg;
    cfg.deterministic = true;
    cfg.arena_hint = o.shim_arena_hint;
    cfg.arena_size = o.shim_arena_size;
    cfg.rng_seed = o.rng_seed;
    cfg.initial_clock_ns = o.initial_clock_ns;
    cfg.clock_step_ns = o.clock_step_ns;
    cfg.quiet = true;
    std::string m;
    if (!sc_shims_init(cfg, &m)) return set_err(err, "sc_shims_init: " + m), nullptr;
    e->resolver_ = sc_make_data_resolver(cfg);
    ScLoadOptions lo;
    lo.binary_path = o.binary_path;
    lo.fixups_path = o.fixups_path;
    lo.oracle_mode = false;
    lo.mmap_hint = o.image_hint;
    lo.data_resolver = e->resolver_;
    e->loader_ = ScLoader::load(lo, &m);
    if (!e->loader_) return set_err(err, "ScLoader: " + m), nullptr;
    const ScfxHeader &h = e->loader_->header();
    const uint64_t text_off = h.text_vmaddr - h.image_base;
    e->text_.assign((h.text_size + 15) / 16, nullptr);
    for (uint32_t i = 0; i < e->loader_->stats().unaligned_funcs; ++i)
        e->unaligned_.push_back({e->loader_->unaligned_offsets()[i], &not_lifted});
    for (uint32_t i = 0; i < o.lifted_count; ++i) {
        const ScLiftedFnEntry &f = o.lifted[i];
        if ((f.image_offset & 0xF) || f.image_offset < text_off || f.image_offset - text_off >= h.text_size)
            return set_err(err, fmt("função levantada fora da tabela direta: %s", f.name ? f.name : "?")), nullptr;
        e->text_[(f.image_offset - text_off) >> 4] = f.fn;
    }
    ScDispatchTables dt;
    dt.text_table = e->text_.data();
    dt.text_table_len = e->text_.size();
    dt.unaligned = e->unaligned_.data();
    dt.unaligned_count = static_cast<uint32_t>(e->unaligned_.size());
    e->rt_ = ScRuntime::create(e->loader_.get(), dt, &m);
    if (!e->rt_) return set_err(err, m), nullptr;
    if (!sc_register_all_headless_shims(*e->rt_, cfg, &m)) return set_err(err, "shims: " + m), nullptr;
    e->rt_->install();
    e->stack_ = ScVirtualStack::create(o.stack_size, o.stack_hint, &m);
    if (!e->stack_) return set_err(err, "pilha guest: " + m), nullptr;
    e->arena_a_ = ScDiffArena::create(o.arena_a, o.arena_size, &m);
    if (!e->arena_a_) return set_err(err, "arena A: " + m), nullptr;
    e->arena_b_ = ScDiffArena::create(o.arena_b, o.arena_size, &m);
    if (!e->arena_b_) return set_err(err, "arena B: " + m), nullptr;
    e->rec_ = std::make_unique<ScCallRecorder>(*e);
    if (o.route_controlled_imports) {
        struct Route {
            const char *name;
            ScFn fn;
            ScFn *orig;
        };
        const Route routes[] = {
            {"_malloc", d_malloc, &g_orig_malloc},
            {"_calloc", d_calloc, &g_orig_calloc},
            {"_realloc", d_realloc, &g_orig_realloc},
            {"_free", d_free, &g_orig_free},
            {"_rand", d_rand, &g_orig_rand},
            {"_srand", d_srand, &g_orig_srand},
            {"_mach_absolute_time", d_mach_absolute_time, &g_orig_mach_time},
            {"_time", d_time, &g_orig_time},
            {"_gettimeofday", d_gettimeofday, &g_orig_gettimeofday},
            {"_clock_gettime", d_clock_gettime, &g_orig_clock_gettime},
        };
        for (const Route &r : routes) {
            *r.orig = sc_shims_find(r.name);
            if (!*r.orig) return set_err(err, fmt("shim original de %s ausente", r.name)), nullptr;
            std::string ignore;
            e->rt_->register_import(r.name, r.fn, &ignore); /* import ausente no binário: nada a desviar */
        }
    }
    /* H1: seções graváveis da imagem (Mach-O) e vigia de escrita por página */
    {
        std::vector<std::pair<std::string, std::pair<uint64_t, uint64_t>>> secs;
        uint64_t glo = 0, ghi = 0;
        uint64_t lo, hi;
        if (read_writable_sections(o.binary_path, &secs, &glo, &ghi)) {
            for (auto &sc : secs) e->sections_.push_back({sc.first, e->loader_->guest_to_host(sc.second.first), e->loader_->guest_to_host(sc.second.second)});
            lo = e->loader_->guest_to_host(glo);
            hi = e->loader_->guest_to_host(ghi);
        } else { /* fallback: tudo depois do __TEXT até o fim da imagem */
            lo = e->loader_->text_segment_end_host();
            hi = e->loader_->image_end_host();
        }
        lo = std::max(lo, e->loader_->text_segment_end_host());
        hi = std::min(hi, e->loader_->image_end_host());
        if (o.image_write_watch) {
            if (!e->watch_.init(lo, hi, &m)) return set_err(err, m), nullptr;
            if (!install_watch_handlers(&m)) return set_err(err, m), nullptr;
            g_watch = &e->watch_;
        }
    }
    sc_shims_bind_thread(&e->bind_ctx_, e->stack_.get());
    g_env = e.get();
    g_rec = e->rec_.get();
    return e;
}

ScDiffEnv::~ScDiffEnv() {
    if (watch_.ready() && watch_.armed()) watch_.disarm();
    if (g_watch == &watch_) {
        g_watch = nullptr;
        uninstall_watch_handlers();
    }
    if (g_env == this) {
        g_env = nullptr;
        g_rec = nullptr;
    }
}

std::string ScDiffEnv::describe_image(uint64_t a) const {
    for (const ScImageSection &s : sections_)
        if (a >= s.lo && a < s.hi) return s.name + fmt("+0x%" PRIx64 " (guest 0x%" PRIx64 ")", a - s.lo, loader_->host_to_guest(a));
    return fmt("imagem+0x%" PRIx64 " (guest 0x%" PRIx64 ")", a - loader_->base_host(), loader_->host_to_guest(a));
}

uint64_t ScDiffEnv::image_base() const { return loader_->base_host(); }

ScGraphSpace ScDiffEnv::space(int side) const {
    ScGraphSpace s;
    s.image_lo = loader_->base_host();
    s.image_hi = loader_->base_host() + loader_->reservation_size();
    s.image_base = loader_->base_host();
    s.stack_lo = stack_->base();
    s.stack_hi = stack_->base() + stack_->size();
    s.arena = &arena(side);
    return s;
}

void ScDiffEnv::set_active_side(int side, uint64_t seed) {
    active_ = side < 0 ? -1 : (side & 1);
    if (active_ >= 0) {
        SideState &st = st_[active_];
        st = SideState{};
        st.rng = mix(opt_.rng_seed, seed);
        st.clock_ns = 0;
    }
}

CpuCtx ScDiffEnv::fresh_ctx(uint32_t mxcsr, uint64_t seed) const {
    CpuCtx c;
    uint64_t s = mix(seed, 0x5CC7C7ull);
    for (unsigned i = 0; i < 16; ++i) (&c.rax)[i] = splitmix64(s);
    for (ScXmm &x : c.xmm) {
        x.u64[0] = splitmix64(s);
        x.u64[1] = splitmix64(s);
    }
    c.rsp = stack_->top();
    c.rip = 0;
    c.rflags = 0x202;
    c.mxcsr = mxcsr;
    c.image_base_host = reinterpret_cast<uint8_t *>(loader_->base_host());
    return c;
}

void ScDiffEnv::call(CpuCtx &ctx, ScFn fn, uint64_t guest_addr) {
    sc_shims_bind_thread(&ctx, stack_.get());
    sc_push64(&ctx, kScGuestReturnSentinel);
    if (fn) fn(&ctx);
    else sc_dispatch(&ctx, guest_addr);
    sc_shims_bind_thread(&bind_ctx_, stack_.get());
}

/* ================================================================================================
 * PRNG / builder
 * ================================================================================================ */

ScDiffRng::ScDiffRng(uint64_t seed, uint64_t idx) {
    uint64_t s = seed ^ (idx * 0x2545F4914F6CDD1Dull) ^ 0x5CD1FFull;
    for (uint64_t &x : s_) x = splitmix64(s);
}

uint64_t ScDiffRng::u64() {
    const uint64_t r = std::rotl(s_[1] * 5, 7) * 9;
    const uint64_t t = s_[1] << 17;
    s_[2] ^= s_[0];
    s_[3] ^= s_[1];
    s_[1] ^= s_[2];
    s_[0] ^= s_[3];
    s_[2] ^= t;
    s_[3] = std::rotl(s_[3], 45);
    return r;
}

uint64_t ScDiffBuilder::alloc(uint64_t size, uint64_t align, const ScTypeDesc *type, uint64_t misalign) {
    const uint64_t p = arena().alloc(size, align, type, false, misalign);
    if (!p) {
        std::fprintf(stderr, "sc_diff_fn: arena do lado %c esgotada (%" PRIu64 " B)\n", side_ ? 'B' : 'A', size);
        std::abort();
    }
    return p;
}

uint64_t ScDiffBuilder::cstr(const char *s, uint64_t misalign) {
    static constexpr ScTypeDesc kStr{"cstr", nullptr, 0, false};
    const size_t n = std::strlen(s) + 1;
    const uint64_t p = alloc(n, 16, &kStr, misalign);
    write(p, s, n);
    return p;
}

void ScDiffBuilder::arg64(unsigned i, uint64_t v) { gpr_arg(ctx_, i) = v; }
void ScDiffBuilder::arg32(unsigned i, uint32_t v) {
    uint64_t &r = gpr_arg(ctx_, i);
    r = (r & 0xFFFFFFFF00000000ull) | v;
}

void ScDiffBuilder::root(const char *name, uint64_t addr, uint64_t size, const ScTypeDesc *type) {
    roots_.push_back({name ? name : "root", addr, size, type});
}

void ScDiffBuilder::seed_global(uint64_t guest, const void *p, size_t n) {
    GlobalSeed s;
    s.guest = guest;
    s.bytes.assign(static_cast<const uint8_t *>(p), static_cast<const uint8_t *>(p) + n);
    seeds_.push_back(std::move(s));
}

/* ================================================================================================
 * Runner
 * ================================================================================================ */

std::string ScDiffReport::summary() const {
    std::string s = fmt("%s: %" PRIu64 " execuções pareadas, %" PRIu64 " divergências", name.c_str(), cases_run, divergences);
    s += fmt(" [entrada=%" PRIu64 " abi=%" PRIu64 " ret=%" PRIu64 " grafo=%" PRIu64 " chamadas=%" PRIu64 " heap=%" PRIu64
             " __DATA=%" PRIu64 " alloc=%" PRIu64 " determinismo=%" PRIu64 "/%" PRIu64 "]",
             input_mismatches, abi_violations, ret_mismatches, graph_mismatches, call_mismatches, heap_violations,
             image_mismatches, alloc_mismatches, determinism_failures, determinism_checked);
    s += fmt(" páginas__DATA=%" PRIu64 " eventos_alloc=%" PRIu64, image_pages_dirty, alloc_events);
    s += fmt(" nós=%" PRIu64 " ponteiros=%" PRIu64 " chamadas=%" PRIu64 " %.2fs", nodes_compared, pointers_compared,
             calls_compared, seconds);
    if (first_divergent_case >= 0)
        s += fmt(" (1ª divergência: caso %" PRId64 " MXCSR 0x%04X)", first_divergent_case, first_divergent_mxcsr);
    return s;
}

namespace {

struct GlobalsState {
    std::vector<std::vector<uint8_t>> baseline; /* bytes originais de cada global vigiado */
    /* H1 */
    bool image = false;                       /* vigia + restauração de __DATA entre os lados (sempre que houver vigia) */
    bool image_compare = false;               /* comparação A×B das páginas escritas (ScDiffCase::compare_image_data) */
    std::vector<uint8_t> image_baseline;      /* cópia de [watch.lo, watch.hi) no início da suite/caso */
    std::vector<std::pair<uint64_t, uint64_t>> image_skip; /* faixas host fora da comparação (ordenadas) */
    std::string spec_error;                   /* "" = spec válida */
    uint64_t xmm_mask[8][2] = {};             /* máscaras efetivas (Masked/Strict) */
    ScXmmPolicy xmm = ScXmmPolicy::Unspecified;
};

/* Valida a spec (política xmm obrigatória) e calcula as máscaras efetivas. */
void resolve_xmm(const ScDiffCase &spec, GlobalsState &g) {
    bool any = false;
    for (int i = 0; i < 8; ++i)
        for (int l = 0; l < 2; ++l) {
            uint64_t m = spec.ret.xmm_mask[i][l];
            if (i == 0) m |= spec.ret.xmm0_mask[l];
            if (i == 1) m |= spec.ret.xmm1_mask[l];
            g.xmm_mask[i][l] = m;
            any |= m != 0;
        }
    g.xmm = spec.ret.xmm;
    if (g.xmm == ScXmmPolicy::Unspecified) {
        if (any) g.xmm = ScXmmPolicy::Masked; /* máscara explícita = declarada */
        else
            g.spec_error = std::string("spec '") + spec.name +
                           "' incompleta: declare ret.xmm (Scratch = retorno/efeito não-float, Masked + máscaras, ou Strict) — "
                           "xmm0..xmm7 nunca são ignorados em silêncio";
    }
    if (g.xmm == ScXmmPolicy::Masked && !any)
        g.spec_error = std::string("spec '") + spec.name + "': ret.xmm = Masked sem nenhuma máscara não nula";
    if (g.xmm == ScXmmPolicy::Strict)
        for (auto &m : g.xmm_mask) m[0] = m[1] = ~0ull;
}

GlobalsState capture_baseline(ScDiffEnv &env, const ScDiffCase &spec) {
    GlobalsState g;
    for (const ScWatchedGlobal &w : spec.globals) {
        const auto *p = reinterpret_cast<const uint8_t *>(env.img(w.guest));
        g.baseline.emplace_back(p, p + w.size);
    }
    resolve_xmm(spec, g);
    ScImageWatch &iw = env.image_watch();
    g.image = iw.ready();
    g.image_compare = g.image && spec.compare_image_data;
    if (g.image) {
        const auto *p = reinterpret_cast<const uint8_t *>(iw.lo());
        g.image_baseline.assign(p, p + (iw.hi() - iw.lo()));
        for (const ScWatchedGlobal &w : spec.globals) g.image_skip.push_back({env.img(w.guest), env.img(w.guest) + w.size});
        for (const ScImageRange &r : spec.image_ignore) g.image_skip.push_back({env.img(r.guest), env.img(r.guest) + r.size});
        std::sort(g.image_skip.begin(), g.image_skip.end());
    }
    return g;
}

void restore_globals(ScDiffEnv &env, const ScDiffCase &spec, const GlobalsState &g) {
    for (size_t i = 0; i < spec.globals.size(); ++i)
        std::memcpy(reinterpret_cast<void *>(env.img(spec.globals[i].guest)), g.baseline[i].data(), g.baseline[i].size());
}

/* Volta a imagem inteira à linha de base (fim de suite / caso avulso). */
void restore_image(ScDiffEnv &env, const GlobalsState &g) {
    if (!g.image) return;
    std::memcpy(reinterpret_cast<void *>(env.image_watch().lo()), g.image_baseline.data(), g.image_baseline.size());
}

void apply_seeds(ScDiffEnv &env, const ScDiffBuilder &b) {
    for (const auto &s : b.global_seeds()) std::memcpy(reinterpret_cast<void *>(env.img(s.guest)), s.bytes.data(), s.bytes.size());
}

std::vector<std::vector<uint8_t>> capture_globals(ScDiffEnv &env, const ScDiffCase &spec) {
    std::vector<std::vector<uint8_t>> v;
    for (const ScWatchedGlobal &w : spec.globals) {
        const auto *p = reinterpret_cast<const uint8_t *>(env.img(w.guest));
        v.emplace_back(p, p + w.size);
    }
    return v;
}

/* Grafo de um lado: args (valores iniciais), raízes extras, retorno, globais (overlay). */
ScObjectGraph side_graph(ScDiffEnv &env, const ScDiffCase &spec, int side, const CpuCtx &in, const ScDiffBuilder &b,
                         const CpuCtx *out, const std::vector<std::vector<uint8_t>> &globals) {
    ScObjectGraph g;
    g.space = env.space(side);
    for (uint32_t i = 0; i < spec.int_args && i < 6; ++i)
        g.add_value(fmt("arg%u", i), gpr_arg(const_cast<CpuCtx &>(in), i), spec.arg_mask[i]);
    for (const auto &r : b.extra_roots()) {
        ScRegionDesc d;
        d.addr = r.addr;
        d.size = r.size;
        if (r.type) {
            d.ptr_offsets = r.type->ptr_offsets;
            d.ptr_count = r.type->ptr_count;
            d.conservative = r.type->conservative;
            d.name = r.type->name;
        }
        g.add_region(r.name, d);
    }
    if (out && (spec.ret.rax == ScRetKind::Pointer || spec.ret.rax == ScRetKind::Auto)) g.add_value("ret", out->rax, spec.ret.rax_mask);
    for (size_t i = 0; i < spec.globals.size(); ++i) {
        const ScWatchedGlobal &w = spec.globals[i];
        ScRegionDesc d;
        d.addr = env.img(w.guest);
        d.size = w.size;
        d.ptr_offsets = w.ptr_offsets;
        d.ptr_count = w.ptr_count;
        d.conservative = w.conservative;
        d.name = w.name;
        g.add_region(std::string("global:") + (w.name ? w.name : "?"), d, globals[i].data());
    }
    return g;
}

/* Estado de globais "de entrada" de um lado = baseline + seeds do builder. */
std::vector<std::vector<uint8_t>> input_globals(ScDiffEnv &env, const ScDiffCase &spec, const GlobalsState &g, const ScDiffBuilder &b) {
    std::vector<std::vector<uint8_t>> v = g.baseline;
    for (const auto &s : b.global_seeds())
        for (size_t i = 0; i < spec.globals.size(); ++i) {
            const uint64_t lo = spec.globals[i].guest, hi = lo + spec.globals[i].size;
            for (size_t k = 0; k < s.bytes.size(); ++k) {
                const uint64_t a = s.guest + k;
                if (a >= lo && a < hi) v[i][a - lo] = s.bytes[k];
            }
        }
    (void)env;
    return v;
}

struct SideRun {
    CpuCtx out;
    std::vector<std::vector<uint8_t>> globals;
    /* H1: páginas de __DATA escritas pelo lado (índices ordenados) + bytes pós-execução de cada uma */
    std::vector<uint32_t> pages;
    std::vector<uint8_t> page_bytes;
    /* H2 */
    std::vector<ScAllocEvent> allocs;
};

void exec_side(ScDiffEnv &env, const ScDiffCase &spec, int side, const CpuCtx &in, const ScDiffBuilder &b,
               const GlobalsState &gs, uint64_t seed, SideRun &r) {
    restore_globals(env, spec, gs);
    apply_seeds(env, b);
    /* topo da pilha guest com padrão fixo: leitura de pilha não inicializada não vaza entre lados */
    constexpr uint64_t kScrub = 16 << 10;
    const uint64_t top = env.stack().top();
    const uint64_t lo = std::max<uint64_t>(env.stack().base(), top - kScrub);
    std::memset(reinterpret_cast<void *>(lo), 0xCC, top - lo);
    env.set_active_side(side, seed);
    env.recorder().begin(side);
    r.out = in;
    ScImageWatch &iw = env.image_watch();
    if (gs.image) iw.arm();
    if (side == kScSideA) env.call(r.out, spec.recomp_fn, spec.recomp_fn ? 0 : env.img(spec.recomp_guest));
    else env.call(r.out, spec.migrated_fn);
    if (gs.image) iw.disarm();
    env.recorder().end();
    env.set_active_side(-1);
    r.globals = capture_globals(env, spec);
    r.allocs = env.side_state(side).allocs;
    r.pages.clear();
    r.page_bytes.clear();
    if (gs.image) {
        /* H1: guarda as páginas escritas e devolve-as à linha de base: o próximo lado vê a mesma imagem */
        r.pages.assign(iw.dirty(), iw.dirty() + iw.dirty_count());
        std::sort(r.pages.begin(), r.pages.end());
        const uint64_t pg = iw.page_size();
        r.page_bytes.resize(r.pages.size() * pg);
        for (size_t k = 0; k < r.pages.size(); ++k) {
            const uint64_t a = iw.page_addr(r.pages[k]);
            std::memcpy(r.page_bytes.data() + k * pg, reinterpret_cast<const void *>(a), pg);
            std::memcpy(reinterpret_cast<void *>(a), gs.image_baseline.data() + (a - iw.lo()), pg);
        }
    }
}

bool same_calls_raw(const std::vector<ScSpyCall> &a, const std::vector<ScSpyCall> &b) {
    if (a.size() != b.size()) return false;
    for (size_t i = 0; i < a.size(); ++i) {
        if (a[i].spy != b[i].spy || a[i].ret != b[i].ret || std::memcmp(a[i].gpr, b[i].gpr, sizeof a[i].gpr) != 0) return false;
        for (unsigned k = 0; k < 6; ++k)
            if (a[i].deref[k] != b[i].deref[k]) return false;
    }
    return true;
}

bool same_allocs(const std::vector<ScAllocEvent> &a, const std::vector<ScAllocEvent> &b) {
    if (a.size() != b.size()) return false;
    for (size_t i = 0; i < a.size(); ++i)
        if (a[i].kind != b[i].kind || a[i].size != b[i].size || a[i].block != b[i].block || a[i].old_block != b[i].old_block) return false;
    return true;
}

bool same_ctx(const CpuCtx &a, const CpuCtx &b) {
    return std::memcmp(&a.rax, &b.rax, 16 * 8) == 0 && std::memcmp(a.xmm, b.xmm, sizeof a.xmm) == 0 && a.mxcsr == b.mxcsr;
}

std::string alloc_str(const ScAllocEvent &e) {
    std::string s = sc_alloc_kind_name(e.kind);
    if (e.kind == ScAllocKind::Free || e.kind == ScAllocKind::BadFree) return s + fmt("(blk#%" PRId64 ", %" PRIu64 " B)", e.block, e.size);
    s += fmt("(%" PRIu64 ")", e.size);
    if (e.kind == ScAllocKind::Realloc && e.old_block >= 0) s += fmt("[de blk#%" PRId64 "]", e.old_block);
    return s + (e.block >= 0 ? fmt("→blk#%" PRId64, e.block) : std::string("→falhou"));
}

/* H2: sequência de eventos + saldo de blocos guest vivos. Devolve false se divergiu. */
bool compare_allocs(ScDiffEnv &env, const SideRun &ra, const SideRun &rb, const std::function<void(const std::string &)> &note) {
    bool ok = true;
    const auto &a = ra.allocs, &b = rb.allocs;
    const size_t n = std::min(a.size(), b.size());
    for (size_t i = 0; i < n; ++i) {
        const ScAllocEvent &x = a[i], &y = b[i];
        if (x.kind != y.kind || x.size != y.size || x.block != y.block || x.old_block != y.old_block) {
            note(fmt("heap: evento de alocação #%zu difere: A %s vs B %s", i, alloc_str(x).c_str(), alloc_str(y).c_str()));
            ok = false;
            break;
        }
    }
    if (a.size() != b.size()) {
        const auto &longer = a.size() > b.size() ? a : b;
        note(fmt("heap: A fez %zu eventos de alocação, B fez %zu (1º sobrando em %c: %s)", a.size(), b.size(), a.size() > b.size() ? 'A' : 'B',
                 alloc_str(longer[n]).c_str()));
        ok = false;
    }
    uint64_t live[2] = {0, 0}, bytes[2] = {0, 0};
    for (int s = 0; s < 2; ++s) {
        const ScDiffArena &ar = env.arena(s);
        for (size_t i = 0; i < ar.block_count(); ++i)
            if (ar.block(i).guest && !ar.block(i).freed) {
                ++live[s];
                bytes[s] += ar.block(i).size;
            }
    }
    if (live[0] != live[1] || bytes[0] != bytes[1]) {
        note(fmt("heap: blocos guest vivos ao fim A=%" PRIu64 " (%" PRIu64 " B) vs B=%" PRIu64 " (%" PRIu64 " B) — vazamento ou alocação extra",
                 live[0], bytes[0], live[1], bytes[1]));
        ok = false;
    }
    return ok;
}

/* H1: compara as páginas escritas por A ∪ B. Ponteiros (arena/pilha/imagem) passam pela bijeção do
 * matcher `m`; o resto, byte a byte. Divergências vão para `d`. */
void compare_image(ScDiffEnv &env, const GlobalsState &gs, const SideRun &ra, const SideRun &rb, const ScGraphSpace &sa,
                   const ScGraphSpace &sb, ScGraphMatcher &m, ScGraphDiff &d, uint32_t max_diags) {
    const ScImageWatch &iw = env.image_watch();
    const uint64_t pg = iw.page_size();
    auto fail = [&](const std::string &msg) {
        d.equal = false;
        ++d.mismatches;
        if (d.diags.size() < max_diags) d.diags.push_back(msg);
    };
    auto find = [](const std::vector<uint32_t> &v, uint32_t p) -> int64_t {
        const auto it = std::lower_bound(v.begin(), v.end(), p);
        return (it != v.end() && *it == p) ? int64_t(it - v.begin()) : -1;
    };
    auto skipped = [&](uint64_t a) {
        for (const auto &r : gs.image_skip)
            if (a >= r.first && a < r.second) return true;
        return false;
    };
    std::vector<uint32_t> all = ra.pages;
    all.insert(all.end(), rb.pages.begin(), rb.pages.end());
    std::sort(all.begin(), all.end());
    all.erase(std::unique(all.begin(), all.end()), all.end());
    uint64_t raw_bytes = 0, first = 0;
    uint8_t fa = 0, fb = 0, fbase = 0;
    for (uint32_t p : all) {
        const uint64_t page = iw.page_addr(p);
        const uint8_t *base = gs.image_baseline.data() + (page - iw.lo());
        const int64_t ia = find(ra.pages, p), ib = find(rb.pages, p);
        const uint8_t *pa = ia >= 0 ? ra.page_bytes.data() + size_t(ia) * pg : base;
        const uint8_t *pb = ib >= 0 ? rb.page_bytes.data() + size_t(ib) * pg : base;
        if (std::memcmp(pa, pb, pg) == 0) continue;
        for (uint64_t o = 0; o < pg; o += 8) {
            if (std::memcmp(pa + o, pb + o, 8) == 0) continue;
            uint64_t va, vb;
            std::memcpy(&va, pa + o, 8);
            std::memcpy(&vb, pb + o, 8);
            const uint64_t addr = page + o;
            bool any_skip = false, all_skip = true;
            for (uint64_t k = 0; k < 8; ++k) {
                const bool sk = skipped(addr + k);
                any_skip |= sk;
                all_skip &= sk;
            }
            if (all_skip) continue;
            if (!any_skip && (sc_ptr_class_is_pointer(sc_diff_classify(sa, va).cls) || sc_ptr_class_is_pointer(sc_diff_classify(sb, vb).cls))) {
                m.match_value(va, vb, "imagem " + env.describe_image(addr));
                continue;
            }
            for (uint64_t k = 0; k < 8; ++k) {
                if (pa[o + k] == pb[o + k] || skipped(addr + k)) continue;
                if (!raw_bytes) {
                    first = addr + k;
                    fa = pa[o + k];
                    fb = pb[o + k];
                    fbase = base[o + k];
                }
                ++raw_bytes;
            }
        }
    }
    if (raw_bytes) {
        const char *who = fa == fbase ? " — escrita só no lado B" : fb == fbase ? " — escrita só no lado A" : "";
        fail(fmt("imagem %s: byte mismatch 0x%02x vs 0x%02x (base 0x%02x%s; %" PRIu64 " bytes diferentes em __DATA)",
                 env.describe_image(first).c_str(), fa, fb, fbase, who, raw_bytes));
    }
}

bool run_case_impl(ScDiffEnv &env, const ScDiffCase &spec, const GlobalsState &gs, uint32_t idx, uint32_t mxcsr,
                   std::vector<std::string> *diags, ScDiffReport *rep) {
    const std::string tag = fmt("[%s MXCSR=0x%04X caso %u] ", spec.name, mxcsr, idx);
    bool ok = true;
    auto note = [&](const std::string &m) {
        ok = false;
        if (diags) diags->push_back(tag + m);
    };
    const uint64_t seed = mix(spec.seed, idx);
    const bool edge = idx < spec.edge_cases;
    const CpuCtx base = env.fresh_ctx(mxcsr, seed);

    /* ---- gerador nos dois lados (mesmo PRNG) ---- */
    CpuCtx in[2] = {base, base};
    env.arena(kScSideA).reset(0);
    env.arena(kScSideB).reset(0);
    ScDiffBuilder ba(env, kScSideA, in[0], seed, idx, edge);
    ScDiffBuilder bb(env, kScSideB, in[1], seed, idx, edge);
    spec.build(ba);
    spec.build(bb);

    /* ---- entrada isomórfica? (protege contra gerador dependente de endereço) ---- */
    {
        const auto ga = input_globals(env, spec, gs, ba), gb = input_globals(env, spec, gs, bb);
        ScObjectGraph A = side_graph(env, spec, 0, in[0], ba, nullptr, ga);
        ScObjectGraph B = side_graph(env, spec, 1, in[1], bb, nullptr, gb);
        ScGraphDiff d;
        sc_diff_compare_graphs(A, B, &d);
        bool regs = in[0].mxcsr == in[1].mxcsr && std::memcmp(in[0].xmm, in[1].xmm, sizeof in[0].xmm) == 0;
        if (!d.equal || !regs) {
            if (rep) ++rep->input_mismatches;
            note("ENTRADA não isomórfica entre A e B (gerador depende do endereço?): " +
                 (d.diags.empty() ? std::string("xmm/mxcsr diferentes") : d.diags[0]));
            return false;
        }
    }

    /* ---- lado A (oráculo), com prova de determinismo opcional ---- */
    const bool det = idx < spec.determinism_checks;
    ScDiffArena::Snapshot pre_a;
    if (det) pre_a = env.arena(kScSideA).snapshot();
    SideRun ra, rb;
    exec_side(env, spec, kScSideA, in[0], ba, gs, seed, ra);
    if (det) {
        const ScDiffArena::Snapshot post1 = env.arena(kScSideA).snapshot();
        const std::vector<ScSpyCall> calls1 = env.recorder().calls(kScSideA);
        env.arena(kScSideA).restore(pre_a);
        SideRun ra2;
        exec_side(env, spec, kScSideA, in[0], ba, gs, seed, ra2);
        const ScDiffArena::Snapshot post2 = env.arena(kScSideA).snapshot();
        bool same = same_ctx(ra.out, ra2.out) && post1.bytes == post2.bytes && post1.blocks.size() == post2.blocks.size() &&
                    same_calls_raw(calls1, env.recorder().calls(kScSideA)) && ra.globals == ra2.globals &&
                    ra.pages == ra2.pages && ra.page_bytes == ra2.page_bytes && same_allocs(ra.allocs, ra2.allocs);
        if (rep) ++rep->determinism_checked;
        if (!same) {
            if (rep) ++rep->determinism_failures;
            note("oráculo NÃO determinístico: duas execuções do mesmo snapshot diferem");
        }
    }

    /* ---- lado B (candidato) ---- */
    exec_side(env, spec, kScSideB, in[1], bb, gs, seed, rb);
    if (spec.mutate_b) {
        /* o gancho de mutação roda "dentro" de B: escritas dele em __DATA também são vigiadas */
        ScImageWatch &iw = env.image_watch();
        if (gs.image) {
            for (size_t k = 0; k < rb.pages.size(); ++k) /* re-aplica o pós-B das páginas já sujas */
                std::memcpy(reinterpret_cast<void *>(iw.page_addr(rb.pages[k])), rb.page_bytes.data() + k * iw.page_size(), iw.page_size());
            iw.arm();
        }
        spec.mutate_b(idx, rb.out, env);
        if (gs.image) {
            iw.disarm();
            std::vector<uint32_t> extra(iw.dirty(), iw.dirty() + iw.dirty_count());
            const uint64_t pg = iw.page_size();
            for (uint32_t p : extra) {
                const auto it = std::lower_bound(rb.pages.begin(), rb.pages.end(), p);
                const size_t k = size_t(it - rb.pages.begin());
                if (it == rb.pages.end() || *it != p) {
                    rb.pages.insert(it, p);
                    rb.page_bytes.insert(rb.page_bytes.begin() + ptrdiff_t(k * pg), pg, 0);
                }
                std::memcpy(rb.page_bytes.data() + k * pg, reinterpret_cast<const void *>(iw.page_addr(p)), pg);
            }
            for (uint32_t p : rb.pages) /* imagem de volta à linha de base */
                std::memcpy(reinterpret_cast<void *>(iw.page_addr(p)), gs.image_baseline.data() + (iw.page_addr(p) - iw.lo()), pg);
        }
    }
    restore_globals(env, spec, gs);
    if (rep) rep->image_pages_dirty += ra.pages.size() + rb.pages.size();

    /* ---- ABI ---- */
    static constexpr const char *kCs[] = {"rbx", "rbp", "r12", "r13", "r14", "r15"};
    for (int s = 0; s < 2; ++s) {
        const CpuCtx &i = in[s], &o = s ? rb.out : ra.out;
        const uint64_t ci[] = {i.rbx, i.rbp, i.r12, i.r13, i.r14, i.r15};
        const uint64_t co[] = {o.rbx, o.rbp, o.r12, o.r13, o.r14, o.r15};
        bool bad = false;
        if (o.rsp != i.rsp) {
            note(fmt("ABI lado %c: rsp não restaurado (0x%" PRIx64 " → 0x%" PRIx64 ")", s ? 'B' : 'A', i.rsp, o.rsp));
            bad = true;
        }
        for (int k = 0; k < 6; ++k)
            if (ci[k] != co[k]) {
                note(fmt("ABI lado %c: %s não preservado (0x%" PRIx64 " → 0x%" PRIx64 ")", s ? 'B' : 'A', kCs[k], ci[k], co[k]));
                bad = true;
            }
        if (bad && rep) ++rep->abi_violations;
    }

    /* ---- retorno escalar, xmm (política obrigatória) e MXCSR ---- */
    bool ret_bad = false;
    const ScDiffRetSpec &R = spec.ret;
    if (R.rax == ScRetKind::Scalar && (ra.out.rax & R.rax_mask) != (rb.out.rax & R.rax_mask)) {
        note(fmt("ret rax: 0x%" PRIx64 " vs 0x%" PRIx64 " (máscara 0x%" PRIx64 ")", ra.out.rax & R.rax_mask, rb.out.rax & R.rax_mask,
                 R.rax_mask));
        ret_bad = true;
    }
    if (R.rdx_mask && (ra.out.rdx & R.rdx_mask) != (rb.out.rdx & R.rdx_mask)) {
        note(fmt("ret rdx: 0x%" PRIx64 " vs 0x%" PRIx64, ra.out.rdx & R.rdx_mask, rb.out.rdx & R.rdx_mask));
        ret_bad = true;
    }
    if (gs.xmm != ScXmmPolicy::Scratch)
        for (int x = 0; x < 8; ++x)
            for (int l = 0; l < 2; ++l) {
                const uint64_t mk = gs.xmm_mask[x][l];
                if ((ra.out.xmm[x].u64[l] & mk) != (rb.out.xmm[x].u64[l] & mk)) {
                    note(fmt("ret xmm%d[lane64 %d]: 0x%016" PRIx64 " vs 0x%016" PRIx64 " (política %s)", x, l, ra.out.xmm[x].u64[l] & mk,
                             rb.out.xmm[x].u64[l] & mk, sc_xmm_policy_name(gs.xmm)));
                    ret_bad = true;
                }
            }
    if ((ra.out.mxcsr & spec.mxcsr_mask) != (rb.out.mxcsr & spec.mxcsr_mask)) {
        note(fmt("MXCSR: 0x%04X vs 0x%04X", ra.out.mxcsr, rb.out.mxcsr));
        ret_bad = true;
    }
    if (ret_bad && rep) ++rep->ret_mismatches;

    /* ---- grafo alcançável (+ ret ponteiro, globais), __DATA (H1) e chamadas interceptadas ---- */
    {
        ScObjectGraph A = side_graph(env, spec, 0, in[0], ba, &ra.out, ra.globals);
        ScObjectGraph B = side_graph(env, spec, 1, in[1], bb, &rb.out, rb.globals);
        ScGraphDiffOptions go;
        go.max_diags = spec.max_diags;
        ScGraphDiff d;
        ScGraphMatcher m(A.space, B.space, &d, go);
        for (size_t i = 0; i < A.roots.size() && i < B.roots.size(); ++i) m.add_root_pair(A.roots[i], B.roots[i]);
        m.run();
        const uint64_t graph_mm = d.mismatches;
        if (graph_mm && rep) ++rep->graph_mismatches;
        if (gs.image_compare) {
            const uint64_t before = d.mismatches;
            compare_image(env, gs, ra, rb, A.space, B.space, m, d, spec.max_diags);
            m.run(); /* blocos de arena alcançados por ponteiros guardados em __DATA */
            if (d.mismatches != before && rep) ++rep->image_mismatches;
        }
        if (spec.compare_calls) {
            const uint64_t before = d.mismatches;
            sc_diff_compare_calls(env.recorder(), m, &d, A.space, B.space);
            if (rep) rep->calls_compared += env.recorder().calls(0).size();
            if (d.mismatches != before && rep) ++rep->call_mismatches;
        }
        if (rep) {
            rep->nodes_compared += d.nodes;
            rep->pointers_compared += d.pointers;
        }
        for (const std::string &s : d.diags) note(s);
    }

    /* ---- heap: red zones, frees inválidos, sequência de alocação e saldo (H2) ---- */
    bool heap_bad = false;
    for (int s = 0; s < 2; ++s) {
        const std::string rz = env.arena(s).check_red_zones();
        if (!rz.empty()) {
            note(fmt("heap lado %c: ", s ? 'B' : 'A') + rz);
            heap_bad = true;
        }
        if (env.side_state(s).alloc_failures) {
            note(fmt("heap lado %c: %" PRIu64 " alocação(ões) falha(s) ou free inválido", s ? 'B' : 'A', env.side_state(s).alloc_failures));
            heap_bad = true;
        }
    }
    if (heap_bad && rep) ++rep->heap_violations;
    if (spec.compare_alloc_sequence) {
        if (rep) rep->alloc_events += ra.allocs.size();
        if (!compare_allocs(env, ra, rb, note) && rep) ++rep->alloc_mismatches;
    }
    return ok;
}

bool spec_incomplete(const ScDiffCase &spec, ScDiffEnv *env) {
    return !env || !spec.build || !spec.migrated_fn || (!spec.recomp_fn && !spec.recomp_guest);
}

} // namespace

bool sc_diff_run_case(const ScDiffCase &spec, uint32_t case_index, uint32_t mxcsr, std::vector<std::string> *diags, ScDiffReport *rep) {
    ScDiffEnv *env = spec.env ? spec.env : ScDiffEnv::current();
    if (spec_incomplete(spec, env)) {
        if (diags) diags->push_back("sc_diff_run_case: especificação incompleta (env/build/recomp/migrated)");
        return false;
    }
    const GlobalsState gs = capture_baseline(*env, spec);
    if (!gs.spec_error.empty()) {
        if (diags) diags->push_back(gs.spec_error);
        return false;
    }
    const bool ok = run_case_impl(*env, spec, gs, case_index, mxcsr, diags, rep);
    restore_image(*env, gs);
    return ok;
}

bool sc_diff_run_suite(const ScDiffCase &spec, ScDiffReport *out) {
    ScDiffReport local;
    ScDiffReport &r = out ? *out : local;
    r = ScDiffReport{};
    r.name = spec.name;
    ScDiffEnv *env = spec.env ? spec.env : ScDiffEnv::current();
    if (spec_incomplete(spec, env)) {
        r.diags.push_back("sc_diff_run_suite: especificação incompleta (env/build/recomp/migrated)");
        r.divergences = 1;
        return false;
    }
    const GlobalsState gs = capture_baseline(*env, spec);
    if (!gs.spec_error.empty()) {
        r.diags.push_back(gs.spec_error);
        r.divergences = 1;
        return false;
    }
    const auto t0 = std::chrono::steady_clock::now();
    std::vector<std::string> diags;
    bool stop = false;
    for (uint32_t mx : spec.mxcsr) {
        for (uint32_t i = 0; i < spec.cases && !stop; ++i) {
            diags.clear();
            const bool ok = run_case_impl(*env, spec, gs, i, mx, &diags, &r);
            ++r.cases_run;
            if (ok) continue;
            ++r.divergences;
            if (r.first_divergent_case < 0) {
                r.first_divergent_case = i;
                r.first_divergent_mxcsr = mx;
            }
            for (const std::string &d : diags)
                if (r.diags.size() < spec.max_diags) r.diags.push_back(d);
            if (spec.stop_after && r.divergences >= spec.stop_after) stop = true;
        }
        if (stop) break;
    }
    restore_globals(*env, spec, gs);
    restore_image(*env, gs);
    r.seconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    return r.ok();
}
