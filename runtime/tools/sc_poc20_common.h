/*
 * sc_poc20_common.h — Fase 2, Etapa 4/4: prova de conceito com 20 funções puras reais do
 * SimCitysub, comparadas entre o código original (sc_poc20_oracle, x86_64 sob Rosetta 2, D9) e o
 * código levantado (sc_poc20_verify, arm64, out/phase2/poc20_lifted.cpp).
 *
 * Compartilhado pelos dois lados (fonte única): catálogo das 20 funções, PRNG fixo, geradores de
 * entrada (casos de borda + aleatórios), layout de memória e formato de out/phase2/poc20_ref.bin.
 *
 * Mesmo endereço nos dois processos (D9): imagem em kImageHint, arena de dados em kArenaHint,
 * pilha guest (ScVirtualStack) em kStackHint. Ponteiros dentro de structs/strings da arena, vptrs
 * para vtables da imagem e ponteiros devolvidos (ex.: &sNullVariant) têm o mesmo valor nos dois
 * lados, então são comparados como inteiros.
 *
 * Cada caso (função f, entrada i) é independente: o estado inicial é função só de (f, i):
 *   1. janela da arena [0, kCaseArena) preenchida com bytes do PRNG (lixo determinístico);
 *   2. CpuCtx: 16 GPRs e 16 XMMs do PRNG (inclusive callee-saved e bits altos de argumentos de
 *      32 bits), rsp = topo da pilha guest, MXCSR 0x1F80 (1 em 8 casos: 0x9F80, FTZ);
 *   3. gerador da função: monta structs/strings na arena, semeia globais e põe os argumentos.
 * Depois da chamada, o resultado (Poc20Result) guarda os 16 GPRs, xmm0/xmm1, hash dos 16 XMMs,
 * hash da janela da arena (todo byte escrito pela função), até 64 bytes da região de saída e o
 * estado de rsp/callee-saved.
 *
 * Só aritmética inteira e padrões de bits no gerador (nada de libm/float do host): as entradas
 * saem idênticas em x86_64 e arm64 (conferido pelo input_hash gravado no .bin).
 */
#ifndef SC_POC20_COMMON_H
#define SC_POC20_COMMON_H

#include <algorithm>
#include <bit>
#include <cstddef>
#include <cstdint>
#include <cstdio>
#include <cstring>

#include "sc_cpu_ctx.h"

namespace poc20 {

/* ---- layout (D9) -------------------------------------------------------------------------------- */
inline constexpr uint64_t kImageHint = 0x8000000000ull;
inline constexpr uint64_t kArenaHint = 0x8100000000ull;
inline constexpr uint64_t kArenaSize = 0x100000ull; /* 1 MB reservados; cada caso usa kCaseArena */
inline constexpr uint64_t kStackHint = 0x8200000000ull;
inline constexpr size_t kStackSize = size_t(1) << 20; /* pilha guest de 1 MB (+ guard) */
inline constexpr uint64_t kCaseArena = 0x4000;        /* janela por caso: 16 KB */
inline constexpr uint64_t kImageBase = 0x100000000ull;
inline constexpr uint32_t kCases = 10000;
inline constexpr uint32_t kOutMax = 64;

inline constexpr uint32_t kMxcsrDefault = 0x1F80;
inline constexpr uint32_t kMxcsrFtz = 0x9F80;

/* Offsets de registrador em CpuCtx::rax.. (ordem de codificação x86). */
enum Gpr : unsigned { RAX, RCX, RDX, RBX, RSP, RBP, RSI, RDI, R8, R9, R10, R11, R12, R13, R14, R15 };
inline constexpr unsigned kCalleeSaved[] = {RBX, RBP, R12, R13, R14, R15};
inline const char *const kGprName[16] = {"rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi",
                                         "r8",  "r9",  "r10", "r11", "r12", "r13", "r14", "r15"};

inline uint64_t &gpr(CpuCtx &c, unsigned i) { return (&c.rax)[i]; }
inline uint64_t gpr(const CpuCtx &c, unsigned i) { return (&c.rax)[i]; }

/* ---- hash e PRNG ---------------------------------------------------------------------------------- */
inline uint64_t splitmix64(uint64_t &s) {
    uint64_t z = (s += 0x9E3779B97F4A7C15ull);
    z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
    z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
    return z ^ (z >> 31);
}

struct Hasher {
    uint64_t h = 0x6A09E667F3BCC909ull;
    void u64(uint64_t w) {
        h ^= w + 0x9E3779B97F4A7C15ull + (h << 6) + (h >> 2);
        h = std::rotl(h * 0xFF51AFD7ED558CCDull, 29) ^ (h >> 17);
    }
    void bytes(const void *p, size_t n) {
        const auto *b = static_cast<const uint8_t *>(p);
        size_t i = 0;
        for (; i + 8 <= n; i += 8) {
            uint64_t w;
            std::memcpy(&w, b + i, 8);
            u64(w);
        }
        uint64_t tail = 0;
        for (size_t k = 0; i < n; ++i, ++k) tail |= uint64_t(b[i]) << (8 * k);
        u64(tail ^ (uint64_t(n) << 56));
    }
    uint64_t done() const {
        uint64_t s = h;
        return splitmix64(s);
    }
};

/* xoshiro256** com semente por (função, caso). */
class Rng {
public:
    Rng(uint32_t fn, uint32_t idx) {
        uint64_t s = 0x5C0C20ull ^ (uint64_t(fn) << 40) ^ (uint64_t(idx) * 0x2545F4914F6CDD1Dull);
        for (uint64_t &x : s_) x = splitmix64(s);
    }
    uint64_t u64() {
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
    uint32_t u32() { return static_cast<uint32_t>(u64() >> 32); }
    /* [0, n) sem viés relevante (n pequeno). */
    uint32_t below(uint32_t n) { return n ? static_cast<uint32_t>((u64() >> 33) % n) : 0; }
    int32_t range(int32_t lo, int32_t hi) { return lo + static_cast<int32_t>(below(static_cast<uint32_t>(hi - lo + 1))); }
    bool pct(uint32_t p) { return below(100) < p; }

private:
    uint64_t s_[4];
};

/* ---- floats por padrão de bits (sem aritmética de FP do host) ------------------------------------- */
inline float f32_bits(uint32_t b) { return std::bit_cast<float>(b); }
inline uint32_t bits_f32(float f) { return std::bit_cast<uint32_t>(f); }

/* Inteiro pequeno exato em float, montado à mão (|v| < 2^24). */
inline uint32_t f32_int_bits(int32_t v) {
    if (v == 0) return 0;
    const uint32_t sign = v < 0 ? 0x80000000u : 0;
    uint32_t m = static_cast<uint32_t>(v < 0 ? -int64_t(v) : int64_t(v));
    const int top = 31 - std::countl_zero(m); /* posição do bit mais alto (< 24) */
    const uint32_t frac = (m << (23 - top)) & 0x7FFFFFu;
    return sign | (uint32_t(127 + top) << 23) | frac;
}
/* v / 2^k (k <= 40), exato. */
inline uint32_t f32_frac_bits(int32_t v, int k) {
    const uint32_t b = f32_int_bits(v);
    if (b == 0) return 0;
    int e = int((b >> 23) & 0xFF) - k;
    if (e <= 0) return b & 0x80000000u; /* não acontece com os parâmetros usados */
    return (b & 0x807FFFFFu) | (uint32_t(e) << 23);
}

inline constexpr uint32_t kF32Special[] = {
    0x00000000u, 0x80000000u, /* ±0 */
    0x3F800000u, 0xBF800000u, /* ±1 */
    0x7F800000u, 0xFF800000u, /* ±inf */
    0x7FC00000u, 0xFFC00000u, /* qNaN (inclusive o canônico x86) */
    0x7FA00001u, 0xFF812345u, /* sNaN */
    0x00000001u, 0x807FFFFFu, /* denormais */
    0x00800000u, 0x80800000u, /* ±FLT_MIN */
    0x7F7FFFFFu, 0xFF7FFFFFu, /* ±FLT_MAX */
    0x00800001u, 0x3F7FFFFFu, /* FLT_MIN+ulp, 1-ulp */
    0x34000000u, 0x4B000000u, /* 2^-23, 2^23 */
};

/* Mistura: "bonitos" (inteiros/frações exatas), normais aleatórios moderados, especiais e
 * bits crus. special_pct = chance de especial. */
inline uint32_t gen_f32_bits(Rng &r, uint32_t special_pct = 6) {
    const uint32_t k = r.below(100);
    if (k < special_pct) return kF32Special[r.below(sizeof kF32Special / sizeof kF32Special[0])];
    if (k < 45) return f32_frac_bits(r.range(-4096, 4096), r.range(0, 10));
    if (k < 85) { /* normal com expoente em [2^-12, 2^12] */
        const uint32_t e = 127 - 12 + r.below(25);
        return (r.u32() & 0x807FFFFFu) | (e << 23);
    }
    if (k < 95) { /* perto de [0,1] */
        const uint32_t e = 120 + r.below(8);
        return (r.u32() & 0x007FFFFFu) | (e << 23) | (r.pct(15) ? 0x80000000u : 0);
    }
    return r.u32();
}
/* Coordenada "geométrica" bem comportada, com borda ocasional. */
inline uint32_t gen_coord_bits(Rng &r) {
    if (r.pct(3)) return kF32Special[r.below(sizeof kF32Special / sizeof kF32Special[0])];
    if (r.pct(50)) return f32_frac_bits(r.range(-512, 512), r.range(0, 4));
    const uint32_t e = 127 - 6 + r.below(14);
    return (r.u32() & 0x807FFFFFu) | (e << 23);
}
/* t em [0, 1] na maior parte (inclui 0, 1, 0.5), às vezes fora. */
inline uint32_t gen_t_bits(Rng &r) {
    const uint32_t k = r.below(100);
    if (k < 10) {
        static constexpr uint32_t e[] = {0x00000000u, 0x3F800000u, 0x3F000000u, 0x3E800000u, 0x3F400000u, 0x80000000u};
        return e[r.below(6)];
    }
    if (k < 80) return f32_frac_bits(r.range(0, 1 << 16), 16);
    if (k < 95) return f32_frac_bits(r.range(-(1 << 17), 1 << 17), 16);
    return gen_f32_bits(r, 30);
}

/* ---- ambiente e gerador -------------------------------------------------------------------------- */
struct Env {
    uint8_t *image = nullptr; /* base host da imagem (== kImageHint) */
    uint8_t *arena = nullptr; /* == kArenaHint */
    uint64_t stack_top = 0;   /* ScVirtualStack::top() */
};

/* Registro de um caso (uma linha do .bin). 256 bytes. */
struct Poc20Result {
    uint64_t gpr[16];   /* rax..r15 depois da chamada */
    uint8_t xmm0[16];   /* xmm0/xmm1 depois da chamada (retorno float/double/struct SSE) */
    uint8_t xmm1[16];
    uint64_t xmm_hash;   /* hash de xmm0..xmm15 */
    uint64_t arena_hash; /* hash da janela da arena (kCaseArena) depois da chamada */
    uint64_t input_hash; /* hash do estado inicial (CpuCtx + arena + globais semeados) */
    uint8_t out[kOutMax]; /* bytes da região de saída declarada pelo gerador */
    uint32_t out_len;
    uint32_t status; /* kStatus* */
};
static_assert(sizeof(Poc20Result) == 256, "Poc20Result");
inline constexpr uint32_t kStatusCalleeSavedOk = 1u;
inline constexpr uint32_t kStatusRspOk = 2u;

/* Cabeçalho de poc20_ref.bin; seguido de nfuncs × Poc20FnHeader e nfuncs × ncases × Poc20Result. */
struct Poc20FileHeader {
    char magic[8];         /* "SCPOC20\0" */
    uint32_t version;      /* kFileVersion */
    uint32_t nfuncs;       /* 20 */
    uint32_t ncases;       /* kCases */
    uint32_t record_size;  /* sizeof(Poc20Result) */
    uint64_t catalog_hash; /* endereços + nomes do catálogo */
    uint64_t image_hint, arena_hint, stack_hint;
    uint64_t reserved[3];
};
static_assert(sizeof(Poc20FileHeader) == 80, "Poc20FileHeader");
struct Poc20FnHeader {
    uint64_t guest;
    uint64_t inputs_hash; /* hash dos input_hash dos kCases casos */
};
inline constexpr uint32_t kFileVersion = 1;

class Gen {
public:
    Gen(const Env &env, CpuCtx &c, uint32_t fn, uint32_t idx) : env_(env), c_(c), r_(fn, idx), idx_(idx) {}

    Rng &rng() { return r_; }
    CpuCtx &ctx() { return c_; }
    uint32_t idx() const { return idx_; }

    /* Estado inicial comum: arena-lixo, GPRs/XMMs aleatórios, pilha, MXCSR. */
    void reset() {
        for (uint64_t o = 0; o < kCaseArena; o += 8) {
            const uint64_t w = r_.u64();
            std::memcpy(env_.arena + o, &w, 8);
        }
        for (unsigned i = 0; i < 16; ++i) gpr(c_, i) = r_.u64();
        for (auto &x : c_.xmm) {
            x.u64[0] = r_.u64();
            x.u64[1] = r_.u64();
        }
        c_.rsp = env_.stack_top;
        c_.rip = 0;
        c_.rflags = 0x202;
        c_.mxcsr = r_.below(8) == 0 ? kMxcsrFtz : kMxcsrDefault;
        c_.image_base_host = env_.image;
        bump_ = 64; /* deixa os primeiros 64 B como lixo (ponteiro para "antes" do objeto) */
        out_addr_ = 0;
        out_len_ = 0;
        nseeds_ = 0;
    }

    /* ---- arena ---- */
    uint64_t base() const { return reinterpret_cast<uint64_t>(env_.arena); }
    uint64_t alloc(uint64_t n, uint64_t align = 16, uint64_t misalign = 0) {
        uint64_t p = (bump_ + align - 1) & ~(align - 1);
        p += misalign;
        if (p + n + 64 > kCaseArena) {
            std::fprintf(stderr, "poc20: arena do caso esgotada (%llu B)\n", static_cast<unsigned long long>(p + n));
            std::abort();
        }
        bump_ = p + n;
        return base() + p;
    }
    uint8_t *host(uint64_t addr) { return reinterpret_cast<uint8_t *>(addr); }
    void write(uint64_t addr, const void *p, size_t n) { std::memcpy(host(addr), p, n); }
    template <class T> void put(uint64_t addr, T v) { std::memcpy(host(addr), &v, sizeof v); }
    void put_f32(uint64_t addr, uint32_t bits) { put<uint32_t>(addr, bits); }
    void out_region(uint64_t addr, uint32_t len) {
        out_addr_ = addr;
        out_len_ = std::min(len, kOutMax);
    }
    uint64_t out_addr() const { return out_addr_; }
    uint32_t out_len() const { return out_len_; }

    /* Endereço host de um guest da imagem. */
    uint64_t img(uint64_t guest) const { return reinterpret_cast<uint64_t>(env_.image) + (guest - kImageBase); }
    /* Semeia um global da imagem (mesmo endereço nos dois lados). */
    void seed(uint64_t guest, const void *p, size_t n) {
        std::memcpy(reinterpret_cast<void *>(img(guest)), p, n);
        seeds_[nseeds_++] = {guest, n};
    }
    void hash_seeds(Hasher &h) const {
        for (uint32_t i = 0; i < nseeds_; ++i) {
            h.u64(seeds_[i].guest);
            h.bytes(reinterpret_cast<const void *>(img(seeds_[i].guest)), seeds_[i].n);
        }
    }

    /* ---- argumentos ---- */
    /* 32 bits com os bits altos do registrador como lixo (o ABI não os define). */
    void arg32(unsigned reg, uint32_t v) { gpr(c_, reg) = (gpr(c_, reg) & 0xFFFFFFFF00000000ull) | v; }
    void arg64(unsigned reg, uint64_t v) { gpr(c_, reg) = v; }
    /* bool: 0/1 nos 32 bits baixos (como o clang passa), bits altos lixo. */
    void argbool(unsigned reg, bool v) { arg32(reg, v ? 1u : 0u); }
    void argf32(unsigned xmm, uint32_t bits) { c_.xmm[xmm].u32[0] = bits; } /* lanes altas: lixo */

    /* ---- strings ---- */
    /* Byte de string não nulo: letras (maiúsculas/minúsculas), dígitos, pontuação, bytes altos. */
    uint8_t str_byte() {
        const uint32_t k = r_.below(100);
        if (k < 35) return static_cast<uint8_t>('a' + r_.below(26));
        if (k < 60) return static_cast<uint8_t>('A' + r_.below(26));
        if (k < 70) return static_cast<uint8_t>('0' + r_.below(10));
        if (k < 80) {
            static constexpr char p[] = " _-./:@[]`{}~\\";
            return static_cast<uint8_t>(p[r_.below(sizeof p - 1)]);
        }
        if (k < 92) return static_cast<uint8_t>(0x80 + r_.below(0x80)); /* char com sinal negativo */
        return static_cast<uint8_t>(1 + r_.below(0x7F));
    }
    uint32_t str_len(uint32_t max) {
        const uint32_t k = r_.below(100);
        if (k < 8) return 0;
        if (k < 20) return 1 + r_.below(3);
        if (k < 85) return r_.below(std::min<uint32_t>(max, 40) + 1);
        return r_.below(max + 1);
    }
    /* String na arena com alinhamento aleatório; devolve endereço. */
    uint64_t cstr(uint32_t len, uint64_t misalign_max = 15) {
        const uint64_t a = alloc(len + 1, 16, r_.below(static_cast<uint32_t>(misalign_max + 1)));
        for (uint32_t i = 0; i < len; ++i) host(a)[i] = str_byte();
        host(a)[len] = 0;
        return a;
    }

private:
    struct Seed {
        uint64_t guest;
        size_t n;
    };
    const Env &env_;
    CpuCtx &c_;
    Rng r_;
    uint32_t idx_;
    uint64_t bump_ = 0;
    uint64_t out_addr_ = 0;
    uint32_t out_len_ = 0;
    Seed seeds_[4] = {};
    uint32_t nseeds_ = 0;
};

/* ---- geradores por função -------------------------------------------------------------------------- */
namespace genfn {

/* EA::StdC::FNV1_String8(const char*, uint32_t, CharCase) */
inline void fnv1_string8(Gen &g) {
    Rng &r = g.rng();
    g.arg64(RDI, g.cstr(g.str_len(120)));
    g.arg32(RSI, r.pct(40) ? 0x811C9DC5u : r.u32());
    g.arg32(RDX, r.pct(95) ? r.below(3) : r.u32()); /* kCharCaseAny/Lower/Upper; fora → devolve o hash */
}

/* EA::StdC::CRC32Reverse(const void*, size_t, uint32_t, bool) */
inline void crc32_reverse(Gen &g) {
    Rng &r = g.rng();
    const uint32_t n = r.pct(10) ? 0 : r.pct(70) ? r.below(64) : r.below(600);
    const uint64_t p = g.alloc(n ? n : 1, 16, r.below(16));
    for (uint32_t i = 0; i < n; ++i) g.host(p)[i] = static_cast<uint8_t>(r.u32());
    g.arg64(RDI, p);
    g.arg64(RSI, n);
    g.arg32(RDX, r.pct(40) ? 0xFFFFFFFFu : r.pct(10) ? 0u : r.u32());
    g.argbool(RCX, r.pct(50));
}

/* EA::StdC::Stricmp(const char*, const char*) */
inline void stricmp(Gen &g) {
    Rng &r = g.rng();
    const uint32_t la = g.str_len(80);
    uint64_t a = g.cstr(la);
    uint64_t b;
    const uint32_t mode = r.below(100);
    if (mode < 45) { /* igual a menos de caixa/um byte/um sufixo */
        const uint32_t lb = mode < 15 ? la : mode < 30 ? std::min<uint32_t>(la, r.below(la + 1)) : la + r.below(4);
        b = g.alloc(lb + 1, 16, r.below(16));
        for (uint32_t i = 0; i < lb; ++i) {
            uint8_t ch = i < la ? g.host(a)[i] : g.str_byte();
            if (ch >= 'a' && ch <= 'z' && r.pct(50)) ch = static_cast<uint8_t>(ch - 32);
            else if (ch >= 'A' && ch <= 'Z' && r.pct(50)) ch = static_cast<uint8_t>(ch + 32);
            if (r.pct(2)) ch = g.str_byte();
            g.host(b)[i] = ch;
        }
        g.host(b)[lb] = 0;
    } else {
        b = g.cstr(g.str_len(80));
    }
    if (r.pct(50)) std::swap(a, b);
    g.arg64(RDI, a);
    g.arg64(RSI, b);
}

/* EA::StdC::Strlen(const char*) — lê em palavras: alinhamentos 0..15 e NUL em toda posição. */
inline void strlen8(Gen &g) {
    Rng &r = g.rng();
    const uint32_t len = r.pct(30) ? r.below(17) : g.str_len(300);
    g.arg64(RDI, g.cstr(len, 15));
}

/* EA::StdC::I32toa(int, char*, int base) */
inline void i32toa(Gen &g) {
    Rng &r = g.rng();
    static constexpr uint32_t edge[] = {0u, 1u, 0xFFFFFFFFu, 0x80000000u, 0x7FFFFFFFu, 9u, 10u, 35u, 36u, 0x80000001u};
    const uint32_t v = r.pct(15) ? edge[r.below(10)] : r.pct(40) ? static_cast<uint32_t>(r.range(-100000, 100000)) : r.u32();
    const uint32_t k = r.below(100);
    const uint32_t radix = k < 40 ? 10u : k < 55 ? 16u : k < 65 ? 2u : k < 70 ? 36u : k < 75 ? 8u : 2 + r.below(35);
    const uint64_t buf = g.alloc(48, 16, r.below(8));
    g.arg32(RDI, v);
    g.arg64(RSI, buf);
    g.arg32(RDX, radix);
    g.out_region(buf, 48);
}

/* ---- SP::cPropertyList ---------------------------------------------------------------------------
 * Layout usado (lido do código de cPropertyList::GetProperty/HasProperty/GetParent):
 *   +0x00 vptr → __ZTVN2SP13cPropertyListE + 0x10 (0x100f65220; slot 8 HasProperty, slot 10
 *                GetProperty(uint)), +0x20/+0x28/+0x30 eastl::vector<pair<uint32, EA::Variant>>
 *                (begin/end/capacity, elementos de 48 B ordenados pela chave), +0x40
 *                AutoRefCount<cPropertyList> pai.
 * O pai é chamado VIRTUALMENTE (call [vptr+0x50]/[vptr+0x40]): no verificador arm64 isso passa
 * pelo sc_dispatch (D4) até a função levantada. */
inline constexpr uint64_t kPropListVtableGuest = 0x100f65220ull;
inline constexpr uint64_t kPropListSize = 0x60;

struct PropLists {
    uint64_t list[4];
    uint32_t keys[4][48];
    uint32_t nkeys[4];
    uint32_t depth;
};

inline void build_proplists(Gen &g, PropLists &pl, uint32_t max_depth) {
    Rng &r = g.rng();
    pl.depth = 1 + r.below(max_depth);
    for (uint32_t d = 0; d < pl.depth; ++d) pl.list[d] = g.alloc(kPropListSize, 16);
    for (uint32_t d = 0; d < pl.depth; ++d) {
        const uint64_t L = pl.list[d];
        uint32_t n = r.pct(10) ? 0 : r.pct(60) ? r.below(12) : r.below(48);
        uint32_t *k = pl.keys[d];
        /* chaves: às vezes densas (pequenas), às vezes aleatórias de 32 bits; únicas e ordenadas */
        const bool dense = r.pct(40);
        for (uint32_t i = 0; i < n; ++i) k[i] = dense ? r.below(64) : (r.pct(10) ? 0xFFFFFFF0u + r.below(16) : r.u32());
        std::sort(k, k + n);
        n = static_cast<uint32_t>(std::unique(k, k + n) - k);
        pl.nkeys[d] = n;
        uint64_t begin = 0, end = 0;
        if (n || r.pct(70)) {
            begin = g.alloc(48 * uint64_t(n ? n : 1), 16);
            end = begin + 48 * uint64_t(n);
            for (uint32_t i = 0; i < n; ++i) g.put<uint32_t>(begin + 48 * uint64_t(i), k[i]);
        }
        g.put<uint64_t>(L + 0x00, g.img(kPropListVtableGuest));
        g.put<uint64_t>(L + 0x20, begin);
        g.put<uint64_t>(L + 0x28, end);
        g.put<uint64_t>(L + 0x30, end);
        g.put<uint64_t>(L + 0x40, d + 1 < pl.depth ? pl.list[d + 1] : 0);
    }
}

inline uint32_t pick_prop_key(Gen &g, const PropLists &pl) {
    Rng &r = g.rng();
    const uint32_t d = r.below(pl.depth);
    const uint32_t n = pl.nkeys[d];
    const uint32_t k = r.below(100);
    if (n && k < 55) return pl.keys[d][r.below(n)];
    if (n && k < 75) return pl.keys[d][r.below(n)] + (r.pct(50) ? 1u : 0xFFFFFFFFu);
    if (k < 85) return r.below(70);
    if (k < 90) return r.pct(50) ? 0u : 0xFFFFFFFFu;
    return r.u32();
}

/* SP::cPropertyList::GetProperty(uint32_t) const — busca binária + pai virtual. */
inline void proplist_get(Gen &g) {
    PropLists pl;
    build_proplists(g, pl, 4);
    g.arg64(RDI, pl.list[0]);
    g.arg32(RSI, pick_prop_key(g, pl));
}
/* SP::cPropertyList::HasProperty(uint32_t) const */
inline void proplist_has(Gen &g) {
    PropLists pl;
    build_proplists(g, pl, 4);
    g.arg64(RDI, pl.list[0]);
    g.arg32(RSI, pick_prop_key(g, pl));
}
/* SP::DerivesFrom(const cPropertyList*, const cPropertyList*) — percorre a cadeia de pais. */
inline void derives_from(Gen &g) {
    Rng &r = g.rng();
    uint64_t chain[8];
    const uint32_t n = 1 + r.below(7);
    for (uint32_t i = 0; i < n; ++i) chain[i] = g.alloc(kPropListSize, 16);
    for (uint32_t i = 0; i < n; ++i) {
        g.put<uint64_t>(chain[i] + 0x00, g.img(kPropListVtableGuest));
        g.put<uint64_t>(chain[i] + 0x40, i + 1 < n ? chain[i + 1] : 0);
    }
    const uint64_t other = g.alloc(kPropListSize, 16);
    g.put<uint64_t>(other + 0x40, 0);
    const uint32_t k = r.below(100);
    const uint64_t a = k < 5 ? 0 : chain[0];
    uint64_t b;
    if (k < 60) b = chain[r.below(n)];
    else if (k < 80) b = other;
    else if (k < 90) b = 0;
    else b = chain[0] + 8 * (1 + r.below(4)); /* endereço "quase igual" */
    g.arg64(RDI, a);
    g.arg64(RSI, b);
}

/* SP::RGBToHSV(cSPColorRGB, float*, float*, float*) — cor por referência invisível (rdi). */
inline void rgb_to_hsv(Gen &g) {
    Rng &r = g.rng();
    const uint64_t c = g.alloc(12, 16);
    const uint32_t mode = r.below(100);
    for (int i = 0; i < 3; ++i) {
        uint32_t b;
        if (mode < 60) b = f32_frac_bits(r.range(0, 255), 8);       /* k/256 */
        else if (mode < 70) b = f32_frac_bits(r.range(0, 4) * 64, 8); /* tons repetidos (cinza, empates) */
        else if (mode < 90) b = gen_t_bits(r);
        else b = gen_f32_bits(r, 25);
        g.put_f32(c + 4 * i, b);
    }
    const uint64_t out = g.alloc(12, 16);
    g.arg64(RDI, c);
    g.arg64(RSI, r.pct(4) ? 0 : out);
    g.arg64(RDX, r.pct(4) ? 0 : out + 4);
    g.arg64(RCX, r.pct(4) ? 0 : out + 8);
    g.out_region(out, 12);
}

/* SP::RayIntersectsBox(const cSPVector3& orig, const cSPVector3& dir, const cSPBoundingBox&, float* t) */
inline void ray_box(Gen &g) {
    Rng &r = g.rng();
    const uint64_t o = g.alloc(12, 16), d = g.alloc(12, 16), box = g.alloc(24, 16), t = g.alloc(4, 16);
    for (int i = 0; i < 3; ++i) {
        g.put_f32(o + 4 * i, gen_coord_bits(r));
        g.put_f32(d + 4 * i, r.pct(8) ? (r.pct(50) ? 0u : 0x80000000u) : gen_coord_bits(r));
        int32_t lo = r.range(-64, 64), hi = r.range(-64, 64);
        if (r.pct(85) && lo > hi) std::swap(lo, hi); /* 15%: caixa invertida nesse eixo */
        g.put_f32(box + 4 * i, r.pct(5) ? gen_coord_bits(r) : f32_int_bits(lo));
        g.put_f32(box + 12 + 4 * i, f32_int_bits(hi));
    }
    g.arg64(RDI, o);
    g.arg64(RSI, d);
    g.arg64(RDX, box);
    g.arg64(RCX, t);
    g.out_region(t, 4);
}

/* ---- GB::cEcoCellRegion: eastl::vector de spans {int y, x0, x1} (12 B) ------------------------- */
inline uint64_t make_region(Gen &g, bool well_formed) {
    Rng &r = g.rng();
    const uint64_t reg = g.alloc(24, 16);
    const uint32_t n = r.pct(10) ? 0 : 1 + r.below(r.pct(70) ? 6 : 14);
    const uint64_t spans = g.alloc(12 * uint64_t(n ? n : 1), 4, 0);
    int32_t y = r.range(-6, 6);
    for (uint32_t i = 0; i < n; ++i) {
        int32_t x0 = r.range(-8, 16), x1 = x0 + r.range(1, 12);
        if (!well_formed && r.pct(15)) std::swap(x0, x1);
        if (!well_formed && r.pct(10)) x1 = x0;
        g.put<int32_t>(spans + 12 * i + 0, y);
        g.put<int32_t>(spans + 12 * i + 4, x0);
        g.put<int32_t>(spans + 12 * i + 8, x1);
        const uint32_t step = r.below(100);
        if (well_formed) y += step < 25 ? 0 : step < 85 ? 1 : 2;
        else y += step < 10 ? -1 : step < 30 ? 0 : 1;
    }
    /* mesma linha repetida precisa de spans em ordem e sem sobreposição se bem formada */
    if (well_formed) {
        for (uint32_t i = 1; i < n; ++i) {
            int32_t py, px1, cy, cx0, cx1;
            std::memcpy(&py, g.host(spans + 12 * (i - 1)), 4);
            std::memcpy(&px1, g.host(spans + 12 * (i - 1) + 8), 4);
            std::memcpy(&cy, g.host(spans + 12 * i), 4);
            std::memcpy(&cx0, g.host(spans + 12 * i + 4), 4);
            std::memcpy(&cx1, g.host(spans + 12 * i + 8), 4);
            if (cy == py && cx0 <= px1) {
                const int32_t w = cx1 - cx0;
                cx0 = px1 + 1 + r.range(0, 2);
                cx1 = cx0 + w;
                g.put<int32_t>(spans + 12 * i + 4, cx0);
                g.put<int32_t>(spans + 12 * i + 8, cx1);
            }
        }
    }
    const uint64_t b = (n || r.pct(50)) ? spans : 0; /* vazia: begin == end (nulos ou não) */
    g.put<uint64_t>(reg + 0, b);
    g.put<uint64_t>(reg + 8, b + 12 * uint64_t(n));
    g.put<uint64_t>(reg + 16, b + 12 * uint64_t(n));
    return reg;
}
/* GB::RegionsTouch(const cEcoCellRegion&, const cEcoCellRegion&) */
inline void regions_touch(Gen &g) {
    g.arg64(RDI, make_region(g, true));
    g.arg64(RSI, make_region(g, g.rng().pct(85)));
}
/* GB::RegionIsValid(const cEcoCellRegion&) */
inline void region_is_valid(Gen &g) { g.arg64(RDI, make_region(g, g.rng().pct(50))); }

/* ---- GB::cSplineRep: 3 eixos × 4 coeficientes float (48 B) -------------------------------------- */
inline uint64_t make_spline(Gen &g) {
    Rng &r = g.rng();
    const uint64_t s = g.alloc(48, 16);
    const uint32_t mode = r.below(100);
    for (int ax = 0; ax < 3; ++ax) {
        const uint32_t p0 = gen_coord_bits(r);
        for (int k = 0; k < 4; ++k) {
            uint32_t b;
            if (mode < 15) b = p0; /* degenerada (ponto) */
            else if (mode < 30) b = f32_int_bits(r.range(-4, 4) * (k + 1)); /* quase linear, inteira */
            else if (mode < 95) b = gen_coord_bits(r);
            else b = gen_f32_bits(r, 30);
            g.put_f32(s + 16 * ax + 4 * k, b);
        }
    }
    return s;
}
/* GB::Interpolate(const cSplineRep&, float) → cSPVector3 por sret (rdi) */
inline void spline_interpolate(Gen &g) {
    const uint64_t out = g.alloc(12, 16);
    g.arg64(RDI, out);
    g.arg64(RSI, make_spline(g));
    g.argf32(0, gen_t_bits(g.rng()));
    g.out_region(out, 12);
}
/* GB::FindBounds(const cSplineRep&, cSPVector3* mn, cSPVector3* mx) */
inline void spline_bounds(Gen &g) {
    const uint64_t out = g.alloc(24, 16);
    g.arg64(RDI, make_spline(g));
    g.arg64(RSI, out);
    g.arg64(RDX, out + 12);
    g.out_region(out, 24);
}
/* GB::IsLinear(const cSplineRep&, float tol) — devolve só `al` (bits altos de rax: lixo da entrada) */
inline void spline_is_linear(Gen &g) {
    Rng &r = g.rng();
    g.arg64(RDI, make_spline(g));
    g.argf32(0, r.pct(80) ? f32_frac_bits(r.range(0, 4096), r.range(0, 12)) : gen_f32_bits(r, 20));
}

/* (anonymous)::RotateSubRectPoint(int, cSPVector2, cSPVector2&) — jump table de 4 entradas. */
inline void rotate_subrect_point(Gen &g) {
    Rng &r = g.rng();
    const uint64_t in = g.alloc(8, 16), out = g.alloc(8, 16);
    g.put_f32(in, gen_t_bits(r));
    g.put_f32(in + 4, gen_t_bits(r));
    const uint32_t k = r.below(100);
    g.arg32(RDI, k < 90 ? r.below(4) : k < 95 ? 4 + r.below(8) : static_cast<uint32_t>(-1 - r.range(0, 5)));
    g.arg64(RSI, in);
    g.arg64(RDX, out);
    g.out_region(out, 8);
}

/* SP::SampleZH(float x, int order, const float* coeffs) — jump table (order-2 ∈ [0,5]).
 * kZH_Y_0..6 (__bss, preenchidos por __mod_init_func no jogo) são semeados com os valores reais
 * sqrt((2l+1)/4π) arredondados para float (constantes abaixo) e, em 1/4 dos casos, perturbados. */
inline constexpr uint64_t kZhYGuest = 0x1010f3a50ull;
inline constexpr uint32_t kZhY[7] = {0x3E906EBBu, 0x3EFA2A1Cu, 0x3F217B01u, 0x3F3F10F8u, 0x3F58A618u, 0x3F6F83A7u, 0x3F823092u};
inline void sample_zh(Gen &g) {
    Rng &r = g.rng();
    uint32_t y[7];
    for (int i = 0; i < 7; ++i) y[i] = r.pct(25) ? gen_coord_bits(r) : kZhY[i];
    g.seed(kZhYGuest, y, sizeof y);
    const uint64_t c = g.alloc(32, 16);
    for (int i = 0; i < 8; ++i) g.put_f32(c + 4 * i, r.pct(90) ? gen_coord_bits(r) : gen_f32_bits(r, 30));
    const uint32_t k = r.below(100);
    g.argf32(0, r.pct(85) ? f32_frac_bits(r.range(-1024, 1024), 10) : gen_f32_bits(r, 25));
    g.arg32(RDI, k < 85 ? 2 + r.below(6) : k < 92 ? r.below(2) : k < 96 ? 8 + r.below(4) : r.u32());
    g.arg64(RSI, c);
}

/* rw::math::vpu::Inverse(const Matrix44&, VecFloat& det) → Matrix44 por sret; SSE empacotado. */
inline void matrix_inverse(Gen &g) {
    Rng &r = g.rng();
    const uint64_t out = g.alloc(64, 16), m = g.alloc(64, 16), det = g.alloc(16, 16);
    const uint32_t mode = r.below(100);
    for (int i = 0; i < 16; ++i) {
        uint32_t b;
        const bool diag = (i % 5) == 0;
        if (mode < 20) b = diag ? f32_int_bits(r.range(1, 8)) : (r.pct(70) ? 0u : f32_frac_bits(r.range(-16, 16), 2));
        else if (mode < 30) b = f32_int_bits(r.range(-3, 3)); /* inteira, às vezes singular */
        else if (mode < 35) b = (i / 4 == 3) ? 0u : gen_coord_bits(r); /* linha nula → singular */
        else if (mode < 95) b = gen_coord_bits(r);
        else b = gen_f32_bits(r, 25);
        g.put_f32(m + 4 * i, b);
    }
    g.arg64(RDI, out);
    g.arg64(RSI, m);
    g.arg64(RDX, det);
    g.out_region(out, 64);
}

/* SC::cRoadManager::Extrapolate(const GB::cSplineRep&, float) const → cSPVector3 por sret */
inline void road_extrapolate(Gen &g) {
    const uint64_t out = g.alloc(12, 16);
    const uint64_t self = g.alloc(64, 16); /* this (não lido) */
    g.arg64(RDI, out);
    g.arg64(RSI, self);
    g.arg64(RDX, make_spline(g));
    Rng &r = g.rng();
    g.argf32(0, r.pct(70) ? gen_t_bits(r) : f32_frac_bits(r.range(-8192, 8192), 10));
    g.out_region(out, 12);
}

/* SPIDFromName(const char*) — hash de ID do jogo (tail call para FNV1_String8, minúsculas). */
inline void spid_from_name(Gen &g) {
    Rng &r = g.rng();
    uint64_t s;
    if (r.pct(40)) {
        static const char *const names[] = {"",           "a",          "Default",      "SimCity",     "GlassBox",
                                            "cEcoGame",   "PowerPlant", "WATER_TOWER",  "residential", "Road_Avenue",
                                            "UI_Toolbar", "kZH_Y_0",    "MaxisBuilding", "0x1234ABCD",  "\xC3\xA9lan"};
        const char *n = names[r.below(sizeof names / sizeof names[0])];
        const size_t len = std::strlen(n);
        s = g.alloc(len + 1, 16, r.below(8));
        g.write(s, n, len + 1);
        for (size_t i = 0; i < len; ++i)
            if (r.pct(20)) g.host(s)[i] = static_cast<uint8_t>(g.host(s)[i] ^ 0x20); /* troca caixa */
    } else {
        s = g.cstr(g.str_len(64));
    }
    g.arg64(RDI, s);
}

} // namespace genfn

/* ---- catálogo ---------------------------------------------------------------------------------------- */
struct FnDesc {
    uint64_t guest;
    uint32_t size;
    const char *group; /* "hash/str", "SP", "GB", "diversa" */
    const char *module;
    const char *mangled;
    const char *signature;
    void (*gen)(Gen &);
};

inline constexpr FnDesc kCatalog[] = {
    /* Hash / strings */
    {0x1001b5990, 176, "hash/str", "Core/UTFKernel", "__ZN2EA4StdC12FNV1_String8EPKcjNS0_8CharCaseE",
     "uint32_t EA::StdC::FNV1_String8(const char*, uint32_t, EA::StdC::CharCase)", genfn::fnv1_string8},
    {0x1001b5550, 272, "hash/str", "Core/UTFKernel", "__ZN2EA4StdC12CRC32ReverseEPKvmjb",
     "uint32_t EA::StdC::CRC32Reverse(const void*, size_t, uint32_t, bool)", genfn::crc32_reverse},
    {0x1001c9720, 96, "hash/str", "Core/UTFKernel", "__ZN2EA4StdC7StricmpEPKcS2_",
     "int EA::StdC::Stricmp(const char*, const char*)", genfn::stricmp},
    {0x1001c7330, 144, "hash/str", "Core/UTFKernel", "__ZN2EA4StdC6StrlenEPKc", "size_t EA::StdC::Strlen(const char*)",
     genfn::strlen8},
    {0x1001ca8f0, 48, "hash/str", "Core/UTFKernel", "__ZN2EA4StdC6I32toaEiPci", "char* EA::StdC::I32toa(int, char*, int)",
     genfn::i32toa},
    /* SP::cPropertyList / Spark */
    {0x1004a2130, 128, "SP", "Spark/SPLib", "__ZNK2SP13cPropertyList11GetPropertyEj",
     "const EA::Variant* SP::cPropertyList::GetProperty(uint32_t) const", genfn::proplist_get},
    {0x1004a2040, 112, "SP", "Spark/SPLib", "__ZNK2SP13cPropertyList11HasPropertyEj",
     "bool SP::cPropertyList::HasProperty(uint32_t) const", genfn::proplist_has},
    {0x1004a1c00, 64, "SP", "Spark/SPLib", "__ZN2SP11DerivesFromEPKNS_13cPropertyListES2_",
     "bool SP::DerivesFrom(const SP::cPropertyList*, const SP::cPropertyList*)", genfn::derives_from},
    {0x100481320, 352, "SP", "Spark/SPLib", "__ZN2SP8RGBToHSVE11cSPColorRGBPfS1_S1_",
     "void SP::RGBToHSV(cSPColorRGB, float*, float*, float*)", genfn::rgb_to_hsv},
    {0x1004971a0, 320, "SP", "Spark/SPLib", "__ZN2SP16RayIntersectsBoxERK10cSPVector3S2_RK14cSPBoundingBoxPf",
     "bool SP::RayIntersectsBox(const cSPVector3&, const cSPVector3&, const cSPBoundingBox&, float*)", genfn::ray_box},
    /* GlassBox / GBLib */
    {0x100395c10, 96, "GB", "GlassBox/GBLib", "__ZN2GB12RegionsTouchERKNS_14cEcoCellRegionES2_",
     "bool GB::RegionsTouch(const GB::cEcoCellRegion&, const GB::cEcoCellRegion&)", genfn::regions_touch},
    {0x100396230, 144, "GB", "GlassBox/GBLib", "__ZN2GB13RegionIsValidERKNS_14cEcoCellRegionE",
     "bool GB::RegionIsValid(const GB::cEcoCellRegion&)", genfn::region_is_valid},
    {0x100411b50, 224, "GB", "GlassBox/GBLib", "__ZN2GB11InterpolateERKNS_10cSplineRepEf",
     "cSPVector3 GB::Interpolate(const GB::cSplineRep&, float)", genfn::spline_interpolate},
    {0x1004148c0, 304, "GB", "GlassBox/GBLib", "__ZN2GB10FindBoundsERKNS_10cSplineRepEP10cSPVector3S4_",
     "void GB::FindBounds(const GB::cSplineRep&, cSPVector3*, cSPVector3*)", genfn::spline_bounds},
    {0x100414ca0, 224, "GB", "GlassBox/GBLib", "__ZN2GB8IsLinearERKNS_10cSplineRepEf",
     "bool GB::IsLinear(const GB::cSplineRep&, float)", genfn::spline_is_linear},
    /* Diversas */
    {0x100aee780, 128, "diversa", "SimCity/SCGraphics", "__ZN12_GLOBAL__N_118RotateSubRectPointEi10cSPVector2RS0_",
     "void (anonymous namespace)::RotateSubRectPoint(int, cSPVector2, cSPVector2&)", genfn::rotate_subrect_point},
    {0x1006f3450, 368, "diversa", "Spark/SPGraphics", "__ZN2SP8SampleZHEfiPKf", "float SP::SampleZH(float, int, const float*)",
     genfn::sample_zh},
    {0x100a9ad30, 560, "diversa", "SimCity/SCGraphics", "__ZN2rw4math3vpu7InverseERKNS1_8Matrix44ERNS1_8VecFloatE",
     "rw::math::vpu::Matrix44 rw::math::vpu::Inverse(const rw::math::vpu::Matrix44&, rw::math::vpu::VecFloat&)",
     genfn::matrix_inverse},
    {0x100ba3600, 112, "diversa", "SimCity/SCTransport", "__ZN2SC12cRoadManager11ExtrapolateERKN2GB10cSplineRepEf",
     "cSPVector3 SC::cRoadManager::Extrapolate(const GB::cSplineRep&, float)", genfn::road_extrapolate},
    {0x10000c540, 32, "diversa", "SimCity/SCTerrain", "__Z12SPIDFromNamePKc", "uint32_t SPIDFromName(const char*)",
     genfn::spid_from_name},
};
inline constexpr uint32_t kNumFns = sizeof kCatalog / sizeof kCatalog[0];
static_assert(kNumFns == 20, "PoC da Fase 2: 20 funções");

inline uint64_t catalog_hash() {
    Hasher h;
    for (const FnDesc &f : kCatalog) {
        h.u64(f.guest);
        h.bytes(f.mangled, std::strlen(f.mangled));
    }
    h.u64(kCases);
    h.u64(kFileVersion);
    return h.done();
}

/* Monta o caso (fn, idx): reset + gerador. Devolve o input_hash. */
inline uint64_t make_case(const Env &env, CpuCtx &c, uint32_t fn, uint32_t idx, Gen &g) {
    g.reset();
    kCatalog[fn].gen(g);
    c.rip = reinterpret_cast<uint64_t>(env.image) + (kCatalog[fn].guest - kImageBase);
    Hasher h;
    for (unsigned i = 0; i < 16; ++i) h.u64(gpr(c, i));
    h.bytes(c.xmm, sizeof c.xmm);
    h.u64(c.mxcsr);
    h.bytes(env.arena, kCaseArena);
    g.hash_seeds(h);
    h.u64(g.out_addr());
    h.u64(g.out_len());
    (void)idx;
    return h.done();
}

/* Preenche o registro a partir do ctx de saída. `in` = ctx de entrada (para callee-saved). */
inline void collect(const Env &env, const CpuCtx &in, const CpuCtx &out, const Gen &g, uint64_t input_hash, Poc20Result &r) {
    std::memset(&r, 0, sizeof r);
    for (unsigned i = 0; i < 16; ++i) r.gpr[i] = gpr(out, i);
    std::memcpy(r.xmm0, &out.xmm[0], 16);
    std::memcpy(r.xmm1, &out.xmm[1], 16);
    Hasher hx;
    hx.bytes(out.xmm, sizeof out.xmm);
    r.xmm_hash = hx.done();
    Hasher ha;
    ha.bytes(env.arena, kCaseArena);
    r.arena_hash = ha.done();
    r.input_hash = input_hash;
    r.out_len = g.out_len();
    if (r.out_len) std::memcpy(r.out, reinterpret_cast<const void *>(g.out_addr()), r.out_len);
    bool cs = true;
    for (unsigned k : kCalleeSaved) cs &= gpr(in, k) == gpr(out, k);
    r.status = (cs ? kStatusCalleeSavedOk : 0) | (out.rsp == env.stack_top ? kStatusRspOk : 0);
}

} // namespace poc20

#endif /* SC_POC20_COMMON_H */
