//! `smoke-test`, `batch-submit`, `batch-status`, `batch-fetch`.

use crate::api::Client;
use crate::models;
use crate::prepare::{estimate_jsonl, load_index, validate_jsonl, Estimate, Index};
use crate::renames::{self, EntryStatus, RenamesFile};
use crate::schema::{self, message_text, parse_custom_id, parse_json_text, validate, Parsed};
use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

fn api_error_hint(status: u16, body: &Value) -> String {
    let et = body.pointer("/error/type").and_then(Value::as_str).unwrap_or("?");
    let msg = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("");
    let hint = match status {
        401 => "chave não autenticou (authentication_error)",
        403 => "chave sem permissão para este recurso",
        404 => "recurso/modelo não encontrado (nome do modelo aceito?)",
        400 => "requisição inválida (parâmetro/modelo)",
        429 => "rate limit; tente de novo mais tarde",
        500..=599 => "erro do servidor/sobrecarga; tente de novo",
        _ => "",
    };
    format!("HTTP {status} {et}: {msg} {}", if hint.is_empty() { String::new() } else { format!("[{hint}]") })
}

/// Valida uma Message (resposta da Messages API ou `result.message` do lote) contra o modo.
pub fn check_message(msg: &Value, custom_id: &str) -> Result<Parsed> {
    let (mode, addr) = parse_custom_id(custom_id).ok_or_else(|| anyhow!("custom_id `{custom_id}` fora do padrão <hc|cpp>-<addr>"))?;
    let text = message_text(msg)?;
    let v = parse_json_text(&text)?;
    validate(mode, addr, &v)
}

// ------------------------------------------------------------------ auto-declarador

/// Passo mecânico determinístico aplicado a cada candidato `migrate-cpp`: todo identificador
/// `sc_fn_<hex>` usado no código (exceto a própria função) sem declaração `extern "C" void
/// sc_fn_<hex>(` ganha `extern "C" void sc_fn_<hex>(CpuCtx *ctx);`, em ordem de endereço, logo após
/// o último `#include` (ou no topo, se não houver). Devolve (código, endereços declarados).
pub fn auto_declare(code: &str, self_addr: u64) -> (String, Vec<u64>) {
    use regex::Regex;
    use std::sync::OnceLock;
    static USE: OnceLock<Regex> = OnceLock::new();
    static DECL: OnceLock<Regex> = OnceLock::new();
    let use_re = USE.get_or_init(|| Regex::new(r"\bsc_fn_([0-9a-fA-F]+)\b").unwrap());
    let decl_re = DECL.get_or_init(|| Regex::new(r#"extern\s+"C"\s+void\s+sc_fn_([0-9a-fA-F]+)\s*\("#).unwrap());
    // Ignora menções em comentários `//` e `/* */` e em literais de string.
    let stripped = strip_comments_and_strings(code);
    let declared: std::collections::BTreeSet<u64> =
        decl_re.captures_iter(&stripped).filter_map(|c| u64::from_str_radix(&c[1], 16).ok()).collect();
    let mut need: std::collections::BTreeSet<u64> = std::collections::BTreeSet::new();
    for c in use_re.captures_iter(&stripped) {
        if let Ok(a) = u64::from_str_radix(&c[1], 16) {
            if a != self_addr && !declared.contains(&a) {
                need.insert(a);
            }
        }
    }
    if need.is_empty() {
        return (code.to_string(), vec![]);
    }
    let mut block = String::from("// auto-declarador (sc-migrate batch-fetch): funções guest chamadas por este candidato\n");
    for a in &need {
        let _ = writeln!(block, "extern \"C\" void sc_fn_{a:x}(CpuCtx *ctx);");
    }
    // Ponto de inserção: depois da última linha `#include` de nível superior.
    let mut insert_at = 0usize;
    let mut pos = 0usize;
    for line in code.split_inclusive('\n') {
        if line.trim_start().starts_with("#include") {
            insert_at = pos + line.len();
        }
        pos += line.len();
    }
    let mut out = String::with_capacity(code.len() + block.len() + 2);
    out.push_str(&code[..insert_at]);
    if insert_at > 0 && !out.ends_with('\n') {
        out.push('\n');
    }
    if insert_at > 0 {
        out.push('\n');
    }
    out.push_str(&block);
    if insert_at == 0 {
        out.push('\n');
    }
    out.push_str(&code[insert_at..]);
    (out, need.into_iter().collect())
}

/// Substitui comentários e literais de string/char por espaços (mantém offsets e quebras de linha).
fn strip_comments_and_strings(code: &str) -> String {
    let b = code.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if c == b'/' && i + 1 < b.len() && b[i + 1] == b'/' {
            while i < b.len() && b[i] != b'\n' {
                out.push(b' ');
                i += 1;
            }
        } else if c == b'/' && i + 1 < b.len() && b[i + 1] == b'*' {
            out.extend_from_slice(b"  ");
            i += 2;
            while i < b.len() && !(b[i] == b'*' && i + 1 < b.len() && b[i + 1] == b'/') {
                out.push(if b[i] == b'\n' { b'\n' } else { b' ' });
                i += 1;
            }
            if i < b.len() {
                out.extend_from_slice(b"  ");
                i += 2;
            }
        } else if c == b'"' || c == b'\'' {
            // `extern "C"` precisa sobreviver: preserva literais curtos sem identificadores sc_fn_.
            let q = c;
            let start = i;
            i += 1;
            while i < b.len() && b[i] != q && b[i] != b'\n' {
                if b[i] == b'\\' {
                    i += 1;
                }
                i += 1;
            }
            let end = (i + 1).min(b.len());
            let lit = &b[start..end];
            if lit.windows(6).any(|w| w == b"sc_fn_") {
                out.extend(std::iter::repeat_n(b' ', lit.len()));
            } else {
                out.extend_from_slice(lit);
            }
            i = end;
        } else {
            out.push(c);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_default()
}

// ------------------------------------------------------------------ smoke-test

pub struct SmokeOutcome {
    pub ok: bool,
    pub lines: Vec<String>,
}

pub fn smoke_test(client: &Client, jsonl: &Path, save: Option<&Path>) -> Result<SmokeOutcome> {
    let j = validate_jsonl(jsonl)?;
    let first = &j.values[0];
    let id = first["custom_id"].as_str().unwrap_or_default().to_string();
    let params = first["params"].clone();
    let model = params["model"].as_str().unwrap_or_default().to_string();
    let mut lines = vec![format!("requisição 1/{}: custom_id={id} modelo={model}", j.values.len())];
    let body = serde_json::to_vec(&params)?;
    let resp = client.request("POST", "/v1/messages", Some(&body))?;
    let mut ok = true;
    let v = resp.json().unwrap_or(Value::Null);
    if let Some(p) = save {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, &resp.body)?;
        lines.push(format!("resposta bruta salva em {}", p.display()));
    }
    if resp.status == 200 {
        lines.push("✓ autenticação: HTTP 200".into());
    } else {
        lines.push(format!("✗ {}", api_error_hint(resp.status, &v)));
        return Ok(SmokeOutcome { ok: false, lines });
    }
    match v.get("model").and_then(Value::as_str) {
        Some(m) => lines.push(format!("✓ modelo aceito: {m}")),
        None => {
            ok = false;
            lines.push("✗ resposta sem campo `model`".into());
        }
    }
    let in_t = v.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0);
    let out_t = v.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0);
    if let Ok(mi) = models::lookup(&model, None) {
        lines.push(format!(
            "  uso: {in_t} in / {out_t} out → US$ {:.5} (preço padrão; no lote sai US$ {:.5})",
            models::cost_usd(&mi, in_t, out_t, false),
            models::cost_usd(&mi, in_t, out_t, true)
        ));
    }
    match check_message(&v, &id) {
        Ok(p) => {
            let summary = match &p {
                Parsed::Commands(c) => format!(
                    "{} renames, {} const_names, {} field_types, {} local_renames",
                    c.renames.len(),
                    c.const_names.len(),
                    c.field_types.len(),
                    c.local_renames.len()
                ),
                Parsed::Migrated(m) => format!("cpp_code {} B, {} field_names", m.cpp_code.len(), m.field_names.len()),
            };
            lines.push(format!("✓ resposta obedece ao esquema JSON e parseia 100% ({summary})"));
        }
        Err(e) => {
            ok = false;
            lines.push(format!("✗ esquema: {e:#}"));
        }
    }
    Ok(SmokeOutcome { ok, lines })
}

// ------------------------------------------------------------------ meta

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatchMeta {
    pub batch_id: String,
    pub api_base: String,
    pub api_version: String,
    pub jsonl: String,
    pub requests: usize,
    pub estimate: Estimate,
    pub submitted_at_unix: u64,
    pub processing_status: String,
    #[serde(default)]
    pub request_counts: Value,
    #[serde(default)]
    pub results_url: Option<String>,
    #[serde(default)]
    pub ended_at: Option<String>,
}

impl BatchMeta {
    pub fn load(p: &Path) -> Result<Self> {
        let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
        let m: BatchMeta = serde_json::from_str(&t).with_context(|| format!("meta inválido {}", p.display()))?;
        if m.batch_id.is_empty() || !m.batch_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
            bail!("batch_id inválido em {}", p.display());
        }
        Ok(m)
    }
    pub fn save(&self, p: &Path) -> Result<()> {
        if let Some(d) = p.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::write(p, serde_json::to_string_pretty(self)? + "\n")?;
        Ok(())
    }
    fn update_from(&mut self, v: &Value) {
        if let Some(s) = v.get("processing_status").and_then(Value::as_str) {
            self.processing_status = s.to_string();
        }
        if let Some(c) = v.get("request_counts") {
            self.request_counts = c.clone();
        }
        self.results_url = v.get("results_url").and_then(Value::as_str).map(str::to_string);
        self.ended_at = v.get("ended_at").and_then(Value::as_str).map(str::to_string);
    }
}

// ------------------------------------------------------------------ submit

pub struct SubmitArgs<'a> {
    pub jsonl: &'a Path,
    pub out_meta: &'a Path,
    pub confirm: bool,
    pub max_cost_usd: Option<f64>,
    pub price_override: Option<(f64, f64)>,
}

/// Portão de custo, sem rede: exige --confirm ou --max-cost-usd; aborta se o teto passar do limite.
pub fn submit_gate(a: &SubmitArgs) -> Result<(crate::prepare::Jsonl, Estimate)> {
    let j = validate_jsonl(a.jsonl)?;
    let est = estimate_jsonl(&j, a.price_override, None)?;
    est.print();
    if let Some(max) = a.max_cost_usd {
        if est.upper_bound_cost_usd > max {
            bail!("teto estimado US$ {:.4} > --max-cost-usd {max:.4}: abortado (reduza --max-tokens/--limit ou aumente o teto)", est.upper_bound_cost_usd);
        }
    } else if !a.confirm {
        bail!("batch-submit exige --confirm explícito ou --max-cost-usd <teto>");
    }
    Ok((j, est))
}

pub fn submit(client: &Client, a: &SubmitArgs) -> Result<BatchMeta> {
    let (j, est) = submit_gate(a)?;
    let mut body = String::with_capacity(j.bytes + 32);
    body.push_str("{\"requests\":[");
    body.push_str(&j.lines.join(","));
    body.push_str("]}");
    let resp = client.request("POST", "/v1/messages/batches", Some(body.as_bytes()))?;
    let v = resp.json().unwrap_or(Value::Null);
    if resp.status != 200 {
        bail!("criação do lote falhou: {}", api_error_hint(resp.status, &v));
    }
    let id = v.get("id").and_then(Value::as_str).ok_or_else(|| anyhow!("resposta sem `id`: {}", resp.body_snippet()))?;
    let mut meta = BatchMeta {
        batch_id: id.to_string(),
        api_base: client.base.clone(),
        api_version: client.version.clone(),
        jsonl: a.jsonl.to_string_lossy().to_string(),
        requests: j.lines.len(),
        estimate: est,
        submitted_at_unix: std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
        processing_status: String::new(),
        request_counts: Value::Null,
        results_url: None,
        ended_at: None,
    };
    meta.update_from(&v);
    if meta.batch_id.is_empty() || !meta.batch_id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-') {
        bail!("batch_id inesperado `{}`", meta.batch_id);
    }
    meta.save(a.out_meta)?;
    Ok(meta)
}

// ------------------------------------------------------------------ status

pub fn status(client: &Client, meta_path: &Path) -> Result<BatchMeta> {
    let mut meta = BatchMeta::load(meta_path)?;
    let resp = client.request("GET", &format!("/v1/messages/batches/{}", meta.batch_id), None)?;
    let v = resp.json().unwrap_or(Value::Null);
    if resp.status != 200 {
        bail!("consulta do lote falhou: {}", api_error_hint(resp.status, &v));
    }
    meta.update_from(&v);
    meta.save(meta_path)?;
    Ok(meta)
}

pub fn print_status(m: &BatchMeta) {
    println!("lote {}: processing_status={}", m.batch_id, m.processing_status);
    let c = &m.request_counts;
    let g = |k: &str| c.get(k).and_then(Value::as_u64).unwrap_or(0);
    println!(
        "  request_counts: processing={} succeeded={} errored={} canceled={} expired={} (total {})",
        g("processing"),
        g("succeeded"),
        g("errored"),
        g("canceled"),
        g("expired"),
        m.requests
    );
    if let Some(u) = &m.results_url {
        println!("  results_url: {u}");
    }
}

// ------------------------------------------------------------------ fetch

pub struct FetchArgs {
    pub meta: PathBuf,
    pub out: PathBuf,
    pub from_file: Option<PathBuf>,
    pub wait: bool,
    pub poll_secs: u64,
    pub renames_out: PathBuf,
    pub candidates_dir: PathBuf,
    pub report: Option<PathBuf>,
}

/// (escopo, from) → destino → [(custom_id, evidência)].
type RenameVotes = BTreeMap<(String, String), BTreeMap<String, Vec<(String, String)>>>;

#[derive(Debug, Default, Serialize)]
pub struct FetchSummary {
    pub total: usize,
    pub succeeded_valid: usize,
    pub succeeded_invalid: usize,
    pub errored: usize,
    pub canceled: usize,
    pub expired: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub actual_cost_usd: f64,
    pub renames_appended: usize,
    pub candidates_written: usize,
    /// Respostas migrate-cpp salvas item a item (código válido, metadados inválidos descartados).
    pub salvaged: usize,
    /// Candidatos que receberam declarações `extern "C"` injetadas pelo auto-declarador.
    pub candidates_patched: usize,
    /// Total de declarações `extern "C" void sc_fn_<hex>(CpuCtx *ctx);` injetadas.
    pub decls_injected: usize,
    pub rows: Vec<Value>,
}

fn sanitize_comment(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

pub fn fetch(client: Option<&Client>, a: &FetchArgs) -> Result<FetchSummary> {
    let mut meta = BatchMeta::load(&a.meta)?;
    let results_path = match &a.from_file {
        Some(p) => p.clone(),
        None => {
            let client = client.ok_or_else(|| anyhow!("sem cliente HTTP"))?;
            loop {
                meta = status(client, &a.meta)?;
                if meta.processing_status == "ended" {
                    break;
                }
                if !a.wait {
                    print_status(&meta);
                    bail!("lote ainda em `{}`; rode de novo mais tarde ou use --wait", meta.processing_status);
                }
                eprintln!("lote em `{}`; nova consulta em {} s", meta.processing_status, a.poll_secs);
                std::thread::sleep(std::time::Duration::from_secs(a.poll_secs));
            }
            let url = meta.results_url.clone().ok_or_else(|| anyhow!("lote `ended` sem results_url"))?;
            let code = client.download(&url, &a.out)?;
            if code != 200 {
                let body = std::fs::read(&a.out).unwrap_or_default();
                let v: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
                bail!("download dos resultados falhou: {}", api_error_hint(code, &v));
            }
            a.out.clone()
        }
    };
    let index: Option<Index> = load_index(Path::new(&meta.jsonl))?;
    let by_id: BTreeMap<String, crate::prepare::IndexEntry> =
        index.as_ref().map(|i| i.requests.iter().map(|r| (r.custom_id.clone(), r.clone())).collect()).unwrap_or_default();
    let model = index.as_ref().map(|i| i.model.clone()).unwrap_or_else(|| meta.estimate.model.clone());
    let mi = models::lookup(&model, None).ok();

    let txt = std::fs::read_to_string(&results_path).with_context(|| format!("lendo {}", results_path.display()))?;
    let mut s = FetchSummary::default();
    // Agregação de comandos: chave → (destino → [custom_ids]).
    let mut ren: RenameVotes = BTreeMap::new();
    let mut consts: BTreeMap<(String, String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut ftypes: BTreeMap<(String, String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut locals: BTreeMap<(String, String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut lines: Vec<Value> = Vec::new();
    for (i, l) in txt.lines().enumerate() {
        if l.trim().is_empty() {
            continue;
        }
        lines.push(serde_json::from_str(l).map_err(|e| anyhow!("{}:{}: JSON inválido: {e}", results_path.display(), i + 1))?);
    }
    // Resultados chegam em qualquer ordem: ordena por custom_id para saída determinística.
    lines.sort_by(|x, y| x["custom_id"].as_str().cmp(&y["custom_id"].as_str()));
    for v in &lines {
        s.total += 1;
        let id = v["custom_id"].as_str().unwrap_or_default().to_string();
        let ty = v.pointer("/result/type").and_then(Value::as_str).unwrap_or("?");
        let demangled = by_id.get(&id).map(|e| e.demangled.clone()).unwrap_or_default();
        let owner = by_id.get(&id).and_then(|e| e.owner.clone());
        let mut row = json!({"custom_id": id, "function": demangled, "result": ty});
        match ty {
            "succeeded" => {
                let msg = &v["result"]["message"];
                let it = msg.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0);
                let ot = msg.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0);
                s.input_tokens += it;
                s.output_tokens += ot;
                if let Some(mi) = &mi {
                    // Por requisição: a faixa de prompt longo (Haiku 5.5 > 100K) vale por requisição.
                    s.actual_cost_usd += models::request_cost_usd(mi, it, ot, true);
                }
                // migrate-cpp: salva o código quando só field_names/const_names são inválidos.
                let checked = match check_message(msg, &id) {
                    Err(e) => match (|| -> Result<Parsed> {
                        let (mode, addr) = parse_custom_id(&id).ok_or_else(|| anyhow!("custom_id"))?;
                        if mode != schema::Mode::MigrateCpp {
                            bail!("não salvável");
                        }
                        let v = parse_json_text(&message_text(msg)?)?;
                        let (m, dropped) = schema::salvage_migrated(addr, &v)?;
                        s.salvaged += 1;
                        eprintln!("{id}: salvo item a item ({dropped} field/const_names inválidos descartados; erro original: {e:#})");
                        Ok(Parsed::Migrated(m))
                    })() {
                        Ok(p) => Ok(p),
                        Err(_) => Err(e),
                    },
                    ok => ok,
                };
                match checked {
                    Ok(Parsed::Commands(c)) => {
                        s.succeeded_valid += 1;
                        row["detail"] = json!(format!("{} renames, {} consts, {} field_types, {} locals", c.renames.len(), c.const_names.len(), c.field_types.len(), c.local_renames.len()));
                        for r in c.renames {
                            ren.entry((r.scope, r.from)).or_default().entry(r.to).or_default().push((id.clone(), r.evidence));
                        }
                        for k in c.const_names {
                            let scope = if k.scope.is_empty() { owner.clone().unwrap_or_default() } else { k.scope };
                            if scope.is_empty() {
                                continue;
                            }
                            let val = schema::norm_const_value(&k.value).unwrap_or(k.value);
                            consts.entry((scope, k.name)).or_default().entry(val).or_default().push(id.clone());
                        }
                        for f in c.field_types {
                            let off = schema::norm_offset(&f.offset).unwrap_or(f.offset);
                            ftypes.entry((f.class, off)).or_default().entry(f.ty).or_default().push(id.clone());
                        }
                        for l in c.local_renames {
                            locals.entry((l.function, l.from)).or_default().entry(l.to).or_default().push(id.clone());
                        }
                    }
                    Ok(Parsed::Migrated(m)) => {
                        s.succeeded_valid += 1;
                        let (_, addr) = parse_custom_id(&id).unwrap();
                        std::fs::create_dir_all(&a.candidates_dir)?;
                        let path = a.candidates_dir.join(format!("sc_fn_{addr:x}.cpp"));
                        let entry = by_id.get(&id);
                        let mut c = String::new();
                        let _ = writeln!(c, "// Candidato migrado por sc-migrate batch-fetch (lote {}, {}): NÃO APROVADO.", meta.batch_id, model);
                        let _ = writeln!(c, "// Gate: verify-report (compila) + diferencial + 1.000 ticks com save idêntico antes de ir para src/manual/.");
                        if let Some(e) = entry {
                            let _ = writeln!(c, "// 0x{addr:x} size={} \"{}\"", e.size, e.symbol);
                            let _ = writeln!(c, "// {}", sanitize_comment(&e.demangled));
                        }
                        if !m.notes.is_empty() {
                            let _ = writeln!(c, "// notas do modelo: {}", sanitize_comment(&m.notes));
                        }
                        let (code, injected) = auto_declare(&m.cpp_code, addr);
                        s.decls_injected += injected.len();
                        if !injected.is_empty() {
                            s.candidates_patched += 1;
                        }
                        c.push_str(&code);
                        if !c.ends_with('\n') {
                            c.push('\n');
                        }
                        std::fs::write(&path, c)?;
                        s.candidates_written += 1;
                        row["detail"] = json!(format!("{} ({} B)", path.display(), m.cpp_code.len()));
                        for f in m.field_names {
                            let off = schema::norm_offset(&f.offset).unwrap_or(f.offset);
                            // Convenção dos headers do sc-analyze types (`m_0x60`); apply-renames aceita também `field_60`.
                            let from = format!("m_{off}");
                            ren.entry((f.class, from)).or_default().entry(f.name).or_default().push((id.clone(), format!("field_names (tipo {})", f.ty)));
                        }
                        if let Some(o) = &owner {
                            for k in m.const_names {
                                let val = schema::norm_const_value(&k.value).unwrap_or(k.value);
                                consts.entry((o.clone(), k.name)).or_default().entry(val).or_default().push(id.clone());
                            }
                        }
                    }
                    Err(e) => {
                        s.succeeded_invalid += 1;
                        row["detail"] = json!(format!("inválida: {e:#}"));
                    }
                }
            }
            "errored" => {
                s.errored += 1;
                row["detail"] = v.pointer("/result/error").cloned().unwrap_or(Value::Null);
            }
            "canceled" => s.canceled += 1,
            "expired" => s.expired += 1,
            _ => {}
        }
        s.rows.push(row);
    }

    // Comandos agregados → renames.toml (status proposed; divergência → conflict).
    let src = |ids: &[String]| format!("batch:{}:{}", meta.batch_id, ids.join(","));
    let mut new = RenamesFile { schema_version: renames::SCHEMA_VERSION, ..Default::default() };
    for ((scope, from), tos) in ren {
        let mut ranked: Vec<_> = tos.into_iter().collect();
        ranked.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then(a.0.cmp(&b.0)));
        let conflict = ranked.len() > 1;
        let (to, votes) = ranked[0].clone();
        let ids: Vec<String> = votes.iter().map(|(i, _)| i.clone()).collect();
        new.rename.push(renames::Rename {
            scope,
            from,
            to,
            status: if conflict { EntryStatus::Conflict } else { EntryStatus::Proposed },
            file: None,
            source: Some(src(&ids)),
            evidence: votes.first().map(|(_, e)| e.clone()).filter(|e| !e.is_empty()),
            votes: Some(votes.len() as u32),
            alternatives: if conflict { Some(ranked[1..].iter().map(|(t, _)| t.clone()).collect()) } else { None },
        });
    }
    for ((scope, name), vals) in consts {
        let conflict = vals.len() > 1;
        let (value, ids) = vals.into_iter().next().unwrap();
        new.const_name.push(renames::ConstName {
            scope,
            value,
            name,
            ty: None,
            status: if conflict { EntryStatus::Conflict } else { EntryStatus::Proposed },
            source: Some(src(&ids)),
            evidence: None,
        });
    }
    for ((class, offset), tys) in ftypes {
        let conflict = tys.len() > 1;
        let (ty, ids) = tys.into_iter().next().unwrap();
        new.field_type.push(renames::FieldType {
            class,
            offset,
            ty,
            status: if conflict { EntryStatus::Conflict } else { EntryStatus::Proposed },
            source: Some(src(&ids)),
            evidence: None,
        });
    }
    for ((function, from), tos) in locals {
        let conflict = tos.len() > 1;
        let (to, ids) = tos.into_iter().next().unwrap();
        new.local_rename.push(renames::LocalRename {
            function,
            from,
            to,
            status: if conflict { EntryStatus::Conflict } else { EntryStatus::Proposed },
            file: None,
            source: Some(src(&ids)),
            evidence: None,
        });
    }
    // Mesmo destino para dois membros da mesma classe (o validador do TOML rejeita): o mais votado
    // fica; empate ou perdedores viram `conflict`.
    {
        let mut by: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
        for (i, r) in new.rename.iter().enumerate() {
            if r.status != EntryStatus::Conflict {
                by.entry((r.scope.clone(), r.to.clone())).or_default().push(i);
            }
        }
        for (_, mut g) in by {
            if g.len() < 2 {
                continue;
            }
            g.sort_by(|&x, &y| new.rename[y].votes.cmp(&new.rename[x].votes).then(new.rename[x].from.cmp(&new.rename[y].from)));
            let tie = new.rename[g[0]].votes == new.rename[g[1]].votes;
            for (k, &i) in g.iter().enumerate() {
                if k > 0 || tie {
                    new.rename[i].status = EntryStatus::Conflict;
                }
            }
        }
    }
    // Entradas já existentes no arquivo com o mesmo destino também conflitam.
    if a.renames_out.exists() {
        if let Ok(ex) = RenamesFile::load(&a.renames_out) {
            let taken: std::collections::BTreeSet<(String, String)> =
                ex.rename.iter().filter(|r| r.status != EntryStatus::Conflict && r.status != EntryStatus::Rejected).map(|r| (r.scope.clone(), r.to.clone())).collect();
            let keys: std::collections::BTreeSet<(String, String)> = ex.rename.iter().map(|r| (r.scope.clone(), r.from.clone())).collect();
            for r in new.rename.iter_mut() {
                if !keys.contains(&(r.scope.clone(), r.from.clone())) && taken.contains(&(r.scope.clone(), r.to.clone())) {
                    r.status = EntryStatus::Conflict;
                }
            }
        }
    }
    s.renames_appended = renames::append_entries(&a.renames_out, &new, &format!("sc-migrate batch-fetch {} ({model})", meta.batch_id))?;

    // Relatório.
    let report_md = a.report.clone().unwrap_or_else(|| {
        let mut p = a.out.as_os_str().to_owned();
        p.push(".report.md");
        PathBuf::from(p)
    });
    let mut md = String::new();
    let _ = writeln!(md, "# Relatório do lote {} ({model})\n", meta.batch_id);
    let _ = writeln!(md, "| métrica | valor |\n|---|---|");
    let _ = writeln!(md, "| requisições | {} |", s.total);
    let pct = |n: usize| if s.total == 0 { 0.0 } else { 100.0 * n as f64 / s.total as f64 };
    let _ = writeln!(md, "| sucesso + esquema válido | {} ({:.1}%) |", s.succeeded_valid, pct(s.succeeded_valid));
    let _ = writeln!(md, "| sucesso + esquema inválido | {} |", s.succeeded_invalid);
    let _ = writeln!(md, "| salvas item a item (migrate-cpp, metadados inválidos descartados) | {} |", s.salvaged);
    let _ = writeln!(md, "| errored / canceled / expired | {} / {} / {} |", s.errored, s.canceled, s.expired);
    let _ = writeln!(md, "| tokens (in / out) | {} / {} |", s.input_tokens, s.output_tokens);
    let _ = writeln!(md, "| custo real (preço batch) | US$ {:.4} (estimado: US$ {:.4}, teto US$ {:.4}) |", s.actual_cost_usd, meta.estimate.expected_cost_usd, meta.estimate.upper_bound_cost_usd);
    let _ = writeln!(md, "| comandos novos em {} | {} |", a.renames_out.display(), s.renames_appended);
    let _ = writeln!(md, "| candidatos .cpp em {} | {} |", a.candidates_dir.display(), s.candidates_written);
    let _ = writeln!(md, "| auto-declarador (extern \"C\" sc_fn_*) | {} candidatos, {} declarações |", s.candidates_patched, s.decls_injected);
    let _ = writeln!(md, "\n| custom_id | função | resultado | detalhe |\n|---|---|---|---|");
    for r in &s.rows {
        let d = match &r["detail"] {
            Value::String(x) => x.clone(),
            Value::Null => String::new(),
            o => o.to_string(),
        };
        let _ = writeln!(md, "| {} | `{}` | {} | {} |", r["custom_id"].as_str().unwrap_or(""), r["function"].as_str().unwrap_or(""), r["result"].as_str().unwrap_or(""), d.replace('|', "\\|"));
    }
    if let Some(dir) = report_md.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&report_md, md)?;
    let mut rj = report_md.as_os_str().to_owned();
    rj.push(".json");
    std::fs::write(PathBuf::from(rj), serde_json::to_string_pretty(&s)? + "\n")?;
    println!(
        "lote {}: {} resultados — {} válidos, {} inválidos, {} errored; custo real US$ {:.4}; {} comandos novos em {}; {} candidatos; relatório {}",
        meta.batch_id,
        s.total,
        s.succeeded_valid,
        s.succeeded_invalid,
        s.errored,
        s.actual_cost_usd,
        s.renames_appended,
        a.renames_out.display(),
        s.candidates_written,
        report_md.display()
    );
    Ok(s)
}

// ------------------------------------------------------------------ count_tokens

/// Contagem exata de entrada por requisição via `/v1/messages/count_tokens` (endpoint gratuito,
/// sujeito a rate limit). Envia model/system/messages (+ tools/thinking se houver).
pub fn count_tokens(client: &Client, j: &crate::prepare::Jsonl) -> Result<Vec<u64>> {
    let mut out = Vec::with_capacity(j.values.len());
    for v in &j.values {
        let p = &v["params"];
        let mut body = serde_json::Map::new();
        for k in ["model", "system", "messages", "tools", "thinking"] {
            if let Some(x) = p.get(k) {
                body.insert(k.into(), x.clone());
            }
        }
        let resp = client.request("POST", "/v1/messages/count_tokens", Some(&serde_json::to_vec(&body)?))?;
        let r = resp.json().unwrap_or(Value::Null);
        if resp.status != 200 {
            bail!("count_tokens falhou para {}: {}", v["custom_id"], api_error_hint(resp.status, &r));
        }
        out.push(r.get("input_tokens").and_then(Value::as_u64).ok_or_else(|| anyhow!("count_tokens sem input_tokens"))?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_declare_injects_sorted_after_includes() {
        let code = "#include \"sc_runtime.h\"\n#include \"sc_lift_rt.h\"\n\n// chama sc_fn_dead (comentário, ignorado)\nextern \"C\" void sc_fn_100920140(CpuCtx *ctx) {\n    sc_fn_1009206f0(ctx);\n    sc_fn_1009206e0(ctx);\n    sc_fn_1009206e0(ctx);\n    sc_fn_100920140(ctx);\n}\n";
        let (out, got) = auto_declare(code, 0x100920140);
        assert_eq!(got, vec![0x1009206e0, 0x1009206f0]);
        let i_inc = out.find("#include \"sc_lift_rt.h\"").unwrap();
        let i_d1 = out.find("extern \"C\" void sc_fn_1009206e0(CpuCtx *ctx);").unwrap();
        let i_d2 = out.find("extern \"C\" void sc_fn_1009206f0(CpuCtx *ctx);").unwrap();
        let i_def = out.find("extern \"C\" void sc_fn_100920140(CpuCtx *ctx) {").unwrap();
        assert!(i_inc < i_d1 && i_d1 < i_d2 && i_d2 < i_def);
        assert!(!out.contains("sc_fn_dead(CpuCtx"));
        // Idempotente: rodar de novo não injeta nada.
        let (out2, got2) = auto_declare(&out, 0x100920140);
        assert!(got2.is_empty());
        assert_eq!(out2, out);
    }

    #[test]
    fn auto_declare_respects_existing_and_no_includes() {
        let code = "extern \"C\" void sc_fn_2(CpuCtx *ctx);\nextern \"C\" void sc_fn_1(CpuCtx *ctx) { sc_fn_2(ctx); sc_fn_3(ctx); }\n";
        let (out, got) = auto_declare(code, 1);
        assert_eq!(got, vec![3]);
        assert!(out.starts_with("// auto-declarador"));
        assert_eq!(out.matches("void sc_fn_2(").count(), 1);
        let s = "const char *k = \"sc_fn_77\";\nextern \"C\" void sc_fn_1(CpuCtx *ctx) {}\n";
        assert!(auto_declare(s, 1).1.is_empty(), "literais de string não contam");
    }
}
