use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use futures_util::stream;
use relay_core::admin::AdminService;
use relay_core::domain::{RequestOutcome, RequestRecord, UsageSource};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::build_router;
use relay_http::state::HttpCfg;
use relay_mock::{Action, MockServer, Script};
use rusqlite::{Connection, OpenFlags};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct App {
    _dir: TempDir,
    core: Arc<RelayCore>,
    router: Router,
    token: String,
}

async fn setup() -> App {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    admin.ensure_admin_token().await.expect("ensure token");
    let token = std::fs::read_to_string(core.admin_token_file())
        .expect("read token file")
        .trim()
        .to_string();
    let router = build_router(core.clone(), HttpCfg::default());
    App {
        _dir: dir,
        core,
        router,
        token,
    }
}

async fn add_provider_with_key(core: &Arc<RelayCore>, base_url: &str, key: &str) -> String {
    let sealed = core.seal_provider_key(key).expect("seal key");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: relay_core::domain::KeyStrategy::RoundRobin,
                timeout_ms: 5000,
                max_retries: 2,
                max_concurrency: None,
                proxy_mode: relay_core::domain::ProxyMode::Direct,
                proxy_url: None,
                proxy_username: None,
                proxy_password_sealed: None,
            },
            vec![NewProviderKey {
                label: "primary".to_string(),
                sealed_key: sealed,
                key_hint: redact::hint(key),
                weight: 1,
                enabled: true,
            }],
        )
        .await
        .expect("create provider");
    provider.id
}

async fn add_model(core: &Arc<RelayCore>, provider_id: &str) -> String {
    let model = core
        .store()
        .create_model(NewModel {
            public_name: "public-chat".to_string(),
            provider_id: provider_id.to_string(),
            upstream_name: "upstream-chat".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect("create model");
    model.id
}

async fn add_vkey(
    core: &Arc<RelayCore>,
    model_id: &str,
    expires_at: Option<i64>,
) -> (String, String) {
    let plaintext = format!("rk-{}", uuid::Uuid::new_v4().simple());
    let vkey = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "edge-client".to_string(),
            key_prefix: plaintext[..11].to_string(),
            key_hash: sha256_hex(&plaintext),
            key_hint: redact::hint(&plaintext),
            enabled: true,
            expires_at,
            allowed_model_ids: vec![model_id.to_string()],
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    (plaintext, vkey.id)
}

/// Seed a provider, a public model, and a virtual key; reload config.
async fn seed_chat_provider(core: &Arc<RelayCore>, base_url: &str, key: &str) -> String {
    let provider_id = add_provider_with_key(core, base_url, key).await;
    let model_id = add_model(core, &provider_id).await;
    let (vkey, _) = add_vkey(core, &model_id, None).await;
    core.reload_config().await.expect("reload config");
    vkey
}

fn request_with_body(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Body,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(body).expect("build request")
}

fn json_request(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut headers = headers.to_vec();
    let body = match body {
        Some(value) => {
            headers.push(("content-type", "application/json"));
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    request_with_body(method, uri, &headers, body)
}

async fn send_raw(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router.clone().oneshot(request).await.expect("oneshot");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, headers, bytes)
}

async fn send_json(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    send_raw(router, json_request(method, uri, headers, body)).await
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("json body")
}

fn assert_error_envelope(
    status: StatusCode,
    headers: &HeaderMap,
    bytes: &[u8],
    expected_status: StatusCode,
    expected_type: &str,
    expected_code: &str,
) -> Value {
    assert_eq!(
        status,
        expected_status,
        "unexpected status; body={}",
        String::from_utf8_lossy(bytes)
    );
    let body = parse_json(bytes);
    let error = body["error"].as_object().expect("error envelope object");
    assert_eq!(error.get("code"), Some(&json!(expected_code)));
    assert_eq!(error.get("type"), Some(&json!(expected_type)));
    assert!(error.get("message").and_then(Value::as_str).is_some());
    let request_id = error
        .get("request_id")
        .and_then(Value::as_str)
        .expect("error.request_id");
    assert!(!request_id.is_empty());
    assert_eq!(header_value(headers, "x-request-id"), Some(request_id));
    assert!(
        header_value(headers, "content-type")
            .is_some_and(|value| value.starts_with("application/json")),
        "error envelope must be JSON"
    );
    body
}

fn chat_body(model: Value, stream: bool) -> Value {
    json!({
        "model": model,
        "stream": stream,
        "messages": [{"role": "user", "content": "hello"}]
    })
}

fn oversized_body() -> Body {
    let chunk = Bytes::from(vec![b' '; 1024 * 1024]);
    let body_stream =
        stream::iter((0..33).map(move |_| Ok::<Bytes, std::io::Error>(chunk.clone())));
    Body::from_stream(body_stream)
}

fn sample_record(id: &str) -> RequestRecord {
    let now = relay_core::now_ms();
    let mut record = RequestRecord::new(id, now);
    record.finished_at = Some(now);
    record.total_latency_ms = Some(1);
    record.http_status = Some(200);
    record.outcome = RequestOutcome::Success;
    record.usage_source = UsageSource::Upstream;
    record.usage.input_tokens = 1;
    record.usage.output_tokens = 2;
    record
}

#[tokio::test]
async fn malformed_and_oversized_bodies_return_error_envelopes() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let vkey = seed_chat_provider(&app.core, &base_url, "sk-edge-upstream-1234").await;

    // Malformed JSON on the admin API -> 400 validation_error.
    let admin_auth = format!("Bearer {}", app.token);
    let malformed_admin = request_with_body(
        "POST",
        "/api/providers",
        &[
            ("authorization", admin_auth.as_str()),
            ("content-type", "application/json"),
        ],
        Body::from("{not-json"),
    );
    let (status, headers, bytes) = send_raw(&app.router, malformed_admin).await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        "validation_error",
    );

    // Malformed JSON on /v1/chat/completions with a valid vkey -> 400 invalid_request.
    let bearer = format!("Bearer {vkey}");
    let malformed_v1 = request_with_body(
        "POST",
        "/v1/chat/completions",
        &[
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
        ],
        Body::from("{not-json"),
    );
    let (status, headers, bytes) = send_raw(&app.router, malformed_v1).await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        "invalid_request",
    );

    // Body larger than the 32 MiB limit on /v1/chat/completions -> 413 envelope.
    let oversized_v1 = request_with_body(
        "POST",
        "/v1/chat/completions",
        &[
            ("authorization", bearer.as_str()),
            ("content-type", "application/json"),
        ],
        oversized_body(),
    );
    let (status, headers, bytes) = send_raw(&app.router, oversized_v1).await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::PAYLOAD_TOO_LARGE,
        "invalid_request_error",
        "payload_too_large",
    );

    // Oversized admin body -> 413 envelope as well.
    let oversized_admin = request_with_body(
        "POST",
        "/api/providers",
        &[
            ("authorization", admin_auth.as_str()),
            ("content-type", "application/json"),
        ],
        oversized_body(),
    );
    let (status, headers, bytes) = send_raw(&app.router, oversized_admin).await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::PAYLOAD_TOO_LARGE,
        "invalid_request_error",
        "payload_too_large",
    );

    assert_eq!(mock.request_count(), 0);
}

#[tokio::test]
async fn authorization_variants_are_rejected_with_401() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let vkey = seed_chat_provider(&app.core, &base_url, "sk-edge-auth-1234").await;

    let valid_bearer = format!("Bearer {vkey}");
    let double_space = format!("Bearer  {vkey}");
    let trailing_space = format!("Bearer {vkey} ");
    let tab_separated = format!("Bearer\t{vkey}");
    let cases: Vec<Vec<(&str, &str)>> = vec![
        vec![],
        vec![("authorization", "Basic abc")],
        vec![("authorization", "Bearer")],
        vec![("authorization", "Bearer ")],
        vec![("authorization", double_space.as_str())],
        vec![("authorization", trailing_space.as_str())],
        vec![("authorization", tab_separated.as_str())],
        vec![("authorization", valid_bearer.as_str())],
    ];

    for (index, headers) in cases.iter().enumerate() {
        let is_valid = index + 1 == cases.len();
        let (status, resp_headers, bytes) = send_json(
            &app.router,
            "POST",
            "/v1/chat/completions",
            headers,
            Some(chat_body(json!("public-chat"), false)),
        )
        .await;
        if is_valid {
            assert_eq!(status, StatusCode::OK);
        } else {
            assert_error_envelope(
                status,
                &resp_headers,
                &bytes,
                StatusCode::UNAUTHORIZED,
                "invalid_request_error",
                "invalid_api_key",
            );
        }
    }
    assert_eq!(mock.request_count(), 1);
}

#[tokio::test]
async fn expired_virtual_key_returns_401_and_records_audit_row() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let provider_id = add_provider_with_key(&app.core, &base_url, "sk-edge-expired-1234").await;
    let model_id = add_model(&app.core, &provider_id).await;
    let (expired_key, _) =
        add_vkey(&app.core, &model_id, Some(relay_core::now_ms() - 60_000)).await;
    app.core.reload_config().await.expect("reload");

    let bearer = format!("Bearer {expired_key}");
    let (status, headers, bytes) = send_json(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", bearer.as_str())],
        Some(chat_body(json!("public-chat"), false)),
    )
    .await;
    let body = assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::UNAUTHORIZED,
        "invalid_request_error",
        "invalid_api_key",
    );
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(mock.request_count(), 0);

    app.core.flush_usage().await;
    let row = app
        .core
        .store()
        .get_request(&request_id)
        .await
        .expect("get request")
        .expect("401 row");
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(401));
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.error_code.as_deref(), Some("invalid_api_key"));
    assert!(row.virtual_key_id.is_none());
}

#[tokio::test]
async fn upstream_key_with_control_characters_is_rejected_on_add() {
    let app = setup().await;
    let admin_auth = format!("Bearer {}", app.token);
    let (status, _, provider_bytes) = send_json(
        &app.router,
        "POST",
        "/api/providers",
        &[("authorization", admin_auth.as_str())],
        Some(json!({
            "name": "control-provider",
            "base_url": "http://127.0.0.1:9/v1",
            "key_strategy": "round_robin"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let provider = parse_json(&provider_bytes);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    for bad_key in [
        "sk-line-break-1234567890\nabc",
        "sk-tab-1234567890\tabc",
        "sk-null-1234567890\u{0000}abc",
    ] {
        let (status, headers, bytes) = send_json(
            &app.router,
            "POST",
            &format!("/api/providers/{provider_id}/keys"),
            &[("authorization", admin_auth.as_str())],
            Some(json!({"label": "bad", "api_key": bad_key})),
        )
        .await;
        assert_error_envelope(
            status,
            &headers,
            &bytes,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "validation_error",
        );
    }

    let (status, _, detail_bytes) = send_json(
        &app.router,
        "GET",
        &format!("/api/providers/{provider_id}"),
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let detail = parse_json(&detail_bytes);
    assert_eq!(detail["keys"].as_array().expect("keys").len(), 0);

    // Creating a provider with a control-character key rejects too.
    let (status, headers, bytes) = send_json(
        &app.router,
        "POST",
        "/api/providers",
        &[("authorization", admin_auth.as_str())],
        Some(json!({
            "name": "bad-key-provider",
            "base_url": "http://127.0.0.1:10/v1",
            "api_keys": [{"label": "bad", "api_key": "sk-bad\nkey-1234567890abcd"}]
        })),
    )
    .await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::BAD_REQUEST,
        "invalid_request_error",
        "validation_error",
    );
}

#[tokio::test]
async fn numeric_or_null_model_returns_400_invalid_request() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let vkey = seed_chat_provider(&app.core, &base_url, "sk-edge-model-1234").await;
    let bearer = format!("Bearer {vkey}");

    for bad_model in [json!(123), Value::Null, json!(["public-chat"])] {
        let (status, headers, bytes) = send_json(
            &app.router,
            "POST",
            "/v1/chat/completions",
            &[("authorization", bearer.as_str())],
            Some(chat_body(bad_model, false)),
        )
        .await;
        assert_error_envelope(
            status,
            &headers,
            &bytes,
            StatusCode::BAD_REQUEST,
            "invalid_request_error",
            "invalid_request",
        );
    }
    assert_eq!(mock.request_count(), 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_config_patches_and_chats_all_succeed() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let provider_id = add_provider_with_key(&app.core, &base_url, "sk-edge-concurrent-1234").await;
    let model_id = add_model(&app.core, &provider_id).await;
    let (vkey, vkey_id) = add_vkey(&app.core, &model_id, None).await;
    app.core.reload_config().await.expect("reload");

    let mut patch_handles = Vec::new();
    for index in 0..10i64 {
        let router = app.router.clone();
        let token = app.token.clone();
        let provider_id = provider_id.clone();
        let model_id = model_id.clone();
        let vkey_id = vkey_id.clone();
        patch_handles.push(tokio::spawn(async move {
            let auth = format!("Bearer {token}");
            let (uri, body) = match index % 3 {
                0 => (
                    format!("/api/providers/{provider_id}"),
                    json!({"timeout_ms": 5000 + index * 100, "max_retries": 2}),
                ),
                1 => (
                    format!("/api/models/{model_id}"),
                    json!({"context_window": 4096 + index, "max_output_tokens": 1024}),
                ),
                _ => (
                    format!("/api/virtual-keys/{vkey_id}"),
                    json!({"name": format!("edge-client-{index}")}),
                ),
            };
            let (status, _, bytes) = send_json(
                &router,
                "PATCH",
                &uri,
                &[("authorization", auth.as_str())],
                Some(body),
            )
            .await;
            (index, status, bytes)
        }));
    }

    let mut chat_handles = Vec::new();
    for _ in 0..50 {
        let router = app.router.clone();
        let bearer = format!("Bearer {vkey}");
        chat_handles.push(tokio::spawn(async move {
            let (status, _, bytes) = send_json(
                &router,
                "POST",
                "/v1/chat/completions",
                &[("authorization", bearer.as_str())],
                Some(chat_body(json!("public-chat"), false)),
            )
            .await;
            (status, bytes)
        }));
    }

    for handle in patch_handles {
        let (index, status, bytes) = handle.await.expect("patch task");
        assert_eq!(
            status,
            StatusCode::OK,
            "patch {index} failed: {}",
            String::from_utf8_lossy(&bytes)
        );
        let body = parse_json(&bytes);
        assert!(
            body.get("id").is_some(),
            "patch {index} response missing id"
        );
    }
    for (index, handle) in chat_handles.into_iter().enumerate() {
        let (status, bytes) = handle.await.expect("chat task");
        assert_eq!(
            status,
            StatusCode::OK,
            "chat {index} failed: {}",
            String::from_utf8_lossy(&bytes)
        );
        let body = parse_json(&bytes);
        assert_eq!(body["id"], "chatcmpl-mock");
    }
    assert_eq!(mock.request_count(), 50);

    app.core.flush_usage().await;
    assert_eq!(app.core.store().count_requests().await.expect("count"), 50);
    let rows = app
        .core
        .store()
        .list_requests(relay_core::store::requests::RequestQuery {
            limit: 200,
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert_eq!(rows.len(), 50);
    for row in &rows {
        assert_eq!(row.outcome.as_str(), "success");
    }
    assert_eq!(
        app.core.store().integrity_check().await.expect("integrity"),
        "ok"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn sqlite_read_only_external_reader_during_writes_does_not_break_relay() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let vkey = seed_chat_provider(&app.core, &base_url, "sk-edge-readonly-1234").await;
    let db_path = app.core.store().db_path().to_path_buf();

    // Seed a few rows so the WAL and tables exist before opening read-only.
    let bearer = format!("Bearer {vkey}");
    for _ in 0..5 {
        let (status, _, _) = send_json(
            &app.router,
            "POST",
            "/v1/chat/completions",
            &[("authorization", bearer.as_str())],
            Some(chat_body(json!("public-chat"), false)),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    app.core.flush_usage().await;

    let stop = Arc::new(AtomicBool::new(false));
    let stop_thread = stop.clone();
    let errors = Arc::new(Mutex::new(Vec::<String>::new()));
    let errors_thread = errors.clone();
    let queries = Arc::new(AtomicUsize::new(0));
    let queries_thread = queries.clone();
    let reader_path = db_path.clone();
    let reader = std::thread::spawn(move || {
        let conn = match Connection::open_with_flags(
            &reader_path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ) {
            Ok(conn) => conn,
            Err(err) => {
                errors_thread
                    .lock()
                    .expect("lock errors")
                    .push(format!("open read-only failed: {err}"));
                return;
            }
        };
        let _ = conn.busy_timeout(Duration::from_millis(5000));
        while !stop_thread.load(Ordering::SeqCst) {
            let result = conn.query_row(
                "SELECT (SELECT COUNT(*) FROM requests), (SELECT COALESCE(SUM(request_count), 0) FROM usage_rollup)",
                [],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            );
            match result {
                Ok(_) => {
                    queries_thread.fetch_add(1, Ordering::SeqCst);
                }
                Err(err) => {
                    errors_thread
                        .lock()
                        .expect("lock errors")
                        .push(format!("read query failed: {err}"));
                }
            }
            std::thread::yield_now();
        }
    });

    // Wait until the read-only connection is open and has served a query so
    // the probe is deterministic regardless of thread scheduling.
    let start_wait = std::time::Instant::now();
    loop {
        let no_errors = {
            let errors_guard = errors.lock().expect("lock errors");
            errors_guard.is_empty()
        };
        if queries.load(Ordering::SeqCst) > 0
            || !no_errors
            || start_wait.elapsed() > Duration::from_secs(5)
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    let queries_before_writes = queries.load(Ordering::SeqCst);

    let mut chat_handles = Vec::new();
    for _ in 0..30 {
        let router = app.router.clone();
        let bearer = bearer.clone();
        chat_handles.push(tokio::spawn(async move {
            let (status, _, bytes) = send_json(
                &router,
                "POST",
                "/v1/chat/completions",
                &[("authorization", bearer.as_str())],
                Some(chat_body(json!("public-chat"), false)),
            )
            .await;
            (status, bytes)
        }));
    }
    for (index, handle) in chat_handles.into_iter().enumerate() {
        let (status, bytes) = handle.await.expect("chat task");
        assert_eq!(
            status,
            StatusCode::OK,
            "chat {index} failed: {}",
            String::from_utf8_lossy(&bytes)
        );
    }
    app.core.flush_usage().await;

    let progress_wait = std::time::Instant::now();
    while queries.load(Ordering::SeqCst) <= queries_before_writes
        && progress_wait.elapsed() < Duration::from_secs(5)
    {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    stop.store(true, Ordering::SeqCst);
    reader.join().expect("reader thread joined");
    {
        let errors_guard = errors.lock().expect("lock errors");
        assert!(
            errors_guard.is_empty(),
            "read-only queries failed: {errors_guard:?}"
        );
    }
    assert!(
        queries.load(Ordering::SeqCst) > queries_before_writes,
        "read-only connection should keep querying while writes happen"
    );
    assert_eq!(app.core.store().count_requests().await.expect("count"), 35);
    assert_eq!(
        app.core.store().integrity_check().await.expect("integrity"),
        "ok"
    );
}

#[tokio::test]
async fn log_pagination_during_inserts_has_no_duplicates() {
    let app = setup().await;
    let store = app.core.store().clone();

    let seed: Vec<RequestRecord> = (0..120)
        .map(|i| sample_record(&format!("seed-{i:03}")))
        .collect();
    store.insert_request_batch(seed).await.expect("seed rows");

    let inserted = Arc::new(AtomicUsize::new(0));
    let inserted_bg = inserted.clone();
    let store_bg = store.clone();
    let background = tokio::spawn(async move {
        for batch in 0..20 {
            let records: Vec<RequestRecord> = (0..4)
                .map(|j| sample_record(&format!("bg-{batch}-{j}")))
                .collect();
            store_bg
                .insert_request_batch(records)
                .await
                .expect("background insert");
            inserted_bg.fetch_add(4, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    });

    let admin_auth = format!("Bearer {}", app.token);
    let mut seen: HashSet<String> = HashSet::new();
    let mut ids: Vec<String> = Vec::new();
    let mut before_seq: Option<i64> = None;
    let mut pages = 0usize;
    let inserted_before_paging = inserted.load(Ordering::SeqCst);
    loop {
        let uri = match before_seq {
            Some(seq) => format!("/api/logs?limit=20&before_seq={seq}"),
            None => "/api/logs?limit=20".to_string(),
        };
        let (status, _, bytes) = send_json(
            &app.router,
            "GET",
            &uri,
            &[("authorization", admin_auth.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body = parse_json(&bytes);
        let items = body["items"].as_array().expect("items");
        for item in items {
            let id = item["id"].as_str().expect("id").to_string();
            assert!(
                seen.insert(id.clone()),
                "duplicate log id across pages: {id}"
            );
            ids.push(id);
        }
        pages += 1;
        match body["next_before_seq"].as_i64() {
            Some(seq) => before_seq = Some(seq),
            None => break,
        }
        assert!(pages < 100, "pagination did not terminate");
        tokio::time::sleep(Duration::from_millis(3)).await;
    }

    let inserted_after_paging = inserted.load(Ordering::SeqCst);
    assert!(
        inserted_after_paging > inserted_before_paging,
        "background inserts should progress during pagination"
    );
    background.await.expect("background task joined");
    assert_eq!(store.count_requests().await.expect("count"), 200);
    assert!(ids.len() >= 120 && ids.len() <= 200);
    for i in 0..120 {
        let id = format!("seed-{i:03}");
        assert!(
            seen.contains(&id),
            "seed row {id} missing from paginated results"
        );
    }
}

#[tokio::test]
async fn upstream_error_echoing_key_is_scrubbed_in_logs() {
    let app = setup().await;
    let key = "sk-echoed-secret-1234567890abcd";
    let echo_body = json!({
        "error": {
            "message": format!("upstream rejected key {key} please rotate"),
            "type": "invalid_request_error",
            "code": "invalid_api_key"
        }
    });
    let stream_chunk = format!(
        "data: {}\n\n",
        json!({
            "error": {
                "message": format!("stream echoes key {key}"),
                "type": "server_error"
            }
        })
    );
    let mock = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 400,
            body: echo_body,
            delay_ms: None,
            headers: HashMap::new(),
        },
        Action::ChatStream {
            chunks: vec![stream_chunk],
            delays_ms: Vec::new(),
            status: 200,
            include_usage_in_final: false,
            usage: None,
            break_after_chunks: None,
            error_event_after_chunks: None,
            hold_open_after_done_ms: None,
        },
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let vkey = seed_chat_provider(&app.core, &base_url, key).await;
    let bearer = format!("Bearer {vkey}");

    let (status, headers, _) = send_json(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", bearer.as_str())],
        Some(chat_body(json!("public-chat"), false)),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let nonstream_id = header_value(&headers, "x-request-id")
        .expect("x-request-id")
        .to_string();

    let (status, headers, _) = send_json(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", bearer.as_str())],
        Some(chat_body(json!("public-chat"), true)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let stream_id = header_value(&headers, "x-request-id")
        .expect("x-request-id")
        .to_string();

    app.core.flush_usage().await;
    for (id, expected_code) in [
        (nonstream_id.as_str(), "upstream_4xx"),
        (stream_id.as_str(), "stream_mid_error"),
    ] {
        let row = app
            .core
            .store()
            .get_request(id)
            .await
            .expect("get request")
            .unwrap_or_else(|| panic!("request row {id} missing"));
        assert_eq!(row.outcome.as_str(), "error");
        assert_eq!(row.error_code.as_deref(), Some(expected_code));
        let message = row.error_message.as_deref().expect("error message stored");
        assert!(
            message.contains("***"),
            "message must be redacted: {message}"
        );
        assert!(!message.contains(key), "plaintext key leaked: {message}");
        assert!(!message.contains("sk-echoed-secret"));
        let chain = serde_json::to_string(&row.retry_chain).expect("retry chain json");
        assert!(chain.contains("***"), "retry chain must hold hint: {chain}");
        assert!(
            !chain.contains(key),
            "plaintext key in retry chain: {chain}"
        );
    }

    let admin_auth = format!("Bearer {}", app.token);
    let (status, _, bytes) = send_json(
        &app.router,
        "GET",
        &format!("/api/logs/{nonstream_id}"),
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let detail_text = String::from_utf8_lossy(&bytes).to_string();
    assert!(detail_text.contains("***"));
    assert!(!detail_text.contains(key));
    assert!(!detail_text.contains("sk-echoed-secret"));

    let (status, _, list_bytes) = send_json(
        &app.router,
        "GET",
        "/api/logs?limit=200",
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list_text = String::from_utf8_lossy(&list_bytes).to_string();
    assert!(!list_text.contains(key));
    assert!(!list_text.contains("sk-echoed-secret"));

    let conn = Connection::open(app.core.store().db_path()).expect("open sqlite");
    let mut stmt = conn
        .prepare("SELECT error_message, retry_chain FROM requests")
        .expect("prepare");
    let rows = stmt
        .query_map([], |row| {
            Ok((
                row.get::<_, Option<String>>(0)?,
                row.get::<_, Option<String>>(1)?,
            ))
        })
        .expect("query");
    for row in rows {
        let (message, chain) = row.expect("row");
        let combined = format!(
            "{} {}",
            message.unwrap_or_default(),
            chain.unwrap_or_default()
        );
        assert!(!combined.contains(key), "plaintext key stored in DB");
        assert!(!combined.contains("sk-echoed-secret"));
    }
}

#[tokio::test]
async fn unknown_api_and_v1_routes_return_404_json_envelopes() {
    let app = setup().await;
    let admin_auth = format!("Bearer {}", app.token);

    let (status, headers, bytes) = send_json(
        &app.router,
        "GET",
        "/api/does-not-exist",
        &[("authorization", admin_auth.as_str())],
        None,
    )
    .await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "not_found",
    );

    let (status, headers, bytes) =
        send_json(&app.router, "GET", "/v1/does-not-exist", &[], None).await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "not_found",
    );

    let (status, headers, bytes) = send_json(
        &app.router,
        "POST",
        "/v1/chat/unknown",
        &[("authorization", "Bearer rk-whatever-0000000000000000")],
        None,
    )
    .await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::NOT_FOUND,
        "invalid_request_error",
        "not_found",
    );
}

#[tokio::test]
async fn rotated_expired_and_disabled_keys_stay_rejected() {
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let app = setup().await;
    let provider_id = add_provider_with_key(&app.core, &base_url, "sk-edge-rotate-1234").await;
    let model_id = add_model(&app.core, &provider_id).await;
    let admin = AdminService::new(app.core.clone());

    let expired_at = relay_core::now_ms() - 60_000;
    let (expired_old, expired_id) = add_vkey(&app.core, &model_id, Some(expired_at)).await;
    let expired_rotated = admin
        .rotate_virtual_key(&expired_id)
        .await
        .expect("rotate expired");
    assert_eq!(expired_rotated.virtual_key.expires_at, Some(expired_at));
    assert!(expired_rotated.virtual_key.enabled);

    let (disabled_old, disabled_id) = add_vkey(&app.core, &model_id, None).await;
    let disabled = admin
        .update_virtual_key(
            &disabled_id,
            relay_core::admin::vkeys::UpdateVirtualKeyInput {
                name: None,
                enabled: Some(false),
                expires_at: None,
                group_id: None,
            },
        )
        .await
        .expect("disable vkey");
    assert!(!disabled.enabled);
    let disabled_rotated = admin
        .rotate_virtual_key(&disabled_id)
        .await
        .expect("rotate disabled");
    assert!(!disabled_rotated.virtual_key.enabled);

    let (enabled_old, enabled_id) = add_vkey(&app.core, &model_id, None).await;
    let enabled_rotated = admin
        .rotate_virtual_key(&enabled_id)
        .await
        .expect("rotate enabled");
    assert!(enabled_rotated.virtual_key.enabled);

    for key in [
        expired_old.as_str(),
        expired_rotated.key.as_str(),
        disabled_old.as_str(),
        disabled_rotated.key.as_str(),
    ] {
        let bearer = format!("Bearer {key}");
        let (status, headers, bytes) = send_json(
            &app.router,
            "POST",
            "/v1/chat/completions",
            &[("authorization", bearer.as_str())],
            Some(chat_body(json!("public-chat"), false)),
        )
        .await;
        assert_error_envelope(
            status,
            &headers,
            &bytes,
            StatusCode::UNAUTHORIZED,
            "invalid_request_error",
            "invalid_api_key",
        );
    }
    assert_eq!(mock.request_count(), 0);

    let enabled_auth = format!("Bearer {}", enabled_rotated.key);
    let (status, _, bytes) = send_json(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", enabled_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        parse_json(&bytes)["data"][0]["id"],
        "mock-provider/public-chat"
    );

    let old_auth = format!("Bearer {enabled_old}");
    let (status, headers, bytes) = send_json(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", old_auth.as_str())],
        None,
    )
    .await;
    assert_error_envelope(
        status,
        &headers,
        &bytes,
        StatusCode::UNAUTHORIZED,
        "invalid_request_error",
        "invalid_api_key",
    );
}
