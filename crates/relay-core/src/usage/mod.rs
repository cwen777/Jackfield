pub mod estimate;
pub mod retention;
pub mod writer;

use serde_json::Value;

use crate::domain::TokenUsage;

fn json_u64(value: Option<&Value>) -> u64 {
    match value {
        Some(Value::Number(number)) => number
            .as_u64()
            .or_else(|| number.as_i64().map(|v| v.max(0) as u64))
            .or_else(|| {
                number
                    .as_f64()
                    .filter(|v| v.is_finite() && *v > 0.0)
                    .map(|v| v as u64)
            })
            .unwrap_or(0),
        Some(Value::String(text)) => text.parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

/// Map an OpenAI-compatible upstream `usage` object into TokenUsage.
pub fn map_upstream_usage(usage: &Value) -> TokenUsage {
    let input_tokens = json_u64(usage.get("prompt_tokens"));
    let output_tokens = json_u64(usage.get("completion_tokens"));
    let cache_read_tokens = json_u64(
        usage
            .get("prompt_tokens_details")
            .and_then(|details| details.get("cached_tokens")),
    );
    let reasoning_tokens = json_u64(
        usage
            .get("completion_tokens_details")
            .and_then(|details| details.get("reasoning_tokens")),
    );
    let cache_write_tokens = json_u64(usage.get("cache_write_tokens"))
        .max(json_u64(usage.get("cache_creation_input_tokens")))
        .max(json_u64(
            usage
                .get("prompt_tokens_details")
                .and_then(|details| details.get("cache_creation_tokens")),
        ));
    TokenUsage {
        input_tokens,
        output_tokens,
        cache_read_tokens,
        cache_write_tokens,
        reasoning_tokens,
        estimated: false,
    }
}

/// Extract a top-level usage object from a response JSON value, if present.
pub fn upstream_usage_from_json(resp: &Value) -> Option<TokenUsage> {
    resp.get("usage")
        .filter(|usage| usage.is_object())
        .map(map_upstream_usage)
}
