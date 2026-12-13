//! LC_SYMTAB: símbolos definidos, imports e STABS (SO/OSO/FUN).

use crate::macho::Image;
use crate::consts as mc;

#[derive(Clone, Debug)]
pub struct Nlist {
    pub name: String,
    pub n_type: u8,
    pub n_sect: u8,
    pub n_desc: u16,
    pub n_value: u64,
}

impl Nlist {
    pub fn is_stab(&self) -> bool {
        self.n_type & mc::N_STAB != 0
    }
    pub fn is_defined_sect(&self) -> bool {
        !self.is_stab() && (self.n_type & mc::N_TYPE) == mc::N_SECT
    }
    pub fn is_undef(&self) -> bool {
        !self.is_stab() && (self.n_type & mc::N_TYPE) == mc::N_UNDF
    }
    pub fn is_ext(&self) -> bool {
        self.n_type & mc::N_EXT != 0
    }
}

/// Função segundo os STABS.
#[derive(Clone, Debug)]
#[allow(dead_code)] // `object` alimenta symbols.sqlite (Fase 1)
pub struct StabFun {
    pub addr: u64,
    pub size: u64,
    pub name: String,
    /// Índice em `Symtab::sources`.
    pub source: u32,
    /// Índice em `Symtab::objects`.
    pub object: u32,
}

pub struct Symtab {
    pub all: Vec<Nlist>,
    pub funs: Vec<StabFun>,
    /// Caminhos de fonte (`SO` dir + arquivo).
    pub sources: Vec<String>,
    /// Caminhos de objeto (`OSO`).
    pub objects: Vec<String>,
    pub counts: StabCounts,
}

#[derive(Default, Debug)]
pub struct StabCounts {
    pub bnsym: usize,
    pub ensym: usize,
    pub fun: usize,
    pub oso: usize,
    pub so: usize,
    pub sol: usize,
    pub stsym: usize,
    pub gsym: usize,
}

impl Symtab {
    pub fn parse(img: &Image) -> Self {
        let d = img.data;
        let strtab = &d[img.stroff as usize..(img.stroff + img.strsize) as usize];
        let name_at = |x: u32| -> String {
            let s = &strtab[x as usize..];
            let n = s.iter().position(|&c| c == 0).unwrap_or(s.len());
            String::from_utf8_lossy(&s[..n]).into_owned()
        };
        let mut all = Vec::with_capacity(img.nsyms as usize);
        for i in 0..img.nsyms as usize {
            let o = img.symoff as usize + i * 16;
            let e = &d[o..o + 16];
            all.push(Nlist {
                name: name_at(u32::from_le_bytes(e[0..4].try_into().unwrap())),
                n_type: e[4],
                n_sect: e[5],
                n_desc: u16::from_le_bytes(e[6..8].try_into().unwrap()),
                n_value: u64::from_le_bytes(e[8..16].try_into().unwrap()),
            });
        }

        let mut funs = vec![];
        let mut sources: Vec<String> = vec![String::new()];
        let mut objects: Vec<String> = vec![String::new()];
        let mut counts = StabCounts::default();
        let mut so_dir = String::new();
        let mut cur_src: u32 = 0;
        let mut cur_obj: u32 = 0;
        let mut pending: Option<(u64, String)> = None;
        for s in &all {
            if !s.is_stab() {
                continue;
            }
            match s.n_type {
                mc::N_BNSYM => counts.bnsym += 1,
                mc::N_ENSYM => counts.ensym += 1,
                mc::N_SOL => counts.sol += 1,
                mc::N_STSYM => counts.stsym += 1,
                mc::N_GSYM => counts.gsym += 1,
                mc::N_OSO => {
                    counts.oso += 1;
                    objects.push(s.name.clone());
                    cur_obj = (objects.len() - 1) as u32;
                }
                mc::N_SO => {
                    counts.so += 1;
                    if s.name.is_empty() {
                        so_dir.clear();
                        cur_src = 0;
                        cur_obj = 0;
                    } else if s.name.ends_with('/') {
                        so_dir = s.name.clone();
                    } else {
                        let p = if s.name.starts_with('/') { s.name.clone() } else { format!("{so_dir}{}", s.name) };
                        sources.push(p);
                        cur_src = (sources.len() - 1) as u32;
                    }
                }
                mc::N_FUN => {
                    counts.fun += 1;
                    if s.name.is_empty() {
                        if let Some((addr, name)) = pending.take() {
                            funs.push(StabFun { addr, size: s.n_value, name, source: cur_src, object: cur_obj });
                        }
                    } else {
                        pending = Some((s.n_value, s.name.clone()));
                    }
                }
                _ => {}
            }
        }
        funs.sort_by_key(|f| f.addr);
        Symtab { all, funs, sources, objects, counts }
    }
}
