//! Stream settlement regressions: a protocol-complete stream must settle as
//! success even when the client disconnects right after `[DONE]`.

use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::Stream;
use futures_util::StreamExt;
use relay_core::domain::{KeyStrategy, RequestRecord};
use relay_core::proxy::ProxyReply;
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::requests::RequestQuery;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;

const DONE: &str = "data: [DONE]\n\n";

type ByteStream = std::pin::Pin<Box<dyn Stream<Item = Result<Bytes, std::io::Error>> + Send>>;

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

fn chat_stream(
    chunks: Vec<String>,
    include_usage_in_final: bool,
    usage: Option<Value>,
    hold_open_after_done_ms: Option<u32>,
) -> Action {
    Action::ChatStream {
        chunks,
        delays_ms: Vec::new(),
        status: 200,
        include_usage_in_final,
        usage,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms,
    }
}

async fn open_core(
    base_url: &str,
    timeout_ms: i64,
    max_concurrency: i64,
    queue_timeout_ms: i64,
) -> Fixture {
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
    let key = "sk-settlement-upstream-1234";
    let sealed = core.seal_provider_key(key).expect("seal");
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
                timeout_ms,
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

fn auth(fx: &Fixture) -> String {
    format!("Bearer {}", fx.vkey)
}

fn vkey_id(fx: &Fixture) -> String {
    fx.core
        .find_virtual_key(&fx.vkey)
        .expect("vkey in snapshot")
        .id
}

fn stream_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "public-chat",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize")
}

async fn start_stream(fx: &Fixture, id: &str) -> ByteStream {
    let auth = auth(fx);
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(id, relay_core::now_ms(), Some(&auth), &stream_body())
        .await
        .expect("stream reply");
    match reply {
        ProxyReply::Stream(stream) => stream.stream,
        ProxyReply::NonStream(_) => panic!("expected stream"),
    }
}

async fn read_until_done(
    stream: &mut (impl Stream<Item = Result<Bytes, std::io::Error>> + Unpin),
) -> Vec<u8> {
    let mut received = Vec::new();
    while !received.ends_with(DONE.as_bytes()) {
        let next = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .expect("chunk before timeout");
        let chunk = next.expect("stream item").expect("stream chunk");
        received.extend_from_slice(&chunk);
    }
    received
}

async fn rows_for(fx: &Fixture, id: &str) -> Vec<RequestRecord> {
    fx.core.flush_usage().await;
    fx.core
        .store()
        .list_requests(RequestQuery {
            limit: 200,
            ..Default::default()
        })
        .await
        .expect("list requests")
        .into_iter()
        .filter(|row| row.id == id)
        .collect()
}

#[tokio::test]
async fn done_with_upstream_held_open_records_success_when_dropped_after_done() {
    let usage = json!({
        "prompt_tokens": 12,
        "completion_tokens": 34,
        "total_tokens": 46,
        "prompt_tokens_details": {"cached_tokens": 5},
        "completion_tokens_details": {"reasoning_tokens": 7}
    });
    let mock = MockServer::start(Script::new(vec![chat_stream(
        vec![content_chunk("Hel"), content_chunk("lo")],
        true,
        Some(usage),
        Some(0),
    )]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 5000, 0, 0).await;
    let vkey_id = vkey_id(&fx);

    let mut stream = start_stream(&fx, "req-done-hold").await;
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let received = read_until_done(&mut stream).await;
    assert!(String::from_utf8_lossy(&received).contains("\"usage\""));
    assert_eq!(mock.request_count(), 1);
    // [DONE] commits and releases the concurrency slot even while the upstream
    // holds the HTTP body open and the downstream stream is not dropped yet.
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);

    let rows = rows_for(&fx, "req-done-hold").await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.error_code, None);
    assert_eq!(row.error_message, None);
    assert_eq!(row.usage_source.as_str(), "upstream");
    assert!(!row.usage.estimated);
    assert_eq!(row.usage.input_tokens, 12);
    assert_eq!(row.usage.output_tokens, 34);
    assert_eq!(row.usage.cache_read_tokens, 5);
    assert_eq!(row.usage.reasoning_tokens, 7);
    assert!(row.finished_at.is_some());
    assert!(row.ttft_ms.is_some());
}

#[tokio::test]
async fn drop_before_done_records_client_abort() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec![content_chunk("a"), content_chunk("b"), content_chunk("c")],
        delays_ms: vec![0, 200, 200],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 5000, 0, 0).await;
    let vkey_id = vkey_id(&fx);

    let mut stream = start_stream(&fx, "req-drop-mid").await;
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let first = stream.next().await.expect("first chunk").expect("chunk");
    assert!(!first.is_empty());
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    let rows = rows_for(&fx, "req-drop-mid").await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.outcome.as_str(), "client_abort");
    assert_eq!(row.error_code.as_deref(), Some("client_disconnected"));
    assert_eq!(
        row.error_message.as_deref(),
        Some("client disconnected before stream completed")
    );
    assert!(row.finished_at.is_some());
}

#[tokio::test]
async fn cancelled_token_then_drop_without_polling_records_cancelled_shutdown() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: (0..10).map(|_| content_chunk("x")).collect(),
        delays_ms: vec![500; 10],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 5000, 0, 0).await;
    let vkey_id = vkey_id(&fx);

    let mut stream = start_stream(&fx, "req-cancel-drop").await;
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let first = stream.next().await.expect("first chunk").expect("chunk");
    assert!(!first.is_empty());
    fx.core.shutdown_token().cancel();
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    assert!(fx.core.active_concurrency_snapshot().is_empty());

    let rows = rows_for(&fx, "req-cancel-drop").await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.outcome.as_str(), "cancelled_shutdown");
    assert_eq!(row.error_code.as_deref(), Some("cancelled_shutdown"));
    assert_eq!(
        row.error_message.as_deref(),
        Some("request cancelled by server shutdown")
    );
    assert!(row.finished_at.is_some());

    fx.core.shutdown().await;
}

#[tokio::test]
async fn error_event_before_done_dropped_after_done_records_mid_stream_error() {
    let mock = MockServer::start(Script::new(vec![chat_stream(
        vec![
            content_chunk("partial"),
            relay_mock::STREAM_ERROR_EVENT.to_string(),
            DONE.to_string(),
        ],
        false,
        None,
        Some(0),
    )]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 5000, 0, 0).await;
    let vkey_id = vkey_id(&fx);

    let mut stream = start_stream(&fx, "req-error-done").await;
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let received = read_until_done(&mut stream).await;
    assert!(String::from_utf8_lossy(&received).contains("mock upstream stream error"));
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);
    drop(stream);
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);

    let rows = rows_for(&fx, "req-error-done").await;
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.error_code.as_deref(), Some("stream_mid_error"));
    assert_eq!(
        row.error_message.as_deref(),
        Some("mock upstream stream error")
    );
    assert_eq!(row.usage_source.as_str(), "estimate");
    assert!(row.finished_at.is_some());
}

#[tokio::test]
async fn done_with_held_open_releases_permit_and_tracker_without_timeout_row() {
    let mock = MockServer::start(Script::new(vec![
        chat_stream(
            vec![content_chunk("ok")],
            true,
            Some(json!({"prompt_tokens": 3, "completion_tokens": 4, "total_tokens": 7})),
            Some(0),
        ),
        Action::ChatNonStream {
            status: 200,
            body: relay_mock::default_chat_body(),
            delay_ms: None,
            headers: Default::default(),
        },
    ]));
    let fx = open_core(&format!("{}/v1", mock.base_url), 250, 1, 1000).await;
    let vkey_id = vkey_id(&fx);

    let mut stream = start_stream(&fx, "req-done-permit").await;
    assert_eq!(fx.core.active_concurrency(&vkey_id), 1);
    let received = read_until_done(&mut stream).await;
    assert!(String::from_utf8_lossy(&received).ends_with(DONE));
    assert_eq!(fx.core.active_concurrency(&vkey_id), 0);

    tokio::time::timeout(
        Duration::from_millis(200),
        fx.core.proxy().wait_streams_idle(),
    )
    .await
    .expect("tracker released at [DONE]");
    let next = tokio::time::timeout(Duration::from_millis(100), stream.next())
        .await
        .expect("next poll after [DONE] returns promptly");
    assert!(next.is_none(), "stream ends cleanly after [DONE]");
    drop(stream);

    tokio::time::sleep(Duration::from_millis(400)).await;

    let auth = auth(&fx);
    let started = std::time::Instant::now();
    let response = fx
        .core
        .proxy()
        .execute_chat(
            "req-after-done",
            relay_core::now_ms(),
            Some(&auth),
            &serde_json::to_vec(&json!({
                "model": "public-chat",
                "messages": [{"role": "user", "content": "hi"}]
            }))
            .expect("body"),
        )
        .await
        .expect("permit released after [DONE]");
    assert_eq!(response.status, 200);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "permit must be released promptly, elapsed {:?}",
        started.elapsed()
    );

    let rows = rows_for(&fx, "req-done-permit").await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome.as_str(), "success");
    assert_eq!(rows[0].error_code, None);
    let all = fx
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 200,
            ..Default::default()
        })
        .await
        .expect("list requests");
    assert!(
        all.iter()
            .all(|row| row.error_code.as_deref() != Some("upstream_timeout")),
        "held-open upstream after [DONE] must not produce an idle-timeout row"
    );
    assert_eq!(all.len(), 2);
}
