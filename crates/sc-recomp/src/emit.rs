//! Emissão do esqueleto C++20 da Fase 1 (árvore em memória: caminho relativo → conteúdo).
//!
//! Contrato com `runtime/include/sc_recomp.h`:
//! - `extern "C" void sc_fn_<hex>(CpuCtx* ctx)` por função (hex minúsculo, sem `0x`);
//! - normal: `sc_unimplemented_fn(ctx, 0x<addr>ULL, "<nome>");`; `stub`: `{ (void)ctx; }`;
//!   `manual`: só declaração (definição vem de `src/manual/**.cpp`);
//! - `dispatch_table.cpp`: declarações, `g_sc_text_table[_len]` (só `addr & 0xF == 0`, D4) e
//!   `g_sc_unaligned_table`/`g_sc_unaligned_count` (ordenada por `image_offset`, D4);
//! - `oracle_overrides.cpp`: `g_sc_oracle_overrides`/`g_sc_oracle_override_count` (D9).
//!
//! Arquivos gerados são ASCII puro, sem data/hora nem caminho absoluto do host.

use crate::layout::FileLayout;
use crate::model::{Func, Input};
use crate::overrides::{Mode, Overrides};
use crate::paths;
use anyhow::{Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub const DISPATCH_FILE: &str = "dispatch_table.cpp";
pub const ORACLE_FILE: &str = "oracle_overrides.cpp";
pub const CMAKE_FILE: &str = "sources.cmake";

/// Entradas por linha em `g_sc_text_table`.
const TEXT_TABLE_PER_LINE: usize = 8;

/// Literal de string C/C++ (com aspas). Só ASCII imprimível sai cru; `\`, `"` e `?` (trígrafos)
/// são escapados e o resto vira octal de 3 dígitos (nunca "come" o caractere seguinte).
pub fn c_string(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for &b in s.as_bytes() {
        match b {
            b'\\' => o.push_str("\\\\"),
            b'"' => o.push_str("\\\""),
            b'?' => o.push_str("\\?"),
            0x20..=0x7e => o.push(b as char),
            _ => {
                let _ = write!(o, "\\{b:03o}");
            }
        }
    }
    o.push('"');
    o
}

pub fn fn_symbol(addr: u64) -> String {
    format!("sc_fn_{addr:x}")
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Stats {
    pub functions: usize,
    pub unimplemented: usize,
    pub stub: usize,
    pub manual: usize,
    pub aligned: usize,
    pub unaligned: usize,
    /// `.cpp` de funções (sem os auxiliares da raiz).
    pub source_files: usize,
    /// Todos os `.cpp` (fontes + `dispatch_table.cpp` + `oracle_overrides.cpp`).
    pub cpp_files: usize,
    pub text_table_len: u64,
}

pub struct Generated {
    /// Caminho relativo (`/`) → conteúdo. Não inclui `tree_sha256.txt`.
    pub files: BTreeMap<String, String>,
    pub stats: Stats,
}

/// Validações da entrada que o gerador assume (falham cedo, com diagnóstico).
pub fn check_input(inp: &Input) -> Result<()> {
    let m = &inp.meta;
    ensure!(m.text_vmaddr & 0xF == 0, "text_vmaddr {:#x} não é múltiplo de 16 (D4)", m.text_vmaddr);
    ensure!(m.text_vmaddr >= m.image_base, "text_vmaddr < image_base");
    if let Some(n) = m.functions {
        ensure!(n as usize == inp.funcs.len(), "meta.functions={n} mas functions tem {} linhas", inp.funcs.len());
    }
    let text_end = m.text_vmaddr + m.text_size;
    let mut bad = Vec::new();
    for f in inp.funcs.values() {
        if f.addr < m.text_vmaddr || f.addr >= text_end {
            bad.push(format!("{:#x} fora de __text", f.addr));
        }
        if f.aligned16 != (f.addr & 0xF == 0) {
            bad.push(format!("{:#x} is_aligned16={} incoerente", f.addr, f.aligned16));
        }
    }
    let unaligned = inp.funcs.keys().filter(|a| *a & 0xF != 0).count();
    if let Some(n) = m.unaligned_functions
        && n as usize != unaligned
    {
        bad.push(format!("meta.unaligned_functions={n} mas há {unaligned}"));
    }
    for (site, f) in &inp.jump_tables {
        if !inp.funcs.contains_key(f) {
            bad.push(format!("jump table {site:#x}: função {f:#x} inexistente"));
        }
    }
    if let Some(n) = m.jump_tables
        && n as usize != inp.jump_tables.len()
    {
        bad.push(format!("meta.jump_tables={n} mas jump_tables tem {}", inp.jump_tables.len()));
    }
    if let Some(n) = m.imports
        && n != inp.imports
    {
        bad.push(format!("meta imports={n} mas imports tem {}", inp.imports));
    }
    if !bad.is_empty() {
        bad.truncate(20);
        bail!("symbols.sqlite incoerente:\n  {}", bad.join("\n  "));
    }
    Ok(())
}

/// Quem gerou a árvore (cabeçalho de cada arquivo).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    /// `sc-recomp skeleton` (Fase 1): corpos `sc_unimplemented_fn`.
    Skeleton,
    /// `sc-recomp emit` (Fase 3): corpos levantados do `x86_64`.
    Emit,
}

impl Tool {
    fn cmd(self) -> &'static str {
        match self {
            Tool::Skeleton => "skeleton",
            Tool::Emit => "emit",
        }
    }
    fn phase(self) -> &'static str {
        match self {
            Tool::Skeleton => "Fase 1",
            Tool::Emit => "Fase 3",
        }
    }
    fn inputs(self) -> &'static str {
        match self {
            Tool::Skeleton => "symbols.sqlite + overrides.toml",
            Tool::Emit => "SimCitysub + symbols.sqlite + fixups.bin + overrides.toml",
        }
    }
}

pub fn banner(o: &mut String, tool: Tool, what: &str) {
    let _ = writeln!(o, "// Gerado por `sc-recomp {}` ({}) a partir de {}.", tool.cmd(), tool.phase(), tool.inputs());
    let _ = writeln!(o, "// NAO EDITAR: regenerar com `cargo run -p sc-recomp --release -- {}`.", tool.cmd());
    let _ = writeln!(o, "// {what}");
}

/// Agrupa as funções pelo `.cpp` de destino (caminho relativo seguro para FS sem caixa), cada
/// grupo em ordem de endereço.
pub fn group_sources(inp: &Input) -> BTreeMap<String, Vec<&Func>> {
    group_sources_with(inp, None, &BTreeMap::new())
}

/// [`group_sources`] com `--file-layout` ([`FileLayout`]): funções sem `source_path` vão para o
/// arquivo reconstruído em vez de `<module>/_no_source.cpp`; `readable` (endereço → nome
/// demangled) serve ao `[[class_file]]`.
pub fn group_sources_with<'a>(inp: &'a Input, layout: Option<&FileLayout>, readable: &BTreeMap<u64, String>) -> BTreeMap<String, Vec<&'a Func>> {
    let norm: BTreeMap<u64, String> = inp.funcs.values().map(|f| (f.addr, source_path_for(f, layout, readable))).collect();
    let distinct: BTreeSet<String> = norm.values().cloned().collect();
    let canon = paths::canonicalize(&distinct);
    let mut groups: BTreeMap<String, Vec<&Func>> = BTreeMap::new();
    for f in inp.funcs.values() {
        groups.entry(canon[&norm[&f.addr]].clone()).or_default().push(f);
    }
    groups
}

/// Caminho normalizado (antes de [`paths::canonicalize`]) do `.cpp` de uma função.
pub fn source_path_for(f: &Func, layout: Option<&FileLayout>, readable: &BTreeMap<u64, String>) -> String {
    match layout {
        Some(l) => l.source_for(f, readable.get(&f.addr).map(String::as_str)),
        None => paths::normalize_source(&f.source_path, &f.module),
    }
}

/// Comentários `// Origem:` e `// Modulo:` do cabeçalho de um `.cpp` de funções.
pub fn origin_header(o: &mut String, funcs: &[&Func], counts: &str) {
    origin_header_ex(o, funcs, counts, &[]);
}

/// [`origin_header`]; `no_so` (não vazio) descreve as regras do `--file-layout` que puseram
/// aqui as funções sem `SO` (substitui o "agrupado por modulo").
pub fn origin_header_ex(o: &mut String, funcs: &[&Func], counts: &str, no_so: &[String]) {
    let origins: BTreeSet<&str> = funcs.iter().map(|f| f.source_path.as_str()).collect();
    let modules: BTreeSet<&str> = funcs.iter().map(|f| f.module.as_str()).collect();
    for src in &origins {
        if src.is_empty() && !no_so.is_empty() {
            for n in no_so {
                let _ = writeln!(o, "// Origem: (sem SO; reconstruida por metadata/file_layout.toml: {n})");
            }
        } else if src.is_empty() {
            o.push_str("// Origem: (sem SO; agrupado por modulo)\n");
        } else {
            let _ = writeln!(o, "// Origem: {}", c_string(src));
        }
    }
    let mods: Vec<String> = modules.iter().map(|m| c_string(m)).collect();
    let _ = writeln!(o, "// Modulo: {} | funcoes: {} ({counts})", mods.join(", "), funcs.len());
}

/// Comentário por função: `// 0x... size=0x... [jump_tables=N] [desalinhada] "nome"`.
pub fn func_comment(o: &mut String, f: &Func, jts: u32) {
    let _ = write!(o, "\n// {:#x} size={:#x}", f.addr, f.size);
    if jts > 0 {
        let _ = write!(o, " jump_tables={jts}");
    }
    if f.addr & 0xF != 0 {
        o.push_str(" desalinhada");
    }
    let _ = writeln!(o, " {}", c_string(&f.name));
}

pub fn generate(inp: &Input, ovs: &Overrides) -> Result<Generated> {
    check_input(inp)?;
    for a in ovs.keys() {
        ensure!(inp.funcs.contains_key(a), "override {a:#x} não existe em functions");
    }
    let jt = inp.jump_tables_per_func();
    let groups = group_sources(inp);

    let mut files = BTreeMap::new();
    let mut st = Stats { functions: inp.funcs.len(), ..Stats::default() };

    // 2. Um `.cpp` por arquivo original.
    for (path, funcs) in &groups {
        let n_manual = funcs.iter().filter(|f| ovs.get(&f.addr).is_some_and(|o| o.mode == Mode::Manual)).count();
        let n_stub = funcs.iter().filter(|f| ovs.get(&f.addr).is_some_and(|o| o.mode == Mode::Stub)).count();
        let mut o = String::with_capacity(funcs.len() * 256 + 512);
        banner(&mut o, Tool::Skeleton, "Esqueleto: uma funcao C++ por funcao original, em ordem de endereco.");
        origin_header(&mut o, funcs, &format!("stub: {n_stub}, manual em src/manual: {n_manual}"));
        o.push_str("#include \"sc_recomp.h\"\n");
        for f in funcs {
            let sym = fn_symbol(f.addr);
            func_comment(&mut o, f, jt.get(&f.addr).copied().unwrap_or(0));
            match ovs.get(&f.addr).map(|ov| ov.mode) {
                Some(Mode::Manual) => {
                    let _ = writeln!(o, "// override manual: definicao de {sym} em src/manual/");
                    st.manual += 1;
                }
                Some(Mode::Stub) => {
                    let _ = writeln!(o, "extern \"C\" void {sym}(CpuCtx* ctx) {{ (void)ctx; }}");
                    st.stub += 1;
                }
                None => {
                    let _ = writeln!(o, "extern \"C\" void {sym}(CpuCtx* ctx) {{");
                    let _ = writeln!(o, "    sc_unimplemented_fn(ctx, {:#x}ULL, {});", f.addr, c_string(&f.name));
                    o.push_str("}\n");
                    st.unimplemented += 1;
                }
            }
        }
        files.insert(path.clone(), o);
    }
    st.source_files = groups.len();

    let t = add_tables(&mut files, inp, ovs, Tool::Skeleton)?;
    st.text_table_len = t.text_table_len;
    st.aligned = t.aligned;
    st.unaligned = t.unaligned;
    st.cpp_files = t.cpp_files;
    Ok(Generated { files, stats: st })
}

/// Contagens de [`add_tables`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TableStats {
    pub text_table_len: u64,
    pub aligned: usize,
    pub unaligned: usize,
    pub cpp_files: usize,
}

/// Acrescenta a `files` (que já tem os `.cpp` de funções) `dispatch_table.cpp`,
/// `oracle_overrides.cpp` e `sources.cmake` — os mesmos para `skeleton` e `emit`, a menos do
/// cabeçalho (contrato de `sc_recomp.h`).
pub fn add_tables(files: &mut BTreeMap<String, String>, inp: &Input, ovs: &Overrides, tool: Tool) -> Result<TableStats> {
    let m = &inp.meta;
    let mut st = TableStats::default();
    ensure!(
        !files.contains_key(DISPATCH_FILE) && !files.contains_key(ORACLE_FILE) && !files.contains_key(CMAKE_FILE),
        "um .cpp de funções colide com {DISPATCH_FILE}/{ORACLE_FILE}/{CMAKE_FILE}"
    );

    // 3. dispatch_table.cpp
    let text_len = m.text_size.div_ceil(16);
    st.text_table_len = text_len;
    let mut slots: Vec<Option<u64>> = vec![None; text_len as usize];
    let mut unaligned: Vec<u64> = Vec::new();
    for &a in inp.funcs.keys() {
        if a & 0xF == 0 {
            let i = ((a - m.text_vmaddr) >> 4) as usize;
            ensure!(slots[i].is_none(), "índice {i} da tabela direta repetido");
            slots[i] = Some(a);
            st.aligned += 1;
        } else {
            unaligned.push(a);
        }
    }
    st.unaligned = unaligned.len();
    let mut o = String::with_capacity(inp.funcs.len() * 48 + text_len as usize * 12);
    banner(&mut o, tool, "Tabelas de dispatch (D4): tabela direta para addr&0xF==0, vetor ordenado para desalinhadas.");
    let _ = writeln!(
        o,
        "// binary_sha256={} image_base={:#x} text_vmaddr={:#x} text_size={:#x} funcoes={} imports={} jump_tables={}",
        m.binary_sha256,
        m.image_base,
        m.text_vmaddr,
        m.text_size,
        inp.funcs.len(),
        inp.imports,
        inp.jump_tables.len()
    );
    o.push_str("#include \"sc_recomp.h\"\n\n");
    let _ = writeln!(o, "// Declaracoes das {} funcoes (ordem de endereco).", inp.funcs.len());
    for f in inp.funcs.values() {
        let _ = write!(o, "extern \"C\" void {}(CpuCtx* ctx);", fn_symbol(f.addr));
        if ovs.get(&f.addr).is_some_and(|ov| ov.mode == Mode::Manual) {
            o.push_str(" // manual (src/manual)");
        }
        o.push('\n');
    }
    let _ = writeln!(o, "\nextern const uint64_t g_sc_text_table_len = {text_len};");
    let _ = writeln!(o, "\n// Indice = (addr - {:#x}) >> 4; so funcoes com (addr & 0xF) == 0.", m.text_vmaddr);
    let _ = writeln!(o, "extern const ScFn g_sc_text_table[{text_len}] = {{");
    for (row, chunk) in slots.chunks(TEXT_TABLE_PER_LINE).enumerate() {
        let base = m.text_vmaddr + (row * TEXT_TABLE_PER_LINE * 16) as u64;
        let _ = write!(o, "/* {base:#x} */");
        for s in chunk {
            match s {
                Some(a) => {
                    let _ = write!(o, " {},", fn_symbol(*a));
                }
                None => o.push_str(" nullptr,"),
            }
        }
        o.push('\n');
    }
    o.push_str("};\n");
    let ucount = unaligned.len();
    let _ = writeln!(o, "\n// Funcoes desalinhadas, ordenadas por image_offset = addr - {:#x} (busca binaria).", m.image_base);
    let _ = writeln!(o, "extern const uint32_t g_sc_unaligned_count = {ucount};");
    let _ = writeln!(o, "extern const ScUnalignedEntry g_sc_unaligned_table[{}] = {{", ucount.max(1));
    if unaligned.is_empty() {
        o.push_str("    {0, nullptr}, // sentinela (tabela vazia)\n");
    }
    for a in &unaligned {
        let _ = writeln!(o, "    {{{:#x}ULL, {}}},", a - m.image_base, fn_symbol(*a));
    }
    o.push_str("};\n");
    files.insert(DISPATCH_FILE.to_string(), o);

    // 4. oracle_overrides.cpp — exatamente os `manual`, por image_offset.
    let manual: Vec<(u64, &str)> =
        ovs.iter().filter(|(_, ov)| ov.mode == Mode::Manual).map(|(a, ov)| (*a, ov.reason.as_str())).collect();
    let mut o = String::new();
    banner(&mut o, tool, "Desvios do oraculo (D9) = funcoes `mode = \"manual\"` de overrides.toml (Gate 1(e)).");
    o.push_str("#include \"sc_recomp.h\"\n\n");
    for (a, _) in &manual {
        let _ = writeln!(o, "extern \"C\" void {}(CpuCtx* ctx); // {}", fn_symbol(*a), c_string(&inp.funcs[a].name));
    }
    if !manual.is_empty() {
        o.push('\n');
    }
    let _ = writeln!(o, "extern const uint32_t g_sc_oracle_override_count = {};", manual.len());
    let _ = writeln!(o, "extern const ScOracleOverride g_sc_oracle_overrides[{}] = {{", manual.len().max(1));
    if manual.is_empty() {
        o.push_str("    {0, nullptr, nullptr}, // sentinela (nenhum override manual)\n");
    }
    for (a, reason) in &manual {
        let _ = writeln!(o, "    {{{:#x}ULL, {}, {}}},", a - m.image_base, fn_symbol(*a), c_string(reason));
    }
    o.push_str("};\n");
    files.insert(ORACLE_FILE.to_string(), o);

    // 5. sources.cmake — todos os `.cpp` gerados, em ordem lexicográfica.
    let mut o = String::new();
    let _ = writeln!(o, "# Gerado por `sc-recomp {}` ({}). NAO EDITAR.", tool.cmd(), tool.phase());
    o.push_str("# Uso: include(${SC_RECOMP_DIR}/sources.cmake) -> SC_RECOMP_SOURCES\n");
    o.push_str("set(SC_RECOMP_SOURCES\n");
    for p in files.keys().filter(|p| p.ends_with(".cpp")) {
        let _ = writeln!(o, "  \"${{CMAKE_CURRENT_LIST_DIR}}/{p}\"");
    }
    o.push_str(")\n");
    st.cpp_files = files.keys().filter(|p| p.ends_with(".cpp")).count();
    files.insert(CMAKE_FILE.to_string(), o);

    Ok(st)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_de_string() {
        assert_eq!(c_string("__ZN2SC3FooEv"), "\"__ZN2SC3FooEv\"");
        assert_eq!(c_string("a\"b\\c??=d"), "\"a\\\"b\\\\c\\?\\?=d\"");
        assert_eq!(c_string("x\n\u{e9}1"), "\"x\\012\\303\\2511\"");
    }
}
