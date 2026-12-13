// sc_insn_verify — verificador do teste diferencial por instrução (Fase 2, D2).
//
//   sc_insn_verify --cases out/phase2/insn_cases.bin --ref out/phase2/ref_vectors.bin
//                  [--forms A,B] [--max-diag 8] [--label NOME]
//
// Linka out/phase2/lifted_insns.cpp (wrappers isolados `sc_insn_fXXX_vYY`, compilados com as
// flags da variante: -O3 -DSC_TSO=1, -O3 -DSC_TSO=0, -O1 UBSan) e o runtime. Para cada forma e
// cada uma das N entradas: regenera a entrada (sc_insn_harness.h), confere o hash gravado pelo
// runner x86_64, executa o wrapper sobre a janela scratch no MESMO endereço do runner
// (ctx->image_base_host = region_base) e compara:
//   - os 16 GPRs, rip (pouso), os 16 XMMs e a janela scratch inteira (1 KB);
//   - rflags & máscara definida (status menos as indefinidas pela Intel segundo iced-x86, exceto
//     contagem de shift 0/1);
//   - bits de controle do MXCSR (as flags de exceção 0..5 não são modeladas, sc_fp.h).
// ud2: executado num processo filho (fork) que captura o abort de sc_trap_ud2 com
// sigsetjmp/SIGABRT; o pai confere o diagnóstico "sc: ud2 em guest 0x..." de cada vetor.
// Qualquer divergência → diagnóstico completo e exit 1.
#include "sc_insn_harness.h"

#include <chrono>
#include <csetjmp>
#include <csignal>
#include <set>
#include <string>
#include <vector>

#include <fcntl.h>
#include <sys/wait.h>
#include <unistd.h>

#include "sc_cpu_ctx.h"

extern "C" const ScFn g_sc_insn_fns[];
extern "C" const uint32_t g_sc_insn_fn_count;
extern "C" const uint64_t g_sc_insn_cases_hash;

namespace {

using namespace sci;

Cases g_cases;
uint8_t *g_win = nullptr;
unsigned g_max_diag = 8;

struct Stats {
    uint64_t execs = 0, divergent = 0;
};

/* Cobertura efetiva das entradas (evidência de que a bateria de borda chegou ao hardware). */
struct Coverage {
    uint64_t jcc_taken = 0, jcc_not = 0, jcc_min_side = UINT64_MAX;
    uint64_t mem = 0, mem_misaligned = 0, mem_cross16 = 0, mem_rip = 0;
    uint64_t sse = 0, sse_ftz = 0;
    uint64_t shift0 = 0, shift1 = 0, shiftn = 0;
    uint64_t stack = 0, stack_misaligned = 0;
    uint64_t indirect = 0, traps = 0;
    uint64_t fp_nan_out = 0, fp_denorm_out = 0, fp_zero_out = 0;
} g_cov;

void account(const Variant &v, const State &in, const Out &exp, uint64_t &taken, uint64_t &not_taken) {
    const Cases &c = g_cases;
    if (v.cls == JCC) (exp.rip_off == v.taken_off ? taken : not_taken)++;
    if (v.mem_kind == M_ACCESS) {
        uint64_t ea = v.mem_rip ? c.win_addr() + v.mem_rip_off : in.gpr[v.mem_base] + static_cast<uint64_t>(v.mem_disp);
        if (!v.mem_rip && v.mem_index != kRegNone) ea += in.gpr[v.mem_index] * v.mem_scale;
        ++g_cov.mem;
        g_cov.mem_rip += v.mem_rip;
        if (v.mem_size > 1 && (ea & (v.mem_size - 1)) != 0) ++g_cov.mem_misaligned;
        if ((ea & 15) + v.mem_size > 16) ++g_cov.mem_cross16;
    }
    if (v.xmm_form) {
        ++g_cov.sse;
        g_cov.sse_ftz += (in.mxcsr & 0x8000) != 0;
    }
    if (v.shift_kind != S_NONE) {
        const unsigned cnt = (v.shift_kind == S_IMM ? v.shift_count : static_cast<unsigned>(in.gpr[1] & 0xFF)) & (v.opsize == 8 ? 63u : 31u);
        (cnt == 0 ? g_cov.shift0 : cnt == 1 ? g_cov.shift1 : g_cov.shiftn)++;
    }
    if (v.uses_stack) {
        ++g_cov.stack;
        g_cov.stack_misaligned += (in.gpr[4] & 7) != 0;
    }
    g_cov.indirect += v.cls == JMP_IND || v.cls == CALL_IND || v.cls == RET;
    g_cov.traps += exp.trap;
    if (v.fp_op >= FP_ADD && v.fp_op <= FP_DIV) {
        const OpLoc &d = v.ops[0];
        const unsigned lw = v.lane == L_F64 ? 8 : 4, lanes = v.packed ? 16 / lw : 1;
        for (unsigned l = 0; l < lanes; ++l) {
            const uint64_t x = get_le(exp.st.xmm[d.reg] + l * lw, lw);
            const uint64_t mag = lw == 4 ? (x & 0x7FFFFFFFu) : (x & 0x7FFFFFFFFFFFFFFFull);
            const uint64_t inf = lw == 4 ? 0x7F800000u : 0x7FF0000000000000ull;
            const uint64_t minn = lw == 4 ? 0x00800000u : 0x0010000000000000ull;
            if (mag > inf) ++g_cov.fp_nan_out;
            else if (mag == 0) ++g_cov.fp_zero_out;
            else if (mag < minn) ++g_cov.fp_denorm_out;
        }
    }
}

void run_lifted(uint32_t vidx, const State &in, CpuCtx &ctx) {
    const Cases &c = g_cases;
    ctx = CpuCtx{};
    std::memcpy(&ctx.rax, in.gpr, 128); /* rax..r15 contíguos na ordem de codificação */
    ctx.rflags = in.rflags;
    ctx.mxcsr = in.mxcsr;
    std::memcpy(ctx.xmm, in.xmm, 256);
    ctx.image_base_host = reinterpret_cast<uint8_t *>(static_cast<uintptr_t>(c.region_base));
    ctx.rip = 0;
    std::memcpy(g_win, in.mem, kWin);
    g_sc_insn_fns[vidx](&ctx);
}

void collect(const CpuCtx &ctx, const State &in, Out &o) {
    o.st = in;
    std::memcpy(o.st.gpr, &ctx.rax, 128);
    o.st.rflags = ctx.rflags;
    o.st.mxcsr = ctx.mxcsr;
    std::memcpy(o.st.xmm, ctx.xmm, 256);
    std::memcpy(o.st.mem, g_win, kWin);
    o.rip_off = static_cast<uint32_t>(ctx.rip - g_cases.region_base);
    o.trap = 0;
}

std::string xmm_str(const uint8_t *x) {
    char b[80];
    uint32_t l[4];
    std::memcpy(l, x, 16);
    std::snprintf(b, sizeof b, "%08x_%08x_%08x_%08x", l[3], l[2], l[1], l[0]);
    return b;
}

std::string flags_str(uint64_t f) {
    std::string s;
    const struct {
        uint64_t b;
        const char *n;
    } t[] = {{RF_CF, "CF"}, {RF_PF, "PF"}, {RF_AF, "AF"}, {RF_ZF, "ZF"}, {RF_SF, "SF"}, {RF_OF, "OF"}};
    for (auto &e : t) s += (f & e.b) ? std::string(e.n) + " " : std::string("-- ");
    return s;
}

/* Compara; devolve a lista de campos divergentes (vazia = igual). */
std::vector<std::string> compare(const Variant &v, const State &in, const Out &exp, const Out &got) {
    std::vector<std::string> d;
    char b[256];
    if (exp.trap != got.trap) {
        std::snprintf(b, sizeof b, "armadilha: x86_64=%u arm64=%u", exp.trap, got.trap);
        d.push_back(b);
    }
    if (exp.rip_off != got.rip_off) {
        std::snprintf(b, sizeof b, "rip (offset): x86_64=0x%x arm64=0x%x (next=0x%x taken=0x%x)", exp.rip_off, got.rip_off, v.next_off,
                      v.taken_off);
        d.push_back(b);
    }
    for (int i = 0; i < 16; ++i)
        if (exp.st.gpr[i] != got.st.gpr[i]) {
            std::snprintf(b, sizeof b, "%s: x86_64=0x%016llx arm64=0x%016llx", gpr_name(i), static_cast<unsigned long long>(exp.st.gpr[i]),
                          static_cast<unsigned long long>(got.st.gpr[i]));
            d.push_back(b);
        }
    const uint64_t mask = defined_mask(v, in);
    if ((exp.st.rflags ^ got.st.rflags) & mask) {
        std::snprintf(b, sizeof b, "rflags & 0x%03llx: x86_64=[%s] arm64=[%s]", static_cast<unsigned long long>(mask),
                      flags_str(exp.st.rflags & mask).c_str(), flags_str(got.st.rflags & mask).c_str());
        d.push_back(b);
    }
    if ((exp.st.mxcsr & ~0x3Fu) != (got.st.mxcsr & ~0x3Fu)) {
        std::snprintf(b, sizeof b, "mxcsr (controle): x86_64=0x%x arm64=0x%x", exp.st.mxcsr, got.st.mxcsr);
        d.push_back(b);
    }
    for (int i = 0; i < 16; ++i)
        if (std::memcmp(exp.st.xmm[i], got.st.xmm[i], 16) != 0)
            d.push_back("xmm" + std::to_string(i) + ": x86_64=" + xmm_str(exp.st.xmm[i]) + " arm64=" + xmm_str(got.st.xmm[i]));
    for (uint32_t i = 0; i < kWin;) {
        if (exp.st.mem[i] == got.st.mem[i]) {
            ++i;
            continue;
        }
        uint32_t j = i;
        while (j < kWin && exp.st.mem[j] != got.st.mem[j] && j - i < 32) ++j;
        std::snprintf(b, sizeof b, "memória janela+0x%x (%u B): x86_64=[%s] arm64=[%s] entrada=[%s]", i, j - i,
                      hex_bytes(exp.st.mem + i, j - i).c_str(), hex_bytes(got.st.mem + i, j - i).c_str(), hex_bytes(in.mem + i, j - i).c_str());
        d.push_back(b);
        i = j;
    }
    return d;
}

void print_diag(const Form &f, const Variant &v, uint32_t vidx, uint32_t vec, const State &in, const std::vector<std::string> &d) {
    const Cases &c = g_cases;
    std::printf("DIVERGÊNCIA forma %s | variante %u%s (%s) | vetor %u\n", f.name.c_str(), vidx - f.first, v.real ? " [instância real]" : "",
                v.symbol.c_str(), vec);
    std::printf("  bytes: %s | %s | guest 0x%llx host 0x%llx\n", hex_bytes(v.bytes, v.len).c_str(), v.disasm.c_str(),
                static_cast<unsigned long long>(c.guest_base + v.slot_off), static_cast<unsigned long long>(c.region_base + v.slot_off));
    std::printf("  entrada: rflags=[%s] mxcsr=0x%04x\n   ", flags_str(in.rflags).c_str(), in.mxcsr);
    for (int i = 0; i < 16; ++i) std::printf(" %s=%016llx%s", gpr_name(i), static_cast<unsigned long long>(in.gpr[i]), (i % 4 == 3) ? "\n   " : "");
    for (unsigned k = 0; k < v.nops && k < 3; ++k) {
        const OpLoc &o = v.ops[k];
        if (o.kind == O_XMM) std::printf(" op%u xmm%u=%s\n   ", k, o.reg, xmm_str(in.xmm[o.reg]).c_str());
    }
    if (v.mem_kind == M_ACCESS) {
        uint64_t ea = 0;
        if (v.mem_rip) ea = c.win_addr() + v.mem_rip_off;
        else {
            ea = in.gpr[v.mem_base] + static_cast<uint64_t>(v.mem_disp);
            if (v.mem_index != kRegNone) ea += in.gpr[v.mem_index] * v.mem_scale;
        }
        const uint64_t off = ea - c.win_addr();
        if (off < kWin) std::printf(" [ea]=janela+0x%llx: %s\n   ", static_cast<unsigned long long>(off),
                                    hex_bytes(in.mem + off, std::min<unsigned>(v.mem_size ? v.mem_size : 8, kWin - off)).c_str());
    }
    std::printf("\n");
    for (const std::string &s : d) std::printf("  ≠ %s\n", s.c_str());
}

/* ---- ud2 em processo filho ------------------------------------------------------------------------ */

sigjmp_buf g_abort_jb;
volatile sig_atomic_t g_in_trap_window = 0;
void on_abort(int) {
    if (g_in_trap_window) siglongjmp(g_abort_jb, 1);
    _exit(98);
}

/* Roda os vetores da forma ud2 num filho; devolve divergências (o filho também imprime). */
uint64_t run_ud2_form(uint32_t fi, Reader &rd, Stats &st) {
    const Cases &c = g_cases;
    const Form &f = c.forms[fi];
    char tmpl[] = "/tmp/sc_insn_ud2_XXXXXX";
    const int tfd = mkstemp(tmpl);
    if (tfd < 0) fatal("mkstemp falhou%s", "", 0);
    unlink(tmpl);
    // Pré-decodifica os esperados no pai (o leitor avança aqui).
    std::vector<Out> exps(c.n_vectors);
    std::vector<uint64_t> hashes(c.n_vectors);
    State in;
    for (uint32_t vec = 0; vec < c.n_vectors; ++vec) {
        hashes[vec] = rd.u64();
        const Variant &v = make_input(c, fi, vec, in);
        if (!decode_out(rd, in, exps[vec])) fatal("registro truncado em %s", f.name.c_str(), 0);
        uint64_t t = 0, nt = 0;
        account(v, in, exps[vec], t, nt);
    }
    std::fflush(stdout);
    const pid_t pid = fork();
    if (pid < 0) fatal("fork falhou%s", "", 0);
    if (pid == 0) {
        dup2(tfd, 2);
        struct sigaction sa {};
        sa.sa_handler = on_abort;
        sigemptyset(&sa.sa_mask);
        sigaction(SIGABRT, &sa, nullptr);
        uint64_t div = 0;
        static CpuCtx ctx;
        for (uint32_t vec = 0; vec < c.n_vectors; ++vec) {
            const Variant &v = make_input(c, fi, vec, in);
            const uint32_t vidx = f.first + vec % f.count;
            if (hash_state(in) != hashes[vec]) {
                std::printf("ENTRADA DIFERENTE (hash) %s vetor %u\n", f.name.c_str(), vec);
                ++div;
                continue;
            }
            Out got;
            uint8_t trapped = 0;
            if (sigsetjmp(g_abort_jb, 1) == 0) {
                g_in_trap_window = 1;
                run_lifted(vidx, in, ctx);
                g_in_trap_window = 0;
            } else {
                g_in_trap_window = 0;
                trapped = 1;
            }
            collect(ctx, in, got);
            got.trap = trapped;
            /* a armadilha não escreve rip; o endereço vem do diagnóstico (conferido pelo pai) */
            if (trapped) got.rip_off = exps[vec].rip_off;
            const auto d = compare(v, in, exps[vec], got);
            if (!d.empty()) {
                if (div < g_max_diag) print_diag(f, v, vidx, vec, in, d);
                ++div;
            }
        }
        std::fflush(stdout);
        _exit(div > 250 ? 250 : static_cast<int>(div));
    }
    int status = 0;
    waitpid(pid, &status, 0);
    uint64_t div = 0;
    if (!WIFEXITED(status)) {
        std::printf("  filho de ud2 terminou de forma anormal (status 0x%x)\n", status);
        div = c.n_vectors;
    } else {
        div = static_cast<uint64_t>(WEXITSTATUS(status));
    }
    // Diagnósticos de sc_trap_ud2: um "sc: ud2 em guest 0x..." por vetor, com o endereço do slot.
    std::string log;
    lseek(tfd, 0, SEEK_SET);
    char buf[1 << 16];
    ssize_t n;
    while ((n = read(tfd, buf, sizeof buf)) > 0) log.append(buf, static_cast<size_t>(n));
    close(tfd);
    uint32_t seen = 0, bad = 0;
    size_t pos = 0;
    const std::string key = "sc: ud2 em guest 0x";
    while ((pos = log.find(key, pos)) != std::string::npos) {
        const unsigned long long g = std::strtoull(log.c_str() + pos + key.size(), nullptr, 16);
        const Variant &v = c.variants[f.first + seen % f.count];
        if (g != c.guest_base + v.slot_off) ++bad;
        ++seen;
        pos += key.size();
    }
    if (seen != c.n_vectors || bad) {
        std::printf("  ud2: %u diagnósticos de sc_trap_ud2 (esperado %u), %u com endereço guest errado\n", seen, c.n_vectors, bad);
        div += c.n_vectors - std::min(seen, c.n_vectors) + bad;
    }
    st.execs += c.n_vectors;
    return div;
}

int usage() {
    std::fprintf(stderr, "uso: sc_insn_verify --cases insn_cases.bin --ref ref_vectors.bin [--forms A,B] [--max-diag N] [--label NOME]\n");
    return 2;
}

} // namespace

int main(int argc, char **argv) {
    const char *cases_path = nullptr, *ref_path = nullptr;
    std::string label = "?";
    std::set<std::string> only;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        if (a == "--cases" && i + 1 < argc) cases_path = argv[++i];
        else if (a == "--ref" && i + 1 < argc) ref_path = argv[++i];
        else if (a == "--max-diag" && i + 1 < argc) g_max_diag = static_cast<unsigned>(std::atoi(argv[++i]));
        else if (a == "--label" && i + 1 < argc) label = argv[++i];
        else if (a == "--forms" && i + 1 < argc) {
            std::string l = argv[++i];
            size_t p = 0;
            while (p <= l.size()) {
                size_t q = l.find(',', p);
                if (q == std::string::npos) q = l.size();
                if (q > p) only.insert(l.substr(p, q - p));
                p = q + 1;
            }
        } else return usage();
    }
    if (!cases_path || !ref_path) return usage();
    std::string err;
    if (!g_cases.load(cases_path, &err)) {
        std::fprintf(stderr, "sc_insn_verify: %s\n", err.c_str());
        return 1;
    }
    const Cases &c = g_cases;
    if (g_sc_insn_fn_count != c.n_variants || g_sc_insn_cases_hash != c.file_hash) {
        std::fprintf(stderr, "sc_insn_verify: lifted_insns.cpp (%u variantes, hash 0x%016llx) não corresponde a %s (%u, 0x%016llx)\n",
                     g_sc_insn_fn_count, static_cast<unsigned long long>(g_sc_insn_cases_hash), cases_path, c.n_variants,
                     static_cast<unsigned long long>(c.file_hash));
        return 1;
    }
    std::vector<uint8_t> ref;
    if (!read_file(ref_path, ref, &err)) {
        std::fprintf(stderr, "sc_insn_verify: %s\n", err.c_str());
        return 1;
    }
    Reader rd{ref.data(), ref.data() + ref.size()};
    char magic[8];
    rd.bytes(magic, 8);
    if (!rd.ok || std::memcmp(magic, kRefMagic, 8) != 0 || rd.u32() != kRefVersion) {
        std::fprintf(stderr, "sc_insn_verify: %s não é ref_vectors.bin v%u\n", ref_path, kRefVersion);
        return 1;
    }
    const uint64_t ref_cases_hash = rd.u64();
    const uint32_t ref_forms = rd.u32(), ref_n = rd.u32();
    const std::string host = rd.str();
    if (ref_cases_hash != c.file_hash || ref_n != c.n_vectors) {
        std::fprintf(stderr, "sc_insn_verify: ref_vectors.bin foi gerado de outro insn_cases.bin (hash 0x%016llx, N=%u)\n",
                     static_cast<unsigned long long>(ref_cases_hash), ref_n);
        return 1;
    }
    void *w = map_fixed(c.region_base + c.win_page_off, 0x4000);
    if (!w) {
        std::fprintf(stderr, "sc_insn_verify: o SO não honrou o endereço fixo 0x%llx (D9)\n",
                     static_cast<unsigned long long>(c.region_base + c.win_page_off));
        return 1;
    }
    g_win = static_cast<uint8_t *>(w) + (c.win_off - c.win_page_off);

    std::printf("sc_insn_verify [%s]: referência x86_64 = %s\n", label.c_str(), host.c_str());
    const auto t0 = std::chrono::steady_clock::now();
    Stats st;
    uint32_t forms_ok = 0, forms_bad = 0, forms_run = 0;
    State in;
    Out exp, got;
    CpuCtx ctx;
    for (uint32_t k = 0; k < ref_forms; ++k) {
        const uint32_t fi = rd.u32();
        const uint32_t n = rd.u32();
        const uint64_t body_len = rd.u64();
        if (!rd.ok || fi >= c.n_forms || n != c.n_vectors || body_len > static_cast<uint64_t>(rd.end - rd.p) - 8) {
            std::fprintf(stderr, "sc_insn_verify: bloco %u corrompido\n", k);
            return 1;
        }
        const uint8_t *body = rd.p;
        const uint64_t sum = fnv1a(body, body_len);
        Reader br{body, body + body_len};
        rd.p += body_len;
        if (rd.u64() != sum) {
            std::fprintf(stderr, "sc_insn_verify: checksum do bloco da forma %u errado\n", fi);
            return 1;
        }
        const Form &f = c.forms[fi];
        if (!only.empty() && !only.count(f.name)) continue;
        ++forms_run;
        uint64_t div = 0, taken = 0, not_taken = 0;
        if (f.cls == UD2) {
            div = run_ud2_form(fi, br, st);
        } else {
            for (uint32_t vec = 0; vec < n; ++vec) {
                const uint64_t h = br.u64();
                const Variant &v = make_input(c, fi, vec, in);
                const uint32_t vidx = f.first + vec % f.count;
                if (!decode_out(br, in, exp)) {
                    std::fprintf(stderr, "sc_insn_verify: registro truncado (%s, vetor %u)\n", f.name.c_str(), vec);
                    return 1;
                }
                if (hash_state(in) != h) {
                    std::printf("ENTRADA DIFERENTE: %s vetor %u — o gerador não é determinístico entre x86_64 e arm64\n", f.name.c_str(), vec);
                    ++div;
                    continue;
                }
                account(v, in, exp, taken, not_taken);
                run_lifted(vidx, in, ctx);
                collect(ctx, in, got);
                const auto d = compare(v, in, exp, got);
                ++st.execs;
                if (!d.empty()) {
                    if (div < g_max_diag) print_diag(f, v, vidx, vec, in, d);
                    ++div;
                }
            }
        }
        if (f.cls == JCC) {
            g_cov.jcc_taken += taken;
            g_cov.jcc_not += not_taken;
            g_cov.jcc_min_side = std::min(g_cov.jcc_min_side, std::min(taken, not_taken));
        }
        if (br.ok && br.p != br.end) {
            std::fprintf(stderr, "sc_insn_verify: sobra no bloco de %s\n", f.name.c_str());
            return 1;
        }
        st.divergent += div;
        if (div) {
            ++forms_bad;
            std::printf("FALHOU %-28s %llu/%u vetores divergentes\n", f.name.c_str(), static_cast<unsigned long long>(div), n);
        } else {
            ++forms_ok;
        }
    }
    const double secs = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    std::printf("sc_insn_verify [%s]: %u/%u formas sem divergência, %llu execuções arm64, %llu divergências (%.1f s)\n", label.c_str(), forms_ok,
                forms_run, static_cast<unsigned long long>(st.execs), static_cast<unsigned long long>(st.divergent), secs);
    const Coverage &g = g_cov;
    std::printf("  cobertura: Jcc tomado %llu / não tomado %llu (mínimo por forma %llu) | memória %llu acessos: %llu desalinhados, %llu cruzando 16 B, "
                "%llu RIP-relativos\n",
                (unsigned long long)g.jcc_taken, (unsigned long long)g.jcc_not, (unsigned long long)(g.jcc_min_side == UINT64_MAX ? 0 : g.jcc_min_side),
                (unsigned long long)g.mem, (unsigned long long)g.mem_misaligned, (unsigned long long)g.mem_cross16, (unsigned long long)g.mem_rip);
    std::printf("  cobertura: SSE %llu vetores (%llu com MXCSR 0x9F80) | saídas FP: %llu NaN, %llu subnormais, %llu zeros | shifts: contagem 0 %llu, 1 %llu, "
                ">1 %llu | pilha %llu (%llu rsp desalinhado) | desvios indiretos/ret %llu | ud2 %llu\n",
                (unsigned long long)g.sse, (unsigned long long)g.sse_ftz, (unsigned long long)g.fp_nan_out, (unsigned long long)g.fp_denorm_out,
                (unsigned long long)g.fp_zero_out, (unsigned long long)g.shift0, (unsigned long long)g.shift1, (unsigned long long)g.shiftn,
                (unsigned long long)g.stack, (unsigned long long)g.stack_misaligned, (unsigned long long)g.indirect, (unsigned long long)g.traps);
    if (only.empty() && forms_run != c.n_forms) {
        std::printf("sc_insn_verify: ref_vectors.bin cobre %u de %u formas\n", forms_run, c.n_forms);
        return 1;
    }
    return (forms_bad || st.divergent) ? 1 : 0;
}
