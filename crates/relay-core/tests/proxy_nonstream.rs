use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use relay_core::config::RelayConfig;
use relay_core::domain::{KeyStrategy, ModelCatalogEntry, ModelSource, Provider, ProviderKey};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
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
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));

    let mut new_keys = Vec::new();
    for (index, key) in key_plaintexts.iter().enumerate() {
        let sealed = core.seal_provider_key(key).expect("seal");
        new_keys.push(NewProviderKey {
            label: format!("key-{index}"),
            sealed_key: sealed,
            key_hint: redact::hint(key),
            weight: 1,
            enabled: true,
        });
    }
    let (provider, keys) = core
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
    let model = core
        .store()
        .create_model(NewModel {
            public_name: "public-model".to_string(),
            provider_id: provider.id.clone(),
            upstream_name: "upstream-model".to_string(),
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
    let vkey_plaintext = format!("rk-{}", uuid::Uuid::new_v4().simple());
    core.store()
        .create_virtual_key(NewVirtualKey {
            name: "client".to_string(),
            key_prefix: vkey_plaintext[..11].to_string(),
            key_hash: sha256_hex(&vkey_plaintext),
            key_hint: redact::hint(&vkey_plaintext),
            enabled: true,
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create vkey");
    core.reload_config().await.expect("reload config");
    Fixture {
        _dir: dir,
        core,
        provider,
        keys,
        model,
        vkey: vkey_plaintext,
    }
}

fn request_body(model: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize body")
}

fn json_body(model: &str) -> Value {
    serde_json::from_slice(&request_body(model)).expect("body json")
}

fn auth_header(fx: &Fixture) -> String {
    format!("Bearer {}", fx.vkey)
}

async fn fetch_row(fx: &Fixture, id: &str) -> relay_core::domain::RequestRecord {
    fx.core.flush_usage().await;
    fx.core
        .store()
        .get_request(id)
        .await
        .expect("get request")
        .unwrap_or_else(|| panic!("request row {id} missing"))
}

fn snapshot(fx: &Fixture) -> Arc<RelayConfig> {
    fx.core.config()
}

#[tokio::test]
async fn nonstream_success_uses_upstream_usage_and_rewrites_request() {
    let upstream_body = json!({
        "id": "chatcmpl-1",
        "object": "chat.completion",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "hello back"},
            "finish_reason": "stop"
        }],
        "usage": {
            "prompt_tokens": 12,
            "completion_tokens": 34,
            "total_tokens": 46,
            "prompt_tokens_details": {"cached_tokens": 5},
            "completion_tokens_details": {"reasoning_tokens": 7}
        }
    });
    let mock = MockServer::start(Script::new(vec![chat_action(200, upstream_body.clone())]));
    let base_url = format!("{}/v1", mock.base_url);
    let key = "sk-upstream-one-123456";
    let fx = fixture(&base_url, &[key], KeyStrategy::RoundRobin, 5000, 2).await;

    let started_at = relay_core::now_ms();
    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-success",
            started_at,
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect("success");

    assert_eq!(response.status, 200);
    let parsed: Value = serde_json::from_slice(&response.body).expect("response json");
    assert_eq!(parsed, upstream_body);
    assert_eq!(mock.request_count(), 1);
    let recorded = mock.last_request().expect("recorded request");
    assert_eq!(recorded.path, "/v1/chat/completions");
    assert_eq!(recorded.body["model"], "upstream-model");
    assert_eq!(
        recorded.headers.get("authorization").map(String::as_str),
        Some(format!("Bearer {key}").as_str())
    );

    let row = fetch_row(&fx, "req-success").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.http_status, Some(200));
    assert_eq!(row.upstream_status, Some(200));
    assert_eq!(row.usage_source.as_str(), "upstream");
    assert!(!row.usage.estimated);
    assert_eq!(row.usage.input_tokens, 12);
    assert_eq!(row.usage.output_tokens, 34);
    assert_eq!(row.usage.cache_read_tokens, 5);
    assert_eq!(row.usage.cache_write_tokens, 0);
    assert_eq!(row.usage.reasoning_tokens, 7);
    assert_eq!(row.provider_id.as_deref(), Some(fx.provider.id.as_str()));
    assert_eq!(row.model_id.as_deref(), Some(fx.model.id.as_str()));
    assert_eq!(row.public_model.as_deref(), Some("public-model"));
    assert_eq!(row.upstream_model.as_deref(), Some("upstream-model"));
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(row.retry_chain[0].status, Some(200));
    assert_eq!(row.retry_chain[0].key_hint, redact::hint(key));
    assert_eq!(
        row.retry_chain[0].key_id.as_deref(),
        Some(fx.keys[0].id.as_str())
    );
    assert!(row.error_code.is_none());
}

#[tokio::test]
async fn retry_500_then_success_records_chain() {
    let upstream_body = json!({
        "id": "chatcmpl-2",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
    });
    let mock = MockServer::start(Script::new(vec![
        chat_action(500, error_body("boom")),
        chat_action(200, upstream_body.clone()),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let key = "sk-upstream-two-123456";
    let fx = fixture(&base_url, &[key], KeyStrategy::RoundRobin, 5000, 2).await;

    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-retry-500",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect("eventual success");
    assert_eq!(response.status, 200);
    assert_eq!(mock.request_count(), 2);

    let row = fetch_row(&fx, "req-retry-500").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 1);
    assert_eq!(row.retry_chain.len(), 2);
    assert_eq!(row.retry_chain[0].attempt, 1);
    assert_eq!(row.retry_chain[0].status, Some(500));
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_error")
    );
    assert_eq!(row.retry_chain[1].attempt, 2);
    assert_eq!(row.retry_chain[1].status, Some(200));
    assert_eq!(row.upstream_status, Some(200));
    let chain_json = serde_json::to_string(&row.retry_chain).expect("serialize chain");
    assert!(!chain_json.contains(key));
    assert!(chain_json.contains(&redact::hint(key)));
}

#[tokio::test]
async fn rate_limit_exhausts_retries_and_maps_429() {
    let mock = MockServer::start(Script::new(vec![
        chat_action(429, error_body("slow down")),
        chat_action(429, error_body("slow down")),
        chat_action(429, error_body("slow down")),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-upstream-three-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-429",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect_err("rate limited");
    assert_eq!(err.status, 429);
    assert_eq!(err.code, "upstream_rate_limited");
    assert_eq!(mock.request_count(), 3);

    let row = fetch_row(&fx, "req-429").await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(429));
    assert_eq!(row.upstream_status, Some(429));
    assert_eq!(row.retry_count, 2);
    assert_eq!(row.error_code.as_deref(), Some("upstream_rate_limited"));
    assert_eq!(row.retry_chain.len(), 3);
    assert!(row
        .retry_chain
        .iter()
        .all(|attempt| attempt.status == Some(429)));
}

#[tokio::test]
async fn auth_failure_cools_key_and_retries_next_key() {
    let ok_body = json!({
        "id": "chatcmpl-auth-ok",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
        "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
    });
    let mock = MockServer::start(Script::new(vec![
        chat_action(401, error_body("bad key")),
        chat_action(200, ok_body.clone()),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let key_a = "sk-key-aaaa-1234";
    let key_b = "sk-key-bbbb-5678";
    let fx = fixture(&base_url, &[key_a, key_b], KeyStrategy::RoundRobin, 5000, 2).await;

    // Determine which configured key the round-robin cursor picks first.
    let cfg = snapshot(&fx);
    let ordered_keys = &cfg.providers[&fx.provider.id].keys;
    assert_eq!(ordered_keys.len(), 2);
    let hint_first = ordered_keys[0].key_hint.clone();
    let (first_key, second_key) = if hint_first == redact::hint(key_a) {
        (key_a, key_b)
    } else {
        (key_b, key_a)
    };
    let first_key_id = ordered_keys[0].id.clone();

    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-auth-failover",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect("second key succeeds");
    assert_eq!(response.status, 200);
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

    let runtime = cfg
        .key_runtime
        .get(&fx.provider.id)
        .expect("provider runtime");
    let health = runtime.health(&first_key_id);
    assert!(health.cooldown_until > relay_core::now_ms());
    assert_eq!(health.last_error_code, Some(401));

    let row = fetch_row(&fx, "req-auth-failover").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 1);
    assert_eq!(row.retry_chain.len(), 2);
    assert_eq!(row.retry_chain[0].status, Some(401));
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_auth_failed")
    );
    assert_eq!(row.retry_chain[1].status, Some(200));
    let chain_json = serde_json::to_string(&row.retry_chain).expect("chain json");
    assert!(!chain_json.contains(key_a));
    assert!(!chain_json.contains(key_b));
}

#[tokio::test]
async fn auth_failure_with_single_key_maps_to_502() {
    let mock = MockServer::start(Script::new(vec![chat_action(401, error_body("bad key"))]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-single-key-123456"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-auth-single",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect_err("single key fails");
    assert_eq!(err.status, 502);
    assert_eq!(err.code, "upstream_auth_failed");
    assert_eq!(mock.request_count(), 1);
    assert!(!err.message.contains("bad key"));

    let row = fetch_row(&fx, "req-auth-single").await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(502));
    assert_eq!(row.upstream_status, Some(401));
    assert_eq!(row.error_code.as_deref(), Some("upstream_auth_failed"));
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(row.retry_chain[0].status, Some(401));
}

#[tokio::test]
async fn upstream_400_is_passed_through_raw_and_not_retried() {
    let upstream_body = error_body("bad param");
    let mock = MockServer::start(Script::new(vec![chat_action(400, upstream_body.clone())]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-upstream-400-123456"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-400",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect("400 is passed through as a response");
    assert_eq!(response.status, 400);
    let parsed: Value = serde_json::from_slice(&response.body).expect("body json");
    assert_eq!(parsed, upstream_body);
    assert_eq!(mock.request_count(), 1);

    let row = fetch_row(&fx, "req-400").await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(400));
    assert_eq!(row.upstream_status, Some(400));
    assert_eq!(row.error_code.as_deref(), Some("upstream_4xx"));
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(row.retry_chain[0].status, Some(400));
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_4xx")
    );
    assert_eq!(row.error_message.as_deref(), Some("bad param"));
}

#[tokio::test]
async fn missing_usage_falls_back_to_estimate() {
    let body_without_usage = json!({
        "id": "chatcmpl-no-usage",
        "choices": [{
            "index": 0,
            "message": {"role": "assistant", "content": "mock response"}
        }]
    });
    let mock = MockServer::start(Script::new(vec![chat_action(200, body_without_usage)]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-upstream-estimate-1234"],
        KeyStrategy::RoundRobin,
        5000,
        2,
    )
    .await;

    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-estimate",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect("success");
    assert_eq!(response.status, 200);

    let row = fetch_row(&fx, "req-estimate").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.usage_source.as_str(), "estimate");
    assert!(row.usage.estimated);
    assert!(row.usage.input_tokens > 0);
    assert!(row.usage.output_tokens > 0);
}

#[tokio::test]
async fn slow_headers_timeout_maps_504_and_outcome_timeout() {
    let mock = MockServer::start(Script::new(vec![Action::SlowHeaders { delay_ms: 600 }]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(
        &base_url,
        &["sk-upstream-timeout-1234"],
        KeyStrategy::RoundRobin,
        300,
        0,
    )
    .await;

    let started = Instant::now();
    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-timeout",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect_err("timeout");
    let elapsed = started.elapsed();
    assert_eq!(err.status, 504);
    assert_eq!(err.code, "upstream_timeout");
    assert!(elapsed >= Duration::from_millis(250));
    assert!(elapsed < Duration::from_secs(3));
    assert_eq!(mock.request_count(), 1);

    let row = fetch_row(&fx, "req-timeout").await;
    assert_eq!(row.outcome.as_str(), "timeout");
    assert_eq!(row.http_status, Some(504));
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.error_code.as_deref(), Some("upstream_timeout"));
    assert_eq!(row.retry_chain.len(), 1);
    assert_eq!(row.retry_chain[0].status, None);
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_timeout")
    );
}

#[tokio::test]
async fn connect_error_maps_to_502_upstream_connect_error() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind temp port");
    let addr = listener.local_addr().expect("local addr");
    drop(listener);
    let base_url = format!("http://{addr}/v1");
    let fx = fixture(
        &base_url,
        &["sk-upstream-connect-1234"],
        KeyStrategy::RoundRobin,
        5000,
        0,
    )
    .await;

    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-connect",
            relay_core::now_ms(),
            Some(&auth_header(&fx)),
            &request_body("public-model"),
        )
        .await
        .expect_err("connect failure");
    assert_eq!(err.status, 502);
    assert_eq!(err.code, "upstream_connect_error");

    let row = fetch_row(&fx, "req-connect").await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.http_status, Some(502));
    assert_eq!(row.error_code.as_deref(), Some("upstream_connect_error"));
    assert_eq!(row.upstream_status, None);
}

#[tokio::test]
async fn request_json_body_helper_is_valid() {
    let body = json_body("public-model");
    assert_eq!(body["model"], "public-model");
}
