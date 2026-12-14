//! Nomes legíveis (demangled) das funções, para os comentários das declarações `extern "C"` do
//! topo de cada `.cpp` (`--annotate`/`--typed`) e para o `[[class_file]]` do `--file-layout`.
//!
//! O demangle é o `c++filt` do Xcode (o demangler do próprio toolchain que gerou o binário, o
//! mesmo usado por `sc-analyze types`), numa só execução para todos os nomes. Símbolos C do Mach-O
//! (`_NCONF_dump_fp`) perdem o `_` do prefixo. Determinístico: depende só dos nomes de entrada.

use anyhow::{Context, Result, bail};
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};

/// Demangle de todos os nomes (únicos) numa só execução de `c++filt`: mangled → demangled.
pub fn demangle_all<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<BTreeMap<String, String>> {
    let mut uniq: Vec<&str> = names.into_iter().filter(|s| !s.is_empty() && !s.contains('\n')).collect();
    uniq.sort_unstable();
    uniq.dedup();
    if uniq.is_empty() {
        return Ok(BTreeMap::new());
    }
    let mut child = Command::new("c++filt")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .context("executando c++filt (nomes legíveis das declarações extern \"C\")")?;
    let mut stdin = child.stdin.take().context("stdin do c++filt")?;
    let input: String = uniq.iter().flat_map(|s| [*s, "\n"]).collect();
    let writer = std::thread::spawn(move || stdin.write_all(input.as_bytes()));
    let mut out = String::new();
    child.stdout.take().context("stdout do c++filt")?.read_to_string(&mut out)?;
    writer.join().map_err(|_| anyhow::anyhow!("thread de escrita do c++filt"))??;
    let st = child.wait()?;
    if !st.success() {
        bail!("c++filt saiu com {st}");
    }
    let lines: Vec<&str> = out.lines().collect();
    if lines.len() != uniq.len() {
        bail!("c++filt devolveu {} linhas para {} nomes", lines.len(), uniq.len());
    }
    Ok(uniq.iter().zip(lines).map(|(m, d)| (m.to_string(), d.to_string())).collect())
}

/// Nome legível a partir do mangled e da saída do `c++filt` (sem o `_` de símbolo C do Mach-O).
pub fn readable(mangled: &str, demangled: Option<&str>) -> String {
    match demangled {
        Some(d) if d != mangled && !d.is_empty() => d.to_string(),
        _ => mangled.strip_prefix('_').filter(|r| !r.is_empty()).unwrap_or(mangled).to_string(),
    }
}

/// Texto seguro para um comentário `//` de uma linha (ASCII imprimível, sem `\`, sem `sc_fn_`,
/// no máximo `max` caracteres).
pub fn comment_text(s: &str, max: usize) -> String {
    let mut c = crate::annotate::clean(s);
    if c.len() > max {
        c.truncate(max.saturating_sub(3));
        c.push_str("...");
    }
    c
}

/// Nome curto: a assinatura sem a lista de parâmetros nem qualificadores (`GB::cEcoGame::Update`);
/// para nomes sem `(...)` (símbolos C), o próprio nome.
pub fn short(sig: &str) -> &str {
    let s = crate::layout::strip_thunk(sig);
    match crate::typed::native::param_open(s) {
        Some(i) if i > 0 => s[..i].trim_end(),
        _ => s,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readable_e_short() {
        assert_eq!(readable("_NCONF_dump_fp", Some("_NCONF_dump_fp")), "NCONF_dump_fp");
        assert_eq!(readable("sub_1004753e2", None), "sub_1004753e2");
        assert_eq!(readable("__ZN2GB4cFoo3RunEv", Some("GB::cFoo::Run()")), "GB::cFoo::Run()");
        assert_eq!(short("GB::cFoo::Run(int, char const*) const"), "GB::cFoo::Run");
        assert_eq!(short("non-virtual thunk to SC::cTest::~cTest()"), "SC::cTest::~cTest");
        assert_eq!(short("eastl::basic_string<char, eastl::allocator>::c_str() const"), "eastl::basic_string<char, eastl::allocator>::c_str");
        assert_eq!(short("NCONF_dump_fp"), "NCONF_dump_fp");
        assert_eq!(comment_text("a\\b sc_fn_1 \u{e9}", 140), "a?b sc_fn?1 ?");
        assert_eq!(comment_text(&"x".repeat(10), 8), "xxxxx...");
    }

    #[test]
    fn demangle_com_cxxfilt() {
        // c++filt existe no macOS (Xcode CLT); sem ele o teste não tem o que provar.
        if Command::new("c++filt").arg("--version").stdout(Stdio::null()).stderr(Stdio::null()).status().is_err() {
            eprintln!("c++filt ausente: teste ignorado");
            return;
        }
        let m = demangle_all(["__ZN2GB14cEcoGameEffectD0Ev", "_main", "__ZN2GB14cEcoGameEffectD0Ev"]).unwrap();
        assert_eq!(m.len(), 2);
        assert_eq!(m["__ZN2GB14cEcoGameEffectD0Ev"], "GB::cEcoGameEffect::~cEcoGameEffect()");
        assert_eq!(readable("_main", m.get("_main").map(String::as_str)), "main");
    }
}
