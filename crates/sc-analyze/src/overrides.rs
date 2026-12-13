//! Leitura de `overrides.toml`.

use anyhow::{Context, Result};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Default, Deserialize)]
#[allow(dead_code)] // `function` é consumido pelo sc-recomp (Fase 1)
pub struct Overrides {
    #[serde(default)]
    pub jump_table: Vec<JumpTableOv>,
    #[serde(default)]
    pub function: Vec<FunctionOv>,
}

#[derive(Debug, Deserialize)]
pub struct JumpTableOv {
    pub site: u64,
    pub entries: u32,
}

#[derive(Debug, Deserialize)]
#[allow(dead_code)]
pub struct FunctionOv {
    /// Endereço original da função.
    pub addr: u64,
    /// `manual` (C++ em src/manual) ou `stub` (corpo neutro).
    pub mode: String,
    #[serde(default)]
    pub reason: String,
}

impl Overrides {
    pub fn load(p: &Path) -> Result<Self> {
        if !p.exists() {
            return Ok(Self::default());
        }
        let s = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
        toml::from_str(&s).with_context(|| format!("interpretando {}", p.display()))
    }

    pub fn jump_tables(&self) -> BTreeMap<u64, u32> {
        self.jump_table.iter().map(|j| (j.site, j.entries)).collect()
    }
}
