//! Compilação de conferência do C++ gerado com o clang do host (mesmas flags do runtime, D2).

use anyhow::{Context, Result, bail};
use std::path::Path;
use std::process::Command;

/// Flags obrigatórias do código levantado.
pub const CXXFLAGS: &[&str] = &[
    "-std=c++20",
    "-O3",
    "-fno-strict-aliasing",
    "-fwrapv",
    "-ffp-contract=off",
    "-Wall",
    "-Wextra",
    "-Wpedantic",
    "-Werror",
];

/// `clang++ CXXFLAGS -I<include> <extra> -c src -o obj`. Erro traz o stderr (até 8 KB).
pub fn compile_object(clang: &str, include: &Path, src: &Path, obj: &Path, extra: &[&str]) -> Result<()> {
    let out = Command::new(clang)
        .args(CXXFLAGS)
        .arg(format!("-I{}", include.display()))
        .args(extra)
        .arg("-c")
        .arg(src)
        .arg("-o")
        .arg(obj)
        .output()
        .with_context(|| format!("executando {clang}"))?;
    if !out.status.success() {
        let mut e = String::from_utf8_lossy(&out.stderr).into_owned();
        if e.len() > 8192 {
            let mut cut = 8192;
            while !e.is_char_boundary(cut) {
                cut -= 1;
            }
            e.truncate(cut);
            e.push_str("\n[...]");
        }
        bail!("{clang} falhou em {} ({}):\n{e}", src.display(), extra.join(" "));
    }
    Ok(())
}
