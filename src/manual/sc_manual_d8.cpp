// sc_manual_d8.cpp — overrides `manual` iniciais de D8 (Fase 3, etapa 4/6).
//
// 1. EA::Debug::ExceptionHandlerApple (Core/UTFDiagnostics) — "handler de crash → override no-op" (D8).
//    Nenhum método toca portas Mach, threads ou sinais (task_set_exception_ports, mach_msg,
//    pthread_create, thread_get_state somem). Métodos que só mexem no estado do objeto reproduzem o
//    original campo a campo (disassembly do SimCitysub, offsets em comentário) para o resto do jogo
//    ver o mesmo objeto; InitMachHandler "instala" um handler virtual (devolve true) e RunTrapped
//    chama o callback guest direto, sem try/catch (uma exceção guest propaga como sem o trap, D7).
// 2. OriginSDK — a API C `Origin*` deste binário já é a variante offline (todas devolvem 0 ou "");
//    o override fixa esse comportamento; ValidateReceipt (recibo da App Store via ObjC + exit(173))
//    vira "recibo válido".
// 3. ARCLite (__ARCLite__load): +load do ARCLite, que remenda lazy pointers do runtime ObjC → no-op
//    (D3: a classe de __objc_nlclslist não roda; o override garante isso também no oráculo).
//
// Layout de EA::Debug::ExceptionHandlerApple (x86_64), do construtor em 0x1000ff7f0:
//   +0x00 ExceptionHandler *mpOwner         +0x08 bool mbEnabled     +0x09 bool mbExceptionOccurred
//   +0x0c Mode meMode                       +0x10 Action meAction    +0x14 int miReturnCode
//   +0x18 EA::Thread::AtomicInt<int>         +0x58..0x68 contexto     +0x70..0x8f códigos (16 B ×2)
//   +0x90 int nCodes                        +0x98/+0xa0 thread ids   +0xa8 char threadName[32]
//   +0xc8 eastl::fixed_string<char,128>     +0x170 exception type    +0x180 contexto (0x4d1 B)
//   +0x650 bool threadCreated               +0x654 mach port         +0x658 OldExceptionPorts (0x84 B)
//   +0x6dc bool machThreadRun               +0x6e0 pthread_t         +0x6e8 bool
//   mpThis (static) em 0x1011a3c70.
#include <atomic>
#include <cinttypes>
#include <cstdio>
#include <cstring>

#include "sc_manual.h"
#include "sc_runtime.h"

namespace {

constexpr uint64_t kImageBase = 0x100000000ull;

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
inline void zero(uint64_t a, size_t n) { std::memset(reinterpret_cast<void *>(static_cast<uintptr_t>(a)), 0, n); }
inline void ret(CpuCtx *ctx) { ctx->rsp += 8; }

/* Chamada guest a partir de um override: na entrada rsp ≡ 8 (mod 16); reserva 8 B como o
 * `push rbp` do original para o chamado receber rsp ≡ 8 (mod 16) após o push do retorno. */
void call_guest(CpuCtx *ctx, uint64_t host_fn) {
    const uint64_t rsp = ctx->rsp;
    ctx->rsp -= 8;
    sc_call_guest(ctx, host_fn);
    ctx->rsp = rsp;
}

void log_once(std::atomic<bool> &flag, const char *msg) {
    if (!flag.exchange(true)) std::fprintf(stderr, "sc: manual D8: %s\n", msg);
}

std::atomic<uint64_t> g_run_trapped_calls{0};

/* EA::StdC::Strlcpy(char*, const char*, size_t) (BSD strlcpy; devolve strlen(src)). */
uint64_t ea_strlcpy(uint64_t dst, uint64_t src, uint64_t n) {
    const char *s = reinterpret_cast<const char *>(static_cast<uintptr_t>(src));
    const size_t len = std::strlen(s);
    if (n) {
        const size_t c = len < n - 1 ? len : static_cast<size_t>(n - 1);
        std::memcpy(reinterpret_cast<void *>(static_cast<uintptr_t>(dst)), s, c);
        st<char>(dst + c, 0);
    }
    return len;
}

constexpr uint64_t kMpThis = 0x1011a3c70ull;
constexpr uint64_t kAtomicIntCtor = 0x1000074d0ull;    // EA::Thread::AtomicInt<int>::AtomicInt(int)
constexpr uint64_t kFixedStringCtor = 0x1000ff910ull;  // eastl::fixed_string<char,128,true>::fixed_string()
constexpr uint64_t kFixedStringDtor = 0x1000ff960ull;  // eastl::fixed_string<char,128,true>::~fixed_string()
constexpr uint64_t kEmptyDescription = 0x100e778abull; // literal de GetExceptionDescription com string vazia
constexpr uint64_t kOriginEmptyString = 0x100e8ae68ull; // "" de _OriginGetErrorDescription/_OriginGetErrorInfo

/* ---- lógica compartilhada ---------------------------------------------------------------------- */

/* SetMode(Mode): só com o handler desligado; kModeDefault(2) → 4; 4 → 3 (0x1000ff930). */
bool eha_set_mode(uint64_t self, uint32_t mode) {
    if (ld<uint8_t>(self + 0x08)) return false;
    uint32_t m = mode == 2 ? 4u : mode;
    if (m == 4) m = 3;
    st<uint32_t>(self + 0x0c, m);
    return true;
}

/* InitMachHandler headless: handler virtual "instalado", sem porta Mach nem thread. */
bool eha_init_mach_handler(uint64_t) { return true; }
void eha_shutdown_mach_handler(uint64_t) {}

/* SetEnabled(bool) (0x1000ff9d0), com Init/ShutdownMachHandler headless. */
bool eha_set_enabled(uint64_t self, bool en) {
    const uint32_t mode = ld<uint32_t>(self + 0x0c);
    const uint8_t cur = ld<uint8_t>(self + 0x08);
    const auto same = [&] { return ld<uint8_t>(self + 0x08) == static_cast<uint8_t>(en); };
    switch (mode) {
    case 3:
        if (en) {
            if (!cur) {
                const bool ok = eha_init_mach_handler(self);
                st<uint8_t>(self + 0x08, ok ? 1 : 0);
                return ok;
            }
            return same();
        }
        if (!cur) return same();
        eha_shutdown_mach_handler(self);
        st<uint8_t>(self + 0x08, 0);
        return true;
    case 1:
        st<uint8_t>(self + 0x08, en ? 1 : 0);
        return true;
    case 0:
        if (en) {
            if (!cur) {
                st<uint8_t>(self + 0x08, 0);
                return false;
            }
            return same();
        }
        if (cur) {
            st<uint8_t>(self + 0x08, 0);
            return true;
        }
        return same();
    default: return false;
    }
}

/* Construtor (0x1000ff7f0): o original não toca o SO; reproduzido na mesma ordem. */
void eha_construct(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi, owner = ctx->rsi;
    st<uint64_t>(self + 0x00, owner);
    st<uint16_t>(self + 0x08, 0);
    st<uint64_t>(self + 0x0c, 0x300000003ull);
    st<uint32_t>(self + 0x14, 0xFFFFFFFFu);
    ctx->rdi = self + 0x18;
    ctx->rsi = 0;
    call_guest(ctx, img(ctx, kAtomicIntCtor));
    st<uint32_t>(self + 0x90, 0);
    st<uint64_t>(self + 0x58, 0);
    st<uint64_t>(self + 0x60, 0);
    st<uint64_t>(self + 0x68, 0);
    st<uint64_t>(self + 0x98, 0);
    st<uint64_t>(self + 0xa0, 0);
    ctx->rdi = self + 0xc8;
    call_guest(ctx, img(ctx, kFixedStringCtor));
    st<uint64_t>(self + 0x170, 0);
    st<uint32_t>(self + 0x654, 0);
    zero(self + 0x180, 0x4d1);
    zero(self + 0x658, 0x84); // OldExceptionPorts::OldExceptionPorts()
    st<uint8_t>(self + 0x6dc, 1);
    st<uint8_t>(self + 0x6e8, 0);
    st<uint64_t>(img(ctx, kMpThis), self);
    st<uint64_t>(self + 0x6e0, 0);
    zero(self + 0xa8, 32);
    zero(self + 0x70, 32);
    eha_set_mode(self, 4);
}

/* Destrutor D2 (0x1000ff980): SetEnabled(false), mpThis = 0, ~fixed_string. */
void eha_destruct(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    eha_set_enabled(self, false);
    st<uint64_t>(img(ctx, kMpThis), 0);
    ctx->rdi = self + 0xc8;
    call_guest(ctx, img(ctx, kFixedStringDtor));
}

std::atomic<bool> g_logged_simulate{false}, g_logged_caught{false}, g_logged_mach{false}, g_logged_origin{false};

} // namespace

extern "C" {

/* ==== EA::Debug::ExceptionHandlerApple ============================================================== */

/* kern_return_t HandleMachException(...) — sem thread Mach nunca é chamado; KERN_FAILURE (5). */
void sc_fn_1000ff560(CpuCtx *ctx) {
    log_once(g_logged_mach, "ExceptionHandlerApple::HandleMachException chamado em modo headless (KERN_FAILURE)");
    ctx->rax = 5;
    ret(ctx);
}
/* void *MachThreadFunction() → 0 sem laço de mach_msg. */
void sc_fn_1000ff730(CpuCtx *ctx) {
    ctx->rax = 0;
    ret(ctx);
}
/* ExceptionHandlerApple::ExceptionHandlerApple(ExceptionHandler*) — C2 e C1. */
void sc_fn_1000ff7f0(CpuCtx *ctx) {
    eha_construct(ctx);
    ret(ctx);
}
void sc_fn_1000ff970(CpuCtx *ctx) {
    eha_construct(ctx);
    ret(ctx);
}
/* OldExceptionPorts::OldExceptionPorts() — C1 e C2: bzero(this, 0x84). */
void sc_fn_1000ff920(CpuCtx *ctx) {
    zero(ctx->rdi, 0x84);
    ret(ctx);
}
void sc_fn_1000ffcc0(CpuCtx *ctx) {
    zero(ctx->rdi, 0x84);
    ret(ctx);
}
/* bool SetMode(ExceptionHandler::Mode) */
void sc_fn_1000ff930(CpuCtx *ctx) {
    ctx->rax = eha_set_mode(ctx->rdi, static_cast<uint32_t>(ctx->rsi)) ? 1 : 0;
    ret(ctx);
}
/* ~ExceptionHandlerApple() — D2 e D1. */
void sc_fn_1000ff980(CpuCtx *ctx) {
    eha_destruct(ctx);
    ret(ctx);
}
void sc_fn_1000ffa60(CpuCtx *ctx) {
    eha_destruct(ctx);
    ret(ctx);
}
/* bool SetEnabled(bool) */
void sc_fn_1000ff9d0(CpuCtx *ctx) {
    ctx->rax = eha_set_enabled(ctx->rdi, (ctx->rsi & 0xFF) != 0) ? 1 : 0;
    ret(ctx);
}
/* bool InitSignalHandler() → false (como o original) */
void sc_fn_1000ffa70(CpuCtx *ctx) {
    ctx->rax = 0;
    ret(ctx);
}
/* void ShutdownSignalHandler() */
void sc_fn_1000ffa80(CpuCtx *ctx) { ret(ctx); }
/* bool InitMachHandler() → true sem task_set_exception_ports nem thread */
void sc_fn_1000ffa90(CpuCtx *ctx) {
    ctx->rax = eha_init_mach_handler(ctx->rdi) ? 1 : 0;
    ret(ctx);
}
/* void ShutdownMachHandler() */
void sc_fn_1000ffbf0(CpuCtx *ctx) {
    eha_shutdown_mach_handler(ctx->rdi);
    ret(ctx);
}
/* bool IsEnabled() const */
void sc_fn_1000ffcb0(CpuCtx *ctx) {
    ctx->rax = ld<uint8_t>(ctx->rdi + 0x08);
    ret(ctx);
}
/* kern_return_t ForwardMachException(...) → KERN_FAILURE (nenhuma porta antiga) */
void sc_fn_1000ffcd0(CpuCtx *ctx) {
    ctx->rax = 5;
    ret(ctx);
}
/* void ReadThreadExceptionContext(thread, uint32_t*) — sem thread_get_state */
void sc_fn_1000ffed0(CpuCtx *ctx) {
    ctx->rax = 0;
    ret(ctx);
}
/* void GetMachExceptionDescription(fixed_string&) — sem exceção Mach, a string fica como está */
void sc_fn_1001001b0(CpuCtx *ctx) { ret(ctx); }
/* void SetAction(Action, int returnCode) */
void sc_fn_1001004a0(CpuCtx *ctx) {
    st<uint32_t>(ctx->rdi + 0x10, static_cast<uint32_t>(ctx->rsi));
    st<uint32_t>(ctx->rdi + 0x14, static_cast<uint32_t>(ctx->rdx));
    ret(ctx);
}
/* Action GetAction(int *returnCode) const */
void sc_fn_1001004b0(CpuCtx *ctx) {
    if (ctx->rsi) st<uint32_t>(ctx->rsi, ld<uint32_t>(ctx->rdi + 0x14));
    ctx->rax = ld<uint32_t>(ctx->rdi + 0x10);
    ret(ctx);
}
/* void SimulateExceptionHandling(int) — headless: registra e não dispara callbacks/exit */
void sc_fn_1001004d0(CpuCtx *ctx) {
    log_once(g_logged_simulate, "ExceptionHandlerApple::SimulateExceptionHandling ignorado (headless)");
    ret(ctx);
}
/* bool RunTrapped(void (*fn)(void*), void *ctx): mbExceptionOccurred = false; fn(ctx); return
 * mbExceptionOccurred — sem try/catch nem std::runtime_error (D8). */
void sc_fn_100100640(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi, fn = ctx->rsi, arg = ctx->rdx;
    st<uint8_t>(self + 0x09, 0);
    ctx->rdi = arg;
    g_run_trapped_calls.fetch_add(1, std::memory_order_relaxed);
    call_guest(ctx, fn);
    ctx->rax = ld<uint8_t>(self + 0x09);
    ret(ctx);
}
/* void HandleCaughtCPPException(std::exception&) — marca a exceção, sem callbacks/rethrow/exit */
void sc_fn_100100700(CpuCtx *ctx) {
    log_once(g_logged_caught, "ExceptionHandlerApple::HandleCaughtCPPException em modo headless (só marca mbExceptionOccurred)");
    st<uint8_t>(ctx->rdi + 0x09, 1);
    ret(ctx);
}
/* const void *GetExceptionContext() const → this + 0x180 */
void sc_fn_1001008d0(CpuCtx *ctx) {
    ctx->rax = ctx->rdi + 0x180;
    ret(ctx);
}
/* pthread_t GetExceptionThreadId(pthread_t &out, char *name, size_t n) const */
void sc_fn_1001008e0(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi;
    st<uint64_t>(ctx->rsi, ld<uint64_t>(self + 0xa0));
    ea_strlcpy(ctx->rdx, self + 0xa8, ctx->rcx);
    ctx->rax = ld<uint64_t>(self + 0x98);
    ret(ctx);
}
/* size_t GetExceptionDescription(char *buf, size_t n) */
void sc_fn_100100920(CpuCtx *ctx) {
    const uint64_t self = ctx->rdi, buf = ctx->rsi, n = ctx->rdx;
    const uint64_t s = self + 0xc8;
    const bool empty = ld<uint64_t>(s) == ld<uint64_t>(s + 8);
    const uint64_t src = empty ? img(ctx, kEmptyDescription) : ld<uint64_t>(s);
    ea_strlcpy(buf, src, n);
    ctx->rax = buf ? std::strlen(reinterpret_cast<const char *>(static_cast<uintptr_t>(buf))) : 0;
    ret(ctx);
}

/* ==== OriginSDK (offline) =========================================================================== */

/* int Origin*(…) → 0 (ORIGIN_SUCCESS / sem dados), exatamente como a variante offline do binário. */
#define SC_ORIGIN_ZERO(addr)        \
    void sc_fn_##addr(CpuCtx *ctx) { \
        ctx->rax = 0;               \
        ret(ctx);                   \
    }
SC_ORIGIN_ZERO(10004f3e0) // _OriginCheckOnline
SC_ORIGIN_ZERO(10004f3f0) // _OriginDestroyHandle
SC_ORIGIN_ZERO(10004f400) // _OriginGetDefaultUser
SC_ORIGIN_ZERO(10004f430) // _OriginGetGameInfo
SC_ORIGIN_ZERO(10004f440) // _OriginGetPresenceVisibility
SC_ORIGIN_ZERO(10004f450) // _OriginGetProfileSync
SC_ORIGIN_ZERO(10004f460) // _OriginGetSetting
SC_ORIGIN_ZERO(10004f470) // _OriginQueryEntitlements
SC_ORIGIN_ZERO(10004f480) // _OriginQueryFriends
SC_ORIGIN_ZERO(10004f490) // _OriginQueryImage
SC_ORIGIN_ZERO(10004f4a0) // _OriginReadEnumeration
SC_ORIGIN_ZERO(10004f4b0) // _OriginReadEnumerationSync
SC_ORIGIN_ZERO(10004f4c0) // _OriginRegisterErrorCallback
SC_ORIGIN_ZERO(10004f4d0) // _OriginRegisterEventCallback
SC_ORIGIN_ZERO(10004f4e0) // _OriginRequestFriendUI
SC_ORIGIN_ZERO(10004f4f0) // _OriginRequestTicket
SC_ORIGIN_ZERO(10004f500) // _OriginRequestTicketSync
SC_ORIGIN_ZERO(10004f510) // _OriginSetPresence
SC_ORIGIN_ZERO(10004f520) // _OriginShowBrowserUI
SC_ORIGIN_ZERO(10004f530) // _OriginShowCheckoutUI
SC_ORIGIN_ZERO(10004f540) // _OriginShowComposeChatUI
SC_ORIGIN_ZERO(10004f550) // _OriginShowFindFriendsUI
SC_ORIGIN_ZERO(10004f560) // _OriginShowIGO
SC_ORIGIN_ZERO(10004f570) // _OriginShowStoreUI
SC_ORIGIN_ZERO(10004f580) // _OriginShutdown
SC_ORIGIN_ZERO(10004f5a0) // _OriginUpdate
SC_ORIGIN_ZERO(10004f5b0) // _OriginGetPresence
SC_ORIGIN_ZERO(10004f5c0) // _OriginShowStoreUIEX
#undef SC_ORIGIN_ZERO

/* int OriginStartup(…) → 0, modo offline */
void sc_fn_10004f590(CpuCtx *ctx) {
    log_once(g_logged_origin, "OriginStartup: modo offline (D8)");
    ctx->rax = 0;
    ret(ctx);
}
/* const char *OriginGetErrorDescription(int) / OriginGetErrorInfo(int) → "" da imagem */
void sc_fn_10004f410(CpuCtx *ctx) {
    ctx->rax = img(ctx, kOriginEmptyString);
    ret(ctx);
}
void sc_fn_10004f420(CpuCtx *ctx) {
    ctx->rax = img(ctx, kOriginEmptyString);
    ret(ctx);
}
/* void ValidateReceipt() — offline: recibo válido (sem ObjC nem exit(173)) */
void sc_fn_10004fc30(CpuCtx *ctx) { ret(ctx); }

/* ==== ARCLite ======================================================================================= */

/* static void __ARCLite__load() — no-op */
void sc_fn_100dbebc0(CpuCtx *ctx) { ret(ctx); }

} // extern "C"

namespace {

#define EHA "EA::Debug::ExceptionHandlerApple"
#define R_EHA "D8: handler de crash (ExceptionHandlerApple) headless, sem portas Mach/threads/sinais"
#define R_ORIGIN "D8: OriginSDK em modo offline"
constexpr ScManualOverride kOverrides[] = {
    {0x10004f3e0, "_OriginCheckOnline", sc_fn_10004f3e0, R_ORIGIN},
    {0x10004f3f0, "_OriginDestroyHandle", sc_fn_10004f3f0, R_ORIGIN},
    {0x10004f400, "_OriginGetDefaultUser", sc_fn_10004f400, R_ORIGIN},
    {0x10004f410, "_OriginGetErrorDescription", sc_fn_10004f410, R_ORIGIN},
    {0x10004f420, "_OriginGetErrorInfo", sc_fn_10004f420, R_ORIGIN},
    {0x10004f430, "_OriginGetGameInfo", sc_fn_10004f430, R_ORIGIN},
    {0x10004f440, "_OriginGetPresenceVisibility", sc_fn_10004f440, R_ORIGIN},
    {0x10004f450, "_OriginGetProfileSync", sc_fn_10004f450, R_ORIGIN},
    {0x10004f460, "_OriginGetSetting", sc_fn_10004f460, R_ORIGIN},
    {0x10004f470, "_OriginQueryEntitlements", sc_fn_10004f470, R_ORIGIN},
    {0x10004f480, "_OriginQueryFriends", sc_fn_10004f480, R_ORIGIN},
    {0x10004f490, "_OriginQueryImage", sc_fn_10004f490, R_ORIGIN},
    {0x10004f4a0, "_OriginReadEnumeration", sc_fn_10004f4a0, R_ORIGIN},
    {0x10004f4b0, "_OriginReadEnumerationSync", sc_fn_10004f4b0, R_ORIGIN},
    {0x10004f4c0, "_OriginRegisterErrorCallback", sc_fn_10004f4c0, R_ORIGIN},
    {0x10004f4d0, "_OriginRegisterEventCallback", sc_fn_10004f4d0, R_ORIGIN},
    {0x10004f4e0, "_OriginRequestFriendUI", sc_fn_10004f4e0, R_ORIGIN},
    {0x10004f4f0, "_OriginRequestTicket", sc_fn_10004f4f0, R_ORIGIN},
    {0x10004f500, "_OriginRequestTicketSync", sc_fn_10004f500, R_ORIGIN},
    {0x10004f510, "_OriginSetPresence", sc_fn_10004f510, R_ORIGIN},
    {0x10004f520, "_OriginShowBrowserUI", sc_fn_10004f520, R_ORIGIN},
    {0x10004f530, "_OriginShowCheckoutUI", sc_fn_10004f530, R_ORIGIN},
    {0x10004f540, "_OriginShowComposeChatUI", sc_fn_10004f540, R_ORIGIN},
    {0x10004f550, "_OriginShowFindFriendsUI", sc_fn_10004f550, R_ORIGIN},
    {0x10004f560, "_OriginShowIGO", sc_fn_10004f560, R_ORIGIN},
    {0x10004f570, "_OriginShowStoreUI", sc_fn_10004f570, R_ORIGIN},
    {0x10004f580, "_OriginShutdown", sc_fn_10004f580, R_ORIGIN},
    {0x10004f590, "_OriginStartup", sc_fn_10004f590, R_ORIGIN},
    {0x10004f5a0, "_OriginUpdate", sc_fn_10004f5a0, R_ORIGIN},
    {0x10004f5b0, "_OriginGetPresence", sc_fn_10004f5b0, R_ORIGIN},
    {0x10004f5c0, "_OriginShowStoreUIEX", sc_fn_10004f5c0, R_ORIGIN},
    {0x10004fc30, "__Z15ValidateReceiptv", sc_fn_10004fc30, "D8: OriginSDK offline - recibo da App Store (ObjC + exit(173)) aceito"},
    {0x1000ff560, "__ZN2EA5Debug21ExceptionHandlerApple19HandleMachExceptionEjjjiPxjPiPjjS4_S4_", sc_fn_1000ff560, R_EHA},
    {0x1000ff730, "__ZN2EA5Debug21ExceptionHandlerApple18MachThreadFunctionEv", sc_fn_1000ff730, R_EHA},
    {0x1000ff7f0, "__ZN2EA5Debug21ExceptionHandlerAppleC2EPNS0_16ExceptionHandlerE", sc_fn_1000ff7f0, R_EHA},
    {0x1000ff920, "__ZN2EA5Debug21ExceptionHandlerApple17OldExceptionPortsC1Ev", sc_fn_1000ff920, R_EHA},
    {0x1000ff930, "__ZN2EA5Debug21ExceptionHandlerApple7SetModeENS0_16ExceptionHandler4ModeE", sc_fn_1000ff930, R_EHA},
    {0x1000ff970, "__ZN2EA5Debug21ExceptionHandlerAppleC1EPNS0_16ExceptionHandlerE", sc_fn_1000ff970, R_EHA},
    {0x1000ff980, "__ZN2EA5Debug21ExceptionHandlerAppleD2Ev", sc_fn_1000ff980, R_EHA},
    {0x1000ff9d0, "__ZN2EA5Debug21ExceptionHandlerApple10SetEnabledEb", sc_fn_1000ff9d0, R_EHA},
    {0x1000ffa60, "__ZN2EA5Debug21ExceptionHandlerAppleD1Ev", sc_fn_1000ffa60, R_EHA},
    {0x1000ffa70, "__ZN2EA5Debug21ExceptionHandlerApple17InitSignalHandlerEv", sc_fn_1000ffa70, R_EHA},
    {0x1000ffa80, "__ZN2EA5Debug21ExceptionHandlerApple21ShutdownSignalHandlerEv", sc_fn_1000ffa80, R_EHA},
    {0x1000ffa90, "__ZN2EA5Debug21ExceptionHandlerApple15InitMachHandlerEv", sc_fn_1000ffa90, R_EHA},
    {0x1000ffbf0, "__ZN2EA5Debug21ExceptionHandlerApple19ShutdownMachHandlerEv", sc_fn_1000ffbf0, R_EHA},
    {0x1000ffcb0, "__ZNK2EA5Debug21ExceptionHandlerApple9IsEnabledEv", sc_fn_1000ffcb0, R_EHA},
    {0x1000ffcc0, "__ZN2EA5Debug21ExceptionHandlerApple17OldExceptionPortsC2Ev", sc_fn_1000ffcc0, R_EHA},
    {0x1000ffcd0, "__ZN2EA5Debug21ExceptionHandlerApple20ForwardMachExceptionEjjiPxj", sc_fn_1000ffcd0, R_EHA},
    {0x1000ffed0, "__ZN2EA5Debug21ExceptionHandlerApple26ReadThreadExceptionContextEjPj", sc_fn_1000ffed0, R_EHA},
    {0x1001001b0, "__ZN2EA5Debug21ExceptionHandlerApple27GetMachExceptionDescriptionERN5eastl12fixed_stringIcLi128ELb1ENS2_9allocatorEEE",
     sc_fn_1001001b0, R_EHA},
    {0x1001004a0, "__ZN2EA5Debug21ExceptionHandlerApple9SetActionENS0_16ExceptionHandler6ActionEi", sc_fn_1001004a0, R_EHA},
    {0x1001004b0, "__ZNK2EA5Debug21ExceptionHandlerApple9GetActionEPi", sc_fn_1001004b0, R_EHA},
    {0x1001004d0, "__ZN2EA5Debug21ExceptionHandlerApple25SimulateExceptionHandlingEi", sc_fn_1001004d0, R_EHA},
    {0x100100640, "__ZN2EA5Debug21ExceptionHandlerApple10RunTrappedEPFvPvES2_", sc_fn_100100640,
     "D8: RunTrapped chama o callback guest direto (sem try/catch nem task_set_exception_ports)"},
    {0x100100700, "__ZN2EA5Debug21ExceptionHandlerApple24HandleCaughtCPPExceptionERSt9exception", sc_fn_100100700, R_EHA},
    {0x1001008d0, "__ZNK2EA5Debug21ExceptionHandlerApple19GetExceptionContextEv", sc_fn_1001008d0, R_EHA},
    {0x1001008e0, "__ZNK2EA5Debug21ExceptionHandlerApple20GetExceptionThreadIdERP17_opaque_pthread_tPcm", sc_fn_1001008e0, R_EHA},
    {0x100100920, "__ZN2EA5Debug21ExceptionHandlerApple23GetExceptionDescriptionEPcm", sc_fn_100100920, R_EHA},
    {0x100dbebc0, "__ZL15__ARCLite__loadv", sc_fn_100dbebc0, "D8/D3: +load do ARCLite (patch de lazy pointers ObjC) nao roda"},
};
#undef EHA
#undef R_EHA
#undef R_ORIGIN

} // namespace

std::span<const ScManualOverride> sc_manual_d8_overrides() { return kOverrides; }
uint64_t sc_manual_d8_run_trapped_calls() { return g_run_trapped_calls.load(std::memory_order_relaxed); }
