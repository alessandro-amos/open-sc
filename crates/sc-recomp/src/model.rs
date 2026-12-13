//! Modelo em memória da entrada do gerador (o que `symbols.sqlite` fornece).
//!
//! Tudo em `BTreeMap` com chave de endereço: a ordem de iteração é a ordem por endereço,
//! independente da ordem das linhas no SQLite.

use std::collections::BTreeMap;

#[derive(Debug, Clone)]
pub struct Meta {
    /// vmaddr de `__TEXT` (0x100000000); `image_offset = addr - image_base`.
    pub image_base: u64,
    /// Endereço da seção `__text`; índice da tabela direta = `(addr - text_vmaddr) >> 4`.
    pub text_vmaddr: u64,
    pub text_size: u64,
    /// Contagens declaradas em `meta` (conferidas contra as tabelas).
    pub functions: Option<u64>,
    pub unaligned_functions: Option<u64>,
    pub jump_tables: Option<u64>,
    pub imports: Option<u64>,
    pub binary_sha256: String,
}

#[derive(Debug, Clone)]
pub struct Func {
    pub addr: u64,
    pub size: u64,
    pub name: String,
    /// Caminho do `.cpp` original (STABS `SO`); vazio para funções sem `SO`.
    pub source_path: String,
    pub module: String,
    /// Coluna `is_aligned16` (conferida contra `addr & 0xF`).
    pub aligned16: bool,
}

#[derive(Debug, Clone)]
pub struct Input {
    pub meta: Meta,
    pub funcs: BTreeMap<u64, Func>,
    /// site → função que contém a jump table.
    pub jump_tables: BTreeMap<u64, u64>,
    /// Número de linhas em `imports`.
    pub imports: u64,
}

impl Input {
    /// Jump tables por função (para o comentário de cada função).
    pub fn jump_tables_per_func(&self) -> BTreeMap<u64, u32> {
        let mut m = BTreeMap::new();
        for &f in self.jump_tables.values() {
            *m.entry(f).or_insert(0) += 1;
        }
        m
    }
}
