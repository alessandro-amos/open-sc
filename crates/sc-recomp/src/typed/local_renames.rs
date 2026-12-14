//! Passo 5.4b: nomes legíveis para os locais de registrador das funções `--native-sig`
//! (`--local-renames metadata/local_renames.toml`).
//!
//! Formato (gerado por `tools/sc-migrate/scripts/name_locals.py consolidate`):
//!
//! ```toml
//! [[local]]
//! addr = "0x100920440"   # entrada da função
//! reg = "rdi"            # nome do local/parâmetro de registrador no corpo nativo
//! name = "pEcoGame"      # nome legível
//! confidence = "high"    # high | medium | low
//! status = "approved"    # só approved (e nunca low) é aplicado
//! ```
//!
//! A troca é puramente léxica e só no texto da função nativa `static` (o adaptador
//! `extern "C" sc_fn_<hex>` continua lendo `ctx->reg`): um identificador de código igual ao
//! registrador, fora de comentários/literais e que não seja membro (`->x`, `.x`, `::x`), vira o
//! nome novo. Como o nome novo não aparece em lugar nenhum da função (dupla guarda: nem como
//! membro, nem em outra declaração, nem como função/macro citada), a troca é um renomeio
//! alfa de um identificador local: mesmo programa, mesmos bits.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::{BTreeMap, BTreeSet};

/// Locais aprovados por função: entrada → (registrador → nome).
#[derive(Debug, Clone, Default)]
pub struct LocalRenames {
    pub by_fn: BTreeMap<u64, BTreeMap<String, String>>,
    /// Entradas no arquivo: aprovadas e válidas, não aprovadas (proposed/rejected/low) e recusadas
    /// já na carga (nome inválido, registrador inválido ou duplicado na função).
    pub approved: usize,
    pub not_approved: usize,
    pub refused_on_load: usize,
}

#[derive(Debug, Deserialize)]
struct File {
    #[serde(default)]
    local: Vec<Entry>,
}

#[derive(Debug, Deserialize)]
struct Entry {
    addr: String,
    reg: String,
    name: String,
    confidence: String,
    status: String,
}

const CPP_KEYWORDS: &[&str] = &[
    "alignas", "alignof", "and", "and_eq", "asm", "auto", "bitand", "bitor", "bool", "break", "case", "catch", "char", "char8_t", "char16_t",
    "char32_t", "class", "compl", "concept", "const", "consteval", "constexpr", "constinit", "const_cast", "continue", "co_await", "co_return",
    "co_yield", "decltype", "default", "delete", "do", "double", "dynamic_cast", "else", "enum", "explicit", "export", "extern", "false",
    "float", "for", "friend", "goto", "if", "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not", "not_eq", "nullptr",
    "operator", "or", "or_eq", "private", "protected", "public", "register", "reinterpret_cast", "requires", "return", "short", "signed",
    "sizeof", "static", "static_assert", "static_cast", "struct", "switch", "template", "this", "thread_local", "throw", "true", "try",
    "typedef", "typeid", "typename", "union", "unsigned", "using", "virtual", "void", "volatile", "wchar_t", "while", "xor", "xor_eq",
];

/// Identificadores fixos do código emitido e nomes que podem ser macro/global da libc ou do runtime.
const RESERVED: &[&str] = &[
    "ctx", "self", "pThis", "sp", "sc", "off", "sc_off", "main", "errno", "assert", "stdin", "stdout", "stderr", "unix", "linux", "major",
    "minor", "makedev", "offsetof", "isnan", "isinf", "isfinite", "isnormal", "signbit", "fpclassify", "setjmp", "longjmp", "va_list",
    "va_start", "va_end", "va_arg", "abs", "fabs", "min", "max", "memcpy", "memset", "memmove", "strlen", "printf", "exit", "abort", "time",
    "clock", "rand", "rindex", "bzero", "select", "signal", "raise", "environ", "optarg", "optind", "errno_t", "size_t", "ssize_t",
    "ptrdiff_t", "intptr_t", "uintptr_t", "nullptr_t", "uint8_t", "uint16_t", "uint32_t", "uint64_t", "int8_t", "int16_t", "int32_t",
    "int64_t", "flags", "mxcsr", "ea", "jt", "fn", "tmp",
];

/// Nome de registrador que o `--native-sig` usa como local/parâmetro (`rax`..`r15`, `xmm0`..`xmm15`).
pub fn is_reg(s: &str) -> bool {
    if super::native::NAMES.contains(&s) {
        return true;
    }
    s.strip_prefix("xmm").is_some_and(|n| !n.is_empty() && n.len() <= 2 && n.bytes().all(|b| b.is_ascii_digit()) && n.parse::<u32>().is_ok_and(|v| v < 16) && !(n.len() == 2 && n.starts_with('0')))
}

/// Parece nome de registrador x86 (inclusive sub-registradores: `eax`, `al`, `r8d`, `xmm17`...).
fn looks_like_reg(s: &str) -> bool {
    if is_reg(s) || s.starts_with("xmm") || s.starts_with("jt_tgt_") {
        return true;
    }
    const SUB: &[&str] = &[
        "eax", "ebx", "ecx", "edx", "esi", "edi", "ebp", "esp", "ax", "bx", "cx", "dx", "si", "di", "bp", "al", "ah", "bl", "bh", "cl", "ch", "dl",
        "dh", "sil", "dil", "bpl", "spl", "rsp", "rip",
    ];
    if SUB.contains(&s) {
        return true;
    }
    // r8..r15 com sufixo d/w/b
    if let Some(r) = s.strip_prefix('r') {
        let digits: String = r.chars().take_while(|c| c.is_ascii_digit()).collect();
        if !digits.is_empty() && matches!(&r[digits.len()..], "" | "d" | "w" | "b") {
            return true;
        }
    }
    false
}

/// Motivo pelo qual `name` não é um nome legível aceitável (independe da função).
pub fn name_problem(name: &str) -> Option<&'static str> {
    let b = name.as_bytes();
    if b.is_empty() || b.len() > 40 || !b[0].is_ascii_lowercase() || !b.iter().all(|c| c.is_ascii_alphanumeric()) {
        return Some("identificador inválido (esperado [a-z][A-Za-z0-9]{0,39})");
    }
    if CPP_KEYWORDS.contains(&name) {
        return Some("palavra-chave C++");
    }
    if name.contains("__") || name.starts_with('_') {
        return Some("prefixo reservado");
    }
    if looks_like_reg(name) {
        return Some("nome de registrador");
    }
    if RESERVED.contains(&name) || name.starts_with("sc_") || (name.starts_with("sc") && name[2..].starts_with(|c: char| c.is_ascii_uppercase())) {
        return Some("reservado (runtime/macro)");
    }
    None
}

impl LocalRenames {
    pub fn parse(text: &str) -> Result<LocalRenames> {
        let f: File = toml::from_str(text).context("local_renames.toml")?;
        let mut o = LocalRenames::default();
        let mut seen: BTreeSet<(u64, String)> = BTreeSet::new();
        for e in f.local {
            let addr = u64::from_str_radix(e.addr.trim_start_matches("0x"), 16).with_context(|| format!("addr {}", e.addr))?;
            if !seen.insert((addr, e.reg.clone())) {
                bail!("entrada duplicada para 0x{addr:x} {}", e.reg);
            }
            if !matches!(e.confidence.as_str(), "high" | "medium" | "low") {
                bail!("0x{addr:x} {}: confidence inválida {:?}", e.reg, e.confidence);
            }
            if !matches!(e.status.as_str(), "approved" | "proposed" | "rejected") {
                bail!("0x{addr:x} {}: status inválido {:?}", e.reg, e.status);
            }
            // regra de ouro: só high/medium aprovados viram identificador
            if e.status != "approved" || e.confidence == "low" {
                o.not_approved += 1;
                continue;
            }
            let m = o.by_fn.entry(addr).or_default();
            if !is_reg(&e.reg) || name_problem(&e.name).is_some() || m.values().any(|n| *n == e.name) {
                o.refused_on_load += 1;
                continue;
            }
            m.insert(e.reg, e.name);
            o.approved += 1;
        }
        o.by_fn.retain(|_, m| !m.is_empty());
        Ok(o)
    }

    pub fn load(p: &std::path::Path) -> Result<LocalRenames> {
        let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
        LocalRenames::parse(&t).with_context(|| p.display().to_string())
    }
}

/// Identificador de código em `code[start..end]`; `member` = precedido de `->`, `.` ou `::`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ident {
    pub start: usize,
    pub end: usize,
    pub member: bool,
}

/// Identificadores de código (fora de comentários `//`/`/* */` e de literais de string/char).
pub fn code_idents(code: &str) -> Vec<Ident> {
    let b = code.as_bytes();
    let n = b.len();
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = b[i];
        if c == b'/' && i + 1 < n && b[i + 1] == b'/' {
            while i < n && b[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && i + 1 < n && b[i + 1] == b'*' {
            i += 2;
            while i + 1 < n && !(b[i] == b'*' && b[i + 1] == b'/') {
                i += 1;
            }
            i = (i + 2).min(n);
        } else if c == b'"' || c == b'\'' {
            i += 1;
            while i < n && b[i] != c {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            i += 1;
        } else if c.is_ascii_digit() {
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.' || b[i] == b'\'') {
                i += 1;
            }
        } else if c.is_ascii_alphabetic() || c == b'_' {
            let s = i;
            while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let mut k = s;
            while k > 0 && (b[k - 1] == b' ' || b[k - 1] == b'\t') {
                k -= 1;
            }
            let member = k > 0 && (b[k - 1] == b'.' || (k > 1 && ((b[k - 2] == b'-' && b[k - 1] == b'>') || (b[k - 2] == b':' && b[k - 1] == b':'))));
            out.push(Ident { start: s, end: i, member });
        } else {
            i += 1;
        }
    }
    out
}

/// Resultado da aplicação numa função.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    /// (registrador, nome) efetivamente trocados, em ordem de registrador.
    pub renamed: Vec<(String, String)>,
    /// (registrador, nome, motivo) recusados pela guarda do Rust.
    pub refused: Vec<(String, String, &'static str)>,
}

/// Renomeia, no texto `fn_text` (assinatura + corpo da função nativa `static`), os locais/parâmetros
/// de registrador aprovados em `map`. Dupla guarda: o nome novo não pode aparecer como identificador
/// em lugar nenhum de `fn_text` (parâmetro, outro local, membro, função, macro), não pode repetir
/// outro nome novo e tem de passar em [`name_problem`]; o registrador tem de aparecer como local.
pub fn apply(fn_text: &str, map: &BTreeMap<String, String>) -> (String, Applied) {
    let ids = code_idents(fn_text);
    let all: BTreeSet<&str> = ids.iter().map(|x| &fn_text[x.start..x.end]).collect();
    let locals: BTreeSet<&str> = ids.iter().filter(|x| !x.member).map(|x| &fn_text[x.start..x.end]).collect();
    let mut ap = Applied::default();
    let mut eff: BTreeMap<&str, &str> = BTreeMap::new();
    let mut used: BTreeSet<&str> = BTreeSet::new();
    for (reg, name) in map {
        let why = if !is_reg(reg) {
            Some("registrador inválido")
        } else if !locals.contains(reg.as_str()) {
            Some("registrador ausente da função")
        } else if let Some(p) = name_problem(name) {
            Some(p)
        } else if all.contains(name.as_str()) {
            Some("colide com identificador da função")
        } else if !used.insert(name.as_str()) {
            Some("nome repetido na função")
        } else {
            None
        };
        match why {
            Some(w) => ap.refused.push((reg.clone(), name.clone(), w)),
            None => {
                eff.insert(reg.as_str(), name.as_str());
                ap.renamed.push((reg.clone(), name.clone()));
            }
        }
    }
    if eff.is_empty() {
        return (fn_text.to_string(), ap);
    }
    let mut o = String::with_capacity(fn_text.len() + 64);
    let mut last = 0;
    for x in &ids {
        if x.member {
            continue;
        }
        if let Some(n) = eff.get(&fn_text[x.start..x.end]) {
            o.push_str(&fn_text[last..x.start]);
            o.push_str(n);
            last = x.end;
        }
    }
    o.push_str(&fn_text[last..]);
    (o, ap)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SETINT: &str = "static uint64_t GB_cEcoGameEffect_SetIntParams(CpuCtx *ctx, uint64_t pThis, uint64_t intParamType, uint64_t pInt, uint64_t r14) {
    const ScView_GB_cEcoGameEffect self{pThis}; // this: GB::cEcoGameEffect*
    uint64_t rdi = 0, rax = 0, r15 = 0; // registradores guest como locais C++
    r15 = pInt;
    if (static_cast<uint32_t>(intParamType) == 7u) {
        rdi = self->mpEcoGame;
        r14 = (r14 & ~0xFFull) | static_cast<uint8_t>(0x1u);
        if (rdi == 0) {
            return static_cast<uint32_t>(r14);
        }
        ctx->rdi = rdi; // rdi sincronizado
        rax = sc::vcall(ctx, rdi, 0x110ull, 0x9204e2ull, rdi, sc_load32(r15)); // GB::cEcoGame::RefFromUnitSlot(int) const
    }
    self->mSlotRef = rax;
    return static_cast<uint32_t>(r14);
}
";

    fn m(v: &[(&str, &str)]) -> BTreeMap<String, String> {
        v.iter().map(|(a, b)| (a.to_string(), b.to_string())).collect()
    }

    #[test]
    fn renomeia_locais_parametros_e_preserva_membros_e_comentarios() {
        let (o, ap) = apply(SETINT, &m(&[("rdi", "pEcoGame"), ("rax", "slotRef"), ("r14", "result")]));
        assert_eq!(ap.refused, vec![]);
        assert_eq!(ap.renamed.len(), 3);
        assert!(o.contains("uint64_t pInt, uint64_t result) {"));
        assert!(o.contains("uint64_t pEcoGame = 0, slotRef = 0, r15 = 0; // registradores guest como locais C++"));
        assert!(o.contains("pEcoGame = self->mpEcoGame;"));
        // membro `ctx->rdi` intocado; comentário intocado
        assert!(o.contains("ctx->rdi = pEcoGame; // rdi sincronizado"));
        assert!(o.contains("result = (result & ~0xFFull)"));
        assert!(o.contains("self->mSlotRef = slotRef;"));
        // nenhum identificador de código rdi/rax/r14 sobrou (fora de membro)
        for x in code_idents(&o) {
            let t = &o[x.start..x.end];
            assert!(x.member || !matches!(t, "rdi" | "rax" | "r14"), "sobrou {t}");
        }
    }

    #[test]
    fn colisao_com_parametro_local_membro_ou_funcao_e_recusada() {
        for (reg, name) in [("rdi", "pInt"), ("rax", "intParamType"), ("rdi", "mpEcoGame"), ("rax", "vcall"), ("rdi", "r15"), ("rax", "self"), ("rax", "ctx")] {
            let (o, ap) = apply(SETINT, &m(&[(reg, name)]));
            assert_eq!(o, SETINT, "{reg}->{name} deveria ser recusado");
            assert_eq!(ap.refused.len(), 1, "{reg}->{name}");
        }
        // dois registradores com o mesmo nome: só o primeiro (ordem de registrador) entra
        let (_, ap) = apply(SETINT, &m(&[("rax", "pObj"), ("rdi", "pObj")]));
        assert_eq!(ap.renamed, vec![("rax".to_string(), "pObj".to_string())]);
        assert_eq!(ap.refused[0].2, "nome repetido na função");
        // registrador que não é local da função
        let (o, ap) = apply(SETINT, &m(&[("rbx", "pFoo")]));
        assert_eq!(o, SETINT);
        assert_eq!(ap.refused[0].2, "registrador ausente da função");
    }

    #[test]
    fn nomes_invalidos_reservados_e_palavras_chave() {
        for n in ["class", "new", "__x", "_Foo", "Foo", "", "x_y", "eax", "r8d", "xmm3", "sc_load32", "scFoo", "errno", "uint64_t", "flags", "ctx", "sp"] {
            assert!(name_problem(n).is_some(), "{n}");
        }
        for n in ["pEcoGame", "unitId", "slotRef", "i0", "i", "index", "isValid", "elapsedSec", "scale"] {
            assert_eq!(name_problem(n), None, "{n}");
        }
    }

    #[test]
    fn toml_so_aplica_approved_high_medium() {
        let t = r#"
[[local]]
addr = "0x100920440"
reg = "rdi"
name = "pEcoGame"
confidence = "high"
status = "approved"

[[local]]
addr = "0x100920440"
reg = "r15"
name = "pValues"
confidence = "low"
status = "proposed"

[[local]]
addr = "0x100920440"
reg = "rax"
name = "slotRef"
confidence = "low"
status = "approved"

[[local]]
addr = "0x100920440"
reg = "r14"
name = "class"
confidence = "medium"
status = "approved"
"#;
        let lr = LocalRenames::parse(t).unwrap();
        assert_eq!(lr.approved, 1);
        assert_eq!(lr.not_approved, 2); // low proposed + low "approved" (barrado)
        assert_eq!(lr.refused_on_load, 1); // palavra-chave
        assert_eq!(lr.by_fn[&0x100920440], m(&[("rdi", "pEcoGame")]));
        let dup = format!("{t}\n[[local]]\naddr = \"0x100920440\"\nreg = \"rdi\"\nname = \"pX\"\nconfidence = \"high\"\nstatus = \"approved\"\n");
        assert!(LocalRenames::parse(&dup).is_err());
    }

    #[test]
    fn literais_e_comentarios_nao_sao_tocados() {
        let s = "uint64_t rax = 0; /* rax */ sc_trap(\"rax\"); char c = 'r'; rax += 0x1'0ull; // rax\n";
        let (o, ap) = apply(s, &m(&[("rax", "count")]));
        assert_eq!(ap.renamed.len(), 1);
        assert_eq!(o, "uint64_t count = 0; /* rax */ sc_trap(\"rax\"); char c = 'r'; count += 0x1'0ull; // rax\n");
    }

    #[test]
    fn determinismo_d1_mesma_entrada_mesma_saida() {
        let mm = m(&[("rdi", "pEcoGame"), ("rax", "slotRef"), ("r15", "pValues")]);
        let a = apply(SETINT, &mm);
        for _ in 0..8 {
            assert_eq!(apply(SETINT, &mm), a);
        }
        let (o, _) = apply(SETINT, &BTreeMap::new());
        assert_eq!(o, SETINT);
    }
}
