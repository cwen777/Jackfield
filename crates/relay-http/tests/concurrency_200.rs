use std::sync::Arc;
use std::time::{Duration, Instant};

use relay_core::domain::KeyStrategy;
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::requests::RequestQuery;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use relay_mock::{default_stream_bytes, MockServer, Script};
use rusqlite::Connection;
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;

const CONCURRENCY: usize = 200;
const CHUNKS: usize = 5;

struct RelayFixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
    base_url: String,
    vkey: String,
    shutdown: CancellationToken,
    serve_task: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl RelayFixture {
    async fn shutdown(self) {
        self.shutdown.cancel();
        let served = tokio::time::timeout(Duration::from_secs(5), self.serve_task)
            .await
            .expect("serve exits promptly")
            .expect("serve task joined");
        served.expect("serve io result");
        self.core.shutdown().await;
    }
}

async fn start_relay(mock_base_url: &str) -> RelayFixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    core.store()
        .set_setting("server.max_concurrency", &json!(256))
        .await
        .expect("set max concurrency");
    core.store()
        .set_setting("server.queue_timeout_ms", &json!(5000))
        .await
        .expect("set queue timeout");

    let key = "sk-concurrency-200-upstream-1234";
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
            name: "load-client".to_string(),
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
    core.reload_config().await.expect("reload config");

    let router = build_router(core.clone(), HttpCfg::default());
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay listener");
    let addr = listener.local_addr().expect("relay local addr");
    let shutdown = CancellationToken::new();
    let shutdown_for_serve = shutdown.clone();
    let serve_task = tokio::spawn(async move { serve(listener, router, shutdown_for_serve).await });

    RelayFixture {
        _dir: dir,
        core,
        base_url: format!("http://{addr}"),
        vkey,
        shutdown,
        serve_task,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_hundred_concurrent_streams_complete_byte_identically_and_record_usage() {
    let mock = MockServer::start(Script::default_stream(CHUNKS, 0, true));
    let mock_base_url = format!("{}/v1", mock.base_url);
    let relay = start_relay(&mock_base_url).await;

    let expected = default_stream_bytes(CHUNKS, true);
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(CONCURRENCY)
        .build()
        .expect("reqwest client");
    let url = format!("{}/v1/chat/completions", relay.base_url);
    let body = json!({
        "model": "public-chat",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    });

    let started = Instant::now();
    let mut tasks = Vec::with_capacity(CONCURRENCY);
    for _ in 0..CONCURRENCY {
        let client = client.clone();
        let url = url.clone();
        let vkey = relay.vkey.clone();
        let body = body.clone();
        let expected = expected.clone();
        tasks.push(tokio::spawn(async move {
            let response = client
                .post(&url)
                .header("authorization", format!("Bearer {vkey}"))
                .json(&body)
                .send()
                .await
                .expect("stream request");
            let status = response.status().as_u16();
            let bytes = response.bytes().await.expect("read full stream").to_vec();
            assert_eq!(status, 200);
            assert_eq!(bytes, expected);
        }));
    }
    let join_all = async {
        for task in tasks {
            task.await.expect("stream task panicked");
        }
    };
    tokio::time::timeout(Duration::from_secs(30), join_all)
        .await
        .expect("all 200 concurrent streams must complete within 30s");
    let elapsed = started.elapsed();
    println!(
        "200 concurrent streams completed in {:.3}s",
        elapsed.as_secs_f64()
    );

    assert_eq!(mock.request_count(), CONCURRENCY as u64);

    relay.core.flush_usage().await;
    assert_eq!(
        relay
            .core
            .store()
            .count_requests()
            .await
            .expect("count requests"),
        CONCURRENCY as i64
    );
    let rows = relay
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 200,
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert_eq!(rows.len(), CONCURRENCY);
    for row in &rows {
        assert_eq!(row.outcome.as_str(), "success");
        assert_eq!(row.usage_source.as_str(), "upstream");
        assert!(!row.usage.estimated);
        assert!(row.stream);
        assert_eq!(row.http_status, Some(200));
        assert_eq!(row.upstream_status, Some(200));
        assert_eq!(row.retry_count, 0);
        assert_eq!(row.usage.input_tokens, 5);
        assert_eq!(row.usage.output_tokens, 3);
        assert_eq!(row.usage.cache_read_tokens, 1);
        assert_eq!(row.usage.reasoning_tokens, 1);
    }
    assert_eq!(relay.core.proxy().usage_handle().dropped(), 0);

    let conn = Connection::open(relay.core.store().db_path()).expect("open sqlite");
    let (requests, successes, input, output, cache_read, reasoning): (
        i64,
        i64,
        i64,
        i64,
        i64,
        i64,
    ) = conn
        .query_row(
            "SELECT COALESCE(SUM(request_count), 0), COALESCE(SUM(success_count), 0),              COALESCE(SUM(input_tokens), 0), COALESCE(SUM(output_tokens), 0),              COALESCE(SUM(cache_read_tokens), 0), COALESCE(SUM(reasoning_tokens), 0)              FROM usage_rollup",
            [],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                ))
            },
        )
        .expect("rollup sums");
    let n = CONCURRENCY as i64;
    assert_eq!(requests, n);
    assert_eq!(successes, n);
    assert_eq!(input, 5 * n);
    assert_eq!(output, 3 * n);
    assert_eq!(cache_read, n);
    assert_eq!(reasoning, n);

    relay.shutdown().await;
}
