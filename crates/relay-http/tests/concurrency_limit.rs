use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::response::Response;
use axum::Router;
use relay_core::domain::KeyStrategy;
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

struct Fixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
    router: Router,
    vkey: String,
}

fn stream_body() -> Value {
    json!({
        "model": "public-chat",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    })
}

fn request(uri: &str, vkey: &str, body: Value) -> Request<Body> {
    Request::builder()
        .method("POST")
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {vkey}"))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body.to_string()))
        .expect("build request")
}

async fn fixture(mock_base_url: &str) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    core.store()
        .set_setting("server.max_concurrency", &json!(10))
        .await
        .expect("set max concurrency");
    core.store()
        .set_setting("server.queue_timeout_ms", &json!(100))
        .await
        .expect("set queue timeout");

    let key = "sk-limit-upstream-1234";
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: mock_base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms: 60_000,
                max_retries: 0,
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
    let model = core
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
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect("create model");
    let vkey = format!("rk-{}", uuid::Uuid::new_v4().simple());
    core.store()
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
    core.reload_config().await.expect("reload");
    let router = build_router(core.clone(), HttpCfg::default());
    Fixture {
        _dir: dir,
        core,
        router,
        vkey,
    }
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn eleventh_concurrent_request_gets_503_and_does_not_call_upstream() {
    let actions = (0..10)
        .map(|_| Action::Hang { hold_ms: 0 })
        .collect::<Vec<_>>();
    let mock = MockServer::start(Script::new(actions));
    let mock_base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&mock_base_url).await;

    let mut held: Vec<Response> = Vec::new();
    for _ in 0..10 {
        let response = fx
            .router
            .clone()
            .oneshot(request("/v1/chat/completions", &fx.vkey, stream_body()))
            .await
            .expect("holder request");
        assert_eq!(response.status(), StatusCode::OK);
        held.push(response);
    }
    assert_eq!(mock.request_count(), 10);

    let response = fx
        .router
        .clone()
        .oneshot(request("/v1/chat/completions", &fx.vkey, stream_body()))
        .await
        .expect("11th request");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read 11th body");
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(&bytes).expect("json error");
    assert_eq!(body["error"]["code"], "concurrency_limited");
    assert_eq!(body["error"]["type"], "server_error");
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("request id")
        .to_string();
    assert_eq!(
        header_value(&headers, "x-request-id"),
        Some(request_id.as_str())
    );
    assert_eq!(mock.request_count(), 10);

    fx.core.flush_usage().await;
    let row = fx
        .core
        .store()
        .get_request(&request_id)
        .await
        .expect("get request")
        .expect("503 row");
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(503));
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.error_code.as_deref(), Some("concurrency_limited"));
    assert_eq!(row.public_model.as_deref(), Some("public-chat"));

    drop(held);
}
