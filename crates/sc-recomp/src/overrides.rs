//! `overrides.toml` do ponto de vista do `sc-recomp`: entradas `[[function]]`.
//!
//! ```toml
//! [[function]]
//! addr = 0x100391bd0
//! mode = "manual"        # C++ em src/manual/**.cpp; vira desvio do oráculo (D9)
//! reason = "D8: ObjC → SDL3"
//! name = "__ZN..."       # opcional; se presente precisa bater com functions.name
//! ```
//!
//! Chaves desconhecidas (inclusive tabelas de topo como `[[functon]]`) são erro: um erro de
//! digitação não pode fazer um override `manual` sumir em silêncio (Gate 1(e)).

use crate::model::Func;
use anyhow::{Context, Result, bail};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// Consumido pelo `sc-analyze`; aqui só é aceito.
    #[serde(default)]
    #[allow(dead_code)]
    jump_table: Vec<toml::Value>,
    #[serde(default)]
    function: Vec<FunctionOv>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FunctionOv {
    pub addr: u64,
    pub mode: String,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mode {
    /// Definição em `src/manual/**.cpp`; não é emitida em `src/recomp`.
    Manual,
    /// Corpo neutro vazio emitido em `src/recomp`.
    Stub,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub mode: Mode,
    pub reason: String,
}

/// Overrides validados, por endereço.
pub type Overrides = BTreeMap<u64, Override>;

pub fn parse_str(s: &str) -> Result<Vec<FunctionOv>> {
    let f: File = toml::from_str(s).context("interpretando overrides.toml")?;
    Ok(f.function)
}

pub fn load(path: &Path) -> Result<Vec<FunctionOv>> {
    if !path.exists() {
        return Ok(Vec::new());
    }
    let s = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    parse_str(&s).with_context(|| format!("em {}", path.display()))
}

/// Tamanho do desvio do `sc-oracle` (`movabs rax, imm64; jmp rax`, `kScOraclePatchSize`): uma
/// função `manual` precisa ter pelo menos isso, senão o desvio invade a função seguinte.
pub const ORACLE_PATCH_SIZE: u64 = 12;

/// Gate 1(e), parte de entrada: todo `[[function]]` existe em `functions`, sem endereço
/// duplicado, `mode` ∈ {manual, stub}, `reason` preenchido, `name` (se dado) igual ao da tabela e,
/// para `manual`, `size >= 12` (o desvio do oráculo cabe na função).
pub fn validate(list: &[FunctionOv], funcs: &BTreeMap<u64, Func>) -> Result<Overrides> {
    let mut out = Overrides::new();
    let mut errors = Vec::new();
    for ov in list {
        let a = ov.addr;
        let mode = match ov.mode.as_str() {
            "manual" => Mode::Manual,
            "stub" => Mode::Stub,
            m => {
                errors.push(format!("{a:#x}: mode {m:?} inválido (esperado \"manual\" ou \"stub\")"));
                continue;
            }
        };
        match funcs.get(&a) {
            None => errors.push(format!("{a:#x}: não existe em functions")),
            Some(f) => {
                if let Some(n) = &ov.name
                    && n != &f.name
                {
                    errors.push(format!("{a:#x}: name {n:?} difere de functions.name {:?}", f.name));
                }
                if mode == Mode::Manual && f.size < ORACLE_PATCH_SIZE {
                    errors.push(format!(
                        "{a:#x}: função `manual` com {} B (< {ORACLE_PATCH_SIZE}): o desvio do sc-oracle invadiria a seguinte",
                        f.size
                    ));
                }
            }
        }
        if ov.reason.trim().is_empty() {
            errors.push(format!("{a:#x}: reason vazio"));
        }
        if out.insert(a, Override { mode, reason: ov.reason.clone() }).is_some() {
            errors.push(format!("{a:#x}: endereço duplicado em overrides.toml"));
        }
    }
    if !errors.is_empty() {
        bail!("Gate 1(e) — overrides.toml inválido:\n  {}", errors.join("\n  "));
    }
    Ok(out)
}
