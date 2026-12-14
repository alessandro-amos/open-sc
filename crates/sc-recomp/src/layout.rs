//! `sc-recomp emit --file-layout metadata/file_layout.toml`: caminho reconstruído para as funções
//! **sem `source_path`** (sem `N_SO`/`N_OSO` no binário), que sem a opção vão para
//! `<module>/_no_source.cpp` ([`crate::paths::normalize_source`]).
//!
//! Regras (só para funções com `source_path` vazio; as demais mantêm o caminho exato do `SO`):
//! 1. `[[tu_range]]`: mesmo `module` e `addr_start <= addr <= addr_end` (inclusivo). Prioridade
//!    máxima. As faixas de um módulo não podem se sobrepor.
//! 2. `[[class_file]]`: mesmo `module` e o nome legível (demangled, sem `non-virtual thunk to `
//!    e afins) começa por `class + "::"`; vale a classe mais longa.
//! 3. Sem regra → `<module>/_no_source.cpp` (como sem a opção).
//!
//! `target` é o caminho final relativo a `src/recomp/` (o mesmo que `normalize_source` gera a
//! partir de `original_source`, conferido aqui quando `original_source` existe). Em cada faixa,
//! `functions`/`first`/`last` (opcionais) são conferidos contra `symbols.sqlite` por [`FileLayout::check`].
//!
//! Sem dependências novas: `toml` + `serde` (já usados por `overrides.toml`).

use crate::model::Func;
use crate::paths;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::collections::BTreeMap;
use std::path::Path;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRange {
    module: String,
    addr_start: String,
    addr_end: String,
    target: String,
    functions: Option<usize>,
    first: Option<String>,
    last: Option<String>,
    original_source: Option<String>,
    confidence: Option<String>,
    #[allow(dead_code)]
    evidence: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawClass {
    module: String,
    class: String,
    target: String,
    confidence: Option<String>,
    #[allow(dead_code)]
    evidence: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFile {
    version: u32,
    #[serde(default)]
    tu_range: Vec<RawRange>,
    #[serde(default)]
    class_file: Vec<RawClass>,
}

/// Uma faixa contígua de funções órfãs = uma TU.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TuRange {
    pub module: String,
    pub lo: u64,
    pub hi: u64,
    pub target: String,
    pub functions: Option<usize>,
    pub first: Option<String>,
    pub last: Option<String>,
    pub original_source: Option<String>,
    pub confidence: String,
}

/// Classe → arquivo (fallback para órfãs fora de qualquer faixa).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassFile {
    pub module: String,
    pub class: String,
    pub target: String,
    pub confidence: String,
}

/// Regra que decidiu o caminho de uma função órfã.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rule<'a> {
    Range(&'a TuRange),
    Class(&'a ClassFile),
}

impl Rule<'_> {
    pub fn target(&self) -> &str {
        match self {
            Rule::Range(r) => &r.target,
            Rule::Class(c) => &c.target,
        }
    }
    /// Nota curta para o cabeçalho `// Origem:` do arquivo gerado.
    pub fn note(&self) -> String {
        match self {
            Rule::Range(r) => format!(
                "[[tu_range]] {:#x}-{:#x}{}, confidence {}",
                r.lo,
                r.hi,
                r.original_source.as_deref().map(|s| format!(" = {}", crate::emit::c_string(s))).unwrap_or_default(),
                r.confidence
            ),
            Rule::Class(c) => format!("[[class_file]] {}, confidence {}", c.class, c.confidence),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileLayout {
    /// Por módulo, ordenadas por `lo`, sem sobreposição.
    pub ranges: BTreeMap<String, Vec<TuRange>>,
    pub classes: Vec<ClassFile>,
}

/// Contagens da aplicação do layout (para o log do `emit`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LayoutStats {
    pub orphans: usize,
    pub by_range: usize,
    pub by_class: usize,
    pub unresolved: usize,
    /// Caminhos de destino distintos.
    pub targets: usize,
}

fn parse_hex(s: &str, what: &str) -> Result<u64> {
    let h = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")).with_context(|| format!("{what} {s:?}: esperado 0x..."))?;
    u64::from_str_radix(h, 16).with_context(|| format!("{what} {s:?}"))
}

/// `target` precisa ser um caminho relativo já normalizado (componentes `[A-Za-z0-9._+-]`,
/// terminado em `.cpp`, com diretório), como os que `normalize_source` gera.
fn check_target(t: &str) -> Result<()> {
    ensure!(t.ends_with(".cpp"), "target {t:?} não termina em .cpp");
    ensure!(!t.starts_with('/') && t.contains('/'), "target {t:?} precisa ser relativo e ter diretório");
    ensure!(
        t.split('/').all(|c| !c.is_empty() && c != "." && c != ".." && !c.starts_with('.')),
        "target {t:?} tem componente inválido"
    );
    ensure!(t.bytes().all(|b| b.is_ascii_alphanumeric() || b"._+-/".contains(&b)), "target {t:?} tem caractere fora de [A-Za-z0-9._+-/]");
    ensure!(t != "_no_source.cpp" && !t.ends_with("/_no_source.cpp"), "target {t:?} é o próprio _no_source.cpp");
    Ok(())
}

/// Tira `non-virtual thunk to `, `virtual thunk to `, `covariant return thunk to ` do nome legível.
pub fn strip_thunk(s: &str) -> &str {
    let mut s = s;
    loop {
        let t = ["non-virtual thunk to ", "virtual thunk to ", "covariant return thunk to "].iter().find_map(|p| s.strip_prefix(p));
        match t {
            Some(r) => s = r,
            None => return s,
        }
    }
}

impl FileLayout {
    pub fn parse(text: &str) -> Result<FileLayout> {
        let raw: RawFile = toml::from_str(text).context("interpretando file_layout.toml")?;
        ensure!(raw.version == 1, "file_layout.toml: version {} (esperado 1)", raw.version);
        let mut ranges: BTreeMap<String, Vec<TuRange>> = BTreeMap::new();
        for (i, r) in raw.tu_range.into_iter().enumerate() {
            let ctx = || format!("[[tu_range]] #{} ({})", i + 1, r.target);
            let lo = parse_hex(&r.addr_start, "addr_start").with_context(ctx)?;
            let hi = parse_hex(&r.addr_end, "addr_end").with_context(ctx)?;
            ensure!(lo <= hi, "{}: addr_start {lo:#x} > addr_end {hi:#x}", ctx());
            check_target(&r.target).with_context(ctx)?;
            if let Some(src) = &r.original_source {
                let n = paths::normalize_source(src, &r.module);
                ensure!(n == r.target, "{}: original_source normaliza para {n:?}, não para o target", ctx());
            }
            ranges.entry(r.module.clone()).or_default().push(TuRange {
                module: r.module,
                lo,
                hi,
                target: r.target,
                functions: r.functions,
                first: r.first,
                last: r.last,
                original_source: r.original_source,
                confidence: r.confidence.unwrap_or_else(|| "?".into()),
            });
        }
        for (m, v) in ranges.iter_mut() {
            v.sort_by_key(|r| (r.lo, r.hi));
            for w in v.windows(2) {
                if w[1].lo <= w[0].hi {
                    bail!("[[tu_range]] de {m:?} se sobrepõem: {:#x}-{:#x} ({}) e {:#x}-{:#x} ({})", w[0].lo, w[0].hi, w[0].target, w[1].lo, w[1].hi, w[1].target);
                }
            }
        }
        let mut classes = Vec::new();
        let mut seen: BTreeMap<(String, String), String> = BTreeMap::new();
        for (i, c) in raw.class_file.into_iter().enumerate() {
            check_target(&c.target).with_context(|| format!("[[class_file]] #{} ({})", i + 1, c.class))?;
            ensure!(!c.class.is_empty() && !c.class.ends_with("::"), "[[class_file]] #{}: class {:?} inválida", i + 1, c.class);
            if let Some(t) = seen.insert((c.module.clone(), c.class.clone()), c.target.clone()) {
                ensure!(t == c.target, "[[class_file]] {} em {}: dois targets ({t} e {})", c.class, c.module, c.target);
                continue;
            }
            classes.push(ClassFile { module: c.module, class: c.class, target: c.target, confidence: c.confidence.unwrap_or_else(|| "?".into()) });
        }
        Ok(FileLayout { ranges, classes })
    }

    pub fn load(path: &Path) -> Result<FileLayout> {
        let t = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
        FileLayout::parse(&t).with_context(|| path.display().to_string())
    }

    /// Regra para uma função órfã (`source_path` vazio) do `module` em `addr`; `readable` é o
    /// nome demangled (para `[[class_file]]`). `None` para funções com `source_path`.
    pub fn resolve<'a>(&'a self, f: &Func, readable: Option<&str>) -> Option<Rule<'a>> {
        if !f.source_path.is_empty() {
            return None;
        }
        if let Some(v) = self.ranges.get(&f.module) {
            // última faixa com lo <= addr; as faixas não se sobrepõem
            let i = v.partition_point(|r| r.lo <= f.addr);
            if i > 0 && f.addr <= v[i - 1].hi {
                return Some(Rule::Range(&v[i - 1]));
            }
        }
        let name = strip_thunk(readable?);
        self.classes
            .iter()
            .filter(|c| c.module == f.module && name.strip_prefix(c.class.as_str()).is_some_and(|r| r.starts_with("::")))
            .max_by(|a, b| a.class.len().cmp(&b.class.len()).then_with(|| b.class.cmp(&a.class)))
            .map(Rule::Class)
    }

    /// Caminho (antes de [`paths::canonicalize`]) de uma função, com o layout aplicado.
    pub fn source_for(&self, f: &Func, readable: Option<&str>) -> String {
        match self.resolve(f, readable) {
            Some(r) => r.target().to_string(),
            None => paths::normalize_source(&f.source_path, &f.module),
        }
    }

    /// Confere `functions`/`first`/`last` de cada faixa contra as funções órfãs de `funcs` e
    /// devolve as contagens da aplicação.
    pub fn check(&self, funcs: &BTreeMap<u64, Func>, readable: &dyn Fn(u64) -> Option<String>) -> Result<LayoutStats> {
        let mut st = LayoutStats::default();
        let mut per_range: BTreeMap<(String, u64), Vec<&Func>> = BTreeMap::new();
        let mut targets = std::collections::BTreeSet::new();
        for f in funcs.values().filter(|f| f.source_path.is_empty()) {
            st.orphans += 1;
            let rd = readable(f.addr);
            match self.resolve(f, rd.as_deref()) {
                Some(Rule::Range(r)) => {
                    st.by_range += 1;
                    per_range.entry((r.module.clone(), r.lo)).or_default().push(f);
                    targets.insert(r.target.clone());
                }
                Some(Rule::Class(c)) => {
                    st.by_class += 1;
                    targets.insert(c.target.clone());
                }
                None => st.unresolved += 1,
            }
        }
        let mut bad = Vec::new();
        for (m, v) in &self.ranges {
            for r in v {
                let fs = per_range.get(&(m.clone(), r.lo)).map(Vec::as_slice).unwrap_or(&[]);
                if let Some(n) = r.functions
                    && n != fs.len()
                {
                    bad.push(format!("{} {:#x}-{:#x}: functions = {n}, mas há {} órfãs na faixa", r.target, r.lo, r.hi, fs.len()));
                }
                if let Some(x) = &r.first
                    && fs.first().map(|f| f.name.as_str()) != Some(x.as_str())
                {
                    bad.push(format!("{} {:#x}: first = {x:?}, mas a primeira órfã é {:?}", r.target, r.lo, fs.first().map(|f| &f.name)));
                }
                if let Some(x) = &r.last
                    && fs.last().map(|f| f.name.as_str()) != Some(x.as_str())
                {
                    bad.push(format!("{} {:#x}: last = {x:?}, mas a última órfã é {:?}", r.target, r.hi, fs.last().map(|f| &f.name)));
                }
            }
        }
        if !bad.is_empty() {
            bad.truncate(20);
            bail!("file_layout.toml não bate com symbols.sqlite:\n  {}", bad.join("\n  "));
        }
        st.targets = targets.len();
        Ok(st)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn func(addr: u64, name: &str, src: &str, module: &str) -> Func {
        Func {
            addr,
            size: 0x10,
            name: name.into(),
            source_path: src.into(),
            module: module.into(),
            aligned16: addr & 0xF == 0,
        }
    }

    const T: &str = r#"
version = 1

[[tu_range]]
module = "GlassBox/GBLib"
addr_start = "0x1000"
addr_end = "0x10ff"
functions = 2
first = "__ZN2GB4cFooC2Ev"
last = "__ZN2GB4cFoo3RunEv"
target = "GlassBox/GBLib/source/GBFoo.cpp"
original_source = "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBLib/source/GBFoo.cpp"
confidence = "high"
evidence = "teste"

[[tu_range]]
module = "Core/RWMovie"
addr_start = "0x2002"
addr_end = "0x200f"
target = "Core/RWMovie/source/x.c.cpp"

[[class_file]]
module = "GlassBox/GBLib"
class = "GB::cBar"
target = "GlassBox/GBLib/source/GBBar.cpp"

[[class_file]]
module = "GlassBox/GBLib"
class = "GB::cBar::Inner"
target = "GlassBox/GBLib/source/GBBarInner.cpp"
"#;

    #[test]
    fn file_layout_faixa_classe_e_fallback() {
        let l = FileLayout::parse(T).unwrap();
        let gb = "GlassBox/GBLib";
        // faixa: limites inclusivos, prioridade sobre class_file
        let f = func(0x1000, "__ZN2GB4cFooC2Ev", "", gb);
        assert_eq!(l.source_for(&f, Some("GB::cBar::cBar()")), "GlassBox/GBLib/source/GBFoo.cpp");
        assert_eq!(l.source_for(&func(0x10ff, "x", "", gb), None), "GlassBox/GBLib/source/GBFoo.cpp");
        assert!(matches!(l.resolve(&func(0x10ff, "x", "", gb), None), Some(Rule::Range(_))));
        // fora da faixa: class_file pelo nome legível (prefixo mais longo, thunk ignorado)
        assert_eq!(l.source_for(&func(0x1100, "y", "", gb), Some("GB::cBar::Run(int)")), "GlassBox/GBLib/source/GBBar.cpp");
        assert_eq!(
            l.source_for(&func(0x1110, "y", "", gb), Some("non-virtual thunk to GB::cBar::Inner::~Inner()")),
            "GlassBox/GBLib/source/GBBarInner.cpp"
        );
        // `GB::cBarX` não casa com `GB::cBar`; sem regra → _no_source.cpp
        assert_eq!(l.source_for(&func(0x1120, "z", "", gb), Some("GB::cBarX::Run()")), "GlassBox/GBLib/_no_source.cpp");
        assert_eq!(l.source_for(&func(0x1130, "z", "", gb), None), "GlassBox/GBLib/_no_source.cpp");
        // módulo diferente não casa a faixa de outro módulo
        assert_eq!(l.source_for(&func(0x1000, "z", "", "Core/RWMovie"), None), "Core/RWMovie/_no_source.cpp");
        assert_eq!(l.source_for(&func(0x2002, "z", "", "Core/RWMovie"), None), "Core/RWMovie/source/x.c.cpp");
        assert_eq!(l.source_for(&func(0x2001, "z", "", "Core/RWMovie"), None), "Core/RWMovie/_no_source.cpp");
        // função com source_path: caminho exato original, sempre
        let real = func(0x1000, "w", "/Volumes/Workspace 01/SimCity5/SimCity5/Port/GlassBox/GBLib/source/GBReal.cpp", gb);
        assert_eq!(l.resolve(&real, Some("GB::cBar::Run()")), None);
        assert_eq!(l.source_for(&real, Some("GB::cBar::Run()")), "GlassBox/GBLib/source/GBReal.cpp");
    }

    #[test]
    fn file_layout_validacoes() {
        let bad = |s: &str| FileLayout::parse(&T.replace("version = 1", &format!("version = 1\n{s}"))).is_err();
        // sobreposição
        assert!(FileLayout::parse(&format!("{T}\n[[tu_range]]\nmodule = \"GlassBox/GBLib\"\naddr_start = \"0x10f0\"\naddr_end = \"0x1200\"\ntarget = \"GlassBox/GBLib/source/Y.cpp\"\n")).is_err());
        // original_source que não normaliza para o target
        assert!(FileLayout::parse(&T.replace("source/GBFoo.cpp\"\nconfidence", "source/Outro.cpp\"\nconfidence")).is_err());
        // campo desconhecido, version errada, target inválido
        assert!(bad("foo = 1"));
        assert!(FileLayout::parse(&T.replace("version = 1", "version = 2")).is_err());
        assert!(FileLayout::parse(&T.replace("Core/RWMovie/source/x.c.cpp", "../x.cpp")).is_err());
        assert!(FileLayout::parse(&T.replace("Core/RWMovie/source/x.c.cpp", "Core/RWMovie/_no_source.cpp")).is_err());
        assert!(FileLayout::parse(&T.replace("\"0x2002\"", "\"2002\"")).is_err());
        assert_eq!(strip_thunk("virtual thunk to non-virtual thunk to A::f()"), "A::f()");
    }

    #[test]
    fn file_layout_check_confere_faixas() {
        let gb = "GlassBox/GBLib";
        let mut funcs: BTreeMap<u64, Func> = BTreeMap::new();
        for f in [
            func(0x1000, "__ZN2GB4cFooC2Ev", "", gb),
            func(0x1040, "__ZN2GB4cFoo3RunEv", "", gb),
            func(0x1050, "__ZN2GB4cBar3RunEv", "", gb),
            func(0x2002, "_x", "", "Core/RWMovie"),
            func(0x3000, "_y", "/a/Port/Core/RWMovie/y.c", "Core/RWMovie"),
        ] {
            funcs.insert(f.addr, f);
        }
        let l = FileLayout::parse(T).unwrap();
        let rd = |a: u64| (a == 0x1050).then(|| "GB::cBar::Run()".to_string());
        // 0x1050 está dentro da faixa 0x1000-0x10ff: 3 órfãs na faixa ≠ functions = 2
        assert!(l.check(&funcs, &rd).is_err());
        let f = funcs.remove(&0x1050).unwrap();
        funcs.insert(0x1200, Func { addr: 0x1200, ..f });
        let st = l.check(&funcs, &rd).unwrap();
        assert_eq!(st, LayoutStats { orphans: 4, by_range: 3, by_class: 0, unresolved: 1, targets: 2 });
        let rd2 = |a: u64| (a == 0x1200).then(|| "GB::cBar::Run()".to_string());
        let st = l.check(&funcs, &rd2).unwrap();
        assert_eq!(st, LayoutStats { orphans: 4, by_range: 3, by_class: 1, unresolved: 0, targets: 3 });
    }
}
