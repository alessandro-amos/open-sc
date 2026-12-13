/*
 * sc_insn_harness.h — núcleo portátil do teste diferencial por instrução da Fase 2 (D2).
 *
 * Compartilhado, sem dependência do runtime, por:
 *   - runtime/tools/sc_insn_ref.cpp    (runner de referência x86_64: Linux Intel na CI, macOS sob
 *                                       Rosetta 2 localmente) → out/phase2/ref_vectors.bin
 *   - runtime/tools/sc_insn_verify.cpp (verificador arm64 dos wrappers de lifted_insns.cpp)
 *
 * Conteúdo:
 *   1. leitor de out/phase2/insn_cases.bin (emitido por `sc-recomp emit-insn-tests`, little-endian;
 *      layout espelhado de crates/sc-recomp/src/lift/insn_tests.rs);
 *   2. gerador DETERMINÍSTICO das N entradas de cada forma (splitmix64 com semente fixa + bateria
 *      de borda: 0, 1, -1, INT8/16/32/64_MIN/MAX, 0x80000000, contagens de shift 0,1,7,8,15,16,
 *      31,32,63,64,255, floats ±0, ±FLT_MIN, (1−2⁻²⁴)·FLT_MIN, (2²⁵−1)·2⁻¹⁵¹, subnormais, ±inf,
 *      QNaN, SNaN, ±DBL_MIN, offsets desalinhados 0..15 cruzando 16 B, MXCSR 0x1F80/0x9F80 nas
 *      formas SSE). Só aritmética inteira: o mesmo vetor nasce idêntico em x86_64 e arm64; o hash
 *      FNV-1a de cada entrada vai no ref_vectors.bin e o verificador confere;
 *   3. formato do ref_vectors.bin (saída como delta da entrada, por forma, com checksum).
 */
#ifndef SC_INSN_HARNESS_H
#define SC_INSN_HARNESS_H

#include <cerrno>
#include <cinttypes>
#include <cstdint>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include <sys/mman.h>

namespace sci {

inline constexpr char kCasesMagic[8] = {'S', 'C', 'I', 'N', 'S', 'N', 'C', '1'};
inline constexpr char kRefMagic[8] = {'S', 'C', 'I', 'N', 'S', 'N', 'R', '1'};
inline constexpr uint32_t kCasesVersion = 1;
inline constexpr uint32_t kRefVersion = 1;
inline constexpr uint32_t kWin = 1024; /* tamanho da janela scratch comparada */
inline constexpr uint64_t kGuestBase = 0x100000000ull;

enum Class : uint8_t { DATA = 0, JCC = 1, JMP_REL = 2, JMP_IND = 3, CALL_REL = 4, CALL_IND = 5, RET = 6, UD2 = 7 };
inline const char *class_name(uint8_t c) {
    static const char *n[] = {"dados", "jcc", "jmp", "jmp-indireto", "call", "call-indireto", "ret", "ud2"};
    return c < 8 ? n[c] : "?";
}
enum FpOp : uint8_t { FP_NONE = 0, FP_ADD, FP_SUB, FP_MUL, FP_DIV, FP_CMP, FP_CVT_SS2SD, FP_CVT_SD2SS, FP_CVT_SI2SS, FP_MOVE };
enum Lane : uint8_t { L_INT = 0, L_F32 = 1, L_F64 = 2 };
enum MemK : uint8_t { M_NONE = 0, M_ACCESS = 1, M_NOACCESS = 2 };
enum OpK : uint8_t { O_NONE = 0, O_GPR = 1, O_XMM = 2, O_MEM = 3, O_IMM = 4 };
enum ShiftK : uint8_t { S_NONE = 0, S_IMM = 1, S_CL = 2 };
inline constexpr uint8_t kRegNone = 0xFF;

/* Flags de status: bits do conjunto de 6 (CF PF AF ZF SF OF, como liveness.rs) → bits RFLAGS. */
inline constexpr uint64_t RF_CF = 1u << 0, RF_PF = 1u << 2, RF_AF = 1u << 4, RF_ZF = 1u << 6, RF_SF = 1u << 7, RF_OF = 1u << 11;
inline constexpr uint64_t RF_STATUS = RF_CF | RF_PF | RF_AF | RF_ZF | RF_SF | RF_OF;
inline uint64_t flags6_to_rflags(uint8_t f) {
    return ((f & 1) ? RF_CF : 0) | ((f & 2) ? RF_PF : 0) | ((f & 4) ? RF_AF : 0) | ((f & 8) ? RF_ZF : 0) | ((f & 16) ? RF_SF : 0) |
           ((f & 32) ? RF_OF : 0);
}

inline const char *gpr_name(unsigned i) {
    static const char *n[16] = {"rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi",
                                "r8",  "r9",  "r10", "r11", "r12", "r13", "r14", "r15"};
    return i < 16 ? n[i] : "?";
}

struct OpLoc {
    uint8_t kind = 0, reg = 0, size = 0, high8 = 0;
};

struct Variant {
    uint32_t form = 0, slot_off = 0, next_off = 0, taken_off = 0;
    uint8_t len = 0, cls = 0, xmm_form = 0, fp_op = 0, lane = 0, packed = 0, uses_stack = 0, real = 0;
    uint8_t mem_kind = 0, mem_rip = 0, mem_base = kRegNone, mem_index = kRegNone, mem_scale = 1, mem_size = 0, mem_align = 1,
            nops = 0;
    int64_t mem_disp = 0;
    uint32_t mem_rip_off = 0;
    uint8_t shift_kind = 0, shift_count = 0, opsize = 0, undefined = 0, modified = 0, rotate = 0;
    OpLoc ops[3];
    uint64_t imm = 0;
    uint8_t bytes[16] = {};
    std::string disasm, symbol;
};

struct Form {
    uint32_t first = 0, count = 0;
    uint8_t cls = 0, xmm_form = 0;
    uint64_t total = 0;
    std::string name;
};

inline uint64_t fnv1a(const void *data, size_t n, uint64_t h = 0xcbf29ce484222325ull) {
    const uint8_t *p = static_cast<const uint8_t *>(data);
    for (size_t i = 0; i < n; ++i) {
        h ^= p[i];
        h *= 0x00000100000001b3ull;
    }
    return h;
}

inline bool read_file(const char *path, std::vector<uint8_t> &out, std::string *err) {
    std::FILE *f = std::fopen(path, "rb");
    if (!f) {
        if (err) *err = std::string("não abriu ") + path + ": " + std::strerror(errno);
        return false;
    }
    out.clear();
    uint8_t buf[1 << 16];
    size_t n;
    while ((n = std::fread(buf, 1, sizeof buf, f)) > 0) out.insert(out.end(), buf, buf + n);
    std::fclose(f);
    return true;
}

/* Leitor little-endian com checagem de limites. */
struct Reader {
    const uint8_t *p, *end;
    bool ok = true;
    bool need(size_t n) {
        if (!ok || static_cast<size_t>(end - p) < n) ok = false;
        return ok;
    }
    template <class T>
    T get() {
        T v{};
        if (!need(sizeof(T))) return v;
        std::memcpy(&v, p, sizeof(T)); /* host little-endian (x86_64 e arm64) */
        p += sizeof(T);
        return v;
    }
    uint8_t u8() { return get<uint8_t>(); }
    uint16_t u16() { return get<uint16_t>(); }
    uint32_t u32() { return get<uint32_t>(); }
    uint64_t u64() { return get<uint64_t>(); }
    std::string str() {
        const uint16_t n = u16();
        if (!need(n)) return {};
        std::string s(reinterpret_cast<const char *>(p), n);
        p += n;
        return s;
    }
    void bytes(void *dst, size_t n) {
        if (!need(n)) return;
        std::memcpy(dst, p, n);
        p += n;
    }
};

struct Cases {
    uint32_t n_forms = 0, n_variants = 0, n_vectors = 0;
    uint64_t region_base = 0;
    uint32_t region_size = 0;
    uint32_t ctx_off = 0, stub_off = 0, win_page_off = 0, win_off = 0, win_size = 0, data_lo = 0, data_hi = 0, stack_lo = 0,
             stack_hi = 0, slot_off = 0, slot_size = 0, land2 = 0, land3 = 0;
    uint64_t guest_base = 0, seed = 0;
    std::vector<Form> forms;
    std::vector<Variant> variants;
    uint64_t file_hash = 0;

    uint64_t win_addr() const { return region_base + win_off; }

    bool load(const char *path, std::string *err) {
        std::vector<uint8_t> buf;
        if (!read_file(path, buf, err)) return false;
        file_hash = fnv1a(buf.data(), buf.size());
        Reader r{buf.data(), buf.data() + buf.size()};
        char magic[8];
        r.bytes(magic, 8);
        if (!r.ok || std::memcmp(magic, kCasesMagic, 8) != 0) return fail(err, "magic de insn_cases.bin");
        if (r.u32() != kCasesVersion) return fail(err, "versão de insn_cases.bin");
        n_forms = r.u32();
        n_variants = r.u32();
        n_vectors = r.u32();
        region_base = r.u64();
        region_size = r.u32();
        uint32_t *lay[] = {&ctx_off, &stub_off, &win_page_off, &win_off, &win_size, &data_lo, &data_hi,
                           &stack_lo, &stack_hi, &slot_off, &slot_size, &land2, &land3};
        for (uint32_t *x : lay) *x = r.u32();
        guest_base = r.u64();
        seed = r.u64();
        if (!r.ok) return fail(err, "header truncado");
        if (win_size != kWin || guest_base != kGuestBase) return fail(err, "layout incompatível com o harness (janela/guest_base)");
        forms.resize(n_forms);
        for (Form &f : forms) {
            f.first = r.u32();
            f.count = r.u32();
            f.cls = r.u8();
            f.xmm_form = r.u8();
            (void)r.u16();
            f.total = r.u64();
            f.name = r.str();
        }
        variants.resize(n_variants);
        for (Variant &v : variants) {
            v.form = r.u32();
            v.slot_off = r.u32();
            v.next_off = r.u32();
            v.taken_off = r.u32();
            v.len = r.u8();
            v.cls = r.u8();
            v.xmm_form = r.u8();
            v.fp_op = r.u8();
            v.lane = r.u8();
            v.packed = r.u8();
            v.uses_stack = r.u8();
            v.real = r.u8();
            v.mem_kind = r.u8();
            v.mem_rip = r.u8();
            v.mem_base = r.u8();
            v.mem_index = r.u8();
            v.mem_scale = r.u8();
            v.mem_size = r.u8();
            v.mem_align = r.u8();
            v.nops = r.u8();
            v.mem_disp = static_cast<int64_t>(r.u64());
            v.mem_rip_off = r.u32();
            (void)r.u32();
            v.shift_kind = r.u8();
            v.shift_count = r.u8();
            v.opsize = r.u8();
            v.undefined = r.u8();
            v.modified = r.u8();
            v.rotate = r.u8();
            (void)r.u8();
            (void)r.u8();
            for (OpLoc &o : v.ops) {
                o.kind = r.u8();
                o.reg = r.u8();
                o.size = r.u8();
                o.high8 = r.u8();
            }
            v.imm = r.u64();
            r.bytes(v.bytes, 16);
            v.disasm = r.str();
            v.symbol = r.str();
        }
        if (!r.ok || r.p != r.end) return fail(err, "insn_cases.bin truncado ou com sobra");
        for (uint32_t i = 0; i < n_forms; ++i) {
            const Form &f = forms[i];
            if (f.count == 0 || f.first + f.count > n_variants) return fail(err, "faixa de variantes inválida");
            for (uint32_t k = 0; k < f.count; ++k)
                if (variants[f.first + k].form != i) return fail(err, "variante fora da forma");
        }
        return true;
    }

private:
    static bool fail(std::string *err, const char *m) {
        if (err) *err = m;
        return false;
    }
};

/* ---- estado guest comparado ------------------------------------------------------------------ */

struct State {
    uint64_t gpr[16];
    uint64_t rflags;
    uint32_t mxcsr;
    uint32_t pad;
    uint8_t xmm[16][16];
    uint8_t mem[kWin];
};

inline uint64_t hash_state(const State &s) {
    uint64_t h = fnv1a(s.gpr, sizeof s.gpr);
    h = fnv1a(&s.rflags, 8, h);
    h = fnv1a(&s.mxcsr, 4, h);
    h = fnv1a(s.xmm, sizeof s.xmm, h);
    return fnv1a(s.mem, sizeof s.mem, h);
}

/* Saída de uma execução. rip_off: offset (de region_base) onde a execução pousou; em armadilha,
 * o da instrução que armou. */
struct Out {
    State st;
    uint32_t rip_off = 0;
    uint8_t trap = 0;
};

/* ---- PRNG -------------------------------------------------------------------------------------- */

struct Rng {
    uint64_t s;
    explicit Rng(uint64_t seed) : s(seed) {}
    uint64_t next() {
        s += 0x9E3779B97F4A7C15ull;
        uint64_t z = s;
        z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9ull;
        z = (z ^ (z >> 27)) * 0x94D049BB133111EBull;
        return z ^ (z >> 31);
    }
    uint64_t below(uint64_t n) { return next() % n; }
    bool chance(unsigned pct) { return below(100) < pct; }
};

inline uint64_t vector_seed(uint64_t seed, uint32_t form, uint32_t vec) {
    Rng r(seed ^ (uint64_t(form) * 0x9E3779B97F4A7C15ull) ^ (uint64_t(vec) * 0xD1B54A32D192ED03ull));
    r.next();
    return r.next();
}

/* ---- bateria de borda -------------------------------------------------------------------------- */

inline constexpr uint8_t kShiftEdges[11] = {0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 255};

inline const uint64_t kIntEdges[] = {
    0,
    1,
    2,
    ~0ull,
    0xFFFFFFFFFFFFFFFEull,
    0x7F,
    0x80,
    0xFF,
    0x7FFF,
    0x8000,
    0xFFFF,
    0x7FFFFFFF,
    0x80000000,
    0xFFFFFFFF,
    0x80000001,
    0x100000000ull,
    0x7FFFFFFFFFFFFFFFull,
    0x8000000000000000ull,
    0x8000000000000001ull,
    0xFFFFFFFFFFFFFF80ull, /* INT8_MIN */
    0xFFFFFFFFFFFF8000ull, /* INT16_MIN */
    0xFFFFFFFF80000000ull, /* INT32_MIN */
    0x0000000000000100ull,
    0x00000000000000FEull,
    0x5555555555555555ull,
    0xAAAAAAAAAAAAAAAAull,
};

/* Valor de `w` bytes com borda do próprio tamanho (MIN/MAX/±1...) e bits altos aleatórios. */
inline uint64_t sized_edge(Rng &r, unsigned w) {
    const unsigned bits = w * 8;
    const uint64_t mask = bits >= 64 ? ~0ull : ((1ull << bits) - 1);
    const uint64_t min = 1ull << (bits - 1), max = min - 1;
    const uint64_t cand[] = {0, 1, 2, mask, mask - 1, min, max, min + 1, max - 1, 0x80 & mask, 0x7F & mask, 0x55 & mask};
    const uint64_t lo = cand[r.below(sizeof cand / sizeof cand[0])];
    const uint64_t hi = r.chance(50) ? 0 : r.next();
    return (hi & ~mask) | lo;
}

inline uint64_t rand_int(Rng &r) {
    const uint64_t k = r.below(100);
    if (k < 30) return kIntEdges[r.below(sizeof kIntEdges / sizeof kIntEdges[0])];
    if (k < 40) return kShiftEdges[r.below(11)] | (r.chance(30) ? (r.next() & ~0xFFull) : 0);
    if (k < 55) return static_cast<uint64_t>(static_cast<int64_t>(r.below(65)) - 32);
    if (k < 75) {
        const uint64_t v = r.next();
        switch (r.below(6)) {
        case 0: return v & 0xFF;
        case 1: return v & 0xFFFF;
        case 2: return v & 0xFFFFFFFF;
        case 3: return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int8_t>(v)));
        case 4: return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int16_t>(v)));
        default: return static_cast<uint64_t>(static_cast<int64_t>(static_cast<int32_t>(v)));
        }
    }
    return r.next();
}

inline const uint32_t kF32Edges[] = {
    0x00000000, 0x80000000, /* ±0 */
    0x00800000, 0x80800000, /* ±FLT_MIN */
    0x007FFFFF, 0x807FFFFF, /* maior subnormal */
    0x00000001, 0x80000001, /* menor subnormal */
    0x00400000, 0x00000400, 0x00FFFFFF, 0x01000000, 0x00800001,
    0x7F800000, 0xFF800000, /* ±inf */
    0x7FC00000, 0xFFC00000, 0x7FC12345, 0xFFE00001, /* QNaN */
    0x7F800001, 0x7FA00000, 0xFF800001, 0x7FBFFFFF, /* SNaN */
    0x3F800000, 0xBF800000, 0x3F7FFFFF, 0xBF7FFFFF, /* ±1, ±(1−2⁻²⁴) */
    0x7F7FFFFF, 0xFF7FFFFF, /* ±FLT_MAX */
    0x4B800000, 0x4B800001, 0x4F000000, 0xCF000000, 0x5F000000, 0xDF000000, 0x4EFFFFFF,
    0x3F000000, 0x3FC00000, 0x40200000, 0xBFC00000, /* 0.5, 1.5, 2.5, −1.5 */
    0x1F612000, 0x20918E00, /* 1801·2⁻⁷⁵, 18631·2⁻⁷⁶: produto = (2²⁵−1)·2⁻¹⁵¹ */
    0x3F7FFFFE, 0x3F800001, 0x40000000, 0x3E800000,
};

inline const uint64_t kF64Edges[] = {
    0x0000000000000000ull, 0x8000000000000000ull, /* ±0 */
    0x0010000000000000ull, 0x8010000000000000ull, /* ±DBL_MIN */
    0x000FFFFFFFFFFFFFull, 0x800FFFFFFFFFFFFFull, /* maior subnormal */
    0x0000000000000001ull, 0x8000000000000001ull, 0x0008000000000000ull,
    0x7FF0000000000000ull, 0xFFF0000000000000ull, /* ±inf */
    0x7FF8000000000000ull, 0xFFF8000000000000ull, 0x7FF8000012345678ull, 0xFFFC000000000001ull, /* QNaN */
    0x7FF0000000000001ull, 0x7FF4000000000000ull, 0xFFF0000000000001ull, 0x7FF7FFFFFFFFFFFFull, /* SNaN */
    0x3FF0000000000000ull, 0xBFF0000000000000ull, 0x3FEFFFFFFFFFFFFFull, 0x3FF0000000000001ull,
    0x7FEFFFFFFFFFFFFFull, 0xFFEFFFFFFFFFFFFFull, /* ±DBL_MAX */
    0x3FE0000000000000ull, 0x3FF8000000000000ull, 0x4004000000000000ull,
    /* em torno de FLT_MIN / FLT_MAX (cvtsd2ss): */
    0x3810000000000000ull, 0xB810000000000000ull, /* ±FLT_MIN */
    0x380FFFFFE0000000ull, 0xB80FFFFFE0000000ull, /* ±(1−2⁻²⁴)·FLT_MIN */
    0x380FFFFFF0000000ull, 0x380FFFFFF0000001ull, 0x380FFFFFEFFFFFFFull, /* (1−2⁻²⁵)·FLT_MIN ± ulp */
    0x36A0000000000000ull, 0x3690000000000000ull, 0x36A8000000000000ull, /* subnormais float (2⁻¹⁴⁹...) */
    0x47EFFFFFE0000000ull, 0x47EFFFFFF0000000ull, 0x47F0000000000000ull, 0xC7EFFFFFF0000000ull, /* FLT_MAX, meio, 2¹²⁸ */
    0x41E0000000000000ull, 0xC1E0000000000000ull, 0x43E0000000000000ull, /* 2³¹, −2³¹, 2⁶³ */
};

inline uint32_t rand_f32(Rng &r) {
    const uint64_t k = r.below(100);
    const uint32_t sign = r.chance(50) ? 0x80000000u : 0;
    const uint32_t mant = static_cast<uint32_t>(r.next()) & 0x7FFFFFu;
    if (k < 30) return kF32Edges[r.below(sizeof kF32Edges / sizeof kF32Edges[0])];
    if (k < 45) return sign | mant;                                                           /* subnormal */
    if (k < 58) return sign | (static_cast<uint32_t>(1 + r.below(3)) << 23) | mant;           /* normal mínimo */
    if (k < 90) return sign | (static_cast<uint32_t>(100 + r.below(55)) << 23) | mant;        /* ordinário */
    return static_cast<uint32_t>(r.next());
}
inline uint64_t rand_f64(Rng &r) {
    const uint64_t k = r.below(100);
    const uint64_t sign = r.chance(50) ? 0x8000000000000000ull : 0;
    const uint64_t mant = r.next() & 0x000FFFFFFFFFFFFFull;
    if (k < 30) return kF64Edges[r.below(sizeof kF64Edges / sizeof kF64Edges[0])];
    if (k < 42) return sign | mant;
    if (k < 54) return sign | (static_cast<uint64_t>(1 + r.below(3)) << 52) | mant;
    if (k < 62) return sign | (static_cast<uint64_t>(0x37E + r.below(6)) << 52) | mant; /* faixa de FLT_MIN */
    if (k < 90) return sign | (static_cast<uint64_t>(1000 + r.below(48)) << 52) | mant;
    return r.next();
}

/* Par (a, b) para a op b com bias em resultados perto do limiar de tininess (FTZ, D2). */
inline void f32_pair(Rng &r, uint8_t op, uint32_t &a, uint32_t &b) {
    static const uint32_t pairs[][2] = {
        {0x3F7FFFFF, 0x00800000}, /* (1−2⁻²⁴)·FLT_MIN → 0 com FTZ */
        {0x1F612000, 0x20918E00}, /* (2²⁵−1)·2⁻¹⁵¹ → FLT_MIN (empate, par) */
        {0x00800000, 0x3F7FFFFF}, {0x3F000000, 0x00800001}, {0x00800000, 0x3F000000}, {0x7F800000, 0x00000000},
        {0x7F800000, 0x7F800000}, {0x00000000, 0x00000000}, {0x7FC00001, 0x7F800001}, {0x7F800001, 0x7FC00001},
        {0x00800000, 0x80000001}, {0x00800001, 0x00800000}, {0x80800000, 0x00000001}, {0x3F800000, 0x33800000},
    };
    const uint32_t sa = r.chance(50) ? 0x80000000u : 0, sb = r.chance(50) ? 0x80000000u : 0;
    const uint32_t ma = static_cast<uint32_t>(r.next()) & 0x7FFFFFu, mb = static_cast<uint32_t>(r.next()) & 0x7FFFFFu;
    switch (r.below(10)) {
    case 0:
    case 1:
    case 2: a = rand_f32(r); b = rand_f32(r); return;
    case 3: {
        const auto &p = pairs[r.below(sizeof pairs / sizeof pairs[0])];
        a = p[0] ^ sa;
        b = p[1] ^ sb;
        return;
    }
    case 4:
    case 5: {
        if (op == FP_MUL || op == FP_DIV) {
            const int d = static_cast<int>(r.below(5)) - 2;
            int ea, eb;
            if (op == FP_MUL) {
                ea = 2 + static_cast<int>(r.below(124));
                eb = 128 - ea + d; /* (ea−127)+(eb−127) ≈ −126 */
            } else {
                ea = 1 + static_cast<int>(r.below(127));
                eb = ea + 126 + d; /* (ea−127)−(eb−127) ≈ −126 */
            }
            if (eb < 0) eb = 0;
            if (eb > 254) eb = 254;
            a = sa | (static_cast<uint32_t>(ea) << 23) | ma;
            b = sb | (static_cast<uint32_t>(eb) << 23) | mb;
        } else {
            a = sa | (static_cast<uint32_t>(r.below(3)) << 23) | ma;
            b = sb | (static_cast<uint32_t>(r.below(3)) << 23) | mb;
        }
        return;
    }
    case 6: {
        a = rand_f32(r);
        const uint64_t k = r.below(4);
        b = k == 0 ? a : k == 1 ? (a ^ 0x80000000u) : k == 2 ? a + 1 : a - 1;
        return;
    }
    default:
        a = sa | (static_cast<uint32_t>(100 + r.below(55)) << 23) | ma;
        b = sb | (static_cast<uint32_t>(100 + r.below(55)) << 23) | mb;
        return;
    }
}
inline void f64_pair(Rng &r, uint8_t op, uint64_t &a, uint64_t &b) {
    const uint64_t sa = r.chance(50) ? 0x8000000000000000ull : 0, sb = r.chance(50) ? 0x8000000000000000ull : 0;
    const uint64_t ma = r.next() & 0x000FFFFFFFFFFFFFull, mb = r.next() & 0x000FFFFFFFFFFFFFull;
    switch (r.below(10)) {
    case 0:
    case 1:
    case 2: a = rand_f64(r); b = rand_f64(r); return;
    case 3: {
        static const uint64_t pairs[][2] = {
            {0x3FEFFFFFFFFFFFFFull, 0x0010000000000000ull}, /* (1−2⁻⁵³)·DBL_MIN */
            {0x0010000000000000ull, 0x3FE0000000000000ull},
            {0x7FF0000000000000ull, 0x0000000000000000ull},
            {0x7FF0000000000000ull, 0x7FF0000000000000ull},
            {0x7FF8000000000001ull, 0x7FF0000000000001ull},
            {0x0010000000000001ull, 0x0010000000000000ull},
            {0x3FF0000000000000ull, 0x3CA0000000000000ull},
        };
        const auto &p = pairs[r.below(sizeof pairs / sizeof pairs[0])];
        a = p[0] ^ sa;
        b = p[1] ^ sb;
        return;
    }
    case 4:
    case 5: {
        if (op == FP_MUL || op == FP_DIV) {
            const int d = static_cast<int>(r.below(5)) - 2;
            int ea, eb;
            if (op == FP_MUL) {
                ea = 2 + static_cast<int>(r.below(1020));
                eb = 1024 - ea + d; /* (ea−1023)+(eb−1023) ≈ −1022 */
            } else {
                ea = 1 + static_cast<int>(r.below(1023));
                eb = ea + 1022 + d;
            }
            if (eb < 0) eb = 0;
            if (eb > 2046) eb = 2046;
            a = sa | (static_cast<uint64_t>(ea) << 52) | ma;
            b = sb | (static_cast<uint64_t>(eb) << 52) | mb;
        } else {
            a = sa | (static_cast<uint64_t>(r.below(3)) << 52) | ma;
            b = sb | (static_cast<uint64_t>(r.below(3)) << 52) | mb;
        }
        return;
    }
    case 6: {
        a = rand_f64(r);
        const uint64_t k = r.below(4);
        b = k == 0 ? a : k == 1 ? (a ^ 0x8000000000000000ull) : k == 2 ? a + 1 : a - 1;
        return;
    }
    default:
        a = sa | (static_cast<uint64_t>(1000 + r.below(48)) << 52) | ma;
        b = sb | (static_cast<uint64_t>(1000 + r.below(48)) << 52) | mb;
        return;
    }
}

/* Inteiro para cvtsi2ss: bordas + comprimentos de bits variados + empates de arredondamento. */
inline uint64_t cvt_int(Rng &r) {
    switch (r.below(4)) {
    case 0: return rand_int(r);
    case 1: {
        const unsigned n = 1 + static_cast<unsigned>(r.below(64));
        uint64_t v = n >= 64 ? r.next() : (r.next() & ((1ull << n) - 1)) | (1ull << (n - 1));
        return r.chance(30) ? (0 - v) : v;
    }
    case 2: { /* 2^n + 2^(n−24) (empate exato em float) ± 1 */
        const unsigned n = 24 + static_cast<unsigned>(r.below(39));
        uint64_t v = (1ull << n) + (1ull << (n - 24)) + (r.below(3) - 1);
        if (r.chance(20)) v |= 1ull << (n - 23);
        return r.chance(30) ? (0 - v) : v;
    }
    default: return r.next();
    }
}

/* ---- escrita no estado --------------------------------------------------------------------------- */

inline void put_le(uint8_t *p, uint64_t v, unsigned n) {
    for (unsigned i = 0; i < n; ++i) p[i] = static_cast<uint8_t>(v >> (8 * i));
}
inline uint64_t get_le(const uint8_t *p, unsigned n) {
    uint64_t v = 0;
    for (unsigned i = 0; i < n; ++i) v |= static_cast<uint64_t>(p[i]) << (8 * i);
    return v;
}
inline void set_gpr_part(State &s, const OpLoc &o, uint64_t v) {
    if (o.high8) {
        s.gpr[o.reg] = (s.gpr[o.reg] & ~0xFF00ull) | ((v & 0xFF) << 8);
        return;
    }
    const unsigned w = o.size;
    if (w >= 8) {
        s.gpr[o.reg] = v;
        return;
    }
    const uint64_t m = (1ull << (w * 8)) - 1;
    s.gpr[o.reg] = (s.gpr[o.reg] & ~m) | (v & m);
}
inline uint64_t get_gpr_part(const State &s, const OpLoc &o) {
    if (o.high8) return (s.gpr[o.reg] >> 8) & 0xFF;
    if (o.size >= 8) return s.gpr[o.reg];
    return s.gpr[o.reg] & ((1ull << (o.size * 8)) - 1);
}

[[noreturn]] inline void fatal(const char *fmt, const char *a = "", uint64_t b = 0) {
    std::fprintf(stderr, "sc_insn: ERRO FATAL: ");
    std::fprintf(stderr, fmt, a, b);
    std::fprintf(stderr, "\n");
    std::exit(70);
}

/* Gera a entrada `vec` da forma `form_idx`; devolve a variante usada. Determinístico. */
inline const Variant &make_input(const Cases &c, uint32_t form_idx, uint32_t vec, State &s) {
    const Form &f = c.forms[form_idx];
    const Variant &v = c.variants[f.first + vec % f.count];
    const uint32_t round = vec / f.count; /* vezes que esta variante já apareceu */
    Rng r(vector_seed(c.seed, form_idx, vec));
    std::memset(&s, 0, sizeof s);
    for (uint64_t &g : s.gpr) g = rand_int(r);
    s.rflags = 0x202;
    {
        const uint64_t bits = r.next();
        const uint64_t all[6] = {RF_CF, RF_PF, RF_AF, RF_ZF, RF_SF, RF_OF};
        for (int i = 0; i < 6; ++i)
            if ((bits >> i) & 1) s.rflags |= all[i];
    }
    /* D2: formas SSE com MXCSR 0x1F80 e 0x9F80 (FTZ), alternando a cada passagem da variante. */
    s.mxcsr = v.xmm_form ? ((round & 1) ? 0x9F80u : 0x1F80u) : 0x1F80u;
    for (auto &x : s.xmm) {
        const uint64_t k = r.below(4);
        for (int lane = 0; lane < 4; lane += (v.lane == L_F64 ? 2 : 1)) {
            if (k == 0 || !v.xmm_form) {
                put_le(x + 4 * lane, r.next(), v.lane == L_F64 ? 8 : 4);
            } else if (v.lane == L_F64) {
                put_le(x + 4 * lane, rand_f64(r), 8);
            } else {
                put_le(x + 4 * lane, rand_f32(r), 4);
            }
        }
    }
    for (uint32_t i = 0; i < kWin; i += 8) put_le(s.mem + i, r.next(), 8);

    bool fixed[16] = {};
    const uint64_t W = c.win_addr();
    /* 1. pilha (push/pop/call/ret): rsp na zona da pilha, 25% desalinhado. */
    if (v.uses_stack) {
        uint32_t off = c.stack_lo + static_cast<uint32_t>(r.below(c.stack_hi - c.stack_lo - 16));
        if (!r.chance(25)) off &= ~7u;
        s.gpr[4] = W + off;
        fixed[4] = true;
    }
    /* 2. operando de memória explícito com acesso: endereço efetivo dentro da janela. */
    uint32_t ea_off = UINT32_MAX;
    if (v.mem_kind == M_ACCESS) {
        if (v.mem_rip) {
            ea_off = v.mem_rip_off;
        } else {
            int64_t idx = 0;
            const bool stack_base = v.mem_base == 4 && v.uses_stack;
            if (v.mem_index != kRegNone) {
                idx = stack_base ? static_cast<int64_t>(r.below(8)) : static_cast<int64_t>(r.below(33)) - 16;
                s.gpr[v.mem_index] = static_cast<uint64_t>(idx);
                fixed[v.mem_index] = true;
            }
            const uint64_t scaled = static_cast<uint64_t>(idx) * v.mem_scale;
            if (stack_base) {
                const uint64_t ea = s.gpr[4] + static_cast<uint64_t>(v.mem_disp) + scaled;
                ea_off = static_cast<uint32_t>(ea - W);
            } else {
                const uint32_t size = v.mem_size;
                const uint32_t lines = (c.data_hi - c.data_lo - size - 16) / 16;
                const uint32_t line = c.data_lo + 16 * static_cast<uint32_t>(r.below(lines));
                uint32_t sub = 0;
                if (v.mem_align <= 1) sub = r.chance(50) ? static_cast<uint32_t>(r.below(16)) : (round % 16);
                ea_off = line + sub;
                s.gpr[v.mem_base] = W + ea_off - static_cast<uint64_t>(v.mem_disp) - scaled;
                fixed[v.mem_base] = true;
            }
        }
        if (ea_off > kWin - v.mem_size) fatal("endereço efetivo fora da janela (%s) off=%" PRIu64, v.disasm.c_str(), ea_off);
    }
    const auto unfixed = [&](const OpLoc &o) { return o.kind == O_GPR && !fixed[o.reg]; };

    /* 3. valores dos operandos. */
    if (v.fp_op == FP_NONE || v.fp_op == FP_MOVE) {
        for (unsigned i = 0; i < v.nops && i < 3; ++i) {
            const OpLoc &o = v.ops[i];
            const unsigned w = o.kind == O_MEM ? v.mem_size : (o.high8 ? 1 : o.size);
            if (unfixed(o) && r.chance(60)) set_gpr_part(s, o, sized_edge(r, w));
            if (o.kind == O_MEM && ea_off != UINT32_MAX && w <= 8 && r.chance(60)) put_le(s.mem + ea_off, sized_edge(r, w), w);
            if (o.kind == O_MEM && ea_off != UINT32_MAX && v.fp_op == FP_MOVE && r.chance(50)) {
                for (unsigned k = 0; k < w; k += (v.lane == L_F64 ? 8 : 4)) {
                    if (k + (v.lane == L_F64 ? 8 : 4) > w) break;
                    if (v.lane == L_F64) put_le(s.mem + ea_off + k, rand_f64(r), 8);
                    else put_le(s.mem + ea_off + k, rand_f32(r), 4);
                }
            }
        }
        /* igualdade forçada entre op0 e op1 (cmp a, a; test; sub → 0) */
        if (v.nops >= 2 && r.chance(12)) {
            const OpLoc &a = v.ops[0], &b = v.ops[1];
            const unsigned w = a.kind == O_MEM ? v.mem_size : (a.high8 ? 1 : a.size);
            uint64_t val = 0;
            bool have = false;
            if (a.kind == O_GPR) val = get_gpr_part(s, a), have = true;
            else if (a.kind == O_MEM && ea_off != UINT32_MAX && w <= 8) val = get_le(s.mem + ea_off, w), have = true;
            if (have) {
                if (unfixed(b)) set_gpr_part(s, b, val);
                else if (b.kind == O_MEM && ea_off != UINT32_MAX && w <= 8) put_le(s.mem + ea_off, val, w);
            }
        }
    } else {
        const OpLoc &d = v.ops[0], &src = v.ops[1];
        const unsigned lw = v.lane == L_F64 ? 8 : 4;
        const unsigned lanes = v.packed ? 16 / lw : 1;
        const auto put_src = [&](unsigned lane, uint64_t val, unsigned w) {
            if (src.kind == O_XMM) put_le(s.xmm[src.reg] + lane * w, val, w);
            else if (src.kind == O_MEM && ea_off != UINT32_MAX) put_le(s.mem + ea_off + lane * w, val, w);
            else if (unfixed(src)) set_gpr_part(s, src, val);
        };
        switch (v.fp_op) {
        case FP_ADD:
        case FP_SUB:
        case FP_MUL:
        case FP_DIV:
        case FP_CMP:
            for (unsigned l = 0; l < lanes; ++l) {
                uint64_t a, b;
                if (lw == 4) {
                    uint32_t a32, b32;
                    f32_pair(r, v.fp_op, a32, b32);
                    a = a32, b = b32;
                } else {
                    f64_pair(r, v.fp_op, a, b);
                }
                if (v.fp_op == FP_CMP && r.chance(15)) b = a;
                put_le(s.xmm[d.reg] + l * lw, a, lw);
                put_src(l, b, lw); /* se src == dst (mulss x, x), b sobrescreve a: a op a */
            }
            break;
        case FP_CVT_SS2SD: put_src(0, rand_f32(r), 4); break;
        case FP_CVT_SD2SS: put_src(0, rand_f64(r), 8); break;
        case FP_CVT_SI2SS: {
            const uint64_t iv = cvt_int(r);
            if (src.kind == O_MEM && ea_off != UINT32_MAX) put_le(s.mem + ea_off, iv, v.mem_size);
            else if (unfixed(src)) set_gpr_part(s, src, iv);
            break;
        }
        default: break;
        }
    }
    /* contagem de shift em CL: bateria de borda em 50% */
    if (v.shift_kind == S_CL && !fixed[1] && r.chance(50)) s.gpr[1] = (s.gpr[1] & ~0xFFull) | kShiftEdges[r.below(11)];

    /* 4. alvos de desvio indireto e endereço de retorno: pousos L2/L3 do slot. */
    const uint64_t target = c.region_base + v.slot_off + (r.chance(50) ? c.land2 : c.land3);
    if (v.cls == JMP_IND || v.cls == CALL_IND) {
        const OpLoc &o = v.ops[0];
        if (o.kind == O_GPR) {
            if (fixed[o.reg]) fatal("alvo indireto em registrador restrito (%s)", v.disasm.c_str());
            s.gpr[o.reg] = target;
        } else if (o.kind == O_MEM && ea_off != UINT32_MAX) {
            put_le(s.mem + ea_off, target, 8);
        } else {
            fatal("desvio indireto sem operando reconhecido (%s)", v.disasm.c_str());
        }
    }
    if (v.cls == RET) put_le(s.mem + (s.gpr[4] - W), target, 8);
    return v;
}

/* Máscara de RFLAGS comparada: flags de status menos as indefinidas pela Intel (iced-x86), exceto
 * quando a entrada as define: shift/rotate com contagem mascarada 0 (nada muda → compara tudo)
 * ou 1 (OF definida). */
inline uint64_t defined_mask(const Variant &v, const State &in) {
    uint8_t undef = v.undefined;
    if (v.shift_kind != S_NONE) {
        const unsigned count = v.shift_kind == S_IMM ? v.shift_count : static_cast<unsigned>(in.gpr[1] & 0xFF);
        const unsigned masked = count & (v.opsize == 8 ? 63u : 31u);
        if (masked == 0) undef = 0;
        else if (masked == 1) undef &= static_cast<uint8_t>(~32u);
    }
    return RF_STATUS & ~flags6_to_rflags(undef);
}

/* ---- registro de saída (delta da entrada) -------------------------------------------------------- */

inline void put_u16(std::vector<uint8_t> &b, uint16_t v) { b.push_back(uint8_t(v)), b.push_back(uint8_t(v >> 8)); }
inline void put_u32(std::vector<uint8_t> &b, uint32_t v) {
    for (int i = 0; i < 4; ++i) b.push_back(uint8_t(v >> (8 * i)));
}
inline void put_u64(std::vector<uint8_t> &b, uint64_t v) {
    for (int i = 0; i < 8; ++i) b.push_back(uint8_t(v >> (8 * i)));
}

inline void encode_out(const State &in, const Out &o, std::vector<uint8_t> &b) {
    b.push_back(o.trap);
    put_u32(b, o.rip_off);
    put_u64(b, o.st.rflags);
    put_u32(b, o.st.mxcsr);
    uint16_t gm = 0, xm = 0;
    for (int i = 0; i < 16; ++i) {
        if (o.st.gpr[i] != in.gpr[i]) gm |= uint16_t(1u << i);
        if (std::memcmp(o.st.xmm[i], in.xmm[i], 16) != 0) xm |= uint16_t(1u << i);
    }
    put_u16(b, gm);
    for (int i = 0; i < 16; ++i)
        if (gm & (1u << i)) put_u64(b, o.st.gpr[i]);
    put_u16(b, xm);
    for (int i = 0; i < 16; ++i)
        if (xm & (1u << i)) b.insert(b.end(), o.st.xmm[i], o.st.xmm[i] + 16);
    /* trechos alterados da janela */
    std::vector<std::pair<uint16_t, uint16_t>> runs;
    for (uint32_t i = 0; i < kWin;) {
        if (o.st.mem[i] == in.mem[i]) {
            ++i;
            continue;
        }
        uint32_t j = i;
        while (j < kWin && o.st.mem[j] != in.mem[j]) ++j;
        runs.emplace_back(uint16_t(i), uint16_t(j - i));
        i = j;
    }
    put_u16(b, uint16_t(runs.size()));
    for (auto [off, len] : runs) {
        put_u16(b, off);
        put_u16(b, len);
        b.insert(b.end(), o.st.mem + off, o.st.mem + off + len);
    }
}

inline bool decode_out(Reader &r, const State &in, Out &o) {
    o.st = in;
    o.trap = r.u8();
    o.rip_off = r.u32();
    o.st.rflags = r.u64();
    o.st.mxcsr = r.u32();
    const uint16_t gm = r.u16();
    for (int i = 0; i < 16; ++i)
        if (gm & (1u << i)) o.st.gpr[i] = r.u64();
    const uint16_t xm = r.u16();
    for (int i = 0; i < 16; ++i)
        if (xm & (1u << i)) r.bytes(o.st.xmm[i], 16);
    const uint16_t nr = r.u16();
    for (uint16_t k = 0; k < nr && r.ok; ++k) {
        const uint16_t off = r.u16(), len = r.u16();
        if (uint32_t(off) + len > kWin) return false;
        r.bytes(o.st.mem + off, len);
    }
    return r.ok;
}

/* ---- ref_vectors.bin --------------------------------------------------------------------------
 *   header: magic "SCINSNR1", u32 versão, u64 FNV-1a do insn_cases.bin, u32 n_forms, u32 N,
 *           str host (descrição da máquina de referência)
 *   por forma: u32 form, u32 N, u64 bytes do corpo, corpo = N × (u64 hash da entrada + registro),
 *              u64 FNV-1a do corpo. */

/* ---- mapeamento no endereço fixo (D9) ----------------------------------------------------------- */

inline void *map_fixed(uint64_t addr, size_t size, bool shared = false) {
    int flags = MAP_ANON | (shared ? MAP_SHARED : MAP_PRIVATE);
#ifdef MAP_FIXED_NOREPLACE
    flags |= MAP_FIXED_NOREPLACE;
#endif
    void *p = mmap(reinterpret_cast<void *>(static_cast<uintptr_t>(addr)), size, PROT_READ | PROT_WRITE, flags, -1, 0);
    if (p == MAP_FAILED) return nullptr;
    if (reinterpret_cast<uintptr_t>(p) != addr) {
        munmap(p, size);
        return nullptr;
    }
    return p;
}

inline std::string hex_bytes(const uint8_t *b, unsigned n) {
    std::string s;
    char t[4];
    for (unsigned i = 0; i < n; ++i) {
        std::snprintf(t, sizeof t, "%02x", b[i]);
        if (i) s += ' ';
        s += t;
    }
    return s;
}

} // namespace sci

#endif /* SC_INSN_HARNESS_H */
