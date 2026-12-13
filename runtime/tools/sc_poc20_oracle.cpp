// sc_poc20_oracle — oráculo da PoC de 20 funções (Fase 2, Etapa 4/4; D9). Compilado x86_64,
// roda sob Rosetta 2 no Apple Silicon (ou nativo num Mac Intel).
//
//   sc_poc20_oracle [--bin SimCitysub] [--fixups out/phase1/fixups.bin] --out out/phase2/poc20_ref.bin
//                   [--quiet]
//
// Carrega o SimCitysub com o carregador D3 (oracle_mode: __TEXT RX), imagem em kImageHint, arena
// em kArenaHint e pilha guest (ScVirtualStack) em kStackHint — os mesmos endereços do verificador
// arm64. Para cada função do catálogo (sc_poc20_common.h) × kCases entradas, executa o código
// ORIGINAL do __text mapeado através de sc_poc20_invoke (abaixo), que:
//   - salva os callee-saved do host, rsp e MXCSR do host;
//   - carrega os 16 GPRs, os 16 XMMs e o MXCSR do CpuCtx (rsp = pilha guest) e faz `call`;
//   - na volta, grava os 16 GPRs (inclusive rsp), os 16 XMMs e o MXCSR no CpuCtx e restaura o host.
// O registro de cada caso (Poc20Result) traz rax..r15, xmm0/xmm1, hashes dos XMMs e da arena, a
// região de saída e o estado de rsp/callee-saved (conferidos aqui também: qualquer violação é
// erro do oráculo). Algumas respostas são conferidas contra implementações de referência do host
// (Strlen, FNV1_String8, I32toa base 10) para garantir que o harness chama a função certa.
#include "sc_poc20_common.h"

#include <sys/mman.h>

#include <cinttypes>
#include <cstdlib>
#include <string>
#include <vector>

#include "sc_loader.h"
#include "sc_runtime.h"

#if !defined(__x86_64__)
#error "sc_poc20_oracle executa o __text original: compile para x86_64 (Rosetta 2 no Apple Silicon)"
#endif

extern "C" void sc_poc20_invoke(CpuCtx *ctx, uint64_t target);

// Símbolo C: `_sc_poc20_invoke` no Mach-O, `sc_poc20_invoke` no ELF (runner Linux x86_64).
#if defined(__APPLE__)
#define SC_POC20_SYM "_sc_poc20_invoke"
#else
#define SC_POC20_SYM "sc_poc20_invoke"
#endif
// clang-format off
asm(R"(
    .intel_syntax noprefix
    .text
    .globl )" SC_POC20_SYM R"(
    .p2align 4
)" SC_POC20_SYM R"(:
    push    rbp
    mov     rbp, rsp
    push    rbx
    push    r12
    push    r13
    push    r14
    push    r15
    sub     rsp, 8
    mov     qword ptr [rip + sc_poc20_host_rsp], rsp
    mov     qword ptr [rip + sc_poc20_ctx], rdi
    mov     qword ptr [rip + sc_poc20_target], rsi
    stmxcsr dword ptr [rip + sc_poc20_host_mxcsr]
    movaps  xmm0,  xmmword ptr [rdi + 144 + 0*16]
    movaps  xmm1,  xmmword ptr [rdi + 144 + 1*16]
    movaps  xmm2,  xmmword ptr [rdi + 144 + 2*16]
    movaps  xmm3,  xmmword ptr [rdi + 144 + 3*16]
    movaps  xmm4,  xmmword ptr [rdi + 144 + 4*16]
    movaps  xmm5,  xmmword ptr [rdi + 144 + 5*16]
    movaps  xmm6,  xmmword ptr [rdi + 144 + 6*16]
    movaps  xmm7,  xmmword ptr [rdi + 144 + 7*16]
    movaps  xmm8,  xmmword ptr [rdi + 144 + 8*16]
    movaps  xmm9,  xmmword ptr [rdi + 144 + 9*16]
    movaps  xmm10, xmmword ptr [rdi + 144 + 10*16]
    movaps  xmm11, xmmword ptr [rdi + 144 + 11*16]
    movaps  xmm12, xmmword ptr [rdi + 144 + 12*16]
    movaps  xmm13, xmmword ptr [rdi + 144 + 13*16]
    movaps  xmm14, xmmword ptr [rdi + 144 + 14*16]
    movaps  xmm15, xmmword ptr [rdi + 144 + 15*16]
    ldmxcsr dword ptr [rdi + 464]
    mov     rax, qword ptr [rdi + 0]
    mov     rcx, qword ptr [rdi + 8]
    mov     rdx, qword ptr [rdi + 16]
    mov     rbx, qword ptr [rdi + 24]
    mov     rbp, qword ptr [rdi + 40]
    mov     rsi, qword ptr [rdi + 48]
    mov     r8,  qword ptr [rdi + 64]
    mov     r9,  qword ptr [rdi + 72]
    mov     r10, qword ptr [rdi + 80]
    mov     r11, qword ptr [rdi + 88]
    mov     r12, qword ptr [rdi + 96]
    mov     r13, qword ptr [rdi + 104]
    mov     r14, qword ptr [rdi + 112]
    mov     r15, qword ptr [rdi + 120]
    mov     rsp, qword ptr [rdi + 32]
    mov     rdi, qword ptr [rdi + 56]
    cld
    call    qword ptr [rip + sc_poc20_target]
    mov     qword ptr [rip + sc_poc20_save], rdi
    mov     rdi, qword ptr [rip + sc_poc20_ctx]
    mov     qword ptr [rdi + 0], rax
    mov     qword ptr [rdi + 8], rcx
    mov     qword ptr [rdi + 16], rdx
    mov     qword ptr [rdi + 24], rbx
    mov     qword ptr [rdi + 32], rsp
    mov     qword ptr [rdi + 40], rbp
    mov     qword ptr [rdi + 48], rsi
    mov     qword ptr [rdi + 64], r8
    mov     qword ptr [rdi + 72], r9
    mov     qword ptr [rdi + 80], r10
    mov     qword ptr [rdi + 88], r11
    mov     qword ptr [rdi + 96], r12
    mov     qword ptr [rdi + 104], r13
    mov     qword ptr [rdi + 112], r14
    mov     qword ptr [rdi + 120], r15
    mov     rax, qword ptr [rip + sc_poc20_save]
    mov     qword ptr [rdi + 56], rax
    movaps  xmmword ptr [rdi + 144 + 0*16], xmm0
    movaps  xmmword ptr [rdi + 144 + 1*16], xmm1
    movaps  xmmword ptr [rdi + 144 + 2*16], xmm2
    movaps  xmmword ptr [rdi + 144 + 3*16], xmm3
    movaps  xmmword ptr [rdi + 144 + 4*16], xmm4
    movaps  xmmword ptr [rdi + 144 + 5*16], xmm5
    movaps  xmmword ptr [rdi + 144 + 6*16], xmm6
    movaps  xmmword ptr [rdi + 144 + 7*16], xmm7
    movaps  xmmword ptr [rdi + 144 + 8*16], xmm8
    movaps  xmmword ptr [rdi + 144 + 9*16], xmm9
    movaps  xmmword ptr [rdi + 144 + 10*16], xmm10
    movaps  xmmword ptr [rdi + 144 + 11*16], xmm11
    movaps  xmmword ptr [rdi + 144 + 12*16], xmm12
    movaps  xmmword ptr [rdi + 144 + 13*16], xmm13
    movaps  xmmword ptr [rdi + 144 + 14*16], xmm14
    movaps  xmmword ptr [rdi + 144 + 15*16], xmm15
    stmxcsr dword ptr [rdi + 464]
    ldmxcsr dword ptr [rip + sc_poc20_host_mxcsr]
    mov     rsp, qword ptr [rip + sc_poc20_host_rsp]
    add     rsp, 8
    pop     r15
    pop     r14
    pop     r13
    pop     r12
    pop     rbx
    pop     rbp
    ret

    .data
    .p2align 3
sc_poc20_host_rsp:   .quad 0
sc_poc20_ctx:        .quad 0
sc_poc20_target:     .quad 0
sc_poc20_save:       .quad 0
sc_poc20_host_mxcsr: .long 0
    .text
    .att_syntax prefix
)");
// clang-format on

static_assert(SC_CTX_OFF_XMM == 144 && SC_CTX_OFF_MXCSR == 464 && SC_CTX_OFF_RSP == 32 && SC_CTX_OFF_RDI == 56,
              "offsets usados por sc_poc20_invoke");

namespace {

using namespace poc20;

[[noreturn]] void die(const char *fmt, const std::string &a = {}) {
    std::fprintf(stderr, "sc_poc20_oracle: ");
    std::fprintf(stderr, fmt, a.c_str());
    std::fprintf(stderr, "\n");
    std::exit(2);
}

uint32_t ref_fnv1_any(const char *s, uint32_t h) {
    for (; *s; ++s) h = (h * 0x1000193u) ^ static_cast<uint8_t>(*s);
    return h;
}

} // namespace

int main(int argc, char **argv) {
    std::setvbuf(stdout, nullptr, _IOLBF, 0);
    const char *bin = "/Applications/SimCity.app/Contents/MacOS/SimCitysub";
    const char *fixups = "out/phase1/fixups.bin";
    const char *out_path = nullptr;
    bool quiet = false;
    for (int i = 1; i < argc; ++i) {
        const std::string a = argv[i];
        auto next = [&]() -> const char * {
            if (i + 1 >= argc) die("%s sem valor", a);
            return argv[++i];
        };
        if (a == "--bin") bin = next();
        else if (a == "--fixups") fixups = next();
        else if (a == "--out") out_path = next();
        else if (a == "--quiet") quiet = true;
        else die("argumento desconhecido: %s", a);
    }
    if (!out_path) die("--out é obrigatório%s");

    ScLoadOptions o;
    o.binary_path = bin;
    o.fixups_path = fixups;
    o.oracle_mode = true;
    o.mmap_hint = kImageHint;
    std::string err;
    auto loader = ScLoader::load(o, &err);
    if (!loader) die("ScLoader: %s", err);
    void *arena = ::mmap(reinterpret_cast<void *>(kArenaHint), kArenaSize, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANON, -1, 0);
    if (arena != reinterpret_cast<void *>(kArenaHint)) die("arena: SO não honrou o hint 0x8100000000 (D9)%s");
    auto stack = ScVirtualStack::create(kStackSize, kStackHint, &err);
    if (!stack) die("pilha guest: %s", err);

    Env env;
    env.image = reinterpret_cast<uint8_t *>(loader->base_host());
    env.arena = static_cast<uint8_t *>(arena);
    env.stack_top = stack->top();
    if (loader->base_host() != kImageHint) die("imagem fora do hint%s");

    std::vector<Poc20Result> recs(size_t(kNumFns) * kCases);
    std::vector<Poc20FnHeader> fh(kNumFns);
    uint64_t bad_status = 0, ref_checked = 0, ref_bad = 0;
    for (uint32_t f = 0; f < kNumFns; ++f) {
        const FnDesc &d = kCatalog[f];
        Hasher inputs;
        uint64_t nonzero_out = 0;
        for (uint32_t i = 0; i < kCases; ++i) {
            alignas(16) CpuCtx in;
            Gen g(env, in, f, i);
            const uint64_t ih = make_case(env, in, f, i, g);
            inputs.u64(ih);
            alignas(16) CpuCtx out = in;
            sc_poc20_invoke(&out, in.rip);
            Poc20Result &r = recs[size_t(f) * kCases + i];
            collect(env, in, out, g, ih, r);
            if (r.status != (kStatusCalleeSavedOk | kStatusRspOk)) {
                if (bad_status++ < 8)
                    std::fprintf(stderr, "  %s caso %u: status 0x%x (callee-saved/rsp violados no ORIGINAL?)\n", d.mangled, i, r.status);
            }
            nonzero_out += r.gpr[RAX] != in.rax;
            // conferências de referência no host (o harness chama a função certa com os argumentos certos)
            if (d.guest == 0x1001c7330) { // Strlen
                ++ref_checked;
                ref_bad += r.gpr[RAX] != std::strlen(reinterpret_cast<const char *>(in.rdi));
            } else if (d.guest == 0x1001b5990 && static_cast<uint32_t>(in.rdx) == 0) { // FNV1_String8, kCharCaseAny
                ++ref_checked;
                ref_bad += static_cast<uint32_t>(r.gpr[RAX]) != ref_fnv1_any(reinterpret_cast<const char *>(in.rdi), static_cast<uint32_t>(in.rsi));
            } else if (d.guest == 0x1001ca8f0 && static_cast<uint32_t>(in.rdx) == 10) { // I32toa base 10
                char want[32];
                std::snprintf(want, sizeof want, "%d", static_cast<int32_t>(static_cast<uint32_t>(in.rdi)));
                ++ref_checked;
                ref_bad += std::strcmp(reinterpret_cast<const char *>(r.out), want) != 0 || r.gpr[RAX] != in.rsi;
            }
        }
        fh[f].guest = d.guest;
        fh[f].inputs_hash = inputs.done();
        if (!quiet)
            std::printf("  [%2u] 0x%" PRIx64 " %-8s %-52.52s %u casos (rax mudou em %" PRIu64 ")\n", f, d.guest, d.group, d.signature,
                        kCases, nonzero_out);
    }

    Poc20FileHeader h{};
    std::memcpy(h.magic, "SCPOC20", 8);
    h.version = kFileVersion;
    h.nfuncs = kNumFns;
    h.ncases = kCases;
    h.record_size = sizeof(Poc20Result);
    h.catalog_hash = catalog_hash();
    h.image_hint = kImageHint;
    h.arena_hint = kArenaHint;
    h.stack_hint = kStackHint;
    FILE *fp = std::fopen(out_path, "wb");
    if (!fp) die("não consegui abrir %s", out_path);
    bool ok = std::fwrite(&h, sizeof h, 1, fp) == 1 && std::fwrite(fh.data(), sizeof(Poc20FnHeader), fh.size(), fp) == fh.size() &&
              std::fwrite(recs.data(), sizeof(Poc20Result), recs.size(), fp) == recs.size();
    ok &= std::fclose(fp) == 0;
    if (!ok) die("erro gravando %s", out_path);

    std::printf("sc_poc20_oracle: %u funções × %u entradas = %zu execuções do __text original (x86_64), imagem 0x%" PRIx64
                " arena 0x%" PRIx64 " pilha 0x%" PRIx64 "; %" PRIu64 " conferências de referência no host (%" PRIu64
                " erradas); status violado: %" PRIu64 " → %s\n",
                kNumFns, kCases, recs.size(), loader->base_host(), kArenaHint, stack->guard_base(), ref_checked, ref_bad, bad_status,
                out_path);
    return (bad_status || ref_bad || ref_checked == 0) ? 1 : 0;
}
