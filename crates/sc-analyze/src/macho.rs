//! Leitura mínima de Mach-O 64 (x86_64, thin) usando as definições do crate `object`.

use anyhow::{Context, Result, bail};
use object::macho;
use crate::consts as mc;
use object::read::macho::{MachHeader, Section as _, Segment as _};
use object::{LittleEndian as LE, U32};

#[derive(Clone, Debug)]
pub struct Section {
    pub index: u8, // 1-based (n_sect)
    pub segname: String,
    pub sectname: String,
    pub addr: u64,
    pub size: u64,
    pub offset: u32,
    pub flags: u32,
    pub reserved1: u32,
    pub reserved2: u32,
}

impl Section {
    pub fn contains(&self, a: u64) -> bool {
        a >= self.addr && a < self.addr + self.size
    }
    pub fn end(&self) -> u64 {
        self.addr + self.size
    }
    pub fn is_zerofill(&self) -> bool {
        let t = self.flags & mc::SECTION_TYPE;
        t == mc::S_ZEROFILL || t == mc::S_GB_ZEROFILL || t == mc::S_THREAD_LOCAL_ZEROFILL
    }
}

#[derive(Clone, Debug)]
pub struct Segment {
    pub index: u8,
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub fileoff: u64,
    pub filesize: u64,
    pub maxprot: u32,
    pub initprot: u32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Blob {
    pub off: u32,
    pub size: u32,
}

#[derive(Debug, Default)]
#[allow(dead_code)] // export trie: ainda não consumida
pub struct DyldInfo {
    pub rebase: Blob,
    pub bind: Blob,
    pub weak_bind: Blob,
    pub lazy_bind: Blob,
    pub export: Blob,
}

pub struct Image<'a> {
    pub data: &'a [u8],
    pub filetype: u32,
    pub flags: u32,
    pub segments: Vec<Segment>,
    pub sections: Vec<Section>,
    pub symoff: u32,
    pub nsyms: u32,
    pub stroff: u32,
    pub strsize: u32,
    pub indirectsymoff: u32,
    pub nindirectsyms: u32,
    pub dyld_info: Option<DyldInfo>,
    pub function_starts: Option<Blob>,
    pub data_in_code: Option<Blob>,
    pub dylibs: Vec<String>,
    pub entry_off: Option<u64>,
}

fn cstr16(b: &[u8; 16]) -> String {
    let n = b.iter().position(|&c| c == 0).unwrap_or(16);
    String::from_utf8_lossy(&b[..n]).into_owned()
}

impl<'a> Image<'a> {
    pub fn parse(data: &'a [u8]) -> Result<Self> {
        let hdr = macho::MachHeader64::<LE>::parse(data, 0).context("cabeçalho Mach-O")?;
        let e = LE;
        if hdr.cputype(e).0 != mc::CPU_TYPE_X86_64 {
            bail!("esperado x86_64, cputype={:#x}", hdr.cputype(e).0);
        }
        let mut img = Image {
            data,
            filetype: hdr.filetype(e).0,
            flags: hdr.flags(e).0,
            segments: vec![],
            sections: vec![],
            symoff: 0,
            nsyms: 0,
            stroff: 0,
            strsize: 0,
            indirectsymoff: 0,
            nindirectsyms: 0,
            dyld_info: None,
            function_starts: None,
            data_in_code: None,
            dylibs: vec![],
            entry_off: None,
        };
        let mut cmds = hdr.load_commands(e, data, 0)?;
        let mut sect_idx: u8 = 0;
        let mut seg_idx: u8 = 0;
        while let Some(cmd) = cmds.next()? {
            match cmd.cmd().0 {
                mc::LC_SEGMENT_64 => {
                    let (seg, sdata) = cmd.segment_64()?.context("segment_64")?;
                    img.segments.push(Segment {
                        index: seg_idx,
                        name: cstr16(&seg.segname),
                        vmaddr: seg.vmaddr.get(e),
                        vmsize: seg.vmsize.get(e),
                        fileoff: seg.fileoff.get(e),
                        filesize: seg.filesize.get(e),
                        maxprot: seg.maxprot.get(e).0,
                        initprot: seg.initprot.get(e).0,
                    });
                    seg_idx += 1;
                    for s in seg.sections(e, sdata)? {
                        sect_idx += 1;
                        img.sections.push(Section {
                            index: sect_idx,
                            segname: cstr16(s.segname()),
                            sectname: cstr16(s.sectname()),
                            addr: s.addr(e),
                            size: s.size(e),
                            offset: s.offset(e),
                            flags: s.flags(e).0,
                            reserved1: s.reserved1(e),
                            reserved2: s.reserved2(e),
                        });
                    }
                }
                mc::LC_SYMTAB => {
                    let c: &macho::SymtabCommand<LE> = cmd.data()?;
                    img.symoff = c.symoff.get(e);
                    img.nsyms = c.nsyms.get(e);
                    img.stroff = c.stroff.get(e);
                    img.strsize = c.strsize.get(e);
                }
                mc::LC_DYSYMTAB => {
                    let c: &macho::DysymtabCommand<LE> = cmd.data()?;
                    img.indirectsymoff = c.indirectsymoff.get(e);
                    img.nindirectsyms = c.nindirectsyms.get(e);
                }
                mc::LC_DYLD_INFO | mc::LC_DYLD_INFO_ONLY => {
                    let c: &macho::DyldInfoCommand<LE> = cmd.data()?;
                    let b = |o: &U32<LE>, s: &U32<LE>| Blob { off: o.get(e), size: s.get(e) };
                    img.dyld_info = Some(DyldInfo {
                        rebase: b(&c.rebase_off, &c.rebase_size),
                        bind: b(&c.bind_off, &c.bind_size),
                        weak_bind: b(&c.weak_bind_off, &c.weak_bind_size),
                        lazy_bind: b(&c.lazy_bind_off, &c.lazy_bind_size),
                        export: b(&c.export_off, &c.export_size),
                    });
                }
                mc::LC_FUNCTION_STARTS | mc::LC_DATA_IN_CODE => {
                    let c: &macho::LinkeditDataCommand<LE> = cmd.data()?;
                    let b = Blob { off: c.dataoff.get(e), size: c.datasize.get(e) };
                    if cmd.cmd().0 == mc::LC_FUNCTION_STARTS {
                        img.function_starts = Some(b);
                    } else {
                        img.data_in_code = Some(b);
                    }
                }
                mc::LC_LOAD_DYLIB
                | mc::LC_LOAD_WEAK_DYLIB
                | mc::LC_REEXPORT_DYLIB
                | mc::LC_LAZY_LOAD_DYLIB
                | mc::LC_LOAD_UPWARD_DYLIB => {
                    let c: &macho::DylibCommand<LE> = cmd.data()?;
                    let name = cmd.string(e, c.dylib.name)?;
                    img.dylibs.push(String::from_utf8_lossy(name).into_owned());
                }
                mc::LC_MAIN => {
                    let c: &macho::EntryPointCommand<LE> = cmd.data()?;
                    img.entry_off = Some(c.entryoff.get(e));
                }
                _ => {}
            }
        }
        Ok(img)
    }

    pub fn blob(&self, b: Blob) -> &'a [u8] {
        &self.data[b.off as usize..(b.off + b.size) as usize]
    }

    pub fn section(&self, seg: &str, sect: &str) -> Option<&Section> {
        self.sections.iter().find(|s| s.segname == seg && s.sectname == sect)
    }

    pub fn text(&self) -> &Section {
        self.section("__TEXT", "__text").expect("__TEXT,__text")
    }


    pub fn segment_at(&self, a: u64) -> Option<&Segment> {
        self.segments.iter().find(|s| a >= s.vmaddr && a < s.vmaddr + s.vmsize)
    }

    pub fn base(&self) -> u64 {
        self.segments.iter().find(|s| s.name == "__TEXT").map(|s| s.vmaddr).unwrap_or(0)
    }

    /// Bytes de uma seção (vazio se zerofill).
    pub fn section_bytes(&self, s: &Section) -> &'a [u8] {
        if s.is_zerofill() {
            return &[];
        }
        &self.data[s.offset as usize..s.offset as usize + s.size as usize]
    }

    /// Lê `n` bytes a partir de um endereço virtual com conteúdo em arquivo.
    pub fn read_va(&self, a: u64, n: usize) -> Option<&'a [u8]> {
        let seg = self.segment_at(a)?;
        let off = a - seg.vmaddr;
        if off + n as u64 > seg.filesize {
            return None;
        }
        let fo = (seg.fileoff + off) as usize;
        self.data.get(fo..fo + n)
    }

    /// Até `n` bytes a partir de `a` (menos, se o segmento acabar antes).
    pub fn read_upto(&self, a: u64, n: usize) -> Option<&'a [u8]> {
        let seg = self.segment_at(a)?;
        let off = a - seg.vmaddr;
        if off >= seg.filesize {
            return None;
        }
        let m = (n as u64).min(seg.filesize - off) as usize;
        let fo = (seg.fileoff + off) as usize;
        self.data.get(fo..fo + m)
    }

    pub fn u64_at(&self, a: u64) -> Option<u64> {
        self.read_va(a, 8).map(|b| u64::from_le_bytes(b.try_into().unwrap()))
    }

    pub fn u32_at(&self, a: u64) -> Option<u32> {
        self.read_va(a, 4).map(|b| u32::from_le_bytes(b.try_into().unwrap()))
    }

    /// LC_FUNCTION_STARTS decodificado (endereços absolutos, em ordem).
    pub fn function_starts(&self) -> Vec<u64> {
        let mut out = vec![];
        let Some(b) = self.function_starts else { return out };
        let mut p = self.blob(b);
        let mut addr = self.base();
        while !p.is_empty() {
            let (v, n) = uleb(p);
            p = &p[n..];
            if v == 0 {
                break;
            }
            addr += v;
            out.push(addr);
        }
        out
    }

    /// LC_DATA_IN_CODE: (endereço, tamanho, tipo).
    pub fn data_in_code(&self) -> Vec<(u64, u16, u16)> {
        let mut out = vec![];
        let Some(b) = self.data_in_code else { return out };
        let p = self.blob(b);
        let base = self.base();
        for c in p.chunks_exact(8) {
            let off = u32::from_le_bytes(c[0..4].try_into().unwrap());
            let len = u16::from_le_bytes(c[4..6].try_into().unwrap());
            let kind = u16::from_le_bytes(c[6..8].try_into().unwrap());
            out.push((base + off as u64, len, kind));
        }
        out
    }

    /// Tabela de símbolos indiretos.
    pub fn indirect_symbols(&self) -> Vec<u32> {
        let o = self.indirectsymoff as usize;
        self.data[o..o + 4 * self.nindirectsyms as usize]
            .chunks_exact(4)
            .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
            .collect()
    }
}

pub fn uleb(p: &[u8]) -> (u64, usize) {
    let mut v: u64 = 0;
    let mut shift = 0;
    let mut i = 0;
    loop {
        let b = p[i];
        i += 1;
        if shift < 64 {
            v |= ((b & 0x7f) as u64) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    (v, i)
}

pub fn sleb(p: &[u8]) -> (i64, usize) {
    let mut v: i64 = 0;
    let mut shift = 0;
    let mut i = 0;
    let mut b;
    loop {
        b = p[i];
        i += 1;
        if shift < 64 {
            v |= ((b & 0x7f) as i64) << shift;
        }
        shift += 7;
        if b & 0x80 == 0 {
            break;
        }
    }
    if shift < 64 && (b & 0x40) != 0 {
        v |= -1i64 << shift;
    }
    (v, i)
}
