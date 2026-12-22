//! HTTP end-to-end regressions for stream settlement at `[DONE]`.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use futures_util::StreamExt;
use relay_core::admin::AdminService;
use relay_core::domain::KeyStrategy;
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;

const DONE: &str = "data: [DONE]\n\n";

struct Fixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
    token: String,
    vkey: String,
}

fn content_chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": text}}]})
    )
}

async fn setup(mock_base_url: &str) -> Fixture {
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

    let key = "sk-http-settlement-upstream-1234";
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: mock_base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms: 5000,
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
            name: "http-client".to_string(),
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
    Fixture {
        _dir: dir,
        core,
        token,
        vkey,
    }
}

async fn start_server(fx: &Fixture) -> (SocketAddr, tokio::task::JoinHandle<std::io::Result<()>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let router = build_router(fx.core.clone(), HttpCfg::default());
    let shutdown = fx.core.shutdown_token();
    let task = tokio::spawn(serve(listener, router, shutdown));
    (addr, task)
}

async fn stop_server(fx: &Fixture, task: tokio::task::JoinHandle<std::io::Result<()>>) {
    fx.core.shutdown().await;
    tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("server stops")
        .expect("join server")
        .expect("serve result");
}

async fn admin_get(client: &reqwest::Client, addr: SocketAddr, token: &str, path: &str) -> Value {
    let response = client
        .get(format!("http://{addr}{path}"))
        .header("authorization", format!("Bearer {token}"))
        .send()
        .await
        .expect("admin get send");
    assert_eq!(response.status().as_u16(), 200, "GET {path}");
    response.json::<Value>().await.expect("admin get json")
}

#[tokio::test]
async fn http_stream_done_with_upstream_held_open_records_success_in_logs_and_stats() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec![content_chunk("hello")],
        delays_ms: Vec::new(),
        status: 200,
        include_usage_in_final: true,
        usage: Some(json!({
            "prompt_tokens": 12,
            "completion_tokens": 34,
            "total_tokens": 46,
            "prompt_tokens_details": {"cached_tokens": 5},
            "completion_tokens_details": {"reasoning_tokens": 7}
        })),
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: Some(0),
    }]));
    let fx = setup(&format!("{}/v1", mock.base_url)).await;
    let (addr, task) = start_server(&fx).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .header("authorization", format!("Bearer {}", fx.vkey))
        .header("x-request-id", "req-http-done")
        .json(&json!({
            "model": "public-chat",
            "stream": true,
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .send()
        .await
        .expect("chat send");
    assert_eq!(response.status().as_u16(), 200);
    let mut stream = response.bytes_stream();
    let mut received = Vec::new();
    while !received.ends_with(DONE.as_bytes()) {
        let chunk = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("chunk before timeout")
            .expect("stream item")
            .expect("chunk");
        received.extend_from_slice(&chunk);
    }
    assert!(String::from_utf8_lossy(&received).contains("\"usage\""));
    drop(stream);

    fx.core.flush_usage().await;

    let logs = admin_get(&client, addr, &fx.token, "/api/logs?limit=50").await;
    let items = logs["items"].as_array().expect("items array");
    let matching: Vec<&Value> = items
        .iter()
        .filter(|item| item["id"].as_str() == Some("req-http-done"))
        .collect();
    assert_eq!(matching.len(), 1);
    let item = matching[0];
    assert_eq!(item["outcome"], "success");
    assert!(item["error_code"].is_null());
    assert!(item["error_message"].is_null());
    assert_eq!(item["usage_source"], "upstream");
    assert_eq!(item["input_tokens"], 12);
    assert_eq!(item["output_tokens"], 34);
    assert_eq!(item["cache_read_tokens"], 5);
    assert_eq!(item["reasoning_tokens"], 7);
    let hit_rate = item["cache_hit_rate"]
        .as_f64()
        .expect("cache_hit_rate number");
    assert!((hit_rate - 5.0 / 12.0).abs() < 1e-9);
    assert!(
        item["output_tps"].is_null()
            || item["output_tps"].as_f64().expect("output_tps number") > 0.0,
        "output_tps must be positive or null when timing is unavailable"
    );
    assert!(
        items
            .iter()
            .all(|item| item["outcome"].as_str() != Some("client_abort")),
        "no client_abort row should be recorded"
    );

    let to = relay_core::now_ms() + 60_000;
    let stats = admin_get(
        &client,
        addr,
        &fx.token,
        &format!("/api/stats/overview?from=0&to={to}&bucket=1m"),
    )
    .await;
    let points = stats.as_array().expect("overview array");
    let sum = |field: &str| -> i64 {
        points
            .iter()
            .map(|point| point[field].as_i64().unwrap_or(0))
            .sum()
    };
    assert_eq!(sum("request_count"), 1);
    assert_eq!(sum("success_count"), 1);
    assert_eq!(sum("error_count"), 0);

    stop_server(&fx, task).await;
}

#[tokio::test]
async fn http_stream_clean_eof_without_done_records_success() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec![content_chunk("no done marker")],
        delays_ms: Vec::new(),
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let fx = setup(&format!("{}/v1", mock.base_url)).await;
    let (addr, task) = start_server(&fx).await;

    let client = reqwest::Client::new();
    let response = client
        .post(format!("http://{addr}/v1/chat/completions"))
        .header("authorization", format!("Bearer {}", fx.vkey))
        .header("x-request-id", "req-http-eof")
        .json(&json!({
            "model": "public-chat",
            "stream": true,
            "messages": [{"role": "user", "content": "hello"}]
        }))
        .send()
        .await
        .expect("chat send");
    assert_eq!(response.status().as_u16(), 200);
    let body = response.bytes().await.expect("read body to EOF");
    let text = String::from_utf8_lossy(&body);
    assert!(text.contains("no done marker"));
    assert!(!text.contains("[DONE]"));

    fx.core.flush_usage().await;

    let logs = admin_get(&client, addr, &fx.token, "/api/logs?limit=50").await;
    let items = logs["items"].as_array().expect("items array");
    let matching: Vec<&Value> = items
        .iter()
        .filter(|item| item["id"].as_str() == Some("req-http-eof"))
        .collect();
    assert_eq!(matching.len(), 1);
    let item = matching[0];
    assert_eq!(item["outcome"], "success");
    assert!(item["error_code"].is_null());
    assert!(item["error_message"].is_null());
    assert_eq!(item["usage_source"], "estimate");
    assert!(item["input_tokens"].as_u64().expect("input_tokens") > 0);
    assert_eq!(item["cache_hit_rate"].as_f64(), Some(0.0));

    let to = relay_core::now_ms() + 60_000;
    let stats = admin_get(
        &client,
        addr,
        &fx.token,
        &format!("/api/stats/overview?from=0&to={to}&bucket=1m"),
    )
    .await;
    let points = stats.as_array().expect("overview array");
    let sum = |field: &str| -> i64 {
        points
            .iter()
            .map(|point| point[field].as_i64().unwrap_or(0))
            .sum()
    };
    assert_eq!(sum("request_count"), 1);
    assert_eq!(sum("success_count"), 1);
    assert_eq!(sum("error_count"), 0);

    stop_server(&fx, task).await;
}
