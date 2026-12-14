//! `sc-migrate prepare`: `.cpp` levantado → JSONL da Message Batches API + índice + estimativa.

use crate::extract::parse_lifted_file;
use crate::factual::{Annotations, Classes};
use crate::models::{self, ModelInfo};
use crate::prompt::{batch_request, system_prompt, user_prompt, FactualCtx, ReqOpts};
use crate::schema::{custom_id_ok, parse_custom_id, Mode};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Limites da Message Batches API.
pub const BATCH_MAX_REQUESTS: usize = 100_000;
pub const BATCH_MAX_BYTES: usize = 256 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    pub custom_id: String,
    pub addr: String,
    pub size: String,
    pub symbol: String,
    pub demangled: String,
    pub owner: Option<String>,
}

/// Sidecar `<out>.index.json`: liga cada `custom_id` à função de origem (usado por smoke-test/fetch).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Index {
    pub generator: String,
    pub mode: Mode,
    pub model: String,
    pub recomp_file: String,
    pub module: Option<String>,
    pub requests: Vec<IndexEntry>,
}

pub fn index_path(jsonl: &Path) -> PathBuf {
    let mut s = jsonl.as_os_str().to_owned();
    s.push(".index.json");
    PathBuf::from(s)
}

pub fn load_index(jsonl: &Path) -> Result<Option<Index>> {
    let p = index_path(jsonl);
    if !p.exists() {
        return Ok(None);
    }
    let t = std::fs::read_to_string(&p)?;
    Ok(Some(serde_json::from_str(&t).with_context(|| format!("índice inválido {}", p.display()))?))
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Estimate {
    pub model: String,
    pub requests: usize,
    pub input_tokens: u64,
    pub exact_input: bool,
    pub expected_output_tokens: u64,
    pub max_output_tokens: u64,
    pub expected_cost_usd: f64,
    pub upper_bound_cost_usd: f64,
    pub standard_upper_bound_cost_usd: f64,
}

impl Estimate {
    pub fn print(&self) {
        let kind = if self.exact_input { "exata (count_tokens)" } else { "heurística ±20% (use --count-tokens p/ exata)" };
        println!("estimativa ({}, preço Batch = 50% do padrão):", self.model);
        println!("  requisições ............ {}", self.requests);
        println!("  tokens de entrada ...... {} [{kind}]", self.input_tokens);
        println!("  saída esperada ......... {} tokens", self.expected_output_tokens);
        println!("  saída máxima ........... {} tokens (Σ max_tokens)", self.max_output_tokens);
        println!("  custo esperado (batch) . US$ {:.4}", self.expected_cost_usd);
        println!("  teto (batch) ........... US$ {:.4}  (entrada + Σ max_tokens)", self.upper_bound_cost_usd);
        println!("  teto sem batch ......... US$ {:.4}", self.standard_upper_bound_cost_usd);
    }
}

/// Saída esperada por requisição (heurística): comandos ≈ 600; C++ ≈ tokens do código + 400; +
/// pensamento em modelos com pensamento adaptativo ligado por padrão.
pub fn expected_output(mode: Mode, mi: &ModelInfo, code_tokens: u64, effort: Option<&str>, max_tokens: u32) -> u64 {
    let base = match mode {
        Mode::HaikuCommands => 600,
        Mode::MigrateCpp => code_tokens + 400,
    };
    let thinking = if mi.thinking_default_on {
        match effort.unwrap_or("medium") {
            "low" => 300,
            "medium" => 1_200,
            "high" => 3_000,
            _ => 6_000,
        }
    } else {
        0
    };
    (base + thinking).min(max_tokens as u64)
}

/// Linhas JSONL validadas.
#[derive(Debug)]
pub struct Jsonl {
    pub lines: Vec<String>,
    pub values: Vec<Value>,
    pub bytes: usize,
}

/// Valida JSONL: JSON válido por linha, `custom_id` no padrão da API e único, `params` com
/// model/max_tokens/messages, limites de quantidade e tamanho.
pub fn validate_jsonl(path: &Path) -> Result<Jsonl> {
    let txt = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    let mut ids = BTreeSet::new();
    let mut lines = Vec::new();
    let mut values = Vec::new();
    for (i, l) in txt.lines().enumerate() {
        if l.trim().is_empty() {
            continue;
        }
        let v: Value = serde_json::from_str(l).map_err(|e| anyhow!("{}:{}: JSON inválido: {e}", path.display(), i + 1))?;
        let id = v.get("custom_id").and_then(Value::as_str).ok_or_else(|| anyhow!("{}:{}: sem custom_id", path.display(), i + 1))?;
        if !custom_id_ok(id) {
            bail!("{}:{}: custom_id `{id}` fora de ^[A-Za-z0-9_-]{{1,64}}$", path.display(), i + 1);
        }
        if !ids.insert(id.to_string()) {
            bail!("{}:{}: custom_id duplicado `{id}`", path.display(), i + 1);
        }
        let p = v.get("params").ok_or_else(|| anyhow!("{}:{}: sem params", path.display(), i + 1))?;
        if p.get("model").and_then(Value::as_str).is_none()
            || p.get("max_tokens").and_then(Value::as_u64).is_none()
            || p.get("messages").and_then(Value::as_array).is_none_or(|m| m.is_empty())
        {
            bail!("{}:{}: params precisa de model, max_tokens e messages", path.display(), i + 1);
        }
        lines.push(l.to_string());
        values.push(v);
    }
    if lines.is_empty() {
        bail!("{}: JSONL vazio", path.display());
    }
    if lines.len() > BATCH_MAX_REQUESTS {
        bail!("{} requisições > limite de {BATCH_MAX_REQUESTS} por lote", lines.len());
    }
    let bytes = txt.len();
    if bytes > BATCH_MAX_BYTES {
        bail!("{bytes} B > limite de 256 MB por lote");
    }
    Ok(Jsonl { lines, values, bytes })
}

/// Estimativa a partir das linhas JSONL (usada também por batch-submit para o teto de custo).
/// `exact_inputs`: contagens de `count_tokens` por linha, se disponíveis.
pub fn estimate_jsonl(j: &Jsonl, price_override: Option<(f64, f64)>, exact_inputs: Option<&[u64]>) -> Result<Estimate> {
    let mut est = Estimate { requests: j.values.len(), exact_input: exact_inputs.is_some(), ..Default::default() };
    for (i, v) in j.values.iter().enumerate() {
        let p = &v["params"];
        let model = p["model"].as_str().unwrap_or_default();
        let mi = models::lookup(model, price_override)?;
        if est.model.is_empty() {
            est.model = model.to_string();
        } else if est.model != model {
            est.model = "vários".into();
        }
        let max_tokens = p["max_tokens"].as_u64().unwrap_or(0);
        let mode = v["custom_id"].as_str().and_then(parse_custom_id).map(|(m, _)| m).unwrap_or(Mode::HaikuCommands);
        let effort = p.pointer("/output_config/effort").and_then(Value::as_str);
        // Entrada: system + mensagens + esquema (structured outputs injeta o esquema no prompt).
        // Conta o texto em si (sem os escapes do JSON) + ~8 tokens de moldura por mensagem.
        let text_len = |x: &Value| match x {
            Value::String(s) => s.chars().count(),
            other => other.to_string().chars().count(),
        };
        let mut chars = p.get("system").map(text_len).unwrap_or(0);
        for m in p["messages"].as_array().into_iter().flatten() {
            chars += m.get("content").map(text_len).unwrap_or(0) + 24;
        }
        chars += p.pointer("/output_config/format").map(|f| f.to_string().len()).unwrap_or(0);
        let input = match exact_inputs {
            Some(x) => x[i],
            None => models::estimate_tokens(chars, mi.tokenizer) + 16,
        };
        let code_chars = p["messages"][0]["content"].as_str().map(|c| c.len()).unwrap_or(0);
        // C++ limpo ≈ metade do levantado (que tem um bloco + comentário por instrução x86).
        let code_tokens = models::estimate_tokens(code_chars, mi.tokenizer) / 2;
        let exp = expected_output(mode, &mi, code_tokens, effort, max_tokens as u32);
        est.input_tokens += input;
        est.expected_output_tokens += exp;
        est.max_output_tokens += max_tokens;
        est.expected_cost_usd += models::cost_usd(&mi, input, exp, true);
        est.upper_bound_cost_usd += models::cost_usd(&mi, input, max_tokens, true);
        est.standard_upper_bound_cost_usd += models::cost_usd(&mi, input, max_tokens, false);
    }
    Ok(est)
}

pub struct PrepareArgs {
    pub types: Option<PathBuf>,
    pub allow_missing_types: bool,
    pub annotations: Option<PathBuf>,
    pub headers: Option<PathBuf>,
    pub recomp_file: PathBuf,
    pub mode: Mode,
    pub model: String,
    pub out: PathBuf,
    pub max_tokens: Option<u32>,
    pub effort: Option<String>,
    pub no_structured: bool,
    pub only: Vec<u64>,
    pub limit: Option<usize>,
    pub price_override: Option<(f64, f64)>,
}

pub fn default_max_tokens(mode: Mode, mi: &ModelInfo) -> u32 {
    let base = match mode {
        Mode::HaikuCommands => 4_096,
        Mode::MigrateCpp => 16_000,
    };
    base.min(mi.max_output_tokens)
}

pub fn run(a: &PrepareArgs) -> Result<(Jsonl, Estimate)> {
    let mi = models::lookup(&a.model, a.price_override)?;
    if mi.status == models::Status::Deprecated {
        eprintln!("aviso: `{}` está depreciado ({})", a.model, mi.note);
    }
    if let Some(e) = &a.effort {
        if !mi.effort {
            bail!("`{}` não aceita `effort` (output_config.effort); remova --effort", a.model);
        }
        if !["low", "medium", "high", "xhigh", "max"].contains(&e.as_str()) {
            bail!("--effort deve ser low|medium|high|xhigh|max");
        }
    }
    let max_tokens = a.max_tokens.unwrap_or_else(|| default_max_tokens(a.mode, &mi));
    if max_tokens == 0 || max_tokens > mi.max_output_tokens {
        bail!("--max-tokens {max_tokens} fora de 1..={} para {}", mi.max_output_tokens, a.model);
    }

    let classes = match &a.types {
        Some(p) if p.exists() => Some(Classes::load(p)?),
        Some(p) if a.allow_missing_types => {
            eprintln!("aviso: {} não existe; prompts sem layout factual (--allow-missing-types)", p.display());
            None
        }
        Some(p) => bail!("{} não existe (rode o Passo 5.1 `sc-analyze types` ou use --allow-missing-types)", p.display()),
        None if a.allow_missing_types => None,
        None => bail!("--types é obrigatório (ou --allow-missing-types)"),
    };
    let annotations = match &a.annotations {
        Some(p) => Some(Annotations::load(p)?),
        None => None,
    };
    if let Some(h) = &a.headers {
        if !h.is_dir() {
            bail!("--headers {} não é diretório", h.display());
        }
    }

    let file = parse_lifted_file(&a.recomp_file)?;
    let recomp_str = a.recomp_file.to_string_lossy().to_string();
    let ctx = FactualCtx { classes: classes.as_ref(), annotations: annotations.as_ref(), headers_dir: a.headers.as_deref() };
    let system = system_prompt(a.mode);
    let opts = ReqOpts { mode: a.mode, max_tokens, effort: a.effort.clone(), structured: !a.no_structured };

    let mut fns: Vec<_> = file.functions.iter().filter(|f| a.only.is_empty() || a.only.contains(&f.addr)).collect();
    for want in &a.only {
        if !file.functions.iter().any(|f| f.addr == *want) {
            bail!("--only 0x{want:x}: função não encontrada (ou é override manual) em {recomp_str}");
        }
    }
    if let Some(n) = a.limit {
        fns.truncate(n);
    }
    if fns.is_empty() {
        bail!("nenhuma função selecionada em {recomp_str}");
    }

    let mut out_txt = String::new();
    let mut idx = Index {
        generator: format!("sc-migrate {}", env!("CARGO_PKG_VERSION")),
        mode: a.mode,
        model: a.model.clone(),
        recomp_file: recomp_str.clone(),
        module: file.module.clone(),
        requests: vec![],
    };
    for f in &fns {
        let user = user_prompt(f, &file, &recomp_str, &ctx);
        let req = batch_request(&a.model, &mi, f.addr, &system, &user, &opts);
        out_txt.push_str(&serde_json::to_string(&req)?);
        out_txt.push('\n');
        idx.requests.push(IndexEntry {
            custom_id: req["custom_id"].as_str().unwrap().to_string(),
            addr: format!("0x{:x}", f.addr),
            size: format!("0x{:x}", f.size),
            symbol: f.symbol.clone(),
            demangled: f.demangled.clone(),
            owner: f.owner.clone(),
        });
    }
    if let Some(d) = a.out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&a.out, &out_txt).with_context(|| format!("gravando {}", a.out.display()))?;
    std::fs::write(index_path(&a.out), serde_json::to_string_pretty(&idx)? + "\n")?;

    let j = validate_jsonl(&a.out)?;
    let est = estimate_jsonl(&j, a.price_override, None)?;
    println!(
        "{}: {} requisições ({} B), modo {}, modelo {}; puladas (override manual): {}",
        a.out.display(),
        j.lines.len(),
        j.bytes,
        a.mode.as_str(),
        a.model,
        file.skipped_manual.len()
    );
    println!(
        "contexto factual: classes.json {} | anotações {} | headers {}",
        classes.as_ref().map(|c| format!("{} classes", c.len())).unwrap_or("ausente".into()),
        annotations.as_ref().map(|x| format!("{} entradas", x.len())).unwrap_or("ausente".into()),
        a.headers.as_ref().map(|h| h.display().to_string()).unwrap_or("ausente".into())
    );
    println!("JSONL válido: JSON por linha OK, custom_id únicos OK; índice em {}", index_path(&a.out).display());
    Ok((j, est))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::extract::FIXTURE;

    fn tmpdir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("scm-prep-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn prepare_fixture_both_modes() {
        let d = tmpdir("modes");
        let cpp = d.join("GBEcoGameEffect.cpp");
        std::fs::write(&cpp, FIXTURE).unwrap();
        let types = d.join("classes.json");
        std::fs::write(&types, r#"{"classes":[{"name":"GB::cEcoGameEffect","size":112,"fields":[{"offset":"0x60","size":8,"name":"field_60"}]}]}"#).unwrap();
        for (mode, model) in [(Mode::HaikuCommands, "claude-haiku-4-5-20251001"), (Mode::MigrateCpp, "claude-sonnet-5-5")] {
            let out = d.join(format!("{}.jsonl", mode.tag()));
            let a = PrepareArgs {
                types: Some(types.clone()),
                allow_missing_types: false,
                annotations: None,
                headers: None,
                recomp_file: cpp.clone(),
                mode,
                model: model.into(),
                out: out.clone(),
                max_tokens: None,
                effort: None,
                no_structured: false,
                only: vec![],
                limit: None,
                price_override: None,
            };
            let (j, est) = run(&a).unwrap();
            assert_eq!(j.lines.len(), 2);
            assert!(est.upper_bound_cost_usd >= est.expected_cost_usd);
            assert!(est.standard_upper_bound_cost_usd > est.upper_bound_cost_usd);
            let v = &j.values[0];
            assert_eq!(v["custom_id"], format!("{}-1009200c0", mode.tag()));
            assert_eq!(v["params"]["model"], model);
            let user = v["params"]["messages"][0]["content"].as_str().unwrap();
            assert!(user.contains("GB::cEcoGameEffect::cEcoGameEffect(GB::cEcoGameDescription*)"));
            assert!(user.contains("\"field_60\""), "layout factual no prompt");
            assert!(user.contains("0x100920140: GB::cEcoGameEffect::~cEcoGameEffect()"));
            assert!(v["params"]["output_config"]["format"]["schema"]["required"].is_array());
            assert!(index_path(&out).exists());
        }
    }

    #[test]
    fn effort_rejected_on_haiku45_and_retired_model() {
        let d = tmpdir("effort");
        let cpp = d.join("x.cpp");
        std::fs::write(&cpp, FIXTURE).unwrap();
        let mut a = PrepareArgs {
            types: None,
            allow_missing_types: true,
            annotations: None,
            headers: None,
            recomp_file: cpp,
            mode: Mode::HaikuCommands,
            model: "claude-haiku-4-5".into(),
            out: d.join("o.jsonl"),
            max_tokens: None,
            effort: Some("low".into()),
            no_structured: false,
            only: vec![],
            limit: None,
            price_override: None,
        };
        assert!(run(&a).is_err());
        a.effort = None;
        a.model = "claude-sonnet-4-5-20250929".into();
        assert!(run(&a).unwrap_err().to_string().contains("aposentado"));
    }

    #[test]
    fn jsonl_duplicates_and_bad_json() {
        let d = tmpdir("jsonl");
        let p = d.join("a.jsonl");
        let line = r#"{"custom_id":"hc-1","params":{"model":"claude-haiku-4-5","max_tokens":10,"messages":[{"role":"user","content":"x"}]}}"#;
        std::fs::write(&p, format!("{line}\n{line}\n")).unwrap();
        assert!(validate_jsonl(&p).unwrap_err().to_string().contains("duplicado"));
        std::fs::write(&p, format!("{line}\n{{oops\n")).unwrap();
        assert!(validate_jsonl(&p).unwrap_err().to_string().contains("JSON inválido"));
        std::fs::write(&p, format!("{line}\n")).unwrap();
        let j = validate_jsonl(&p).unwrap();
        let e = estimate_jsonl(&j, None, Some(&[1_000_000])).unwrap();
        // 1M entrada × $1 × 0.5 + 10 saída
        assert!((e.upper_bound_cost_usd - (0.5 + 10.0 * 5.0 / 1e6 * 0.5)).abs() < 1e-9);
    }
}
