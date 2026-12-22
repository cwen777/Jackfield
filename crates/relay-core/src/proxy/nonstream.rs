use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;

use super::key_select;
use super::retry::{
    map_final_failure, sleep_backoff, AttemptFailure, AttemptOutcome, RetryMachine,
};
use super::{ProxyError, ProxyResponse};
use crate::adapter::{AdapterRequest, ProviderAdapter};
use crate::config::{KeyRuntime, ProviderCfg, ProxyConfig};
use crate::domain::{RequestOutcome, RetryAttempt, TokenUsage, UsageSource};
use crate::usage::estimate;
use crate::usage::upstream_usage_from_json;

/// One non-streaming attempt including reading the full response body.
pub enum AttemptResponse {
    Success {
        status: u16,
        content_type: Option<String>,
        body: Vec<u8>,
        headers_ms: i64,
    },
    Failure(AttemptFailure),
}

pub async fn attempt_nonstream(
    adapter: &dyn ProviderAdapter,
    provider: &ProviderCfg,
    proxy: Option<&ProxyConfig>,
    api_key: &str,
    body: &Value,
    upstream_model: &str,
) -> AttemptResponse {
    let started = Instant::now();
    let timeout_ms = u64::try_from(provider.timeout_ms.max(1)).unwrap_or(60_000);
    let request = AdapterRequest {
        upstream_model: upstream_model.to_string(),
        stream: false,
        body: body.clone(),
    };
    match adapter
        .chat_completions(&provider.base_url, api_key, timeout_ms, request, proxy)
        .await
    {
        Ok(response) => {
            let headers_ms = started.elapsed().as_millis() as i64;
            let status = response.status;
            let content_type = response.content_type;
            match response.response.bytes().await {
                Ok(bytes) => AttemptResponse::Success {
                    status,
                    content_type,
                    body: bytes.to_vec(),
                    headers_ms,
                },
                Err(err) => {
                    if err.is_timeout() {
                        AttemptResponse::Failure(AttemptFailure::Timeout(err.to_string()))
                    } else {
                        AttemptResponse::Failure(AttemptFailure::Connect(err.to_string()))
                    }
                }
            }
        }
        Err(err) => {
            let mut failure = AttemptFailure::from_adapter(err);
            failure.scrub_secrets(&[api_key]);
            AttemptResponse::Failure(failure)
        }
    }
}

pub struct NonStreamResult {
    pub response: Result<ProxyResponse, ProxyError>,
    pub outcome: RequestOutcome,
    pub http_status: u16,
    pub upstream_status: Option<u16>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub retry_chain: Vec<RetryAttempt>,
    pub retry_count: i64,
    pub usage: TokenUsage,
    pub usage_source: UsageSource,
    pub upstream_headers_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
}

fn final_failure_result(machine: &RetryMachine, failure: AttemptFailure) -> NonStreamResult {
    let mapped = map_final_failure(&failure);
    let upstream_status = failure.status();
    let retry_count = machine.retry_count();
    let retry_chain = machine.attempts.clone();
    NonStreamResult {
        response: Err(ProxyError::new(
            mapped.status,
            mapped.code,
            mapped.message.clone(),
        )),
        outcome: mapped.outcome,
        http_status: mapped.status,
        upstream_status,
        error_code: Some(mapped.code.to_string()),
        error_message: Some(mapped.message),
        retry_chain,
        retry_count,
        usage: TokenUsage::default(),
        usage_source: UsageSource::None,
        upstream_headers_ms: None,
        ttft_ms: None,
    }
}

fn passthrough_4xx_result(
    machine: &RetryMachine,
    status: u16,
    body: String,
    message: Option<String>,
) -> NonStreamResult {
    let retry_count = machine.retry_count();
    let retry_chain = machine.attempts.clone();
    NonStreamResult {
        response: Ok(ProxyResponse {
            status,
            content_type: "application/json".to_string(),
            body: body.into_bytes(),
        }),
        outcome: RequestOutcome::Error,
        http_status: status,
        upstream_status: Some(status),
        error_code: Some("upstream_4xx".to_string()),
        error_message: Some(
            message.unwrap_or_else(|| format!("upstream returned status {status}")),
        ),
        retry_chain,
        retry_count,
        usage: TokenUsage::default(),
        usage_source: UsageSource::None,
        upstream_headers_ms: None,
        ttft_ms: None,
    }
}

pub struct NonStreamRequest<'a> {
    pub adapter: &'a dyn ProviderAdapter,
    pub provider: &'a ProviderCfg,
    pub proxy: &'a ProxyConfig,
    pub runtime: Option<&'a Arc<KeyRuntime>>,
    pub body_json: &'a Value,
    pub upstream_model: &'a str,
    pub retry_base_delay_ms: Option<u64>,
    pub started_at: i64,
}

pub async fn execute_non_stream(req: NonStreamRequest<'_>) -> NonStreamResult {
    let NonStreamRequest {
        adapter,
        provider,
        proxy,
        runtime,
        body_json,
        upstream_model,
        retry_base_delay_ms,
        started_at,
    } = req;
    let mut machine = RetryMachine::new(&provider.id, provider.max_retries);
    let Some(runtime) = runtime else {
        return final_failure_result(&machine, AttemptFailure::Unavailable);
    };

    loop {
        let now = crate::now_ms();
        let selected = {
            let mut rng = rand::rng();
            key_select::select_key(provider, runtime, &mut rng, now)
        };
        let Some(key_id) = selected else {
            if machine.attempts.is_empty() {
                return final_failure_result(&machine, AttemptFailure::Unavailable);
            }
            break;
        };
        let Some(key_cfg) = provider.keys.iter().find(|key| key.id == key_id) else {
            let outcome = AttemptOutcome::Failure(AttemptFailure::Unavailable);
            let attempt_no = machine.attempt_number();
            machine.record(attempt_no, &key_id, "", &outcome, 0);
            if !machine.should_retry(&outcome) {
                break;
            }
            sleep_backoff(attempt_no, retry_base_delay_ms).await;
            continue;
        };
        let attempt_no = machine.attempt_number();
        let attempt_start = Instant::now();
        let Some(plaintext) = runtime.key(&key_id) else {
            let outcome = AttemptOutcome::Failure(AttemptFailure::Unavailable);
            let latency = attempt_start.elapsed().as_millis() as i64;
            machine.record(attempt_no, &key_id, &key_cfg.key_hint, &outcome, latency);
            if !machine.should_retry(&outcome) {
                break;
            }
            sleep_backoff(attempt_no, retry_base_delay_ms).await;
            continue;
        };

        let attempt = attempt_nonstream(
            adapter,
            provider,
            Some(proxy),
            plaintext.as_str(),
            body_json,
            upstream_model,
        )
        .await;
        let latency = attempt_start.elapsed().as_millis() as i64;

        match attempt {
            AttemptResponse::Success {
                status,
                content_type,
                body,
                headers_ms,
            } => {
                let outcome = AttemptOutcome::Success { status };
                machine.record(attempt_no, &key_id, &key_cfg.key_hint, &outcome, latency);
                key_select::mark_success(runtime, &key_id);
                let resp_json = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
                let (usage, usage_source) = match upstream_usage_from_json(&resp_json) {
                    Some(usage) => (usage, UsageSource::Upstream),
                    None => (
                        estimate::estimate_from_json(body_json, &resp_json),
                        UsageSource::Estimate,
                    ),
                };
                let finished_at = crate::now_ms();
                let ttft_ms = (finished_at - started_at).max(0);
                let retry_count = machine.retry_count();
                let retry_chain = machine.attempts.clone();
                return NonStreamResult {
                    response: Ok(ProxyResponse {
                        status,
                        content_type: content_type
                            .unwrap_or_else(|| "application/json".to_string()),
                        body,
                    }),
                    outcome: RequestOutcome::Success,
                    http_status: status,
                    upstream_status: Some(status),
                    error_code: None,
                    error_message: None,
                    retry_chain,
                    retry_count,
                    usage,
                    usage_source,
                    upstream_headers_ms: Some(headers_ms),
                    ttft_ms: Some(ttft_ms),
                };
            }
            AttemptResponse::Failure(failure) => {
                let outcome = AttemptOutcome::Failure(failure.clone());
                if failure.is_auth_failure() {
                    if let Some(status) = failure.status() {
                        key_select::mark_auth_failure(runtime, &key_id, status, crate::now_ms());
                    }
                }
                machine.record(attempt_no, &key_id, &key_cfg.key_hint, &outcome, latency);
                if failure.is_passthrough_4xx() {
                    if let AttemptFailure::Status {
                        status,
                        body,
                        message,
                    } = &failure
                    {
                        return passthrough_4xx_result(
                            &machine,
                            *status,
                            body.clone(),
                            message.clone(),
                        );
                    }
                }
                if !machine.should_retry(&outcome) {
                    break;
                }
                sleep_backoff(attempt_no, retry_base_delay_ms).await;
            }
        }
    }

    let last = machine
        .last_failure
        .clone()
        .unwrap_or(AttemptFailure::Unavailable);
    final_failure_result(&machine, last)
}
