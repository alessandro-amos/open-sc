//! Simplificação textual do corpo de **uma instrução** já levantado pelo emissor clássico
//! (`ops_*.rs`, fonte única da semântica): substitui temporários `const T x = E;` pelo uso e limpa
//! casts redundantes. Só transformações cuja equivalência é local e verificável no texto:
//!
//! - **E puro** (só registradores do `CpuCtx`, locais, literais e funções puras da lista
//!   [`PURE_FNS`]): pode ir para qualquer uso posterior se nenhuma linha intermediária escreve o que
//!   `E` lê. Mais de um uso só se `E` é atômico (não duplica expressão).
//! - **E com carga** (`sc_load*`): exatamente um uso; as linhas intermediárias são definições puras
//!   e a linha do uso não tem outra operação de memória nem chamada com `ctx` (a ordem relativa
//!   das operações de memória não muda — D5) — exceto quando a linha do uso **é** o `store`/`push`
//!   que consome o valor (os argumentos são avaliados antes da escrita).
//! - **E com efeito** (`sc_pop64*`): só `const T v = E;` imediatamente seguido de `ctx->r = v;`.
//!
//! Se o tipo de `E` não é provadamente `T`, a substituição é `static_cast<T>(E)` (mesma conversão
//! que a inicialização fazia).

use std::collections::BTreeSet;

/// Funções sem efeito colateral nem acesso à memória guest (argumentos por valor).
pub const PURE_FNS: &[&str] = &[
    "static_cast",
    "sc_img",
    "sc_xf32",
    "sc_xf64",
    "sc_f32_from",
    "sc_f64_from",
    "sc_ucomiss",
    "sc_ucomisd",
    "sc_comiss",
    "sc_comisd",
    "sc_parity8",
];
/// Prefixos de funções puras (`sc_flags_add32`, `sc_sext8_32`...).
const PURE_PREFIXES: &[&str] = &["sc_flags_", "sc_sext"];
/// Cargas da memória guest (somente leitura).
const LOAD_PREFIXES: &[&str] = &["sc_load"];

const FLAG_LOCALS: [&str; 6] = ["cf", "pf", "af", "zf", "sf", "of"];
const GPRS: [&str; 16] = ["rax", "rcx", "rdx", "rbx", "rsp", "rbp", "rsi", "rdi", "r8", "r9", "r10", "r11", "r12", "r13", "r14", "r15"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tok {
    /// Identificador (com `::` agregado: `off::mpX`, `std::bit_cast`).
    Ident(String),
    /// Membro depois de `->` ou `.` (não é variável).
    Member(String),
    Num(String),
    Punct(String),
}

pub fn tokenize(s: &str) -> Vec<Tok> {
    let b = s.as_bytes();
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || (b[i] == b':' && b.get(i + 1) == Some(&b':') && b.get(i + 2).is_some_and(|x| x.is_ascii_alphabetic() || *x == b'_'))) {
                if b[i] == b':' {
                    i += 2;
                } else {
                    i += 1;
                }
            }
            let w = s[st..i].to_string();
            let after_member = matches!(v.last(), Some(Tok::Punct(p)) if p == "->" || p == ".");
            v.push(if after_member { Tok::Member(w) } else { Tok::Ident(w) });
            continue;
        }
        if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            v.push(Tok::Num(s[st..i].to_string()));
            continue;
        }
        // comentário `//` até o fim da linha (não é código)
        if c == b'/' && b.get(i + 1) == Some(&b'/') {
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if !c.is_ascii() {
            let ch = s[i..].chars().next().unwrap();
            i += ch.len_utf8();
            v.push(Tok::Punct(ch.to_string()));
            continue;
        }
        // operadores de 3/2 caracteres primeiro
        let three = s.get(i..i + 3).unwrap_or("");
        let two = s.get(i..i + 2).unwrap_or("");
        let p = if ["<<=", ">>="].contains(&three) {
            three
        } else if ["->", "==", "!=", "<=", ">=", "&&", "||", "<<", ">>", "+=", "-=", "*=", "/=", "|=", "&=", "^=", "++", "--", "::"].contains(&two) {
            two
        } else {
            &s[i..i + 1]
        };
        i += p.len();
        v.push(Tok::Punct(p.to_string()));
    }
    v
}

/// Definição `const T nome = E;` (uma linha, um statement).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Def {
    pub ty: String,
    pub name: String,
    pub expr: String,
}

fn is_ident(s: &str) -> bool {
    let mut c = s.chars();
    c.next().is_some_and(|f| f.is_ascii_alphabetic() || f == '_') && c.all(|x| x.is_ascii_alphanumeric() || x == '_')
}

/// Parênteses/colchetes balanceados e sem `;`/`{`/`}` fora de nada (expressão simples).
fn balanced(s: &str) -> bool {
    let mut d: i32 = 0;
    for c in s.chars() {
        match c {
            '(' | '[' => d += 1,
            ')' | ']' => {
                d -= 1;
                if d < 0 {
                    return false;
                }
            }
            ';' | '{' | '}' | '"' | '\'' => return false,
            _ => {}
        }
    }
    d == 0
}

pub fn parse_def(line: &str) -> Option<Def> {
    let r = line.strip_prefix("const ")?;
    let (ty, r) = r.split_once(' ')?;
    if !matches!(ty, "uint8_t" | "uint16_t" | "uint32_t" | "uint64_t" | "int32_t" | "int64_t" | "bool" | "unsigned" | "float" | "double" | "ScXmm") {
        return None;
    }
    let (name, r) = r.split_once(" = ")?;
    if !is_ident(name) {
        return None;
    }
    let e = r.strip_suffix(';')?;
    if !balanced(e) || e.trim().is_empty() {
        return None;
    }
    Some(Def { ty: ty.to_string(), name: name.to_string(), expr: e.to_string() })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Pure,
    Load,
    Effect,
}

/// Chamadas (`nome(`) de uma expressão.
fn calls(t: &[Tok]) -> Vec<&str> {
    let mut v = Vec::new();
    for (i, k) in t.iter().enumerate() {
        if let Tok::Ident(n) = k {
            let next = t.get(i + 1);
            let is_call = matches!(next, Some(Tok::Punct(p)) if p == "(")
                || (matches!(next, Some(Tok::Punct(p)) if p == "<") && n.as_str() == "static_cast");
            if is_call || (n.starts_with("sc::")) {
                v.push(n.as_str());
            }
        }
    }
    v
}

fn is_pure_fn(n: &str) -> bool {
    PURE_FNS.contains(&n) || PURE_PREFIXES.iter().any(|p| n.starts_with(p))
}
fn is_load_fn(n: &str) -> bool {
    LOAD_PREFIXES.iter().any(|p| n.starts_with(p)) || n == "sc::field_get" || n == "sc::get"
}

pub fn classify(expr: &str) -> Kind {
    let t = tokenize(expr);
    let mut k = Kind::Pure;
    for (i, tok) in t.iter().enumerate() {
        if let Tok::Punct(p) = tok
            && (p == "=" || p == "++" || p == "--" || p.ends_with('=') && !["==", "!=", "<=", ">="].contains(&p.as_str()))
        {
            return Kind::Effect;
        }
        // `ctx` como argumento (não `ctx->`): só em `sc_img(ctx, ...)` é leitura pura.
        if tok == &Tok::Ident("ctx".into()) && !matches!(t.get(i + 1), Some(Tok::Punct(p)) if p == "->") {
            let in_img = i >= 2 && t[i - 2] == Tok::Ident("sc_img".into());
            if !in_img {
                return Kind::Effect;
            }
        }
    }
    for c in calls(&t) {
        if is_pure_fn(c) {
            continue;
        }
        if is_load_fn(c) {
            k = Kind::Load;
            continue;
        }
        return Kind::Effect;
    }
    k
}

/// O que uma expressão lê: campos do `CpuCtx` e locais.
#[derive(Debug, Default, Clone)]
struct Reads {
    fields: BTreeSet<String>,
    locals: BTreeSet<String>,
}

fn reads(expr: &str) -> Reads {
    let t = tokenize(expr);
    let mut r = Reads::default();
    for (i, k) in t.iter().enumerate() {
        match k {
            Tok::Member(m) if i >= 2 && t[i - 2] == Tok::Ident("ctx".into()) => {
                r.fields.insert(m.clone());
            }
            Tok::Ident(n) if n != "ctx" && !n.contains("::") => {
                r.locals.insert(n.clone());
            }
            _ => {}
        }
    }
    r
}

/// O que uma linha (statement) pode escrever. `all` = desconhecido (chamada com `ctx`, bloco...).
#[derive(Debug, Default, Clone)]
struct Writes {
    all: bool,
    fields: BTreeSet<String>,
    locals: BTreeSet<String>,
    memory: bool,
}

fn writes(line: &str) -> Writes {
    let mut w = Writes::default();
    if line.contains('{') || line.contains('}') || line.starts_with("if ") || line.starts_with('#') {
        w.all = true;
        return w;
    }
    if parse_def(line).is_some() {
        // define um local novo; a expressão pode ter efeito (pop) → conservador
        let d = parse_def(line).unwrap();
        if classify(&d.expr) == Kind::Effect {
            w.all = true;
        }
        w.locals.insert(d.name);
        return w;
    }
    let t = tokenize(line);
    // chamadas com ctx (não sc_img) → tudo
    for (i, tok) in t.iter().enumerate() {
        if tok == &Tok::Ident("ctx".into()) && !matches!(t.get(i + 1), Some(Tok::Punct(p)) if p == "->") {
            let in_img = i >= 2 && t[i - 2] == Tok::Ident("sc_img".into());
            if !in_img {
                w.all = true;
                return w;
            }
        }
    }
    for c in calls(&t) {
        if c.starts_with("sc_store") || c == "sc::field_set" || c == "sc::set" {
            w.memory = true;
        } else if !is_pure_fn(c) && !is_load_fn(c) {
            w.all = true;
            return w;
        }
    }
    // atribuição de topo: LHS op= RHS
    let mut depth = 0i32;
    for (i, tok) in t.iter().enumerate() {
        match tok {
            Tok::Punct(p) if p == "(" || p == "[" => depth += 1,
            Tok::Punct(p) if p == ")" || p == "]" => depth -= 1,
            Tok::Punct(p) if depth == 0 && (p == "=" || (p.ends_with('=') && !["==", "!=", "<=", ">="].contains(&p.as_str())) || p == "++" || p == "--") => {
                match (t.first(), t.get(1), t.get(2)) {
                    (Some(Tok::Ident(c)), Some(Tok::Punct(a)), Some(Tok::Member(f))) if c == "ctx" && a == "->" => {
                        w.fields.insert(f.clone());
                    }
                    (Some(Tok::Ident(n)), _, _) if i == 1 => {
                        w.locals.insert(n.clone());
                    }
                    _ => w.all = true,
                }
            }
            _ => {}
        }
    }
    w
}

fn conflicts(r: &Reads, w: &Writes) -> bool {
    w.all || r.fields.iter().any(|f| w.fields.contains(f)) || r.locals.iter().any(|l| w.locals.contains(l))
}

/// Passo 5.2b (`--native-sig`): o que uma expressão lê (campos do `CpuCtx` e locais).
pub fn reads_pub(e: &str) -> ReadsOf {
    ReadsOf(reads(e))
}

#[derive(Debug, Clone, Default)]
pub struct ReadsOf(Reads);

/// A linha pode escrever algo que `r` lê?
pub fn conflicts_pub(r: &ReadsOf, line: &str) -> bool {
    conflicts(&r.0, &writes(line))
}

/// (cargas, stores/push, chamada com `ctx`) de uma linha.
pub fn mem_ops_pub(line: &str) -> (usize, usize, bool) {
    mem_ops(line)
}

/// Ocorrências do identificador `name` (como variável) em `line`.
fn count_ident(line: &str, name: &str) -> usize {
    tokenize(line).iter().filter(|t| matches!(t, Tok::Ident(n) if n == name)).count()
}

/// Substitui as ocorrências (variável) de `name` por `repl`, preservando o resto do texto.
pub fn replace_ident(line: &str, name: &str, repl: &str) -> String {
    replace_ident2(line, name, repl, repl)
}

/// Como [`replace_ident`], mas usa `bare` (expressão sem parênteses externos) onde a ocorrência é
/// um operando inteiro — argumento `(x)`/`, x,` ou lado direito de atribuição `= x;` — e
/// `wrapped` nas demais posições.
pub fn replace_ident2(line: &str, name: &str, bare: &str, wrapped: &str) -> String {
    let b = line.as_bytes();
    let mut out = String::with_capacity(line.len() + wrapped.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c.is_ascii_alphabetic() || c == b'_' {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            let w = &line[st..i];
            let prev2 = &line[st.saturating_sub(2)..st];
            let prev1 = &line[st.saturating_sub(1)..st];
            let next2 = line.get(i..i + 2).unwrap_or("");
            let is_var = w == name && prev2 != "->" && prev1 != "." && prev2 != "::" && next2 != "::";
            if is_var {
                let before = line[..st].trim_end();
                let after = line[i..].trim_start();
                let pc = before.chars().last();
                let p2 = before.chars().rev().nth(1);
                let arg = matches!(pc, Some('(' | ',')) && (after.starts_with(',') || after.starts_with(')'));
                let assign = pc == Some('=') && matches!(p2, Some(' ' | '+' | '-' | '*' | '/' | '%' | '&' | '|' | '^')) && after == ";";
                out.push_str(if arg || assign { bare } else { wrapped });
            } else {
                out.push_str(w);
            }
            continue;
        }
        if c.is_ascii_digit() {
            let st = i;
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                i += 1;
            }
            out.push_str(&line[st..i]);
            continue;
        }
        let ch = line[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Expressão que ocupa um termo inteiro (não precisa de parênteses): identificador, número,
/// `ctx->campo[...]`, chamada `f(...)`/`static_cast<T>(...)` ou `( ... )`.
pub fn is_primary(e: &str) -> bool {
    let e = e.trim();
    if is_ident(e) || e.chars().all(|c| c.is_ascii_alphanumeric()) && e.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return true;
    }
    if let Some(r) = e.strip_prefix("ctx->") {
        return r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    }
    // f(...) ou static_cast<T>(...) ou (...) cobrindo tudo
    let open = match e.find('(') {
        Some(i) => i,
        None => return false,
    };
    let head = &e[..open];
    let head_ok = head.is_empty()
        || is_ident(head)
        || head.starts_with("static_cast<") && head.ends_with('>') && !head[12..head.len() - 1].contains(['(', ')'])
        || head.starts_with("sc::") && (is_ident(&head[4..]) || head.contains('<') && head.ends_with('>') && !head.contains('('));
    if !head_ok || !e.ends_with(')') {
        return false;
    }
    matching_paren(e, open) == Some(e.len() - 1)
}

/// Índice do `)` que fecha o `(` em `open`.
pub fn matching_paren(s: &str, open: usize) -> Option<usize> {
    let b = s.as_bytes();
    let mut d = 0i32;
    for (i, &c) in b.iter().enumerate().skip(open) {
        if c == b'(' {
            d += 1;
        } else if c == b')' {
            d -= 1;
            if d == 0 {
                return Some(i);
            }
        }
    }
    None
}

/// Expressão atômica (pode ser duplicada sem custo nem perda de legibilidade).
fn is_atomic(e: &str) -> bool {
    let e = e.trim();
    if is_ident(e) || e.chars().next().is_some_and(|c| c.is_ascii_digit()) && e.chars().all(|c| c.is_ascii_alphanumeric()) {
        return true;
    }
    if let Some(r) = e.strip_prefix("ctx->") {
        return r.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    }
    // static_cast<uintN_t>(ctx->r) / static_cast<uintN_t>(ctx->r >> 8)
    if let Some(r) = e.strip_prefix("static_cast<")
        && let Some((_, inner)) = r.split_once(">(")
        && let Some(inner) = inner.strip_suffix(')')
    {
        let inner = inner.trim();
        let inner = inner.strip_suffix(" >> 8").unwrap_or(inner);
        return inner.strip_prefix("ctx->").is_some_and(|f| GPRS.contains(&f));
    }
    false
}

fn norm_ty(t: &str) -> &str {
    if t == "unsigned" { "uint32_t" } else { t }
}

/// Tipo C++ provado de uma expressão simples (ou `None`).
pub fn infer(e: &str) -> Option<String> {
    let e = e.trim();
    if let Some(n) = e.strip_suffix("ull") {
        if n.starts_with("0x") && n.len() > 2 && n[2..].chars().all(|c| c.is_ascii_hexdigit()) || !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()) {
            return Some("uint64_t".into());
        }
    }
    if let Some(n) = e.strip_suffix('u')
        && (n.starts_with("0x") && n.len() > 2 && n[2..].chars().all(|c| c.is_ascii_hexdigit()) || !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
    {
        return Some("uint32_t".into());
    }
    if e == "true" || e == "false" || FLAG_LOCALS.contains(&e) {
        return Some("bool".into());
    }
    if e == "self" || e == "sp" {
        return Some("uint64_t".into());
    }
    if let Some(f) = e.strip_prefix("ctx->")
        && GPRS.contains(&f)
    {
        return Some("uint64_t".into());
    }
    if !is_primary(e) {
        // soma/produto de termos primários (separados por ` + `/` - `/` * ` fora de parênteses):
        // só termos u32/u64 (sem u8/u16, que promovem a int) → o tipo do maior
        let b = e.as_bytes();
        let mut depth = 0i32;
        let mut terms = Vec::new();
        let mut st = 0;
        let mut k = 0;
        while k < b.len() {
            match b[k] {
                b'(' | b'[' => depth += 1,
                b')' | b']' => depth -= 1,
                b' ' if depth == 0 => {
                    let op = e.get(k..k + 3).unwrap_or("");
                    if op == " + " || op == " - " || op == " * " {
                        terms.push(&e[st..k]);
                        st = k + 3;
                        k += 3;
                        continue;
                    }
                }
                _ => {}
            }
            k += 1;
        }
        terms.push(&e[st..]);
        if terms.len() < 2 {
            return None;
        }
        let mut any64 = false;
        for tm in terms {
            let ty = if tm.starts_with("off::") && !tm.contains(' ') {
                Some("uint32_t".to_string())
            } else if is_primary(tm) {
                infer(tm)
            } else {
                None
            };
            match ty.as_deref() {
                Some("uint64_t") => any64 = true,
                Some("uint32_t") => {}
                _ => return None,
            }
        }
        return Some(if any64 { "uint64_t" } else { "uint32_t" }.into());
    }
    let open = e.find('(')?;
    let head = &e[..open];
    if let Some(t) = head.strip_prefix("static_cast<").and_then(|h| h.strip_suffix('>')) {
        return Some(norm_ty(t).to_string());
    }
    let n = match head {
        "sc_load8" | "sc_load_stack8" => "uint8_t",
        "sc_load16" | "sc_load_stack16" => "uint16_t",
        "sc_load32" | "sc_load_stack32" => "uint32_t",
        "sc_load64" | "sc_load_stack64" | "sc_pop64" | "sc_pop64_stack" | "sc_img" | "sc_ucomiss" | "sc_ucomisd" | "sc_comiss" | "sc_comisd" => "uint64_t",
        "sc_load_f32" | "sc_xf32" | "sc_f32_from" => "float",
        "sc_load_f64" | "sc_xf64" | "sc_f64_from" => "double",
        h if h.starts_with("sc_flags_") && !h.contains('<') => "uint64_t",
        h if h.starts_with("sc::field_get<") => return Some(norm_ty(&h[14..h.len() - 1]).to_string()),
        _ => return None,
    };
    Some(n.into())
}

/// (forma sem parênteses externos, forma para qualquer posição).
fn repl_for(d: &Def) -> (String, String) {
    let ty = norm_ty(&d.ty);
    let same = infer(&d.expr).is_some_and(|t| t == ty);
    if same {
        let w = if is_primary(&d.expr) { d.expr.clone() } else { format!("({})", d.expr) };
        (d.expr.clone(), w)
    } else {
        let c = format!("static_cast<{}>({})", d.ty, d.expr);
        (c.clone(), c)
    }
}

/// Operações de memória/efeito numa linha: cargas, `store`, chamadas com `ctx`.
fn mem_ops(line: &str) -> (usize, usize, bool) {
    let t = tokenize(line);
    let mut loads = 0;
    let mut stores = 0;
    for c in calls(&t) {
        if is_load_fn(c) {
            loads += 1;
        } else if c.starts_with("sc_store") || c.starts_with("sc_push") || c == "sc::field_set" {
            stores += 1;
        }
    }
    let ctx_call = t.iter().enumerate().any(|(i, tok)| {
        tok == &Tok::Ident("ctx".into())
            && !matches!(t.get(i + 1), Some(Tok::Punct(p)) if p == "->")
            && !(i >= 2 && t[i - 2] == Tok::Ident("sc_img".into()))
    });
    (loads, stores, ctx_call)
}

/// Linha que é exatamente um `store`/`push` (o valor carregado entra como argumento).
fn is_store_stmt(line: &str) -> bool {
    let heads = ["sc_store8(", "sc_store16(", "sc_store32(", "sc_store64(", "sc_store128(", "sc_store_f32(", "sc_store_f64(", "sc_push64(ctx, ", "sc_push64_stack(ctx, "];
    let heads2 = ["sc_store_stack8(", "sc_store_stack16(", "sc_store_stack32(", "sc_store_stack64(", "sc_store_stack128("];
    let Some(body) = line.strip_suffix(';') else { return false };
    let h = heads.iter().chain(heads2.iter()).find(|h| body.starts_with(**h));
    match h {
        Some(h) => {
            let open = h.find('(').unwrap();
            matching_paren(body, open) == Some(body.len() - 1)
        }
        None => false,
    }
}

/// `ctx->campo = RHS;` simples (campo GPR, sem índice).
fn simple_ctx_assign(line: &str) -> Option<(&str, &str)> {
    let r = line.strip_prefix("ctx->")?;
    let (f, rhs) = r.split_once(" = ")?;
    if !GPRS.contains(&f) {
        return None;
    }
    Some((f, rhs.strip_suffix(';')?))
}

/// Chamadas com `ctx` como argumento (efeito arbitrário), exceto `sc_img(ctx, ...)`.
fn ctx_calls(line: &str) -> usize {
    let t = tokenize(line);
    t.iter()
        .enumerate()
        .filter(|(i, tok)| {
            **tok == Tok::Ident("ctx".into())
                && !matches!(t.get(i + 1), Some(Tok::Punct(p)) if p == "->")
                && !(*i >= 2 && t[i - 2] == Tok::Ident("sc_img".into()))
        })
        .count()
}

/// A linha do uso avalia a expressão substituída antes de qualquer efeito próprio: ou não tem
/// chamada com `ctx`, ou é exatamente um statement `f(ctx, ...)` (argumentos antes do corpo).
/// Atribuições `LHS = RHS` avaliam o RHS antes da escrita (C++17).
fn use_line_ok(line: &str) -> bool {
    match ctx_calls(line) {
        0 => true,
        1 => {
            let Some(body) = line.strip_suffix(';') else { return false };
            let Some(open) = body.find('(') else { return false };
            let head = &body[..open];
            (is_ident(head) || head.starts_with("sc::") && is_ident(&head[4..]))
                && body[open + 1..].starts_with("ctx")
                && matching_paren(body, open) == Some(body.len() - 1)
        }
        _ => false,
    }
}

/// Substitui temporários (regras no topo do módulo). Devolve as linhas restantes.
pub fn inline_temps(lines: &[String]) -> Vec<String> {
    let mut v: Vec<String> = lines.to_vec();
    let mut i = 0;
    while i < v.len() {
        let Some(d) = parse_def(&v[i]) else {
            i += 1;
            continue;
        };
        if try_inline(&mut v, i, &d) {
            v.remove(i);
            // recomeça do início: uma substituição pode habilitar outra anterior? Não (só posteriores
            // mudam), mas a linha `i` agora é a seguinte.
            continue;
        }
        i += 1;
    }
    v
}

fn try_inline(v: &mut [String], i: usize, d: &Def) -> bool {
    let uses: Vec<(usize, usize)> = v.iter().enumerate().skip(i + 1).map(|(j, l)| (j, count_ident(l, &d.name))).filter(|x| x.1 > 0).collect();
    if uses.is_empty() {
        return false;
    }
    // redefinição posterior do mesmo nome
    if v.iter().skip(i + 1).any(|l| parse_def(l).is_some_and(|x| x.name == d.name)) {
        return false;
    }
    if uses.iter().any(|(j, _)| v[*j].contains('{') || v[*j].contains('}') || v[*j].starts_with('#')) {
        return false;
    }
    let total: usize = uses.iter().map(|x| x.1).sum();
    let last = uses.last().unwrap().0;
    let kind = classify(&d.expr);
    let ok = match kind {
        Kind::Pure => {
            if total > 1 && !is_atomic(&d.expr) {
                return false;
            }
            let r = reads(&d.expr);
            // nenhuma linha entre a definição e o último uso escreve o que E lê (a própria linha do
            // uso avalia E antes da sua escrita: atribuição C++17 / argumentos antes da chamada)
            (i + 1..last).all(|k| !conflicts(&r, &writes(&v[k])))
                && uses.iter().all(|(j, _)| use_line_ok(&v[*j]))
        }
        Kind::Load => {
            if total != 1 {
                return false;
            }
            let j = last;
            let between_pure = (i + 1..j).all(|k| parse_def(&v[k]).is_some_and(|x| classify(&x.expr) == Kind::Pure));
            let (loads, stores, ctx_call) = mem_ops(&v[j]);
            // `cmovcc r, [m]`: a carga acontece sempre no x86; dentro de `c ? s : d` ela ficaria
            // condicional (Passo 5.3: corrigido — o temporário `s` fica e a carga continua antes).
            let ternary = tokenize(&v[j]).iter().any(|t| matches!(t, Tok::Punct(p) if p == "?"));
            let line_ok = if ternary {
                false
            } else if is_store_stmt(&v[j]) {
                // o próprio store/push consome o valor: nenhuma outra carga na linha
                loads == 0 && stores == 1
            } else {
                loads == 0 && stores == 0 && !ctx_call
            };
            between_pure && line_ok
        }
        Kind::Effect => {
            total == 1 && last == i + 1 && simple_ctx_assign(&v[last]).is_some_and(|(_, rhs)| rhs == d.name)
        }
    };
    if !ok {
        return false;
    }
    let (bare, wrapped) = if kind == Kind::Effect { (d.expr.clone(), d.expr.clone()) } else { repl_for(d) };
    for (j, _) in uses {
        v[j] = replace_ident2(&v[j], &d.name, &bare, &wrapped);
    }
    true
}

/// `static_cast<T>(X)` que começa em `pos` (índice do `s` de static_cast): (T, X, fim exclusivo).
fn parse_cast_at(s: &str, pos: usize) -> Option<(String, String, usize)> {
    let r = s.get(pos..)?.strip_prefix("static_cast<")?;
    let gt = r.find('>')?;
    let ty = &r[..gt];
    if ty.contains(['(', ')', '<']) {
        return None;
    }
    let open = pos + "static_cast<".len() + gt + 1;
    if s.as_bytes().get(open) != Some(&b'(') {
        return None;
    }
    let close = matching_paren(s, open)?;
    Some((ty.to_string(), s[open + 1..close].to_string(), close + 1))
}

fn is_word_start(s: &str, pos: usize) -> bool {
    pos == 0 || !s.as_bytes()[pos - 1].is_ascii_alphanumeric() && s.as_bytes()[pos - 1] != b'_'
}

/// Uma passada de limpeza de casts; devolve `None` se nada mudou.
fn cleanup_once(s: &str) -> Option<String> {
    let mut pos = 0;
    while let Some(k) = s[pos..].find("static_cast<") {
        let at = pos + k;
        pos = at + 1;
        if !is_word_start(s, at) {
            continue;
        }
        let Some((ty, inner, end)) = parse_cast_at(s, at) else { continue };
        let ity = infer(&inner);
        let inner_t = inner.trim();
        // static_cast<T>(X) com X já do tipo T (X primário)
        if ity.as_deref() == Some(norm_ty(&ty)) && is_primary(inner_t) {
            return Some(format!("{}{}{}", &s[..at], inner_t, &s[end..]));
        }
        // static_cast<intN_t>(static_cast<uintN_t>(ctx->gpr)) → static_cast<intN_t>(ctx->gpr)
        if ty.starts_with("int")
            && let Some((ty2, inner2, end2)) = parse_cast_at(inner_t, 0)
            && end2 == inner_t.len()
            && ty2 == format!("u{ty}")
            && (inner2.strip_prefix("ctx->").is_some_and(|f| GPRS.contains(&f)) || inner2 == "self")
        {
            return Some(format!("{}static_cast<{ty}>({inner2}){}", &s[..at], &s[end..]));
        }
    }
    None
}

/// Limpeza de casts + atribuição composta, numa linha.
pub fn cleanup(line: &str) -> String {
    let mut s = line.to_string();
    for _ in 0..64 {
        match cleanup_once(&s) {
            Some(n) => s = n,
            None => break,
        }
    }
    // ctx->r = static_cast<uintN_t>(E uintN_t);  → ctx->r = E;  (N = 32/64: atribuição a u64 estende com zero)
    if let Some((f, rhs)) = simple_ctx_assign(&s)
        && let Some((ty, inner, end)) = parse_cast_at(rhs, 0)
        && end == rhs.len()
        && (ty == "uint64_t" || ty == "uint32_t")
        && infer(&inner).as_deref() == Some(ty.as_str())
    {
        s = format!("ctx->{f} = {inner};");
    }
    // ctx->r = ctx->r OP atom;  → ctx->r OP= atom;
    if let Some((f, rhs)) = simple_ctx_assign(&s) {
        let lhs = format!("ctx->{f} ");
        if let Some(r) = rhs.strip_prefix(&lhs) {
            for op in ["+", "-", "&", "|", "^"] {
                if let Some(atom) = r.strip_prefix(&format!("{op} "))
                    && is_atomic(atom)
                    && infer(atom).as_deref() == Some("uint64_t")
                {
                    s = format!("ctx->{f} {op}= {atom};");
                    break;
                }
            }
        }
    }
    s
}

/// Açúcar de acesso a campo: `sc_loadN(self + off::X)` → `sc::field_get<uintN_t>(self, off::X)` e
/// `sc_storeN(self + off::X, V);` → `sc::field_set<uintN_t>(self, off::X, V);` (mesmo helper TSO,
/// `sc_typed_rt.h`). Devolve (linha, gets, sets).
pub fn field_sugar(line: &str) -> (String, usize, usize) {
    let mut s = line.to_string();
    let (mut g, mut st) = (0, 0);
    for (n, ty) in [("8", "uint8_t"), ("16", "uint16_t"), ("32", "uint32_t"), ("64", "uint64_t")] {
        loop {
            let pat = format!("sc_load{n}(self + ");
            let Some(at) = s.find(&pat) else { break };
            if !is_word_start(&s, at) {
                break;
            }
            let open = at + format!("sc_load{n}").len();
            let Some(close) = matching_paren(&s, open) else { break };
            let off = s[open + 1 + "self + ".len()..close].to_string();
            s = format!("{}sc::field_get<{ty}>(self, {off}){}", &s[..at], &s[close + 1..]);
            g += 1;
        }
        let pat = format!("sc_store{n}(self + ");
        if s.starts_with(&pat)
            && let Some(close) = matching_paren(&s, format!("sc_store{n}").len())
            && close + 2 == s.len()
            && s.ends_with(");")
        {
            let inner = &s[format!("sc_store{n}(self + ").len()..close];
            // separa o offset (primeiro argumento) do valor no primeiro `, ` de topo
            let mut depth = 0i32;
            let mut split = None;
            for (i, c) in inner.char_indices() {
                match c {
                    '(' | '[' => depth += 1,
                    ')' | ']' => depth -= 1,
                    ',' if depth == 0 => {
                        split = Some(i);
                        break;
                    }
                    _ => {}
                }
            }
            if let Some(k) = split {
                let off = inner[..k].trim().to_string();
                let val = inner[k + 1..].trim().to_string();
                s = format!("sc::field_set<{ty}>(self, {off}, {val});");
                st += 1;
            }
        }
    }
    (s, g, st)
}

/// Simplificação completa do corpo de uma instrução.
pub fn simplify(lines: &[String]) -> Vec<String> {
    inline_temps(lines).iter().map(|l| cleanup(l)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(v: &[&str]) -> Vec<String> {
        simplify(&v.iter().map(|x| x.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn mov_carga_com_ea() {
        assert_eq!(
            s(&["const uint64_t ea = ctx->rbx + 0x68ull;", "ctx->rax = static_cast<uint32_t>(sc_load32(ea));"]),
            vec!["ctx->rax = sc_load32(ctx->rbx + 0x68ull);"]
        );
    }

    #[test]
    fn push_pop() {
        assert_eq!(s(&["const uint64_t v = ctx->rbp;", "sc_push64_stack(ctx, v);"]), vec!["sc_push64_stack(ctx, ctx->rbp);"]);
        assert_eq!(s(&["const uint64_t v = sc_pop64_stack(ctx);", "ctx->rbx = v;"]), vec!["ctx->rbx = sc_pop64_stack(ctx);"]);
    }

    #[test]
    fn add_rsp_composta() {
        assert_eq!(
            s(&["const uint64_t a = ctx->rsp;", "const uint64_t b = 0x8ull;", "ctx->rsp = static_cast<uint64_t>(a + b);"]),
            vec!["ctx->rsp += 0x8ull;"]
        );
    }

    #[test]
    fn lea_soma() {
        assert_eq!(s(&["ctx->rsi = static_cast<uint64_t>(ctx->rbx + 0x6cull);"]), vec!["ctx->rsi = ctx->rbx + 0x6cull;"]);
        assert_eq!(s(&["ctx->rsi = static_cast<uint64_t>(self + off::mSlotRef);"]), vec!["ctx->rsi = self + off::mSlotRef;"]);
    }

    #[test]
    fn carga_nao_cruza_outra_carga() {
        // dois loads: o primeiro não pode ir para depois do segundo
        let v = s(&[
            "const uint64_t ea = ctx->rsi;",
            "const uint16_t a = sc_load16(ctx->rdi);",
            "const uint16_t b = sc_load16(ea);",
            "const uint64_t fl = sc_flags_sub16(a, b);",
            "zf = (fl & SC_ZF) != 0;",
        ]);
        assert!(v.iter().any(|l| l.starts_with("const uint16_t a")), "{v:?}");
    }

    #[test]
    fn temp_puro_nao_cruza_escrita() {
        // `a` lê rax; a linha intermediária escreve rax → não substitui no uso posterior
        let v = s(&["const uint64_t a = ctx->rax;", "ctx->rax = 0x1ull;", "ctx->rcx = a;"]);
        assert_eq!(v[0], "const uint64_t a = ctx->rax;");
        // flags locais: cin lê cf, que é reescrito depois do último uso → ok
        let v = s(&["const bool cin = cf;", "ctx->rax = static_cast<uint32_t>(ctx->rax + cin);", "cf = false;"]);
        assert_eq!(v, vec!["ctx->rax = static_cast<uint32_t>(ctx->rax + cin);".replace("cin", "cf"), "cf = false;".to_string()]);
    }

    #[test]
    fn tipos_diferentes_ganham_cast() {
        let v = s(&["const uint8_t b = 0x5u;", "ctx->rax = static_cast<uint8_t>(ctx->rax - b);"]);
        assert_eq!(v, vec!["ctx->rax = static_cast<uint8_t>(ctx->rax - static_cast<uint8_t>(0x5u));"]);
    }

    #[test]
    fn campos() {
        assert_eq!(field_sugar("ctx->rax = sc_load32(self + off::mnUnitTypeId);").0, "ctx->rax = sc::field_get<uint32_t>(self, off::mnUnitTypeId);");
        assert_eq!(
            field_sugar("sc_store32(self + off::mnUnitTypeId, static_cast<uint32_t>(ctx->r15));").0,
            "sc::field_set<uint32_t>(self, off::mnUnitTypeId, static_cast<uint32_t>(ctx->r15));"
        );
    }

    #[test]
    fn substitui_so_variavel() {
        assert_eq!(replace_ident("ctx->a = a + sc::a + 0x1au + a_b;", "a", "X"), "ctx->a = X + sc::a + 0x1au + a_b;");
    }
}
