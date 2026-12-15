//! Parser and differential comparator for the headless harness summaries.
//!
//! `sc_headless` (lifted arm64 code) and `sc_oracle_headless` (x86_64 under Rosetta 2) both write
//! `<out-dir>/<tool>_summary.tsv` via `schh::write_outputs` (`runtime/tools/sc_headless_common.h`):
//!
//! ```text
//! key\tvalue
//! <fact key>\t<fact value>        (deterministic facts, in emission order)
//! perf.<key>\t<%.3f>             (wall-clock telemetry, never compared)
//! ```
//!
//! The same facts are printed on stdout as `key=value` lines (what `sc_headless_check.cmake`
//! greps for), so [`Summary::parse_stdout`] accepts that form too.
//!
//! The reference gate is `diff <(grep -v '^perf' a) <(grep -v '^perf' b)`: every non-`perf.` line
//! must be identical and in the same order. [`compare`] implements that contract and explains each
//! difference at field level — e.g. a checkpoint fact
//! `checkpoint.000100 = simticks=100 bytes=123 sha256=<hex>` that diverges only in `sha256` is
//! reported as a [`FactCategory::Checkpoint`] row with a single `sha256` [`FieldDiff`].
//!
//! [`CheckpointTable`] parses the companion `<tool>_checkpoints.tsv`
//! (`tick simticks bytes sha256 file`) and compares it ignoring the per-side `file` path.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

use crate::hash::is_sha256_hex;

/// Header line of `<tool>_summary.tsv`.
pub const SUMMARY_HEADER: &str = "key\tvalue";
/// Header line of `<tool>_checkpoints.tsv`.
pub const CHECKPOINTS_HEADER: &str = "tick\tsimticks\tbytes\tsha256\tfile";
/// Prefix of non-deterministic telemetry lines.
pub const PERF_PREFIX: &str = "perf.";

/// Errors raised while parsing summary / checkpoint tables.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SummaryError {
    /// A non-empty line without the expected separator (`\t` or `=`).
    MalformedLine { line: usize, text: String },
    /// A line with an empty key.
    EmptyKey { line: usize },
    /// A checkpoint table row with the wrong number of columns.
    BadColumnCount { line: usize, expected: usize, found: usize },
    /// The checkpoint table header is missing or different.
    BadHeader { found: String },
}

impl fmt::Display for SummaryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedLine { line, text } => write!(f, "line {line}: malformed fact {text:?}"),
            Self::EmptyKey { line } => write!(f, "line {line}: empty key"),
            Self::BadColumnCount { line, expected, found } => {
                write!(f, "line {line}: expected {expected} columns, found {found}")
            }
            Self::BadHeader { found } => write!(f, "unexpected header {found:?}"),
        }
    }
}

impl std::error::Error for SummaryError {}

/// One deterministic fact (`key`, `value`) with its 1-based source line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fact {
    pub line: usize,
    pub key: String,
    pub value: String,
}

impl Fact {
    /// Semantic category of this fact (drives triage in diff reports).
    #[must_use]
    pub fn category(&self) -> FactCategory {
        FactCategory::classify(&self.key, &self.value)
    }

    /// `name=value` fields of a structured value (e.g. `simticks=100 bytes=1 sha256=…`).
    ///
    /// Returns `None` when the value is not a pure space-separated `k=v` list.
    #[must_use]
    pub fn fields(&self) -> Option<Vec<(&str, &str)>> {
        parse_fields(&self.value)
    }
}

/// Semantic category of a fact, inferred from its key (and value shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum FactCategory {
    /// `<prefix>.NNNNNN` → `simticks=… bytes=… sha256=…` (ecogame) or
    /// `scgame.frame.NNNNNN` → `… simticks=… save_sha256=…` (scgame) save checkpoints.
    Checkpoint,
    /// `*.simticks`.
    SimTicks,
    /// `*unit_slots*` (unit slot / valid unit slot counts).
    UnitSlots,
    /// `ecogame.final.mxcsr_control`.
    MxcsrControl,
    /// `*_sha256` content digests (package keys/data, city file…).
    Digest,
    /// Anything else (load/init/dbpf/script facts).
    Other,
}

impl FactCategory {
    /// Classifies a fact by key and value.
    #[must_use]
    pub fn classify(key: &str, value: &str) -> Self {
        let last = key.rsplit('.').next().unwrap_or(key);
        if key.ends_with("mxcsr_control") {
            Self::MxcsrControl
        } else if key.starts_with("scgame.frame.")
            || (last.len() == 6
                && last.bytes().all(|b| b.is_ascii_digit())
                && parse_fields(value).is_some_and(|f| f.iter().any(|(k, _)| *k == "sha256")))
        {
            Self::Checkpoint
        } else if last == "simticks" {
            Self::SimTicks
        } else if key.contains("unit_slots") {
            Self::UnitSlots
        } else if key.ends_with("sha256") {
            Self::Digest
        } else {
            Self::Other
        }
    }
}

impl fmt::Display for FactCategory {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Checkpoint => "checkpoint",
            Self::SimTicks => "simticks",
            Self::UnitSlots => "unit_slots",
            Self::MxcsrControl => "mxcsr_control",
            Self::Digest => "digest",
            Self::Other => "other",
        })
    }
}

/// Splits `a=1 b=2` into fields; `None` unless every token is `k=v` with a non-empty key.
fn parse_fields(value: &str) -> Option<Vec<(&str, &str)>> {
    let mut out = Vec::new();
    for tok in value.split(' ').filter(|t| !t.is_empty()) {
        let (k, v) = tok.split_once('=')?;
        if k.is_empty() {
            return None;
        }
        out.push((k, v));
    }
    (!out.is_empty()).then_some(out)
}

/// A parsed headless summary: deterministic facts (ordered) plus the ignored `perf.*` telemetry.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Summary {
    facts: Vec<Fact>,
    perf: Vec<Fact>,
}

impl Summary {
    /// Parses `<tool>_summary.tsv`. The `key\tvalue` header is optional; blank lines are skipped;
    /// the value is everything after the first tab (so a value may itself contain tabs).
    pub fn parse_tsv(text: &str) -> Result<Self, SummaryError> {
        Self::parse_with(text, '\t', true)
    }

    /// Parses the stdout form (`key=value` per line, as printed by `schh::fact`). Lines that are
    /// not facts are rejected, so feed stdout only (logs go to stderr in the harness).
    pub fn parse_stdout(text: &str) -> Result<Self, SummaryError> {
        Self::parse_with(text, '=', false)
    }

    fn parse_with(text: &str, sep: char, allow_header: bool) -> Result<Self, SummaryError> {
        let mut s = Self::default();
        for (idx, raw) in text.lines().enumerate() {
            let line = idx + 1;
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            if raw.is_empty() || (allow_header && idx == 0 && raw == SUMMARY_HEADER) {
                continue;
            }
            let (key, value) = raw
                .split_once(sep)
                .ok_or_else(|| SummaryError::MalformedLine { line, text: raw.to_owned() })?;
            if key.is_empty() {
                return Err(SummaryError::EmptyKey { line });
            }
            let fact = Fact { line, key: key.to_owned(), value: value.to_owned() };
            if key.starts_with(PERF_PREFIX) {
                s.perf.push(fact);
            } else {
                s.facts.push(fact);
            }
        }
        Ok(s)
    }

    /// Builds a summary from `(key, value)` pairs (lines numbered from 2, as after the header).
    pub fn from_pairs<K: Into<String>, V: Into<String>>(pairs: impl IntoIterator<Item = (K, V)>) -> Self {
        let mut s = Self::default();
        for (i, (k, v)) in pairs.into_iter().enumerate() {
            let fact = Fact { line: i + 2, key: k.into(), value: v.into() };
            if fact.key.starts_with(PERF_PREFIX) {
                s.perf.push(fact);
            } else {
                s.facts.push(fact);
            }
        }
        s
    }

    /// Serialises back to the exact `<tool>_summary.tsv` layout (facts, then perf).
    #[must_use]
    pub fn to_tsv(&self) -> String {
        let mut out = format!("{SUMMARY_HEADER}\n");
        for f in self.facts.iter().chain(&self.perf) {
            out.push_str(&f.key);
            out.push('\t');
            out.push_str(&f.value);
            out.push('\n');
        }
        out
    }

    /// Deterministic facts in emission order.
    #[must_use]
    pub fn facts(&self) -> &[Fact] {
        &self.facts
    }

    /// Ignored `perf.*` telemetry lines.
    #[must_use]
    pub fn perf(&self) -> &[Fact] {
        &self.perf
    }

    /// First value for `key`.
    #[must_use]
    pub fn get(&self, key: &str) -> Option<&str> {
        self.facts.iter().find(|f| f.key == key).map(|f| f.value.as_str())
    }

    /// `ecogame.final.simticks` as an integer.
    #[must_use]
    pub fn final_simticks(&self) -> Option<u64> {
        self.get("ecogame.final.simticks")?.parse().ok()
    }

    /// `ecogame.final.mxcsr_control` (`0x1F80` style) as an integer.
    #[must_use]
    pub fn mxcsr_control(&self) -> Option<u32> {
        let v = self.get("ecogame.final.mxcsr_control")?;
        let hex = v.strip_prefix("0x").or_else(|| v.strip_prefix("0X"))?;
        u32::from_str_radix(hex, 16).ok()
    }

    /// `(fact key, sha256 hex)` for every checkpoint fact (`sha256=` or `save_sha256=` field).
    #[must_use]
    pub fn checkpoint_digests(&self) -> Vec<(&str, &str)> {
        self.facts
            .iter()
            .filter(|f| f.category() == FactCategory::Checkpoint)
            .filter_map(|f| {
                let digest = f
                    .fields()?
                    .into_iter()
                    .find(|(k, _)| *k == "sha256" || *k == "save_sha256")?
                    .1;
                Some((f.key.as_str(), digest))
            })
            .collect()
    }

    /// Facts whose `sha256`-like value/field is not 64 lowercase hex digits. Useful to reject a
    /// truncated or corrupted summary before diffing.
    #[must_use]
    pub fn malformed_digests(&self) -> Vec<&Fact> {
        self.facts
            .iter()
            .filter(|f| {
                if f.key.ends_with("sha256") {
                    return !is_sha256_hex(&f.value);
                }
                f.fields().is_some_and(|fs| {
                    fs.iter().any(|(k, v)| k.ends_with("sha256") && !is_sha256_hex(v))
                })
            })
            .collect()
    }
}

/// What happened to one fact between expected (reference / oracle) and actual (candidate).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiffKind {
    /// Present in expected only.
    Missing,
    /// Present in actual only.
    Extra,
    /// Present on both sides with different values.
    Changed,
    /// Same values, but the fact appears at a different position (the `diff` gate is ordered).
    Moved,
}

impl fmt::Display for DiffKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Missing => "missing",
            Self::Extra => "extra",
            Self::Changed => "changed",
            Self::Moved => "moved",
        })
    }
}

/// One differing `k=v` field inside a structured fact value.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDiff {
    pub name: String,
    pub expected: Option<String>,
    pub actual: Option<String>,
}

/// One row of a summary diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffRow {
    pub kind: DiffKind,
    pub key: String,
    /// 0-based occurrence index of `key` (facts may repeat; matched in order).
    pub occurrence: usize,
    pub category: FactCategory,
    pub expected: Option<String>,
    pub actual: Option<String>,
    /// 1-based source lines on each side.
    pub expected_line: Option<usize>,
    pub actual_line: Option<usize>,
    /// Field-level detail for `Changed` rows whose values are `k=v` lists.
    pub fields: Vec<FieldDiff>,
}

impl fmt::Display for DiffRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let dash = "-".to_owned();
        let e = self.expected.as_ref().unwrap_or(&dash);
        let a = self.actual.as_ref().unwrap_or(&dash);
        write!(f, "[{}/{}] {}", self.kind, self.category, self.key)?;
        if self.occurrence > 0 {
            write!(f, "#{}", self.occurrence)?;
        }
        match self.kind {
            DiffKind::Missing => write!(f, ": expected {e:?}, absent"),
            DiffKind::Extra => write!(f, ": unexpected {a:?}"),
            DiffKind::Moved => write!(
                f,
                ": line {} → {}",
                self.expected_line.unwrap_or(0),
                self.actual_line.unwrap_or(0)
            ),
            DiffKind::Changed if !self.fields.is_empty() => {
                for (i, fd) in self.fields.iter().enumerate() {
                    let fe = fd.expected.as_deref().unwrap_or("-");
                    let fa = fd.actual.as_deref().unwrap_or("-");
                    write!(f, "{} {}: {fe} → {fa}", if i == 0 { ":" } else { ";" }, fd.name)?;
                }
                Ok(())
            }
            DiffKind::Changed => write!(f, ": {e:?} → {a:?}"),
        }
    }
}

/// Options for [`compare_with`].
#[derive(Debug, Clone)]
pub struct CompareOptions {
    /// Additional key prefixes to ignore (on top of `perf.`, which is never part of the facts).
    pub ignore_prefixes: Vec<String>,
    /// Report [`DiffKind::Moved`] rows when equal facts appear in a different order.
    pub check_order: bool,
}

impl Default for CompareOptions {
    fn default() -> Self {
        Self { ignore_prefixes: Vec::new(), check_order: true }
    }
}

/// Result of comparing two summaries.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SummaryDiff {
    /// Number of facts compared on the expected side (after ignores).
    pub compared: usize,
    pub rows: Vec<DiffRow>,
}

impl SummaryDiff {
    /// `true` when the deterministic facts are identical (the `diff` gate would pass).
    #[must_use]
    pub fn is_identical(&self) -> bool {
        self.rows.is_empty()
    }

    /// Rows of one category.
    pub fn by_category(&self, cat: FactCategory) -> impl Iterator<Item = &DiffRow> {
        self.rows.iter().filter(move |r| r.category == cat)
    }

    /// Number of rows per category (deterministic order).
    #[must_use]
    pub fn category_counts(&self) -> BTreeMap<FactCategory, usize> {
        let mut m = BTreeMap::new();
        for r in &self.rows {
            *m.entry(r.category).or_insert(0) += 1;
        }
        m
    }
}

impl fmt::Display for SummaryDiff {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_identical() {
            return writeln!(f, "summary: identical ({} facts)", self.compared);
        }
        writeln!(f, "summary: {} difference(s) over {} facts", self.rows.len(), self.compared)?;
        for r in &self.rows {
            writeln!(f, "  {r}")?;
        }
        Ok(())
    }
}

/// Compares `expected` (e.g. `sc_oracle_headless_summary.tsv`) against `actual`
/// (e.g. `sc_headless_summary.tsv`) with default options.
#[must_use]
pub fn compare(expected: &Summary, actual: &Summary) -> SummaryDiff {
    compare_with(expected, actual, &CompareOptions::default())
}

type Keyed<'a> = Vec<((&'a str, usize), &'a Fact)>;

fn keyed<'a>(s: &'a Summary, opts: &CompareOptions) -> Keyed<'a> {
    let mut seen: HashMap<&str, usize> = HashMap::new();
    s.facts
        .iter()
        .filter(|f| !opts.ignore_prefixes.iter().any(|p| f.key.starts_with(p.as_str())))
        .map(|f| {
            let n = seen.entry(f.key.as_str()).or_insert(0);
            let occ = *n;
            *n += 1;
            ((f.key.as_str(), occ), f)
        })
        .collect()
}

fn field_diffs(expected: &str, actual: &str) -> Vec<FieldDiff> {
    let (Some(fe), Some(fa)) = (parse_fields(expected), parse_fields(actual)) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (k, ve) in &fe {
        match fa.iter().find(|(ka, _)| ka == k) {
            Some((_, va)) if va == ve => {}
            other => out.push(FieldDiff {
                name: (*k).to_owned(),
                expected: Some((*ve).to_owned()),
                actual: other.map(|(_, va)| (*va).to_owned()),
            }),
        }
    }
    for (k, va) in &fa {
        if !fe.iter().any(|(ke, _)| ke == k) {
            out.push(FieldDiff { name: (*k).to_owned(), expected: None, actual: Some((*va).to_owned()) });
        }
    }
    out
}

/// Full comparison. Rows come in expected order (missing/changed/moved), then extras in actual
/// order — deterministic for identical inputs.
#[must_use]
pub fn compare_with(expected: &Summary, actual: &Summary, opts: &CompareOptions) -> SummaryDiff {
    let exp = keyed(expected, opts);
    let act = keyed(actual, opts);
    let act_index: HashMap<(&str, usize), usize> =
        act.iter().enumerate().map(|(i, (k, _))| (*k, i)).collect();
    let exp_keys: HashMap<(&str, usize), ()> = exp.iter().map(|(k, _)| (*k, ())).collect();

    // Ordering: walk the common keys; a common, equal fact is "moved" if it is not part of the
    // longest in-order run (approximated greedily by a monotone pointer over actual positions —
    // exact for the usual single-move or swap cases and never flags identical orderings).
    let mut rows = Vec::new();
    let mut last_pos: Option<usize> = None;
    for ((key, occ), fe) in &exp {
        let row_base = |kind, actual: Option<&Fact>, fields| DiffRow {
            kind,
            key: (*key).to_owned(),
            occurrence: *occ,
            category: fe.category(),
            expected: Some(fe.value.clone()),
            actual: actual.map(|a| a.value.clone()),
            expected_line: Some(fe.line),
            actual_line: actual.map(|a| a.line),
            fields,
        };
        match act_index.get(&(*key, *occ)) {
            None => rows.push(row_base(DiffKind::Missing, None, Vec::new())),
            Some(&pos) => {
                let fa = act[pos].1;
                let in_order = last_pos.is_none_or(|lp| pos > lp);
                if in_order {
                    last_pos = Some(pos);
                }
                if fe.value != fa.value {
                    rows.push(row_base(DiffKind::Changed, Some(fa), field_diffs(&fe.value, &fa.value)));
                } else if opts.check_order && !in_order {
                    rows.push(row_base(DiffKind::Moved, Some(fa), Vec::new()));
                }
            }
        }
    }
    for ((key, occ), fa) in &act {
        if !exp_keys.contains_key(&(*key, *occ)) {
            rows.push(DiffRow {
                kind: DiffKind::Extra,
                key: (*key).to_owned(),
                occurrence: *occ,
                category: fa.category(),
                expected: None,
                actual: Some(fa.value.clone()),
                expected_line: None,
                actual_line: Some(fa.line),
                fields: Vec::new(),
            });
        }
    }
    SummaryDiff { compared: exp.len(), rows }
}

/// One row of `<tool>_checkpoints.tsv`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointRow {
    pub line: usize,
    /// `tick` column: `NNN` (ecogame) or `fNNN` (scgame frame).
    pub tick: String,
    pub simticks: String,
    pub bytes: String,
    pub sha256: String,
    /// Per-side path (`-` when not kept); ignored by comparisons.
    pub file: String,
}

/// Parsed `<tool>_checkpoints.tsv`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CheckpointTable {
    pub rows: Vec<CheckpointRow>,
}

/// One differing checkpoint (or `None` on a side when the tick is absent there).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckpointDiff {
    pub tick: String,
    pub expected: Option<CheckpointRow>,
    pub actual: Option<CheckpointRow>,
    /// Names of differing columns (`simticks`, `bytes`, `sha256`); empty when one side is absent.
    pub columns: Vec<&'static str>,
}

impl CheckpointTable {
    /// Parses the table (header required, exactly 5 tab-separated columns per row).
    pub fn parse(text: &str) -> Result<Self, SummaryError> {
        let mut lines = text.lines().enumerate();
        let header = lines.next().map(|(_, l)| l.strip_suffix('\r').unwrap_or(l)).unwrap_or("");
        if header != CHECKPOINTS_HEADER {
            return Err(SummaryError::BadHeader { found: header.to_owned() });
        }
        let mut rows = Vec::new();
        for (idx, raw) in lines {
            let raw = raw.strip_suffix('\r').unwrap_or(raw);
            if raw.is_empty() {
                continue;
            }
            let cols: Vec<&str> = raw.split('\t').collect();
            if cols.len() != 5 {
                return Err(SummaryError::BadColumnCount { line: idx + 1, expected: 5, found: cols.len() });
            }
            rows.push(CheckpointRow {
                line: idx + 1,
                tick: cols[0].to_owned(),
                simticks: cols[1].to_owned(),
                bytes: cols[2].to_owned(),
                sha256: cols[3].to_owned(),
                file: cols[4].to_owned(),
            });
        }
        Ok(Self { rows })
    }

    /// Compares by tick, ignoring `file`. Result follows expected order, then extra ticks.
    #[must_use]
    pub fn compare(&self, actual: &Self) -> Vec<CheckpointDiff> {
        let mut out = Vec::new();
        for e in &self.rows {
            match actual.rows.iter().find(|a| a.tick == e.tick) {
                None => out.push(CheckpointDiff {
                    tick: e.tick.clone(),
                    expected: Some(e.clone()),
                    actual: None,
                    columns: Vec::new(),
                }),
                Some(a) => {
                    let mut columns = Vec::new();
                    if e.simticks != a.simticks {
                        columns.push("simticks");
                    }
                    if e.bytes != a.bytes {
                        columns.push("bytes");
                    }
                    if e.sha256 != a.sha256 {
                        columns.push("sha256");
                    }
                    if !columns.is_empty() {
                        out.push(CheckpointDiff {
                            tick: e.tick.clone(),
                            expected: Some(e.clone()),
                            actual: Some(a.clone()),
                            columns,
                        });
                    }
                }
            }
        }
        for a in &actual.rows {
            if !self.rows.iter().any(|e| e.tick == a.tick) {
                out.push(CheckpointDiff { tick: a.tick.clone(), expected: None, actual: Some(a.clone()), columns: Vec::new() });
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA_A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const SHA_B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn sample(perf_ms: &str) -> String {
        format!(
            "key\tvalue\n\
             load.init_funcs\t374\n\
             dbpf.keys_sha256\t{SHA_A}\n\
             ecogame.loaded.simticks\t0\n\
             ecogame.loaded.unit_slots\t4096\n\
             ecogame.loaded.valid_unit_slots\t812\n\
             checkpoint.000000\tsimticks=0 bytes=12345 sha256={SHA_A}\n\
             checkpoint.000100\tsimticks=100 bytes=12399 sha256={SHA_B}\n\
             ecogame.ticks\t100\n\
             ecogame.final.simticks\t100\n\
             ecogame.final.mxcsr_control\t0x1F80\n\
             perf.checkpoints_ms\t{perf_ms}\n\
             perf.ticks_ms\t1.000\n"
        )
    }

    #[test]
    fn parses_tsv_and_separates_perf() {
        let s = Summary::parse_tsv(&sample("12.345")).unwrap();
        assert_eq!(s.facts().len(), 10);
        assert_eq!(s.perf().len(), 2);
        assert_eq!(s.facts()[0].line, 2);
        assert_eq!(s.get("ecogame.loaded.unit_slots"), Some("4096"));
        assert_eq!(s.final_simticks(), Some(100));
        assert_eq!(s.mxcsr_control(), Some(0x1F80));
        assert!(s.malformed_digests().is_empty());
    }

    #[test]
    fn tsv_round_trip_is_exact() {
        let text = sample("3.000");
        assert_eq!(Summary::parse_tsv(&text).unwrap().to_tsv(), text);
    }

    #[test]
    fn stdout_form_matches_tsv_form() {
        let tsv = Summary::parse_tsv(&sample("1.0")).unwrap();
        let stdout: String = tsv.facts().iter().map(|f| format!("{}={}\n", f.key, f.value)).collect();
        let out = Summary::parse_stdout(&stdout).unwrap();
        assert!(compare(&tsv, &out).is_identical());
        // stdout splits on the first '=' only, so structured values survive.
        assert_eq!(out.get("checkpoint.000100").unwrap(), format!("simticks=100 bytes=12399 sha256={SHA_B}"));
    }

    #[test]
    fn perf_lines_never_cause_diffs() {
        let a = Summary::parse_tsv(&sample("1.000")).unwrap();
        let b = Summary::parse_tsv(&sample("999.999")).unwrap();
        let d = compare(&a, &b);
        assert!(d.is_identical(), "{d}");
        assert_eq!(d.compared, 10);
    }

    #[test]
    fn malformed_lines_are_rejected() {
        assert_eq!(
            Summary::parse_tsv("key\tvalue\nnot a fact\n"),
            Err(SummaryError::MalformedLine { line: 2, text: "not a fact".into() })
        );
        assert_eq!(Summary::parse_tsv("\tvalue_without_key\n"), Err(SummaryError::EmptyKey { line: 1 }));
        // Header only counts on line 1.
        assert!(Summary::parse_tsv("a\t1\nkey\tvalue\n").unwrap().get("key").is_some());
    }

    #[test]
    fn categories() {
        use FactCategory as C;
        assert_eq!(C::classify("checkpoint.000100", &format!("simticks=1 bytes=2 sha256={SHA_A}")), C::Checkpoint);
        assert_eq!(C::classify("rt.000500", &format!("simticks=1 bytes=2 sha256={SHA_A}")), C::Checkpoint);
        assert_eq!(C::classify("scgame.frame.000010", "app=1 gamemode=0"), C::Checkpoint);
        assert_eq!(C::classify("script.000050", "slots=3 valid=1"), C::Other);
        assert_eq!(C::classify("ecogame.final.simticks", "1"), C::SimTicks);
        assert_eq!(C::classify("ecogame.loaded.valid_unit_slots", "1"), C::UnitSlots);
        assert_eq!(C::classify("ecogame.final.mxcsr_control", "0x9F80"), C::MxcsrControl);
        assert_eq!(C::classify("ecogame.city_sha256", SHA_A), C::Digest);
        assert_eq!(C::classify("load.init_funcs", "374"), C::Other);
    }

    #[test]
    fn checkpoint_digests_cover_both_harness_shapes() {
        let s = Summary::from_pairs([
            ("checkpoint.000000".to_owned(), format!("simticks=0 bytes=1 sha256={SHA_A}")),
            ("scgame.frame.000007".to_owned(), format!("app=1 city=1 simticks=5 unit_slots=9 valid_units=2 save_bytes=3 save_sha256={SHA_B}")),
            ("scgame.frame.000008".to_owned(), "app=1 gamemode=1 city=0 ui_loading=1 ui_finalized=0".to_owned()),
        ]);
        assert_eq!(
            s.checkpoint_digests(),
            vec![("checkpoint.000000", SHA_A), ("scgame.frame.000007", SHA_B)]
        );
    }

    #[test]
    fn mutation_one_hex_digit_in_checkpoint_sha_is_caught() {
        let a = Summary::parse_tsv(&sample("1")).unwrap();
        let mutated_sha = format!("{}c", &SHA_B[..63]);
        let b = Summary::parse_tsv(&sample("1").replace(&format!("sha256={SHA_B}"), &format!("sha256={mutated_sha}"))).unwrap();
        let d = compare(&a, &b);
        assert_eq!(d.rows.len(), 1, "{d}");
        let r = &d.rows[0];
        assert_eq!(r.kind, DiffKind::Changed);
        assert_eq!(r.key, "checkpoint.000100");
        assert_eq!(r.category, FactCategory::Checkpoint);
        assert_eq!(
            r.fields,
            vec![FieldDiff { name: "sha256".into(), expected: Some(SHA_B.into()), actual: Some(mutated_sha) }]
        );
        assert_eq!(r.expected_line, Some(8));
        assert_eq!(r.actual_line, Some(8));
    }

    #[test]
    fn mutation_every_single_byte_of_every_fact_is_caught() {
        let text = sample("1");
        let a = Summary::parse_tsv(&text).unwrap();
        for fact in a.facts() {
            for pos in 0..fact.value.len() {
                let mut v = fact.value.clone().into_bytes();
                v[pos] = if v[pos] == b'7' { b'8' } else { b'7' };
                let mutated = String::from_utf8(v).unwrap();
                let pairs = a.facts().iter().map(|f| {
                    (f.key.clone(), if f.key == fact.key { mutated.clone() } else { f.value.clone() })
                });
                let d = compare(&a, &Summary::from_pairs(pairs));
                assert_eq!(d.rows.len(), 1, "{}[{pos}]", fact.key);
                assert_eq!(d.rows[0].kind, DiffKind::Changed);
                assert_eq!(d.rows[0].key, fact.key);
            }
        }
    }

    #[test]
    fn simticks_unit_slots_and_mxcsr_rows_are_categorised() {
        let a = Summary::parse_tsv(&sample("1")).unwrap();
        let b = Summary::parse_tsv(
            &sample("1")
                .replace("ecogame.final.simticks\t100", "ecogame.final.simticks\t101")
                .replace("valid_unit_slots\t812", "valid_unit_slots\t811")
                .replace("0x1F80", "0x9F80"),
        )
        .unwrap();
        let d = compare(&a, &b);
        let counts = d.category_counts();
        assert_eq!(counts.get(&FactCategory::SimTicks), Some(&1));
        assert_eq!(counts.get(&FactCategory::UnitSlots), Some(&1));
        assert_eq!(counts.get(&FactCategory::MxcsrControl), Some(&1));
        assert_eq!(d.rows.len(), 3);
        assert_eq!(b.mxcsr_control(), Some(0x9F80));
    }

    #[test]
    fn missing_and_extra_facts() {
        let a = Summary::from_pairs([("x", "1"), ("checkpoint.000100", "simticks=100"), ("z", "3")]);
        let b = Summary::from_pairs([("x", "1"), ("z", "3"), ("w", "4")]);
        let d = compare(&a, &b);
        assert_eq!(d.rows.len(), 2);
        assert_eq!((d.rows[0].kind, d.rows[0].key.as_str()), (DiffKind::Missing, "checkpoint.000100"));
        assert_eq!((d.rows[1].kind, d.rows[1].key.as_str()), (DiffKind::Extra, "w"));
        assert_eq!(d.rows[1].actual_line, Some(4));
        let text = d.to_string();
        assert!(text.contains("2 difference(s)"), "{text}");
        assert!(text.contains("[missing/other] checkpoint.000100"), "{text}");
    }

    #[test]
    fn reorder_is_reported_when_checked() {
        let a = Summary::from_pairs([("a", "1"), ("b", "2"), ("c", "3")]);
        let b = Summary::from_pairs([("b", "2"), ("a", "1"), ("c", "3")]);
        let d = compare(&a, &b);
        assert_eq!(d.rows.len(), 1, "{d}");
        assert_eq!(d.rows[0].kind, DiffKind::Moved);
        let lax = compare_with(&a, &b, &CompareOptions { check_order: false, ..Default::default() });
        assert!(lax.is_identical());
    }

    #[test]
    fn duplicate_keys_match_by_occurrence() {
        let a = Summary::from_pairs([("k", "1"), ("k", "2")]);
        let b = Summary::from_pairs([("k", "1"), ("k", "3")]);
        let d = compare(&a, &b);
        assert_eq!(d.rows.len(), 1);
        assert_eq!(d.rows[0].occurrence, 1);
        assert!(d.rows[0].to_string().contains("k#1"));
        let c = Summary::from_pairs([("k", "1")]);
        let d = compare(&a, &c);
        assert_eq!((d.rows[0].kind, d.rows[0].occurrence), (DiffKind::Missing, 1));
    }

    #[test]
    fn field_level_added_and_removed_fields() {
        let a = Summary::from_pairs([("scgame.frame.000001", "app=1 city=0")]);
        let b = Summary::from_pairs([("scgame.frame.000001", "app=1 simticks=3")]);
        let d = compare(&a, &b);
        let names: Vec<_> = d.rows[0].fields.iter().map(|f| (f.name.as_str(), f.expected.is_some(), f.actual.is_some())).collect();
        assert_eq!(names, vec![("city", true, false), ("simticks", false, true)]);
    }

    #[test]
    fn ignore_prefixes() {
        let a = Summary::from_pairs([("load.imports", "1"), ("x", "1")]);
        let b = Summary::from_pairs([("load.imports", "2"), ("x", "1")]);
        let opts = CompareOptions { ignore_prefixes: vec!["load.".into()], check_order: true };
        assert!(compare_with(&a, &b, &opts).is_identical());
        assert!(!compare(&a, &b).is_identical());
    }

    #[test]
    fn malformed_digests_detected() {
        let s = Summary::from_pairs([
            ("dbpf.data_sha256", "deadbeef".to_owned()),
            ("checkpoint.000001", format!("simticks=1 bytes=1 sha256={}", &SHA_A[..63])),
            ("ok_sha256", SHA_A.to_owned()),
        ]);
        let bad: Vec<_> = s.malformed_digests().iter().map(|f| f.key.as_str()).collect();
        assert_eq!(bad, vec!["dbpf.data_sha256", "checkpoint.000001"]);
    }

    #[test]
    fn checkpoint_table_ignores_file_column_and_catches_digest_flip() {
        let a = format!("{CHECKPOINTS_HEADER}\n0\t0\t10\t{SHA_A}\t/a/checkpoint_000000.egb\n100\t100\t11\t{SHA_B}\t-\n");
        let b = format!("{CHECKPOINTS_HEADER}\n0\t0\t10\t{SHA_A}\t/b/x.egb\n100\t100\t11\t{SHA_A}\t-\nf7\t5\t1\t{SHA_A}\t-\n");
        let ta = CheckpointTable::parse(&a).unwrap();
        let tb = CheckpointTable::parse(&b).unwrap();
        assert!(ta.compare(&ta).is_empty());
        let d = ta.compare(&tb);
        assert_eq!(d.len(), 2);
        assert_eq!((d[0].tick.as_str(), d[0].columns.clone()), ("100", vec!["sha256"]));
        assert_eq!(d[1].tick, "f7");
        assert!(d[1].expected.is_none());
    }

    #[test]
    fn checkpoint_table_errors() {
        assert!(matches!(CheckpointTable::parse("nope\n"), Err(SummaryError::BadHeader { .. })));
        assert_eq!(
            CheckpointTable::parse(&format!("{CHECKPOINTS_HEADER}\n1\t2\n")),
            Err(SummaryError::BadColumnCount { line: 2, expected: 5, found: 2 })
        );
    }
}
