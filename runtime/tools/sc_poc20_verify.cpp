// sc_poc20_verify — verificador arm64 da PoC de 20 funções (Fase 2, Etapa 4/4; D2/D4/D6/D9).
//
//   sc_poc20_verify [--bin SimCitysub] [--fixups out/phase1/fixups.bin] --ref out/phase2/poc20_ref.bin
//                   [--only F[,F...]] [--max-diag 8] [--label NOME] [--mutate F:I]
//
// Linka out/phase2/poc20_lifted.cpp (as 20 funções + chamados diretos transitivos, gerado por
// `sc-recomp lift --transitive --table sc_poc20_lifted_fns`) e o runtime, compilados com as flags
// da variante (-O3 -DSC_TSO=1, -O3 -DSC_TSO=0, -O1 UBSan).
//
// Carrega o SimCitysub com o carregador D3 em runtime_mode (__TEXT só leitura) no MESMO hint do
// oráculo, monta a tabela direta de dispatch (D4) com as funções da tabela auxiliar (inícios
// desalinhados e entradas vazias abortam com diagnóstico), instala o ScRuntime e cria a pilha
// guest (ScVirtualStack) e a arena nos mesmos hints. Para cada função × entrada: regenera o caso
// (sc_poc20_common.h), confere o input_hash gravado pelo oráculo, chama a função levantada com
// sc_call_guest (empurra o retorno sentinela e despacha pelo endereço guest; chamadas virtuais
// internas passam pelo mesmo dispatch) e compara com o registro do oráculo:
//   - os 16 GPRs (rax/rdx de retorno, rsp, callee-saved rbx/rbp/r12–r15 e os demais);
//   - xmm0/xmm1 inteiros e o hash dos 16 XMMs;
//   - hash da janela da arena (todo byte escrito) e os bytes da região de saída;
//   - integridade de rsp (== topo da pilha) e dos callee-saved (== entrada), conferidos também
//     de forma independente aqui.
// --mutate F:I adultera o rax do caso I da função F depois da chamada (autoteste do comparador:
// tem de sair com divergência). Qualquer divergência → diagnóstico e exit 1.
#include "sc_poc20_common.h"

#include <sys/mman.h>

#include <chrono>
#include <cinttypes>
#include <cstdlib>
#include <set>
#include <string>
#include <vector>

#include "sc_lift_rt.h"
#include "sc_loader.h"

extern "C" const ScLiftedFnEntry sc_poc20_lifted_fns[];
extern "C" const uint32_t sc_poc20_lifted_fns_count;

namespace {

using namespace poc20;

[[noreturn]] void die(const char *fmt, const std::string &a = {}) {
    std::fprintf(stderr, "sc_poc20_verify: ");
    std::fprintf(stderr, fmt, a.c_str());
    std::fprintf(stderr, "\n");
    std::exit(2);
}

/* Entrada da tabela direta sem função levantada (início desalinhado ou função fora da PoC). */
void not_lifted(CpuCtx *ctx) { sc_dispatch_fail(ctx, ctx ? ctx->rip : 0, "função fora de poc20_lifted.cpp"); }

std::string hex16(const uint8_t *p) {
    char b[40];
    uint64_t lo, hi;
    std::memcpy(&lo, p, 8);
    std::memcpy(&hi, p + 8, 8);
    std::snprintf(b, sizeof b, "%016" PRIx64 ":%016" PRIx64, hi, lo);
    return b;
}
std::string hexbytes(const uint8_t *p, uint32_t n) {
    std::string s;
    char b[4];
    for (uint32_t i = 0; i < n; ++i) {
        std::snprintf(b, sizeof b, "%02x", p[i]);
        s += b;
        if (i % 4 == 3 && i + 1 < n) s += ' ';
    }
    return s;
}

} // namespace

int main(int argc, char **argv) {
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    const char *bin = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    const char *fixups = "out/phase1/fixups.bin";
    const char *ref_path = nullptr;
    std::string label = "sc_poc20_verify";
    unsigned max_diag = 8;
    std::set<uint32_t> only;
    int64_t mut_fn = -1, mut_case = -1;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto nextc = [&]() -> const char * {
            if (i + 1 >= argc) die("%s sem valor", a);
            return argv[++i];
        };
        auto next = [&]() -> std::string { return nextc(); };
        if (a == "--bin") bin = nextc();
        else if (a == "--fixups") fixups = nextc();
        else if (a == "--ref") ref_path = nextc();
        else if (a == "--label") label = next();
        else if (a == "--max-diag") max_diag = static_cast<unsigned>(std::strtoul(next().c_str(), nullptr, 10));
        else if (a == "--only") {
            const std::string v = next();
            for (size_t p = 0; p <= v.size();) {
                const size_t q = v.find(',', p);
                only.insert(static_cast<uint32_t>(std::strtoul(v.substr(p, q - p).c_str(), nullptr, 10)));
                if (q == std::string::npos) break;
                p = q + 1;
            }
        } else if (a == "--mutate") {
            const std::string v = next();
            const size_t c = v.find(':');
            if (c == std::string::npos) die("--mutate F:I%s");
            mut_fn = std::strtol(v.substr(0, c).c_str(), nullptr, 10);
            mut_case = std::strtol(v.substr(c + 1).c_str(), nullptr, 10);
        } else die("argumento desconhecido: %s", a);
    }
    if (!ref_path) die("--ref é obrigatório%s");

    // ---- referência do oráculo ----
    FILE *fp = std::fopen(ref_path, "rb");
    if (!fp) die("não consegui abrir %s (rode out/build-x86_64/sc_poc20_oracle)", ref_path);
    Poc20FileHeader h{};
    std::vector<Poc20FnHeader> fh(kNumFns);
    std::vector<Poc20Result> refs(size_t(kNumFns) * kCases);
    bool rd = std::fread(&h, sizeof h, 1, fp) == 1;
    if (!rd || std::memcmp(h.magic, "SCPOC20", 8) != 0 || h.version != kFileVersion) die("%s: cabeçalho inválido", ref_path);
    if (h.nfuncs != kNumFns || h.ncases != kCases || h.record_size != sizeof(Poc20Result) || h.catalog_hash != catalog_hash())
        die("%s: catálogo/formato diferente deste verificador (regere com sc_poc20_oracle)", ref_path);
    if (h.image_hint != kImageHint || h.arena_hint != kArenaHint || h.stack_hint != kStackHint) die("%s: hints diferentes", ref_path);
    rd = std::fread(fh.data(), sizeof(Poc20FnHeader), kNumFns, fp) == kNumFns &&
         std::fread(refs.data(), sizeof(Poc20Result), refs.size(), fp) == refs.size();
    std::fclose(fp);
    if (!rd) die("%s truncado", ref_path);

    // ---- imagem, runtime (D3/D4), pilha e arena nos mesmos endereços do oráculo (D9) ----
    ScLoadOptions o;
    o.binary_path = bin;
    o.fixups_path = fixups;
    o.oracle_mode = false;
    o.mmap_hint = kImageHint;
    std::string err;
    auto loader = ScLoader::load(o, &err);
    if (!loader) die("ScLoader: %s", err);
    const ScfxHeader &fx = loader->header();
    const uint64_t text_off = fx.text_vmaddr - fx.image_base;
    std::vector<ScFn> text((fx.text_size + 15) / 16, nullptr);
    std::vector<ScUnalignedEntry> unaligned;
    for (uint32_t i = 0; i < loader->stats().unaligned_funcs; ++i) unaligned.push_back({loader->unaligned_offsets()[i], &not_lifted});
    uint32_t registered = 0;
    for (uint32_t i = 0; i < sc_poc20_lifted_fns_count; ++i) {
        const ScLiftedFnEntry &e = sc_poc20_lifted_fns[i];
        if ((e.image_offset & 0xF) != 0 || e.image_offset < text_off || e.image_offset - text_off >= fx.text_size)
            die("função levantada fora da tabela direta: %s", e.name);
        text[(e.image_offset - text_off) >> 4] = e.fn;
        ++registered;
    }
    for (uint32_t f = 0; f < kNumFns; ++f)
        if (!text[(kCatalog[f].guest - kImageBase - text_off) >> 4]) die("%s ausente de poc20_lifted.cpp", kCatalog[f].mangled);
    ScDispatchTables dt;
    dt.text_table = text.data();
    dt.text_table_len = text.size();
    dt.unaligned = unaligned.data();
    dt.unaligned_count = static_cast<uint32_t>(unaligned.size());
    auto rt = ScRuntime::create(loader.get(), dt, &err);
    if (!rt) die("ScRuntime: %s", err);
    rt->install();
    void *arena = ::mmap(reinterpret_cast<void *>(kArenaHint), kArenaSize, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (arena != reinterpret_cast<void *>(kArenaHint)) die("arena: SO não honrou o hint 0x8100000000 (D9)%s");
    auto stack = ScVirtualStack::create(kStackSize, kStackHint, &err);
    if (!stack) die("pilha guest: %s", err);
    if (loader->base_host() != kImageHint) die("imagem fora do hint%s");

    Env env;
    env.image = reinterpret_cast<uint8_t *>(loader->base_host());
    env.arena = static_cast<uint8_t *>(arena);
    env.stack_top = stack->top();

    std::printf("%s: imagem 0x%" PRIx64 " arena 0x%" PRIx64 " pilha 0x%" PRIx64 "; %u funções levantadas na tabela de dispatch\n",
                label.c_str(), loader->base_host(), kArenaHint, stack->guard_base(), registered);

    const auto t0 = std::chrono::steady_clock::now();
    uint64_t execs = 0, divergent = 0, input_mismatch = 0, diags = 0;
    for (uint32_t f = 0; f < kNumFns; ++f) {
        if (!only.empty() && !only.count(f)) continue;
        const FnDesc &d = kCatalog[f];
        if (fh[f].guest != d.guest) die("ordem do catálogo difere do .bin%s");
        Hasher inputs;
        uint64_t fdiv = 0;
        for (uint32_t i = 0; i < kCases; ++i) {
            alignas(16) CpuCtx in;
            Gen g(env, in, f, i);
            const uint64_t ih = make_case(env, in, f, i, g);
            inputs.u64(ih);
            const Poc20Result &want = refs[size_t(f) * kCases + i];
            if (ih != want.input_hash) {
                if (input_mismatch++ < 4) std::printf("  ENTRADA DIFERENTE: [%u] %s caso %u (gerador não determinístico)\n", f, d.mangled, i);
                ++divergent;
                ++fdiv;
                continue;
            }
            alignas(16) CpuCtx c = in;
            sc_call_guest(&c, in.rip);
            ++execs;
            if (int64_t(f) == mut_fn && int64_t(i) == mut_case) c.rax ^= 1; /* autoteste do comparador */
            Poc20Result got;
            collect(env, in, c, g, ih, got);

            std::string why;
            for (unsigned k = 0; k < 16; ++k)
                if (got.gpr[k] != want.gpr[k]) why += std::string(" ") + kGprName[k];
            if (std::memcmp(got.xmm0, want.xmm0, 16)) why += " xmm0";
            if (std::memcmp(got.xmm1, want.xmm1, 16)) why += " xmm1";
            if (got.xmm_hash != want.xmm_hash) why += " xmm_hash";
            if (got.arena_hash != want.arena_hash) why += " memória(arena)";
            if (got.out_len != want.out_len || std::memcmp(got.out, want.out, got.out_len)) why += " saída";
            if (got.status != want.status) why += " status";
            if (got.status != (kStatusCalleeSavedOk | kStatusRspOk)) why += " ABI(rsp/callee-saved)";
            if (why.empty()) continue;
            ++divergent;
            ++fdiv;
            if (diags++ >= max_diag) continue;
            std::printf("  DIVERGÊNCIA [%u] %s caso %u:%s\n", f, d.signature, i, why.c_str());
            std::printf("    entrada: rdi=0x%" PRIx64 " rsi=0x%" PRIx64 " rdx=0x%" PRIx64 " rcx=0x%" PRIx64 " xmm0=%s mxcsr=0x%x\n", in.rdi,
                        in.rsi, in.rdx, in.rcx, hex16(in.xmm[0].u8).c_str(), in.mxcsr);
            for (unsigned k = 0; k < 16; ++k)
                if (got.gpr[k] != want.gpr[k])
                    std::printf("    %-3s oráculo=0x%016" PRIx64 " arm64=0x%016" PRIx64 "\n", kGprName[k], want.gpr[k], got.gpr[k]);
            if (std::memcmp(got.xmm0, want.xmm0, 16))
                std::printf("    xmm0 oráculo=%s arm64=%s\n", hex16(want.xmm0).c_str(), hex16(got.xmm0).c_str());
            if (std::memcmp(got.xmm1, want.xmm1, 16))
                std::printf("    xmm1 oráculo=%s arm64=%s\n", hex16(want.xmm1).c_str(), hex16(got.xmm1).c_str());
            if (got.out_len || want.out_len) {
                std::printf("    saída oráculo=%s\n", hexbytes(want.out, want.out_len).c_str());
                std::printf("    saída arm64  =%s\n", hexbytes(got.out, got.out_len).c_str());
            }
            if (got.status != want.status) std::printf("    status oráculo=0x%x arm64=0x%x\n", want.status, got.status);
        }
        if (inputs.done() != fh[f].inputs_hash && only.empty()) {
            std::printf("  ENTRADAS DIFERENTES (hash agregado) em [%u] %s\n", f, d.mangled);
            ++divergent;
        }
        std::printf("  [%2u] 0x%" PRIx64 " %-8s %-60.60s %u entradas, %" PRIu64 " divergências\n", f, d.guest, d.group, d.signature, kCases,
                    fdiv);
    }
    const double secs = std::chrono::duration<double>(std::chrono::steady_clock::now() - t0).count();
    std::printf("%s: %" PRIu64 " execuções (%u funções × %u entradas), %" PRIu64 " divergências, %.2f s → %s\n", label.c_str(), execs,
                only.empty() ? kNumFns : static_cast<uint32_t>(only.size()), kCases, divergent, secs, divergent ? "FALHOU" : "OK");
    return divergent ? 1 : 0;
}
