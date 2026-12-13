//! `sc-recomp` — gerador determinístico de `src/recomp/**.cpp` (Fase 1: esqueleto C++20;
//! Fase 2: lifter `x86_64` → C++20 em [`lift`]).
//!
//! Determinismo (D1): entrada lida com `ORDER BY` para `BTreeMap`, saída ordenada por endereço /
//! caminho, nenhum `HashMap`, nenhuma data/hora/caminho do host no texto gerado. Duas gerações
//! têm o mesmo `tree_sha256` (Gate 1(d)).

pub mod db;
pub mod emit;
pub mod lift;
pub mod model;
pub mod overrides;
pub mod paths;
pub mod tree;
pub mod verify;

use anyhow::Result;
use std::path::Path;

pub struct SkeletonOutput {
    pub stats: emit::Stats,
    pub report: verify::Report,
    pub tree_sha256: String,
    /// Arquivos escritos (inclui `tree_sha256.txt`).
    pub files_written: usize,
}

/// Gera em memória e verifica (sem tocar o disco).
pub fn generate_checked(
    inp: &model::Input,
    ovs_list: &[overrides::FunctionOv],
) -> Result<(emit::Generated, verify::Report, overrides::Overrides)> {
    let ovs = overrides::validate(ovs_list, &inp.funcs)?;
    let g = emit::generate(inp, &ovs)?;
    let r = verify::verify(&g.files, inp, &ovs)?;
    Ok((g, r, ovs))
}

/// `sc-recomp skeleton`: lê, gera, verifica, grava em `out` (substituindo a geração anterior),
/// relê do disco e confere de novo (Gates 1(d) e 1(e)).
pub fn skeleton(db_path: &Path, overrides_path: &Path, out: &Path) -> Result<SkeletonOutput> {
    let inp = db::load(db_path)?;
    let ovs_list = overrides::load(overrides_path)?;
    let (g, _, ovs) = generate_checked(&inp, &ovs_list)?;
    let tree_sha256 = tree::write_tree(out, &g.files)?;

    // Reverificação a partir do disco: o que o CMake vai compilar é o que foi conferido.
    let disk = tree::read_tree(out)?;
    let mut back = std::collections::BTreeMap::new();
    for (p, c) in &disk {
        if p != tree::HASH_FILE {
            back.insert(p.clone(), String::from_utf8(c.clone())?);
        }
    }
    anyhow::ensure!(back == g.files, "conteúdo relido de {} difere do gerado", out.display());
    let report = verify::verify(&back, &inp, &ovs)?;
    let (h, _) = tree::hash_dir(out)?;
    anyhow::ensure!(h == tree_sha256 && tree::read_hash_file(out)? == h, "tree_sha256 inconsistente");
    Ok(SkeletonOutput { stats: g.stats, report, tree_sha256, files_written: disk.len() })
}
