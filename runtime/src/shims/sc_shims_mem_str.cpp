// sc_shims_mem_str.cpp — memória, strings, conversões numéricas, wide/multibyte, ctype/runas e as
// variantes _chk do FORTIFY_SOURCE.
//
// Ponteiros guest são ponteiros nativos (D3/D6), então a maioria delega à libc do host pelo
// empacotador tipado. O que devolve memória ao chamador (strdup/strndup) aloca pelo malloc guest
// (D3/D9). Tudo roda no locale "C" do processo.
#include <cctype>
#include <cinttypes>
#include <cstdlib>
#include <cwchar>
#include <cwctype>
#include <strings.h>

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

/* ---- sobrecargas C++ → assinatura C única ------------------------------------------------------ */

void *h_memchr(const void *s, int c, size_t n) { return const_cast<void *>(std::memchr(s, c, n)); }
char *h_strchr(const char *s, int c) { return const_cast<char *>(std::strchr(s, c)); }
char *h_strrchr(const char *s, int c) { return const_cast<char *>(std::strrchr(s, c)); }
char *h_strstr(const char *a, const char *b) { return const_cast<char *>(std::strstr(a, b)); }
char *h_strpbrk(const char *a, const char *b) { return const_cast<char *>(std::strpbrk(a, b)); }
wchar_t *h_wcschr(const wchar_t *s, wchar_t c) { return const_cast<wchar_t *>(std::wcschr(s, c)); }
wchar_t *h_wcsrchr(const wchar_t *s, wchar_t c) { return const_cast<wchar_t *>(std::wcsrchr(s, c)); }
wchar_t *h_wcsstr(const wchar_t *a, const wchar_t *b) { return const_cast<wchar_t *>(std::wcsstr(a, b)); }
int h_abs(int v) { return v == INT32_MIN ? v : (v < 0 ? -v : v); }
long h_labs(long v) { return v == INT64_MIN ? v : (v < 0 ? -v : v); }
void h_bzero(void *p, size_t n) { std::memset(p, 0, n); }

int h_isalnum(int c) { return std::isalnum(c); }
int h_isalpha(int c) { return std::isalpha(c); }
int h_isdigit(int c) { return std::isdigit(c); }
int h_isspace(int c) { return std::isspace(c); }
int h_isupper(int c) { return std::isupper(c); }
int h_islower(int c) { return std::islower(c); }
int h_isxdigit(int c) { return std::isxdigit(c); }
int h_isprint(int c) { return std::isprint(c); }
int h_ispunct(int c) { return std::ispunct(c); }
int h_iscntrl(int c) { return std::iscntrl(c); }
int h_isgraph(int c) { return std::isgraph(c); }
int h_tolower(int c) { return std::tolower(c); }
int h_toupper(int c) { return std::toupper(c); }

/* strlcpy/strlcat (BSD) — implementação própria, idêntica em qualquer libc. */
size_t h_strlcpy(char *dst, const char *src, size_t size) {
    const size_t n = std::strlen(src);
    if (size) {
        const size_t k = n < size - 1 ? n : size - 1;
        std::memcpy(dst, src, k);
        dst[k] = 0;
    }
    return n;
}
size_t h_strlcat(char *dst, const char *src, size_t size) {
    const size_t d = strnlen(dst, size);
    if (d == size) return size + std::strlen(src);
    return d + h_strlcpy(dst + d, src, size - d);
}

/* Runas do Darwin (`__maskrune`, `__tolower`, `__toupper`): fora do Apple, o equivalente wide. */
#if defined(__APPLE__)
unsigned long h_maskrune(int c, unsigned long f) { return static_cast<unsigned long>(::__maskrune(c, f)); }
int h_rune_tolower(int c) { return ::__tolower(c); }
int h_rune_toupper(int c) { return ::__toupper(c); }
#else
/* Bits _CTYPE_* do Darwin. */
unsigned long h_maskrune(int c, unsigned long f) {
    unsigned long m = 0;
    const wint_t w = static_cast<wint_t>(c);
    if (std::iswalpha(w)) m |= 0x100;
    if (std::iswcntrl(w)) m |= 0x200;
    if (std::iswdigit(w)) m |= 0x400;
    if (std::iswgraph(w)) m |= 0x800;
    if (std::iswlower(w)) m |= 0x1000;
    if (std::iswpunct(w)) m |= 0x2000;
    if (std::iswspace(w)) m |= 0x4000;
    if (std::iswupper(w)) m |= 0x8000;
    if (std::iswxdigit(w)) m |= 0x10000;
    if (c == ' ' || c == '\t') m |= 0x20000;
    if (std::iswprint(w)) m |= 0x40000;
    return m & f;
}
int h_rune_tolower(int c) { return static_cast<int>(std::towlower(static_cast<wint_t>(c))); }
int h_rune_toupper(int c) { return static_cast<int>(std::towupper(static_cast<wint_t>(c))); }
#endif

/* ---- strdup/strndup pelo malloc guest ---------------------------------------------------------- */

void s_strdup(CpuCtx *ctx) {
    const char *s = ptr<const char>(a0(ctx));
    const size_t n = std::strlen(s);
    const uint64_t p = sc_guest_malloc(n + 1);
    if (p) std::memcpy(ptr<void>(p), s, n + 1);
    ctx->rax = p;
    ret(ctx);
}
void s_strndup(CpuCtx *ctx) {
    const char *s = ptr<const char>(a0(ctx));
    const size_t n = strnlen(s, a1(ctx));
    const uint64_t p = sc_guest_malloc(n + 1);
    if (p) {
        std::memcpy(ptr<void>(p), s, n);
        ptr<char>(p)[n] = 0;
    }
    ctx->rax = p;
    ret(ctx);
}

/* void memset_pattern{4,8,16}(void *b, const void *pattern, size_t len) */
template <size_t N>
void s_memset_pattern(CpuCtx *ctx) {
    uint8_t *b = ptr<uint8_t>(a0(ctx));
    const uint8_t *pat = ptr<const uint8_t>(a1(ctx));
    const uint64_t len = a2(ctx);
    for (uint64_t i = 0; i < len; ++i) b[i] = pat[i % N];
    ret(ctx);
}

/* ---- FORTIFY_SOURCE ---------------------------------------------------------------------------- */

[[noreturn]] void chk_fail(CpuCtx *ctx, const char *who, uint64_t need, uint64_t have) {
    fatal(ctx, "%s: estouro de buffer detectado (precisa de %" PRIu64 " B, objeto tem %" PRIu64 " B)", who, need, have);
}

/* void *__memcpy_chk(void *dst, const void *src, size_t len, size_t dstlen) */
void s_memcpy_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___memcpy_chk", a2(ctx), a3(ctx));
    std::memcpy(ptr<void>(a0(ctx)), ptr<const void>(a1(ctx)), a2(ctx));
    ctx->rax = a0(ctx);
    ret(ctx);
}
void s_memmove_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___memmove_chk", a2(ctx), a3(ctx));
    std::memmove(ptr<void>(a0(ctx)), ptr<const void>(a1(ctx)), a2(ctx));
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* void *__memset_chk(void *dst, int c, size_t len, size_t dstlen) */
void s_memset_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___memset_chk", a2(ctx), a3(ctx));
    std::memset(ptr<void>(a0(ctx)), i32(a1(ctx)), a2(ctx));
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* char *__strcpy_chk(char *dst, const char *src, size_t dstlen) */
void s_strcpy_chk(CpuCtx *ctx) {
    const size_t n = std::strlen(ptr<const char>(a1(ctx))) + 1;
    if (n > a2(ctx)) chk_fail(ctx, "___strcpy_chk", n, a2(ctx));
    std::memmove(ptr<void>(a0(ctx)), ptr<const void>(a1(ctx)), n);
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* char *__strncpy_chk(char *dst, const char *src, size_t len, size_t dstlen) */
void s_strncpy_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___strncpy_chk", a2(ctx), a3(ctx));
    std::strncpy(ptr<char>(a0(ctx)), ptr<const char>(a1(ctx)), a2(ctx));
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* char *__strcat_chk(char *dst, const char *src, size_t dstlen) */
void s_strcat_chk(CpuCtx *ctx) {
    const size_t d = std::strlen(ptr<const char>(a0(ctx)));
    const size_t s = std::strlen(ptr<const char>(a1(ctx)));
    if (d + s + 1 > a2(ctx)) chk_fail(ctx, "___strcat_chk", d + s + 1, a2(ctx));
    std::memcpy(ptr<char>(a0(ctx)) + d, ptr<const char>(a1(ctx)), s + 1);
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* char *__strncat_chk(char *dst, const char *src, size_t len, size_t dstlen) */
void s_strncat_chk(CpuCtx *ctx) {
    const size_t d = std::strlen(ptr<const char>(a0(ctx)));
    const size_t s = strnlen(ptr<const char>(a1(ctx)), a2(ctx));
    if (d + s + 1 > a3(ctx)) chk_fail(ctx, "___strncat_chk", d + s + 1, a3(ctx));
    std::memcpy(ptr<char>(a0(ctx)) + d, ptr<const char>(a1(ctx)), s);
    ptr<char>(a0(ctx))[d + s] = 0;
    ctx->rax = a0(ctx);
    ret(ctx);
}
/* size_t __strlcpy_chk(char *dst, const char *src, size_t size, size_t dstlen) */
void s_strlcpy_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___strlcpy_chk", a2(ctx), a3(ctx));
    ctx->rax = h_strlcpy(ptr<char>(a0(ctx)), ptr<const char>(a1(ctx)), a2(ctx));
    ret(ctx);
}
void s_strlcat_chk(CpuCtx *ctx) {
    if (a2(ctx) > a3(ctx)) chk_fail(ctx, "___strlcat_chk", a2(ctx), a3(ctx));
    ctx->rax = h_strlcat(ptr<char>(a0(ctx)), ptr<const char>(a1(ctx)), a2(ctx));
    ret(ctx);
}

/* void __stack_chk_fail(void) — noreturn. */
void s_stack_chk_fail(CpuCtx *ctx) { fatal(ctx, "___stack_chk_fail: canário de pilha corrompido (stack smashing)"); }

constexpr Entry kTable[] = {
    SC_WRAP("_memcpy", std::memcpy),
    SC_WRAP("_memmove", std::memmove),
    SC_WRAP("_memset", std::memset),
    SC_WRAP("_memcmp", std::memcmp),
    SC_WRAP("_memchr", h_memchr),
    SC_WRAP("_bzero", h_bzero),
    SC_WRAP("___bzero", h_bzero),
    SC_SHIM("_memset_pattern4", s_memset_pattern<4>),
    SC_SHIM("_memset_pattern8", s_memset_pattern<8>),
    SC_SHIM("_memset_pattern16", s_memset_pattern<16>),
    SC_WRAP("_strlen", std::strlen),
    SC_WRAP("_strnlen", ::strnlen),
    SC_WRAP("_strcmp", std::strcmp),
    SC_WRAP("_strncmp", std::strncmp),
    SC_WRAP("_strcasecmp", ::strcasecmp),
    SC_WRAP("_strncasecmp", ::strncasecmp),
    SC_WRAP("_strcoll", std::strcoll),
    SC_WRAP("_strcpy", std::strcpy),
    SC_WRAP("_strncpy", std::strncpy),
    SC_WRAP("_strlcpy", h_strlcpy),
    SC_WRAP("_strcat", std::strcat),
    SC_WRAP("_strncat", std::strncat),
    SC_WRAP("_strlcat", h_strlcat),
    SC_WRAP("_strchr", h_strchr),
    SC_WRAP("_strrchr", h_strrchr),
    SC_WRAP("_strstr", h_strstr),
    SC_WRAP("_strpbrk", h_strpbrk),
    SC_WRAP("_strspn", std::strspn),
    SC_WRAP("_strcspn", std::strcspn),
    SC_WRAP("_strtok", std::strtok),
    SC_WRAP("_strtok_r", ::strtok_r),
    SC_SHIM("_strdup", s_strdup),
    SC_SHIM("_strndup", s_strndup),
    SC_WRAP("_strtol", std::strtol),
    SC_WRAP("_strtoul", std::strtoul),
    SC_WRAP("_strtoll", std::strtoll),
    SC_WRAP("_strtoull", std::strtoull),
    SC_WRAP("_strtod", std::strtod),
    SC_WRAP("_strtof", std::strtof),
    SC_WRAP("_atoi", std::atoi),
    SC_WRAP("_atol", std::atol),
    SC_WRAP("_atoll", std::atoll),
    SC_WRAP("_atof", std::atof),
    SC_WRAP("_abs", h_abs),
    SC_WRAP("_labs", h_labs),
    SC_WRAP("_wcslen", std::wcslen),
    SC_WRAP("_wcscmp", std::wcscmp),
    SC_WRAP("_wcsncmp", std::wcsncmp),
    SC_WRAP("_wcscpy", std::wcscpy),
    SC_WRAP("_wcsncpy", std::wcsncpy),
    SC_WRAP("_wcscat", std::wcscat),
    SC_WRAP("_wcschr", h_wcschr),
    SC_WRAP("_wcsrchr", h_wcsrchr),
    SC_WRAP("_wcsstr", h_wcsstr),
    SC_WRAP("_wcstol", std::wcstol),
    SC_WRAP("_wcstoul", std::wcstoul),
    SC_WRAP("_wcstod", std::wcstod),
    SC_WRAP("_mbstowcs", std::mbstowcs),
    SC_WRAP("_wcstombs", std::wcstombs),
    SC_WRAP("_mbsrtowcs", std::mbsrtowcs),
    SC_WRAP("_wcsrtombs", std::wcsrtombs),
    SC_WRAP("_isalnum", h_isalnum),
    SC_WRAP("_isalpha", h_isalpha),
    SC_WRAP("_isdigit", h_isdigit),
    SC_WRAP("_isspace", h_isspace),
    SC_WRAP("_isupper", h_isupper),
    SC_WRAP("_islower", h_islower),
    SC_WRAP("_isxdigit", h_isxdigit),
    SC_WRAP("_isprint", h_isprint),
    SC_WRAP("_ispunct", h_ispunct),
    SC_WRAP("_iscntrl", h_iscntrl),
    SC_WRAP("_isgraph", h_isgraph),
    SC_WRAP("_tolower", h_tolower),
    SC_WRAP("_toupper", h_toupper),
    SC_WRAP("___maskrune", h_maskrune),
    SC_WRAP("___tolower", h_rune_tolower),
    SC_WRAP("___toupper", h_rune_toupper),
    SC_SHIM("___memcpy_chk", s_memcpy_chk),
    SC_SHIM("___memmove_chk", s_memmove_chk),
    SC_SHIM("___memset_chk", s_memset_chk),
    SC_SHIM("___strcpy_chk", s_strcpy_chk),
    SC_SHIM("___strncpy_chk", s_strncpy_chk),
    SC_SHIM("___strcat_chk", s_strcat_chk),
    SC_SHIM("___strncat_chk", s_strncat_chk),
    SC_SHIM("___strlcpy_chk", s_strlcpy_chk),
    SC_SHIM("___strlcat_chk", s_strlcat_chk),
    SC_SHIM("___stack_chk_fail", s_stack_chk_fail),
};

} // namespace

std::span<const Entry> table_mem_str() { return kTable; }

} // namespace sc_shim
