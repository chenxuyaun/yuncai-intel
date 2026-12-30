use crate::catalog::ModelSpec;

/// Calculates USD cost honestly from model-level pricing.
/// Returns `(cost_usd, pricing_unknown)`. When pricing is not configured,
/// returns `(0.0, true)` rather than fabricating fake prices.
pub fn compute_token_cost(
    spec: Option<&ModelSpec>,
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
) -> (f64, bool) {
    let Some(m) = spec else {
        return (0.0, true);
    };
    let (Some(inp), Some(out)) = (m.input_usd_per_1m, m.output_usd_per_1m) else {
        return (0.0, true);
    };
    let cached_rate = m.cached_input_usd_per_1m.unwrap_or(inp);
    let uncached = input_tokens.saturating_sub(cached_input_tokens);
    let cost = (uncached as f64 * inp
        + cached_input_tokens as f64 * cached_rate
        + output_tokens as f64 * out)
        / 1_000_000.0;
    (cost, false)
}
