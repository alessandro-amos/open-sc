// sc_shims_io_os.cpp — arquivos (stdio e POSIX), diretórios, stat, ambiente, identidade do
// processo, informação do sistema (uname/sysctl/sysconf), tempo civil, locale, rede offline,
// processos, erro/saída.
//
// O guest vê sempre o Darwin x86_64:
//   - struct stat ($INODE64) e struct dirent ($INODE64) são traduzidas campo a campo para o layout
//     guest (144 B / 1048 B). No macOS arm64 o layout do host é idêntico (static_assert abaixo); a
//     tradução explícita mantém o mesmo fonte correto em qualquer host;
//   - página de 4 KB, hw.machine = "x86_64", CPU sem AVX/SSE4 (só o que o lifter cobre), nenhum
//     sinal de tradução (sysctl.proc_translated ausente), como num Mac Intel;
//   - rede: socket/getaddrinfo/gethostbyname falham limpo (modo offline, D8); getifaddrs devolve
//     lista vazia; o resto delega (sem socket não há fd de rede para operar).
// No modo determinístico (D9), identidade/sistema/tempo civil são constantes ou derivados do
// relógio controlado (localtime = UTC).
#include <dirent.h>
#include <fcntl.h>
#include <netdb.h>
#include <arpa/inet.h>
#include <netinet/in.h>
#include <poll.h>
#include <signal.h>
#include <pwd.h>
#include <sys/resource.h>
#include <sys/select.h>
#include <sys/socket.h>
#include <sys/stat.h>
#include <sys/statvfs.h>
#include <sys/sysctl.h>
#include <sys/types.h>
#include <sys/utsname.h>
#include <sys/wait.h>
#include <termios.h>
#include <unistd.h>
#include <utime.h>

#if defined(__APPLE__)
#include <mach-o/dyld.h>
#include <sys/sem.h>
#endif

#include <cinttypes>
#include <clocale>
#include <ctime>
#include <cwchar>
#include <mutex>

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

/* ---- layouts guest (Darwin x86_64) ------------------------------------------------------------- */

struct GuestTimespec {
    int64_t tv_sec;
    int64_t tv_nsec;
};
struct GuestStat64 {
    int32_t st_dev;
    uint16_t st_mode;
    uint16_t st_nlink;
    uint64_t st_ino;
    uint32_t st_uid;
    uint32_t st_gid;
    int32_t st_rdev;
    int32_t pad0;
    GuestTimespec st_atimespec, st_mtimespec, st_ctimespec, st_birthtimespec;
    int64_t st_size;
    int64_t st_blocks;
    int32_t st_blksize;
    uint32_t st_flags;
    uint32_t st_gen;
    int32_t st_lspare;
    int64_t st_qspare[2];
};
static_assert(sizeof(GuestStat64) == 144 && offsetof(GuestStat64, st_ino) == 8 && offsetof(GuestStat64, st_atimespec) == 32 &&
                  offsetof(GuestStat64, st_size) == 96 && offsetof(GuestStat64, st_blksize) == 112,
              "struct stat64 Darwin x86_64");
#if defined(__APPLE__)
/* macOS arm64 e x86_64 ($INODE64): mesmo layout de 144 B. */
static_assert(sizeof(struct stat) == sizeof(GuestStat64), "struct stat do host");
static_assert(offsetof(struct stat, st_ino) == 8 && offsetof(struct stat, st_atimespec) == 32 &&
                  offsetof(struct stat, st_size) == 96 && offsetof(struct stat, st_blksize) == 112 &&
                  offsetof(struct stat, st_qspare) == 128,
              "struct stat do host");
#define SC_ST_TIME(st, f) (st).f##timespec
#else
#define SC_ST_TIME(st, f) (st).f##tim
#endif

void to_guest_stat(const struct stat &s, uint64_t out) {
    GuestStat64 g{};
    g.st_dev = static_cast<int32_t>(s.st_dev);
    g.st_mode = static_cast<uint16_t>(s.st_mode);
    g.st_nlink = static_cast<uint16_t>(s.st_nlink);
    g.st_ino = static_cast<uint64_t>(s.st_ino);
    g.st_uid = s.st_uid;
    g.st_gid = s.st_gid;
    g.st_rdev = static_cast<int32_t>(s.st_rdev);
    g.st_atimespec = {SC_ST_TIME(s, st_a).tv_sec, SC_ST_TIME(s, st_a).tv_nsec};
    g.st_mtimespec = {SC_ST_TIME(s, st_m).tv_sec, SC_ST_TIME(s, st_m).tv_nsec};
    g.st_ctimespec = {SC_ST_TIME(s, st_c).tv_sec, SC_ST_TIME(s, st_c).tv_nsec};
#if defined(__APPLE__)
    g.st_birthtimespec = {s.st_birthtimespec.tv_sec, s.st_birthtimespec.tv_nsec};
    g.st_flags = s.st_flags;
    g.st_gen = s.st_gen;
#else
    g.st_birthtimespec = g.st_ctimespec;
#endif
    g.st_size = static_cast<int64_t>(s.st_size);
    g.st_blocks = static_cast<int64_t>(s.st_blocks);
    g.st_blksize = static_cast<int32_t>(s.st_blksize);
    store(out, g);
}

struct GuestDirent64 {
    uint64_t d_ino;
    uint64_t d_seekoff;
    uint16_t d_reclen;
    uint16_t d_namlen;
    uint8_t d_type;
    char d_name[1024];
};
static_assert(sizeof(GuestDirent64) == 1048 && offsetof(GuestDirent64, d_name) == 21, "struct dirent64 Darwin");
#if defined(__APPLE__)
static_assert(sizeof(struct dirent) == sizeof(GuestDirent64) && offsetof(struct dirent, d_name) == 21, "struct dirent do host");
#endif

/* DIR guest: o 1º campo é o fd, como o __dd_fd do DIR do Darwin (macro dirfd antiga). */
struct GuestDir {
    int32_t dd_fd;
    int32_t pad;
    DIR *host;
    std::mutex mu;
    GuestDirent64 ent;
};

void to_guest_dirent(const struct dirent *d, GuestDirent64 &g) {
    g = GuestDirent64{};
    g.d_ino = static_cast<uint64_t>(d->d_ino);
    const size_t n = std::strlen(d->d_name);
    g.d_namlen = static_cast<uint16_t>(n < sizeof g.d_name ? n : sizeof g.d_name - 1);
    std::memcpy(g.d_name, d->d_name, g.d_namlen);
    g.d_type = d->d_type;
#if defined(__APPLE__)
    g.d_seekoff = d->d_seekoff;
    g.d_reclen = d->d_reclen;
#else
    g.d_reclen = static_cast<uint16_t>((offsetof(GuestDirent64, d_name) + g.d_namlen + 1 + 7) & ~size_t(7));
#endif
}

struct GuestStatvfs {
    uint64_t f_bsize, f_frsize;
    uint32_t f_blocks, f_bfree, f_bavail, f_files, f_ffree, f_favail;
    uint64_t f_fsid, f_flag, f_namemax;
};
static_assert(sizeof(GuestStatvfs) == 64, "struct statvfs Darwin");

struct GuestUtsname {
    char sysname[256], nodename[256], release[256], version[256], machine[256];
};

struct GuestPasswd {
    uint64_t pw_name, pw_passwd;
    uint32_t pw_uid, pw_gid;
    int64_t pw_change;
    uint64_t pw_class, pw_gecos, pw_dir, pw_shell;
    int64_t pw_expire;
};
static_assert(sizeof(GuestPasswd) == 72, "struct passwd Darwin");

void copy_str(char *dst, size_t n, const char *src) {
    std::strncpy(dst, src, n - 1);
    dst[n - 1] = 0;
}

/* ---- stdio ------------------------------------------------------------------------------------- */

int h_fseek(FILE *f, long off, int wh) { return std::fseek(f, off, wh); }
int h_getc(FILE *f) { return std::getc(f); }
int h_putc(int c, FILE *f) { return std::putc(c, f); }
int h_putchar(int c) { return std::putchar(c); }
int h_fileno(FILE *f) { return ::fileno(f); }
int h_feof(FILE *f) { return std::feof(f); }
int h_ferror(FILE *f) { return std::ferror(f); }
void h_clearerr(FILE *f) { std::clearerr(f); }
int h_fwide(FILE *f, int mode) { return std::fwide(f, mode); }
uint16_t h_umask(uint16_t m) { return static_cast<uint16_t>(::umask(m)); }

/* ---- stat / dir -------------------------------------------------------------------------------- */

void s_stat64(CpuCtx *ctx) {
    struct stat st;
    const int r = ::stat(ptr<const char>(a0(ctx)), &st);
    if (r == 0) to_guest_stat(st, a1(ctx));
    set_ret(ctx, r);
    ret(ctx);
}
void s_lstat64(CpuCtx *ctx) {
    struct stat st;
    const int r = ::lstat(ptr<const char>(a0(ctx)), &st);
    if (r == 0) to_guest_stat(st, a1(ctx));
    set_ret(ctx, r);
    ret(ctx);
}
void s_fstat64(CpuCtx *ctx) {
    struct stat st;
    const int r = ::fstat(i32(a0(ctx)), &st);
    if (r == 0) to_guest_stat(st, a1(ctx));
    set_ret(ctx, r);
    ret(ctx);
}

void s_opendir(CpuCtx *ctx) {
    DIR *d = ::opendir(ptr<const char>(a0(ctx)));
    if (!d) {
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    GuestDir *g = new GuestDir();
    g->dd_fd = ::dirfd(d);
    g->host = d;
    ctx->rax = addr(g);
    ret(ctx);
}
void s_readdir(CpuCtx *ctx) {
    GuestDir *g = ptr<GuestDir>(a0(ctx));
    std::lock_guard<std::mutex> lk(g->mu);
    const struct dirent *d = ::readdir(g->host);
    if (!d) {
        ctx->rax = 0;
    } else {
        to_guest_dirent(d, g->ent);
        ctx->rax = addr(&g->ent);
    }
    ret(ctx);
}
/* int readdir_r(DIR *, struct dirent *entry, struct dirent **result) */
void s_readdir_r(CpuCtx *ctx) {
    GuestDir *g = ptr<GuestDir>(a0(ctx));
    std::lock_guard<std::mutex> lk(g->mu);
    errno = 0;
    const struct dirent *d = ::readdir(g->host);
    if (!d) {
        store<uint64_t>(a2(ctx), 0);
        set_ret(ctx, errno);
    } else {
        GuestDirent64 e;
        to_guest_dirent(d, e);
        store(a1(ctx), e);
        store<uint64_t>(a2(ctx), a1(ctx));
        set_ret(ctx, 0);
    }
    ret(ctx);
}
void s_closedir(CpuCtx *ctx) {
    GuestDir *g = ptr<GuestDir>(a0(ctx));
    const int r = g ? ::closedir(g->host) : -1;
    delete g;
    set_ret(ctx, r);
    ret(ctx);
}
void s_rewinddir(CpuCtx *ctx) {
    GuestDir *g = ptr<GuestDir>(a0(ctx));
    std::lock_guard<std::mutex> lk(g->mu);
    ::rewinddir(g->host);
    ret(ctx);
}
void s_dirfd(CpuCtx *ctx) {
    set_ret(ctx, ptr<GuestDir>(a0(ctx))->dd_fd);
    ret(ctx);
}

void s_statvfs(CpuCtx *ctx) {
    struct statvfs s;
    const int r = ::statvfs(ptr<const char>(a0(ctx)), &s);
    if (r == 0) {
        GuestStatvfs g{};
        g.f_bsize = s.f_bsize;
        g.f_frsize = s.f_frsize;
        g.f_blocks = static_cast<uint32_t>(s.f_blocks);
        g.f_bfree = static_cast<uint32_t>(s.f_bfree);
        g.f_bavail = static_cast<uint32_t>(s.f_bavail);
        g.f_files = static_cast<uint32_t>(s.f_files);
        g.f_ffree = static_cast<uint32_t>(s.f_ffree);
        g.f_favail = static_cast<uint32_t>(s.f_favail);
        g.f_fsid = s.f_fsid;
        g.f_flag = s.f_flag;
        g.f_namemax = s.f_namemax;
        store(a1(ctx), g);
    }
    set_ret(ctx, r);
    ret(ctx);
}

/* char *getcwd(char *buf, size_t size): buf NULL → aloca pelo malloc guest. */
void s_getcwd(CpuCtx *ctx) {
    char tmp[4096];
    if (!::getcwd(tmp, sizeof tmp)) {
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    const size_t n = std::strlen(tmp) + 1;
    uint64_t buf = a0(ctx);
    const uint64_t size = a1(ctx);
    if (!buf) {
        buf = sc_guest_malloc(size > n ? size : n);
        if (!buf) {
            ctx->rax = 0;
            ret(ctx);
            return;
        }
    } else if (size < n) {
        errno = size == 0 ? EINVAL : ERANGE;
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    std::memcpy(ptr<void>(buf), tmp, n);
    ctx->rax = buf;
    ret(ctx);
}

/* char *realpath(const char *path, char *resolved): resolved NULL → malloc guest. */
void s_realpath(CpuCtx *ctx) {
    char tmp[PATH_MAX];
    if (!::realpath(ptr<const char>(a0(ctx)), tmp)) {
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    const size_t n = std::strlen(tmp) + 1;
    uint64_t out = a1(ctx);
    if (!out) out = sc_guest_malloc(n);
    if (out) std::memcpy(ptr<void>(out), tmp, n);
    ctx->rax = out;
    ret(ctx);
}

/* ---- identidade / sistema ---------------------------------------------------------------------- */

constexpr const char *kDetHostname = "sc-det";
constexpr int32_t kDetPid = 4242;

void s_getpid(CpuCtx *ctx) {
    set_ret(ctx, det() ? kDetPid : static_cast<int32_t>(::getpid()));
    ret(ctx);
}
void s_gethostname(CpuCtx *ctx) {
    char tmp[256];
    if (det()) copy_str(tmp, sizeof tmp, kDetHostname);
    else if (::gethostname(tmp, sizeof tmp) != 0) copy_str(tmp, sizeof tmp, "localhost");
    tmp[sizeof tmp - 1] = 0;
    const uint64_t n = a1(ctx);
    const size_t len = std::strlen(tmp);
    if (n == 0 || len + 1 > n) {
        if (n) {
            std::memcpy(ptr<void>(a0(ctx)), tmp, n);
        }
        errno = ENAMETOOLONG;
        set_ret(ctx, -1);
    } else {
        std::memcpy(ptr<void>(a0(ctx)), tmp, len + 1);
        set_ret(ctx, 0);
    }
    ret(ctx);
}

void s_uname(CpuCtx *ctx) {
    GuestUtsname g{};
    if (det()) {
        copy_str(g.sysname, 256, "Darwin");
        copy_str(g.nodename, 256, kDetHostname);
        copy_str(g.release, 256, "21.6.0");
        copy_str(g.version, 256, "Darwin Kernel Version 21.6.0 (sc deterministic)");
    } else {
        struct utsname u;
        if (::uname(&u) != 0) {
            set_ret(ctx, -1);
            ret(ctx);
            return;
        }
        copy_str(g.sysname, 256, u.sysname);
        copy_str(g.nodename, 256, u.nodename);
        copy_str(g.release, 256, u.release);
        copy_str(g.version, 256, u.version);
    }
    copy_str(g.machine, 256, "x86_64");
    store(a0(ctx), g);
    set_ret(ctx, 0);
    ret(ctx);
}

uint32_t cpu_count() {
    if (det()) return globals().cfg.cpu_count ? globals().cfg.cpu_count : 1;
    const long n = ::sysconf(_SC_NPROCESSORS_ONLN);
    return n > 0 ? static_cast<uint32_t>(n) : 1;
}
uint64_t memsize() {
    if (det()) return globals().cfg.memsize;
#if defined(__APPLE__)
    uint64_t m = 0;
    size_t l = sizeof m;
    if (::sysctlbyname("hw.memsize", &m, &l, nullptr, 0) == 0) return m;
#endif
    return uint64_t(::sysconf(_SC_PHYS_PAGES)) * uint64_t(::sysconf(_SC_PAGESIZE));
}

/* sysconf: nomes _SC_* do Darwin (guest). */
enum : int32_t { kGScClkTck = 3, kGScPageSize = 29, kGScNprocConf = 57, kGScNprocOnln = 58, kGScPhysPages = 200 };
#if defined(__APPLE__)
static_assert(_SC_CLK_TCK == kGScClkTck && _SC_PAGESIZE == kGScPageSize && _SC_NPROCESSORS_CONF == kGScNprocConf &&
                  _SC_NPROCESSORS_ONLN == kGScNprocOnln && _SC_PHYS_PAGES == kGScPhysPages,
              "_SC_* do Darwin");
#endif
void s_sysconf(CpuCtx *ctx) {
    const int32_t name = i32(a0(ctx));
    int64_t v;
    switch (name) {
    case kGScPageSize: v = int64_t(kGuestPageSize); break;
    case kGScNprocConf:
    case kGScNprocOnln: v = cpu_count(); break;
    case kGScPhysPages: v = int64_t(memsize() / kGuestPageSize); break;
    case kGScClkTck: v = 100; break;
    default:
#if defined(__APPLE__)
        v = ::sysconf(name);
#else
        errno = EINVAL;
        v = -1;
#endif
        break;
    }
    ctx->rax = static_cast<uint64_t>(v);
    ret(ctx);
}

void s_getpagesize(CpuCtx *ctx) {
    set_ret(ctx, int32_t(kGuestPageSize));
    ret(ctx);
}

/* ---- sysctl ------------------------------------------------------------------------------------ */

/* Grava um valor de sysctl (semântica do xnu: oldp NULL → só o tamanho; buffer curto → ENOMEM). */
int sysctl_out(uint64_t oldp, uint64_t oldlenp, const void *val, size_t len) {
    if (!oldlenp) return 0;
    if (!oldp) {
        store<uint64_t>(oldlenp, len);
        return 0;
    }
    const uint64_t have = load<uint64_t>(oldlenp);
    if (have < len) {
        std::memcpy(ptr<void>(oldp), val, have);
        errno = ENOMEM;
        return -1;
    }
    std::memcpy(ptr<void>(oldp), val, len);
    store<uint64_t>(oldlenp, len);
    return 0;
}
int sysctl_int(uint64_t oldp, uint64_t oldlenp, int32_t v) { return sysctl_out(oldp, oldlenp, &v, sizeof v); }
/* CTLTYPE_QUAD: como sysctl_io_number, aceita buffer de 4 bytes quando o valor cabe. */
int sysctl_quad(uint64_t oldp, uint64_t oldlenp, uint64_t v) {
    if (oldp && oldlenp && load<uint64_t>(oldlenp) == 4 && v <= UINT32_MAX) return sysctl_int(oldp, oldlenp, static_cast<int32_t>(v));
    return sysctl_out(oldp, oldlenp, &v, sizeof v);
}
int sysctl_str(uint64_t oldp, uint64_t oldlenp, const char *s) { return sysctl_out(oldp, oldlenp, s, std::strlen(s) + 1); }

constexpr const char *kCpuBrand = "Intel(R) Core(TM) CPU (sc x86_64 guest)";
constexpr const char *kCpuFeatures = "FPU VME DE PSE TSC MSR PAE MCE CX8 APIC SEP MTRR PGE MCA CMOV PAT PSE36 CLFSH MMX FXSR SSE SSE2 SSE3 SSSE3";

/* hw.optional.*: só o que o lifter cobre (o binário não usa SSE4/AVX, §2.6). */
int hw_optional(const char *feat) {
    static const char *const kYes[] = {"mmx", "sse", "sse2", "sse3", "supplementalsse3", "x86_64", "floatingpoint"};
    for (const char *y : kYes)
        if (std::strcmp(feat, y) == 0) return 1;
    return 0;
}

/* Nomes interceptados; -2 = não interceptado. */
int sysctl_named(const char *n, uint64_t oldp, uint64_t oldlenp) {
    if (!std::strcmp(n, "hw.ncpu") || !std::strcmp(n, "hw.activecpu") || !std::strcmp(n, "hw.logicalcpu") ||
        !std::strcmp(n, "hw.logicalcpu_max") || !std::strcmp(n, "hw.physicalcpu") || !std::strcmp(n, "hw.physicalcpu_max") ||
        !std::strcmp(n, "hw.availcpu") || !std::strcmp(n, "machdep.cpu.core_count") || !std::strcmp(n, "machdep.cpu.thread_count"))
        return sysctl_int(oldp, oldlenp, static_cast<int32_t>(cpu_count()));
    if (!std::strcmp(n, "hw.memsize")) return sysctl_quad(oldp, oldlenp, memsize());
    if (!std::strcmp(n, "hw.physmem") || !std::strcmp(n, "hw.usermem")) {
        const uint64_t m = memsize();
        return sysctl_int(oldp, oldlenp, static_cast<int32_t>(m > INT32_MAX ? INT32_MAX : m));
    }
    if (!std::strcmp(n, "hw.pagesize") || !std::strcmp(n, "hw.pagesize32")) return sysctl_quad(oldp, oldlenp, kGuestPageSize);
    if (!std::strcmp(n, "hw.machine")) return sysctl_str(oldp, oldlenp, "x86_64");
    if (!std::strcmp(n, "hw.byteorder")) return sysctl_int(oldp, oldlenp, 1234);
    if (!std::strcmp(n, "hw.cputype")) return sysctl_int(oldp, oldlenp, 7);     // CPU_TYPE_X86
    if (!std::strcmp(n, "hw.cpusubtype")) return sysctl_int(oldp, oldlenp, 3);  // CPU_SUBTYPE_X86_64_ALL
    if (!std::strcmp(n, "hw.cpu64bit_capable")) return sysctl_int(oldp, oldlenp, 1);
    if (!std::strcmp(n, "machdep.cpu.brand_string")) return sysctl_str(oldp, oldlenp, kCpuBrand);
    if (!std::strcmp(n, "machdep.cpu.features")) return sysctl_str(oldp, oldlenp, kCpuFeatures);
    if (!std::strcmp(n, "machdep.cpu.vendor")) return sysctl_str(oldp, oldlenp, "GenuineIntel");
    if (!std::strncmp(n, "hw.optional.", 12)) return sysctl_int(oldp, oldlenp, hw_optional(n + 12));
    if (!std::strcmp(n, "sysctl.proc_translated") || !std::strcmp(n, "sysctl.proc_native")) {
        errno = ENOENT; // como num Mac Intel: nenhum indício de tradução
        return -1;
    }
    if (det()) {
        if (!std::strcmp(n, "hw.model")) return sysctl_str(oldp, oldlenp, "MacPro6,1");
        if (!std::strcmp(n, "kern.ostype")) return sysctl_str(oldp, oldlenp, "Darwin");
        if (!std::strcmp(n, "kern.osrelease")) return sysctl_str(oldp, oldlenp, "21.6.0");
        if (!std::strcmp(n, "kern.osversion")) return sysctl_str(oldp, oldlenp, "21G115");
        if (!std::strcmp(n, "kern.osproductversion")) return sysctl_str(oldp, oldlenp, "12.6");
        if (!std::strcmp(n, "kern.hostname")) return sysctl_str(oldp, oldlenp, kDetHostname);
        if (!std::strcmp(n, "kern.version")) return sysctl_str(oldp, oldlenp, "Darwin Kernel Version 21.6.0 (sc deterministic)");
    }
    return -2;
}

/* int sysctlbyname(const char *name, void *oldp, size_t *oldlenp, void *newp, size_t newlen) */
void s_sysctlbyname(CpuCtx *ctx) {
    const char *n = ptr<const char>(a0(ctx));
    int r = sysctl_named(n, a1(ctx), a2(ctx));
    if (r == -2) {
        if (det()) {
            log_once(n, "sysctlbyname(\"%s\") recusado no modo determinístico (ENOENT)", n);
            errno = ENOENT;
            r = -1;
        } else {
            r = ::sysctlbyname(n, ptr<void>(a1(ctx)), ptr<size_t>(a2(ctx)), ptr<void>(a3(ctx)), a4(ctx));
        }
    }
    set_ret(ctx, r);
    ret(ctx);
}

/* int sysctl(int *name, u_int namelen, void *oldp, size_t *oldlenp, void *newp, size_t newlen):
 * MIBs CTL_HW do Darwin traduzidos para o nome; o resto delega (KERN_PROC etc. têm o mesmo layout
 * em arm64/x86_64). */
void s_sysctl(CpuCtx *ctx) {
    const int32_t *mib = ptr<const int32_t>(a0(ctx));
    const uint32_t len = u32(a1(ctx));
    int r = -2;
    if (len >= 2 && mib[0] == 6 /* CTL_HW */) {
        const char *n = nullptr;
        switch (mib[1]) {
        case 1: n = "hw.machine"; break;
        case 2: n = det() ? "hw.model" : nullptr; break;
        case 3: n = "hw.ncpu"; break;
        case 4: n = "hw.byteorder"; break;
        case 5: n = "hw.physmem"; break;
        case 6: n = "hw.usermem"; break;
        case 7: n = "hw.pagesize"; break;
        case 24: n = "hw.memsize"; break;
        case 25: n = "hw.availcpu"; break;
        default: break;
        }
        if (n) r = sysctl_named(n, a2(ctx), a3(ctx));
    } else if (len >= 2 && mib[0] == 1 /* CTL_KERN */ && det()) {
        const char *n = nullptr;
        switch (mib[1]) {
        case 1: n = "kern.ostype"; break;
        case 2: n = "kern.osrelease"; break;
        case 4: n = "kern.version"; break;
        case 10: n = "kern.hostname"; break;
        case 65: n = "kern.osversion"; break;
        default: break;
        }
        if (n) r = sysctl_named(n, a2(ctx), a3(ctx));
    }
    if (r == -2)
        r = ::sysctl(const_cast<int *>(mib), len, ptr<void>(a2(ctx)), ptr<size_t>(a3(ctx)), ptr<void>(a4(ctx)), a5(ctx));
    set_ret(ctx, r);
    ret(ctx);
}

/* const NXArchInfo *NXGetLocalArchInfo(void): sempre x86_64 (o guest). */
struct GuestNXArchInfo {
    uint64_t name;
    int32_t cputype;
    int32_t cpusubtype;
    int32_t byteorder;
    int32_t pad;
    uint64_t description;
};
void s_nx_get_local_arch_info(CpuCtx *ctx) {
    static const GuestNXArchInfo info = {addr("x86_64"), 0x01000007, 3, 1 /* NX_LittleEndian */, 0, addr("Intel x86-64")};
    ctx->rax = addr(&info);
    ret(ctx);
}

/* int _NSGetExecutablePath(char *buf, uint32_t *bufsize) */
void s_ns_get_executable_path(CpuCtx *ctx) {
    std::string path;
    if (const char *p = globals().cfg.executable_path) {
        path = p;
    } else {
#if defined(__APPLE__)
        char tmp[PATH_MAX];
        uint32_t n = sizeof tmp;
        if (::_NSGetExecutablePath(tmp, &n) == 0) path = tmp;
#endif
    }
    const uint32_t have = load<uint32_t>(a1(ctx));
    if (path.size() + 1 > have) {
        store<uint32_t>(a1(ctx), static_cast<uint32_t>(path.size() + 1));
        set_ret(ctx, -1);
    } else {
        std::memcpy(ptr<void>(a0(ctx)), path.c_str(), path.size() + 1);
        set_ret(ctx, 0);
    }
    ret(ctx);
}

/* backtrace: frames do host não têm sentido para o guest → 0 frames. */
void s_backtrace(CpuCtx *ctx) {
    set_ret(ctx, 0);
    ret(ctx);
}
/* char **backtrace_symbols(void *const *buf, int n): array + strings pelo malloc guest. */
void s_backtrace_symbols(CpuCtx *ctx) {
    const int32_t n = i32(a1(ctx));
    if (n <= 0) {
        ctx->rax = sc_guest_malloc(8);
        ret(ctx);
        return;
    }
    const uint64_t each = 32;
    const uint64_t p = sc_guest_malloc(uint64_t(n) * (8 + each));
    if (p) {
        for (int32_t i = 0; i < n; ++i) {
            const uint64_t s = p + uint64_t(n) * 8 + uint64_t(i) * each;
            std::snprintf(ptr<char>(s), each, "%d ??? 0x%016" PRIx64, i, load<uint64_t>(a0(ctx) + uint64_t(i) * 8));
            store<uint64_t>(p + uint64_t(i) * 8, s);
        }
    }
    ctx->rax = p;
    ret(ctx);
}

void s_getpwuid(CpuCtx *ctx) {
    static thread_local GuestPasswd g;
    static thread_local std::string name, dir, shell, gecos;
    const struct passwd *pw = ::getpwuid(u32(a0(ctx)));
    if (!pw) {
        ctx->rax = 0;
        ret(ctx);
        return;
    }
    name = pw->pw_name ? pw->pw_name : "";
    dir = pw->pw_dir ? pw->pw_dir : "";
    shell = pw->pw_shell ? pw->pw_shell : "";
    gecos = pw->pw_gecos ? pw->pw_gecos : "";
    g = GuestPasswd{};
    g.pw_name = addr(name.c_str());
    g.pw_passwd = addr("*");
    g.pw_uid = pw->pw_uid;
    g.pw_gid = pw->pw_gid;
    g.pw_class = addr("");
    g.pw_gecos = addr(gecos.c_str());
    g.pw_dir = addr(dir.c_str());
    g.pw_shell = addr(shell.c_str());
    ctx->rax = addr(&g);
    ret(ctx);
}

/* ---- tempo civil ------------------------------------------------------------------------------- */

/* struct tm do Darwin: 9 int + long tm_gmtoff + char *tm_zone (56 B), igual ao do host LP64. */
static_assert(sizeof(struct tm) == 56, "struct tm");

void s_localtime_r(CpuCtx *ctx) {
    const time_t t = load<int64_t>(a0(ctx));
    struct tm *r = det() ? ::gmtime_r(&t, ptr<struct tm>(a1(ctx))) : ::localtime_r(&t, ptr<struct tm>(a1(ctx)));
    ctx->rax = addr(r);
    ret(ctx);
}
void s_localtime(CpuCtx *ctx) {
    static thread_local struct tm tmv;
    const time_t t = load<int64_t>(a0(ctx));
    struct tm *r = det() ? ::gmtime_r(&t, &tmv) : ::localtime_r(&t, &tmv);
    ctx->rax = addr(r);
    ret(ctx);
}
void s_gmtime(CpuCtx *ctx) {
    static thread_local struct tm tmv;
    const time_t t = load<int64_t>(a0(ctx));
    ctx->rax = addr(::gmtime_r(&t, &tmv));
    ret(ctx);
}
void s_mktime(CpuCtx *ctx) {
    ctx->rax = static_cast<uint64_t>(det() ? ::timegm(ptr<struct tm>(a0(ctx))) : ::mktime(ptr<struct tm>(a0(ctx))));
    ret(ctx);
}
void s_timegm(CpuCtx *ctx) {
    ctx->rax = static_cast<uint64_t>(::timegm(ptr<struct tm>(a0(ctx))));
    ret(ctx);
}
/* char *setlocale(int category, const char *locale): determinístico → sempre "C". */
void s_setlocale(CpuCtx *ctx) {
    if (det()) {
        const char *l = ptr<const char>(a1(ctx));
        static const char kC[] = "C";
        ctx->rax = (!l || !*l || !std::strcmp(l, "C") || !std::strcmp(l, "POSIX")) ? addr(kC) : 0;
    } else {
        ctx->rax = addr(std::setlocale(i32(a0(ctx)), ptr<const char>(a1(ctx))));
    }
    ret(ctx);
}

/* ---- erro / saída ------------------------------------------------------------------------------ */

void s_error(CpuCtx *ctx) {
    ctx->rax = addr(&errno);
    ret(ctx);
}

void s_exit(CpuCtx *ctx) {
    const int status = i32(a0(ctx));
    sc_shims_run_atexit(ctx);
    std::fflush(nullptr);
    std::exit(status);
}
void s__exit(CpuCtx *ctx) { ::_exit(i32(a0(ctx))); }
void s_abort(CpuCtx *ctx) {
    std::fprintf(stderr, "sc: abort() chamado pelo guest (rsp=0x%" PRIx64 ")\n", ctx->rsp);
    std::fflush(nullptr);
    std::abort();
}
/* void __assert_rtn(const char *func, const char *file, int line, const char *expr) */
void s_assert_rtn(CpuCtx *ctx) {
    fatal(ctx, "Assertion failed: (%s), function %s, file %s, line %d.", a3(ctx) ? ptr<const char>(a3(ctx)) : "?",
          a0(ctx) ? ptr<const char>(a0(ctx)) : "?", a1(ctx) ? ptr<const char>(a1(ctx)) : "?", i32(a2(ctx)));
}

/* ---- processos --------------------------------------------------------------------------------- */

void s_enotsup_m1(CpuCtx *ctx) {
    errno = ENOTSUP;
    set_ret(ctx, -1);
    ret(ctx);
}
void s_system(CpuCtx *ctx) {
    if (det()) {
        set_ret(ctx, a0(ctx) ? -1 : 0); // system(NULL) → 0: sem shell no modo determinístico
        if (a0(ctx)) errno = ENOTSUP;
    } else {
        set_ret(ctx, std::system(ptr<const char>(a0(ctx))));
    }
    ret(ctx);
}
void s_popen(CpuCtx *ctx) {
    if (det()) {
        errno = ENOTSUP;
        ctx->rax = 0;
    } else {
        ctx->rax = addr(::popen(ptr<const char>(a0(ctx)), ptr<const char>(a1(ctx))));
    }
    ret(ctx);
}

#if defined(__APPLE__)
int h_semget(int64_t key, int n, int flag) { return ::semget(static_cast<key_t>(key), n, flag); }
#else
int h_semget(int64_t, int, int) {
    errno = ENOSYS;
    return -1;
}
#endif

/* ---- rede offline (D8) ------------------------------------------------------------------------- */

void s_socket(CpuCtx *ctx) {
    log_once("socket", "socket(%d, %d, %d) recusado: modo offline", i32(a0(ctx)), i32(a1(ctx)), i32(a2(ctx)));
    errno = ENETDOWN;
    set_ret(ctx, -1);
    ret(ctx);
}
/* int getaddrinfo(node, service, hints, struct addrinfo **res) */
void s_getaddrinfo(CpuCtx *ctx) {
    if (a3(ctx)) store<uint64_t>(a3(ctx), 0);
    set_ret(ctx, 8); // EAI_NONAME (Darwin)
    ret(ctx);
}
void s_freeaddrinfo(CpuCtx *ctx) { ret(ctx); } // nunca devolvemos lista
void s_gethostbyname(CpuCtx *ctx) {
    ctx->rax = 0;
    ret(ctx);
}
/* int getifaddrs(struct ifaddrs **ifap): lista vazia. */
void s_getifaddrs(CpuCtx *ctx) {
    if (a0(ctx)) store<uint64_t>(a0(ctx), 0);
    set_ret(ctx, 0);
    ret(ctx);
}
void s_freeifaddrs(CpuCtx *ctx) { ret(ctx); }

/* in_addr por valor = uint32 em edi. */
void s_inet_ntoa(CpuCtx *ctx) {
    struct in_addr a;
    a.s_addr = u32(a0(ctx));
    ctx->rax = addr(::inet_ntoa(a));
    ret(ctx);
}

/* int __darwin_check_fd_set_overflow(int fd, const void *set, int unlimited) */
int h_check_fd_set_overflow(int fd, const void *, int unlimited) { return (unlimited || (fd >= 0 && fd < FD_SETSIZE)) ? 1 : 0; }

int h_select(int n, fd_set *r, fd_set *w, fd_set *e, struct timeval *t) { return ::select(n, r, w, e, t); }
int h_mkdir(const char *p, uint16_t m) { return ::mkdir(p, m); }
int h_chmod(const char *p, uint16_t m) { return ::chmod(p, m); }
int h_kill(int pid, int sig) { return ::kill(pid, sig); }
int h_waitpid(int pid, int *st, int opt) { return ::waitpid(pid, st, opt); }
int64_t h_lseek(int fd, int64_t off, int wh) { return ::lseek(fd, off, wh); }
int64_t h_read(int fd, void *b, size_t n) { return ::read(fd, b, n); }
int64_t h_write(int fd, const void *b, size_t n) { return ::write(fd, b, n); }
int64_t h_pread(int fd, void *b, size_t n, int64_t off) { return ::pread(fd, b, n, off); }
int64_t h_pwrite(int fd, const void *b, size_t n, int64_t off) { return ::pwrite(fd, b, n, off); }
int h_ftruncate(int fd, int64_t len) { return ::ftruncate(fd, len); }
int h_fseeko(FILE *f, int64_t off, int wh) { return ::fseeko(f, off, wh); }
int64_t h_ftello(FILE *f) { return ::ftello(f); }
int64_t h_recv(int s, void *b, size_t n, int fl) { return ::recv(s, b, n, fl); }
int64_t h_send(int s, const void *b, size_t n, int fl) { return ::send(s, b, n, fl); }
int64_t h_recvfrom(int s, void *b, size_t n, int fl, struct sockaddr *a, socklen_t *l) { return ::recvfrom(s, b, n, fl, a, l); }
int64_t h_sendto(int s, const void *b, size_t n, int fl, const struct sockaddr *a, socklen_t l) { return ::sendto(s, b, n, fl, a, l); }
int h_utime(const char *p, const struct utimbuf *t) { return ::utime(p, t); }
int h_getrlimit(int r, struct rlimit *l) { return ::getrlimit(r, l); }
int h_setrlimit(int r, const struct rlimit *l) { return ::setrlimit(r, l); }
int h_tcgetattr(int fd, struct termios *t) { return ::tcgetattr(fd, t); }
int h_tcsetattr(int fd, int a, const struct termios *t) { return ::tcsetattr(fd, a, t); }
int h_poll(struct pollfd *f, uint32_t n, int t) { return ::poll(f, n, t); }
int h_access(const char *p, int m) { return ::access(p, m); }
int h_setenv(const char *n, const char *v, int o) { return ::setenv(n, v, o); }
int h_unsetenv(const char *n) { return ::unsetenv(n); }
char *h_getenv(const char *n) { return std::getenv(n); }
int h_remove(const char *p) { return std::remove(p); }
int h_rename(const char *a, const char *b) { return std::rename(a, b); }
char *h_strerror(int e) { return std::strerror(e); }
void h_perror(const char *s) { std::perror(s); }
size_t h_strftime(char *s, size_t n, const char *f, const struct tm *t) { return std::strftime(s, n, f, t); }

static_assert(sizeof(struct rlimit) == 16 && sizeof(struct pollfd) == 8, "rlimit/pollfd");
#if defined(__APPLE__)
static_assert(sizeof(struct termios) == 72 && sizeof(struct timeval) == 16 && sizeof(fd_set) == 128, "termios/timeval/fd_set");
#endif

constexpr Entry kTable[] = {
    // stdio
    SC_WRAP("_fopen", std::fopen),
    SC_WRAP("_fdopen", ::fdopen),
    SC_WRAP("_freopen", std::freopen),
    SC_WRAP("_fclose", std::fclose),
    SC_WRAP("_fread", std::fread),
    SC_WRAP("_fwrite", std::fwrite),
    SC_WRAP("_fseek", h_fseek),
    SC_WRAP("_fseeko", h_fseeko),
    SC_WRAP("_ftell", std::ftell),
    SC_WRAP("_ftello", h_ftello),
    SC_WRAP("_rewind", std::rewind),
    SC_WRAP("_fflush", std::fflush),
    SC_WRAP("_feof", h_feof),
    SC_WRAP("_ferror", h_ferror),
    SC_WRAP("_clearerr", h_clearerr),
    SC_WRAP("_fgets", std::fgets),
    SC_WRAP("_fputs", std::fputs),
    SC_WRAP("_fputc", std::fputc),
    SC_WRAP("_fgetc", std::fgetc),
    SC_WRAP("_getc", h_getc),
    SC_WRAP("_putc", h_putc),
    SC_WRAP("_ungetc", std::ungetc),
    SC_WRAP("_putchar", h_putchar),
    SC_WRAP("_puts", std::puts),
    SC_WRAP("_fileno", h_fileno),
    SC_WRAP("_setvbuf", std::setvbuf),
    SC_WRAP("_fwide", h_fwide),
    SC_WRAP("_tmpfile", std::tmpfile),
    SC_WRAP("_remove", h_remove),
    SC_WRAP("_rename", h_rename),
    SC_WRAP("_perror", h_perror),
    SC_SHIM("_popen", s_popen),
    SC_WRAP("_pclose", ::pclose),
    // POSIX fd
    SC_WRAP("_close", ::close),
    SC_WRAP("_read", h_read),
    SC_WRAP("_write", h_write),
    SC_WRAP("_pread", h_pread),
    SC_WRAP("_pwrite", h_pwrite),
    SC_WRAP("_lseek", h_lseek),
    SC_WRAP("_ftruncate", h_ftruncate),
    SC_WRAP("_fsync", ::fsync),
    SC_WRAP("_dup", ::dup),
    SC_WRAP("_dup2", ::dup2),
    SC_WRAP("_pipe", ::pipe),
    SC_WRAP("_flock", ::flock),
    SC_WRAP("_umask", h_umask),
    SC_WRAP("_utime", h_utime),
    SC_WRAP("_mkstemps", ::mkstemps),
    SC_WRAP("_mkstemp", ::mkstemp),
    SC_WRAP("_isatty", ::isatty),
    SC_WRAP("_poll", h_poll),
    SC_WRAP("_select$1050", h_select),
    SC_WRAP("_select", h_select),
    SC_WRAP("___darwin_check_fd_set_overflow", h_check_fd_set_overflow),
    SC_WRAP("_tcgetattr", h_tcgetattr),
    SC_WRAP("_tcsetattr", h_tcsetattr),
    // arquivos / diretórios
    SC_SHIM("_stat$INODE64", s_stat64),
    SC_SHIM("_lstat$INODE64", s_lstat64),
    SC_SHIM("_fstat$INODE64", s_fstat64),
    SC_SHIM("_opendir$INODE64", s_opendir),
    SC_SHIM("_readdir$INODE64", s_readdir),
    SC_SHIM("_readdir_r$INODE64", s_readdir_r),
    SC_SHIM("_closedir", s_closedir),
    SC_SHIM("_rewinddir$INODE64", s_rewinddir),
    SC_SHIM("_dirfd", s_dirfd),
    SC_SHIM("_statvfs", s_statvfs),
    SC_WRAP("_access", h_access),
    SC_WRAP("_mkdir", h_mkdir),
    SC_WRAP("_rmdir", ::rmdir),
    SC_WRAP("_unlink", ::unlink),
    SC_WRAP("_chmod", h_chmod),
    SC_SHIM("_getcwd", s_getcwd),
    SC_WRAP("_chdir", ::chdir),
    SC_SHIM("_realpath", s_realpath),
    SC_SHIM("_realpath$DARWIN_EXTSN", s_realpath),
    // ambiente / identidade / sistema
    SC_WRAP("_getenv", h_getenv),
    SC_WRAP("_setenv", h_setenv),
    SC_WRAP("_unsetenv", h_unsetenv),
    SC_SHIM("_getpid", s_getpid),
    SC_WRAP("_getppid", ::getppid),
    SC_WRAP("_getuid", ::getuid),
    SC_WRAP("_geteuid", ::geteuid),
    SC_WRAP("_getgid", ::getgid),
    SC_WRAP("_getegid", ::getegid),
    SC_SHIM("_getpwuid", s_getpwuid),
    SC_SHIM("_gethostname", s_gethostname),
    SC_SHIM("_uname", s_uname),
    SC_SHIM("_sysctl", s_sysctl),
    SC_SHIM("_sysctlbyname", s_sysctlbyname),
    SC_SHIM("_sysconf", s_sysconf),
    SC_WRAP("_getrlimit", h_getrlimit),
    SC_WRAP("_setrlimit", h_setrlimit),
    SC_SHIM("_getpagesize", s_getpagesize),
    SC_SHIM("_NXGetLocalArchInfo", s_nx_get_local_arch_info),
    SC_SHIM("__NSGetExecutablePath", s_ns_get_executable_path),
    SC_SHIM("_backtrace", s_backtrace),
    SC_SHIM("_backtrace_symbols", s_backtrace_symbols),
    // tempo civil / locale
    SC_SHIM("_gmtime", s_gmtime),
    SC_WRAP("_gmtime_r", ::gmtime_r),
    SC_SHIM("_localtime", s_localtime),
    SC_SHIM("_localtime_r", s_localtime_r),
    SC_SHIM("_mktime", s_mktime),
    SC_SHIM("_timegm", s_timegm),
    SC_WRAP("_strftime", h_strftime),
    SC_SHIM("_setlocale", s_setlocale),
    // erro / saída
    SC_SHIM("___error", s_error),
    SC_WRAP("_strerror", h_strerror),
    SC_SHIM("_exit", s_exit),
    SC_SHIM("__exit", s__exit),
    SC_SHIM("_abort", s_abort),
    SC_SHIM("___assert_rtn", s_assert_rtn),
    // processos
    SC_SHIM("_fork", s_enotsup_m1),
    SC_SHIM("_execv", s_enotsup_m1),
    SC_SHIM("_execvp", s_enotsup_m1),
    SC_WRAP("_waitpid", h_waitpid),
    SC_WRAP("_kill", h_kill),
    SC_SHIM("_system", s_system),
    SC_WRAP("_semget", h_semget),
    // rede (offline)
    SC_SHIM("_socket", s_socket),
    SC_SHIM("_getaddrinfo", s_getaddrinfo),
    SC_SHIM("_freeaddrinfo", s_freeaddrinfo),
    SC_SHIM("_gethostbyname", s_gethostbyname),
    SC_SHIM("_getifaddrs", s_getifaddrs),
    SC_SHIM("_freeifaddrs", s_freeifaddrs),
    SC_WRAP("_accept", ::accept),
    SC_WRAP("_bind", ::bind),
    SC_WRAP("_connect", ::connect),
    SC_WRAP("_listen", ::listen),
    SC_WRAP("_recv", h_recv),
    SC_WRAP("_recvfrom", h_recvfrom),
    SC_WRAP("_send", h_send),
    SC_WRAP("_sendto", h_sendto),
    SC_WRAP("_shutdown", ::shutdown),
    SC_WRAP("_getsockopt", ::getsockopt),
    SC_WRAP("_setsockopt", ::setsockopt),
    SC_WRAP("_getpeername", ::getpeername),
    SC_WRAP("_getsockname", ::getsockname),
    SC_WRAP("_inet_addr", ::inet_addr),
    SC_SHIM("_inet_ntoa", s_inet_ntoa),
    SC_WRAP("_inet_ntop", ::inet_ntop),
    SC_WRAP("_inet_pton", ::inet_pton),
};

} // namespace

std::span<const Entry> table_io_os() { return kTable; }

} // namespace sc_shim
