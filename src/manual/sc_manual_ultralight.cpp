// sc_manual_ultralight.cpp — backend Ultralight 1.4 (arm64) do EAWebKit cortado (D8). Ver o cabeçalho e
// out/ultralight_poc/INTEGRATION_REPORT.md.
//
// Convenções (iguais a sc_manual_sdl3.cpp): overrides `extern "C"`-like ScFn(CpuCtx*), argumentos SysV no
// CpuCtx, retorno em rax/xmm0, `ret` emulado (rsp += 8). Memória guest = memória host, então os objetos
// "EAWebKit" falsos (lib, View, JavascriptValue, iterador, allocator) são alocações host com vptr para
// vtables cujas entradas são slots sintéticos da faixa de dlsym (ScLoader::alloc_dlsym_slot +
// ScRuntime::register_dlsym_slot): o código levantado chama `call [vptr+off]` e cai numa função daqui.
//
// Fatos do binário (disassembly do SimCitysub, conferidos um a um — ver INTEGRATION_REPORT.md §2):
//   cEAWebKitWebView: +0x28 AutoRefCount<cTextureInstance>, +0x38 hash_map nome→cIWebViewJavaScriptCallback*,
//     +0x60 visível, +0x61 mouse dentro, +0x62 captura, +0x64/+0x68 w/h, +0xe0 listener de mensagens,
//     +0xe8 EA::WebKit::View*, +0xf0..+0x100 último mouse/mods, +0x104 RectT<int>{l,t,r,b} sujo,
//     +0x118/+0x138 eastl::string URL original/atual, +0x178 foco, +0x1e0 HW renderer, +0x1e8 bindings.
//   JavascriptValue: 0x20 B, args contíguos (InvokeJavaScriptCallback: add r14, 0x20).
//   EAWebKitLib vt: +0x20 GetAllocator, +0xd8/+0xe0 Create/DestroyJavascriptValue, +0xe8/+0xf0 *Array.
//   Allocator vt: +0x10 Malloc(size, flags, name), +0x18 MallocAligned(size, align, ofs, flags, name),
//     +0x20 Free(p, size).
//   View vt: +0x18 fim, +0x20 tick, +0x28/+0x30 SetURL(wchar/char), +0x38 GetURL → wchar_t*, +0x68 Refresh,
//     +0x80/+0x88 EvalJS(char*/wchar*, JSV* result), +0x90 BindJavascriptObject(name, IJSBoundObject*),
//     +0xa8 botão, +0xb0 MouseWheelEvent*{+0 int delta, +8 x, +0xc y, +0x18 mods}, +0xb8 teclado,
//     +0xc0 foco, +0x128 surface, +0x148 SetSize(IntSize por valor), +0x160 inspector, +0x168/+0x170 zoom.
//   LoadInfo: +0x28 tipo (1 início, 7 DOM pronto, 5/6 fim/falha) → LoadUpdate 0x1008a90b0.
//   CreateViewInfo: +0x10 View* (saída), +0x18 tipo (1/2 = janela), +0x1c/+0x1e x/y u16, +0x20/+0x22 w/h u16.
#include "sc_manual_ultralight.h"

#include <dirent.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <zlib.h>

#include <algorithm>
#include <atomic>
#include <chrono>
#include <cinttypes>
#include <cmath>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <fstream>
#include <iterator>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <unordered_map>
#include <unordered_set>
#include <utility>
#include <vector>

#include <AppCore/Platform.h>
#include <JavaScriptCore/JavaScript.h>
#include <Ultralight/Ultralight.h>

#include "sc_loader.h"
#include "sc_manual_sdl3.h"
#include "sc_runtime.h"

namespace {

namespace ul = ultralight;

constexpr uint64_t kImageBase = 0x100000000ull;

/* ---- endereços guest -------------------------------------------------------------------------------- */
constexpr uint64_t kLibInstance = 0x101154720;     /* gpEAWebkitLibInstance */
constexpr uint64_t kSViews = 0x1011550b0;          /* (anon)::sViews (fixed_vector<cEAWebKitWebView*>) */
constexpr uint64_t kNumViews = 0x10115519c;        /* (anon)::sNumEAWebKitViewInstances */
constexpr uint64_t kSViewsPush = 0x1008a7840;      /* vector<cEAWebKitWebView*>::push_back */
constexpr uint64_t kMessageServer = 0x10047d670;   /* SP::MessageServer() */
constexpr uint64_t kOpNew = 0x100004230;           /* operator new(size, char const*, int, unsigned, char const*, int) */
constexpr uint64_t kWebViewInit = 0x1008b4220;     /* SP::cWebView::Init(bool, bool) */
constexpr uint64_t kWebViewResize = 0x1008b46c0;   /* SP::cWebView::Resize(int, int) */
constexpr uint64_t kConvertScreenToLocal = 0x1008b5380; /* cWebView::ConvertScreenToLocal(float, float, float*, float*, float*) */
constexpr uint64_t kBindingsCtor = 0x1008aeab0;    /* cEAWebKitJavaScriptBindings(cEAWebKitWebView*) */
constexpr uint64_t kBindingsInit = 0x1008aeac0;
constexpr uint64_t kBindingsHasMethod = 0x1008aed20;  /* hasMethod(char const*) */
constexpr uint64_t kBindingsInvoke = 0x1008aed40;     /* invokeMethod(char const*, JSV* args, unsigned n, JSV* res) */
constexpr uint64_t kLoadUpdate = 0x1008a90b0;      /* cEAWebKitWebView::LoadUpdate(LoadInfo&) */
constexpr uint64_t kCreateView = 0x1008a9230;      /* cEAWebKitWebView::CreateView(CreateViewInfo&) */
constexpr uint64_t kDestroyView = 0x1008a9300;     /* cEAWebKitWebView::DestroyView(DestroyViewInfo&) */
constexpr uint64_t kRefGetJSValue = 0x1008aea00;   /* cWebViewJavaScriptValueRef::GetJSValue() */
constexpr uint64_t kStrAssignC = 0x100005a60;      /* eastl::string::operator=(char const*) */
constexpr uint64_t kStrAssign = 0x10004ad80;       /* eastl::string::operator=(eastl::string const&) */
constexpr uint64_t kStrCStr = 0x100005aa0;         /* eastl::string::c_str() */
/* cUIManager::Activate */
constexpr uint64_t kWebViewConfigCtor = 0x100c41cc0, kVec2Ctor = 0x10000c940, kSetLocation = 0x1008b5240;
constexpr uint64_t kSpApp = 0x10047d730, kSetFocusedWebView = 0x10089e940;
constexpr uint64_t kPropAutoRefCtor = 0x100006750, kPropAutoRefPP = 0x100006760, kPropAutoRefPtr = 0x100006660,
                   kPropAutoRefDtor = 0x100006830, kGetWebKitConfig = 0x1008a66c0;
constexpr uint64_t kConsolePtr = 0x1008a0110, kCheatManager = 0x10047d860, kSpRenderer = 0x10047d780;
constexpr uint32_t kMsgViewListener = 0x44edd9c;

/* overrides delegados (endereços iguais aos de sc_manual_sdl3.cpp) */
constexpr uint64_t A_InitWebKit = 0x1008a6170, A_ShutdownWebKit = 0x1008a6ad0, A_Init = 0x1008a75f0;
constexpr uint64_t A_UIActivate = 0x10089ff70;
constexpr uint64_t A_ImageUpdate = 0x1008a7ab0, A_InputUpdate = 0x1008a7d60, A_Resize = 0x1008a7fb0;
constexpr uint64_t A_SetZoom = 0x1008a8000, A_GetZoom = 0x1008a8060, A_ExecJsRef = 0x1008a82e0;
constexpr uint64_t A_OnChar = 0x1008a8380, A_OnFocus = 0x1008a8430, A_OnKeyDown = 0x1008a8470, A_OnKeyUp = 0x1008a84b0;
constexpr uint64_t A_OnMouseDown = 0x1008a84f0, A_OnMouseUp = 0x1008a8680, A_OnMouseMove = 0x1008a8730,
                   A_OnMouseLeave = 0x1008a88d0;
constexpr uint64_t A_LoadURL = 0x1008a8930, A_LoadFile = 0x1008a8970, A_GetURL = 0x1008a8d60, A_Refresh = 0x1008a8de0;
constexpr uint64_t A_ShowInspector = 0x1008a8e20, A_HideInspector = 0x1008a8e80, A_SetDebugRendering = 0x1008a9780;

/* ---- estado global ------------------------------------------------------------------------------- */
thread_local CpuCtx *t_ctx = nullptr; /* override/slot em execução (para callbacks do Ultralight → guest) */

struct CtxGuard {
    CpuCtx *prev;
    explicit CtxGuard(CpuCtx *c) : prev(t_ctx) { t_ctx = c; }
    ~CtxGuard() { t_ctx = prev; }
    CtxGuard(const CtxGuard &) = delete;
    CtxGuard &operator=(const CtxGuard &) = delete;
};

inline uint64_t img(const CpuCtx *ctx, uint64_t guest) {
    return reinterpret_cast<uint64_t>(ctx->image_base_host) + (guest - kImageBase);
}
template <class T>
inline T ld(uint64_t a) {
    T v;
    std::memcpy(&v, reinterpret_cast<const void *>(static_cast<uintptr_t>(a)), sizeof v);
    return v;
}
template <class T>
inline void st(uint64_t a, T v) {
    std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(a)), &v, sizeof v);
}
inline uint64_t hp(const void *p) { return reinterpret_cast<uint64_t>(p); }
inline void ret(CpuCtx *ctx) { ctx->rsp += 8; }
inline void ret_u64(CpuCtx *ctx, uint64_t v) {
    ctx->rax = v;
    ret(ctx);
}
inline void set_xmm0_f64(CpuCtx *ctx, double d) {
    std::memset(&ctx->xmm[0], 0, sizeof ctx->xmm[0]);
    std::memcpy(&ctx->xmm[0].f64[0], &d, sizeof d);
}
inline void set_xmm0_f32(CpuCtx *ctx, float f) {
    std::memset(&ctx->xmm[0], 0, sizeof ctx->xmm[0]);
    ctx->xmm[0].f32[0] = f;
}
inline uint64_t vfn(uint64_t obj, uint32_t off) { return ld<uint64_t>(ld<uint64_t>(obj) + off); }

/* Chamadas guest a partir de host: estruturas na pilha guest abaixo do rsp de entrada; rsp ≡ 0 (mod 16)
 * antes do push do sentinela. Aninhável (callbacks JS → invokeMethod dentro de um override). */
class GCall {
public:
    explicit GCall(CpuCtx *ctx) : ctx_(ctx), saved_(ctx->rsp) { ctx_->rsp = (ctx_->rsp - 8) & ~uint64_t(15); }
    ~GCall() { ctx_->rsp = saved_; }
    GCall(const GCall &) = delete;
    GCall &operator=(const GCall &) = delete;
    uint64_t alloc(size_t n) {
        ctx_->rsp -= (n + 15) & ~size_t(15);
        std::memset(reinterpret_cast<void *>(static_cast<uintptr_t>(ctx_->rsp)), 0, n);
        return ctx_->rsp;
    }
    uint64_t call(uint64_t fn, uint64_t a0 = 0, uint64_t a1 = 0, uint64_t a2 = 0, uint64_t a3 = 0, uint64_t a4 = 0,
                  uint64_t a5 = 0) {
        ctx_->rdi = a0;
        ctx_->rsi = a1;
        ctx_->rdx = a2;
        ctx_->rcx = a3;
        ctx_->r8 = a4;
        ctx_->r9 = a5;
        ctx_->rax = 0;
        const uint64_t sp = ctx_->rsp;
        sc_call_guest(ctx_, fn);
        if (ctx_->rsp != sp) {
            std::fprintf(stderr, "sc: ultralight: pilha guest desequilibrada após 0x%" PRIx64 "\n",
                         fn - (reinterpret_cast<uint64_t>(ctx_->image_base_host) - kImageBase));
            std::abort();
        }
        return ctx_->rax;
    }
    uint64_t callf2(uint64_t fn, float f0, float f1, uint64_t a0 = 0, uint64_t a1 = 0, uint64_t a2 = 0, uint64_t a3 = 0) {
        std::memset(&ctx_->xmm[0], 0, sizeof ctx_->xmm[0]);
        std::memset(&ctx_->xmm[1], 0, sizeof ctx_->xmm[1]);
        ctx_->xmm[0].f32[0] = f0;
        ctx_->xmm[1].f32[0] = f1;
        ctx_->rdi = a0;
        ctx_->rsi = a1;
        ctx_->rdx = a2;
        ctx_->rcx = a3;
        ctx_->rax = 2;
        const uint64_t sp = ctx_->rsp;
        sc_call_guest(ctx_, fn);
        if (ctx_->rsp != sp) std::abort();
        return ctx_->rax;
    }

private:
    CpuCtx *ctx_;
    uint64_t saved_;
};

/* ---- log ---------------------------------------------------------------------------------------- */
const auto g_t0 = std::chrono::steady_clock::now();
double now_ms() { return std::chrono::duration<double, std::milli>(std::chrono::steady_clock::now() - g_t0).count(); }

struct LogFile {
    FILE *f = nullptr;
    uint64_t lines = 0, limit = 200000;
    void open(const std::string &dir, const char *name) {
        if (dir.empty()) return;
        f = std::fopen((dir + "/" + name).c_str(), "w");
    }
    void line(const std::string &s) {
        if (!f) return;
        if (++lines > limit) {
            if (lines == limit + 1) std::fprintf(f, "... (limite de %" PRIu64 " linhas)\n", limit);
            return;
        }
        std::fprintf(f, "[%10.1f] %s\n", now_ms(), s.c_str());
        std::fflush(f);
    }
    void close() {
        if (f) std::fclose(f);
        f = nullptr;
    }
};

std::string fmt(const char *f, ...) __attribute__((format(printf, 1, 2)));
std::string fmt(const char *f, ...) {
    char buf[1024];
    va_list ap;
    va_start(ap, f);
    std::vsnprintf(buf, sizeof buf, f, ap);
    va_end(ap);
    return buf;
}

/* ---- UTF ---------------------------------------------------------------------------------------- */
std::string u16_to_u8(const char16_t *s, size_t n) {
    std::string o;
    o.reserve(n);
    for (size_t i = 0; i < n; ++i) {
        uint32_t c = s[i];
        if (c >= 0xD800 && c <= 0xDBFF && i + 1 < n && s[i + 1] >= 0xDC00 && s[i + 1] <= 0xDFFF) {
            c = 0x10000 + ((c - 0xD800) << 10) + (uint32_t(s[i + 1]) - 0xDC00);
            ++i;
        }
        if (c < 0x80) {
            o += char(c);
        } else if (c < 0x800) {
            o += char(0xC0 | (c >> 6));
            o += char(0x80 | (c & 0x3F));
        } else if (c < 0x10000) {
            o += char(0xE0 | (c >> 12));
            o += char(0x80 | ((c >> 6) & 0x3F));
            o += char(0x80 | (c & 0x3F));
        } else {
            o += char(0xF0 | (c >> 18));
            o += char(0x80 | ((c >> 12) & 0x3F));
            o += char(0x80 | ((c >> 6) & 0x3F));
            o += char(0x80 | (c & 0x3F));
        }
    }
    return o;
}
std::u16string u8_to_u16(const std::string &s) {
    std::u16string o;
    o.reserve(s.size());
    for (size_t i = 0; i < s.size();) {
        uint32_t c = uint8_t(s[i]);
        int n = c < 0x80 ? 0 : c < 0xE0 ? 1 : c < 0xF0 ? 2 : 3;
        if (n == 1) c &= 0x1F;
        if (n == 2) c &= 0x0F;
        if (n == 3) c &= 0x07;
        ++i;
        for (int k = 0; k < n && i < s.size(); ++k, ++i) c = (c << 6) | (uint8_t(s[i]) & 0x3F);
        if (c >= 0x10000) {
            c -= 0x10000;
            o += char16_t(0xD800 + (c >> 10));
            o += char16_t(0xDC00 + (c & 0x3FF));
        } else {
            o += char16_t(c);
        }
    }
    return o;
}
std::u16string guest_u16(uint64_t p, size_t max = 1 << 20) {
    std::u16string o;
    if (!p) return o;
    for (size_t i = 0; i < max; ++i) {
        const char16_t c = ld<char16_t>(p + 2 * i);
        if (!c) break;
        o += c;
    }
    return o;
}
std::string guest_cstr(uint64_t p, size_t max = 1 << 20) {
    std::string o;
    if (!p) return o;
    for (size_t i = 0; i < max; ++i) {
        const char c = ld<char>(p + i);
        if (!c) break;
        o += c;
    }
    return o;
}
std::string lower(std::string s) {
    for (auto &c : s) c = char(std::tolower(uint8_t(c)));
    return s;
}
std::string hex8(uint32_t v) { return fmt("%08X", v); }
std::string json_escape(const std::string &s) {
    std::string o;
    for (unsigned char c : s) {
        if (c == '"' || c == '\\') {
            o += '\\';
            o += char(c);
        } else if (c == '\n') {
            o += "\\n";
        } else if (c == '\r') {
            o += "\\r";
        } else if (c == '\t') {
            o += "\\t";
        } else if (c < 0x20) {
            o += fmt("\\u%04x", c);
        } else {
            o += char(c);
        }
    }
    return o;
}
std::string ul_str(const ul::String &s) {
    const ul::String8 &u = s.utf8();
    return std::string(u.data(), u.length());
}
std::string js_str(JSStringRef s) {
    if (!s) return {};
    return u16_to_u8(reinterpret_cast<const char16_t *>(JSStringGetCharactersPtr(s)), JSStringGetLength(s));
}

/* ---- DBPF v3 + RefPack (portado de out/ultralight_poc/poc_scui.cpp) ------------------------------- */
uint32_t fnv1(const std::string &s) {
    uint32_t h = 0x811C9DC5u;
    for (unsigned char c : s) {
        h *= 0x01000193u;
        h ^= c;
    }
    return h;
}

bool refpack_decompress(const uint8_t *src, size_t n, std::vector<uint8_t> &out) {
    if (n < 5 || src[1] != 0xFB) return false;
    size_t p = 2;
    const int w = (src[0] & 0x80) ? 4 : 3;
    if (src[0] & 0x01) p += size_t(w);
    uint32_t size = 0;
    for (int i = 0; i < w; i++) size = (size << 8) | src[p++];
    out.clear();
    out.reserve(size);
    auto copy_lit = [&](size_t k) {
        if (p + k > n) return false;
        out.insert(out.end(), src + p, src + p + k);
        p += k;
        return true;
    };
    while (p < n) {
        const uint8_t c0 = src[p];
        size_t lit, cnt, off;
        if (c0 < 0x80) {
            if (p + 2 > n) return false;
            const uint8_t c1 = src[p + 1];
            p += 2;
            lit = c0 & 3;
            cnt = size_t((c0 & 0x1C) >> 2) + 3;
            off = size_t((c0 & 0x60) << 3) + c1 + 1;
        } else if (c0 < 0xC0) {
            if (p + 3 > n) return false;
            const uint8_t c1 = src[p + 1], c2 = src[p + 2];
            p += 3;
            lit = (c1 >> 6) & 3;
            cnt = size_t(c0 & 0x3F) + 4;
            off = (size_t(c1 & 0x3F) << 8) + c2 + 1;
        } else if (c0 < 0xE0) {
            if (p + 4 > n) return false;
            const uint8_t c1 = src[p + 1], c2 = src[p + 2], c3 = src[p + 3];
            p += 4;
            lit = c0 & 3;
            cnt = (size_t(c0 & 0x0C) << 6) + c3 + 5;
            off = (size_t(c0 & 0x10) << 12) + (size_t(c1) << 8) + c2 + 1;
        } else if (c0 < 0xFC) {
            p += 1;
            if (!copy_lit(size_t((c0 & 0x1F) << 2) + 4)) return false;
            continue;
        } else {
            p += 1;
            if (!copy_lit(c0 & 3)) return false;
            break;
        }
        if (!copy_lit(lit)) return false;
        if (off > out.size()) return false;
        const size_t start = out.size() - off;
        for (size_t i = 0; i < cnt; i++) out.push_back(out[start + i]);
    }
    return out.size() == size;
}

struct Rec {
    uint32_t type, group, inst;
    uint64_t off;
    uint32_t csize, dsize;
    uint16_t comp;
    int pkg;
};

struct Packages {
    std::vector<std::string> names;
    std::vector<int> fds;
    std::unordered_map<uint64_t, std::vector<Rec>> by_ti; /* (type<<32|inst) */

    bool add(const std::string &path) {
        const int fd = ::open(path.c_str(), O_RDONLY);
        if (fd < 0) return false;
        uint8_t h[96];
        if (::pread(fd, h, 96, 0) != 96 || std::memcmp(h, "DBPF", 4) != 0) return ::close(fd), false;
        uint32_t major, count, isize;
        uint64_t ioff;
        std::memcpy(&major, h + 4, 4);
        std::memcpy(&count, h + 0x24, 4);
        std::memcpy(&isize, h + 0x2C, 4);
        std::memcpy(&ioff, h + 0x40, 8);
        if (major != 3) return ::close(fd), false;
        std::vector<uint8_t> idx(isize);
        if (::pread(fd, idx.data(), isize, off_t(ioff)) != ssize_t(isize)) return ::close(fd), false;
        auto u32 = [&](size_t &p) {
            uint32_t v = 0;
            if (p + 4 <= idx.size()) std::memcpy(&v, idx.data() + p, 4);
            p += 4;
            return v;
        };
        size_t p = 0;
        const uint32_t flags = u32(p);
        uint32_t ct = 0, cg = 0, ch = 0;
        if (flags & 1) ct = u32(p);
        if (flags & 2) cg = u32(p);
        if (flags & 4) ch = u32(p);
        (void)ch;
        const int pk = int(names.size());
        for (uint32_t i = 0; i < count && p < idx.size(); i++) {
            Rec r{};
            r.type = (flags & 1) ? ct : u32(p);
            r.group = (flags & 2) ? cg : u32(p);
            if (!(flags & 4)) (void)u32(p);
            r.inst = u32(p);
            r.off = u32(p);
            r.csize = u32(p) & 0x7FFFFFFF;
            r.dsize = u32(p);
            uint16_t comp = 0;
            if (p + 2 <= idx.size()) std::memcpy(&comp, idx.data() + p, 2);
            p += 4;
            r.comp = comp;
            r.pkg = pk;
            by_ti[(uint64_t(r.type) << 32) | r.inst].push_back(r);
        }
        names.push_back(path.substr(path.find_last_of('/') + 1));
        fds.push_back(fd);
        return true;
    }

    const Rec *find(uint32_t type, uint32_t inst, const std::vector<uint32_t> &gpref) const {
        auto it = by_ti.find((uint64_t(type) << 32) | inst);
        if (it == by_ti.end() || it->second.empty()) return nullptr;
        const Rec *best = nullptr;
        size_t bestrank = SIZE_MAX;
        for (auto &r : it->second) { /* grupo pela preferência, depois pacote na ordem de abertura */
            size_t rank = size_t(std::find(gpref.begin(), gpref.end(), r.group) - gpref.begin());
            rank = rank * 4096 + size_t(r.pkg);
            if (rank < bestrank) {
                bestrank = rank;
                best = &r;
            }
        }
        return best;
    }

    bool read(const Rec &r, std::vector<uint8_t> &out, std::string *codec = nullptr) const {
        std::vector<uint8_t> raw(r.csize);
        if (::pread(fds[size_t(r.pkg)], raw.data(), r.csize, off_t(r.off)) != ssize_t(r.csize)) return false;
        if (r.csize >= 2 && raw[1] == 0xFB && r.comp != 0) {
            if (codec) *codec = "refpack";
            return refpack_decompress(raw.data(), raw.size(), out);
        }
        if (r.csize >= 2 && raw[0] == 0x78 && r.csize != r.dsize) {
            if (codec) *codec = "zlib";
            out.resize(r.dsize);
            uLongf dl = r.dsize;
            return uncompress(out.data(), &dl, raw.data(), raw.size()) == Z_OK && dl == r.dsize;
        }
        if (codec) *codec = "none";
        out = std::move(raw);
        return true;
    }
};

constexpr uint32_t T_HTML = 0xDD6233D6, T_JS = 0x67771F5C, T_CSS = 0x2C978DB6, T_PNG = 0x2F7D0004, T_TTF = 0x276CA4B9;
constexpr uint32_t T_GIF = 0x2F7D0007, T_JPG = 0x3F8662EA; /* loadingBar.gif, ajax-loader.gif, Credits_Background.jpg... */
constexpr uint32_t G_PACKED = 0x40464200, G_LAYOUT = 0x0B074E5A, G_FONTS = 0x0CE7480E;
constexpr uint32_t T_LOCALE_JSON = 0x0A98EAF0, G_LOCALE = 0x02FABF01;

const char *ext_for_type(uint32_t t) {
    switch (t) {
    case T_HTML: return "html";
    case T_JS: return "js";
    case T_CSS: return "css";
    case T_PNG: return "png";
    case T_GIF: return "gif";
    case T_JPG: return "jpg";
    case T_TTF: return "ttf";
    case T_LOCALE_JSON: return "json";
    default: return "bin";
    }
}

struct Resolved {
    bool ok = false, sdk_res = false;
    std::string sdk_path;
    Rec rec{};
    std::string mime, why;
};

struct State; /* fwd */

/* ---- views ---------------------------------------------------------------------------------------- */
struct ViewState {
    uint64_t guest_this = 0; /* SP::cEAWebKitWebView* */
    uint64_t fake_view = 0;  /* EA::WebKit::View falso (+0xe8) */
    uint64_t bindings = 0;   /* cEAWebKitJavaScriptBindings* (IJSBoundObject) */
    std::string bind_name = "Client";
    ul::RefPtr<ul::View> view;
    bool alive = true, is_child = false;
    uint32_t gen = 0; /* incrementa a cada window object novo (invalida funções JS guardadas) */
    float zoom = 1.0f;
    bool ui_capture = false;
    std::string url_game; /* último URL no formato do jogo (game://...) */
    std::vector<int> pending_load;
    bool close_requested = false, close_sent = false; /* window.close() → DestroyView no próximo pump */
    uint64_t id = 0;
};
using ViewRef = std::shared_ptr<ViewState>;

/* ---- JavascriptValue ---------------------------------------------------------------------------- */
/* EA::WebKit::JavascriptValue::GetType (vt+0x10), conferido no binário: 2 → vt+0x40/0x48/0x58 (número),
 * 3 → vt+0x68 (bool), 4 → vt+0x78 (string), 5 → vt+0xb0 (array), 7 → vt+0xe0 (Call). */
enum : int { kUndef = 0, kNull = 1, kNum = 2, kBool = 3, kStr = 4, kArr = 5, kObj = 6, kFunc = 7 };

struct JsNode {
    int rc = 0;
    int type = kUndef;
    double num = 0;
    bool b = false;
    std::u16string str;
    std::vector<JsNode *> arr;
    std::vector<std::pair<std::u16string, JsNode *>> props;
    JSObjectRef fn = nullptr;
    ViewRef owner;
    uint32_t gen = 0;
    size_t iter_idx = 0;
    uint64_t iter_obj = 0; /* iterador guest (vptr, node) */
    uint64_t iter_val = 0; /* JSV interno do iterador */
};

void node_ref(JsNode *n) {
    if (n) ++n->rc;
}
void node_unref(JsNode *n);

JsNode *node_new(int type) {
    auto *n = new JsNode;
    n->type = type;
    return n;
}

struct State {
    bool enabled = false;
    ScUltralightConfig cfg;
    ScLoader *loader = nullptr;
    ScRuntime *rt = nullptr;
    ScUltralightStats stats;
    std::mutex mx;

    Packages pk;
    LogFile L_client, L_console, L_events, L_fs, L_ul, L_slots;

    ul::RefPtr<ul::Renderer> renderer;
    std::unordered_map<uint64_t, ViewRef> by_this, by_fake;
    std::unordered_map<ul::View *, ViewRef> by_ul;
    std::vector<ViewRef> all; /* ordem de criação (inclui mortas até o fim) */
    uint64_t next_id = 1;
    double last_pump_ms = -1e9, last_snapshot_ms = 0;
    bool in_pump = false;

    /* objetos falsos */
    uint64_t lib_obj = 0, alloc_obj = 0;
    uint64_t vt_lib = 0, vt_view = 0, vt_jsv = 0, vt_iter = 0, vt_alloc = 0;
    std::unordered_set<uint64_t> jsvs; /* JSVs vivos criados aqui */
    std::unordered_map<uint64_t, uint32_t> jsv_arrays; /* base → n */
    std::map<std::string, uint64_t> call_counts;
    std::map<std::string, uint64_t> unknown_slots;
    std::set<std::string> logged_once;
    std::string inject_src;
};
State &S() {
    static State *s = new State; /* nunca destruído (dylibs do Ultralight podem descarregar antes) */
    return *s;
}

void log_once(const std::string &key, const std::string &msg) {
    State &s = S();
    if (!s.logged_once.insert(key).second) return;
    s.L_events.line(msg);
    if (s.cfg.verbose) std::fprintf(stderr, "sc: ultralight: %s\n", msg.c_str());
}

void node_free_children(JsNode *n) {
    for (auto *c : n->arr) node_unref(c);
    n->arr.clear();
    for (auto &kv : n->props) node_unref(kv.second);
    n->props.clear();
}

void node_unref(JsNode *n) {
    if (!n || --n->rc > 0) return;
    node_free_children(n);
    if (n->fn && n->owner && n->owner->alive && n->owner->view && n->gen == n->owner->gen) {
        ul::RefPtr<ul::JSContext> lk = n->owner->view->LockJSContext();
        JSValueUnprotect(lk->ctx(), n->fn);
    }
    if (n->iter_val) {
        S().jsvs.erase(n->iter_val);
        JsNode *v = reinterpret_cast<JsNode *>(ld<uint64_t>(n->iter_val + 8));
        std::free(reinterpret_cast<void *>(n->iter_val));
        node_unref(v);
    }
    if (n->iter_obj) std::free(reinterpret_cast<void *>(n->iter_obj));
    delete n;
}

/* JSV = { vptr, JsNode*, pad, pad } */
inline bool is_jsv(uint64_t p) { return p && S().jsvs.count(p); }
inline JsNode *jsv_node(uint64_t p) { return is_jsv(p) ? reinterpret_cast<JsNode *>(ld<uint64_t>(p + 8)) : nullptr; }
void jsv_set(uint64_t p, JsNode *n) { /* toma uma referência nova de n */
    if (!is_jsv(p)) return;
    node_ref(n);
    JsNode *old = reinterpret_cast<JsNode *>(ld<uint64_t>(p + 8));
    st<uint64_t>(p + 8, hp(n));
    node_unref(old);
}
void jsv_init(uint64_t p) {
    st<uint64_t>(p, S().vt_jsv);
    JsNode *n = node_new(kUndef);
    node_ref(n);
    st<uint64_t>(p + 8, hp(n));
    st<uint64_t>(p + 16, 0);
    st<uint64_t>(p + 24, 0x5355'4C4A'5356ull); /* marca "JSV" */
    S().jsvs.insert(p);
}
void jsv_fini(uint64_t p) {
    if (!is_jsv(p)) return;
    JsNode *n = reinterpret_cast<JsNode *>(ld<uint64_t>(p + 8));
    S().jsvs.erase(p);
    st<uint64_t>(p + 8, 0);
    node_unref(n);
}
uint64_t jsv_alloc() {
    auto p = hp(std::calloc(1, 0x20));
    jsv_init(p);
    return p;
}
void jsv_free(uint64_t p) {
    if (!is_jsv(p)) return;
    jsv_fini(p);
    std::free(reinterpret_cast<void *>(p));
}
uint64_t jsv_alloc_array(uint32_t n) {
    auto p = hp(std::calloc(std::max<uint32_t>(n, 1), 0x20));
    for (uint32_t i = 0; i < n; ++i) jsv_init(p + 0x20ull * i);
    S().jsv_arrays[p] = n;
    return p;
}
void jsv_free_array(uint64_t p) {
    auto it = S().jsv_arrays.find(p);
    if (it == S().jsv_arrays.end()) return;
    for (uint32_t i = 0; i < it->second; ++i) jsv_fini(p + 0x20ull * i);
    S().jsv_arrays.erase(it);
    std::free(reinterpret_cast<void *>(p));
}

/* ---- conversões JS ↔ nó ------------------------------------------------------------------------ */
JsNode *js_to_node(JSContextRef c, JSValueRef v, const ViewRef &owner, int depth = 0) {
    if (!v || JSValueIsUndefined(c, v)) return node_new(kUndef);
    if (JSValueIsNull(c, v)) return node_new(kNull);
    if (JSValueIsBoolean(c, v)) {
        JsNode *n = node_new(kBool);
        n->b = JSValueToBoolean(c, v);
        return n;
    }
    if (JSValueIsNumber(c, v)) {
        JsNode *n = node_new(kNum);
        n->num = JSValueToNumber(c, v, nullptr);
        return n;
    }
    if (JSValueIsString(c, v)) {
        JsNode *n = node_new(kStr);
        JSStringRef s = JSValueToStringCopy(c, v, nullptr);
        if (s) {
            n->str.assign(reinterpret_cast<const char16_t *>(JSStringGetCharactersPtr(s)), JSStringGetLength(s));
            JSStringRelease(s);
        }
        return n;
    }
    if (!JSValueIsObject(c, v) || depth > 24) return node_new(kUndef);
    JSObjectRef o = JSValueToObject(c, v, nullptr);
    if (!o) return node_new(kUndef);
    if (JSObjectIsFunction(c, o)) {
        JsNode *n = node_new(kFunc);
        JSValueProtect(c, o);
        n->fn = o;
        n->owner = owner;
        n->gen = owner ? owner->gen : 0;
        return n;
    }
    if (JSValueIsArray(c, v)) {
        JsNode *n = node_new(kArr);
        JSStringRef ln = JSStringCreateWithUTF8CString("length");
        const double len = JSValueToNumber(c, JSObjectGetProperty(c, o, ln, nullptr), nullptr);
        JSStringRelease(ln);
        const unsigned cnt = (len > 0 && len < 1e6) ? unsigned(len) : 0;
        for (unsigned i = 0; i < cnt; ++i) {
            JsNode *e = js_to_node(c, JSObjectGetPropertyAtIndex(c, o, i, nullptr), owner, depth + 1);
            node_ref(e);
            n->arr.push_back(e);
        }
        return n;
    }
    JsNode *n = node_new(kObj);
    JSPropertyNameArrayRef names = JSObjectCopyPropertyNames(c, o);
    const size_t cnt = JSPropertyNameArrayGetCount(names);
    for (size_t i = 0; i < cnt; ++i) {
        JSStringRef k = JSPropertyNameArrayGetNameAtIndex(names, i);
        JsNode *e = js_to_node(c, JSObjectGetProperty(c, o, k, nullptr), owner, depth + 1);
        node_ref(e);
        n->props.emplace_back(std::u16string(reinterpret_cast<const char16_t *>(JSStringGetCharactersPtr(k)), JSStringGetLength(k)),
                              e);
    }
    JSPropertyNameArrayRelease(names);
    return n;
}

JSValueRef node_to_js(JSContextRef c, const JsNode *n, const ViewRef &owner, int depth = 0) {
    if (!n || depth > 32) return JSValueMakeUndefined(c);
    switch (n->type) {
    case kNull: return JSValueMakeNull(c);
    case kBool: return JSValueMakeBoolean(c, n->b);
    case kNum: return JSValueMakeNumber(c, n->num);
    case kStr: {
        JSStringRef s = JSStringCreateWithCharacters(reinterpret_cast<const JSChar *>(n->str.data()), n->str.size());
        JSValueRef v = JSValueMakeString(c, s);
        JSStringRelease(s);
        return v;
    }
    case kArr: {
        std::vector<JSValueRef> el;
        el.reserve(n->arr.size());
        for (auto *e : n->arr) el.push_back(node_to_js(c, e, owner, depth + 1));
        return JSObjectMakeArray(c, el.size(), el.data(), nullptr);
    }
    case kObj: {
        JSObjectRef o = JSObjectMake(c, nullptr, nullptr);
        for (auto &kv : n->props) {
            JSStringRef k = JSStringCreateWithCharacters(reinterpret_cast<const JSChar *>(kv.first.data()), kv.first.size());
            JSObjectSetProperty(c, o, k, node_to_js(c, kv.second, owner, depth + 1), kJSPropertyAttributeNone, nullptr);
            JSStringRelease(k);
        }
        return o;
    }
    case kFunc:
        if (n->fn && n->owner && n->owner == owner && n->gen == owner->gen) return n->fn;
        return JSValueMakeUndefined(c);
    default: return JSValueMakeUndefined(c);
    }
}

/* "Mensagem (arquivo:linha)\n stack" de uma exceção JS */
std::string js_exc_text(JSContextRef c, JSValueRef exc) {
    std::string o;
    if (JSStringRef s = JSValueToStringCopy(c, exc, nullptr)) {
        o = js_str(s);
        JSStringRelease(s);
    }
    if (JSValueIsObject(c, exc)) {
        JSObjectRef eo = JSValueToObject(c, exc, nullptr);
        for (const char *k : {"sourceURL", "line", "stack"}) {
            JSStringRef kn = JSStringCreateWithUTF8CString(k);
            JSValueRef v = JSObjectGetProperty(c, eo, kn, nullptr);
            JSStringRelease(kn);
            if (!v || JSValueIsUndefined(c, v)) continue;
            if (JSStringRef vs = JSValueToStringCopy(c, v, nullptr)) {
                std::string t = js_str(vs);
                JSStringRelease(vs);
                if (t.size() > 600) t = t.substr(0, 600) + "...";
                o += std::string(" | ") + k + "=" + t;
            }
        }
    }
    return o;
}

std::string node_json(const JsNode *n, int depth = 0) {
    if (!n) return "<null>";
    if (depth > 8) return "...";
    switch (n->type) {
    case kUndef: return "undefined";
    case kNull: return "null";
    case kBool: return n->b ? "true" : "false";
    case kNum: {
        if (std::isfinite(n->num) && n->num == std::floor(n->num) && std::fabs(n->num) < 1e15) return fmt("%lld", (long long)n->num);
        return fmt("%.17g", n->num);
    }
    case kStr: {
        std::string s = u16_to_u8(n->str.data(), n->str.size());
        if (s.size() > 400) s = s.substr(0, 400) + "...";
        return "\"" + json_escape(s) + "\"";
    }
    case kArr: {
        std::string o = "[";
        for (size_t i = 0; i < n->arr.size(); ++i) {
            if (i) o += ",";
            if (i >= 24) {
                o += fmt("...(%zu)", n->arr.size());
                break;
            }
            o += node_json(n->arr[i], depth + 1);
        }
        return o + "]";
    }
    case kObj: {
        std::string o = "{";
        for (size_t i = 0; i < n->props.size(); ++i) {
            if (i) o += ",";
            if (i >= 24) {
                o += fmt("...(%zu)", n->props.size());
                break;
            }
            o += "\"" + json_escape(u16_to_u8(n->props[i].first.data(), n->props[i].first.size())) + "\":" +
                 node_json(n->props[i].second, depth + 1);
        }
        return o + "}";
    }
    case kFunc: return "<function>";
    default: return "?";
    }
}

/* ---- FileSystem/fonts/logger do Ultralight ---------------------------------------------------- */
class PkgFS : public ul::FileSystem {
public:
    std::string sdk_res_dir;
    std::mutex mx;
    std::map<std::string, Resolved> cache;

    static std::string normalize(std::string p) {
        if (p.rfind("file:///", 0) == 0)
            p = p.substr(8);
        else if (p.rfind("file://", 0) == 0)
            p = p.substr(7);
        const auto q = p.find_first_of("?#");
        if (q != std::string::npos) p = p.substr(0, q);
        std::string o;
        for (size_t i = 0; i < p.size(); i++) {
            if (p[i] == '%' && i + 2 < p.size() && std::isxdigit(uint8_t(p[i + 1])) && std::isxdigit(uint8_t(p[i + 2]))) {
                o += char(std::stoi(p.substr(i + 1, 2), nullptr, 16));
                i += 2;
            } else {
                o += (p[i] == '\\' ? '/' : p[i]);
            }
        }
        while (!o.empty() && o[0] == '/') o.erase(0, 1);
        return o;
    }

    Resolved resolve(const std::string &raw) {
        const std::string p = normalize(raw);
        {
            std::lock_guard<std::mutex> lk(mx);
            auto it = cache.find(p);
            if (it != cache.end()) return it->second;
        }
        Resolved r;
        const auto slash = p.find_last_of('/');
        const std::string base = slash == std::string::npos ? p : p.substr(slash + 1);
        const Packages &pk = S().pk;
        if (base == "icudt67l.dat" || base == "cacert.pem") {
            r.ok = true;
            r.sdk_res = true;
            r.sdk_path = sdk_res_dir + "/" + base;
            r.mime = "application/octet-stream";
            r.why = "sdk resource";
        } else if (p.rfind("_tgi/", 0) == 0 && std::count(p.begin(), p.end(), '/') == 3 && p.size() >= 31 &&
                   std::all_of(p.begin() + 5, p.begin() + 31, [](char c) { return std::isxdigit(uint8_t(c)) || c == '/'; })) {
            /* _tgi/TTTTTTTT/GGGGGGGG/IIIIIIII.ext (acesso direto por TGI) */
            const uint32_t t = uint32_t(std::stoul(p.substr(5, 8), nullptr, 16));
            const uint32_t g = uint32_t(std::stoul(p.substr(14, 8), nullptr, 16));
            const uint32_t i = uint32_t(std::stoul(p.substr(23, 8), nullptr, 16));
            if (const Rec *rec = pk.find(t, i, {g})) {
                r.ok = true;
                r.rec = *rec;
                r.why = rec->group == g ? "tgi direto" : "tgi (grupo " + hex8(rec->group) + ")";
            } else {
                r.why = "tgi ausente";
            }
        } else if (unsigned rg = 0, ri = 0, rt = 0;
                   std::sscanf(lower(base).c_str(), "0x%x!0x%x.0x%x", &rg, &ri, &rt) == 3) {
            /* [resource/]0xG!0xI.0xT (URL relativa ao formato game://localhost/resource/...) */
            {
                if (const Rec *rec = pk.find(rt, ri, {rg})) {
                    r.ok = true;
                    r.rec = *rec;
                    r.why = "resource tgi";
                }
            }
            if (!r.ok) r.why = "resource tgi ausente";
        } else {
            const auto dot = base.find_last_of('.');
            std::string stem = dot == std::string::npos ? base : base.substr(0, dot);
            /* "Grupo!Instância.ext" (chave de recurso por nome, ex.: <script src="DataBindings!Garbage.js"> do
             * SimCity Global UI 312D90C8.html): grupo = FNV-1(lower(grupo)) com o bit 31 ligado (DataBindings →
             * 0x8792243B no SimCity_Game.package), instância = FNV-1(lower(instância)). Sem isto as 41 DataBindings
             * (simcity.Garbage, simcity.Roads...) nunca carregavam e o update da região lançava exceção antes de
             * PostGameCommand("uiLoaded"): a tela de loading nunca fechava. */
            std::vector<uint32_t> named_groups;
            if (const auto bang = stem.find('!'); bang != std::string::npos && bang > 0) {
                const uint32_t gh = fnv1(lower(stem.substr(0, bang)));
                named_groups = {gh | 0x80000000u, gh};
                stem = stem.substr(bang + 1);
            }
            const std::string ext = dot == std::string::npos ? "" : lower(base.substr(dot + 1));
            uint32_t t = 0;
            if (ext == "html" || ext == "htm")
                t = T_HTML;
            else if (ext == "js" || ext == "json")
                t = T_JS;
            else if (ext == "css")
                t = T_CSS;
            else if (ext == "png")
                t = T_PNG;
            else if (ext == "gif")
                t = T_GIF;
            else if (ext == "jpg" || ext == "jpeg")
                t = T_JPG;
            else if (ext == "ttf" || ext == "otf")
                t = T_TTF;
            if (t) {
                /* nome "0x<hex>" (ex.: Locale/en-us/0x22298220.json) é a própria instância */
                const std::string ls = lower(stem);
                const bool hexname = ls.size() > 2 && ls.size() <= 10 && ls.rfind("0x", 0) == 0 &&
                                     std::all_of(ls.begin() + 2, ls.end(), [](char ch) { return std::isxdigit(uint8_t(ch)) != 0; });
                const uint32_t inst = hexname ? uint32_t(std::stoul(ls.substr(2), nullptr, 16)) : fnv1(ls);
                std::vector<uint32_t> gp = {G_PACKED, 0u, G_LAYOUT, G_FONTS};
                const std::string lp = lower(p);
                if (lp.rfind("layouts/", 0) == 0 || lp.find("/layouts/") != std::string::npos) gp = {G_LAYOUT, G_PACKED, 0u};
                if (ext == "json" && lp.find("locale/") != std::string::npos) {
                    t = T_LOCALE_JSON;
                    gp = {G_LOCALE};
                }
                if (!named_groups.empty()) gp = named_groups;
                if (const Rec *rec = pk.find(t, inst, gp)) {
                    r.ok = true;
                    r.rec = *rec;
                    r.why = "fnv1(\"" + lower(stem) + "\")";
                } else {
                    r.why = "fnv1(\"" + lower(stem) + "\")=0x" + hex8(inst) + " type 0x" + hex8(t) + " ausente";
                }
            } else {
                r.why = "extensão sem tipo DBPF";
            }
        }
        if (r.ok && !r.sdk_res) {
            switch (r.rec.type) {
            case T_HTML: r.mime = "text/html"; break;
            case T_LOCALE_JSON: r.mime = "application/json"; break;
            case T_JS: r.mime = (lower(p).find(".json") != std::string::npos) ? "application/json" : "application/javascript"; break;
            case T_CSS: r.mime = "text/css"; break;
            case T_PNG: r.mime = "image/png"; break;
            case T_GIF: r.mime = "image/gif"; break;
            case T_JPG: r.mime = "image/jpeg"; break;
            case T_TTF: r.mime = "font/ttf"; break;
            default: r.mime = "application/octet-stream";
            }
        }
        std::lock_guard<std::mutex> lk(mx);
        cache[p] = r;
        return r;
    }

    std::set<std::string> logged_noexist;
    bool FileExists(const ul::String &file_path) override {
        const std::string raw = ul_str(file_path);
        const Resolved r = resolve(raw);
        if (!r.ok) { /* o Ultralight não chama OpenFile depois de FileExists=false: registra aqui (uma vez) */
            bool first;
            {
                std::lock_guard<std::mutex> lk(mx);
                first = logged_noexist.insert(raw).second;
            }
            if (first) {
                ++S().stats.fs_missing;
                S().L_fs.line("MISS  " + raw + "  (" + r.why + ") [FileExists]");
            }
        }
        return r.ok;
    }
    ul::String GetFileMimeType(const ul::String &file_path) override {
        const Resolved r = resolve(ul_str(file_path));
        return r.ok ? ul::String(r.mime.c_str()) : ul::String("application/unknown");
    }
    ul::String GetFileCharset(const ul::String &) override { return "utf-8"; }
    ul::RefPtr<ul::Buffer> OpenFile(const ul::String &file_path) override {
        const std::string raw = ul_str(file_path);
        std::vector<uint8_t> data;
        if (!read(raw, data)) return nullptr;
        return ul::Buffer::CreateFromCopy(data.data(), data.size());
    }
    bool read(const std::string &raw, std::vector<uint8_t> &data) {
        State &s = S();
        const Resolved r = resolve(raw);
        if (!r.ok) {
            ++s.stats.fs_missing;
            s.L_fs.line("MISS  " + raw + "  (" + r.why + ")");
            return false;
        }
        std::string codec;
        if (r.sdk_res) {
            std::ifstream f(r.sdk_path, std::ios::binary);
            data.assign(std::istreambuf_iterator<char>(f), {});
            codec = "file";
        } else if (!s.pk.read(r.rec, data, &codec)) {
            s.L_fs.line("ERR   " + raw + "  descompressão falhou");
            return false;
        }
        ++s.stats.fs_opened;
        const std::string where = r.sdk_res ? r.sdk_path
                                            : s.pk.names[size_t(r.rec.pkg)] + " T=" + hex8(r.rec.type) + " G=" + hex8(r.rec.group) +
                                                  " I=" + hex8(r.rec.inst);
        s.L_fs.line("OPEN  " + raw + "  -> " + where + " " + codec + " " + std::to_string(data.size()) + "B " + r.mime + "  [" + r.why +
                    "]");
        return true;
    }
};
PkgFS &FS() {
    static PkgFS *f = new PkgFS;
    return *f;
}

struct EaFont {
    const char *family;
    bool bold;
    uint32_t inst;
};
const EaFont kEaFonts[] = {
    {"eaagsimcitystdbk", false, 0x58AC109E},   {"eaagsimcitystdbk", true, 0x851F8484},   {"lucida typewriter std", false, 0x39744287},
    {"eamaxissimoleansc", false, 0xCA7543A1},  {"eamaxissimoleansc", true, 0x575090B7},  {"eadfmgltsimcity", false, 0x7DA55621},
    {"eadfmgltsimcity", true, 0x6FD8D415},     {"easimcityarheiti2", false, 0x07201668}, {"easimcityarheiti2", true, 0x8718E3A8},
    {"eakoreanagdsimcity", false, 0xAD0F50B5}, {"eakoreanagdsimcity", true, 0xEA1881BB}, {"eampsimcityru", false, 0xDD7B838C},
    {"eampsimcityru", true, 0x574E2DD3},       {"arial unicode ea", false, 0xBACAAAA5},
};

class EaFontLoader : public ul::FontLoader {
public:
    ul::FontLoader *platform = nullptr;
    std::mutex mx;
    std::map<uint32_t, ul::RefPtr<ul::FontFile>> cache;
    ul::String fallback_font() const override { return platform->fallback_font(); }
    ul::String fallback_font_for_characters(const ul::String &c, int w, bool i) const override {
        return platform->fallback_font_for_characters(c, w, i);
    }
    ul::RefPtr<ul::FontFile> Load(const ul::String &family, int weight, bool italic) override {
        std::string fam = lower(ul_str(family));
        fam.erase(std::remove(fam.begin(), fam.end(), '"'), fam.end());
        fam.erase(std::remove(fam.begin(), fam.end(), '\''), fam.end());
        const bool bold = weight >= 600;
        const EaFont *pick = nullptr;
        for (auto &f : kEaFonts)
            if (fam == f.family && f.bold == bold) pick = &f;
        if (!pick)
            for (auto &f : kEaFonts)
                if (fam == f.family) {
                    pick = &f;
                    break;
                }
        if (pick) {
            std::lock_guard<std::mutex> lk(mx);
            auto it = cache.find(pick->inst);
            if (it != cache.end()) return it->second;
            if (const Rec *r = S().pk.find(T_TTF, pick->inst, {G_FONTS})) {
                std::vector<uint8_t> d;
                if (S().pk.read(*r, d)) {
                    auto ff = ul::FontFile::Create(ul::Buffer::CreateFromCopy(d.data(), d.size()));
                    cache[pick->inst] = ff;
                    S().L_fs.line("FONT  '" + ul_str(family) + "' w=" + std::to_string(weight) + (italic ? " italic" : "") +
                                  " -> pacote I=" + hex8(pick->inst) + " (" + std::to_string(d.size()) + "B)");
                    return ff;
                }
            }
        }
        auto ff = platform->Load(family, weight, italic);
        S().L_fs.line("FONT  '" + ul_str(family) + "' w=" + std::to_string(weight) + (italic ? " italic" : "") + " -> plataforma (" +
                      (ff ? "ok" : "null") + ")");
        return ff;
    }
};
EaFontLoader &Fonts() {
    static EaFontLoader *f = new EaFontLoader;
    return *f;
}

class FileLogger : public ul::Logger {
public:
    void LogMessage(ul::LogLevel lv, const ul::String &m) override {
        const char *s = lv == ul::LogLevel::Error ? "ERROR" : lv == ul::LogLevel::Warning ? "WARN" : "INFO";
        S().L_ul.line(std::string(s) + " " + ul_str(m));
    }
};
FileLogger &ULog() {
    static FileLogger *l = new FileLogger;
    return *l;
}

/* ---- URLs ------------------------------------------------------------------------------------------ */
/* game://localhost/resource/0xG!0xI.0xT → file:///_tgi/T/G/I.ext ; game://localhost/<p> → file:///<p> */
std::string map_url_to_ul(const std::string &u) {
    const std::string lu = lower(u);
    std::string rest;
    if (lu.rfind("game://localhost/", 0) == 0)
        rest = u.substr(17);
    else if (lu.rfind("game://", 0) == 0)
        rest = u.substr(7);
    else
        return u;
    const std::string lr = lower(rest);
    if (lr.rfind("resource/0x", 0) == 0) {
        unsigned g = 0, i = 0, t = 0;
        if (std::sscanf(lr.c_str(), "resource/0x%x!0x%x.0x%x", &g, &i, &t) == 3)
            return "file:///_tgi/" + hex8(t) + "/" + hex8(g) + "/" + hex8(i) + "." + ext_for_type(t);
    }
    return "file:///" + rest;
}
std::string map_url_to_game(const std::string &u) {
    if (u.rfind("file:///", 0) == 0) return "game://localhost/" + u.substr(8);
    return u;
}

/* ---- XHR síncrono ------------------------------------------------------------------------------- */
const char *kSyncXhrShim = R"JS((function(){
  if (window.__ulXhrShim) return; window.__ulXhrShim = true;
  var Native = window.XMLHttpRequest;
  function X(){ this._n = new Native(); this._sync = false; this.readyState = 0; this.status = 0;
    this.responseText = ''; this.onreadystatechange = null; this.onload = null; this.onerror = null; }
  X.prototype.open = function(m, url, async){ this._m = m; this._url = url;
    this._sync = (async === false);
    if (!this._sync && !/layoutBatch\/?$/.test(String(url))) { var self = this, n = this._n;
      n.onreadystatechange = function(){ self.readyState = n.readyState;
        if (n.readyState == 4) { self.status = n.status; self.responseText = n.responseText; self.response = n.response; }
        if (self.onreadystatechange) self.onreadystatechange.apply(self, arguments); };
      n.onload = function(e){ if (self.onload) self.onload.call(self, e); };
      n.onerror = function(e){ if (self.onerror) self.onerror.call(self, e); };
      n.open.apply(n, arguments); }
    this.readyState = 1; };
  X.prototype.send = function(body){
    if (/layoutBatch\/?$/.test(String(this._url))) return this._layoutBatch(body);
    if (!this._sync) return this._n.send(body);
    var abs = new URL(this._url, document.baseURI).href;
    var txt = window.__ulSyncRead(abs);
    this.readyState = 4; this.status = (txt === null) ? 404 : 200; this.responseText = this.response = (txt === null ? '' : txt);
    if (this.onreadystatechange) this.onreadystatechange();
    if (this.status === 200 && this.onload) this.onload(); };
  /* layoutBatch/: o transport do jogo (EAWebKit) devolvia {results:[layout...]} para N caminhos (1 por linha) */
  X.prototype._layoutBatch = function(body){
    var self = this, base = new URL(this._url, document.baseURI).href.replace(/layoutBatch\/?$/, '');
    var paths = String(body || '').split('\n'), res = [];
    for (var i = 0; i < paths.length; i++) { var p = paths[i].replace(/^\s+|\s+$/g, ''); if (!p) continue;
      var t = window.__ulSyncRead(new URL(p, base).href); var o = null;
      try { o = (t === null) ? null : JSON.parse(t); } catch (e) { o = null; }
      res.push(o); }
    var txt = JSON.stringify({results: res});
    function done(){ self.readyState = 4; self.status = 200; self.responseText = self.response = txt;
      if (self.onreadystatechange) self.onreadystatechange(); if (self.onload) self.onload(); }
    if (this._sync) done(); else setTimeout(done, 0);
  };
  ['setRequestHeader','overrideMimeType','abort','getResponseHeader','getAllResponseHeaders'].forEach(function(k){
    X.prototype[k] = function(){ if (!this._sync && this._n[k]) return this._n[k].apply(this._n, arguments); return null; }; });
  window.XMLHttpRequest = X;
})();)JS";

JSValueRef sync_read_cb(JSContextRef c, JSObjectRef, JSObjectRef, size_t argc, const JSValueRef argv[], JSValueRef *) {
    if (argc < 1) return JSValueMakeNull(c);
    JSStringRef js = JSValueToStringCopy(c, argv[0], nullptr);
    if (!js) return JSValueMakeNull(c);
    std::string url = js_str(js);
    JSStringRelease(js);
    if (lower(url).rfind("game://", 0) == 0) url = map_url_to_ul(url);
    std::vector<uint8_t> d;
    const bool ok = FS().read(url, d);
    S().L_fs.line(std::string("SYNCXHR ") + url + (ok ? " -> ok " + std::to_string(d.size()) + "B" : " -> null"));
    if (!ok) return JSValueMakeNull(c);
    std::string body(reinterpret_cast<const char *>(d.data()), d.size());
    if (body.size() >= 3 && uint8_t(body[0]) == 0xEF && uint8_t(body[1]) == 0xBB && uint8_t(body[2]) == 0xBF) body.erase(0, 3);
    JSStringRef r = JSStringCreateWithUTF8CString(body.c_str());
    JSValueRef v = JSValueMakeString(c, r);
    JSStringRelease(r);
    return v;
}

/* ---- cookies -------------------------------------------------------------------------------------
 * Ultralight não tem cookies em file:// (document.cookie == ""), e o SCRUI guarda a sessão no cookie SCC
 * (cSessionManager.SetSessionCookie/IsSessionActive). O EAWebKit original persistia o jar (SetupCookies →
 * CookieInfo, arquivo nos dados do app). Aqui: jar host persistente em cfg.cookie_file, exposto por um
 * document.cookie próprio (__ulCookieGet/__ulCookieSet). */
struct CookieJar {
    std::map<std::string, std::string> kv;
    bool loaded = false;
    void load() {
        if (loaded) return;
        loaded = true;
        const std::string &path = S().cfg.cookie_file;
        if (path.empty()) return;
        std::ifstream f(path);
        std::string line;
        while (std::getline(f, line)) {
            const auto eq = line.find('=');
            if (eq != std::string::npos && eq > 0) kv[line.substr(0, eq)] = line.substr(eq + 1);
        }
    }
    void save() const {
        const std::string &path = S().cfg.cookie_file;
        if (path.empty()) return;
        std::ofstream f(path, std::ios::trunc);
        for (auto &e : kv) f << e.first << "=" << e.second << "\n";
    }
    std::string get() {
        load();
        std::string o;
        for (auto &e : kv) {
            if (!o.empty()) o += "; ";
            o += e.first + "=" + e.second;
        }
        return o;
    }
    void set(const std::string &spec) {
        load();
        const auto semi = spec.find(';');
        const std::string nv = spec.substr(0, semi);
        const auto eq = nv.find('=');
        auto trim = [](std::string x) {
            while (!x.empty() && std::isspace(uint8_t(x.front()))) x.erase(0, 1);
            while (!x.empty() && std::isspace(uint8_t(x.back()))) x.pop_back();
            return x;
        };
        const std::string name = trim(eq == std::string::npos ? nv : nv.substr(0, eq));
        const std::string value = eq == std::string::npos ? "" : trim(nv.substr(eq + 1));
        if (name.empty()) return;
        const std::string attrs = lower(semi == std::string::npos ? "" : spec.substr(semi));
        const bool expired = attrs.find("expires=thu, 01-jan-1970") != std::string::npos || attrs.find("max-age=0") != std::string::npos;
        if (expired || value.empty())
            kv.erase(name);
        else
            kv[name] = value;
        save();
        S().L_events.line("cookie " + std::string(expired || value.empty() ? "apagado " : "gravado ") + name);
    }
};
CookieJar &Jar() {
    static CookieJar *j = new CookieJar;
    return *j;
}
JSValueRef cookie_get_cb(JSContextRef c, JSObjectRef, JSObjectRef, size_t, const JSValueRef[], JSValueRef *) {
    JSStringRef r = JSStringCreateWithUTF8CString(Jar().get().c_str());
    JSValueRef v = JSValueMakeString(c, r);
    JSStringRelease(r);
    return v;
}
JSValueRef cookie_set_cb(JSContextRef c, JSObjectRef, JSObjectRef, size_t argc, const JSValueRef argv[], JSValueRef *) {
    if (argc >= 1) {
        JSStringRef js = JSValueToStringCopy(c, argv[0], nullptr);
        if (js) {
            Jar().set(js_str(js));
            JSStringRelease(js);
        }
    }
    return JSValueMakeUndefined(c);
}
JSValueRef cookie_has_cb(JSContextRef c, JSObjectRef, JSObjectRef, size_t argc, const JSValueRef argv[], JSValueRef *) {
    bool has = false;
    if (argc >= 1) {
        JSStringRef js = JSValueToStringCopy(c, argv[0], nullptr);
        if (js) {
            Jar().load();
            has = Jar().kv.count(js_str(js)) != 0;
            JSStringRelease(js);
        }
    }
    return JSValueMakeBoolean(c, has);
}

/* document.cookie → jar host. Com offline_session: na 1ª leitura sem SCC, semeia a sessão do usuário
 * offline que o próprio jogo devolve em RequestGameData("UserData") (o formato de SetSessionCookie). */
const char *kCookieShim = R"JS((function(){
  if (window.__ulCookieShim) return; window.__ulCookieShim = true;
  var seeded = !window.__ulOfflineSession;
  function seed(){
    seeded = true;
    try {
      if (window.__ulCookieHas('SCC') || !window.Client) return;
      var r = Client.RequestGameData('UserData');
      if (typeof r === 'string') r = JSON.parse(r);
      if (r && r.length !== undefined) r = r[0];
      var j = r && r.json ? r.json : r;
      if (!j || !j.screenName) return;
      var v = "{'name': '" + j.screenName + "', 'userId' : '" + j.id + "', 'nucleusId' : '" + j.nucleusId +
              "', 'loadCount' : '1', 'skipMovie' : 'false', 'regionTarget' : '0', 'boxTarget' : '0', 'canChat' : '" +
              (j.canChat === false ? 'false' : 'true') + "', 'ft' : 'false', 'fttime' : '0', 'ad' : '0', 'lastLogin' : ''}";
      window.__ulCookieSet('SCC=' + escape(v) + ';path=/');
      if (window.Client && Client.DebugPrint) Client.DebugPrint('ultralight: sessão offline semeada (SCC) para ' + j.screenName);
    } catch (e) { if (window.Client && Client.DebugPrint) Client.DebugPrint('ultralight: semear SCC falhou: ' + e); }
  }
  Object.defineProperty(Document.prototype, 'cookie', { configurable: true,
    get: function(){ if (!seeded) seed(); return window.__ulCookieGet(); },
    set: function(v){ window.__ulCookieSet(String(v)); } });
})();)JS";

/* ---- window.open ---------------------------------------------------------------------------------
 * O Launcher/GameEntry abre cada painel 2D com window.open (cWebKitPanel: uma view por painel, como no
 * EAWebKit, que abria janelas sem restrição). O Ultralight 1.4 aplica o bloqueio de popup do WebKit: fora
 * de um gesto do usuário, window.open devolve null sem chamar OnCreateChildView. O shim chama o host, que
 * dispara um mousedown/mouseup sintético na view; o handler de captura abre a janela de dentro do gesto
 * (com opener real: o painel pai acessa w.document) e consome os eventos sintéticos. window.close() vira
 * __ulRequestClose() (ver close_call). */
const char *kWindowOpenShim = R"JS((function(){
  if (window.__ulOpenShim) return; window.__ulOpenShim = true;
  var nativeOpen = window.open, pend = null, res = null, eat = 0;
  function h(e){
    if (pend) { var a = pend; pend = null; res = nativeOpen.apply(window, a); eat = 3; }
    if (eat > 0) { eat--; e.stopImmediatePropagation(); e.preventDefault(); }
  }
  window.addEventListener('mousedown', h, true);
  window.addEventListener('mouseup', h, true);
  window.addEventListener('click', h, true);
  window.open = function(){
    pend = Array.prototype.slice.call(arguments); res = null;
    window.__ulGestureClick();
    if (pend) { pend = null; return nativeOpen.apply(window, arguments); }
    eat = 0;
    return res;
  };
  window.close = function(){ window.__ulRequestClose(); };
})();)JS";

struct GestureData {
    std::weak_ptr<ViewState> view;
};
JSClassRef g_gesture_class = nullptr;
JSValueRef gesture_call(JSContextRef c, JSObjectRef function, JSObjectRef, size_t, const JSValueRef[], JSValueRef *) {
    auto *gd = static_cast<GestureData *>(JSObjectGetPrivate(function));
    ViewRef v = gd ? gd->view.lock() : nullptr;
    if (v && v->view) {
        ul::MouseEvent e;
        e.x = 1;
        e.y = 1;
        e.button = ul::MouseEvent::kButton_Left;
        e.type = ul::MouseEvent::kType_MouseDown;
        v->view->FireMouseEvent(e);
        e.type = ul::MouseEvent::kType_MouseUp;
        v->view->FireMouseEvent(e);
    }
    return JSValueMakeUndefined(c);
}
void gesture_finalize(JSObjectRef o) { delete static_cast<GestureData *>(JSObjectGetPrivate(o)); }

/* window.close() → __ulRequestClose(): o Ultralight 1.4 não repassa window.close() ao ViewListener::OnRequestClose
 * (medido: window.close() na WebKitPanel aberta por window.open não chama o callback, nem avisa no console). O
 * EAWebKit original encaminhava o pedido ao jogo (EAWebKitClient::DestroyView → cEAWebKitViewHandler::DestroyView);
 * aqui o shim marca a view e o pump chama cEAWebKitWebView::DestroyView (mesmo caminho de OnRequestClose). */
JSClassRef g_close_class = nullptr;
JSValueRef close_call(JSContextRef c, JSObjectRef function, JSObjectRef, size_t, const JSValueRef[], JSValueRef *) {
    auto *gd = static_cast<GestureData *>(JSObjectGetPrivate(function));
    ViewRef v = gd ? gd->view.lock() : nullptr;
    if (v && v->alive && !v->close_requested) {
        v->close_requested = true;
        S().L_events.line(fmt("view#%" PRIu64 " RequestClose (window.close)", v->id));
    }
    return JSValueMakeUndefined(c);
}

/* ---- window.Client (IJSBoundObject do jogo) ----------------------------------------------------- */
const char *const kClientMethods[] = {"RequestGameData", "RequestGameEvents", "PostGameCommand", "DebugPrint",
                                      "ProfBegin",       "ProfEnd",           "Set3DMode",       "Set3DCoords",
                                      "Set3DViewSize",   "Set3DViewWorldSize", "RequestUpdaterData"};

struct MethodData {
    std::weak_ptr<ViewState> view;
    std::string name;
};
struct ClientData {
    std::weak_ptr<ViewState> view;
};

JSClassRef g_method_class = nullptr, g_client_class = nullptr;

bool guest_has_method(const ViewRef &v, const std::string &name) {
    if (!t_ctx || !v || !v->bindings || !v->alive) return false;
    GCall g(t_ctx);
    const uint64_t nm = g.alloc(name.size() + 1);
    std::memcpy(reinterpret_cast<void *>(nm), name.c_str(), name.size() + 1);
    return (g.call(img(t_ctx, kBindingsHasMethod), v->bindings, nm) & 0xff) != 0;
}

JSValueRef method_call(JSContextRef c, JSObjectRef function, JSObjectRef, size_t argc, const JSValueRef argv[], JSValueRef *) {
    State &s = S();
    auto *md = static_cast<MethodData *>(JSObjectGetPrivate(function));
    if (!md) return JSValueMakeUndefined(c);
    ViewRef v = md->view.lock();
    ++s.stats.client_calls;
    const uint64_t count = ++s.call_counts[md->name];
    std::string args;
    std::vector<JsNode *> nodes;
    for (size_t i = 0; i < argc; ++i) {
        JsNode *n = js_to_node(c, argv[i], v);
        node_ref(n);
        nodes.push_back(n);
        if (i) args += ", ";
        args += node_json(n);
    }
    JSValueRef result = JSValueMakeUndefined(c);
    std::string rjson = "undefined";
    if (!t_ctx || !v || !v->bindings || !v->alive) {
        ++s.stats.client_calls_unhandled;
        rjson = "undefined (sem contexto guest)";
    } else {
        const uint64_t a = jsv_alloc_array(uint32_t(argc));
        for (size_t i = 0; i < argc; ++i) jsv_set(a + 0x20 * i, nodes[i]);
        const uint64_t r = jsv_alloc();
        {
            GCall g(t_ctx);
            const uint64_t nm = g.alloc(md->name.size() + 1);
            std::memcpy(reinterpret_cast<void *>(nm), md->name.c_str(), md->name.size() + 1);
            g.call(img(t_ctx, kBindingsInvoke), v->bindings, nm, a, argc, r);
        }
        if (JsNode *rn = jsv_node(r)) {
            result = node_to_js(c, rn, v);
            rjson = node_json(rn);
        }
        jsv_free(r);
        jsv_free_array(a);
    }
    for (auto *n : nodes) node_unref(n);
    if (md->name == "DebugPrint") s.L_console.line("[Client.DebugPrint] " + args);
    /* chamadas por frame (Set3D*, Prof*) só as primeiras vezes */
    const bool noisy = md->name.rfind("Prof", 0) == 0 || md->name.rfind("Set3D", 0) == 0;
    if (!noisy || count <= 20) {
        if (args.size() > 1500) args = args.substr(0, 1500) + "...";
        if (rjson.size() > 1500) rjson = rjson.substr(0, 1500) + "...";
        s.L_client.line(fmt("view#%" PRIu64 " ", v ? v->id : 0) + md->name + "(" + args + ") -> " + rjson);
    }
    return result;
}

void method_finalize(JSObjectRef o) { delete static_cast<MethodData *>(JSObjectGetPrivate(o)); }
void client_finalize(JSObjectRef o) { delete static_cast<ClientData *>(JSObjectGetPrivate(o)); }

JSValueRef noop_fn(JSContextRef c, JSObjectRef, JSObjectRef, size_t, const JSValueRef[], JSValueRef *) { return JSValueMakeUndefined(c); }

/* Objeto chamável da classe ClientMethod com Function.prototype (o SCRUI faz Client.X.call(this, ...)). */
JSObjectRef make_method(JSContextRef c, const ViewRef &v, const std::string &name) {
    auto *md = new MethodData{v, name};
    JSObjectRef o = JSObjectMake(c, g_method_class, md);
    JSObjectRef f = JSObjectMakeFunctionWithCallback(c, nullptr, noop_fn);
    JSObjectSetPrototype(c, o, JSObjectGetPrototype(c, f));
    return o;
}

JSValueRef client_get_property(JSContextRef c, JSObjectRef obj, JSStringRef name, JSValueRef *) {
    auto *cd = static_cast<ClientData *>(JSObjectGetPrivate(obj));
    if (!cd) return nullptr;
    const std::string n = js_str(name);
    for (const char *k : kClientMethods)
        if (n == k) return nullptr; /* propriedade própria */
    ViewRef v = cd->view.lock();
    if (n.empty() || !v || !guest_has_method(v, n)) return nullptr;
    log_once("client-extra:" + n, "window.Client." + n + " resolvido dinamicamente (hasMethod do jogo)");
    return make_method(c, v, n);
}

void ensure_classes() {
    if (g_method_class) return;
    JSClassDefinition md = kJSClassDefinitionEmpty;
    md.className = "ClientMethod";
    md.callAsFunction = method_call;
    md.finalize = method_finalize;
    g_method_class = JSClassCreate(&md);
    JSClassDefinition cd = kJSClassDefinitionEmpty;
    cd.className = "Client";
    cd.getProperty = client_get_property;
    cd.finalize = client_finalize;
    g_client_class = JSClassCreate(&cd);
    JSClassDefinition gd = kJSClassDefinitionEmpty;
    gd.className = "UlGesture";
    gd.callAsFunction = gesture_call;
    gd.finalize = gesture_finalize;
    g_gesture_class = JSClassCreate(&gd);
    JSClassDefinition cl = kJSClassDefinitionEmpty;
    cl.className = "UlRequestClose";
    cl.callAsFunction = close_call;
    cl.finalize = gesture_finalize;
    g_close_class = JSClassCreate(&cl);
}

void inject_window_objects(const ViewRef &v) {
    State &s = S();
    ensure_classes();
    ul::RefPtr<ul::JSContext> lk = v->view->LockJSContext();
    JSContextRef c = lk->ctx();
    JSObjectRef global = JSContextGetGlobalObject(c);
    JSObjectRef client = JSObjectMake(c, g_client_class, new ClientData{v});
    for (const char *k : kClientMethods) {
        JSStringRef n = JSStringCreateWithUTF8CString(k);
        JSObjectSetProperty(c, client, n, make_method(c, v, k), kJSPropertyAttributeNone, nullptr);
        JSStringRelease(n);
    }
    JSStringRef cname = JSStringCreateWithUTF8CString(v->bind_name.c_str());
    JSObjectSetProperty(c, global, cname, client, kJSPropertyAttributeNone, nullptr);
    JSStringRelease(cname);
    JSStringRef sn = JSStringCreateWithUTF8CString("__ulSyncRead");
    JSObjectSetProperty(c, global, sn, JSObjectMakeFunctionWithCallback(c, sn, sync_read_cb), kJSPropertyAttributeDontEnum, nullptr);
    JSStringRelease(sn);
    for (auto [name, cb] : {std::pair<const char *, JSObjectCallAsFunctionCallback>{"__ulCookieGet", cookie_get_cb},
                            {"__ulCookieSet", cookie_set_cb},
                            {"__ulCookieHas", cookie_has_cb}}) {
        JSStringRef n = JSStringCreateWithUTF8CString(name);
        JSObjectSetProperty(c, global, n, JSObjectMakeFunctionWithCallback(c, n, cb), kJSPropertyAttributeDontEnum, nullptr);
        JSStringRelease(n);
    }
    {
        JSStringRef n = JSStringCreateWithUTF8CString("__ulGestureClick");
        JSObjectSetProperty(c, global, n, JSObjectMake(c, g_gesture_class, new GestureData{v}), kJSPropertyAttributeDontEnum, nullptr);
        JSStringRelease(n);
    }
    {
        JSStringRef n = JSStringCreateWithUTF8CString("__ulRequestClose");
        JSObjectSetProperty(c, global, n, JSObjectMake(c, g_close_class, new GestureData{v}), kJSPropertyAttributeDontEnum, nullptr);
        JSStringRelease(n);
    }
    {
        JSStringRef n = JSStringCreateWithUTF8CString("__ulOfflineSession");
        JSObjectSetProperty(c, global, n, JSValueMakeBoolean(c, s.cfg.offline_session), kJSPropertyAttributeDontEnum, nullptr);
        JSStringRelease(n);
    }
    JSValueRef exc = nullptr;
    for (const char *shim : {kSyncXhrShim, kCookieShim, kWindowOpenShim}) {
        JSStringRef src = JSStringCreateWithUTF8CString(shim);
        JSValueRef e = nullptr;
        JSEvaluateScript(c, src, nullptr, nullptr, 0, &e);
        JSStringRelease(src);
        if (e) exc = e;
    }
    if (exc) {
        JsNode *n = js_to_node(c, exc, nullptr);
        node_ref(n);
        s.L_events.line("shims XHR/cookie: exceção " + node_json(n));
        node_unref(n);
    }
    if (!s.inject_src.empty()) {
        JSStringRef is = JSStringCreateWithUTF8CString(s.inject_src.c_str());
        exc = nullptr;
        JSEvaluateScript(c, is, nullptr, nullptr, 0, &exc);
        JSStringRelease(is);
        if (exc) {
            JsNode *n = js_to_node(c, exc, nullptr);
            node_ref(n);
            s.L_events.line("inject: exceção " + node_json(n));
            node_unref(n);
        }
    }
}

/* ---- estado das views ----------------------------------------------------------------------- */
ViewRef view_by_this(uint64_t p) {
    auto &m = S().by_this;
    auto it = m.find(p);
    return it == m.end() ? nullptr : it->second;
}
ViewRef view_by_fake(uint64_t p) {
    auto &m = S().by_fake;
    auto it = m.find(p);
    return it == m.end() ? nullptr : it->second;
}
ViewRef view_by_ul(ul::View *p) {
    auto &m = S().by_ul;
    auto it = m.find(p);
    return it == m.end() ? nullptr : it->second;
}

const char *level_name(ul::MessageLevel l) {
    switch (l) {
    case ul::kMessageLevel_Log: return "LOG";
    case ul::kMessageLevel_Warning: return "WARN";
    case ul::kMessageLevel_Error: return "ERROR";
    case ul::kMessageLevel_Debug: return "DEBUG";
    case ul::kMessageLevel_Info: return "INFO";
    }
    return "?";
}

ViewRef create_view_state(CpuCtx *ctx, uint64_t guest_this, int w, int h);
void snapshot_view(const ViewRef &v, const char *tag);

struct Listener : public ul::ViewListener, public ul::LoadListener {
    void OnAddConsoleMessage(ul::View *caller, const ul::ConsoleMessage &m) override {
        State &s = S();
        ++s.stats.console_messages;
        if (m.level() == ul::kMessageLevel_Error) ++s.stats.console_errors;
        ViewRef v = view_by_ul(caller);
        s.L_console.line(fmt("view#%" PRIu64 " [%s] ", v ? v->id : 0, level_name(m.level())) + ul_str(m.source_id()) + ":" +
                         std::to_string(m.line_number()) + "  " + ul_str(m.message()));
    }
    void OnChangeTitle(ul::View *caller, const ul::String &t) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " title: ", v ? v->id : 0) + ul_str(t));
    }
    void OnChangeURL(ul::View *caller, const ul::String &u) override {
        ViewRef v = view_by_ul(caller);
        if (v) v->url_game = map_url_to_game(ul_str(u));
    }
    ul::RefPtr<ul::View> OnCreateChildView(ul::View *caller, const ul::String &opener_url, const ul::String &target_url, bool is_popup,
                                           const ul::IntRect &popup_rect) override {
        State &s = S();
        ViewRef parent = view_by_ul(caller);
        s.L_events.line(fmt("view#%" PRIu64 " OnCreateChildView opener=", parent ? parent->id : 0) + ul_str(opener_url) +
                        " target=" + ul_str(target_url) + (is_popup ? " popup" : "") +
                        fmt(" rect=[%d,%d,%d,%d]", popup_rect.left, popup_rect.top, popup_rect.right, popup_rect.bottom));
        if (!parent || !t_ctx) return nullptr;
        CpuCtx *ctx = t_ctx;
        int w = popup_rect.width(), h = popup_rect.height();
        if (w <= 0 || h <= 0) {
            w = ld<int32_t>(parent->guest_this + 0x64);
            h = ld<int32_t>(parent->guest_this + 0x68);
        }
        uint64_t fake = 0;
        {
            GCall g(ctx);
            const uint64_t info = g.alloc(0x40);
            st<uint32_t>(info + 0x18, 1);
            st<uint16_t>(info + 0x1c, uint16_t(std::max(0, popup_rect.left)));
            st<uint16_t>(info + 0x1e, uint16_t(std::max(0, popup_rect.top)));
            st<uint16_t>(info + 0x20, uint16_t(std::clamp(w, 1, 0xffff)));
            st<uint16_t>(info + 0x22, uint16_t(std::clamp(h, 1, 0xffff)));
            g.call(img(ctx, kCreateView), parent->guest_this, info);
            fake = ld<uint64_t>(info + 0x10);
        }
        ViewRef child = view_by_fake(fake);
        if (!child || !child->view) {
            s.L_events.line("  CreateView do jogo não devolveu view (fake=" + fmt("0x%" PRIx64, fake) + ")");
            return nullptr;
        }
        child->is_child = true;
        ++s.stats.child_views;
        s.L_events.line(fmt("  -> view#%" PRIu64 " (cEAWebKitWebView 0x%" PRIx64 ")", child->id, child->guest_this));
        return child->view;
    }
    void OnBeginLoading(ul::View *caller, uint64_t, bool main, const ul::String &url) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " BeginLoading %s ", v ? v->id : 0, main ? "main" : "sub") + ul_str(url));
        if (v && main) v->pending_load.push_back(1);
    }
    void OnFinishLoading(ul::View *caller, uint64_t, bool main, const ul::String &url) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " FinishLoading %s ", v ? v->id : 0, main ? "main" : "sub") + ul_str(url));
        if (v && main) v->pending_load.push_back(5);
    }
    void OnFailLoading(ul::View *caller, uint64_t, bool main, const ul::String &url, const ul::String &desc, const ul::String &dom,
                       int code) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " FailLoading ", v ? v->id : 0) + ul_str(url) + " " + ul_str(desc) + " " + ul_str(dom) +
                          " " + std::to_string(code));
        if (v && main) v->pending_load.push_back(6);
    }
    void OnWindowObjectReady(ul::View *caller, uint64_t, bool main, const ul::String &url) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " WindowObjectReady %s ", v ? v->id : 0, main ? "main" : "sub") + ul_str(url));
        if (!v || !main) return;
        ++v->gen;
        inject_window_objects(v);
    }
    /* window.close() (ex.: cLoadingScreenUIHandler, ao fim da animação de Hide depois de kGameMessageGameLoaded).
     * O EAWebKit original avisava o jogo por EAWebKitClient → cEAWebKitViewHandler::DestroyView →
     * cEAWebKitWebView::DestroyView, que manda 0xdb677c3 ao cUIManager (RemoveView(idx, adiado)). Aqui só marca:
     * o pedido chega no meio do renderer->Update() e é entregue ao jogo no fim do pump. */
    void OnRequestClose(ul::View *caller) override {
        ViewRef v = view_by_ul(caller);
        if (!v || !v->alive || v->close_requested) return;
        S().L_events.line(fmt("view#%" PRIu64 " RequestClose (OnRequestClose)", v->id));
        v->close_requested = true;
    }
    void OnDOMReady(ul::View *caller, uint64_t, bool main, const ul::String &url) override {
        ViewRef v = view_by_ul(caller);
        S().L_events.line(fmt("view#%" PRIu64 " DOMReady %s ", v ? v->id : 0, main ? "main" : "sub") + ul_str(url));
        if (v && main) v->pending_load.push_back(7);
    }
};
Listener &Lis() {
    static Listener *l = new Listener;
    return *l;
}

/* Atualiza o Ultralight (timers/JS/layout/pintura) e entrega os eventos de carga ao jogo. */
void pump(CpuCtx *ctx, bool force) {
    State &s = S();
    if (!s.renderer || s.in_pump) return;
    const double t = now_ms();
    if (!force && t - s.last_pump_ms < 8.0) return;
    s.last_pump_ms = t;
    s.in_pump = true;
    s.renderer->Update();
    s.renderer->RefreshDisplay(0);
    s.renderer->Render();
    s.in_pump = false;
    ++s.stats.frames_updated;
    if (s.cfg.snapshot_every_s > 0 && t - s.last_snapshot_ms >= s.cfg.snapshot_every_s * 1000.0) {
        s.last_snapshot_ms = t;
        const std::string tag = fmt("t%03d", int(t / 1000.0));
        for (auto &v : s.all)
            if (v->alive) snapshot_view(v, tag.c_str());
    }
    for (size_t i = 0; i < s.all.size(); ++i) {
        ViewRef v = s.all[i];
        if (!v->alive || v->pending_load.empty()) continue;
        std::vector<int> ev;
        ev.swap(v->pending_load);
        for (int type : ev) {
            if (!v->alive) break;
            GCall g(ctx);
            const uint64_t info = g.alloc(0x80);
            st<int32_t>(info + 0x28, type);
            g.call(img(ctx, kLoadUpdate), v->guest_this, info);
        }
    }
    for (size_t i = 0; i < s.all.size(); ++i) {
        ViewRef v = s.all[i];
        if (!v->alive || !v->close_requested || v->close_sent) continue;
        v->close_sent = true;
        /* EA::WebKit::DestroyViewInfo { View* mpView; void* mpUserData (= cEAWebKitWebView*, lido por
         * cEAWebKitViewHandler::DestroyView); int mType (+0x10: 1 = fechar a view, 2 = inspector) }.
         * O cUIManager remove a view no próximo Update (RemoveView(idx, true) só enfileira) → Shutdown → fv_destroy. */
        s.L_events.line(fmt("view#%" PRIu64 " DestroyView(cEAWebKitWebView 0x%" PRIx64 ")", v->id, v->guest_this));
        GCall g(ctx);
        const uint64_t info = g.alloc(0x20);
        st<uint64_t>(info + 0x00, v->fake_view);
        st<uint64_t>(info + 0x08, v->guest_this);
        st<int32_t>(info + 0x10, 1);
        g.call(img(ctx, kDestroyView), v->guest_this, info);
    }
}

/* Junta o retângulo sujo do surface do Ultralight em cEAWebKitWebView+0x104. */
void collect_dirty(const ViewRef &v) {
    if (!v->view) return;
    auto *surf = static_cast<ul::Surface *>(v->view->surface());
    if (!surf) return;
    ul::IntRect d = surf->dirty_bounds();
    if (d.IsEmpty()) return;
    const uint64_t r = v->guest_this + 0x104;
    int32_t l = ld<int32_t>(r), t = ld<int32_t>(r + 4), rr = ld<int32_t>(r + 8), b = ld<int32_t>(r + 12);
    const int W = int(surf->width()), H = int(surf->height());
    d.left = std::clamp(d.left, 0, W);
    d.right = std::clamp(d.right, 0, W);
    d.top = std::clamp(d.top, 0, H);
    d.bottom = std::clamp(d.bottom, 0, H);
    if (l == rr && t == b) {
        l = d.left;
        t = d.top;
        rr = d.right;
        b = d.bottom;
    } else {
        l = std::min(l, d.left);
        t = std::min(t, d.top);
        rr = std::max(rr, d.right);
        b = std::max(b, d.bottom);
    }
    st<int32_t>(r, l);
    st<int32_t>(r + 4, t);
    st<int32_t>(r + 8, rr);
    st<int32_t>(r + 12, b);
    surf->ClearDirtyBounds();
}

uint8_t alpha_at(const ViewRef &v, float x, float y) {
    if (!v->view) return 0;
    auto *surf = static_cast<ul::Surface *>(v->view->surface());
    if (!surf) return 0;
    const int xi = int(x), yi = int(y);
    if (xi < 0 || yi < 0 || xi >= int(surf->width()) || yi >= int(surf->height())) return 0;
    const auto *px = static_cast<const uint8_t *>(surf->LockPixels());
    const uint8_t a = px ? px[size_t(yi) * surf->row_bytes() + size_t(xi) * 4 + 3] : 0;
    surf->UnlockPixels();
    return a;
}

/* ---- slots sintéticos ------------------------------------------------------------------------- */
uint64_t make_slot(const std::string &name, ScFn fn) {
    State &s = S();
    const uint64_t a = s.loader->alloc_dlsym_slot(name.c_str());
    if (!a) return 0;
    const int32_t idx = s.loader->resolve_dlsym_slot(a);
    std::string e;
    if (idx < 0 || !s.rt->register_dlsym_slot(uint32_t(idx), fn, &e)) return 0;
    return a;
}

enum VtKind { kVtLib = 0, kVtView, kVtJsv, kVtIter, kVtAlloc, kVtCount };
const char *const kVtNames[kVtCount] = {"EAWebKitLib", "View", "JavascriptValue", "PropertyIterator", "Allocator"};
constexpr size_t kVtSlots = 64;

template <int K, int I>
void unknown_slot(CpuCtx *ctx) {
    State &s = S();
    ++s.stats.unknown_slot_calls;
    const std::string key = fmt("%s+0x%x", kVtNames[K], I * 8);
    if (s.unknown_slots[key]++ < 3)
        s.L_slots.line(key + fmt(" (rdi=0x%" PRIx64 " rsi=0x%" PRIx64 " rdx=0x%" PRIx64 " rcx=0x%" PRIx64 ") -> 0", ctx->rdi, ctx->rsi,
                                 ctx->rdx, ctx->rcx));
    if (s.unknown_slots[key] == 1 && s.cfg.verbose) std::fprintf(stderr, "sc: ultralight: slot desconhecido %s\n", key.c_str());
    set_xmm0_f64(ctx, 0.0);
    ret_u64(ctx, 0);
}
template <int K, size_t... I>
constexpr std::array<ScFn, sizeof...(I)> unknown_table(std::index_sequence<I...>) {
    return {&unknown_slot<K, int(I)>...};
}
const std::array<std::array<ScFn, kVtSlots>, kVtCount> kUnknown = {
    unknown_table<0>(std::make_index_sequence<kVtSlots>{}), unknown_table<1>(std::make_index_sequence<kVtSlots>{}),
    unknown_table<2>(std::make_index_sequence<kVtSlots>{}), unknown_table<3>(std::make_index_sequence<kVtSlots>{}),
    unknown_table<4>(std::make_index_sequence<kVtSlots>{})};

uint64_t make_vtable(int kind, const std::map<uint32_t, ScFn> &impl) {
    auto *vt = static_cast<uint64_t *>(std::calloc(kVtSlots + 2, 8));
    for (size_t i = 0; i < kVtSlots; ++i) {
        auto it = impl.find(uint32_t(i * 8));
        const ScFn fn = it != impl.end() ? it->second : kUnknown[size_t(kind)][i];
        vt[i] = make_slot(fmt("sc_ul:%s+0x%zx", kVtNames[kind], i * 8), fn);
        if (!vt[i]) return 0;
    }
    return hp(vt);
}

/* ---- EAWebKitLib --------------------------------------------------------------------------------- */
void lib_get_allocator(CpuCtx *ctx) { ret_u64(ctx, S().alloc_obj); }
void lib_create_jsv(CpuCtx *ctx) { ret_u64(ctx, jsv_alloc()); }
void lib_destroy_jsv(CpuCtx *ctx) {
    jsv_free(ctx->rsi);
    ret(ctx);
}
void lib_create_jsv_array(CpuCtx *ctx) {
    const uint32_t n = uint32_t(ctx->rdx);
    ret_u64(ctx, jsv_alloc_array(n > 4096 ? 4096 : n));
}
void lib_destroy_jsv_array(CpuCtx *ctx) {
    jsv_free_array(ctx->rsi);
    ret(ctx);
}

/* Allocator: +0x10 Malloc(size, flags, name), +0x18 MallocAligned(size, align, ofs, flags, name), +0x20 Free */
void alloc_malloc(CpuCtx *ctx) { ret_u64(ctx, hp(std::calloc(1, ctx->rsi ? ctx->rsi : 1))); }
void alloc_malloc_aligned(CpuCtx *ctx) {
    size_t al = ctx->rdx < 16 ? 16 : size_t(ctx->rdx);
    if (al & (al - 1)) al = 16;
    void *p = nullptr;
    if (posix_memalign(&p, al, ctx->rsi ? ctx->rsi : 1) != 0) p = nullptr;
    ret_u64(ctx, hp(p));
}
void alloc_free(CpuCtx *ctx) {
    std::free(reinterpret_cast<void *>(ctx->rsi));
    ret(ctx);
}
void alloc_dtor(CpuCtx *ctx) { ret(ctx); }

/* ---- View falsa ---------------------------------------------------------------------------------- */
ViewRef self_view(CpuCtx *ctx) { return view_by_fake(ctx->rdi); }

void snapshot_view(const ViewRef &v, const char *tag) {
    State &s = S();
    if (s.cfg.log_dir.empty() || !v->view) return;
    auto *surf = static_cast<ul::BitmapSurface *>(v->view->surface());
    if (!surf) return;
    ul::RefPtr<ul::Bitmap> bmp = surf->bitmap();
    const std::string path = s.cfg.log_dir + fmt("/ul_view%" PRIu64 "_%s.png", v->id, tag);
    if (bmp && bmp->WritePNG(path.c_str())) s.L_events.line(fmt("view#%" PRIu64 " bitmap -> ", v->id) + path);
}

void destroy_ul_view(const ViewRef &v) {
    State &s = S();
    if (!v->alive) return;
    snapshot_view(v, "final");
    v->alive = false;
    if (v->view) {
        v->view->set_view_listener(nullptr);
        v->view->set_load_listener(nullptr);
        s.by_ul.erase(v->view.get());
        v->view = nullptr;
    }
    s.by_this.erase(v->guest_this);
    s.L_events.line(fmt("view#%" PRIu64 " destruída", v->id));
}

void fv_destroy(CpuCtx *ctx) { /* +0x18 (Shutdown) */
    CtxGuard g(ctx);
    if (ViewRef v = self_view(ctx)) destroy_ul_view(v);
    ret(ctx);
}
void fv_tick(CpuCtx *ctx) {
    CtxGuard g(ctx);
    pump(ctx, false);
    ret(ctx);
}
void load_url(const ViewRef &v, const std::string &url) {
    if (!v || !v->view) return;
    const std::string m = map_url_to_ul(url);
    v->url_game = url;
    S().L_events.line(fmt("view#%" PRIu64 " LoadURL ", v->id) + url + (m != url ? " -> " + m : ""));
    if (!v->is_child && S().stats.main_url.empty()) S().stats.main_url = url;
    v->view->LoadURL(ul::String(m.c_str()));
}
void fv_seturl_w(CpuCtx *ctx) {
    CtxGuard g(ctx);
    const std::u16string u = guest_u16(ctx->rsi);
    load_url(self_view(ctx), u16_to_u8(u.data(), u.size()));
    ret_u64(ctx, 1);
}
void fv_seturl(CpuCtx *ctx) {
    CtxGuard g(ctx);
    load_url(self_view(ctx), guest_cstr(ctx->rsi));
    ret_u64(ctx, 1);
}
void fv_geturl_w(CpuCtx *ctx) {
    static thread_local std::u16string buf;
    ViewRef v = self_view(ctx);
    std::string u = v ? v->url_game : std::string();
    if (v && v->view) u = map_url_to_game(ul_str(v->view->url()));
    buf = u8_to_u16(u);
    ret_u64(ctx, hp(buf.c_str()));
}
void fv_refresh(CpuCtx *ctx) {
    if (ViewRef v = self_view(ctx); v && v->view) v->view->Reload();
    ret(ctx);
}

bool eval_js(CpuCtx *ctx, const ViewRef &v, const std::string &script, uint64_t result_jsv) {
    State &s = S();
    if (!v || !v->view) return false;
    CtxGuard g(ctx);
    ++s.stats.js_evals;
    ul::RefPtr<ul::JSContext> lk = v->view->LockJSContext();
    JSContextRef c = lk->ctx();
    JSStringRef src = JSStringCreateWithUTF8CString(script.c_str());
    JSValueRef exc = nullptr;
    JSValueRef r = JSEvaluateScript(c, src, nullptr, nullptr, 0, &exc);
    JSStringRelease(src);
    if (exc) s.L_console.line(fmt("view#%" PRIu64 " [EXEC-EXC] ", v->id) + js_exc_text(c, exc) + "  em: " + script.substr(0, 300));
    if (is_jsv(result_jsv)) {
        JsNode *n = js_to_node(c, exc ? nullptr : r, v);
        jsv_set(result_jsv, n);
    }
    return !exc;
}
void fv_eval(CpuCtx *ctx) {
    const bool ok = eval_js(ctx, self_view(ctx), guest_cstr(ctx->rsi), ctx->rdx);
    ret_u64(ctx, ok);
}
void fv_eval_w(CpuCtx *ctx) {
    const std::u16string u = guest_u16(ctx->rsi);
    const bool ok = eval_js(ctx, self_view(ctx), u16_to_u8(u.data(), u.size()), ctx->rdx);
    ret_u64(ctx, ok);
}
void fv_bind(CpuCtx *ctx) { /* BindJavascriptObject(const char* name, IJSBoundObject*) */
    if (ViewRef v = self_view(ctx)) {
        v->bind_name = guest_cstr(ctx->rsi);
        if (v->bind_name.empty()) v->bind_name = "Client";
        v->bindings = ctx->rdx;
        S().L_events.line(fmt("view#%" PRIu64 " bind window.%s -> IJSBoundObject 0x%" PRIx64, v->id, v->bind_name.c_str(), v->bindings));
    }
    ret(ctx);
}
void fv_noop(CpuCtx *ctx) { ret_u64(ctx, 0); }
unsigned ul_mods(uint32_t ea) {
    unsigned m = 0;
    if (ea & 1) m |= ul::KeyEvent::kMod_ShiftKey;
    if (ea & 2) m |= ul::KeyEvent::kMod_CtrlKey;
    if (ea & 4) m |= ul::KeyEvent::kMod_AltKey;
    if (ea & 0x10) m |= ul::KeyEvent::kMod_MetaKey;
    return m;
}
void fv_wheel(CpuCtx *ctx) { /* MouseWheelEvent* */
    ViewRef v = self_view(ctx);
    if (v && v->view && ctx->rsi) {
        const int32_t delta = ld<int32_t>(ctx->rsi);
        const float lines = ld<float>(ctx->rsi + 4);
        int px = delta;
        if (lines != 0.0f)
            px = int(lines * 40.0f);
        else if (std::abs(delta) >= 60)
            px = delta / 3;
        else
            px = delta * 40;
        ul::ScrollEvent e;
        e.type = ul::ScrollEvent::kType_ScrollByPixel;
        e.delta_x = 0;
        e.delta_y = px;
        v->view->FireScrollEvent(e);
        ++S().stats.input_events;
    }
    ret_u64(ctx, 1);
}
void fv_focus(CpuCtx *ctx) {
    if (ViewRef v = self_view(ctx); v && v->view) {
        if (ctx->rsi & 0xff)
            v->view->Focus();
        else
            v->view->Unfocus();
    }
    ret(ctx);
}
void fv_setsize(CpuCtx *ctx) { /* SetSize(IntSize) por valor: rsi = w | h << 32 */
    const int32_t w = int32_t(ctx->rsi & 0xffffffff), h = int32_t(ctx->rsi >> 32);
    if (ViewRef v = self_view(ctx); v && v->view && w > 0 && h > 0) v->view->Resize(uint32_t(w), uint32_t(h));
    ret(ctx);
}
void apply_view_zoom(const ViewRef &v, float z) {
    if (!v) return;
    const float clamped = std::clamp(std::isfinite(z) && z > 0.0f ? z : 1.0f, 0.25f, 4.0f);
    v->zoom = clamped;
    if (v->view) {
        v->view->set_device_scale(double(clamped));
        v->view->set_needs_paint(true);
    }
}
void fv_get_zoom(CpuCtx *ctx) {
    ViewRef v = self_view(ctx);
    set_xmm0_f32(ctx, v ? v->zoom : 1.0f);
    ret_u64(ctx, 0);
}
void fv_set_zoom(CpuCtx *ctx) {
    apply_view_zoom(self_view(ctx), ctx->xmm[0].f32[0]);
    ret(ctx);
}

/* ---- JavascriptValue (vt) ---------------------------------------------------------------------- */
JsNode *self_node(CpuCtx *ctx) { return jsv_node(ctx->rdi); }
void set_new(CpuCtx *ctx, JsNode *n) { jsv_set(ctx->rdi, n); }

void jv_dtor(CpuCtx *ctx) {
    jsv_fini(ctx->rdi);
    ret(ctx);
}
void jv_dtor_delete(CpuCtx *ctx) {
    jsv_free(ctx->rdi);
    ret(ctx);
}
void jv_get_type(CpuCtx *ctx) {
    JsNode *n = self_node(ctx);
    ret_u64(ctx, uint64_t(n ? n->type : kUndef));
}
void jv_set_null(CpuCtx *ctx) {
    set_new(ctx, node_new(kNull));
    ret(ctx);
}
void jv_set_undef(CpuCtx *ctx) {
    set_new(ctx, node_new(kUndef));
    ret(ctx);
}
void jv_set_num_d(CpuCtx *ctx) {
    JsNode *n = node_new(kNum);
    n->num = ctx->xmm[0].f64[0];
    set_new(ctx, n);
    ret(ctx);
}
void jv_set_num_i(CpuCtx *ctx) {
    JsNode *n = node_new(kNum);
    n->num = double(int32_t(ctx->rsi & 0xffffffff));
    set_new(ctx, n);
    ret(ctx);
}
double node_num(const JsNode *n) {
    if (!n) return 0;
    if (n->type == kNum) return n->num;
    if (n->type == kBool) return n->b ? 1 : 0;
    if (n->type == kStr) return std::strtod(u16_to_u8(n->str.data(), n->str.size()).c_str(), nullptr);
    return 0;
}
int64_t to_i64(double d) { return std::isfinite(d) ? int64_t(std::clamp(d, -9.2e18, 9.2e18)) : 0; }
void jv_get_num(CpuCtx *ctx) {
    const double d = node_num(self_node(ctx));
    set_xmm0_f64(ctx, d);
    ret_u64(ctx, uint64_t(to_i64(d)));
}
void jv_is_int(CpuCtx *ctx) {
    const JsNode *n = self_node(ctx);
    const bool r = n && n->type == kNum && std::isfinite(n->num) && n->num == std::floor(n->num) && std::fabs(n->num) <= 2147483647.0;
    ret_u64(ctx, r);
}
void jv_get_int(CpuCtx *ctx) {
    const double d = node_num(self_node(ctx));
    set_xmm0_f64(ctx, d);
    ret_u64(ctx, uint64_t(uint32_t(int32_t(to_i64(d)))));
}
void jv_get_uint(CpuCtx *ctx) {
    const double d = node_num(self_node(ctx));
    set_xmm0_f64(ctx, d);
    ret_u64(ctx, uint64_t(uint32_t(to_i64(d))));
}
void jv_set_bool(CpuCtx *ctx) {
    JsNode *n = node_new(kBool);
    n->b = (ctx->rsi & 0xff) != 0;
    set_new(ctx, n);
    ret(ctx);
}
void jv_get_bool(CpuCtx *ctx) {
    const JsNode *n = self_node(ctx);
    bool b = false;
    if (n) {
        switch (n->type) {
        case kBool: b = n->b; break;
        case kNum: b = n->num != 0 && !std::isnan(n->num); break;
        case kStr: b = !n->str.empty(); break;
        case kArr:
        case kObj:
        case kFunc: b = true; break;
        default: break;
        }
    }
    ret_u64(ctx, b);
}
void jv_set_string(CpuCtx *ctx) {
    JsNode *n = node_new(kStr);
    n->str = guest_u16(ctx->rsi);
    set_new(ctx, n);
    ret(ctx);
}
void jv_get_string(CpuCtx *ctx) {
    static const char16_t kEmpty[1] = {0};
    JsNode *n = self_node(ctx);
    if (!n || n->type != kStr) {
        if (ctx->rsi) st<uint64_t>(ctx->rsi, 0);
        ret_u64(ctx, hp(kEmpty));
        return;
    }
    if (ctx->rsi) st<uint64_t>(ctx->rsi, n->str.size());
    ret_u64(ctx, hp(n->str.c_str()));
}
void jv_set_array_type(CpuCtx *ctx) {
    JsNode *n = node_new(kArr);
    const uint32_t cnt = uint32_t(ctx->rsi);
    if (cnt < 100000)
        for (uint32_t i = 0; i < cnt; ++i) {
            JsNode *e = node_new(kUndef);
            node_ref(e);
            n->arr.push_back(e);
        }
    set_new(ctx, n);
    ret(ctx);
}
void jv_set_array_value(CpuCtx *ctx) { /* (idx, const JSV*) */
    JsNode *n = self_node(ctx);
    JsNode *e = jsv_node(ctx->rdx);
    const uint32_t i = uint32_t(ctx->rsi);
    if (n && n->type == kArr && e && i < 1000000) {
        while (n->arr.size() <= i) {
            JsNode *u = node_new(kUndef);
            node_ref(u);
            n->arr.push_back(u);
        }
        node_ref(e);
        node_unref(n->arr[i]);
        n->arr[i] = e;
    }
    ret(ctx);
}
void jv_push_array_value(CpuCtx *ctx) {
    JsNode *n = self_node(ctx);
    JsNode *e = jsv_node(ctx->rsi);
    if (n && n->type == kArr && e) {
        node_ref(e);
        n->arr.push_back(e);
    }
    ret(ctx);
}
void jv_get_array_value(CpuCtx *ctx) { /* (idx, JSV* out) */
    JsNode *n = self_node(ctx);
    const uint32_t i = uint32_t(ctx->rsi);
    JsNode *e = (n && n->type == kArr && i < n->arr.size()) ? n->arr[i] : nullptr;
    if (is_jsv(ctx->rdx)) jsv_set(ctx->rdx, e ? e : node_new(kUndef));
    ret_u64(ctx, e != nullptr);
}
void jv_get_array_length(CpuCtx *ctx) {
    JsNode *n = self_node(ctx);
    ret_u64(ctx, (n && n->type == kArr) ? n->arr.size() : 0);
}
void jv_set_object_type(CpuCtx *ctx) {
    set_new(ctx, node_new(kObj));
    ret(ctx);
}
void jv_set_property(CpuCtx *ctx) { /* (const wchar_t* key, const JSV*) */
    JsNode *n = self_node(ctx);
    JsNode *e = jsv_node(ctx->rdx);
    if (n && e) {
        if (n->type != kObj) {
            node_free_children(n);
            n->type = kObj;
        }
        const std::u16string k = guest_u16(ctx->rsi);
        node_ref(e);
        bool found = false;
        for (auto &kv : n->props)
            if (kv.first == k) {
                node_unref(kv.second);
                kv.second = e;
                found = true;
                break;
            }
        if (!found) n->props.emplace_back(k, e);
    }
    ret(ctx);
}
void jv_get_property(CpuCtx *ctx) { /* (const wchar_t* key, JSV* out) */
    JsNode *n = self_node(ctx);
    JsNode *e = nullptr;
    if (n && n->type == kObj) {
        const std::u16string k = guest_u16(ctx->rsi);
        for (auto &kv : n->props)
            if (kv.first == k) {
                e = kv.second;
                break;
            }
    }
    if (is_jsv(ctx->rdx)) jsv_set(ctx->rdx, e ? e : node_new(kUndef));
    ret_u64(ctx, e != nullptr);
}
uint64_t iter_for(JsNode *n) {
    if (!n->iter_obj) {
        auto *it = static_cast<uint64_t *>(std::calloc(4, 8));
        it[0] = S().vt_iter;
        it[1] = hp(n);
        n->iter_obj = hp(it);
    }
    return n->iter_obj;
}
void jv_first_property(CpuCtx *ctx) {
    JsNode *n = self_node(ctx);
    if (!n || n->type != kObj || n->props.empty()) return ret_u64(ctx, 0);
    n->iter_idx = 0;
    ret_u64(ctx, iter_for(n));
}
void jv_next_property(CpuCtx *ctx) {
    JsNode *n = self_node(ctx);
    if (!n || n->type != kObj || ++n->iter_idx >= n->props.size()) return ret_u64(ctx, 0);
    ret_u64(ctx, iter_for(n));
}
void it_get_key(CpuCtx *ctx) { /* (size_t* len) → const wchar_t* */
    JsNode *n = reinterpret_cast<JsNode *>(ld<uint64_t>(ctx->rdi + 8));
    static const char16_t kEmpty[1] = {0};
    if (!n || n->iter_idx >= n->props.size()) return ret_u64(ctx, hp(kEmpty));
    const std::u16string &k = n->props[n->iter_idx].first;
    if (ctx->rsi) st<uint64_t>(ctx->rsi, k.size());
    ret_u64(ctx, hp(k.c_str()));
}
void it_get_value(CpuCtx *ctx) { /* (JSV* out)? → JSV* (cobre as duas formas) */
    JsNode *n = reinterpret_cast<JsNode *>(ld<uint64_t>(ctx->rdi + 8));
    JsNode *e = (n && n->iter_idx < n->props.size()) ? n->props[n->iter_idx].second : nullptr;
    if (!n) return ret_u64(ctx, 0);
    if (!n->iter_val) n->iter_val = jsv_alloc();
    jsv_set(n->iter_val, e ? e : node_new(kUndef));
    if (is_jsv(ctx->rsi)) jsv_set(ctx->rsi, e ? e : node_new(kUndef));
    ret_u64(ctx, n->iter_val);
}
bool call_function(CpuCtx *ctx, JsNode *fn, uint64_t args, uint32_t n, uint64_t result) {
    State &s = S();
    if (!fn || fn->type != kFunc || !fn->fn || !fn->owner || !fn->owner->alive || !fn->owner->view || fn->gen != fn->owner->gen) {
        if (is_jsv(result)) jsv_set(result, node_new(kUndef));
        return false;
    }
    CtxGuard g(ctx);
    ++s.stats.js_calls;
    ViewRef owner = fn->owner;
    ul::RefPtr<ul::JSContext> lk = owner->view->LockJSContext();
    JSContextRef c = lk->ctx();
    std::vector<JSValueRef> av;
    for (uint32_t i = 0; i < n && i < 64; ++i) av.push_back(node_to_js(c, jsv_node(args + 0x20ull * i), owner));
    JSValueRef exc = nullptr;
    JSValueRef r = JSObjectCallAsFunction(c, fn->fn, nullptr, av.size(), av.data(), &exc);
    if (exc) s.L_console.line(fmt("view#%" PRIu64 " [CALL-EXC] ", owner->id) + js_exc_text(c, exc));
    if (is_jsv(result)) jsv_set(result, js_to_node(c, exc ? nullptr : r, owner));
    return !exc;
}
void jv_call(CpuCtx *ctx) { /* (JSV* args, unsigned n, JSV* result) */
    const bool ok = call_function(ctx, self_node(ctx), ctx->rsi, uint32_t(ctx->rdx), ctx->rcx);
    ret_u64(ctx, ok);
}
void jv_assign(CpuCtx *ctx) {
    if (JsNode *src = jsv_node(ctx->rsi)) {
        /* objetos/arrays/funções: semântica de referência (como JS); primitivos: nó compartilhado imutável */
        jsv_set(ctx->rdi, src);
    }
    ret_u64(ctx, ctx->rdi);
}

/* ---- overrides de cEAWebKitWebView/cUIManager ----------------------------------------------- */
void ensure_lib(CpuCtx *ctx) {
    State &s = S();
    if (ld<uint64_t>(img(ctx, kLibInstance)) != s.lib_obj) st<uint64_t>(img(ctx, kLibInstance), s.lib_obj);
}

ViewRef create_view_state(CpuCtx *ctx, uint64_t guest_this, int w, int h) {
    State &s = S();
    (void)ctx;
    auto v = std::make_shared<ViewState>();
    v->id = s.next_id++;
    v->guest_this = guest_this;
    auto *fake = static_cast<uint64_t *>(std::calloc(8, 8));
    fake[0] = s.vt_view;
    fake[1] = 0x55'4C'56'49'45'57ull; /* "ULVIEW" */
    v->fake_view = hp(fake);
    ul::ViewConfig vc;
    vc.is_accelerated = false;
    vc.is_transparent = true;
    vc.initial_device_scale = 1.0;
    v->view = s.renderer->CreateView(uint32_t(std::max(1, w)), uint32_t(std::max(1, h)), vc, nullptr);
    v->view->set_view_listener(&Lis());
    v->view->set_load_listener(&Lis());
    s.by_this[guest_this] = v;
    s.by_fake[v->fake_view] = v;
    s.by_ul[v->view.get()] = v;
    s.all.push_back(v);
    ++s.stats.views_created;
    s.L_events.line(fmt("view#%" PRIu64 " criada: cEAWebKitWebView 0x%" PRIx64 " %dx%d (ultralight CPU, transparente)", v->id, guest_this,
                        w, h));
    return v;
}

/* SP::InitWebKit() */
void ul_init_webkit(CpuCtx *ctx) {
    ensure_lib(ctx);
    log_once("initwebkit", "SP::InitWebKit: EAWebKitLib falsa sobre Ultralight 1.4");
    ret_u64(ctx, 1);
}
void ul_shutdown_webkit(CpuCtx *ctx) { ret(ctx); }

/* cEAWebKitWebView::Init(bool activate, bool customRenderer) — o original (0x1008a75f0) sem HW renderer/glue */
bool view_init_body(CpuCtx *ctx, uint64_t self, bool activate) {
    State &s = S();
    GCall g(ctx);
    if ((g.call(img(ctx, kWebViewInit), self, 0, 1) & 0xff) == 0) {
        s.L_events.line(fmt("cEAWebKitWebView::Init 0x%" PRIx64 ": cWebView::Init falhou", self));
        return false;
    }
    const int w = ld<int32_t>(self + 0x64), h = ld<int32_t>(self + 0x68);
    ViewRef v = create_view_state(ctx, self, w, h);
    st<uint64_t>(self + 0x1e0, 0); /* sem HW renderer */
    st<uint64_t>(self + 0xe8, v->fake_view);
    const uint64_t bindings = g.call(img(ctx, kOpNew), 0x40, 0, 0, 0, 0, 0);
    g.call(img(ctx, kBindingsCtor), bindings, self);
    st<uint64_t>(self + 0x1e8, bindings);
    g.call(img(ctx, kBindingsInit), bindings);
    v->bindings = bindings; /* = view->vt+0x90("Client", bindings) */
    v->bind_name = "Client";
    const uint64_t slot = g.alloc(16);
    st<uint64_t>(slot, self);
    g.call(img(ctx, kSViewsPush), img(ctx, kSViews), slot);
    const uint64_t server = g.call(img(ctx, kMessageServer));
    if (server) g.call(vfn(server, 0x48), server, self + 0xe0, kMsgViewListener);
    st<int32_t>(img(ctx, kNumViews), ld<int32_t>(img(ctx, kNumViews)) + 1);
    if (activate) g.call(vfn(self, 0x38), self);
    return true;
}
void ul_view_init(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    ensure_lib(ctx);
    const uint64_t self = ctx->rdi;
    const bool activate = (ctx->rsi & 0xff) != 0;
    st<uint16_t>(self + 0x178, 1);
    const bool ok = view_init_body(ctx, self, activate);
    ret_u64(ctx, ok);
}

/* cUIManager::Activate(const char* page) — o original (0x10089ff70) */
void ui_activate_body(CpuCtx *ctx, uint64_t self, uint64_t page) {
    State &s = S();
    GCall g(ctx);
    if (g.call(vfn(self, 0x30), self) & 0xff) {
        s.L_events.line("cUIManager::Activate(" + guest_cstr(page) + "): já ativo");
        return;
    }
    s.L_events.line("cUIManager::Activate(" + guest_cstr(page) + ")");
    st<uint8_t>(self + 0x1b2, 1);
    const uint64_t cfg = g.alloc(0x40);
    g.call(img(ctx, kWebViewConfigCtor), cfg);
    const uint64_t view = g.call(vfn(self, 0xf0), self, 0xffffffffull, 0xffffffffull, cfg);
    if (!view) {
        s.L_events.line("  AddView devolveu nulo");
        return;
    }
    g.call(vfn(view, 0xa8), view, page);
    const uint64_t vec = g.alloc(16);
    g.callf2(img(ctx, kVec2Ctor), 0.0f, 0.0f, vec);
    g.call(img(ctx, kSetLocation), view, vec);
    const uint64_t app = g.call(img(ctx, kSpApp));
    if (app) g.call(vfn(app, 0xc0), app, self + 0x10);
    g.call(img(ctx, kSetFocusedWebView), self, view);
    const uint64_t ar = g.alloc(16);
    g.call(img(ctx, kPropAutoRefCtor), ar);
    const uint64_t pp = g.call(img(ctx, kPropAutoRefPP), ar);
    g.call(img(ctx, kGetWebKitConfig), pp);
    const uint64_t cfgobj = ld<uint64_t>(self + 0x120);
    const uint64_t props = g.call(img(ctx, kPropAutoRefPtr), ar);
    if (cfgobj) g.call(vfn(cfgobj, 0x10), cfgobj, props);
    if (const uint64_t con = g.call(img(ctx, kConsolePtr), self + 0x138)) {
        const uint64_t cm = g.call(img(ctx, kCheatManager));
        if (cm) g.call(vfn(cm, 0x68), cm, con);
    }
    st<uint8_t>(self + 0x1b1, 0);
    uint64_t r = g.call(img(ctx, kSpRenderer));
    if (r) g.call(vfn(r, 0xc8), r, self + 0x18, 0xc, 0);
    r = g.call(img(ctx, kSpRenderer));
    if (r) g.call(vfn(r, 0xc8), r, self + 0x18, ld<uint32_t>(self + 0x140), 0);
    g.call(img(ctx, kPropAutoRefDtor), ar);
}
void ul_ui_activate(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    ensure_lib(ctx);
    ui_activate_body(ctx, ctx->rdi, ctx->rsi);
    ret(ctx);
}

ViewRef self_this(CpuCtx *ctx) { return view_by_this(ctx->rdi); }

/* ImageUpdate(void* dst, int pitch, bool force, bool flip, RectT<int>* outRect) */
void ul_image_update(CpuCtx *ctx) {
    State &s = S();
    const uint64_t self = ctx->rdi, dst = ctx->rsi;
    const int32_t pitch = int32_t(ctx->rdx & 0xffffffff);
    const bool force = (ctx->rcx & 0xff) != 0, flip = (ctx->r8 & 0xff) != 0;
    const uint64_t out = ctx->r9;
    ViewRef v = self_this(ctx);
    if (!v || !v->view || !dst) return ret(ctx);
    auto *surf = static_cast<ul::Surface *>(v->view->surface());
    if (!surf) return ret(ctx);
    const int vh = ld<int32_t>(self + 0x68);
    const int W = std::min<int>(int(surf->width()), ld<int32_t>(self + 0x64));
    const int H = std::min<int>(int(surf->height()), vh);
    int l = 0, t = 0, r = W, b = H;
    const uint64_t dr = self + 0x104;
    if (!force) {
        l = std::clamp(ld<int32_t>(dr), 0, W);
        t = std::clamp(ld<int32_t>(dr + 4), 0, H);
        r = std::clamp(ld<int32_t>(dr + 8), 0, W);
        b = std::clamp(ld<int32_t>(dr + 12), 0, H);
        if (r <= l || b <= t) l = 0, t = 0, r = W, b = H;
    }
    const auto *src = static_cast<const uint8_t *>(surf->LockPixels());
    const size_t rb = surf->row_bytes();
    if (src && r > l && b > t) {
        for (int y = t; y < b; ++y) {
            const int dy = flip ? (vh - 1 - y) : y;
            std::memcpy(reinterpret_cast<void *>(dst + uint64_t(int64_t(dy) * pitch) + uint64_t(l) * 4), src + size_t(y) * rb + size_t(l) * 4,
                        size_t(r - l) * 4);
        }
    }
    surf->UnlockPixels();
    surf->ClearDirtyBounds();
    for (int i = 0; i < 4; ++i) st<int32_t>(dr + 4 * uint64_t(i), 0);
    if (out) {
        st<int32_t>(out, l);
        st<int32_t>(out + 4, flip ? vh - 1 - t : t);
        st<int32_t>(out + 8, r);
        st<int32_t>(out + 12, flip ? vh - 1 - b : b);
    }
    ++s.stats.image_updates;
    ret(ctx);
}

/* InputUpdate(): atualiza o Ultralight (com teto de ~120 Hz) e marca o retângulo sujo */
void sync_text_input_focus(const ViewRef &v) {
    if (!v || !v->alive || !v->view || !v->guest_this) return;
    const bool has_input = v->view->HasInputFocus();
    st<uint8_t>(v->guest_this + 0x179, has_input ? 1 : 0);
    if (has_input) st<uint8_t>(v->guest_this + 0x178, 1);
}

void ul_input_update(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    pump(ctx, false);
    if (ViewRef v = self_this(ctx); v && v->alive) {
        collect_dirty(v);
        sync_text_input_focus(v);
    }
    ret_u64(ctx, 1);
}

void ul_resize(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi;
    const int32_t w = int32_t(ctx->rsi & 0xffffffff), h = int32_t(ctx->rdx & 0xffffffff);
    {
        GCall g(ctx);
        g.call(img(ctx, kWebViewResize), self, uint64_t(uint32_t(w)), uint64_t(uint32_t(h)));
    }
    if (ViewRef v = view_by_this(self); v && v->view && w > 0 && h > 0) {
        v->view->Resize(uint32_t(w), uint32_t(h));
        S().L_events.line(fmt("view#%" PRIu64 " Resize %dx%d", v->id, w, h));
    }
    ret(ctx);
}
void ul_set_zoom(CpuCtx *ctx) {
    apply_view_zoom(self_this(ctx), ctx->xmm[0].f32[0]);
    ret(ctx);
}
void ul_get_zoom(CpuCtx *ctx) {
    ViewRef v = self_this(ctx);
    set_xmm0_f32(ctx, v ? v->zoom : 1.0f);
    ret_u64(ctx, 0);
}

/* ExecuteJavascript(cWebViewJavaScriptValueRef* fn, * result, * arg) — o original via JSV::Call */
void ul_exec_js_ref(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi, fref = ctx->rsi, rref = ctx->rdx, aref = ctx->rcx;
    uint64_t fn = 0, res = 0, arg = 0;
    {
        GCall g(ctx);
        if (fref) fn = g.call(img(ctx, kRefGetJSValue), fref);
        if (aref) arg = g.call(img(ctx, kRefGetJSValue), aref);
        if (rref) res = g.call(img(ctx, kRefGetJSValue), rref);
    }
    bool ok = false;
    JsNode *n = jsv_node(fn);
    if (n && n->type == kFunc && ld<uint64_t>(self + 0xe8)) ok = call_function(ctx, n, arg, arg ? 1 : 0, res);
    ret_u64(ctx, ok);
}

/* Converte coordenada de tela → local da view (cWebView::ConvertScreenToLocal, guest). */
bool to_local(CpuCtx *ctx, uint64_t self, float x, float y, float *lx, float *ly) {
    GCall g(ctx);
    const uint64_t buf = g.alloc(16);
    st<float>(buf, x);
    st<float>(buf + 4, y);
    const bool in = (g.callf2(img(ctx, kConvertScreenToLocal), x, y, self, buf, buf + 4, 0) & 0xff) != 0;
    *lx = ld<float>(buf);
    *ly = ld<float>(buf + 4);
    return in;
}
ul::MouseEvent::Button ul_button(uint32_t b) {
    switch (b) {
    case 0:
    case 1000: return ul::MouseEvent::kButton_Left;
    case 1:
    case 1002: return ul::MouseEvent::kButton_Right;
    case 2:
    case 1001: return ul::MouseEvent::kButton_Middle;
    default: return ul::MouseEvent::kButton_Left;
    }
}
void fire_mouse(const ViewRef &v, ul::MouseEvent::Type type, float x, float y, ul::MouseEvent::Button b) {
    const double scale = (v && v->view && v->view->device_scale() > 0.0) ? v->view->device_scale() : 1.0;
    ul::MouseEvent e;
    e.type = type;
    e.x = int(std::lround(double(x) / scale));
    e.y = int(std::lround(double(y) / scale));
    e.button = b;
    v->view->FireMouseEvent(e);
    ++S().stats.input_events;
}
void remember_mouse(uint64_t self, float x, float y, uint32_t mods) {
    st<float>(self + 0xf0, x);
    st<float>(self + 0xf4, y);
    st<float>(self + 0xf8, x);
    st<float>(self + 0xfc, y);
    st<uint32_t>(self + 0x100, mods);
}

/* OnMouseDown(unsigned button, float x, float y, unsigned mods): pixel transparente → mundo 3D */
void ul_mouse_down(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi;
    const uint32_t button = uint32_t(ctx->rsi), mods = uint32_t(ctx->rdx);
    const float x = ctx->xmm[0].f32[0], y = ctx->xmm[1].f32[0];
    ViewRef v = view_by_this(self);
    float lx = x, ly = y;
    bool in = to_local(ctx, self, x, y, &lx, &ly);
    if (in && v && v->view && alpha_at(v, lx, ly) == 0) in = false;
    st<uint8_t>(self + 0x61, in);
    if (!in || !v || !v->view) return ret_u64(ctx, 0);
    v->view->Focus();
    fire_mouse(v, ul::MouseEvent::kType_MouseDown, lx, ly, ul_button(button));
    v->ui_capture = true;
    remember_mouse(self, lx, ly, mods);
    sync_text_input_focus(v);
    ret_u64(ctx, 1);
}
void ul_mouse_up(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi;
    const uint32_t button = uint32_t(ctx->rsi), mods = uint32_t(ctx->rdx);
    const float x = ctx->xmm[0].f32[0], y = ctx->xmm[1].f32[0];
    ViewRef v = view_by_this(self);
    if (!v || !v->view || !(ld<uint8_t>(self + 0x61) || ld<uint8_t>(self + 0x62) || v->ui_capture)) return ret_u64(ctx, 0);
    float lx = x, ly = y;
    to_local(ctx, self, x, y, &lx, &ly);
    fire_mouse(v, ul::MouseEvent::kType_MouseUp, lx, ly, ul_button(button));
    v->ui_capture = false;
    remember_mouse(self, lx, ly, mods);
    sync_text_input_focus(v);
    ret_u64(ctx, 1);
}
void ul_mouse_move(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi;
    const uint32_t mods = uint32_t(ctx->rsi);
    const float x = ctx->xmm[0].f32[0], y = ctx->xmm[1].f32[0];
    ViewRef v = view_by_this(self);
    float lx = x, ly = y;
    const bool in = to_local(ctx, self, x, y, &lx, &ly);
    st<uint8_t>(self + 0x61, in);
    if (!v || !v->view || (!in && !v->ui_capture && !ld<uint8_t>(self + 0x62))) return ret_u64(ctx, 0);
    fire_mouse(v, ul::MouseEvent::kType_MouseMoved, lx, ly, v->ui_capture ? ul::MouseEvent::kButton_Left : ul::MouseEvent::kButton_None);
    remember_mouse(self, lx, ly, mods);
    const bool over_ui = v->ui_capture || alpha_at(v, lx, ly) != 0;
    ret_u64(ctx, in && over_ui);
}
void ul_mouse_leave(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    if (ViewRef v = view_by_this(self); v && v->view) fire_mouse(v, ul::MouseEvent::kType_MouseMoved, -1.0f, -1.0f, ul::MouseEvent::kButton_None);
    st<float>(self + 0xf0, -1.0f);
    st<float>(self + 0xf4, -1.0f);
    st<float>(self + 0xf8, -1.0f);
    st<float>(self + 0xfc, -1.0f);
    st<uint8_t>(self + 0x61, 0);
    ret(ctx);
}
void fire_key(const ViewRef &v, ul::KeyEvent::Type type, uint32_t vk, uint32_t mods) {
    ul::KeyEvent e;
    e.type = type;
    e.virtual_key_code = int(vk);
    e.native_key_code = 0;
    e.modifiers = ul_mods(mods);
    ul::GetKeyIdentifierFromVirtualKeyCode(e.virtual_key_code, e.key_identifier);
    v->view->FireKeyEvent(e);
    ++S().stats.input_events;
}
void ul_key_down(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    if (ViewRef v = self_this(ctx); v && v->view) {
        fire_key(v, ul::KeyEvent::kType_RawKeyDown, uint32_t(ctx->rsi), uint32_t(ctx->rdx));
        sync_text_input_focus(v);
    }
    ret_u64(ctx, 1);
}
void ul_key_up(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    if (ViewRef v = self_this(ctx); v && v->view) {
        fire_key(v, ul::KeyEvent::kType_KeyUp, uint32_t(ctx->rsi), uint32_t(ctx->rdx));
        sync_text_input_focus(v);
    }
    ret_u64(ctx, 1);
}
void ul_char(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint32_t c = uint32_t(ctx->rsi);
    if (ViewRef v = self_this(ctx); v && v->view && c >= 0x20 && c != 0x7f) {
        ul::KeyEvent e;
        e.type = ul::KeyEvent::kType_Char;
        const char16_t ch = char16_t(c);
        e.text = ul::String(reinterpret_cast<const ul::Char16 *>(&ch), 1);
        e.unmodified_text = e.text;
        v->view->FireKeyEvent(e);
        ++S().stats.input_events;
    }
    ret_u64(ctx, 1);
}
void ul_focus(CpuCtx *ctx) {
    const bool f = (ctx->rsi & 0xff) != 0;
    st<uint8_t>(ctx->rdi + 0x178, f);
    if (ViewRef v = self_this(ctx); v && v->view) {
        if (f)
            v->view->Focus();
        else
            v->view->Unfocus();
        sync_text_input_focus(v);
    }
    ret(ctx);
}

/* LoadURL(const char*): +0x138 = url, +0x118 = +0x138, view->SetURL */
void load_url_guest(CpuCtx *ctx, uint64_t self, const std::string &url) {
    static thread_local std::string buf;
    buf = url;
    {
        GCall g(ctx);
        const uint64_t s = g.alloc(buf.size() + 1);
        std::memcpy(reinterpret_cast<void *>(s), buf.c_str(), buf.size() + 1);
        g.call(img(ctx, kStrAssignC), self + 0x138, s);
        g.call(img(ctx, kStrAssign), self + 0x118, self + 0x138);
    }
    load_url(view_by_this(self), url);
}
void ul_load_url(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    load_url_guest(ctx, ctx->rdi, guest_cstr(ctx->rsi));
    ret_u64(ctx, 1);
}
void ul_load_file(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    std::string p = guest_cstr(ctx->rsi);
    S().L_events.line("LoadFile(" + p + ")");
    load_url_guest(ctx, ctx->rdi, p.find("://") == std::string::npos ? "file:///" + p : p);
    ret_u64(ctx, 1);
}
void ul_get_url(CpuCtx *ctx) {
    CtxGuard cg(ctx);
    const uint64_t self = ctx->rdi;
    ViewRef v = view_by_this(self);
    std::string u = v ? v->url_game : std::string();
    if (v && v->view) {
        const std::string cur = ul_str(v->view->url());
        if (!cur.empty()) u = map_url_to_game(cur);
    }
    uint64_t r = 0;
    {
        GCall g(ctx);
        const uint64_t s = g.alloc(u.size() + 1);
        std::memcpy(reinterpret_cast<void *>(s), u.c_str(), u.size() + 1);
        g.call(img(ctx, kStrAssignC), self + 0x138, s);
        r = g.call(img(ctx, kStrCStr), self + 0x138);
    }
    ret_u64(ctx, r);
}
void ul_refresh(CpuCtx *ctx) {
    if (ViewRef v = self_this(ctx); v && v->view) v->view->Reload();
    ret(ctx);
}
void ul_noop(CpuCtx *ctx) { ret(ctx); }

struct BackendEntry {
    uint64_t addr;
    ScFn fn;
};
const BackendEntry kBackend[] = {
    {A_InitWebKit, ul_init_webkit},   {A_ShutdownWebKit, ul_shutdown_webkit},
    {A_Init, ul_view_init},           {A_UIActivate, ul_ui_activate},
    {A_ImageUpdate, ul_image_update}, {A_InputUpdate, ul_input_update},
    {A_Resize, ul_resize},            {A_SetZoom, ul_set_zoom},
    {A_GetZoom, ul_get_zoom},         {A_ExecJsRef, ul_exec_js_ref},
    {A_OnChar, ul_char},              {A_OnFocus, ul_focus},
    {A_OnKeyDown, ul_key_down},       {A_OnKeyUp, ul_key_up},
    {A_OnMouseDown, ul_mouse_down},   {A_OnMouseUp, ul_mouse_up},
    {A_OnMouseMove, ul_mouse_move},   {A_OnMouseLeave, ul_mouse_leave},
    {A_LoadURL, ul_load_url},         {A_LoadFile, ul_load_file},
    {A_GetURL, ul_get_url},           {A_Refresh, ul_refresh},
    {A_ShowInspector, ul_noop},       {A_HideInspector, ul_noop},
    {A_SetDebugRendering, ul_noop},
};

ScFn backend_resolve(uint64_t guest_addr) {
    if (!S().enabled) return nullptr;
    for (const auto &e : kBackend)
        if (e.addr == guest_addr) return e.fn;
    return nullptr;
}

bool file_exists(const std::string &p) {
    struct stat sb;
    return ::stat(p.c_str(), &sb) == 0;
}

bool mkdirs(const std::string &d) {
    if (d.empty()) return false;
    for (size_t i = 1; i <= d.size(); ++i)
        if (i == d.size() || d[i] == '/') ::mkdir(d.substr(0, i).c_str(), 0755);
    struct stat sb;
    return ::stat(d.c_str(), &sb) == 0 && S_ISDIR(sb.st_mode);
}

}  // namespace

bool sc_ultralight_enable(const ScUltralightConfig &cfg, ScLoader *loader, ScRuntime *rt, std::string *error) {
    State &s = S();
    auto fail = [&](const std::string &m) {
        if (error) *error = m;
        return false;
    };
    if (s.enabled) return true;
    if (!loader || !rt) return fail("loader/runtime nulos");
    const std::string res = cfg.sdk_dir + "/resources";
    if (!file_exists(res + "/icudt67l.dat")) return fail("SDK do Ultralight sem " + res + "/icudt67l.dat");
    s.cfg = cfg;
    s.loader = loader;
    s.rt = rt;
    if (!cfg.log_dir.empty()) ::mkdir(cfg.log_dir.c_str(), 0755);
    s.L_client.open(cfg.log_dir, "live_sc_simcity_client.log");
    s.L_console.open(cfg.log_dir, "live_sc_simcity_console.log");
    s.L_events.open(cfg.log_dir, "live_sc_simcity_events.log");
    s.L_fs.open(cfg.log_dir, "live_sc_simcity_fs.log");
    s.L_ul.open(cfg.log_dir, "live_sc_simcity_ultralight.log");
    s.L_slots.open(cfg.log_dir, "live_sc_simcity_slots.log");
    if (!cfg.inject_js.empty()) {
        std::ifstream f(cfg.inject_js, std::ios::binary);
        s.inject_src.assign(std::istreambuf_iterator<char>(f), {});
        if (s.inject_src.empty()) return fail("--ultralight-inject vazio/ausente: " + cfg.inject_js);
    }

    /* pacotes: App, Game, DLC/EP, Locale/<loc>, SimCityUserData/Packages/<nome>.package */
    int npk = 0;
    for (const char *p : {"SimCity_App.package", "SimCity_Game.package", "SimCity_DLC0.package", "SimCityDataEP1.package"}) {
        const bool ok = s.pk.add(cfg.data_dir + "/" + p);
        npk += ok;
        s.L_events.line(std::string("pacote ") + p + (ok ? " ok" : " ausente"));
    }
    {
        const std::string loc = cfg.data_dir + "/Locale/" + cfg.locale + "/Data.package";
        const bool ok = s.pk.add(loc) || s.pk.add(cfg.data_dir + "/Locale/en-us/Data.package");
        npk += ok;
        s.L_events.line("pacote " + loc + (ok ? " ok" : " ausente"));
    }
    if (!cfg.user_data_dir.empty()) {
        const std::string dir = cfg.user_data_dir + "/Packages";
        if (DIR *d = ::opendir(dir.c_str())) {
            std::vector<std::string> names;
            while (dirent *e = ::readdir(d)) {
                const std::string n = e->d_name;
                if (n.size() > 8 && lower(n.substr(n.size() - 8)) == ".package") names.push_back(n);
            }
            ::closedir(d);
            std::sort(names.begin(), names.end());
            for (auto &n : names) {
                const bool ok = s.pk.add(dir + "/" + n);
                npk += ok;
                s.L_events.line("pacote (user) " + n + (ok ? " ok" : " FALHOU"));
            }
        }
    }
    if (npk < 2) return fail("pacotes do SimCity não encontrados em " + cfg.data_dir);

    /* vtables falsas */
    s.vt_lib = make_vtable(kVtLib, {{0x20, lib_get_allocator},
                                    {0xd8, lib_create_jsv},
                                    {0xe0, lib_destroy_jsv},
                                    {0xe8, lib_create_jsv_array},
                                    {0xf0, lib_destroy_jsv_array}});
    s.vt_alloc = make_vtable(kVtAlloc, {{0x00, alloc_dtor}, {0x08, alloc_dtor}, {0x10, alloc_malloc}, {0x18, alloc_malloc_aligned}, {0x20, alloc_free}});
    s.vt_view = make_vtable(kVtView, {{0x18, fv_destroy},
                                      {0x20, fv_tick},
                                      {0x28, fv_seturl_w},
                                      {0x30, fv_seturl},
                                      {0x38, fv_geturl_w},
                                      {0x68, fv_refresh},
                                      {0x80, fv_eval},
                                      {0x88, fv_eval_w},
                                      {0x90, fv_bind},
                                      {0xa8, fv_noop},
                                      {0xb0, fv_wheel},
                                      {0xb8, fv_noop},
                                      {0xc0, fv_focus},
                                      {0x128, fv_noop},
                                      {0x148, fv_setsize},
                                      {0x160, fv_noop},
                                      {0x168, fv_set_zoom},
                                      {0x170, fv_get_zoom}});
    s.vt_jsv = make_vtable(kVtJsv, {{0x00, jv_dtor},
                                    {0x08, jv_dtor_delete},
                                    {0x10, jv_get_type},
                                    {0x18, jv_set_null},
                                    {0x20, jv_set_undef},
                                    {0x28, jv_set_num_d},
                                    {0x30, jv_set_num_i},
                                    {0x38, jv_get_num},
                                    {0x40, jv_is_int},
                                    {0x48, jv_get_int},
                                    {0x50, jv_get_uint},
                                    {0x58, jv_get_num},
                                    {0x60, jv_set_bool},
                                    {0x68, jv_get_bool},
                                    {0x70, jv_set_string},
                                    {0x78, jv_get_string},
                                    {0x80, jv_set_array_type},
                                    {0x88, jv_set_array_value},
                                    {0x98, jv_push_array_value},
                                    {0xa8, jv_get_array_value},
                                    {0xb0, jv_get_array_length},
                                    {0xb8, jv_set_object_type},
                                    {0xc0, jv_set_property},
                                    {0xc8, jv_get_property},
                                    {0xd0, jv_first_property},
                                    {0xd8, jv_next_property},
                                    {0xe0, jv_call},
                                    {0xf0, jv_assign}});
    s.vt_iter = make_vtable(kVtIter, {{0x00, it_get_key}, {0x08, it_get_value}});
    if (!s.vt_lib || !s.vt_alloc || !s.vt_view || !s.vt_jsv || !s.vt_iter) return fail("slots sintéticos de dlsym esgotados");
    auto *lib = static_cast<uint64_t *>(std::calloc(8, 8));
    lib[0] = s.vt_lib;
    s.lib_obj = hp(lib);
    auto *al = static_cast<uint64_t *>(std::calloc(4, 8));
    al[0] = s.vt_alloc;
    s.alloc_obj = hp(al);

    /* Ultralight */
    FS().sdk_res_dir = res;
    Fonts().platform = ul::GetPlatformFontLoader();
    ul::Config config;
    config.resource_path_prefix = "file:///";
    /* Session persistente padrão ("default"): Ultralight grava <cache_path>/default/{cookie.jar.db,*.localstorage}.
     * Com cache_path vazio isso cai no diretório corrente (a raiz do repo ao abrir ./out/build-arm64/sc_simcity). */
    std::string cache = cfg.cache_dir;
    if (cache.empty() && !cfg.user_data_dir.empty()) cache = cfg.user_data_dir + "/UltralightCache";
    if (cache.empty() && !cfg.log_dir.empty()) cache = cfg.log_dir + "/UltralightCache";
    if (cache.empty()) {
        const char *tmp = std::getenv("TMPDIR");
        cache = std::string(tmp && *tmp ? tmp : "/tmp") + "/sc_ultralight_cache";
    }
    if (!mkdirs(cache)) return fail("cache do Ultralight não pôde ser criado: " + cache);
    config.cache_path = ul::String(cache.c_str());
    ul::Platform::instance().set_config(config);
    ul::Platform::instance().set_font_loader(&Fonts());
    ul::Platform::instance().set_file_system(&FS());
    ul::Platform::instance().set_logger(&ULog());
    s.renderer = ul::Renderer::Create();
    if (!s.renderer) return fail("ultralight::Renderer::Create falhou");

    s.enabled = true;
    s.stats.enabled = true;
    sc_manual_sdl3_set_webkit_backend(&backend_resolve);
    s.L_events.line(fmt("Ultralight ligado: %d pacotes, SDK %s, log %s, cache %s", npk, cfg.sdk_dir.c_str(), cfg.log_dir.c_str(),
                        cache.c_str()));
    return true;
}

bool sc_ultralight_enabled() { return S().enabled; }

ScUltralightStats sc_ultralight_stats() {
    State &s = S();
    ScUltralightStats st = s.stats;
    if (!s.unknown_slots.empty() && s.L_slots.f) {
        std::string sum = "resumo de slots desconhecidos:";
        for (auto &kv : s.unknown_slots) sum += fmt(" %s=%" PRIu64, kv.first.c_str(), kv.second);
        s.L_slots.line(sum);
    }
    if (s.L_client.f && !s.call_counts.empty()) {
        std::string sum = "resumo de chamadas window.Client:";
        for (auto &kv : s.call_counts) sum += fmt(" %s=%" PRIu64, kv.first.c_str(), kv.second);
        s.L_client.line(sum);
    }
    return st;
}
