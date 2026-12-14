// sc_shims_platform.cpp — imports de função de plataforma do SimCitysub em modo headless (Fase 3,
// etapa 4/6; D3/D8/D9): libobjc.A.dylib (42), CoreFoundation (12 + CFAbsoluteTimeGetCurrent, que já
// está no relógio D9 de sc_shims_det.cpp), AudioToolbox (11), AudioUnit (4), CoreAudio (4),
// CoreGraphics (14), CoreVideo (14), Foundation (4), IOKit (11), Security (6) e SystemConfiguration (1).
//
//   - ObjC (D8): o runtime ObjC não é emulado. objc_msgSend/objc_msgSendSuper2/objc_msgSend_stret sem
//     override abortam com o nome do seletor (lido com cópia segura) e o chamador; sel_getUid interna
//     o nome (o diagnóstico sempre mostra o seletor real); introspecção lê só class_ro_t/ivar_t
//     estáticos dentro da imagem e devolve 0/nil fora dela.
//   - CoreFoundation: passa direto ao CF do host (as __cfstring têm o mesmo layout em x86_64 e arm64,
//     D3), com proteção contra NULL/índice inválido onde o CF abortaria.
//   - Áudio (D8): silêncio — handles opacos, noErr, callbacks gravados e nunca chamados (sem threads).
//   - CoreGraphics/CoreVideo: um display virtual 1280×720 a 60 Hz; display links sem thread.
//   - Foundation/IOKit/Security/SystemConfiguration: valores estáveis ("sc_user"/"sc_host" no modo
//     determinístico), nenhum serviço encontrado, nenhum Keychain aberto.
#include <unistd.h>

#include <algorithm>
#include <atomic>
#include <cinttypes>
#include <map>
#include <memory>
#include <mutex>
#include <set>
#include <string>
#include <unordered_set>

#if defined(__APPLE__)
#include <CoreFoundation/CoreFoundation.h>
#include <pwd.h>
#endif

#include "sc_loader.h"
#include "sc_shims_common.h"

namespace sc_shim {
namespace {

using Lock = std::lock_guard<std::mutex>;

/* ---- utilidades --------------------------------------------------------------------------------- */

inline void ret_u32(CpuCtx *ctx, uint32_t v) {
    ctx->rax = v;
    ret(ctx);
}
inline void ret_i32(CpuCtx *ctx, int32_t v) {
    ctx->rax = static_cast<uint32_t>(v);
    ret(ctx);
}
inline void ret_u64(CpuCtx *ctx, uint64_t v) {
    ctx->rax = v;
    ret(ctx);
}

/* [p, p+n) dentro da imagem carregada (onde estão as estruturas ObjC estáticas)? */
bool in_image(uint64_t p, uint64_t n) {
    const ScLoader *l = globals().loader;
    if (!l || p == 0) return false;
    const uint64_t lo = l->base_host(), hi = l->image_end_host();
    return p >= lo && p < hi && n <= hi - p;
}

uint64_t guest_of(uint64_t host) {
    const ScLoader *l = globals().loader;
    return l && in_image(host, 1) ? l->host_to_guest(host) : 0;
}

/* Handles opacos: endereços estáveis de objetos host, validados por registro. */
template <class T>
struct HandleRegistry {
    std::mutex mu;
    std::map<uint64_t, std::unique_ptr<T>> objs;
    uint64_t make() {
        auto o = std::make_unique<T>();
        const uint64_t h = addr(o.get());
        Lock g(mu);
        objs.emplace(h, std::move(o));
        return h;
    }
    template <class F>
    bool with(uint64_t h, F &&f) {
        Lock g(mu);
        auto it = objs.find(h);
        if (it == objs.end()) return false;
        f(*it->second);
        return true;
    }
    bool destroy(uint64_t h) {
        Lock g(mu);
        return objs.erase(h) != 0;
    }
    void clear() {
        Lock g(mu);
        objs.clear();
    }
};

/* ==== libobjc.A.dylib ================================================================================ */

[[noreturn]] void objc_abort(CpuCtx *ctx, const char *fn, uint64_t sel, uint64_t self) {
    char name[256];
    if (!safe_read_cstr(sel, name, sizeof name)) std::snprintf(name, sizeof name, "<SEL ilegível 0x%" PRIx64 ">", sel);
    // [rsp] = endereço de retorno guest empurrado pelo `call` (a pilha guest é sempre legível aqui)
    const uint64_t retaddr = ctx ? load<uint64_t>(ctx->rsp) : 0;
    std::fprintf(stderr,
                 "sc: %s sem override (D8): seletor \"%s\" (SEL=0x%" PRIx64 ") receptor=0x%" PRIx64 " chamador rip=0x%" PRIx64
                 " retorno=0x%" PRIx64 " (guest 0x%" PRIx64 ")\n"
                 "    a função guest que chama objc_msgSend precisa de override `manual` em overrides.toml (D8)\n",
                 fn, name, sel, self, ctx ? ctx->rip : 0, retaddr, guest_of(retaddr));
    std::fflush(nullptr);
    std::abort();
}

/* id objc_msgSend(id self, SEL op, ...) */
void s_objc_msgSend(CpuCtx *ctx) { objc_abort(ctx, "objc_msgSend", a1(ctx), a0(ctx)); }
/* id objc_msgSendSuper2(struct objc_super *super, SEL op, ...) */
void s_objc_msgSendSuper2(CpuCtx *ctx) {
    const uint64_t sup = a0(ctx);
    uint64_t self = 0;
    if (sup) std::memcpy(&self, ptr<const void>(sup), 8);
    objc_abort(ctx, "objc_msgSendSuper2", a1(ctx), self);
}
/* void objc_msgSend_stret(void *ret, id self, SEL op, ...) */
void s_objc_msgSend_stret(CpuCtx *ctx) { objc_abort(ctx, "objc_msgSend_stret", a2(ctx), a1(ctx)); }

/* SEL sel_getUid(const char *name): nome internado, endereço estável por nome. */
std::mutex g_sel_mu;
std::unordered_set<std::string> *g_sels = new std::unordered_set<std::string>(); // nunca destruído
void s_sel_getUid(CpuCtx *ctx) {
    const uint64_t p = a0(ctx);
    if (!p) return ret_u64(ctx, 0);
    Lock g(g_sel_mu);
    auto it = g_sels->emplace(ptr<const char>(p)).first;
    ret_u64(ctx, addr(it->c_str()));
}

/* void *objc_autoreleasePoolPush(void): token não nulo (o pop correspondente vem do guest/arclite). */
alignas(16) uint8_t g_pool_token[16];
void s_objc_autoreleasePoolPush(CpuCtx *ctx) { ret_u64(ctx, addr(g_pool_token)); }

/* id objc_retain(id) → o próprio objeto */
void s_objc_retain(CpuCtx *ctx) { ret_u64(ctx, a0(ctx)); }

/* Classe/protocolo por nome: nenhum runtime ObjC → nil (registra o pedido uma vez). */
void objc_lookup_nil(CpuCtx *ctx, const char *fn) {
    char name[160];
    safe_read_cstr(a0(ctx), name, sizeof name);
    log_once((std::string(fn) + ":" + name).c_str(), "%s(\"%s\") → nil (D8: runtime ObjC não emulado)", fn, name);
    ret_u64(ctx, 0);
}
void s_objc_getClass(CpuCtx *ctx) { objc_lookup_nil(ctx, "objc_getClass"); }
void s_objc_lookUpClass(CpuCtx *ctx) { objc_lookup_nil(ctx, "objc_lookUpClass"); }
void s_objc_getMetaClass(CpuCtx *ctx) { objc_lookup_nil(ctx, "objc_getMetaClass"); }
void s_objc_getRequiredClass(CpuCtx *ctx) { objc_lookup_nil(ctx, "objc_getRequiredClass"); }
void s_objc_getProtocol(CpuCtx *ctx) { objc_lookup_nil(ctx, "objc_getProtocol"); }

/* const char **objc_copyClassNamesForImage(const char *image, unsigned *outCount) */
void s_objc_copyClassNamesForImage(CpuCtx *ctx) {
    if (a1(ctx)) store<uint32_t>(a1(ctx), 0);
    ret_u64(ctx, 0);
}
/* Class objc_loadClassref(Class *clsref) */
void s_objc_loadClassref(CpuCtx *ctx) { ret_u64(ctx, a0(ctx) ? load<uint64_t>(a0(ctx)) : 0); }
/* Class objc_allocateClassPair / objc_readClassPair / objc_initializeClassPair → Nil */
void s_objc_nil(CpuCtx *ctx) { ret_u64(ctx, 0); }
/* void objc_registerClassPair(Class) etc. */
void s_objc_void(CpuCtx *ctx) { ret(ctx); }
/* id objc_constructInstance(Class cls, void *bytes) → bytes (nil se cls ou bytes nulos) */
void s_objc_constructInstance(CpuCtx *ctx) { ret_u64(ctx, a0(ctx) && a1(ctx) ? a1(ctx) : 0); }
/* void objc_copyStruct(void *dest, const void *src, ptrdiff_t size, BOOL atomic, BOOL hasStrong) */
void s_objc_copyStruct(CpuCtx *ctx) {
    const int64_t n = static_cast<int64_t>(a2(ctx));
    if (a0(ctx) && a1(ctx) && n > 0) std::memmove(ptr<void>(a0(ctx)), ptr<const void>(a1(ctx)), static_cast<size_t>(n));
    ret(ctx);
}
/* void objc_enumerationMutation(id obj): o original lança/aborta ("Collection was mutated"). */
void s_objc_enumerationMutation(CpuCtx *ctx) {
    fatal(ctx, "objc_enumerationMutation(0x%" PRIx64 "): coleção ObjC mutada durante enumeração", a0(ctx));
}

/* Leitura das estruturas ObjC 2 estáticas da imagem (x86_64): objc_class {isa, superclass, cache,
 * vtable, bits}; class_ro_t {flags, instanceStart, instanceSize, reserved, ivarLayout, name, …};
 * ivar_t {int32_t *offset, name, type, alignment, size}; protocol_t {isa, mangledName, …}. */
constexpr uint64_t kObjcPtrMask = 0x00007ffffffffff8ull;
uint64_t class_ro(uint64_t cls) {
    if (!in_image(cls, 40)) return 0;
    const uint64_t ro = load<uint64_t>(cls + 32) & kObjcPtrMask;
    return in_image(ro, 40) ? ro : 0;
}

const char kNil[] = "nil";
const char kUnknownName[] = "";

/* Class object_getClass(id obj) → isa (mascarado) */
void s_object_getClass(CpuCtx *ctx) { ret_u64(ctx, a0(ctx) ? load<uint64_t>(a0(ctx)) & kObjcPtrMask : 0); }
/* const char *class_getName(Class cls) */
void s_class_getName(CpuCtx *ctx) {
    const uint64_t cls = a0(ctx);
    if (!cls) return ret_u64(ctx, addr(kNil));
    const uint64_t ro = class_ro(cls);
    const uint64_t name = ro ? load<uint64_t>(ro + 24) : 0;
    ret_u64(ctx, in_image(name, 1) ? name : addr(kUnknownName));
}
/* Class class_getSuperclass(Class cls) */
void s_class_getSuperclass(CpuCtx *ctx) { ret_u64(ctx, in_image(a0(ctx), 16) ? load<uint64_t>(a0(ctx) + 8) : 0); }
/* size_t class_getInstanceSize(Class cls) */
void s_class_getInstanceSize(CpuCtx *ctx) {
    const uint64_t ro = class_ro(a0(ctx));
    ret_u64(ctx, ro ? load<uint32_t>(ro + 8) : 0);
}
/* BOOL class_isMetaClass(Class cls): RO_META = 1 */
void s_class_isMetaClass(CpuCtx *ctx) {
    const uint64_t ro = class_ro(a0(ctx));
    ret_u32(ctx, ro && (load<uint32_t>(ro) & 1u) ? 1 : 0);
}
/* const uint8_t *class_getIvarLayout(Class cls) */
void s_class_getIvarLayout(CpuCtx *ctx) {
    const uint64_t ro = class_ro(a0(ctx));
    const uint64_t l = ro ? load<uint64_t>(ro + 16) : 0;
    ret_u64(ctx, in_image(l, 1) ? l : 0);
}
/* const char *ivar_getName(Ivar v) */
void s_ivar_getName(CpuCtx *ctx) {
    const uint64_t v = a0(ctx);
    const uint64_t n = in_image(v, 32) ? load<uint64_t>(v + 8) : 0;
    ret_u64(ctx, in_image(n, 1) ? n : 0);
}
/* ptrdiff_t ivar_getOffset(Ivar v) */
void s_ivar_getOffset(CpuCtx *ctx) {
    const uint64_t v = a0(ctx);
    const uint64_t po = in_image(v, 32) ? load<uint64_t>(v) : 0;
    ret_u64(ctx, in_image(po, 4) ? static_cast<uint64_t>(static_cast<int64_t>(load<int32_t>(po))) : 0);
}
/* const char *protocol_getName(Protocol *p) */
void s_protocol_getName(CpuCtx *ctx) {
    const uint64_t p = a0(ctx);
    if (!p) return ret_u64(ctx, addr(kNil));
    const uint64_t n = in_image(p, 16) ? load<uint64_t>(p + 8) : 0;
    ret_u64(ctx, in_image(n, 1) ? n : addr(kUnknownName));
}
/* struct objc_method_description protocol_getMethodDescription(Protocol*, SEL, BOOL, BOOL):
 * {SEL name; char *types} (16 B, INTEGER) → rax:rdx = {0, 0} */
void s_protocol_getMethodDescription(CpuCtx *ctx) {
    ctx->rax = 0;
    ctx->rdx = 0;
    ret(ctx);
}
/* objc_property_attribute_t *property_copyAttributeList(objc_property_t, unsigned *outCount) */
void s_property_copyAttributeList(CpuCtx *ctx) {
    if (a1(ctx)) store<uint32_t>(a1(ctx), 0);
    ret_u64(ctx, 0);
}
/* BOOL class_addMethod/addProperty/addProtocol/respondsToSelector → NO */
void s_objc_no(CpuCtx *ctx) { ret_u32(ctx, 0); }

/* ==== CoreFoundation ================================================================================= */

#if defined(__APPLE__)
template <class T = CFTypeRef>
T cf(uint64_t v) {
    return reinterpret_cast<T>(static_cast<uintptr_t>(v));
}

/* CFString (do guest ou do host) → UTF-8 para logs. */
std::string cfstr_to_utf8(uint64_t s) {
    if (!s) return "(null)";
    CFStringRef str = cf<CFStringRef>(s);
    if (CFGetTypeID(str) != CFStringGetTypeID()) return "(não-CFString)";
    if (const char *p = CFStringGetCStringPtr(str, kCFStringEncodingUTF8)) return p;
    const CFIndex n = CFStringGetMaximumSizeForEncoding(CFStringGetLength(str), kCFStringEncodingUTF8) + 1;
    std::string out(static_cast<size_t>(n), '\0');
    if (!CFStringGetCString(str, out.data(), n, kCFStringEncodingUTF8)) return "(CFString não convertível)";
    out.resize(std::strlen(out.c_str()));
    return out;
}

uint64_t make_cfstring(const std::string &s) { return addr(CFStringCreateWithCString(kCFAllocatorDefault, s.c_str(), kCFStringEncodingUTF8)); }

/* CFStringRef CFStringCreateWithCString(CFAllocatorRef, const char *cStr, CFStringEncoding) */
void s_CFStringCreateWithCString(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_u64(ctx, 0);
    ret_u64(ctx, addr(CFStringCreateWithCString(cf<CFAllocatorRef>(a0(ctx)), ptr<const char>(a1(ctx)), u32(a2(ctx)))));
}
/* CFStringRef CFStringCreateWithBytes(CFAllocatorRef, const UInt8 *bytes, CFIndex numBytes,
 *                                     CFStringEncoding, Boolean isExternalRepresentation) */
void s_CFStringCreateWithBytes(CpuCtx *ctx) {
    const int64_t n = static_cast<int64_t>(a2(ctx));
    if (n < 0 || (n > 0 && !a1(ctx))) return ret_u64(ctx, 0);
    ret_u64(ctx, addr(CFStringCreateWithBytes(cf<CFAllocatorRef>(a0(ctx)), ptr<const UInt8>(a1(ctx)), n, u32(a3(ctx)),
                                              (a4(ctx) & 0xFF) != 0)));
}
/* const char *CFStringGetCStringPtr(CFStringRef, CFStringEncoding) */
void s_CFStringGetCStringPtr(CpuCtx *ctx) {
    if (!a0(ctx)) return ret_u64(ctx, 0);
    ret_u64(ctx, addr(CFStringGetCStringPtr(cf<CFStringRef>(a0(ctx)), u32(a1(ctx)))));
}
/* CFComparisonResult CFStringCompare(CFStringRef, CFStringRef, CFStringCompareFlags) */
void s_CFStringCompare(CpuCtx *ctx) {
    const uint64_t a = a0(ctx), b = a1(ctx);
    int64_t r;
    if (!a || !b) r = a == b ? 0 : (!a ? -1 : 1);
    else r = CFStringCompare(cf<CFStringRef>(a), cf<CFStringRef>(b), static_cast<CFStringCompareFlags>(a2(ctx)));
    ret_u64(ctx, static_cast<uint64_t>(r));
}
/* CFArrayRef CFArrayCreate(CFAllocatorRef, const void **values, CFIndex numValues, const CFArrayCallBacks *) */
void s_CFArrayCreate(CpuCtx *ctx) {
    const int64_t n = static_cast<int64_t>(a2(ctx));
    if (n < 0 || (n > 0 && !a1(ctx))) return ret_u64(ctx, 0);
    const CFArrayCallBacks *cb = ptr<const CFArrayCallBacks>(a3(ctx));
    // callbacks guest apontariam para código x86_64: só o kCFTypeArrayCallBacks do host (ou NULL) passa
    if (cb && cb != &kCFTypeArrayCallBacks) {
        log_once("CFArrayCreate-callbacks", "CFArrayCreate: callbacks guest não suportados; usando NULL (sem retain)");
        cb = nullptr;
    }
    ret_u64(ctx, addr(CFArrayCreate(cf<CFAllocatorRef>(a0(ctx)), ptr<const void *>(a1(ctx)), n, cb)));
}
/* CFIndex CFArrayGetCount(CFArrayRef) */
void s_CFArrayGetCount(CpuCtx *ctx) { ret_u64(ctx, a0(ctx) ? static_cast<uint64_t>(CFArrayGetCount(cf<CFArrayRef>(a0(ctx)))) : 0); }
/* const void *CFArrayGetValueAtIndex(CFArrayRef, CFIndex) */
void s_CFArrayGetValueAtIndex(CpuCtx *ctx) {
    const int64_t i = static_cast<int64_t>(a1(ctx));
    if (!a0(ctx) || i < 0 || i >= CFArrayGetCount(cf<CFArrayRef>(a0(ctx)))) return ret_u64(ctx, 0);
    ret_u64(ctx, addr(CFArrayGetValueAtIndex(cf<CFArrayRef>(a0(ctx)), i)));
}
/* const void *CFDictionaryGetValue(CFDictionaryRef, const void *key) */
void s_CFDictionaryGetValue(CpuCtx *ctx) {
    if (!a0(ctx)) return ret_u64(ctx, 0);
    ret_u64(ctx, addr(CFDictionaryGetValue(cf<CFDictionaryRef>(a0(ctx)), ptr<const void>(a1(ctx)))));
}
/* CFTypeID CFGetTypeID(CFTypeRef) */
void s_CFGetTypeID(CpuCtx *ctx) { ret_u64(ctx, a0(ctx) ? CFGetTypeID(cf(a0(ctx))) : 0); }
/* CFTypeID CFDataGetTypeID(void) */
void s_CFDataGetTypeID(CpuCtx *ctx) { ret_u64(ctx, CFDataGetTypeID()); }
/* void CFRelease(CFTypeRef) */
void s_CFRelease(CpuCtx *ctx) {
    if (a0(ctx)) CFRelease(cf(a0(ctx)));
    ret(ctx);
}

/* SInt32 CFUserNotificationDisplayAlert(CFTimeInterval timeout, CFOptionFlags flags, CFURLRef icon,
 *     CFURLRef sound, CFURLRef localization, CFStringRef header, CFStringRef message,
 *     CFStringRef defaultButton, CFStringRef alternateButton, CFStringRef otherButton,
 *     CFOptionFlags *responseFlags) */
void s_CFUserNotificationDisplayAlert(CpuCtx *ctx) {
    ArgCursor c(ctx);
    (void)c.next_gp(); // flags
    (void)c.next_gp(); // icon
    (void)c.next_gp(); // sound
    (void)c.next_gp(); // localization
    const uint64_t header = c.next_gp(), message = c.next_gp();
    const uint64_t def_btn = c.next_gp();
    (void)c.next_gp(); // alternate
    (void)c.next_gp(); // other
    const uint64_t response = c.next_gp();
    std::fprintf(stderr, "sc: CFUserNotificationDisplayAlert (headless, resposta padrão): [%s] %s (botão: %s)\n",
                 cfstr_to_utf8(header).c_str(), cfstr_to_utf8(message).c_str(), def_btn ? cfstr_to_utf8(def_btn).c_str() : "OK");
    if (response) store<uint64_t>(response, 0); // kCFUserNotificationDefaultResponse
    ret_i32(ctx, 0);
}
#else
void s_cf_null(CpuCtx *ctx) { ret_u64(ctx, 0); }
void s_cf_void(CpuCtx *ctx) { ret(ctx); }
#define s_CFStringCreateWithCString s_cf_null
#define s_CFStringCreateWithBytes s_cf_null
#define s_CFStringGetCStringPtr s_cf_null
#define s_CFStringCompare s_cf_null
#define s_CFArrayCreate s_cf_null
#define s_CFArrayGetCount s_cf_null
#define s_CFArrayGetValueAtIndex s_cf_null
#define s_CFDictionaryGetValue s_cf_null
#define s_CFGetTypeID s_cf_null
#define s_CFDataGetTypeID s_cf_null
#define s_CFRelease s_cf_void
void s_CFUserNotificationDisplayAlert(CpuCtx *ctx) {
    std::fprintf(stderr, "sc: CFUserNotificationDisplayAlert (headless, sem CoreFoundation)\n");
    ret_i32(ctx, 0);
}
#endif

/* ==== Áudio: AudioToolbox / AudioUnit / CoreAudio (silêncio, D8) ===================================== */

struct AudioUnitObj {
    uint32_t magic = 0x5CA0D1A0;
    uint64_t render_proc = 0, render_refcon = 0; /* AURenderCallbackStruct gravado, nunca chamado */
};
struct AuNode {
    uint32_t desc[5] = {}; /* AudioComponentDescription */
    uint64_t unit = 0;
    uint64_t input_proc = 0, input_refcon = 0;
};
struct AuGraphObj {
    uint32_t magic = 0x5CA06A9F;
    int32_t next_node = 0;
    bool open = false, initialized = false, running = false;
    std::map<int32_t, AuNode> nodes;
};
HandleRegistry<AuGraphObj> &graphs() {
    static auto *r = new HandleRegistry<AuGraphObj>();
    return *r;
}
HandleRegistry<AudioUnitObj> &units() {
    static auto *r = new HandleRegistry<AudioUnitObj>();
    return *r;
}

constexpr int32_t kAUGraphErr_NodeNotFound = -10860;
constexpr int32_t kAudio_ParamError = -50;

/* OSStatus NewAUGraph(AUGraph *outGraph) */
void s_NewAUGraph(CpuCtx *ctx) {
    if (!a0(ctx)) return ret_i32(ctx, kAudio_ParamError);
    store<uint64_t>(a0(ctx), graphs().make());
    ret_i32(ctx, 0);
}
/* OSStatus DisposeAUGraph(AUGraph) */
void s_DisposeAUGraph(CpuCtx *ctx) {
    std::vector<uint64_t> to_free;
    graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        for (auto &kv : gobj.nodes) to_free.push_back(kv.second.unit);
    });
    for (uint64_t u : to_free) units().destroy(u);
    graphs().destroy(a0(ctx));
    ret_i32(ctx, 0);
}
/* OSStatus AUGraphAddNode(AUGraph, const AudioComponentDescription *desc, AUNode *outNode) */
void s_AUGraphAddNode(CpuCtx *ctx) {
    int32_t node = 0;
    const uint64_t unit = units().make();
    const bool ok = graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        node = ++gobj.next_node;
        AuNode &n = gobj.nodes[node];
        if (a1(ctx)) std::memcpy(n.desc, ptr<const void>(a1(ctx)), sizeof n.desc);
        n.unit = unit;
    });
    if (!ok) {
        units().destroy(unit);
        return ret_i32(ctx, kAudio_ParamError);
    }
    if (a2(ctx)) store<int32_t>(a2(ctx), node);
    ret_i32(ctx, 0);
}
/* OSStatus AUGraphNodeInfo(AUGraph, AUNode, AudioComponentDescription *outDesc, AudioUnit *outUnit) */
void s_AUGraphNodeInfo(CpuCtx *ctx) {
    int32_t st = kAUGraphErr_NodeNotFound;
    graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        auto it = gobj.nodes.find(i32(a1(ctx)));
        if (it == gobj.nodes.end()) return;
        if (a2(ctx)) std::memcpy(ptr<void>(a2(ctx)), it->second.desc, sizeof it->second.desc);
        if (a3(ctx)) store<uint64_t>(a3(ctx), it->second.unit);
        st = 0;
    });
    ret_i32(ctx, st);
}
/* AUGraphOpen/Initialize/Start/Stop/Close(AUGraph): estado, sem thread de render. */
template <int Op>
void s_AUGraphState(CpuCtx *ctx) {
    const bool ok = graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        switch (Op) {
        case 0: gobj.open = true; break;
        case 1: gobj.initialized = true; break;
        case 2: gobj.running = true; break;
        case 3: gobj.running = false; break;
        case 4: gobj.open = gobj.initialized = gobj.running = false; break;
        }
    });
    ret_i32(ctx, ok ? 0 : kAudio_ParamError);
}
/* OSStatus AUGraphConnectNodeInput(AUGraph, AUNode src, UInt32 srcOut, AUNode dst, UInt32 dstIn) */
void s_AUGraphConnectNodeInput(CpuCtx *ctx) {
    int32_t st = kAudio_ParamError;
    graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        st = gobj.nodes.count(i32(a1(ctx))) && gobj.nodes.count(i32(a3(ctx))) ? 0 : kAUGraphErr_NodeNotFound;
    });
    ret_i32(ctx, st);
}
/* OSStatus AUGraphSetNodeInputCallback(AUGraph, AUNode, UInt32 inDestInputNumber,
 *                                      const AURenderCallbackStruct *inInputCallback) */
void s_AUGraphSetNodeInputCallback(CpuCtx *ctx) {
    int32_t st = kAudio_ParamError;
    graphs().with(a0(ctx), [&](AuGraphObj &gobj) {
        auto it = gobj.nodes.find(i32(a1(ctx)));
        if (it == gobj.nodes.end()) {
            st = kAUGraphErr_NodeNotFound;
            return;
        }
        if (a3(ctx)) {
            it->second.input_proc = load<uint64_t>(a3(ctx));
            it->second.input_refcon = load<uint64_t>(a3(ctx) + 8);
        }
        st = 0;
    });
    ret_i32(ctx, st);
}

/* OSStatus AudioUnitSetProperty(AudioUnit, AudioUnitPropertyID, AudioUnitScope, AudioUnitElement,
 *                               const void *inData, UInt32 inDataSize) */
void s_AudioUnitSetProperty(CpuCtx *ctx) {
    constexpr uint32_t kAudioUnitProperty_SetRenderCallback = 23;
    if (u32(a1(ctx)) == kAudioUnitProperty_SetRenderCallback && a4(ctx) && u32(a5(ctx)) >= 16) {
        units().with(a0(ctx), [&](AudioUnitObj &u) {
            u.render_proc = load<uint64_t>(a4(ctx));
            u.render_refcon = load<uint64_t>(a4(ctx) + 8);
        });
    }
    ret_i32(ctx, 0);
}
/* AudioUnitSetParameter / AudioUnitUninitialize / AudioOutputUnitStop → noErr */
void s_audio_noerr(CpuCtx *ctx) { ret_i32(ctx, 0); }

/* CoreAudio HAL: um dispositivo de saída virtual (estéreo float32 a 48 kHz). */
constexpr uint32_t fourcc(const char (&s)[5]) {
    return (uint32_t(uint8_t(s[0])) << 24) | (uint32_t(uint8_t(s[1])) << 16) | (uint32_t(uint8_t(s[2])) << 8) | uint32_t(uint8_t(s[3]));
}
constexpr uint32_t kVirtualAudioDevice = 0x5C;
constexpr double kVirtualSampleRate = 48000.0;
constexpr uint32_t kVirtualBufferFrames = 512;

struct AsbdRaw {
    double sample_rate;
    uint32_t format_id, format_flags, bytes_per_packet, frames_per_packet, bytes_per_frame, channels, bits, reserved;
};
static_assert(sizeof(AsbdRaw) == 40, "AudioStreamBasicDescription");

/* Valor de uma propriedade do HAL: bytes + tamanho (0 = desconhecida → zeros). */
std::vector<uint8_t> audio_property(uint32_t selector) {
    auto u32v = [](uint32_t v) {
        std::vector<uint8_t> b(4);
        std::memcpy(b.data(), &v, 4);
        return b;
    };
    switch (selector) {
    case fourcc("dOut"): // kAudioHardwarePropertyDefaultOutputDevice
    case fourcc("sOut"): // kAudioHardwarePropertyDefaultSystemOutputDevice
    case fourcc("dev#"): // kAudioHardwarePropertyDevices (1 dispositivo)
        return u32v(kVirtualAudioDevice);
    case fourcc("dIn "): return u32v(0); // sem entrada
    case fourcc("nsrt"): {               // kAudioDevicePropertyNominalSampleRate
        std::vector<uint8_t> b(8);
        std::memcpy(b.data(), &kVirtualSampleRate, 8);
        return b;
    }
    case fourcc("fsiz"): return u32v(kVirtualBufferFrames); // kAudioDevicePropertyBufferFrameSize
    case fourcc("ltnc"): return u32v(0);                    // kAudioDevicePropertyLatency
    case fourcc("sfmt"):                                    // kAudioDevicePropertyStreamFormat
    case fourcc("pft "): {                                  // kAudioStreamPropertyPhysicalFormat
        const AsbdRaw a{kVirtualSampleRate, fourcc("lpcm"), 1u | 8u, 8, 1, 8, 2, 32, 0};
        std::vector<uint8_t> b(sizeof a);
        std::memcpy(b.data(), &a, sizeof a);
        return b;
    }
    case fourcc("goin"): return u32v(1); // kAudioDevicePropertyDeviceIsAlive
    case fourcc("jack"): return u32v(1);
    default: return {};
    }
}

/* OSStatus AudioObjectGetPropertyDataSize(AudioObjectID, const AudioObjectPropertyAddress *,
 *                                         UInt32 qualSize, const void *qual, UInt32 *outDataSize) */
void s_AudioObjectGetPropertyDataSize(CpuCtx *ctx) {
    const uint32_t sel = a1(ctx) ? load<uint32_t>(a1(ctx)) : 0;
    const std::vector<uint8_t> v = audio_property(sel);
    if (a4(ctx)) store<uint32_t>(a4(ctx), v.empty() ? 4u : static_cast<uint32_t>(v.size()));
    ret_i32(ctx, 0);
}
/* OSStatus AudioObjectGetPropertyData(AudioObjectID, const AudioObjectPropertyAddress *,
 *                                     UInt32 qualSize, const void *qual, UInt32 *ioDataSize, void *outData) */
void s_AudioObjectGetPropertyData(CpuCtx *ctx) {
    const uint32_t sel = a1(ctx) ? load<uint32_t>(a1(ctx)) : 0;
    const std::vector<uint8_t> v = audio_property(sel);
    const uint64_t io = a4(ctx), out = a5(ctx);
    if (io) {
        const uint32_t cap = load<uint32_t>(io);
        const uint32_t n = std::min<uint32_t>(cap, v.empty() ? cap : static_cast<uint32_t>(v.size()));
        if (out && n) {
            std::memset(ptr<void>(out), 0, n);
            if (!v.empty()) std::memcpy(ptr<void>(out), v.data(), n);
        }
        store<uint32_t>(io, n);
    }
    ret_i32(ctx, 0);
}

/* ==== CoreGraphics / CoreVideo: display virtual 1280×720 @ 60 Hz ===================================== */

constexpr uint32_t kMainDisplay = 1;
constexpr uint64_t kDisplayWidth = 1280, kDisplayHeight = 720;
constexpr double kRefreshHz = 60.0;
constexpr double kScreenWidthMM = 338.0, kScreenHeightMM = 190.0;

struct ModeInfo {
    uint32_t magic;
    uint32_t pad;
    uint64_t width, height;
    double refresh;
};
constexpr uint32_t kModeMagic = 0x5CD15B1Au;

#if defined(__APPLE__)
/* CGDisplayModeRef virtual: um CFData (CFRetain a cada Copy; o guest libera com CFRelease
 * ou dentro do CFArray) com o ModeInfo no conteúdo. */
CFDataRef make_mode_data(uint64_t w, uint64_t h, double hz) {
    const ModeInfo mi{kModeMagic, 0, w, h, hz > 0.0 ? hz : kRefreshHz};
    return CFDataCreate(kCFAllocatorDefault, reinterpret_cast<const UInt8 *>(&mi), sizeof mi);
}
CFDataRef virtual_mode() {
    static CFDataRef m = make_mode_data(kDisplayWidth, kDisplayHeight, kRefreshHz);
    return m;
}
std::mutex g_display_mu;
std::vector<CFDataRef> g_display_modes;
CFDataRef g_current_display_mode = nullptr;
const ModeInfo *mode_info(uint64_t mode) {
    if (!mode) return nullptr;
    CFTypeRef t = cf(mode);
    if (CFGetTypeID(t) != CFDataGetTypeID() || CFDataGetLength(static_cast<CFDataRef>(t)) != sizeof(ModeInfo)) return nullptr;
    const auto *mi = reinterpret_cast<const ModeInfo *>(CFDataGetBytePtr(static_cast<CFDataRef>(t)));
    return mi->magic == kModeMagic ? mi : nullptr;
}
#else
const ModeInfo g_mode{kModeMagic, 0, kDisplayWidth, kDisplayHeight, kRefreshHz};
const ModeInfo *mode_info(uint64_t mode) { return mode == addr(&g_mode) ? &g_mode : nullptr; }
#endif

/* CGDirectDisplayID CGMainDisplayID(void) */
void s_CGMainDisplayID(CpuCtx *ctx) { ret_u32(ctx, kMainDisplay); }
/* CGError CGGetActiveDisplayList(uint32_t maxDisplays, CGDirectDisplayID *displays, uint32_t *count) */
void s_CGGetActiveDisplayList(CpuCtx *ctx) {
    const uint32_t maxd = u32(a0(ctx));
    uint32_t n = 1;
    if (a1(ctx)) {
        n = std::min<uint32_t>(maxd, 1);
        if (n) store<uint32_t>(a1(ctx), kMainDisplay);
    }
    if (a2(ctx)) store<uint32_t>(a2(ctx), n);
    ret_i32(ctx, 0); // kCGErrorSuccess
}
/* CGDisplayModeRef CGDisplayCopyDisplayMode(CGDirectDisplayID) */
void s_CGDisplayCopyDisplayMode(CpuCtx *ctx) {
#if defined(__APPLE__)
    if (u32(a0(ctx)) != kMainDisplay) return ret_u64(ctx, 0);
    std::lock_guard<std::mutex> lk(g_display_mu);
    CFDataRef cur = g_current_display_mode ? g_current_display_mode : virtual_mode();
    ret_u64(ctx, addr(CFRetain(cur)));
#else
    ret_u64(ctx, u32(a0(ctx)) == kMainDisplay ? addr(&g_mode) : 0);
#endif
}
/* CFArrayRef CGDisplayCopyAllDisplayModes(CGDirectDisplayID, CFDictionaryRef options) */
void s_CGDisplayCopyAllDisplayModes(CpuCtx *ctx) {
#if defined(__APPLE__)
    if (u32(a0(ctx)) != kMainDisplay) return ret_u64(ctx, 0);
    std::lock_guard<std::mutex> lk(g_display_mu);
    if (!g_display_modes.empty()) {
        std::vector<const void *> vals(g_display_modes.begin(), g_display_modes.end());
        ret_u64(ctx, addr(CFArrayCreate(kCFAllocatorDefault, vals.data(), CFIndex(vals.size()), &kCFTypeArrayCallBacks)));
        return;
    }
    const void *vals[1] = {virtual_mode()};
    ret_u64(ctx, addr(CFArrayCreate(kCFAllocatorDefault, vals, 1, &kCFTypeArrayCallBacks)));
#else
    ret_u64(ctx, 0);
#endif
}
/* size_t CGDisplayModeGetWidth/Height(CGDisplayModeRef) */
void s_CGDisplayModeGetWidth(CpuCtx *ctx) {
    const ModeInfo *m = mode_info(a0(ctx));
    ret_u64(ctx, m ? m->width : 0);
}
void s_CGDisplayModeGetHeight(CpuCtx *ctx) {
    const ModeInfo *m = mode_info(a0(ctx));
    ret_u64(ctx, m ? m->height : 0);
}
/* double CGDisplayModeGetRefreshRate(CGDisplayModeRef) */
void s_CGDisplayModeGetRefreshRate(CpuCtx *ctx) {
    const ModeInfo *m = mode_info(a0(ctx));
    set_ret_f64(ctx, m ? m->refresh : 0.0);
    ret(ctx);
}
/* CFStringRef CGDisplayModeCopyPixelEncoding(CGDisplayModeRef): IO32BitDirectPixels (+1) */
void s_CGDisplayModeCopyPixelEncoding(CpuCtx *ctx) {
#if defined(__APPLE__)
    ret_u64(ctx, mode_info(a0(ctx)) ? make_cfstring("--------RRRRRRRRGGGGGGGGBBBBBBBB") : 0);
#else
    ret_u64(ctx, 0);
#endif
}
/* CGSize CGDisplayScreenSize(CGDirectDisplayID): struct {double, double} → SSE: xmm0, xmm1 (mm) */
void s_CGDisplayScreenSize(CpuCtx *ctx) {
    const bool main = u32(a0(ctx)) == kMainDisplay;
    ctx->xmm[0] = ScXmm{};
    ctx->xmm[1] = ScXmm{};
    ctx->xmm[0].f64[0] = main ? kScreenWidthMM : 0.0;
    ctx->xmm[1].f64[0] = main ? kScreenHeightMM : 0.0;
    ret(ctx);
}
/* boolean_t CGDisplayUsesOpenGLAcceleration(CGDirectDisplayID) */
void s_CGDisplayUsesOpenGLAcceleration(CpuCtx *ctx) { ret_u32(ctx, u32(a0(ctx)) == kMainDisplay ? 1 : 0); }
/* CGOpenGLDisplayMask CGDisplayIDToOpenGLDisplayMask(CGDirectDisplayID) */
void s_CGDisplayIDToOpenGLDisplayMask(CpuCtx *ctx) { ret_u32(ctx, u32(a0(ctx)) == kMainDisplay ? 1 : 0); }
/* CGError CGAcquireDisplayFadeReservation(CGDisplayReservationInterval seconds (xmm0),
 *                                         CGDisplayFadeReservationToken *token) */
void s_CGAcquireDisplayFadeReservation(CpuCtx *ctx) {
    if (a0(ctx)) store<uint32_t>(a0(ctx), 1);
    ret_i32(ctx, 0);
}
/* CGError CGDisplayFade(token, duration, startBlend, endBlend, r, g, b, synchronous) /
 * CGReleaseDisplayFadeReservation(token) */
void s_cg_success(CpuCtx *ctx) { ret_i32(ctx, 0); }

/* CoreVideo: display links sem thread (callback gravado, nunca chamado). */
struct DisplayLinkObj {
    uint32_t magic = 0x5CD15C1Cu;
    uint32_t display = kMainDisplay;
    bool running = false;
    uint64_t callback = 0, user_info = 0;
};
HandleRegistry<DisplayLinkObj> &links() {
    static auto *r = new HandleRegistry<DisplayLinkObj>();
    return *r;
}
constexpr int32_t kCVReturnSuccess = 0, kCVReturnInvalidArgument = -6661;

/* CVReturn CVDisplayLinkCreateWithActiveCGDisplays(CVDisplayLinkRef *out) */
void s_CVDisplayLinkCreateWithActiveCGDisplays(CpuCtx *ctx) {
    if (!a0(ctx)) return ret_i32(ctx, kCVReturnInvalidArgument);
    store<uint64_t>(a0(ctx), links().make());
    ret_i32(ctx, kCVReturnSuccess);
}
/* CVReturn CVDisplayLinkCreateWithCGDisplay(CGDirectDisplayID, CVDisplayLinkRef *out) */
void s_CVDisplayLinkCreateWithCGDisplay(CpuCtx *ctx) {
    if (!a1(ctx)) return ret_i32(ctx, kCVReturnInvalidArgument);
    const uint64_t h = links().make();
    links().with(h, [&](DisplayLinkObj &l) { l.display = u32(a0(ctx)); });
    store<uint64_t>(a1(ctx), h);
    ret_i32(ctx, kCVReturnSuccess);
}
/* CVReturn CVDisplayLinkSetOutputCallback(CVDisplayLinkRef, CVDisplayLinkOutputCallback, void *userInfo) */
void s_CVDisplayLinkSetOutputCallback(CpuCtx *ctx) {
    const bool ok = links().with(a0(ctx), [&](DisplayLinkObj &l) {
        l.callback = a1(ctx);
        l.user_info = a2(ctx);
    });
    ret_i32(ctx, ok ? kCVReturnSuccess : kCVReturnInvalidArgument);
}
template <bool Run>
void s_CVDisplayLinkStartStop(CpuCtx *ctx) {
    const bool ok = links().with(a0(ctx), [&](DisplayLinkObj &l) { l.running = Run; });
    ret_i32(ctx, ok ? kCVReturnSuccess : kCVReturnInvalidArgument);
}
/* Boolean CVDisplayLinkIsRunning(CVDisplayLinkRef) */
void s_CVDisplayLinkIsRunning(CpuCtx *ctx) {
    bool r = false;
    links().with(a0(ctx), [&](DisplayLinkObj &l) { r = l.running; });
    ret_u32(ctx, r ? 1 : 0);
}
/* void CVDisplayLinkRelease(CVDisplayLinkRef) */
void s_CVDisplayLinkRelease(CpuCtx *ctx) {
    links().destroy(a0(ctx));
    ret(ctx);
}
/* CVTime CVDisplayLinkGetNominalOutputVideoRefreshPeriod(CVDisplayLinkRef):
 * {int64_t timeValue; int32_t timeScale; int32_t flags} (16 B, INTEGER) → rax, rdx = {1, 60, 0} */
void s_CVDisplayLinkGetNominalOutputVideoRefreshPeriod(CpuCtx *ctx) {
    ctx->rax = 1;
    ctx->rdx = static_cast<uint64_t>(static_cast<uint32_t>(kRefreshHz)); // flags (alto) = 0
    ret(ctx);
}
/* double CVDisplayLinkGetActualOutputVideoRefreshPeriod(CVDisplayLinkRef) */
void s_CVDisplayLinkGetActualOutputVideoRefreshPeriod(CpuCtx *ctx) {
    set_ret_f64(ctx, 1.0 / kRefreshHz);
    ret(ctx);
}
/* CVReturn CVDisplayLinkSetCurrentCGDisplayFromOpenGLContext(link, CGLContextObj, CGLPixelFormatObj) */
void s_cv_success(CpuCtx *ctx) { ret_i32(ctx, kCVReturnSuccess); }
/* void *CVPixelBufferGetBaseAddress(CVPixelBufferRef): nenhum pixel buffer headless → NULL */
void s_CVPixelBufferGetBaseAddress(CpuCtx *ctx) { ret_u64(ctx, 0); }
/* void CVBufferRelease(CVBufferRef) */
void s_cv_void(CpuCtx *ctx) { ret(ctx); }

/* ==== Foundation ===================================================================================== */

std::string user_name() {
    if (det()) return "sc_user";
#if defined(__APPLE__)
    if (const passwd *pw = ::getpwuid(::getuid()); pw && pw->pw_name) return pw->pw_name;
#endif
    if (const char *u = std::getenv("USER")) return u;
    return "sc_user";
}

std::string home_dir() {
    if (det()) return "/tmp/sc_home";
    if (const char *h = std::getenv("HOME")) return h;
    return "/tmp/sc_home";
}

std::string host_name() {
    if (det()) return "sc_host";
    char buf[256] = {};
    if (::gethostname(buf, sizeof buf - 1) != 0 || !buf[0]) return "sc_host";
    std::string h = buf;
    if (h.size() > 6 && h.compare(h.size() - 6, 6, ".local") == 0) h.resize(h.size() - 6);
    return h;
}

#if defined(__APPLE__)
/* Cache de objetos CF imortais (resultado "autoreleased" no Foundation real). */
std::mutex g_cf_cache_mu;
std::map<std::string, uint64_t> *g_cf_cache = new std::map<std::string, uint64_t>();
uint64_t cached_cfstring(const std::string &key, const std::string &value) {
    Lock g(g_cf_cache_mu);
    auto it = g_cf_cache->find(key);
    if (it != g_cf_cache->end()) return it->second;
    const uint64_t s = make_cfstring(value);
    g_cf_cache->emplace(key, s);
    return s;
}
#endif

/* void NSLog(NSString *format, ...): formato cru no stderr (sem %@: não há runtime ObjC). */
void s_NSLog(CpuCtx *ctx) {
#if defined(__APPLE__)
    if (!globals().cfg.quiet) std::fprintf(stderr, "sc: NSLog: %s\n", cfstr_to_utf8(a0(ctx)).c_str());
#else
    if (!globals().cfg.quiet) std::fprintf(stderr, "sc: NSLog (formato não decodificado)\n");
#endif
    ret(ctx);
}
/* NSString *NSUserName(void) */
void s_NSUserName(CpuCtx *ctx) {
#if defined(__APPLE__)
    ret_u64(ctx, cached_cfstring("NSUserName", user_name()));
#else
    ret_u64(ctx, 0);
#endif
}
/* Class NSClassFromString(NSString *) → Nil (runtime ObjC não emulado, D8) */
void s_NSClassFromString(CpuCtx *ctx) {
#if defined(__APPLE__)
    log_once(("NSClassFromString:" + cfstr_to_utf8(a0(ctx))).c_str(), "NSClassFromString(@\"%s\") → Nil (D8)", cfstr_to_utf8(a0(ctx)).c_str());
#endif
    ret_u64(ctx, 0);
}
/* NSArray *NSSearchPathForDirectoriesInDomains(NSSearchPathDirectory, NSSearchPathDomainMask, BOOL expandTilde) */
const char *search_path_suffix(uint64_t dir) {
    switch (dir) {
    case 1: return "/Applications";
    case 4: return "/Developer";
    case 5: return "/Library";
    case 7: return "/Users";
    case 9: return "/Documents";
    case 12: return "/Desktop";
    case 13: return "/Library/Caches";
    case 14: return "/Library/Application Support";
    case 15: return "/Downloads";
    case 17: return "/Movies";
    case 18: return "/Music";
    case 19: return "/Pictures";
    case 21: return "/Public";
    case 22: return "/Library/PreferencePanes";
    default: return nullptr;
    }
}
void s_NSSearchPathForDirectoriesInDomains(CpuCtx *ctx) {
#if defined(__APPLE__)
    const uint64_t dir = a0(ctx), mask = a1(ctx);
    const bool tilde = (a2(ctx) & 0xFF) != 0;
    const std::string key = "NSSearchPath:" + std::to_string(dir) + ":" + std::to_string(mask) + ":" + std::to_string(tilde);
    {
        Lock g(g_cf_cache_mu);
        auto it = g_cf_cache->find(key);
        if (it != g_cf_cache->end()) return ret_u64(ctx, it->second);
    }
    std::vector<std::string> paths;
    if (const char *suf = search_path_suffix(dir)) {
        if (mask & 1) paths.push_back((tilde ? home_dir() : std::string("~")) + suf); // NSUserDomainMask
        if (mask & 2) paths.push_back(suf);                                           // NSLocalDomainMask
    }
    std::vector<CFStringRef> strs;
    for (const std::string &p : paths) strs.push_back(CFStringCreateWithCString(kCFAllocatorDefault, p.c_str(), kCFStringEncodingUTF8));
    CFArrayRef arr = CFArrayCreate(kCFAllocatorDefault, reinterpret_cast<const void **>(strs.data()), static_cast<CFIndex>(strs.size()),
                                   &kCFTypeArrayCallBacks);
    for (CFStringRef s : strs) CFRelease(s);
    Lock g(g_cf_cache_mu);
    auto [it, fresh] = g_cf_cache->emplace(key, addr(arr));
    if (!fresh) CFRelease(arr);
    ret_u64(ctx, it->second);
#else
    ret_u64(ctx, 0);
#endif
}

/* ==== IOKit: nenhum serviço encontrado =============================================================== */

constexpr int32_t kIOReturnNotFound = static_cast<int32_t>(0xE00002F0u);
constexpr uint32_t kEmptyIterator = 0x5C17u;

/* kern_return_t IOMasterPort(mach_port_t bootstrap, mach_port_t *master) */
void s_IOMasterPort(CpuCtx *ctx) {
    if (a1(ctx)) store<uint32_t>(a1(ctx), 0); // kIOMasterPortDefault
    ret_i32(ctx, 0);
}
/* CFMutableDictionaryRef IOServiceMatching(const char *name) / IOBSDNameMatching(port, options, bsdName):
 * dicionário real (o consumidor, IOServiceGetMatchingService(s), libera uma referência). */
uint64_t matching_dict(const char *key, uint64_t value) {
#if defined(__APPLE__)
    CFMutableDictionaryRef d =
        CFDictionaryCreateMutable(kCFAllocatorDefault, 0, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    if (value) {
        CFStringRef k = CFStringCreateWithCString(kCFAllocatorDefault, key, kCFStringEncodingUTF8);
        CFStringRef v = CFStringCreateWithCString(kCFAllocatorDefault, ptr<const char>(value), kCFStringEncodingUTF8);
        if (k && v) CFDictionarySetValue(d, k, v);
        if (k) CFRelease(k);
        if (v) CFRelease(v);
    }
    return addr(d);
#else
    (void)key;
    (void)value;
    return 0;
#endif
}
void s_IOServiceMatching(CpuCtx *ctx) { ret_u64(ctx, matching_dict("IOProviderClass", a0(ctx))); }
void s_IOBSDNameMatching(CpuCtx *ctx) { ret_u64(ctx, matching_dict("BSD Name", a2(ctx))); }
void release_matching(uint64_t d) {
#if defined(__APPLE__)
    if (d) CFRelease(cf(d));
#else
    (void)d;
#endif
}
/* io_service_t IOServiceGetMatchingService(mach_port_t, CFDictionaryRef matching): consome matching */
void s_IOServiceGetMatchingService(CpuCtx *ctx) {
    release_matching(a1(ctx));
    ret_u32(ctx, 0);
}
/* kern_return_t IOServiceGetMatchingServices(mach_port_t, CFDictionaryRef, io_iterator_t *existing) */
void s_IOServiceGetMatchingServices(CpuCtx *ctx) {
    release_matching(a1(ctx));
    if (a2(ctx)) store<uint32_t>(a2(ctx), kEmptyIterator);
    ret_i32(ctx, 0);
}
/* io_object_t IOIteratorNext(io_iterator_t) → 0 (fim) */
void s_IOIteratorNext(CpuCtx *ctx) { ret_u32(ctx, 0); }
/* kern_return_t IOObjectRelease(io_object_t) */
void s_IOObjectRelease(CpuCtx *ctx) { ret_i32(ctx, 0); }
/* CFTypeRef IORegistryEntryCreateCFProperty(entry, CFStringRef key, CFAllocatorRef, IOOptionBits) */
void s_IORegistryEntryCreateCFProperty(CpuCtx *ctx) { ret_u64(ctx, 0); }
/* kern_return_t IORegistryEntryCreateCFProperties(entry, CFMutableDictionaryRef *props, CFAllocatorRef, IOOptionBits) */
void s_IORegistryEntryCreateCFProperties(CpuCtx *ctx) {
#if defined(__APPLE__)
    if (a1(ctx))
        store<uint64_t>(a1(ctx), addr(CFDictionaryCreateMutable(kCFAllocatorDefault, 0, &kCFTypeDictionaryKeyCallBacks,
                                                                &kCFTypeDictionaryValueCallBacks)));
    ret_i32(ctx, 0);
#else
    if (a1(ctx)) store<uint64_t>(a1(ctx), 0);
    ret_i32(ctx, kIOReturnNotFound);
#endif
}
/* kern_return_t IORegistryEntryGetName(io_registry_entry_t, io_name_t name /\* char[128] *\/) */
void s_IORegistryEntryGetName(CpuCtx *ctx) {
    if (a1(ctx)) store<char>(a1(ctx), 0);
    ret_i32(ctx, 0);
}
/* kern_return_t IORegistryEntryGetParentEntry(entry, const io_name_t plane, io_registry_entry_t *parent) */
void s_IORegistryEntryGetParentEntry(CpuCtx *ctx) {
    if (a2(ctx)) store<uint32_t>(a2(ctx), 0);
    ret_i32(ctx, kIOReturnNotFound);
}

/* ==== Security: nenhum Keychain é aberto ============================================================ */

constexpr int32_t errSecItemNotFound = -25300, errSecNoSuchKeychain = -25294;

/* OSStatus SecKeychainOpen(const char *path, SecKeychainRef *keychain) */
void s_SecKeychainOpen(CpuCtx *ctx) {
    if (a1(ctx)) store<uint64_t>(a1(ctx), 0);
    ret_i32(ctx, errSecNoSuchKeychain);
}
/* OSStatus SecKeychainSearchCreateFromAttributes(CFTypeRef, SecItemClass, const SecKeychainAttributeList *,
 *                                                SecKeychainSearchRef *searchRef) */
void s_SecKeychainSearchCreateFromAttributes(CpuCtx *ctx) {
    if (a3(ctx)) store<uint64_t>(a3(ctx), 0);
    ret_i32(ctx, errSecItemNotFound);
}
/* OSStatus SecKeychainSearchCopyNext(SecKeychainSearchRef, SecKeychainItemRef *itemRef) */
void s_SecKeychainSearchCopyNext(CpuCtx *ctx) {
    if (a1(ctx)) store<uint64_t>(a1(ctx), 0);
    ret_i32(ctx, errSecItemNotFound);
}
/* OSStatus SecKeychainItemCopyContent(SecKeychainItemRef, SecItemClass *, SecKeychainAttributeList *,
 *                                     UInt32 *length, void **outData) */
void s_SecKeychainItemCopyContent(CpuCtx *ctx) {
    if (a3(ctx)) store<uint32_t>(a3(ctx), 0);
    if (a4(ctx)) store<uint64_t>(a4(ctx), 0);
    ret_i32(ctx, errSecItemNotFound);
}
/* OSStatus SecKeychainItemFreeContent(SecKeychainAttributeList *, void *data) */
void s_SecKeychainItemFreeContent(CpuCtx *ctx) { ret_i32(ctx, 0); }
/* OSStatus SecCertificateGetData(SecCertificateRef, CSSM_DATA *data /\* {size_t Length; uint8 *Data} *\/) */
void s_SecCertificateGetData(CpuCtx *ctx) {
    if (a1(ctx)) {
        store<uint64_t>(a1(ctx), 0);
        store<uint64_t>(a1(ctx) + 8, 0);
    }
    ret_i32(ctx, errSecItemNotFound);
}

/* ==== SystemConfiguration ============================================================================ */

/* CFStringRef SCDynamicStoreCopyLocalHostName(SCDynamicStoreRef): +1 ("sc_host" no modo D9) */
void s_SCDynamicStoreCopyLocalHostName(CpuCtx *ctx) {
#if defined(__APPLE__)
    ret_u64(ctx, make_cfstring(host_name()));
#else
    ret_u64(ctx, 0);
#endif
}

constexpr Entry kPlatform[] = {
    // libobjc.A.dylib (42)
    SC_SHIM("_objc_msgSend", s_objc_msgSend),
    SC_SHIM("_objc_msgSendSuper2", s_objc_msgSendSuper2),
    SC_SHIM("_objc_msgSend_stret", s_objc_msgSend_stret),
    SC_SHIM("_sel_getUid", s_sel_getUid),
    SC_SHIM("_objc_autoreleasePoolPush", s_objc_autoreleasePoolPush),
    SC_SHIM("_objc_retain", s_objc_retain),
    SC_SHIM("_objc_getClass", s_objc_getClass),
    SC_SHIM("_objc_lookUpClass", s_objc_lookUpClass),
    SC_SHIM("_objc_getMetaClass", s_objc_getMetaClass),
    SC_SHIM("_objc_getRequiredClass", s_objc_getRequiredClass),
    SC_SHIM("_objc_getProtocol", s_objc_getProtocol),
    SC_SHIM("_objc_copyClassNamesForImage", s_objc_copyClassNamesForImage),
    SC_SHIM("_objc_loadClassref", s_objc_loadClassref),
    SC_SHIM("_objc_allocateClassPair", s_objc_nil),
    SC_SHIM("_objc_readClassPair", s_objc_nil),
    SC_SHIM("_objc_initializeClassPair", s_objc_nil),
    SC_SHIM("_objc_registerClassPair", s_objc_void),
    SC_SHIM("_objc_constructInstance", s_objc_constructInstance),
    SC_SHIM("_objc_copyStruct", s_objc_copyStruct),
    SC_SHIM("_objc_enumerationMutation", s_objc_enumerationMutation),
    SC_SHIM("_object_getClass", s_object_getClass),
    SC_SHIM("_object_getIndexedIvars", s_objc_nil),
    SC_SHIM("_object_getIvar", s_objc_nil),
    SC_SHIM("_object_setIvar", s_objc_void),
    SC_SHIM("_class_addMethod", s_objc_no),
    SC_SHIM("_class_addProperty", s_objc_no),
    SC_SHIM("_class_addProtocol", s_objc_no),
    SC_SHIM("_class_respondsToSelector", s_objc_no),
    SC_SHIM("_class_replaceMethod", s_objc_nil),
    SC_SHIM("_class_getInstanceMethod", s_objc_nil),
    SC_SHIM("_class_getInstanceVariable", s_objc_nil),
    SC_SHIM("_class_getInstanceSize", s_class_getInstanceSize),
    SC_SHIM("_class_getIvarLayout", s_class_getIvarLayout),
    SC_SHIM("_class_getName", s_class_getName),
    SC_SHIM("_class_getSuperclass", s_class_getSuperclass),
    SC_SHIM("_class_isMetaClass", s_class_isMetaClass),
    SC_SHIM("_ivar_getName", s_ivar_getName),
    SC_SHIM("_ivar_getOffset", s_ivar_getOffset),
    SC_SHIM("_method_setImplementation", s_objc_nil),
    SC_SHIM("_property_copyAttributeList", s_property_copyAttributeList),
    SC_SHIM("_protocol_getMethodDescription", s_protocol_getMethodDescription),
    SC_SHIM("_protocol_getName", s_protocol_getName),
    // CoreFoundation (12; _CFAbsoluteTimeGetCurrent está na tabela core, relógio D9)
    SC_SHIM("_CFStringCreateWithCString", s_CFStringCreateWithCString),
    SC_SHIM("_CFStringCreateWithBytes", s_CFStringCreateWithBytes),
    SC_SHIM("_CFStringGetCStringPtr", s_CFStringGetCStringPtr),
    SC_SHIM("_CFStringCompare", s_CFStringCompare),
    SC_SHIM("_CFArrayCreate", s_CFArrayCreate),
    SC_SHIM("_CFArrayGetCount", s_CFArrayGetCount),
    SC_SHIM("_CFArrayGetValueAtIndex", s_CFArrayGetValueAtIndex),
    SC_SHIM("_CFDictionaryGetValue", s_CFDictionaryGetValue),
    SC_SHIM("_CFGetTypeID", s_CFGetTypeID),
    SC_SHIM("_CFDataGetTypeID", s_CFDataGetTypeID),
    SC_SHIM("_CFRelease", s_CFRelease),
    SC_SHIM("_CFUserNotificationDisplayAlert", s_CFUserNotificationDisplayAlert),
    // AudioToolbox (11)
    SC_SHIM("_NewAUGraph", s_NewAUGraph),
    SC_SHIM("_DisposeAUGraph", s_DisposeAUGraph),
    SC_SHIM("_AUGraphAddNode", s_AUGraphAddNode),
    SC_SHIM("_AUGraphNodeInfo", s_AUGraphNodeInfo),
    SC_SHIM("_AUGraphOpen", s_AUGraphState<0>),
    SC_SHIM("_AUGraphInitialize", s_AUGraphState<1>),
    SC_SHIM("_AUGraphStart", s_AUGraphState<2>),
    SC_SHIM("_AUGraphStop", s_AUGraphState<3>),
    SC_SHIM("_AUGraphClose", s_AUGraphState<4>),
    SC_SHIM("_AUGraphConnectNodeInput", s_AUGraphConnectNodeInput),
    SC_SHIM("_AUGraphSetNodeInputCallback", s_AUGraphSetNodeInputCallback),
    // AudioUnit (4)
    SC_SHIM("_AudioUnitSetProperty", s_AudioUnitSetProperty),
    SC_SHIM("_AudioUnitSetParameter", s_audio_noerr),
    SC_SHIM("_AudioUnitUninitialize", s_audio_noerr),
    SC_SHIM("_AudioOutputUnitStop", s_audio_noerr),
    // CoreAudio (4)
    SC_SHIM("_AudioObjectGetPropertyDataSize", s_AudioObjectGetPropertyDataSize),
    SC_SHIM("_AudioObjectGetPropertyData", s_AudioObjectGetPropertyData),
    SC_SHIM("_AudioObjectSetPropertyData", s_audio_noerr),
    SC_SHIM("_AudioDeviceSetProperty", s_audio_noerr),
    // CoreGraphics (14)
    SC_SHIM("_CGMainDisplayID", s_CGMainDisplayID),
    SC_SHIM("_CGGetActiveDisplayList", s_CGGetActiveDisplayList),
    SC_SHIM("_CGDisplayCopyDisplayMode", s_CGDisplayCopyDisplayMode),
    SC_SHIM("_CGDisplayCopyAllDisplayModes", s_CGDisplayCopyAllDisplayModes),
    SC_SHIM("_CGDisplayModeGetWidth", s_CGDisplayModeGetWidth),
    SC_SHIM("_CGDisplayModeGetHeight", s_CGDisplayModeGetHeight),
    SC_SHIM("_CGDisplayModeGetRefreshRate", s_CGDisplayModeGetRefreshRate),
    SC_SHIM("_CGDisplayModeCopyPixelEncoding", s_CGDisplayModeCopyPixelEncoding),
    SC_SHIM("_CGDisplayScreenSize", s_CGDisplayScreenSize),
    SC_SHIM("_CGDisplayUsesOpenGLAcceleration", s_CGDisplayUsesOpenGLAcceleration),
    SC_SHIM("_CGDisplayIDToOpenGLDisplayMask", s_CGDisplayIDToOpenGLDisplayMask),
    SC_SHIM("_CGAcquireDisplayFadeReservation", s_CGAcquireDisplayFadeReservation),
    SC_SHIM("_CGDisplayFade", s_cg_success),
    SC_SHIM("_CGReleaseDisplayFadeReservation", s_cg_success),
    // CoreVideo (14)
    SC_SHIM("_CVDisplayLinkCreateWithActiveCGDisplays", s_CVDisplayLinkCreateWithActiveCGDisplays),
    SC_SHIM("_CVDisplayLinkCreateWithCGDisplay", s_CVDisplayLinkCreateWithCGDisplay),
    SC_SHIM("_CVDisplayLinkSetOutputCallback", s_CVDisplayLinkSetOutputCallback),
    SC_SHIM("_CVDisplayLinkStart", s_CVDisplayLinkStartStop<true>),
    SC_SHIM("_CVDisplayLinkStop", s_CVDisplayLinkStartStop<false>),
    SC_SHIM("_CVDisplayLinkIsRunning", s_CVDisplayLinkIsRunning),
    SC_SHIM("_CVDisplayLinkRelease", s_CVDisplayLinkRelease),
    SC_SHIM("_CVDisplayLinkGetNominalOutputVideoRefreshPeriod", s_CVDisplayLinkGetNominalOutputVideoRefreshPeriod),
    SC_SHIM("_CVDisplayLinkGetActualOutputVideoRefreshPeriod", s_CVDisplayLinkGetActualOutputVideoRefreshPeriod),
    SC_SHIM("_CVDisplayLinkSetCurrentCGDisplayFromOpenGLContext", s_cv_success),
    SC_SHIM("_CVPixelBufferGetBaseAddress", s_CVPixelBufferGetBaseAddress),
    SC_SHIM("_CVPixelBufferLockBaseAddress", s_cv_success),
    SC_SHIM("_CVPixelBufferUnlockBaseAddress", s_cv_success),
    SC_SHIM("_CVBufferRelease", s_cv_void),
    // Foundation (4)
    SC_SHIM("_NSLog", s_NSLog),
    SC_SHIM("_NSUserName", s_NSUserName),
    SC_SHIM("_NSClassFromString", s_NSClassFromString),
    SC_SHIM("_NSSearchPathForDirectoriesInDomains", s_NSSearchPathForDirectoriesInDomains),
    // IOKit (11)
    SC_SHIM("_IOMasterPort", s_IOMasterPort),
    SC_SHIM("_IOServiceMatching", s_IOServiceMatching),
    SC_SHIM("_IOBSDNameMatching", s_IOBSDNameMatching),
    SC_SHIM("_IOServiceGetMatchingService", s_IOServiceGetMatchingService),
    SC_SHIM("_IOServiceGetMatchingServices", s_IOServiceGetMatchingServices),
    SC_SHIM("_IOIteratorNext", s_IOIteratorNext),
    SC_SHIM("_IOObjectRelease", s_IOObjectRelease),
    SC_SHIM("_IORegistryEntryCreateCFProperty", s_IORegistryEntryCreateCFProperty),
    SC_SHIM("_IORegistryEntryCreateCFProperties", s_IORegistryEntryCreateCFProperties),
    SC_SHIM("_IORegistryEntryGetName", s_IORegistryEntryGetName),
    SC_SHIM("_IORegistryEntryGetParentEntry", s_IORegistryEntryGetParentEntry),
    // Security (6)
    SC_SHIM("_SecKeychainOpen", s_SecKeychainOpen),
    SC_SHIM("_SecKeychainSearchCreateFromAttributes", s_SecKeychainSearchCreateFromAttributes),
    SC_SHIM("_SecKeychainSearchCopyNext", s_SecKeychainSearchCopyNext),
    SC_SHIM("_SecKeychainItemCopyContent", s_SecKeychainItemCopyContent),
    SC_SHIM("_SecKeychainItemFreeContent", s_SecKeychainItemFreeContent),
    SC_SHIM("_SecCertificateGetData", s_SecCertificateGetData),
    // SystemConfiguration (1)
    SC_SHIM("_SCDynamicStoreCopyLocalHostName", s_SCDynamicStoreCopyLocalHostName),
};

} // namespace

std::span<const Entry> table_platform() { return kPlatform; }

} // namespace sc_shim

void sc_platform_headless_reset() {
    using namespace sc_shim;
    graphs().clear();
    units().clear();
    links().clear();
}

void sc_shims_set_display_modes(const ScDisplayMode *modes, size_t count, ScDisplayMode current) {
#if defined(__APPLE__)
    using namespace sc_shim;
    std::lock_guard<std::mutex> lk(g_display_mu);
    for (CFDataRef m : g_display_modes) CFRelease(m);
    g_display_modes.clear();
    if (g_current_display_mode) {
        CFRelease(g_current_display_mode);
        g_current_display_mode = nullptr;
    }
    if (modes && count > 0) {
        g_display_modes.reserve(count);
        for (size_t i = 0; i < count; ++i) {
            if (modes[i].width > 0 && modes[i].height > 0)
                g_display_modes.push_back(make_mode_data(modes[i].width, modes[i].height, modes[i].refresh_hz));
        }
    }
    if (current.width > 0 && current.height > 0)
        g_current_display_mode = make_mode_data(current.width, current.height, current.refresh_hz);
#else
    (void)modes;
    (void)count;
    (void)current;
#endif
}
