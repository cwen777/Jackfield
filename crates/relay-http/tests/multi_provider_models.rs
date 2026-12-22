use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
use relay_core::domain::RequestRecord;
use relay_core::secrets::MemorySecretBox;
use relay_core::{CoreConfig, RelayCore};
use relay_http::build_router;
use relay_http::state::HttpCfg;
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct TestApp {
    _dir: TempDir,
    core: Arc<RelayCore>,
    router: Router,
    token: String,
}

async fn setup() -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    admin.ensure_admin_token().await.expect("ensure token");
    let token = std::fs::read_to_string(core.admin_token_file())
        .expect("read token")
        .trim()
        .to_string();
    let router = build_router(core.clone(), HttpCfg::default());
    TestApp {
        _dir: dir,
        core,
        router,
        token,
    }
}

fn request(method: &str, uri: &str, token: Option<&str>, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    let body = match body {
        Some(value) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    builder.body(body).expect("build request")
}

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let response = router.clone().oneshot(request).await.expect("oneshot");
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };
    (status, headers, body)
}

async fn admin_json(
    app: &TestApp,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let (status, _, body) = send(&app.router, request(method, uri, Some(&app.token), body)).await;
    (status, body)
}

async fn create_provider(app: &TestApp, name: &str, base_url: &str, api_key: &str) -> String {
    let (status, created) = admin_json(
        app,
        "POST",
        "/api/providers",
        Some(json!({
            "name": name,
            "base_url": base_url,
            "key_strategy": "round_robin",
            "timeout_ms": 5000,
            "max_retries": 2,
            "api_keys": [{"label": "k1", "api_key": api_key, "weight": 1}]
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CREATED,
        "create provider {name}: {created}"
    );
    assert_eq!(created["name"], name);
    created["id"].as_str().expect("provider id").to_string()
}

async fn create_model(
    app: &TestApp,
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
) -> (StatusCode, Value) {
    admin_json(
        app,
        "POST",
        "/api/models",
        Some(json!({
            "public_name": public_name,
            "provider_id": provider_id,
            "upstream_name": upstream_name,
            "enabled": true
        })),
    )
    .await
}

async fn create_vkey(app: &TestApp, name: &str, model_ids: &[String]) -> String {
    let (status, created) = admin_json(
        app,
        "POST",
        "/api/virtual-keys",
        Some(json!({
            "name": name,
            "allowed_model_ids": model_ids
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create vkey {name}: {created}");
    created["key"].as_str().expect("vkey plaintext").to_string()
}

async fn v1_models(app: &TestApp, key: &str) -> Vec<String> {
    let auth = format!("Bearer {key}");
    let (status, _, body) = send(
        &app.router,
        request("GET", "/v1/models", None, None).with_header(header::AUTHORIZATION, &auth),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "v1 models: {body}");
    body["data"]
        .as_array()
        .expect("data array")
        .iter()
        .map(|item| item["id"].as_str().expect("model id").to_string())
        .collect()
}

async fn v1_models_body(app: &TestApp, key: &str) -> (StatusCode, HeaderMap, Value) {
    let auth = format!("Bearer {key}");
    send(
        &app.router,
        request("GET", "/v1/models", None, None).with_header(header::AUTHORIZATION, &auth),
    )
    .await
}

async fn v1_chat(app: &TestApp, key: &str, model: &str) -> (StatusCode, HeaderMap, Value) {
    let auth = format!("Bearer {key}");
    send(
        &app.router,
        request(
            "POST",
            "/v1/chat/completions",
            None,
            Some(json!({
                "model": model,
                "messages": [{"role": "user", "content": "hello"}]
            })),
        )
        .with_header(header::AUTHORIZATION, &auth),
    )
    .await
}

trait WithHeader {
    fn with_header(self, name: header::HeaderName, value: &str) -> Self;
}

impl WithHeader for Request<Body> {
    fn with_header(mut self, name: header::HeaderName, value: &str) -> Self {
        self.headers_mut().insert(
            name,
            header::HeaderValue::from_str(value).expect("header value"),
        );
        self
    }
}

async fn fetch_row(core: &Arc<RelayCore>, request_id: &str) -> RequestRecord {
    core.flush_usage().await;
    core.store()
        .get_request(request_id)
        .await
        .expect("get request")
        .unwrap_or_else(|| panic!("request row {request_id} missing"))
}

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

#[tokio::test]
async fn multi_provider_models_qualified_routing_and_logs() {
    let mock_a = MockServer::start(Script::new(Vec::<Action>::new()));
    let mock_b = MockServer::start(Script::new(Vec::<Action>::new()));
    let app = setup().await;
    let prov_a = create_provider(
        &app,
        "provA",
        &format!("{}/v1", mock_a.base_url),
        "sk-provA-1234567890",
    )
    .await;
    let prov_b = create_provider(
        &app,
        "provB",
        &format!("{}/v1", mock_b.base_url),
        "sk-provB-9876543210",
    )
    .await;

    let (status, model_a_body) = create_model(&app, &prov_a, "foo", "up-a").await;
    assert_eq!(status, StatusCode::CREATED, "model A foo: {model_a_body}");
    let model_a = model_a_body["id"].as_str().expect("model A id").to_string();
    let (status, model_b_body) = create_model(&app, &prov_b, "foo", "up-b").await;
    assert_eq!(status, StatusCode::CREATED, "model B foo: {model_b_body}");
    let model_b = model_b_body["id"].as_str().expect("model B id").to_string();
    assert_ne!(model_a, model_b);

    let (status, unique_body) = create_model(&app, &prov_a, "unique", "up-unique").await;
    assert_eq!(status, StatusCode::CREATED, "unique model: {unique_body}");
    let unique_id = unique_body["id"].as_str().expect("unique id").to_string();

    // Same public name on the same provider is still a conflict, as is a duplicate upstream name.
    let (status, dup_public) = create_model(&app, &prov_a, "foo", "up-other").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "duplicate public: {dup_public}"
    );
    assert_eq!(dup_public["error"]["code"], "conflict");
    let (status, dup_upstream) = create_model(&app, &prov_a, "other", "up-a").await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "duplicate upstream: {dup_upstream}"
    );
    assert_eq!(dup_upstream["error"]["code"], "conflict");

    let vk_both = create_vkey(&app, "both", &[model_a.clone(), model_b.clone()]).await;
    let vk_a = create_vkey(&app, "only-a", std::slice::from_ref(&model_a)).await;
    let vk_unique = create_vkey(&app, "unique", std::slice::from_ref(&unique_id)).await;

    // Every /v1/models entry is provider-qualified, including unique public names.
    assert_eq!(
        v1_models(&app, &vk_both).await,
        vec!["provA/foo".to_string(), "provB/foo".to_string()]
    );
    assert_eq!(v1_models(&app, &vk_a).await, vec!["provA/foo".to_string()]);
    assert_eq!(
        v1_models(&app, &vk_unique).await,
        vec!["provA/unique".to_string()]
    );

    // Entries carry provider metadata for both duplicated and unique public names.
    let (_, _, both_body) = v1_models_body(&app, &vk_both).await;
    assert_eq!(
        both_body["data"],
        json!([
            {
                "id": "provA/foo",
                "object": "model",
                "created": 0,
                "owned_by": "provA",
                "provider": "provA",
                "public_name": "foo",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"],
                "name": "foo",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image->text",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"]
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            },
            {
                "id": "provB/foo",
                "object": "model",
                "created": 0,
                "owned_by": "provB",
                "provider": "provB",
                "public_name": "foo",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"],
                "name": "foo",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image->text",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"]
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            }
        ])
    );
    let (_, _, unique_body) = v1_models_body(&app, &vk_unique).await;
    assert_eq!(
        unique_body["data"],
        json!([
            {
                "id": "provA/unique",
                "object": "model",
                "created": 0,
                "owned_by": "provA",
                "provider": "provA",
                "public_name": "unique",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"],
                "name": "unique",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image->text",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"]
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            }
        ])
    );

    // Qualified request to provider A reaches mock A with A's key and upstream model.
    let (status, headers, body) = v1_chat(&app, &vk_both, "provA/foo").await;
    assert_eq!(status, StatusCode::OK, "provA/foo: {body}");
    assert_eq!(mock_a.request_count(), 1);
    assert_eq!(mock_b.request_count(), 0);
    let rec_a = mock_a.last_request().expect("mock A request");
    assert_eq!(rec_a.body["model"], "up-a");
    assert_eq!(
        rec_a.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-provA-1234567890")
    );
    let request_id_a = header_value(&headers, "x-request-id")
        .expect("request id header")
        .to_string();
    let row_a = fetch_row(&app.core, &request_id_a).await;
    assert_eq!(row_a.outcome.as_str(), "success");
    assert_eq!(row_a.http_status, Some(200));
    assert_eq!(row_a.provider_id.as_deref(), Some(prov_a.as_str()));
    assert_eq!(row_a.provider_name.as_deref(), Some("provA"));
    assert_eq!(row_a.model_id.as_deref(), Some(model_a.as_str()));
    assert_eq!(row_a.public_model.as_deref(), Some("foo"));
    assert_eq!(row_a.upstream_model.as_deref(), Some("up-a"));

    // Qualified request to provider B reaches mock B only.
    let (status, headers, body) = v1_chat(&app, &vk_both, "provB/foo").await;
    assert_eq!(status, StatusCode::OK, "provB/foo: {body}");
    assert_eq!(mock_a.request_count(), 1);
    assert_eq!(mock_b.request_count(), 1);
    let rec_b = mock_b.last_request().expect("mock B request");
    assert_eq!(rec_b.body["model"], "up-b");
    assert_eq!(
        rec_b.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-provB-9876543210")
    );
    let request_id_b = header_value(&headers, "x-request-id")
        .expect("request id header")
        .to_string();
    let row_b = fetch_row(&app.core, &request_id_b).await;
    assert_eq!(row_b.outcome.as_str(), "success");
    assert_eq!(row_b.provider_id.as_deref(), Some(prov_b.as_str()));
    assert_eq!(row_b.provider_name.as_deref(), Some("provB"));
    assert_eq!(row_b.model_id.as_deref(), Some(model_b.as_str()));
    assert_eq!(row_b.public_model.as_deref(), Some("foo"));
    assert_eq!(row_b.upstream_model.as_deref(), Some("up-b"));

    // Bare ambiguous model returns 400 ambiguous_model with candidate qualified ids and no upstream call.
    let (status, _, body) = v1_chat(&app, &vk_both, "foo").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "bare foo: {body}");
    assert_eq!(body["error"]["code"], "ambiguous_model");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert_eq!(
        body["error"]["message"],
        "model 'foo' is provided by multiple providers; use one of: provA/foo, provB/foo"
    );
    let ambiguous_id = body["error"]["request_id"]
        .as_str()
        .expect("ambiguous request id")
        .to_string();
    assert_eq!(mock_a.request_count(), 1);
    assert_eq!(mock_b.request_count(), 1);
    let ambiguous_row = fetch_row(&app.core, &ambiguous_id).await;
    assert_eq!(ambiguous_row.http_status, Some(400));
    assert_eq!(ambiguous_row.outcome.as_str(), "error");
    assert_eq!(ambiguous_row.error_code.as_deref(), Some("ambiguous_model"));
    assert_eq!(ambiguous_row.public_model.as_deref(), Some("foo"));
    assert!(ambiguous_row.provider_id.is_none());

    // An unqualified unique model still works.
    let (status, headers, body) = v1_chat(&app, &vk_unique, "unique").await;
    assert_eq!(status, StatusCode::OK, "unique: {body}");
    assert_eq!(mock_a.request_count(), 2);
    let rec_unique = mock_a.last_request().expect("mock A unique request");
    assert_eq!(rec_unique.body["model"], "up-unique");
    let unique_request_id = header_value(&headers, "x-request-id")
        .expect("request id header")
        .to_string();
    let unique_row = fetch_row(&app.core, &unique_request_id).await;
    assert_eq!(unique_row.provider_id.as_deref(), Some(prov_a.as_str()));
    assert_eq!(unique_row.model_id.as_deref(), Some(unique_id.as_str()));
    assert_eq!(unique_row.public_model.as_deref(), Some("unique"));
    assert_eq!(unique_row.upstream_model.as_deref(), Some("up-unique"));

    // A key allowed only provider A's catalog row cannot call provider B's duplicate.
    let (status, _, body) = v1_chat(&app, &vk_a, "provB/foo").await;
    assert_eq!(
        status,
        StatusCode::FORBIDDEN,
        "provB/foo with A-only key: {body}"
    );
    assert_eq!(body["error"]["code"], "model_not_allowed");
    assert_eq!(mock_a.request_count(), 2);
    assert_eq!(mock_b.request_count(), 1);
    let denied_id = body["error"]["request_id"]
        .as_str()
        .expect("denied request id")
        .to_string();
    let denied_row = fetch_row(&app.core, &denied_id).await;
    assert_eq!(denied_row.http_status, Some(403));
    assert_eq!(denied_row.error_code.as_deref(), Some("model_not_allowed"));
    assert_eq!(denied_row.provider_id.as_deref(), Some(prov_b.as_str()));
    assert_eq!(denied_row.model_id.as_deref(), Some(model_b.as_str()));
    assert_eq!(denied_row.public_model.as_deref(), Some("foo"));

    // The same key can call provider A's qualified model.
    let (status, _, body) = v1_chat(&app, &vk_a, "provA/foo").await;
    assert_eq!(status, StatusCode::OK, "provA/foo with A-only key: {body}");
    assert_eq!(mock_a.request_count(), 3);
    assert_eq!(mock_b.request_count(), 1);

    // Bare ambiguous still returns 400 before any whitelist decision.
    let (status, _, body) = v1_chat(&app, &vk_a, "foo").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "ambiguous_model");
    assert_eq!(mock_a.request_count(), 3);
    assert_eq!(mock_b.request_count(), 1);
}

#[tokio::test]
async fn v1_models_exposes_stored_model_metadata() {
    let app = setup().await;
    let provider_id = create_provider(
        &app,
        "meta-prov",
        "http://127.0.0.1:9/v1",
        "sk-meta-1234567890",
    )
    .await;

    let (status, rich) = admin_json(
        &app,
        "POST",
        "/api/models",
        Some(json!({
            "public_name": "rich",
            "provider_id": provider_id,
            "upstream_name": "up-rich",
            "enabled": true,
            "context_window": 128000,
            "max_output_tokens": 8192,
            "input_modalities": ["text", "image", "audio"],
            "output_modalities": ["text", "audio"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create rich model: {rich}");
    let rich_id = rich["id"].as_str().expect("rich id").to_string();

    let (status, plain) = create_model(&app, &provider_id, "plain", "up-plain").await;
    assert_eq!(status, StatusCode::CREATED, "create plain model: {plain}");
    let plain_id = plain["id"].as_str().expect("plain id").to_string();

    let (status, empty) = admin_json(
        &app,
        "POST",
        "/api/models",
        Some(json!({
            "public_name": "empty",
            "provider_id": provider_id,
            "upstream_name": "up-empty",
            "enabled": true,
            "input_modalities": [],
            "output_modalities": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create empty model: {empty}");
    let empty_id = empty["id"].as_str().expect("empty id").to_string();

    let (status, mixed) = admin_json(
        &app,
        "POST",
        "/api/models",
        Some(json!({
            "public_name": "mixed",
            "provider_id": provider_id,
            "upstream_name": "up-mixed",
            "enabled": true,
            "input_modalities": ["text", 7, null, "image"],
            "output_modalities": ["text", false, "audio"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create mixed model: {mixed}");
    let mixed_id = mixed["id"].as_str().expect("mixed id").to_string();

    let vkey = create_vkey(&app, "meta", &[rich_id, plain_id, empty_id, mixed_id]).await;
    let (status, _, body) = v1_models_body(&app, &vkey).await;
    assert_eq!(status, StatusCode::OK, "v1 models: {body}");
    assert_eq!(
        body["data"],
        json!([
            {
                "id": "meta-prov/empty",
                "object": "model",
                "created": 0,
                "owned_by": "meta-prov",
                "provider": "meta-prov",
                "public_name": "empty",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": [],
                "output_modalities": [],
                "name": "empty",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": null,
                    "input_modalities": [],
                    "output_modalities": []
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            },
            {
                "id": "meta-prov/mixed",
                "object": "model",
                "created": 0,
                "owned_by": "meta-prov",
                "provider": "meta-prov",
                "public_name": "mixed",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": ["text", 7, null, "image"],
                "output_modalities": ["text", false, "audio"],
                "name": "mixed",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image->text+audio",
                    "input_modalities": ["text", 7, null, "image"],
                    "output_modalities": ["text", false, "audio"]
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            },
            {
                "id": "meta-prov/plain",
                "object": "model",
                "created": 0,
                "owned_by": "meta-prov",
                "provider": "meta-prov",
                "public_name": "plain",
                "context_window": null,
                "max_output_tokens": null,
                "input_modalities": ["text", "image"],
                "output_modalities": ["text"],
                "name": "plain",
                "context_length": null,
                "max_completion_tokens": null,
                "top_provider": {
                    "context_length": null,
                    "max_completion_tokens": null,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image->text",
                    "input_modalities": ["text", "image"],
                    "output_modalities": ["text"]
                },
                "limit": {
                    "context": null,
                    "output": null
                }
            },
            {
                "id": "meta-prov/rich",
                "object": "model",
                "created": 0,
                "owned_by": "meta-prov",
                "provider": "meta-prov",
                "public_name": "rich",
                "context_window": 128000,
                "max_output_tokens": 8192,
                "input_modalities": ["text", "image", "audio"],
                "output_modalities": ["text", "audio"],
                "name": "rich",
                "context_length": 128000,
                "max_completion_tokens": 8192,
                "top_provider": {
                    "context_length": 128000,
                    "max_completion_tokens": 8192,
                    "is_moderated": false
                },
                "architecture": {
                    "modality": "text+image+audio->text+audio",
                    "input_modalities": ["text", "image", "audio"],
                    "output_modalities": ["text", "audio"]
                },
                "limit": {
                    "context": 128000,
                    "output": 8192
                }
            }
        ])
    );
}

#[tokio::test]
async fn provider_name_with_slash_returns_422_validation_error() {
    let app = setup().await;
    let (status, body) = admin_json(
        &app,
        "POST",
        "/api/providers",
        Some(json!({
            "name": "bad/name",
            "base_url": "http://127.0.0.1:9/v1"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "create slash: {body}"
    );
    assert_eq!(body["error"]["code"], "validation_error");
    assert!(body["error"]["message"]
        .as_str()
        .expect("message")
        .contains('/'));

    let provider_id = create_provider(
        &app,
        "good-name",
        "http://127.0.0.1:9/v1",
        "sk-good-1234567890",
    )
    .await;
    let (status, body) = admin_json(
        &app,
        "PATCH",
        &format!("/api/providers/{provider_id}"),
        Some(json!({"name": "bad/name"})),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::UNPROCESSABLE_ENTITY,
        "update slash: {body}"
    );
    assert_eq!(body["error"]["code"], "validation_error");

    let (status, provider) =
        admin_json(&app, "GET", &format!("/api/providers/{provider_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(provider["name"], "good-name");
}
