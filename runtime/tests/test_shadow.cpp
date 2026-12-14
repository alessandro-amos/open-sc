// test_shadow — sc_shadow (fronteira FFI, corpus SCSHREC1, shadow execution).
//
// Sem a imagem do jogo: as "funções levantadas" daqui seguem a convenção do runtime (o chamador
// empurra o endereço de retorno; `ret` = ctx->rsp += 8) sobre uma pilha host comum (memória
// plana: endereço guest = ponteiro host) e as exceções guest usam o alocador de fallback do sc_eh
// (std::calloc, sem operator new guest instalado).
//
//  [1] sc_ffi_catch_guest: retorno normal; exceção guest (rsp/callee-saved restaurados, exceção
//      destruída); exceção ainda capturada (still_caught); exceções do host (std::exception, int).
//  [2] corpus: grava/lê SCSHREC1 (campos, buffers, amostragem 1/k, dedup), rejeita corrompido.
//  [3] shadow OK: candidato equivalente → 0 divergências, nenhum repro, efeito do original.
//  [4] shadow divergente: buffer de saída, buffer só de entrada, rax, xmm0 (máscara), callee-saved,
//      exceção só no candidato, exceção nos dois (relançada intacta), sem relançar; o repro .bin
//      relido reproduz a divergência; o jogo sempre fica com o resultado do original.
#include <sys/stat.h>
#include <unistd.h>

#include <cctype>
#include <cinttypes>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <dirent.h>
#include <stdexcept>
#include <string>
#include <vector>

#include "sc_eh.h"
#include "sc_mem.h"
#include "sc_runtime.h"
#include "sc_shadow.h"

namespace {

int g_checks = 0, g_fail = 0;
#define CHECK(x)                                                                                                       \
    do {                                                                                                               \
        ++g_checks;                                                                                                    \
        if (!(x)) {                                                                                                    \
            ++g_fail;                                                                                                  \
            std::fprintf(stderr, "FALHOU %s:%d: %s\n", __FILE__, __LINE__, #x);                                       \
        }                                                                                                              \
    } while (0)

/* Pilha host para o ctx. */
alignas(16) uint8_t g_stack[64 * 1024];

CpuCtx fresh_ctx() {
    CpuCtx c;
    c.rsp = reinterpret_cast<uint64_t>(g_stack + sizeof g_stack - 64);
    c.rbp = 0x1111;
    c.rbx = 0x2222;
    c.r12 = 0x3333;
    c.r13 = 0x4444;
    c.r14 = 0x5555;
    c.r15 = 0x6666;
    return c;
}

uint64_t p2u(const void *p) { return static_cast<uint64_t>(reinterpret_cast<uintptr_t>(p)); }
template <class T> T *u2p(uint64_t a) { return reinterpret_cast<T *>(static_cast<uintptr_t>(a)); }

constexpr uint64_t kTypeInfo = 0xABCD0000;

/* ---- funções "levantadas" ---------------------------------------------------------------------- */

void ret_(CpuCtx *c) { c->rsp += 8; }

void fn_answer(CpuCtx *c) {
    c->rax = 42;
    ret_(c);
}

/* Frame de 64 B, suja callee-saved e lança (como o código levantado faria no meio da função). */
void fn_throws(CpuCtx *c) {
    c->rsp -= 64;
    c->rbx = 0xdead;
    c->r12 = 0xbeef;
    c->rbp = c->rsp;
    const uint64_t obj = sc_cxa_allocate_exception(c, 24);
    *u2p<uint64_t>(obj) = 0x5EED;
    sc_cxa_throw(c, obj, kTypeInfo, 0);
}

/* catch(...) { throw; } sem ___cxa_end_catch no caminho (handler "mal levantado"). */
void fn_rethrow_still_caught(CpuCtx *c) {
    const uint64_t obj = sc_cxa_allocate_exception(c, 8);
    try {
        sc_cxa_throw(c, obj, kTypeInfo, 0);
    } catch (const ScGuestExceptionHandle &h) {
        sc_cxa_begin_catch(c, h.control_ptr());
        sc_cxa_rethrow(c);
    }
}

void fn_host_std(CpuCtx *c) {
    c->rbx = 1;
    throw std::runtime_error("bug do host");
}
void fn_host_int(CpuCtx *) { throw 7; }

/* Soma int32 de in[0..n) em out[0] (int64), conta em out[1], rax = soma, xmm0 = média (double).
 * rdi = in, rsi = n, rdx = out. */
void sum_orig(CpuCtx *c) {
    const int32_t *in = u2p<const int32_t>(c->rdi);
    int64_t *out = u2p<int64_t>(c->rdx);
    int64_t s = 0;
    for (uint64_t i = 0; i < c->rsi; ++i) s += in[i];
    out[0] = s;
    out[1] = static_cast<int64_t>(c->rsi);
    c->rax = static_cast<uint64_t>(s);
    c->xmm[0] = ScXmm{};
    c->xmm[0].f64[0] = c->rsi ? static_cast<double>(s) / static_cast<double>(c->rsi) : 0.0;
    c->rcx = 0xC0FFEE; /* caller-saved: livre */
    ret_(c);
}

/* Candidatos: o "port" (equivalente) e mutações. */
template <int Bug> void sum_cand(CpuCtx *c) {
    const int32_t *in = u2p<const int32_t>(c->rdi);
    int64_t *out = u2p<int64_t>(c->rdx);
    int64_t s = 0;
    for (uint64_t i = c->rsi; i-- > 0;) s += in[i]; /* ordem inversa: mesma soma */
    if (Bug == 1 && c->rsi > 2) s += 1;                  /* off-by-one só com n > 2 */
    if (Bug == 2) const_cast<int32_t *>(in)[0] = 0;      /* escreve no buffer de entrada */
    out[0] = s;
    out[1] = static_cast<int64_t>(c->rsi);
    c->rax = static_cast<uint64_t>(s) + (Bug == 3 ? 0x100000000ull : 0); /* bits altos de rax */
    c->xmm[0] = ScXmm{};
    c->xmm[0].f64[0] = c->rsi ? static_cast<double>(s) / static_cast<double>(c->rsi) : 0.0;
    if (Bug == 4) c->xmm[0].u64[0] ^= 1; /* 1 ulp */
    if (Bug == 4) c->xmm[0].u64[1] = 0x77; /* lane alta: lixo permitido pela máscara */
    if (Bug == 5) c->rbx = 0xBAD;          /* callee-saved não restaurado */
    if (Bug == 7) out[1] += 1;             /* só o 2º campo de out */
    if (Bug == 6) {                        /* lança onde o original não lança */
        const uint64_t obj = sc_cxa_allocate_exception(c, 16);
        sc_cxa_throw(c, obj, kTypeInfo, 0);
    }
    ret_(c);
}

/* Original e candidato que lançam a mesma exceção depois de escrever out. */
void throw_orig(CpuCtx *c) {
    u2p<int64_t>(c->rdx)[0] = 99;
    const uint64_t obj = sc_cxa_allocate_exception(c, 16);
    *u2p<uint64_t>(obj) = 0xA11CE;
    sc_cxa_throw(c, obj, kTypeInfo, 0);
}
void throw_cand(CpuCtx *c) {
    u2p<int64_t>(c->rdx)[0] = 99;
    const uint64_t obj = sc_cxa_allocate_exception(c, 16);
    sc_cxa_throw(c, obj, kTypeInfo, 0);
}

/* ---- auxiliares --------------------------------------------------------------------------------- */

std::string g_tmp;

std::vector<std::string> list_dir(const std::string &d, const char *suffix) {
    std::vector<std::string> v;
    DIR *dir = opendir(d.c_str());
    if (!dir) return v;
    while (dirent *e = readdir(dir)) {
        const std::string n = e->d_name;
        if (n.size() > std::strlen(suffix) && n.compare(n.size() - std::strlen(suffix), std::string::npos, suffix) == 0)
            v.push_back(d + "/" + n);
    }
    closedir(dir);
    return v;
}

void rm_rf(const std::string &d) {
    const std::string cmd = "rm -rf '" + d + "'";
    if (std::system(cmd.c_str()) != 0) std::fprintf(stderr, "aviso: %s falhou\n", cmd.c_str());
}

struct SumIO {
    int32_t in[6] = {3, -7, 11, 100000, 5, 0}; /* 24 B: sem padding antes de out (memcmp da struct) */
    int64_t out[2] = {-1, -1};
};

void setup_sum(CpuCtx &c, SumIO &io, uint64_t n) {
    c.rdi = p2u(io.in);
    c.rsi = n;
    c.rdx = p2u(io.out);
}

void bufs_of(SumIO &io, ScShadowBuf b[2]) {
    b[0] = {p2u(io.in), io.in, sizeof io.in, SC_SHADOW_IN};
    b[1] = {p2u(io.out), io.out, sizeof io.out, SC_SHADOW_OUT};
}

ScShadowSite sum_site(const char *name) {
    ScShadowSite s{};
    s.name = name;
    s.guest_addr = 0x1003a6c50;
    s.sample_k = 1;
    s.rax_mask = ~0ull;
    s.xmm_mask[0][0] = ~0ull; /* double em xmm0 lane 0; lane alta e xmm1: rascunho */
    return s;
}

/* ---- [1] FFI ---------------------------------------------------------------------------------- */

void test_ffi() {
    std::printf("[1] sc_ffi_catch_guest\n");
    {
        CpuCtx c = fresh_ctx();
        const uint64_t rsp0 = c.rsp;
        ScFfiError e;
        CHECK(sc_ffi_catch_guest(&c, fn_answer, &e) == SC_FFI_OK);
        CHECK(e.status == SC_FFI_OK && c.rax == 42 && c.rsp == rsp0);
    }
    {
        CpuCtx c = fresh_ctx();
        const CpuCtx in = c;
        const uint32_t depth0 = sc_eh_caught_depth();
        ScFfiError e;
        const int32_t st = sc_ffi_catch_guest(&c, fn_throws, &e);
        CHECK(st == SC_FFI_GUEST_EXCEPTION && e.status == st);
        CHECK(c.rsp == in.rsp && c.rbp == in.rbp && c.rbx == in.rbx && c.r12 == in.r12 && c.r13 == in.r13 &&
              c.r14 == in.r14 && c.r15 == in.r15);
        CHECK(c.rax == 0 && c.rdx == 0);
        CHECK(e.type_info == kTypeInfo && e.obj != 0 && e.still_caught == 0);
        CHECK(std::strstr(e.what, "destruída") != nullptr);
        CHECK(sc_eh_caught_depth() == depth0);
        std::printf("    exceção guest → status %d, rsp/callee-saved restaurados: %s\n", st, e.what);
    }
    {
        CpuCtx c = fresh_ctx();
        ScFfiError e;
        const int32_t st = sc_ffi_catch_guest(&c, fn_rethrow_still_caught, &e);
        CHECK(st == SC_FFI_GUEST_EXCEPTION && e.still_caught == 1);
        CHECK(sc_eh_caught_depth() == 1);
        /* dono é o handler: encerra o catch (rethrown → não destrói) e libera aqui */
        sc_cxa_end_catch(&c);
        CHECK(sc_eh_caught_depth() == 0);
        sc_cxa_free_exception(&c, e.obj);
        std::printf("    exceção ainda capturada → reportada sem destruir: %s\n", e.what);
    }
    {
        CpuCtx c = fresh_ctx();
        const uint64_t rbx0 = c.rbx;
        ScFfiError e;
        CHECK(sc_ffi_catch_guest(&c, fn_host_std, &e) == SC_FFI_HOST_EXCEPTION);
        CHECK(std::strstr(e.what, "bug do host") != nullptr && c.rbx == rbx0);
        CHECK(sc_ffi_catch_guest(&c, fn_host_int, &e) == SC_FFI_HOST_EXCEPTION);
        CHECK(std::strstr(e.what, "desconhecido") != nullptr);
        /* err nulo é aceito */
        CHECK(sc_ffi_catch_guest(&c, fn_host_int, nullptr) == SC_FFI_HOST_EXCEPTION);
    }
    {
        /* muitas exceções seguidas: nada vaza para a pilha de capturadas */
        CpuCtx c = fresh_ctx();
        int n = 0;
        for (int i = 0; i < 1000; ++i) n += sc_ffi_catch_guest(&c, fn_throws, nullptr) == SC_FFI_GUEST_EXCEPTION;
        CHECK(n == 1000 && sc_eh_caught_depth() == 0 && c.rsp == fresh_ctx().rsp);
    }
}

/* ---- [2] corpus -------------------------------------------------------------------------------- */

void test_corpus() {
    std::printf("[2] corpus SCSHREC1\n");
    sc_shadow_set_dir(g_tmp);
    ScShadowSite site = sum_site("GB::cEcoGame::CreateUnit");
    site.sample_k = 3;
    std::vector<std::string> paths;
    for (int i = 0; i < 9; ++i) {
        CpuCtx c = fresh_ctx();
        SumIO io;
        io.in[0] = i; /* entradas distintas */
        setup_sum(c, io, 5);
        c.mxcsr = 0x9F80;
        c.xmm[5].u64[1] = 0x0123456789ABCDEFull + static_cast<uint64_t>(i);
        ScShadowBuf b[2];
        bufs_of(io, b);
        std::string p;
        const bool rec = sc_shadow_record(&site, c, b, 2, &p);
        CHECK(rec == (i % 3 == 0));
        if (rec) paths.push_back(p);
        else CHECK(p.empty());
    }
    const std::string dir = g_tmp + "/corpus/GB__cEcoGame__CreateUnit";
    CHECK(paths.size() == 3 && list_dir(dir, ".bin").size() == 3);

    ScShadowRecord r;
    std::string err;
    CHECK(sc_shadow_read_record(paths[1], &r, &err));
    CHECK(r.name == "GB::cEcoGame::CreateUnit" && r.guest_addr == 0x1003a6c50 && r.seq == 3);
    CHECK(r.mxcsr == 0x9F80 && r.ctx.mxcsr == 0x9F80);
    CHECK(r.ctx.rsi == 5 && r.ctx.rbx == 0x2222 && r.ctx.r15 == 0x6666 && r.ctx.rflags == 0x202);
    CHECK(r.ctx.xmm[5].u64[1] == 0x0123456789ABCDEFull + 3);
    CHECK(r.bufs.size() == 2 && r.bufs[0].size == 24 && r.bufs[0].flags == SC_SHADOW_IN);
    int32_t in0 = 0;
    std::memcpy(&in0, r.bufs[0].bytes.data(), 4);
    CHECK(in0 == 3 && r.bufs[1].flags == SC_SHADOW_OUT && r.bufs[1].bytes.size() == 16);

    /* dedup: mesma entrada em outra chamada → mesmo arquivo */
    {
        ScShadowSite s1 = sum_site("dedup");
        CpuCtx c = fresh_ctx();
        SumIO io;
        setup_sum(c, io, 5);
        ScShadowBuf b[2];
        bufs_of(io, b);
        std::string p1, p2;
        CHECK(sc_shadow_record(&s1, c, b, 2, &p1) && sc_shadow_record(&s1, c, b, 2, &p2));
        CHECK(p1 == p2 && list_dir(g_tmp + "/corpus/dedup", ".bin").size() == 1);
    }
    /* sample_k = 0: nunca */
    {
        ScShadowSite s0 = sum_site("nunca");
        s0.sample_k = 0;
        CpuCtx c = fresh_ctx();
        CHECK(!sc_shadow_record(&s0, c, nullptr, 0));
    }
    /* corrompido / truncado / magic */
    {
        CpuCtx c = fresh_ctx();
        SumIO io;
        setup_sum(c, io, 5);
        ScShadowBuf b[2];
        bufs_of(io, b);
        std::vector<uint8_t> img = sc_shadow_serialize("x", 1, 0, c, b, 2);
        CHECK(sc_shadow_parse_record(img.data(), img.size(), nullptr, &err));
        std::vector<uint8_t> bad = img;
        bad[500] ^= 0x40;
        CHECK(!sc_shadow_parse_record(bad.data(), bad.size(), nullptr, &err) && err.find("checksum") != std::string::npos);
        CHECK(!sc_shadow_parse_record(img.data(), img.size() - 9, nullptr, &err));
        bad = img;
        bad[0] = 'X';
        CHECK(!sc_shadow_parse_record(bad.data(), bad.size(), nullptr, &err) && err.find("magic") != std::string::npos);
        CHECK(!sc_shadow_read_record(g_tmp + "/nao_existe.bin", nullptr, &err));
        std::printf("    9 chamadas com 1/3 → 3 gravações; dedup ok; corrompido rejeitado (%s); %zu bytes por registro\n",
                    "checksum/magic/truncado", img.size());
    }
}

/* ---- [3]/[4] shadow ---------------------------------------------------------------------------- */

struct VerifyOut {
    int32_t st;
    ScShadowResult res;
    SumIO io;
    CpuCtx ctx;
};

VerifyOut run_verify(ScShadowSite &site, ScFn cand, uint64_t n) {
    VerifyOut v;
    v.ctx = fresh_ctx();
    setup_sum(v.ctx, v.io, n);
    ScShadowBuf b[2];
    bufs_of(v.io, b);
    v.st = sc_shadow_verify(&site, sum_orig, cand, &v.ctx, b, 2, &v.res);
    return v;
}

/* Efeito esperado do original. */
bool original_effect(const VerifyOut &v, uint64_t n) {
    SumIO ref;
    CpuCtx c = fresh_ctx();
    setup_sum(c, ref, n);
    sc_push64(&c, kScGuestReturnSentinel);
    sum_orig(&c);
    return std::memcmp(&ref, &v.io, sizeof ref) == 0 && c.rax == v.ctx.rax && c.rsp == v.ctx.rsp &&
           c.rbx == v.ctx.rbx && c.xmm[0].u64[0] == v.ctx.xmm[0].u64[0] && c.rcx == v.ctx.rcx;
}

void test_shadow_ok() {
    std::printf("[3] shadow: candidato equivalente\n");
    sc_shadow_set_dir(g_tmp + "/ok");
    sc_shadow_reset_stats();
    ScShadowSite site = sum_site("sum_ok");
    int div = 0;
    for (uint64_t n = 0; n <= 5; ++n)
        for (int rep = 0; rep < 100; ++rep) {
            VerifyOut v = run_verify(site, sum_cand<0>, n);
            div += v.res.diverged;
            CHECK(v.st == SC_FFI_OK && v.res.verified && v.res.repro_path.empty());
            if (rep == 0) CHECK(original_effect(v, n));
        }
    const ScShadowStats st = sc_shadow_stats();
    CHECK(div == 0 && st.calls == 600 && st.verified == 600 && st.divergences == 0 && st.repro_written == 0);
    CHECK(list_dir(g_tmp + "/ok/sum_ok", ".bin").empty());
    /* amostragem 1/4 */
    ScShadowSite s4 = sum_site("sum_k4");
    s4.sample_k = 4;
    int ver = 0;
    for (int i = 0; i < 8; ++i) {
        VerifyOut v = run_verify(s4, sum_cand<1>, 5); /* candidato com bug: só as amostradas notam */
        ver += v.res.verified;
        CHECK(original_effect(v, 5));
    }
    CHECK(ver == 2);
    std::printf("    600 chamadas, 600 verificadas, 0 divergências; 1/4 → %d de 8 verificadas\n", ver);
}

/* Diagnóstico sem o endereço (heap) do objeto de exceção, que muda de uma execução a outra. */
std::string strip_obj(std::string d) {
    for (size_t p; (p = d.find("obj=0x")) != std::string::npos;) {
        size_t e = p + 6;
        while (e < d.size() && std::isxdigit(static_cast<unsigned char>(d[e]))) ++e;
        d.erase(p, e - p);
    }
    return d;
}

template <int Bug> void expect_div(const char *what, uint64_t n, const char *needle, ScShadowSite site) {
    sc_shadow_reset_stats();
    VerifyOut v = run_verify(site, sum_cand<Bug>, n);
    CHECK(v.st == SC_FFI_OK && v.res.verified && v.res.diverged);
    CHECK(v.res.diag.find(needle) != std::string::npos);
    CHECK(original_effect(v, n)); /* o jogo segue com o original */
    CHECK(!v.res.repro_path.empty() && v.res.repro_path.rfind("erro", 0) != 0);
    const ScShadowStats st = sc_shadow_stats();
    CHECK(st.divergences == 1 && st.repro_written == 1);
    struct stat sb{};
    const std::string txt = v.res.repro_path.substr(0, v.res.repro_path.size() - 4) + ".txt";
    CHECK(::stat(txt.c_str(), &sb) == 0 && sb.st_size > 0);
    /* o repro é a ENTRADA: relido e reaplicado, reproduz a divergência */
    ScShadowRecord r;
    std::string err;
    CHECK(sc_shadow_read_record(v.res.repro_path, &r, &err));
    SumIO io;
    CHECK(r.bufs.size() == 2 && r.bufs[0].bytes.size() == sizeof io.in);
    std::memcpy(io.in, r.bufs[0].bytes.data(), sizeof io.in);
    std::memcpy(io.out, r.bufs[1].bytes.data(), sizeof io.out);
    CHECK(io.out[0] == -1 && io.out[1] == -1); /* estado de antes da chamada */
    CpuCtx c = r.ctx;
    c.rdi = p2u(io.in);
    c.rdx = p2u(io.out);
    CHECK(c.rsi == n);
    ScShadowSite again = site;
    again.name = "replay";
    again.seq = 0;
    ScShadowBuf b[2];
    bufs_of(io, b);
    b[0].addr = r.bufs[0].addr; /* endereços como gravados: o diagnóstico sai idêntico */
    b[1].addr = r.bufs[1].addr;
    ScShadowResult rr;
    sc_shadow_verify(&again, sum_orig, sum_cand<Bug>, &c, b, 2, &rr);
    CHECK(rr.diverged && strip_obj(rr.diag) == strip_obj(v.res.diag));
    if (strip_obj(rr.diag) != strip_obj(v.res.diag)) std::fprintf(stderr, "replay:\n%s\noriginal:\n%s\n", rr.diag.c_str(), v.res.diag.c_str());
    std::printf("    mutação %-34s → detectada; repro %s\n      %s\n", what,
                v.res.repro_path.substr(g_tmp.size()).c_str(), v.res.diag.c_str());
}

void test_shadow_div() {
    std::printf("[4] shadow: mutações\n");
    sc_shadow_set_dir(g_tmp + "/div");
    const ScShadowSite base = sum_site("sum_div");
    expect_div<1>("off-by-one no buffer de saída", 5, "buf[1]", base);
    expect_div<2>("escrita em buffer só de entrada", 5, "só de entrada", base);
    expect_div<3>("bits altos de rax", 5, "rax:", base);
    expect_div<4>("xmm0 lane 0 (+1 ulp)", 5, "xmm0[lane64 0]", base);
    expect_div<5>("rbx (callee-saved) não restaurado", 5, "rbx:", base);
    expect_div<6>("exceção só no candidato", 5, "status: original=0 candidato=1", base);

    /* bug que só aparece com n > 2: n = 2 passa */
    {
        ScShadowSite s = base;
        VerifyOut v = run_verify(s, sum_cand<1>, 2);
        CHECK(!v.res.diverged);
    }
    /* sem a máscara de xmm0 o 1 ulp passa — a máscara é a declaração do retorno float */
    {
        ScShadowSite s = base;
        s.xmm_mask[0][0] = 0;
        VerifyOut v = run_verify(s, sum_cand<4>, 5);
        CHECK(!v.res.diverged);
        /* a lane alta (0x77) nunca é comparada com a máscara padrão */
        s.xmm_mask[0][0] = ~0ull;
        s.xmm_mask[0][1] = 0;
        CHECK(run_verify(s, sum_cand<4>, 5).res.diag.find("lane64 1") == std::string::npos);
    }
    /* buffer volátil: isolado mas não comparado */
    {
        ScShadowSite s = base;
        VerifyOut v;
        v.ctx = fresh_ctx();
        setup_sum(v.ctx, v.io, 5);
        ScShadowBuf b[2];
        bufs_of(v.io, b);
        b[1].flags = SC_SHADOW_OUT | SC_SHADOW_VOLATILE;
        sc_shadow_verify(&s, sum_orig, sum_cand<7>, &v.ctx, b, 2, &v.res);
        CHECK(!v.res.diverged && original_effect(v, 5));
        CHECK(run_verify(s, sum_cand<7>, 5).res.diverged); /* não volátil: detectado */
    }
    /* original e candidato lançam: sem divergência; a exceção do ORIGINAL é relançada intacta */
    {
        sc_shadow_reset_stats();
        ScShadowSite s = base;
        CpuCtx c = fresh_ctx();
        const CpuCtx in = c;
        SumIO io;
        setup_sum(c, io, 5);
        ScShadowBuf b[2];
        bufs_of(io, b);
        ScShadowResult res;
        bool caught = false;
        try {
            sc_shadow_verify(&s, throw_orig, throw_cand, &c, b, 2, &res);
        } catch (const ScGuestExceptionHandle &h) {
            caught = true;
            CHECK(*u2p<uint64_t>(h.ex->obj) == 0xA11CE); /* a do original */
            sc_cxa_free_exception(&c, h.ex->obj);
        }
        CHECK(caught && !res.diverged && res.orig_status == SC_FFI_GUEST_EXCEPTION &&
              res.cand_status == SC_FFI_GUEST_EXCEPTION && io.out[0] == 99);
        const ScShadowStats st = sc_shadow_stats();
        CHECK(st.orig_exceptions == 1 && st.cand_exceptions == 1 && st.divergences == 0);
        /* sem relançar (modo FFI): status do original, ctx de entrada, exceção destruída */
        c = fresh_ctx();
        setup_sum(c, io, 5);
        const int32_t r2 = sc_shadow_verify(&s, throw_orig, throw_cand, &c, b, 2, &res, false);
        CHECK(r2 == SC_FFI_GUEST_EXCEPTION && c.rsp == in.rsp && c.rbx == in.rbx && sc_eh_caught_depth() == 0);
        /* original lança, candidato não → divergência */
        c = fresh_ctx();
        setup_sum(c, io, 5);
        const int32_t r3 = sc_shadow_verify(&s, throw_orig, sum_cand<0>, &c, b, 2, &res, false);
        CHECK(r3 == SC_FFI_GUEST_EXCEPTION && res.diverged && res.diag.find("original=1 candidato=0") != std::string::npos);
        std::printf("    exceção nos dois → relançada a do original; só no original → %s\n", res.diag.c_str());
    }
    /* duas divergências idênticas → o mesmo repro (dedup) */
    {
        sc_shadow_set_dir(g_tmp + "/dedup");
        ScShadowSite s = base;
        const std::string p1 = run_verify(s, sum_cand<1>, 5).res.repro_path;
        const std::string p2 = run_verify(s, sum_cand<1>, 5).res.repro_path;
        CHECK(p1 == p2 && list_dir(g_tmp + "/dedup/sum_div", ".bin").size() == 1);
    }
}

} // namespace

int main() {
    char tmpl[] = "/tmp/test_shadow.XXXXXX";
    const char *d = mkdtemp(tmpl);
    if (!d) {
        std::perror("mkdtemp");
        return 2;
    }
    g_tmp = d;
    test_ffi();
    test_corpus();
    test_shadow_ok();
    test_shadow_div();
    rm_rf(g_tmp);
    std::printf("test_shadow: %d checks, %d falhas\n", g_checks, g_fail);
    return g_fail == 0 ? 0 : 1;
}
