//! Extração das funções `sc_fn_<hex>` de um `.cpp` levantado por `sc-recomp emit`.
//!
//! Formato (gerado, estável):
//! ```text
//! // Modulo: "GlassBox/GBLib" | funcoes: 70 ...
//! // 0x1009200c0 size=0x80 "__ZN2GB14cEcoGameEffectC2EPNS_19cEcoGameDescriptionE"
//! // ... comentários D5/D2/D7
//! extern "C" void sc_fn_1009200c0(CpuCtx *ctx) {
//! ...
//! }
//! ```
//! Funções com `// override manual: ...` logo após o cabeçalho não têm corpo aqui e são puladas.

use anyhow::{bail, Context, Result};
use regex::Regex;
use std::collections::BTreeMap;
use std::sync::OnceLock;

#[derive(Clone, Debug)]
pub struct LiftedFn {
    pub addr: u64,
    pub size: u64,
    /// Símbolo Mach-O como gravado (com o `_` extra: `__ZN...`).
    pub symbol: String,
    pub demangled: String,
    /// Classe/namespace dono (`GB::cEcoGameEffect`), se o nome demangled for de método.
    pub owner: Option<String>,
    /// Comentários de cabeçalho + definição completa até a `}` de fechamento.
    pub code: String,
    /// Alvos de `call 0x...` diretos, em ordem de aparição (sem repetição).
    pub direct_calls: Vec<u64>,
}

#[derive(Clone, Debug)]
pub struct LiftedFile {
    pub module: Option<String>,
    pub origin: Option<String>,
    pub functions: Vec<LiftedFn>,
    /// Funções puladas por serem `override manual`: (addr, símbolo).
    pub skipped_manual: Vec<(u64, String)>,
    /// Endereço → nome demangled de todos os cabeçalhos do arquivo (inclusive os manuais).
    pub names: BTreeMap<u64, String>,
}

fn re_header() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^// 0x([0-9a-fA-F]+) size=0x([0-9a-fA-F]+) "([^"]*)"\s*$"#).unwrap())
}
fn re_def() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^extern "C" void sc_fn_([0-9a-f]+)\(CpuCtx \*ctx\) \{\s*$"#).unwrap())
}
fn re_call() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"// 0x[0-9a-f]+: call 0x([0-9a-f]+)\s*$"#).unwrap())
}
fn re_module() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^// Modulo: "([^"]*)""#).unwrap())
}
fn re_origin() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r#"^// Origem: "([^"]*)""#).unwrap())
}

/// Demangle de símbolo Mach-O (`__ZN...` → `_ZN...`). Devolve o próprio símbolo se não for C++.
pub fn demangle(symbol: &str) -> String {
    let s = symbol.strip_prefix('_').unwrap_or(symbol);
    match cpp_demangle::Symbol::new(s.as_bytes()) {
        Ok(sym) => sym.demangle().unwrap_or_else(|_| symbol.to_string()),
        Err(_) => symbol.to_string(),
    }
}

/// `GB::cEcoGameEffect::Foo(int) const` → `Some("GB::cEcoGameEffect")`; função livre → `None`.
/// Respeita `<...>`/`(...)` aninhados (templates com `::` dentro não quebram).
pub fn owner_of(demangled: &str) -> Option<String> {
    // Nome = prefixo antes do '(' de nível 0 (parâmetros).
    let mut depth_angle = 0i32;
    let mut end = demangled.len();
    for (i, c) in demangled.char_indices() {
        match c {
            '<' => depth_angle += 1,
            '>' => depth_angle -= 1,
            '(' if depth_angle == 0 => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let name = &demangled[..end];
    // Último `::` de nível 0.
    let bytes = name.as_bytes();
    let mut depth = 0i32;
    let mut last = None;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'<' | b'(' => depth += 1,
            b'>' | b')' => depth -= 1,
            b':' if depth == 0 && i + 1 < bytes.len() && bytes[i + 1] == b':' => {
                last = Some(i);
                i += 1;
            }
            _ => {}
        }
        i += 1;
    }
    let owner = &name[..last?];
    // Retira template args do dono para casar com classes.json (`eastl::vector<int>` → mantém: é o nome real).
    if owner.is_empty() {
        None
    } else {
        Some(owner.to_string())
    }
}

pub fn parse_lifted(src: &str) -> Result<LiftedFile> {
    let lines: Vec<&str> = src.lines().collect();
    let mut module = None;
    let mut origin = None;
    let mut functions = Vec::new();
    let mut skipped_manual = Vec::new();
    let mut names = BTreeMap::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        if module.is_none() {
            if let Some(c) = re_module().captures(line) {
                module = Some(c[1].to_string());
            }
        }
        if origin.is_none() {
            if let Some(c) = re_origin().captures(line) {
                origin = Some(c[1].to_string());
            }
        }
        let Some(h) = re_header().captures(line) else {
            i += 1;
            continue;
        };
        let addr = u64::from_str_radix(&h[1], 16)?;
        let size = u64::from_str_radix(&h[2], 16)?;
        let symbol = h[3].to_string();
        let demangled = demangle(&symbol);
        names.insert(addr, demangled.clone());
        let start = i;
        // Avança pelos comentários do cabeçalho até a definição (ou o marcador de override manual).
        let mut j = i + 1;
        let mut manual = false;
        while j < lines.len() && lines[j].starts_with("//") {
            if lines[j].starts_with("// override manual") {
                manual = true;
            }
            if re_header().is_match(lines[j]) {
                break;
            }
            j += 1;
        }
        if manual {
            skipped_manual.push((addr, symbol));
            i = j;
            continue;
        }
        // Tabelas auxiliares de D7 (`static const ScEhFilter sc_eh_<addr>_a1[] = ...;`) entre o
        // cabeçalho e a definição: fazem parte do código da função.
        while j < lines.len() && lines[j].starts_with("static ") && !re_def().is_match(lines[j]) {
            j += 1;
        }
        let Some(d) = lines.get(j).and_then(|l| re_def().captures(l)) else {
            bail!("linha {}: cabeçalho de 0x{addr:x} sem definição `extern \"C\" void sc_fn_...` em seguida", start + 1);
        };
        let def_addr = u64::from_str_radix(&d[1], 16)?;
        if def_addr != addr {
            bail!("linha {}: cabeçalho 0x{addr:x} seguido da definição de sc_fn_{def_addr:x}", j + 1);
        }
        // Fim: primeira linha `}` na coluna 0 (o emissor indenta todo o corpo).
        let mut k = j + 1;
        while k < lines.len() && lines[k] != "}" {
            k += 1;
        }
        if k >= lines.len() {
            bail!("sc_fn_{addr:x}: fim da função (`}}` na coluna 0) não encontrado");
        }
        let code = lines[start..=k].join("\n");
        let mut direct_calls = Vec::new();
        for l in &lines[j..k] {
            if let Some(c) = re_call().captures(l) {
                let t = u64::from_str_radix(&c[1], 16)?;
                if !direct_calls.contains(&t) {
                    direct_calls.push(t);
                }
            }
        }
        functions.push(LiftedFn {
            addr,
            size,
            owner: owner_of(&demangled),
            symbol,
            demangled,
            code,
            direct_calls,
        });
        i = k + 1;
    }
    Ok(LiftedFile { module, origin, functions, skipped_manual, names })
}

pub fn parse_lifted_file(path: &std::path::Path) -> Result<LiftedFile> {
    let src = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    parse_lifted(&src).with_context(|| format!("extraindo funções de {}", path.display()))
}

#[cfg(test)]
pub(crate) const FIXTURE: &str = r#"// Gerado por `sc-recomp emit` (Fase 3)
// Origem: "/Volumes/X/GBEcoGameEffect.cpp"
// Modulo: "GlassBox/GBLib" | funcoes: 3 (levantadas: 2, stub: 0, manual em src/manual: 1)
#include "sc_lift_rt.h"

extern "C" void sc_fn_1009200c0(CpuCtx *ctx);

// 0x1009200c0 size=0x80 "__ZN2GB14cEcoGameEffectC2EPNS_19cEcoGameDescriptionE"
// __ZN2GB14cEcoGameEffectC2EPNS_19cEcoGameDescriptionE (guest 0x1009200c0) — 3 instruções, 1 blocos
// D2: flags por liveness | vivas na entrada: -
static const ScEhFilter sc_eh_1009200c0_a1[] = {{1, 0u, 0x0ull, nullptr}};
extern "C" void sc_fn_1009200c0(CpuCtx *ctx) {
    { // 0x1009200cd: call 0x100920140
        sc_push64_stack(ctx, sc_img(ctx, 0x9200d2ull));
        sc_fn_100920140(ctx);
    }
    { // 0x1009200ff: mov qword ptr [rbx+0x60], 0
        const uint64_t ea = ctx->rbx + 0x60ull;
        sc_store64(ea, 0x0ull);
    }
}

// 0x100920100 size=0x20 "__ZN2GB14cEcoGameEffect6UpdateEv"
// override manual: definicao de sc_fn_100920100 em src/manual/ ("teste")

// 0x100920140 size=0x40 "__ZN2GB14cEcoGameEffectD2Ev"
// D2: flags por liveness | vivas na entrada: -
extern "C" void sc_fn_100920140(CpuCtx *ctx) {
    { // 0x100920140: ret
        ctx->rsp += 8;
        return;
    }
}
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_fixture() {
        let f = parse_lifted(FIXTURE).unwrap();
        assert_eq!(f.module.as_deref(), Some("GlassBox/GBLib"));
        assert_eq!(f.functions.len(), 2);
        assert_eq!(f.skipped_manual.len(), 1);
        assert_eq!(f.skipped_manual[0].0, 0x100920100);
        let a = &f.functions[0];
        assert_eq!(a.addr, 0x1009200c0);
        assert_eq!(a.size, 0x80);
        assert_eq!(a.demangled, "GB::cEcoGameEffect::cEcoGameEffect(GB::cEcoGameDescription*)");
        assert_eq!(a.owner.as_deref(), Some("GB::cEcoGameEffect"));
        assert_eq!(a.direct_calls, vec![0x100920140]);
        assert!(a.code.starts_with("// 0x1009200c0 size=0x80"));
        assert!(a.code.ends_with("}"));
        assert!(!a.code.contains("sc_fn_100920140(CpuCtx *ctx) {"));
        assert_eq!(f.names.len(), 3);
    }

    #[test]
    fn owner_handles_templates() {
        assert_eq!(owner_of("eastl::vector<a::b, c::d>::push_back(int)").as_deref(), Some("eastl::vector<a::b, c::d>"));
        assert_eq!(owner_of("free_fn(int)"), None);
        assert_eq!(owner_of("ns::f(std::pair<int, int>)").as_deref(), Some("ns"));
    }
}
