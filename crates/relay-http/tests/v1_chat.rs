use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::domain::{KeyStrategy, ModelCatalogEntry, ModelSource, Provider, ProviderKey};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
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

struct Fixture {
    app: TestApp,
    provider: Provider,
    keys: Vec<ProviderKey>,
    model: ModelCatalogEntry,
    vkey: String,
}

fn chat_action(status: u16, body: Value) -> Action {
    Action::ChatNonStream {
        status,
        body,
        delay_ms: None,
        headers: HashMap::new(),
    }
}

fn error_body(message: &str) -> Value {
    json!({"error": {"message": message, "type": "invalid_request_error", "code": "x"}})
}

async fn fixture(
    base_url: &str,
    key_plaintexts: &[&str],
    strategy: KeyStrategy,
    timeout_ms: i64,
    max_retries: i64,
) -> Fixture {
    let app = setup().await;
    let mut new_keys = Vec::new();
    for (index, key) in key_plaintexts.iter().enumerate() {
        let sealed = app.core.seal_provider_key(key).expect("seal");
        new_keys.push(NewProviderKey {
            label: format!("key-{index}"),
            sealed_key: sealed,
            key_hint: redact::hint(key),
            weight: 1,
            enabled: true,
        });
    }
    let (provider, keys) = app
        .core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: strategy,
                timeout_ms,
                max_retries,
                max_concurrency: None,
                proxy_mode: relay_core::domain::ProxyMode::Direct,
                proxy_url: None,
                proxy_username: None,
                proxy_password_sealed: None,
            },
            new_keys,
        )
        .await
        .expect("create provider");
    let model = app
        .core
        .store()
        .create_model(NewModel {
            public_name: "public-chat".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "upstream-chat".to_string(),
            enabled: true,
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
    let vkey = format!("rk-{}", uuid::Uuid::new_v4().simple());
    app.core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "client".to_string(),
            key_prefix: vkey[..11].to_string(),
            key_hash: sha256_hex(&vkey),
            key_hint: redact::hint(&vkey),
            enabled: true,
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    app.core.reload_config().await.expect("reload");
    Fixture {
        app,
        provider,
        keys,
        model,
        vkey,
    }
}

fn chat_body(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}]
    })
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

async fn post_chat(fx: &Fixture, body: Value) -> (StatusCode, HeaderMap, Vec<u8>) {
    let auth = format!("Bearer {}", fx.vkey);
    send(
        &fx.app.router,
        "POST",
        "/v1/chat/completions",
        &[("authorization", auth.as_str())],
        Some(body),
    )
    .await
}

async fn fetch_row(fx: &Fixture, id: &str) -> relay_core::domain::RequestRecord {
    fx.app.core.flush_usage().await;
    fx.app
        .core
        .store()
        .get_request(id)
        .await
        .expect("get request")
        .unwrap_or_else(|| panic!("request row {id} missing"))
}

#[tokio::test]
async fn nonstream_chat_success_returns_mock_body_and_records_usage() {
    let upstream_body = json!({
        "id": "chatcmpl-http-1",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "hello back"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 9,
            "completion_tokens": 11,
            "total_tokens": 20,
            "prompt_tokens_details": {"cached_tokens": 2},
            "completion_tokens_details": {"reasoning_tokens": 3}
        }
    });
    let mock = MockServer::start(Script::new(vec![chat_action(200, upstream_body.clone())]));
    let base_url = format!("{}/v1", mock.base_url);
    let key = "sk-http-upstream-1234";
    let fx = fixture(&base_url, &[key], KeyStrategy::RoundRobin, 5000, 2).await;

    let (status, headers, bytes) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_value(&headers, "content-type"),
        Some("application/json")
    );
    let request_id = header_value(&headers, "x-request-id")
        .expect("x-request-id header")
        .to_string();
    assert!(!request_id.is_empty());
    assert_eq!(parse_json(&bytes), upstream_body);
    assert_eq!(mock.request_count(), 1);
    let recorded = mock.last_request().expect("recorded request");
    assert_eq!(recorded.path, "/v1/chat/completions");
    assert_eq!(recorded.body["model"], "upstream-chat");
    assert_eq!(
        recorded.headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {key}").as_str())
    );

    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.http_status, Some(200));
    assert_eq!(row.upstream_status, Some(200));
    assert_eq!(row.usage_source.as_str(), "upstream");
    assert!(!row.usage.estimated);
    assert_eq!(row.usage.input_tokens, 9);
    assert_eq!(row.usage.output_tokens, 11);
    assert_eq!(row.usage.cache_read_tokens, 2);
    assert_eq!(row.usage.reasoning_tokens, 3);
    assert_eq!(row.public_model.as_deref(), Some("public-chat"));
    assert_eq!(row.upstream_model.as_deref(), Some("upstream-chat"));
    assert_eq!(row.provider_id.as_deref(), Some(fx.provider.id.as_str()));
    assert_eq!(row.model_id.as_deref(), Some(fx.model.id.as_str()));
    assert!(row.virtual_key_id.is_some());
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(
        row.retry_chain[0].key_id.as_deref(),
        Some(fx.keys[0].id.as_str())
    );
}

#[tokio::test]
async fn custom_request_id_is_echoed_and_stored() {
    let upstream_body = json!({
        "id": "chatcmpl-fixed",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    });
    let mock = MockServer::start(Script::new(vec![chat_action(200, upstream_body)]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-fixed-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;
    let auth = format!("Bearer {}", fx.vkey);
    let (status, headers, _) = send(
        &fx.app.router,
        "POST",
        "/v1/chat/completions",
        &[
            ("authorization", auth.as_str()),
            ("x-request-id", "fixed-id-1"),
        ],
        Some(chat_body("public-chat")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(header_value(&headers, "x-request-id"), Some("fixed-id-1"));
    let row = fetch_row(&fx, "fixed-id-1").await;
    assert_eq!(row.id, "fixed-id-1");
    assert_eq!(row.outcome.as_str(), "success");
}

#[tokio::test]
async fn retry_500_then_success_over_http() {
    let ok_body = json!({
        "id": "chatcmpl-retry-http",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}
    });
    let mock = MockServer::start(Script::new(vec![
        chat_action(500, error_body("boom")),
        chat_action(200, ok_body),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-retry-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let (status, headers, _) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mock.request_count(), 2);
    let request_id = header_value(&headers, "x-request-id")
        .expect("request id header")
        .to_string();
    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 1);
    assert_eq!(row.retry_chain.len(), 2);
    assert_eq!(row.retry_chain[0].status, Some(500));
    assert_eq!(row.retry_chain[1].status, Some(200));
}

#[tokio::test]
async fn rate_limit_exhausted_returns_429_envelope() {
    let mock = MockServer::start(Script::new(vec![
        chat_action(429, error_body("slow down")),
        chat_action(429, error_body("slow down")),
        chat_action(429, error_body("slow down")),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-429-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let (status, headers, bytes) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "upstream_rate_limited");
    assert_eq!(body["error"]["type"], "rate_limit_error");
    assert!(body["error"]["message"].is_string());
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(request_id.as_str())
    );
    assert_eq!(mock.request_count(), 3);

    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(429));
    assert_eq!(row.upstream_status, Some(429));
    assert_eq!(row.retry_count, 2);
    assert_eq!(row.error_code.as_deref(), Some("upstream_rate_limited"));
    assert_eq!(row.retry_chain.len(), 3);
}

#[tokio::test]
async fn auth_failure_retries_second_key_over_http() {
    let ok_body = json!({
        "id": "chatcmpl-key2",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    });
    let mock = MockServer::start(Script::new(vec![
        chat_action(401, error_body("bad key")),
        chat_action(200, ok_body),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let key_a = "sk-http-key-aaaa-1234";
    let key_b = "sk-http-key-bbbb-5678";
    let fx = fixture(&base_url, &[key_a, key_b], KeyStrategy::RoundRobin, 5000, 2).await;
    let cfg = fx.app.core.config();
    let ordered = &cfg.providers[&fx.provider.id].keys;
    assert_eq!(ordered.len(), 2);
    let (first_key, second_key) = if ordered[0].key_hint == redact::hint(key_a) {
        (key_a, key_b)
    } else {
        (key_b, key_a)
    };

    let (status, headers, _) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(mock.request_count(), 2);
    let recorded = mock.recorded_requests();
    assert_eq!(
        recorded[0].headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {first_key}").as_str())
    );
    assert_eq!(
        recorded[1].headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {second_key}").as_str())
    );
    let request_id = header_value(&headers, "x-request-id")
        .expect("request id")
        .to_string();
    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 1);
    assert_eq!(row.retry_chain.len(), 2);
    assert_eq!(row.retry_chain[0].status, Some(401));
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_auth_failed")
    );
    let chain_json = serde_json::to_string(&row.retry_chain).expect("chain json");
    assert!(!chain_json.contains(key_a));
    assert!(!chain_json.contains(key_b));
}

#[tokio::test]
async fn single_key_auth_failure_returns_502_envelope() {
    let mock = MockServer::start(Script::new(vec![chat_action(401, error_body("bad key"))]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-single-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let (status, headers, bytes) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "upstream_auth_failed");
    assert_eq!(body["error"]["type"], "server_error");
    assert!(!body["error"]["message"]
        .as_str()
        .unwrap_or("")
        .contains("bad key"));
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(request_id.as_str())
    );
    assert_eq!(mock.request_count(), 1);

    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(502));
    assert_eq!(row.upstream_status, Some(401));
    assert_eq!(row.error_code.as_deref(), Some("upstream_auth_failed"));
    assert_eq!(row.retry_chain.len(), 1);
}

#[tokio::test]
async fn upstream_400_body_is_passed_through_unmodified() {
    let upstream_body = error_body("bad param");
    let mock = MockServer::start(Script::new(vec![chat_action(400, upstream_body.clone())]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-400-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let (status, headers, bytes) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let parsed = parse_json(&bytes);
    assert_eq!(parsed, upstream_body);
    assert!(parsed["error"].get("request_id").is_none());
    let request_id = header_value(&headers, "x-request-id")
        .expect("x-request-id header must still be set")
        .to_string();
    assert_eq!(mock.request_count(), 1);

    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(400));
    assert_eq!(row.upstream_status, Some(400));
    assert_eq!(row.error_code.as_deref(), Some("upstream_4xx"));
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(row.error_message.as_deref(), Some("bad param"));
}

#[tokio::test]
async fn missing_usage_estimates_over_http() {
    let body_without_usage = json!({
        "id": "chatcmpl-est",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "mock response"}
        }]
    });
    let mock = MockServer::start(Script::new(vec![chat_action(200, body_without_usage)]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-est-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let (status, headers, _) = post_chat(&fx, chat_body("public-chat")).await;
    assert_eq!(status, StatusCode::OK);
    let request_id = header_value(&headers, "x-request-id")
        .expect("request id")
        .to_string();
    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.usage_source.as_str(), "estimate");
    assert!(row.usage.estimated);
    assert!(row.usage.input_tokens > 0);
    assert!(row.usage.output_tokens > 0);
}

#[tokio::test]
async fn timeout_returns_504_envelope_and_timeout_outcome() {
    let mock = MockServer::start(Script::new(vec![Action::SlowHeaders { delay_ms: 600 }]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-http-timeout-1234"],
        KeyStrategy::RoundRobin,
        300,
        0,
    )
    .await;

    let started = Instant::now();
    let (status, headers, bytes) = post_chat(&fx, chat_body("public-chat")).await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
    let body = parse_json(&bytes);
    assert_eq!(body["error"]["code"], "upstream_timeout");
    assert_eq!(body["error"]["type"], "server_error");
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(request_id.as_str())
    );
    assert!(elapsed >= Duration::from_millis(250));
    assert!(elapsed < Duration::from_secs(3));
    assert_eq!(mock.request_count(), 1);

    let row = fetch_row(&fx, &request_id).await;
    assert_eq!(row.outcome.as_str(), "timeout");
    assert_eq!(row.http_status, Some(504));
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.error_code.as_deref(), Some("upstream_timeout"));
    assert_eq!(row.retry_count, 0);
}
