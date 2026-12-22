//! Streaming SSE proxy: pre-commit retry state machine, byte-faithful
//! passthrough, usage tap and exactly-once settlement (including on drop).

use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::stream::{self, Stream};
use futures_util::StreamExt;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use super::concurrency::VKeyConcurrencyGuard;
use super::key_select;
use super::limiter::Permit;
use super::retry::{
    map_final_failure, sleep_backoff, AttemptFailure, AttemptOutcome, MappedFailure, RetryMachine,
};
use super::{scrub_message, ProxyError, ProxyReply, ProxyResponse, ProxyStream, StreamTracker};
use crate::adapter::{AdapterRequest, ProviderAdapter};
use crate::config::{KeyRuntime, ProviderCfg, ProxyConfig};
use crate::domain::{RequestOutcome, RequestRecord, UsageSource};
use crate::sse::StreamTap;
use crate::usage::estimate;
use crate::usage::writer::UsageWriterHandle;

pub struct StreamRequest {
    pub adapter: Arc<dyn ProviderAdapter>,
    pub provider: ProviderCfg,
    pub proxy: ProxyConfig,
    pub runtime: Option<Arc<KeyRuntime>>,
    pub body_json: Value,
    pub upstream_model: String,
    pub record: RequestRecord,
    pub started_at: i64,
    pub retry_base_delay_ms: Option<u64>,
    pub usage: UsageWriterHandle,
    pub cancel: CancellationToken,
    pub permit: Permit,
    pub tracker: Arc<StreamTracker>,
    pub concurrency: Option<VKeyConcurrencyGuard>,
}

struct StreamSession {
    record: Option<RequestRecord>,
    tap: StreamTap,
    usage: UsageWriterHandle,
    request_json: Value,
    started_at: i64,
    status: u16,
    cancel: CancellationToken,
    permit: Option<Permit>,
    idle_timeout_ms: u64,
    tracker: Arc<StreamTracker>,
    concurrency: Option<VKeyConcurrencyGuard>,
}

impl StreamSession {
    fn is_settled(&self) -> bool {
        self.record.is_none()
    }

    fn on_chunk(&mut self, chunk: &[u8]) {
        if let Some(record) = self.record.as_mut() {
            if record.ttft_ms.is_none() {
                let now = crate::now_ms();
                record.ttft_ms = Some((now - self.started_at).max(0));
            }
        }
        self.tap.push(chunk);
    }

    fn finish_eof(&mut self) {
        let now = crate::now_ms();
        self.tap.finish();
        if self.tap.outcome().error.is_some() {
            self.commit(
                RequestOutcome::Error,
                Some("stream_mid_error"),
                self.tap.outcome().error.map(|error| error.message),
                now,
            );
        } else {
            self.commit(RequestOutcome::Success, None, None, now);
        }
    }

    fn finish_interrupted(&mut self, message: String) {
        let now = crate::now_ms();
        self.tap.finish();
        self.commit(
            RequestOutcome::Error,
            Some("stream_interrupted"),
            Some(message),
            now,
        );
    }

    fn finish_timeout(&mut self) {
        let now = crate::now_ms();
        self.tap.finish();
        self.commit(
            RequestOutcome::Timeout,
            Some("upstream_timeout"),
            Some("upstream stream idle timeout".to_string()),
            now,
        );
    }

    fn finish_shutdown(&mut self) {
        let now = crate::now_ms();
        self.tap.finish();
        self.commit(
            RequestOutcome::CancelledShutdown,
            Some("cancelled_shutdown"),
            Some("request cancelled by server shutdown".to_string()),
            now,
        );
    }

    fn commit(
        &mut self,
        outcome: RequestOutcome,
        error_code: Option<&str>,
        error_message: Option<String>,
        now: i64,
    ) {
        let Some(mut record) = self.record.take() else {
            return;
        };
        let tap_outcome = self.tap.outcome();
        let (usage, usage_source) = match tap_outcome.usage {
            Some(usage) => (usage, UsageSource::Upstream),
            None => (
                estimate::estimate_from_sse_bytes(
                    &self.request_json,
                    tap_outcome.content_bytes,
                    tap_outcome.reasoning_bytes,
                ),
                UsageSource::Estimate,
            ),
        };
        record.usage = usage;
        record.usage_source = usage_source;
        record.finished_at = Some(now);
        record.total_latency_ms = Some((now - self.started_at).max(0));
        record.http_status = Some(self.status);
        record.upstream_status = Some(self.status);
        record.outcome = outcome;
        record.error_code = error_code.map(str::to_string);
        record.error_message = error_message.as_deref().map(scrub_message);
        self.usage.submit(record);
        let _ = self.permit.take();
        let _ = self.concurrency.take();
        self.tracker.end();
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        if self.record.is_none() {
            return;
        }
        self.tap.finish();
        if self.cancel.is_cancelled() {
            self.finish_shutdown();
            return;
        }
        let now = crate::now_ms();
        let tap_outcome = self.tap.outcome();
        if let Some(error) = tap_outcome.error {
            self.commit(
                RequestOutcome::Error,
                Some("stream_mid_error"),
                Some(error.message),
                now,
            );
        } else if tap_outcome.saw_done {
            self.commit(RequestOutcome::Success, None, None, now);
        } else {
            self.commit(
                RequestOutcome::ClientAbort,
                Some("client_disconnected"),
                Some("client disconnected before stream completed".to_string()),
                now,
            );
        }
    }
}

fn settle_failure(
    usage: &UsageWriterHandle,
    mut record: RequestRecord,
    machine: &RetryMachine,
    mapped: &MappedFailure,
    upstream_status: Option<u16>,
    started_at: i64,
) -> ProxyError {
    let now = crate::now_ms();
    record.finished_at = Some(now);
    record.total_latency_ms = Some((now - started_at).max(0));
    record.retry_count = machine.retry_count();
    record.retry_chain = machine.attempts.clone();
    record.http_status = Some(mapped.status);
    record.upstream_status = upstream_status;
    record.outcome = mapped.outcome;
    record.error_code = Some(mapped.code.to_string());
    record.error_message = Some(scrub_message(&mapped.message));
    record.usage_source = UsageSource::None;
    usage.submit(record);
    ProxyError::new(mapped.status, mapped.code, mapped.message.clone())
}

fn settle_passthrough_4xx(
    usage: &UsageWriterHandle,
    mut record: RequestRecord,
    machine: &RetryMachine,
    status: u16,
    body: String,
    message: Option<String>,
    started_at: i64,
) -> ProxyResponse {
    let now = crate::now_ms();
    record.finished_at = Some(now);
    record.total_latency_ms = Some((now - started_at).max(0));
    record.retry_count = machine.retry_count();
    record.retry_chain = machine.attempts.clone();
    record.http_status = Some(status);
    record.upstream_status = Some(status);
    record.outcome = RequestOutcome::Error;
    record.error_code = Some("upstream_4xx".to_string());
    record.error_message =
        Some(scrub_message(&message.unwrap_or_else(|| {
            format!("upstream returned status {status}")
        })));
    record.usage_source = UsageSource::None;
    usage.submit(record);
    ProxyResponse {
        status,
        content_type: "application/json".to_string(),
        body: body.into_bytes(),
    }
}

fn session_stream(
    upstream: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send + 'static,
    session: StreamSession,
) -> Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>> {
    let upstream = Box::pin(upstream);
    let stream = stream::unfold(
        (upstream, session),
        |(mut upstream, mut session)| async move {
            if session.is_settled() {
                return None;
            }
            let cancel = session.cancel.clone();
            let idle = Duration::from_millis(session.idle_timeout_ms.max(1));
            let next = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    session.finish_shutdown();
                    return None;
                }
                res = tokio::time::timeout(idle, upstream.next()) => res,
            };
            match next {
                Err(_elapsed) => {
                    session.finish_timeout();
                    None
                }
                Ok(None) => {
                    session.finish_eof();
                    None
                }
                Ok(Some(Err(err))) => {
                    session.finish_interrupted(err.to_string());
                    None
                }
                Ok(Some(Ok(bytes))) => {
                    session.on_chunk(&bytes);
                    if session.tap.outcome().saw_done && !session.is_settled() {
                        session.finish_eof();
                    }
                    Some((Ok::<Bytes, std::io::Error>(bytes), (upstream, session)))
                }
            }
        },
    );
    Box::pin(stream)
}

pub async fn execute_stream(req: StreamRequest) -> Result<ProxyReply, ProxyError> {
    let StreamRequest {
        adapter,
        provider,
        proxy,
        runtime,
        body_json,
        upstream_model,
        mut record,
        started_at,
        retry_base_delay_ms,
        usage,
        cancel,
        permit,
        tracker,
        concurrency,
    } = req;

    let mut machine = RetryMachine::new(&provider.id, provider.max_retries);
    let Some(runtime) = runtime else {
        let failure = AttemptFailure::Unavailable;
        let mapped = map_final_failure(&failure);
        return Err(settle_failure(
            &usage, record, &machine, &mapped, None, started_at,
        ));
    };

    let timeout_ms = u64::try_from(provider.timeout_ms.max(1)).unwrap_or(60_000);

    loop {
        let now = crate::now_ms();
        let selected = {
            let mut rng = rand::rng();
            key_select::select_key(&provider, runtime.as_ref(), &mut rng, now)
        };
        let Some(key_id) = selected else {
            if machine.attempts.is_empty() {
                let failure = AttemptFailure::Unavailable;
                let mapped = map_final_failure(&failure);
                return Err(settle_failure(
                    &usage, record, &machine, &mapped, None, started_at,
                ));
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

        let request = AdapterRequest {
            upstream_model: upstream_model.clone(),
            stream: true,
            body: body_json.clone(),
        };
        let response = adapter
            .chat_completions(
                &provider.base_url,
                plaintext.as_str(),
                timeout_ms,
                request,
                Some(&proxy),
            )
            .await;
        let latency = attempt_start.elapsed().as_millis() as i64;

        match response {
            Ok(adapter_response) => {
                let status = adapter_response.status;
                let outcome = AttemptOutcome::Success { status };
                machine.record(attempt_no, &key_id, &key_cfg.key_hint, &outcome, latency);
                key_select::mark_success(runtime.as_ref(), &key_id);
                record.retry_count = machine.retry_count();
                record.retry_chain = machine.attempts.clone();
                record.http_status = Some(status);
                record.upstream_status = Some(status);
                record.upstream_headers_ms = Some(latency);
                tracker.begin();
                let session = StreamSession {
                    record: Some(record),
                    tap: StreamTap::new(),
                    usage,
                    request_json: body_json,
                    started_at,
                    status,
                    cancel,
                    permit: Some(permit),
                    idle_timeout_ms: timeout_ms,
                    tracker,
                    concurrency,
                };
                let reply_stream =
                    session_stream(adapter_response.response.bytes_stream(), session);
                return Ok(ProxyReply::Stream(ProxyStream {
                    status,
                    content_type: "text/event-stream".to_string(),
                    stream: reply_stream,
                }));
            }
            Err(err) => {
                let mut failure = AttemptFailure::from_adapter(err);
                failure.scrub_secrets(&[plaintext.as_str()]);
                let outcome = AttemptOutcome::Failure(failure.clone());
                if failure.is_auth_failure() {
                    if let Some(status) = failure.status() {
                        key_select::mark_auth_failure(
                            runtime.as_ref(),
                            &key_id,
                            status,
                            crate::now_ms(),
                        );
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
                        let response = settle_passthrough_4xx(
                            &usage,
                            record,
                            &machine,
                            *status,
                            body.clone(),
                            message.clone(),
                            started_at,
                        );
                        return Ok(ProxyReply::NonStream(response));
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
    let mapped = map_final_failure(&last);
    let upstream_status = last.status();
    Err(settle_failure(
        &usage,
        record,
        &machine,
        &mapped,
        upstream_status,
        started_at,
    ))
}
