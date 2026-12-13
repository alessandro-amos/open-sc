//! Mapeamento de stubs / ponteiros de símbolo para nomes de import.

use crate::fixups::{BindKind, Fixups};
use crate::macho::Image;
use crate::symtab::Symtab;
use crate::consts as mc;
use std::collections::BTreeMap;

#[allow(dead_code)]
pub struct Imports {
    /// Endereço do stub em `__stubs` → nome do símbolo.
    pub stubs: BTreeMap<u64, String>,
    /// Endereço de slot (`__got`, `__la_symbol_ptr`, `__nl_symbol_ptr`) → nome do símbolo.
    pub slots: BTreeMap<u64, String>,
    /// Endereço de slot em dados genéricos com bind (não ponteiro de símbolo) → (nome, addend).
    pub data_binds: BTreeMap<u64, (String, i64)>,
    /// Nomes importados (undefined em LC_SYMTAB).
    pub undefined: Vec<String>,
}

impl Imports {
    pub fn build(img: &Image, st: &Symtab, fx: &Fixups) -> Self {
        let ind = img.indirect_symbols();
        let mut stubs = BTreeMap::new();
        let mut slots = BTreeMap::new();
        for s in &img.sections {
            let t = s.flags & mc::SECTION_TYPE;
            let (esz, is_stub) = match t {
                mc::S_SYMBOL_STUBS => (s.reserved2 as u64, true),
                mc::S_NON_LAZY_SYMBOL_POINTERS | mc::S_LAZY_SYMBOL_POINTERS => (8, false),
                _ => continue,
            };
            if esz == 0 {
                continue;
            }
            for k in 0..s.size / esz {
                let idx = ind.get((s.reserved1 as u64 + k) as usize).copied().unwrap_or(0);
                if idx & (mc::INDIRECT_SYMBOL_LOCAL | mc::INDIRECT_SYMBOL_ABS) != 0 {
                    continue;
                }
                let Some(sym) = st.all.get(idx as usize) else { continue };
                let a = s.addr + k * esz;
                if is_stub {
                    stubs.insert(a, sym.name.clone());
                } else {
                    slots.insert(a, sym.name.clone());
                }
            }
        }
        let mut data_binds = BTreeMap::new();
        for b in &fx.binds {
            if b.kind == BindKind::Weak {
                continue;
            }
            if !slots.contains_key(&b.addr) {
                data_binds.insert(b.addr, (b.symbol.clone(), b.addend));
            }
        }
        let undefined = st.all.iter().filter(|n| n.is_undef() && n.is_ext()).map(|n| n.name.clone()).collect();
        Imports { stubs, slots, data_binds, undefined }
    }
}
