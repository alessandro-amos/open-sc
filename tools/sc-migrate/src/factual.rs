//! Contexto factual do Passo 5.1 (`sc-analyze types`): layout de classes (`classes.json`),
//! anotações de vtable/FNV por instrução (`vcall_annotations.json`) e headers `.h` gerados.
//!
//! O formato exato desses arquivos é do Agente 5A; aqui a leitura é tolerante:
//! - `classes.json`: `[{...}]`, `{"classes": [{...}]}` ou `{"<Classe>": {...}}`; o nome vem de
//!   `name`/`qualified_name`/`demangled`/`class`; bases de `bases`/`parents`/`base`.
//! - `vcall_annotations.json`: formato `sc-analyze types v1` (`{"vcalls": {"<site>": {...}},
//!   "consts": {"<site>": {...}}}`, função em `func`), ou `[{...}]`, `{"annotations": [...]}`,
//!   `{"0x...": {...}}`; o endereço da instrução vem da chave ou de `insn_addr`/`addr`/`address`/`site`/`pc`,
//!   a função de `function`/`fn_addr`/`func`.
//!
//! Cada entrada relevante vai para o prompt como JSON compacto, sem reinterpretação.

use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Default)]
pub struct Classes {
    by_name: BTreeMap<String, Value>,
}

fn str_field<'a>(v: &'a Value, keys: &[&str]) -> Option<&'a str> {
    keys.iter().find_map(|k| v.get(*k).and_then(Value::as_str))
}

fn parse_u64(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let s = s.trim();
            if let Some(h) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
                u64::from_str_radix(h, 16).ok()
            } else {
                s.parse().ok()
            }
        }
        _ => None,
    }
}

fn u64_field(v: &Value, keys: &[&str]) -> Option<u64> {
    keys.iter().find_map(|k| v.get(*k).and_then(parse_u64))
}

impl Classes {
    pub fn load(path: &Path) -> Result<Self> {
        let txt = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
        let v: Value = serde_json::from_str(&txt).with_context(|| format!("JSON inválido em {}", path.display()))?;
        Ok(Self::from_value(v))
    }

    pub fn from_value(v: Value) -> Self {
        let mut by_name = BTreeMap::new();
        let mut push = |name: Option<String>, entry: Value| {
            if let Some(n) = name {
                by_name.entry(n).or_insert(entry);
            }
        };
        let list = match &v {
            Value::Array(a) => Some(a.clone()),
            Value::Object(o) => o.get("classes").and_then(Value::as_array).cloned(),
            _ => None,
        };
        match list {
            Some(items) => {
                for e in items {
                    let n = str_field(&e, &["qualified_name", "name", "demangled", "class"]).map(str::to_string);
                    push(n, e);
                }
            }
            None => {
                if let Value::Object(o) = v {
                    for (k, e) in o {
                        if e.is_object() {
                            push(Some(k), e);
                        }
                    }
                }
            }
        }
        Classes { by_name }
    }

    pub fn len(&self) -> usize {
        self.by_name.len()
    }

    pub fn is_empty(&self) -> bool {
        self.by_name.is_empty()
    }

    pub fn get(&self, name: &str) -> Option<&Value> {
        self.by_name.get(name)
    }

    /// A classe pedida + bases diretas encontradas (ordem: classe, bases).
    pub fn with_bases(&self, name: &str) -> Vec<(String, &Value)> {
        let mut out = Vec::new();
        let Some(c) = self.get(name) else { return out };
        out.push((name.to_string(), c));
        for key in ["bases", "parents", "base"] {
            let names: Vec<String> = match c.get(key) {
                Some(Value::Array(a)) => a
                    .iter()
                    .filter_map(|b| b.as_str().map(str::to_string).or_else(|| str_field(b, &["name", "qualified_name"]).map(str::to_string)))
                    .collect(),
                Some(Value::String(s)) => vec![s.clone()],
                Some(o @ Value::Object(_)) => str_field(o, &["name", "qualified_name"]).map(str::to_string).into_iter().collect(),
                _ => vec![],
            };
            for b in names {
                if let Some(bv) = self.get(&b) {
                    if !out.iter().any(|(n, _)| *n == b) {
                        out.push((b, bv));
                    }
                }
            }
        }
        out
    }
}

/// Projeção enxuta de uma classe para o prompt: tira listas de evidência (sites/contagens) e corta
/// listas longas, mantendo layout (sizeof, bases, campos, vtables).
pub fn compact_class(v: &Value) -> Value {
    fn walk(v: &Value) -> Value {
        match v {
            Value::Object(o) => {
                let mut m = serde_json::Map::new();
                for (k, x) in o {
                    if matches!(k.as_str(), "evidence" | "type_evidence" | "conflicts" | "site" | "first_site") {
                        continue;
                    }
                    let lim = match k.as_str() {
                        "methods" => 48,
                        "vcandidates" | "candidates" => 6,
                        _ => usize::MAX,
                    };
                    match x {
                        Value::Array(a) if a.len() > lim => {
                            let mut t: Vec<Value> = a.iter().take(lim).map(walk).collect();
                            t.push(Value::String(format!("... +{} omitidos", a.len() - lim)));
                            m.insert(k.clone(), Value::Array(t));
                        }
                        _ => {
                            m.insert(k.clone(), walk(x));
                        }
                    }
                }
                Value::Object(m)
            }
            Value::Array(a) => Value::Array(a.iter().map(walk).collect()),
            o => o.clone(),
        }
    }
    walk(v)
}

#[derive(Default)]
pub struct Annotations {
    entries: Vec<(Option<u64>, Option<u64>, Value)>,
}

impl Annotations {
    pub fn load(path: &Path) -> Result<Self> {
        let txt = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
        let v: Value = serde_json::from_str(&txt).with_context(|| format!("JSON inválido em {}", path.display()))?;
        Ok(Self::from_value(v))
    }

    pub fn from_value(v: Value) -> Self {
        let insn_keys = ["insn_addr", "addr", "address", "site", "pc"];
        let fn_keys = ["function", "fn_addr", "func", "function_addr"];
        let mut entries = Vec::new();
        // sc-analyze types v1: mapas por site, um por tipo de anotação.
        if let Value::Object(o) = &v {
            let mut found = false;
            for (key, kind) in [("vcalls", "vcall"), ("consts", "fnv_const")] {
                if let Some(Value::Object(m)) = o.get(key) {
                    found = true;
                    for (site, e) in m {
                        let mut e = e.clone();
                        if let Value::Object(eo) = &mut e {
                            eo.insert("kind".into(), Value::String(kind.into()));
                            eo.insert("site".into(), Value::String(site.clone()));
                        }
                        entries.push((parse_u64(&Value::String(site.clone())), u64_field(&e, &fn_keys), e));
                    }
                }
            }
            if found {
                return Annotations { entries };
            }
        }
        let list = match &v {
            Value::Array(a) => Some(a.clone()),
            Value::Object(o) => o.get("annotations").and_then(Value::as_array).cloned(),
            _ => None,
        };
        match list {
            Some(items) => {
                for e in items {
                    entries.push((u64_field(&e, &insn_keys), u64_field(&e, &fn_keys), e));
                }
            }
            None => {
                if let Value::Object(o) = v {
                    for (k, e) in o {
                        let insn = parse_u64(&Value::String(k)).or_else(|| u64_field(&e, &insn_keys));
                        entries.push((insn, u64_field(&e, &fn_keys), e));
                    }
                }
            }
        }
        Annotations { entries }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Anotações cujas instruções caem em `[addr, addr+size)` ou cuja função é `addr`.
    pub fn for_function(&self, addr: u64, size: u64) -> Vec<&Value> {
        let mut v: Vec<(u64, &Value)> = self
            .entries
            .iter()
            .filter(|(insn, f, _)| insn.is_some_and(|i| i >= addr && i < addr + size) || *f == Some(addr))
            .map(|(insn, _, e)| (insn.unwrap_or(0), e))
            .collect();
        v.sort_by_key(|(i, _)| *i);
        v.into_iter().map(|(_, e)| e).collect()
    }
}

/// Procura o header gerado para uma classe em `dir` (recursivo): `<Ultimo>.h`, `<A>__<B>.h`, `<A>_<B>.h`
/// ou `<A>/<B>.h`. Devolve o primeiro em ordem lexicográfica de caminho.
pub fn find_header(dir: &Path, class: &str) -> Option<PathBuf> {
    let base: String = class.split('<').next().unwrap_or(class).to_string();
    let last = base.rsplit("::").next().unwrap_or(&base).to_string();
    let candidates = [
        format!("{last}.h"),
        format!("{}.h", base.replace("::", "__")),
        format!("{}.h", base.replace("::", "_")),
        format!("{}.h", base.replace("::", "/")),
    ];
    let mut files = Vec::new();
    collect_files(dir, &mut files);
    files.sort();
    for f in &files {
        let rel = f.strip_prefix(dir).unwrap_or(f).to_string_lossy().to_string();
        let name = f.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        if candidates.iter().any(|c| *c == name || rel == *c) {
            return Some(f.clone());
        }
    }
    None
}

/// Como `find_header`, preferindo `<dir>/<module>/` (headers do 5.1 ficam em `<module>/<Classe>.h`).
pub fn find_header_in(dir: &Path, module: Option<&str>, class: &str) -> Option<PathBuf> {
    if let Some(m) = module {
        let md = dir.join(m);
        if md.is_dir() {
            if let Some(h) = find_header(&md, class) {
                return Some(h);
            }
        }
    }
    find_header(dir, class)
}

pub fn collect_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            collect_files(&p, out);
        } else {
            out.push(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classes_shapes() {
        let a = Classes::from_value(json!([{"name": "GB::A", "size": 16, "bases": ["GB::B"]}, {"name": "GB::B", "size": 8}]));
        assert_eq!(a.len(), 2);
        let wb = a.with_bases("GB::A");
        assert_eq!(wb.len(), 2);
        assert_eq!(wb[1].0, "GB::B");
        let b = Classes::from_value(json!({"classes": [{"qualified_name": "X"}]}));
        assert!(b.get("X").is_some());
        let c = Classes::from_value(json!({"Y": {"size": 4}}));
        assert!(c.get("Y").is_some());
    }

    #[test]
    fn sc_analyze_types_v1_shapes() {
        let c = Classes::from_value(json!({"format": "sc-analyze types v1", "classes": [
            {"name": "GB::cEcoGameEffect", "sizeof": {"value": "0x70", "evidence": [{"site": "0x1"}], "conflicts": []},
             "bases": [{"name": "GB::cEffect", "offset": "0x0", "evidence": ["x"]}],
             "fields": [{"offset": "0x60", "width": 8, "type": null, "site": "0x100920107", "type_evidence": [{"type": "u64"}]}]},
            {"name": "GB::cEffect", "fields": []}
        ]}));
        let wb = c.with_bases("GB::cEcoGameEffect");
        assert_eq!(wb.len(), 2);
        let k = compact_class(wb[0].1);
        assert!(k["sizeof"].get("evidence").is_none() && k["fields"][0].get("site").is_none());
        assert_eq!(k["fields"][0]["offset"], "0x60");
        let a = Annotations::from_value(json!({"format": "sc-analyze types v1",
            "vcalls": {"0x100920104": {"slot_idx": 3, "receiver_desc": "this->m_0x60", "func": "0x100920100"}},
            "consts": {"0x100920110": {"hash_hex": "0x811c9dc5", "fnv_name": "UnitSlot", "func": "0x100920100"},
                       "0x100990000": {"hash_hex": "0x1", "func": "0x100990000"}}}));
        let f = a.for_function(0x100920100, 0x20);
        assert_eq!(f.len(), 2);
        assert_eq!(f[0]["kind"], "vcall");
        assert_eq!(f[1]["fnv_name"], "UnitSlot");
    }

    #[test]
    fn annotations_filter() {
        let a = Annotations::from_value(json!([
            {"insn_addr": "0x100920104", "kind": "vcall", "slot": 3},
            {"insn_addr": 4304535808u64, "kind": "fnv"},
            {"function": "0x100920100", "note": "x"},
            {"insn_addr": "0x100990000"}
        ]));
        let f = a.for_function(0x100920100, 0x40);
        assert_eq!(f.len(), 3);
        let m = Annotations::from_value(json!({"0x100920104": {"kind": "vcall"}}));
        assert_eq!(m.for_function(0x100920100, 0x10).len(), 1);
    }
}
