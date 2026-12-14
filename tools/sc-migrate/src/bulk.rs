//! Escala em massa (Fase 5, Etapa 3): agregação de votos de vários lotes `haiku-commands` num
//! `metadata/renames.toml` unificado, com promoção mecânica para `approved`, e aplicador
//! determinístico de renames sobre a cópia de trabalho dos headers do Passo 5.1.
//!
//! Regras de promoção (determinísticas, sem IA):
//! - o membro tem de existir no header gerado da classe (`m_0x<hex>`; `field_<hex>` é o mesmo membro);
//!   propostas para registradores/locais/membros inexistentes são descartadas e contadas;
//! - `approved` ⇔ o destino mais votado tem `votes >= min_votes` (padrão 2) e pelo menos
//!   `min_share` (padrão 2/3) dos votos daquele membro;
//! - sem maioria clara e com alternativas → `conflict`; voto único → `proposed`;
//! - dois membros da mesma classe com o mesmo destino: o mais votado fica, os demais viram `conflict`;
//!   destino igual a um nome já existente na classe → `conflict`.

use crate::batch::check_message;
use crate::prepare::load_index;
use crate::renames::{self, EntryStatus, RenamesFile};
use crate::schema::{self, is_cpp_ident, Parsed};
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

// ------------------------------------------------------------------ índice de headers

#[derive(Debug, Clone)]
pub struct HeaderClass {
    pub qualified: String,
    pub short: String,
    /// Caminho relativo à raiz dos headers.
    pub rel: PathBuf,
    /// Nomes dos membros declarados no corpo da struct.
    pub members: BTreeSet<String>,
}

#[derive(Debug, Default)]
pub struct HeaderIndex {
    pub classes: BTreeMap<String, HeaderClass>,
}

fn re_member() -> &'static Regex {
    static R: std::sync::OnceLock<Regex> = std::sync::OnceLock::new();
    // `    ::GB::cEcoGame* m_0x60;   // +0x60 ...` / `    uint8_t m_0x28[0x38];` / `    uint8_t pad_0x14[0x4];`
    R.get_or_init(|| Regex::new(r"^\s+[^/;]*?\b([A-Za-z_][A-Za-z0-9_]*)\s*(?:\[[^\]]*\])?\s*;").unwrap())
}

impl HeaderIndex {
    pub fn scan(root: &Path) -> Result<Self> {
        let mut files = Vec::new();
        crate::factual::collect_files(root, &mut files);
        files.retain(|p| p.extension().and_then(|e| e.to_str()) == Some("h"));
        files.sort();
        let re_class = Regex::new(r"^// Classe: (.+?)\s*$").unwrap();
        let re_struct = Regex::new(r"^struct ([A-Za-z_][A-Za-z0-9_]*) \{\s*$").unwrap();
        let mut idx = HeaderIndex::default();
        for p in files {
            let t = std::fs::read_to_string(&p).with_context(|| format!("lendo {}", p.display()))?;
            let Some(q) = t.lines().find_map(|l| re_class.captures(l).map(|c| c[1].to_string())) else { continue };
            let mut short = None;
            let mut members = BTreeSet::new();
            let mut inside = false;
            for l in t.lines() {
                if !inside {
                    if let Some(c) = re_struct.captures(l) {
                        short = Some(c[1].to_string());
                        inside = true;
                    }
                    continue;
                }
                if l.starts_with("};") {
                    break;
                }
                if let Some(c) = re_member().captures(l) {
                    members.insert(c[1].to_string());
                }
            }
            let Some(short) = short else { continue };
            let rel = p.strip_prefix(root).unwrap_or(&p).to_path_buf();
            idx.classes.entry(q.clone()).or_insert(HeaderClass { qualified: q, short, rel, members });
        }
        Ok(idx)
    }
}

/// `field_60` / `m_0x60` / `m_0x060` → `m_0x60` (convenção dos headers); outros nomes inalterados.
pub fn canonical_member(from: &str) -> String {
    let hex = from.strip_prefix("m_0x").or_else(|| from.strip_prefix("field_0x")).or_else(|| from.strip_prefix("field_"));
    if let Some(h) = hex {
        if let Ok(v) = u64::from_str_radix(h, 16) {
            return format!("m_0x{v:x}");
        }
    }
    from.to_string()
}

// ------------------------------------------------------------------ agregação

pub struct AggregateArgs {
    /// Pares (meta.json, results.jsonl).
    pub batches: Vec<(PathBuf, PathBuf)>,
    pub headers: PathBuf,
    pub out: PathBuf,
    pub min_votes: u32,
    pub min_share: f64,
    pub report: Option<PathBuf>,
}

#[derive(Debug, Default, Serialize)]
pub struct AggregateSummary {
    pub batches: usize,
    pub results: usize,
    pub valid: usize,
    pub invalid: usize,
    /// Respostas reprovadas no validador estrito mas salvas item a item.
    pub salvaged: usize,
    pub salvaged_dropped_items: usize,
    pub errored: usize,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: f64,
    pub proposals: usize,
    pub dropped_not_header_member: usize,
    pub dropped_unknown_class: usize,
    pub members_with_votes: usize,
    pub approved: usize,
    pub proposed: usize,
    pub conflict: usize,
    pub approved_classes: usize,
    pub const_names: usize,
    pub field_types: usize,
}

struct Vote {
    id: String,
    evidence: String,
}

pub fn aggregate(a: &AggregateArgs) -> Result<AggregateSummary> {
    let hidx = HeaderIndex::scan(&a.headers)?;
    if hidx.classes.is_empty() {
        bail!("nenhuma classe em {}", a.headers.display());
    }
    let mut s = AggregateSummary { batches: a.batches.len(), ..Default::default() };
    // (classe, membro) → destino → votos
    let mut ren: BTreeMap<(String, String), BTreeMap<String, Vec<Vote>>> = BTreeMap::new();
    let mut consts: BTreeMap<(String, String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut ftypes: BTreeMap<(String, String), BTreeMap<String, Vec<String>>> = BTreeMap::new();
    let mut batch_ids = Vec::new();
    for (meta_p, res_p) in &a.batches {
        let meta = crate::batch::BatchMeta::load(meta_p)?;
        batch_ids.push(meta.batch_id.clone());
        let index = load_index(Path::new(&meta.jsonl))?;
        let owners: BTreeMap<String, Option<String>> =
            index.as_ref().map(|i| i.requests.iter().map(|r| (r.custom_id.clone(), r.owner.clone())).collect()).unwrap_or_default();
        let model = index.as_ref().map(|i| i.model.clone()).unwrap_or_else(|| meta.estimate.model.clone());
        let mi = crate::models::lookup(&model, None).ok();
        let txt = std::fs::read_to_string(res_p).with_context(|| format!("lendo {}", res_p.display()))?;
        let (mut it_b, mut ot_b) = (0u64, 0u64);
        for (ln, l) in txt.lines().enumerate() {
            if l.trim().is_empty() {
                continue;
            }
            let v: Value = serde_json::from_str(l).map_err(|e| anyhow!("{}:{}: {e}", res_p.display(), ln + 1))?;
            s.results += 1;
            let id = v["custom_id"].as_str().unwrap_or_default().to_string();
            if v.pointer("/result/type").and_then(Value::as_str) != Some("succeeded") {
                s.errored += 1;
                continue;
            }
            let msg = &v["result"]["message"];
            let (it_r, ot_r) = (
                msg.pointer("/usage/input_tokens").and_then(Value::as_u64).unwrap_or(0),
                msg.pointer("/usage/output_tokens").and_then(Value::as_u64).unwrap_or(0),
            );
            it_b += it_r;
            ot_b += ot_r;
            if let Some(mi) = &mi {
                s.cost_usd += crate::models::request_cost_usd(mi, it_r, ot_r, true);
            }
            let c = match check_message(msg, &id) {
                Ok(Parsed::Commands(c)) => {
                    s.valid += 1;
                    c
                }
                _ => {
                    // Salvamento item a item: descarta só os comandos inválidos.
                    let salv = (|| -> Result<(schema::Commands, usize)> {
                        let (_, addr) = schema::parse_custom_id(&id).ok_or_else(|| anyhow!("custom_id"))?;
                        let v = schema::parse_json_text(&schema::message_text(msg)?)?;
                        schema::salvage_commands(addr, &v)
                    })();
                    match salv {
                        Ok((c, dropped)) => {
                            s.salvaged += 1;
                            s.salvaged_dropped_items += dropped;
                            c
                        }
                        Err(_) => {
                            s.invalid += 1;
                            continue;
                        }
                    }
                }
            };
            let owner = owners.get(&id).cloned().flatten();
            for r in c.renames {
                s.proposals += 1;
                let from = canonical_member(&r.from);
                let Some(hc) = hidx.classes.get(&r.scope) else {
                    s.dropped_unknown_class += 1;
                    continue;
                };
                if !hc.members.contains(&from) || !from.starts_with("m_0x") || !is_cpp_ident(&r.to) {
                    s.dropped_not_header_member += 1;
                    continue;
                }
                ren.entry((r.scope, from)).or_default().entry(r.to).or_default().push(Vote { id: id.clone(), evidence: r.evidence });
            }
            for k in c.const_names {
                let scope = if k.scope.is_empty() { owner.clone().unwrap_or_default() } else { k.scope };
                if scope.is_empty() || !schema::is_qualified_name(&scope) {
                    continue;
                }
                let val = schema::norm_const_value(&k.value).unwrap_or(k.value);
                consts.entry((scope, k.name)).or_default().entry(val).or_default().push(id.clone());
            }
            for f in c.field_types {
                let Ok(off) = schema::norm_offset(&f.offset) else { continue };
                ftypes.entry((f.class, off)).or_default().entry(f.ty).or_default().push(id.clone());
            }
        }
        s.input_tokens += it_b;
        s.output_tokens += ot_b;
    }
    s.members_with_votes = ren.len();

    // Decisão por membro.
    struct Dec {
        scope: String,
        from: String,
        to: String,
        votes: u32,
        total: u32,
        status: EntryStatus,
        alts: Vec<String>,
        ids: Vec<String>,
        evidence: String,
    }
    let mut decs: Vec<Dec> = Vec::new();
    for ((scope, from), tos) in ren {
        let mut ranked: Vec<(String, Vec<Vote>)> = tos.into_iter().collect();
        ranked.sort_by(|x, y| y.1.len().cmp(&x.1.len()).then(x.0.cmp(&y.0)));
        let total: u32 = ranked.iter().map(|r| r.1.len() as u32).sum();
        let (to, votes) = &ranked[0];
        let n = votes.len() as u32;
        let status = if n >= a.min_votes && (n as f64) >= a.min_share * total as f64 - 1e-9 {
            EntryStatus::Approved
        } else if ranked.len() > 1 {
            EntryStatus::Conflict
        } else {
            EntryStatus::Proposed
        };
        decs.push(Dec {
            scope,
            from,
            to: to.clone(),
            votes: n,
            total,
            status,
            alts: ranked[1..].iter().map(|r| r.0.clone()).collect(),
            ids: votes.iter().map(|v| v.id.clone()).collect(),
            evidence: votes.iter().map(|v| v.evidence.clone()).find(|e| !e.is_empty()).unwrap_or_default(),
        });
    }
    // Unicidade do destino por classe (entre approved/proposed) e colisão com nomes existentes.
    let mut by_scope: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    for (i, d) in decs.iter().enumerate() {
        by_scope.entry(d.scope.clone()).or_default().push(i);
    }
    for (scope, ids) in by_scope {
        let existing = &hidx.classes[&scope].members;
        let mut by_to: BTreeMap<String, Vec<usize>> = BTreeMap::new();
        for &i in &ids {
            if decs[i].status != EntryStatus::Conflict {
                by_to.entry(decs[i].to.clone()).or_default().push(i);
            }
        }
        for (to, mut group) in by_to {
            if existing.contains(&to) {
                for &i in &group {
                    decs[i].status = EntryStatus::Conflict;
                }
                continue;
            }
            if group.len() > 1 {
                group.sort_by(|&x, &y| decs[y].votes.cmp(&decs[x].votes).then(decs[x].from.cmp(&decs[y].from)));
                let top = decs[group[0]].votes;
                let tie = decs[group[1]].votes == top;
                for (k, &i) in group.iter().enumerate() {
                    if k > 0 || tie {
                        decs[i].status = EntryStatus::Conflict;
                    }
                }
            }
        }
    }

    // Saída: preserva o cabeçalho de comentários do arquivo existente.
    let preamble = match std::fs::read_to_string(&a.out) {
        Ok(t) => t.split("\nschema_version").next().unwrap_or("").trim_end().to_string(),
        Err(_) => String::new(),
    };
    let mut out = String::new();
    if !preamble.is_empty() {
        out.push_str(&preamble);
        out.push_str("\n\n");
    }
    let _ = writeln!(out, "schema_version = {}", renames::SCHEMA_VERSION);
    let _ = writeln!(
        out,
        "\n# --- gerado por sc-migrate aggregate-renames: {} lote(s) haiku-commands ({}) ---",
        batch_ids.len(),
        batch_ids.join(", ")
    );
    let _ = writeln!(
        out,
        "# promoção mecânica: approved ⇔ votes >= {} e >= {:.0}% dos votos do membro; membro conferido no header de {}",
        a.min_votes,
        a.min_share * 100.0,
        a.headers.display()
    );
    let mut approved_classes = BTreeSet::new();
    // approved primeiro (ordem classe/membro), depois proposed/conflict.
    for pass in [EntryStatus::Approved, EntryStatus::Proposed, EntryStatus::Conflict] {
        for d in decs.iter().filter(|d| d.status == pass) {
            match d.status {
                EntryStatus::Approved => {
                    s.approved += 1;
                    approved_classes.insert(d.scope.clone());
                }
                EntryStatus::Proposed => s.proposed += 1,
                _ => s.conflict += 1,
            }
            let st = match d.status {
                EntryStatus::Approved => "approved",
                EntryStatus::Proposed => "proposed",
                _ => "conflict",
            };
            let _ = writeln!(out, "\n[[rename]]\nscope = {}\nfrom = {}\nto = {}\nstatus = \"{st}\"", renames::toml_str(&d.scope), renames::toml_str(&d.from), renames::toml_str(&d.to));
            let _ = writeln!(out, "# header: {}", hidx.classes[&d.scope].rel.display());
            let mut ids = d.ids.clone();
            ids.truncate(8);
            let _ = writeln!(out, "source = {}", renames::toml_str(&format!("batch:{}", ids.join(","))));
            if !d.evidence.is_empty() {
                let _ = writeln!(out, "evidence = {}", renames::toml_str(&d.evidence.replace(['\n', '\r'], " ")));
            }
            let _ = writeln!(out, "votes = {}", d.votes);
            if !d.alts.is_empty() {
                let _ = writeln!(out, "alternatives = [{}]  # total de votos: {}", d.alts.iter().map(|x| renames::toml_str(x)).collect::<Vec<_>>().join(", "), d.total);
            }
        }
    }
    s.approved_classes = approved_classes.len();
    // const_name / field_type: sempre propostos (aplicá-los muda layout/semântica → revisão).
    let mut seen_const_name: BTreeSet<(String, String)> = BTreeSet::new();
    for ((scope, name), vals) in consts {
        if !is_cpp_ident(&name) || !seen_const_name.insert((scope.clone(), name.clone())) {
            continue;
        }
        let mut ranked: Vec<_> = vals.into_iter().collect();
        ranked.sort_by(|x, y| y.1.len().cmp(&x.1.len()).then(x.0.cmp(&y.0)));
        let st = if ranked.len() > 1 { "conflict" } else { "proposed" };
        s.const_names += 1;
        let _ = writeln!(out, "\n[[const_name]]\nscope = {}\nvalue = {}\nname = {}\nstatus = \"{st}\"", renames::toml_str(&scope), renames::toml_str(&ranked[0].0), renames::toml_str(&name));
        let mut ids = ranked[0].1.clone();
        ids.truncate(8);
        let _ = writeln!(out, "source = {}", renames::toml_str(&format!("batch:{}", ids.join(","))));
    }
    for ((class, off), tys) in ftypes {
        if !schema::is_qualified_name(&class) {
            continue;
        }
        let mut ranked: Vec<_> = tys.into_iter().filter(|(t, _)| schema::is_simple_type(t)).collect();
        if ranked.is_empty() {
            continue;
        }
        ranked.sort_by(|x, y| y.1.len().cmp(&x.1.len()).then(x.0.cmp(&y.0)));
        let st = if ranked.len() > 1 { "conflict" } else { "proposed" };
        s.field_types += 1;
        let _ = writeln!(out, "\n[[field_type]]\nclass = {}\noffset = {}\ntype = {}\nstatus = \"{st}\"", renames::toml_str(&class), renames::toml_str(&off), renames::toml_str(&ranked[0].0));
        let mut ids = ranked[0].1.clone();
        ids.truncate(8);
        let _ = writeln!(out, "source = {}", renames::toml_str(&format!("batch:{}", ids.join(","))));
    }
    // Valida antes de gravar (mesmas regras do apply-renames).
    let parsed: RenamesFile = toml::from_str(&out).context("TOML gerado inválido")?;
    parsed.validate().context("renames.toml gerado não valida")?;
    if let Some(d) = a.out.parent() {
        std::fs::create_dir_all(d)?;
    }
    std::fs::write(&a.out, &out)?;
    if let Some(r) = &a.report {
        std::fs::write(r, serde_json::to_string_pretty(&s)? + "\n")?;
    }
    println!(
        "aggregate-renames: {} resultados ({} válidos, {} salvos item a item [{} comandos descartados], {} inválidos, {} errored) de {} lote(s); custo US$ {:.4}",
        s.results, s.valid, s.salvaged, s.salvaged_dropped_items, s.invalid, s.errored, s.batches, s.cost_usd
    );
    println!(
        "  propostas de rename: {} → {} membros com voto ({} descartadas: membro inexistente no header; {} classe sem header)",
        s.proposals, s.members_with_votes, s.dropped_not_header_member, s.dropped_unknown_class
    );
    println!(
        "  approved {} ({} classes) | proposed {} | conflict {} | const_name {} | field_type {} → {}",
        s.approved,
        s.approved_classes,
        s.proposed,
        s.conflict,
        s.const_names,
        s.field_types,
        a.out.display()
    );
    Ok(s)
}

// ------------------------------------------------------------------ aplicador determinístico

pub struct HeaderApplyArgs {
    pub renames: PathBuf,
    pub headers: PathBuf,
    pub out: PathBuf,
    pub include_proposed: bool,
    /// Classes a NÃO tocar (já tratadas por outro caminho, p.ex. clangd).
    pub skip_classes: BTreeSet<String>,
    /// Se não vazio, só estas classes.
    pub only_classes: BTreeSet<String>,
    /// Pula (e conta) renames de classes sem header em vez de abortar (o renames.toml também nomeia
    /// classes que só aparecem nos comentários de `src/recomp/`).
    pub skip_missing_class: bool,
    /// Pula (e conta) renames cujo membro não está no header (campo de `classes.json` não posicionado
    /// no header por sobreposição) em vez de abortar.
    pub skip_missing_member: bool,
}

#[derive(Debug, Default, Serialize)]
pub struct HeaderApplySummary {
    pub headers_copied: usize,
    pub commands: usize,
    pub applied: usize,
    pub already: usize,
    pub skipped_class: usize,
    pub skipped_no_header: usize,
    pub skipped_no_member: usize,
    pub files_changed: usize,
    pub replacements: usize,
}

/// Copia a árvore de headers para `out` (se `out != headers`) e aplica os renames aprovados
/// textualmente, só onde o membro é declarado/referenciado: corpo da `struct <S>` e
/// `offsetof(<S>, <membro>)` no mesmo header. Tudo ou nada: valida tudo antes de gravar.
pub fn apply_headers(a: &HeaderApplyArgs) -> Result<HeaderApplySummary> {
    let rf = RenamesFile::load(&a.renames)?;
    let mut s = HeaderApplySummary::default();
    if a.out != a.headers {
        let mut files = Vec::new();
        crate::factual::collect_files(&a.headers, &mut files);
        for p in files {
            let rel = p.strip_prefix(&a.headers).unwrap_or(&p);
            let dst = a.out.join(rel);
            if let Some(d) = dst.parent() {
                std::fs::create_dir_all(d)?;
            }
            std::fs::copy(&p, &dst)?;
            s.headers_copied += 1;
        }
    }
    let hidx = HeaderIndex::scan(&a.out)?;
    let take = |st: EntryStatus| st == EntryStatus::Approved || (a.include_proposed && st == EntryStatus::Proposed);
    // arquivo → [(short, from, to)]
    let mut per_file: BTreeMap<PathBuf, Vec<(String, String, String)>> = BTreeMap::new();
    for r in rf.rename.iter().filter(|r| take(r.status)) {
        s.commands += 1;
        if a.skip_classes.contains(&r.scope) || (!a.only_classes.is_empty() && !a.only_classes.contains(&r.scope)) {
            s.skipped_class += 1;
            continue;
        }
        let Some(hc) = hidx.classes.get(&r.scope) else {
            if a.skip_missing_class {
                s.skipped_no_header += 1;
                continue;
            }
            bail!("rename {}::{}: classe sem header em {}", r.scope, r.from, a.out.display());
        };
        let from = canonical_member(&r.from);
        if !hc.members.contains(&from) {
            if hc.members.contains(&r.to) {
                s.already += 1;
                continue;
            }
            if a.skip_missing_member {
                s.skipped_no_member += 1;
                continue;
            }
            bail!("rename {}::{} → {}: membro inexistente em {}", r.scope, from, r.to, hc.rel.display());
        }
        if hc.members.contains(&r.to) {
            bail!("rename {}::{} → {}: destino já existe em {}", r.scope, from, r.to, hc.rel.display());
        }
        per_file.entry(a.out.join(&hc.rel)).or_default().push((hc.short.clone(), from, r.to.clone()));
    }
    let re_struct = Regex::new(r"^struct ([A-Za-z_][A-Za-z0-9_]*) \{\s*$").unwrap();
    let mut new_texts: Vec<(PathBuf, String)> = Vec::new();
    for (path, cmds) in &per_file {
        let t = std::fs::read_to_string(path)?;
        let mut lines: Vec<String> = t.lines().map(str::to_string).collect();
        let mut n_file = 0usize;
        for (short, from, to) in cmds {
            let word = Regex::new(&format!(r"\b{}\b", regex::escape(from))).unwrap();
            let off_re = Regex::new(&format!(r"offsetof\(\s*{}\s*,\s*{}\s*\)", regex::escape(short), regex::escape(from))).unwrap();
            let mut inside = false;
            let mut n_cmd = 0usize;
            for l in lines.iter_mut() {
                if !inside {
                    if re_struct.captures(l).is_some_and(|c| &c[1] == short) {
                        inside = true;
                        continue;
                    }
                    if off_re.is_match(l) {
                        *l = off_re.replace_all(l, format!("offsetof({short}, {to})").as_str()).to_string();
                        n_cmd += 1;
                    }
                    continue;
                }
                if l.starts_with("};") {
                    inside = false;
                    continue;
                }
                // Só o declarador (antes do comentário `//`).
                let (code, comment) = match l.find("//") {
                    Some(i) => l.split_at(i),
                    None => (l.as_str(), ""),
                };
                if word.is_match(code) {
                    let nc = word.replace_all(code, to.as_str()).to_string();
                    *l = format!("{nc}{comment}");
                    n_cmd += 1;
                }
            }
            if n_cmd == 0 {
                bail!("{}: `{short}::{from}` não encontrado para renomear", path.display());
            }
            s.applied += 1;
            n_file += n_cmd;
        }
        s.replacements += n_file;
        let mut nt = lines.join("\n");
        if t.ends_with('\n') {
            nt.push('\n');
        }
        new_texts.push((path.clone(), nt));
    }
    for (p, t) in new_texts {
        std::fs::write(&p, t)?;
        s.files_changed += 1;
    }
    println!(
        "apply-header-renames: {} comandos ({} aplicados, {} já aplicados, {} pulados por classe, {} de classes sem header, {} sem membro no header) → {} arquivos, {} substituições em {}",
        s.commands,
        s.applied,
        s.already,
        s.skipped_class,
        s.skipped_no_header,
        s.skipped_no_member,
        s.files_changed,
        s.replacements,
        a.out.display()
    );
    Ok(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    const HDR: &str = "// Gerado por sc-analyze types (Fase 5, Passo 5.1B) — NÃO EDITAR.\n// Classe: GB::cEcoGameEffect\n#pragma once\n#include <cstddef>\n#include <cstdint>\n\nnamespace GB { struct cEcoGame; }\n\nnamespace GB {\n\n#pragma pack(push, 1)\nstruct cEcoGameEffect {\n    void* m_0x0;                             // +0x0 vptr\n    uint8_t pad_0x8[0x58];\n    ::GB::cEcoGame* m_0x60;                  // +0x60 GB::cEcoGame* m_0x60 no comentário\n    uint8_t m_0x68[0x10];                    // +0x68\n};\n#pragma pack(pop)\n\nstatic_assert(offsetof(cEcoGameEffect, m_0x0) == 0x0);\nstatic_assert(offsetof(cEcoGameEffect, m_0x60) == 0x60);\nstatic_assert(offsetof(cEcoGameEffect, m_0x68) == 0x68);\nstatic_assert(sizeof(cEcoGameEffect) == 0x78);\n\n} // namespace GB\n";

    fn tmp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("scm-bulk-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(d.join("GlassBox/GBLib")).unwrap();
        d
    }

    #[test]
    fn index_and_canonical() {
        let d = tmp("idx");
        std::fs::write(d.join("GlassBox/GBLib/cEcoGameEffect.h"), HDR).unwrap();
        let i = HeaderIndex::scan(&d).unwrap();
        let c = &i.classes["GB::cEcoGameEffect"];
        assert_eq!(c.short, "cEcoGameEffect");
        assert!(c.members.contains("m_0x60") && c.members.contains("m_0x68") && c.members.contains("pad_0x8"));
        assert_eq!(canonical_member("field_60"), "m_0x60");
        assert_eq!(canonical_member("m_0x060"), "m_0x60");
        assert_eq!(canonical_member("r15"), "r15");
    }

    fn result_line(id: &str, renames: &[(&str, &str, &str)]) -> String {
        let r: Vec<Value> = renames.iter().map(|(s, f, t)| serde_json::json!({"from": f, "to": t, "scope": s, "evidence": "e"})).collect();
        let addr = id.split('-').nth(1).unwrap();
        let body = serde_json::json!({"addr": format!("0x{addr}"), "renames": r, "const_names": [], "field_types": [], "local_renames": [], "notes": ""});
        serde_json::json!({"custom_id": id, "result": {"type": "succeeded", "message": {"stop_reason": "end_turn", "usage": {"input_tokens": 1000, "output_tokens": 100}, "content": [{"type": "text", "text": body.to_string()}]}}}).to_string()
    }

    #[test]
    fn aggregate_promotes_and_applies_deterministically() {
        let d = tmp("agg");
        let hdir = d.join("headers");
        std::fs::create_dir_all(hdir.join("GlassBox/GBLib")).unwrap();
        std::fs::write(hdir.join("GlassBox/GBLib/cEcoGameEffect.h"), HDR).unwrap();
        let jsonl = d.join("b.jsonl");
        std::fs::write(&jsonl, "{}\n").unwrap();
        let meta = d.join("b_meta.json");
        std::fs::write(&meta, serde_json::json!({"batch_id": "msgbatch_test", "api_base": "", "api_version": "", "jsonl": jsonl, "requests": 4, "estimate": {"model": "claude-haiku-4-5"}, "submitted_at_unix": 0, "processing_status": "ended"}).to_string()).unwrap();
        let s = "GB::cEcoGameEffect";
        let res = d.join("b_results.jsonl");
        std::fs::write(
            &res,
            [
                result_line("hc-1", &[(s, "m_0x60", "mpEcoGame"), (s, "m_0x68", "mSlotRef"), (s, "r15", "x")]),
                result_line("hc-2", &[(s, "field_60", "mpEcoGame"), (s, "m_0x68", "mUnitRef")]),
                result_line("hc-3", &[(s, "m_0x60", "mpEcoGame"), (s, "m_0x0", "mpVtable")]),
                result_line("hc-4", &[(s, "m_0x60", "mpGame"), ("GB::Nope", "m_0x8", "mX")]),
            ]
            .join("\n"),
        )
        .unwrap();
        let out = d.join("renames.toml");
        let sm = aggregate(&AggregateArgs { batches: vec![(meta, res)], headers: hdir.clone(), out: out.clone(), min_votes: 2, min_share: 2.0 / 3.0, report: None }).unwrap();
        assert_eq!(sm.approved, 1, "m_0x60: 3 de 4 votos");
        assert_eq!(sm.conflict, 1, "m_0x68: 1 x 1");
        assert_eq!(sm.proposed, 1, "m_0x0: voto único");
        assert_eq!(sm.dropped_not_header_member, 1);
        assert_eq!(sm.dropped_unknown_class, 1);
        let rf = RenamesFile::load(&out).unwrap();
        assert_eq!(rf.rename.iter().find(|r| r.from == "m_0x60").unwrap().status, EntryStatus::Approved);

        let named = d.join("named");
        let r = apply_headers(&HeaderApplyArgs { renames: out.clone(), headers: hdir.clone(), out: named.clone(), include_proposed: false, skip_classes: BTreeSet::new(), only_classes: BTreeSet::new(), skip_missing_class: false, skip_missing_member: false }).unwrap();
        assert_eq!(r.applied, 1);
        let t = std::fs::read_to_string(named.join("GlassBox/GBLib/cEcoGameEffect.h")).unwrap();
        assert!(t.contains("::GB::cEcoGame* mpEcoGame;"));
        assert!(t.contains("// +0x60 GB::cEcoGame* m_0x60 no comentário"), "comentários intactos");
        assert!(t.contains("offsetof(cEcoGameEffect, mpEcoGame) == 0x60"));
        assert!(t.contains("void* m_0x0;"), "proposed não aplicado");
        // Idempotente.
        let r2 = apply_headers(&HeaderApplyArgs { renames: out.clone(), headers: named.clone(), out: named.clone(), include_proposed: false, skip_classes: BTreeSet::new(), only_classes: BTreeSet::new(), skip_missing_class: false, skip_missing_member: false }).unwrap();
        assert_eq!((r2.applied, r2.already), (0, 1));
        // Classe sem header: aborta por padrão; com --skip-missing-class é pulada e contada.
        let mut t2 = std::fs::read_to_string(&out).unwrap();
        t2.push_str("\n[[rename]]\nscope = \"GB::cSoNoRecomp\"\nfrom = \"m_0x8\"\nto = \"mnCount\"\nstatus = \"approved\"\n");
        let out2 = d.join("renames2.toml");
        std::fs::write(&out2, t2).unwrap();
        let mk = |skip| HeaderApplyArgs { renames: out2.clone(), headers: named.clone(), out: named.clone(), include_proposed: false, skip_classes: BTreeSet::new(), only_classes: BTreeSet::new(), skip_missing_class: skip, skip_missing_member: false };
        assert!(apply_headers(&mk(false)).unwrap_err().to_string().contains("classe sem header"));
        let r3 = apply_headers(&mk(true)).unwrap();
        assert_eq!((r3.already, r3.skipped_no_header), (1, 1));
    }
}
