/*
 * sc_shadow.cpp — ver sc_shadow.h.
 */
#include "sc_shadow.h"

#include <atomic>
#include <cerrno>
#include <cinttypes>
#include <cstdarg>
#include <cstdio>
#include <cstdlib>
#include <cstring>
#include <exception>
#include <mutex>
#include <sys/stat.h>

#include "sc_eh.h"
#include "sc_runtime.h"

namespace {

constexpr char kMagic[8] = {'S', 'C', 'S', 'H', 'R', 'E', 'C', '1'};
constexpr uint32_t kVersion = 1;
constexpr size_t kFixed = 440; /* até o nome */

std::mutex g_dir_mu;
std::string g_dir;

std::atomic<uint64_t> g_calls{0}, g_verified{0}, g_div{0}, g_repro{0}, g_orig_ex{0}, g_cand_ex{0};

void put_u32(std::vector<uint8_t> &v, uint32_t x) {
    for (int i = 0; i < 4; ++i) v.push_back(static_cast<uint8_t>(x >> (8 * i)));
}
void put_u64(std::vector<uint8_t> &v, uint64_t x) {
    for (int i = 0; i < 8; ++i) v.push_back(static_cast<uint8_t>(x >> (8 * i)));
}
uint32_t get_u32(const uint8_t *p) {
    uint32_t x = 0;
    for (int i = 0; i < 4; ++i) x |= static_cast<uint32_t>(p[i]) << (8 * i);
    return x;
}
uint64_t get_u64(const uint8_t *p) {
    uint64_t x = 0;
    for (int i = 0; i < 8; ++i) x |= static_cast<uint64_t>(p[i]) << (8 * i);
    return x;
}

/* GPRs + rip + rflags na ordem do formato (= ordem da struct). */
uint64_t *gpr_ptr(CpuCtx &c, int i) {
    uint64_t *const r[18] = {&c.rax, &c.rcx, &c.rdx, &c.rbx, &c.rsp, &c.rbp, &c.rsi, &c.rdi, &c.r8,
                             &c.r9,  &c.r10, &c.r11, &c.r12, &c.r13, &c.r14, &c.r15, &c.rip, &c.rflags};
    return r[i];
}

bool mkdirs(const std::string &path) {
    std::string cur;
    for (size_t i = 0; i <= path.size(); ++i) {
        if (i == path.size() || path[i] == '/') {
            if (!cur.empty() && ::mkdir(cur.c_str(), 0755) != 0 && errno != EEXIST) return false;
        }
        if (i < path.size()) cur.push_back(path[i]);
    }
    return true;
}

bool write_file(const std::string &path, const void *p, size_t n) {
    const std::string tmp = path + ".tmp";
    FILE *f = std::fopen(tmp.c_str(), "wb");
    if (!f) return false;
    const bool ok = std::fwrite(p, 1, n, f) == n;
    if (std::fclose(f) != 0 || !ok) {
        std::remove(tmp.c_str());
        return false;
    }
    return std::rename(tmp.c_str(), path.c_str()) == 0;
}

std::string safe_name(const char *name) {
    std::string s = name ? name : "anon";
    for (char &ch : s) {
        const bool ok = (ch >= 'a' && ch <= 'z') || (ch >= 'A' && ch <= 'Z') || (ch >= '0' && ch <= '9') || ch == '_' ||
                        ch == '-' || ch == '.';
        if (!ok) ch = '_';
    }
    if (s.empty() || s[0] == '.') s.insert(s.begin(), '_');
    return s;
}

/* Amostragem determinística 1/k: seq 0, k, 2k, … */
bool sampled(ScShadowSite *site, uint64_t *seq_out) {
    const uint64_t seq = __atomic_fetch_add(&site->seq, 1, __ATOMIC_RELAXED);
    *seq_out = seq;
    return site->sample_k != 0 && seq % site->sample_k == 0;
}

struct Saved {
    uint64_t rsp, rbp, rbx, r12, r13, r14, r15;
};
Saved save_callee(const CpuCtx &c) { return {c.rsp, c.rbp, c.rbx, c.r12, c.r13, c.r14, c.r15}; }
void restore_callee(CpuCtx &c, const Saved &s) {
    c.rsp = s.rsp;
    c.rbp = s.rbp;
    c.rbx = s.rbx;
    c.r12 = s.r12;
    c.r13 = s.r13;
    c.r14 = s.r14;
    c.r15 = s.r15;
}

void set_what(ScFfiError *err, const char *fmt, uint64_t a, uint64_t b) {
    if (err) std::snprintf(err->what, sizeof err->what, fmt, a, b);
}

std::string hex16(uint64_t h) {
    char b[17];
    std::snprintf(b, sizeof b, "%016" PRIx64, h);
    return b;
}

} // namespace

/* ================================================================================================
 * 1. fronteira FFI
 * ================================================================================================ */

extern "C" int32_t sc_ffi_catch_guest(CpuCtx *ctx, ScFn fn, ScFfiError *err) {
    ScFfiError local;
    if (!err) err = &local;
    *err = ScFfiError{};
    const Saved entry = save_callee(*ctx);
    try {
        sc_push64(ctx, kScGuestReturnSentinel);
        fn(ctx);
        return SC_FFI_OK;
    } catch (const ScGuestExceptionHandle &h) {
        restore_callee(*ctx, entry);
        ctx->rax = ctx->rdx = 0;
        ScGuestException *ex = h.ex;
        err->status = SC_FFI_GUEST_EXCEPTION;
        err->obj = ex ? ex->obj : 0;
        err->type_info = ex ? ex->type_info : 0;
        if (!ex || ex->magic != kScEhMagic) {
            set_what(err, "exceção guest com cabeçalho inválido (%#" PRIx64 ", %#" PRIx64 ")", err->obj, 0);
            return err->status;
        }
        if (ex->catch_count != 0) {
            /* Ainda é a capturada de um handler ativo: quem destrói é o ___cxa_end_catch dele. */
            err->still_caught = 1;
            set_what(err, "exceção guest obj=%#" PRIx64 " ainda capturada (catch_count=%" PRIu64 ")", ex->obj,
                     ex->catch_count);
            return err->status;
        }
        set_what(err, "exceção guest obj=%#" PRIx64 " type_info=%#" PRIx64 " (destruída)", ex->obj, ex->type_info);
        /* Destrói como o ___cxa_end_catch faria: dtor guest + free. O dtor é código guest e pode,
         * em tese, lançar de novo — nunca deixamos escapar. */
        try {
            const uint64_t obj = ex->obj;
            if (ex->dtor) {
                ctx->rdi = obj;
                sc_call_guest(ctx, ex->dtor);
            }
            sc_cxa_free_exception(ctx, obj);
        } catch (...) {
            set_what(err, "exceção guest obj=%#" PRIx64 ": o destrutor lançou (%#" PRIx64 ")", err->obj, 0);
        }
        restore_callee(*ctx, entry);
        ctx->rax = ctx->rdx = 0;
        return err->status;
    } catch (const std::exception &e) {
        restore_callee(*ctx, entry);
        ctx->rax = ctx->rdx = 0;
        err->status = SC_FFI_HOST_EXCEPTION;
        std::snprintf(err->what, sizeof err->what, "exceção do host: %s", e.what());
        return err->status;
    } catch (...) {
        restore_callee(*ctx, entry);
        ctx->rax = ctx->rdx = 0;
        err->status = SC_FFI_HOST_EXCEPTION;
        std::snprintf(err->what, sizeof err->what, "exceção do host de tipo desconhecido");
        return err->status;
    }
}

/* ================================================================================================
 * 2. gravação
 * ================================================================================================ */

void sc_shadow_set_dir(const std::string &dir) {
    std::lock_guard<std::mutex> lk(g_dir_mu);
    g_dir = dir;
}

std::string sc_shadow_dir() {
    std::lock_guard<std::mutex> lk(g_dir_mu);
    if (!g_dir.empty()) return g_dir;
    const char *e = std::getenv("SC_SHADOW_DIR");
    return (e && *e) ? e : "repro";
}

uint64_t sc_shadow_fnv1a64(const uint8_t *p, size_t n, uint64_t h) {
    for (size_t i = 0; i < n; ++i) {
        h ^= p[i];
        h *= 0x100000001b3ull;
    }
    return h;
}

std::vector<uint8_t> sc_shadow_serialize(const char *name, uint64_t guest_addr, uint64_t seq, const CpuCtx &ctx,
                                         const ScShadowBuf *bufs, uint32_t n) {
    const std::string nm = name ? name : "";
    std::vector<uint8_t> v;
    size_t total = kFixed + nm.size() + 8;
    for (uint32_t i = 0; i < n; ++i) total += 16 + bufs[i].size;
    v.reserve(total);
    v.insert(v.end(), kMagic, kMagic + 8);
    put_u32(v, kVersion);
    put_u32(v, n);
    put_u64(v, guest_addr);
    put_u32(v, ctx.mxcsr);
    put_u32(v, static_cast<uint32_t>(nm.size()));
    put_u64(v, seq);
    CpuCtx c = ctx;
    for (int i = 0; i < 18; ++i) put_u64(v, *gpr_ptr(c, i));
    for (const ScXmm &x : ctx.xmm) v.insert(v.end(), x.u8, x.u8 + 16);
    v.insert(v.end(), nm.begin(), nm.end());
    for (uint32_t i = 0; i < n; ++i) {
        put_u64(v, bufs[i].addr);
        put_u32(v, bufs[i].size);
        put_u32(v, bufs[i].flags);
        const auto *p = static_cast<const uint8_t *>(bufs[i].host);
        if (bufs[i].size) v.insert(v.end(), p, p + bufs[i].size);
    }
    put_u64(v, sc_shadow_fnv1a64(v.data(), v.size()));
    return v;
}

namespace {

/* Grava `img` em <dir>/<site>/<hash>.bin (dedup pelo conteúdo). */
bool store_record(const std::string &dir, const char *site, const std::vector<uint8_t> &img, std::string *path) {
    /* Nome = FNV-1a do conteúdo com o campo seq zerado: a mesma entrada gravada em chamadas
     * diferentes deduplica (fica a primeira). */
    std::vector<uint8_t> key(img.begin(), img.end() - 8);
    std::memset(key.data() + 32, 0, 8);
    const uint64_t h = sc_shadow_fnv1a64(key.data(), key.size());
    const std::string d = dir + "/" + safe_name(site);
    if (!mkdirs(d)) {
        if (path) *path = "erro: não consegui criar " + d;
        return false;
    }
    const std::string p = d + "/" + hex16(h) + ".bin";
    struct stat st{};
    if (::stat(p.c_str(), &st) != 0 && !write_file(p, img.data(), img.size())) {
        if (path) *path = "erro: não consegui gravar " + p;
        return false;
    }
    if (path) *path = p;
    return true;
}

} // namespace

bool sc_shadow_record(ScShadowSite *site, const CpuCtx &ctx, const ScShadowBuf *bufs, uint32_t n, std::string *path) {
    if (path) path->clear();
    uint64_t seq = 0;
    if (!sampled(site, &seq)) return false;
    const std::vector<uint8_t> img = sc_shadow_serialize(site->name, site->guest_addr, seq, ctx, bufs, n);
    return store_record(sc_shadow_dir() + "/corpus", site->name, img, path);
}

bool sc_shadow_parse_record(const uint8_t *p, size_t n, ScShadowRecord *out, std::string *error) {
    auto fail = [&](const char *m) {
        if (error) *error = m;
        return false;
    };
    if (n < kFixed + 8) return fail("curto demais");
    if (std::memcmp(p, kMagic, 8) != 0) return fail("magic != SCSHREC1");
    if (get_u32(p + 8) != kVersion) return fail("versão desconhecida");
    if (sc_shadow_fnv1a64(p, n - 8) != get_u64(p + n - 8)) return fail("checksum FNV-1a não confere");
    ScShadowRecord r;
    const uint32_t nbufs = get_u32(p + 12);
    r.guest_addr = get_u64(p + 16);
    r.mxcsr = get_u32(p + 24);
    const uint32_t name_len = get_u32(p + 28);
    r.seq = get_u64(p + 32);
    for (int i = 0; i < 18; ++i) *gpr_ptr(r.ctx, i) = get_u64(p + 40 + 8 * i);
    for (int i = 0; i < 16; ++i) std::memcpy(r.ctx.xmm[i].u8, p + 184 + 16 * i, 16);
    r.ctx.mxcsr = r.mxcsr;
    size_t off = kFixed;
    const size_t end = n - 8;
    if (name_len > end - off) return fail("nome fora do arquivo");
    r.name.assign(reinterpret_cast<const char *>(p + off), name_len);
    off += name_len;
    for (uint32_t i = 0; i < nbufs; ++i) {
        if (end - off < 16) return fail("cabeçalho de buffer fora do arquivo");
        ScShadowRecBuf b;
        b.addr = get_u64(p + off);
        b.size = get_u32(p + off + 8);
        b.flags = get_u32(p + off + 12);
        off += 16;
        if (b.size > end - off) return fail("buffer fora do arquivo");
        b.bytes.assign(p + off, p + off + b.size);
        off += b.size;
        r.bufs.push_back(std::move(b));
    }
    if (off != end) return fail("bytes sobrando depois dos buffers");
    if (out) *out = std::move(r);
    return true;
}

bool sc_shadow_read_record(const std::string &path, ScShadowRecord *out, std::string *error) {
    FILE *f = std::fopen(path.c_str(), "rb");
    if (!f) {
        if (error) *error = "não consegui abrir " + path;
        return false;
    }
    std::vector<uint8_t> v;
    uint8_t buf[65536];
    size_t k;
    while ((k = std::fread(buf, 1, sizeof buf, f)) > 0) v.insert(v.end(), buf, buf + k);
    std::fclose(f);
    return sc_shadow_parse_record(v.data(), v.size(), out, error);
}

/* ================================================================================================
 * 3. shadow execution
 * ================================================================================================ */

ScShadowStats sc_shadow_stats() {
    return {g_calls.load(), g_verified.load(), g_div.load(), g_repro.load(), g_orig_ex.load(), g_cand_ex.load()};
}

void sc_shadow_reset_stats() {
    for (auto *a : {&g_calls, &g_verified, &g_div, &g_repro, &g_orig_ex, &g_cand_ex}) a->store(0);
}

namespace {

void snapshot(const ScShadowBuf *bufs, uint32_t n, std::vector<std::vector<uint8_t>> &out) {
    out.resize(n);
    for (uint32_t i = 0; i < n; ++i) {
        const auto *p = static_cast<const uint8_t *>(bufs[i].host);
        out[i].assign(p, p + bufs[i].size);
    }
}

void apply(const ScShadowBuf *bufs, uint32_t n, const std::vector<std::vector<uint8_t>> &in) {
    for (uint32_t i = 0; i < n; ++i)
        if (bufs[i].size) std::memcpy(bufs[i].host, in[i].data(), bufs[i].size);
}

void diag_add(std::string &d, int &count, const char *fmt, ...) __attribute__((format(printf, 3, 4)));
void diag_add(std::string &d, int &count, const char *fmt, ...) {
    if (++count > 8) return;
    char b[320];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(b, sizeof b, fmt, ap);
    va_end(ap);
    if (!d.empty()) d += "\n";
    d += b;
}

} // namespace

int32_t sc_shadow_verify(ScShadowSite *site, ScFn original, ScFn candidate, CpuCtx *ctx, const ScShadowBuf *bufs,
                         uint32_t n, ScShadowResult *res, bool rethrow_original) {
    ScShadowResult local;
    if (!res) res = &local;
    *res = ScShadowResult{};
    g_calls.fetch_add(1, std::memory_order_relaxed);
    uint64_t seq = 0;
    const bool doit = sampled(site, &seq) && candidate != nullptr;

    if (!doit) { /* só o original, exceção guest segue normalmente */
        sc_push64(ctx, kScGuestReturnSentinel);
        original(ctx);
        return SC_FFI_OK;
    }
    res->verified = true;
    g_verified.fetch_add(1, std::memory_order_relaxed);

    /* Entrada. */
    const CpuCtx in_ctx = *ctx;
    std::vector<std::vector<uint8_t>> in_bytes, a_bytes, b_bytes;
    snapshot(bufs, n, in_bytes);
    const std::vector<uint8_t> in_img = sc_shadow_serialize(site->name, site->guest_addr, seq, in_ctx, bufs, n);

    /* A: original, no ctx real. A exceção é guardada intacta para relançar depois. */
    std::exception_ptr a_exc;
    const Saved entry = save_callee(*ctx);
    try {
        sc_push64(ctx, kScGuestReturnSentinel);
        original(ctx);
    } catch (const ScGuestExceptionHandle &) {
        a_exc = std::current_exception();
        res->orig_status = SC_FFI_GUEST_EXCEPTION;
    } catch (...) {
        a_exc = std::current_exception();
        res->orig_status = SC_FFI_HOST_EXCEPTION;
    }
    if (res->orig_status != SC_FFI_OK) g_orig_ex.fetch_add(1, std::memory_order_relaxed);
    CpuCtx a_ctx = *ctx;
    if (res->orig_status != SC_FFI_OK) restore_callee(a_ctx, entry); /* comparável com o candidato */
    snapshot(bufs, n, a_bytes);

    /* B: candidato, sobre a mesma entrada, protegido. */
    apply(bufs, n, in_bytes);
    CpuCtx b_ctx = in_ctx;
    ScFfiError berr;
    res->cand_status = sc_ffi_catch_guest(&b_ctx, candidate, &berr);
    if (res->cand_status != SC_FFI_OK) g_cand_ex.fetch_add(1, std::memory_order_relaxed);
    snapshot(bufs, n, b_bytes);

    /* Volta o efeito provado do original. */
    apply(bufs, n, a_bytes);

    /* Comparação. */
    std::string &d = res->diag;
    int count = 0;
    if (res->orig_status != res->cand_status)
        diag_add(d, count, "status: original=%d candidato=%d%s%s", res->orig_status, res->cand_status,
                 berr.what[0] ? " — " : "", berr.what);
    if (res->orig_status == SC_FFI_OK && res->cand_status == SC_FFI_OK) {
        if ((a_ctx.rax ^ b_ctx.rax) & site->rax_mask)
            diag_add(d, count, "rax: %#" PRIx64 " vs %#" PRIx64 " (máscara %#" PRIx64 ")", a_ctx.rax, b_ctx.rax,
                     site->rax_mask);
        if ((a_ctx.rdx ^ b_ctx.rdx) & site->rdx_mask)
            diag_add(d, count, "rdx: %#" PRIx64 " vs %#" PRIx64 " (máscara %#" PRIx64 ")", a_ctx.rdx, b_ctx.rdx,
                     site->rdx_mask);
        for (int x = 0; x < 2; ++x)
            for (int l = 0; l < 2; ++l)
                if ((a_ctx.xmm[x].u64[l] ^ b_ctx.xmm[x].u64[l]) & site->xmm_mask[x][l])
                    diag_add(d, count, "xmm%d[lane64 %d]: %#" PRIx64 " vs %#" PRIx64, x, l, a_ctx.xmm[x].u64[l],
                             b_ctx.xmm[x].u64[l]);
        if (site->compare_callee_saved) {
            const Saved sa = save_callee(a_ctx), sb = save_callee(b_ctx);
            const char *names[7] = {"rsp", "rbp", "rbx", "r12", "r13", "r14", "r15"};
            const uint64_t va[7] = {sa.rsp, sa.rbp, sa.rbx, sa.r12, sa.r13, sa.r14, sa.r15};
            const uint64_t vb[7] = {sb.rsp, sb.rbp, sb.rbx, sb.r12, sb.r13, sb.r14, sb.r15};
            for (int i = 0; i < 7; ++i)
                if (va[i] != vb[i]) diag_add(d, count, "%s: %#" PRIx64 " vs %#" PRIx64, names[i], va[i], vb[i]);
        }
    }
    for (uint32_t i = 0; i < n; ++i) {
        if (bufs[i].flags & SC_SHADOW_VOLATILE) continue;
        uint32_t ndiff = 0, first = 0;
        for (uint32_t k = 0; k < bufs[i].size; ++k)
            if (a_bytes[i][k] != b_bytes[i][k]) {
                if (ndiff++ == 0) first = k;
            }
        if (ndiff)
            diag_add(d, count, "buf[%u] addr=%#" PRIx64 "+%#x: %#04x vs %#04x (%u bytes diferentes de %u%s)", i,
                     bufs[i].addr, first, a_bytes[i][first], b_bytes[i][first], ndiff, bufs[i].size,
                     (bufs[i].flags & SC_SHADOW_OUT) ? "" : "; buffer só de entrada foi escrito");
    }
    if (count > 8) d += "\n… (" + std::to_string(count - 8) + " diferenças a mais)";

    if (count) {
        res->diverged = true;
        g_div.fetch_add(1, std::memory_order_relaxed);
        std::string path;
        if (store_record(sc_shadow_dir(), site->name, in_img, &path)) {
            res->repro_path = path;
            g_repro.fetch_add(1, std::memory_order_relaxed);
            const std::string txt = path.substr(0, path.size() - 4) + ".txt";
            char head[256];
            std::snprintf(head, sizeof head, "site=%s guest=%#" PRIx64 " seq=%" PRIu64 " mxcsr=%#x\n",
                          site->name ? site->name : "?", site->guest_addr, seq, in_ctx.mxcsr);
            const std::string body = std::string(head) + d + "\n";
            /* a mesma entrada pode divergir de novo (dedup do .bin): o .txt acumula */
            if (FILE *f = std::fopen(txt.c_str(), "ab")) {
                std::fwrite(body.data(), 1, body.size(), f);
                std::fclose(f);
            }
        } else {
            res->repro_path = path; /* "erro: …" */
        }
    }

    /* O jogo segue com o resultado do original. */
    *ctx = a_ctx;
    if (a_exc) {
        if (rethrow_original) std::rethrow_exception(a_exc);
        /* sem relançar: devolve o ctx do ponto de entrada, como sc_ffi_catch_guest faria (a
         * exceção fica com o exception_ptr, que a libera ao sair de escopo só do lado host; a
         * exceção guest em si é destruída aqui como no caminho FFI). */
        try {
            std::rethrow_exception(a_exc);
        } catch (const ScGuestExceptionHandle &h) {
            ScGuestException *ex = h.ex;
            if (ex && ex->magic == kScEhMagic && ex->catch_count == 0) {
                const uint64_t obj = ex->obj;
                if (ex->dtor) {
                    ctx->rdi = obj;
                    sc_call_guest(ctx, ex->dtor);
                }
                sc_cxa_free_exception(ctx, obj);
            }
        } catch (...) {
        }
        restore_callee(*ctx, entry);
        ctx->rax = ctx->rdx = 0;
    }
    return res->orig_status;
}
