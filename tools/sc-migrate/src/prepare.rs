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
/// Divisão automática padrão (margem sob os limites da API).
pub const DEFAULT_SPLIT_REQUESTS: usize = 5_000;
pub const DEFAULT_SPLIT_BYTES: usize = 200 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IndexEntry {
    pub custom_id: String,
    pub addr: String,
    pub size: String,
    pub symbol: String,
    pub demangled: String,
    pub owner: Option<String>,
    /// Arquivo levantado de origem (lotes multi-arquivo).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recomp_file: Option<String>,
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
    /// Arquivos levantados explícitos (repetível).
    pub recomp_files: Vec<PathBuf>,
    /// Diretórios varridos recursivamente por `*.cpp` levantados (repetível).
    pub recomp_dirs: Vec<PathBuf>,
    pub mode: Mode,
    pub model: String,
    pub out: PathBuf,
    pub max_tokens: Option<u32>,
    pub effort: Option<String>,
    pub no_structured: bool,
    pub only: Vec<u64>,
    pub limit: Option<usize>,
    pub price_override: Option<(f64, f64)>,
    pub filter: Filter,
    /// Listagem x86 no lugar do C++ levantado (ver `prompt::asm_listing`).
    pub asm_only: bool,
    /// Teto de requisições no total (após os filtros, ordem caminho + endereço).
    pub max_requests: Option<usize>,
    /// Divide em partes `<out>_partNN.jsonl` acima destes limites por lote.
    pub split_requests: usize,
    pub split_bytes: usize,
}

/// Filtros de seleção para lotes em massa (foco nas funções reais de classe do jogo).
#[derive(Debug, Clone, Default)]
pub struct Filter {
    /// Prefixos de namespace aceitos (`GB`, `SC`, `SP`): nome demangled começa com `<ns>::`.
    pub namespaces: Vec<String>,
    /// Pula eastl::/std::/rw::, inicializadores globais, thunks, funções de ≤ 1 instrução e
    /// destrutores triviais (≤ 16 bytes).
    pub skip_trivial: bool,
    /// Pula funções com tamanho de máquina menor que isto (bytes).
    pub min_size: u64,
    /// Pula funções com tamanho de máquina maior que isto (bytes; 0 = sem teto).
    pub max_size: u64,
    /// Exige dono (método de classe); pula funções livres.
    pub methods_only: bool,
    /// Endereços já enviados em outros lotes (não reenviar).
    pub exclude_addrs: BTreeSet<u64>,
}

/// Motivo de exclusão (para estatística), ou None se a função entra.
pub fn filter_reason(f: &crate::extract::LiftedFn, flt: &Filter) -> Option<&'static str> {
    let d = f.demangled.as_str();
    if flt.skip_trivial {
        const LIB: &[&str] = &["eastl::", "std::", "rw::", "__gnu_cxx::", "EA::Allocator::", "EA::Thread::"];
        if LIB.iter().any(|p| d.starts_with(p)) {
            return Some("biblioteca/template (eastl/std/rw)");
        }
        if d.starts_with("__cxx_global_var_init") || d.starts_with("_GLOBAL__sub_I") || d.contains("__cxx_global") {
            return Some("inicializador global");
        }
        if d.starts_with("non-virtual thunk") || d.starts_with("virtual thunk") || d.starts_with("covariant return thunk") {
            return Some("thunk");
        }
        let insns = f.code.lines().filter(|l| l.trim_start().starts_with("{ // 0x")).count();
        if insns <= 1 {
            return Some("1 instrução");
        }
        if f.size <= 16 && d.contains("::~") {
            return Some("destrutor trivial ≤ 16 B");
        }
    }
    if !flt.namespaces.is_empty() && !flt.namespaces.iter().any(|ns| d.starts_with(&format!("{ns}::"))) {
        return Some("fora dos namespaces pedidos");
    }
    if flt.exclude_addrs.contains(&f.addr) {
        return Some("já enviado (--exclude-jsonl)");
    }
    if flt.methods_only && f.owner.is_none() {
        return Some("função livre");
    }
    if f.size < flt.min_size {
        return Some("abaixo de --min-size");
    }
    if flt.max_size > 0 && f.size > flt.max_size {
        return Some("acima de --max-size");
    }
    None
}

/// Endereços dos `custom_id` de um JSONL de lote (para `--exclude-jsonl`).
pub fn jsonl_addrs(path: &Path) -> Result<BTreeSet<u64>> {
    let j = validate_jsonl(path)?;
    Ok(j.values.iter().filter_map(|v| v["custom_id"].as_str().and_then(parse_custom_id).map(|(_, a)| a)).collect())
}

/// `*.cpp` levantados sob `dir`, ordenados por caminho.
pub fn lifted_files_in(dir: &Path) -> Result<Vec<PathBuf>> {
    if !dir.is_dir() {
        bail!("--recomp-dir {} não é diretório", dir.display());
    }
    let mut v = Vec::new();
    crate::factual::collect_files(dir, &mut v);
    let mut v: Vec<PathBuf> = v.into_iter().filter(|p| p.extension().and_then(|e| e.to_str()) == Some("cpp")).collect();
    v.sort();
    Ok(v)
}

/// Caminho da parte `n` (1-based) quando o lote é dividido: `x.jsonl` → `x_part01.jsonl`.
pub fn part_path(out: &Path, n: usize) -> PathBuf {
    let stem = out.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "batch".into());
    let ext = out.extension().map(|e| e.to_string_lossy().to_string()).unwrap_or_else(|| "jsonl".into());
    out.with_file_name(format!("{stem}_part{n:02}.{ext}"))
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

    // Arquivos: explícitos + varridos (ordem determinística por caminho, sem repetição).
    let mut paths: Vec<PathBuf> = a.recomp_files.clone();
    for d in &a.recomp_dirs {
        paths.extend(lifted_files_in(d)?);
    }
    let mut seen = BTreeSet::new();
    paths.retain(|p| seen.insert(p.clone()));
    paths.sort();
    if paths.is_empty() {
        bail!("nenhum arquivo levantado (use --recomp-file e/ou --recomp-dir)");
    }
    let ctx = FactualCtx { classes: classes.as_ref(), annotations: annotations.as_ref(), headers_dir: a.headers.as_deref(), asm_only: a.asm_only };
    let system = system_prompt(a.mode);
    let opts = ReqOpts { mode: a.mode, max_tokens, effort: a.effort.clone(), structured: !a.no_structured };

    let mut files = Vec::new();
    for p in &paths {
        files.push((p.to_string_lossy().to_string(), parse_lifted_file(p)?));
    }
    for want in &a.only {
        if !files.iter().any(|(_, f)| f.functions.iter().any(|g| g.addr == *want)) {
            bail!("--only 0x{want:x}: função não encontrada (ou é override manual) nos arquivos dados");
        }
    }
    let mut total_fns = 0usize;
    let mut skipped_manual = 0usize;
    let mut excluded: std::collections::BTreeMap<&'static str, usize> = Default::default();
    let mut sel: Vec<(usize, &crate::extract::LiftedFn)> = Vec::new();
    let mut seen_addr = BTreeSet::new();
    for (fi, (_, file)) in files.iter().enumerate() {
        skipped_manual += file.skipped_manual.len();
        for f in &file.functions {
            total_fns += 1;
            if !a.only.is_empty() && !a.only.contains(&f.addr) {
                continue;
            }
            if let Some(r) = filter_reason(f, &a.filter) {
                *excluded.entry(r).or_default() += 1;
                continue;
            }
            if !seen_addr.insert(f.addr) {
                *excluded.entry("endereço repetido").or_default() += 1;
                continue;
            }
            sel.push((fi, f));
        }
    }
    if let Some(n) = a.limit {
        sel.truncate(n);
    }
    if let Some(n) = a.max_requests {
        if sel.len() > n {
            *excluded.entry("acima de --max-requests").or_default() += sel.len() - n;
            sel.truncate(n);
        }
    }
    if sel.is_empty() {
        bail!("nenhuma função selecionada ({} funções nos arquivos; exclusões: {:?})", total_fns, excluded);
    }

    // Monta as linhas e divide por quantidade/bytes.
    let module = if files.len() == 1 { files[0].1.module.clone() } else { None };
    let recomp_label = if files.len() == 1 { files[0].0.clone() } else { format!("{} arquivos", files.len()) };
    let mut parts: Vec<(String, Index)> = Vec::new();
    let new_index = || Index {
        generator: format!("sc-migrate {}", env!("CARGO_PKG_VERSION")),
        mode: a.mode,
        model: a.model.clone(),
        recomp_file: recomp_label.clone(),
        module: module.clone(),
        requests: vec![],
    };
    let mut cur_txt = String::new();
    let mut cur_idx = new_index();
    for (fi, f) in &sel {
        let (path, file) = &files[*fi];
        let user = user_prompt(f, file, path, &ctx);
        let req = batch_request(&a.model, &mi, f.addr, &system, &user, &opts);
        let line = serde_json::to_string(&req)? + "\n";
        if !cur_idx.requests.is_empty() && (cur_idx.requests.len() >= a.split_requests || cur_txt.len() + line.len() > a.split_bytes) {
            parts.push((std::mem::take(&mut cur_txt), std::mem::replace(&mut cur_idx, new_index())));
        }
        cur_txt.push_str(&line);
        cur_idx.requests.push(IndexEntry {
            custom_id: req["custom_id"].as_str().unwrap().to_string(),
            addr: format!("0x{:x}", f.addr),
            size: format!("0x{:x}", f.size),
            symbol: f.symbol.clone(),
            demangled: f.demangled.clone(),
            owner: f.owner.clone(),
            recomp_file: if files.len() > 1 { Some(path.clone()) } else { None },
        });
    }
    parts.push((cur_txt, cur_idx));
    if let Some(d) = a.out.parent() {
        std::fs::create_dir_all(d)?;
    }
    let n_parts = parts.len();
    let mut total = Estimate::default();
    let mut first_jsonl = None;
    for (i, (txt, idx)) in parts.into_iter().enumerate() {
        let out = if n_parts == 1 { a.out.clone() } else { part_path(&a.out, i + 1) };
        std::fs::write(&out, &txt).with_context(|| format!("gravando {}", out.display()))?;
        std::fs::write(index_path(&out), serde_json::to_string_pretty(&idx)? + "\n")?;
        let j = validate_jsonl(&out)?;
        let est = estimate_jsonl(&j, a.price_override, None)?;
        println!("{}: {} requisições ({} B), modo {}, modelo {}; custo esperado US$ {:.4} (teto US$ {:.4})", out.display(), j.lines.len(), j.bytes, a.mode.as_str(), a.model, est.expected_cost_usd, est.upper_bound_cost_usd);
        total.model = est.model.clone();
        total.requests += est.requests;
        total.input_tokens += est.input_tokens;
        total.expected_output_tokens += est.expected_output_tokens;
        total.max_output_tokens += est.max_output_tokens;
        total.expected_cost_usd += est.expected_cost_usd;
        total.upper_bound_cost_usd += est.upper_bound_cost_usd;
        total.standard_upper_bound_cost_usd += est.standard_upper_bound_cost_usd;
        if first_jsonl.is_none() {
            first_jsonl = Some(j);
        }
    }
    println!(
        "seleção: {} de {} funções em {} arquivo(s) → {} requisição(ões) em {} lote(s); puladas (override manual): {}",
        sel.len(),
        total_fns,
        files.len(),
        total.requests,
        n_parts,
        skipped_manual
    );
    for (r, n) in &excluded {
        println!("  excluídas: {n:>6}  {r}");
    }
    println!(
        "contexto factual: classes.json {} | anotações {} | headers {}",
        classes.as_ref().map(|c| format!("{} classes", c.len())).unwrap_or("ausente".into()),
        annotations.as_ref().map(|x| format!("{} entradas", x.len())).unwrap_or("ausente".into()),
        a.headers.as_ref().map(|h| h.display().to_string()).unwrap_or("ausente".into())
    );
    println!("JSONL válido: JSON por linha OK, custom_id únicos OK; índice em <jsonl>.index.json");
    Ok((first_jsonl.unwrap(), total))
}

// ------------------------------------------------------------------ Rodada 2 (retry-from-verify)

pub struct RetryArgs {
    pub verify_json: PathBuf,
    pub prev_jsonl: PathBuf,
    /// Diretório dos candidatos (padrão: o gravado no verify.json).
    pub candidates: Option<PathBuf>,
    pub out: PathBuf,
    /// Troca o modelo da Rodada 1 (padrão: o mesmo do JSONL anterior).
    pub model: Option<String>,
    pub max_tokens: Option<u32>,
    pub price_override: Option<(f64, f64)>,
}

/// Linhas de cabeçalho que o batch-fetch grava antes do código do modelo.
fn strip_fetch_header(code: &str) -> (String, usize) {
    let lines: Vec<&str> = code.lines().collect();
    let mut k = 0;
    while k < lines.len() && k < 6 {
        let l = lines[k];
        let hdr = l.starts_with("// Candidato migrado por sc-migrate")
            || l.starts_with("// Gate: verify-report")
            || l.starts_with("// notas do modelo:")
            || (k >= 2 && k <= 3 && (regex::Regex::new(r#"^// 0x[0-9a-f]+ size=0x[0-9a-f]+ ""#).unwrap().is_match(l) || (k == 3 && lines[2].starts_with("// 0x") && l.starts_with("// "))));
        if !hdr {
            break;
        }
        k += 1;
    }
    let mut out = lines[k..].join("\n");
    out.push('\n');
    (out, k)
}

/// Diagnóstico com o caminho trocado por `candidate.cpp` e as linhas reajustadas ao código enviado.
fn rebase_diagnostics(diag: &str, file_name: &str, shift: usize) -> String {
    let re = regex::Regex::new(&format!(r"[^\s:]*{}:(\d+):", regex::escape(file_name))).unwrap();
    let re = re.replace_all(diag, |c: &regex::Captures| {
        let n: usize = c[1].parse().unwrap_or(0);
        format!("candidate.cpp:{}:", n.saturating_sub(shift).max(1))
    })
    .to_string();
    // Trechos de código do clang (`   14 |     ...`) com a mesma numeração.
    let snip = regex::Regex::new(r"(?m)^(\s*)(\d+)( \| )").unwrap();
    snip.replace_all(&re, |c: &regex::Captures| {
        let n: usize = c[2].parse().unwrap_or(0);
        let new_n = n.saturating_sub(shift).max(1).to_string();
        let pad = (c[1].len() + c[2].len()).saturating_sub(new_n.len());
        format!("{}{}{}", " ".repeat(pad), new_n, &c[3])
    })
    .to_string()
}

/// Gera a Rodada 2: só as funções que NÃO compilaram no verify.json, como conversa de 3 turnos
/// (prompt original → resposta anterior com o candidato gravado → diagnóstico exato do clang++).
pub fn retry(a: &RetryArgs) -> Result<(Jsonl, Estimate)> {
    let vt = std::fs::read_to_string(&a.verify_json).with_context(|| format!("lendo {}", a.verify_json.display()))?;
    let v: Value = serde_json::from_str(&vt).with_context(|| format!("verify.json inválido {}", a.verify_json.display()))?;
    let cand_dir = match &a.candidates {
        Some(d) => d.clone(),
        None => PathBuf::from(v.get("candidates").and_then(Value::as_str).ok_or_else(|| anyhow!("verify.json sem `candidates`: passe --retry-candidates"))?),
    };
    let flags: Vec<String> = v.get("flags").and_then(Value::as_array).map(|x| x.iter().filter_map(|f| f.as_str().map(str::to_string)).collect()).unwrap_or_default();
    let cxx = v.get("cxx").and_then(Value::as_str).unwrap_or("clang++");
    let prev = validate_jsonl(&a.prev_jsonl)?;
    let prev_idx = load_index(&a.prev_jsonl)?;
    let by_id: std::collections::BTreeMap<String, &Value> = prev.values.iter().map(|x| (x["custom_id"].as_str().unwrap_or_default().to_string(), x)).collect();
    let mut out_txt = String::new();
    let mut idx = Index {
        generator: format!("sc-migrate {} (retry-from-verify {})", env!("CARGO_PKG_VERSION"), a.verify_json.display()),
        mode: Mode::MigrateCpp,
        model: String::new(),
        recomp_file: prev_idx.as_ref().map(|i| i.recomp_file.clone()).unwrap_or_default(),
        module: prev_idx.as_ref().and_then(|i| i.module.clone()),
        requests: vec![],
    };
    let mut missing = 0usize;
    for row in v.get("rows").and_then(Value::as_array).into_iter().flatten() {
        if row.get("compiled").and_then(Value::as_bool) != Some(false) {
            continue;
        }
        let file = row.get("file").and_then(Value::as_str).unwrap_or_default();
        let Some(addr) = row.get("addr").and_then(Value::as_str).and_then(|x| u64::from_str_radix(x.trim_start_matches("0x"), 16).ok()) else { continue };
        let id = crate::schema::custom_id(Mode::MigrateCpp, addr);
        let Some(orig) = by_id.get(&id) else {
            missing += 1;
            eprintln!("aviso: {id} não está em {} (pulado)", a.prev_jsonl.display());
            continue;
        };
        let code = std::fs::read_to_string(cand_dir.join(file)).with_context(|| format!("lendo candidato {file}"))?;
        let (code, shift) = strip_fetch_header(&code);
        let diag = rebase_diagnostics(row.get("diagnostics").and_then(Value::as_str).unwrap_or(""), file, shift);
        let mut params = orig["params"].clone();
        let model = a.model.clone().unwrap_or_else(|| params["model"].as_str().unwrap_or_default().to_string());
        let mi = models::lookup(&model, a.price_override)?;
        params["model"] = Value::String(model.clone());
        if let Some(mt) = a.max_tokens {
            params["max_tokens"] = mt.into();
        }
        if params.pointer("/output_config/effort").is_some() && !mi.effort {
            params["output_config"].as_object_mut().unwrap().remove("effort");
        }
        let prev_answer = serde_json::json!({"addr": format!("0x{addr:x}"), "cpp_code": code, "field_names": [], "const_names": [], "notes": ""});
        let feedback = format!(
            "Compiling your cpp_code ALONE as `candidate.cpp` with `{cxx} {} -c candidate.cpp` failed:\n```\n{}\n```\n\
Return the complete corrected JSON object for function 0x{addr:x}. Fix every error and warning above with the minimal \
change, keep exactly the same observable behavior as the lifted function, and follow all the rules: declare every \
called `sc_fn_<hex>` with `extern \"C\" void sc_fn_<hex>(CpuCtx *ctx);`, no unused variables/parameters/helpers \
(do not keep `saved_rbp`/`saved_rbx` you never restore), no `goto` across initializations, no invented runtime helpers.",
            flags.join(" "),
            diag.trim_end()
        );
        let msgs = params["messages"].as_array_mut().ok_or_else(|| anyhow!("{id}: params sem messages"))?;
        msgs.truncate(1);
        msgs.push(serde_json::json!({"role": "assistant", "content": serde_json::to_string(&prev_answer)?}));
        msgs.push(serde_json::json!({"role": "user", "content": feedback}));
        let req = serde_json::json!({"custom_id": id, "params": params});
        out_txt.push_str(&serde_json::to_string(&req)?);
        out_txt.push('\n');
        idx.model = model;
        let e = prev_idx.as_ref().and_then(|i| i.requests.iter().find(|r| r.custom_id == id).cloned());
        idx.requests.push(e.unwrap_or(IndexEntry {
            custom_id: id.clone(),
            addr: format!("0x{addr:x}"),
            size: "0x0".into(),
            symbol: String::new(),
            demangled: String::new(),
            owner: None,
            recomp_file: None,
        }));
    }
    if idx.requests.is_empty() {
        bail!("nenhuma função a repetir: todas compilaram em {} (ou ausentes do JSONL anterior: {missing})", a.verify_json.display());
    }
    if let Some(d) = a.out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&a.out, &out_txt)?;
    std::fs::write(index_path(&a.out), serde_json::to_string_pretty(&idx)? + "\n")?;
    let j = validate_jsonl(&a.out)?;
    let est = estimate_jsonl(&j, a.price_override, None)?;
    println!("{}: Rodada 2 com {} função(ões) que não compilaram (diagnóstico do clang++ anexado); índice em {}", a.out.display(), j.lines.len(), index_path(&a.out).display());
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
        assert_eq!(Mode::HaikuCommands.default_model(), "claude-haiku-5-5");
        assert_eq!(Mode::MigrateCpp.default_model(), "claude-sonnet-5-5");
        for (mode, model) in [(Mode::HaikuCommands, Mode::HaikuCommands.default_model()), (Mode::MigrateCpp, Mode::MigrateCpp.default_model())] {
            let out = d.join(format!("{}.jsonl", mode.tag()));
            let a = PrepareArgs {
                types: Some(types.clone()),
                allow_missing_types: false,
                annotations: None,
                headers: None,
                recomp_files: vec![cpp.clone()],
                recomp_dirs: vec![],
                mode,
                model: model.into(),
                out: out.clone(),
                max_tokens: None,
                effort: None,
                no_structured: false,
                only: vec![],
                limit: None,
                price_override: None,
                filter: Filter::default(),
                asm_only: false,
                max_requests: None,
                split_requests: DEFAULT_SPLIT_REQUESTS,
                split_bytes: DEFAULT_SPLIT_BYTES,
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
            recomp_files: vec![cpp],
            recomp_dirs: vec![],
            mode: Mode::HaikuCommands,
            model: "claude-haiku-4-5".into(),
            out: d.join("o.jsonl"),
            max_tokens: None,
            effort: Some("low".into()),
            no_structured: false,
            only: vec![],
            limit: None,
            price_override: None,
            filter: Filter::default(),
                asm_only: false,
            max_requests: None,
            split_requests: DEFAULT_SPLIT_REQUESTS,
            split_bytes: DEFAULT_SPLIT_BYTES,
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

    #[test]
    fn retry_builds_three_turn_requests_for_failures_only() {
        let d = tmpdir("retry");
        let cpp = d.join("GBEcoGameEffect.cpp");
        std::fs::write(&cpp, FIXTURE).unwrap();
        let prev = d.join("r1.jsonl");
        let mut a = PrepareArgs {
            types: None,
            allow_missing_types: true,
            annotations: None,
            headers: None,
            recomp_files: vec![cpp.clone()],
            recomp_dirs: vec![],
            mode: Mode::MigrateCpp,
            model: "claude-sonnet-4-6".into(),
            out: prev.clone(),
            max_tokens: None,
            effort: None,
            no_structured: false,
            only: vec![],
            limit: None,
            price_override: None,
            filter: Filter::default(),
                asm_only: false,
            max_requests: None,
            split_requests: DEFAULT_SPLIT_REQUESTS,
            split_bytes: DEFAULT_SPLIT_BYTES,
        };
        run(&a).unwrap();
        let cands = d.join("cands");
        std::fs::create_dir_all(&cands).unwrap();
        std::fs::write(cands.join("sc_fn_1009200c0.cpp"), "// Candidato migrado por sc-migrate batch-fetch (lote x, m): NÃO APROVADO.\n// Gate: verify-report ...\n// 0x1009200c0 size=0x80 \"__ZN\"\n// GB::cEcoGameEffect::cEcoGameEffect()\n#include \"sc_runtime.h\"\nint f() { int saved_rbp; return 0; }\n").unwrap();
        let vj = d.join("verify.json");
        let cd = cands.display().to_string();
        std::fs::write(&vj, serde_json::json!({
            "candidates": cd, "cxx": "clang++", "flags": ["-std=c++20", "-Werror"],
            "rows": [
                {"file": "sc_fn_1009200c0.cpp", "addr": "0x1009200c0", "compiled": false,
                 "diagnostics": format!("{cd}/sc_fn_1009200c0.cpp:6:14: error: unused variable 'saved_rbp' [-Werror,-Wunused-variable]")},
                {"file": "sc_fn_100920140.cpp", "addr": "0x100920140", "compiled": true, "diagnostics": ""}
            ]}).to_string()).unwrap();
        let out = d.join("r2.jsonl");
        let (j, est) = retry(&RetryArgs { verify_json: vj, prev_jsonl: prev.clone(), candidates: None, out: out.clone(), model: None, max_tokens: None, price_override: None }).unwrap();
        assert_eq!(j.lines.len(), 1);
        assert!(est.upper_bound_cost_usd > 0.0);
        let m = j.values[0]["params"]["messages"].as_array().unwrap();
        assert_eq!(m.len(), 3);
        assert_eq!(m[1]["role"], "assistant");
        let prev_ans: Value = serde_json::from_str(m[1]["content"].as_str().unwrap()).unwrap();
        assert!(prev_ans["cpp_code"].as_str().unwrap().starts_with("#include \"sc_runtime.h\""));
        let fb = m[2]["content"].as_str().unwrap();
        assert!(fb.contains("candidate.cpp:2:14: error: unused variable 'saved_rbp'"), "{fb}");
        assert!(fb.contains("-std=c++20 -Werror"));
        assert_eq!(j.values[0]["custom_id"], "cpp-1009200c0");
        // Seleção multi-arquivo + filtro: namespace GB só pega métodos GB::.
        a.out = d.join("ns.jsonl");
        a.mode = Mode::HaikuCommands;
        a.model = "claude-haiku-4-5".into();
        a.filter.namespaces = vec!["EA".into()];
        assert!(run(&a).is_err());
        a.filter.namespaces = vec!["GB".into()];
        a.split_requests = 1;
        let (_, est) = run(&a).unwrap();
        assert_eq!(est.requests, 2);
        assert!(part_path(&a.out, 1).exists() && part_path(&a.out, 2).exists());
    }
}
