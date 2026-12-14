//! Fase 5, Passo 5.3 — `sc-recomp emit --split-by-class`: um `.cpp` por classe C++ nomeada.
//!
//! A classe de cada função sai do **nome mangled** (Itanium, `__ZN<comps>E...`), sem demangler
//! externo: o prefixo do nome aninhado é a classe e o último componente, o método. Uma função vai
//! para `<Modulo>/<Classe>.cpp` (ex.: `GlassBox/GBLib/GB_cEcoGame.cpp`) quando:
//! - o nome é aninhado (`N...E`) e o prefixo **não** tem argumentos de template nem substituições
//!   (`eastl::vector<T>::...` e afins continuam no arquivo do módulo/fonte original, sem gerar
//!   milhares de arquivinhos de instâncias);
//! - o prefixo não começa por `std::`/`eastl::`/`__gnu_cxx::`/`__cxxabiv1::`;
//! - o prefixo é **classe provada** (não namespace): tem construtor/destrutor ou método `const` no
//!   binário, ou está em `classes.json` (`--classes`).
//!
//! Dentro do arquivo da classe: construtores → destrutores → getters/setters (`Get*`/`Set*`/`Is*`/
//! `Has*`, pareados pelo nome da propriedade) → demais métodos (ordem de endereço). Funções
//! livres/templates ficam no arquivo do módulo (o mesmo do `emit` sem a opção).
//! Só muda **onde** cada função é escrita: definição, declarações, `dispatch_table.cpp` e
//! `extern "C"` são os mesmos (o [`crate::verify::verify_emit`] confere a árvore inteira).

use crate::annotate::Annotations;
use crate::layout::FileLayout;
use crate::model::{Func, Input};
use crate::paths;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Ctor,
    Dtor,
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Method {
    /// Componentes da classe (`["GB", "cEcoGame"]`); namespace anônimo = `(anonymous namespace)`.
    pub class: Vec<String>,
    /// Nome do método (`SetIntParams`, `cEcoGame` no construtor, `~cEcoGame`, `operator`).
    pub name: String,
    pub kind: Kind,
    /// Método `const` (`NK...`): prova que o prefixo é classe.
    pub is_const: bool,
}

impl Method {
    pub fn class_name(&self) -> String {
        self.class.join("::")
    }
}

const ANON: &str = "(anonymous namespace)";

fn num(b: &[u8], i: &mut usize) -> Option<usize> {
    let st = *i;
    while *i < b.len() && b[*i].is_ascii_digit() {
        *i += 1;
    }
    if *i == st {
        return None;
    }
    std::str::from_utf8(&b[st..*i]).ok()?.parse().ok()
}

fn source_name(b: &[u8], i: &mut usize) -> Option<String> {
    let n = num(b, i)?;
    if n == 0 || *i + n > b.len() {
        return None;
    }
    let id = std::str::from_utf8(&b[*i..*i + n]).ok()?.to_string();
    *i += n;
    Some(id)
}

/// Pula `I <args> E` (com `i` no `I`); devolve o índice depois do `E` que fecha. `None` se não
/// reconhece alguma produção (a função fica no arquivo do módulo: só afeta a localização).
fn skip_template_args(b: &[u8], mut i: usize) -> Option<usize> {
    let mut depth = 0usize;
    while i < b.len() {
        let c = b[i];
        match c {
            b'0'..=b'9' => {
                source_name(b, &mut i)?;
                continue;
            }
            b'I' | b'J' | b'N' | b'F' => depth += 1,
            b'E' => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            b'L' => {
                // literal: L <tipo builtin> [n] <valor> E
                let t = *b.get(i + 1)?;
                if !t.is_ascii_lowercase() {
                    return None;
                }
                i += 2;
                if b.get(i) == Some(&b'n') {
                    i += 1;
                }
                while i < b.len() && b[i].is_ascii_alphanumeric() && b[i] != b'E' {
                    i += 1;
                }
                if b.get(i) != Some(&b'E') {
                    return None;
                }
            }
            b'A' => {
                i += 1;
                num(b, &mut i)?;
                if b.get(i) != Some(&b'_') {
                    return None;
                }
            }
            b'T' => {
                while i < b.len() && b[i] != b'_' {
                    i += 1;
                }
            }
            b'S' => {
                if b.get(i + 1).is_some_and(|x| x.is_ascii_lowercase()) {
                    i += 1;
                } else {
                    while i < b.len() && b[i] != b'_' {
                        i += 1;
                    }
                }
            }
            b'D' => match b.get(i + 1)? {
                b't' | b'T' | b'F' => return None,
                b'v' => {
                    i += 2;
                    num(b, &mut i)?;
                    if b.get(i) != Some(&b'_') {
                        return None;
                    }
                }
                _ => i += 1,
            },
            b'X' | b'Z' | b'U' => return None,
            _ => {}
        }
        i += 1;
    }
    None
}

/// Classe/método de um nome mangled (`__ZN...` do Mach-O ou `_ZN...`); `None` se não é método de
/// classe não-template (funções livres, templates de classe, nomes locais, `std::`...).
pub fn parse_method(mangled: &str) -> Option<Method> {
    let s = match mangled.strip_prefix('_') {
        Some(r) if r.starts_with("_Z") => r,
        _ => mangled,
    };
    let b = s.strip_prefix("_Z")?.as_bytes();
    let mut i = 0;
    // thunks: Th <offset> _ / Tv <offset> _ <offset> _
    if b.starts_with(b"Th") || b.starts_with(b"Tv") {
        let n = if b[1] == b'h' { 1 } else { 2 };
        i = 2;
        for _ in 0..n {
            if b.get(i) == Some(&b'n') {
                i += 1;
            }
            num(b, &mut i)?;
            if b.get(i) != Some(&b'_') {
                return None;
            }
            i += 1;
        }
    }
    if b.get(i) != Some(&b'N') {
        return None;
    }
    i += 1;
    let mut is_const = false;
    while let Some(&c) = b.get(i) {
        match c {
            b'r' | b'V' => i += 1,
            b'K' => {
                is_const = true;
                i += 1;
            }
            _ => break,
        }
    }
    if matches!(b.get(i), Some(b'R' | b'O')) {
        i += 1;
    }
    let mut comps: Vec<String> = Vec::new();
    let mut tmpl: Vec<bool> = Vec::new();
    let finish = |comps: Vec<String>, tmpl: &[bool], name: String, kind: Kind| -> Option<Method> {
        if comps.is_empty() || tmpl.iter().any(|t| *t) {
            return None;
        }
        Some(Method { class: comps, name, kind, is_const })
    };
    loop {
        let c = *b.get(i)?;
        match c {
            b'0'..=b'9' => {
                let id = source_name(b, &mut i)?;
                comps.push(if id.starts_with("_GLOBAL__N") { ANON.to_string() } else { id });
                tmpl.push(false);
            }
            b'L' => i += 1,
            b'B' => {
                i += 1;
                source_name(b, &mut i)?;
            }
            b'I' => {
                if comps.is_empty() {
                    return None;
                }
                i = skip_template_args(b, i)?;
                *tmpl.last_mut().unwrap() = true;
            }
            b'C' => {
                if !matches!(b.get(i + 1), Some(b'1'..=b'5')) {
                    return None;
                }
                let name = comps.last()?.clone();
                return finish(comps, &tmpl, name, Kind::Ctor);
            }
            b'D' => {
                if !matches!(b.get(i + 1), Some(b'0' | b'1' | b'2' | b'4' | b'5')) {
                    return None;
                }
                let name = format!("~{}", comps.last()?);
                return finish(comps, &tmpl, name, Kind::Dtor);
            }
            b'E' => {
                if comps.len() < 2 {
                    return None;
                }
                let name = comps.pop().unwrap();
                tmpl.pop(); // método template de classe não-template: ok
                return finish(comps, &tmpl, name, Kind::Other);
            }
            b'a'..=b'z' => return finish(comps, &tmpl, "operator".to_string(), Kind::Other),
            _ => return None,
        }
    }
}

const EXCLUDED_NS: &[&str] = &["std", "eastl", "__gnu_cxx", "__cxxabiv1"];

/// Classe aceita para arquivo próprio (fora `std::`/`eastl::`...).
fn eligible(m: &Method) -> bool {
    !EXCLUDED_NS.contains(&m.class[0].as_str())
}

/// Categoria de ordenação no arquivo da classe + chave secundária (propriedade dos acessores).
pub fn order_key(m: &Method) -> (u8, String) {
    match m.kind {
        Kind::Ctor => (0, String::new()),
        Kind::Dtor => (1, String::new()),
        Kind::Other => {
            for p in ["Get", "Set", "Is", "Has", "get", "set", "is", "has"] {
                if let Some(r) = m.name.strip_prefix(p)
                    && r.chars().next().is_none_or(|c| c.is_ascii_uppercase() || c == '_' || c.is_ascii_digit())
                {
                    return (2, r.to_string());
                }
            }
            (3, String::new())
        }
    }
}

fn fnv1a(s: &str) -> u32 {
    let mut h: u32 = 0x811c_9dc5;
    for b in s.bytes() {
        h ^= b as u32;
        h = h.wrapping_mul(0x0100_0193);
    }
    h
}

/// Nome do arquivo de uma classe: `GB::cEcoGame` → `GB_cEcoGame.cpp` (no máx. ~100 caracteres).
pub fn class_file(class: &[String]) -> String {
    let parts: Vec<String> = class
        .iter()
        .map(|c| if c == ANON { "anon".to_string() } else { c.chars().map(|x| if x.is_ascii_alphanumeric() || x == '_' { x } else { '_' }).collect() })
        .collect();
    let mut stem = parts.join("_");
    if stem.len() > 100 {
        stem = format!("{}_{:08x}", &stem[..88], fnv1a(&class.join("::")));
    }
    format!("{stem}.cpp")
}

/// Contagens do agrupamento por classe.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SplitStats {
    pub class_files: usize,
    pub class_funcs: usize,
    pub module_files: usize,
    pub module_funcs: usize,
    /// Classes com arquivo próprio (nome qualificado).
    pub classes: usize,
    /// Caminhos dos arquivos de classe.
    pub class_paths: BTreeSet<String>,
}

/// Agrupa as funções por arquivo: métodos de classe nomeada em `<Modulo>/<Classe>.cpp` (na ordem
/// construtores → destrutores → getters/setters → demais), o resto como [`crate::emit::group_sources`].
/// Determinístico (D1): depende só de `inp`/`ann`.
pub fn group_sources_by_class<'a>(inp: &'a Input, ann: Option<&Annotations>) -> (BTreeMap<String, Vec<&'a Func>>, SplitStats) {
    group_sources_by_class_with(inp, ann, None, &BTreeMap::new())
}

/// [`group_sources_by_class`] com `--file-layout`: o arquivo de módulo/fonte das funções sem
/// `SO` sai de [`FileLayout`] (ver [`crate::emit::group_sources_with`]).
pub fn group_sources_by_class_with<'a>(
    inp: &'a Input,
    ann: Option<&Annotations>,
    layout: Option<&FileLayout>,
    readable: &BTreeMap<u64, String>,
) -> (BTreeMap<String, Vec<&'a Func>>, SplitStats) {
    let parsed: BTreeMap<u64, Method> = inp.funcs.values().filter_map(|f| parse_method(&f.name).map(|m| (f.addr, m))).collect();
    // classes provadas: ctor/dtor/const no binário + classes.json
    let mut known: BTreeSet<String> = BTreeSet::new();
    for m in parsed.values() {
        if m.kind != Kind::Other || m.is_const {
            known.insert(m.class_name());
        }
    }
    if let Some(a) = ann {
        known.extend(a.classes.iter().map(|c| c.name.clone()));
    }
    let class_of = |f: &Func| -> Option<&Method> { parsed.get(&f.addr).filter(|m| eligible(m) && known.contains(&m.class_name())) };

    let module_path: BTreeMap<u64, String> = inp.funcs.values().map(|f| (f.addr, crate::emit::source_path_for(f, layout, readable))).collect();
    let module_set: BTreeSet<&str> = inp.funcs.values().filter(|f| class_of(f).is_none()).map(|f| module_path[&f.addr].as_str()).collect();
    let mut norm: BTreeMap<u64, String> = BTreeMap::new();
    for f in inp.funcs.values() {
        let p = match class_of(f) {
            Some(m) => {
                let mut p = format!("{}/{}", paths::module_dir(&f.module), class_file(&m.class));
                // nunca mistura com um `.cpp` de fonte original de mesmo caminho
                if module_set.contains(p.as_str()) {
                    p = format!("{}__class.cpp", p.strip_suffix(".cpp").unwrap());
                }
                p
            }
            None => module_path[&f.addr].clone(),
        };
        norm.insert(f.addr, p);
    }
    let distinct: BTreeSet<String> = norm.values().cloned().collect();
    let canon = paths::canonicalize(&distinct);
    let mut groups: BTreeMap<String, Vec<&Func>> = BTreeMap::new();
    let mut is_class: BTreeSet<String> = BTreeSet::new();
    let mut classes: BTreeSet<String> = BTreeSet::new();
    let mut st = SplitStats::default();
    for f in inp.funcs.values() {
        let path = canon[&norm[&f.addr]].clone();
        if let Some(m) = class_of(f) {
            is_class.insert(path.clone());
            classes.insert(m.class_name());
            st.class_funcs += 1;
        } else {
            st.module_funcs += 1;
        }
        groups.entry(path).or_default().push(f);
    }
    for (path, v) in groups.iter_mut() {
        if is_class.contains(path) {
            // (categoria, propriedade, endereço): total e determinístico
            v.sort_by_cached_key(|f| {
                let (c, k) = class_of(f).map(order_key).unwrap_or((4, String::new()));
                (c, k, f.addr)
            });
        }
    }
    st.class_files = is_class.len();
    st.class_paths = is_class;
    st.module_files = groups.len() - st.class_files;
    st.classes = classes.len();
    (groups, st)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pm(s: &str) -> Option<(String, String, Kind, bool)> {
        parse_method(s).map(|m| (m.class_name(), m.name, m.kind, m.is_const))
    }

    #[test]
    fn nomes_itanium() {
        assert_eq!(
            pm("__ZN2GB14cEcoGameEffect12SetIntParamsEN2EA5Swarm14cIVisualEffect13tIntParamTypeEPKii"),
            Some(("GB::cEcoGameEffect".into(), "SetIntParams".into(), Kind::Other, false))
        );
        assert_eq!(pm("__ZN2GB14cEcoGameEffectC2EPNS_19cEcoGameDescriptionE"), Some(("GB::cEcoGameEffect".into(), "cEcoGameEffect".into(), Kind::Ctor, false)));
        assert_eq!(pm("__ZN2GB14cEcoGameEffectD0Ev"), Some(("GB::cEcoGameEffect".into(), "~cEcoGameEffect".into(), Kind::Dtor, false)));
        assert_eq!(pm("__ZNK2SC7cGameUI4FindEv"), Some(("SC::cGameUI".into(), "Find".into(), Kind::Other, true)));
        // template de classe → None; método template de classe comum → ok
        assert_eq!(pm("__ZN5eastl6vectorIiNS_9allocatorEE9push_backERKi"), None);
        assert_eq!(pm("__ZN2GB4cFoo3GetIiEET_v"), Some(("GB::cFoo".into(), "Get".into(), Kind::Other, false)));
        assert_eq!(pm("__ZN2GB4cBarILi3EE3RunEv"), None);
        // operador, thunk, namespace anônimo
        assert_eq!(pm("__ZN2GB4cFooaSERKS0_"), Some(("GB::cFoo".into(), "operator".into(), Kind::Other, false)));
        assert_eq!(pm("__ZThn8_N2SC5cTestD1Ev"), Some(("SC::cTest".into(), "~cTest".into(), Kind::Dtor, false)));
        assert_eq!(pm("__ZN12_GLOBAL__N_117CallbackProcessor3RunEPv").map(|x| x.0), Some("(anonymous namespace)::CallbackProcessor".into()));
        // livres / locais / C
        assert_eq!(pm("__ZN2GB4InitEv").map(|x| x.0), Some("GB".into())); // prefixo = namespace (filtrado em group_sources_by_class)
        assert_eq!(pm("__Z3foov"), None);
        assert_eq!(pm("__ZZN2GB4cFoo3RunEvE1x"), None);
        assert_eq!(pm("_main"), None);
        assert_eq!(pm("__ZNSt3__16vectorIiE9push_backEv"), None);
    }

    #[test]
    fn ordem_e_arquivo() {
        let m = |n: &str, k: Kind| Method { class: vec!["GB".into(), "cFoo".into()], name: n.into(), kind: k, is_const: false };
        let mut v = [m("Update", Kind::Other), m("SetCount", Kind::Other), m("~cFoo", Kind::Dtor), m("GetCount", Kind::Other), m("cFoo", Kind::Ctor), m("Settle", Kind::Other), m("IsOn", Kind::Other)];
        v.sort_by_key(|x| (order_key(x), x.name.clone()));
        let names: Vec<&str> = v.iter().map(|x| x.name.as_str()).collect();
        assert_eq!(names, ["cFoo", "~cFoo", "GetCount", "SetCount", "IsOn", "Settle", "Update"]);
        assert_eq!(class_file(&["GB".into(), "cEcoGame".into()]), "GB_cEcoGame.cpp");
        assert_eq!(class_file(&[ANON.into(), "X".into()]), "anon_X.cpp");
        let long: Vec<String> = vec!["N".repeat(70), "C".repeat(70)];
        let f = class_file(&long);
        assert!(f.len() <= 104 && f.ends_with(".cpp"), "{f}");
    }
}
