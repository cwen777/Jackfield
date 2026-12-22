use std::time::Duration;

use rand::Rng;
use serde_json::Value;

use crate::adapter::AdapterError;
use crate::domain::{RequestOutcome, RetryAttempt};
use crate::secrets::redact;

/// A failed upstream attempt before any bytes were sent downstream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptFailure {
    Status {
        status: u16,
        body: String,
        message: Option<String>,
    },
    Timeout(String),
    Connect(String),
    Unavailable,
    Upstream {
        code: &'static str,
        message: String,
    },
}

impl AttemptFailure {
    pub fn from_adapter(err: AdapterError) -> Self {
        match err {
            AdapterError::Status {
                status,
                body,
                body_snippet,
            } => {
                let message = extract_error_message(&body).or({
                    if body_snippet.is_empty() {
                        None
                    } else {
                        Some(body_snippet)
                    }
                });
                Self::Status {
                    status,
                    body,
                    message,
                }
            }
            AdapterError::Timeout(message) => Self::Timeout(message),
            AdapterError::Connect(message) => Self::Connect(message),
            AdapterError::Decode(message) => Self::Upstream {
                code: "upstream_error",
                message,
            },
            AdapterError::InvalidRequest(message) => Self::Upstream {
                code: "invalid_request",
                message,
            },
        }
    }

    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Status { status, .. } => Some(*status),
            _ => None,
        }
    }

    pub fn error_code(&self) -> &'static str {
        match self {
            Self::Status { status, .. } => match status {
                401 | 403 => "upstream_auth_failed",
                429 => "upstream_rate_limited",
                400..=499 => "upstream_4xx",
                _ => "upstream_error",
            },
            Self::Timeout(_) => "upstream_timeout",
            Self::Connect(_) => "upstream_connect_error",
            Self::Unavailable => "key_unavailable",
            Self::Upstream { code, .. } => code,
        }
    }

    pub fn retryable(&self) -> bool {
        match self {
            Self::Status { status, .. } => {
                *status == 401 || *status == 403 || *status == 429 || *status >= 500
            }
            Self::Timeout(_) | Self::Connect(_) | Self::Unavailable => true,
            Self::Upstream { .. } => false,
        }
    }

    pub fn is_auth_failure(&self) -> bool {
        matches!(self, Self::Status { status, .. } if *status == 401 || *status == 403)
    }

    /// Non-retryable upstream 4xx statuses are passed through to the client.
    /// Scrub any known plaintext secrets from failure messages (never body).
    pub fn scrub_secrets(&mut self, secrets: &[&str]) {
        let scrub = |text: &mut String| {
            *text = redact::scrub(text, secrets);
        };
        match self {
            Self::Status { message, .. } => {
                if let Some(message) = message {
                    scrub(message);
                }
            }
            Self::Timeout(message) | Self::Connect(message) => scrub(message),
            Self::Upstream { message, .. } => scrub(message),
            Self::Unavailable => {}
        }
    }

    pub fn is_passthrough_4xx(&self) -> bool {
        match self {
            Self::Status { status, .. } => {
                (400..=499).contains(status) && *status != 401 && *status != 403 && *status != 429
            }
            _ => false,
        }
    }
}

pub fn extract_error_message(body: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(body).ok()?;
    parsed
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| parsed.get("message").and_then(Value::as_str))
        .map(str::to_string)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttemptOutcome {
    Success { status: u16 },
    Failure(AttemptFailure),
}

/// Retry/failover state machine for pre-response attempts.
#[derive(Debug, Clone)]
pub struct RetryMachine {
    provider_id: String,
    max_attempts: i64,
    pub attempts: Vec<RetryAttempt>,
    pub last_failure: Option<AttemptFailure>,
}

impl RetryMachine {
    pub fn new(provider_id: &str, max_retries: i64) -> Self {
        Self {
            provider_id: provider_id.to_string(),
            max_attempts: max_retries.max(0) + 1,
            attempts: Vec::new(),
            last_failure: None,
        }
    }

    pub fn attempt_number(&self) -> i64 {
        self.attempts.len() as i64 + 1
    }

    pub fn record(
        &mut self,
        attempt: i64,
        key_id: &str,
        key_hint: &str,
        outcome: &AttemptOutcome,
        latency_ms: i64,
    ) {
        let (status, error_code) = match outcome {
            AttemptOutcome::Success { status } => (Some(*status), None),
            AttemptOutcome::Failure(failure) => {
                self.last_failure = Some(failure.clone());
                (failure.status(), Some(failure.error_code().to_string()))
            }
        };
        self.attempts.push(RetryAttempt {
            attempt,
            provider_id: self.provider_id.clone(),
            key_id: Some(key_id.to_string()),
            key_hint: key_hint.to_string(),
            status,
            error_code,
            latency_ms,
        });
    }

    pub fn should_retry(&self, outcome: &AttemptOutcome) -> bool {
        if (self.attempts.len() as i64) >= self.max_attempts {
            return false;
        }
        match outcome {
            AttemptOutcome::Failure(failure) => failure.retryable(),
            AttemptOutcome::Success { .. } => false,
        }
    }

    pub fn retry_count(&self) -> i64 {
        if self.attempts.is_empty() {
            0
        } else {
            self.attempts.len() as i64 - 1
        }
    }
}

/// Exponential backoff base (without jitter) for the given 1-based attempt.
pub fn base_delay_ms(attempt_number: i64, base_override: Option<u64>) -> u64 {
    let base = base_override.unwrap_or(100);
    if base == 0 {
        return 0;
    }
    let exponent = (attempt_number - 1).clamp(0, 16) as u32;
    base.saturating_mul(1u64 << exponent)
}

pub async fn sleep_backoff(attempt_number: i64, base_override: Option<u64>) {
    let base = base_delay_ms(attempt_number, base_override);
    if base == 0 {
        return;
    }
    let jitter = {
        let mut rng = rand::rng();
        rng.random_range(0..=50u64)
    };
    tokio::time::sleep(Duration::from_millis(base + jitter)).await;
}

#[derive(Debug, Clone)]
pub struct MappedFailure {
    pub status: u16,
    pub code: &'static str,
    pub message: String,
    pub outcome: RequestOutcome,
}

/// Map a retry-exhausted terminal failure to the downstream error envelope.
pub fn map_final_failure(failure: &AttemptFailure) -> MappedFailure {
    match failure {
        AttemptFailure::Status { status, .. } if *status == 401 || *status == 403 => {
            MappedFailure {
                status: 502,
                code: "upstream_auth_failed",
                message: format!("upstream authentication failed (status {status})"),
                outcome: RequestOutcome::Error,
            }
        }
        AttemptFailure::Status { status, .. } if *status == 429 => MappedFailure {
            status: 429,
            code: "upstream_rate_limited",
            message: "upstream rate limited the request".to_string(),
            outcome: RequestOutcome::Error,
        },
        AttemptFailure::Status { status, .. } if *status >= 500 => MappedFailure {
            status: 502,
            code: "upstream_error",
            message: format!("upstream returned status {status}"),
            outcome: RequestOutcome::Error,
        },
        AttemptFailure::Timeout(message) => MappedFailure {
            status: 504,
            code: "upstream_timeout",
            message: format!("upstream timed out: {message}"),
            outcome: RequestOutcome::Timeout,
        },
        AttemptFailure::Connect(message) => MappedFailure {
            status: 502,
            code: "upstream_connect_error",
            message: format!("upstream connection failed: {message}"),
            outcome: RequestOutcome::Error,
        },
        AttemptFailure::Unavailable => MappedFailure {
            status: 503,
            code: "no_available_key",
            message: "no usable upstream key is available".to_string(),
            outcome: RequestOutcome::Error,
        },
        AttemptFailure::Status { status, .. } => MappedFailure {
            status: 502,
            code: "upstream_error",
            message: format!("upstream returned status {status}"),
            outcome: RequestOutcome::Error,
        },
        AttemptFailure::Upstream { message, .. } => MappedFailure {
            status: 502,
            code: "upstream_error",
            message: message.clone(),
            outcome: RequestOutcome::Error,
        },
    }
}
