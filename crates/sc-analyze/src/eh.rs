//! Exceções: LSDA por função (via `__unwind_info` e `__eh_frame`) e decodificação das tabelas
//! `__gcc_except_tab` (call-site, action, type) — base de D7 e raízes de landing pad da descida.

use crate::macho::{Image, sleb, uleb};
use anyhow::{Result, bail};
use std::collections::BTreeMap;

#[derive(Clone, Debug)]
#[allow(dead_code)] // action/type tables: emissão dos landing pads no sc-recomp (D7)
pub struct CallSite {
    pub start: u64,
    pub end: u64,
    /// 0 = sem landing pad
    pub landing_pad: u64,
    /// 0 = cleanup, senão 1 + offset na action table
    pub action: u64,
}

#[derive(Clone, Debug, Default)]
#[allow(dead_code)]
pub struct Lsda {
    pub addr: u64,
    pub call_sites: Vec<CallSite>,
    /// Base da type table (fim dela; entradas indexadas para trás), se presente.
    pub ttype_base: Option<u64>,
    pub ttype_enc: u8,
    /// Início da action table.
    pub action_table: u64,
}

#[allow(dead_code)]
pub struct EhInfo {
    /// início da função → endereço da LSDA
    pub lsda_of: BTreeMap<u64, u64>,
    /// início da função → LSDA decodificada
    pub lsdas: BTreeMap<u64, Lsda>,
    pub from_compact: usize,
    pub from_dwarf: usize,
}

fn read_ptr(img: &Image, at: u64, enc: u8) -> Result<(u64, u64)> {
    if enc == 0xff {
        return Ok((0, 0));
    }
    let raw = img.read_upto(at, 16).ok_or_else(|| anyhow::anyhow!("ponteiro DWARF fora da imagem em {at:#x}"))?;
    let (v, n): (u64, usize) = match enc & 0x0f {
        0x00 | 0x04 | 0x0c => (u64::from_le_bytes(raw[..8].try_into()?), 8),
        0x01 => {
            let (v, n) = uleb(raw);
            (v, n)
        }
        0x09 => {
            let (v, n) = sleb(raw);
            (v as u64, n)
        }
        0x02 => (u16::from_le_bytes(raw[..2].try_into()?) as u64, 2),
        0x0a => (i16::from_le_bytes(raw[..2].try_into()?) as i64 as u64, 2),
        0x03 => (u32::from_le_bytes(raw[..4].try_into()?) as u64, 4),
        0x0b => (i32::from_le_bytes(raw[..4].try_into()?) as i64 as u64, 4),
        e => bail!("codificação de ponteiro DWARF {e:#x} não suportada"),
    };
    let v = match enc & 0x70 {
        0x00 => v,
        0x10 => at.wrapping_add(v),
        e => bail!("aplicação de ponteiro DWARF {e:#x} não suportada"),
    };
    // bit 0x80 (indireto): devolve o endereço do slot; quem chama decide se desreferencia
    // (só ocorre na personality da CIE, que aponta para o GOT).
    Ok((v, n as u64))
}

pub fn parse(img: &Image) -> Result<EhInfo> {
    let base = img.base();
    let mut lsda_of = BTreeMap::new();
    let mut from_compact = 0;
    let mut from_dwarf = 0;
    // ---- __unwind_info: índice de LSDA ----
    if let Some(ui) = img.section("__TEXT", "__unwind_info") {
        let b = img.section_bytes(ui);
        let u32at = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let index_off = u32at(20) as usize;
        let index_count = u32at(24) as usize;
        for i in 0..index_count.saturating_sub(1) {
            let e = index_off + i * 12;
            let lsda_start = u32at(e + 8) as usize;
            let lsda_end = u32at(e + 12 + 8) as usize;
            let mut o = lsda_start;
            while o < lsda_end {
                let fo = u32at(o) as u64;
                let lo = u32at(o + 4) as u64;
                lsda_of.insert(base + fo, base + lo);
                from_compact += 1;
                o += 8;
            }
        }
    }
    // ---- __eh_frame: FDEs com augmentation 'L' ----
    if let Some(ef) = img.section("__TEXT", "__eh_frame") {
        let b = img.section_bytes(ef);
        let mut cies: BTreeMap<usize, (u8, u8, bool)> = BTreeMap::new(); // off → (fde_enc, lsda_enc, has_z)
        let mut o = 0usize;
        while o + 4 <= b.len() {
            let len = u32::from_le_bytes(b[o..o + 4].try_into()?) as usize;
            if len == 0 {
                break;
            }
            if len == 0xffff_ffff {
                bail!("eh_frame de 64 bits não suportado");
            }
            let rec = o;
            let body = o + 4;
            let id = u32::from_le_bytes(b[body..body + 4].try_into()?);
            let next = body + len;
            if id == 0 {
                // CIE
                let mut p = body + 4;
                let version = b[p];
                p += 1;
                let aug_start = p;
                while b[p] != 0 {
                    p += 1;
                }
                let aug = std::str::from_utf8(&b[aug_start..p]).unwrap_or("").to_string();
                p += 1;
                let (_, n) = uleb(&b[p..]);
                p += n;
                let (_, n) = sleb(&b[p..]);
                p += n;
                if version == 1 {
                    p += 1;
                } else {
                    let (_, n) = uleb(&b[p..]);
                    p += n;
                }
                let mut fde_enc = 0u8;
                let mut lsda_enc = 0xffu8;
                let has_z = aug.starts_with('z');
                if has_z {
                    let (_, n) = uleb(&b[p..]);
                    p += n;
                    for c in aug.chars().skip(1) {
                        match c {
                            'P' => {
                                let enc = b[p];
                                p += 1;
                                let at = ef.addr + p as u64;
                                let (_, n) = read_ptr(img, at, enc)?;
                                p += n as usize;
                            }
                            'L' => {
                                lsda_enc = b[p];
                                p += 1;
                            }
                            'R' => {
                                fde_enc = b[p];
                                p += 1;
                            }
                            _ => {}
                        }
                    }
                }
                cies.insert(rec, (fde_enc, lsda_enc, has_z));
            } else {
                let cie_off = body - id as usize;
                let Some(&(fde_enc, lsda_enc, has_z)) = cies.get(&cie_off) else {
                    bail!("FDE em {:#x} com CIE desconhecida", ef.addr + rec as u64);
                };
                let mut p = body + 4;
                let at = ef.addr + p as u64;
                let (pc_begin, n) = read_ptr(img, at, fde_enc)?;
                p += n as usize;
                let (_, n) = read_ptr(img, ef.addr + p as u64, fde_enc & 0x0f)?;
                p += n as usize;
                if has_z {
                    let (_, n) = uleb(&b[p..]);
                    p += n;
                    if lsda_enc != 0xff {
                        let (l, _) = read_ptr(img, ef.addr + p as u64, lsda_enc)?;
                        if l != 0 {
                            lsda_of.insert(pc_begin, l);
                            from_dwarf += 1;
                        }
                    }
                }
            }
            o = next;
        }
    }
    let mut lsdas = BTreeMap::new();
    for (&f, &l) in &lsda_of {
        lsdas.insert(f, parse_lsda(img, f, l)?);
    }
    Ok(EhInfo { lsda_of, lsdas, from_compact, from_dwarf })
}

pub fn parse_lsda(img: &Image, func: u64, at: u64) -> Result<Lsda> {
    let mut p = at;
    let byte = |a: u64| -> Result<u8> { img.read_va(a, 1).map(|b| b[0]).ok_or_else(|| anyhow::anyhow!("LSDA fora da imagem")) };
    let ul = |a: u64| -> Result<(u64, u64)> {
        let b = img.read_upto(a, 10).ok_or_else(|| anyhow::anyhow!("LSDA fora"))?;
        let (v, n) = uleb(b);
        Ok((v, n as u64))
    };
    let lpstart_enc = byte(p)?;
    p += 1;
    let mut lpstart = func;
    if lpstart_enc != 0xff {
        let (v, n) = read_ptr(img, p, lpstart_enc)?;
        lpstart = v;
        p += n;
    }
    let ttype_enc = byte(p)?;
    p += 1;
    let mut ttype_base = None;
    if ttype_enc != 0xff {
        let (off, n) = ul(p)?;
        p += n;
        ttype_base = Some(p + off);
    }
    let cs_enc = byte(p)?;
    p += 1;
    let (cs_len, n) = ul(p)?;
    p += n;
    let cs_end = p + cs_len;
    let mut call_sites = vec![];
    while p < cs_end {
        let (s, n) = read_ptr(img, p, cs_enc & 0x0f)?;
        p += n;
        let (l, n) = read_ptr(img, p, cs_enc & 0x0f)?;
        p += n;
        let (lp, n) = read_ptr(img, p, cs_enc & 0x0f)?;
        p += n;
        let (act, n) = ul(p)?;
        p += n;
        call_sites.push(CallSite {
            start: func + s,
            end: func + s + l,
            landing_pad: if lp == 0 { 0 } else { lpstart + lp },
            action: act,
        });
    }
    Ok(Lsda { addr: at, call_sites, ttype_base, ttype_enc, action_table: cs_end })
}
