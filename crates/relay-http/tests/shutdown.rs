use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use relay_core::domain::{KeyStrategy, RequestRecord};
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::store::Store;
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use relay_mock::{Action, MockServer, Script};
use serde_json::json;
use tempfile::TempDir;
use tokio::net::TcpListener;

struct Fixture {
    dir: TempDir,
    core: Arc<RelayCore>,
    vkey: String,
}

async fn setup(mock_base_url: &str) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let key = "sk-shutdown-upstream-1234";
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
    Fixture { dir, core, vkey }
}

#[tokio::test]
async fn graceful_shutdown_ends_streams_returns_and_flushes_cancelled_rows() {
    let actions = (0..5)
        .map(|_| Action::Hang { hold_ms: 0 })
        .collect::<Vec<_>>();
    let mock = MockServer::start(Script::new(actions));
    let mock_base_url = format!("{}/v1", mock.base_url);
    let fx = setup(&mock_base_url).await;

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("addr");
    let router = build_router(fx.core.clone(), HttpCfg::default());
    let token = fx.core.shutdown_token();
    let serve_task = tokio::spawn(serve(listener, router, token));

    let client = reqwest::Client::new();
    let (started_tx, mut started_rx) = tokio::sync::mpsc::channel::<()>(5);
    let mut client_tasks = Vec::new();
    for _ in 0..5 {
        let client = client.clone();
        let url = format!("http://{addr}/v1/chat/completions");
        let auth = format!("Bearer {}", fx.vkey);
        let tx = started_tx.clone();
        client_tasks.push(tokio::spawn(async move {
            let response = client
                .post(&url)
                .header("authorization", auth)
                .json(&json!({
                    "model": "public-chat",
                    "stream": true,
                    "messages": [{"role": "user", "content": "hi"}]
                }))
                .send()
                .await
                .expect("client send");
            assert_eq!(response.status().as_u16(), 200);
            tx.send(()).await.expect("notify started");
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                if chunk.is_err() {
                    break;
                }
            }
        }));
    }
    for _ in 0..5 {
        tokio::time::timeout(Duration::from_secs(3), started_rx.recv())
            .await
            .expect("stream starts within timeout")
            .expect("started notification");
    }

    let started = Instant::now();
    fx.core.shutdown_token().cancel();
    tokio::time::timeout(Duration::from_secs(2), serve_task)
        .await
        .expect("serve returns within 2s")
        .expect("join serve")
        .expect("serve result");
    assert!(
        started.elapsed() <= Duration::from_secs(2),
        "shutdown took {:?}",
        started.elapsed()
    );
    for task in client_tasks {
        tokio::time::timeout(Duration::from_secs(2), task)
            .await
            .expect("client task ends")
            .expect("join client");
    }

    fx.core.shutdown().await;

    let rows = fx
        .core
        .store()
        .list_requests(Default::default())
        .await
        .expect("list requests");
    assert_eq!(rows.len(), 5);
    for row in &rows {
        assert_eq!(row.outcome.as_str(), "cancelled_shutdown");
        assert!(row.finished_at.is_some());
        assert!(row.stream);
    }

    let handle = fx.core.proxy().usage_handle().clone();
    let before = handle.dropped();
    handle.submit(RequestRecord::new("late-http", relay_core::now_ms()));
    assert_eq!(handle.dropped(), before + 1);

    let reopened = Store::open(fx.dir.path()).expect("reopen store");
    assert_eq!(
        reopened.integrity_check().await.expect("integrity_check"),
        "ok"
    );
    let _ = reopened.close();
}
