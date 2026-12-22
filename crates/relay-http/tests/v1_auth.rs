use std::collections::HashMap;
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
use relay_core::domain::{KeyStrategy, ModelCatalogEntry, ModelSource, Provider};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{ModelPatch, NewModel, NewProvider, NewProviderKey};
use relay_core::store::requests::RequestQuery;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::build_router;
use relay_http::state::HttpCfg;
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct TestApp {
    _dir: TempDir,
    core: Arc<RelayCore>,
    router: Router,
}

async fn setup() -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let router = build_router(core.clone(), HttpCfg::default());
    TestApp {
        _dir: dir,
        core,
        router,
    }
}

async fn add_provider(core: &Arc<RelayCore>, base_url: &str, key: &str) -> Provider {
    let sealed = core.seal_provider_key(key).expect("seal key");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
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
    core.reload_config().await.expect("reload");
    provider
}

async fn add_model(
    core: &Arc<RelayCore>,
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
    enabled: bool,
) -> ModelCatalogEntry {
    let model = core
        .store()
        .create_model(NewModel {
            public_name: public_name.to_string(),
            provider_id: provider_id.to_string(),
            upstream_name: upstream_name.to_string(),
            enabled,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: ModelSource::Manual,
            discovered_meta: None,
        })
        .await
        .expect("create model");
    core.reload_config().await.expect("reload");
    model
}

async fn add_vkey(
    core: &Arc<RelayCore>,
    name: &str,
    allowed_model_ids: Vec<String>,
    enabled: bool,
    expires_at: Option<i64>,
) -> (String, String) {
    let plaintext = format!("rk-{}", uuid::Uuid::new_v4().simple());
    let vkey = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: name.to_string(),
            key_prefix: plaintext[..11].to_string(),
            key_hash: sha256_hex(&plaintext),
            key_hint: redact::hint(&plaintext),
            enabled,
            expires_at,
            allowed_model_ids,
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    core.reload_config().await.expect("reload");
    (plaintext, vkey.id)
}

async fn send(
    router: &Router,
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = router
        .clone()
        .oneshot(builder.body(body).expect("build request"))
        .await
        .expect("oneshot");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body")
        .to_vec();
    (status, headers, bytes)
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

fn parse_json(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).expect("json body")
}

fn chat_body(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}]
    })
}

async fn fetch_row(core: &Arc<RelayCore>, id: &str) -> relay_core::domain::RequestRecord {
    core.flush_usage().await;
    core.store()
        .get_request(id)
        .await
        .expect("get request")
        .unwrap_or_else(|| panic!("request row {id} missing"))
}

#[tokio::test]
async fn missing_or_invalid_virtual_key_returns_401_envelope() {
    let app = setup().await;

    let (status, headers, bytes) = send(&app.router, "GET", "/v1/models", &[], None).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(body["error"]["message"].is_string());
    let models_request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(models_request_id.as_str())
    );

    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    let missing_chat_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(missing_chat_id.as_str())
    );

    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", "Basic abc")],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    let malformed_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(malformed_id.as_str())
    );

    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", "Bearer rk-unknown-key-000000000000")],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    let unknown_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(unknown_id.as_str())
    );

    app.core.flush_usage().await;
    let rows = app
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert_eq!(rows.len(), 4);
    for id in [
        &models_request_id,
        &missing_chat_id,
        &malformed_id,
        &unknown_id,
    ] {
        let row = rows
            .iter()
            .find(|row| row.id == *id)
            .unwrap_or_else(|| panic!("missing row {id}"));
        assert_eq!(row.http_status, Some(401));
        assert_eq!(row.outcome.as_str(), "error");
        assert_eq!(row.upstream_status, None);
        assert_eq!(row.retry_count, 0);
        assert_eq!(row.error_code.as_deref(), Some("invalid_api_key"));
        assert!(row.virtual_key_id.is_none());
    }
    let models_row = rows
        .iter()
        .find(|row| row.id == models_request_id)
        .expect("models row");
    assert_eq!(models_row.endpoint, "/v1/models");
    let chat_row = rows
        .iter()
        .find(|row| row.id == unknown_id)
        .expect("chat row");
    assert_eq!(chat_row.public_model.as_deref(), Some("public-a"));
}

#[tokio::test]
async fn disabled_and_expired_virtual_keys_are_rejected() {
    let app = setup().await;
    let provider = add_provider(&app.core, "http://127.0.0.1:9/v1", "sk-upstream-123456").await;
    let model = add_model(&app.core, &provider.id, "public-a", "upstream-a", true).await;
    let (disabled_key, _) =
        add_vkey(&app.core, "disabled", vec![model.id.clone()], false, None).await;
    let (expired_key, _) = add_vkey(
        &app.core,
        "expired",
        vec![model.id.clone()],
        true,
        Some(1_000),
    )
    .await;

    for key in [disabled_key, expired_key] {
        let auth = format!("Bearer {key}");
        let (status, _, bytes) = send(
            &app.router,
            "POST",
            "/v1/chat/completions",
            &[("authorization", auth.as_str())],
            Some(chat_body("public-a")),
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        let body = parse_json(&bytes);
        assert_eq!(body["error"]["code"], "invalid_api_key");
        assert_eq!(body["error"]["type"], "invalid_request_error");
    }
}

#[tokio::test]
async fn whitelist_rejection_is_403_envelope_and_records_audit_row() {
    let app = setup().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&app.core, &base_url, "sk-upstream-123456").await;
    let model = add_model(&app.core, &provider.id, "public-a", "upstream-a", true).await;
    let (allowed_key, _) = add_vkey(&app.core, "allow", vec![model.id.clone()], true, None).await;
    let (denied_key, denied_id) = add_vkey(&app.core, "deny", Vec::new(), true, None).await;

    let auth_denied = format!("Bearer {denied_key}");
    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth_denied.as_str())],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "model_not_allowed");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(request_id.as_str())
    );
    assert_eq!(mock.request_count(), 0);

    let row = fetch_row(&app.core, &request_id).await;
    assert_eq!(row.http_status, Some(403));
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.error_code.as_deref(), Some("model_not_allowed"));
    assert_eq!(row.virtual_key_id.as_deref(), Some(denied_id.as_str()));

    let auth_allowed = format!("Bearer {allowed_key}");
    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth_allowed.as_str())],
        Some(chat_body("does-not-exist")),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "model_not_found");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    let missing_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(missing_id.as_str())
    );
    assert_eq!(mock.request_count(), 0);

    let missing_row = fetch_row(&app.core, &missing_id).await;
    assert_eq!(missing_row.http_status, Some(404));
    assert_eq!(missing_row.outcome.as_str(), "error");
    assert_eq!(missing_row.upstream_status, None);
    assert_eq!(missing_row.retry_count, 0);
    assert_eq!(missing_row.error_code.as_deref(), Some("model_not_found"));
}

#[tokio::test]
async fn models_endpoint_returns_only_allowed_enabled_models() {
    let app = setup().await;
    let provider = add_provider(&app.core, "http://127.0.0.1:9/v1", "sk-upstream-123456").await;
    let model_one = add_model(&app.core, &provider.id, "public-one", "upstream-one", true).await;
    let model_two = add_model(&app.core, &provider.id, "public-two", "upstream-two", false).await;
    let _model_three = add_model(
        &app.core,
        &provider.id,
        "public-three",
        "upstream-three",
        true,
    )
    .await;
    let (key, _) = add_vkey(
        &app.core,
        "client",
        vec![model_one.id.clone(), model_two.id.clone()],
        true,
        None,
    )
    .await;
    let (empty_key, _) = add_vkey(&app.core, "empty", Vec::new(), true, None).await;

    let auth = format!("Bearer {key}");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parse_json(&bytes);
    assert_eq!(body["object"], "list");
    let data = body["data"].as_array().expect("data array");
    assert_eq!(data.len(), 1);
    assert_eq!(data[0]["id"], "mock-provider/public-one");
    assert_eq!(data[0]["object"], "model");
    assert_eq!(data[0]["created"], 0);
    assert_eq!(data[0]["owned_by"], "mock-provider");
    assert_eq!(data[0]["provider"], "mock-provider");
    assert_eq!(data[0]["public_name"], "public-one");
    assert!(data[0]["context_window"].is_null());
    assert!(data[0]["max_output_tokens"].is_null());
    assert_eq!(data[0]["input_modalities"], json!(["text", "image"]));
    assert_eq!(data[0]["output_modalities"], json!(["text"]));
    assert_eq!(data[0]["name"], "public-one");
    assert!(data[0]["context_length"].is_null());
    assert!(data[0]["max_completion_tokens"].is_null());
    assert_eq!(
        data[0]["top_provider"],
        json!({
            "context_length": null,
            "max_completion_tokens": null,
            "is_moderated": false
        })
    );
    assert_eq!(
        data[0]["architecture"],
        json!({
            "modality": "text+image->text",
            "input_modalities": ["text", "image"],
            "output_modalities": ["text"]
        })
    );
    assert_eq!(data[0]["limit"], json!({"context": null, "output": null}));

    let empty_auth = format!("Bearer {empty_key}");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", empty_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parse_json(&bytes);
    assert_eq!(body["object"], "list");
    assert_eq!(body["data"], json!([]));

    // A disabled model is excluded even if enabled again later? Sanity check
    // that ModelPatch round-trip keeps the filter working.
    app.core
        .store()
        .update_model(
            &model_one.id,
            ModelPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable model");
    app.core.reload_config().await.expect("reload");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parse_json(&bytes);
    assert_eq!(body["data"], json!([]));
}

#[tokio::test]
async fn whitelisted_model_reaches_proxy_and_stream_succeeds() {
    let app = setup().await;
    let upstream_body = json!({
        "id": "chatcmpl-http-auth",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
    });
    let stream_chunks = vec![
        "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n".to_string(),
        "data: [DONE]\n\n".to_string(),
    ];
    let expected_stream_bytes: Vec<u8> = stream_chunks
        .iter()
        .flat_map(|chunk| chunk.as_bytes().iter().copied())
        .collect();
    let mock = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 200,
            body: upstream_body.clone(),
            delay_ms: None,
            headers: HashMap::new(),
        },
        Action::ChatStream {
            chunks: stream_chunks,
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
    let provider = add_provider(&app.core, &base_url, "sk-upstream-123456").await;
    let model = add_model(&app.core, &provider.id, "public-a", "upstream-a", true).await;
    let (key, _) = add_vkey(&app.core, "client", vec![model.id.clone()], true, None).await;
    let auth = format!("Bearer {key}");

    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    assert!(header_value(&headers, "x-request-id").is_some());
    assert_eq!(parse_json(&bytes), upstream_body);
    assert_eq!(mock.request_count(), 1);

    let stream_body = json!({
        "model": "public-a",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    });
    let (status, headers, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(stream_body),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("text/event-stream")
    );
    assert_eq!(header_value(&headers, "cache-control"), Some("no-cache"));
    assert_eq!(header_value(&headers, "x-accel-buffering"), Some("no"));
    assert_eq!(bytes, expected_stream_bytes);
    let stream_id = header_value(&headers, "x-request-id")
        .expect("stream request id")
        .to_string();
    assert_eq!(mock.request_count(), 2);

    let stream_row = fetch_row(&app.core, &stream_id).await;
    assert_eq!(stream_row.outcome.as_str(), "success");
    assert!(stream_row.stream);
    assert_eq!(stream_row.http_status, Some(200));
    assert_eq!(stream_row.upstream_status, Some(200));
    assert_eq!(stream_row.retry_count, 0);
    assert!(stream_row.error_code.is_none());
}

#[tokio::test]
async fn last_used_at_updates_for_models_and_chat_but_not_invalid_keys() {
    let app = setup().await;
    let upstream_body = json!({
        "id": "chatcmpl-last-used",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
    });
    let mock = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 200,
            body: upstream_body,
            delay_ms: None,
            headers: HashMap::new(),
        },
        Action::ChatStream {
            chunks: vec![
                "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n".to_string(),
                "data: [DONE]\n\n".to_string(),
            ],
            delays_ms: Vec::new(),
            status: 200,
            include_usage_in_final: false,
            usage: None,
            break_after_chunks: None,
            error_event_after_chunks: None,
            hold_open_after_done_ms: None,
        },
    ]));
    let provider = add_provider(
        &app.core,
        &format!("{}/v1", mock.base_url),
        "sk-upstream-123456",
    )
    .await;
    let model = add_model(&app.core, &provider.id, "public-a", "upstream-a", true).await;
    let (active_key, active_id) =
        add_vkey(&app.core, "active", vec![model.id.clone()], true, None).await;
    let (disabled_key, disabled_id) =
        add_vkey(&app.core, "disabled", vec![model.id.clone()], false, None).await;
    let (expired_key, expired_id) = add_vkey(
        &app.core,
        "expired",
        vec![model.id.clone()],
        true,
        Some(1_000),
    )
    .await;

    async fn last_used(app: &TestApp, id: &str) -> Option<i64> {
        app.core
            .store()
            .get_virtual_key(id)
            .await
            .expect("get vkey")
            .and_then(|vkey| vkey.last_used_at)
    }
    async fn wait_last_used(app: &TestApp, id: &str, baseline: Option<i64>) -> Option<i64> {
        let started = std::time::Instant::now();
        while started.elapsed() < std::time::Duration::from_secs(2) {
            let current = last_used(app, id).await;
            if current != baseline && current.is_some() {
                return current;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        last_used(app, id).await
    }

    assert_eq!(last_used(&app, &active_id).await, None);
    assert_eq!(last_used(&app, &disabled_id).await, None);
    assert_eq!(last_used(&app, &expired_id).await, None);

    // Successful /v1/models updates last_used_at.
    let auth = format!("Bearer {active_key}");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", auth.as_str())],
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "models: {}",
        String::from_utf8_lossy(&bytes)
    );
    let after_models = wait_last_used(&app, &active_id, None)
        .await
        .expect("models success updates last_used_at");
    assert!(after_models > 0);

    // Disabled, expired and unknown keys fail auth and never update last_used_at.
    for key in [&disabled_key, &expired_key] {
        let auth = format!("Bearer {key}");
        let (status, _, _) = send(
            &app.router,
            "GET",
            "/v1/models",
            &[("authorization", auth.as_str())],
            None,
        )
        .await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    let (status, _, _) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", "Bearer rk-unknown-last-used-0000")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    // Barrier write ensures any queued fire-and-forget touch would have run.
    app.core
        .store()
        .touch_virtual_key("barrier", 0)
        .await
        .expect("barrier");
    assert_eq!(last_used(&app, &disabled_id).await, None);
    assert_eq!(last_used(&app, &expired_id).await, None);

    // Successful non-stream chat updates last_used_at through the usage writer.
    app.core
        .store()
        .touch_virtual_key(&active_id, 1)
        .await
        .expect("reset baseline");
    let (status, _, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "chat: {}",
        String::from_utf8_lossy(&bytes)
    );
    app.core.flush_usage().await;
    let after_chat = wait_last_used(&app, &active_id, Some(1))
        .await
        .expect("chat updates last_used_at");
    assert!(after_chat > 1);

    // Successful stream chat also updates last_used_at.
    app.core
        .store()
        .touch_virtual_key(&active_id, 1)
        .await
        .expect("reset baseline");
    let (status, _, bytes) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(json!({
            "model": "public-a",
            "stream": true,
            "messages": [{"role": "user", "content": "hello"}]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::OK,
        "stream: {}",
        String::from_utf8_lossy(&bytes)
    );
    app.core.flush_usage().await;
    let after_stream = wait_last_used(&app, &active_id, Some(1))
        .await
        .expect("stream updates last_used_at");
    assert!(after_stream > 1);
}

#[tokio::test]
async fn rotated_virtual_key_invalidates_old_key_and_keeps_log_identity() {
    let app = setup().await;
    let upstream_body = json!({
        "id": "chatcmpl-rotate",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 4, "completion_tokens": 2, "total_tokens": 6}
    });
    let mock = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 200,
            body: upstream_body.clone(),
            delay_ms: None,
            headers: HashMap::new(),
        },
        Action::ChatNonStream {
            status: 200,
            body: upstream_body,
            delay_ms: None,
            headers: HashMap::new(),
        },
    ]));
    let provider = add_provider(
        &app.core,
        &format!("{}/v1", mock.base_url),
        "sk-upstream-123456",
    )
    .await;
    let model = add_model(&app.core, &provider.id, "public-a", "upstream-a", true).await;
    let (old_key, vk_id) = add_vkey(
        &app.core,
        "rotate-client",
        vec![model.id.clone()],
        true,
        None,
    )
    .await;
    let admin = AdminService::new(app.core.clone());

    let old_auth = format!("Bearer {old_key}");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", old_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parse_json(&bytes);
    assert_eq!(
        body["data"].as_array().expect("models").len(),
        1,
        "old key lists allowed models before rotate"
    );

    let (status, headers, _) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", old_auth.as_str())],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let old_chat_id = header_value(&headers, "x-request-id")
        .expect("old chat request id")
        .to_string();

    let rotated = admin.rotate_virtual_key(&vk_id).await.expect("rotate");
    let new_key = rotated.key.clone();
    assert_ne!(new_key, old_key);

    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", old_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "invalid_api_key");
    assert_eq!(body["error"]["type"], "invalid_request_error");

    let new_auth = format!("Bearer {new_key}");
    let (status, _, bytes) = send(
        &app.router,
        "GET",
        "/v1/models",
        &[("authorization", new_auth.as_str())],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let body = parse_json(&bytes);
    assert_eq!(body["data"][0]["id"], "mock-provider/public-a");

    let (status, headers, _) = send(
        &app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", new_auth.as_str())],
        Some(chat_body("public-a")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_chat_id = header_value(&headers, "x-request-id")
        .expect("new chat request id")
        .to_string();
    assert_eq!(mock.request_count(), 2);

    app.core.flush_usage().await;
    let rows = app
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert_eq!(rows.len(), 3);
    for request_id in [&old_chat_id, &new_chat_id] {
        let row = rows
            .iter()
            .find(|row| row.id == *request_id)
            .unwrap_or_else(|| panic!("missing chat row {request_id}"));
        assert_eq!(row.outcome.as_str(), "success");
        assert_eq!(row.http_status, Some(200));
        assert_eq!(row.virtual_key_id.as_deref(), Some(vk_id.as_str()));
        assert_eq!(row.virtual_key_name.as_deref(), Some("rotate-client"));
    }
    let rejected = rows
        .iter()
        .find(|row| row.http_status == Some(401))
        .expect("401 row");
    assert_eq!(rejected.endpoint, "/v1/models");
    assert_eq!(rejected.outcome.as_str(), "error");
    assert_eq!(rejected.error_code.as_deref(), Some("invalid_api_key"));
    assert!(rejected.virtual_key_id.is_none());
}
