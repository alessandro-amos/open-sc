//! `fixups.bin`: tudo o que o carregador C++20 de D3 precisa para montar a imagem, sem interpretar
//! Mach-O. Fonte única: o layout abaixo é espelhado, campo a campo, em
//! `runtime/include/sc_fixups_format.h` (com `static_assert` de `sizeof`/`offsetof`). Qualquer
//! mudança aqui exige mudar o header e incrementar `VERSION`.
//!
//! ## Layout (little-endian, sem padding implícito)
//!
//! ```text
//! [0, 240)        ScfxHeader
//! tabelas         na ordem de `Table` (cada uma alinhada a 8 bytes, padding com zeros)
//! ```
//!
//! ### ScfxHeader (240 B)
//! | off | tipo | campo |
//! |---:|---|---|
//! |   0 | `u8[8]` | `magic` = `"SCFX0001"` |
//! |   8 | `u32` | `version` = 1 |
//! |  12 | `u32` | `flags` = 0 |
//! |  16 | `u32` | `header_size` = 240 |
//! |  20 | `u32` | `table_count` = 9 |
//! |  24 | `u64` | `file_size` |
//! |  32 | `u64` | `image_base` (vmaddr de `__TEXT`, `0x100000000`) |
//! |  40 | `u64` | `image_span` (fim de `__DATA` alinhado a 16 KB − `image_base`) |
//! |  48 | `u64` | `text_vmaddr` (`__TEXT,__text`) |
//! |  56 | `u64` | `text_size` |
//! |  64 | `u64` | `import_region_offset` (offset da faixa de imports a partir da base) |
//! |  72 | `u32` | `import_slot_size` = 16 |
//! |  76 | `u32` | `import_func_count` (slots atribuídos a imports de função) |
//! |  80 | `u32` | `import_dlsym_slots` (slots extras para stubs devolvidos por `dlsym`) |
//! |  84 | `u32` | `reserved0` = 0 |
//! |  88 | `u64` | `import_region_size` = `(import_func_count + import_dlsym_slots) * import_slot_size` |
//! |  96 | `ScfxTable[9]` | `{u64 offset; u32 count; u32 entry_size}` por tabela, na ordem de `Table` |
//!
//! ### Tabelas
//! | # | tabela | entrada | ordem |
//! |---:|---|---|---|
//! | 0 | segments | `ScfxSegment` 64 B | `__TEXT`, `__DATA` (ordem dos load commands) |
//! | 1 | rebases | `ScfxRebase` 16 B | `offset` crescente |
//! | 2 | binds | `ScfxBind` 24 B (`kind` = 0) | `offset` crescente |
//! | 3 | lazy_binds | `ScfxBind` 24 B (`kind` = 1) | `offset` crescente |
//! | 4 | weak_binds | `ScfxWeakBind` 32 B (só auditoria, não aplicar) | `offset` crescente |
//! | 5 | imports | `ScfxImport` 24 B | `id` (= ordem por nome) |
//! | 6 | init_funcs | `u64` offset da função | ordem de `__mod_init_func` |
//! | 7 | unaligned_funcs | `u64` offset | crescente (busca binária de D4) |
//! | 8 | strings | bytes, strings terminadas em NUL | — |
//!
//! Todo "offset" de imagem é relativo a `image_base`. Ordem de aplicação (D3): copiar segmentos,
//! rebases (`*(u64*)(base+off) += slide`), depois binds e lazy binds
//! (`*(u64*)(base+off) = resolve(import) + addend`), weak binds nunca; depois `init_funcs`.

use anyhow::{Result, bail, ensure};

pub const MAGIC: [u8; 8] = *b"SCFX0001";
pub const VERSION: u32 = 1;
pub const HEADER_SIZE: usize = 240;
pub const TABLE_COUNT: usize = 9;
pub const SEGMENT_SIZE: usize = 64;
pub const REBASE_SIZE: usize = 16;
pub const BIND_SIZE: usize = 24;
pub const WEAK_BIND_SIZE: usize = 32;
pub const IMPORT_SIZE: usize = 24;
pub const NO_IMPORT: u32 = u32::MAX;

/// Índice de cada tabela no header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum Table {
    Segments = 0,
    Rebases = 1,
    Binds = 2,
    LazyBinds = 3,
    WeakBinds = 4,
    Imports = 5,
    InitFuncs = 6,
    UnalignedFuncs = 7,
    Strings = 8,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub name: String,
    pub vmaddr: u64,
    pub vmsize: u64,
    pub fileoff: u64,
    pub filesize: u64,
    pub initprot: u32,
    pub maxprot: u32,
    pub is_text: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rebase {
    pub offset: u64,
    /// `REBASE_TYPE_*` (1 = pointer).
    pub kind: u8,
}

pub const BIND_KIND_NORMAL: u8 = 0;
pub const BIND_KIND_LAZY: u8 = 1;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bind {
    pub offset: u64,
    pub import_id: u32,
    /// 0 = normal, 1 = lazy.
    pub kind: u8,
    pub is_data: bool,
    /// `BIND_SYMBOL_FLAGS_*`.
    pub flags: u8,
    /// `BIND_TYPE_*` (1 = pointer).
    pub bind_type: u8,
    pub addend: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WeakBind {
    pub offset: u64,
    pub symbol: String,
    pub addend: i64,
    pub flags: u8,
    pub bind_type: u8,
    /// `NO_IMPORT` se o símbolo não é import (definição local coalescida).
    pub import_id: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub id: u32,
    pub symbol: String,
    pub is_data: bool,
    pub has_callback: bool,
    /// Offset do slot na imagem (a partir de `image_base`); −1 para import de dado.
    pub synth_offset: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FixBin {
    pub image_base: u64,
    pub image_span: u64,
    pub text_vmaddr: u64,
    pub text_size: u64,
    pub import_region_offset: u64,
    pub import_slot_size: u32,
    pub import_func_count: u32,
    pub import_dlsym_slots: u32,
    pub segments: Vec<Segment>,
    pub rebases: Vec<Rebase>,
    pub binds: Vec<Bind>,
    pub lazy_binds: Vec<Bind>,
    pub weak_binds: Vec<WeakBind>,
    pub imports: Vec<Import>,
    pub init_funcs: Vec<u64>,
    pub unaligned_funcs: Vec<u64>,
}

impl FixBin {
    pub fn import_region_size(&self) -> u64 {
        (self.import_func_count as u64 + self.import_dlsym_slots as u64) * self.import_slot_size as u64
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        // tabela de strings: nomes de import (ordem de id) e de weak binds (primeira aparição)
        let mut strings: Vec<u8> = vec![];
        let mut seen: std::collections::BTreeMap<String, (u32, u32)> = Default::default();
        let mut intern = |s: &str| -> (u32, u32) {
            *seen.entry(s.to_string()).or_insert_with(|| {
                let r = (strings.len() as u32, s.len() as u32);
                strings.extend_from_slice(s.as_bytes());
                strings.push(0);
                r
            })
        };
        let imp_names: Vec<(u32, u32)> = self.imports.iter().map(|i| intern(&i.symbol)).collect();
        let weak_names: Vec<(u32, u32)> = self.weak_binds.iter().map(|w| intern(&w.symbol)).collect();

        let mut body: Vec<Vec<u8>> = vec![vec![]; TABLE_COUNT];
        let mut counts = [0u32; TABLE_COUNT];
        let sizes = [SEGMENT_SIZE, REBASE_SIZE, BIND_SIZE, BIND_SIZE, WEAK_BIND_SIZE, IMPORT_SIZE, 8, 8, 1];
        {
            let b = &mut body[Table::Segments as usize];
            for s in &self.segments {
                let mut name = [0u8; 16];
                name[..s.name.len().min(16)].copy_from_slice(&s.name.as_bytes()[..s.name.len().min(16)]);
                b.extend_from_slice(&name);
                for v in [s.vmaddr, s.vmsize, s.fileoff, s.filesize] {
                    b.extend_from_slice(&v.to_le_bytes());
                }
                b.extend_from_slice(&s.initprot.to_le_bytes());
                b.extend_from_slice(&s.maxprot.to_le_bytes());
                b.push(s.is_text as u8);
                b.extend_from_slice(&[0u8; 7]);
            }
            counts[Table::Segments as usize] = self.segments.len() as u32;
        }
        {
            let b = &mut body[Table::Rebases as usize];
            for r in &self.rebases {
                b.extend_from_slice(&r.offset.to_le_bytes());
                b.push(r.kind);
                b.extend_from_slice(&[0u8; 7]);
            }
            counts[Table::Rebases as usize] = self.rebases.len() as u32;
        }
        for (t, list) in [(Table::Binds, &self.binds), (Table::LazyBinds, &self.lazy_binds)] {
            let b = &mut body[t as usize];
            for x in list {
                b.extend_from_slice(&x.offset.to_le_bytes());
                b.extend_from_slice(&x.import_id.to_le_bytes());
                b.extend_from_slice(&[x.kind, x.is_data as u8, x.flags, x.bind_type]);
                b.extend_from_slice(&x.addend.to_le_bytes());
            }
            counts[t as usize] = list.len() as u32;
        }
        {
            let b = &mut body[Table::WeakBinds as usize];
            for (w, (no, nl)) in self.weak_binds.iter().zip(&weak_names) {
                b.extend_from_slice(&w.offset.to_le_bytes());
                b.extend_from_slice(&no.to_le_bytes());
                b.extend_from_slice(&nl.to_le_bytes());
                b.extend_from_slice(&w.addend.to_le_bytes());
                b.extend_from_slice(&[w.flags, w.bind_type, 0, 0]);
                b.extend_from_slice(&w.import_id.to_le_bytes());
            }
            counts[Table::WeakBinds as usize] = self.weak_binds.len() as u32;
        }
        {
            let b = &mut body[Table::Imports as usize];
            for (i, (no, nl)) in self.imports.iter().zip(&imp_names) {
                b.extend_from_slice(&i.id.to_le_bytes());
                b.extend_from_slice(&[i.is_data as u8, i.has_callback as u8, 0, 0]);
                b.extend_from_slice(&i.synth_offset.to_le_bytes());
                b.extend_from_slice(&no.to_le_bytes());
                b.extend_from_slice(&nl.to_le_bytes());
            }
            counts[Table::Imports as usize] = self.imports.len() as u32;
        }
        for (t, list) in [(Table::InitFuncs, &self.init_funcs), (Table::UnalignedFuncs, &self.unaligned_funcs)] {
            let b = &mut body[t as usize];
            for v in list {
                b.extend_from_slice(&v.to_le_bytes());
            }
            counts[t as usize] = list.len() as u32;
        }
        counts[Table::Strings as usize] = strings.len() as u32;
        body[Table::Strings as usize] = strings;

        // posições
        let mut out = vec![0u8; HEADER_SIZE];
        let mut refs = [(0u64, 0u32, 0u32); TABLE_COUNT];
        for t in 0..TABLE_COUNT {
            while out.len() % 8 != 0 {
                out.push(0);
            }
            refs[t] = (out.len() as u64, counts[t], sizes[t] as u32);
            out.extend_from_slice(&body[t]);
        }
        while out.len() % 8 != 0 {
            out.push(0);
        }
        let file_size = out.len() as u64;
        let mut h = Vec::with_capacity(HEADER_SIZE);
        h.extend_from_slice(&MAGIC);
        h.extend_from_slice(&VERSION.to_le_bytes());
        h.extend_from_slice(&0u32.to_le_bytes());
        h.extend_from_slice(&(HEADER_SIZE as u32).to_le_bytes());
        h.extend_from_slice(&(TABLE_COUNT as u32).to_le_bytes());
        h.extend_from_slice(&file_size.to_le_bytes());
        for v in [self.image_base, self.image_span, self.text_vmaddr, self.text_size, self.import_region_offset] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        for v in [self.import_slot_size, self.import_func_count, self.import_dlsym_slots, 0] {
            h.extend_from_slice(&v.to_le_bytes());
        }
        h.extend_from_slice(&self.import_region_size().to_le_bytes());
        for (o, c, s) in refs {
            h.extend_from_slice(&o.to_le_bytes());
            h.extend_from_slice(&c.to_le_bytes());
            h.extend_from_slice(&s.to_le_bytes());
        }
        debug_assert_eq!(h.len(), HEADER_SIZE);
        out[..HEADER_SIZE].copy_from_slice(&h);
        out
    }

    pub fn parse(b: &[u8]) -> Result<FixBin> {
        ensure!(b.len() >= HEADER_SIZE, "fixups.bin menor que o header");
        ensure!(b[0..8] == MAGIC, "magic inválido");
        let u32a = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        let u64a = |o: usize| u64::from_le_bytes(b[o..o + 8].try_into().unwrap());
        ensure!(u32a(8) == VERSION, "versão {} não suportada", u32a(8));
        ensure!(u32a(12) == 0, "flags desconhecidas");
        ensure!(u32a(16) as usize == HEADER_SIZE && u32a(20) as usize == TABLE_COUNT, "header_size/table_count inesperados");
        ensure!(u64a(24) == b.len() as u64, "file_size {} ≠ tamanho real {}", u64a(24), b.len());
        let sizes = [SEGMENT_SIZE, REBASE_SIZE, BIND_SIZE, BIND_SIZE, WEAK_BIND_SIZE, IMPORT_SIZE, 8, 8, 1];
        let mut tabs = vec![];
        for (t, &esz) in sizes.iter().enumerate() {
            let o = 96 + 16 * t;
            let (off, cnt, sz) = (u64a(o) as usize, u32a(o + 8) as usize, u32a(o + 12) as usize);
            ensure!(sz == esz, "tabela {t}: entry_size {sz} ≠ {esz}");
            ensure!(off % 8 == 0 && off >= HEADER_SIZE && off + cnt * sz <= b.len(), "tabela {t} fora do arquivo");
            tabs.push(&b[off..off + cnt * sz]);
        }
        let strings = tabs[Table::Strings as usize];
        let name = |off: u32, len: u32| -> Result<String> {
            let (o, l) = (off as usize, len as usize);
            ensure!(o + l < strings.len() && strings[o + l] == 0, "string fora da tabela");
            Ok(std::str::from_utf8(&strings[o..o + l])?.to_string())
        };
        let rd64 = |c: &[u8], o: usize| u64::from_le_bytes(c[o..o + 8].try_into().unwrap());
        let rd32 = |c: &[u8], o: usize| u32::from_le_bytes(c[o..o + 4].try_into().unwrap());
        let segments = tabs[0]
            .chunks_exact(SEGMENT_SIZE)
            .map(|c| {
                let n = c[..16].iter().position(|&x| x == 0).unwrap_or(16);
                Segment {
                    name: String::from_utf8_lossy(&c[..n]).into_owned(),
                    vmaddr: rd64(c, 16),
                    vmsize: rd64(c, 24),
                    fileoff: rd64(c, 32),
                    filesize: rd64(c, 40),
                    initprot: rd32(c, 48),
                    maxprot: rd32(c, 52),
                    is_text: c[56] != 0,
                }
            })
            .collect();
        let rebases = tabs[1].chunks_exact(REBASE_SIZE).map(|c| Rebase { offset: rd64(c, 0), kind: c[8] }).collect();
        let bind = |c: &[u8]| Bind {
            offset: rd64(c, 0),
            import_id: rd32(c, 8),
            kind: c[12],
            is_data: c[13] != 0,
            flags: c[14],
            bind_type: c[15],
            addend: rd64(c, 16) as i64,
        };
        let binds = tabs[2].chunks_exact(BIND_SIZE).map(bind).collect();
        let lazy_binds = tabs[3].chunks_exact(BIND_SIZE).map(bind).collect();
        let mut weak_binds = vec![];
        for c in tabs[4].chunks_exact(WEAK_BIND_SIZE) {
            weak_binds.push(WeakBind {
                offset: rd64(c, 0),
                symbol: name(rd32(c, 8), rd32(c, 12))?,
                addend: rd64(c, 16) as i64,
                flags: c[24],
                bind_type: c[25],
                import_id: rd32(c, 28),
            });
        }
        let mut imports = vec![];
        for c in tabs[5].chunks_exact(IMPORT_SIZE) {
            imports.push(Import {
                id: rd32(c, 0),
                is_data: c[4] != 0,
                has_callback: c[5] != 0,
                synth_offset: rd64(c, 8) as i64,
                symbol: name(rd32(c, 16), rd32(c, 20))?,
            });
        }
        let init_funcs = tabs[6].chunks_exact(8).map(|c| rd64(c, 0)).collect();
        let unaligned_funcs = tabs[7].chunks_exact(8).map(|c| rd64(c, 0)).collect();
        let fb = FixBin {
            image_base: u64a(32),
            image_span: u64a(40),
            text_vmaddr: u64a(48),
            text_size: u64a(56),
            import_region_offset: u64a(64),
            import_slot_size: u32a(72),
            import_func_count: u32a(76),
            import_dlsym_slots: u32a(80),
            segments,
            rebases,
            binds,
            lazy_binds,
            weak_binds,
            imports,
            init_funcs,
            unaligned_funcs,
        };
        if u64a(88) != fb.import_region_size() {
            bail!("import_region_size inconsistente");
        }
        Ok(fb)
    }
}

/// Utilitários de teste: resumo idêntico ao de `runtime/tools/scfx_dump.cpp` e compilação dele.
#[cfg(test)]
pub(crate) mod testutil {
    use super::*;
    use std::fmt::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    /// Mesmo texto que `scfx_dump` imprime (inclusive os hashes com aritmética módulo 2^64).
    pub fn summary(f: &FixBin, file_size: usize) -> String {
        let mut s = String::new();
        let w = &mut s;
        let _ = writeln!(w, "version={VERSION}\nfile_size={file_size}");
        let _ = writeln!(w, "image_base={:#x}\nimage_span={:#x}", f.image_base, f.image_span);
        let _ = writeln!(w, "text={:#x}+{:#x}", f.text_vmaddr, f.text_size);
        let _ = writeln!(
            w,
            "import_region={:#x}+{:#x} slot={} func={} dlsym={}",
            f.import_region_offset,
            f.import_region_size(),
            f.import_slot_size,
            f.import_func_count,
            f.import_dlsym_slots
        );
        for g in &f.segments {
            let _ = writeln!(
                w,
                "segment={} vm={:#x}+{:#x} file={:#x}+{:#x} prot={}/{} text={}",
                g.name, g.vmaddr, g.vmsize, g.fileoff, g.filesize, g.initprot, g.maxprot, g.is_text as u8
            );
        }
        let mut sum = 0u64;
        let sorted = f.rebases.windows(2).all(|p| p[0].offset <= p[1].offset);
        for r in &f.rebases {
            sum = sum.wrapping_add(r.offset.wrapping_mul(31).wrapping_add(r.kind as u64));
        }
        let _ = writeln!(w, "rebases={} hash={sum:#x} sorted={}", f.rebases.len(), sorted as u8);
        let lo = f.import_region_offset as i64;
        let hi = lo + f.import_func_count as i64 * f.import_slot_size as i64;
        for (label, list, kind) in [("binds", &f.binds, BIND_KIND_NORMAL), ("lazy_binds", &f.lazy_binds, BIND_KIND_LAZY)] {
            let mut h = 0u64;
            let mut bad = 0;
            for b in list {
                h = h.wrapping_add(
                    b.offset
                        .wrapping_mul(31)
                        .wrapping_add((b.addend as u64).wrapping_mul(7))
                        .wrapping_add(b.import_id as u64)
                        .wrapping_add(b.flags as u64)
                        .wrapping_add(b.bind_type as u64),
                );
                match f.imports.get(b.import_id as usize) {
                    Some(im) if b.kind == kind && b.is_data == im.is_data => {
                        if !im.is_data && (im.synth_offset < lo || im.synth_offset >= hi) {
                            bad += 1;
                        }
                    }
                    _ => bad += 1,
                }
            }
            let _ = writeln!(w, "{label}={} hash={h:#x} bad={bad}", list.len());
        }
        let mut wh = 0u64;
        for x in &f.weak_binds {
            wh = wh.wrapping_add(x.offset.wrapping_mul(31).wrapping_add(x.addend as u64).wrapping_add(x.flags as u64).wrapping_add(x.symbol.len() as u64));
        }
        let wno = f.weak_binds.iter().filter(|x| x.import_id == NO_IMPORT).count();
        let _ = writeln!(w, "weak_binds={} hash={wh:#x} no_import={wno}", f.weak_binds.len());
        let nd = f.imports.iter().filter(|i| i.is_data).count();
        let ncb = f.imports.iter().filter(|i| i.has_callback).count();
        let idbad = f.imports.iter().enumerate().filter(|(k, i)| i.id as usize != *k).count();
        let _ = write!(w, "imports={} data={nd} callbacks={ncb} id_bad={idbad}", f.imports.len());
        if let (Some(a), Some(z)) = (f.imports.first(), f.imports.last()) {
            let _ = write!(w, " first={}@{} last={}@{}", a.symbol, a.synth_offset, z.symbol, z.synth_offset);
        }
        let _ = writeln!(w);
        let _ = writeln!(w, "init_funcs={} first={:#x}", f.init_funcs.len(), f.init_funcs.first().copied().unwrap_or(0));
        let _ = writeln!(w, "unaligned_funcs={} last={:#x}", f.unaligned_funcs.len(), f.unaligned_funcs.last().copied().unwrap_or(0));
        s
    }

    fn root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    /// Compila o header em C11 e `scfx_dump.cpp` em C++20 (`-Werror`). `None` se não houver
    /// compilador no sistema (teste pulado); falha de compilação é falha do teste.
    pub fn build_scfx_dump(dir: &Path) -> Option<PathBuf> {
        let inc = root().join("runtime/include");
        if Command::new("c++").arg("--version").output().is_err() {
            eprintln!("c++ ausente, verificação do header pulada");
            return None;
        }
        std::fs::create_dir_all(dir).unwrap();
        let c_src = dir.join("header_c11.c");
        std::fs::write(&c_src, "#include \"sc_fixups_format.h\"\nint main(void) { return (int)sizeof(ScfxHeader) - 240; }\n").unwrap();
        let st = Command::new("cc").args(["-std=c11", "-Wall", "-Wextra", "-Werror", "-pedantic", "-fsyntax-only", "-I"]).arg(&inc).arg(&c_src).status().unwrap();
        assert!(st.success(), "sc_fixups_format.h não compila em C11");
        let exe = dir.join("scfx_dump");
        let st = Command::new("c++")
            .args(["-std=c++20", "-O1", "-Wall", "-Wextra", "-Werror", "-I"])
            .arg(&inc)
            .arg(root().join("runtime/tools/scfx_dump.cpp"))
            .arg("-o")
            .arg(&exe)
            .status()
            .unwrap();
        assert!(st.success(), "scfx_dump.cpp não compila em C++20");
        Some(exe)
    }

    /// Roda `scfx_dump` sobre `bin_path` e compara com o resumo Rust de `f`.
    pub fn check_with_cpp(exe: &Path, bin_path: &Path, f: &FixBin) {
        let out = Command::new(exe).arg(bin_path).output().unwrap();
        assert!(out.status.success(), "scfx_dump falhou: {}", String::from_utf8_lossy(&out.stderr));
        let got = String::from_utf8(out.stdout).unwrap();
        let len = std::fs::metadata(bin_path).unwrap().len() as usize;
        assert_eq!(got, summary(f, len), "leitura C++ (sc_fixups_format.h) diverge do Rust");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> FixBin {
        FixBin {
            image_base: 0x1_0000_0000,
            image_span: 0x121_c000,
            text_vmaddr: 0x1_0000_1bd0,
            text_size: 0xdc_1660,
            import_region_offset: 0x121_c000,
            import_slot_size: 16,
            import_func_count: 2,
            import_dlsym_slots: 4096,
            segments: vec![
                Segment { name: "__TEXT".into(), vmaddr: 0x1_0000_0000, vmsize: 0xf3_0000, fileoff: 0, filesize: 0xf3_0000, initprot: 5, maxprot: 5, is_text: true },
                Segment { name: "__DATA".into(), vmaddr: 0x1_00f3_0000, vmsize: 0x2e_c000, fileoff: 0xf3_0000, filesize: 0x1d_0000, initprot: 3, maxprot: 3, is_text: false },
            ],
            rebases: vec![Rebase { offset: 0xf3_0010, kind: 1 }, Rebase { offset: 0xf3_0018, kind: 1 }],
            binds: vec![Bind { offset: 0xf4_0000, import_id: 1, kind: BIND_KIND_NORMAL, is_data: true, flags: 0, bind_type: 1, addend: 0x10 }],
            lazy_binds: vec![Bind { offset: 0xf5_0000, import_id: 0, kind: BIND_KIND_LAZY, is_data: false, flags: 0, bind_type: 1, addend: 0 }],
            weak_binds: vec![
                WeakBind { offset: 0xf6_0000, symbol: "__Znwm".into(), addend: 0, flags: 0, bind_type: 1, import_id: NO_IMPORT },
                WeakBind { offset: 0xf6_0008, symbol: "_free".into(), addend: -8, flags: 0, bind_type: 1, import_id: 0 },
            ],
            imports: vec![
                Import { id: 0, symbol: "_free".into(), is_data: false, has_callback: false, synth_offset: 0x121_c000 },
                Import { id: 1, symbol: "__ZTVN10__cxxabiv117__class_type_infoE".into(), is_data: true, has_callback: false, synth_offset: -1 },
            ],
            init_funcs: vec![0x1bd0, 0x2000],
            unaligned_funcs: vec![0x1bd4],
        }
    }

    #[test]
    fn roundtrip() {
        let f = sample();
        let b = f.to_bytes();
        assert_eq!(&b[..8], b"SCFX0001");
        assert_eq!(b.len() % 8, 0);
        let g = FixBin::parse(&b).unwrap();
        assert_eq!(f, g);
        assert_eq!(g.to_bytes(), b, "serialização determinística");
    }

    #[test]
    fn rejeita_corrompido() {
        let mut b = sample().to_bytes();
        assert!(FixBin::parse(&b[..b.len() - 8]).is_err(), "file_size");
        b[0] = b'X';
        assert!(FixBin::parse(&b).is_err(), "magic");
    }

    #[test]
    fn header_c_sincronizado() {
        let dir = std::env::temp_dir().join(format!("sc-fixups-hdr-{}", std::process::id()));
        let Some(exe) = testutil::build_scfx_dump(&dir) else { return };
        let f = sample();
        let p = dir.join("sample.bin");
        std::fs::write(&p, f.to_bytes()).unwrap();
        testutil::check_with_cpp(&exe, &p, &f);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
