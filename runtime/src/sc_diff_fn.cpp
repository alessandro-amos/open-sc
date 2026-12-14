// sc_diff_fn.cpp — Fase 5: harness diferencial por função (ver runtime/include/sc_diff_fn.h).
#include "sc_diff_fn.h"

#include <sys/mman.h>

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

} // namespace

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
uint64_t guest_alloc(ScDiffArena &a, uint64_t n, uint8_t fill) {
    const uint64_t p = a.alloc(n, 16, nullptr, true);
    ScDiffEnv::SideState &st = active_state();
    if (!p) {
        ++st.alloc_failures;
        return 0;
    }
    ++st.mallocs;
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
    ret_shim(c, guest_alloc(*a, n, 0));
}
void d_free(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    const uint64_t p = c->rdi;
    if (!a || (p && !a->contains(p))) return g_orig_free(c);
    if (p) {
        if (a->free_block(p)) ++active_state().frees;
        else ++active_state().alloc_failures; /* free inválido/duplo: conta como violação de heap */
    }
    ret_shim(c, 0);
}
void d_realloc(CpuCtx *c) {
    ScDiffArena *a = active_arena();
    const uint64_t p = c->rdi, n = c->rsi;
    if (!a || (p && !a->contains(p))) return g_orig_realloc(c);
    if (!p) return ret_shim(c, guest_alloc(*a, n, ScDiffArena::kGuestMallocByte));
    const int64_t bi = a->block_at(p);
    if (bi < 0) {
        ++active_state().alloc_failures;
        return ret_shim(c, 0);
    }
    const uint64_t old = a->block(size_t(bi)).size;
    const uint64_t q = guest_alloc(*a, n, ScDiffArena::kGuestMallocByte);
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
    sc_shims_bind_thread(&e->bind_ctx_, e->stack_.get());
    g_env = e.get();
    g_rec = e->rec_.get();
    return e;
}

ScDiffEnv::~ScDiffEnv() {
    if (g_env == this) {
        g_env = nullptr;
        g_rec = nullptr;
    }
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
             " determinismo=%" PRIu64 "/%" PRIu64 "]",
             input_mismatches, abi_violations, ret_mismatches, graph_mismatches, call_mismatches, heap_violations,
             determinism_failures, determinism_checked);
    s += fmt(" nós=%" PRIu64 " ponteiros=%" PRIu64 " chamadas=%" PRIu64 " %.2fs", nodes_compared, pointers_compared,
             calls_compared, seconds);
    if (first_divergent_case >= 0)
        s += fmt(" (1ª divergência: caso %" PRId64 " MXCSR 0x%04X)", first_divergent_case, first_divergent_mxcsr);
    return s;
}

namespace {

struct GlobalsState {
    std::vector<std::vector<uint8_t>> baseline; /* bytes originais de cada global vigiado */
};

GlobalsState capture_baseline(ScDiffEnv &env, const ScDiffCase &spec) {
    GlobalsState g;
    for (const ScWatchedGlobal &w : spec.globals) {
        const auto *p = reinterpret_cast<const uint8_t *>(env.img(w.guest));
        g.baseline.emplace_back(p, p + w.size);
    }
    return g;
}

void restore_globals(ScDiffEnv &env, const ScDiffCase &spec, const GlobalsState &g) {
    for (size_t i = 0; i < spec.globals.size(); ++i)
        std::memcpy(reinterpret_cast<void *>(env.img(spec.globals[i].guest)), g.baseline[i].data(), g.baseline[i].size());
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
    if (side == kScSideA) env.call(r.out, spec.recomp_fn, spec.recomp_fn ? 0 : env.img(spec.recomp_guest));
    else env.call(r.out, spec.migrated_fn);
    env.recorder().end();
    env.set_active_side(-1);
    r.globals = capture_globals(env, spec);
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

bool same_ctx(const CpuCtx &a, const CpuCtx &b) {
    return std::memcmp(&a.rax, &b.rax, 16 * 8) == 0 && std::memcmp(a.xmm, b.xmm, sizeof a.xmm) == 0 && a.mxcsr == b.mxcsr;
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
                    same_calls_raw(calls1, env.recorder().calls(kScSideA)) && ra.globals == ra2.globals;
        if (rep) ++rep->determinism_checked;
        if (!same) {
            if (rep) ++rep->determinism_failures;
            note("oráculo NÃO determinístico: duas execuções do mesmo snapshot diferem");
        }
    }

    /* ---- lado B (candidato) ---- */
    exec_side(env, spec, kScSideB, in[1], bb, gs, seed, rb);
    if (spec.mutate_b) spec.mutate_b(idx, rb.out, env);
    restore_globals(env, spec, gs);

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

    /* ---- retorno escalar e MXCSR ---- */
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
    const struct {
        const char *n;
        const ScXmm &a, &b;
        const uint64_t *m;
    } xs[] = {{"xmm0", ra.out.xmm[0], rb.out.xmm[0], R.xmm0_mask}, {"xmm1", ra.out.xmm[1], rb.out.xmm[1], R.xmm1_mask}};
    for (const auto &x : xs)
        for (int l = 0; l < 2; ++l)
            if ((x.a.u64[l] & x.m[l]) != (x.b.u64[l] & x.m[l])) {
                note(fmt("ret %s[lane64 %d]: 0x%016" PRIx64 " vs 0x%016" PRIx64, x.n, l, x.a.u64[l] & x.m[l], x.b.u64[l] & x.m[l]));
                ret_bad = true;
            }
    if ((ra.out.mxcsr & spec.mxcsr_mask) != (rb.out.mxcsr & spec.mxcsr_mask)) {
        note(fmt("MXCSR: 0x%04X vs 0x%04X", ra.out.mxcsr, rb.out.mxcsr));
        ret_bad = true;
    }
    if (ret_bad && rep) ++rep->ret_mismatches;

    /* ---- grafo alcançável (+ ret ponteiro, globais) e chamadas interceptadas ---- */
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

    /* ---- heap: red zones e frees inválidos ---- */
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
    return ok;
}

} // namespace

bool sc_diff_run_case(const ScDiffCase &spec, uint32_t case_index, uint32_t mxcsr, std::vector<std::string> *diags, ScDiffReport *rep) {
    ScDiffEnv *env = spec.env ? spec.env : ScDiffEnv::current();
    if (!env || !spec.build || !spec.migrated_fn || (!spec.recomp_fn && !spec.recomp_guest)) {
        if (diags) diags->push_back("sc_diff_run_case: especificação incompleta (env/build/recomp/migrated)");
        return false;
    }
    const GlobalsState gs = capture_baseline(*env, spec);
    return run_case_impl(*env, spec, gs, case_index, mxcsr, diags, rep);
}

bool sc_diff_run_suite(const ScDiffCase &spec, ScDiffReport *out) {
    ScDiffReport local;
    ScDiffReport &r = out ? *out : local;
    r = ScDiffReport{};
    r.name = spec.name;
    ScDiffEnv *env = spec.env ? spec.env : ScDiffEnv::current();
    if (!env || !spec.build || !spec.migrated_fn || (!spec.recomp_fn && !spec.recomp_guest)) {
        r.diags.push_back("sc_diff_run_suite: especificação incompleta (env/build/recomp/migrated)");
        r.divergences = 1;
        return false;
    }
    const GlobalsState gs = capture_baseline(*env, spec);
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
    r.seconds = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    return r.ok();
}
