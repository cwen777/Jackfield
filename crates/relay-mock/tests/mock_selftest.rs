use std::collections::HashMap;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};

fn chat_payload() -> Value {
    json!({
        "model": "mock-model",
        "messages": [{"role": "user", "content": "hello"}]
    })
}

#[tokio::test]
async fn action_queue_returns_scripted_statuses_in_order() {
    let server = MockServer::start(Script::new(vec![
        Action::ChatNonStream {
            status: 500,
            body: json!({"error": {"message": "upstream boom", "type": "server_error"}}),
            delay_ms: None,
            headers: HashMap::new(),
        },
        Action::ChatNonStream {
            status: 200,
            body: json!({"id": "chatcmpl-2", "choices": []}),
            delay_ms: None,
            headers: HashMap::new(),
        },
    ]));
    let client = reqwest::Client::new();
    let url = format!("{}/v1/chat/completions", server.base_url);

    let first = client
        .post(&url)
        .header("authorization", "Bearer sk-recorded")
        .json(&chat_payload())
        .send()
        .await
        .expect("first request");
    assert_eq!(first.status().as_u16(), 500);
    let first_body: Value = first.json().await.expect("first body json");
    assert_eq!(first_body["error"]["message"], "upstream boom");

    let second = client
        .post(&url)
        .json(&chat_payload())
        .send()
        .await
        .expect("second request");
    assert_eq!(second.status().as_u16(), 200);
    let second_body: Value = second.json().await.expect("second body json");
    assert_eq!(second_body["id"], "chatcmpl-2");

    assert_eq!(server.request_count(), 2);
    let recorded = server.recorded_requests();
    assert_eq!(recorded.len(), 2);
    assert_eq!(recorded[0].method, "POST");
    assert_eq!(recorded[0].path, "/v1/chat/completions");
    assert_eq!(recorded[0].body["model"], "mock-model");
    assert_eq!(
        recorded[0].headers.get("authorization").map(String::as_str),
        Some("Bearer sk-recorded")
    );
    assert_eq!(
        server.last_request().expect("last request").body,
        chat_payload()
    );
}

#[tokio::test]
async fn chat_stream_forwards_scripted_chunks_byte_for_byte() {
    let chunks = vec![
        "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"Hel\"}}]}\n\n".to_string(),
        ": keep-alive\n\n".to_string(),
        "data: {\"id\":\"c1\",\"choices\":[{\"delta\":{\"content\":\"lo\"}}]}\n\n".to_string(),
    ];
    let expected: Vec<u8> = chunks
        .iter()
        .flat_map(|chunk| chunk.as_bytes().iter().copied())
        .collect();
    let server = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: chunks.clone(),
        delays_ms: vec![0, 5, 5],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));

    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", server.base_url))
        .json(&json!({"model": "mock-model", "stream": true, "messages": []}))
        .send()
        .await
        .expect("stream request");
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok()),
        Some("text/event-stream")
    );

    let mut stream = response.bytes_stream();
    let mut received = Vec::new();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.expect("stream chunk");
        received.extend_from_slice(&chunk);
    }

    assert_eq!(received, expected);
    assert_eq!(server.request_count(), 1);
}

#[tokio::test]
async fn models_action_returns_configured_ids() {
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec!["gpt-alpha".to_string(), "gpt-beta".to_string()],
        items: Vec::new(),
    }]));
    let response = reqwest::Client::new()
        .get(format!("{}/v1/models", server.base_url))
        .send()
        .await
        .expect("models request");
    assert_eq!(response.status().as_u16(), 200);
    let body: Value = response.json().await.expect("models body json");
    assert_eq!(body["object"], "list");
    let ids: Vec<&str> = body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|entry| entry["id"].as_str().expect("model id"))
        .collect();
    assert_eq!(ids, vec!["gpt-alpha", "gpt-beta"]);
}

#[tokio::test]
async fn models_action_merges_items_and_accepts_legacy_scripts() {
    let script: Script = serde_json::from_str(
        r#"{"actions": [{"action": "models", "status": 200, "ids": ["legacy-model"]}]}"#,
    )
    .expect("legacy script without items parses");
    let server = MockServer::start(script);
    let body: Value = reqwest::Client::new()
        .get(format!("{}/v1/models", server.base_url))
        .send()
        .await
        .expect("models request")
        .json()
        .await
        .expect("models json");
    assert_eq!(body["data"].as_array().expect("data").len(), 1);
    assert_eq!(body["data"][0]["id"], "legacy-model");
    assert_eq!(body["data"][0]["owned_by"], "relay-mock");

    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec!["gpt-alpha".to_string()],
        items: vec![
            json!({
                "id": "gpt-alpha",
                "context_length": 128000,
                "max_output_tokens": 8192
            }),
            json!({
                "id": "gpt-extra",
                "context_length": 64000
            }),
        ],
    }]));
    let body: Value = reqwest::Client::new()
        .get(format!("{}/v1/models", server.base_url))
        .send()
        .await
        .expect("models request")
        .json()
        .await
        .expect("models json");
    let data = body["data"].as_array().expect("data");
    assert_eq!(data.len(), 2);
    assert_eq!(data[0]["id"], "gpt-alpha");
    assert_eq!(data[0]["object"], "model");
    assert_eq!(data[0]["owned_by"], "relay-mock");
    assert_eq!(data[0]["context_length"], 128000);
    assert_eq!(data[0]["max_output_tokens"], 8192);
    assert_eq!(data[1]["id"], "gpt-extra");
    assert_eq!(data[1]["context_length"], 64000);
}

#[tokio::test]
async fn slow_headers_delays_response_headers() {
    let delay_ms = 150u32;
    let server = MockServer::start(Script::new(vec![Action::SlowHeaders { delay_ms }]));
    let started = Instant::now();
    let response = reqwest::Client::new()
        .post(format!("{}/v1/chat/completions", server.base_url))
        .json(&chat_payload())
        .send()
        .await
        .expect("slow headers request");
    let elapsed = started.elapsed();
    assert_eq!(response.status().as_u16(), 200);
    assert!(
        elapsed >= Duration::from_millis(u64::from(delay_ms)),
        "headers arrived after {elapsed:?}, expected at least {delay_ms}ms"
    );
}
