//! Tabela de modelos Claude: preço padrão por milhão de tokens, status e capacidades que mudam o
//! formato da requisição. Preço da Message Batches API = 50% do padrão.
//!
//! Fonte: tabela de modelos/preços da Anthropic (cache de 2026-11-03). Conferir em
//! <https://platform.claude.com/docs/en/about-claude/pricing> antes de lotes grandes; `--price-input`
//! / `--price-output` sobrescrevem estes valores.

use anyhow::{bail, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Active,
    Deprecated,
}

/// Família do tokenizer (muda a razão caracteres/token da estimativa heurística).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tokenizer {
    /// Tokenizer até Haiku 4.5 / Sonnet 4.6 / Opus 4.6.
    Legacy,
    /// Tokenizer novo (Opus 4.7+, Sonnet 5+, Haiku 5.5, Fable): ~1,0–1,35× mais tokens para o mesmo texto.
    New,
}

#[derive(Clone, Debug)]
pub struct ModelInfo {
    pub id: &'static str,
    pub aliases: &'static [&'static str],
    /// USD por 1M tokens de entrada (preço padrão, não-batch).
    pub input_per_mtok: f64,
    /// USD por 1M tokens de saída (preço padrão, não-batch).
    pub output_per_mtok: f64,
    pub status: Status,
    /// Aceita `output_config.effort`.
    pub effort: bool,
    /// Pensamento adaptativo ligado por padrão (tokens de pensamento são cobrados como saída).
    pub thinking_default_on: bool,
    /// Aceita `output_config.format` (structured outputs / JSON schema).
    pub structured_outputs: bool,
    pub max_output_tokens: u32,
    pub tokenizer: Tokenizer,
    /// Faixa de prompt longo: (limiar de tokens de entrada por requisição, USD/MTok entrada, USD/MTok
    /// saída) — preço padrão, aplicado à requisição inteira quando a entrada passa do limiar.
    pub long_context: Option<(u64, f64, f64)>,
    pub note: &'static str,
}

#[allow(clippy::too_many_arguments)]
const fn m(
    id: &'static str,
    aliases: &'static [&'static str],
    input: f64,
    output: f64,
    status: Status,
    effort: bool,
    thinking_default_on: bool,
    max_output_tokens: u32,
    tokenizer: Tokenizer,
    note: &'static str,
) -> ModelInfo {
    ModelInfo {
        id,
        aliases,
        input_per_mtok: input,
        output_per_mtok: output,
        status,
        effort,
        thinking_default_on,
        structured_outputs: true,
        max_output_tokens,
        tokenizer,
        long_context: None,
        note,
    }
}

/// [`m`] com faixa de prompt longo (ver [`ModelInfo::long_context`]).
const fn with_long(mut mi: ModelInfo, threshold: u64, input: f64, output: f64) -> ModelInfo {
    mi.long_context = Some((threshold, input, output));
    mi
}

use Status::*;
use Tokenizer::*;

pub const MODELS: &[ModelInfo] = &[
    with_long(
        m("claude-haiku-5-5", &[], 0.10, 0.50, Active, true, true, 128_000, New,
          "preço para prompts ≤100K tokens ($0.50/$2.50 acima); effort padrão `medium`"),
        100_000, 0.50, 2.50,
    ),
    m("claude-haiku-4-5", &["claude-haiku-4-5-20251001"], 1.00, 5.00, Active, false, false, 64_000, Legacy,
      "sem `effort`; pensamento só com budget_tokens (não usado aqui)"),
    m("claude-sonnet-5-5", &[], 2.00, 10.00, Active, true, true, 128_000, New, "effort padrão `high`"),
    m("claude-sonnet-5", &[], 2.00, 10.00, Active, true, true, 128_000, New, ""),
    m("claude-sonnet-4-6", &[], 3.00, 15.00, Active, true, false, 128_000, Legacy, ""),
    m("claude-opus-5-5", &[], 4.00, 20.00, Active, true, true, 128_000, New, "effort padrão `medium`"),
    m("claude-opus-5", &[], 5.00, 25.00, Active, true, true, 128_000, New, ""),
    m("claude-opus-4-8", &[], 5.00, 25.00, Active, true, false, 128_000, New, ""),
    m("claude-opus-4-7", &[], 5.00, 25.00, Active, true, false, 128_000, New, ""),
    m("claude-opus-4-6", &[], 5.00, 25.00, Active, true, false, 128_000, Legacy, ""),
    m("claude-opus-4-5", &["claude-opus-4-5-20251101"], 5.00, 25.00, Deprecated, true, false, 64_000, Legacy,
      "depreciado: aposenta em 2027-01-22"),
    m("claude-fable-5-2", &[], 8.00, 40.00, Active, true, true, 128_000, New, "pensamento sempre ligado"),
    m("claude-fable-5-1", &[], 10.00, 50.00, Active, true, true, 128_000, New, "pensamento sempre ligado"),
    m("claude-fable-5", &[], 10.00, 50.00, Active, true, true, 128_000, New, "pensamento sempre ligado"),
];

/// Modelos aposentados (a API devolve erro): (id, data, sugestão).
pub const RETIRED: &[(&str, &str, &str)] = &[
    ("claude-sonnet-4-5-20250929", "2026-11-30", "claude-sonnet-5-5"),
    ("claude-sonnet-4-5", "2026-11-30", "claude-sonnet-5-5"),
    ("claude-opus-4-1-20250805", "2026-08-05", "claude-opus-5-5"),
    ("claude-sonnet-4-20250514", "2026-06-15", "claude-sonnet-5-5"),
    ("claude-opus-4-20250514", "2026-06-15", "claude-opus-5-5"),
];

pub const BATCH_DISCOUNT: f64 = 0.5;

/// Resolve um id de modelo. Modelos aposentados são erro; desconhecidos exigem preço explícito.
pub fn lookup(id: &str, price_override: Option<(f64, f64)>) -> Result<ModelInfo> {
    if let Some((_, date, sug)) = RETIRED.iter().find(|(r, _, _)| *r == id) {
        bail!("modelo `{id}` foi aposentado em {date} (a API rejeita); use p.ex. `{sug}`");
    }
    let found = MODELS.iter().find(|mi| mi.id == id || mi.aliases.contains(&id)).cloned();
    match (found, price_override) {
        (Some(mut mi), Some((i, o))) => {
            mi.input_per_mtok = i;
            mi.output_per_mtok = o;
            Ok(mi)
        }
        (Some(mi), None) => Ok(mi),
        (None, Some((i, o))) => Ok(ModelInfo {
            id: "custom",
            aliases: &[],
            input_per_mtok: i,
            output_per_mtok: o,
            status: Active,
            effort: false,
            thinking_default_on: false,
            structured_outputs: true,
            max_output_tokens: 64_000,
            tokenizer: New,
            long_context: None,
            note: "modelo fora da tabela: preço informado por --price-input/--price-output",
        }),
        (None, None) => bail!(
            "modelo `{id}` fora da tabela de preços; informe --price-input e --price-output (USD/MTok, preço padrão) \
             ou use um de: {}",
            MODELS.iter().map(|mi| mi.id).collect::<Vec<_>>().join(", ")
        ),
    }
}

/// Custo em USD de (tokens de entrada, tokens de saída) para um modelo, com ou sem desconto de batch.
pub fn cost_usd(mi: &ModelInfo, input_tokens: u64, output_tokens: u64, batch: bool) -> f64 {
    let f = if batch { BATCH_DISCOUNT } else { 1.0 };
    (input_tokens as f64 * mi.input_per_mtok + output_tokens as f64 * mi.output_per_mtok) / 1e6 * f
}

/// Custo em USD de UMA requisição: como [`cost_usd`], mas aplica a faixa de prompt longo
/// ([`ModelInfo::long_context`]) quando a entrada da requisição passa do limiar. Use-o por resultado
/// (somando), nunca sobre totais agregados.
pub fn request_cost_usd(mi: &ModelInfo, input_tokens: u64, output_tokens: u64, batch: bool) -> f64 {
    match mi.long_context {
        Some((th, i, o)) if input_tokens > th => {
            let f = if batch { BATCH_DISCOUNT } else { 1.0 };
            (input_tokens as f64 * i + output_tokens as f64 * o) / 1e6 * f
        }
        _ => cost_usd(mi, input_tokens, output_tokens, batch),
    }
}

/// Estimativa heurística de tokens para texto (código C++ levantado + prosa curta). Conservadora:
/// ~3,0 caracteres/token no tokenizer antigo e ×1,35 no novo. Para contagem exata use
/// `prepare --count-tokens` (endpoint gratuito `/v1/messages/count_tokens`).
pub fn estimate_tokens(text_chars: usize, tok: Tokenizer) -> u64 {
    let base = (text_chars as f64 / 3.0).ceil();
    let f = match tok {
        Legacy => 1.0,
        New => 1.35,
    };
    (base * f).ceil() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_alias_and_retired() {
        let h = lookup("claude-haiku-4-5-20251001", None).unwrap();
        assert_eq!(h.id, "claude-haiku-4-5");
        assert!(!h.effort);
        let err = lookup("claude-sonnet-4-5-20250929", None).unwrap_err().to_string();
        assert!(err.contains("aposentado"), "{err}");
        assert!(lookup("claude-unknown-9", None).is_err());
        let c = lookup("claude-unknown-9", Some((1.0, 2.0))).unwrap();
        assert_eq!(c.output_per_mtok, 2.0);
    }

    #[test]
    fn batch_is_half_price() {
        let h = lookup("claude-haiku-4-5", None).unwrap();
        // 1M in + 1M out: padrão $6, batch $3
        assert!((cost_usd(&h, 1_000_000, 1_000_000, false) - 6.0).abs() < 1e-9);
        assert!((cost_usd(&h, 1_000_000, 1_000_000, true) - 3.0).abs() < 1e-9);
    }

    #[test]
    fn modelos_5_5_e_precos_batch() {
        let h = lookup("claude-haiku-5-5", None).unwrap();
        assert!(h.effort && h.thinking_default_on && h.structured_outputs);
        // Batch = 50%: 1M in + 1M out → $0,05 + $0,25.
        assert!((cost_usd(&h, 1_000_000, 1_000_000, true) - 0.30).abs() < 1e-9);
        // Faixa >100K por requisição: $0,50/$2,50 padrão → $0,25/$1,25 no lote.
        assert!((request_cost_usd(&h, 100_000, 1_000, true) - cost_usd(&h, 100_000, 1_000, true)).abs() < 1e-12);
        assert!((request_cost_usd(&h, 200_000, 2_000, true) - (0.2 * 0.25 + 0.002 * 1.25)).abs() < 1e-9);
        let s = lookup("claude-sonnet-5-5", None).unwrap();
        assert!((cost_usd(&s, 1_000_000, 1_000_000, true) - 6.0).abs() < 1e-9);
        assert!((request_cost_usd(&s, 500_000, 0, true) - 0.5).abs() < 1e-9, "sonnet 5.5 sem faixa longa");
        let o = lookup("claude-opus-5-5", None).unwrap();
        assert!((cost_usd(&o, 1_000_000, 1_000_000, true) - 12.0).abs() < 1e-9);
        assert_eq!(o.tokenizer, New);
    }

    #[test]
    fn token_estimate_monotonic() {
        assert_eq!(estimate_tokens(300, Legacy), 100);
        assert_eq!(estimate_tokens(300, New), 135);
    }
}
