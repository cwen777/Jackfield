use std::collections::HashMap;
use std::sync::Arc;

use futures_util::StreamExt;
use relay_core::domain::{KeyStrategy, ModelSource};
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

struct Fixture {
    _dir: TempDir,
    core: Arc<RelayCore>,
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

fn content_chunk(text: &str) -> String {
    format!(
        "data: {}\n\n",
        json!({"id": "c1", "choices": [{"index": 0, "delta": {"content": text}}]})
    )
}

fn full_stream_text(chunks: &[String], usage: Option<Value>) -> String {
    let mut text = chunks.concat();
    if let Some(usage) = usage {
        text.push_str(&format!(
            "data: {}\n\n",
            json!({"choices": [], "usage": usage})
        ));
        text.push_str("data: [DONE]\n\n");
    }
    text
}

fn chat_stream_action(chunks: Vec<String>, usage: Option<Value>) -> Action {
    let include_usage = usage.is_some();
    Action::ChatStream {
        chunks,
        delays_ms: Vec::new(),
        status: 200,
        include_usage_in_final: include_usage,
        usage,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }
}

async fn fixture(
    base_url: &str,
    key_plaintexts: &[&str],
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
    let (provider, _keys) = core
        .store()
        .create_provider_with_keys(
            NewProvider {
                name: "mock-provider".to_string(),
                base_url: base_url.to_string(),
                enabled: true,
                key_strategy: KeyStrategy::RoundRobin,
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
        vkey: vkey_plaintext,
    }
}

fn stream_body(extra: Option<Value>) -> Vec<u8> {
    let mut body = json!({
        "model": "public-model",
        "stream": true,
        "messages": [{"role": "user", "content": "hello"}]
    });
    if let Some(extra) = extra {
        if let (Some(target), Some(extra)) = (body.as_object_mut(), extra.as_object()) {
            for (key, value) in extra {
                target.insert(key.clone(), value.clone());
            }
        }
    }
    serde_json::to_vec(&body).expect("serialize body")
}

fn auth(fx: &Fixture) -> String {
    format!("Bearer {}", fx.vkey)
}

async fn run_stream(
    fx: &Fixture,
    request_id: &str,
    extra: Option<Value>,
) -> (u16, String, Vec<u8>) {
    let auth = auth(fx);
    let body = stream_body(extra);
    let reply = fx
        .core
        .proxy()
        .execute_chat_reply(request_id, relay_core::now_ms(), Some(&auth), &body)
        .await
        .expect("stream reply");
    match reply {
        ProxyReply::NonStream(resp) => (resp.status, resp.content_type, resp.body),
        ProxyReply::Stream(stream) => {
            let status = stream.status;
            let content_type = stream.content_type;
            let mut stream = stream.stream;
            let mut bytes = Vec::new();
            while let Some(item) = stream.next().await {
                let chunk = item.expect("stream chunk");
                bytes.extend_from_slice(&chunk);
            }
            (status, content_type, bytes)
        }
    }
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

#[tokio::test]
async fn stream_passthrough_is_byte_identical_and_records_upstream_usage() {
    let chunks = vec![
        content_chunk("Hel"),
        ": keep-alive\n\n".to_string(),
        content_chunk("lo"),
    ];
    let usage = json!({
        "prompt_tokens": 12,
        "completion_tokens": 34,
        "total_tokens": 46,
        "prompt_tokens_details": {"cached_tokens": 5},
        "completion_tokens_details": {"reasoning_tokens": 7}
    });
    let expected_text = full_stream_text(&chunks, Some(usage.clone()));
    let mock = MockServer::start(Script::new(vec![chat_stream_action(chunks, Some(usage))]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-upstream-1234"], 5000, 2).await;

    let (status, content_type, bytes) = run_stream(&fx, "req-stream-1", None).await;
    assert_eq!(status, 200);
    assert_eq!(content_type, "text/event-stream");
    assert_eq!(bytes, expected_text.as_bytes());
    assert_eq!(mock.request_count(), 1);
    let recorded = mock.last_request().expect("recorded");
    assert_eq!(recorded.body["stream"], true);
    assert_eq!(recorded.body["stream_options"]["include_usage"], true);
    assert_eq!(recorded.body["model"], "upstream-model");

    let row = fetch_row(&fx, "req-stream-1").await;
    assert!(row.stream);
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.usage_source.as_str(), "upstream");
    assert!(!row.usage.estimated);
    assert_eq!(row.usage.input_tokens, 12);
    assert_eq!(row.usage.output_tokens, 34);
    assert_eq!(row.usage.cache_read_tokens, 5);
    assert_eq!(row.usage.reasoning_tokens, 7);
    assert!(row.finished_at.is_some());
    assert!(row.ttft_ms.is_some());
    assert!(row.upstream_headers_ms.is_some());
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.retry_chain.len(), 1);
}

#[tokio::test]
async fn stream_options_include_usage_is_injected_and_forced_true() {
    let chunk = content_chunk("ok");
    let mock = MockServer::start(Script::new(vec![
        chat_stream_action(vec![chunk.clone()], None),
        chat_stream_action(vec![chunk], None),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-opts-1234"], 5000, 2).await;

    run_stream(&fx, "req-stream-noopts", None).await;
    run_stream(
        &fx,
        "req-stream-falseopts",
        Some(json!({"stream_options": {"include_usage": false, "keep": "x"}})),
    )
    .await;

    let recorded = mock.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].body["stream_options"]["include_usage"], true);
    assert_eq!(recorded[1].body["stream_options"]["include_usage"], true);
    assert_eq!(recorded[1].body["stream_options"]["keep"], "x");
}

#[tokio::test]
async fn missing_usage_chunk_falls_back_to_estimate() {
    let mock = MockServer::start(Script::new(vec![chat_stream_action(
        vec![content_chunk("Hello"), content_chunk(" world")],
        None,
    )]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-est-1234"], 5000, 2).await;

    let (status, _, bytes) = run_stream(&fx, "req-stream-est", None).await;
    assert_eq!(status, 200);
    assert!(!bytes.is_empty());
    let row = fetch_row(&fx, "req-stream-est").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.usage_source.as_str(), "estimate");
    assert!(row.usage.estimated);
    assert!(row.usage.output_tokens > 0);
    assert!(row.usage.input_tokens > 0);
}

#[tokio::test]
async fn stream_error_event_is_forwarded_and_recorded_as_mid_stream_error() {
    let chunks = vec![
        content_chunk("one"),
        content_chunk("two"),
        content_chunk("three"),
    ];
    let mut expected = chunks[0].clone() + &chunks[1];
    expected.push_str(relay_mock::STREAM_ERROR_EVENT);
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks,
        delays_ms: Vec::new(),
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: Some(2),
        hold_open_after_done_ms: None,
    }]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-err-1234"], 5000, 2).await;

    let (status, _, bytes) = run_stream(&fx, "req-stream-error", None).await;
    assert_eq!(status, 200);
    assert_eq!(bytes, expected.as_bytes());
    assert_eq!(mock.request_count(), 1);
    let row = fetch_row(&fx, "req-stream-error").await;
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.error_code.as_deref(), Some("stream_mid_error"));
    assert_eq!(row.upstream_status, Some(200));
    assert_eq!(row.retry_count, 0);
    assert_eq!(
        row.error_message.as_deref(),
        Some("mock upstream stream error")
    );
}

#[tokio::test]
async fn upstream_stream_interruption_is_recorded_once_as_error() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec![content_chunk("a"), content_chunk("b"), content_chunk("c")],
        delays_ms: vec![20, 20, 200],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: Some(2),
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-break-1234"], 5000, 2).await;

    let (status, _, bytes) = run_stream(&fx, "req-stream-break", None).await;
    assert_eq!(status, 200);
    assert!(!bytes.is_empty());
    fx.core.flush_usage().await;
    let rows = fx
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list");
    let matching: Vec<_> = rows
        .iter()
        .filter(|row| row.id == "req-stream-break")
        .collect();
    assert_eq!(matching.len(), 1);
    let row = matching[0];
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.usage_source.as_str(), "estimate");
    assert!(row.usage.estimated);
    assert_eq!(row.upstream_status, Some(200));
}

#[tokio::test]
async fn precommit_500_retries_then_streams_successfully() {
    let chunks = vec![content_chunk("retry"), content_chunk(" ok")];
    let usage = json!({"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5});
    let expected = full_stream_text(&chunks, Some(usage.clone()));
    let mock = MockServer::start(Script::new(vec![
        chat_action(500, error_body("boom")),
        chat_stream_action(chunks, Some(usage)),
    ]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-retry-1234"], 5000, 2).await;

    let (status, _, bytes) = run_stream(&fx, "req-stream-retry", None).await;
    assert_eq!(status, 200);
    assert_eq!(bytes, expected.as_bytes());
    assert_eq!(mock.request_count(), 2);
    let row = fetch_row(&fx, "req-stream-retry").await;
    assert_eq!(row.outcome.as_str(), "success");
    assert_eq!(row.retry_count, 1);
    assert_eq!(row.retry_chain.len(), 2);
    assert_eq!(row.retry_chain[0].status, Some(500));
    assert_eq!(
        row.retry_chain[0].error_code.as_deref(),
        Some("upstream_error")
    );
    assert_eq!(row.retry_chain[1].status, Some(200));
}

#[tokio::test]
async fn stream_session_settles_exactly_once() {
    let mock = MockServer::start(Script::new(vec![chat_stream_action(
        vec![content_chunk("once")],
        None,
    )]));
    let base_url = format!("{}/v1", mock.base_url);
    let fx = fixture(&base_url, &["sk-stream-once-1234"], 5000, 2).await;

    let (status, _, _) = run_stream(&fx, "req-stream-once", None).await;
    assert_eq!(status, 200);
    fx.core.flush_usage().await;
    fx.core.flush_usage().await;
    let rows = fx
        .core
        .store()
        .list_requests(RequestQuery {
            limit: 200,
            ..Default::default()
        })
        .await
        .expect("list");
    let matching: Vec<_> = rows
        .iter()
        .filter(|row| row.id == "req-stream-once")
        .collect();
    assert_eq!(matching.len(), 1);
    assert!(matching[0].finished_at.is_some());
}
