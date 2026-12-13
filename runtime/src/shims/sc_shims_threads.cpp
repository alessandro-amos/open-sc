// sc_shims_threads.cpp — OSAtomic* (D5), pthread_* (D6/D2), sched_*.
//
// OSAtomic*: SEMPRE __atomic_* __ATOMIC_SEQ_CST, nunca a libkern do host (no arm64 a variante sem
// Barrier é relaxed; no x86_64 é lock xadd/cmpxchg, barreira total). Add* devolvem o valor NOVO;
// CompareAndSwap* devolvem bool (1/0). Ponteiro sem alinhamento natural (nunca __atomic sobre
// ele, D5) → caminho com trava global + memcpy, atômico em relação aos outros desalinhados.
//
// pthread_create: a thread host nasce com pelo menos 8 MB de pilha nativa (os frames gerados são
// maiores que os originais) e o guest roda numa ScVirtualStack de 8 MB (ou na pilha que o guest
// deu via pthread_attr_setstack), num CpuCtx novo com MXCSR 0x1F80 e CW x87 0x037F (o XNU não
// herda o estado de FP do pai, D2). O valor de retorno da thread é o rax da start_routine (ou o
// argumento de pthread_exit). Destrutores de pthread_key_create guest rodam na própria thread, no
// CpuCtx dela, depois da start_routine (até 4 rodadas, como PTHREAD_DESTRUCTOR_ITERATIONS).
// Atributos de pilha (stacksize/stack) ficam numa tabela lateral com a validação do guest
// (página de 4 KB, mínimo 16 KB); o resto do pthread_attr_t é o objeto host na memória guest.
//
// Objetos pthread_mutex_t/cond_t/attr_t/once_t… vivem na memória guest e são operados direto pela
// libpthread do host: no Darwin 64 bits o layout e os inicializadores estáticos são idênticos em
// arm64 e x86_64 (static_assert abaixo). Um host não-Darwin precisaria de tradução desses objetos.
#include <pthread.h>
#include <sched.h>
#include <sys/time.h>

#if defined(__APPLE__)
#include <mach/mach.h>
#endif

#include <atomic>
#include <cinttypes>
#include <map>
#include <memory>
#include <mutex>

#include "sc_eh.h"
#include "sc_setjmp.h"
#include "sc_shims_common.h"

#if !defined(__APPLE__)
#error "sc_shims_threads.cpp opera objetos pthread guest (layout Darwin) direto na libpthread do host: exige host Darwin"
#endif

static_assert(sizeof(pthread_mutex_t) == 64 && sizeof(pthread_cond_t) == 48 && sizeof(pthread_attr_t) == 64, "pthread Darwin");
static_assert(sizeof(pthread_mutexattr_t) == 16 && sizeof(pthread_condattr_t) == 16 && sizeof(pthread_once_t) == 16, "pthread Darwin");
static_assert(sizeof(pthread_rwlock_t) == 200 && sizeof(pthread_rwlockattr_t) == 24, "pthread Darwin");
static_assert(sizeof(pthread_key_t) == 8 && sizeof(pthread_t) == 8 && sizeof(struct sched_param) == 8, "pthread Darwin");
static_assert(_PTHREAD_MUTEX_SIG_init == 0x32AAABA7 && _PTHREAD_COND_SIG_init == 0x3CB0B1BB && _PTHREAD_ONCE_SIG_init == 0x30B1BCBA,
              "inicializadores estáticos Darwin");

namespace sc_shim {
namespace {

/* ---- OSAtomic (D5) ----------------------------------------------------------------------------- */

std::mutex g_unaligned_atomic_mu;

template <class T>
bool aligned(uint64_t p) {
    return (p & (sizeof(T) - 1)) == 0;
}

template <class T>
T atomic_add(uint64_t p, T amount) {
    if (aligned<T>(p)) return __atomic_add_fetch(ptr<T>(p), amount, __ATOMIC_SEQ_CST);
    std::lock_guard<std::mutex> g(g_unaligned_atomic_mu);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    using U = std::make_unsigned_t<T>;
    const T v = static_cast<T>(static_cast<U>(load<T>(p)) + static_cast<U>(amount));
    store<T>(p, v);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    return v;
}

template <class T>
T atomic_bitop(uint64_t p, T mask, int op, bool orig) {
    if (aligned<T>(p)) {
        switch (op) {
        case 0: return orig ? __atomic_fetch_or(ptr<T>(p), mask, __ATOMIC_SEQ_CST) : __atomic_or_fetch(ptr<T>(p), mask, __ATOMIC_SEQ_CST);
        case 1: return orig ? __atomic_fetch_and(ptr<T>(p), mask, __ATOMIC_SEQ_CST) : __atomic_and_fetch(ptr<T>(p), mask, __ATOMIC_SEQ_CST);
        default: return orig ? __atomic_fetch_xor(ptr<T>(p), mask, __ATOMIC_SEQ_CST) : __atomic_xor_fetch(ptr<T>(p), mask, __ATOMIC_SEQ_CST);
        }
    }
    std::lock_guard<std::mutex> g(g_unaligned_atomic_mu);
    const T old = load<T>(p);
    const T nv = op == 0 ? T(old | mask) : op == 1 ? T(old & mask) : T(old ^ mask);
    store<T>(p, nv);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    return orig ? old : nv;
}

template <class T>
bool atomic_cas(uint64_t p, T expected, T desired) {
    if (aligned<T>(p))
        return __atomic_compare_exchange_n(ptr<T>(p), &expected, desired, false, __ATOMIC_SEQ_CST, __ATOMIC_SEQ_CST);
    std::lock_guard<std::mutex> g(g_unaligned_atomic_mu);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    if (load<T>(p) != expected) return false;
    store<T>(p, desired);
    std::atomic_thread_fence(std::memory_order_seq_cst);
    return true;
}

/* int32_t OSAtomicAdd32(int32_t amount, volatile int32_t *value) → novo valor. */
void s_add32(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int32_t>(a1(ctx), i32(a0(ctx))));
    ret(ctx);
}
/* int64_t OSAtomicAdd64(int64_t amount, volatile int64_t *value) → novo valor. */
void s_add64(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int64_t>(a1(ctx), static_cast<int64_t>(a0(ctx))));
    ret(ctx);
}
void s_inc32(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int32_t>(a0(ctx), 1));
    ret(ctx);
}
void s_dec32(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int32_t>(a0(ctx), -1));
    ret(ctx);
}
void s_inc64(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int64_t>(a0(ctx), 1));
    ret(ctx);
}
void s_dec64(CpuCtx *ctx) {
    set_ret(ctx, atomic_add<int64_t>(a0(ctx), -1));
    ret(ctx);
}
/* bool OSAtomicCompareAndSwap32(int32_t old, int32_t new, volatile int32_t *value) */
void s_cas32(CpuCtx *ctx) {
    set_ret(ctx, atomic_cas<int32_t>(a2(ctx), i32(a0(ctx)), i32(a1(ctx))));
    ret(ctx);
}
/* bool OSAtomicCompareAndSwap64 / Long / Ptr (64 bits no LP64) */
void s_cas64(CpuCtx *ctx) {
    set_ret(ctx, atomic_cas<int64_t>(a2(ctx), static_cast<int64_t>(a0(ctx)), static_cast<int64_t>(a1(ctx))));
    ret(ctx);
}
/* int32_t OSAtomicOr32(uint32_t mask, volatile uint32_t *value) e afins. */
template <int Op, bool Orig>
void s_bit32(CpuCtx *ctx) {
    set_ret(ctx, static_cast<int32_t>(atomic_bitop<uint32_t>(a1(ctx), u32(a0(ctx)), Op, Orig)));
    ret(ctx);
}
void s_memory_barrier(CpuCtx *ctx) {
    std::atomic_thread_fence(std::memory_order_seq_cst);
    ret(ctx);
}

/* ---- registro de pilhas guest por thread ------------------------------------------------------- */

struct StackInfo {
    uint64_t top = 0, size = 0;
};
std::mutex g_stack_mu;
std::map<uint64_t, StackInfo> g_stacks; // pthread_t → pilha guest

uint64_t self_id() { return addr(::pthread_self()); }

/* Atributos de pilha do guest (tabela lateral por endereço do pthread_attr_t guest). */
struct AttrStack {
    uint64_t stackaddr = 0; // menor endereço (pthread_attr_setstack)
    uint64_t stacksize = 0;
    bool has_stack = false;
};
std::mutex g_attr_mu;
std::map<uint64_t, AttrStack> g_attr_stack;
constexpr uint64_t kGuestPthreadStackMin = 16384;
constexpr uint64_t kGuestDefaultStack = 512 * 1024; // pilha padrão de thread secundária no Darwin
constexpr uint64_t kHostMinStack = 8ull << 20;

/* ---- chaves (destrutores guest) ---------------------------------------------------------------- */

std::mutex g_key_mu;
std::map<pthread_key_t, uint64_t> g_key_dtor;

void run_key_destructors(CpuCtx *ctx) {
    for (int round = 0; round < PTHREAD_DESTRUCTOR_ITERATIONS; ++round) {
        std::map<pthread_key_t, uint64_t> keys;
        {
            std::lock_guard<std::mutex> g(g_key_mu);
            keys = g_key_dtor;
        }
        bool called = false;
        for (const auto &[k, dtor] : keys) {
            void *v = ::pthread_getspecific(k);
            if (!v) continue;
            ::pthread_setspecific(k, nullptr);
            ctx->rdi = addr(v);
            sc_call_guest(ctx, dtor);
            called = true;
        }
        if (!called) return;
    }
}

/* ---- pthread_create ---------------------------------------------------------------------------- */

struct ThreadExit {
    uint64_t value;
};
thread_local bool t_guest_thread = false;

struct StartInfo {
    uint64_t start = 0, arg = 0;
    uint8_t *image_base = nullptr;
    std::unique_ptr<ScVirtualStack> stack; // nulo se a pilha é do guest (pthread_attr_setstack)
    uint64_t stack_top = 0, stack_size = 0;
};

void *thread_tramp(void *p) {
    std::unique_ptr<StartInfo> si(static_cast<StartInfo *>(p));
    CpuCtx ctx{};
    ctx.image_base_host = si->image_base;
    ctx.mxcsr = SC_MXCSR_DEFAULT; // D2: não herda o MXCSR do pai
    ctx.x87_cw = SC_X87CW_DEFAULT;
    ctx.rsp = si->stack_top;
    ctx.rdi = si->arg;
    {
        std::lock_guard<std::mutex> g(g_stack_mu);
        g_stacks[self_id()] = {si->stack_top, si->stack_size};
    }
    ThreadBinding &tb = thread_binding();
    tb = {&ctx, si->stack_top, si->stack_size};
    t_guest_thread = true;
    uint64_t result = 0;
    try {
        sc_call_guest(&ctx, si->start);
        result = ctx.rax;
    } catch (const ThreadExit &e) {
        result = e.value;
    } catch (const ScGuestExceptionHandle &e) {
        fatal(&ctx, "exceção guest não capturada na thread (obj 0x%" PRIx64 ") → std::terminate", e.ex ? e.ex->obj : 0);
    }
    ctx.rsp = si->stack_top;
    run_key_destructors(&ctx);
    t_guest_thread = false;
    tb = {};
    sc_jmpbuf_table_release(&ctx);
    {
        std::lock_guard<std::mutex> g(g_stack_mu);
        g_stacks.erase(self_id());
    }
    return ptr<void>(result);
}

/* Pilhas guest determinísticas (D9): faixa após a arena, uma janela de 32 MB por thread criada. */
std::atomic<uint64_t> g_det_stack_index{0};
constexpr uint64_t kDetStackWindow = 32ull << 20;

uint64_t det_stack_hint(uint64_t size) {
    const ScShimConfig &c = globals().cfg;
    if (!c.deterministic || !c.arena_hint || size + ScVirtualStack::kGuardSize > kDetStackWindow) return 0;
    const uint64_t region = c.arena_hint + c.arena_size + (64ull << 20);
    return region + g_det_stack_index.fetch_add(1) * kDetStackWindow;
}

uint64_t round_up(uint64_t v, uint64_t a) { return (v + a - 1) & ~(a - 1); }

/* int pthread_create(pthread_t *thread, const pthread_attr_t *attr, void *(*start)(void *), void *arg) */
void s_pthread_create(CpuCtx *ctx) {
    const uint64_t out = a0(ctx), attr = a1(ctx), start = a2(ctx), arg = a3(ctx);
    auto si = std::make_unique<StartInfo>();
    si->start = start;
    si->arg = arg;
    si->image_base = ctx->image_base_host;

    int detach = PTHREAD_CREATE_JOINABLE;
    AttrStack as;
    if (attr) {
        ::pthread_attr_getdetachstate(ptr<pthread_attr_t>(attr), &detach);
        std::lock_guard<std::mutex> g(g_attr_mu);
        auto it = g_attr_stack.find(attr);
        if (it != g_attr_stack.end()) as = it->second;
    }
    if (as.has_stack) {
        si->stack_top = (as.stackaddr + as.stacksize) & ~uint64_t(15);
        si->stack_size = as.stacksize;
    } else {
        const uint64_t want = round_up(as.stacksize > ScVirtualStack::kDefaultSize ? as.stacksize : ScVirtualStack::kDefaultSize, 0x4000);
        const uint64_t hint = det_stack_hint(want);
        std::string err;
        si->stack = ScVirtualStack::create(want, hint, &err);
        if (!si->stack) {
            if (hint) fatal(ctx, "pthread_create: pilha guest determinística: %s", err.c_str());
            set_ret(ctx, EAGAIN);
            ret(ctx);
            return;
        }
        si->stack_top = si->stack->top();
        si->stack_size = si->stack->size();
    }

    pthread_attr_t ha;
    ::pthread_attr_init(&ha);
    ::pthread_attr_setdetachstate(&ha, detach);
    const uint64_t guest_req = as.stacksize ? as.stacksize : kGuestDefaultStack;
    ::pthread_attr_setstacksize(&ha, round_up(guest_req > kHostMinStack ? guest_req : kHostMinStack, 0x4000));
    pthread_t tid;
    StartInfo *raw = si.release();
    const int rc = ::pthread_create(&tid, &ha, thread_tramp, raw);
    ::pthread_attr_destroy(&ha);
    if (rc != 0) {
        delete raw;
        set_ret(ctx, rc);
        ret(ctx);
        return;
    }
    if (out) store<uint64_t>(out, addr(tid));
    set_ret(ctx, 0);
    ret(ctx);
}

/* void pthread_exit(void *value): noreturn. */
void s_pthread_exit(CpuCtx *ctx) {
    if (t_guest_thread) throw ThreadExit{a0(ctx)};
    ::pthread_exit(ptr<void>(a0(ctx)));
}

/* int pthread_join(pthread_t, void **value) */
void s_pthread_join(CpuCtx *ctx) {
    void *v = nullptr;
    const int r = ::pthread_join(ptr<struct _opaque_pthread_t>(a0(ctx)), &v);
    if (r == 0 && a1(ctx)) store<uint64_t>(a1(ctx), addr(v));
    set_ret(ctx, r);
    ret(ctx);
}

/* void *pthread_get_stackaddr_np(pthread_t): topo da pilha guest. */
void s_get_stackaddr_np(CpuCtx *ctx) {
    const uint64_t t = a0(ctx);
    {
        std::lock_guard<std::mutex> g(g_stack_mu);
        auto it = g_stacks.find(t);
        if (it != g_stacks.end()) {
            ctx->rax = it->second.top;
            ret(ctx);
            return;
        }
    }
    if (t == self_id() && thread_binding().stack_top) {
        ctx->rax = thread_binding().stack_top;
    } else {
        ctx->rax = addr(::pthread_get_stackaddr_np(ptr<struct _opaque_pthread_t>(t)));
    }
    ret(ctx);
}
void s_get_stacksize_np(CpuCtx *ctx) {
    const uint64_t t = a0(ctx);
    {
        std::lock_guard<std::mutex> g(g_stack_mu);
        auto it = g_stacks.find(t);
        if (it != g_stacks.end()) {
            ctx->rax = it->second.size;
            ret(ctx);
            return;
        }
    }
    if (t == self_id() && thread_binding().stack_size) {
        ctx->rax = thread_binding().stack_size;
    } else {
        ctx->rax = ::pthread_get_stacksize_np(ptr<struct _opaque_pthread_t>(t));
    }
    ret(ctx);
}

/* ---- atributos --------------------------------------------------------------------------------- */

void s_attr_init(CpuCtx *ctx) {
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        g_attr_stack.erase(a0(ctx));
    }
    set_ret(ctx, ::pthread_attr_init(ptr<pthread_attr_t>(a0(ctx))));
    ret(ctx);
}
void s_attr_destroy(CpuCtx *ctx) {
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        g_attr_stack.erase(a0(ctx));
    }
    set_ret(ctx, ::pthread_attr_destroy(ptr<pthread_attr_t>(a0(ctx))));
    ret(ctx);
}
/* int pthread_attr_setstacksize(attr, size): validação do guest (página 4 KB, mínimo 16 KB). */
void s_attr_setstacksize(CpuCtx *ctx) {
    const uint64_t size = a1(ctx);
    if (size < kGuestPthreadStackMin || size % kGuestPageSize) {
        set_ret(ctx, EINVAL);
        ret(ctx);
        return;
    }
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        g_attr_stack[a0(ctx)].stacksize = size;
    }
    set_ret(ctx, 0);
    ret(ctx);
}
void s_attr_getstacksize(CpuCtx *ctx) {
    uint64_t size = kGuestDefaultStack;
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        auto it = g_attr_stack.find(a0(ctx));
        if (it != g_attr_stack.end() && it->second.stacksize) size = it->second.stacksize;
    }
    store<uint64_t>(a1(ctx), size);
    set_ret(ctx, 0);
    ret(ctx);
}
/* int pthread_attr_setstack(attr, void *stackaddr, size_t size): pilha guest da nova thread. */
void s_attr_setstack(CpuCtx *ctx) {
    const uint64_t a = a1(ctx), size = a2(ctx);
    if ((a % kGuestPageSize) || size < kGuestPthreadStackMin || size % kGuestPageSize) {
        set_ret(ctx, EINVAL);
        ret(ctx);
        return;
    }
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        AttrStack &s = g_attr_stack[a0(ctx)];
        s.stackaddr = a;
        s.stacksize = size;
        s.has_stack = true;
    }
    set_ret(ctx, 0);
    ret(ctx);
}
void s_attr_getstack(CpuCtx *ctx) {
    AttrStack s;
    {
        std::lock_guard<std::mutex> g(g_attr_mu);
        auto it = g_attr_stack.find(a0(ctx));
        if (it != g_attr_stack.end()) s = it->second;
    }
    store<uint64_t>(a1(ctx), s.has_stack ? s.stackaddr : 0);
    store<uint64_t>(a2(ctx), s.stacksize ? s.stacksize : kGuestDefaultStack);
    set_ret(ctx, 0);
    ret(ctx);
}

/* ---- chaves ------------------------------------------------------------------------------------ */

/* int pthread_key_create(pthread_key_t *key, void (*destructor)(void *)) */
void s_key_create(CpuCtx *ctx) {
    pthread_key_t k;
    const int r = ::pthread_key_create(&k, nullptr);
    if (r == 0) {
        if (a1(ctx)) {
            std::lock_guard<std::mutex> g(g_key_mu);
            g_key_dtor[k] = a1(ctx);
        }
        store<uint64_t>(a0(ctx), k);
    }
    set_ret(ctx, r);
    ret(ctx);
}
void s_key_delete(CpuCtx *ctx) {
    const pthread_key_t k = a0(ctx);
    {
        std::lock_guard<std::mutex> g(g_key_mu);
        g_key_dtor.erase(k);
    }
    set_ret(ctx, ::pthread_key_delete(k));
    ret(ctx);
}

/* ---- cond_timedwait: no modo determinístico o prazo absoluto está no relógio virtual ------------ */

void s_cond_timedwait(CpuCtx *ctx) {
    struct timespec ts;
    ts.tv_sec = load<int64_t>(a2(ctx));
    ts.tv_nsec = load<int64_t>(a2(ctx) + 8);
    if (det()) {
        const int64_t abs_ns = int64_t(ts.tv_sec) * 1000000000ll + ts.tv_nsec;
        int64_t rel = abs_ns - static_cast<int64_t>(det_clock_peek_wall_ns());
        if (rel < 0) rel = 0;
        struct timeval now;
        ::gettimeofday(&now, nullptr);
        const int64_t host_abs = int64_t(now.tv_sec) * 1000000000ll + int64_t(now.tv_usec) * 1000 + rel;
        ts.tv_sec = host_abs / 1000000000ll;
        ts.tv_nsec = host_abs % 1000000000ll;
    }
    set_ret(ctx, ::pthread_cond_timedwait(ptr<pthread_cond_t>(a0(ctx)), ptr<pthread_mutex_t>(a1(ctx)), &ts));
    ret(ctx);
}

/* ---- pthread_once ------------------------------------------------------------------------------ */

struct OnceTls {
    CpuCtx *ctx = nullptr;
    uint64_t fn = 0;
};
thread_local OnceTls t_once;
void once_tramp() { call_guest_sync(t_once.ctx, t_once.fn); }
void s_pthread_once(CpuCtx *ctx) {
    const OnceTls saved = t_once;
    t_once = {ctx, a1(ctx)};
    const uint64_t rsp = ctx->rsp;
    const int r = ::pthread_once(ptr<pthread_once_t>(a0(ctx)), once_tramp);
    ctx->rsp = rsp;
    t_once = saved;
    set_ret(ctx, r);
    ret(ctx);
}

/* ---- delegação direta (objetos na memória guest, layout Darwin) -------------------------------- */

using PT = struct _opaque_pthread_t *;
int h_mutex_init(pthread_mutex_t *m, const pthread_mutexattr_t *a) { return ::pthread_mutex_init(m, a); }
int h_mutex_destroy(pthread_mutex_t *m) { return ::pthread_mutex_destroy(m); }
int h_mutex_lock(pthread_mutex_t *m) { return ::pthread_mutex_lock(m); }
int h_mutex_trylock(pthread_mutex_t *m) { return ::pthread_mutex_trylock(m); }
int h_mutex_unlock(pthread_mutex_t *m) { return ::pthread_mutex_unlock(m); }
int h_mutexattr_init(pthread_mutexattr_t *a) { return ::pthread_mutexattr_init(a); }
int h_mutexattr_destroy(pthread_mutexattr_t *a) { return ::pthread_mutexattr_destroy(a); }
int h_mutexattr_settype(pthread_mutexattr_t *a, int t) { return ::pthread_mutexattr_settype(a, t); }
int h_mutexattr_gettype(const pthread_mutexattr_t *a, int *t) { return ::pthread_mutexattr_gettype(a, t); }
int h_mutexattr_setpshared(pthread_mutexattr_t *a, int s) { return ::pthread_mutexattr_setpshared(a, s); }
int h_cond_init(pthread_cond_t *c, const pthread_condattr_t *a) { return ::pthread_cond_init(c, a); }
int h_cond_destroy(pthread_cond_t *c) { return ::pthread_cond_destroy(c); }
int h_cond_signal(pthread_cond_t *c) { return ::pthread_cond_signal(c); }
int h_cond_broadcast(pthread_cond_t *c) { return ::pthread_cond_broadcast(c); }
int h_cond_wait(pthread_cond_t *c, pthread_mutex_t *m) { return ::pthread_cond_wait(c, m); }
int h_condattr_init(pthread_condattr_t *a) { return ::pthread_condattr_init(a); }
int h_condattr_destroy(pthread_condattr_t *a) { return ::pthread_condattr_destroy(a); }
int h_condattr_setpshared(pthread_condattr_t *a, int s) { return ::pthread_condattr_setpshared(a, s); }
int h_rwlock_init(pthread_rwlock_t *l, const pthread_rwlockattr_t *a) { return ::pthread_rwlock_init(l, a); }
int h_rwlock_destroy(pthread_rwlock_t *l) { return ::pthread_rwlock_destroy(l); }
int h_rwlock_rdlock(pthread_rwlock_t *l) { return ::pthread_rwlock_rdlock(l); }
int h_rwlock_wrlock(pthread_rwlock_t *l) { return ::pthread_rwlock_wrlock(l); }
int h_rwlock_tryrdlock(pthread_rwlock_t *l) { return ::pthread_rwlock_tryrdlock(l); }
int h_rwlock_trywrlock(pthread_rwlock_t *l) { return ::pthread_rwlock_trywrlock(l); }
int h_rwlock_unlock(pthread_rwlock_t *l) { return ::pthread_rwlock_unlock(l); }
int h_attr_setdetachstate(pthread_attr_t *a, int s) { return ::pthread_attr_setdetachstate(a, s); }
int h_attr_getdetachstate(const pthread_attr_t *a, int *s) { return ::pthread_attr_getdetachstate(a, s); }
int h_attr_setschedparam(pthread_attr_t *a, const struct sched_param *p) { return ::pthread_attr_setschedparam(a, p); }
int h_attr_getschedparam(const pthread_attr_t *a, struct sched_param *p) { return ::pthread_attr_getschedparam(a, p); }
int h_attr_setschedpolicy(pthread_attr_t *a, int p) { return ::pthread_attr_setschedpolicy(a, p); }
int h_attr_getschedpolicy(const pthread_attr_t *a, int *p) { return ::pthread_attr_getschedpolicy(a, p); }
int h_attr_setinheritsched(pthread_attr_t *a, int i) { return ::pthread_attr_setinheritsched(a, i); }
int h_attr_getinheritsched(const pthread_attr_t *a, int *i) { return ::pthread_attr_getinheritsched(a, i); }
int h_attr_setscope(pthread_attr_t *a, int s) { return ::pthread_attr_setscope(a, s); }
void *h_getspecific(pthread_key_t k) { return ::pthread_getspecific(k); }
int h_setspecific(pthread_key_t k, const void *v) { return ::pthread_setspecific(k, v); }
PT h_self() { return ::pthread_self(); }
int h_equal(PT a, PT b) { return ::pthread_equal(a, b); }
int h_detach(PT t) { return ::pthread_detach(t); }
int h_getschedparam(PT t, int *pol, struct sched_param *p) { return ::pthread_getschedparam(t, pol, p); }
int h_setschedparam(PT t, int pol, const struct sched_param *p) { return ::pthread_setschedparam(t, pol, p); }
int h_getname_np(PT t, char *buf, size_t n) { return ::pthread_getname_np(t, buf, n); }
int h_setname_np(const char *n) { return ::pthread_setname_np(n); }
uint32_t h_mach_thread_np(PT t) { return ::pthread_mach_thread_np(t); }
PT h_from_mach_thread_np(uint32_t p) { return ::pthread_from_mach_thread_np(p); }
int h_sched_yield() { return ::sched_yield(); }
int h_sched_get_priority_max(int p) { return ::sched_get_priority_max(p); }
int h_sched_get_priority_min(int p) { return ::sched_get_priority_min(p); }

constexpr Entry kTable[] = {
    // OSAtomic (D5): sempre seq_cst
    SC_SHIM("_OSAtomicAdd32", s_add32),
    SC_SHIM("_OSAtomicAdd32Barrier", s_add32),
    SC_SHIM("_OSAtomicAdd64", s_add64),
    SC_SHIM("_OSAtomicAdd64Barrier", s_add64),
    SC_SHIM("_OSAtomicIncrement32", s_inc32),
    SC_SHIM("_OSAtomicIncrement32Barrier", s_inc32),
    SC_SHIM("_OSAtomicDecrement32", s_dec32),
    SC_SHIM("_OSAtomicDecrement32Barrier", s_dec32),
    SC_SHIM("_OSAtomicIncrement64", s_inc64),
    SC_SHIM("_OSAtomicIncrement64Barrier", s_inc64),
    SC_SHIM("_OSAtomicDecrement64", s_dec64),
    SC_SHIM("_OSAtomicDecrement64Barrier", s_dec64),
    SC_SHIM("_OSAtomicCompareAndSwap32", s_cas32),
    SC_SHIM("_OSAtomicCompareAndSwap32Barrier", s_cas32),
    SC_SHIM("_OSAtomicCompareAndSwapInt", s_cas32),
    SC_SHIM("_OSAtomicCompareAndSwapIntBarrier", s_cas32),
    SC_SHIM("_OSAtomicCompareAndSwap64", s_cas64),
    SC_SHIM("_OSAtomicCompareAndSwap64Barrier", s_cas64),
    SC_SHIM("_OSAtomicCompareAndSwapLong", s_cas64),
    SC_SHIM("_OSAtomicCompareAndSwapLongBarrier", s_cas64),
    SC_SHIM("_OSAtomicCompareAndSwapPtr", s_cas64),
    SC_SHIM("_OSAtomicCompareAndSwapPtrBarrier", s_cas64),
    SC_SHIM("_OSAtomicOr32", (s_bit32<0, false>)),
    SC_SHIM("_OSAtomicOr32Barrier", (s_bit32<0, false>)),
    SC_SHIM("_OSAtomicOr32Orig", (s_bit32<0, true>)),
    SC_SHIM("_OSAtomicAnd32", (s_bit32<1, false>)),
    SC_SHIM("_OSAtomicAnd32Barrier", (s_bit32<1, false>)),
    SC_SHIM("_OSAtomicAnd32Orig", (s_bit32<1, true>)),
    SC_SHIM("_OSAtomicXor32", (s_bit32<2, false>)),
    SC_SHIM("_OSAtomicXor32Barrier", (s_bit32<2, false>)),
    SC_SHIM("_OSAtomicXor32Orig", (s_bit32<2, true>)),
    SC_SHIM("_OSMemoryBarrier", s_memory_barrier),
    // threads
    SC_SHIM("_pthread_create", s_pthread_create),
    SC_SHIM("_pthread_exit", s_pthread_exit),
    SC_SHIM("_pthread_join", s_pthread_join),
    SC_WRAP("_pthread_detach", h_detach),
    SC_WRAP("_pthread_self", h_self),
    SC_WRAP("_pthread_equal", h_equal),
    SC_SHIM("_pthread_once", s_pthread_once),
    SC_SHIM("_pthread_get_stackaddr_np", s_get_stackaddr_np),
    SC_SHIM("_pthread_get_stacksize_np", s_get_stacksize_np),
    SC_WRAP("_pthread_getschedparam", h_getschedparam),
    SC_WRAP("_pthread_setschedparam", h_setschedparam),
    SC_WRAP("_pthread_getname_np", h_getname_np),
    SC_WRAP("_pthread_setname_np", h_setname_np),
    SC_WRAP("_pthread_mach_thread_np", h_mach_thread_np),
    SC_WRAP("_pthread_from_mach_thread_np", h_from_mach_thread_np),
    // atributos
    SC_SHIM("_pthread_attr_init", s_attr_init),
    SC_SHIM("_pthread_attr_destroy", s_attr_destroy),
    SC_SHIM("_pthread_attr_setstacksize", s_attr_setstacksize),
    SC_SHIM("_pthread_attr_getstacksize", s_attr_getstacksize),
    SC_SHIM("_pthread_attr_setstack", s_attr_setstack),
    SC_SHIM("_pthread_attr_getstack", s_attr_getstack),
    SC_WRAP("_pthread_attr_setdetachstate", h_attr_setdetachstate),
    SC_WRAP("_pthread_attr_getdetachstate", h_attr_getdetachstate),
    SC_WRAP("_pthread_attr_setschedparam", h_attr_setschedparam),
    SC_WRAP("_pthread_attr_getschedparam", h_attr_getschedparam),
    SC_WRAP("_pthread_attr_setschedpolicy", h_attr_setschedpolicy),
    SC_WRAP("_pthread_attr_getschedpolicy", h_attr_getschedpolicy),
    SC_WRAP("_pthread_attr_setinheritsched", h_attr_setinheritsched),
    SC_WRAP("_pthread_attr_getinheritsched", h_attr_getinheritsched),
    SC_WRAP("_pthread_attr_setscope", h_attr_setscope),
    // TSD
    SC_SHIM("_pthread_key_create", s_key_create),
    SC_SHIM("_pthread_key_delete", s_key_delete),
    SC_WRAP("_pthread_getspecific", h_getspecific),
    SC_WRAP("_pthread_setspecific", h_setspecific),
    // mutex / cond / rwlock
    SC_WRAP("_pthread_mutex_init", h_mutex_init),
    SC_WRAP("_pthread_mutex_destroy", h_mutex_destroy),
    SC_WRAP("_pthread_mutex_lock", h_mutex_lock),
    SC_WRAP("_pthread_mutex_trylock", h_mutex_trylock),
    SC_WRAP("_pthread_mutex_unlock", h_mutex_unlock),
    SC_WRAP("_pthread_mutexattr_init", h_mutexattr_init),
    SC_WRAP("_pthread_mutexattr_destroy", h_mutexattr_destroy),
    SC_WRAP("_pthread_mutexattr_settype", h_mutexattr_settype),
    SC_WRAP("_pthread_mutexattr_gettype", h_mutexattr_gettype),
    SC_WRAP("_pthread_mutexattr_setpshared", h_mutexattr_setpshared),
    SC_WRAP("_pthread_cond_init", h_cond_init),
    SC_WRAP("_pthread_cond_destroy", h_cond_destroy),
    SC_WRAP("_pthread_cond_signal", h_cond_signal),
    SC_WRAP("_pthread_cond_broadcast", h_cond_broadcast),
    SC_WRAP("_pthread_cond_wait", h_cond_wait),
    SC_SHIM("_pthread_cond_timedwait", s_cond_timedwait),
    SC_WRAP("_pthread_condattr_init", h_condattr_init),
    SC_WRAP("_pthread_condattr_destroy", h_condattr_destroy),
    SC_WRAP("_pthread_condattr_setpshared", h_condattr_setpshared),
    SC_WRAP("_pthread_rwlock_init", h_rwlock_init),
    SC_WRAP("_pthread_rwlock_destroy", h_rwlock_destroy),
    SC_WRAP("_pthread_rwlock_rdlock", h_rwlock_rdlock),
    SC_WRAP("_pthread_rwlock_wrlock", h_rwlock_wrlock),
    SC_WRAP("_pthread_rwlock_tryrdlock", h_rwlock_tryrdlock),
    SC_WRAP("_pthread_rwlock_trywrlock", h_rwlock_trywrlock),
    SC_WRAP("_pthread_rwlock_unlock", h_rwlock_unlock),
    // sched
    SC_WRAP("_sched_yield", h_sched_yield),
    SC_WRAP("_sched_get_priority_max", h_sched_get_priority_max),
    SC_WRAP("_sched_get_priority_min", h_sched_get_priority_min),
};

} // namespace

std::span<const Entry> table_threads() { return kTable; }

} // namespace sc_shim
