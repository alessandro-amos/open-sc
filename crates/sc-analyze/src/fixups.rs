//! Interpretador próprio dos opcodes de rebase/bind de LC_DYLD_INFO_ONLY.

use crate::macho::{Blob, Image, sleb, uleb};
use anyhow::{Result, bail};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum BindKind {
    Normal,
    Lazy,
    Weak,
}

#[derive(Clone, Debug)]
pub struct Rebase {
    pub addr: u64,
    pub kind: u8,
}

#[derive(Clone, Debug)]
#[allow(dead_code)] // `ordinal`/`lazy_off`: só auditoria; o carregador aplica todo bind de imediato (D3)
pub struct Bind {
    pub addr: u64,
    pub symbol: String,
    pub addend: i64,
    pub ordinal: i64,
    pub kind: BindKind,
    pub ty: u8,
    pub flags: u8,
    /// Para lazy: offset do registro no stream (é o que o `__stub_helper` empurra).
    pub lazy_off: u32,
}

#[derive(Default)]
pub struct Fixups {
    pub rebases: Vec<Rebase>,
    pub binds: Vec<Bind>,
    /// Símbolos com BIND_SYMBOL_FLAGS_NON_WEAK_DEFINITION no stream weak.
    pub strong_defs: Vec<String>,
}

impl Fixups {
    pub fn count(&self, k: BindKind) -> usize {
        self.binds.iter().filter(|b| b.kind == k).count()
    }
}

const PTR: u64 = 8;

fn seg_addr(img: &Image, seg: u8, off: u64) -> Result<u64> {
    match img.segments.get(seg as usize) {
        Some(s) => Ok(s.vmaddr + off),
        None => bail!("segmento {seg} inexistente"),
    }
}

pub fn parse(img: &Image) -> Result<Fixups> {
    let Some(di) = &img.dyld_info else { bail!("sem LC_DYLD_INFO") };
    let mut fx = Fixups::default();
    parse_rebase(img, img.blob(di.rebase), &mut fx)?;
    parse_bind(img, di.bind, BindKind::Normal, &mut fx)?;
    parse_bind(img, di.lazy_bind, BindKind::Lazy, &mut fx)?;
    parse_bind(img, di.weak_bind, BindKind::Weak, &mut fx)?;
    Ok(fx)
}

fn parse_rebase(img: &Image, p: &[u8], fx: &mut Fixups) -> Result<()> {
    let mut i = 0;
    let mut kind = 0u8;
    let mut addr = 0u64;
    while i < p.len() {
        let b = p[i];
        i += 1;
        let op = b & 0xF0;
        let imm = b & 0x0F;
        match op {
            0x00 => break,
            0x10 => kind = imm,
            0x20 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                addr = seg_addr(img, imm, v)?;
            }
            0x30 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                addr = addr.wrapping_add(v);
            }
            0x40 => addr = addr.wrapping_add(imm as u64 * PTR),
            0x50 => {
                for _ in 0..imm {
                    fx.rebases.push(Rebase { addr, kind });
                    addr += PTR;
                }
            }
            0x60 => {
                let (c, n) = uleb(&p[i..]);
                i += n;
                for _ in 0..c {
                    fx.rebases.push(Rebase { addr, kind });
                    addr += PTR;
                }
            }
            0x70 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                fx.rebases.push(Rebase { addr, kind });
                addr = addr.wrapping_add(v + PTR);
            }
            0x80 => {
                let (c, n) = uleb(&p[i..]);
                i += n;
                let (s, n) = uleb(&p[i..]);
                i += n;
                for _ in 0..c {
                    fx.rebases.push(Rebase { addr, kind });
                    addr = addr.wrapping_add(s + PTR);
                }
            }
            _ => bail!("opcode de rebase desconhecido {b:#x}"),
        }
    }
    Ok(())
}

fn parse_bind(img: &Image, blob: Blob, kind: BindKind, fx: &mut Fixups) -> Result<()> {
    let p = img.blob(blob);
    let mut i = 0;
    let mut ordinal = 0i64;
    let mut symbol = String::new();
    let mut flags = 0u8;
    let mut ty = 1u8;
    let mut addend = 0i64;
    let mut addr = 0u64;
    let mut rec_start = 0u32;
    macro_rules! emit {
        () => {
            fx.binds.push(Bind {
                addr,
                symbol: symbol.clone(),
                addend,
                ordinal,
                kind,
                ty,
                flags,
                lazy_off: rec_start,
            })
        };
    }
    while i < p.len() {
        let b = p[i];
        i += 1;
        let op = b & 0xF0;
        let imm = b & 0x0F;
        match op {
            0x00 => {
                if kind == BindKind::Lazy {
                    rec_start = i as u32;
                    continue;
                }
                break;
            }
            0x10 => ordinal = imm as i64,
            0x20 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                ordinal = v as i64;
            }
            0x30 => ordinal = if imm == 0 { 0 } else { (imm | 0xF0) as i8 as i64 },
            0x40 => {
                let s = &p[i..];
                let n = s.iter().position(|&c| c == 0).unwrap();
                symbol = String::from_utf8_lossy(&s[..n]).into_owned();
                i += n + 1;
                flags = imm;
                if kind == BindKind::Weak && imm & 0x8 != 0 {
                    fx.strong_defs.push(symbol.clone());
                }
            }
            0x50 => ty = imm,
            0x60 => {
                let (v, n) = sleb(&p[i..]);
                i += n;
                addend = v;
            }
            0x70 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                addr = seg_addr(img, imm, v)?;
            }
            0x80 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                addr = addr.wrapping_add(v);
            }
            0x90 => {
                emit!();
                addr += PTR;
            }
            0xA0 => {
                let (v, n) = uleb(&p[i..]);
                i += n;
                emit!();
                addr = addr.wrapping_add(v + PTR);
            }
            0xB0 => {
                emit!();
                addr = addr.wrapping_add(imm as u64 * PTR + PTR);
            }
            0xC0 => {
                let (c, n) = uleb(&p[i..]);
                i += n;
                let (s, n) = uleb(&p[i..]);
                i += n;
                for _ in 0..c {
                    emit!();
                    addr = addr.wrapping_add(s + PTR);
                }
            }
            _ => bail!("opcode de bind desconhecido {b:#x} ({kind:?})"),
        }
    }
    Ok(())
}
