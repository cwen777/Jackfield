pub mod concurrency;
pub mod key_select;
pub mod limiter;
pub mod nonstream;
pub mod retry;
pub mod routing;
pub mod stream;

use std::collections::HashMap;
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use arc_swap::ArcSwap;
use bytes::Bytes;
use futures_util::stream::Stream;
use serde_json::Value;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use crate::adapter::ProviderAdapter;
use crate::clash::ClashService;
use crate::config::RelayConfig;
use crate::domain::{RequestOutcome, RequestRecord};
use crate::secrets::redact;
use crate::store::Store;
use crate::usage::writer::UsageWriterHandle;
use concurrency::VKeyConcurrencyTracker;
use limiter::Limiter;
use routing::{AuthError, RouteError, VKeyIdentity};

/// Downstream-visible proxy error mapped to the uniform error envelope.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProxyError {
    pub status: u16,
    pub code: String,
    pub message: String,
}

impl ProxyError {
    pub fn new(status: u16, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }
}

impl From<AuthError> for ProxyError {
    fn from(err: AuthError) -> Self {
        Self::new(err.status(), err.code(), err.message())
    }
}

impl From<RouteError> for ProxyError {
    fn from(err: RouteError) -> Self {
        Self::new(err.status(), err.code(), err.message())
    }
}

/// A model visible to a virtual key, always addressed by its provider-qualified id.
#[derive(Debug, Clone, PartialEq)]
pub struct ListedModel {
    pub id: String,
    pub provider_name: String,
    pub public_name: String,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Value>,
    pub output_modalities: Option<Value>,
}

/// Non-streaming response returned to the HTTP layer.
#[derive(Debug, Clone)]
pub struct ProxyResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
}

/// Streaming response returned to the HTTP layer.
pub struct ProxyStream {
    pub status: u16,
    pub content_type: String,
    pub stream: Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>,
}

impl std::fmt::Debug for ProxyStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyStream")
            .field("status", &self.status)
            .field("content_type", &self.content_type)
            .finish_non_exhaustive()
    }
}

/// Either a fully buffered response or a streaming response body.
pub enum ProxyReply {
    NonStream(ProxyResponse),
    Stream(ProxyStream),
}

impl std::fmt::Debug for ProxyReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NonStream(response) => f.debug_tuple("NonStream").field(response).finish(),
            Self::Stream(stream) => f.debug_tuple("Stream").field(stream).finish(),
        }
    }
}

/// Tracks active streaming sessions so shutdown can wait for their
/// cancellation settlement before closing the usage writer and store.
#[derive(Debug, Default)]
pub struct StreamTracker {
    active: AtomicUsize,
    idle: Notify,
}

impl StreamTracker {
    pub(crate) fn begin(&self) {
        self.active.fetch_add(1, Ordering::SeqCst);
    }

    pub(crate) fn end(&self) {
        if self.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.idle.notify_waiters();
        }
    }

    pub async fn wait_idle(&self) {
        loop {
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            let notified = self.idle.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.active.load(Ordering::SeqCst) == 0 {
                return;
            }
            notified.await;
        }
    }
}

pub struct ProxyPipeline {
    config: Arc<ArcSwap<RelayConfig>>,
    adapter: Arc<dyn ProviderAdapter>,
    clash: Arc<ClashService>,
    store: Store,
    usage: UsageWriterHandle,
    retry_base_delay_ms: Option<u64>,
    limiter: Limiter,
    shutdown: CancellationToken,
    streams: Arc<StreamTracker>,
    concurrency: Arc<VKeyConcurrencyTracker>,
}

pub(crate) fn scrub_message(message: &str) -> String {
    let empty: [&str; 0] = [];
    let cleaned = redact::scrub(message, &empty);
    cleaned.chars().take(1024).collect()
}

fn best_effort_model(body_bytes: &[u8]) -> Option<String> {
    serde_json::from_slice::<Value>(body_bytes)
        .ok()
        .and_then(|value| {
            value
                .get("model")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
}

fn base_record(request_id: &str, started_at: i64, vkey: &VKeyIdentity) -> RequestRecord {
    let mut record = RequestRecord::new(request_id, started_at);
    record.virtual_key_id = Some(vkey.id.clone());
    record.virtual_key_name = Some(vkey.name.clone());
    record
}

fn apply_route(record: &mut RequestRecord, cfg: &RelayConfig, route: &crate::config::ModelRoute) {
    record.model_id = Some(route.model_id.clone());
    record.upstream_model = Some(route.upstream_name.clone());
    record.provider_id = Some(route.provider_id.clone());
    record.provider_name = cfg
        .providers
        .get(&route.provider_id)
        .map(|provider| provider.name.clone());
    record.public_model = Some(route.public_name.clone());
}

impl ProxyPipeline {
    pub fn new(
        config: Arc<ArcSwap<RelayConfig>>,
        adapter: Arc<dyn ProviderAdapter>,
        clash: Arc<ClashService>,
        store: Store,
        usage: UsageWriterHandle,
        retry_base_delay_ms: Option<u64>,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            config,
            adapter,
            clash,
            store,
            usage,
            retry_base_delay_ms,
            limiter: Limiter::new(),
            shutdown,
            streams: Arc::new(StreamTracker::default()),
            concurrency: Arc::new(VKeyConcurrencyTracker::new()),
        }
    }

    pub fn usage_handle(&self) -> &UsageWriterHandle {
        &self.usage
    }

    pub fn limiter(&self) -> &Limiter {
        &self.limiter
    }

    /// Number of in-flight chat requests currently holding a concurrency slot
    /// for the given virtual key.
    pub fn active_concurrency(&self, vkey_id: &str) -> u64 {
        self.concurrency.active(vkey_id)
    }

    /// Snapshot of non-zero active concurrency counts keyed by virtual key id.
    pub fn active_concurrency_snapshot(&self) -> HashMap<String, u64> {
        self.concurrency.snapshot()
    }

    pub async fn flush_usage(&self) {
        self.usage.flush_and_wait().await;
    }

    /// Wait until all active streaming sessions have settled their records.
    pub async fn wait_streams_idle(&self) {
        self.streams.wait_idle().await;
    }

    fn settle_preflight(&self, mut record: RequestRecord, status: u16, code: &str, message: &str) {
        let now = crate::now_ms();
        record.finished_at = Some(now);
        record.total_latency_ms = Some((now - record.started_at).max(0));
        record.http_status = Some(status);
        record.outcome = RequestOutcome::Error;
        record.error_code = Some(code.to_string());
        record.error_message = Some(scrub_message(message));
        self.usage.submit(record);
    }

    /// Authenticate and list the models visible to the virtual key.
    pub async fn list_models(
        &self,
        request_id: &str,
        started_at: i64,
        authorization: Option<&str>,
    ) -> Result<Vec<ListedModel>, ProxyError> {
        let cfg = self.config.load_full();
        let auth = routing::extract_bearer(authorization)
            .and_then(|token| routing::authenticate_vkey(&cfg, token, crate::now_ms()));
        let vkey = match auth {
            Ok(vkey) => vkey,
            Err(err) => {
                let perr = ProxyError::from(err);
                let mut record = RequestRecord::new(request_id, started_at);
                record.endpoint = "/v1/models".to_string();
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };
        let mut visible: Vec<ListedModel> = Vec::new();
        for model_id in &vkey.allowed_models {
            let Some(route) = cfg.models_by_id.get(model_id) else {
                continue;
            };
            if !cfg.route_is_active(route) {
                continue;
            }
            visible.push(ListedModel {
                id: format!("{}/{}", route.provider_name, route.public_name),
                provider_name: route.provider_name.clone(),
                public_name: route.public_name.clone(),
                context_window: route.context_window,
                max_output_tokens: route.max_output_tokens,
                input_modalities: route.input_modalities.clone(),
                output_modalities: route.output_modalities.clone(),
            });
        }
        visible.sort_by(|left, right| left.id.cmp(&right.id));
        visible.dedup_by(|left, right| left.id == right.id);
        self.store.try_touch_virtual_key(&vkey.id, crate::now_ms());
        Ok(visible)
    }

    /// Handle POST /v1/chat/completions for the non-streaming path.
    pub async fn execute_chat(
        &self,
        request_id: &str,
        started_at: i64,
        authorization: Option<&str>,
        body_bytes: &[u8],
    ) -> Result<ProxyResponse, ProxyError> {
        match self
            .execute_chat_inner(request_id, started_at, authorization, body_bytes, false)
            .await?
        {
            ProxyReply::NonStream(response) => Ok(response),
            ProxyReply::Stream(stream) => {
                drop(stream);
                Err(ProxyError::new(
                    500,
                    "internal_error",
                    "streaming reply is not available through execute_chat",
                ))
            }
        }
    }

    /// Handle POST /v1/chat/completions, returning either buffered or streamed output.
    pub async fn execute_chat_reply(
        &self,
        request_id: &str,
        started_at: i64,
        authorization: Option<&str>,
        body_bytes: &[u8],
    ) -> Result<ProxyReply, ProxyError> {
        self.execute_chat_inner(request_id, started_at, authorization, body_bytes, true)
            .await
    }

    async fn execute_chat_inner(
        &self,
        request_id: &str,
        started_at: i64,
        authorization: Option<&str>,
        body_bytes: &[u8],
        allow_stream: bool,
    ) -> Result<ProxyReply, ProxyError> {
        let cfg = self.config.load_full();
        let now = crate::now_ms();
        let requested_model = best_effort_model(body_bytes);

        let token = match routing::extract_bearer(authorization) {
            Ok(token) => token,
            Err(err) => {
                let perr = ProxyError::from(err);
                let mut record = RequestRecord::new(request_id, started_at);
                record.public_model = requested_model;
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };

        let vkey = match routing::authenticate_vkey(&cfg, token, now) {
            Ok(vkey) => vkey,
            Err(err) => {
                let perr = ProxyError::from(err);
                let mut record = RequestRecord::new(request_id, started_at);
                record.public_model = requested_model;
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };

        let body_json: Value = match serde_json::from_slice(body_bytes) {
            Ok(value) => value,
            Err(err) => {
                let perr = ProxyError::new(
                    400,
                    "invalid_request",
                    format!("request body is not valid JSON: {err}"),
                );
                let mut record = base_record(request_id, started_at, &vkey);
                record.public_model = requested_model;
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };
        let Some(obj) = body_json.as_object() else {
            let perr =
                ProxyError::new(400, "invalid_request", "request body must be a JSON object");
            let mut record = base_record(request_id, started_at, &vkey);
            record.public_model = requested_model;
            self.settle_preflight(record, perr.status, &perr.code, &perr.message);
            return Err(perr);
        };
        let Some(model_name) = obj.get("model").and_then(Value::as_str) else {
            let perr = ProxyError::new(
                400,
                "invalid_request",
                "request body must contain a string 'model' field",
            );
            let mut record = base_record(request_id, started_at, &vkey);
            record.public_model = requested_model;
            self.settle_preflight(record, perr.status, &perr.code, &perr.message);
            return Err(perr);
        };
        let model_name = model_name.to_string();
        let stream = match obj.get("stream") {
            None => false,
            Some(Value::Bool(value)) => *value,
            Some(_) => {
                let perr = ProxyError::new(
                    400,
                    "invalid_request",
                    "'stream' must be a boolean when provided",
                );
                let mut record = base_record(request_id, started_at, &vkey);
                record.public_model = Some(model_name);
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };

        let route = match routing::resolve_model(&cfg, &vkey, &model_name) {
            Ok(route) => route,
            Err(err) => {
                let perr = ProxyError::from(err.clone());
                let mut record = base_record(request_id, started_at, &vkey);
                record.public_model = Some(model_name.clone());
                if matches!(err, RouteError::ModelNotAllowed) {
                    if let Ok(resolved) = routing::resolve_route(&cfg, &model_name) {
                        apply_route(&mut record, &cfg, &resolved);
                    }
                }
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };

        if stream && !allow_stream {
            let perr = ProxyError::new(
                501,
                "not_implemented",
                "streaming responses are not implemented yet",
            );
            let mut record = base_record(request_id, started_at, &vkey);
            apply_route(&mut record, &cfg, &route);
            record.stream = true;
            self.settle_preflight(record, perr.status, &perr.code, &perr.message);
            return Err(perr);
        }

        let Some(provider) = cfg.providers.get(&route.provider_id).cloned() else {
            let perr = ProxyError::from(RouteError::ModelNotFound);
            let mut record = base_record(request_id, started_at, &vkey);
            record.public_model = Some(model_name);
            self.settle_preflight(record, perr.status, &perr.code, &perr.message);
            return Err(perr);
        };

        self.limiter.configure_from_config(&cfg);
        let permit = match self
            .limiter
            .acquire(&provider.id, cfg.settings.queue_timeout_ms)
            .await
        {
            Ok(permit) => permit,
            Err(limiter::LimiterError::Busy) => {
                let perr = ProxyError::new(
                    503,
                    "concurrency_limited",
                    "too many concurrent requests; queue timeout exceeded",
                );
                let mut record = base_record(request_id, started_at, &vkey);
                apply_route(&mut record, &cfg, &route);
                record.stream = stream;
                self.settle_preflight(record, perr.status, &perr.code, &perr.message);
                return Err(perr);
            }
        };

        let concurrency = self.concurrency.begin(&vkey.id);

        let runtime = cfg.key_runtime.get(&route.provider_id).cloned();
        let proxy = self.clash.resolve_provider_proxy(&provider).await;

        if stream {
            let mut record = base_record(request_id, started_at, &vkey);
            apply_route(&mut record, &cfg, &route);
            record.stream = true;
            let request = stream::StreamRequest {
                adapter: self.adapter.clone(),
                provider,
                proxy,
                runtime,
                body_json,
                upstream_model: route.upstream_name.clone(),
                record,
                started_at,
                retry_base_delay_ms: self.retry_base_delay_ms,
                usage: self.usage.clone(),
                cancel: self.shutdown.clone(),
                permit,
                tracker: self.streams.clone(),
                concurrency: Some(concurrency),
            };
            return stream::execute_stream(request).await;
        }

        let result = nonstream::execute_non_stream(nonstream::NonStreamRequest {
            adapter: self.adapter.as_ref(),
            provider: &provider,
            proxy: &proxy,
            runtime: runtime.as_ref(),
            body_json: &body_json,
            upstream_model: &route.upstream_name,
            retry_base_delay_ms: self.retry_base_delay_ms,
            started_at,
        })
        .await;

        let finished_at = crate::now_ms();
        let mut record = base_record(request_id, started_at, &vkey);
        record.provider_id = Some(provider.id.clone());
        record.provider_name = Some(provider.name.clone());
        record.model_id = Some(route.model_id.clone());
        record.public_model = Some(route.public_name.clone());
        record.upstream_model = Some(route.upstream_name.clone());
        record.stream = false;
        record.finished_at = Some(finished_at);
        record.total_latency_ms = Some((finished_at - started_at).max(0));
        record.retry_count = result.retry_count;
        record.retry_chain = result.retry_chain;
        record.http_status = Some(result.http_status);
        record.upstream_status = result.upstream_status;
        record.outcome = result.outcome;
        record.error_code = result.error_code.clone();
        record.error_message = result.error_message.as_deref().map(scrub_message);
        record.usage = result.usage;
        record.usage_source = result.usage_source;
        record.upstream_headers_ms = result.upstream_headers_ms;
        record.ttft_ms = result.ttft_ms;
        self.usage.submit(record);
        drop(permit);
        drop(concurrency);
        result.response.map(ProxyReply::NonStream)
    }
}
