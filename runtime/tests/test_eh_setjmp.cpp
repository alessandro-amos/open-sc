// test_eh_setjmp — exceções C++ guest (D7, sc_eh.h) e setjmp/longjmp intrínsecos (D6, sc_setjmp.h).
//
// Variantes no ctest (mesmo fonte): -O2 -DSC_TSO=1 e UBSan (-O1 -fsanitize=undefined
// -fno-sanitize-recover=all). As "funções guest" aqui são escritas à mão no mesmo formato do
// código levantado (CpuCtx, pilha virtual, push do endereço de retorno + chamada C++, `ret` =
// rsp += 8); o padrão exato emitido pelo lifter é testado ponta a ponta em
// crates/sc-recomp/tests/lift.rs. Os shims são chamados pela faixa de imports real (ScLoader +
// ScRuntime sobre o SimCitysub), e destrutor/alocador guest de teste vivem em slots de dlsym.
//
// Uso: test_eh_setjmp [SimCitysub] [fixups.bin]
#include <sys/wait.h>
#include <unistd.h>

#include <cinttypes>
#include <csignal>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <string>
#include <vector>

#include "sc_lift_rt.h"
#include "sc_loader.h"

namespace {

int g_fail = 0;
int g_checks = 0;

#define CHECK(c)                                                                \
    do {                                                                        \
        ++g_checks;                                                             \
        if (!(c)) {                                                             \
            ++g_fail;                                                           \
            std::fprintf(stderr, "FALHOU %s:%d: %s\n", __FILE__, __LINE__, #c); \
        }                                                                       \
    } while (0)

#define CHECK_EQ(a, b)                                                                                            \
    do {                                                                                                          \
        ++g_checks;                                                                                               \
        const auto va_ = (a);                                                                                     \
        const auto vb_ = (b);                                                                                     \
        if (!(va_ == vb_)) {                                                                                      \
            ++g_fail;                                                                                             \
            std::fprintf(stderr, "FALHOU %s:%d: %s == %s (0x%" PRIx64 " != 0x%" PRIx64 ")\n", __FILE__, __LINE__, \
                         #a, #b, static_cast<uint64_t>(va_), static_cast<uint64_t>(vb_));                         \
        }                                                                                                         \
    } while (0)

const char *g_binary = SC_TEST_BINARY_PATH;
const char *g_fixups = SC_TEST_FIXUPS_PATH;

// type_info reais do SimCitysub (offsets de imagem; únicos 2 do binário, D7).
constexpr uint64_t kCErrorOff = 0xf740f0;    // EA::ArgScript::cError
constexpr uint64_t kExceptionOff = 0xf3d508; // std::exception
constexpr uint64_t kOtherOff = 0xf3d500;     // endereço qualquer: "tipo" que nenhum catch conhece
constexpr uint64_t kRet = 0x5C5C000000000000ull; // endereço de retorno fictício empurrado pelos "call"

struct Env {
    std::unique_ptr<ScLoader> l;
    std::unique_ptr<ScRuntime> rt;
    std::unique_ptr<ScVirtualStack> st;
    std::vector<ScFn> text;
    std::vector<ScUnalignedEntry> un;
    uint64_t imp_alloc = 0, imp_free = 0, imp_throw = 0, imp_begin = 0, imp_end = 0, imp_rethrow = 0, imp_resume = 0,
             imp_unexpected = 0, imp_longjmp = 0;
    uint64_t dtor = 0, op_new = 0, op_delete = 0;
    uint64_t ti(uint64_t off) const { return l->base_host() + off; }
};
Env g;

void unaligned_dummy(CpuCtx *) { std::abort(); }

uint64_t import_addr(const char *name) {
    for (uint32_t id = 0; id < g.l->import_count(); ++id)
        if (g.l->import_name(id) == name) return g.l->import_slot_host(id);
    return 0;
}

uint64_t guest_slot(const char *name, ScFn fn) {
    const uint64_t a = g.l->alloc_dlsym_slot(name);
    const int32_t idx = g.l->resolve_dlsym_slot(a);
    std::string err;
    if (a == 0 || idx < 0 || !g.rt->register_dlsym_slot(static_cast<uint32_t>(idx), fn, &err)) {
        std::fprintf(stderr, "dlsym slot %s: %s\n", name, err.c_str());
        std::exit(1);
    }
    return a;
}

// ---- eventos (ordem de cleanup / catch / destrutor) ----------------------------------------------
enum { kEvCleanup = 1, kEvCatch = 2, kEvDtor = 100 };
std::vector<uint32_t> g_events;
uint32_t g_new_calls = 0, g_delete_calls = 0;
uint64_t g_last_new = 0, g_last_delete = 0;

// Destrutor guest (via slot de dlsym): registra 100 + payload e emula `ret`. Suja registradores
// caller-saved como um destrutor de verdade poderia.
void guest_dtor(CpuCtx *c) {
    g_events.push_back(kEvDtor + sc_load32(c->rdi));
    c->rax = c->rcx = c->rdx = c->rsi = c->rdi = 0xD7D7D7D7ull;
    c->rsp += 8;
}
// operator new / delete guest de teste (alinhamento 16, como o EA::Allocator).
void guest_new(CpuCtx *c) {
    ++g_new_calls;
    void *p = std::aligned_alloc(16, (static_cast<size_t>(c->rdi) + 15) & ~size_t(15));
    std::memset(p, 0xA5, static_cast<size_t>(c->rdi)); // lixo: o runtime precisa zerar
    c->rax = g_last_new = reinterpret_cast<uintptr_t>(p);
    c->rsp += 8;
}
void guest_delete(CpuCtx *c) {
    ++g_delete_calls;
    g_last_delete = c->rdi;
    std::free(reinterpret_cast<void *>(static_cast<uintptr_t>(c->rdi)));
    c->rsp += 8;
}

void init_ctx(CpuCtx &c) {
    c = CpuCtx{};
    c.image_base_host = reinterpret_cast<uint8_t *>(g.l->base_host());
    c.rsp = g.st->top() - 64;
}

// "call" guest: empurra o retorno fictício e chama (como sc_fn_<hex>(ctx) / sc_dispatch).
void call_import(CpuCtx *c, uint64_t addr) {
    sc_push64(c, kRet);
    sc_dispatch(c, addr);
}

struct Regs {
    uint64_t rsp, rbp, rbx, r12, r13, r14, r15;
};
Regs regs_of(const CpuCtx &c) { return {c.rsp, c.rbp, c.rbx, c.r12, c.r13, c.r14, c.r15}; }
void set_regs(CpuCtx &c, uint64_t tag) {
    c.rbp = tag | 0x5;
    c.rbx = tag | 0x3;
    c.r12 = tag | 0xC;
    c.r13 = tag | 0xD;
    c.r14 = tag | 0xE;
    c.r15 = tag | 0xF;
}
bool same(const Regs &a, const Regs &b) {
    return a.rsp == b.rsp && a.rbp == b.rbp && a.rbx == b.rbx && a.r12 == b.r12 && a.r13 == b.r13 && a.r14 == b.r14 &&
           a.r15 == b.r15;
}

// Emula o `call` coberto por call site do lifter: snapshot antes do push, try/catch, seleção
// pela cadeia (nullptr = cleanup puro, action 0), restauração e rax/rdx do landing pad.
// true = entrou no landing pad; false = a chamada voltou normalmente.
template <class F>
bool covered_call(CpuCtx *ctx, F &&call, const ScEhFilter *chain, uint32_t n) {
    const uint64_t s_rsp = ctx->rsp, s_rbp = ctx->rbp, s_rbx = ctx->rbx, s_r12 = ctx->r12, s_r13 = ctx->r13,
                   s_r14 = ctx->r14, s_r15 = ctx->r15;
    try {
        call();
        return false;
    } catch (const ScGuestExceptionHandle &sc_ex) {
        int32_t sc_sel = 0;
        if (chain && !sc_eh_select(sc_ex, chain, n, ctx->image_base_host, &sc_sel)) throw;
        ctx->rsp = s_rsp;
        ctx->rbp = s_rbp;
        ctx->rbx = s_rbx;
        ctx->r12 = s_r12;
        ctx->r13 = s_r13;
        ctx->r14 = s_r14;
        ctx->r15 = s_r15;
        ctx->rax = sc_ex.control_ptr();
        ctx->rdx = static_cast<uint64_t>(static_cast<int64_t>(sc_sel));
        return true;
    }
}

// Função guest que lança: rdi = payload, rsi = type_info (host), rdx = dtor. Prólogo empurra 6
// callee-saved e os suja antes do throw (o epílogo nunca roda: quem captura restaura).
void guest_thrower(CpuCtx *c) {
    const uint64_t payload = c->rdi, ti = c->rsi, dt = c->rdx;
    for (int i = 0; i < 6; ++i) sc_push64(c, 0xBADC0DE0ull + i);
    set_regs(*c, 0xDEAD000000000000ull);
    c->rdi = 24;
    call_import(c, g.imp_alloc);
    const uint64_t obj = c->rax;
    CHECK_EQ(obj & 15, 0u);
    CHECK_EQ(sc_load64(obj) | sc_load64(obj + 8) | sc_load64(obj + 16), 0u); // zerado
    sc_store32(obj, static_cast<uint32_t>(payload));
    c->rdi = obj;
    c->rsi = ti;
    c->rdx = dt;
    call_import(c, g.imp_throw);
    std::abort(); // ___cxa_throw não retorna
}

void call_thrower(CpuCtx *c, uint32_t payload, uint64_t ti) {
    c->rdi = payload;
    c->rsi = ti;
    c->rdx = g.dtor;
    sc_push64(c, kRet);
    guest_thrower(c);
}

uint64_t begin_catch(CpuCtx *c) {
    const uint64_t rsp0 = c->rsp;
    c->rdi = c->rax;
    call_import(c, g.imp_begin);
    CHECK_EQ(c->rsp, rsp0);
    return c->rax;
}
void end_catch(CpuCtx *c) {
    const uint64_t rsp0 = c->rsp;
    call_import(c, g.imp_end);
    CHECK_EQ(c->rsp, rsp0);
}

const ScEhFilter kChainTyped[] = {{1, 0, kCErrorOff, nullptr}, {2, 0, kExceptionOff, nullptr}};
const ScEhFilter kChainCatchAll[] = {{1, 0, 0, nullptr}};
const ScEhFilter kChainCErrorOnly[] = {{1, 0, kCErrorOff, nullptr}};
const ScEhFilter kChainCErrorCleanup[] = {{1, 0, kCErrorOff, nullptr}, {0, 0, 0, nullptr}};

// ---- seleção (sem runtime) ----------------------------------------------------------------------

void test_select() {
    alignas(16) static uint8_t image[16];
    const uint8_t *base = image;
    const uint64_t b = reinterpret_cast<uintptr_t>(image);
    ScGuestException e{};
    const ScGuestExceptionHandle h{&e};
    int32_t sel = 99;
    e.type_info = b + kCErrorOff;
    CHECK(sc_eh_select(h, kChainTyped, 2, base, &sel) && sel == 1);
    e.type_info = b + kExceptionOff;
    CHECK(sc_eh_select(h, kChainTyped, 2, base, &sel) && sel == 2);
    e.type_info = b + kOtherOff;
    CHECK(!sc_eh_select(h, kChainTyped, 2, base, &sel));
    CHECK(sc_eh_select(h, kChainCatchAll, 1, base, &sel) && sel == 1);
    e.type_info = 0; // throw sem type_info: só catch(...)
    CHECK(!sc_eh_select(h, kChainCErrorOnly, 1, base, &sel));
    CHECK(sc_eh_select(h, kChainCatchAll, 1, base, &sel) && sel == 1);
    // cleanup no meio da cadeia: catch não casa → entra com seletor 0
    e.type_info = b + kExceptionOff;
    CHECK(sc_eh_select(h, kChainCErrorCleanup, 2, base, &sel) && sel == 0);
    e.type_info = b + kCErrorOff;
    CHECK(sc_eh_select(h, kChainCErrorCleanup, 2, base, &sel) && sel == 1);
    // cleanup antes de um catch que casa: o catch vence
    const ScEhFilter cleanup_then_catch[] = {{0, 0, 0, nullptr}, {2, 0, kExceptionOff, nullptr}};
    e.type_info = b + kExceptionOff;
    CHECK(sc_eh_select(h, cleanup_then_catch, 2, base, &sel) && sel == 2);
    e.type_info = b + kOtherOff;
    CHECK(sc_eh_select(h, cleanup_then_catch, 2, base, &sel) && sel == 0);
    // throw(): qualquer exceção viola → seletor negativo
    const ScEhFilter throw_none[] = {{-1, 0, 0, nullptr}};
    CHECK(sc_eh_select(h, throw_none, 1, base, &sel) && sel == -1);
    // throw(cError): cError passa (continua desenrolando), o resto viola
    static const uint64_t spec_cerror[] = {kCErrorOff};
    const ScEhFilter throw_cerror[] = {{-3, 1, 0, spec_cerror}};
    e.type_info = b + kCErrorOff;
    CHECK(!sc_eh_select(h, throw_cerror, 1, base, &sel));
    e.type_info = b + kExceptionOff;
    CHECK(sc_eh_select(h, throw_cerror, 1, base, &sel) && sel == -3);
    CHECK(sc_eh_match_action(e, throw_cerror[0], base));
    CHECK(!sc_eh_match_action(e, {0, 0, 0, nullptr}, base));
}

// ---- exceções pela faixa de imports --------------------------------------------------------------

// throw → catch por tipo exato; rdx = seletor; callee-saved e rsp restaurados; dtor no end_catch.
void scenario_catch_typed(uint64_t ti_off, int64_t want_sel) {
    CpuCtx c;
    init_ctx(c);
    set_regs(c, 0x1100000000000000ull);
    const Regs before = regs_of(c);
    g_events.clear();
    const bool landed = covered_call(&c, [&] { call_thrower(&c, 0x77, g.ti(ti_off)); }, kChainTyped, 2);
    CHECK(landed);
    CHECK_EQ(c.rdx, static_cast<uint64_t>(want_sel));
    CHECK(same(regs_of(c), before));
    const uint64_t ctrl = c.rax;
    CHECK_EQ(sc_cxa_get_exception_ptr(&c, ctrl), ctrl + kScEhHeaderSize);
    const uint64_t obj = begin_catch(&c);
    CHECK_EQ(obj, ctrl + kScEhHeaderSize);
    CHECK_EQ(sc_load32(obj), 0x77u);
    CHECK_EQ(sc_eh_caught_depth(), 1u);
    CHECK_EQ(sc_cxa_current_exception_type(), g.ti(ti_off));
    CHECK_EQ(sc_cxa_get_exception_ptr(&c, ctrl), obj); // não mexe em catch_count
    CHECK_EQ(sc_eh_caught_top()->catch_count, 1u);
    CHECK(g_events.empty());
    end_catch(&c);
    CHECK_EQ(sc_eh_caught_depth(), 0u);
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 0x77}));
}

// inner(catch cError) não casa com outro tipo → continua desenrolando até outer(catch(...)).
void inner_frame(CpuCtx *c, bool *inner_landed) {
    sc_push64(c, 0x1A1A);
    set_regs(*c, 0x2200000000000000ull);
    *inner_landed = covered_call(c, [&] { call_thrower(c, 0x55, g.ti(kOtherOff)); }, kChainCErrorOnly, 1);
}
void scenario_no_match_unwinds() {
    CpuCtx c;
    init_ctx(c);
    set_regs(c, 0x3300000000000000ull);
    const Regs before = regs_of(c);
    g_events.clear();
    bool inner_landed = false;
    const bool landed = covered_call(&c, [&] {
        sc_push64(&c, kRet);
        inner_frame(&c, &inner_landed);
    }, kChainCatchAll, 1);
    CHECK(landed && !inner_landed);
    CHECK_EQ(c.rdx, 1u);
    CHECK(same(regs_of(c), before));
    CHECK_EQ(sc_load32(begin_catch(&c)), 0x55u);
    end_catch(&c);
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 0x55}));
}

// Cleanup intermediário (action 0, rdx 0) + _Unwind_Resume: ordem cleanup → catch → dtor e
// restauração dos registradores em cada frame.
void mid_cleanup_frame(CpuCtx *c, Regs *mid_regs_ok) {
    sc_push64(c, 0x2B2B);
    set_regs(*c, 0x4400000000000000ull);
    const Regs mine = regs_of(*c);
    if (covered_call(c, [&] { call_thrower(c, 0x66, g.ti(kCErrorOff)); }, nullptr, 0)) {
        g_events.push_back(kEvCleanup);
        *mid_regs_ok = regs_of(*c);
        CHECK(same(regs_of(*c), mine));
        CHECK_EQ(c->rdx, 0u);
        c->rdi = c->rax;
        call_import(c, g.imp_resume); // não retorna
        std::abort();
    }
}
void scenario_cleanup_resume() {
    CpuCtx c;
    init_ctx(c);
    set_regs(c, 0x5500000000000000ull);
    const Regs before = regs_of(c);
    g_events.clear();
    Regs mid{};
    const bool landed = covered_call(&c, [&] {
        sc_push64(&c, kRet);
        mid_cleanup_frame(&c, &mid);
    }, kChainTyped, 2);
    CHECK(landed);
    CHECK_EQ(c.rdx, 1u); // cError
    CHECK(same(regs_of(c), before));
    CHECK_EQ(mid.rsp, before.rsp - 16); // retorno do call + push do frame do meio
    g_events.push_back(kEvCatch);
    CHECK_EQ(sc_load32(begin_catch(&c)), 0x66u);
    end_catch(&c);
    CHECK(g_events == std::vector<uint32_t>({kEvCleanup, kEvCatch, kEvDtor + 0x66}));
    // cleanup dentro da cadeia (tfilter 0) quando o catch não casa
    g_events.clear();
    CHECK(covered_call(&c, [&] { call_thrower(&c, 0x67, g.ti(kExceptionOff)); }, kChainCErrorCleanup, 2));
    CHECK_EQ(c.rdx, 0u);
    // o landing pad de cleanup termina em _Unwind_Resume, capturado de novo aqui
    CHECK(covered_call(&c, [&] {
        c.rdi = c.rax;
        call_import(&c, g.imp_resume);
    }, kChainCatchAll, 1));
    begin_catch(&c);
    end_catch(&c);
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 0x67}));
}

// ___cxa_rethrow dentro de catch + catch aninhado (2 exceções ativas ao mesmo tempo).
void mid_rethrow_frame(CpuCtx *c, uint64_t *obj1) {
    sc_push64(c, 0x3C3C);
    set_regs(*c, 0x6600000000000000ull);
    if (!covered_call(c, [&] { call_thrower(c, 1, g.ti(kCErrorOff)); }, kChainCatchAll, 1)) return;
    *obj1 = begin_catch(c);
    CHECK_EQ(sc_eh_caught_depth(), 1u);
    // `throw;` num call site cujo landing pad é cleanup: end_catch e _Unwind_Resume
    if (covered_call(c, [&] { call_import(c, g.imp_rethrow); }, nullptr, 0)) {
        const uint64_t ctrl = c->rax;
        end_catch(c);
        CHECK_EQ(sc_eh_caught_depth(), 0u);
        CHECK(g_events.empty()); // relançada: o end_catch deste frame não destrói
        c->rdi = ctrl;
        call_import(c, g.imp_resume);
    }
    std::abort();
}
void scenario_rethrow_nested() {
    CpuCtx c;
    init_ctx(c);
    set_regs(c, 0x7700000000000000ull);
    const Regs before = regs_of(c);
    g_events.clear();
    uint64_t obj1 = 0;
    CHECK(covered_call(&c, [&] {
        sc_push64(&c, kRet);
        mid_rethrow_frame(&c, &obj1);
    }, kChainCatchAll, 1));
    CHECK(same(regs_of(c), before));
    const uint64_t again = begin_catch(&c);
    CHECK_EQ(again, obj1);
    CHECK_EQ(sc_load32(again), 1u);
    CHECK_EQ(sc_eh_caught_top()->catch_count, 1u);
    CHECK_EQ(sc_eh_caught_top()->rethrown, 0u);
    // segunda exceção dentro do handler da primeira
    CHECK(covered_call(&c, [&] { call_thrower(&c, 2, g.ti(kExceptionOff)); }, kChainTyped, 2));
    CHECK_EQ(c.rdx, 2u);
    const uint64_t obj2 = begin_catch(&c);
    CHECK(obj2 != obj1);
    CHECK_EQ(sc_eh_caught_depth(), 2u);
    CHECK_EQ(sc_cxa_current_exception_type(), g.ti(kExceptionOff));
    end_catch(&c);
    CHECK_EQ(sc_eh_caught_depth(), 1u);
    CHECK_EQ(sc_cxa_current_exception_type(), g.ti(kCErrorOff));
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 2}));
    end_catch(&c);
    CHECK_EQ(sc_eh_caught_depth(), 0u);
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 2, kEvDtor + 1}));
}

// Especificação de exceção violada → landing pad com seletor negativo → ___cxa_call_unexpected
// → std::terminate (processo filho morre com SIGABRT).
void scenario_unexpected_terminates() {
    CpuCtx c;
    init_ctx(c);
    const ScEhFilter throw_none[] = {{-1, 0, 0, nullptr}};
    CHECK(covered_call(&c, [&] { call_thrower(&c, 9, g.ti(kCErrorOff)); }, throw_none, 1));
    CHECK_EQ(c.rdx, ~uint64_t(0)); // -1 estendido
    std::fflush(nullptr);
    const pid_t pid = fork();
    if (pid == 0) {
        // stderr do filho para /dev/null: o diagnóstico esperado não polui o log
        if (std::freopen("/dev/null", "w", stderr) == nullptr) _exit(3);
        c.rdi = c.rax;
        call_import(&c, g.imp_unexpected);
        _exit(4); // não deveria voltar
    }
    int status = 0;
    CHECK(pid > 0 && waitpid(pid, &status, 0) == pid);
    CHECK(WIFSIGNALED(status) && WTERMSIG(status) == SIGABRT);
    // limpa a exceção do pai
    begin_catch(&c);
    end_catch(&c);
}

// Alocador guest (__Znwm/__ZdlPv via dispatch): bloco alinhado, objeto zerado, liberado no fim.
void scenario_guest_allocator() {
    CpuCtx c;
    init_ctx(c);
    sc_eh_set_guest_allocator(g.op_new, g.op_delete);
    g_new_calls = g_delete_calls = 0;
    g_events.clear();
    // allocate + free sem throw
    c.rdi = 40;
    call_import(&c, g.imp_alloc);
    const uint64_t obj = c.rax;
    CHECK_EQ(g_new_calls, 1u);
    CHECK_EQ(obj & 15, 0u);
    CHECK(obj >= g_last_new + kScEhHeaderSize);
    bool zero = true;
    for (uint64_t i = 0; i < 40; ++i) zero = zero && sc_load8(obj + i) == 0;
    CHECK(zero);
    c.rdi = obj;
    call_import(&c, g.imp_free);
    CHECK_EQ(g_delete_calls, 1u);
    CHECK_EQ(g_last_delete, g_last_new);
    // throw/catch completo pelo alocador guest
    CHECK(covered_call(&c, [&] { call_thrower(&c, 0x31, g.ti(kCErrorOff)); }, kChainTyped, 2));
    CHECK_EQ(g_new_calls, 2u);
    begin_catch(&c);
    end_catch(&c);
    CHECK_EQ(g_delete_calls, 2u);
    CHECK(g_events == std::vector<uint32_t>({kEvDtor + 0x31}));
    sc_eh_set_guest_allocator(0, 0);
}

// ---- setjmp / longjmp ----------------------------------------------------------------------------

struct SjState {
    uint64_t buf;
    int32_t val;
    bool via_pointer;
    int returns;
    uint64_t rax_second;
    Regs regs_first, regs_second;
    uint32_t mxcsr_second;
    uint16_t cw_second;
};
SjState g_sj;

// Frames levantados entre o setjmp e o longjmp: empurram retorno, sujam callee-saved, MXCSR (FTZ)
// e control word x87.
void deep_frame(CpuCtx *c, int depth) {
    sc_push64(c, kRet + static_cast<uint64_t>(depth));
    sc_push64(c, c->rbp);
    set_regs(*c, 0xF000000000000000ull | (static_cast<uint64_t>(depth) << 32));
    c->mxcsr = 0x9F80;
    c->x87_cw = 0x027F;
    if (depth > 0) {
        deep_frame(c, depth - 1);
        return;
    }
    if (g_sj.via_pointer) {
        // _longjmp guardado como ponteiro (ex.: png_struct.longjmp_fn) → faixa de imports
        c->rdi = g_sj.buf;
        c->rsi = static_cast<uint32_t>(g_sj.val);
        call_import(c, g.imp_longjmp);
    } else {
        sc_longjmp_exec(c, g_sj.buf, g_sj.val);
    }
    std::abort();
}

// Mesmo formato que o lifter emite para `call _setjmp` (sc-recomp lift/emit.rs).
void frame_with_setjmp(CpuCtx *ctx) {
    {
        ScJmpEntry *const sc_je = sc_setjmp_prepare(ctx, ctx->rdi);
        if (setjmp(sc_je->host_buf) == 0) {
            ctx->rax = 0;
        } else {
            sc_setjmp_landed(ctx, sc_je);
        }
    }
    ++g_sj.returns;
    if (ctx->rax == 0) {
        g_sj.regs_first = regs_of(*ctx);
        sc_push64(ctx, kRet);
        deep_frame(ctx, 4);
        std::abort();
    }
    g_sj.rax_second = ctx->rax;
    g_sj.regs_second = regs_of(*ctx);
    g_sj.mxcsr_second = ctx->mxcsr;
    g_sj.cw_second = ctx->x87_cw;
}

void run_setjmp_case(uint64_t buf, int32_t val, bool via_pointer, uint64_t want_rax) {
    CpuCtx c;
    init_ctx(c);
    set_regs(c, 0x8800000000000000ull);
    c.rdi = buf;
    g_sj = SjState{};
    g_sj.buf = buf;
    g_sj.val = val;
    g_sj.via_pointer = via_pointer;
    const Regs before = regs_of(c);
    frame_with_setjmp(&c);
    CHECK_EQ(g_sj.returns, 2);
    CHECK(same(g_sj.regs_first, before)); // o setjmp não mexe em rsp (nada empurrado)
    CHECK(same(g_sj.regs_second, before));
    CHECK_EQ(g_sj.rax_second, want_rax);
    CHECK_EQ(c.rax, want_rax);
    CHECK_EQ(g_sj.mxcsr_second, uint32_t(SC_MXCSR_DEFAULT));
    CHECK_EQ(g_sj.cw_second, uint16_t(SC_X87CW_DEFAULT));
    CHECK(c.jmp_bufs != nullptr);
}

void test_setjmp() {
    alignas(16) static uint8_t jmpbufs[3][148]; // jmp_buf guest de 148 B, intocado
    std::memset(jmpbufs, 0x3C, sizeof jmpbufs);
    const uint64_t b0 = reinterpret_cast<uintptr_t>(jmpbufs[0]);
    const uint64_t b1 = reinterpret_cast<uintptr_t>(jmpbufs[1]);
    run_setjmp_case(b0, 42, false, 42);
    run_setjmp_case(b0, 0, false, 1); // longjmp(buf, 0) → 1
    run_setjmp_case(b1, -5, false, 0xFFFFFFFBull); // int em eax, 32 bits altos zerados
    CHECK_EQ(sc_jmpbuf_table_size(), 2u); // mesmo jmp_buf reaproveita a entrada
    if (g.imp_longjmp) {
        run_setjmp_case(b1, 7, true, 7); // _longjmp via ponteiro na faixa de imports
        run_setjmp_case(b0, 0, true, 1);
    }
    bool untouched = true;
    for (const auto &jb : jmpbufs)
        for (uint8_t x : jb) untouched = untouched && x == 0x3C;
    CHECK(untouched);
    CHECK_EQ(sc_jmpbuf_table_size(), 2u);
    CpuCtx c;
    init_ctx(c);
    c.jmp_bufs = nullptr;
    sc_setjmp_prepare(&c, b0);
    CHECK(c.jmp_bufs != nullptr);
    sc_jmpbuf_table_release(&c);
    CHECK(c.jmp_bufs == nullptr && sc_jmpbuf_table_size() == 0u);
}

bool setup_runtime() {
    ScLoadOptions o;
    o.binary_path = g_binary;
    o.fixups_path = g_fixups;
    std::string err;
    g.l = ScLoader::load(o, &err);
    if (!g.l) {
        std::fprintf(stderr, "load: %s\n", err.c_str());
        return false;
    }
    const ScfxHeader &h = g.l->header();
    g.text.assign((h.text_size + 15) / 16, nullptr);
    for (uint32_t i = 0; i < g.l->stats().unaligned_funcs; ++i) g.un.push_back({g.l->unaligned_offsets()[i], &unaligned_dummy});
    ScDispatchTables dt;
    dt.text_table = g.text.data();
    dt.text_table_len = g.text.size();
    dt.unaligned = g.un.data();
    dt.unaligned_count = static_cast<uint32_t>(g.un.size());
    g.rt = ScRuntime::create(g.l.get(), dt, &err);
    if (!g.rt) {
        std::fprintf(stderr, "runtime: %s\n", err.c_str());
        return false;
    }
    if (!sc_register_eh_setjmp_shims(*g.rt, &err)) {
        std::fprintf(stderr, "shims: %s\n", err.c_str());
        return false;
    }
    g.rt->install();
    g.st = ScVirtualStack::create(ScVirtualStack::kDefaultSize, 0, &err);
    if (!g.st) return false;
    g.imp_alloc = import_addr("___cxa_allocate_exception");
    g.imp_free = import_addr("___cxa_free_exception");
    g.imp_throw = import_addr("___cxa_throw");
    g.imp_begin = import_addr("___cxa_begin_catch");
    g.imp_end = import_addr("___cxa_end_catch");
    g.imp_resume = import_addr("__Unwind_Resume");
    g.imp_unexpected = import_addr("___cxa_call_unexpected");
    g.imp_longjmp = import_addr("_longjmp");
    // ___cxa_rethrow não é import do SimCitysub: shim num slot de dlsym (mesma função).
    g.imp_rethrow = import_addr("___cxa_rethrow");
    if (!g.imp_rethrow) g.imp_rethrow = guest_slot("___cxa_rethrow", &sc_shim_cxa_rethrow);
    g.dtor = guest_slot("test_guest_dtor", &guest_dtor);
    g.op_new = guest_slot("test_guest_new", &guest_new);
    g.op_delete = guest_slot("test_guest_delete", &guest_delete);
    CHECK(g.imp_alloc && g.imp_free && g.imp_throw && g.imp_begin && g.imp_end && g.imp_resume && g.imp_unexpected &&
          g.imp_longjmp);
    // os shims ficaram registrados nos slots dos imports
    CHECK(g.rt->import_shim(static_cast<uint32_t>(g.rt->import_slot_of(g.imp_throw))) == &sc_shim_cxa_throw);
    CHECK(g.rt->import_shim(static_cast<uint32_t>(g.rt->import_slot_of(g.imp_longjmp))) == &sc_shim_longjmp);
    return true;
}

} // namespace

int main(int argc, char **argv) {
    if (argc > 1) g_binary = argv[1];
    if (argc > 2) g_fixups = argv[2];
#if defined(__x86_64__)
    const char *arch = "x86_64";
#else
    const char *arch = "arm64";
#endif
#if defined(__has_feature)
#if __has_feature(undefined_behavior_sanitizer)
    const char *san = " +UBSan";
#else
    const char *san = "";
#endif
#else
    const char *san = "";
#endif
    std::printf("test_eh_setjmp (%s%s)\n", arch, san);
    test_select();
    if (!setup_runtime()) {
        std::printf("FALHOU: runtime não carregou\n");
        return 1;
    }
    scenario_catch_typed(kCErrorOff, 1);
    scenario_catch_typed(kExceptionOff, 2);
    scenario_no_match_unwinds();
    scenario_cleanup_resume();
    scenario_rethrow_nested();
    scenario_unexpected_terminates();
    scenario_guest_allocator();
    CHECK_EQ(sc_eh_caught_depth(), 0u);
    test_setjmp();
    std::printf("%d verificações, %d falhas\n", g_checks, g_fail);
    return g_fail != 0;
}
