//! `metadata/renames.toml`: comandos determinísticos (rename / const_name / field_type /
//! local_rename) aplicados pelo `apply-renames` via clangd. Esquema documentado em
//! `metadata/renames.toml`.

use crate::schema::{is_cpp_ident, is_qualified_name, is_simple_type, norm_const_value, norm_offset};
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryStatus {
    /// Revisado (padrão de entradas escritas à mão): aplicado.
    #[default]
    Approved,
    /// Proposto pelo lote (batch-fetch): só aplicado com --include-proposed.
    Proposed,
    /// Propostas divergentes para o mesmo símbolo: nunca aplicado.
    Conflict,
    /// Rejeitado na revisão: nunca aplicado.
    Rejected,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Rename {
    pub scope: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub status: EntryStatus,
    pub file: Option<String>,
    pub source: Option<String>,
    pub evidence: Option<String>,
    pub votes: Option<u32>,
    pub alternatives: Option<Vec<String>>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConstName {
    pub scope: String,
    pub value: String,
    pub name: String,
    #[serde(rename = "type")]
    pub ty: Option<String>,
    #[serde(default)]
    pub status: EntryStatus,
    pub source: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct FieldType {
    pub class: String,
    pub offset: String,
    #[serde(rename = "type")]
    pub ty: String,
    #[serde(default)]
    pub status: EntryStatus,
    pub source: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct LocalRename {
    pub function: String,
    pub from: String,
    pub to: String,
    #[serde(default)]
    pub status: EntryStatus,
    pub file: Option<String>,
    pub source: Option<String>,
    pub evidence: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct RenamesFile {
    pub schema_version: u32,
    #[serde(default)]
    pub rename: Vec<Rename>,
    #[serde(default)]
    pub const_name: Vec<ConstName>,
    #[serde(default)]
    pub field_type: Vec<FieldType>,
    #[serde(default)]
    pub local_rename: Vec<LocalRename>,
}

pub const SCHEMA_VERSION: u32 = 1;

impl RenamesFile {
    pub fn load(path: &Path) -> Result<Self> {
        let t = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
        let f: RenamesFile = toml::from_str(&t).with_context(|| format!("TOML inválido em {}", path.display()))?;
        f.validate().with_context(|| format!("validando {}", path.display()))?;
        Ok(f)
    }

    /// Regras: nomes válidos, offsets/valores canônicos, e nenhum par (escopo, from) aprovado com
    /// destinos diferentes nem dois símbolos aprovados com o mesmo destino no mesmo escopo.
    pub fn validate(&self) -> Result<()> {
        if self.schema_version != SCHEMA_VERSION {
            bail!("schema_version {} (esperado {SCHEMA_VERSION})", self.schema_version);
        }
        let mut seen_from: BTreeMap<(String, String), String> = BTreeMap::new();
        let mut seen_to: BTreeMap<(String, String), String> = BTreeMap::new();
        for r in &self.rename {
            if !is_qualified_name(&r.scope) || !is_qualified_name(&r.from) || r.from.contains("::") || !is_cpp_ident(&r.to) {
                bail!("rename inválido: {}::{} → {}", r.scope, r.from, r.to);
            }
            if r.status != EntryStatus::Approved && r.status != EntryStatus::Proposed {
                continue;
            }
            if let Some(prev) = seen_from.insert((r.scope.clone(), r.from.clone()), r.to.clone()) {
                if prev != r.to {
                    bail!("rename conflitante: {}::{} → `{prev}` e `{}`", r.scope, r.from, r.to);
                }
            }
            if let Some(prev) = seen_to.insert((r.scope.clone(), r.to.clone()), r.from.clone()) {
                if prev != r.from {
                    bail!("dois membros de {} renomeados para `{}` ({prev}, {})", r.scope, r.to, r.from);
                }
            }
        }
        for c in &self.const_name {
            if !is_qualified_name(&c.scope) || !is_cpp_ident(&c.name) {
                bail!("const_name inválido: {}::{}", c.scope, c.name);
            }
            norm_const_value(&c.value)?;
            if let Some(t) = &c.ty {
                if !is_simple_type(t) {
                    bail!("const_name {}: tipo inválido `{t}`", c.name);
                }
            }
        }
        for f in &self.field_type {
            if !is_qualified_name(&f.class) || !is_simple_type(&f.ty) {
                bail!("field_type inválido: {} {} {}", f.class, f.offset, f.ty);
            }
            norm_offset(&f.offset)?;
        }
        for l in &self.local_rename {
            if !is_cpp_ident(&l.to) || !is_cpp_ident(&l.from) || l.function.is_empty() {
                bail!("local_rename inválido: {} {} → {}", l.function, l.from, l.to);
            }
        }
        Ok(())
    }
}

/// String básica TOML com escapes.
pub fn toml_str(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => o.push_str("\\\""),
            '\\' => o.push_str("\\\\"),
            '\n' => o.push_str("\\n"),
            '\r' => o.push_str("\\r"),
            '\t' => o.push_str("\\t"),
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                let _ = write!(o, "\\u{:04X}", c as u32);
            }
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn kv(out: &mut String, k: &str, v: &Option<String>) {
    if let Some(v) = v {
        let _ = writeln!(out, "{k} = {}", toml_str(v));
    }
}

fn status_str(s: EntryStatus) -> &'static str {
    match s {
        EntryStatus::Approved => "approved",
        EntryStatus::Proposed => "proposed",
        EntryStatus::Conflict => "conflict",
        EntryStatus::Rejected => "rejected",
    }
}

/// Acrescenta entradas novas ao final do arquivo (preserva comentários e entradas existentes;
/// pula chaves já presentes). Cria o arquivo com cabeçalho mínimo se não existir.
/// Devolve quantas entradas foram acrescentadas.
pub fn append_entries(path: &Path, new: &RenamesFile, header_comment: &str) -> Result<usize> {
    let existing = if path.exists() { RenamesFile::load(path)? } else { RenamesFile { schema_version: SCHEMA_VERSION, ..Default::default() } };
    let k_r: BTreeSet<_> = existing.rename.iter().map(|r| (r.scope.clone(), r.from.clone())).collect();
    let k_c: BTreeSet<_> = existing.const_name.iter().map(|c| (c.scope.clone(), c.name.clone())).collect();
    let k_f: BTreeSet<_> = existing.field_type.iter().map(|f| (f.class.clone(), norm_offset(&f.offset).unwrap_or_default())).collect();
    let k_l: BTreeSet<_> = existing.local_rename.iter().map(|l| (l.function.clone(), l.from.clone())).collect();

    let mut out = String::new();
    let mut n = 0;
    for r in &new.rename {
        if k_r.contains(&(r.scope.clone(), r.from.clone())) {
            continue;
        }
        n += 1;
        let _ = writeln!(out, "\n[[rename]]\nscope = {}\nfrom = {}\nto = {}\nstatus = \"{}\"", toml_str(&r.scope), toml_str(&r.from), toml_str(&r.to), status_str(r.status));
        kv(&mut out, "file", &r.file);
        kv(&mut out, "source", &r.source);
        kv(&mut out, "evidence", &r.evidence);
        if let Some(v) = r.votes {
            let _ = writeln!(out, "votes = {v}");
        }
        if let Some(a) = &r.alternatives {
            let _ = writeln!(out, "alternatives = [{}]", a.iter().map(|x| toml_str(x)).collect::<Vec<_>>().join(", "));
        }
    }
    for c in &new.const_name {
        if k_c.contains(&(c.scope.clone(), c.name.clone())) {
            continue;
        }
        n += 1;
        let _ = writeln!(out, "\n[[const_name]]\nscope = {}\nvalue = {}\nname = {}\nstatus = \"{}\"", toml_str(&c.scope), toml_str(&c.value), toml_str(&c.name), status_str(c.status));
        kv(&mut out, "type", &c.ty);
        kv(&mut out, "source", &c.source);
        kv(&mut out, "evidence", &c.evidence);
    }
    for f in &new.field_type {
        if k_f.contains(&(f.class.clone(), norm_offset(&f.offset).unwrap_or_default())) {
            continue;
        }
        n += 1;
        let _ = writeln!(out, "\n[[field_type]]\nclass = {}\noffset = {}\ntype = {}\nstatus = \"{}\"", toml_str(&f.class), toml_str(&f.offset), toml_str(&f.ty), status_str(f.status));
        kv(&mut out, "source", &f.source);
        kv(&mut out, "evidence", &f.evidence);
    }
    for l in &new.local_rename {
        if k_l.contains(&(l.function.clone(), l.from.clone())) {
            continue;
        }
        n += 1;
        let _ = writeln!(out, "\n[[local_rename]]\nfunction = {}\nfrom = {}\nto = {}\nstatus = \"{}\"", toml_str(&l.function), toml_str(&l.from), toml_str(&l.to), status_str(l.status));
        kv(&mut out, "file", &l.file);
        kv(&mut out, "source", &l.source);
        kv(&mut out, "evidence", &l.evidence);
    }
    if n == 0 {
        return Ok(0);
    }
    let mut txt = if path.exists() { std::fs::read_to_string(path)? } else { format!("schema_version = {SCHEMA_VERSION}\n") };
    if !txt.ends_with('\n') {
        txt.push('\n');
    }
    let _ = write!(txt, "\n# --- {header_comment} ---{out}");
    // Garante que o resultado ainda parseia e valida antes de gravar.
    let parsed: RenamesFile = toml::from_str(&txt).context("TOML resultante inválido")?;
    parsed.validate()?;
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(path, txt)?;
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schema_example_parses() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../metadata/renames.toml");
        let f = RenamesFile::load(&p).unwrap();
        assert_eq!(f.schema_version, 1);
    }

    #[test]
    fn conflicts_rejected() {
        let t = r#"
schema_version = 1
[[rename]]
scope = "GB::A"
from = "field_60"
to = "mpX"
[[rename]]
scope = "GB::A"
from = "field_60"
to = "mpY"
"#;
        let f: RenamesFile = toml::from_str(t).unwrap();
        assert!(f.validate().is_err());
        let t2 = t.replace("to = \"mpY\"", "to = \"mpY\"\nstatus = \"conflict\"");
        let f: RenamesFile = toml::from_str(&t2).unwrap();
        assert!(f.validate().is_ok());
    }

    #[test]
    fn append_preserves_and_dedupes() {
        let d = std::env::temp_dir().join(format!("scm-ren-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("r.toml");
        std::fs::write(&p, "# comentário preservado\nschema_version = 1\n").unwrap();
        let mut new = RenamesFile { schema_version: 1, ..Default::default() };
        new.rename.push(Rename {
            scope: "GB::A".into(),
            from: "field_60".into(),
            to: "mpX".into(),
            status: EntryStatus::Proposed,
            file: None,
            source: Some("batch:msgbatch_1".into()),
            evidence: Some("aspas \" e \\ barra".into()),
            votes: Some(2),
            alternatives: None,
        });
        assert_eq!(append_entries(&p, &new, "lote 1").unwrap(), 1);
        assert_eq!(append_entries(&p, &new, "lote 1 de novo").unwrap(), 0);
        let txt = std::fs::read_to_string(&p).unwrap();
        assert!(txt.starts_with("# comentário preservado"));
        let f = RenamesFile::load(&p).unwrap();
        assert_eq!(f.rename[0].evidence.as_deref(), Some("aspas \" e \\ barra"));
        assert_eq!(f.rename[0].status, EntryStatus::Proposed);
    }
}
