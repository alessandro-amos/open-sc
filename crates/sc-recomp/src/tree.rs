//! Escrita da árvore gerada e hash canônico (Gate 1(d)).
//!
//! Hash canônico: SHA-256 da listagem no formato do `sha256sum`/`shasum -a 256`
//! (`<sha256 hex>  <caminho relativo>\n`), uma linha por arquivo, ordenada pelos bytes do caminho
//! relativo (separador `/`), excluindo o próprio `tree_sha256.txt`. Conferível com:
//!
//! ```sh
//! cd src/recomp && find . -type f ! -name tree_sha256.txt | sed 's|^\./||' | LC_ALL=C sort \
//!   | xargs shasum -a 256 | shasum -a 256
//! ```

use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

pub const HASH_FILE: &str = "tree_sha256.txt";
const HASH_FILE_MAGIC: &str = "# sc-recomp tree_sha256";

pub fn hex_sha256(b: &[u8]) -> String {
    let d = Sha256::digest(b);
    let mut s = String::with_capacity(64);
    for x in d.iter() {
        s.push_str(&format!("{x:02x}"));
    }
    s
}

/// Hash canônico a partir de pares (caminho relativo, sha256 do arquivo).
pub fn tree_hash<'a>(entries: impl IntoIterator<Item = (&'a str, &'a str)>) -> String {
    let mut sorted: Vec<(&str, &str)> = entries.into_iter().filter(|(p, _)| *p != HASH_FILE).collect();
    sorted.sort_unstable_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut h = Sha256::new();
    for (p, fh) in sorted {
        h.update(fh.as_bytes());
        h.update(b"  ");
        h.update(p.as_bytes());
        h.update(b"\n");
    }
    h.finalize().iter().map(|x| format!("{x:02x}")).collect()
}

/// sha256 de cada arquivo da árvore em memória.
pub fn file_hashes(files: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    file_hashes_jobs(files, crate::par::default_jobs())
}

/// [`file_hashes`] em `jobs` threads (mesmo resultado).
pub fn file_hashes_jobs(files: &BTreeMap<String, String>, jobs: usize) -> BTreeMap<String, String> {
    let v: Vec<(&String, &String)> = files.iter().collect();
    let h = crate::par::map(&v, jobs, |(_, c)| hex_sha256(c.as_bytes()));
    v.iter().zip(h).map(|((p, _), h)| ((*p).clone(), h)).collect()
}

/// Lista recursiva de arquivos (caminho relativo com `/` → conteúdo), em ordem.
pub fn read_tree(root: &Path) -> Result<BTreeMap<String, Vec<u8>>> {
    fn walk(root: &Path, dir: &Path, out: &mut BTreeMap<String, Vec<u8>>) -> Result<()> {
        let mut entries: Vec<_> = std::fs::read_dir(dir)
            .with_context(|| format!("listando {}", dir.display()))?
            .collect::<std::io::Result<Vec<_>>>()?;
        entries.sort_by_key(|e| e.file_name());
        for e in entries {
            let p = e.path();
            let ft = e.file_type()?;
            if ft.is_dir() {
                walk(root, &p, out)?;
            } else if ft.is_file() {
                let rel = p.strip_prefix(root)?.to_str().context("caminho não UTF-8")?.replace('\\', "/");
                out.insert(rel, std::fs::read(&p)?);
            } else {
                bail!("entrada inesperada (nem arquivo nem diretório): {}", p.display());
            }
        }
        Ok(())
    }
    let mut out = BTreeMap::new();
    walk(root, root, &mut out)?;
    Ok(out)
}

/// Hash canônico recalculado a partir do disco.
pub fn hash_dir(root: &Path) -> Result<(String, usize)> {
    hash_dir_jobs(root, crate::par::default_jobs())
}

/// [`hash_dir`] lendo e calculando em `jobs` threads (mesmo resultado).
pub fn hash_dir_jobs(root: &Path, jobs: usize) -> Result<(String, usize)> {
    let mut paths = Vec::new();
    list_files(root, root, &mut paths)?;
    paths.retain(|(rel, _)| rel != HASH_FILE);
    let hs = crate::par::map(&paths, jobs, |(_, p)| {
        std::fs::read(p).map(|c| hex_sha256(&c)).with_context(|| format!("lendo {}", p.display()))
    });
    let mut hashes = BTreeMap::new();
    for ((rel, _), h) in paths.iter().zip(hs) {
        hashes.insert(rel.clone(), h?);
    }
    Ok((tree_hash(hashes.iter().map(|(p, h)| (p.as_str(), h.as_str()))), hashes.len()))
}

/// Arquivos sob `dir` (caminho relativo a `root` com `/`, caminho completo), em ordem.
fn list_files(root: &Path, dir: &Path, out: &mut Vec<(String, PathBuf)>) -> Result<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("listando {}", dir.display()))?
        .collect::<std::io::Result<Vec<_>>>()?;
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let p = e.path();
        let ft = e.file_type()?;
        if ft.is_dir() {
            list_files(root, &p, out)?;
        } else if ft.is_file() {
            let rel = p.strip_prefix(root)?.to_str().context("caminho não UTF-8")?.replace('\\', "/");
            out.push((rel, p));
        } else {
            bail!("entrada inesperada (nem arquivo nem diretório): {}", p.display());
        }
    }
    Ok(())
}

/// Lê o hash gravado em `tree_sha256.txt`.
pub fn read_hash_file(root: &Path) -> Result<String> {
    let s = std::fs::read_to_string(root.join(HASH_FILE))?;
    s.lines()
        .find(|l| !l.starts_with('#') && !l.trim().is_empty())
        .map(|l| l.split_whitespace().next().unwrap_or("").to_string())
        .context("tree_sha256.txt sem hash")
}

fn is_ours(dir: &Path) -> bool {
    std::fs::read_to_string(dir.join(HASH_FILE)).is_ok_and(|s| s.starts_with(HASH_FILE_MAGIC))
}

fn is_empty_dir(dir: &Path) -> Result<bool> {
    Ok(std::fs::read_dir(dir)?.next().is_none())
}

/// Grava a árvore em `out`, substituindo por completo uma geração anterior (nenhum arquivo
/// velho sobrevive). Por segurança, só apaga `out` se estiver vazio ou tiver o
/// `tree_sha256.txt` escrito pelo sc-recomp. Gera num diretório irmão temporário e troca no fim.
/// Devolve o hash canônico (recalculado do disco e conferido contra o da memória).
pub fn write_tree(out: &Path, files: &BTreeMap<String, String>) -> Result<String> {
    write_tree_jobs(out, files, crate::par::default_jobs())
}

/// [`write_tree`] gravando e calculando hashes em `jobs` threads (mesma árvore, mesmo hash).
pub fn write_tree_jobs(out: &Path, files: &BTreeMap<String, String>, jobs: usize) -> Result<String> {
    let name = out.file_name().and_then(|n| n.to_str()).context("--out sem nome de diretório")?;
    let parent = match out.parent() {
        Some(p) if !p.as_os_str().is_empty() => p.to_path_buf(),
        _ => PathBuf::from("."),
    };
    if out.exists() {
        ensure!(out.is_dir(), "{} existe e não é diretório", out.display());
        if !is_empty_dir(out)? && !is_ours(out) {
            bail!(
                "{} não está vazio e não foi gerado pelo sc-recomp (sem {HASH_FILE}); recusando apagar",
                out.display()
            );
        }
    }
    std::fs::create_dir_all(&parent)?;
    let tmp = parent.join(format!(".{name}.sc-recomp-tmp"));
    if tmp.exists() {
        std::fs::remove_dir_all(&tmp)?;
    }
    std::fs::create_dir_all(&tmp)?;
    let mut dirs = std::collections::BTreeSet::new();
    for rel in files.keys() {
        ensure!(
            !rel.starts_with('/') && !rel.split('/').any(|c| c.is_empty() || c == "." || c == ".."),
            "caminho gerado inválido: {rel}"
        );
        if let Some(d) = tmp.join(rel).parent() {
            dirs.insert(d.to_path_buf());
        }
    }
    for d in &dirs {
        std::fs::create_dir_all(d)?;
    }
    let entries: Vec<(&String, &String)> = files.iter().collect();
    for r in crate::par::map(&entries, jobs, |(rel, content)| {
        let p = tmp.join(rel);
        std::fs::write(&p, content.as_bytes()).with_context(|| format!("gravando {}", p.display()))
    }) {
        r?;
    }
    let mem_hashes = file_hashes_jobs(files, jobs);
    let mem = tree_hash(mem_hashes.iter().map(|(p, h)| (p.as_str(), h.as_str())));
    let (disk, n) = hash_dir_jobs(&tmp, jobs)?;
    ensure!(
        disk == mem && n == files.len(),
        "hash do disco ({disk}, {n} arquivos) difere do da memória ({mem}, {} arquivos) — FS sem distinção de caixa?",
        files.len()
    );
    let body = format!(
        "{HASH_FILE_MAGIC} (Gate 1(d)) - {n} arquivos; formato: sha256 da listagem `sha256  caminho` em ordem de bytes do caminho, sem este arquivo\n{mem}\n"
    );
    std::fs::write(tmp.join(HASH_FILE), body)?;
    if out.exists() {
        std::fs::remove_dir_all(out).with_context(|| format!("apagando {}", out.display()))?;
    }
    std::fs::rename(&tmp, out).with_context(|| format!("renomeando {} → {}", tmp.display(), out.display()))?;
    Ok(mem)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_canonico_independe_da_ordem() {
        let a = tree_hash([("b/x.cpp", "11"), ("a.cpp", "22")]);
        let b = tree_hash([("a.cpp", "22"), ("b/x.cpp", "11"), (HASH_FILE, "33")]);
        assert_eq!(a, b);
        // sha256("22  a.cpp\n11  b/x.cpp\n")
        assert_eq!(a, hex_sha256(b"22  a.cpp\n11  b/x.cpp\n"));
    }
}
