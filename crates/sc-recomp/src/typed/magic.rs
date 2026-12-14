//! Acabamento visual — reversão **exata** da divisão inteira por constante (idiomas do clang com
//! "número mágico", *Hacker's Delight* cap. 10 / Granlund–Montgomery 1994).
//!
//! O clang troca `x / D` (32 bits) por multiplicação de 64 bits + deslocamentos. O `--typed` levanta
//! instrução por instrução, então o código emitido mostra o idioma:
//!
//! ```text
//! // uint32_t: x / 193                       // uint32_t: x / 31 (mágico de 33 bits, "add")
//! rax = sc_imul_trunc<uint64_t>(rax, 0x15390949ull);  rcx = sc_imul_trunc<uint64_t>(rdx, 0x8421085ull);
//! rax = sc_shr<uint64_t>(rax, 36u);                   rcx = sc_shr<uint64_t>(rcx, 32u);
//!                                                     rdx = u32(rdx) - u32(rcx); rdx = u32(rdx) >> 1;
//!                                                     rdx = u32(rdx) + u32(rcx); rdx = u32(rdx) >> 4;
//! // int32_t: x / 100
//! rcx = sc_imul_trunc<uint64_t>(rax, 0x51eb851full); rdx = rcx; rdx = sc_shr<uint64_t>(rdx, 63u);
//! rcx = sc_sar<uint64_t>(rcx, 37u); rcx = static_cast<uint32_t>(rcx) + static_cast<uint32_t>(rdx);
//! ```
//!
//! [`TEm::fold_magic`](super) reconhece essas janelas (instruções consecutivas do mesmo bloco, cada uma
//! com exatamente a linha esperada, flags mortas) e as troca por `x / D`. **Zero aproximação**: só
//! substitui se a identidade vale para **todo** valor do domínio, provado por [`identity_holds`]
//! (análise exata por blocos de quociente, sem varredura), e só se o operando é provadamente
//! `uint32_t` (última escrita do registrador no bloco é de 32 bits, com extensão por zero) ou
//! `int32_t` estendido (`movsxd`/`cdqe`). Os registradores auxiliares (`rdx` com o bit de sinal, `rcx`
//! com o `mulhi`) mantêm o valor exato que o original deixava, exceto quando a liveness por partes do
//! `--native-sig` prova que estão mortos depois da janela.

use super::native::{NAMES, RSP};
use iced_x86::{Instruction, InstructionInfoFactory, Mnemonic, OpAccess, OpKind, Register};

/// `floor((y·m + c) / 2^s) == floor(y / d)` para todo `y ∈ [lo, hi]` (`c ∈ {0, -1}`; com `c = -1`,
/// `lo ≥ 1`). Exato: os dois lados são não decrescentes em `y`; para cada quociente `q` basta
/// conferir o início `max(lo, q·d)` (≥ q) e o fim `min(hi, q·d + d − 1)` (< q + 1), e essas
/// desigualdades são afins em `q` (pior caso nas pontas). `e = d·m − 2^s`.
pub fn identity_holds(m: u128, s: u32, d: u128, lo: u128, hi: u128, c: i128) -> bool {
    if d < 2 || m == 0 || s > 100 || lo > hi || (c < 0 && lo == 0) || !(-1..=0).contains(&c) {
        return false;
    }
    let (m, d, hi) = (m as i128, d as i128, hi as i128);
    let p = 1i128 << s;
    let qmax = hi / d;
    let e = d * m - p;
    // q = 0: início lo → lo·m + c ≥ 0 (vale: c = 0, ou lo ≥ 1 e m ≥ 1)
    if qmax >= 1 {
        // inícios q·d (q ≥ 1): q·e + c ≥ 0; e < 0 falha já em q = 1 (c ≤ 0)
        if e + c < 0 {
            return false;
        }
        // fins q·d + d − 1 com q < qmax: q·e + (d−1)·m + c < 2^s, pior em q = qmax − 1 (e ≥ 0)
        if (qmax - 1) * e + (d - 1) * m + c >= p {
            return false;
        }
    }
    // fim do último bloco: hi·m + c < (qmax + 1)·2^s ; e o bloco 0 quando qmax = 0: hi·m + c < 2^s
    hi * m + c < (qmax + 1) * p && (qmax >= 1 || hi.min(d - 1) * m + c < p)
}

/// Divisor `D` com `floor(x·m / 2^s) == floor(x / D)` para todo `x ∈ [0, 2^bits)`, se existir (único).
pub fn udiv_divisor(m: u128, s: u32, bits: u32) -> Option<u64> {
    if m == 0 || s > 100 {
        return None;
    }
    let hi = (1u128 << bits) - 1;
    let d = (1u128 << s).div_ceil(m); // e = d·m − 2^s ≥ 0 é necessário (q = 1)
    (d <= hi && identity_holds(m, s, d, 0, hi, 0)).then_some(d as u64)
}

/// Divisor `D` (≥ 2) do idioma com sinal de 32 bits: `q = (x·m >> s) + (x < 0)` == `x / D` (divisão
/// truncada do C++) para todo `x ∈ [INT32_MIN, INT32_MAX]`, com `m > 0` e `x·m` exato em 64 bits.
/// `x ≥ 0`: `floor(x·m/2^s) = floor(x/D)`; `x = −y < 0`: `1 − ceil(y·m/2^s) = −floor(y/D)` ⇔
/// `floor((y·m − 1)/2^s) = floor(y/D)` para `y ∈ [1, 2^31]`.
pub fn sdiv32_divisor(m: u128, s: u32) -> Option<u64> {
    if m == 0 || m >= 1u128 << 32 || s > 100 {
        return None;
    }
    let d = (1u128 << s).div_ceil(m);
    let pos = identity_holds(m, s, d, 0, (1u128 << 31) - 1, 0);
    let neg = identity_holds(m, s, d, 1, 1u128 << 31, -1);
    (d >= 2 && d <= 1u128 << 31 && pos && neg).then_some(d as u64)
}

// ---------------------------------------------------------------------------------------------
// Prova sobre o registrador de entrada (iced): última escrita no bloco antes da janela.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Ext {
    /// Bits 32..63 provadamente zero (escrita de 32 bits / `movzx`).
    Zero32,
    /// Valor = extensão com sinal dos 32 bits baixos (`movsxd r64, r/m32`, `cdqe`).
    Sign32,
}

/// Como a instrução `ins` escreve o GPR de 64 bits `r` (índice de [`NAMES`]): `None` = não escreve;
/// `Some(None)` = escreve sem extensão provada; `Some(Some(e))` = escreve com a extensão `e`.
pub fn write_ext(fac: &mut InstructionInfoFactory, ins: &Instruction, r: usize) -> Option<Option<Ext>> {
    let full = |x: Register| super::native::idx(x.full_register());
    let info = fac.info(ins);
    let writes: Vec<(Register, OpAccess)> = info
        .used_registers()
        .iter()
        .filter(|u| full(u.register()) == Some(r))
        .filter(|u| matches!(u.access(), OpAccess::Write | OpAccess::CondWrite | OpAccess::ReadWrite | OpAccess::ReadCondWrite))
        .map(|u| (u.register(), u.access()))
        .collect();
    if writes.is_empty() {
        return None;
    }
    let op0 = (ins.op_count() >= 1 && ins.op0_kind() == OpKind::Register).then(|| ins.op0_register());
    let op0_is_r = op0.is_some_and(|x| full(x) == Some(r));
    let op0_acc = info.op0_access();
    let only_op0 = writes.iter().all(|(_, a)| matches!(a, OpAccess::Write | OpAccess::ReadWrite)) && op0_is_r;
    if ins.mnemonic() == Mnemonic::Cdqe {
        // rax = sext(eax) (operandos implícitos)
        return Some((r == 0).then_some(Ext::Sign32));
    }
    // xchg/xadd/cmpxchg/mul… escrevem r por outro operando ou implicitamente: sem prova
    if !only_op0 || matches!(ins.mnemonic(), Mnemonic::Xchg | Mnemonic::Xadd | Mnemonic::Cmpxchg) {
        return Some(None);
    }
    let sz = op0.map(|x| x.size()).unwrap_or(0);
    Some(match ins.mnemonic() {
        Mnemonic::Movsxd if sz == 8 && ins.op_count() == 2 && ins.memory_size().size() <= 4 => {
            // movsxd r64, r32 / [m32]
            let src32 = ins.op1_kind() != OpKind::Register || ins.op1_register().size() == 4;
            src32.then_some(Ext::Sign32)
        }
        Mnemonic::Movzx if sz == 4 || sz == 8 => Some(Ext::Zero32),
        _ if sz == 4 && matches!(op0_acc, OpAccess::Write | OpAccess::ReadWrite) => Some(Ext::Zero32),
        _ => None,
    })
}

// ---------------------------------------------------------------------------------------------
// Formas textuais (uma linha por instrução, já depois de `fin`: locais `rax` ou `ctx->rax`).

/// Índice do GPR de um operando textual (`rax` ou `ctx->rax`; nunca `rsp`).
pub fn reg_tok(s: &str) -> Option<usize> {
    let s = s.strip_prefix("ctx->").unwrap_or(s);
    NAMES.iter().position(|n| *n == s).filter(|&i| i != RSP)
}

fn hex_lit(s: &str, suf: &str) -> Option<u128> {
    u128::from_str_radix(s.strip_prefix("0x")?.strip_suffix(suf)?, 16).ok()
}

fn dec_u(s: &str) -> Option<u32> {
    s.strip_suffix('u')?.parse().ok()
}

/// `T = sc_imul_trunc<uint64_t>(X, 0xMull);` → (T, X, M).
pub fn p_imul(l: &str) -> Option<(usize, usize, u128)> {
    let (t, r) = l.split_once(" = sc_imul_trunc<uint64_t>(")?;
    let (x, m) = r.strip_suffix(");")?.split_once(", ")?;
    Some((reg_tok(t)?, reg_tok(x)?, hex_lit(m, "ull")?))
}

/// `T = sc_<op><uint64_t>(T, Su);` → (T, S).
pub fn p_shift64(l: &str, op: &str) -> Option<(usize, u32)> {
    let (t, r) = l.split_once(&format!(" = sc_{op}<uint64_t>("))?;
    let (x, s) = r.strip_suffix(");")?.split_once(", ")?;
    (reg_tok(t)? == reg_tok(x)?).then_some(())?;
    Some((reg_tok(t)?, dec_u(s)?))
}

/// `Y = static_cast<uint32_t>(sc_<op><uint32_t>(static_cast<uint32_t>(Y), ku));` → (Y, k).
pub fn p_shift32(l: &str, op: &str) -> Option<(usize, u32)> {
    let (t, r) = l.split_once(&format!(" = static_cast<uint32_t>(sc_{op}<uint32_t>(static_cast<uint32_t>("))?;
    let (x, s) = r.strip_suffix("));")?.split_once("), ")?;
    (reg_tok(t)? == reg_tok(x)?).then_some(())?;
    Some((reg_tok(t)?, dec_u(s)?))
}

/// `A = static_cast<uint32_t>(A) <op> static_cast<uint32_t>(B);` → (A, B).
pub fn p_bin32(l: &str, op: char) -> Option<(usize, usize)> {
    let (t, r) = l.split_once(" = static_cast<uint32_t>(")?;
    let (a, b) = r.strip_suffix(");")?.split_once(&format!(") {op} static_cast<uint32_t>("))?;
    (reg_tok(t)? == reg_tok(a)?).then_some(())?;
    Some((reg_tok(t)?, reg_tok(b)?))
}

/// `Y = static_cast<uint32_t>(Z);` → (Y, Z).
pub fn p_mov32(l: &str) -> Option<(usize, usize)> {
    let (t, r) = l.split_once(" = static_cast<uint32_t>(")?;
    let z = r.strip_suffix(");")?;
    Some((reg_tok(t)?, reg_tok(z)?))
}

/// `U = T;` → (U, T).
pub fn p_mov64(l: &str) -> Option<(usize, usize)> {
    let (t, r) = l.split_once(" = ")?;
    Some((reg_tok(t)?, reg_tok(r.strip_suffix(';')?)?))
}

/// Uma janela reconhecida: quantas instruções cobre e as linhas novas (com o papel de cada
/// registrador escrito, para o filtro de liveness).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fold {
    pub len: usize,
    /// (registrador escrito, linha, é o resultado). Ordem de execução; as que não são resultado
    /// (bit de sinal, `mulhi`, produto `q·D`) só podem sumir se o registrador está morto depois.
    pub lines: Vec<(usize, String, bool)>,
    pub signed: bool,
    /// Resto (`x % D`) em vez de quociente.
    pub rem: bool,
    pub d: u64,
}

/// Ordena os valores finais: quem sobrescreve o registrador-fonte `src` vai por último (todas as
/// linhas leem só `src`).
fn order(src: usize, mut v: Vec<(usize, String, bool)>) -> Vec<(usize, String, bool)> {
    v.sort_by_key(|x| x.0 == src);
    v
}

/// `R = static_cast<uint32_t>(sc_imul_trunc<uint32_t>(static_cast<uint32_t>(T), 0xKu));` → (R, T, K).
pub fn p_imul32(l: &str) -> Option<(usize, usize, u128)> {
    let (r, rest) = l.split_once(" = static_cast<uint32_t>(sc_imul_trunc<uint32_t>(static_cast<uint32_t>(")?;
    let (t, k) = rest.strip_suffix("));")?.split_once("), ")?;
    Some((reg_tok(r)?, reg_tok(t)?, hex_lit(k, "u")?))
}

/// Casa a janela que começa em `l[0]` (uma linha por instrução). `ext(r)` prova a extensão do
/// registrador `r` na entrada da janela; `prev` é a linha da instrução anterior (mesmo bloco), se
/// houver; `name(r)` é o texto do registrador na saída.
pub fn match_window(l: &[&str], prev: Option<&str>, ext: &dyn Fn(usize) -> Option<Ext>, name: &dyn Fn(usize) -> String) -> Option<Fold> {
    let (t, x, m) = p_imul(l.first()?)?;
    if m == 0 || m >= 1u128 << 32 {
        return None;
    }
    // ---- com sinal: T = X*M; U = T; U >>= 63; T = T sar S (ou >> 32 e sar32 k); T = u32(T) + u32(U)
    if let (Some(&l1), Some(&l2)) = (l.get(1), l.get(2))
        && let Some((u, t1)) = p_mov64(l1)
        && t1 == t
        && u != t
        && p_shift64(l2, "shr") == Some((u, 63))
    {
        let (s, n) = if let Some((t3, s)) = l.get(3).and_then(|x| p_shift64(x, "sar")).filter(|x| x.0 == t) {
            let _ = t3;
            (s, 4)
        } else if l.get(3).and_then(|x| p_shift64(x, "shr")) == Some((t, 32)) {
            match l.get(4).and_then(|x| p_shift32(x, "sar")).filter(|x| x.0 == t) {
                Some((_, k)) => (32 + k, 5),
                None => (32, 4),
            }
        } else {
            return None;
        };
        if p_bin32(l.get(n)?, '+') != Some((t, u)) || ext(x) != Some(Ext::Sign32) {
            return None;
        }
        let d = sdiv32_divisor(m, s)?;
        let q = (t, format!("{} = static_cast<uint32_t>(static_cast<int32_t>({}) / {d});", name(t), name(x)), true);
        let sg = (u, format!("{} = static_cast<uint64_t>(static_cast<int32_t>({}) < 0);", name(u), name(x)), false);
        // X é lido pelas duas linhas: quem sobrescreve X vai por último
        return Some(Fold { len: n + 1, lines: order(x, vec![q, sg]), signed: true, rem: false, d });
    }
    let (t1, s) = p_shift64(l.get(1)?, "shr")?;
    if t1 != t || ext(x) != Some(Ext::Zero32) {
        return None;
    }
    // ---- sem sinal, mágico de 33 bits ("add"): T = mulhi(X, M); [Y = u32(Z)]; Y -= T; Y >>= 1; Y += T; [Y >>= k]
    if s == 32 {
        let mut k = 2;
        let mut src: Option<usize> = None;
        let mut y = None;
        if let Some((yy, z)) = l.get(2).and_then(|x| p_mov32(x)) {
            // valor de Z (32 bits baixos) = X na entrada da janela: Z == X ≠ T, ou X = u32(Z) na
            // instrução anterior (e então X == T; Z não muda até aqui)
            let same = z == x && x != t;
            let via_prev = x == t && z != t && prev.and_then(p_mov32) == Some((x, z));
            if (same || via_prev) && yy != t {
                src = Some(z);
                y = Some(yy);
                k = 3;
            }
        }
        let y = match y {
            Some(y) => y,
            None => {
                // sem cópia: Y == X ≠ T
                if x == t {
                    return None;
                }
                src = Some(x);
                x
            }
        };
        if p_bin32(l.get(k)?, '-') != Some((y, t)) || p_shift32(l.get(k + 1)?, "shr") != Some((y, 1)) || p_bin32(l.get(k + 2)?, '+') != Some((y, t)) {
            return None;
        }
        let (sh, n) = match l.get(k + 3).and_then(|x| p_shift32(x, "shr")).filter(|x| x.0 == y) {
            Some((_, sh)) => (sh, k + 4),
            None => (0, k + 3),
        };
        // ((x − t) >> 1) + t = floor((x + t)/2), x + t = floor(x·(2^32 + M)/2^32): exato
        let d = udiv_divisor((1u128 << 32) + m, 33 + sh, 32)?;
        let mut lines = vec![(t, format!("{} = sc_shr<uint64_t>(sc_imul_trunc<uint64_t>({}, 0x{m:x}ull), 32u);", name(t), name(x)), false)];
        lines.push((y, format!("{} = static_cast<uint32_t>({}) / {d}u;", name(y), name(src.unwrap())), true));
        return Some(Fold { len: n, lines, signed: false, rem: false, d });
    }
    // ---- sem sinal simples: T = (X·M) >> S
    let d = udiv_divisor(m, s, 32)?;
    // resto: R = u32(T·D); [T2 = u32(Z)]; T2 = u32(T2) − u32(R)   (q·D ≤ x < 2^32: sem wrap)
    if let Some((r, t1, k)) = l.get(2).and_then(|x| p_imul32(x))
        && t1 == t
        && k == u128::from(d)
    {
        let (src, t2, n) = match l.get(3).and_then(|x| p_mov32(x)) {
            Some((t2, z)) if t2 != r && z != t && z != r && ((z == x && x != t && x != r) || (x == t && prev.and_then(p_mov32) == Some((x, z)))) => (z, t2, 4),
            _ if x != t && x != r => (x, x, 3),
            _ => (usize::MAX, usize::MAX, 0),
        };
        if n != 0 && l.get(n).and_then(|x| p_bin32(x, '-')) == Some((t2, r)) {
            let sx = name(src);
            let mut v = vec![(t2, format!("{} = static_cast<uint32_t>({sx}) % {d}u;", name(t2)), true)];
            if r != t2 {
                v.push((r, format!("{} = static_cast<uint32_t>({sx}) / {d}u * {d}u;", name(r)), false));
            }
            if t != r && t != t2 {
                v.push((t, format!("{} = static_cast<uint32_t>({sx}) / {d}u;", name(t)), false));
            }
            return Some(Fold { len: n + 1, lines: order(src, v), signed: false, rem: true, d });
        }
    }
    Some(Fold { len: 2, lines: vec![(t, format!("{} = static_cast<uint32_t>({}) / {d}u;", name(t), name(x)), true)], signed: false, rem: false, d })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gerador determinístico (xorshift64*) para os 100.000 valores aleatórios.
    fn rng(seed: &mut u64) -> u64 {
        *seed ^= *seed >> 12;
        *seed ^= *seed << 25;
        *seed ^= *seed >> 27;
        seed.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Semântica x86 exata do idioma sem sinal simples (o que o C++ levantado calcula).
    fn u_simple(x: u32, m: u64, s: u32) -> u64 {
        (u64::from(x).wrapping_mul(m)) >> s
    }
    fn u_add(x: u32, m: u64, k: u32) -> u64 {
        let t = (u64::from(x).wrapping_mul(m)) >> 32;
        let y = x.wrapping_sub(t as u32);
        let y = y >> 1;
        let y = y.wrapping_add(t as u32);
        u64::from(y >> k)
    }
    fn s_idiom(x: i32, m: u64, s: u32) -> u64 {
        let prod = (i64::from(x) as u64).wrapping_mul(m);
        let u = prod >> 63;
        let t = ((prod as i64) >> s) as u64;
        u64::from((t as u32).wrapping_add(u as u32))
    }

    fn edges_u(d: u32) -> Vec<u32> {
        vec![0, 1, d - 1, d, d + 1, 0x7fff_ffff, 0x8000_0000, 0xffff_ffff, 2 * d - 1, 2 * d, u32::MAX - d, u32::MAX / d * d, u32::MAX / d * d - 1]
    }
    fn edges_s(d: i32) -> Vec<i32> {
        vec![i32::MIN, i32::MIN + 1, -d - 1, -d, -d + 1, -1, 0, 1, d - 1, d, d + 1, i32::MAX, i32::MAX - 1, i32::MIN / d * d, i32::MIN / d * d + 1, i32::MAX / d * d]
    }

    #[test]
    fn teorema_bate_com_forca_bruta_em_8_bits() {
        // todos os (m, s) com m < 2^10, s ≤ 16 no domínio [0, 256): identity_holds ⇔ varredura
        for s in 0..=16u32 {
            for m in 1..1024u128 {
                let d = (1u128 << s).div_ceil(m);
                if d < 2 {
                    continue;
                }
                let brute = (0..256u128).all(|y| (y * m) >> s == y / d);
                assert_eq!(identity_holds(m, s, d, 0, 255, 0), brute, "m={m} s={s} d={d}");
                // ramo negativo (c = −1, y ∈ [1, 128])
                let brute_n = (1..=128u128).all(|y| (y * m - 1) >> s == y / d);
                assert_eq!(identity_holds(m, s, d, 1, 128, -1), brute_n, "neg m={m} s={s} d={d}");
            }
        }
    }

    #[test]
    fn udiv_u32_exaustivo_nas_bordas_e_100k_aleatorios() {
        // (M, S, D) do clang x86-64 vistos no binário + clássicos
        let simple: &[(u64, u32, u32)] = &[(0x1539_0949, 36, 193), (0xCCCC_CCCD, 34, 5), (0xAAAA_AAAB, 33, 3), (0x51EB_851F, 37, 100), (0x1062_4DD3, 38, 1000)];
        for &(m, s, d) in simple {
            assert_eq!(udiv_divisor(u128::from(m), s, 32), Some(u64::from(d)));
            let mut seed = 0x9E37_79B9_7F4A_7C15 ^ u64::from(d);
            let xs: Vec<u32> = edges_u(d).into_iter().chain((0..100_000).map(|_| rng(&mut seed) as u32)).collect();
            for x in xs {
                assert_eq!(u_simple(x, m, s), u64::from(x / d), "x={x} d={d}");
            }
        }
        // mágico de 33 bits: x / 7 (M = 0x24924925, k = 2), x / 31 (0x08421085, k = 4)
        for &(m, k, d) in &[(0x2492_4925u64, 2u32, 7u32), (0x0842_1085, 4, 31)] {
            assert_eq!(udiv_divisor((1u128 << 32) + u128::from(m), 33 + k, 32), Some(u64::from(d)));
            let mut seed = 0x1234_5678 ^ u64::from(d);
            for x in edges_u(d).into_iter().chain((0..100_000).map(|_| rng(&mut seed) as u32)) {
                assert_eq!(u_add(x, m, k), u64::from(x / d), "x={x} d={d}");
            }
        }
        // aproximações recusadas: M − 1, S − 1 e o mágico de 32 bits sem o "add"
        assert_eq!(udiv_divisor(0x1539_0948, 36, 32), None);
        assert_eq!(udiv_divisor(0x1539_0949, 35, 32), None);
        assert_eq!(udiv_divisor(0x2492_4925, 32 + 3, 32), None);
        assert_eq!(udiv_divisor(0x0842_1085, 32, 32), None);
    }

    #[test]
    fn sdiv_i32_exaustivo_nas_bordas_e_100k_aleatorios() {
        let cases: &[(u64, u32, i32)] = &[(0x5555_5556, 32, 3), (0x51EB_851F, 37, 100), (0x51EB_851F, 38, 200), (0x6666_6667, 34, 10), (0x6666_6667, 33, 5)];
        for &(m, s, d) in cases {
            assert_eq!(sdiv32_divisor(u128::from(m), s), Some(d as u64), "m={m:#x} s={s}");
            let mut seed = 0xDEAD_BEEF ^ d as u64;
            for x in edges_s(d).into_iter().chain((0..100_000).map(|_| rng(&mut seed) as i32)) {
                assert_eq!(s_idiom(x, m, s), u64::from((x / d) as u32), "x={x} d={d}");
            }
        }
        // INT32_MIN explícito e mágicos inexatos recusados
        assert_eq!(s_idiom(i32::MIN, 0x5555_5556, 32), u64::from((i32::MIN / 3) as u32));
        assert_eq!(sdiv32_divisor(0x5555_5555, 32), None);
        assert_eq!(sdiv32_divisor(0x51EB_851E, 37), None);
        // M ≥ 2^32 (produto não caberia em 63 bits): fora
        assert_eq!(sdiv32_divisor(1u128 << 32, 33), None);
    }

    fn n(r: usize) -> String {
        NAMES[r].to_string()
    }

    #[test]
    fn janelas_textuais() {
        let z = |_r: usize| Some(Ext::Zero32);
        let sx = |_r: usize| Some(Ext::Sign32);
        let none = |_r: usize| None;
        // simples
        let w = ["rax = sc_imul_trunc<uint64_t>(rax, 0x15390949ull);", "rax = sc_shr<uint64_t>(rax, 36u);"];
        let f = match_window(&w, None, &z, &n).unwrap();
        assert_eq!((f.len, f.d, f.signed), (2, 193, false));
        assert_eq!(f.lines, vec![(0, "rax = static_cast<uint32_t>(rax) / 193u;".to_string(), true)]);
        // resto (x % 193): quociente + produto + subtração, fonte copiada na instrução anterior
        let w = [
            "rax = sc_imul_trunc<uint64_t>(rax, 0x15390949ull);",
            "rax = sc_shr<uint64_t>(rax, 36u);",
            "rcx = static_cast<uint32_t>(sc_imul_trunc<uint32_t>(static_cast<uint32_t>(rax), 0xc1u));",
            "rax = static_cast<uint32_t>(rbx);",
            "rax = static_cast<uint32_t>(rax) - static_cast<uint32_t>(rcx);",
        ];
        let f = match_window(&w, Some("rax = static_cast<uint32_t>(rbx);"), &z, &n).unwrap();
        assert!(f.rem && f.len == 5 && f.d == 193);
        assert_eq!(
            f.lines,
            vec![(0, "rax = static_cast<uint32_t>(rbx) % 193u;".to_string(), true), (1, "rcx = static_cast<uint32_t>(rbx) / 193u * 193u;".to_string(), false)]
        );
        // resto sem cópia: rcx = mulhi; rcx = q·D; rax −= rcx (rax é a fonte e o resultado: por último)
        let w = [
            "rcx = sc_imul_trunc<uint64_t>(rax, 0x15390949ull);",
            "rcx = sc_shr<uint64_t>(rcx, 36u);",
            "rcx = static_cast<uint32_t>(sc_imul_trunc<uint32_t>(static_cast<uint32_t>(rcx), 0xc1u));",
            "rax = static_cast<uint32_t>(rax) - static_cast<uint32_t>(rcx);",
        ];
        let f = match_window(&w, None, &z, &n).unwrap();
        assert_eq!(f.lines.iter().map(|x| x.1.as_str()).collect::<Vec<_>>(), vec!["rcx = static_cast<uint32_t>(rax) / 193u * 193u;", "rax = static_cast<uint32_t>(rax) % 193u;"]);
        // constante do produto ≠ D: só o quociente
        let w2 = [w[0], w[1], "rcx = static_cast<uint32_t>(sc_imul_trunc<uint32_t>(static_cast<uint32_t>(rcx), 0xc2u));", w[3]];
        assert_eq!(match_window(&w2, None, &z, &n).unwrap().len, 2);
        assert!(match_window(&w, None, &none, &n).is_none(), "operando sem prova de 32 bits");
        assert!(match_window(&w, None, &sx, &n).is_none(), "sign-extend não serve para o sem sinal");
        // ctx-> (sem --native-sig)
        let w = ["ctx->rcx = sc_imul_trunc<uint64_t>(ctx->r13, 0x15390949ull);", "ctx->rcx = sc_shr<uint64_t>(ctx->rcx, 36u);"];
        let nc = |r: usize| format!("ctx->{}", NAMES[r]);
        assert_eq!(match_window(&w, None, &z, &nc).unwrap().lines[0].1, "ctx->rcx = static_cast<uint32_t>(ctx->r13) / 193u;");
        // add (33 bits) com cópia via instrução anterior
        let w = [
            "rax = sc_imul_trunc<uint64_t>(rax, 0x8421085ull);",
            "rax = sc_shr<uint64_t>(rax, 32u);",
            "rcx = static_cast<uint32_t>(r14);",
            "rcx = static_cast<uint32_t>(rcx) - static_cast<uint32_t>(rax);",
            "rcx = static_cast<uint32_t>(sc_shr<uint32_t>(static_cast<uint32_t>(rcx), 1u));",
            "rcx = static_cast<uint32_t>(rcx) + static_cast<uint32_t>(rax);",
            "rcx = static_cast<uint32_t>(sc_shr<uint32_t>(static_cast<uint32_t>(rcx), 4u));",
        ];
        let f = match_window(&w, Some("rax = static_cast<uint32_t>(r14);"), &z, &n).unwrap();
        assert_eq!((f.len, f.d), (7, 31));
        assert_eq!(f.lines[1].1, "rcx = static_cast<uint32_t>(r14) / 31u;");
        assert!(match_window(&w, Some("rax = static_cast<uint32_t>(r15);"), &z, &n).is_none(), "cópia de outro registrador");
        assert!(match_window(&w, None, &z, &n).is_none());
        // com sinal
        let w = [
            "rcx = sc_imul_trunc<uint64_t>(rax, 0x51eb851full);",
            "rdx = rcx;",
            "rdx = sc_shr<uint64_t>(rdx, 63u);",
            "rcx = sc_sar<uint64_t>(rcx, 37u);",
            "rcx = static_cast<uint32_t>(rcx) + static_cast<uint32_t>(rdx);",
        ];
        let f = match_window(&w, None, &sx, &n).unwrap();
        assert_eq!((f.len, f.d, f.signed), (5, 100, true));
        assert_eq!(f.lines[0].1, "rcx = static_cast<uint32_t>(static_cast<int32_t>(rax) / 100);");
        assert_eq!(f.lines[1].1, "rdx = static_cast<uint64_t>(static_cast<int32_t>(rax) < 0);");
        assert!(match_window(&w, None, &z, &n).is_none(), "zero-extend não serve para o com sinal");
        // com sinal, X == T: o bit de sinal (lê X) vai antes
        let w = ["rax = sc_imul_trunc<uint64_t>(rax, 0x55555556ull);", "rcx = rax;", "rcx = sc_shr<uint64_t>(rcx, 63u);", "rax = sc_shr<uint64_t>(rax, 32u);", "rax = static_cast<uint32_t>(rax) + static_cast<uint32_t>(rcx);"];
        let f = match_window(&w, None, &sx, &n).unwrap();
        assert_eq!(f.lines[0].0, 1);
        assert_eq!(f.lines[1].1, "rax = static_cast<uint32_t>(static_cast<int32_t>(rax) / 3);");
        // sar32 k depois do shr 32
        let w = [
            "rcx = sc_imul_trunc<uint64_t>(rax, 0x51eb851full);",
            "rdx = rcx;",
            "rdx = sc_shr<uint64_t>(rdx, 63u);",
            "rcx = sc_shr<uint64_t>(rcx, 32u);",
            "rcx = static_cast<uint32_t>(sc_sar<uint32_t>(static_cast<uint32_t>(rcx), 6u));",
            "rcx = static_cast<uint32_t>(rcx) + static_cast<uint32_t>(rdx);",
        ];
        assert_eq!(match_window(&w, None, &sx, &n).unwrap().d, 200);
    }

    #[test]
    fn extensao_pela_ultima_escrita() {
        use iced_x86::{Decoder, DecoderOptions};
        let mut fac = InstructionInfoFactory::new();
        let d = |b: &[u8]| Decoder::with_ip(64, b, 0x1000, DecoderOptions::NONE).decode();
        let rax = 0;
        assert_eq!(write_ext(&mut fac, &d(&[0x89, 0xD8]), rax), Some(Some(Ext::Zero32))); // mov eax, ebx
        assert_eq!(write_ext(&mut fac, &d(&[0x48, 0x89, 0xD8]), rax), Some(None)); // mov rax, rbx
        assert_eq!(write_ext(&mut fac, &d(&[0x48, 0x63, 0xC7]), rax), Some(Some(Ext::Sign32))); // movsxd rax, edi
        assert_eq!(write_ext(&mut fac, &d(&[0x48, 0x98]), rax), Some(Some(Ext::Sign32))); // cdqe
        assert_eq!(write_ext(&mut fac, &d(&[0x0F, 0xB7, 0xC7]), rax), Some(Some(Ext::Zero32))); // movzx eax, di
        assert_eq!(write_ext(&mut fac, &d(&[0x88, 0xD8]), rax), Some(None)); // mov al, bl (parcial)
        assert_eq!(write_ext(&mut fac, &d(&[0x89, 0xDA]), rax), None); // mov edx, ebx
        assert_eq!(write_ext(&mut fac, &d(&[0xF7, 0xE1]), 2), Some(None)); // mul ecx (rdx implícito)
    }

/// Prova exaustiva (2^32 valores por idioma) dos 32 triplos (idioma, M, S) que aparecem no binário
/// (extraídos de src/recomp): o veredito do teorema (`udiv_divisor`/`sdiv32_divisor`) é exatamente o
/// da força bruta — aceita só se vale para todo x, e recusa se algum x diverge.
/// `cargo test -p sc-recomp --release --lib magic_exaustivo -- --ignored`
#[test]
#[ignore]
fn magic_exaustivo_2_32_nos_triplos_do_binario() {
    let trip: &[(char, u64, u32)] = &[
        ('A', 68174085u64, 38u32),
        ('A', 138547333u64, 33u32),
        ('A', 138547333u64, 37u32),
        ('A', 613566757u64, 35u32),
        ('S', 274877907u64, 38u32),
        ('S', 458129845u64, 35u32),
        ('S', 715827883u64, 32u32),
        ('S', 715827883u64, 33u32),
        ('S', 954437177u64, 33u32),
        ('S', 1119986379u64, 45u32),
        ('S', 1125899907u64, 50u32),
        ('S', 1374389535u64, 36u32),
        ('S', 1374389535u64, 37u32),
        ('S', 1374389535u64, 38u32),
        ('S', 1431655766u64, 32u32),
        ('S', 1717986919u64, 33u32),
        ('S', 1717986919u64, 34u32),
        ('S', 1717986919u64, 35u32),
        ('S', 1717986919u64, 36u32),
        ('S', 1808407283u64, 35u32),
        ('U', 50u64, 11u32),
        ('U', 272u64, 2u32),
        ('U', 6000u64, 11u32),
        ('U', 138547333u64, 32u32),
        ('U', 274877907u64, 38u32),
        ('U', 356059465u64, 36u32),
        ('U', 613566757u64, 32u32),
        ('U', 954437177u64, 33u32),
        ('U', 954437177u64, 34u32),
        ('U', 954437177u64, 35u32),
        ('U', 954437177u64, 36u32),
        ('U', 1374389535u64, 37u32)
    ];
    let hs: Vec<_> = trip
        .iter()
        .map(|&(k, m, s)| {
            std::thread::spawn(move || {
                let d = (1u128 << s).div_ceil(u128::from(m)) as u64;
                let (verdict, brute) = match k {
                    'U' => (udiv_divisor(u128::from(m), s, 32), d >= 2 && (0..=u32::MAX).all(|x| (u64::from(x) * m) >> s == u64::from(x) / d)),
                    'A' => (
                        udiv_divisor((1u128 << 32) + u128::from(m), s, 32),
                        d >= 2 && (0..=u32::MAX).all(|x| {
                            let t = (u64::from(x) * m) >> 32;
                            let y = ((x - t as u32) >> 1) + t as u32;
                            u64::from(y >> (s - 33)) == u64::from(x) / d
                        }),
                    ),
                    _ => (
                        sdiv32_divisor(u128::from(m), s),
                        d >= 2 && (i32::MIN..=i32::MAX).all(|x| {
                            let p = i64::from(x) * m as i64;
                            ((p >> s) as i32).wrapping_add((p < 0) as i32) == x / d as i32
                        }),
                    ),
                };
                (k, m, s, verdict, brute)
            })
        })
        .collect();
    let mut ok = 0;
    for h in hs {
        let (k, m, s, v, b) = h.join().unwrap();
        // 'A': o D da forma "add" é ceil(2^s / (2^32 + M)), não ceil(2^s / M)
        let b = if k == 'A' {
            let d = (1u128 << s).div_ceil((1u128 << 32) + u128::from(m)) as u64;
            d >= 2 && (0..=u32::MAX).all(|x| {
                let t = (u64::from(x) * m) >> 32;
                let y = ((x - t as u32) >> 1) + t as u32;
                u64::from(y >> (s - 33)) == u64::from(x) / d
            })
        } else {
            b
        };
        assert_eq!(v.is_some(), b, "{k} M={m:#x} S={s}: teorema {v:?} × força bruta {b}");
        println!("{k} M={m:#x} S={s} → {}", v.map_or("recusado (inexato)".to_string(), |d| format!("x / {d} exato em 2^32")));
        ok += 1;
    }
    assert_eq!(ok, 32);
}

}
