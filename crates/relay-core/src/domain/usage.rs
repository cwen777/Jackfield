use serde::{Deserialize, Serialize};

/// Token accounting for one request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub estimated: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageSource {
    Upstream,
    Estimate,
    #[default]
    None,
}

impl UsageSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upstream => "upstream",
            Self::Estimate => "estimate",
            Self::None => "none",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "upstream" => Some(Self::Upstream),
            "estimate" => Some(Self::Estimate),
            "none" => Some(Self::None),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequestOutcome {
    Success,
    Error,
    ClientAbort,
    Timeout,
    CancelledShutdown,
    InProgress,
}

impl RequestOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Success => "success",
            Self::Error => "error",
            Self::ClientAbort => "client_abort",
            Self::Timeout => "timeout",
            Self::CancelledShutdown => "cancelled_shutdown",
            Self::InProgress => "in_progress",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "success" => Some(Self::Success),
            "error" => Some(Self::Error),
            "client_abort" => Some(Self::ClientAbort),
            "timeout" => Some(Self::Timeout),
            "cancelled_shutdown" => Some(Self::CancelledShutdown),
            "in_progress" => Some(Self::InProgress),
            _ => None,
        }
    }
}

/// One attempt in the retry chain. Only the key hint is recorded, never the key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryAttempt {
    pub attempt: i64,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_id: Option<String>,
    pub key_hint: String,
    pub status: Option<u16>,
    pub error_code: Option<String>,
    pub latency_ms: i64,
}

/// Final request record persisted in the requests table.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RequestRecord {
    pub id: String,
    pub seq: i64,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub provider_id: Option<String>,
    pub provider_name: Option<String>,
    pub model_id: Option<String>,
    pub public_model: Option<String>,
    pub upstream_model: Option<String>,
    pub endpoint: String,
    pub stream: bool,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub total_latency_ms: Option<i64>,
    pub upstream_headers_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub retry_count: i64,
    pub http_status: Option<u16>,
    pub upstream_status: Option<u16>,
    pub outcome: RequestOutcome,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub retry_chain: Vec<RetryAttempt>,
    pub usage: TokenUsage,
    pub usage_source: UsageSource,
}

impl RequestRecord {
    /// Build a minimal in-progress record for the given request id.
    pub fn new(id: impl Into<String>, started_at: i64) -> Self {
        Self {
            id: id.into(),
            seq: 0,
            virtual_key_id: None,
            virtual_key_name: None,
            provider_id: None,
            provider_name: None,
            model_id: None,
            public_model: None,
            upstream_model: None,
            endpoint: "/v1/chat/completions".to_string(),
            stream: false,
            started_at,
            finished_at: None,
            total_latency_ms: None,
            upstream_headers_ms: None,
            ttft_ms: None,
            retry_count: 0,
            http_status: None,
            upstream_status: None,
            outcome: RequestOutcome::InProgress,
            error_code: None,
            error_message: None,
            retry_chain: Vec::new(),
            usage: TokenUsage::default(),
            usage_source: UsageSource::None,
        }
    }
}
