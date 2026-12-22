use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use relay_core::domain::{KeyStrategy, RequestRecord};
use relay_core::proxy::ProxyReply;
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::json;
use tempfile::TempDir;

struct Fixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
    vkey: String,
}

fn content_chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": text}}]})
    )
}

fn long_stream_action(chunks: usize, delay_ms: u32) -> Action {
    Action::ChatStream {
        chunks: (0..chunks).map(|_| content_chunk("x")).collect(),
        delays_ms: vec![delay_ms; chunks],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }
}

async fn open_core(base_url: &str, max_concurrency: i64, queue_timeout_ms: i64) -> Fixture {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    if max_concurrency > 0 {
        core.store()
            .set_setting("server.max_concurrency", &json!(max_concurrency))
            .await
            .expect("set max concurrency");
    }
    if queue_timeout_ms > 0 {
        core.store()
            .set_setting("server.queue_timeout_ms", &json!(queue_timeout_ms))
            .await
            .expect("set queue timeout");
    }
    let key = "sk-lifecycle-upstream-1234";
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms: 10_000,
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
    Fixture {
        _dir: dir,
        core,
        vkey,
    }
}

fn stream_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "public-chat",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize")
}

fn auth(fx: &Fixture) -> String {
    format!("Bearer {}", fx.vkey)
}

async fn fetch_row(fx: &Fixture, id: &str) -> Option<RequestRecord> {
    fx.core.flush_usage().await;
    fx.core.store().get_request(id).await.expect("get request")
}

fn vkey_id(fx: &Fixture) -> String {
    fx.core
        .find_virtual_key(&fx.vkey)
        .expect("vkey in snapshot")
        .id
}

fn nonstream_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "public-chat",
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize")
}

async fn wait_active(core: &RelayCore, id: &str, expected: u64) {
    let started = Instant::now();
    while core.active_concurrency(id) != expected && started.elapsed() < Duration::from_secs(2) {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert_eq!(
        core.active_concurrency(id),
        expected,
        "active concurrency for {id} should be {expected}"
    );
}

#[tokio::test]
async fn client_disconnect_aborts_upstream_records_client_abort_and_releases_permit() {
    let mock = MockServer::start(Script::new(vec![long_stream_action(20, 100)]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = open_core(&base_url, 1, 1000).await;

    let auth = auth(&fx);
    let vkey_id = vkey_id(&fx);
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(
            "req-disconnect",
            relay_core::now_ms(),
            Some(&auth),
            &stream_body(),
        )
        .await
        .expect("stream reply");
    let mut stream = match reply {
        ProxyReply::Stream(stream) => stream.stream,
        ProxyReply::NonStream(_) => panic!("expected stream"),
    };
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let first = stream.next().await.expect("first chunk").expect("chunk");
    let second = stream.next().await.expect("second chunk").expect("chunk");
    assert!(!first.is_empty());
    assert!(!second.is_empty());
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    let wait_started = Instant::now();
    while mock.aborted_count() == 0 && wait_started.elapsed() < Duration::from_millis(500) {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(
        mock.aborted_count() >= 1,
        "mock should observe upstream abort within 500ms; aborted={}",
        mock.aborted_count()
    );

    let row = fetch_row(&fx, "req-disconnect")
        .await
        .expect("client abort row");
    assert_eq!(row.outcome.as_str(), "client_abort");
    assert_eq!(row.error_code.as_deref(), Some("client_disconnected"));
    assert_eq!(row.http_status, Some(200));
    assert!(row.stream);
    assert!(row.finished_at.is_some());
    fx.core.flush_usage().await;
    let matching = fx
        .core
        .store()
        .list_requests(Default::default())
        .await
        .expect("list")
        .into_iter()
        .filter(|item| item.id == "req-disconnect")
        .count();
    assert_eq!(matching, 1);

    let started = Instant::now();
    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-after-abort",
            relay_core::now_ms(),
            Some(&auth),
            &serde_json::to_vec(&json!({
                "model": "public-chat",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .expect("body"),
        )
        .await
        .expect("permit released after abort");
    assert_eq!(response.status, 200);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "permit must be released immediately, elapsed {:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn shutdown_token_cancels_active_stream_with_cancelled_shutdown() {
    let mock = MockServer::start(Script::new(vec![long_stream_action(20, 500)]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = open_core(&base_url, 0, 0).await;
    let auth = auth(&fx);
    let vkey_id = vkey_id(&fx);
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(
            "req-cancel-token",
            relay_core::now_ms(),
            Some(&auth),
            &stream_body(),
        )
        .await
        .expect("stream reply");
    let mut stream = match reply {
        ProxyReply::Stream(stream) => stream.stream,
        ProxyReply::NonStream(_) => panic!("expected stream"),
    };
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let first = stream.next().await.expect("first chunk").expect("chunk");
    assert!(!first.is_empty());
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);

    fx.core.shutdown_token().cancel();
    let next = tokio::time::timeout(Duration::from_millis(500), stream.next())
        .await
        .expect("stream ends promptly after cancel");
    assert!(next.is_none(), "stream should end after cancellation");
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);

    let row = fetch_row(&fx, "req-cancel-token")
        .await
        .expect("cancelled row");
    assert_eq!(row.outcome.as_str(), "cancelled_shutdown");
    assert!(row.finished_at.is_some());
    assert!(row.stream);

    fx.core.shutdown().await;
}

#[tokio::test]
async fn nonstream_request_counts_while_in_flight_and_releases_on_completion() {
    let mock = MockServer::start(Script::new(vec![Action::ChatNonStream {
        status: 200,
        body: relay_mock::default_chat_body(),
        delay_ms: Some(300),
        headers: Default::default(),
    }]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 0, 0).await;
    let id = vkey_id(&fx);
    let auth = auth(&fx);
    let core = fx.core.clone();
    let body = nonstream_body();
    let handle = tokio::spawn(async move {
        core.proxy()
            .execute_chat(
                "req-nonstream-active",
                relay_core::now_ms(),
                Some(&auth),
                &body,
            )
            .await
    });
    wait_active(&fx.core, &id, 1).await;
    assert_eq!(
        fx.core.active_concurrency_snapshot().get(&id),
        Some(&1),
        "snapshot should include the in-flight non-stream request"
    );
    let response = handle.await.expect("join").expect("chat response");
    assert_eq!(response.status, 200);
    assert_eq!(fx.core.active_concurrency(&id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());
}

#[tokio::test]
async fn auth_invalid_json_and_upstream_4xx_leave_active_concurrency_at_zero() {
    let mock = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 400,
            body: json!({"error": {"message": "bad upstream request"}}),
            delay_ms: None,
            headers: Default::default(),
        },
        Action::ChatNonStream {
            status: 400,
            body: json!({"error": {"message": "bad upstream stream request"}}),
            delay_ms: None,
            headers: Default::default(),
        },
    ]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 0, 0).await;
    let id = vkey_id(&fx);
    let auth = auth(&fx);

    // 401: unknown virtual key never acquires a slot.
    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-401-concurrency",
            relay_core::now_ms(),
            Some("Bearer rk-unknown-concurrency-0000"),
            &nonstream_body(),
        )
        .await
        .expect_err("401");
    assert_eq!(err.status, 401);
    assert_eq!(fx.core.active_concurrency(&id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    // 400: invalid JSON with a valid virtual key never acquires a slot.
    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-bad-json-concurrency",
            relay_core::now_ms(),
            Some(&auth),
            b"{not-json",
        )
        .await
        .expect_err("400");
    assert_eq!(err.status, 400);
    assert_eq!(fx.core.active_concurrency(&id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    // Non-stream upstream 4xx passthrough releases before returning.
    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-upstream-4xx-concurrency",
            relay_core::now_ms(),
            Some(&auth),
            &nonstream_body(),
        )
        .await
        .expect("passthrough 4xx");
    assert_eq!(response.status, 400);
    assert_eq!(fx.core.active_concurrency(&id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    // Stream request whose upstream returns 4xx also releases before returning.
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(
            "req-upstream-4xx-stream-concurrency",
            relay_core::now_ms(),
            Some(&auth),
            &stream_body(),
        )
        .await
        .expect("passthrough 4xx stream");
    match reply {
        ProxyReply::NonStream(response) => assert_eq!(response.status, 400),
        ProxyReply::Stream(_) => panic!("expected passthrough non-stream response"),
    }
    assert_eq!(fx.core.active_concurrency(&id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());
    assert_eq!(mock.request_count(), 2);
}

#[tokio::test]
async fn limiter_503_does_not_increment_active_concurrency() {
    let mock = MockServer::start(Script::new(vec![Action::Hang { hold_ms: 0 }]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 1, 50).await;
    let holder_vkey = auth(&fx);
    let holder_id = vkey_id(&fx);

    let model_id = fx
        .core
        .config()
        .models_by_public
        .get("public-chat")
        .expect("public model")
        .first()
        .expect("resolved route")
        .model_id
        .clone();
    let busy_plain = format!("rk-{}", uuid::Uuid::new_v4().simple());
    let busy_vkey = fx
        .core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "busy-client".to_string(),
            key_prefix: busy_plain[..11].to_string(),
            key_hash: sha256_hex(&busy_plain),
            key_hint: redact::hint(&busy_plain),
            enabled: true,
            expires_at: None,
            allowed_model_ids: vec![model_id],
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create busy vkey");
    fx.core.reload_config().await.expect("reload");
    let busy_auth = format!("Bearer {busy_plain}");

    // Hold the single global permit with a hanging stream for the first vkey.
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(
            "req-holder",
            relay_core::now_ms(),
            Some(&holder_vkey),
            &stream_body(),
        )
        .await
        .expect("holder stream");
    let stream = match reply {
        ProxyReply::Stream(stream) => stream.stream,
        ProxyReply::NonStream(_) => panic!("expected stream"),
    };
    assert_eq!(fx.core.active_concurrency(&holder_id), 1);

    // The second request gets 503 from the limiter and is never counted.
    let err = fx
        .core
        .proxy()
        .execute_chat(
            "req-503-concurrency",
            relay_core::now_ms(),
            Some(&busy_auth),
            &nonstream_body(),
        )
        .await
        .expect_err("503");
    assert_eq!(err.status, 503);
    assert_eq!(err.code, "concurrency_limited");
    assert_eq!(fx.core.active_concurrency(&busy_vkey.id), 0);
    assert_eq!(fx.core.active_concurrency(&holder_id), 1);
    let snapshot = fx.core.active_concurrency_snapshot();
    assert_eq!(snapshot.len(), 1);
    assert_eq!(snapshot.get(&holder_id), Some(&1));
    assert!(!snapshot.contains_key(&busy_vkey.id));

    drop(stream);
    assert_eq!(fx.core.active_concurrency(&holder_id), 0);
    assert_eq!(fx.core.active_concurrency(&busy_vkey.id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());
}

#[tokio::test]
async fn shutdown_is_idempotent_and_late_submit_is_dropped_without_panic() {
    let dir = tempfile::tempdir().expect("tempdir");
    let core = RelayCore::open(CoreConfig::new(
        dir.path(),
        Arc::new(MemorySecretBox::new()),
    ))
    .await
    .expect("open core");
    core.shutdown().await;
    core.shutdown().await;

    let handle = core.proxy().usage_handle().clone();
    let before = handle.dropped();
    handle.submit(RequestRecord::new("late", relay_core::now_ms()));
    assert_eq!(handle.dropped(), before + 1);
}
