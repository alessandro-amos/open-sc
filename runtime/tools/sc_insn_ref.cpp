// sc_insn_ref — runner de referência x86_64 do teste diferencial por instrução (Fase 2, D2).
//
// Portátil: Linux x86_64 (CI Intel, a referência de D2) e macOS x86_64 (local, sob Rosetta 2).
//
//   sc_insn_ref --cases out/phase2/insn_cases.bin --out out/phase2/ref_vectors.bin [--forms A,B]
//
// Para cada forma de insn_cases.bin e cada uma das N entradas determinísticas
// (sc_insn_harness.h), executa a instrução isolada no mesmo endereço que o lifter assumiu:
//
//   região fixa (hint D9) em region_base:
//     +ctx_off   (RW)  bloco de estado: 16 GPRs, rflags, mxcsr, 16 XMMs, rsp/mxcsr do host, pouso
//     +stub_off  (RX)  prólogo (salva host, popfq, ldmxcsr, carrega XMMs e GPRs, jmp [insn])
//                      epílogo (salva GPRs/XMMs/mxcsr, volta à pilha do host, pushfq)
//                      pouso de armadilha (ud2)
//     +win_off   (RW)  janela scratch de 1 KB (operandos de memória, RIP-relativo, pilha guest)
//     +slot_off  (RX)  um slot de 64 B por variante: [instrução][pouso L1] ... [L2 @32] [L3 @48];
//                      cada pouso grava o próprio offset em `land` (mov dword [rip+d], imm32 — não
//                      toca flags nem registradores) e salta para o epílogo.
//
// O código de máquina do stub é montado aqui mesmo (sem .S), mmap(RW) → mprotect(RX).
// ud2: SIGILL → o handler confere o rip, anota e desvia para o pouso de armadilha; o epílogo salva
// o estado no instante da armadilha.
#if defined(__linux__) && !defined(_GNU_SOURCE)
#define _GNU_SOURCE 1
#endif

#include "sc_insn_harness.h"

#include <atomic>
#include <chrono>
#include <csignal>
#include <set>
#include <string>
#include <vector>

#include <signal.h>
#include <sys/mman.h>
#include <sys/utsname.h>
#include <unistd.h>
#if defined(__APPLE__)
#include <sys/sysctl.h>
#include <sys/ucontext.h>
#else
#include <ucontext.h>
#endif
#if defined(__x86_64__)
#include <cpuid.h>
#endif

#if !defined(__x86_64__)
#error "sc_insn_ref roda só em x86_64 (Linux Intel ou macOS/Rosetta 2)"
#endif

namespace {

using namespace sci;

// Offsets dentro do bloco de estado (ctx_off).
constexpr uint32_t K_GPR = 0x000;    // 16 × 8
constexpr uint32_t K_RFLAGS = 0x080; // 8
constexpr uint32_t K_MXCSR = 0x088;  // 4
constexpr uint32_t K_XMM = 0x100;    // 16 × 16
constexpr uint32_t K_HOSTRSP = 0x200;
constexpr uint32_t K_INSN = 0x208;
constexpr uint32_t K_LAND = 0x210;
constexpr uint32_t K_HOSTMXCSR = 0x218;
constexpr uint32_t kTrapLand = 0xFFFFFFFFu;

struct Asm {
    uint8_t *buf;
    uint64_t addr0;
    size_t n = 0;
    uint64_t here() const { return addr0 + n; }
    void b(uint8_t x) { buf[n++] = x; }
    void d32(uint32_t x) {
        for (int i = 0; i < 4; ++i) b(uint8_t(x >> (8 * i)));
    }
    void ripd(uint64_t target, int tail) {
        const int64_t d = static_cast<int64_t>(target - (here() + 4 + tail));
        if (d < INT32_MIN || d > INT32_MAX) fatal("deslocamento RIP fora de ±2 GB%s", "", 0);
        d32(static_cast<uint32_t>(static_cast<int32_t>(d)));
    }
    void mov_r_m(int r, uint64_t t) { b(uint8_t(0x48 | ((r >> 3) << 2))), b(0x8B), b(uint8_t(((r & 7) << 3) | 5)), ripd(t, 0); }
    void mov_m_r(uint64_t t, int r) { b(uint8_t(0x48 | ((r >> 3) << 2))), b(0x89), b(uint8_t(((r & 7) << 3) | 5)), ripd(t, 0); }
    void movdqu_x_m(int x, uint64_t t) {
        b(0xF3);
        if (x >= 8) b(0x44);
        b(0x0F), b(0x6F), b(uint8_t(((x & 7) << 3) | 5)), ripd(t, 0);
    }
    void movdqu_m_x(uint64_t t, int x) {
        b(0xF3);
        if (x >= 8) b(0x44);
        b(0x0F), b(0x7F), b(uint8_t(((x & 7) << 3) | 5)), ripd(t, 0);
    }
    void ldmxcsr(uint64_t t) { b(0x0F), b(0xAE), b(0x15), ripd(t, 0); }
    void stmxcsr(uint64_t t) { b(0x0F), b(0xAE), b(0x1D), ripd(t, 0); }
    void push_m(uint64_t t) { b(0xFF), b(0x35), ripd(t, 0); }
    void pop_m(uint64_t t) { b(0x8F), b(0x05), ripd(t, 0); }
    void jmp_m(uint64_t t) { b(0xFF), b(0x25), ripd(t, 0); }
    void jmp_rel32(uint64_t t) {
        b(0xE9);
        const int64_t d = static_cast<int64_t>(t - (here() + 4));
        d32(static_cast<uint32_t>(static_cast<int32_t>(d)));
    }
    void mov_m32_imm(uint64_t t, uint32_t imm) { b(0xC7), b(0x05), ripd(t, 4), d32(imm); }
    void push_r(int r) {
        if (r >= 8) b(0x41);
        b(uint8_t(0x50 + (r & 7)));
    }
    void pop_r(int r) {
        if (r >= 8) b(0x41);
        b(uint8_t(0x58 + (r & 7)));
    }
};

Cases g_cases;
uint8_t *g_region = nullptr;
uint64_t g_trap_pc = 0;
uint64_t g_expect_trap_pc = 0;
uint64_t g_trap_land = 0;
const char *g_cur_form = "";
uint32_t g_cur_vec = 0;

uint64_t R(uint32_t off) { return g_cases.region_base + off; }

void build_code() {
    const Cases &c = g_cases;
    const uint64_t ctx = R(c.ctx_off);
    Asm a{g_region + c.stub_off, R(c.stub_off)};
    // prólogo
    const int callee[] = {3, 5, 12, 13, 14, 15}; // rbx rbp r12..r15
    for (int r : callee) a.push_r(r);
    a.stmxcsr(ctx + K_HOSTMXCSR);
    a.mov_m_r(ctx + K_HOSTRSP, 4);
    a.push_m(ctx + K_RFLAGS);
    a.b(0x9D); // popfq
    a.ldmxcsr(ctx + K_MXCSR);
    for (int x = 0; x < 16; ++x) a.movdqu_x_m(x, ctx + K_XMM + 16 * x);
    for (int r = 0; r < 16; ++r)
        if (r != 4) a.mov_r_m(r, ctx + K_GPR + 8 * r);
    a.mov_r_m(4, ctx + K_GPR + 8 * 4);
    a.jmp_m(ctx + K_INSN);
    // epílogo
    while (a.n % 16) a.b(0xCC);
    const uint64_t epi = a.here();
    for (int r = 0; r < 16; ++r) a.mov_m_r(ctx + K_GPR + 8 * r, r);
    for (int x = 0; x < 16; ++x) a.movdqu_m_x(ctx + K_XMM + 16 * x, x);
    a.stmxcsr(ctx + K_MXCSR);
    a.mov_r_m(4, ctx + K_HOSTRSP);
    a.b(0x9C); // pushfq
    a.pop_m(ctx + K_RFLAGS);
    a.ldmxcsr(ctx + K_HOSTMXCSR);
    for (int i = 5; i >= 0; --i) a.pop_r(callee[i]);
    a.b(0xC3);
    // pouso de armadilha
    while (a.n % 16) a.b(0xCC);
    g_trap_land = a.here();
    a.mov_m32_imm(ctx + K_LAND, kTrapLand);
    a.jmp_rel32(epi);
    if (a.n > 0x4000) fatal("stub grande demais%s", "", 0);
    // slots
    for (const Variant &v : c.variants) {
        uint8_t *slot = g_region + v.slot_off;
        std::memset(slot, 0xCC, c.slot_size);
        std::memcpy(slot, v.bytes, v.len);
        const uint32_t lands[3] = {v.slot_off + v.len, v.slot_off + c.land2, v.slot_off + c.land3};
        if (v.len + 15 > c.land2 || c.land3 + 15 > c.slot_size) fatal("slot pequeno para %s", v.disasm.c_str(), 0);
        for (uint32_t off : lands) {
            Asm l{g_region + off, R(off)};
            l.mov_m32_imm(ctx + K_LAND, off);
            l.jmp_rel32(epi);
        }
    }
}

uint64_t ctx_pc(void *uc_) {
    auto *uc = static_cast<ucontext_t *>(uc_);
#if defined(__APPLE__)
    return uc->uc_mcontext->__ss.__rip;
#else
    return static_cast<uint64_t>(uc->uc_mcontext.gregs[REG_RIP]);
#endif
}
void set_ctx_pc(void *uc_, uint64_t pc) {
    auto *uc = static_cast<ucontext_t *>(uc_);
#if defined(__APPLE__)
    uc->uc_mcontext->__ss.__rip = pc;
#else
    uc->uc_mcontext.gregs[REG_RIP] = static_cast<greg_t>(pc);
#endif
}

void on_signal(int sig, siginfo_t *si, void *uc) {
    const uint64_t pc = ctx_pc(uc);
    if (sig == SIGILL && g_expect_trap_pc != 0 && pc == g_expect_trap_pc) {
        g_trap_pc = pc;
        set_ctx_pc(uc, g_trap_land);
        return;
    }
    char msg[512];
    const int n = std::snprintf(msg, sizeof msg,
                                "sc_insn_ref: sinal %d inesperado em pc=0x%llx (addr=%p) na forma %s, vetor %u (pc-base=0x%llx)\n", sig,
                                static_cast<unsigned long long>(pc), si ? si->si_addr : nullptr, g_cur_form, g_cur_vec,
                                static_cast<unsigned long long>(pc - g_cases.region_base));
    if (n > 0) (void)!write(2, msg, static_cast<size_t>(n));
    _exit(4);
}

void install_signals() {
    static std::vector<uint8_t> alt(1 << 16);
    stack_t ss{};
    ss.ss_sp = alt.data();
    ss.ss_size = alt.size();
    sigaltstack(&ss, nullptr);
    struct sigaction sa {};
    sa.sa_sigaction = on_signal;
    sa.sa_flags = SA_SIGINFO | SA_ONSTACK;
    sigemptyset(&sa.sa_mask);
    for (int s : {SIGILL, SIGSEGV, SIGBUS, SIGTRAP, SIGFPE}) sigaction(s, &sa, nullptr);
}

void run_one(const Variant &v, const State &in, Out &o) {
    const Cases &c = g_cases;
    uint8_t *ctx = g_region + c.ctx_off;
    std::memcpy(ctx + K_GPR, in.gpr, 128);
    std::memcpy(ctx + K_RFLAGS, &in.rflags, 8);
    std::memcpy(ctx + K_MXCSR, &in.mxcsr, 4);
    std::memcpy(ctx + K_XMM, in.xmm, 256);
    const uint64_t insn = R(v.slot_off);
    std::memcpy(ctx + K_INSN, &insn, 8);
    const uint32_t zero = 0;
    std::memcpy(ctx + K_LAND, &zero, 4);
    std::memcpy(g_region + c.win_off, in.mem, kWin);
    g_trap_pc = 0;
    g_expect_trap_pc = v.cls == UD2 ? insn : 0;
    std::atomic_signal_fence(std::memory_order_seq_cst);
    reinterpret_cast<void (*)()>(R(c.stub_off))();
    std::atomic_signal_fence(std::memory_order_seq_cst);
    g_expect_trap_pc = 0;
    o.st = in;
    std::memcpy(o.st.gpr, ctx + K_GPR, 128);
    std::memcpy(&o.st.rflags, ctx + K_RFLAGS, 8);
    std::memcpy(&o.st.mxcsr, ctx + K_MXCSR, 4);
    std::memcpy(o.st.xmm, ctx + K_XMM, 256);
    std::memcpy(o.st.mem, g_region + c.win_off, kWin);
    uint32_t land;
    std::memcpy(&land, ctx + K_LAND, 4);
    if (land == kTrapLand) {
        o.trap = 1;
        o.rip_off = static_cast<uint32_t>(g_trap_pc - c.region_base);
    } else {
        o.trap = 0;
        o.rip_off = land;
    }
    if (land == 0) fatal("execução não pousou (%s)", v.disasm.c_str(), 0);
}

std::string host_description() {
    std::string s;
    struct utsname u {};
    if (uname(&u) == 0) s = std::string(u.sysname) + " " + u.release + " " + u.machine;
#if defined(__APPLE__)
    int translated = 0;
    size_t sz = sizeof translated;
    if (sysctlbyname("sysctl.proc_translated", &translated, &sz, nullptr, 0) == 0 && translated == 1) s += " (Rosetta 2)";
#endif
    unsigned regs[12] = {};
    if (__get_cpuid(0x80000000u, &regs[0], &regs[1], &regs[2], &regs[3]) && regs[0] >= 0x80000004u) {
        char brand[49] = {};
        for (unsigned i = 0; i < 3; ++i) {
            unsigned a, b, c, d;
            __get_cpuid(0x80000002u + i, &a, &b, &c, &d);
            std::memcpy(brand + 16 * i, &a, 4), std::memcpy(brand + 16 * i + 4, &b, 4);
            std::memcpy(brand + 16 * i + 8, &c, 4), std::memcpy(brand + 16 * i + 12, &d, 4);
        }
        s += std::string(" | CPU: ") + brand;
    }
    return s;
}

int usage() {
    std::fprintf(stderr, "uso: sc_insn_ref --cases insn_cases.bin --out ref_vectors.bin [--forms A,B,...] [--quiet]\n");
    return 2;
}

} // namespace

int main(int argc, char **argv) {
    const char *cases_path = nullptr, *out_path = nullptr;
    std::set<std::string> only;
    bool quiet = false;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        if (a == "--cases" && i + 1 < argc) cases_path = argv[++i];
        else if (a == "--out" && i + 1 < argc) out_path = argv[++i];
        else if (a == "--forms" && i + 1 < argc) {
            std::string l = argv[++i];
            size_t p = 0;
            while (p <= l.size()) {
                size_t q = l.find(',', p);
                if (q == std::string::npos) q = l.size();
                if (q > p) only.insert(l.substr(p, q - p));
                p = q + 1;
            }
        } else if (a == "--quiet") quiet = true;
        else return usage();
    }
    if (!cases_path || !out_path) return usage();
    std::string err;
    if (!g_cases.load(cases_path, &err)) {
        std::fprintf(stderr, "sc_insn_ref: %s\n", err.c_str());
        return 1;
    }
    const Cases &c = g_cases;
    void *p = map_fixed(c.region_base, c.region_size);
    if (!p) {
        std::fprintf(stderr, "sc_insn_ref: o SO não honrou o endereço fixo 0x%llx (D9)\n", static_cast<unsigned long long>(c.region_base));
        return 1;
    }
    g_region = static_cast<uint8_t *>(p);
    build_code();
    // stub e slots → RX; estado e janela continuam RW.
    if (mprotect(g_region + c.stub_off, 0x4000, PROT_READ | PROT_EXEC) != 0 ||
        mprotect(g_region + c.slot_off, c.region_size - c.slot_off, PROT_READ | PROT_EXEC) != 0) {
        std::fprintf(stderr, "sc_insn_ref: mprotect RX falhou: %s\n", std::strerror(errno));
        return 1;
    }
    install_signals();

    std::FILE *f = std::fopen(out_path, "wb");
    if (!f) {
        std::fprintf(stderr, "sc_insn_ref: não abriu %s\n", out_path);
        return 1;
    }
    const std::string host = host_description();
    std::vector<uint8_t> hdr;
    hdr.insert(hdr.end(), kRefMagic, kRefMagic + 8);
    put_u32(hdr, kRefVersion);
    put_u64(hdr, c.file_hash);
    const uint32_t nforms = only.empty() ? c.n_forms : static_cast<uint32_t>(only.size());
    put_u32(hdr, nforms);
    put_u32(hdr, c.n_vectors);
    put_u16(hdr, static_cast<uint16_t>(host.size()));
    hdr.insert(hdr.end(), host.begin(), host.end());
    std::fwrite(hdr.data(), 1, hdr.size(), f);

    const auto t0 = std::chrono::steady_clock::now();
    uint64_t execs = 0, traps = 0, written = 0;
    std::vector<uint8_t> body;
    State in;
    Out o;
    for (uint32_t fi = 0; fi < c.n_forms; ++fi) {
        const Form &fm = c.forms[fi];
        if (!only.empty() && !only.count(fm.name)) continue;
        g_cur_form = fm.name.c_str();
        body.clear();
        uint32_t ftraps = 0;
        for (uint32_t vec = 0; vec < c.n_vectors; ++vec) {
            g_cur_vec = vec;
            const Variant &v = make_input(c, fi, vec, in);
            run_one(v, in, o);
            ftraps += o.trap;
            put_u64(body, hash_state(in));
            encode_out(in, o, body);
            ++execs;
        }
        traps += ftraps;
        std::vector<uint8_t> blk;
        put_u32(blk, fi);
        put_u32(blk, c.n_vectors);
        put_u64(blk, body.size());
        std::fwrite(blk.data(), 1, blk.size(), f);
        std::fwrite(body.data(), 1, body.size(), f);
        std::vector<uint8_t> tail;
        put_u64(tail, fnv1a(body.data(), body.size()));
        std::fwrite(tail.data(), 1, tail.size(), f);
        written += blk.size() + body.size() + tail.size();
        if (!quiet)
            std::printf("%3u %-28s %-13s %2u variantes  %u vetores%s\n", fi + 1, fm.name.c_str(), class_name(fm.cls), fm.count,
                        c.n_vectors, ftraps ? "  (armadilhas: todas)" : "");
    }
    std::fclose(f);
    const double secs = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    std::printf("sc_insn_ref: %u formas × %u vetores = %llu execuções x86_64 (%llu armadilhas ud2) em %.1f s → %s (%.1f MB)\n", nforms,
                c.n_vectors, static_cast<unsigned long long>(execs), static_cast<unsigned long long>(traps), secs, out_path,
                (written + hdr.size()) / 1e6);
    std::printf("  host: %s\n  insn_cases.bin FNV-1a 0x%016llx\n", host.c_str(), static_cast<unsigned long long>(c.file_hash));
    return 0;
}
