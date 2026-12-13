// sc_shims_mach.cpp — Mach (host/task/thread/port/vm), MIG, libproc e semáforos Mach.
//
// O guest é um processo x86_64: host_info apresenta CPU x86_64 com sc_shims_config.cpu_count CPUs;
// thread_get_state/thread_set_state (estado de registrador x86) não existem no host e falham
// sempre (KERN_FAILURE) — consistente entre runtime e oráculo (D9); task_set_exception_ports é
// no-op (handler de crash, D8); TASK_DYLD_INFO é recusado (a lista de imagens do dyld do host não
// descreve o guest). No modo determinístico, task_info/thread_info/task_threads (estatísticas do
// processo real) falham com KERN_FAILURE.
//
// Semáforos Mach (semaphore_create/signal/wait/timedwait/destroy) têm implementação própria e
// portátil (mutex + condvar), com nomes sintéticos como semaphore_t.
#if defined(__APPLE__)
#include <libproc.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#endif

#include <sys/sysctl.h>
#include <unistd.h>

#include <chrono>
#include <cinttypes>
#include <condition_variable>
#include <map>
#include <memory>
#include <mutex>

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

constexpr int32_t kKernSuccess = 0;
constexpr int32_t kKernInvalidArgument = 4;
constexpr int32_t kKernFailure = 5;
constexpr int32_t kKernOperationTimedOut = 49;

void ret_kr(CpuCtx *ctx, int32_t kr) {
    set_ret(ctx, kr);
    ret(ctx);
}

uint32_t guest_cpu_count() {
    if (det()) return globals().cfg.cpu_count ? globals().cfg.cpu_count : 1;
    const long n = ::sysconf(_SC_NPROCESSORS_ONLN);
    return n > 0 ? static_cast<uint32_t>(n) : 1;
}
uint64_t guest_memsize() {
    if (det()) return globals().cfg.memsize;
#if defined(__APPLE__)
    uint64_t m = 0;
    size_t l = sizeof m;
    if (::sysctlbyname("hw.memsize", &m, &l, nullptr, 0) == 0) return m;
#endif
    return uint64_t(::sysconf(_SC_PHYS_PAGES)) * uint64_t(::sysconf(_SC_PAGESIZE));
}

/* kern_return_t host_info(host_t, host_flavor_t, host_info_t, mach_msg_type_number_t *count) */
void s_host_info(CpuCtx *ctx) {
    const int32_t flavor = i32(a1(ctx));
    const uint64_t info = a2(ctx), countp = a3(ctx);
    if (flavor == 1 /* HOST_BASIC_INFO */) {
        const uint32_t n = guest_cpu_count();
        const uint64_t mem = guest_memsize();
        int32_t v[12] = {};
        v[0] = static_cast<int32_t>(n);                                    // max_cpus
        v[1] = static_cast<int32_t>(n);                                    // avail_cpus
        v[2] = static_cast<int32_t>(mem > 0x80000000ull ? 0x80000000ull : mem); // memory_size (natural_t, limitado)
        v[3] = 0x01000007;                                                 // CPU_TYPE_X86_64
        v[4] = 3;                                                          // CPU_SUBTYPE_X86_64_ALL
        v[5] = 0;                                                          // cpu_threadtype
        v[6] = v[7] = v[8] = v[9] = static_cast<int32_t>(n);               // physical/logical (max)
        std::memcpy(&v[10], &mem, 8);                                      // max_mem
        const uint32_t have = load<uint32_t>(countp);
        const uint32_t k = have < 12 ? have : 12;
        std::memcpy(ptr<void>(info), v, size_t(k) * 4);
        store<uint32_t>(countp, k);
        ret_kr(ctx, kKernSuccess);
        return;
    }
#if defined(__APPLE__)
    if (!det()) {
        ret_kr(ctx, ::host_info(u32(a0(ctx)), flavor, ptr<integer_t>(info), ptr<mach_msg_type_number_t>(countp)));
        return;
    }
#endif
    ret_kr(ctx, kKernInvalidArgument);
}

/* kern_return_t host_page_size(host_t, vm_size_t *out): página do guest = 4 KB. */
void s_host_page_size(CpuCtx *ctx) {
    store<uint64_t>(a1(ctx), kGuestPageSize);
    ret_kr(ctx, kKernSuccess);
}

/* kern_return_t task_info(task, flavor, info, count*) */
void s_task_info(CpuCtx *ctx) {
    const int32_t flavor = i32(a1(ctx));
    if (det() || flavor == 17 /* TASK_DYLD_INFO */) {
        ret_kr(ctx, kKernFailure);
        return;
    }
#if defined(__APPLE__)
    ret_kr(ctx, ::task_info(u32(a0(ctx)), flavor, ptr<integer_t>(a2(ctx)), ptr<mach_msg_type_number_t>(a3(ctx))));
#else
    ret_kr(ctx, kKernFailure);
#endif
}

/* kern_return_t thread_get_state/thread_set_state: estado x86 inexistente no host. */
void s_thread_state(CpuCtx *ctx) {
    log_once("thread_state", "thread_get_state/thread_set_state: estado de registradores x86 indisponível (KERN_FAILURE)");
    ret_kr(ctx, kKernFailure);
}

/* task_get_exception_ports(task, mask, masks*, count*, ports*, behaviors*, flavors*): nenhuma porta. */
void s_task_get_exception_ports(CpuCtx *ctx) {
    if (a3(ctx)) store<uint32_t>(a3(ctx), 0);
    ret_kr(ctx, kKernSuccess);
}
/* task_set_exception_ports: handler de crash → no-op (D8). */
void s_task_set_exception_ports(CpuCtx *ctx) {
    log_once("task_set_exception_ports", "task_set_exception_ports: no-op (handler de crash, D8)");
    ret_kr(ctx, kKernSuccess);
}

#if defined(__APPLE__)
void s_task_threads(CpuCtx *ctx) {
    if (det()) {
        ret_kr(ctx, kKernFailure);
        return;
    }
    ret_kr(ctx, ::task_threads(u32(a0(ctx)), ptr<thread_act_array_t>(a1(ctx)), ptr<mach_msg_type_number_t>(a2(ctx))));
}
void s_thread_info(CpuCtx *ctx) {
    if (det()) {
        ret_kr(ctx, kKernFailure);
        return;
    }
    ret_kr(ctx, ::thread_info(u32(a0(ctx)), u32(a1(ctx)), ptr<integer_t>(a2(ctx)), ptr<mach_msg_type_number_t>(a3(ctx))));
}
kern_return_t h_thread_suspend(uint32_t t) { return ::thread_suspend(t); }
kern_return_t h_thread_resume(uint32_t t) { return ::thread_resume(t); }
uint32_t h_mach_host_self() { return ::mach_host_self(); }
uint32_t h_mach_thread_self() { return ::mach_thread_self(); }
uint32_t h_mach_task_self() { return ::mach_task_self(); }
kern_return_t h_mach_port_allocate(uint32_t task, uint32_t right, uint32_t *name) { return ::mach_port_allocate(task, right, name); }
kern_return_t h_mach_port_deallocate(uint32_t task, uint32_t name) { return ::mach_port_deallocate(task, name); }
kern_return_t h_mach_port_insert_right(uint32_t task, uint32_t name, uint32_t poly, uint32_t polyp) {
    return ::mach_port_insert_right(task, name, poly, polyp);
}
uint32_t h_mig_get_reply_port() { return ::mig_get_reply_port(); }
void h_mig_dealloc_reply_port(uint32_t p) { ::mig_dealloc_reply_port(p); }
void h_mig_put_reply_port(uint32_t p) { ::mig_put_reply_port(p); }
kern_return_t h_mach_msg(mach_msg_header_t *m, int32_t opt, uint32_t snd, uint32_t rcv, uint32_t name, uint32_t timeout,
                         uint32_t notify) {
    return ::mach_msg(m, opt, snd, rcv, name, timeout, notify);
}
kern_return_t h_vm_deallocate(uint32_t task, uint64_t a, uint64_t size) { return ::vm_deallocate(task, a, size); }
kern_return_t h_vm_allocate(uint32_t task, uint64_t *a, uint64_t size, int flags) {
    vm_address_t v = *a;
    const kern_return_t kr = ::vm_allocate(task, &v, size, flags);
    *a = v;
    return kr;
}
kern_return_t h_mach_vm_region(uint32_t task, uint64_t *a, uint64_t *size, int32_t flavor, int32_t *info, uint32_t *count,
                               uint32_t *obj) {
    return ::mach_vm_region(task, a, size, flavor, info, count, obj);
}
int h_proc_listpids(uint32_t type, uint32_t info, void *buf, int size) { return ::proc_listpids(type, info, buf, size); }
int h_proc_pidinfo(int pid, int flavor, uint64_t arg, void *buf, int size) { return ::proc_pidinfo(pid, flavor, arg, buf, size); }
int h_proc_pidpath(int pid, void *buf, uint32_t size) { return ::proc_pidpath(pid, buf, size); }
#else
void s_task_threads(CpuCtx *ctx) { ret_kr(ctx, kKernFailure); }
void s_thread_info(CpuCtx *ctx) { ret_kr(ctx, kKernFailure); }
int32_t h_thread_suspend(uint32_t) { return kKernFailure; }
int32_t h_thread_resume(uint32_t) { return kKernFailure; }
uint32_t h_mach_host_self() { return 0x103; }
uint32_t h_mach_thread_self() { return 0x203; }
uint32_t h_mach_task_self() { return 0x303; }
int32_t h_mach_port_allocate(uint32_t, uint32_t, uint32_t *) { return kKernFailure; }
int32_t h_mach_port_deallocate(uint32_t, uint32_t) { return kKernSuccess; }
int32_t h_mach_port_insert_right(uint32_t, uint32_t, uint32_t, uint32_t) { return kKernFailure; }
uint32_t h_mig_get_reply_port() { return 0; }
void h_mig_dealloc_reply_port(uint32_t) {}
void h_mig_put_reply_port(uint32_t) {}
int32_t h_mach_msg(void *, int32_t, uint32_t, uint32_t, uint32_t, uint32_t, uint32_t) { return kKernFailure; }
int32_t h_vm_deallocate(uint32_t, uint64_t a, uint64_t size) { return ::munmap(ptr<void>(a), size) == 0 ? 0 : kKernInvalidArgument; }
int32_t h_vm_allocate(uint32_t, uint64_t *, uint64_t, int) { return kKernFailure; }
int32_t h_mach_vm_region(uint32_t, uint64_t *, uint64_t *, int32_t, int32_t *, uint32_t *, uint32_t *) { return kKernFailure; }
int h_proc_listpids(uint32_t, uint32_t, void *, int) { return 0; }
int h_proc_pidinfo(int, int, uint64_t, void *, int) { return 0; }
int h_proc_pidpath(int, void *, uint32_t) { return 0; }
#endif

/* ---- semáforos Mach (portáteis) ---------------------------------------------------------------- */

struct Sem {
    std::mutex mu;
    std::condition_variable cv;
    int64_t count = 0;
};
std::mutex g_sem_mu;
std::map<uint32_t, std::shared_ptr<Sem>> g_sems;
uint32_t g_sem_next = 0x5C000001u;

std::shared_ptr<Sem> find_sem(uint32_t name) {
    std::lock_guard<std::mutex> g(g_sem_mu);
    auto it = g_sems.find(name);
    return it == g_sems.end() ? nullptr : it->second;
}

/* kern_return_t semaphore_create(task_t, semaphore_t *sem, int policy, int value) */
void s_semaphore_create(CpuCtx *ctx) {
    const int32_t value = i32(a3(ctx));
    if (value < 0) {
        ret_kr(ctx, kKernInvalidArgument);
        return;
    }
    auto s = std::make_shared<Sem>();
    s->count = value;
    uint32_t name;
    {
        std::lock_guard<std::mutex> g(g_sem_mu);
        name = g_sem_next++;
        g_sems.emplace(name, s);
    }
    store<uint32_t>(a1(ctx), name);
    ret_kr(ctx, kKernSuccess);
}
/* kern_return_t semaphore_destroy(task_t, semaphore_t) */
void s_semaphore_destroy(CpuCtx *ctx) {
    std::shared_ptr<Sem> s;
    {
        std::lock_guard<std::mutex> g(g_sem_mu);
        auto it = g_sems.find(u32(a1(ctx)));
        if (it == g_sems.end()) {
            ret_kr(ctx, kKernInvalidArgument);
            return;
        }
        s = it->second;
        g_sems.erase(it);
    }
    ret_kr(ctx, kKernSuccess);
}
void s_semaphore_signal(CpuCtx *ctx) {
    auto s = find_sem(u32(a0(ctx)));
    if (!s) {
        ret_kr(ctx, kKernInvalidArgument);
        return;
    }
    {
        std::lock_guard<std::mutex> g(s->mu);
        ++s->count;
    }
    s->cv.notify_one();
    ret_kr(ctx, kKernSuccess);
}
void s_semaphore_signal_all(CpuCtx *ctx) {
    auto s = find_sem(u32(a0(ctx)));
    if (!s) {
        ret_kr(ctx, kKernInvalidArgument);
        return;
    }
    {
        std::lock_guard<std::mutex> g(s->mu);
        if (s->count < 0) s->count = 0;
    }
    s->cv.notify_all();
    ret_kr(ctx, kKernSuccess);
}
void s_semaphore_wait(CpuCtx *ctx) {
    auto s = find_sem(u32(a0(ctx)));
    if (!s) {
        ret_kr(ctx, kKernInvalidArgument);
        return;
    }
    std::unique_lock<std::mutex> lk(s->mu);
    s->cv.wait(lk, [&] { return s->count > 0; });
    --s->count;
    lk.unlock();
    ret_kr(ctx, kKernSuccess);
}
/* kern_return_t semaphore_timedwait(semaphore_t, mach_timespec_t wait): mach_timespec_t
 * { unsigned tv_sec; int tv_nsec; } por valor = 8 B em rsi (sec nos 32 bits baixos). */
void s_semaphore_timedwait(CpuCtx *ctx) {
    auto s = find_sem(u32(a0(ctx)));
    if (!s) {
        ret_kr(ctx, kKernInvalidArgument);
        return;
    }
    const uint32_t sec = u32(a1(ctx));
    const int32_t nsec = i32(a1(ctx) >> 32);
    const auto dur = std::chrono::seconds(sec) + std::chrono::nanoseconds(nsec < 0 ? 0 : nsec);
    std::unique_lock<std::mutex> lk(s->mu);
    if (!s->cv.wait_for(lk, dur, [&] { return s->count > 0; })) {
        lk.unlock();
        ret_kr(ctx, kKernOperationTimedOut);
        return;
    }
    --s->count;
    lk.unlock();
    ret_kr(ctx, kKernSuccess);
}

constexpr Entry kTable[] = {
    SC_SHIM("_host_info", s_host_info),
    SC_SHIM("_host_page_size", s_host_page_size),
    SC_SHIM("_task_info", s_task_info),
    SC_SHIM("_task_threads", s_task_threads),
    SC_SHIM("_thread_info", s_thread_info),
    SC_SHIM("_thread_get_state", s_thread_state),
    SC_SHIM("_thread_set_state", s_thread_state),
    SC_WRAP("_thread_suspend", h_thread_suspend),
    SC_WRAP("_thread_resume", h_thread_resume),
    SC_SHIM("_task_get_exception_ports", s_task_get_exception_ports),
    SC_SHIM("_task_set_exception_ports", s_task_set_exception_ports),
    SC_WRAP("_mach_host_self", h_mach_host_self),
    SC_WRAP("_mach_thread_self", h_mach_thread_self),
    SC_WRAP("_mach_task_self", h_mach_task_self),
    SC_WRAP("_mach_port_allocate", h_mach_port_allocate),
    SC_WRAP("_mach_port_deallocate", h_mach_port_deallocate),
    SC_WRAP("_mach_port_insert_right", h_mach_port_insert_right),
    SC_WRAP("_mig_get_reply_port", h_mig_get_reply_port),
    SC_WRAP("_mig_dealloc_reply_port", h_mig_dealloc_reply_port),
    SC_WRAP("_mig_put_reply_port", h_mig_put_reply_port),
    SC_WRAP("_mach_msg", h_mach_msg),
    SC_WRAP("_vm_deallocate", h_vm_deallocate),
    SC_WRAP("_vm_allocate", h_vm_allocate),
    SC_WRAP("_mach_vm_region", h_mach_vm_region),
    SC_WRAP("_proc_listpids", h_proc_listpids),
    SC_WRAP("_proc_pidinfo", h_proc_pidinfo),
    SC_WRAP("_proc_pidpath", h_proc_pidpath),
    SC_SHIM("_semaphore_create", s_semaphore_create),
    SC_SHIM("_semaphore_destroy", s_semaphore_destroy),
    SC_SHIM("_semaphore_signal", s_semaphore_signal),
    SC_SHIM("_semaphore_signal_all", s_semaphore_signal_all),
    SC_SHIM("_semaphore_wait", s_semaphore_wait),
    SC_SHIM("_semaphore_timedwait", s_semaphore_timedwait),
};

} // namespace

std::span<const Entry> table_mach() { return kTable; }

} // namespace sc_shim
