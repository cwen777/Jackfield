use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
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
    let _ = core;
    TestApp {
        _dir: dir,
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

async fn create_provider(app: &TestApp, base_url: &str) -> String {
    let (status, created) = admin_json(
        app,
        "POST",
        "/api/providers",
        Some(json!({
            "name": "mock-provider",
            "base_url": base_url,
            "key_strategy": "round_robin",
            "timeout_ms": 5000,
            "max_retries": 2,
            "api_keys": [{"label": "k1", "api_key": "sk-http1234567890abcd", "weight": 1}]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create provider: {created}");
    created["id"].as_str().expect("provider id").to_string()
}

async fn create_model(
    app: &TestApp,
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
    enabled: bool,
) -> String {
    let (status, created) = admin_json(
        app,
        "POST",
        "/api/models",
        Some(json!({
            "public_name": public_name,
            "provider_id": provider_id,
            "upstream_name": upstream_name,
            "enabled": enabled
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create model: {created}");
    created["id"].as_str().expect("model id").to_string()
}

fn chat_request(model: &str) -> Value {
    json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}]
    })
}

async fn v1_chat(app: &TestApp, key: &str, model: &str) -> (StatusCode, Value) {
    let auth = format!("Bearer {key}");
    let (status, _, body) = send(
        &app.router,
        request(
            "POST",
            "/v1/chat/completions",
            None,
            Some(chat_request(model)),
        )
        .with_auth(&auth),
    )
    .await;
    (status, body)
}

trait WithAuth {
    fn with_auth(self, value: &str) -> Self;
}

impl WithAuth for Request<Body> {
    fn with_auth(mut self, value: &str) -> Self {
        self.headers_mut().insert(
            header::AUTHORIZATION,
            header::HeaderValue::from_str(value).expect("auth header"),
        );
        self
    }
}

async fn v1_models(app: &TestApp, key: &str) -> Vec<String> {
    let auth = format!("Bearer {key}");
    let (status, _, body) = send(
        &app.router,
        request("GET", "/v1/models", None, None).with_auth(&auth),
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

fn upstream_chat(id: &str) -> Action {
    Action::ChatNonStream {
        status: 200,
        body: json!({
            "id": id,
            "object": "chat.completion",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}
        }),
        delay_ms: None,
        headers: HashMap::new(),
    }
}

#[tokio::test]
async fn model_group_crud_endpoints_with_auth_and_envelopes() {
    let app = setup().await;

    let (status, _, body) =
        send(&app.router, request("GET", "/api/model-groups", None, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "invalid_admin_token");

    let provider_id = create_provider(&app, "http://127.0.0.1:9/v1").await;
    let model_a = create_model(&app, &provider_id, "public-a", "up-a", true).await;
    let model_b = create_model(&app, &provider_id, "public-b", "up-b", true).await;

    let (status, created) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({
            "name": "  group-a  ",
            "description": "first group",
            "model_ids": [model_a, model_a]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create group: {created}");
    assert!(created["id"].is_i64());
    let group_id = created["id"].as_i64().expect("group id");
    assert_eq!(created["name"], "group-a");
    assert_eq!(created["description"], "first group");
    assert_eq!(created["model_ids"], json!([model_a]));
    assert_eq!(created["model_count"], 1);
    assert!(created["created_at"].is_i64());
    assert!(created["updated_at"].is_i64());

    let (status, listed) = admin_json(&app, "GET", "/api/model-groups", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().expect("list").len(), 1);
    assert_eq!(listed[0]["id"], group_id);

    let (status, fetched) =
        admin_json(&app, "GET", &format!("/api/model-groups/{group_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched, created);

    let (status, updated) = admin_json(
        &app,
        "PATCH",
        &format!("/api/model-groups/{group_id}"),
        Some(json!({
            "name": "group-b",
            "description": "updated",
            "model_ids": [model_a, model_b]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "update group: {updated}");
    assert_eq!(updated["name"], "group-b");
    assert_eq!(updated["description"], "updated");
    assert_eq!(updated["model_count"], 2);
    let updated_ids: HashSet<String> = updated["model_ids"]
        .as_array()
        .expect("model_ids")
        .iter()
        .map(|value| value.as_str().expect("model id").to_string())
        .collect();
    assert_eq!(
        updated_ids,
        [model_a.clone(), model_b.clone()].into_iter().collect()
    );

    let (status, partial) = admin_json(
        &app,
        "PATCH",
        &format!("/api/model-groups/{group_id}"),
        Some(json!({"description": "only-description"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(partial["name"], "group-b");
    assert_eq!(partial["description"], "only-description");
    assert_eq!(partial["model_count"], 2);

    let (status, conflict) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({"name": "group-b"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "conflict");
    assert_eq!(conflict["error"]["type"], "conflict_error");
    assert!(conflict["error"]["request_id"].is_string());

    let (status, unprocessable) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({"name": "bad-models", "model_ids": ["missing-model"]})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(unprocessable["error"]["code"], "validation_error");
    assert_eq!(unprocessable["error"]["type"], "invalid_request_error");

    let (status, blank_name) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({"name": "   "})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(blank_name["error"]["code"], "validation_error");

    let long_description = "x".repeat(2001);
    let (status, too_long) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({"name": "long-desc", "description": long_description})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(too_long["error"]["code"], "validation_error");

    let (status, missing) = admin_json(&app, "GET", "/api/model-groups/999999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");
    assert_eq!(missing["error"]["type"], "invalid_request_error");

    let (status, missing) = admin_json(&app, "GET", "/api/model-groups/not-a-number", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");

    let (status, missing_patch) = admin_json(
        &app,
        "PATCH",
        "/api/model-groups/999999",
        Some(json!({"name": "nope"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing_patch["error"]["code"], "not_found");

    let (status, missing_delete) =
        admin_json(&app, "DELETE", "/api/model-groups/999999", None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing_delete["error"]["code"], "not_found");

    let (status, _, deleted) = send(
        &app.router,
        request(
            "DELETE",
            &format!("/api/model-groups/{group_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(deleted, Value::Null);

    let (status, gone) =
        admin_json(&app, "GET", &format!("/api/model-groups/{group_id}"), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(gone["error"]["code"], "not_found");
}

#[tokio::test]
async fn group_bound_vkey_effective_models_and_hot_reload() {
    let mock = MockServer::start(Script::new(vec![
        upstream_chat("chat-group"),
        upstream_chat("chat-added"),
        upstream_chat("chat-explicit"),
    ]));
    let app = setup().await;
    let provider_id = create_provider(&app, &format!("{}/v1", mock.base_url)).await;
    let m_in = create_model(&app, &provider_id, "public-in-group", "up-in-group", true).await;
    let m_added = create_model(&app, &provider_id, "public-added", "up-added", true).await;
    let m_outside = create_model(&app, &provider_id, "public-outside", "up-outside", true).await;
    let m_disabled =
        create_model(&app, &provider_id, "public-disabled", "up-disabled", false).await;

    let (status, group) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({
            "name": "group-hot",
            "description": "hot reload group",
            "model_ids": [m_in, m_disabled]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create group: {group}");
    let group_id = group["id"].as_i64().expect("group id");

    let (status, created_vk) = admin_json(
        &app,
        "POST",
        "/api/virtual-keys",
        Some(json!({
            "name": "group-client",
            "allowed_model_ids": [m_outside],
            "group_id": group_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create vkey: {created_vk}");
    let key = created_vk["key"]
        .as_str()
        .expect("plaintext key")
        .to_string();
    let vk_id = created_vk["id"].as_str().expect("vkey id").to_string();
    assert_eq!(created_vk["group_id"], group_id);
    assert_eq!(created_vk["group_name"], "group-hot");
    assert_eq!(created_vk["allowed_model_ids"], json!([m_outside]));
    assert_eq!(created_vk["active_concurrency"], 0);
    assert!(created_vk.get("key_hash").is_none());

    let (status, listed_vks) = admin_json(&app, "GET", "/api/virtual-keys", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed_vks[0]["group_id"], group_id);
    assert_eq!(listed_vks[0]["group_name"], "group-hot");
    assert_eq!(listed_vks[0]["active_concurrency"], 0);
    assert!(!listed_vks.to_string().contains(&key));

    let (status, fetched_vk) =
        admin_json(&app, "GET", &format!("/api/virtual-keys/{vk_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_vk["group_id"], group_id);
    assert_eq!(fetched_vk["group_name"], "group-hot");
    assert_eq!(fetched_vk["active_concurrency"], 0);

    // Unknown group references are rejected with the validation envelope.
    let (status, bad_vk) = admin_json(
        &app,
        "POST",
        "/api/virtual-keys",
        Some(json!({"name": "bad-group", "group_id": 999999})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_vk["error"]["code"], "validation_error");
    let (status, bad_patch) = admin_json(
        &app,
        "PATCH",
        &format!("/api/virtual-keys/{vk_id}"),
        Some(json!({"group_id": 999999})),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(bad_patch["error"]["code"], "validation_error");

    // Group models are enabled-filtered; explicit whitelist is unioned in.
    assert_eq!(
        v1_models(&app, &key).await,
        vec![
            "mock-provider/public-in-group".to_string(),
            "mock-provider/public-outside".to_string()
        ]
    );

    // Model outside group and explicit whitelist is denied before any upstream call.
    let (status, denied) = v1_chat(&app, &key, "public-added").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["error"]["code"], "model_not_allowed");
    assert_eq!(mock.request_count(), 0);

    // Model in group but not explicit whitelist succeeds against relay-mock.
    let (status, allowed) = v1_chat(&app, &key, "public-in-group").await;
    assert_eq!(status, StatusCode::OK, "in-group chat: {allowed}");
    assert_eq!(allowed["id"], "chat-group");
    assert_eq!(mock.request_count(), 1);

    // Adding a model to the group via PATCH allows it immediately without restart.
    let (status, patched) = admin_json(
        &app,
        "PATCH",
        &format!("/api/model-groups/{group_id}"),
        Some(json!({"model_ids": [m_in, m_added]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch group: {patched}");
    assert_eq!(patched["model_count"], 2);
    let (status, added) = v1_chat(&app, &key, "public-added").await;
    assert_eq!(status, StatusCode::OK, "added model chat: {added}");
    assert_eq!(added["id"], "chat-added");
    assert_eq!(mock.request_count(), 2);

    // Removing a model from the group denies it immediately.
    let (status, patched) = admin_json(
        &app,
        "PATCH",
        &format!("/api/model-groups/{group_id}"),
        Some(json!({"model_ids": [m_added]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched["model_count"], 1);
    let (status, denied) = v1_chat(&app, &key, "public-in-group").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["error"]["code"], "model_not_allowed");
    assert_eq!(mock.request_count(), 2);
    assert_eq!(
        v1_models(&app, &key).await,
        vec![
            "mock-provider/public-added".to_string(),
            "mock-provider/public-outside".to_string()
        ]
    );

    // Clearing group_id falls back to the explicit whitelist only.
    let (status, cleared) = admin_json(
        &app,
        "PATCH",
        &format!("/api/virtual-keys/{vk_id}"),
        Some(json!({"group_id": null})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "clear group: {cleared}");
    assert_eq!(cleared["group_id"], Value::Null);
    assert_eq!(cleared["group_name"], Value::Null);
    assert_eq!(cleared["active_concurrency"], 0);
    assert_eq!(
        v1_models(&app, &key).await,
        vec!["mock-provider/public-outside".to_string()]
    );
    let (status, denied) = v1_chat(&app, &key, "public-added").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["error"]["code"], "model_not_allowed");
    assert_eq!(mock.request_count(), 2);
    let (status, explicit) = v1_chat(&app, &key, "public-outside").await;
    assert_eq!(status, StatusCode::OK, "explicit chat: {explicit}");
    assert_eq!(explicit["id"], "chat-explicit");
    assert_eq!(mock.request_count(), 3);

    // Re-bind, then deleting the group nullifies the binding in API responses.
    let (status, rebound) = admin_json(
        &app,
        "PATCH",
        &format!("/api/virtual-keys/{vk_id}"),
        Some(json!({"group_id": group_id})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rebind group: {rebound}");
    assert_eq!(rebound["group_id"], group_id);
    assert_eq!(rebound["group_name"], "group-hot");

    let (status, _, _) = send(
        &app.router,
        request(
            "DELETE",
            &format!("/api/model-groups/{group_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, after_delete) =
        admin_json(&app, "GET", &format!("/api/virtual-keys/{vk_id}"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after_delete["group_id"], Value::Null);
    assert_eq!(after_delete["group_name"], Value::Null);
    assert_eq!(
        v1_models(&app, &key).await,
        vec!["mock-provider/public-outside".to_string()]
    );
    let (status, denied) = v1_chat(&app, &key, "public-added").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["error"]["code"], "model_not_allowed");
    assert_eq!(mock.request_count(), 3);
}

#[tokio::test]
async fn rotate_preserves_group_binding_and_whitelist_effects() {
    let mock = MockServer::start(Script::new(vec![
        upstream_chat("chat-in-group"),
        upstream_chat("chat-outside"),
    ]));
    let app = setup().await;
    let provider_id = create_provider(&app, &format!("{}/v1", mock.base_url)).await;
    let m_in = create_model(&app, &provider_id, "public-in-group", "up-in-group", true).await;
    let m_outside = create_model(&app, &provider_id, "public-outside", "up-outside", true).await;
    let _m_other = create_model(&app, &provider_id, "public-other", "up-other", true).await;

    let (status, group) = admin_json(
        &app,
        "POST",
        "/api/model-groups",
        Some(json!({
            "name": "rotate-group",
            "description": "rotate",
            "model_ids": [m_in]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create group: {group}");
    let group_id = group["id"].as_i64().expect("group id");

    let (status, created_vk) = admin_json(
        &app,
        "POST",
        "/api/virtual-keys",
        Some(json!({
            "name": "group-rotate-client",
            "allowed_model_ids": [m_outside],
            "group_id": group_id
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create vkey: {created_vk}");
    let old_key = created_vk["key"]
        .as_str()
        .expect("old plaintext key")
        .to_string();
    let vk_id = created_vk["id"].as_str().expect("vkey id").to_string();

    let (status, rotated) = admin_json(
        &app,
        "POST",
        &format!("/api/virtual-keys/{vk_id}/rotate"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rotate: {rotated}");
    let new_key = rotated["key"]
        .as_str()
        .expect("rotated plaintext key")
        .to_string();
    assert_ne!(new_key, old_key);
    assert_eq!(rotated["id"], vk_id);
    assert_eq!(rotated["group_id"], group_id);
    assert_eq!(rotated["group_name"], "rotate-group");
    assert_eq!(rotated["allowed_model_ids"], json!([m_outside]));
    assert_eq!(rotated["allowed_models"], json!(["public-outside"]));
    assert_eq!(rotated["has_plaintext"], true);
    assert_eq!(rotated["active_concurrency"], 0);
    assert!(rotated.get("key_hash").is_none());

    let (status, _, old_body) = send(
        &app.router,
        request("GET", "/v1/models", Some(&old_key), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(old_body["error"]["code"], "invalid_api_key");

    assert_eq!(
        v1_models(&app, &new_key).await,
        vec![
            "mock-provider/public-in-group".to_string(),
            "mock-provider/public-outside".to_string()
        ]
    );

    let (status, denied) = v1_chat(&app, &new_key, "public-other").await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(denied["error"]["code"], "model_not_allowed");
    assert_eq!(mock.request_count(), 0);

    let (status, allowed) = v1_chat(&app, &new_key, "public-in-group").await;
    assert_eq!(status, StatusCode::OK, "group chat after rotate: {allowed}");
    assert_eq!(allowed["id"], "chat-in-group");
    assert_eq!(mock.request_count(), 1);

    let (status, allowed) = v1_chat(&app, &new_key, "public-outside").await;
    assert_eq!(
        status,
        StatusCode::OK,
        "whitelist chat after rotate: {allowed}"
    );
    assert_eq!(allowed["id"], "chat-outside");
    assert_eq!(mock.request_count(), 2);
}
