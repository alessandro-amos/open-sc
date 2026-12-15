//! Ratchet / threshold comparator for metric tables.
//!
//! A [`Baseline`] stores, per metric, a [`Direction`] (PSNR / SSIM / coverage are
//! [`Direction::HigherIsBetter`]; CPU or memory budgets are [`Direction::LowerIsBetter`]), the
//! current bar and an allowed slack. [`evaluate`] classifies fresh [`Measurements`]; a run passes
//! when nothing regressed beyond its slack, nothing is missing and nothing is non-finite.
//! [`RatchetReport::tightened`] returns the new baseline where every improved metric moves to its
//! measured value — the bar only ever tightens, never loosens.
//!
//! On-disk format (TSV, sorted by metric, values printed with Rust's shortest round-trip `f64`
//! formatting so rewriting an unchanged baseline is byte-identical):
//!
//! ```text
//! metric\tdirection\tvalue\ttolerance
//! render.psnr_db\thigher\t42.5\t0.01
//! cpu.frame_ms\tlower\t8.25\t0.5
//! ```
//!
//! Measurements use `metric\tvalue` (header `metric\tvalue` optional). Lines starting with `#`
//! are comments in both.

use std::collections::BTreeMap;
use std::fmt;

/// Header of a baseline file.
pub const BASELINE_HEADER: &str = "metric\tdirection\tvalue\ttolerance";
/// Header of a measurements file.
pub const MEASUREMENTS_HEADER: &str = "metric\tvalue";

/// Which way is better.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    /// e.g. PSNR, SSIM, coverage.
    HigherIsBetter,
    /// e.g. CPU time, memory, error counts.
    LowerIsBetter,
}

impl Direction {
    fn token(self) -> &'static str {
        match self {
            Self::HigherIsBetter => "higher",
            Self::LowerIsBetter => "lower",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        match s {
            "higher" => Some(Self::HigherIsBetter),
            "lower" => Some(Self::LowerIsBetter),
            _ => None,
        }
    }

    /// Signed improvement of `measured` over `baseline` (positive = better).
    #[must_use]
    pub fn gain(self, baseline: f64, measured: f64) -> f64 {
        match self {
            Self::HigherIsBetter => measured - baseline,
            Self::LowerIsBetter => baseline - measured,
        }
    }
}

/// Parse errors.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoldenError {
    BadColumnCount { line: usize, expected: usize, found: usize },
    BadDirection { line: usize, text: String },
    BadNumber { line: usize, text: String },
    /// Tolerances must be finite and ≥ 0; baseline values finite.
    BadValue { line: usize, metric: String },
    DuplicateMetric { line: usize, metric: String },
    EmptyMetric { line: usize },
}

impl fmt::Display for GoldenError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadColumnCount { line, expected, found } => {
                write!(f, "line {line}: expected {expected} columns, found {found}")
            }
            Self::BadDirection { line, text } => write!(f, "line {line}: bad direction {text:?} (higher|lower)"),
            Self::BadNumber { line, text } => write!(f, "line {line}: bad number {text:?}"),
            Self::BadValue { line, metric } => write!(f, "line {line}: {metric}: non-finite value or negative tolerance"),
            Self::DuplicateMetric { line, metric } => write!(f, "line {line}: duplicate metric {metric}"),
            Self::EmptyMetric { line } => write!(f, "line {line}: empty metric name"),
        }
    }
}

impl std::error::Error for GoldenError {}

/// One baseline entry.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaselineEntry {
    pub direction: Direction,
    /// Current bar.
    pub value: f64,
    /// Allowed slack in the worse direction (absolute, ≥ 0).
    pub tolerance: f64,
}

impl BaselineEntry {
    #[must_use]
    pub fn higher(value: f64, tolerance: f64) -> Self {
        Self { direction: Direction::HigherIsBetter, value, tolerance }
    }

    #[must_use]
    pub fn lower(value: f64, tolerance: f64) -> Self {
        Self { direction: Direction::LowerIsBetter, value, tolerance }
    }

    /// Worst acceptable measurement (`value ∓ tolerance`).
    #[must_use]
    pub fn limit(&self) -> f64 {
        match self.direction {
            Direction::HigherIsBetter => self.value - self.tolerance,
            Direction::LowerIsBetter => self.value + self.tolerance,
        }
    }
}

/// Metric bars, keyed and ordered by name.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Baseline {
    pub metrics: BTreeMap<String, BaselineEntry>,
}

fn data_lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.lines().enumerate().filter_map(|(i, l)| {
        let l = l.strip_suffix('\r').unwrap_or(l);
        (!l.trim().is_empty() && !l.starts_with('#')).then_some((i + 1, l))
    })
}

fn parse_f64(line: usize, s: &str) -> Result<f64, GoldenError> {
    s.trim().parse::<f64>().map_err(|_| GoldenError::BadNumber { line, text: s.to_owned() })
}

impl Baseline {
    /// Parses the TSV format (header optional).
    pub fn parse(text: &str) -> Result<Self, GoldenError> {
        let mut metrics = BTreeMap::new();
        for (line, l) in data_lines(text) {
            if l == BASELINE_HEADER {
                continue;
            }
            let cols: Vec<&str> = l.split('\t').collect();
            if cols.len() != 4 {
                return Err(GoldenError::BadColumnCount { line, expected: 4, found: cols.len() });
            }
            let metric = cols[0].trim();
            if metric.is_empty() {
                return Err(GoldenError::EmptyMetric { line });
            }
            let direction = Direction::parse(cols[1].trim())
                .ok_or_else(|| GoldenError::BadDirection { line, text: cols[1].to_owned() })?;
            let value = parse_f64(line, cols[2])?;
            let tolerance = parse_f64(line, cols[3])?;
            if !value.is_finite() || !tolerance.is_finite() || tolerance < 0.0 {
                return Err(GoldenError::BadValue { line, metric: metric.to_owned() });
            }
            if metrics.insert(metric.to_owned(), BaselineEntry { direction, value, tolerance }).is_some() {
                return Err(GoldenError::DuplicateMetric { line, metric: metric.to_owned() });
            }
        }
        Ok(Self { metrics })
    }

    /// Serialises deterministically (sorted, shortest round-trip floats).
    #[must_use]
    pub fn to_tsv(&self) -> String {
        let mut out = format!("{BASELINE_HEADER}\n");
        for (m, e) in &self.metrics {
            out.push_str(&format!("{m}\t{}\t{:?}\t{:?}\n", e.direction.token(), e.value, e.tolerance));
        }
        out
    }

    /// Inserts / replaces a metric (builder style).
    #[must_use]
    pub fn with(mut self, metric: impl Into<String>, entry: BaselineEntry) -> Self {
        self.metrics.insert(metric.into(), entry);
        self
    }
}

/// Measured values for one run.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Measurements {
    pub values: BTreeMap<String, f64>,
}

impl Measurements {
    /// Parses `metric\tvalue` lines (header optional). Non-finite values (`NaN`, `inf`) are kept so
    /// that [`evaluate`] can flag them.
    pub fn parse(text: &str) -> Result<Self, GoldenError> {
        let mut values = BTreeMap::new();
        for (line, l) in data_lines(text) {
            if l == MEASUREMENTS_HEADER {
                continue;
            }
            let cols: Vec<&str> = l.split('\t').collect();
            if cols.len() != 2 {
                return Err(GoldenError::BadColumnCount { line, expected: 2, found: cols.len() });
            }
            let metric = cols[0].trim();
            if metric.is_empty() {
                return Err(GoldenError::EmptyMetric { line });
            }
            if values.insert(metric.to_owned(), parse_f64(line, cols[1])?).is_some() {
                return Err(GoldenError::DuplicateMetric { line, metric: metric.to_owned() });
            }
        }
        Ok(Self { values })
    }

    /// Builds from pairs.
    pub fn from_pairs<K: Into<String>>(pairs: impl IntoIterator<Item = (K, f64)>) -> Self {
        Self { values: pairs.into_iter().map(|(k, v)| (k.into(), v)).collect() }
    }
}

/// Classification of one metric.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Status {
    /// Worse than `value` by more than the tolerance (`by` = how far past the limit).
    Regressed { by: f64 },
    /// Within `[limit, value + epsilon]` — not worse beyond slack, not a tightening improvement.
    Held,
    /// Better than the bar by more than the tightening epsilon.
    Improved { by: f64 },
    /// In the baseline but not measured.
    Missing,
    /// Measured but not in the baseline (informational unless `strict_new`).
    New,
    /// Measured value is NaN or infinite.
    NonFinite,
}

impl Status {
    /// Whether this status fails the gate under `policy`.
    #[must_use]
    pub fn fails(&self, policy: &RatchetPolicy) -> bool {
        match self {
            Self::Regressed { .. } | Self::Missing | Self::NonFinite => true,
            Self::New => policy.strict_new,
            Self::Held | Self::Improved { .. } => false,
        }
    }
}

/// One report row.
#[derive(Debug, Clone, PartialEq)]
pub struct RatchetRow {
    pub metric: String,
    pub baseline: Option<BaselineEntry>,
    pub measured: Option<f64>,
    pub status: Status,
}

impl fmt::Display for RatchetRow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.measured.map_or_else(|| "-".to_owned(), |v| v.to_string());
        let b = self
            .baseline
            .map_or_else(|| "-".to_owned(), |e| format!("{} {} ±{}", e.direction.token(), e.value, e.tolerance));
        let s = match self.status {
            Status::Regressed { by } => format!("REGRESSED (past limit by {by})"),
            Status::Held => "held".to_owned(),
            Status::Improved { by } => format!("improved by {by}"),
            Status::Missing => "MISSING".to_owned(),
            Status::New => "new".to_owned(),
            Status::NonFinite => "NON-FINITE".to_owned(),
        };
        write!(f, "{}: measured {m} vs baseline {b}: {s}", self.metric)
    }
}

/// Evaluation knobs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RatchetPolicy {
    /// Minimum gain before a metric counts as improved and the bar moves (avoids churn on noise).
    pub tighten_epsilon: f64,
    /// Treat metrics absent from the baseline as failures.
    pub strict_new: bool,
}

impl Default for RatchetPolicy {
    fn default() -> Self {
        Self { tighten_epsilon: 0.0, strict_new: false }
    }
}

/// Full evaluation.
#[derive(Debug, Clone, PartialEq)]
pub struct RatchetReport {
    pub policy: RatchetPolicy,
    /// Sorted by metric name.
    pub rows: Vec<RatchetRow>,
}

impl RatchetReport {
    /// `true` when no row fails under the policy.
    #[must_use]
    pub fn passed(&self) -> bool {
        !self.rows.iter().any(|r| r.status.fails(&self.policy))
    }

    /// Failing rows.
    pub fn failures(&self) -> impl Iterator<Item = &RatchetRow> {
        self.rows.iter().filter(|r| r.status.fails(&self.policy))
    }

    /// New baseline: improved metrics move to their measured value; nothing is ever loosened, and
    /// metrics without a direction (new) are not adopted.
    #[must_use]
    pub fn tightened(&self, baseline: &Baseline) -> Baseline {
        let mut out = baseline.clone();
        for r in &self.rows {
            if let (Status::Improved { .. }, Some(v)) = (r.status, r.measured)
                && let Some(e) = out.metrics.get_mut(&r.metric)
            {
                e.value = v;
            }
        }
        out
    }
}

impl fmt::Display for RatchetReport {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "ratchet: {}", if self.passed() { "PASS" } else { "FAIL" })?;
        for r in &self.rows {
            writeln!(f, "  {r}")?;
        }
        Ok(())
    }
}

/// Evaluates with the default policy.
#[must_use]
pub fn evaluate(baseline: &Baseline, measured: &Measurements) -> RatchetReport {
    evaluate_with(baseline, measured, RatchetPolicy::default())
}

/// Classifies every metric present on either side.
#[must_use]
pub fn evaluate_with(baseline: &Baseline, measured: &Measurements, policy: RatchetPolicy) -> RatchetReport {
    let mut names: Vec<&String> = baseline.metrics.keys().chain(measured.values.keys()).collect();
    names.sort();
    names.dedup();
    let rows = names
        .into_iter()
        .map(|name| {
            let b = baseline.metrics.get(name).copied();
            let m = measured.values.get(name).copied();
            let status = match (b, m) {
                (_, Some(v)) if !v.is_finite() => Status::NonFinite,
                (Some(_), None) => Status::Missing,
                (None, _) => Status::New,
                (Some(e), Some(v)) => {
                    let gain = e.direction.gain(e.value, v);
                    if gain < -e.tolerance {
                        Status::Regressed { by: -gain - e.tolerance }
                    } else if gain > policy.tighten_epsilon {
                        Status::Improved { by: gain }
                    } else {
                        Status::Held
                    }
                }
            };
            RatchetRow { metric: name.clone(), baseline: b, measured: m, status }
        })
        .collect();
    RatchetReport { policy, rows }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base() -> Baseline {
        Baseline::default()
            .with("render.psnr_db", BaselineEntry::higher(42.5, 0.0))
            .with("render.ssim", BaselineEntry::higher(0.98, 0.001))
            .with("coverage.fn_pct", BaselineEntry::higher(61.0, 0.0))
            .with("cpu.frame_ms", BaselineEntry::lower(8.25, 0.5))
    }

    fn at_bar() -> Measurements {
        Measurements::from_pairs([
            ("render.psnr_db", 42.5),
            ("render.ssim", 0.98),
            ("coverage.fn_pct", 61.0),
            ("cpu.frame_ms", 8.25),
        ])
    }

    #[test]
    fn exact_bar_holds() {
        let r = evaluate(&base(), &at_bar());
        assert!(r.passed(), "{r}");
        assert!(r.rows.iter().all(|row| row.status == Status::Held));
        assert_eq!(r.tightened(&base()), base());
    }

    #[test]
    fn tolerance_absorbs_noise_but_not_more() {
        let mut m = at_bar();
        m.values.insert("cpu.frame_ms".into(), 8.75); // exactly at limit
        m.values.insert("render.ssim".into(), 0.9795);
        assert!(evaluate(&base(), &m).passed());
        m.values.insert("cpu.frame_ms".into(), 8.76);
        let r = evaluate(&base(), &m);
        assert!(!r.passed());
        let fails: Vec<_> = r.failures().map(|row| row.metric.as_str()).collect();
        assert_eq!(fails, vec!["cpu.frame_ms"]);
        let Status::Regressed { by } = r.failures().next().unwrap().status else { panic!() };
        assert!((by - 0.01).abs() < 1e-9);
    }

    #[test]
    fn mutation_smallest_regression_on_zero_tolerance_metric_fails() {
        let mut m = at_bar();
        m.values.insert("render.psnr_db".into(), f64::from_bits(42.5f64.to_bits() - 1));
        let r = evaluate(&base(), &m);
        assert!(!r.passed(), "{r}");
        assert!(matches!(r.rows.iter().find(|x| x.metric == "render.psnr_db").unwrap().status, Status::Regressed { .. }));
    }

    #[test]
    fn improvements_tighten_and_never_loosen() {
        let mut m = at_bar();
        m.values.insert("coverage.fn_pct".into(), 63.5);
        m.values.insert("cpu.frame_ms".into(), 7.0);
        m.values.insert("render.ssim".into(), 0.9795); // slightly worse, within slack
        let r = evaluate(&base(), &m);
        assert!(r.passed());
        let t = r.tightened(&base());
        assert_eq!(t.metrics["coverage.fn_pct"].value, 63.5);
        assert_eq!(t.metrics["cpu.frame_ms"].value, 7.0);
        assert_eq!(t.metrics["render.ssim"].value, 0.98, "held metrics keep their bar");
        assert_eq!(t.metrics["cpu.frame_ms"].tolerance, 0.5);
        // The old "at bar" run now regresses against the tightened baseline.
        let again = evaluate(&t, &at_bar());
        assert!(!again.passed());
        assert_eq!(again.failures().count(), 2);
    }

    #[test]
    fn tighten_epsilon_suppresses_churn() {
        let mut m = at_bar();
        m.values.insert("coverage.fn_pct".into(), 61.05);
        let policy = RatchetPolicy { tighten_epsilon: 0.1, strict_new: false };
        let r = evaluate_with(&base(), &m, policy);
        assert_eq!(r.tightened(&base()), base());
        assert!(matches!(evaluate(&base(), &m).rows[0].status, Status::Improved { .. }));
    }

    #[test]
    fn missing_new_and_nonfinite() {
        let mut m = at_bar();
        m.values.remove("render.ssim");
        m.values.insert("audio.snr_db".into(), 90.0);
        let r = evaluate(&base(), &m);
        assert!(!r.passed());
        let st: BTreeMap<_, _> = r.rows.iter().map(|x| (x.metric.as_str(), x.status)).collect();
        assert_eq!(st["render.ssim"], Status::Missing);
        assert_eq!(st["audio.snr_db"], Status::New);
        assert!(!r.tightened(&base()).metrics.contains_key("audio.snr_db"));

        let mut m = at_bar();
        m.values.insert("audio.snr_db".into(), 90.0);
        assert!(evaluate(&base(), &m).passed());
        assert!(!evaluate_with(&base(), &m, RatchetPolicy { strict_new: true, ..Default::default() }).passed());

        let mut m = at_bar();
        m.values.insert("render.psnr_db".into(), f64::NAN);
        let r = evaluate(&base(), &m);
        assert!(!r.passed());
        assert!(r.to_string().contains("NON-FINITE"));
        // A NaN never tightens anything.
        assert_eq!(r.tightened(&base()), base());
    }

    #[test]
    fn baseline_tsv_round_trip_is_byte_identical() {
        let text = base().to_tsv();
        assert!(text.starts_with(BASELINE_HEADER));
        let parsed = Baseline::parse(&text).unwrap();
        assert_eq!(parsed, base());
        assert_eq!(parsed.to_tsv(), text);
        assert!(text.contains("cpu.frame_ms\tlower\t8.25\t0.5\n"));
        assert!(text.contains("render.psnr_db\thigher\t42.5\t0.0\n"));
    }

    #[test]
    fn parse_comments_and_errors() {
        let ok = "# budgets\nmetric\tdirection\tvalue\ttolerance\n\ncpu.ms\tlower\t1\t0\n";
        assert_eq!(Baseline::parse(ok).unwrap().metrics.len(), 1);
        assert_eq!(
            Baseline::parse("a\tup\t1\t0\n"),
            Err(GoldenError::BadDirection { line: 1, text: "up".into() })
        );
        assert!(matches!(Baseline::parse("a\thigher\tx\t0\n"), Err(GoldenError::BadNumber { line: 1, .. })));
        assert!(matches!(Baseline::parse("a\thigher\t1\t-1\n"), Err(GoldenError::BadValue { .. })));
        assert!(matches!(Baseline::parse("a\thigher\tNaN\t0\n"), Err(GoldenError::BadValue { .. })));
        assert!(matches!(Baseline::parse("a\thigher\t1\n"), Err(GoldenError::BadColumnCount { .. })));
        assert!(matches!(
            Baseline::parse("a\thigher\t1\t0\na\tlower\t1\t0\n"),
            Err(GoldenError::DuplicateMetric { line: 2, .. })
        ));
        assert_eq!(Baseline::parse(" \thigher\t1\t0\n"), Err(GoldenError::EmptyMetric { line: 1 }));

        let m = Measurements::parse("metric\tvalue\nx\t1.5\ny\tNaN\n").unwrap();
        assert_eq!(m.values["x"], 1.5);
        assert!(m.values["y"].is_nan());
        assert!(Measurements::parse("x\t1\nx\t2\n").is_err());
        assert!(Measurements::parse("x\n").is_err());
    }

    #[test]
    fn limits_and_gain() {
        assert_eq!(BaselineEntry::higher(10.0, 1.0).limit(), 9.0);
        assert_eq!(BaselineEntry::lower(10.0, 1.0).limit(), 11.0);
        assert_eq!(Direction::LowerIsBetter.gain(10.0, 8.0), 2.0);
        assert_eq!(Direction::HigherIsBetter.gain(10.0, 8.0), -2.0);
    }
}
