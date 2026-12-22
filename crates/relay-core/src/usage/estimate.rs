use serde_json::Value;

use crate::domain::TokenUsage;

/// Character-level approximation over UTF-8 byte length.
pub fn estimate_tokens_text(s: &str) -> u64 {
    (s.len() as u64).div_ceil(4).max(1)
}

fn estimate_tokens_text_nonempty(s: &str) -> u64 {
    if s.is_empty() {
        0
    } else {
        estimate_tokens_text(s)
    }
}

fn content_text_len_estimate(content: &Value) -> u64 {
    match content {
        Value::String(text) => estimate_tokens_text(text),
        Value::Array(parts) => {
            let mut total = 0u64;
            for part in parts {
                if let Some(text) = part.get("text").and_then(Value::as_str) {
                    total += estimate_tokens_text(text);
                }
            }
            total
        }
        _ => 0,
    }
}

/// Estimate prompt tokens from a chat completions request JSON object.
pub fn estimate_input_tokens(req_json: &Value) -> u64 {
    let mut total = 0u64;
    if let Some(messages) = req_json.get("messages").and_then(Value::as_array) {
        for message in messages {
            total += 4;
            if let Some(content) = message.get("content") {
                total += content_text_len_estimate(content);
            }
        }
    }
    if let Some(tools) = req_json.get("tools") {
        if !tools.is_null() {
            let serialized = serde_json::to_string(tools).unwrap_or_default();
            total += estimate_tokens_text(&serialized);
        }
    }
    total
}

/// Estimate completion tokens from assistant content and reasoning text.
pub fn estimate_output_tokens(content: &str, reasoning: &str) -> u64 {
    estimate_tokens_text_nonempty(content) + estimate_tokens_text_nonempty(reasoning)
}

fn response_output_tokens(resp: &Value) -> u64 {
    let mut total = 0u64;
    if let Some(choices) = resp.get("choices").and_then(Value::as_array) {
        for choice in choices {
            let message = choice.get("message");
            let content = message
                .and_then(|value| value.get("content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            let reasoning = message
                .and_then(|value| value.get("reasoning_content"))
                .and_then(Value::as_str)
                .unwrap_or("");
            total += estimate_output_tokens(content, reasoning);
        }
    }
    total
}

/// Deterministic fallback estimate for a non-streaming response.
pub fn estimate_from_json(req: &Value, resp: &Value) -> TokenUsage {
    TokenUsage {
        input_tokens: estimate_input_tokens(req),
        output_tokens: response_output_tokens(resp),
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated: true,
    }
}

/// Deterministic fallback estimate for a streaming response from collected deltas.
pub fn estimate_from_sse(req: &Value, delta_text: &str, reasoning: &str) -> TokenUsage {
    TokenUsage {
        input_tokens: estimate_input_tokens(req),
        output_tokens: estimate_output_tokens(delta_text, reasoning),
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated: true,
    }
}

fn estimate_tokens_bytes_nonempty(bytes: u64) -> u64 {
    if bytes == 0 {
        0
    } else {
        bytes.div_ceil(4).max(1)
    }
}

/// Deterministic fallback estimate for a streaming response when only the
/// accumulated content/reasoning byte lengths are retained.
pub fn estimate_from_sse_bytes(
    req: &Value,
    content_bytes: u64,
    reasoning_bytes: u64,
) -> TokenUsage {
    TokenUsage {
        input_tokens: estimate_input_tokens(req),
        output_tokens: estimate_tokens_bytes_nonempty(content_bytes)
            + estimate_tokens_bytes_nonempty(reasoning_bytes),
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        reasoning_tokens: 0,
        estimated: true,
    }
}
