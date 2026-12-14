//! O programa a levantar: bytes de `__text` lidos do próprio `SimCitysub` (offsets de
//! `segments`/`sections` do `symbols.sqlite`), funções, jump tables, imports e o mapa
//! stub/slot → import (lendo o `jmp [rip+disp]` de cada stub de `__stubs` e os binds de
//! `fixups.bin`).
//!
//! Tudo em `BTreeMap` (ordem por endereço, D1). [`Program::synthetic`] monta um programa a partir
//! de bytes arbitrários, para os testes unitários.

use super::eh::{self, FuncEh};
use super::stub_map;
use anyhow::{Context, Result, ensure};
use iced_x86::{Decoder, DecoderOptions, Instruction};
use rusqlite::{Connection, OpenFlags};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::Path;

/// Imports que nunca retornam (mesma lista de `sc-analyze` `cfg::NORETURN_IMPORTS`, para que o
/// CFG do lifter seja o mesmo da Fase 0).
pub const NORETURN_IMPORTS: &[&str] = &[
    "___cxa_throw",
    "___cxa_rethrow",
    "__Unwind_Resume",
    "___stack_chk_fail",
    "_abort",
    "_exit",
    "__exit",
    "_longjmp",
    "_siglongjmp",
    "__longjmp",
    "___assert_rtn",
    "_pthread_exit",
    "__ZSt9terminatev",
    "___cxa_call_unexpected",
    "_objc_exception_throw",
    "_err",
    "_errx",
    "___cxa_bad_cast",
    "___cxa_bad_typeid",
    "___cxa_pure_virtual",
    "___cxa_deleted_virtual",
    "___cxa_throw_bad_array_new_length",
    "__ZNKSt3__120__vector_base_commonILb1EE20__throw_length_errorEv",
    "__ZNKSt3__121__basic_string_commonILb1EE20__throw_length_errorEv",
    "__ZNKSt3__121__basic_string_commonILb1EE20__throw_out_of_rangeEv",
];

#[derive(Debug, Clone)]
pub struct FuncInfo {
    pub addr: u64,
    pub size: u64,
    pub name: String,
    pub is_noreturn: bool,
    pub has_lsda: bool,
}

#[derive(Debug, Clone)]
pub struct JumpTable {
    pub site: u64,
    pub func: u64,
    pub table: u64,
    pub entries: u32,
    pub absolute: bool,
    /// Alvo de cada entrada, índice 0..entries.
    pub targets: Vec<u64>,
}

#[derive(Debug, Clone)]
pub struct Import {
    pub id: u32,
    pub symbol: String,
    /// `Some(offset de imagem do slot sintético)` para import de função; `None` para dado.
    pub synth_offset: Option<u64>,
}

/// Para onde um slot (`__got`/`__la_symbol_ptr`) aponta depois do carregador (D3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotTarget {
    /// Bind/lazy bind para import de função (slot sintético `synth_offset`).
    Import(u32),
    /// Rebase para uma função local (ex.: definição forte de `operator new`, D3).
    Local(u64),
}

#[derive(Debug, Clone)]
pub struct Stub {
    pub addr: u64,
    /// Endereço do slot lido pelo `jmp [rip+disp]` do stub.
    pub slot: u64,
    /// Resolução estática; `None` → o código gerado lê o slot em tempo de execução.
    pub target: Option<SlotTarget>,
}

pub struct Program {
    pub image_base: u64,
    pub text_lo: u64,
    pub text_hi: u64,
    /// Bytes de `__text`.
    pub code: Vec<u8>,
    pub funcs: BTreeMap<u64, FuncInfo>,
    pub jump_tables: BTreeMap<u64, JumpTable>,
    pub imports: Vec<Import>,
    pub stubs_lo: u64,
    pub stubs_hi: u64,
    pub stubs: BTreeMap<u64, Stub>,
    /// Slots com bind de import de função (para `call/jmp [rip+slot]`).
    pub slots: BTreeMap<u64, SlotTarget>,
    /// LSDA decodificada por início de função (D7).
    pub eh: BTreeMap<u64, FuncEh>,
    /// Inícios de função cujo endereço está em dados (alvo de rebase) ou em `__mod_init_func`:
    /// candidatos a chamada indireta (com os `lea [rip+f]` do código, ver `typed::native`).
    /// `None` (programa sintético): toda função é candidata.
    pub data_fn_ptrs: Option<std::collections::BTreeSet<u64>>,
}

impl Program {
    pub fn in_text(&self, a: u64) -> bool {
        a >= self.text_lo && a < self.text_hi
    }
    pub fn in_stubs(&self, a: u64) -> bool {
        a >= self.stubs_lo && a < self.stubs_hi
    }
    pub fn is_entry(&self, a: u64) -> bool {
        self.funcs.contains_key(&a)
    }
    pub fn func_name(&self, a: u64) -> &str {
        self.funcs.get(&a).map(|f| f.name.as_str()).unwrap_or("")
    }
    pub fn import(&self, id: u32) -> Option<&Import> {
        self.imports.get(id as usize)
    }
    pub fn image_offset(&self, a: u64) -> u64 {
        a.wrapping_sub(self.image_base)
    }

    /// Decodifica a instrução em `a` (dentro de `__text`).
    pub fn decode_at(&self, a: u64) -> Option<Instruction> {
        if !self.in_text(a) {
            return None;
        }
        let off = (a - self.text_lo) as usize;
        let end = (off + 15).min(self.code.len());
        let mut d = Decoder::with_ip(64, &self.code[off..end], a, DecoderOptions::NONE);
        let i = d.decode();
        if i.is_invalid() { None } else { Some(i) }
    }

    /// Alvo que não retorna: stub de import noreturn ou função local `is_noreturn`.
    pub fn is_noreturn_target(&self, t: u64) -> bool {
        if let Some(s) = self.stubs.get(&t) {
            return match s.target {
                Some(SlotTarget::Import(id)) => {
                    self.import(id).is_some_and(|i| NORETURN_IMPORTS.contains(&i.symbol.as_str()))
                }
                Some(SlotTarget::Local(l)) => self.funcs.get(&l).is_some_and(|f| f.is_noreturn),
                None => false,
            };
        }
        self.funcs.get(&t).is_some_and(|f| f.is_noreturn)
    }

    /// Programa sintético (testes): `code` mapeado em `text_lo`, funções e jump tables dados.
    pub fn synthetic(text_lo: u64, code: Vec<u8>, funcs: &[(u64, &str)], jump_tables: Vec<JumpTable>) -> Program {
        let text_hi = text_lo + code.len() as u64;
        Program {
            image_base: 0x1_0000_0000,
            text_lo,
            text_hi,
            code,
            funcs: funcs
                .iter()
                .map(|&(a, n)| {
                    (a, FuncInfo { addr: a, size: 0, name: n.to_string(), is_noreturn: false, has_lsda: false })
                })
                .collect(),
            jump_tables: jump_tables.into_iter().map(|j| (j.site, j)).collect(),
            imports: Vec::new(),
            stubs_lo: 0,
            stubs_hi: 0,
            stubs: BTreeMap::new(),
            slots: BTreeMap::new(),
            eh: BTreeMap::new(),
            data_fn_ptrs: None,
        }
    }

    /// Símbolo do import chamado/saltado através do stub `t` (None se não for stub de import).
    pub fn stub_import_symbol(&self, t: u64) -> Option<&str> {
        match self.stubs.get(&t)?.target {
            Some(SlotTarget::Import(id)) => self.import(id).map(|i| i.symbol.as_str()),
            _ => None,
        }
    }

    /// Carrega o binário real, `symbols.sqlite` e `fixups.bin`, conferindo o SHA-256 do binário
    /// contra `meta.binary_sha256`.
    pub fn load(bin_path: &Path, db_path: &Path, fixups_path: &Path) -> Result<Program> {
        ensure!(bin_path.exists(), "{} não existe (use --bin)", bin_path.display());
        ensure!(
            db_path.exists(),
            "{} não existe (rode `cargo run -p sc-analyze --release -- index`)",
            db_path.display()
        );
        let bin = std::fs::read(bin_path).with_context(|| format!("lendo {}", bin_path.display()))?;
        let db = Connection::open_with_flags(db_path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)
            .with_context(|| format!("abrindo {}", db_path.display()))?;

        let meta = |k: &str| -> Result<String> {
            db.query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get::<_, String>(0))
                .with_context(|| format!("meta sem a chave {k:?}"))
        };
        let num = |s: String| -> Result<u64> {
            let s = s.trim().to_string();
            Ok(match s.strip_prefix("0x") {
                Some(h) => u64::from_str_radix(h, 16)?,
                None => s.parse()?,
            })
        };
        let want_sha = meta("binary_sha256")?;
        let got_sha: String = Sha256::digest(&bin).iter().map(|b| format!("{b:02x}")).collect();
        ensure!(
            got_sha == want_sha,
            "{} tem SHA-256 {got_sha}, mas symbols.sqlite foi gerado para {want_sha}",
            bin_path.display()
        );
        let image_base = num(meta("image_base")?)?;

        // Seções: (segname, sectname) → (addr, size, fileoff)
        let mut sections: BTreeMap<(String, String), (u64, u64, u64)> = BTreeMap::new();
        {
            let mut st = db.prepare("SELECT segname, sectname, addr, size, fileoff FROM sections ORDER BY idx")?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)? as u64,
                    r.get::<_, i64>(3)? as u64,
                    r.get::<_, i64>(4)? as u64,
                ))
            })?;
            for row in rows {
                let (seg, sect, a, s, o) = row?;
                sections.insert((seg, sect), (a, s, o));
            }
        }
        // Segmentos: para ler qualquer vmaddr com bytes no arquivo.
        let mut segments: Vec<(u64, u64, u64)> = Vec::new(); // (vmaddr, filesize, fileoff)
        {
            let mut st = db.prepare("SELECT vmaddr, filesize, fileoff FROM segments ORDER BY idx")?;
            let rows = st.query_map([], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64))
            })?;
            for row in rows {
                segments.push(row?);
            }
        }
        let read_vm = |a: u64, n: usize| -> Option<&[u8]> {
            for &(vm, fsz, foff) in &segments {
                if a >= vm && a + n as u64 <= vm + fsz {
                    let o = (foff + (a - vm)) as usize;
                    return bin.get(o..o + n);
                }
            }
            None
        };

        let sect = |seg: &str, s: &str| -> Result<(u64, u64, u64)> {
            sections.get(&(seg.to_string(), s.to_string())).copied().with_context(|| format!("seção {seg},{s} ausente"))
        };
        let (text_lo, text_size, _) = sect("__TEXT", "__text")?;
        let code = read_vm(text_lo, text_size as usize).context("__text fora do arquivo")?.to_vec();
        let (stubs_lo, stubs_size, _) = sect("__TEXT", "__stubs")?;
        let stub_bytes = read_vm(stubs_lo, stubs_size as usize).context("__stubs fora do arquivo")?.to_vec();

        let mut funcs = BTreeMap::new();
        {
            let mut st = db.prepare(
                "SELECT f.addr, f.size, f.name, f.is_noreturn, f.has_lsda FROM functions f ORDER BY f.addr",
            )?;
            let rows = st.query_map([], |r| {
                Ok(FuncInfo {
                    addr: r.get::<_, i64>(0)? as u64,
                    size: r.get::<_, Option<i64>>(1)?.unwrap_or(0) as u64,
                    name: r.get::<_, Option<String>>(2)?.unwrap_or_default(),
                    is_noreturn: r.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0,
                    has_lsda: r.get::<_, Option<i64>>(4)?.unwrap_or(0) != 0,
                })
            })?;
            for row in rows {
                let f = row?;
                funcs.insert(f.addr, f);
            }
        }

        let mut jump_tables: BTreeMap<u64, JumpTable> = BTreeMap::new();
        {
            let mut st =
                db.prepare("SELECT site_addr, func_addr, table_addr, entries, absolute FROM jump_tables ORDER BY site_addr")?;
            let rows = st.query_map([], |r| {
                Ok(JumpTable {
                    site: r.get::<_, i64>(0)? as u64,
                    func: r.get::<_, i64>(1)? as u64,
                    table: r.get::<_, i64>(2)? as u64,
                    entries: r.get::<_, i64>(3)? as u32,
                    absolute: r.get::<_, i64>(4)? != 0,
                    targets: Vec::new(),
                })
            })?;
            for row in rows {
                let j = row?;
                jump_tables.insert(j.site, j);
            }
            let mut st = db.prepare("SELECT site_addr, idx, target_addr FROM jump_table_targets ORDER BY site_addr, idx")?;
            let rows = st.query_map([], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64, r.get::<_, i64>(2)? as u64))
            })?;
            for row in rows {
                let (s, i, t) = row?;
                let j = jump_tables.get_mut(&s).with_context(|| format!("jump_table_targets: site {s:#x} sem tabela"))?;
                ensure!(i == j.targets.len() as u64, "jump_table_targets {s:#x}: índice {i} fora de ordem");
                j.targets.push(t);
            }
            for j in jump_tables.values() {
                ensure!(
                    j.targets.len() == j.entries as usize,
                    "jump table {:#x}: {} alvos para {} entradas",
                    j.site,
                    j.targets.len(),
                    j.entries
                );
            }
        }

        let mut imports = Vec::new();
        {
            let mut st = db.prepare("SELECT id, symbol, kind, synth_offset FROM imports ORDER BY id")?;
            let rows = st.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)? as u32,
                    r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?,
                    r.get::<_, Option<i64>>(3)?,
                ))
            })?;
            for row in rows {
                let (id, symbol, kind, so) = row?;
                ensure!(id as usize == imports.len(), "imports: ids não contíguos em {id}");
                let synth_offset = if kind == "func" { so.filter(|&v| v >= 0).map(|v| v as u64) } else { None };
                imports.push(Import { id, symbol, synth_offset });
            }
        }

        // fixups.bin (binds + lazy binds) e __stubs → slots/stubs resolvidos.
        let fx = std::fs::read(fixups_path).with_context(|| format!("lendo {}", fixups_path.display()))?;
        let binds = stub_map::read_fixup_binds(&fx, image_base)?;
        let slots = stub_map::import_slots(&binds, &imports, image_base);
        let stubs = stub_map::decode_stubs(&stub_bytes, stubs_lo, &slots, |slot| {
            read_vm(slot, 8).and_then(|b| {
                let v = u64::from_le_bytes(b.try_into().ok()?);
                funcs.contains_key(&v).then_some(SlotTarget::Local(v))
            })
        })?;

        // D7: LSDA de cada função (índice de __unwind_info + __gcc_except_tab). Slot de type
        // table indireta com bind (type_info importado) → erro: o lifter compara type_info por
        // offset de imagem.
        let bound: std::collections::BTreeSet<u64> = binds.iter().map(|&(off, _)| image_base + off).collect();
        let (ui_lo, ui_size, _) = sect("__TEXT", "__unwind_info")?;
        let ui = read_vm(ui_lo, ui_size as usize).context("__unwind_info fora do arquivo")?;
        let lsda_of = eh::unwind_info_lsdas(ui, image_base)?;
        let deref = |slot: u64| -> Result<u64> {
            ensure!(!bound.contains(&slot), "type table aponta para slot {slot:#x} com bind (type_info importado)");
            let b = read_vm(slot, 8).with_context(|| format!("slot de type_info {slot:#x} fora do arquivo"))?;
            Ok(u64::from_le_bytes(b.try_into()?))
        };
        let mut eh_map = BTreeMap::new();
        for (&f, &l) in &lsda_of {
            let fe = eh::parse_lsda(&read_vm, f, l, &deref).with_context(|| format!("LSDA de {f:#x} em {l:#x}"))?;
            eh_map.insert(f, fe);
        }

        // Ponteiros de função em dados: alvo de rebase que é início de função + init_funcs.
        let mut data_fn_ptrs = std::collections::BTreeSet::new();
        for (off, _) in stub_map::read_fixup_table(&fx, 1, 16)? {
            if let Some(b) = read_vm(image_base + off, 8) {
                let v = u64::from_le_bytes(b.try_into()?);
                if funcs.contains_key(&v) {
                    data_fn_ptrs.insert(v);
                }
            }
        }
        for (off, _) in stub_map::read_fixup_table(&fx, 6, 8)? {
            data_fn_ptrs.insert(image_base + off);
        }

        Ok(Program {
            data_fn_ptrs: Some(data_fn_ptrs),
            eh: eh_map,
            image_base,
            text_lo,
            text_hi: text_lo + text_size,
            code,
            funcs,
            jump_tables,
            imports,
            stubs_lo,
            stubs_hi: stubs_lo + stubs_size,
            stubs,
            slots,
        })
    }
}

