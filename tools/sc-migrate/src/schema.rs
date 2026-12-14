//! Esquemas das respostas (enviados em `output_config.format` quando o modelo aceita structured
//! outputs) e validação estrita no lado do cliente — vale também quando structured outputs está
//! desligado, e protege contra `stop_reason: max_tokens`/`refusal`.

use anyhow::{anyhow, bail, Result};
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// C++ limpo compatível com o layout factual + wrapper ScFn para src/manual/.
    MigrateCpp,
    /// Só comandos determinísticos (renames/const_names/field_types/local_renames).
    HaikuCommands,
}

impl Mode {
    pub fn tag(self) -> &'static str {
        match self {
            Mode::MigrateCpp => "cpp",
            Mode::HaikuCommands => "hc",
        }
    }
    pub fn from_tag(t: &str) -> Option<Mode> {
        match t {
            "cpp" => Some(Mode::MigrateCpp),
            "hc" => Some(Mode::HaikuCommands),
            _ => None,
        }
    }
    /// Modelo padrão quando `prepare` não recebe `--model`.
    pub fn default_model(self) -> &'static str {
        match self {
            Mode::MigrateCpp => "claude-sonnet-5-5",
            Mode::HaikuCommands => "claude-haiku-5-5",
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::MigrateCpp => "migrate-cpp",
            Mode::HaikuCommands => "haiku-commands",
        }
    }
}

/// `custom_id` = `<tag>-<addr hex>` (≤64 chars, `[A-Za-z0-9_-]`, exigência da Batches API).
pub fn custom_id(mode: Mode, addr: u64) -> String {
    format!("{}-{addr:x}", mode.tag())
}

pub fn parse_custom_id(id: &str) -> Option<(Mode, u64)> {
    let (t, a) = id.split_once('-')?;
    Some((Mode::from_tag(t)?, u64::from_str_radix(a, 16).ok()?))
}

pub fn custom_id_ok(id: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z0-9_-]{1,64}$").unwrap()).is_match(id)
}

fn obj(props: Value, required: &[&str]) -> Value {
    json!({"type": "object", "additionalProperties": false, "required": required, "properties": props})
}
fn s() -> Value {
    json!({"type": "string"})
}
fn arr(items: Value) -> Value {
    json!({"type": "array", "items": items})
}

pub fn json_schema(mode: Mode) -> Value {
    match mode {
        Mode::HaikuCommands => obj(
            json!({
                "addr": s(),
                "renames": arr(obj(json!({"from": s(), "to": s(), "scope": s(), "evidence": s()}), &["from", "to", "scope", "evidence"])),
                "const_names": arr(obj(json!({"value": s(), "name": s(), "scope": s(), "evidence": s()}), &["value", "name", "scope", "evidence"])),
                "field_types": arr(obj(json!({"class": s(), "offset": s(), "type": s(), "evidence": s()}), &["class", "offset", "type", "evidence"])),
                "local_renames": arr(obj(json!({"function": s(), "from": s(), "to": s(), "evidence": s()}), &["function", "from", "to", "evidence"])),
                "notes": s()
            }),
            &["addr", "renames", "const_names", "field_types", "local_renames", "notes"],
        ),
        Mode::MigrateCpp => obj(
            json!({
                "addr": s(),
                "cpp_code": s(),
                "field_names": arr(obj(json!({"class": s(), "offset": s(), "name": s(), "type": s()}), &["class", "offset", "name", "type"])),
                "const_names": arr(obj(json!({"value": s(), "name": s()}), &["value", "name"])),
                "notes": s()
            }),
            &["addr", "cpp_code", "field_names", "const_names", "notes"],
        ),
    }
}

// ---------- tipos validados ----------

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct RenameCmd {
    pub from: String,
    pub to: String,
    pub scope: String,
    #[serde(default)]
    pub evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConstCmd {
    pub value: String,
    pub name: String,
    #[serde(default)]
    pub scope: String,
    #[serde(default)]
    pub evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FieldTypeCmd {
    pub class: String,
    pub offset: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default)]
    pub evidence: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct LocalRenameCmd {
    pub function: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub evidence: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Commands {
    pub addr: String,
    pub renames: Vec<RenameCmd>,
    pub const_names: Vec<ConstCmd>,
    pub field_types: Vec<FieldTypeCmd>,
    pub local_renames: Vec<LocalRenameCmd>,
    pub notes: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct FieldName {
    pub class: String,
    pub offset: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct ConstName {
    pub value: String,
    pub name: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Migrated {
    pub addr: String,
    pub cpp_code: String,
    pub field_names: Vec<FieldName>,
    pub const_names: Vec<ConstName>,
    pub notes: String,
}

#[derive(Clone, Debug)]
pub enum Parsed {
    Commands(Commands),
    Migrated(Migrated),
}

// ---------- regras ----------

const CPP_KEYWORDS: &[&str] = &[
    "alignas", "alignof", "and", "asm", "auto", "bool", "break", "case", "catch", "char", "class", "const", "consteval",
    "constexpr", "constinit", "const_cast", "continue", "co_await", "co_return", "co_yield", "decltype", "default",
    "delete", "do", "double", "dynamic_cast", "else", "enum", "explicit", "export", "extern", "false", "float", "for",
    "friend", "goto", "if", "inline", "int", "long", "mutable", "namespace", "new", "noexcept", "not", "nullptr",
    "operator", "or", "private", "protected", "public", "register", "reinterpret_cast", "requires", "return", "short",
    "signed", "sizeof", "static", "static_assert", "static_cast", "struct", "switch", "template", "this",
    "thread_local", "throw", "true", "try", "typedef", "typeid", "typename", "union", "unsigned", "using", "virtual",
    "void", "volatile", "wchar_t", "while", "xor",
];

/// Identificador C++ utilizável como nome novo: não-palavra-chave, não reservado (`_X`, `__`).
pub fn is_cpp_ident(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    let re = R.get_or_init(|| Regex::new(r"^[A-Za-z_][A-Za-z0-9_]{0,127}$").unwrap());
    re.is_match(s)
        && !CPP_KEYWORDS.contains(&s)
        && !s.contains("__")
        && !(s.starts_with('_') && s.chars().nth(1).is_some_and(|c| c.is_ascii_uppercase()))
}

/// `GB::cEcoGameEffect`, `EA::COM::RefCountTemplate<int>`, `(anonymous namespace)` ou templates
/// aninhados (`EA::AutoRefCount<SP::MessageBasicRC<1>>`, `AkListBare<A, B<A>>::Iterator`): componentes
/// separados por `::` no nível 0, cada um `(anonymous namespace)` ou identificador com argumentos de
/// template opcionais balanceados.
pub fn is_qualified_name(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.len() > 512 {
        return false;
    }
    let b = t.as_bytes();
    let mut i = 0;
    loop {
        if t[i..].starts_with("(anonymous namespace)") {
            i += "(anonymous namespace)".len();
        } else {
            let st = i;
            if i >= b.len() || !(b[i].is_ascii_alphabetic() || b[i] == b'_') {
                return false;
            }
            while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                i += 1;
            }
            if i == st {
                return false;
            }
            if i < b.len() && b[i] == b'<' {
                let mut depth = 0usize;
                while i < b.len() {
                    match b[i] {
                        b'<' => depth += 1,
                        b'>' => {
                            depth -= 1;
                            if depth == 0 {
                                i += 1;
                                break;
                            }
                        }
                        c if c.is_ascii_alphanumeric() || matches!(c, b'_' | b':' | b',' | b' ' | b'\t' | b'(' | b')' | b'*' | b'&' | b'-') => {}
                        _ => return false,
                    }
                    i += 1;
                }
                if depth != 0 {
                    return false;
                }
            }
        }
        if i == b.len() {
            return true;
        }
        if !t[i..].starts_with("::") {
            return false;
        }
        i += 2;
    }
}

/// Nome de função qualificado ou assinatura demangled (`GB::cEcoGameEffect::SetTransforms(...)`).
pub fn is_function_ref(s: &str) -> bool {
    let t = s.trim();
    if t.starts_with("sc_fn_") || is_qualified_name(t) {
        return true;
    }
    if let Some((head, _)) = t.split_once('(') {
        let h = head.trim();
        return !h.is_empty() && (is_qualified_name(h) || h.contains("::"));
    }
    false
}

/// Offset canônico `0x<hex minúsculo>`.
pub fn norm_offset(s: &str) -> Result<String> {
    let t = s.trim();
    let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else {
        t.parse::<u64>()
    }
    .map_err(|_| anyhow!("offset inválido `{s}`"))?;
    Ok(format!("0x{v:x}"))
}

/// Valor inteiro de constante (hex `0x..`, decimal, opcionalmente negativo) → texto canônico.
pub fn norm_const_value(s: &str) -> Result<String> {
    let t = s.trim().trim_end_matches(['u', 'U', 'l', 'L']);
    let (neg, body) = match t.strip_prefix('-') {
        Some(b) => (true, b),
        None => (false, t),
    };
    let v = if let Some(h) = body.strip_prefix("0x").or_else(|| body.strip_prefix("0X")) {
        u64::from_str_radix(h, 16)
    } else {
        body.parse::<u64>()
    }
    .map_err(|_| anyhow!("valor de constante inválido `{s}`"))?;
    Ok(if neg { format!("-0x{v:x}") } else { format!("0x{v:x}") })
}

/// Tipo C++ simples: nome qualificado (ou primitivos compostos `unsigned int`, `long long`) com `*`/`&`/`const`.
pub fn is_simple_type(s: &str) -> bool {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"^(const\s+)?((unsigned|signed|long|short)\s+)*[A-Za-z_][A-Za-z0-9_]*(::[A-Za-z_][A-Za-z0-9_]*)*(\s*<[A-Za-z0-9_:,\s\(\)\*]*>)?(\s*const)?(\s*\*(\s*const)?)*\s*&?$").unwrap()
    })
    .is_match(s.trim())
}

fn check_addr(got: &str, expected: u64) -> Result<()> {
    let t = got.trim();
    let h = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")).unwrap_or(t);
    let v = u64::from_str_radix(h, 16).map_err(|_| anyhow!("addr inválido `{got}`"))?;
    if v != expected {
        bail!("addr da resposta 0x{v:x} ≠ 0x{expected:x} pedido");
    }
    Ok(())
}

/// Texto JSON do modelo (com ou sem cerca ```json) → valor.
pub fn parse_json_text(text: &str) -> Result<Value> {
    let t = text.trim();
    let t = if let Some(rest) = t.strip_prefix("```") {
        let rest = rest.trim_start_matches(|c: char| c.is_ascii_alphanumeric());
        rest.trim().strip_suffix("```").unwrap_or(rest).trim()
    } else {
        t
    };
    serde_json::from_str(t).map_err(|e| anyhow!("resposta não é JSON válido: {e}"))
}

/// Valida a resposta de um modo contra o esquema e as regras de nomes.
pub fn validate(mode: Mode, expected_addr: u64, v: &Value) -> Result<Parsed> {
    // Chaves extras são erro (o esquema usa additionalProperties: false).
    let schema = json_schema(mode);
    let allowed: Vec<&str> = schema["required"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    let o = v.as_object().ok_or_else(|| anyhow!("resposta não é objeto JSON"))?;
    for k in o.keys() {
        if !allowed.contains(&k.as_str()) {
            bail!("chave inesperada `{k}`");
        }
    }
    for k in &allowed {
        if !o.contains_key(*k) {
            bail!("chave obrigatória ausente `{k}`");
        }
    }
    match mode {
        Mode::HaikuCommands => {
            let c: Commands = serde_json::from_value(v.clone()).map_err(|e| anyhow!("esquema haiku-commands: {e}"))?;
            check_addr(&c.addr, expected_addr)?;
            for r in &c.renames {
                if !is_qualified_name(&r.scope) {
                    bail!("rename: scope inválido `{}`", r.scope);
                }
                if !is_qualified_name(&r.from) || r.from.contains("::") {
                    bail!("rename: from inválido `{}`", r.from);
                }
                if !is_cpp_ident(&r.to) {
                    bail!("rename: to inválido `{}`", r.to);
                }
            }
            for k in &c.const_names {
                norm_const_value(&k.value)?;
                if !is_cpp_ident(&k.name) {
                    bail!("const_names: nome inválido `{}`", k.name);
                }
                if !k.scope.is_empty() && !is_qualified_name(&k.scope) {
                    bail!("const_names: scope inválido `{}`", k.scope);
                }
            }
            for f in &c.field_types {
                if !is_qualified_name(&f.class) {
                    bail!("field_types: class inválida `{}`", f.class);
                }
                norm_offset(&f.offset)?;
                if !is_simple_type(&f.ty) {
                    bail!("field_types: tipo não-simples `{}`", f.ty);
                }
            }
            for l in &c.local_renames {
                if !is_function_ref(&l.function) {
                    bail!("local_renames: function inválida `{}`", l.function);
                }
                if !is_cpp_ident(&l.to) || !is_qualified_name(&l.from) {
                    bail!("local_renames: from/to inválido `{}` → `{}`", l.from, l.to);
                }
            }
            Ok(Parsed::Commands(c))
        }
        Mode::MigrateCpp => {
            let m: Migrated = serde_json::from_value(v.clone()).map_err(|e| anyhow!("esquema migrate-cpp: {e}"))?;
            check_addr(&m.addr, expected_addr)?;
            let wrapper = format!("sc_fn_{expected_addr:x}(CpuCtx");
            if !m.cpp_code.contains(&wrapper) {
                bail!("cpp_code não define o wrapper `extern \"C\" void sc_fn_{expected_addr:x}(CpuCtx *ctx)`");
            }
            for f in &m.field_names {
                if !is_qualified_name(&f.class) || !is_cpp_ident(&f.name) {
                    bail!("field_names: classe/nome inválido `{}`/`{}`", f.class, f.name);
                }
                norm_offset(&f.offset)?;
            }
            for k in &m.const_names {
                norm_const_value(&k.value)?;
                if !is_cpp_ident(&k.name) {
                    bail!("const_names: nome inválido `{}`", k.name);
                }
            }
            Ok(Parsed::Migrated(m))
        }
    }
}

/// Salvamento item a item (agregação em massa): a resposta `haiku-commands` passa no esquema
/// estrutural, mas comandos individuais inválidos são descartados em vez de rejeitar tudo.
/// Devolve (comandos válidos, nº descartado).
pub fn salvage_commands(expected_addr: u64, v: &Value) -> Result<(Commands, usize)> {
    let mut c: Commands = serde_json::from_value(v.clone()).map_err(|e| anyhow!("esquema haiku-commands: {e}"))?;
    check_addr(&c.addr, expected_addr)?;
    let before = c.renames.len() + c.const_names.len() + c.field_types.len() + c.local_renames.len();
    c.renames.retain(|r| is_qualified_name(&r.scope) && is_qualified_name(&r.from) && !r.from.contains("::") && is_cpp_ident(&r.to));
    c.const_names.retain(|k| norm_const_value(&k.value).is_ok() && is_cpp_ident(&k.name) && (k.scope.is_empty() || is_qualified_name(&k.scope)));
    c.field_types.retain(|f| is_qualified_name(&f.class) && norm_offset(&f.offset).is_ok() && is_simple_type(&f.ty));
    c.local_renames.retain(|l| is_function_ref(&l.function) && is_cpp_ident(&l.to) && is_qualified_name(&l.from));
    let after = c.renames.len() + c.const_names.len() + c.field_types.len() + c.local_renames.len();
    Ok((c, before - after))
}

/// Salvamento item a item para `migrate-cpp`: exige o wrapper `sc_fn_<addr>(CpuCtx` no código,
/// mas descarta `field_names`/`const_names` inválidos em vez de rejeitar a resposta inteira.
pub fn salvage_migrated(expected_addr: u64, v: &Value) -> Result<(Migrated, usize)> {
    let mut m: Migrated = serde_json::from_value(v.clone()).map_err(|e| anyhow!("esquema migrate-cpp: {e}"))?;
    check_addr(&m.addr, expected_addr)?;
    if !m.cpp_code.contains(&format!("sc_fn_{expected_addr:x}(CpuCtx")) {
        bail!("cpp_code não define o wrapper sc_fn_{expected_addr:x}");
    }
    let before = m.field_names.len() + m.const_names.len();
    m.field_names.retain(|f| is_qualified_name(&f.class) && is_cpp_ident(&f.name) && norm_offset(&f.offset).is_ok());
    m.const_names.retain(|k| norm_const_value(&k.value).is_ok() && is_cpp_ident(&k.name));
    Ok((m.clone(), before - m.field_names.len() - m.const_names.len()))
}

/// Texto (blocos `text`) de um objeto Message da API, checando `stop_reason`.
pub fn message_text(msg: &Value) -> Result<String> {
    match msg.get("stop_reason").and_then(Value::as_str) {
        Some("end_turn") | Some("stop_sequence") | None => {}
        Some("max_tokens") => bail!("resposta truncada (stop_reason=max_tokens): aumente --max-tokens"),
        Some("refusal") => bail!("modelo recusou (stop_reason=refusal): {}", msg.get("stop_details").cloned().unwrap_or(Value::Null)),
        Some(o) => bail!("stop_reason inesperado `{o}`"),
    }
    let blocks = msg.get("content").and_then(Value::as_array).ok_or_else(|| anyhow!("Message sem `content`"))?;
    let text: String = blocks
        .iter()
        .filter(|b| b.get("type").and_then(Value::as_str) == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .collect();
    if text.trim().is_empty() {
        bail!("Message sem bloco de texto");
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nomes_qualificados_com_templates_aninhados() {
        for ok in [
            "GB::cEcoGameEffect",
            "EA::COM::RefCountTemplate<int>",
            "(anonymous namespace)",
            "(anonymous namespace)::cLRUCache",
            "EA::AutoRefCount<SP::MessageBasicRC<1>>",
            "AkListBare<CAkMusicSwitchTransition, AkListBareNextItem<CAkMusicSwitchTransition>>::Iterator",
            "EA::StdC::intrusive_list_iterator<EA::StdC::OSGlobalNode, EA::StdC::OSGlobalNode*, EA::StdC::OSGlobalNode&>",
            "SP::AtomicPtr<SP::cSafeLinkNode<(anonymous namespace)::cResourceCache::cCacheCommand>>",
        ] {
            assert!(is_qualified_name(ok), "{ok}");
        }
        for bad in ["", "GB::", "::GB", "GB::c Foo", "A<B", "A<B>>", "A;B", "1abc", "A<B>C"] {
            assert!(!is_qualified_name(bad), "{bad}");
        }
    }

    fn hc_ok() -> Value {
        json!({
            "addr": "0x1009200c0",
            "renames": [{"from": "field_60", "to": "mpEcoGame", "scope": "GB::cEcoGameEffect", "evidence": "store de rsi"}],
            "const_names": [{"value": "0x7", "name": "kParamUnitSlot", "scope": "GB::cEcoGameEffect", "evidence": "cmp"}],
            "field_types": [{"class": "GB::cEcoGameEffect", "offset": "0x60", "type": "GB::cEcoGame*", "evidence": "vcall"}],
            "local_renames": [],
            "notes": ""
        })
    }

    #[test]
    fn validates_commands() {
        let p = validate(Mode::HaikuCommands, 0x1009200c0, &hc_ok()).unwrap();
        let Parsed::Commands(c) = p else { panic!() };
        assert_eq!(c.renames[0].to, "mpEcoGame");
    }

    #[test]
    fn rejects_bad_commands() {
        let mut v = hc_ok();
        v["renames"][0]["to"] = json!("class");
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
        let mut v = hc_ok();
        v["addr"] = json!("0x1");
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
        let mut v = hc_ok();
        v["extra"] = json!(1);
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
        let mut v = hc_ok();
        v["field_types"][0]["type"] = json!("int; system(\"x\")");
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
        let mut v = hc_ok();
        v.as_object_mut().unwrap().remove("notes");
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
    }

    #[test]
    fn validates_migrated() {
        let v = json!({"addr": "1009200c0", "cpp_code": "extern \"C\" void sc_fn_1009200c0(CpuCtx *ctx) {}", "field_names": [], "const_names": [], "notes": "x"});
        assert!(validate(Mode::MigrateCpp, 0x1009200c0, &v).is_ok());
        let v = json!({"addr": "1009200c0", "cpp_code": "int f();", "field_names": [], "const_names": [], "notes": "x"});
        assert!(validate(Mode::MigrateCpp, 0x1009200c0, &v).is_err());
    }

    #[test]
    fn idents_and_values() {
        assert!(is_cpp_ident("mpEcoGame"));
        assert!(!is_cpp_ident("_Reserved"));
        assert!(!is_cpp_ident("a__b"));
        assert!(!is_cpp_ident("1abc"));
        assert_eq!(norm_offset("96").unwrap(), "0x60");
        assert_eq!(norm_const_value("7u").unwrap(), "0x7");
        assert_eq!(norm_const_value("-0x10").unwrap(), "-0x10");
        assert!(is_simple_type("GB::cEcoGame*"));
        assert!(is_simple_type("const uint8_t *"));
        assert!(is_simple_type("eastl::vector<int>"));
        assert!(!is_simple_type("int(*)(void)"));
    }

    #[test]
    fn fenced_json_and_custom_ids() {
        assert!(parse_json_text("```json\n{\"a\":1}\n```").is_ok());
        let id = custom_id(Mode::HaikuCommands, 0x1009200c0);
        assert_eq!(id, "hc-1009200c0");
        assert!(custom_id_ok(&id));
        assert_eq!(parse_custom_id(&id), Some((Mode::HaikuCommands, 0x1009200c0)));
        assert!(!custom_id_ok("a b"));
    }

    #[test]
    fn message_text_stop_reasons() {
        let ok = json!({"stop_reason": "end_turn", "content": [{"type": "thinking", "thinking": ""}, {"type": "text", "text": "{}"}]});
        assert_eq!(message_text(&ok).unwrap(), "{}");
        let trunc = json!({"stop_reason": "max_tokens", "content": [{"type": "text", "text": "{"}]});
        assert!(message_text(&trunc).is_err());
    }

    #[test]
    fn salvage_drops_only_bad_items() {
        let mut v = hc_ok();
        v["field_types"][0]["type"] = json!("uint8_t[0x38]");
        assert!(validate(Mode::HaikuCommands, 0x1009200c0, &v).is_err());
        let (c, dropped) = salvage_commands(0x1009200c0, &v).unwrap();
        assert_eq!(dropped, 1);
        assert_eq!(c.renames.len(), 1);
        assert!(c.field_types.is_empty());
    }

    #[test]
    fn salvage_migrated_keeps_code() {
        let v = json!({"addr": "1009200c0", "cpp_code": "extern \"C\" void sc_fn_1009200c0(CpuCtx *ctx) {}", "field_names": [], "const_names": [{"value": "sc_img(ctx, 0xe9cc53ull)", "name": "kX"}], "notes": ""});
        assert!(validate(Mode::MigrateCpp, 0x1009200c0, &v).is_err());
        let (m, dropped) = salvage_migrated(0x1009200c0, &v).unwrap();
        assert_eq!(dropped, 1);
        assert!(m.const_names.is_empty());
        let bad = json!({"addr": "1009200c0", "cpp_code": "int f();", "field_names": [], "const_names": [], "notes": ""});
        assert!(salvage_migrated(0x1009200c0, &bad).is_err());
    }
}
