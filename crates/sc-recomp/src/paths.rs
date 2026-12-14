//! Normalização determinística do caminho original (`SO`) para um caminho relativo dentro de
//! `src/recomp/`.
//!
//! Regras (em ordem):
//! 1. `source_path` vazio (função sem `SO`) → `<module>/_no_source.cpp`.
//! 2. Prefixos de build conhecidos da EA/Aspyr/Audiokinetic/Apple são removidos
//!    (`…/SimCity5/Port/` → raiz, `…/wwise_v2012.1/` → `Wwise/`, `…/Sources/arclite/` →
//!    `Apple/arclite/`); fora deles, tudo depois do último componente `/Port/`.
//! 3. `.` e `..` são resolvidos lexicamente (`Mac/../Common/x.cpp` → `Common/x.cpp`). Se `..`
//!    escapar da raiz, ou o prefixo for desconhecido → `<module>/_external/<arquivo>`.
//! 4. Cada componente vira `[A-Za-z0-9._+-]` (o resto → `_`), sem `.` inicial nem nome
//!    reservado do Windows; um caminho de um só componente vai para dentro de `<module>/`.
//! 5. O arquivo termina sempre em `.cpp`: `x.cpp` fica, `x.c` → `x.c.cpp`, `x.mm` → `x.mm.cpp`
//!    (sem colisão entre `x.c` e `x.cpp`).
//!
//! Depois, [`canonicalize`] resolve colisões em sistemas de arquivos que ignoram caixa (APFS
//! padrão): diretórios que diferem só na caixa usam a grafia que vem primeiro na ordem
//! lexicográfica, e arquivos que colidem recebem sufixo `__caseN`.

use std::collections::{BTreeMap, BTreeSet};

const PREFIXES: &[(&str, &str)] = &[
    ("/Volumes/Workspace 01/SimCity5/SimCity5/Port/", ""),
    ("/Volumes/DATA/build/Wwise/wwise_v2012.1/", "Wwise/"),
    ("/Library/Caches/com.apple.xbs/Sources/arclite/", "Apple/arclite/"),
];

/// Nomes de arquivos auxiliares na raiz de `src/recomp/` (nunca colidem com fontes, que sempre
/// têm pelo menos um diretório).
pub const ROOT_FILES: &[&str] = &["dispatch_table.cpp", "oracle_overrides.cpp", "sources.cmake", "tree_sha256.txt"];

fn sanitize_component(c: &str) -> String {
    let mut s: String = c
        .chars()
        .map(|ch| if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '+') { ch } else { '_' })
        .collect();
    if s.is_empty() {
        s.push('_');
    }
    if s.starts_with('.') {
        s.replace_range(0..1, "_");
    }
    let stem = s.split('.').next().unwrap_or("").to_ascii_uppercase();
    let reserved = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem.len() == 4
            && stem.as_bytes()[3].is_ascii_digit());
    if reserved {
        s.insert(0, '_');
    }
    s
}

/// Resolve `.`/`..` lexicamente; `None` se `..` escapar da raiz ou não sobrar nada.
fn resolve(rel: &str) -> Option<Vec<String>> {
    let mut out: Vec<String> = Vec::new();
    for c in rel.split(['/', '\\']) {
        match c {
            "" | "." => {}
            ".." => {
                out.pop()?;
            }
            c => out.push(c.to_string()),
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

fn module_components(module: &str) -> Vec<String> {
    match resolve(module) {
        Some(v) => v.iter().map(|c| sanitize_component(c)).collect(),
        None => vec!["_unknown".to_string()],
    }
}

/// Diretório (`/`) de um módulo (`GlassBox/GBLib`), com as mesmas regras de componente.
pub fn module_dir(module: &str) -> String {
    module_components(module).join("/")
}

fn with_cpp(name: String) -> String {
    if name.ends_with(".cpp") { name } else { format!("{name}.cpp") }
}

/// Caminho relativo (separador `/`) do `.cpp` gerado para uma função.
pub fn normalize_source(source_path: &str, module: &str) -> String {
    let mut comps = module_components(module);
    if source_path.is_empty() {
        comps.push("_no_source.cpp".to_string());
        return comps.join("/");
    }
    let rel = PREFIXES
        .iter()
        .find_map(|(p, r)| source_path.strip_prefix(p).map(|rest| format!("{r}{rest}")))
        .or_else(|| source_path.rfind("/Port/").map(|i| source_path[i + "/Port/".len()..].to_string()));
    match rel.as_deref().and_then(resolve) {
        Some(v) => {
            let v: Vec<String> = v.iter().map(|c| sanitize_component(c)).collect();
            if v.len() >= 2 {
                comps = v;
            } else {
                comps.extend(v);
            }
        }
        None => {
            let base = source_path.rsplit(['/', '\\']).find(|c| !c.is_empty() && *c != "." && *c != "..");
            comps.push("_external".to_string());
            comps.push(sanitize_component(base.unwrap_or("_unnamed")));
        }
    }
    let last = comps.pop().unwrap_or_default();
    comps.push(with_cpp(last));
    comps.join("/")
}

/// Mapa caminho normalizado → caminho final, seguro em sistema de arquivos sem distinção de
/// caixa. Determinístico: depende só do conjunto de entrada (processado em ordem).
pub fn canonicalize(paths: &BTreeSet<String>) -> BTreeMap<String, String> {
    let mut dirs: BTreeMap<String, String> = BTreeMap::new(); // dir minúsculo → grafia canônica
    let mut files: BTreeSet<String> = ROOT_FILES.iter().map(|f| f.to_ascii_lowercase()).collect();
    let mut out = BTreeMap::new();
    for p in paths {
        let comps: Vec<&str> = p.split('/').collect();
        let (last, dir_comps) = comps.split_last().expect("caminho não vazio");
        let mut cur = String::new();
        for c in dir_comps {
            let cand = if cur.is_empty() { (*c).to_string() } else { format!("{cur}/{c}") };
            cur = dirs.entry(cand.to_ascii_lowercase()).or_insert(cand).clone();
        }
        let mut file = if cur.is_empty() { (*last).to_string() } else { format!("{cur}/{last}") };
        if files.contains(&file.to_ascii_lowercase()) {
            let stem = file.strip_suffix(".cpp").unwrap_or(&file).to_string();
            let mut k = 2;
            while files.contains(&format!("{stem}__case{k}.cpp").to_ascii_lowercase()) {
                k += 1;
            }
            file = format!("{stem}__case{k}.cpp");
        }
        files.insert(file.to_ascii_lowercase());
        out.insert(p.clone(), file);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefixos_conhecidos() {
        assert_eq!(
            normalize_source(
                "/Volumes/Workspace 01/SimCity5/SimCity5/Port/SimCity/SCUI/source/SCLayerManager.cpp",
                "SimCity/SCUI"
            ),
            "SimCity/SCUI/source/SCLayerManager.cpp"
        );
        assert_eq!(
            normalize_source(
                "/Volumes/Workspace 01/SimCity5/SimCity5/Port/Core/OpenSSL/buildSC.1.0.2t/crypto/asn1/asn_pack.c",
                "Core/OpenSSL"
            ),
            "Core/OpenSSL/buildSC.1.0.2t/crypto/asn1/asn_pack.c.cpp"
        );
        assert_eq!(
            normalize_source(
                "/Volumes/DATA/build/Wwise/wwise_v2012.1/SDK/source/SoundEngine/AkAudiolib/Mac/../Common/AkAudioLib.cpp",
                "Wwise/SDK"
            ),
            "Wwise/SDK/source/SoundEngine/AkAudiolib/Common/AkAudioLib.cpp"
        );
        assert_eq!(
            normalize_source("/Library/Caches/com.apple.xbs/Sources/arclite/arclite-76/source/arclite.mm", "Apple/arclite"),
            "Apple/arclite/arclite-76/source/arclite.mm.cpp"
        );
        // Prefixo genérico: último `/Port/`.
        assert_eq!(normalize_source("/X/Port/GlassBox/GBLib/source/a.cpp", "GlassBox/GBLib"), "GlassBox/GBLib/source/a.cpp");
    }

    #[test]
    fn sem_so_e_casos_degenerados() {
        assert_eq!(normalize_source("", "GlassBox/GBLib"), "GlassBox/GBLib/_no_source.cpp");
        assert_eq!(normalize_source("", ""), "_unknown/_no_source.cpp");
        // `..` que escapa da raiz e prefixo desconhecido → _external/<arquivo>.
        assert_eq!(
            normalize_source("/Volumes/Workspace 01/SimCity5/SimCity5/Port/../../etc/x.cpp", "Core/UTFApp"),
            "Core/UTFApp/_external/x.cpp"
        );
        assert_eq!(normalize_source("/tmp/weird dir/a b.c", "Core/LZMA"), "Core/LZMA/_external/a_b.c.cpp");
        // Um componente só → dentro do módulo.
        assert_eq!(normalize_source("/Volumes/Workspace 01/SimCity5/SimCity5/Port/x.cpp", "Spark/RW"), "Spark/RW/x.cpp");
        // Caracteres inválidos, `.` inicial, nome reservado do Windows.
        assert_eq!(
            normalize_source("/a/Port/Core/My Dir/.hidden/con.c", "Core/X"),
            "Core/My_Dir/_hidden/_con.c.cpp"
        );
        for p in [
            normalize_source("/a/Port/../../../x", "M"),
            normalize_source("/a/Port/A/./B/../C/d:e*f?.cpp", "M"),
        ] {
            assert!(!p.split('/').any(|c| c == ".." || c == "." || c.is_empty()), "{p}");
            assert!(p.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-/".contains(&b)), "{p}");
            assert!(p.ends_with(".cpp"));
        }
    }

    #[test]
    fn colisao_de_caixa() {
        let set: BTreeSet<String> =
            ["A/Source/x.cpp", "A/source/X.cpp", "A/source/y.cpp", "B/dispatch_table.cpp"].iter().map(|s| s.to_string()).collect();
        let m = canonicalize(&set);
        assert_eq!(m["A/Source/x.cpp"], "A/Source/x.cpp");
        assert_eq!(m["A/source/X.cpp"], "A/Source/X__case2.cpp");
        assert_eq!(m["A/source/y.cpp"], "A/Source/y.cpp");
        assert_eq!(m["B/dispatch_table.cpp"], "B/dispatch_table.cpp");
        let lower: BTreeSet<String> = m.values().map(|v| v.to_ascii_lowercase()).collect();
        assert_eq!(lower.len(), m.len());
    }
}
