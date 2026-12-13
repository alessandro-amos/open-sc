use anyhow::{Result, bail};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!(
        "uso: sc-recomp skeleton [--db out/phase1/symbols.sqlite] [--overrides overrides.toml] [--out src/recomp]\n\
         \n  skeleton  Fase 1: esqueleto C++20 (uma função por função original), dispatch_table.cpp,\n            oracle_overrides.cpp, sources.cmake e tree_sha256.txt; confere Gates 1(d) e 1(e)"
    );
    std::process::exit(2)
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else { usage() };
    if cmd != "skeleton" {
        if cmd == "-h" || cmd == "--help" {
            usage();
        }
        bail!("subcomando desconhecido: {cmd}");
    }
    let mut db = PathBuf::from("out/phase1/symbols.sqlite");
    let mut ov = PathBuf::from("overrides.toml");
    let mut out = PathBuf::from("src/recomp");
    let mut it = args[1..].iter();
    while let Some(a) = it.next() {
        let slot = match a.as_str() {
            "--db" => &mut db,
            "--overrides" => &mut ov,
            "--out" => &mut out,
            "-h" | "--help" => usage(),
            _ => bail!("argumento desconhecido: {a}"),
        };
        *slot = PathBuf::from(it.next().unwrap_or_else(|| usage()));
    }

    let o = sc_recomp::skeleton(&db, &ov, &out)?;
    let s = &o.stats;
    let r = &o.report;
    println!(
        "funções: {} (sc_unimplemented_fn: {}, stub: {}, manual: {})",
        s.functions, s.unimplemented, s.stub, s.manual
    );
    println!(
        "arquivos: {} ({} .cpp = {} fontes + dispatch_table.cpp + oracle_overrides.cpp; sources.cmake; tree_sha256.txt) em {}",
        o.files_written,
        s.cpp_files,
        s.source_files,
        out.display()
    );
    println!(
        "D4 g_sc_text_table: {} entradas, {} preenchidas, {} desalinhadas | g_sc_unaligned_table: {}",
        r.text_table_len, r.text_table_filled, r.text_table_unaligned, r.unaligned_entries
    );
    println!(
        "Gate 1(e) overrides.toml: {} manual em oracle_overrides.cpp = conjunto manual; {} stub; {} definições em src/recomp → PASSOU",
        r.oracle_overrides, r.stub, r.defined
    );
    println!("Gate 1(d) tree_sha256 = {}", o.tree_sha256);
    Ok(())
}
