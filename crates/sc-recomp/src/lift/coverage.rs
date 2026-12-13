//! `sc-recomp lift-coverage`: as formas (`Code` do `iced-x86` + `/m`) que cobrem ≥ 99% das
//! instruções do `SimCitysub` em `out/phase0/isa_forms.tsv` (recontagem por fluxo da Fase 0),
//! uma instância real de cada no binário, levantada isoladamente com
//! `emit_all_defined_flags = true` e compilada com `-Werror`.

use super::cfg;
use super::compile;
use super::emit::{self, LiftedFn};
use super::operands::format_insn;
use super::program::Program;
use anyhow::{Context, Result, ensure};
use iced_x86::{Instruction, OpKind};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct FormCount {
    pub form: String,
    pub total: u64,
}

/// Lê `isa_forms.tsv` (cabeçalho `forma\ttotal\t...`), na ordem do arquivo (decrescente).
pub fn read_forms(path: &Path) -> Result<Vec<FormCount>> {
    let s = std::fs::read_to_string(path).with_context(|| format!("lendo {}", path.display()))?;
    let mut v = Vec::new();
    for (i, line) in s.lines().enumerate() {
        if i == 0 || line.trim().is_empty() {
            continue;
        }
        let mut it = line.split('\t');
        let form = it.next().context("linha sem forma")?.to_string();
        let total: u64 = it.next().context("linha sem total")?.parse().with_context(|| format!("total inválido na linha {}", i + 1))?;
        v.push(FormCount { form, total });
    }
    ensure!(!v.is_empty(), "{} vazio", path.display());
    Ok(v)
}

/// Menor prefixo (ordem decrescente de contagem) que cobre `num/den` das instruções.
/// Devolve (formas, total geral, total coberto).
pub fn select_coverage(rows: &[FormCount], num: u64, den: u64) -> (Vec<FormCount>, u64, u64) {
    let mut sorted = rows.to_vec();
    sorted.sort_by(|a, b| b.total.cmp(&a.total).then_with(|| a.form.cmp(&b.form)));
    let grand: u64 = sorted.iter().map(|r| r.total).sum();
    let mut acc = 0u64;
    let mut out = Vec::new();
    for r in sorted {
        if acc * den >= grand * num {
            break;
        }
        acc += r.total;
        out.push(r);
    }
    (out, grand, acc)
}

/// Forma de uma instrução, como na Fase 0 (`sc-analyze audit`): `Code` + `/m` se tem memória.
pub fn form_of(ins: &Instruction) -> String {
    let mut s = format!("{:?}", ins.code());
    if (0..ins.op_count()).any(|i| ins.op_kind(i) == OpKind::Memory) {
        s.push_str("/m");
    }
    s
}

/// Primeira instância (por endereço de função) de cada forma pedida, em código alcançado pela
/// descida recursiva.
pub fn find_instances(prog: &Program, wanted: &BTreeSet<String>) -> BTreeMap<String, (u64, Instruction)> {
    let mut found: BTreeMap<String, (u64, Instruction)> = BTreeMap::new();
    for &f in prog.funcs.keys() {
        if found.len() == wanted.len() {
            break;
        }
        let Ok(c) = cfg::build(prog, f) else { continue };
        for ins in c.insns.values() {
            let form = form_of(ins);
            if wanted.contains(&form) && !found.contains_key(&form) {
                found.insert(form, (f, *ins));
            }
        }
    }
    found
}

#[derive(Debug, Clone)]
pub struct FormResult {
    pub form: String,
    pub total: u64,
    /// (função, instrução) da instância usada.
    pub instance: Option<(u64, u64, String)>,
    /// Erro de lifting (None = suportada).
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CoverageReport {
    pub grand_total: u64,
    pub covered_total: u64,
    pub forms: Vec<FormResult>,
    pub supported: usize,
    pub tu_path: PathBuf,
    /// (variante, resultado da compilação).
    pub compiles: Vec<(String, std::result::Result<(), String>)>,
}

impl CoverageReport {
    pub fn ok(&self) -> bool {
        self.supported == self.forms.len() && self.compiles.iter().all(|(_, r)| r.is_ok())
    }
}

pub struct CompileCfg {
    pub clang: String,
    pub include: PathBuf,
}

/// Roda a cobertura de ≥ `num/den` (99/100 no gate) e grava a unidade em
/// `out_dir/lift_coverage.cpp`.
pub fn run(
    prog: &Program,
    forms_path: &Path,
    out_dir: &Path,
    compile_cfg: Option<&CompileCfg>,
    (num, den): (u64, u64),
) -> Result<CoverageReport> {
    let rows = read_forms(forms_path)?;
    let (sel, grand, covered) = select_coverage(&rows, num, den);
    let wanted: BTreeSet<String> = sel.iter().map(|r| r.form.clone()).collect();
    let inst = find_instances(prog, &wanted);
    let mut forms = Vec::new();
    let mut lifted: Vec<LiftedFn> = Vec::new();
    for r in &sel {
        let mut fr = FormResult { form: r.form.clone(), total: r.total, instance: None, error: None };
        match inst.get(&r.form) {
            None => fr.error = Some("nenhuma instância encontrada no binário".into()),
            Some((f, ins)) => {
                fr.instance = Some((*f, ins.ip(), format_insn(ins)));
                match emit::lift_isolated(prog, ins, &format!("sc_insn_{:x}", ins.ip())) {
                    Ok(mut l) => {
                        l.code = format!("// forma {} ({} ocorrências)\n{}", r.form, r.total, l.code);
                        lifted.push(l);
                    }
                    Err(e) => fr.error = Some(e.to_string()),
                }
            }
        }
        forms.push(fr);
    }
    let supported = forms.iter().filter(|f| f.error.is_none()).count();
    std::fs::create_dir_all(out_dir)?;
    let tu_path = out_dir.join("lift_coverage.cpp");
    let tu = emit::render_unit(
        &lifted,
        &format!("lift-coverage: {} formas (>= {num}/{den} de {} instruções), uma instância isolada por forma", sel.len(), grand),
    );
    std::fs::write(&tu_path, tu)?;
    let mut compiles = Vec::new();
    if let Some(c) = compile_cfg {
        let mut variants: Vec<(String, Vec<&str>)> = vec![("SC_TSO=1".into(), vec!["-DSC_TSO=1"]), ("SC_TSO=0".into(), vec!["-DSC_TSO=0"])];
        if cfg!(target_os = "macos") {
            let other = if cfg!(target_arch = "aarch64") { "x86_64" } else { "arm64" };
            variants.push((format!("-arch {other} SC_TSO=1"), vec!["-arch", other, "-DSC_TSO=1"]));
        }
        for (name, extra) in variants {
            let obj = out_dir.join(format!("lift_coverage_{}.o", name.replace([' ', '=', '-'], "_")));
            let r = compile::compile_object(&c.clang, &c.include, &tu_path, &obj, &extra).map_err(|e| e.to_string());
            compiles.push((name, r));
        }
    }
    Ok(CoverageReport { grand_total: grand, covered_total: covered, forms, supported, tu_path, compiles })
}
