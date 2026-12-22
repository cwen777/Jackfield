use std::collections::HashMap;

use relay_core::adapter::{AdapterError, AdapterRequest, OpenAiCompat, ProviderAdapter};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};

fn chat_non_stream(status: u16, body: Value) -> Action {
    Action::ChatNonStream {
        status,
        body,
        delay_ms: None,
        headers: HashMap::new(),
    }
}

#[tokio::test]
async fn chat_non_stream_hits_expected_path_headers_and_model() {
    let server = MockServer::start(Script::new(vec![chat_non_stream(
        200,
        json!({
            "id": "chatcmpl-1",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 2, "total_tokens": 5}
        }),
    )]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let response = adapter
        .chat_completions(
            &base_url,
            "sk-upstream-secret",
            5000,
            AdapterRequest {
                upstream_model: "upstream-model".to_string(),
                stream: false,
                body: json!({
                    "model": "public-model",
                    "messages": [{"role": "user", "content": "hello"}]
                }),
            },
            None,
        )
        .await
        .expect("chat completes");
    assert_eq!(response.status, 200);
    let body: Value = response.response.json().await.expect("response json");
    assert_eq!(body["id"], "chatcmpl-1");

    assert_eq!(server.request_count(), 1);
    let recorded = server.last_request().expect("recorded request");
    assert_eq!(recorded.method, "POST");
    assert_eq!(recorded.path, "/v1/chat/completions");
    assert_eq!(
        recorded.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-upstream-secret")
    );
    assert!(
        !recorded.headers.contains_key("accept-encoding"),
        "acceptable encoding header must not be sent: {:?}",
        recorded.headers
    );
    assert_eq!(recorded.body["model"], "upstream-model");
    assert_eq!(recorded.body["messages"][0]["content"], "hello");
}

#[tokio::test]
async fn streaming_request_injects_stream_and_include_usage() {
    let server = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec!["data: {\"choices\":[]}\n\n".to_string()],
        delays_ms: vec![0],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let response = adapter
        .chat_completions(
            &base_url,
            "sk-upstream-secret",
            5000,
            AdapterRequest {
                upstream_model: "upstream-stream".to_string(),
                stream: true,
                body: json!({
                    "model": "public-model",
                    "stream": true,
                    "stream_options": {"include_usage": false, "other": 1},
                    "messages": []
                }),
            },
            None,
        )
        .await
        .expect("stream headers");
    assert_eq!(response.status, 200);
    drop(response);
    let recorded = server.last_request().expect("recorded request");
    assert_eq!(recorded.body["model"], "upstream-stream");
    assert_eq!(recorded.body["stream"], true);
    assert_eq!(recorded.body["stream_options"]["include_usage"], true);
    assert_eq!(recorded.body["stream_options"]["other"], 1);
}

#[tokio::test]
async fn error_classification_statuses() {
    let server = MockServer::start(Script::new(vec![
        chat_non_stream(500, json!({"error": {"message": "boom"}})),
        chat_non_stream(401, json!({"error": {"message": "bad key"}})),
        chat_non_stream(400, json!({"error": {"message": "bad param"}})),
    ]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let request = || AdapterRequest {
        upstream_model: "m".to_string(),
        stream: false,
        body: json!({"model": "m", "messages": []}),
    };

    let err_500 = adapter
        .chat_completions(&base_url, "sk-upstream-secret", 5000, request(), None)
        .await
        .expect_err("500 is an error");
    assert!(matches!(err_500, AdapterError::Status { status: 500, .. }));
    assert!(err_500.is_retryable());
    assert!(!err_500.is_auth_error());
    assert_eq!(err_500.status(), Some(500));

    let err_401 = adapter
        .chat_completions(&base_url, "sk-upstream-secret", 5000, request(), None)
        .await
        .expect_err("401 is an error");
    assert!(matches!(err_401, AdapterError::Status { status: 401, .. }));
    assert!(err_401.is_retryable());
    assert!(err_401.is_auth_error());
    assert_eq!(err_401.status(), Some(401));

    let err_400 = adapter
        .chat_completions(&base_url, "sk-upstream-secret", 5000, request(), None)
        .await
        .expect_err("400 is an error");
    assert!(matches!(err_400, AdapterError::Status { status: 400, .. }));
    assert!(!err_400.is_retryable());
    assert_eq!(err_400.status(), Some(400));
}

#[tokio::test]
async fn list_models_returns_mock_ids() {
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec!["model-a".to_string(), "model-b".to_string()],
        items: Vec::new(),
    }]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let models = adapter
        .list_models(&base_url, "sk-upstream-secret", 5000, None)
        .await
        .expect("list models");
    let ids: Vec<String> = models.into_iter().map(|model| model.id).collect();
    assert_eq!(ids, vec!["model-a".to_string(), "model-b".to_string()]);
    let recorded = server.last_request().expect("recorded request");
    assert_eq!(recorded.method, "GET");
    assert_eq!(recorded.path, "/v1/models");
    assert_eq!(
        recorded.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-upstream-secret")
    );
    assert!(!recorded.headers.contains_key("accept-encoding"));
}

#[tokio::test]
async fn list_models_extracts_metadata_aliases_and_keeps_raw() {
    let items = vec![
        json!({
            "id": "top",
            "context_length": 128000,
            "context_window": 1,
            "max_output_tokens": 8192
        }),
        json!({
            "id": "strings",
            "context_length": "64000",
            "max_completion_tokens": "4096"
        }),
        json!({
            "id": "nested",
            "top_provider": {"context_length": 200000, "max_output_tokens": 16384},
            "limit": {"context": 1, "output": 2}
        }),
        json!({
            "id": "limit",
            "limit": {"context": 300000, "output": 32000}
        }),
        json!({
            "id": "aliases",
            "max_context_length": 15000,
            "max_model_len": 14000,
            "max_input_tokens": 13000
        }),
        json!({
            "id": "max-input",
            "max_input_tokens": 50000,
            "top_provider": {"max_completion_tokens": 1000}
        }),
        json!({
            "id": "invalid",
            "context_length": -1,
            "context_window": 0,
            "max_model_len": "abc",
            "max_output_tokens": 100000001
        }),
        json!({
            "id": "modalities-arch",
            "architecture": {
                "input_modalities": ["Text", "IMAGE", "text", " "],
                "output_modalities": ["Text"]
            }
        }),
        json!({
            "id": "modalities-flat",
            "input_modalities": ["text", "audio"],
            "output_modalities": ["text", "audio"]
        }),
        json!({
            "id": "modalities-nested",
            "modalities": {"input": ["text"], "output": ["text", "image"]}
        }),
        json!({
            "id": "modalities-empty",
            "input_modalities": [],
            "output_modalities": ["", 42]
        }),
    ];
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: Vec::new(),
        items: items.clone(),
    }]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let models = adapter
        .list_models(&base_url, "sk-upstream-secret", 5000, None)
        .await
        .expect("list models");
    let by_id = |id: &str| models.iter().find(|model| model.id == id).expect(id);

    assert_eq!(by_id("top").context_window, Some(128000));
    assert_eq!(by_id("top").max_output_tokens, Some(8192));
    assert_eq!(by_id("top").raw["context_window"], 1);

    assert_eq!(by_id("strings").context_window, Some(64000));
    assert_eq!(by_id("strings").max_output_tokens, Some(4096));

    assert_eq!(by_id("nested").context_window, Some(200000));
    assert_eq!(by_id("nested").max_output_tokens, Some(16384));
    assert_eq!(
        by_id("nested").raw["top_provider"]["context_length"],
        200000
    );

    assert_eq!(by_id("limit").context_window, Some(300000));
    assert_eq!(by_id("limit").max_output_tokens, Some(32000));

    assert_eq!(by_id("aliases").context_window, Some(15000));
    assert!(by_id("aliases").max_output_tokens.is_none());

    assert_eq!(by_id("max-input").context_window, Some(50000));
    assert_eq!(by_id("max-input").max_output_tokens, Some(1000));

    assert!(by_id("invalid").context_window.is_none());
    assert!(by_id("invalid").max_output_tokens.is_none());
    assert_eq!(by_id("invalid").raw["context_length"], -1);
    assert_eq!(by_id("invalid").input_modalities, None);
    assert_eq!(by_id("invalid").output_modalities, None);

    assert_eq!(
        by_id("modalities-arch").input_modalities,
        Some(vec!["text".to_string(), "image".to_string()])
    );
    assert_eq!(
        by_id("modalities-arch").output_modalities,
        Some(vec!["text".to_string()])
    );
    assert_eq!(
        by_id("modalities-flat").input_modalities,
        Some(vec!["text".to_string(), "audio".to_string()])
    );
    assert_eq!(
        by_id("modalities-flat").output_modalities,
        Some(vec!["text".to_string(), "audio".to_string()])
    );
    assert_eq!(
        by_id("modalities-nested").input_modalities,
        Some(vec!["text".to_string()])
    );
    assert_eq!(
        by_id("modalities-nested").output_modalities,
        Some(vec!["text".to_string(), "image".to_string()])
    );
    assert_eq!(by_id("modalities-empty").input_modalities, None);
    assert_eq!(by_id("modalities-empty").output_modalities, None);
}

#[tokio::test]
async fn test_connection_reports_success_and_failure() {
    let server = MockServer::start(Script::new(vec![
        Action::Models {
            status: 200,
            ids: vec!["model-a".to_string()],
            items: Vec::new(),
        },
        Action::Models {
            status: 500,
            ids: Vec::new(),
            items: Vec::new(),
        },
    ]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);

    let ok = adapter
        .test_connection(&base_url, "sk-upstream-secret", 5000, None)
        .await
        .expect("test_connection result");
    assert!(ok.ok);
    assert_eq!(ok.status, Some(200));
    assert!(ok.error.is_none());

    let failed = adapter
        .test_connection(&base_url, "sk-upstream-secret", 5000, None)
        .await
        .expect("test_connection result");
    assert!(!failed.ok);
    assert_eq!(failed.status, Some(500));
    assert!(failed.error.is_some());
}

#[tokio::test]
async fn timeout_is_classified_as_retryable_timeout() {
    let server = MockServer::start(Script::new(vec![Action::SlowHeaders { delay_ms: 300 }]));
    let adapter = OpenAiCompat::new();
    let base_url = format!("{}/v1", server.base_url);
    let err = adapter
        .chat_completions(
            &base_url,
            "sk-upstream-secret",
            50,
            AdapterRequest {
                upstream_model: "m".to_string(),
                stream: false,
                body: json!({"model": "m", "messages": []}),
            },
            None,
        )
        .await
        .expect_err("slow headers must time out");
    assert!(matches!(err, AdapterError::Timeout(_)));
    assert!(err.is_retryable());
}
