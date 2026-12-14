//! `sc-migrate apply-renames`: aplica `metadata/renames.toml` falando LSP com o clangd.
//!
//! Fluxo: initialize → initialized → didOpen (arquivos que mencionam os símbolos) → espera
//! publishDiagnostics de todos (AST + índice dinâmico prontos) → documentSymbol (localiza cada
//! símbolo pelo nome qualificado exato) → hover (confere offset/tamanho de membros) →
//! textDocument/rename → junta os WorkspaceEdits de TODOS os comandos sobre o mesmo snapshot →
//! confere que cada trecho substituído é o nome antigo e que não há sobreposição → aplica em ordem
//! reversa de offset por arquivo → shutdown/exit. Tudo ou nada: qualquer erro aborta antes de gravar.

use crate::lsp::{offset_to_pos, path_to_uri, pos_to_offset, uri_to_path, Encoding, Lsp};
use crate::renames::{EntryStatus, RenamesFile};
use crate::schema::{is_simple_type, norm_const_value, norm_offset};
use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

pub struct ApplyArgs {
    pub renames: PathBuf,
    pub compile_commands: PathBuf,
    pub clangd: PathBuf,
    pub headers: Vec<PathBuf>,
    pub root: Option<PathBuf>,
    pub dry_run: bool,
    pub include_proposed: bool,
    pub allow_errors: bool,
    pub force_field_types: bool,
    pub clangd_log: Option<PathBuf>,
    /// Pula a verificação pós-aplicação (clangd novo; rollback se surgir erro).
    pub no_verify: bool,
    /// Se não vazio, só comandos cujo escopo/classe está aqui.
    pub classes: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Edit {
    pub start: usize,
    pub end: usize,
    pub new_text: String,
    /// Texto que deve estar no intervalo antes da edição (None = não conferir, p.ex. inserção).
    pub expect_old: Option<String>,
    pub origin: String,
    seq: usize,
}

#[derive(Debug, Default)]
pub struct ApplyReport {
    pub opened: usize,
    pub commands_applied: Vec<String>,
    pub commands_skipped: Vec<String>,
    pub files: BTreeMap<PathBuf, Vec<Edit>>,
    /// Resultado conferido por um clangd novo sem erros novos.
    pub verified: bool,
}

#[derive(Debug, Clone)]
struct Sym {
    path: PathBuf,
    qualified: String,
    name: String,
    kind: u64,
    range: (u64, u64, u64, u64),
    sel: (u64, u64, u64, u64),
}

const HEADER_EXT: &[&str] = &["h", "hh", "hpp", "hxx", "inl", "inc"];
const SOURCE_EXT: &[&str] = &["cpp", "cc", "cxx", "c", "mm", "m"];

fn ext_of(p: &Path) -> String {
    p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase()
}

fn word_re(w: &str) -> Regex {
    Regex::new(&format!(r"\b{}\b", regex::escape(w))).unwrap()
}

fn range4(v: &Value) -> Option<(u64, u64, u64, u64)> {
    Some((
        v.pointer("/start/line")?.as_u64()?,
        v.pointer("/start/character")?.as_u64()?,
        v.pointer("/end/line")?.as_u64()?,
        v.pointer("/end/character")?.as_u64()?,
    ))
}

fn flatten(path: &Path, syms: &[Value], prefix: &str, out: &mut Vec<Sym>) {
    for s in syms {
        let name = s.get("name").and_then(Value::as_str).unwrap_or_default().to_string();
        let qualified = if prefix.is_empty() { name.clone() } else { format!("{prefix}::{name}") };
        let kind = s.get("kind").and_then(Value::as_u64).unwrap_or(0);
        // DocumentSymbol (hierárquico) ou SymbolInformation (plano).
        let (range, sel) = match (s.get("range").and_then(range4), s.get("selectionRange").and_then(range4)) {
            (Some(r), Some(sr)) => (r, sr),
            _ => match s.pointer("/location/range").and_then(range4) {
                Some(r) => (r, r),
                None => continue,
            },
        };
        out.push(Sym { path: path.to_path_buf(), qualified: qualified.clone(), name, kind, range, sel });
        if let Some(ch) = s.get("children").and_then(Value::as_array) {
            flatten(path, ch, &qualified, out);
        }
    }
}

/// compile_commands.json → arquivos (canônicos).
pub fn compile_db_files(dir: &Path) -> Result<Vec<PathBuf>> {
    let p = dir.join("compile_commands.json");
    let t = std::fs::read_to_string(&p).with_context(|| format!("lendo {}", p.display()))?;
    let v: Value = serde_json::from_str(&t).with_context(|| format!("JSON inválido em {}", p.display()))?;
    let arr = v.as_array().ok_or_else(|| anyhow!("{} não é um array", p.display()))?;
    let mut out = BTreeSet::new();
    for e in arr {
        let file = e.get("file").and_then(Value::as_str).ok_or_else(|| anyhow!("entrada sem `file` em {}", p.display()))?;
        let d = e.get("directory").and_then(Value::as_str).unwrap_or(".");
        let fp = Path::new(file);
        let full = if fp.is_absolute() { fp.to_path_buf() } else { Path::new(d).join(fp) };
        if let Ok(c) = full.canonicalize() {
            out.insert(c);
        }
    }
    Ok(out.into_iter().collect())
}

struct Snapshot {
    texts: BTreeMap<PathBuf, String>,
}

impl Snapshot {
    fn text(&mut self, p: &Path) -> Result<&String> {
        if !self.texts.contains_key(p) {
            let t = std::fs::read_to_string(p).with_context(|| format!("lendo {}", p.display()))?;
            self.texts.insert(p.to_path_buf(), t);
        }
        Ok(&self.texts[p])
    }
}

fn hover_text(h: &Value) -> String {
    match h.get("contents") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Object(o)) => o.get("value").and_then(Value::as_str).unwrap_or_default().to_string(),
        Some(Value::Array(a)) => a
            .iter()
            .map(|x| x.as_str().map(str::to_string).or_else(|| x.get("value").and_then(Value::as_str).map(str::to_string)).unwrap_or_default())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// Extrai (offset em bytes, tamanho em bytes) do hover de um campo (`Offset: 96 bytes`, `Size: 8 bytes`).
pub fn parse_field_hover(t: &str) -> (Option<u64>, Option<u64>) {
    let num = |re: &str| {
        Regex::new(re).unwrap().captures(t).and_then(|c| {
            let s = &c[1];
            if let Some(h) = s.strip_prefix("0x") {
                u64::from_str_radix(h, 16).ok()
            } else {
                s.parse().ok()
            }
        })
    };
    (num(r"Offset:\s*(0x[0-9a-fA-F]+|\d+)\s*byte"), num(r"Size:\s*(0x[0-9a-fA-F]+|\d+)\s*byte"))
}

/// Tamanho de tipo conhecido (sem compilar): ponteiros/referências = 8 (guest x86_64 e host arm64).
pub fn known_type_size(ty: &str) -> Option<u64> {
    let t = ty.trim();
    if t.ends_with('*') || t.ends_with('&') {
        return Some(8);
    }
    let t = t.trim_start_matches("const ").trim_end_matches(" const").trim();
    Some(match t {
        "bool" | "char" | "int8_t" | "uint8_t" | "signed char" | "unsigned char" => 1,
        "int16_t" | "uint16_t" | "short" | "unsigned short" | "char16_t" => 2,
        "int32_t" | "uint32_t" | "int" | "unsigned" | "unsigned int" | "float" | "char32_t" => 4,
        "int64_t" | "uint64_t" | "double" | "long long" | "unsigned long long" | "intptr_t" | "uintptr_t" | "size_t" | "ptrdiff_t" => 8,
        _ => return None,
    })
}

struct Ctx<'a> {
    lsp: &'a mut Lsp,
    snap: Snapshot,
    syms: Vec<Sym>,
    enc: Encoding,
    sources: BTreeSet<PathBuf>,
    seq: usize,
    edits: BTreeMap<PathBuf, Vec<Edit>>,
}

impl Ctx<'_> {
    fn off(&mut self, p: &Path, line: u64, ch: u64) -> Result<usize> {
        let enc = self.enc;
        let t = self.snap.text(p)?;
        pos_to_offset(t, line, ch, enc)
    }

    fn push(&mut self, p: &Path, start: usize, end: usize, new_text: String, expect_old: Option<String>, origin: &str) {
        self.seq += 1;
        let seq = self.seq;
        self.edits.entry(p.to_path_buf()).or_default().push(Edit { start, end, new_text, expect_old, origin: origin.to_string(), seq });
    }

    /// Melhor símbolo com nome qualificado exato: header antes de fonte, depois caminho/linha.
    fn find(&self, qualified: &str, kinds: &[u64]) -> Option<Sym> {
        let mut c: Vec<&Sym> = self.syms.iter().filter(|s| s.qualified == qualified && (kinds.is_empty() || kinds.contains(&s.kind))).collect();
        c.sort_by_key(|s| (self.sources.contains(&s.path), s.path.clone(), s.sel.0, s.sel.1));
        c.first().map(|s| (*s).clone())
    }

    /// O rename do clangd não alcança o membro dentro de `offsetof(T, m)` (argumento de macro →
    /// `__builtin_offsetof`), usado nos `static_assert` dos headers do Passo 5.1. Aqui cada
    /// ocorrência textual é confirmada pelo clangd: `textDocument/definition` no `T` tem de levar à
    /// declaração da classe do escopo.
    fn offsetof_edits(&mut self, scope: &str, from: &str, to: &str, origin: &str, files: &[PathBuf]) -> Result<usize> {
        if self.find(scope, &[5, 23]).is_none() {
            return Ok(0);
        }
        // Qualquer declaração da classe do escopo vale como alvo (o `find` pode devolver uma forward
        // declaration `namespace GB { struct cEcoGame; }` de outro header; a `definition` leva à definição).
        let decls: BTreeSet<(PathBuf, u64)> =
            self.syms.iter().filter(|s| s.qualified == scope && [5, 23].contains(&s.kind)).map(|s| (s.path.clone(), s.sel.0)).collect();
        let last = scope.rsplit("::").next().unwrap_or(scope).to_string();
        let re = Regex::new(&format!(r"\b(?:__builtin_)?offsetof\s*\(\s*([A-Za-z_][A-Za-z0-9_:]*)\s*,\s*({})\b", regex::escape(from))).unwrap();
        let mut n = 0;
        for p in files {
            let text = self.snap.text(p)?.clone();
            for c in re.captures_iter(&text) {
                let (ty, m) = (c.get(1).unwrap(), c.get(2).unwrap());
                if ty.as_str().rsplit("::").next() != Some(last.as_str()) {
                    continue;
                }
                let (l, ch) = offset_to_pos(&text, ty.end() - last.len(), self.enc);
                let d = self.lsp.request("textDocument/definition", json!({"textDocument": {"uri": path_to_uri(p)}, "position": {"line": l, "character": ch}}))?;
                let loc = match &d {
                    Value::Array(v) => v.first().cloned(),
                    Value::Object(_) => Some(d.clone()),
                    _ => None,
                };
                let Some(loc) = loc else { continue };
                let uri = loc.get("uri").or_else(|| loc.get("targetUri")).and_then(Value::as_str).unwrap_or_default();
                let line = loc.pointer("/range/start/line").or_else(|| loc.pointer("/targetSelectionRange/start/line")).and_then(Value::as_u64);
                let dp = uri_to_path(uri).ok().map(|x| x.canonicalize().unwrap_or(x));
                let hit = match (dp, line) {
                    (Some(dp), Some(line)) => decls.contains(&(dp, line)),
                    _ => false,
                };
                if hit {
                    self.push(p, m.start(), m.end(), to.to_string(), Some(from.to_string()), origin);
                    n += 1;
                }
            }
        }
        Ok(n)
    }

    fn workspace_edit(&mut self, we: &Value, expect_old: &str, origin: &str, confine: Option<(&Path, usize, usize)>) -> Result<usize> {
        let mut list: Vec<(String, Value)> = Vec::new();
        if let Some(ch) = we.get("changes").and_then(Value::as_object) {
            for (uri, edits) in ch {
                for e in edits.as_array().cloned().unwrap_or_default() {
                    list.push((uri.clone(), e));
                }
            }
        }
        if let Some(dc) = we.get("documentChanges").and_then(Value::as_array) {
            for d in dc {
                let uri = d.pointer("/textDocument/uri").and_then(Value::as_str).unwrap_or_default().to_string();
                for e in d.get("edits").and_then(Value::as_array).cloned().unwrap_or_default() {
                    list.push((uri.clone(), e));
                }
            }
        }
        if list.is_empty() {
            bail!("{origin}: clangd devolveu WorkspaceEdit vazio");
        }
        let n = list.len();
        for (uri, e) in list {
            let p = uri_to_path(&uri)?;
            let p = p.canonicalize().unwrap_or(p);
            let r = e.get("range").and_then(range4).ok_or_else(|| anyhow!("{origin}: TextEdit sem range"))?;
            let new_text = e.get("newText").and_then(Value::as_str).unwrap_or_default().to_string();
            let s = self.off(&p, r.0, r.1)?;
            let en = self.off(&p, r.2, r.3)?;
            if let Some((cp, cs, ce)) = confine {
                if p != cp || s < cs || en > ce {
                    bail!("{origin}: rename atingiu {} fora da função (não é local); abortado", p.display());
                }
            }
            self.push(&p, s, en, new_text, Some(expect_old.to_string()), origin);
        }
        Ok(n)
    }
}

pub fn run(a: &ApplyArgs) -> Result<ApplyReport> {
    let rf = RenamesFile::load(&a.renames)?;
    let take = |s: EntryStatus| s == EntryStatus::Approved || (a.include_proposed && s == EntryStatus::Proposed);
    let mut report = ApplyReport::default();
    let cls_ok = |c: &str| a.classes.is_empty() || a.classes.iter().any(|x| x == c);
    let renames: Vec<_> = rf.rename.iter().filter(|r| take(r.status) && cls_ok(&r.scope)).cloned().collect();
    let consts: Vec<_> = rf.const_name.iter().filter(|r| take(r.status) && cls_ok(&r.scope)).cloned().collect();
    let ftypes: Vec<_> = rf.field_type.iter().filter(|r| take(r.status) && cls_ok(&r.class)).cloned().collect();
    let locals: Vec<_> = rf.local_rename.iter().filter(|r| take(r.status) && a.classes.is_empty()).cloned().collect();
    let skipped = rf.rename.len() + rf.const_name.len() + rf.field_type.len() + rf.local_rename.len()
        - renames.len()
        - consts.len()
        - ftypes.len()
        - locals.len();
    if skipped > 0 {
        report.commands_skipped.push(format!("{skipped} entradas fora de status aplicável (proposed sem --include-proposed / conflict / rejected)"));
    }
    if renames.is_empty() && consts.is_empty() && ftypes.is_empty() && locals.is_empty() {
        println!("nada a aplicar em {}", a.renames.display());
        return Ok(report);
    }

    let cc_dir = a.compile_commands.canonicalize().with_context(|| format!("--compile-commands {}", a.compile_commands.display()))?;
    let sources: BTreeSet<PathBuf> = compile_db_files(&cc_dir)?.into_iter().collect();
    if sources.is_empty() {
        bail!("compile_commands.json sem arquivos existentes");
    }
    // Candidatos: TUs + headers vizinhos das TUs + árvore de --headers + dicas `file`.
    let mut cands: BTreeSet<PathBuf> = sources.clone();
    for s in &sources {
        if let Some(d) = s.parent() {
            if let Ok(rd) = std::fs::read_dir(d) {
                for e in rd.flatten() {
                    let p = e.path();
                    if p.is_file() && HEADER_EXT.contains(&ext_of(&p).as_str()) {
                        cands.insert(p.canonicalize().unwrap_or(p));
                    }
                }
            }
        }
    }
    for h in &a.headers {
        let mut v = Vec::new();
        crate::factual::collect_files(h, &mut v);
        for p in v {
            let e = ext_of(&p);
            if HEADER_EXT.contains(&e.as_str()) || SOURCE_EXT.contains(&e.as_str()) {
                cands.insert(p.canonicalize().unwrap_or(p));
            }
        }
    }
    for f in renames.iter().filter_map(|r| r.file.as_ref()).chain(locals.iter().filter_map(|l| l.file.as_ref())) {
        let p = PathBuf::from(f).canonicalize().with_context(|| format!("dica file `{f}`"))?;
        cands.insert(p);
    }

    // Abre quem menciona algum símbolo antigo, ou (headers) as classes alvo de field_type/const_name.
    let ref_tokens: Vec<Regex> = renames.iter().map(|r| word_re(&r.from)).chain(locals.iter().map(|l| word_re(&l.from))).collect();
    let class_tokens: Vec<Regex> = ftypes
        .iter()
        .map(|f| f.class.as_str())
        .chain(consts.iter().map(|c| c.scope.as_str()))
        .chain(renames.iter().map(|r| r.scope.as_str()))
        .map(|c| word_re(c.rsplit("::").next().unwrap_or(c)))
        .collect();
    let mut snap = Snapshot { texts: BTreeMap::new() };
    let mut to_open = Vec::new();
    for p in &cands {
        let Ok(t) = std::fs::read_to_string(p) else { continue };
        let is_header = !sources.contains(p);
        if ref_tokens.iter().any(|r| r.is_match(&t)) || (is_header && class_tokens.iter().any(|r| r.is_match(&t))) {
            to_open.push(p.clone());
        }
        snap.texts.insert(p.clone(), t);
    }
    if to_open.is_empty() {
        bail!("nenhum arquivo candidato menciona os símbolos pedidos");
    }

    let root = a.root.clone().unwrap_or_else(|| cc_dir.clone());
    let mut lsp = Lsp::start(&a.clangd, &cc_dir, &root, a.clangd_log.as_deref())?;
    let mut errors_before = 0usize;
    let mut originals: BTreeMap<PathBuf, String> = BTreeMap::new();
    let result = (|| -> Result<()> {
        let mut uris = BTreeSet::new();
        for p in &to_open {
            let t = snap.texts[p].clone();
            uris.insert(lsp.did_open(p, &t)?);
        }
        lsp.wait_diagnostics(&uris)?;
        report.opened = uris.len();
        errors_before = count_errors(&lsp.diagnostics);
        if !a.allow_errors {
            for (u, d) in &lsp.diagnostics {
                let errs: Vec<_> = d.iter().filter(|x| x.get("severity").and_then(Value::as_u64) == Some(1)).collect();
                if !errs.is_empty() {
                    let m = errs[0].get("message").and_then(Value::as_str).unwrap_or("");
                    bail!("{u}: {} erro(s) de compilação no clangd (primeiro: {m}); referências ficariam incompletas — corrija ou use --allow-errors", errs.len());
                }
            }
        }
        let enc = lsp.encoding;
        let mut syms = Vec::new();
        for p in &to_open {
            let r = lsp.request("textDocument/documentSymbol", json!({"textDocument": {"uri": path_to_uri(p)}}))?;
            if let Some(arr) = r.as_array() {
                flatten(p, arr, "", &mut syms);
            }
        }
        let mut cx = Ctx { lsp: &mut lsp, snap, syms, enc, sources: sources.clone(), seq: 0, edits: BTreeMap::new() };

        const CLASS_KINDS: &[u64] = &[5, 23, 10, 3]; // Class, Struct, Enum, Namespace
        const FIELD_KINDS: &[u64] = &[8, 7, 13]; // Field, Property, Variable

        // --- renames
        for r in &renames {
            let q = format!("{}::{}", r.scope, r.from);
            let origin = format!("rename {q} → {}", r.to);
            // `field_60` e `m_0x60` (headers do sc-analyze types) são o mesmo membro sem nome.
            let mut r = r.clone();
            if cx.find(&q, &[]).is_none() {
                if let Some(alt) = offset_aliases(&r.from).into_iter().find(|al| cx.find(&format!("{}::{al}", r.scope), &[]).is_some()) {
                    r.from = alt;
                }
            }
            let q = format!("{}::{}", r.scope, r.from);
            let Some(s) = cx.find(&q, &[]) else {
                // Idempotência: já renomeado numa execução anterior.
                if cx.find(&format!("{}::{}", r.scope, r.to), &[]).is_some() {
                    report.commands_skipped.push(format!("{origin}: já aplicado"));
                    continue;
                }
                bail!("{origin}: símbolo não encontrado (documentSymbol) nos arquivos abertos");
            };
            let res = cx.lsp.request(
                "textDocument/rename",
                json!({"textDocument": {"uri": path_to_uri(&s.path)}, "position": {"line": s.sel.0, "character": s.sel.1}, "newName": r.to}),
            )?;
            let n = cx.workspace_edit(&res, &r.from, &origin, None)?;
            let k = cx.offsetof_edits(&r.scope, &r.from, &r.to, &origin, &to_open)?;
            let extra = if k > 0 { format!(" + {k} em offsetof") } else { String::new() };
            report.commands_applied.push(format!("{origin} ({n} ocorrências{extra})"));
        }

        // --- local renames
        for l in &locals {
            let origin = format!("local_rename {}: {} → {}", l.function, l.from, l.to);
            let f = cx
                .syms
                .iter()
                .filter(|s| [6, 9, 12].contains(&s.kind) && (s.qualified == l.function || s.name == l.function || s.qualified.ends_with(&format!("::{}", l.function))))
                .filter(|s| l.file.as_ref().is_none_or(|h| PathBuf::from(h).canonicalize().ok().as_deref() == Some(s.path.as_path())))
                .min_by_key(|s| (s.path.clone(), s.range.0))
                .cloned()
                .ok_or_else(|| anyhow!("{origin}: função não encontrada"))?;
            let fs = cx.off(&f.path, f.range.0, f.range.1)?;
            let fe = cx.off(&f.path, f.range.2, f.range.3)?;
            let text = cx.snap.text(&f.path)?.clone();
            let Some(m) = word_re(&l.from).find(&text[fs..fe]) else {
                if word_re(&l.to).is_match(&text[fs..fe]) {
                    report.commands_skipped.push(format!("{origin}: já aplicado"));
                    continue;
                }
                bail!("{origin}: `{}` não aparece no corpo", l.from);
            };
            let (line, ch) = offset_to_pos(&text, fs + m.start(), enc);
            let res = cx.lsp.request(
                "textDocument/rename",
                json!({"textDocument": {"uri": path_to_uri(&f.path)}, "position": {"line": line, "character": ch}, "newName": l.to}),
            )?;
            let n = cx.workspace_edit(&res, &l.from, &origin, Some((&f.path, fs, fe)))?;
            report.commands_applied.push(format!("{origin} ({n} ocorrências)"));
        }

        // --- field types
        for ft in &ftypes {
            let off = norm_offset(&ft.offset)?;
            let want = u64::from_str_radix(off.trim_start_matches("0x"), 16)?;
            let origin = format!("field_type {}@{off} → {}", ft.class, ft.ty);
            if !is_simple_type(&ft.ty) {
                bail!("{origin}: tipo não-simples");
            }
            let cls = cx.find(&ft.class, CLASS_KINDS).ok_or_else(|| anyhow!("{origin}: classe não encontrada"))?;
            let prefix = format!("{}::", ft.class);
            let mut fields: Vec<Sym> = cx
                .syms
                .iter()
                .filter(|s| s.path == cls.path && FIELD_KINDS.contains(&s.kind) && s.qualified.starts_with(&prefix) && !s.qualified[prefix.len()..].contains("::"))
                .cloned()
                .collect();
            // Primeiro o nome canônico `field_<hex>` (se ainda existir), depois os demais.
            let canon = offset_aliases(&format!("field_{}", off.trim_start_matches("0x")));
            fields.sort_by_key(|s| (!canon.contains(&s.name), s.sel.0));
            let mut hit = None;
            for f in fields {
                let h = cx.lsp.request("textDocument/hover", json!({"textDocument": {"uri": path_to_uri(&f.path)}, "position": {"line": f.sel.0, "character": f.sel.1}}))?;
                let (o, sz) = parse_field_hover(&hover_text(&h));
                if o == Some(want) {
                    hit = Some((f, sz));
                    break;
                }
            }
            let (f, size) = hit.ok_or_else(|| anyhow!("{origin}: nenhum membro com offset {want} (hover do clangd)"))?;
            match (known_type_size(&ft.ty), size) {
                (Some(n), Some(s)) if n == s => {}
                (Some(n), Some(s)) => bail!("{origin}: tamanho {n} B ≠ campo atual {s} B (layout mudaria)"),
                _ if a.force_field_types => {}
                _ => bail!("{origin}: tamanho do tipo novo desconhecido; confira o layout e use --force-field-types"),
            }
            let ts = cx.off(&f.path, f.range.0, f.range.1)?;
            let ns = cx.off(&f.path, f.sel.0, f.sel.1)?;
            let old = cx.snap.text(&f.path)?[ts..ns].to_string();
            let old_trim = old.trim_end();
            let squash = |t: &str| t.split_whitespace().collect::<String>();
            if squash(old_trim) == squash(&ft.ty) {
                report.commands_skipped.push(format!("{origin}: já aplicado"));
                continue;
            }
            if old_trim.is_empty() || old_trim.contains(',') || !is_simple_type(old_trim) {
                bail!("{origin}: declaração `{old}{}` não é simples (vários declaradores?)", f.name);
            }
            // `GB::cEcoGame*` → `GB::cEcoGame *` + nome; tipo por valor → `uint32_t ` + nome.
            let t = ft.ty.trim();
            let base = t.trim_end_matches(|c: char| c == '*' || c == '&' || c.is_whitespace());
            let decl = if base.len() == t.len() { format!("{t} ") } else { format!("{base} {}", t[base.len()..].replace(char::is_whitespace, "")) };
            cx.push(&f.path, ts, ns, decl, Some(old.clone()), &origin);
            report.commands_applied.push(format!("{origin} (era `{}`)", old_trim));
        }

        // --- const names
        for c in &consts {
            let origin = format!("const_name {}::{} = {}", c.scope, c.name, c.value);
            let cls = cx.find(&c.scope, &[5, 23]).ok_or_else(|| anyhow!("{origin}: classe não encontrada"))?;
            let val = norm_const_value(&c.value)?;
            let neg = val.starts_with('-');
            let mag = u64::from_str_radix(val.trim_start_matches('-').trim_start_matches("0x"), 16)?;
            let ty = c.ty.clone().unwrap_or_else(|| (if neg { "int64_t" } else if mag <= u32::MAX as u64 { "uint32_t" } else { "uint64_t" }).to_string());
            let lit = match ty.as_str() {
                "uint32_t" => format!("{val}u"),
                "uint64_t" => format!("{val}ull"),
                "int64_t" => format!("{val}ll"),
                _ => val.clone(),
            };
            let q = format!("{}::{}", c.scope, c.name);
            if let Some(ex) = cx.find(&q, &[]) {
                let s = cx.off(&ex.path, ex.range.0, ex.range.1)?;
                let e = cx.off(&ex.path, ex.range.2, ex.range.3)?;
                let t = cx.snap.text(&ex.path)?[s..e].to_string();
                if t.contains(&val) || t.contains(&lit) {
                    report.commands_skipped.push(format!("{origin}: já presente"));
                    continue;
                }
                bail!("{origin}: `{q}` já existe com outra definição (`{t}`)");
            }
            let end = cx.off(&cls.path, cls.range.2, cls.range.3)?;
            let text = cx.snap.text(&cls.path)?.clone();
            let brace = text[..end].rfind('}').ok_or_else(|| anyhow!("{origin}: fim da classe sem `}}`"))?;
            if text[brace + 1..end].trim() != "" {
                bail!("{origin}: fim da classe inesperado");
            }
            let line_start = text[..brace].rfind('\n').map(|i| i + 1).unwrap_or(0);
            let decl = format!("static constexpr {ty} {} = {lit}; // sc-migrate const_name", c.name);
            if text[line_start..brace].trim().is_empty() {
                let indent = &text[line_start..brace];
                cx.push(&cls.path, line_start, line_start, format!("{indent}public:\n{indent}    {decl}\n"), None, &origin);
            } else {
                cx.push(&cls.path, brace, brace, format!(" public: {decl} "), None, &origin);
            }
            report.commands_applied.push(origin);
        }

        // --- conferência e montagem por arquivo
        let edits = std::mem::take(&mut cx.edits);
        for (p, mut v) in edits {
            v.sort_by_key(|e| (e.start, e.end, e.seq));
            v.dedup_by(|b, a| a.start == b.start && a.end == b.end && a.new_text == b.new_text && a.start != a.end);
            let text = cx.snap.text(&p)?.clone();
            for e in &v {
                if let Some(old) = &e.expect_old {
                    if &text[e.start..e.end] != old {
                        bail!("{}: {}: trecho `{}` ≠ `{old}` esperado; abortado", p.display(), e.origin, &text[e.start..e.end]);
                    }
                }
            }
            for w in v.windows(2) {
                if w[0].end > w[1].start {
                    bail!("{}: edições sobrepostas ({} / {}); abortado", p.display(), w[0].origin, w[1].origin);
                }
            }
            originals.insert(p.clone(), text);
            report.files.insert(p, v);
        }
        Ok(())
    })();
    let _ = lsp.shutdown();
    result?;

    // Aplicação: ordem reversa de offset (e de seq para inserções no mesmo ponto), sobre o mesmo
    // snapshot que o clangd viu (arquivo mudou no meio → aborta).
    let mut new_texts = BTreeMap::new();
    for (p, v) in &report.files {
        let mut text = std::fs::read_to_string(p)?;
        if Some(&text) != originals.get(p) {
            bail!("{} mudou durante a execução; abortado sem gravar", p.display());
        }
        for e in v.iter().rev() {
            text.replace_range(e.start..e.end, &e.new_text);
        }
        new_texts.insert(p.clone(), text);
    }
    if a.dry_run || new_texts.is_empty() {
        return Ok(report);
    }
    for (p, t) in &new_texts {
        std::fs::write(p, t)?;
    }
    if !a.no_verify {
        // Verificação: clangd novo sobre o resultado; erro novo (p.ex. referência em macro que o
        // rename não cobriu) → restaura todos os arquivos.
        let check = (|| -> Result<(usize, String)> {
            let mut lsp = Lsp::start(&a.clangd, &cc_dir, &root, None)?;
            let mut uris = BTreeSet::new();
            for p in &to_open {
                let t = std::fs::read_to_string(p)?;
                uris.insert(lsp.did_open(p, &t)?);
            }
            let r = lsp.wait_diagnostics(&uris);
            let n = count_errors(&lsp.diagnostics);
            let first = first_error(&lsp.diagnostics);
            let _ = lsp.shutdown();
            r?;
            Ok((n, first))
        })();
        let bad = match &check {
            Ok((n, _)) => *n > errors_before,
            Err(_) => true,
        };
        if bad {
            for (p, t) in &originals {
                std::fs::write(p, t)?;
            }
            match check {
                Ok((n, first)) => bail!("verificação pós-aplicação: {n} erro(s) no clangd (antes: {errors_before}; primeiro: {first}); arquivos restaurados"),
                Err(e) => bail!("verificação pós-aplicação falhou ({e:#}); arquivos restaurados"),
            }
        }
        report.verified = true;
    }
    Ok(report)
}

/// Nomes equivalentes de membro sem nome: `field_60` ↔ `m_0x60`.
pub fn offset_aliases(name: &str) -> Vec<String> {
    let hex = name.strip_prefix("field_").or_else(|| name.strip_prefix("m_0x"));
    match hex {
        Some(h) if !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit()) => {
            let h = h.to_ascii_lowercase();
            vec![format!("field_{h}"), format!("m_0x{h}")].into_iter().filter(|x| x != name).collect()
        }
        _ => vec![],
    }
}

fn count_errors(d: &BTreeMap<String, Vec<Value>>) -> usize {
    d.values().flatten().filter(|x| x.get("severity").and_then(Value::as_u64) == Some(1)).count()
}

fn first_error(d: &BTreeMap<String, Vec<Value>>) -> String {
    for (u, v) in d {
        if let Some(x) = v.iter().find(|x| x.get("severity").and_then(Value::as_u64) == Some(1)) {
            return format!("{u}: {}", x.get("message").and_then(Value::as_str).unwrap_or(""));
        }
    }
    String::new()
}

pub fn print_report(r: &ApplyReport, dry_run: bool) {
    println!("clangd: {} arquivos abertos", r.opened);
    for c in &r.commands_applied {
        println!("  ✓ {c}");
    }
    for c in &r.commands_skipped {
        println!("  – {c}");
    }
    if r.verified {
        println!("  ✓ verificação pós-aplicação: clangd sem erros novos");
    }
    for (p, v) in &r.files {
        println!("{} {}: {} edições", if dry_run { "[dry-run]" } else { "gravado" }, p.display(), v.len());
        if dry_run {
            if let Ok(t) = std::fs::read_to_string(p) {
                for e in v {
                    let (l, c) = offset_to_pos(&t, e.start, Encoding::Utf8);
                    println!("    {}:{}: `{}` → `{}`  ({})", l + 1, c + 1, &t[e.start..e.end], e.new_text.replace('\n', "\\n"), e.origin);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_parsing() {
        let t = "### field `field_60`\n---\nType: `uint64_t`\nOffset: 96 bytes\nSize: 8 bytes, alignment 8 bytes\n";
        assert_eq!(parse_field_hover(t), (Some(96), Some(8)));
        assert_eq!(parse_field_hover("Offset: 0x60 bytes"), (Some(96), None));
    }

    #[test]
    fn aliases() {
        assert_eq!(offset_aliases("field_60"), vec!["m_0x60"]);
        assert_eq!(offset_aliases("m_0x6C"), vec!["field_6c", "m_0x6c"]);
        assert!(offset_aliases("mpEcoGame").is_empty());
    }

    #[test]
    fn type_sizes() {
        assert_eq!(known_type_size("GB::cEcoGame*"), Some(8));
        assert_eq!(known_type_size("uint32_t"), Some(4));
        assert_eq!(known_type_size("GB::cFoo"), None);
    }
}
