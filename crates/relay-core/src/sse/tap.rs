//! Side-channel parser that extracts usage, stream errors and delta text
//! lengths from SSE events without modifying forwarded bytes.

use serde_json::Value;

use super::framer::{RawEvent, SseFramer};
use crate::domain::TokenUsage;
use crate::usage::map_upstream_usage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TapError {
    pub code: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TapOutcome {
    pub usage: Option<TokenUsage>,
    pub error: Option<TapError>,
    pub saw_done: bool,
    pub content_bytes: u64,
    pub reasoning_bytes: u64,
}

#[derive(Debug, Default)]
pub struct StreamTap {
    framer: SseFramer,
    usage: Option<TokenUsage>,
    error: Option<TapError>,
    saw_done: bool,
    content_bytes: u64,
    reasoning_bytes: u64,
}

impl StreamTap {
    pub fn new() -> Self {
        Self::default()
    }

    /// Feed raw upstream bytes; framing splits them into events internally.
    pub fn push(&mut self, bytes: &[u8]) {
        let events = self.framer.push(bytes);
        for event in events {
            self.consume(event);
        }
    }

    /// Flush any trailing event buffered without a blank-line terminator.
    pub fn finish(&mut self) {
        if let Some(event) = self.framer.finish() {
            self.consume(event);
        }
    }

    pub fn outcome(&self) -> TapOutcome {
        TapOutcome {
            usage: self.usage,
            error: self.error.clone(),
            saw_done: self.saw_done,
            content_bytes: self.content_bytes,
            reasoning_bytes: self.reasoning_bytes,
        }
    }

    fn consume(&mut self, event: RawEvent) {
        if event.is_done() {
            self.saw_done = true;
            return;
        }
        let Ok(value) = serde_json::from_str::<Value>(&event.data) else {
            return;
        };
        if let Some(usage) = value.get("usage").filter(|usage| usage.is_object()) {
            self.usage = Some(map_upstream_usage(usage));
        }
        if let Some(error) = value.get("error").filter(|error| !error.is_null()) {
            if self.error.is_none() {
                let message = error
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| error.as_str())
                    .unwrap_or("upstream stream error")
                    .to_string();
                let code = error
                    .get("code")
                    .and_then(Value::as_str)
                    .or_else(|| error.get("type").and_then(Value::as_str))
                    .map(str::to_string);
                self.error = Some(TapError { code, message });
            }
        }
        if let Some(choices) = value.get("choices").and_then(Value::as_array) {
            for choice in choices {
                let Some(delta) = choice.get("delta") else {
                    continue;
                };
                if let Some(content) = delta.get("content").and_then(Value::as_str) {
                    self.content_bytes += content.len() as u64;
                }
                let reasoning = delta
                    .get("reasoning_content")
                    .and_then(Value::as_str)
                    .or_else(|| delta.get("reasoning").and_then(Value::as_str));
                if let Some(reasoning) = reasoning {
                    self.reasoning_bytes += reasoning.len() as u64;
                }
            }
        }
    }
}
