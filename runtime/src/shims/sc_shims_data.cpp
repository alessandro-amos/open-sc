// sc_shims_data.cpp — os 86 imports de dado de SimCitysub (out/phase0/data_imports.tsv), D3.
//
// Cada nome resolve para o endereço de um objeto com layout x86_64 válido:
//   - libSystem: ___stack_chk_guard (constante determinística), ___stdinp/___stdoutp/___stderrp
//     (variáveis FILE* apontando para os FILE do host), __DefaultRuneLocale (o do host: _RuneLocale
//     tem o mesmo layout no Darwin arm64/x86_64, conferido abaixo), _mach_task_self_, _NDR_record,
//     _in6addr_any/_in6addr_loopback, _tzname ({"UTC","UTC"} no modo determinístico),
//     __NSConcreteStackBlock (sentinela de isa reconhecido pelos shims de blocks);
//   - libc++: __ZTVSt9exception e __ZTVN10__cxxabiv117__class_type_infoE são vtables sintéticas
//     (os binds usam addend +0x10; os slots são preenchidos por sc_register_core_shims com
//     endereços da faixa de imports);
//   - CoreFoundation: os símbolos do host (___CFConstantStringClassReference: as __cfstring do
//     guest têm o mesmo layout e passam direto ao CF; _kCFAllocatorDefault; versão; callbacks);
//   - constantes NSString/CFString (notificações, run loop mode, chaves): variável que contém uma
//     CFString com o valor real da constante (o próprio nome, ou o valor documentado);
//   - classes/metaclasses ObjC, caches/vtables vazias do runtime ObjC, _NSApp, _kIOMasterPortDefault:
//     blocos sentinela zerados próprios (headless: endereço nunca nulo; NSApp = nil).
// Nome fora da lista → 0 (o loader trata como erro: nada é resolvido por acaso).
#include <netinet/in.h>

#include <cinttypes>
#include <map>
#include <ctime>
#include <mutex>
#include <string>
#include <string_view>

#if defined(__APPLE__)
#include <CoreFoundation/CoreFoundation.h>
#include <mach/mach.h>
#include <mach/ndr.h>
#include <runetype.h>
extern "C" int __CFConstantStringClassReference[];
#endif

#include "sc_shims_common.h"

namespace sc_shim {
namespace {

#if defined(__APPLE__)
/* _RuneLocale: mesmo layout no Darwin arm64 e x86_64 (o ctype inline do guest lê __runetype). */
static_assert(offsetof(_RuneLocale, __sgetrune) == 40 && offsetof(_RuneLocale, __invalid_rune) == 56 &&
                  offsetof(_RuneLocale, __runetype) == 60 && offsetof(_RuneLocale, __maplower) == 1084 &&
                  offsetof(_RuneLocale, __mapupper) == 2108 && offsetof(_RuneLocale, __runetype_ext) == 3136,
              "_RuneLocale Darwin x86_64");
static_assert(sizeof(NDR_record_t) == 8 && sizeof(mach_port_t) == 4, "NDR/mach_port");
#endif
static_assert(sizeof(struct in6_addr) == 16, "in6_addr");

alignas(16) uint64_t g_stack_chk_guard = 0x5C57AC0C0DE12345ull;
alignas(16) FILE *g_stdinp = stdin;
alignas(16) FILE *g_stdoutp = stdout;
alignas(16) FILE *g_stderrp = stderr;
char g_utc[] = "UTC";
alignas(16) char *g_det_tzname[2] = {g_utc, g_utc};

alignas(16) uint64_t g_vt_exception[8] = {};
alignas(16) uint64_t g_vt_runtime_error[8] = {};
alignas(16) uint64_t g_vt_class_type_info[kVtableClassTypeInfoSlots] = {};

/* Blocos sentinela: 256 B zerados, alinhados a 64, um por nome. */
constexpr size_t kSentinelSize = 256;
constexpr size_t kMaxSentinels = 96;
alignas(64) uint8_t g_sentinels[kMaxSentinels][kSentinelSize];
size_t g_sentinel_used = 0;
std::mutex g_mu;
std::map<std::string, uint64_t, std::less<>> g_resolved;

uint64_t new_sentinel() {
    if (g_sentinel_used >= kMaxSentinels) return 0;
    return addr(g_sentinels[g_sentinel_used++]);
}

alignas(64) uint8_t g_isa_stack[kSentinelSize];
alignas(64) uint8_t g_isa_malloc[kSentinelSize];
alignas(64) uint8_t g_isa_global[kSentinelSize];

/* Constantes string: nome do import → valor (nullptr = o próprio nome sem o '_'). */
struct StrConst {
    const char *import;
    const char *value;
};
constexpr StrConst kStrConsts[] = {
    {"_AVMediaTypeVideo", "vide"},
    {"_NSDefaultRunLoopMode", "kCFRunLoopDefaultMode"},
    {"_NSDeviceResolution", nullptr},
    {"_NSDeviceSize", nullptr},
    {"_NSViewGlobalFrameDidChangeNotification", nullptr},
    {"_NSWindowDidBecomeKeyNotification", nullptr},
    {"_NSWindowDidDeminiaturizeNotification", nullptr},
    {"_NSWindowDidEnterFullScreenNotification", nullptr},
    {"_NSWindowDidExitFullScreenNotification", nullptr},
    {"_NSWindowDidMiniaturizeNotification", nullptr},
    {"_NSWindowDidResignKeyNotification", nullptr},
    {"_NSWindowWillEnterFullScreenNotification", nullptr},
    {"_NSWindowWillExitFullScreenNotification", nullptr},
    {"_kCVPixelBufferPixelFormatTypeKey", "PixelFormatType"},
};

/* Objetos sentinela zerados (classes ObjC, caches vazios, NSApp, porta IOKit). */
bool is_zero_sentinel(std::string_view n) {
    return n.starts_with("_OBJC_CLASS_$_") || n.starts_with("_OBJC_METACLASS_$_") || n == "__objc_empty_cache" ||
           n == "__objc_empty_vtable" || n == "_NSApp" || n == "_kIOMasterPortDefault";
}

uint64_t string_constant(const char *value) {
    const uint64_t blk = new_sentinel();
    if (!blk) return 0;
#if defined(__APPLE__)
    CFStringRef s = CFStringCreateWithCString(kCFAllocatorDefault, value, kCFStringEncodingUTF8);
    store<uint64_t>(blk, addr(s));
#else
    // sem CF: a "string" é um sentinela com o texto logo após o ponteiro
    store<uint64_t>(blk, blk + 16);
    std::strncpy(ptr<char>(blk + 16), value, kSentinelSize - 17);
#endif
    return blk;
}

uint64_t resolve_uncached(std::string_view n) {
    // libSystem
    if (n == "___stack_chk_guard") return addr(&g_stack_chk_guard);
    if (n == "___stdinp") return addr(&g_stdinp);
    if (n == "___stdoutp") return addr(&g_stdoutp);
    if (n == "___stderrp") return addr(&g_stderrp);
    if (n == "_in6addr_any") return addr(&in6addr_any);
    if (n == "_in6addr_loopback") return addr(&in6addr_loopback);
    if (n == "_tzname") return det() ? addr(g_det_tzname) : addr(tzname);
    if (n == "__NSConcreteStackBlock") return block_isa_stack();
#if defined(__APPLE__)
    if (n == "__DefaultRuneLocale") return addr(&_DefaultRuneLocale);
    if (n == "_mach_task_self_") return addr(&mach_task_self_);
    if (n == "_NDR_record") return addr(&NDR_record);
#else
    if (n == "__DefaultRuneLocale" || n == "_mach_task_self_" || n == "_NDR_record") return new_sentinel();
#endif
    // libc++
    if (n == "__ZTVSt9exception") return addr(g_vt_exception);
    if (n == "__ZTVN10__cxxabiv117__class_type_infoE") return addr(g_vt_class_type_info);
    // CoreFoundation
#if defined(__APPLE__)
    if (n == "___CFConstantStringClassReference") return addr(__CFConstantStringClassReference);
    if (n == "_kCFAllocatorDefault") return addr(&kCFAllocatorDefault);
    if (n == "_kCFCoreFoundationVersionNumber") return addr(&kCFCoreFoundationVersionNumber);
    if (n == "_kCFTypeArrayCallBacks") return addr(&kCFTypeArrayCallBacks);
#else
    if (n == "___CFConstantStringClassReference" || n == "_kCFAllocatorDefault" || n == "_kCFCoreFoundationVersionNumber" ||
        n == "_kCFTypeArrayCallBacks")
        return new_sentinel();
#endif
    // AppKit: NSAppKitVersionNumber (double) — headless: NSAppKitVersionNumber11_0
    if (n == "_NSAppKitVersionNumber") {
        const uint64_t b = new_sentinel();
        if (b) store<double>(b, 2022.0);
        return b;
    }
    for (const StrConst &c : kStrConsts)
        if (n == c.import) return string_constant(c.value ? c.value : c.import + 1);
    if (is_zero_sentinel(n)) return new_sentinel();
    return 0;
}

} // namespace

uint64_t block_isa_stack() { return addr(g_isa_stack); }
uint64_t block_isa_malloc() { return addr(g_isa_malloc); }
uint64_t block_isa_global() { return addr(g_isa_global); }
uint64_t *vtable_std_exception() { return g_vt_exception; }
uint64_t *vtable_class_type_info() { return g_vt_class_type_info; }
uint64_t *vtable_std_runtime_error() { return g_vt_runtime_error; }

} // namespace sc_shim

using namespace sc_shim;

ScDataResolver sc_make_data_resolver(const ScShimConfig &cfg) {
    std::string err;
    if (!sc_shims_init(cfg, &err)) {
        std::fprintf(stderr, "sc: sc_make_data_resolver: %s\n", err.c_str());
        return [](std::string_view, uint32_t) -> uintptr_t { return 0; };
    }
    return [](std::string_view name, uint32_t) -> uintptr_t {
        std::lock_guard<std::mutex> g(g_mu);
        auto it = g_resolved.find(name);
        if (it != g_resolved.end()) return it->second;
        const uint64_t a = resolve_uncached(name);
        if (!a) {
            std::fprintf(stderr, "sc: import de dado sem objeto: %.*s\n", int(name.size()), name.data());
            return 0;
        }
        g_resolved.emplace(std::string(name), a);
        return static_cast<uintptr_t>(a);
    };
}
