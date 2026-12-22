pub mod openai_compat;

pub use openai_compat::OpenAiCompat;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::config::ProxyConfig;

const MAX_METADATA_VALUE: i64 = 100_000_000;

const CONTEXT_ALIASES: &[&[&str]] = &[
    &["context_length"],
    &["context_window"],
    &["max_context_length"],
    &["max_model_len"],
    &["top_provider", "context_length"],
    &["limit", "context"],
    &["max_input_tokens"],
];

const MAX_OUTPUT_ALIASES: &[&[&str]] = &[
    &["max_output_tokens"],
    &["max_completion_tokens"],
    &["top_provider", "max_output_tokens"],
    &["top_provider", "max_completion_tokens"],
    &["limit", "output"],
];

const INPUT_MODALITY_ALIASES: &[&[&str]] = &[
    &["architecture", "input_modalities"],
    &["input_modalities"],
    &["modalities", "input"],
];

const OUTPUT_MODALITY_ALIASES: &[&[&str]] = &[
    &["architecture", "output_modalities"],
    &["output_modalities"],
    &["modalities", "output"],
];

/// One upstream model entry from `GET /models` with extracted metadata and
/// the raw original JSON item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredModel {
    pub id: String,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Vec<String>>,
    pub output_modalities: Option<Vec<String>>,
    pub raw: Value,
}

fn parse_positive_int(value: &Value) -> Option<i64> {
    let parsed = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    (1..=MAX_METADATA_VALUE).contains(&parsed).then_some(parsed)
}

fn nested_value<'a>(item: &'a Value, path: &[&str]) -> Option<&'a Value> {
    let mut current = item;
    for key in path {
        current = current.get(*key)?;
    }
    Some(current)
}

fn first_alias(item: &Value, aliases: &[&[&str]]) -> Option<i64> {
    aliases
        .iter()
        .find_map(|path| nested_value(item, path).and_then(parse_positive_int))
}

fn parse_modalities(value: &Value) -> Option<Vec<String>> {
    let items = value.as_array()?;
    let mut out: Vec<String> = Vec::new();
    for item in items {
        let Some(text) = item.as_str() else {
            continue;
        };
        let normalized = text.trim().to_ascii_lowercase();
        if normalized.is_empty() || out.contains(&normalized) {
            continue;
        }
        out.push(normalized);
    }
    (!out.is_empty()).then_some(out)
}

fn first_modalities(item: &Value, aliases: &[&[&str]]) -> Option<Vec<String>> {
    aliases
        .iter()
        .find_map(|path| nested_value(item, path).and_then(parse_modalities))
}

impl DiscoveredModel {
    /// Parse one upstream model item. Fields are read in alias priority order;
    /// invalid or out-of-range values are ignored.
    pub fn from_item(item: &Value) -> Option<Self> {
        let id = item.get("id").and_then(Value::as_str)?.to_string();
        Some(Self {
            id,
            context_window: first_alias(item, CONTEXT_ALIASES),
            max_output_tokens: first_alias(item, MAX_OUTPUT_ALIASES),
            input_modalities: first_modalities(item, INPUT_MODALITY_ALIASES),
            output_modalities: first_modalities(item, OUTPUT_MODALITY_ALIASES),
            raw: item.clone(),
        })
    }
}

/// Upstream chat completion request after the model has been resolved.
#[derive(Debug, Clone)]
pub struct AdapterRequest {
    pub upstream_model: String,
    pub stream: bool,
    pub body: Value,
}

/// Successful upstream response (status 2xx) with the reqwest response body.
pub struct AdapterResponse {
    pub status: u16,
    pub content_type: Option<String>,
    pub response: reqwest::Response,
}

impl std::fmt::Debug for AdapterResponse {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AdapterResponse")
            .field("status", &self.status)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestResult {
    pub ok: bool,
    pub status: Option<u16>,
    pub latency_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AdapterError {
    #[error("upstream connect error: {0}")]
    Connect(String),
    #[error("upstream timeout: {0}")]
    Timeout(String),
    #[error("upstream returned status {status}: {body_snippet}")]
    Status {
        status: u16,
        body_snippet: String,
        body: String,
    },
    #[error("upstream decode error: {0}")]
    Decode(String),
    #[error("invalid adapter request: {0}")]
    InvalidRequest(String),
}

impl AdapterError {
    /// True when the request may be retried before any byte reached the client.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Connect(_) | Self::Timeout(_) => true,
            Self::Status { status, .. } => {
                *status == 401 || *status == 403 || *status == 429 || *status >= 500
            }
            Self::Decode(_) | Self::InvalidRequest(_) => false,
        }
    }

    pub fn is_auth_error(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == 401 || *status == 403)
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn code(&self) -> &'static str {
        match self {
            Self::Connect(_) => "upstream_connect_error",
            Self::Timeout(_) => "upstream_timeout",
            Self::Status { status, .. } => match status {
                401 | 403 => "upstream_auth_failed",
                429 => "upstream_rate_limited",
                400 | 404 | 422 => "upstream_4xx",
                _ => "upstream_error",
            },
            Self::Decode(_) => "upstream_decode_error",
            Self::InvalidRequest(_) => "invalid_request",
        }
    }
}

#[async_trait]
pub trait ProviderAdapter: Send + Sync {
    fn name(&self) -> &'static str;

    async fn chat_completions(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        request: AdapterRequest,
        proxy: Option<&ProxyConfig>,
    ) -> Result<AdapterResponse, AdapterError>;

    async fn list_models(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Vec<DiscoveredModel>, AdapterError>;

    async fn test_connection(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        proxy: Option<&ProxyConfig>,
    ) -> Result<TestResult, AdapterError>;
}
