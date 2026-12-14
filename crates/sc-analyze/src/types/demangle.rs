//! Demangling Itanium C++ (Apple Clang) em lote via `c++filt` (1 processo, stdin/stdout) e
//! parser estrutural do texto demangled: classe, método, ctor/dtor, `const`, parâmetros.
//!
//! O `c++filt` do Xcode é o demangler do próprio toolchain que gerou o binário (fidelidade
//! total); o parser abaixo só divide o texto em componentes de nível superior.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Demangle de todos os nomes (únicos) numa só execução de `c++filt`.
pub fn demangle_all(names: &[String]) -> Result<BTreeMap<String, String>> {
    let mut uniq: Vec<&str> = names.iter().map(|s| s.as_str()).collect();
    uniq.sort_unstable();
    uniq.dedup();
    let mut child = Command::new("c++filt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("executando c++filt")?;
    let mut stdin = child.stdin.take().unwrap();
    let input: String = uniq.iter().flat_map(|s| [*s, "\n"]).collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut out = String::new();
    child.stdout.take().unwrap().read_to_string(&mut out)?;
    writer.join().map_err(|_| anyhow::anyhow!("thread de escrita do c++filt"))??;
    let st = child.wait()?;
    if !st.success() {
        bail!("c++filt saiu com {st}");
    }
    let lines: Vec<&str> = out.split('\n').collect();
    if lines.len() < uniq.len() {
        bail!("c++filt devolveu {} linhas para {} nomes", lines.len(), uniq.len());
    }
    Ok(uniq.iter().zip(lines).map(|(m, d)| (m.to_string(), d.to_string())).collect())
}

/// Assinatura estruturada de uma função C++ demangled.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sig {
    /// Qualificador completo (`GB::cEcoGame`) — vazio para funções livres no namespace global.
    pub scope: String,
    /// Nome do método/função (`CreateUnit`, `~cEcoGame`, `operator new`).
    pub method: String,
    pub is_ctor: bool,
    pub is_dtor: bool,
    pub is_const: bool,
    pub params: Vec<String>,
    pub variadic: bool,
    /// `non-virtual thunk to` / `virtual thunk to` / `covariant return thunk to`.
    pub thunk: bool,
}

impl Sig {
    /// Assinatura textual normalizada (sem tipo de retorno).
    pub fn text(&self) -> String {
        let mut s = String::new();
        if !self.scope.is_empty() {
            s.push_str(&self.scope);
            s.push_str("::");
        }
        s.push_str(&self.method);
        s.push('(');
        s.push_str(&self.params.join(", "));
        if self.variadic {
            if !self.params.is_empty() {
                s.push_str(", ");
            }
            s.push_str("...");
        }
        s.push(')');
        if self.is_const {
            s.push_str(" const");
        }
        s
    }
    /// Assinatura sem o escopo (para comparar implementações de um mesmo slot).
    pub fn local(&self) -> String {
        let mut c = self.clone();
        c.scope.clear();
        if c.is_dtor {
            c.method = "~".into();
        }
        c.text()
    }
}

fn opens(c: u8) -> bool {
    matches!(c, b'<' | b'(' | b'[' | b'{')
}
fn closes(c: u8) -> bool {
    matches!(c, b'>' | b')' | b']' | b'}')
}

/// Divide `s` por `sep` em nível 0 de aninhamento de `<>()[]{}`.
pub fn split_top(s: &str, sep: &str) -> Vec<String> {
    let b = s.as_bytes();
    let sb = sep.as_bytes();
    let mut out = vec![];
    let mut depth: i32 = 0;
    let mut start = 0;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if opens(c) {
            depth += 1;
        } else if closes(c) {
            depth -= 1;
        } else if depth == 0 && b[i..].starts_with(sb) {
            out.push(s[start..i].trim().to_string());
            i += sb.len();
            start = i;
            continue;
        }
        i += 1;
    }
    out.push(s[start..].trim().to_string());
    out
}

/// Remove argumentos de template finais (`foo<int>` → `foo`).
pub fn strip_targs(s: &str) -> &str {
    if !s.ends_with('>') || s.starts_with("operator") {
        return s;
    }
    let b = s.as_bytes();
    let mut depth = 0;
    for i in (0..b.len()).rev() {
        match b[i] {
            b'>' => depth += 1,
            b'<' => {
                depth -= 1;
                if depth == 0 {
                    return &s[..i];
                }
            }
            _ => {}
        }
    }
    s
}

/// Analisa o texto demangled de uma função. `None` para dados (`vtable for`, variáveis…).
pub fn parse_sig(dem: &str) -> Option<Sig> {
    let mut s = dem.trim();
    let mut thunk = false;
    for p in ["non-virtual thunk to ", "virtual thunk to ", "covariant return thunk to "] {
        if let Some(r) = s.strip_prefix(p) {
            s = r;
            thunk = true;
        }
    }
    for p in ["vtable for ", "typeinfo for ", "typeinfo name for ", "guard variable for ", "VTT for ", "construction vtable for "] {
        if s.starts_with(p) {
            return None;
        }
    }
    // sufixos de qualificação do método
    let mut is_const = false;
    loop {
        if let Some(r) = s.strip_suffix(" const") {
            is_const = true;
            s = r;
        } else if let Some(r) = s.strip_suffix(" volatile") {
            s = r;
        } else if let Some(r) = s.strip_suffix(" &&").or_else(|| s.strip_suffix(" &")) {
            s = r;
        } else {
            break;
        }
    }
    if !s.ends_with(')') {
        return None;
    }
    // parêntese de abertura da lista de parâmetros (casamento só de parênteses)
    let b = s.as_bytes();
    let mut depth = 0;
    let mut open = None;
    for i in (0..b.len()).rev() {
        match b[i] {
            b')' => depth += 1,
            b'(' => {
                depth -= 1;
                if depth == 0 {
                    open = Some(i);
                    break;
                }
            }
            _ => {}
        }
    }
    let open = open?;
    let mut name_part = s[..open].trim_end();
    let params_txt = &s[open + 1..s.len() - 1];
    if name_part.is_empty() {
        return None;
    }
    // nome qualificado (com possível tipo de retorno à esquerda em funções template)
    let (scope, method) = if let Some(pos) = find_operator(name_part) {
        let method = name_part[pos..].to_string();
        let mut q = name_part[..pos].trim_end();
        q = q.strip_suffix("::").unwrap_or(q);
        let q = strip_return_type(q);
        (q.to_string(), method)
    } else {
        name_part = strip_return_type(name_part);
        let comps = split_top(name_part, "::");
        let method = comps.last().cloned().unwrap_or_default();
        let scope = comps[..comps.len().saturating_sub(1)].join("::");
        (scope, method)
    };
    if method.is_empty() || method.contains(' ') && !method.starts_with("operator") {
        return None;
    }
    let mut params: Vec<String> = vec![];
    let mut variadic = false;
    let t = params_txt.trim();
    if !t.is_empty() && t != "void" {
        for p in split_top(t, ",") {
            if p == "..." {
                variadic = true;
            } else {
                params.push(p);
            }
        }
    }
    let base_method = strip_targs(&method);
    let comps = split_top(&scope, "::");
    let last_scope = comps.last().map(|c| strip_targs(c)).unwrap_or("");
    let is_dtor = base_method.starts_with('~');
    let is_ctor = !scope.is_empty() && !is_dtor && base_method == last_scope;
    Some(Sig { scope, method, is_ctor, is_dtor, is_const, params, variadic, thunk })
}

/// Posição de `operator` como componente de nome (no nível 0).
fn find_operator(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'<' || c == b'(' || c == b'[' || c == b'{' {
            depth += 1;
        } else if c == b'>' || c == b')' || c == b']' || c == b'}' {
            depth -= 1;
        } else if depth == 0 && b[i..].starts_with(b"operator") {
            let pre_ok = i == 0 || b[i - 1] == b':' || b[i - 1] == b' ';
            let post = b.get(i + 8).copied().unwrap_or(b' ');
            let post_ok = !(post.is_ascii_alphanumeric() || post == b'_');
            if pre_ok && post_ok {
                return Some(i);
            }
        }
        i += 1;
    }
    None
}

/// Remove o tipo de retorno que o `c++filt` imprime antes do nome de funções template.
fn strip_return_type(s: &str) -> &str {
    let b = s.as_bytes();
    let mut depth = 0i32;
    let mut last_space = None;
    for (i, &c) in b.iter().enumerate() {
        if opens(c) {
            depth += 1;
        } else if closes(c) {
            depth -= 1;
        } else if depth == 0 && c == b' ' {
            last_space = Some(i);
        }
    }
    match last_space {
        Some(i) => &s[i + 1..],
        None => s,
    }
}

/// Classe ABI de um parâmetro (System V x86-64).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParamAbi {
    /// Ocupa 1 registrador inteiro; `pointee` = classe/tipo apontado se ponteiro/referência.
    Int { pointee: Option<String>, is_ref: bool },
    /// Ocupa 2 registradores inteiros (`__int128`, ponteiro para método).
    Int2,
    /// `float`/`double` → xmm.
    Sse,
    /// `long double` → memória.
    Memory,
    /// Classe/enum por valor: depende do tipo (resolvido pelo chamador).
    ByValue(String),
}

const INTEGRAL: &[&str] = &[
    "bool", "char", "signed char", "unsigned char", "wchar_t", "char16_t", "char32_t", "short", "unsigned short",
    "int", "unsigned int", "long", "unsigned long", "long long", "unsigned long long", "std::nullptr_t",
    "decltype(nullptr)",
];

/// Tira `const`/`volatile` de nível superior.
pub fn strip_cv(t: &str) -> &str {
    let mut t = t.trim();
    loop {
        if let Some(r) = t.strip_suffix(" const") {
            t = r.trim_end();
        } else if let Some(r) = t.strip_suffix(" volatile") {
            t = r.trim_end();
        } else if let Some(r) = t.strip_prefix("const ") {
            t = r.trim_start();
        } else {
            return t;
        }
    }
}

pub fn classify_param(p: &str) -> ParamAbi {
    let t = strip_cv(p);
    if t.contains("::*") {
        // ponteiro para membro: método → 2 regs, dado → 1
        return if t.ends_with(')') || t.contains(")(") { ParamAbi::Int2 } else { ParamAbi::Int { pointee: None, is_ref: false } };
    }
    if t.contains("(*") || t.contains("(&") || t.ends_with(')') {
        return ParamAbi::Int { pointee: None, is_ref: false };
    }
    if let Some(r) = t.strip_suffix("&&").or_else(|| t.strip_suffix('&')) {
        return ParamAbi::Int { pointee: Some(strip_cv(r).to_string()), is_ref: true };
    }
    if let Some(r) = t.strip_suffix('*') {
        return ParamAbi::Int { pointee: Some(strip_cv(r).to_string()), is_ref: false };
    }
    if t.ends_with(']') {
        return ParamAbi::Int { pointee: None, is_ref: false };
    }
    match t {
        "float" | "double" => ParamAbi::Sse,
        "long double" => ParamAbi::Memory,
        "__int128" | "unsigned __int128" => ParamAbi::Int2,
        _ if INTEGRAL.contains(&t) => ParamAbi::Int { pointee: None, is_ref: false },
        _ => ParamAbi::ByValue(t.to_string()),
    }
}

/// Tamanho em bytes de um tipo escalar embutido (para casar com a largura do acesso).
pub fn builtin_size(t: &str) -> Option<u8> {
    Some(match strip_cv(t) {
        "bool" | "char" | "signed char" | "unsigned char" => 1,
        "short" | "unsigned short" | "char16_t" => 2,
        "int" | "unsigned int" | "wchar_t" | "char32_t" | "float" => 4,
        "long" | "unsigned long" | "long long" | "unsigned long long" | "double" => 8,
        _ => return None,
    })
}

/// Tipo C++ de largura fixa equivalente a um escalar embutido.
pub fn builtin_cpp(t: &str) -> Option<&'static str> {
    Some(match strip_cv(t) {
        "bool" => "bool",
        "char" | "signed char" => "int8_t",
        "unsigned char" => "uint8_t",
        "short" => "int16_t",
        "unsigned short" | "char16_t" => "uint16_t",
        "int" => "int32_t",
        "unsigned int" | "wchar_t" | "char32_t" => "uint32_t",
        "float" => "float",
        "long" | "long long" => "int64_t",
        "unsigned long" | "unsigned long long" => "uint64_t",
        "double" => "double",
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_method() {
        let s = parse_sig("GB::cEcoGame::CreateUnit(unsigned int, cSPTransform const&, unsigned int)").unwrap();
        assert_eq!(s.scope, "GB::cEcoGame");
        assert_eq!(s.method, "CreateUnit");
        assert_eq!(s.params, vec!["unsigned int", "cSPTransform const&", "unsigned int"]);
        assert!(!s.is_const && !s.is_ctor && !s.is_dtor);
        let s = parse_sig("GB::cEcoGameEffect::IsRunning() const").unwrap();
        assert!(s.is_const && s.params.is_empty());
        let s = parse_sig("non-virtual thunk to GB::cEcoGameEffect::~cEcoGameEffect()").unwrap();
        assert!(s.thunk && s.is_dtor);
        let s = parse_sig("GB::cEcoGameEffect::cEcoGameEffect(GB::cEcoGameDescription*)").unwrap();
        assert!(s.is_ctor);
        let s = parse_sig("eastl::vector<int, eastl::allocator>::vector(eastl::vector<int, eastl::allocator> const&)").unwrap();
        assert!(s.is_ctor && s.scope == "eastl::vector<int, eastl::allocator>");
        let s = parse_sig("EA::Allocator::ZoneObject::operator new(unsigned long, EA::Allocator::ICoreAllocator*, char const*)").unwrap();
        assert_eq!(s.method, "operator new");
        assert_eq!(s.scope, "EA::Allocator::ZoneObject");
        assert_eq!(s.params[0], "unsigned long");
        let s = parse_sig("operator new(unsigned long, char const*, int, unsigned int, char const*, int)").unwrap();
        assert_eq!((s.scope.as_str(), s.method.as_str()), ("", "operator new"));
        let s = parse_sig("EA::IO::IStream& EA::IO::operator>><0ul>(EA::IO::IStream&, eastl::bitset<0ul>&)").unwrap();
        assert_eq!(s.scope, "EA::IO");
        assert_eq!(s.method, "operator>><0ul>");
        let s = parse_sig("(anonymous namespace)::Create(EA::Swarm::cDescription*, int)").unwrap();
        assert_eq!(s.scope, "(anonymous namespace)");
        assert_eq!(s.method, "Create");
        let s = parse_sig("foo(void (*)(int, char), int)").unwrap();
        assert_eq!(s.params.len(), 2);
        assert!(parse_sig("vtable for GB::cEcoGame").is_none());
        assert!(parse_sig("GB::kSomeGlobal").is_none());
        assert!(parse_sig("EA::ResourceMan::DatabasePackedFile::CompactDatabaseInternal()::kTempPathPrefix").is_none());
    }

    #[test]
    fn classify() {
        assert_eq!(classify_param("cSPTransform const&"), ParamAbi::Int { pointee: Some("cSPTransform".into()), is_ref: true });
        assert_eq!(classify_param("GB::cIEcoGame const*"), ParamAbi::Int { pointee: Some("GB::cIEcoGame".into()), is_ref: false });
        assert_eq!(classify_param("float"), ParamAbi::Sse);
        assert_eq!(classify_param("unsigned int"), ParamAbi::Int { pointee: None, is_ref: false });
        assert_eq!(classify_param("void (GB::cFoo::*)(int)"), ParamAbi::Int2);
        assert_eq!(classify_param("EA::Swarm::cIVisualEffect::tTransitionType"), ParamAbi::ByValue("EA::Swarm::cIVisualEffect::tTransitionType".into()));
    }

    #[test]
    fn cxxfilt_batch() {
        let m = demangle_all(&["__ZN2GB8cEcoGame10CreateUnitEjRK12cSPTransformj".into(), "_main".into()]).unwrap();
        assert_eq!(m["__ZN2GB8cEcoGame10CreateUnitEjRK12cSPTransformj"], "GB::cEcoGame::CreateUnit(unsigned int, cSPTransform const&, unsigned int)");
    }
}
