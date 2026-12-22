//! Scriptable mock upstream for Jackfield tests and manual debugging.
//!
//! Each incoming request pops the next [`Action`] from a FIFO queue. When the
//! queue is empty the server answers with a fixed 200 chat completion.

use std::collections::{HashMap, VecDeque};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::extract::{Request, State};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE};
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::Response;
use axum::Router;
use futures_util::stream;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio::time::sleep;

/// Maximum accepted request body size (16 MiB).
const MAX_BODY_BYTES: usize = 16 * 1024 * 1024;

/// SSE error event emitted when `error_event_after_chunks` is used.
pub const STREAM_ERROR_EVENT: &str =
    "data: {\"error\":{\"message\":\"mock upstream stream error\",\"type\":\"server_error\"}}\n\n";

fn default_status() -> u16 {
    200
}

/// One scripted upstream behavior.
///
/// JSON form (used by `relay-mock --script`):
/// ```json
/// {"action": "chat_non_stream", "status": 500, "body": {"error": {"message": "boom"}}}
/// ```
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Action {
    /// Non-streaming JSON response with an optional delay before headers.
    ChatNonStream {
        #[serde(default = "default_status")]
        status: u16,
        #[serde(default)]
        body: Value,
        #[serde(default)]
        delay_ms: Option<u32>,
        #[serde(default)]
        headers: HashMap<String, String>,
    },
    /// Chunked SSE response; each element of `chunks` is written verbatim.
    ChatStream {
        #[serde(default)]
        chunks: Vec<String>,
        #[serde(default)]
        delays_ms: Vec<u32>,
        #[serde(default = "default_status")]
        status: u16,
        #[serde(default)]
        include_usage_in_final: bool,
        #[serde(default)]
        usage: Option<Value>,
        #[serde(default)]
        break_after_chunks: Option<usize>,
        #[serde(default)]
        error_event_after_chunks: Option<usize>,
        /// After the scripted sequence completes, keep the HTTP body open.
        /// `Some(0)` holds until the client disconnects; `Some(ms)` holds for
        /// `ms` milliseconds before ending the response.
        #[serde(default)]
        hold_open_after_done_ms: Option<u32>,
    },
    /// Delay before sending a 200 chat response (TTFT / header-timeout tests).
    SlowHeaders {
        #[serde(default)]
        delay_ms: u32,
    },
    /// OpenAI-style `/v1/models` listing.
    ///
    /// `items` optionally carries extra fields per model; objects whose `id`
    /// matches an entry in `ids` are merged into that emitted model, and
    /// objects with other ids are appended after the `ids` entries.
    Models {
        #[serde(default = "default_status")]
        status: u16,
        #[serde(default)]
        ids: Vec<String>,
        #[serde(default)]
        items: Vec<Value>,
    },
    /// Send headers plus one SSE comment, then stall for `hold_ms`.
    ///
    /// `hold_ms == 0` stalls until the client disconnects.
    Hang {
        #[serde(default)]
        hold_ms: u32,
    },
}

/// A request as observed by the mock server.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RecordedRequest {
    pub method: String,
    pub path: String,
    /// Header names are lowercased; values (including `authorization`) are raw.
    pub headers: HashMap<String, String>,
    /// Parsed JSON body, or `Value::Null` for empty/unparseable bodies.
    pub body: Value,
}

/// Fallback streaming response used when the action queue is empty and the
/// incoming request has `stream: true`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DefaultStream {
    pub n_chunks: usize,
    pub chunk_delay_ms: u32,
    pub with_usage: bool,
}

/// Mock configuration: action queue plus optional Authorization check.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Script {
    /// When set, requests whose `Authorization` is neither the key itself nor
    /// `Bearer <key>` receive 401 without consuming an action.
    #[serde(default)]
    pub expected_key: Option<String>,
    /// Actions consumed in arrival order; empty queue falls back to a 200 chat
    /// (or to `default_stream` for streaming requests when configured).
    #[serde(default)]
    pub actions: Vec<Action>,
    /// Fallback SSE stream for streaming requests once the queue is empty.
    #[serde(default)]
    pub default_stream: Option<DefaultStream>,
}

impl Script {
    pub fn new(actions: impl IntoIterator<Item = Action>) -> Self {
        Self {
            expected_key: None,
            actions: actions.into_iter().collect(),
            default_stream: None,
        }
    }

    /// Build a script whose empty queue answers streaming requests with a
    /// deterministic multi-chunk SSE stream (usage chunk + `[DONE]` when
    /// `with_usage` is true).
    pub fn default_stream(n_chunks: usize, chunk_delay_ms: u32, with_usage: bool) -> Self {
        Self {
            expected_key: None,
            actions: Vec::new(),
            default_stream: Some(DefaultStream {
                n_chunks,
                chunk_delay_ms,
                with_usage,
            }),
        }
    }

    pub fn with_default_stream(
        mut self,
        n_chunks: usize,
        chunk_delay_ms: u32,
        with_usage: bool,
    ) -> Self {
        self.default_stream = Some(DefaultStream {
            n_chunks,
            chunk_delay_ms,
            with_usage,
        });
        self
    }

    pub fn with_expected_key(mut self, key: impl Into<String>) -> Self {
        self.expected_key = Some(key.into());
        self
    }
}

/// Token usage attached to every default fallback stream.
pub fn default_stream_usage() -> Value {
    json!({
        "prompt_tokens": 5,
        "completion_tokens": 3,
        "total_tokens": 8,
        "prompt_tokens_details": {"cached_tokens": 1},
        "completion_tokens_details": {"reasoning_tokens": 1}
    })
}

/// Content chunks (each a complete SSE event) of the default fallback stream.
pub fn default_stream_chunks(n_chunks: usize) -> Vec<String> {
    (0..n_chunks)
        .map(|index| {
            let finish_reason = if index + 1 == n_chunks {
                json!("stop")
            } else {
                Value::Null
            };
            let chunk = json!({
                "id": "chatcmpl-mock-stream",
                "object": "chat.completion.chunk",
                "created": 0,
                "model": "mock-model",
                "choices": [{
                    "index": 0,
                    "delta": {"content": format!("part-{index}")},
                    "finish_reason": finish_reason
                }]
            });
            format!("data: {chunk}\n\n")
        })
        .collect()
}

/// Full byte sequence emitted by the default fallback stream.
pub fn default_stream_bytes(n_chunks: usize, with_usage: bool) -> Vec<u8> {
    let mut out = String::new();
    for chunk in default_stream_chunks(n_chunks) {
        out.push_str(&chunk);
    }
    if with_usage {
        let usage_chunk = format!(
            "data: {}\n\n",
            json!({"choices": [], "usage": default_stream_usage()})
        );
        out.push_str(&usage_chunk);
    }
    out.push_str("data: [DONE]\n\n");
    out.into_bytes()
}

fn default_stream_action(default_stream: &DefaultStream) -> Action {
    let mut chunks = default_stream_chunks(default_stream.n_chunks);
    if !default_stream.with_usage {
        chunks.push("data: [DONE]\n\n".to_string());
    }
    let delays_ms = vec![default_stream.chunk_delay_ms; chunks.len()];
    Action::ChatStream {
        chunks,
        delays_ms,
        status: 200,
        include_usage_in_final: default_stream.with_usage,
        usage: default_stream.with_usage.then(default_stream_usage),
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }
}

/// Fixed 200 chat completion returned when the action queue is empty.
pub fn default_chat_body() -> Value {
    json!({
        "id": "chatcmpl-mock",
        "object": "chat.completion",
        "created": 0,
        "model": "mock-model",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "mock response"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 5,
            "completion_tokens": 3,
            "total_tokens": 8
        }
    })
}

#[derive(Clone)]
struct MockState {
    actions: Arc<Mutex<VecDeque<Action>>>,
    recorded: Arc<Mutex<Vec<RecordedRequest>>>,
    request_count: Arc<AtomicU64>,
    aborted_count: Arc<AtomicU64>,
    expected_key: Arc<Option<String>>,
    default_stream: Arc<Option<DefaultStream>>,
}

impl MockState {
    fn lock_actions(&self) -> std::sync::MutexGuard<'_, VecDeque<Action>> {
        self.actions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn lock_recorded(&self) -> std::sync::MutexGuard<'_, Vec<RecordedRequest>> {
        self.recorded
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Running mock server bound to `127.0.0.1`.
pub struct MockServer {
    pub base_url: String,
    pub addr: SocketAddr,
    state: MockState,
    task: JoinHandle<()>,
}

impl MockServer {
    /// Bind an ephemeral port on `127.0.0.1` and spawn the server task.
    ///
    /// Must be called from within a Tokio runtime.
    pub fn start(script: Script) -> Self {
        Self::start_on(0, script)
    }

    /// Bind a specific port on `127.0.0.1` and spawn the server task.
    pub fn start_on(port: u16, script: Script) -> Self {
        let std_listener = std::net::TcpListener::bind(("127.0.0.1", port))
            .expect("relay-mock: failed to bind 127.0.0.1");
        std_listener
            .set_nonblocking(true)
            .expect("relay-mock: failed to set listener nonblocking");
        let listener = TcpListener::from_std(std_listener)
            .expect("relay-mock: MockServer::start requires a Tokio runtime");
        let addr = listener
            .local_addr()
            .expect("relay-mock: failed to read listener address");
        let state = MockState {
            actions: Arc::new(Mutex::new(script.actions.into_iter().collect())),
            recorded: Arc::new(Mutex::new(Vec::new())),
            request_count: Arc::new(AtomicU64::new(0)),
            aborted_count: Arc::new(AtomicU64::new(0)),
            expected_key: Arc::new(script.expected_key),
            default_stream: Arc::new(script.default_stream),
        };
        let app = Router::new().fallback(handle).with_state(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, app).await;
        });
        Self {
            base_url: format!("http://{addr}"),
            addr,
            state,
            task,
        }
    }

    /// Number of requests received since start (or since `reset_counts`).
    pub fn request_count(&self) -> u64 {
        self.state.request_count.load(Ordering::SeqCst)
    }

    /// Snapshot of recorded requests in arrival order.
    pub fn recorded_requests(&self) -> Vec<RecordedRequest> {
        self.state.lock_recorded().clone()
    }

    /// Most recent recorded request, if any.
    pub fn last_request(&self) -> Option<RecordedRequest> {
        self.state.lock_recorded().last().cloned()
    }

    /// Number of scripted streams whose connection was dropped before the
    /// scripted sequence finished (for example when the downstream client
    /// disconnected or the relay aborted the upstream request).
    pub fn aborted_count(&self) -> u64 {
        self.state.aborted_count.load(Ordering::SeqCst)
    }

    /// Reset the request counter and clear recorded requests.
    ///
    /// Remaining queued actions are left untouched.
    pub fn reset_counts(&self) {
        self.state.request_count.store(0, Ordering::SeqCst);
        self.state.aborted_count.store(0, Ordering::SeqCst);
        self.state.lock_recorded().clear();
    }
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn record_request(
    state: &MockState,
    method: &str,
    path: &str,
    headers: HashMap<String, String>,
    body: Value,
) {
    state.request_count.fetch_add(1, Ordering::SeqCst);
    state.lock_recorded().push(RecordedRequest {
        method: method.to_string(),
        path: path.to_string(),
        headers,
        body,
    });
}

fn parse_status(status: u16) -> StatusCode {
    StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR)
}

fn json_response(status: StatusCode, body: &Value) -> Response {
    let mut resp = Response::new(Body::from(body.to_string()));
    *resp.status_mut() = status;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));
    resp
}

fn error_response(status: StatusCode, message: &str, code: &str) -> Response {
    json_response(
        status,
        &json!({
            "error": {
                "message": message,
                "type": "invalid_request_error",
                "code": code
            }
        }),
    )
}

async fn handle(State(state): State<MockState>, req: Request) -> Response {
    let (parts, body) = req.into_parts();
    let method = parts.method.as_str().to_string();
    let path = parts.uri.path().to_string();
    let mut headers = HashMap::with_capacity(parts.headers.len());
    for (name, value) in &parts.headers {
        headers.insert(
            name.as_str().to_string(),
            String::from_utf8_lossy(value.as_bytes()).into_owned(),
        );
    }

    let raw = match axum::body::to_bytes(body, MAX_BODY_BYTES).await {
        Ok(bytes) => bytes,
        Err(_) => {
            record_request(&state, &method, &path, headers, Value::Null);
            return error_response(
                StatusCode::BAD_REQUEST,
                "failed to read request body",
                "invalid_request_error",
            );
        }
    };

    let body_json = if raw.is_empty() {
        Value::Null
    } else {
        match serde_json::from_slice::<Value>(&raw) {
            Ok(value) => value,
            Err(_) => {
                record_request(&state, &method, &path, headers, Value::Null);
                return error_response(
                    StatusCode::BAD_REQUEST,
                    "request body is not valid JSON",
                    "invalid_request_error",
                );
            }
        }
    };

    let wants_stream = body_json
        .get("stream")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    record_request(&state, &method, &path, headers.clone(), body_json);

    if let Some(expected) = state.expected_key.as_ref() {
        let authorized = headers
            .get("authorization")
            .is_some_and(|value| value == expected || *value == format!("Bearer {expected}"));
        if !authorized {
            return error_response(
                StatusCode::UNAUTHORIZED,
                "invalid api key",
                "invalid_api_key",
            );
        }
    }

    let action = state.lock_actions().pop_front();
    let aborted = state.aborted_count.clone();
    match action {
        Some(action) => respond(action, aborted).await,
        None => {
            if wants_stream {
                if let Some(default_stream) = state.default_stream.as_ref() {
                    return respond(default_stream_action(default_stream), aborted).await;
                }
            }
            json_response(StatusCode::OK, &default_chat_body())
        }
    }
}

async fn respond(action: Action, aborted: Arc<AtomicU64>) -> Response {
    match action {
        Action::ChatNonStream {
            status,
            body,
            delay_ms,
            headers,
        } => {
            if let Some(ms) = delay_ms {
                if ms > 0 {
                    sleep(Duration::from_millis(u64::from(ms))).await;
                }
            }
            let mut resp = json_response(parse_status(status), &body);
            for (name, value) in headers {
                let parsed_name = HeaderName::from_bytes(name.as_bytes());
                let parsed_value = HeaderValue::from_str(&value);
                if let (Ok(name), Ok(value)) = (parsed_name, parsed_value) {
                    resp.headers_mut().insert(name, value);
                }
            }
            resp
        }
        Action::ChatStream {
            chunks,
            delays_ms,
            status,
            include_usage_in_final,
            usage,
            break_after_chunks,
            error_event_after_chunks,
            hold_open_after_done_ms,
        } => chat_stream_response(ChatStreamSpec {
            chunks,
            delays_ms,
            status,
            include_usage_in_final,
            usage,
            break_after_chunks,
            error_event_after_chunks,
            hold_open_after_done_ms,
            aborted,
        }),
        Action::SlowHeaders { delay_ms } => {
            if delay_ms > 0 {
                sleep(Duration::from_millis(u64::from(delay_ms))).await;
            }
            json_response(StatusCode::OK, &default_chat_body())
        }
        Action::Models { status, ids, items } => {
            let mut data: Vec<Value> = ids
                .iter()
                .map(|id| {
                    json!({
                        "id": id,
                        "object": "model",
                        "created": 0,
                        "owned_by": "relay-mock"
                    })
                })
                .collect();
            for item in &items {
                let Some(item_id) = item.get("id").and_then(Value::as_str) else {
                    continue;
                };
                if let Some(existing) = data
                    .iter_mut()
                    .find(|entry| entry.get("id").and_then(Value::as_str) == Some(item_id))
                {
                    if let (Some(existing), Some(item)) =
                        (existing.as_object_mut(), item.as_object())
                    {
                        for (key, value) in item {
                            existing.insert(key.clone(), value.clone());
                        }
                    }
                } else {
                    data.push(item.clone());
                }
            }
            json_response(
                parse_status(status),
                &json!({"object": "list", "data": data}),
            )
        }
        Action::Hang { hold_ms } => hang_response(hold_ms, aborted),
    }
}

struct StreamGuard {
    aborted: Arc<AtomicU64>,
    finished: bool,
}

impl StreamGuard {
    fn new(aborted: Arc<AtomicU64>) -> Self {
        Self {
            aborted,
            finished: false,
        }
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for StreamGuard {
    fn drop(&mut self) {
        if !self.finished {
            self.aborted.fetch_add(1, Ordering::SeqCst);
        }
    }
}

enum StreamStep {
    Chunk { delay_ms: u64, data: Bytes },
    Abort { delay_ms: u64 },
    Hold { delay_ms: u64 },
}

struct ChatStreamSpec {
    chunks: Vec<String>,
    delays_ms: Vec<u32>,
    status: u16,
    include_usage_in_final: bool,
    usage: Option<Value>,
    break_after_chunks: Option<usize>,
    error_event_after_chunks: Option<usize>,
    hold_open_after_done_ms: Option<u32>,
    aborted: Arc<AtomicU64>,
}

fn chat_stream_response(spec: ChatStreamSpec) -> Response {
    let ChatStreamSpec {
        chunks,
        delays_ms,
        status,
        include_usage_in_final,
        usage,
        break_after_chunks,
        error_event_after_chunks,
        hold_open_after_done_ms,
        aborted,
    } = spec;
    let mut steps: Vec<StreamStep> = chunks
        .iter()
        .enumerate()
        .map(|(index, chunk)| StreamStep::Chunk {
            delay_ms: u64::from(delays_ms.get(index).copied().unwrap_or(0)),
            data: Bytes::from(chunk.clone()),
        })
        .collect();

    if include_usage_in_final {
        let usage_value = usage.unwrap_or_else(
            || json!({"prompt_tokens": 0, "completion_tokens": 0, "total_tokens": 0}),
        );
        let final_chunk = format!("data: {}\n\n", json!({"choices": [], "usage": usage_value}));
        steps.push(StreamStep::Chunk {
            delay_ms: 0,
            data: Bytes::from(final_chunk),
        });
        steps.push(StreamStep::Chunk {
            delay_ms: 0,
            data: Bytes::from_static(b"data: [DONE]\n\n"),
        });
    }

    if let Some(count) = break_after_chunks {
        steps.truncate(count);
        let abort_delay = u64::from(delays_ms.get(count).copied().unwrap_or(0));
        steps.push(StreamStep::Abort {
            delay_ms: abort_delay,
        });
    } else if let Some(count) = error_event_after_chunks {
        steps.truncate(count);
        steps.push(StreamStep::Chunk {
            delay_ms: 0,
            data: Bytes::from_static(STREAM_ERROR_EVENT.as_bytes()),
        });
    }

    if let Some(ms) = hold_open_after_done_ms.filter(|_| break_after_chunks.is_none()) {
        steps.push(StreamStep::Hold {
            delay_ms: u64::from(ms),
        });
    }

    let body_stream = stream::unfold(
        (steps.into_iter(), StreamGuard::new(aborted)),
        |(mut iter, mut guard)| async move {
            let Some(step) = iter.next() else {
                guard.finish();
                return None;
            };
            match step {
                StreamStep::Chunk { delay_ms, data } => {
                    if delay_ms > 0 {
                        sleep(Duration::from_millis(delay_ms)).await;
                    }
                    Some((Ok::<Bytes, std::io::Error>(data), (iter, guard)))
                }
                StreamStep::Abort { delay_ms } => {
                    if delay_ms > 0 {
                        sleep(Duration::from_millis(delay_ms)).await;
                    }
                    guard.finish();
                    Some((
                        Err(std::io::Error::new(
                            std::io::ErrorKind::ConnectionReset,
                            "relay-mock: stream aborted",
                        )),
                        (iter, guard),
                    ))
                }
                StreamStep::Hold { delay_ms } => {
                    guard.finish();
                    if delay_ms == 0 {
                        std::future::pending::<()>().await;
                    }
                    sleep(Duration::from_millis(delay_ms)).await;
                    None
                }
            }
        },
    );

    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = parse_status(status);
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}

fn hang_response(hold_ms: u32, aborted: Arc<AtomicU64>) -> Response {
    let body_stream = stream::unfold(
        (false, StreamGuard::new(aborted)),
        move |(sent_initial, mut guard)| async move {
            if sent_initial {
                if hold_ms == 0 {
                    std::future::pending::<()>().await;
                }
                sleep(Duration::from_millis(u64::from(hold_ms))).await;
                guard.finish();
                return None;
            }
            Some((
                Ok::<Bytes, std::io::Error>(Bytes::from_static(b": hang\n\n")),
                (true, guard),
            ))
        },
    );

    let mut resp = Response::new(Body::from_stream(body_stream));
    *resp.status_mut() = StatusCode::OK;
    resp.headers_mut()
        .insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    resp.headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    resp
}
