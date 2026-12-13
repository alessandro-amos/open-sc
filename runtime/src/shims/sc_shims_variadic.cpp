// sc_shims_variadic.cpp — variádicos portáteis (D6): família printf/scanf e open/fcntl/ioctl.
//
// Nunca se forja um va_list do host (o va_list arm64 e o x86_64 são incompatíveis). Os argumentos
// são lidos na sequência SysV AMD64 por VaReader:
//   - modo direto (printf, snprintf, sscanf…): GPRs que sobram depois dos fixos (rdi..r9), depois
//     xmm0..7, depois a pilha guest a partir de rsp + 8 (acima do endereço de retorno);
//   - modo va_list (vfprintf, vsnprintf, vsscanf…): percorre a va_list x86_64 de 24 B na memória
//     guest { uint32 gp_offset; uint32 fp_offset; uint64 overflow_arg_area; uint64 reg_save_area }
//     e ATUALIZA gp_offset/fp_offset/overflow_arg_area a cada argumento consumido, como o libc x86.
// long double (classe X87) vem sempre da pilha/overflow, 16 B alinhados a 16.
//
// O formato é despachado uma especificação por vez para o snprintf/sscanf nativo, com o
// modificador de tamanho normalizado (inteiros como long long já truncados/estendidos conforme
// hh/h/l/ll/j/z/t). Argumentos posicionais (%n$, *n$) são suportados.
#include <fcntl.h>
#include <sys/ioctl.h>
#include <unistd.h>

#include <cctype>
#include <cfloat>
#include <cinttypes>
#include <cwchar>
#include <vector>

#include "sc_fp.h"
#include "sc_shims_common.h"

#pragma clang diagnostic ignored "-Wformat-nonliteral"

namespace sc_shim {
namespace {

/* ---- leitor de argumentos ---------------------------------------------------------------------- */

class VaReader {
public:
    static VaReader direct(CpuCtx *ctx, unsigned gp_used, unsigned fp_used = 0) { return VaReader(ctx, gp_used, fp_used, 0); }
    static VaReader valist(CpuCtx *ctx, uint64_t va) { return VaReader(ctx, 0, 0, va); }

    uint64_t gp() {
        if (!va_) return cur_.next_gp();
        const uint32_t off = load<uint32_t>(va_);
        if (off < 48) {
            store<uint32_t>(va_, off + 8);
            return load<uint64_t>(load<uint64_t>(va_ + 16) + off);
        }
        return overflow(8, 8);
    }
    uint64_t fp() {
        if (!va_) return cur_.next_fp();
        const uint32_t off = load<uint32_t>(va_ + 4);
        if (off < 176) {
            store<uint32_t>(va_ + 4, off + 16);
            return load<uint64_t>(load<uint64_t>(va_ + 16) + off);
        }
        return overflow(8, 8);
    }
    /* Endereço de um argumento MEMORY (long double: 16 B, alinhado a 16). */
    uint64_t mem(uint64_t size, uint64_t align) {
        if (!va_) return cur_.next_mem(size, align);
        uint64_t a = load<uint64_t>(va_ + 8);
        a = (a + align - 1) & ~(align - 1);
        store<uint64_t>(va_ + 8, a + ((size + 7) & ~uint64_t(7)));
        return a;
    }

private:
    VaReader(CpuCtx *ctx, unsigned gp_used, unsigned fp_used, uint64_t va) : cur_(ctx, gp_used, fp_used), va_(va) {}
    uint64_t overflow(uint64_t size, uint64_t align) { return load<uint64_t>(mem(size, align)); }

    ArgCursor cur_;
    uint64_t va_ = 0;
};

/* ---- long double x86 (f80) ↔ host ------------------------------------------------------------- */

#if LDBL_MANT_DIG == 64
long double f80_to_host(uint64_t a) {
    long double v = 0;
    std::memcpy(&v, ptr<const void>(a), 10);
    return v;
}
void host_to_f80(long double v, uint64_t a) { std::memcpy(ptr<void>(a), &v, 10); }
#else
/* f80 → binary64 com arredondamento para o par mais próximo (o long double do host é double). */
long double f80_to_host(uint64_t a) {
    uint64_t mant = load<uint64_t>(a);
    const uint16_t se = load<uint16_t>(a + 8);
    const uint64_t sign = uint64_t(se >> 15) << 63;
    const int exp = se & 0x7FFF;
    if (exp == 0x7FFF) {
        if ((mant << 1) == 0) return std::bit_cast<double>(sign | 0x7FF0000000000000ull);
        return std::bit_cast<double>(sign | 0x7FF8000000000000ull | ((mant << 1) >> 12));
    }
    if (mant == 0) return std::bit_cast<double>(sign);
    int e = (exp == 0 ? 1 : exp) - 16383 - 63;
    const int lz = __builtin_clzll(mant);
    mant <<= lz;
    e -= lz;
    int E = e + 63; // expoente do bit inicial
    if (E > 1023) return std::bit_cast<double>(sign | 0x7FF0000000000000ull);
    uint64_t m;
    if (E >= -1022) {
        m = mant >> 11;
        const uint64_t rem = mant & 0x7FF;
        if (rem > 0x400 || (rem == 0x400 && (m & 1))) ++m;
        if (m == (uint64_t(1) << 53)) {
            m >>= 1;
            ++E;
            if (E > 1023) return std::bit_cast<double>(sign | 0x7FF0000000000000ull);
        }
        return std::bit_cast<double>(sign | (uint64_t(E + 1023) << 52) | (m & 0x000FFFFFFFFFFFFFull));
    }
    const int shift = 11 + (-1022 - E);
    if (shift > 64) return std::bit_cast<double>(sign);
    uint64_t rem, half;
    if (shift == 64) {
        m = 0;
        rem = mant;
        half = uint64_t(1) << 63;
    } else {
        m = mant >> shift;
        rem = mant & ((uint64_t(1) << shift) - 1);
        half = uint64_t(1) << (shift - 1);
    }
    if (rem > half || (rem == half && (m & 1))) ++m;
    return std::bit_cast<double>(sign | m);
}
void host_to_f80(long double v, uint64_t a) {
    const ScF80 f = sc_f64_to_f80(std::bit_cast<uint64_t>(static_cast<double>(v)));
    store<uint64_t>(a, f.mant);
    store<uint16_t>(a + 8, f.se);
}
#endif

/* ---- printf ------------------------------------------------------------------------------------ */

enum class Len : uint8_t { None, HH, H, L, LL, J, Z, T, BigL };
enum class Kind : uint8_t { None, Int, I64, Ptr, Dbl, LDbl, WInt };

struct Spec {
    size_t lit_begin = 0, lit_end = 0; // texto literal antes da especificação
    bool is_spec = false;              // false: só literal (fim do formato)
    int argpos = 0;                    // %n$ (1-based) ou 0
    std::string flags;
    int width = -1, width_arg = 0;     // width_arg: 0 nenhum, -1 sequencial, n>0 posicional
    int prec = -1, prec_arg = 0;
    Len len = Len::None;
    char conv = 0;
};

Kind kind_of(const Spec &s) {
    switch (s.conv) {
    case 'd': case 'i': case 'o': case 'u': case 'x': case 'X':
        return (s.len == Len::L || s.len == Len::LL || s.len == Len::J || s.len == Len::Z || s.len == Len::T ||
                s.len == Len::BigL)
                   ? Kind::I64
                   : Kind::Int;
    case 'D': case 'O': case 'U': return Kind::I64;
    case 'c': return s.len == Len::L ? Kind::WInt : Kind::Int;
    case 'C': return Kind::WInt;
    case 's': case 'S': case 'p': case 'n': return Kind::Ptr;
    case 'f': case 'F': case 'e': case 'E': case 'g': case 'G': case 'a': case 'A':
        return s.len == Len::BigL ? Kind::LDbl : Kind::Dbl;
    default: return Kind::None;
    }
}

int parse_num(const char *f, size_t &i) {
    int v = 0;
    while (std::isdigit(static_cast<unsigned char>(f[i]))) {
        if (v < 100000000) v = v * 10 + (f[i] - '0');
        ++i;
    }
    return v;
}

/* `*` ou `*n$` (i aponta para o '*'). */
int parse_star(const char *f, size_t &i) {
    ++i;
    size_t j = i;
    const int n = parse_num(f, j);
    if (j > i && f[j] == '$') {
        i = j + 1;
        return n;
    }
    return -1;
}

bool parse_printf(CpuCtx *ctx, const char *f, std::vector<Spec> &out) {
    size_t i = 0, lit = 0;
    for (;;) {
        while (f[i] && f[i] != '%') ++i;
        Spec s;
        s.lit_begin = lit;
        s.lit_end = i;
        if (!f[i]) {
            out.push_back(s);
            return true;
        }
        ++i; // '%'
        s.is_spec = true;
        { // %n$
            size_t j = i;
            const int n = parse_num(f, j);
            if (j > i && f[j] == '$') {
                s.argpos = n;
                i = j + 1;
            }
        }
        while (f[i] && std::strchr("-+ #0'", f[i])) s.flags.push_back(f[i++]);
        if (f[i] == '*') s.width_arg = parse_star(f, i);
        else if (std::isdigit(static_cast<unsigned char>(f[i]))) s.width = parse_num(f, i);
        if (f[i] == '.') {
            ++i;
            if (f[i] == '*') s.prec_arg = parse_star(f, i);
            else s.prec = parse_num(f, i);
        }
        switch (f[i]) {
        case 'h':
            if (f[i + 1] == 'h') { s.len = Len::HH; i += 2; }
            else { s.len = Len::H; ++i; }
            break;
        case 'l':
            if (f[i + 1] == 'l') { s.len = Len::LL; i += 2; }
            else { s.len = Len::L; ++i; }
            break;
        case 'q': s.len = Len::LL; ++i; break;
        case 'j': s.len = Len::J; ++i; break;
        case 'z': s.len = Len::Z; ++i; break;
        case 't': s.len = Len::T; ++i; break;
        case 'L': s.len = Len::BigL; ++i; break;
        default: break;
        }
        s.conv = f[i];
        if (!s.conv) fatal(ctx, "printf: formato termina no meio de uma especificação: \"%s\"", f);
        if (s.conv != '%' && kind_of(s) == Kind::None)
            fatal(ctx, "printf: conversão '%%%c' não suportada no formato \"%s\"", s.conv, f);
        ++i;
        lit = i;
        out.push_back(s);
    }
}

uint64_t fetch(VaReader &va, Kind k) {
    switch (k) {
    case Kind::Dbl: return va.fp();
    case Kind::LDbl: return va.mem(16, 16);
    case Kind::None: return 0;
    default: return va.gp();
    }
}

template <class T>
bool append_fmt(std::string &out, const std::string &f, T v) {
    char small[128];
    const int n = std::snprintf(small, sizeof small, f.c_str(), v);
    if (n < 0) return false;
    if (static_cast<size_t>(n) < sizeof small) {
        out.append(small, static_cast<size_t>(n));
        return true;
    }
    std::vector<char> big(static_cast<size_t>(n) + 1);
    std::snprintf(big.data(), big.size(), f.c_str(), v);
    out.append(big.data(), static_cast<size_t>(n));
    return true;
}

/* Formata em `out`. false → erro de codificação (o printf devolve -1). */
bool format_printf(CpuCtx *ctx, const char *f, VaReader &va, std::string &out) {
    std::vector<Spec> specs;
    parse_printf(ctx, f, specs);

    // Valores: sequenciais na ordem do formato ou, com %n$/*n$, por posição.
    bool positional = false;
    int maxpos = 0;
    for (const Spec &s : specs) {
        if (!s.is_spec || s.conv == '%') continue;
        if (s.argpos > 0 || s.width_arg > 0 || s.prec_arg > 0) positional = true;
        maxpos = std::max({maxpos, s.argpos, s.width_arg, s.prec_arg});
    }
    std::vector<uint64_t> vals_w(specs.size()), vals_p(specs.size()), vals_v(specs.size());
    if (positional) {
        std::vector<Kind> kinds(size_t(maxpos) + 1, Kind::None);
        for (const Spec &s : specs) {
            if (!s.is_spec || s.conv == '%') continue;
            if (s.argpos <= 0) fatal(ctx, "printf: mistura de argumentos posicionais e sequenciais em \"%s\"", f);
            if (s.width_arg > 0) kinds[size_t(s.width_arg)] = Kind::Int;
            if (s.prec_arg > 0) kinds[size_t(s.prec_arg)] = Kind::Int;
            kinds[size_t(s.argpos)] = kind_of(s);
        }
        std::vector<uint64_t> byp(size_t(maxpos) + 1);
        for (int p = 1; p <= maxpos; ++p) {
            if (kinds[size_t(p)] == Kind::None) fatal(ctx, "printf: argumento posicional %d sem uso em \"%s\"", p, f);
            byp[size_t(p)] = fetch(va, kinds[size_t(p)]);
        }
        for (size_t k = 0; k < specs.size(); ++k) {
            const Spec &s = specs[k];
            if (!s.is_spec || s.conv == '%') continue;
            if (s.width_arg > 0) vals_w[k] = byp[size_t(s.width_arg)];
            if (s.prec_arg > 0) vals_p[k] = byp[size_t(s.prec_arg)];
            vals_v[k] = byp[size_t(s.argpos)];
        }
    } else {
        // Sequencial: os valores são lidos ao formatar (abaixo), na ordem do formato.
    }

    for (size_t k = 0; k < specs.size(); ++k) {
        const Spec &s = specs[k];
        out.append(f + s.lit_begin, s.lit_end - s.lit_begin);
        if (!s.is_spec) break;
        if (s.conv == '%') {
            out.push_back('%');
            continue;
        }
        std::string flags = s.flags;
        int width = s.width, prec = s.prec;
        if (s.width_arg) {
            const int w = i32(positional ? vals_w[k] : va.gp());
            if (w < 0) {
                flags.push_back('-');
                width = w == INT32_MIN ? INT32_MAX : -w;
            } else {
                width = w;
            }
        }
        if (s.prec_arg) {
            const int p = i32(positional ? vals_p[k] : va.gp());
            prec = p < 0 ? -1 : p;
        }
        const Kind kind = kind_of(s);
        const uint64_t v = positional ? vals_v[k] : fetch(va, kind);

        std::string hf = "%" + flags;
        if (width >= 0) hf += std::to_string(width);
        if (prec >= 0) hf += "." + std::to_string(prec);

        bool ok = true;
        switch (s.conv) {
        case 'd': case 'i': case 'D': {
            int64_t x;
            if (kind == Kind::I64) x = static_cast<int64_t>(v);
            else if (s.len == Len::HH) x = static_cast<signed char>(v);
            else if (s.len == Len::H) x = static_cast<int16_t>(v);
            else x = static_cast<int32_t>(v);
            ok = append_fmt(out, hf + "lld", static_cast<long long>(x));
            break;
        }
        case 'o': case 'u': case 'x': case 'X': case 'O': case 'U': {
            uint64_t x;
            if (kind == Kind::I64) x = v;
            else if (s.len == Len::HH) x = static_cast<uint8_t>(v);
            else if (s.len == Len::H) x = static_cast<uint16_t>(v);
            else x = static_cast<uint32_t>(v);
            const char c = s.conv == 'O' ? 'o' : s.conv == 'U' ? 'u' : s.conv;
            ok = append_fmt(out, hf + "ll" + c, static_cast<unsigned long long>(x));
            break;
        }
        case 'c':
        case 'C':
            if (kind == Kind::WInt) ok = append_fmt(out, hf + "lc", static_cast<wint_t>(static_cast<int32_t>(v)));
            else ok = append_fmt(out, hf + "c", static_cast<int>(static_cast<int32_t>(v)));
            break;
        case 's':
        case 'S':
            if (s.conv == 'S' || s.len == Len::L) {
                ok = v ? append_fmt(out, hf + "ls", ptr<const wchar_t>(v)) : append_fmt(out, hf + "s", "(null)");
            } else {
                ok = append_fmt(out, hf + "s", v ? ptr<const char>(v) : "(null)");
            }
            break;
        case 'p': ok = append_fmt(out, hf + "p", ptr<void>(v)); break;
        case 'n': {
            const uint64_t n = out.size();
            switch (s.len) {
            case Len::HH: store<int8_t>(v, static_cast<int8_t>(n)); break;
            case Len::H: store<int16_t>(v, static_cast<int16_t>(n)); break;
            case Len::None: store<int32_t>(v, static_cast<int32_t>(n)); break;
            default: store<int64_t>(v, static_cast<int64_t>(n)); break;
            }
            break;
        }
        default: // f F e E g G a A
            if (kind == Kind::LDbl) ok = append_fmt(out, hf + "L" + s.conv, f80_to_host(v));
            else ok = append_fmt(out, hf + s.conv, std::bit_cast<double>(v));
            break;
        }
        if (!ok) return false;
    }
    return true;
}

/* ---- scanf ------------------------------------------------------------------------------------- */

/* Despacha `%...` para o sscanf nativo uma especificação por vez; devolve atribuições ou EOF. */
int scan_core(CpuCtx *ctx, const char *in, const char *f, VaReader &va) {
    size_t pos = 0, i = 0;
    int assigned = 0;
    bool converted = false;
    auto input_failure = [&]() { return converted ? assigned : -1; };
    while (f[i]) {
        const unsigned char fc = static_cast<unsigned char>(f[i]);
        if (std::isspace(fc)) {
            while (std::isspace(static_cast<unsigned char>(f[i]))) ++i;
            while (std::isspace(static_cast<unsigned char>(in[pos]))) ++pos;
            continue;
        }
        if (fc != '%') {
            if (!in[pos]) return input_failure();
            if (in[pos] != f[i]) return assigned;
            ++pos;
            ++i;
            continue;
        }
        ++i;
        if (f[i] == '%') {
            while (std::isspace(static_cast<unsigned char>(in[pos]))) ++pos;
            if (!in[pos]) return input_failure();
            if (in[pos] != '%') return assigned;
            ++pos;
            ++i;
            continue;
        }
        bool suppress = false;
        if (f[i] == '*') {
            suppress = true;
            ++i;
        }
        std::string width;
        while (std::isdigit(static_cast<unsigned char>(f[i]))) width.push_back(f[i++]);
        std::string len;
        bool big_l = false;
        switch (f[i]) {
        case 'h': len = f[i + 1] == 'h' ? "hh" : "h"; i += len.size(); break;
        case 'l': len = f[i + 1] == 'l' ? "ll" : "l"; i += len.size(); break;
        case 'q': len = "ll"; ++i; break;
        case 'j': len = "j"; ++i; break;
        case 'z': len = "z"; ++i; break;
        case 't': len = "t"; ++i; break;
        case 'L': big_l = true; ++i; break;
        default: break;
        }
        const char conv = f[i];
        if (!conv) fatal(ctx, "scanf: formato termina no meio de uma especificação: \"%s\"", f);
        ++i;
        std::string tail(1, conv);
        if (conv == '[') {
            size_t j = i;
            if (f[j] == '^') ++j;
            if (f[j] == ']') ++j;
            while (f[j] && f[j] != ']') ++j;
            if (!f[j]) fatal(ctx, "scanf: conjunto %%[ sem ']' no formato \"%s\"", f);
            tail.append(f + i, j + 1 - i);
            i = j + 1;
        }
        const bool is_float = std::strchr("aAeEfFgG", conv) != nullptr;
        const bool is_int = std::strchr("diouxX", conv) != nullptr;
        if (!is_float && !is_int && !std::strchr("csp[n", conv))
            fatal(ctx, "scanf: conversão '%%%c' não suportada no formato \"%s\"", conv, f);
        if (big_l) len = is_float ? "L" : "ll";

        if (conv == 'n') {
            if (!suppress) {
                const uint64_t dst = va.gp();
                if (len == "hh") store<int8_t>(dst, static_cast<int8_t>(pos));
                else if (len == "h") store<int16_t>(dst, static_cast<int16_t>(pos));
                else if (len.empty()) store<int32_t>(dst, static_cast<int32_t>(pos));
                else store<int64_t>(dst, static_cast<int64_t>(pos));
            }
            continue;
        }
        if (conv != 'c' && conv != '[')
            while (std::isspace(static_cast<unsigned char>(in[pos]))) ++pos;
        if (!in[pos]) return input_failure();

        const std::string sub = "%" + std::string(suppress ? "*" : "") + width + len + tail + "%n";
        int n = -1;
        if (suppress) {
            std::sscanf(in + pos, sub.c_str(), &n);
        } else {
            const uint64_t dst = va.gp();
            if (is_float && big_l) {
                long double tmp = 0;
                std::sscanf(in + pos, sub.c_str(), &tmp, &n);
                if (n >= 0) host_to_f80(tmp, dst);
            } else {
                std::sscanf(in + pos, sub.c_str(), ptr<void>(dst), &n);
            }
        }
        if (n < 0) return assigned; // falha de casamento (a entrada não estava vazia)
        pos += static_cast<size_t>(n);
        converted = true;
        if (!suppress) ++assigned;
    }
    return assigned;
}

/* ---- saídas ------------------------------------------------------------------------------------ */

int out_snprintf(uint64_t buf, uint64_t size, const std::string &s) {
    if (size) {
        const uint64_t k = s.size() < size - 1 ? s.size() : size - 1;
        std::memcpy(ptr<void>(buf), s.data(), k);
        ptr<char>(buf)[k] = 0;
    }
    return static_cast<int>(s.size());
}
int out_sprintf(uint64_t buf, const std::string &s) {
    std::memcpy(ptr<void>(buf), s.c_str(), s.size() + 1);
    return static_cast<int>(s.size());
}
int out_file(FILE *fp, const std::string &s) {
    if (s.empty()) return 0;
    return std::fwrite(s.data(), 1, s.size(), fp) == s.size() ? static_cast<int>(s.size()) : -1;
}
int out_asprintf(uint64_t retp, const std::string &s) {
    const uint64_t p = sc_guest_malloc(s.size() + 1);
    if (!p) {
        store<uint64_t>(retp, 0);
        return -1;
    }
    std::memcpy(ptr<void>(p), s.c_str(), s.size() + 1);
    store<uint64_t>(retp, p);
    return static_cast<int>(s.size());
}

[[noreturn]] void chk_fail(CpuCtx *ctx, const char *who, uint64_t need, uint64_t have) {
    fatal(ctx, "%s: estouro de buffer detectado (%" PRIu64 " > objeto de %" PRIu64 " B)", who, need, have);
}

/* printf(fmt, ...) */
void s_printf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 1);
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a0(ctx)), va, s) ? out_file(stdout, s) : -1);
    ret(ctx);
}
/* vprintf(fmt, va) */
void s_vprintf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a1(ctx));
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a0(ctx)), va, s) ? out_file(stdout, s) : -1);
    ret(ctx);
}
/* fprintf(FILE *, fmt, ...) */
void s_fprintf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 2);
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a1(ctx)), va, s) ? out_file(ptr<FILE>(a0(ctx)), s) : -1);
    ret(ctx);
}
/* vfprintf(FILE *, fmt, va) */
void s_vfprintf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a2(ctx));
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a1(ctx)), va, s) ? out_file(ptr<FILE>(a0(ctx)), s) : -1);
    ret(ctx);
}
/* sprintf(buf, fmt, ...) */
void s_sprintf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 2);
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a1(ctx)), va, s) ? out_sprintf(a0(ctx), s) : -1);
    ret(ctx);
}
/* vsprintf(buf, fmt, va) */
void s_vsprintf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a2(ctx));
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a1(ctx)), va, s) ? out_sprintf(a0(ctx), s) : -1);
    ret(ctx);
}
/* snprintf(buf, size, fmt, ...) */
void s_snprintf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 3);
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a2(ctx)), va, s) ? out_snprintf(a0(ctx), a1(ctx), s) : -1);
    ret(ctx);
}
/* vsnprintf(buf, size, fmt, va) */
void s_vsnprintf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a3(ctx));
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a2(ctx)), va, s) ? out_snprintf(a0(ctx), a1(ctx), s) : -1);
    ret(ctx);
}
/* asprintf(char **ret, fmt, ...) */
void s_asprintf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 2);
    std::string s;
    if (format_printf(ctx, ptr<const char>(a1(ctx)), va, s)) {
        set_ret(ctx, out_asprintf(a0(ctx), s));
    } else {
        store<uint64_t>(a0(ctx), 0);
        set_ret(ctx, -1);
    }
    ret(ctx);
}
/* vasprintf(char **ret, fmt, va) */
void s_vasprintf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a2(ctx));
    std::string s;
    if (format_printf(ctx, ptr<const char>(a1(ctx)), va, s)) {
        set_ret(ctx, out_asprintf(a0(ctx), s));
    } else {
        store<uint64_t>(a0(ctx), 0);
        set_ret(ctx, -1);
    }
    ret(ctx);
}
/* __sprintf_chk(buf, flag, slen, fmt, ...) */
void s_sprintf_chk(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 4);
    std::string s;
    if (!format_printf(ctx, ptr<const char>(a3(ctx)), va, s)) {
        set_ret(ctx, -1);
        ret(ctx);
        return;
    }
    if (s.size() + 1 > a2(ctx)) chk_fail(ctx, "___sprintf_chk", s.size() + 1, a2(ctx));
    set_ret(ctx, out_sprintf(a0(ctx), s));
    ret(ctx);
}
/* __vsprintf_chk(buf, flag, slen, fmt, va) */
void s_vsprintf_chk(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a4(ctx));
    std::string s;
    if (!format_printf(ctx, ptr<const char>(a3(ctx)), va, s)) {
        set_ret(ctx, -1);
        ret(ctx);
        return;
    }
    if (s.size() + 1 > a2(ctx)) chk_fail(ctx, "___vsprintf_chk", s.size() + 1, a2(ctx));
    set_ret(ctx, out_sprintf(a0(ctx), s));
    ret(ctx);
}
/* __snprintf_chk(buf, maxlen, flag, slen, fmt, ...) */
void s_snprintf_chk(CpuCtx *ctx) {
    if (a1(ctx) > a3(ctx)) chk_fail(ctx, "___snprintf_chk", a1(ctx), a3(ctx));
    VaReader va = VaReader::direct(ctx, 5);
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a4(ctx)), va, s) ? out_snprintf(a0(ctx), a1(ctx), s) : -1);
    ret(ctx);
}
/* __vsnprintf_chk(buf, maxlen, flag, slen, fmt, va) */
void s_vsnprintf_chk(CpuCtx *ctx) {
    if (a1(ctx) > a3(ctx)) chk_fail(ctx, "___vsnprintf_chk", a1(ctx), a3(ctx));
    VaReader va = VaReader::valist(ctx, a5(ctx));
    std::string s;
    set_ret(ctx, format_printf(ctx, ptr<const char>(a4(ctx)), va, s) ? out_snprintf(a0(ctx), a1(ctx), s) : -1);
    ret(ctx);
}
/* sscanf(str, fmt, ...) */
void s_sscanf(CpuCtx *ctx) {
    VaReader va = VaReader::direct(ctx, 2);
    set_ret(ctx, scan_core(ctx, ptr<const char>(a0(ctx)), ptr<const char>(a1(ctx)), va));
    ret(ctx);
}
/* vsscanf(str, fmt, va) */
void s_vsscanf(CpuCtx *ctx) {
    VaReader va = VaReader::valist(ctx, a2(ctx));
    set_ret(ctx, scan_core(ctx, ptr<const char>(a0(ctx)), ptr<const char>(a1(ctx)), va));
    ret(ctx);
}

/* ---- variádicos sem formato (D6) ---------------------------------------------------------------
 * Constantes O_x / F_x do Darwin são iguais em arm64 e x86_64. */

/* int open(const char *path, int oflag, ...): o modo (se O_CREAT) vem em edx. */
void s_open(CpuCtx *ctx) {
    set_ret(ctx, ::open(ptr<const char>(a0(ctx)), i32(a1(ctx)), static_cast<unsigned>(u32(a2(ctx)))));
    ret(ctx);
}

/* int fcntl(int fd, int cmd, ...): o argumento opcional vem em rdx (ponteiro ou int conforme cmd). */
bool fcntl_takes_pointer(int cmd) {
    switch (cmd) {
    case F_GETLK: case F_SETLK: case F_SETLKW:
#if defined(__APPLE__)
    case F_PREALLOCATE: case F_SETSIZE: case F_RDADVISE: case F_LOG2PHYS: case F_GETPATH:
    case F_LOG2PHYS_EXT: case F_PUNCHHOLE:
#endif
        return true;
    default: return false;
    }
}
void s_fcntl(CpuCtx *ctx) {
    const int fd = i32(a0(ctx)), cmd = i32(a1(ctx));
    int r;
    if (fcntl_takes_pointer(cmd)) r = ::fcntl(fd, cmd, ptr<void>(a2(ctx)));
    else r = ::fcntl(fd, cmd, i32(a2(ctx)));
    set_ret(ctx, r);
    ret(ctx);
}

/* int ioctl(int fd, unsigned long request, ...): terceiro argumento em rdx (ponteiro). */
void s_ioctl(CpuCtx *ctx) {
    set_ret(ctx, ::ioctl(i32(a0(ctx)), static_cast<unsigned long>(a1(ctx)), ptr<void>(a2(ctx))));
    ret(ctx);
}

constexpr Entry kTable[] = {
    SC_SHIM("_printf", s_printf),
    SC_SHIM("_vprintf", s_vprintf),
    SC_SHIM("_fprintf", s_fprintf),
    SC_SHIM("_vfprintf", s_vfprintf),
    SC_SHIM("_sprintf", s_sprintf),
    SC_SHIM("_vsprintf", s_vsprintf),
    SC_SHIM("_snprintf", s_snprintf),
    SC_SHIM("_vsnprintf", s_vsnprintf),
    SC_SHIM("_asprintf", s_asprintf),
    SC_SHIM("_vasprintf", s_vasprintf),
    SC_SHIM("___sprintf_chk", s_sprintf_chk),
    SC_SHIM("___vsprintf_chk", s_vsprintf_chk),
    SC_SHIM("___snprintf_chk", s_snprintf_chk),
    SC_SHIM("___vsnprintf_chk", s_vsnprintf_chk),
    SC_SHIM("_sscanf", s_sscanf),
    SC_SHIM("_vsscanf", s_vsscanf),
    SC_SHIM("_open", s_open),
    SC_SHIM("_fcntl", s_fcntl),
    SC_SHIM("_ioctl", s_ioctl),
};

} // namespace

std::span<const Entry> table_variadic() { return kTable; }

} // namespace sc_shim
