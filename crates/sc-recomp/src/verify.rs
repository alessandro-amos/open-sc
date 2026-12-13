//! Verificação independente da árvore gerada: relê o texto dos arquivos (não as estruturas
//! internas do gerador) e confere o contrato de D4 e o Gate 1(e).

use crate::emit::{DISPATCH_FILE, ORACLE_FILE};
use crate::model::Input;
use crate::overrides::{Mode, Overrides};
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Report {
    /// Definições `sc_fn_*` em `src/recomp/**.cpp` (fontes).
    pub defined: usize,
    pub unimplemented: usize,
    pub stub: usize,
    /// Declarações em `dispatch_table.cpp`.
    pub declared: usize,
    pub text_table_len: usize,
    pub text_table_filled: usize,
    /// Entradas desalinhadas encontradas em `g_sc_text_table` (precisa ser 0).
    pub text_table_unaligned: usize,
    pub unaligned_entries: usize,
    pub oracle_overrides: usize,
    /// `emit`: definições com corpo levantado do `x86_64`.
    pub lifted: usize,
    /// `emit`: declarações `extern "C"` de chamados diretos nos fontes (soma por arquivo).
    pub callee_decls: usize,
}

fn parse_sym(s: &str) -> Option<u64> {
    let h = s.strip_prefix("sc_fn_")?;
    let h: String = h.chars().take_while(|c| c.is_ascii_hexdigit()).collect();
    if h.is_empty() || h.chars().any(|c| c.is_ascii_uppercase()) {
        return None;
    }
    u64::from_str_radix(&h, 16).ok()
}

fn parse_hex_ull(s: &str) -> Option<u64> {
    let s = s.trim();
    let h = s.strip_prefix("0x")?.strip_suffix("ULL")?;
    u64::from_str_radix(h, 16).ok()
}

fn parse_decl_value(text: &str, prefix: &str) -> Result<u64> {
    let line = text.lines().find(|l| l.starts_with(prefix)).with_context(|| format!("sem `{prefix}`"))?;
    let v = line[prefix.len()..].trim().trim_end_matches(';').trim();
    v.parse::<u64>().with_context(|| format!("valor inválido em `{line}`"))
}

/// Linhas entre `<header>` (linha que começa com ele) e `};`.
fn array_body<'a>(text: &'a str, header: &str) -> Result<(u64, Vec<&'a str>)> {
    let mut it = text.lines();
    let h = it.by_ref().find(|l| l.starts_with(header)).with_context(|| format!("sem `{header}`"))?;
    let n: u64 = h[header.len()..].split(']').next().unwrap_or("").parse().with_context(|| format!("tamanho em `{h}`"))?;
    let mut body = Vec::new();
    for l in it {
        if l == "};" {
            return Ok((n, body));
        }
        body.push(l);
    }
    bail!("`{header}` sem `}};`")
}

/// Strip de `// ...` no fim da linha (os nomes ficam entre aspas e não contêm `//` fora delas
/// nas linhas de tabela, que não têm strings exceto `reason`, tratado à parte).
fn strip_line_comment(l: &str) -> &str {
    match l.find("//") {
        Some(i) => &l[..i],
        None => l,
    }
}

pub fn verify(files: &BTreeMap<String, String>, inp: &Input, ovs: &Overrides) -> Result<Report> {
    let all: BTreeSet<u64> = inp.funcs.keys().copied().collect();
    let manual: BTreeSet<u64> = ovs.iter().filter(|(_, o)| o.mode == Mode::Manual).map(|(a, _)| *a).collect();
    let stub: BTreeSet<u64> = ovs.iter().filter(|(_, o)| o.mode == Mode::Stub).map(|(a, _)| *a).collect();
    let mut r = Report::default();

    // 1. Definições nos fontes.
    let mut defined = BTreeSet::new();
    for (path, text) in files {
        if !path.ends_with(".cpp") || path == DISPATCH_FILE || path == ORACLE_FILE {
            continue;
        }
        ensure!(text.contains("#include \"sc_recomp.h\"\n"), "{path}: sem #include \"sc_recomp.h\"");
        let lines: Vec<&str> = text.lines().collect();
        for (i, l) in lines.iter().enumerate() {
            let Some(rest) = l.strip_prefix("extern \"C\" void ") else { continue };
            let a = parse_sym(rest).with_context(|| format!("{path}: linha inválida `{l}`"))?;
            let sig = format!("extern \"C\" void sc_fn_{a:x}(CpuCtx* ctx) {{");
            ensure!(l.starts_with(&sig), "{path}: assinatura fora do contrato `{l}`");
            ensure!(defined.insert(a), "{path}: {a:#x} definida mais de uma vez");
            if l.ends_with("{ (void)ctx; }") {
                ensure!(stub.contains(&a), "{path}: {a:#x} com corpo de stub sem `mode = \"stub\"`");
                r.stub += 1;
            } else {
                ensure!(*l == sig, "{path}: corpo inesperado `{l}`");
                let call = format!("    sc_unimplemented_fn(ctx, {a:#x}ULL, \"");
                ensure!(
                    lines.get(i + 1).is_some_and(|n| n.starts_with(&call) && n.ends_with("\");"))
                        && lines.get(i + 2) == Some(&"}"),
                    "{path}: {a:#x} sem corpo sc_unimplemented_fn"
                );
                ensure!(!stub.contains(&a), "{path}: {a:#x} é stub mas chama sc_unimplemented_fn");
                r.unimplemented += 1;
            }
        }
    }
    r.defined = defined.len();
    let expected_defined: BTreeSet<u64> = all.difference(&manual).copied().collect();
    if defined != expected_defined {
        let extra: Vec<String> = defined.difference(&expected_defined).take(10).map(|a| format!("{a:#x}")).collect();
        let miss: Vec<String> = expected_defined.difference(&defined).take(10).map(|a| format!("{a:#x}")).collect();
        bail!("definições em src/recomp ≠ functions − manual; sobrando {extra:?}, faltando {miss:?}");
    }

    verify_tables(files, inp, ovs, &mut r)?;
    Ok(r)
}

/// Passos 2–5 (comuns a `skeleton` e `emit`): `dispatch_table.cpp` (declarações, D4) e
/// `oracle_overrides.cpp` (Gate 1(e)).
pub fn verify_tables(files: &BTreeMap<String, String>, inp: &Input, ovs: &Overrides, r: &mut Report) -> Result<()> {
    let m = &inp.meta;
    let all: BTreeSet<u64> = inp.funcs.keys().copied().collect();
    let manual: BTreeSet<u64> = ovs.iter().filter(|(_, o)| o.mode == Mode::Manual).map(|(a, _)| *a).collect();

    // 2. dispatch_table.cpp: declarações.
    let d = files.get(DISPATCH_FILE).context("sem dispatch_table.cpp")?;
    ensure!(d.contains("#include \"sc_recomp.h\"\n"), "dispatch_table.cpp sem include");
    let mut declared = BTreeSet::new();
    let mut prev = None;
    for l in d.lines() {
        let Some(rest) = l.strip_prefix("extern \"C\" void ") else { continue };
        let a = parse_sym(rest).with_context(|| format!("declaração inválida `{l}`"))?;
        ensure!(
            strip_line_comment(l).trim_end() == format!("extern \"C\" void sc_fn_{a:x}(CpuCtx* ctx);"),
            "declaração fora do contrato `{l}`"
        );
        ensure!(prev.is_none_or(|p| p < a), "declarações fora de ordem em {a:#x}");
        prev = Some(a);
        declared.insert(a);
    }
    r.declared = declared.len();
    ensure!(declared == all, "declarações ({}) ≠ functions ({})", declared.len(), all.len());

    // 3. g_sc_text_table: só alinhadas, índice exato.
    let len = parse_decl_value(d, "extern const uint64_t g_sc_text_table_len = ")?;
    let (n, body) = array_body(d, "extern const ScFn g_sc_text_table[")?;
    ensure!(n == len && len == m.text_size.div_ceil(16), "tamanho da tabela direta {n}/{len}");
    let mut idx: u64 = 0;
    let mut filled = BTreeSet::new();
    for l in body {
        let l = match l.find("*/") {
            Some(i) => &l[i + 2..],
            None => l,
        };
        for tok in l.split(',').map(str::trim).filter(|t| !t.is_empty()) {
            if tok != "nullptr" {
                let a = parse_sym(tok).with_context(|| format!("entrada `{tok}`"))?;
                ensure!(tok == format!("sc_fn_{a:x}"), "entrada `{tok}`");
                if a & 0xF != 0 {
                    r.text_table_unaligned += 1;
                }
                ensure!(
                    a >= m.text_vmaddr && (a - m.text_vmaddr) >> 4 == idx && a & 0xF == 0,
                    "g_sc_text_table[{idx}] = {a:#x} fora do lugar (D4)"
                );
                ensure!(all.contains(&a), "g_sc_text_table[{idx}] = {a:#x} não é função");
                filled.insert(a);
            }
            idx += 1;
        }
    }
    ensure!(idx == len, "g_sc_text_table tem {idx} entradas, declarado {len}");
    r.text_table_len = idx as usize;
    r.text_table_filled = filled.len();
    let aligned: BTreeSet<u64> = all.iter().copied().filter(|a| a & 0xF == 0).collect();
    ensure!(filled == aligned, "tabela direta ({}) ≠ funções alinhadas ({})", filled.len(), aligned.len());

    // 4. g_sc_unaligned_table: exatamente as desalinhadas, ordenadas por image_offset.
    let ucount = parse_decl_value(d, "extern const uint32_t g_sc_unaligned_count = ")?;
    let (un, ubody) = array_body(d, "extern const ScUnalignedEntry g_sc_unaligned_table[")?;
    ensure!(un == ucount.max(1), "g_sc_unaligned_table[{un}] com count {ucount}");
    let mut unal = Vec::new();
    for l in ubody {
        let l = strip_line_comment(l).trim();
        if l == "{0, nullptr}," {
            ensure!(ucount == 0, "sentinela em tabela não vazia");
            continue;
        }
        let inner = l.strip_prefix('{').and_then(|s| s.strip_suffix("},")).with_context(|| format!("linha `{l}`"))?;
        let (off, sym) = inner.split_once(',').with_context(|| format!("linha `{l}`"))?;
        let off = parse_hex_ull(off).with_context(|| format!("offset em `{l}`"))?;
        let a = parse_sym(sym.trim()).with_context(|| format!("símbolo em `{l}`"))?;
        ensure!(m.image_base + off == a, "g_sc_unaligned_table: offset {off:#x} ≠ {a:#x} - image_base");
        ensure!(a & 0xF != 0, "g_sc_unaligned_table: {a:#x} é alinhada");
        unal.push(off);
    }
    ensure!(unal.len() as u64 == ucount, "g_sc_unaligned_table tem {} linhas, count {ucount}", unal.len());
    ensure!(unal.windows(2).all(|w| w[0] < w[1]), "g_sc_unaligned_table fora de ordem");
    let expect_un: Vec<u64> = all.iter().filter(|a| *a & 0xF != 0).map(|a| a - m.image_base).collect();
    ensure!(unal == expect_un, "g_sc_unaligned_table ≠ funções desalinhadas");
    r.unaligned_entries = unal.len();

    // 5. Gate 1(e): oracle_overrides.cpp == conjunto `manual`.
    let o = files.get(ORACLE_FILE).context("sem oracle_overrides.cpp")?;
    let ocount = parse_decl_value(o, "extern const uint32_t g_sc_oracle_override_count = ")?;
    let (on, obody) = array_body(o, "extern const ScOracleOverride g_sc_oracle_overrides[")?;
    ensure!(on == ocount.max(1), "g_sc_oracle_overrides[{on}] com count {ocount}");
    let mut seen = Vec::new();
    for l in obody {
        let l = l.trim();
        if l.starts_with("{0, nullptr, nullptr},") {
            ensure!(ocount == 0, "sentinela em tabela de overrides não vazia");
            continue;
        }
        let inner = l.strip_prefix('{').and_then(|s| s.strip_suffix("},")).with_context(|| format!("linha `{l}`"))?;
        let mut parts = inner.splitn(3, ',');
        let off = parse_hex_ull(parts.next().unwrap_or("")).with_context(|| format!("offset em `{l}`"))?;
        let a = parse_sym(parts.next().unwrap_or("").trim()).with_context(|| format!("símbolo em `{l}`"))?;
        let reason = parts.next().unwrap_or("").trim();
        ensure!(reason.starts_with('"') && reason.ends_with('"'), "reason sem aspas em `{l}`");
        ensure!(m.image_base + off == a, "oracle override: offset {off:#x} ≠ {a:#x} - image_base");
        seen.push(a);
    }
    ensure!(seen.len() as u64 == ocount, "g_sc_oracle_overrides tem {} linhas, count {ocount}", seen.len());
    ensure!(seen.windows(2).all(|w| w[0] < w[1]), "g_sc_oracle_overrides fora de ordem/duplicado");
    let seen_set: BTreeSet<u64> = seen.iter().copied().collect();
    ensure!(seen_set == manual, "Gate 1(e): oracle_overrides.cpp ≠ conjunto manual de overrides.toml");
    for a in &manual {
        ensure!(
            o.contains(&format!("extern \"C\" void sc_fn_{a:x}(CpuCtx* ctx);")),
            "oracle_overrides.cpp sem declaração de {a:#x}"
        );
    }
    r.oracle_overrides = seen.len();
    Ok(())
}

/// Corpo neutro de uma função `mode = "stub"` na árvore do `emit`: devolve 0 e emula o `ret`
/// (o chamador levantado empurrou o endereço de retorno guest, D6).
pub fn emit_stub_line(a: u64) -> String {
    format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{ ctx->rax = 0; ctx->rsp += 8; }}")
}

/// Verificação da árvore do `sc-recomp emit` (relendo o texto): cada fonte inclui
/// `sc_lift_rt.h`; as definições são exatamente `functions − manual`, cada uma uma vez, os
/// `stub` com o corpo neutro e o resto levantado; nenhum `manual` definido; todo `sc_fn_<hex>`
/// usado num fonte está declarado nele antes do primeiro uso, e as declarações estão em ordem de
/// endereço (D1); mais os passos 2–5 de [`verify_tables`].
pub fn verify_emit(files: &BTreeMap<String, String>, inp: &Input, ovs: &Overrides) -> Result<Report> {
    let all: BTreeSet<u64> = inp.funcs.keys().copied().collect();
    let manual: BTreeSet<u64> = ovs.iter().filter(|(_, o)| o.mode == Mode::Manual).map(|(a, _)| *a).collect();
    let stub: BTreeSet<u64> = ovs.iter().filter(|(_, o)| o.mode == Mode::Stub).map(|(a, _)| *a).collect();
    let mut r = Report::default();
    let mut defined = BTreeSet::new();
    for (path, text) in files {
        if !path.ends_with(".cpp") || path == DISPATCH_FILE || path == ORACLE_FILE {
            continue;
        }
        ensure!(text.contains("\n#include \"sc_lift_rt.h\"\n"), "{path}: sem #include \"sc_lift_rt.h\"");
        ensure!(!text.contains("sc_unimplemented_fn"), "{path}: sobrou corpo sc_unimplemented_fn");
        let mut declared = BTreeSet::new();
        let mut prev_decl: Option<u64> = None;
        let mut in_decls = true;
        for l in text.lines() {
            if let Some(rest) = l.strip_prefix("extern \"C\" void ") {
                let a = parse_sym(rest).with_context(|| format!("{path}: linha inválida `{l}`"))?;
                let decl = format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx);");
                if strip_line_comment(l).trim_end() == decl {
                    ensure!(in_decls, "{path}: declaração de {a:#x} fora do bloco de declarações");
                    ensure!(prev_decl.is_none_or(|p| p < a), "{path}: declarações fora de ordem em {a:#x}");
                    prev_decl = Some(a);
                    declared.insert(a);
                    r.callee_decls += 1;
                    continue;
                }
                in_decls = false;
                ensure!(declared.contains(&a), "{path}: {a:#x} definida sem declaração prévia");
                ensure!(!manual.contains(&a), "{path}: {a:#x} é `manual` mas tem definição em src/recomp");
                ensure!(defined.insert(a), "{path}: {a:#x} definida mais de uma vez");
                if stub.contains(&a) {
                    ensure!(*l == emit_stub_line(a), "{path}: stub {a:#x} fora do contrato `{l}`");
                    r.stub += 1;
                } else {
                    ensure!(*l == format!("extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx) {{"), "{path}: assinatura fora do contrato `{l}`");
                    r.lifted += 1;
                }
                continue;
            }
            if l.starts_with("//") {
                continue;
            }
            // Todo `sc_fn_<hex>` referenciado no corpo precisa estar declarado neste arquivo.
            let mut rest = l;
            while let Some(i) = rest.find("sc_fn_") {
                let tail = &rest[i..];
                if let Some(a) = parse_sym(tail) {
                    ensure!(declared.contains(&a), "{path}: {a:#x} usada sem declaração: `{l}`");
                }
                rest = &tail[6..];
            }
        }
    }
    r.defined = defined.len();
    let expected: BTreeSet<u64> = all.difference(&manual).copied().collect();
    if defined != expected {
        let extra: Vec<String> = defined.difference(&expected).take(10).map(|a| format!("{a:#x}")).collect();
        let miss: Vec<String> = expected.difference(&defined).take(10).map(|a| format!("{a:#x}")).collect();
        bail!("definições em src/recomp ≠ functions − manual; sobrando {extra:?}, faltando {miss:?}");
    }
    ensure!(r.stub == stub.len(), "stubs definidos {} ≠ {} em overrides.toml", r.stub, stub.len());
    verify_tables(files, inp, ovs, &mut r)?;
    Ok(r)
}
