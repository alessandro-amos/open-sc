//! `sc-migrate verify-report`: funil de verificação dos candidatos migrados.
//!
//! 1. compila cada `sc_fn_<addr>.cpp` em paralelo (`clang++ -std=c++20 -O2 -Wall -Wextra -Werror` +
//!    flags obrigatórias de D2), 2. junta o resultado do harness diferencial (`--diff-results`, do
//!    `sc_diff_fn`) e 3. o gate de 1.000 ticks (`--ticks-results`). Gera tabela Markdown + JSON.

use anyhow::{anyhow, bail, Context, Result};
use regex::Regex;
use serde::Serialize;
use serde_json::Value;
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

/// Linhas de diagnóstico guardadas por candidato (alimentam a Rodada 2).
pub const MAX_DIAG_LINES: usize = 60;

pub const BASE_FLAGS: &[&str] = &["-std=c++20", "-O2", "-Wall", "-Wextra", "-Werror", "-fno-strict-aliasing", "-fwrapv", "-ffp-contract=off", "-DSC_TSO=1"];

pub struct VerifyArgs {
    pub candidates: PathBuf,
    pub cxx: PathBuf,
    pub includes: Vec<PathBuf>,
    pub extra_flags: Vec<String>,
    pub jobs: usize,
    pub diff_results: Option<PathBuf>,
    pub ticks_results: Option<PathBuf>,
    pub out_md: Option<PathBuf>,
    pub out_json: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Row {
    pub file: String,
    pub addr: Option<String>,
    pub compiled: bool,
    pub diagnostics: String,
    pub diff: Option<bool>,
    pub ticks: Option<bool>,
}

#[derive(Debug, Serialize)]
pub struct VerifySummary {
    /// Diretório dos candidatos e linha de compilação (usados por `prepare --retry-from-verify`).
    pub candidates: String,
    pub cxx: String,
    pub flags: Vec<String>,
    pub total: usize,
    pub compiled: usize,
    pub diff_passed: Option<usize>,
    pub diff_known: usize,
    pub ticks_passed: Option<usize>,
    pub ticks_known: usize,
    pub rows: Vec<Row>,
}

fn addr_of(name: &str) -> Option<u64> {
    let re = Regex::new(r"^sc_fn_([0-9a-f]+)\.(cpp|cc|cxx)$").unwrap();
    re.captures(name).and_then(|c| u64::from_str_radix(&c[1], 16).ok())
}

fn parse_addr(v: &Value) -> Option<u64> {
    match v {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => {
            let t = s.trim().trim_start_matches("sc_fn_");
            let h = t.strip_prefix("0x").unwrap_or(t);
            u64::from_str_radix(h, 16).ok()
        }
        _ => None,
    }
}

/// Resultados por função: JSON (`[{"addr", "pass"}]`, `{"results": [...]}`, `{"0x..": true}`) ou
/// JSONL (`{"addr", "pass"}` por linha). `pass` também aceita `ok`/`passed`/`status: "pass"`.
pub fn load_results(path: &Path) -> Result<BTreeMap<u64, bool>> {
    let t = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    let mut out = BTreeMap::new();
    let pass_of = |e: &Value| -> Option<bool> {
        ["pass", "ok", "passed"]
            .iter()
            .find_map(|k| e.get(*k).and_then(Value::as_bool))
            .or_else(|| e.get("status").and_then(Value::as_str).map(|s| matches!(s, "pass" | "passed" | "ok")))
    };
    let mut push_entry = |e: &Value| {
        if let (Some(a), Some(p)) = (["addr", "address", "function", "fn"].iter().find_map(|k| e.get(*k).and_then(parse_addr)), pass_of(e)) {
            out.insert(a, p);
        }
    };
    match serde_json::from_str::<Value>(&t) {
        Ok(Value::Array(a)) => a.iter().for_each(&mut push_entry),
        Ok(Value::Object(o)) => {
            if let Some(a) = o.get("results").and_then(Value::as_array) {
                a.iter().for_each(&mut push_entry);
            } else {
                for (k, v) in &o {
                    if let (Some(a), Some(p)) = (parse_addr(&Value::String(k.clone())), v.as_bool().or_else(|| pass_of(v))) {
                        out.insert(a, p);
                    }
                }
            }
        }
        _ => {
            for (i, l) in t.lines().enumerate() {
                if l.trim().is_empty() {
                    continue;
                }
                let v: Value = serde_json::from_str(l).map_err(|e| anyhow!("{}:{}: {e}", path.display(), i + 1))?;
                push_entry(&v);
            }
        }
    }
    Ok(out)
}

fn compile_one(cxx: &Path, flags: &[String], file: &Path, obj: &Path) -> (bool, String) {
    let o = Command::new(cxx).args(flags).arg("-c").arg(file).arg("-o").arg(obj).output();
    match o {
        Ok(o) => {
            let err = String::from_utf8_lossy(&o.stderr).to_string();
            let first: String = err.lines().take(MAX_DIAG_LINES).collect::<Vec<_>>().join("\n");
            (o.status.success() && err.trim().is_empty(), first)
        }
        Err(e) => (false, format!("não executou {}: {e}", cxx.display())),
    }
}

pub fn run(a: &VerifyArgs) -> Result<VerifySummary> {
    if !a.candidates.is_dir() {
        bail!("--candidates {} não é diretório", a.candidates.display());
    }
    let mut files: Vec<PathBuf> = std::fs::read_dir(&a.candidates)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| matches!(p.extension().and_then(|e| e.to_str()), Some("cpp" | "cc" | "cxx")))
        .collect();
    files.sort();
    let mut flags: Vec<String> = BASE_FLAGS.iter().map(|s| s.to_string()).collect();
    for i in &a.includes {
        flags.push(format!("-I{}", i.display()));
    }
    flags.extend(a.extra_flags.iter().cloned());
    let objdir = std::env::temp_dir().join(format!("sc-migrate-verify-{}", std::process::id()));
    std::fs::create_dir_all(&objdir)?;

    let queue = Arc::new(Mutex::new(files.clone().into_iter().enumerate().collect::<Vec<_>>()));
    let results: Arc<Mutex<BTreeMap<usize, (bool, String)>>> = Arc::new(Mutex::new(BTreeMap::new()));
    let jobs = a.jobs.max(1).min(files.len().max(1));
    let mut handles = Vec::new();
    for _ in 0..jobs {
        let q = queue.clone();
        let r = results.clone();
        let cxx = a.cxx.clone();
        let flags = flags.clone();
        let objdir = objdir.clone();
        handles.push(std::thread::spawn(move || loop {
            let item = q.lock().unwrap().pop();
            let Some((i, f)) = item else { break };
            let obj = objdir.join(format!("{i}.o"));
            let res = compile_one(&cxx, &flags, &f, &obj);
            let _ = std::fs::remove_file(&obj);
            r.lock().unwrap().insert(i, res);
        }));
    }
    for h in handles {
        let _ = h.join();
    }
    let _ = std::fs::remove_dir_all(&objdir);

    let diff = a.diff_results.as_deref().map(load_results).transpose()?;
    let ticks = a.ticks_results.as_deref().map(load_results).transpose()?;
    let results = results.lock().unwrap().clone();
    let mut rows = Vec::new();
    for (i, f) in files.iter().enumerate() {
        let name = f.file_name().unwrap().to_string_lossy().to_string();
        let addr = addr_of(&name);
        let (compiled, diagnostics) = results.get(&i).cloned().unwrap_or((false, "não compilado".into()));
        rows.push(Row {
            file: name,
            addr: addr.map(|x| format!("0x{x:x}")),
            compiled,
            diagnostics,
            diff: addr.and_then(|x| diff.as_ref().and_then(|d| d.get(&x).copied())),
            ticks: addr.and_then(|x| ticks.as_ref().and_then(|d| d.get(&x).copied())),
        });
    }
    let s = VerifySummary {
        candidates: a.candidates.to_string_lossy().to_string(),
        cxx: a.cxx.to_string_lossy().to_string(),
        flags: flags.clone(),
        total: rows.len(),
        compiled: rows.iter().filter(|r| r.compiled).count(),
        diff_passed: diff.as_ref().map(|_| rows.iter().filter(|r| r.compiled && r.diff == Some(true)).count()),
        diff_known: rows.iter().filter(|r| r.diff.is_some()).count(),
        ticks_passed: ticks.as_ref().map(|_| rows.iter().filter(|r| r.compiled && r.diff != Some(false) && r.ticks == Some(true)).count()),
        ticks_known: rows.iter().filter(|r| r.ticks.is_some()).count(),
        rows,
    };
    let md = render_md(&s, &flags, a);
    if let Some(p) = &a.out_md {
        std::fs::write(p, &md)?;
    }
    if let Some(p) = &a.out_json {
        std::fs::write(p, serde_json::to_string_pretty(&s)? + "\n")?;
    }
    print!("{md}");
    Ok(s)
}

fn frac(n: usize, d: usize) -> String {
    if d == 0 {
        "0 / 0".into()
    } else {
        format!("{n} / {d} ({:.1}%)", 100.0 * n as f64 / d as f64)
    }
}

fn render_md(s: &VerifySummary, flags: &[String], a: &VerifyArgs) -> String {
    let mut md = String::new();
    let _ = writeln!(md, "# verify-report — {}\n", a.candidates.display());
    let _ = writeln!(md, "`{} {}`\n", a.cxx.display(), flags.join(" "));
    let _ = writeln!(md, "| métrica | valor |\n|---|---|");
    let _ = writeln!(md, "| compiladas / total | {} |", frac(s.compiled, s.total));
    let _ = writeln!(
        md,
        "| aprovadas no diferencial / total | {} |",
        match s.diff_passed {
            Some(n) => format!("{} (com resultado: {})", frac(n, s.total), s.diff_known),
            None => "n/d (sem --diff-results)".into(),
        }
    );
    let _ = writeln!(
        md,
        "| gate 1000 ticks / total | {} |",
        match s.ticks_passed {
            Some(n) => format!("{} (com resultado: {})", frac(n, s.total), s.ticks_known),
            None => "n/d (sem --ticks-results)".into(),
        }
    );
    let _ = writeln!(md, "\n| arquivo | compila | diferencial | 1000 ticks | diagnóstico |\n|---|---|---|---|---|");
    let yn = |b: Option<bool>| match b {
        Some(true) => "✓",
        Some(false) => "✗",
        None => "–",
    };
    for r in &s.rows {
        let d = r.diagnostics.lines().next().unwrap_or("").replace('|', "\\|");
        let _ = writeln!(md, "| {} | {} | {} | {} | {} |", r.file, if r.compiled { "✓" } else { "✗" }, yn(r.diff), yn(r.ticks), d);
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn results_shapes() {
        let d = std::env::temp_dir().join(format!("scm-vr-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("r.json");
        std::fs::write(&p, r#"[{"addr":"0x1009200c0","pass":true},{"addr":"sc_fn_100920140","status":"fail"}]"#).unwrap();
        let r = load_results(&p).unwrap();
        assert_eq!(r.get(&0x1009200c0), Some(&true));
        assert_eq!(r.get(&0x100920140), Some(&false));
        std::fs::write(&p, "{\"addr\":\"1009200c0\",\"ok\":true}\n{\"addr\":\"100920140\",\"ok\":false}\n").unwrap();
        assert_eq!(load_results(&p).unwrap().len(), 2);
        std::fs::write(&p, r#"{"0x1009200c0": true}"#).unwrap();
        assert_eq!(load_results(&p).unwrap().get(&0x1009200c0), Some(&true));
    }

    #[test]
    fn compiles_in_parallel_with_werror() {
        let d = std::env::temp_dir().join(format!("scm-vc-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("sc_fn_1.cpp"), "int f(int x) { return x + 1; }\n").unwrap();
        std::fs::write(d.join("sc_fn_2.cpp"), "int g(int x) { int unused; return x; }\n").unwrap(); // -Werror
        std::fs::write(d.join("sc_fn_3.cpp"), "int h( { }\n").unwrap();
        let diff = d.join("diff.json");
        std::fs::write(&diff, r#"[{"addr":"0x1","pass":true},{"addr":"0x2","pass":true}]"#).unwrap();
        let a = VerifyArgs {
            candidates: d.clone(),
            cxx: PathBuf::from("clang++"),
            includes: vec![],
            extra_flags: vec![],
            jobs: 4,
            diff_results: Some(diff),
            ticks_results: None,
            out_md: Some(d.join("r.md")),
            out_json: None,
        };
        let s = run(&a).unwrap();
        assert_eq!(s.total, 3);
        assert_eq!(s.compiled, 1);
        assert_eq!(s.diff_passed, Some(1)); // sc_fn_2 passou no diferencial mas não compila
        assert!(std::fs::read_to_string(d.join("r.md")).unwrap().contains("| compiladas / total | 1 / 3 (33.3%) |"));
    }
}
