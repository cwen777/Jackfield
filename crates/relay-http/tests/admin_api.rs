use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Body;
use axum::http::{header, HeaderMap, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
use relay_core::metadata::ModelsDevConfig;
use relay_core::secrets::MemorySecretBox;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_http::state::HttpCfg;
use relay_http::{build_router, serve};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::net::TcpListener;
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
    cfg.test_hooks.models_dev = Some(ModelsDevConfig::disabled(dir.path()));
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    admin.ensure_admin_token().await.expect("ensure token");
    let token = std::fs::read_to_string(core.admin_token_file())
        .expect("read token file")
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

fn request_with_headers(
    method: &str,
    uri: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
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

fn header_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

async fn create_provider(app: &TestApp, base_url: &str, key: &str) -> (StatusCode, Value) {
    let (status, _, body) = send(
        &app.router,
        request(
            "POST",
            "/api/providers",
            Some(&app.token),
            Some(json!({
                "name": "mock-provider",
                "base_url": base_url,
                "key_strategy": "round_robin",
                "timeout_ms": 5000,
                "max_retries": 2,
                "api_keys": [{"label": "k1", "api_key": key, "weight": 1}]
            })),
        ),
    )
    .await;
    (status, body)
}

#[tokio::test]
async fn unauthorized_returns_401_envelope_with_request_id() {
    let app = setup().await;
    let (status, headers, body) =
        send(&app.router, request("GET", "/api/providers", None, None)).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "invalid_admin_token");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    assert!(body["error"]["message"].is_string());
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("error envelope request_id");
    assert!(!request_id.is_empty());
    assert_eq!(header_value(&headers, "x-request-id"), Some(request_id));

    let (status, _, body) = send(
        &app.router,
        request("GET", "/api/providers", Some("wrong-token"), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(body["error"]["code"], "invalid_admin_token");

    // X-Admin-Token header is accepted too.
    let (status, _, _) = send(
        &app.router,
        request_with_headers(
            "GET",
            "/api/providers",
            &[("x-admin-token", &app.token)],
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn custom_request_id_is_echoed_in_header_and_envelope() {
    let app = setup().await;
    let (status, headers, body) = send(
        &app.router,
        request_with_headers(
            "GET",
            "/api/providers",
            &[("x-request-id", "abc-123")],
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(header_value(&headers, "x-request-id"), Some("abc-123"));
    assert_eq!(body["error"]["request_id"], "abc-123");

    // Invalid request ids (bad characters) are replaced with a generated id.
    let (status, headers, body) = send(
        &app.router,
        request_with_headers(
            "GET",
            "/api/providers",
            &[("x-request-id", "bad id!")],
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let generated = header_value(&headers, "x-request-id")
        .expect("generated request id header")
        .to_string();
    assert_ne!(generated, "bad id!");
    assert_eq!(body["error"]["request_id"], generated);
    assert_eq!(generated.len(), 36);

    // Success responses also echo the request id.
    let (status, headers, body) = send(
        &app.router,
        request_with_headers("GET", "/api/health", &[("x-request-id", "health-42")], None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["ok"], true);
    assert!(body["version"].is_string());
    assert_eq!(header_value(&headers, "x-request-id"), Some("health-42"));
}

#[tokio::test]
async fn provider_crud_flow_and_key_redaction() {
    let app = setup().await;
    let key_one = "sk-http1234567890abcd";
    let (status, created) = create_provider(&app, "http://127.0.0.1:9/v1", key_one).await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = created["id"].as_str().expect("provider id").to_string();
    assert_eq!(created["name"], "mock-provider");
    assert_eq!(created["keys"].as_array().expect("keys array").len(), 1);
    assert_eq!(created["keys"][0]["key_hint"], "sk-***abcd");
    assert!(!created.to_string().contains(key_one));

    let (status, _, listed) = send(
        &app.router,
        request("GET", "/api/providers", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().expect("list array").len(), 1);
    assert!(!listed.to_string().contains(key_one));

    let (status, _, updated) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{provider_id}"),
            Some(&app.token),
            Some(json!({"name": "renamed-provider", "timeout_ms": 7000})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["name"], "renamed-provider");
    assert_eq!(updated["timeout_ms"], 7000);

    let (status, _, added_key) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/keys"),
            Some(&app.token),
            Some(json!({"label": "second", "api_key": "sk-http9999999999wxyz"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(added_key["key_hint"], "sk-***wxyz");
    let key_id = added_key["id"].as_str().expect("key id").to_string();

    let (status, _, patched_key) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{provider_id}/keys/{key_id}"),
            Some(&app.token),
            Some(json!({"label": "second-renamed", "weight": 3, "enabled": false})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(patched_key["label"], "second-renamed");
    assert_eq!(patched_key["weight"], 3);
    assert_eq!(patched_key["enabled"], false);

    let (status, _, reset) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/keys/{key_id}/reset-cooldown"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(reset["cooldown_until"], 0);

    let (status, _, _) = send(
        &app.router,
        request(
            "DELETE",
            &format!("/api/providers/{provider_id}/keys/{key_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _, detail) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/providers/{provider_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(detail["keys"].as_array().expect("keys").len(), 1);

    let (status, _, _) = send(
        &app.router,
        request(
            "DELETE",
            &format!("/api/providers/{provider_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, headers, missing) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/providers/{provider_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");
    assert_eq!(missing["error"]["type"], "invalid_request_error");
    assert!(missing["error"]["message"].is_string());
    let request_id = missing["error"]["request_id"]
        .as_str()
        .expect("request id in error");
    assert_eq!(header_value(&headers, "x-request-id"), Some(request_id));
}

#[tokio::test]
async fn virtual_keys_and_model_whitelist_endpoints() {
    let app = setup().await;
    let (status, provider) =
        create_provider(&app, "http://127.0.0.1:9/v1", "sk-1234567890abcdef").await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, model_one) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-one",
                "provider_id": provider_id,
                "upstream_name": "upstream-one",
                "context_window": 8192,
                "capabilities": {"tools": true}
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(model_one["public_name"], "public-one");
    let model_one_id = model_one["id"].as_str().expect("model id").to_string();

    let (status, _, model_two) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-two",
                "provider_id": provider_id,
                "upstream_name": "upstream-two"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let model_two_id = model_two["id"].as_str().expect("model id").to_string();

    let (status, _, created_vk) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys",
            Some(&app.token),
            Some(json!({
                "name": "client-one",
                "allowed_model_ids": [model_one_id]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let plaintext_key = created_vk["key"]
        .as_str()
        .expect("one-time plaintext key")
        .to_string();
    assert!(plaintext_key.starts_with("rk-"));
    assert!(created_vk.get("key_hash").is_none());
    let vk_id = created_vk["id"].as_str().expect("vkey id").to_string();
    let vk_hint = created_vk["key_hint"]
        .as_str()
        .expect("vkey hint")
        .to_string();
    assert_eq!(created_vk["allowed_model_ids"], json!([model_one_id]));
    assert_eq!(created_vk["active_concurrency"], 0);

    let (status, _, listed_vks) = send(
        &app.router,
        request("GET", "/api/virtual-keys", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed_vks.as_array().expect("vkeys").len(), 1);
    assert_eq!(listed_vks[0]["key_hint"], vk_hint);
    assert_eq!(listed_vks[0]["active_concurrency"], 0);
    assert!(!listed_vks.to_string().contains(&plaintext_key));

    let (status, _, updated_vk) = send(
        &app.router,
        request(
            "PUT",
            &format!("/api/virtual-keys/{vk_id}/models"),
            Some(&app.token),
            Some(json!({"model_ids": [model_two_id]})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated_vk["allowed_model_ids"], json!([model_two_id]));
    assert_eq!(updated_vk["allowed_models"], json!(["public-two"]));
    assert_eq!(updated_vk["active_concurrency"], 0);

    let (status, _, models) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/models?provider_id={provider_id}&enabled=true"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(models.as_array().expect("models").len(), 2);

    let (status, _, _) = send(
        &app.router,
        request(
            "DELETE",
            &format!("/api/virtual-keys/{vk_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn discover_and_test_provider_endpoints() {
    let server = MockServer::start(Script::new(vec![
        Action::Models {
            status: 200,
            ids: vec!["discover-a".to_string(), "discover-b".to_string()],
            items: Vec::new(),
        },
        Action::Models {
            status: 200,
            ids: vec!["probe".to_string()],
            items: Vec::new(),
        },
        Action::Models {
            status: 500,
            ids: Vec::new(),
            items: Vec::new(),
        },
    ]));
    let app = setup().await;
    let (status, provider) = create_provider(
        &app,
        &format!("{}/v1", server.base_url),
        "sk-test1234567890abcdef",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, discovered) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/discover"),
            Some(&app.token),
            Some(json!({"import": true, "default_enabled": true})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(discovered["models"], json!(["discover-a", "discover-b"]));
    let details = discovered["details"].as_array().expect("details");
    assert_eq!(details.len(), 2);
    assert_eq!(details[0]["id"], "discover-a");
    assert_eq!(details[0]["context_window"], 256_000);
    assert_eq!(details[0]["context_source"], "default");
    assert!(details[0]["max_output_tokens"].is_null());
    assert!(details[0]["max_output_source"].is_null());
    assert!(details[0]["input_modalities"].is_null());
    assert!(details[0]["output_modalities"].is_null());
    assert_eq!(details[0]["discovered_meta"]["id"], "discover-a");
    assert_eq!(details[1]["id"], "discover-b");
    assert_eq!(
        discovered["imported"].as_array().expect("imported").len(),
        2
    );
    assert_eq!(discovered["imported"][0]["context_window"], 256_000);
    assert_eq!(
        discovered["imported"][0]["input_modalities"],
        json!(["text", "image"])
    );
    assert_eq!(
        discovered["imported"][0]["output_modalities"],
        json!(["text"])
    );

    let (status, _, ok_result) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/test"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ok_result["ok"], true);
    assert_eq!(ok_result["status"], 200);
    assert!(ok_result["latency_ms"].is_u64());

    let (status, _, failed_result) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/test"),
            Some(&app.token),
            Some(json!({})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(failed_result["ok"], false);
    assert_eq!(failed_result["status"], 500);
    assert!(failed_result["error"].is_string());
    assert_eq!(server.request_count(), 3);
}

#[tokio::test]
async fn validation_errors_conflicts_and_unknown_routes_use_envelopes() {
    let app = setup().await;

    // Malformed JSON body.
    let bad_request = Request::builder()
        .method("POST")
        .uri("/api/providers")
        .header(header::AUTHORIZATION, format!("Bearer {}", app.token))
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from("{not-json"))
        .expect("build request");
    let (status, headers, body) = send(&app.router, bad_request).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "validation_error");
    assert_eq!(body["error"]["type"], "invalid_request_error");
    let request_id = body["error"]["request_id"]
        .as_str()
        .expect("error request id");
    assert_eq!(header_value(&headers, "x-request-id"), Some(request_id));

    // Field validation.
    let (status, _, body) = send(
        &app.router,
        request(
            "POST",
            "/api/providers",
            Some(&app.token),
            Some(json!({
                "name": "bad-timeout",
                "base_url": "http://127.0.0.1:9/v1",
                "timeout_ms": 10
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "validation_error");

    // Conflict on duplicate name.
    let (status, _) = create_provider(&app, "http://127.0.0.1:9/v1", "sk-1234567890abcdef").await;
    assert_eq!(status, StatusCode::CREATED);
    let (status, _, conflict) = send(
        &app.router,
        request(
            "POST",
            "/api/providers",
            Some(&app.token),
            Some(json!({
                "name": "mock-provider",
                "base_url": "http://127.0.0.1:10/v1"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(conflict["error"]["code"], "conflict");
    assert_eq!(conflict["error"]["type"], "conflict_error");
    assert!(conflict["error"]["request_id"].is_string());

    // Unprocessable reference on virtual key whitelist.
    let (status, _, unprocessable) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys",
            Some(&app.token),
            Some(json!({
                "name": "bad-client",
                "allowed_model_ids": ["does-not-exist"]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(unprocessable["error"]["code"], "validation_error");
    assert_eq!(unprocessable["error"]["type"], "invalid_request_error");
    assert!(unprocessable["error"]["request_id"].is_string());

    // Unknown /api route.
    let (status, _, missing) = send(
        &app.router,
        request("GET", "/api/does-not-exist", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");
    assert_eq!(missing["error"]["type"], "invalid_request_error");
    assert!(missing["error"]["message"].is_string());
    assert!(missing["error"]["request_id"].is_string());

    // Unknown /v1 route is a JSON envelope too.
    let (status, _, v1_body) = send(&app.router, request("GET", "/v1/unknown", None, None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert!(v1_body["error"].is_object());
    assert!(v1_body["error"]["request_id"].is_string());
}

#[tokio::test]
async fn login_logout_rotate_and_settings_endpoints() {
    let app = setup().await;
    let (status, _, login_ok) = send(
        &app.router,
        request(
            "POST",
            "/api/auth/login",
            None,
            Some(json!({"token": app.token})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(login_ok["ok"], true);

    let (status, _, login_bad) = send(
        &app.router,
        request(
            "POST",
            "/api/auth/login",
            None,
            Some(json!({"token": "nope"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(login_bad["error"]["code"], "invalid_admin_token");
    assert!(login_bad["error"]["request_id"].is_string());

    let (status, _, logout) = send(
        &app.router,
        request("POST", "/api/auth/logout", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(logout["ok"], true);

    let (status, _, settings) = send(
        &app.router,
        request("GET", "/api/settings", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(settings["bind"], "127.0.0.1:8402");
    assert_eq!(settings["log_retention_days"], 90);

    let (status, _, updated) = send(
        &app.router,
        request(
            "PATCH",
            "/api/settings",
            Some(&app.token),
            Some(json!({"bind": "localhost:9999", "log_retention_days": 7})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["bind"], "localhost:9999");
    assert_eq!(updated["log_retention_days"], 7);
    assert_eq!(updated["restart_required"], json!(["bind"]));

    let (status, _, rotated) = send(
        &app.router,
        request("POST", "/api/auth/rotate-token", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let new_token = rotated["token"].as_str().expect("new token").to_string();
    assert_ne!(new_token, app.token);

    let (status, _, _) = send(
        &app.router,
        request("GET", "/api/providers", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, _, _) = send(
        &app.router,
        request("GET", "/api/providers", Some(&new_token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn cors_applies_to_api_only() {
    let app = setup().await;
    let (status, headers, _) = send(
        &app.router,
        request_with_headers(
            "OPTIONS",
            "/api/providers",
            &[
                ("origin", "tauri://localhost"),
                ("access-control-request-method", "GET"),
                ("access-control-request-headers", "authorization"),
            ],
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        header_value(&headers, "access-control-allow-origin"),
        Some("tauri://localhost")
    );

    let (_, headers, _) = send(
        &app.router,
        request_with_headers(
            "OPTIONS",
            "/api/providers",
            &[
                ("origin", "http://localhost:5173"),
                ("access-control-request-method", "GET"),
            ],
            None,
        ),
    )
    .await;
    assert_eq!(
        header_value(&headers, "access-control-allow-origin"),
        Some("http://localhost:5173")
    );

    let (_, headers, _) = send(
        &app.router,
        request_with_headers(
            "OPTIONS",
            "/api/providers",
            &[
                ("origin", "http://evil.example"),
                ("access-control-request-method", "GET"),
            ],
            None,
        ),
    )
    .await;
    assert!(header_value(&headers, "access-control-allow-origin").is_none());

    let (_, headers, _) = send(
        &app.router,
        request_with_headers(
            "GET",
            "/v1/unknown",
            &[("origin", "tauri://localhost")],
            None,
        ),
    )
    .await;
    assert!(header_value(&headers, "access-control-allow-origin").is_none());
}

#[tokio::test]
async fn discover_details_exposes_upstream_metadata_for_import() {
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec!["meta-x".to_string()],
        items: vec![json!({
            "id": "meta-x",
            "context_length": 128000,
            "max_output_tokens": 8192
        })],
    }]));
    let app = setup().await;
    let (status, provider) = create_provider(
        &app,
        &format!("{}/v1", server.base_url),
        "sk-meta1234567890",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, discovered) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/providers/{provider_id}/discover"),
            Some(&app.token),
            Some(json!({"import": true})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(discovered["models"], json!(["meta-x"]));
    let detail = &discovered["details"][0];
    assert_eq!(detail["id"], "meta-x");
    assert_eq!(detail["context_window"], 128000);
    assert_eq!(detail["max_output_tokens"], 8192);
    assert_eq!(detail["context_source"], "upstream");
    assert_eq!(detail["max_output_source"], "upstream");
    assert_eq!(detail["discovered_meta"]["id"], "meta-x");
    assert_eq!(detail["discovered_meta"]["context_length"], 128000);
    assert_eq!(detail["discovered_meta"]["object"], "model");

    let imported = &discovered["imported"][0];
    assert_eq!(imported["public_name"], "meta-x");
    assert_eq!(imported["upstream_name"], "meta-x");
    assert_eq!(imported["context_window"], 128000);
    assert_eq!(imported["max_output_tokens"], 8192);
    assert_eq!(imported["source"], "discovered");
    assert_eq!(imported["discovered_meta"]["context_length"], 128000);
}

#[tokio::test]
async fn enrich_models_endpoint_requires_auth_and_fills_missing_metadata() {
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec!["http-meta".to_string()],
        items: vec![json!({
            "id": "http-meta",
            "context_length": 128000,
            "max_output_tokens": 4096
        })],
    }]));
    let app = setup().await;

    let (status, _, _) = send(
        &app.router,
        request("POST", "/api/models/enrich", None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, provider) = create_provider(
        &app,
        &format!("{}/v1", server.base_url),
        "sk-meta1234567890",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, model_missing) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-meta",
                "provider_id": provider_id,
                "upstream_name": "http-meta"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert!(model_missing["context_window"].is_null());
    let missing_id = model_missing["id"].as_str().expect("model id").to_string();

    let (status, _, model_complete) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-complete",
                "provider_id": provider_id,
                "upstream_name": "other",
                "context_window": 7,
                "max_output_tokens": 3
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let complete_id = model_complete["id"].as_str().expect("model id").to_string();

    let (status, _, response) = send(
        &app.router,
        request("POST", "/api/models/enrich", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(response, json!({"scanned": 2, "updated": 1}));
    assert_eq!(server.request_count(), 1);

    let (_, _, updated) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/models/{missing_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(updated["context_window"], 128000);
    assert_eq!(updated["max_output_tokens"], 4096);

    let (_, _, unchanged) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/models/{complete_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(unchanged["context_window"], 7);
    assert_eq!(unchanged["max_output_tokens"], 3);

    let (status, _, again) = send(
        &app.router,
        request("POST", "/api/models/enrich", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(again, json!({"scanned": 2, "updated": 0}));
    assert_eq!(server.request_count(), 1);
}

#[tokio::test]
async fn serve_helper_serves_and_shuts_down() {
    let app = setup().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr: SocketAddr = listener.local_addr().expect("local addr");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let token_for_shutdown = shutdown.clone();
    let router = app.router.clone();
    let handle = tokio::spawn(async move { serve(listener, router, token_for_shutdown).await });

    let client = reqwest::Client::new();
    let base = format!("http://{addr}");
    let health = client
        .get(format!("{base}/api/health"))
        .send()
        .await
        .expect("health request");
    assert_eq!(health.status().as_u16(), 200);
    assert!(health
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .is_some());
    let health_body: Value = health.json().await.expect("health json");
    assert_eq!(health_body["ok"], true);

    let providers = client
        .get(format!("{base}/api/providers"))
        .header("authorization", format!("Bearer {}", app.token))
        .send()
        .await
        .expect("providers request");
    assert_eq!(providers.status().as_u16(), 200);
    let list: Value = providers.json().await.expect("providers json");
    assert_eq!(list, json!([]));

    shutdown.cancel();
    let result = tokio::time::timeout(Duration::from_secs(2), handle)
        .await
        .expect("serve exits promptly")
        .expect("join handle");
    result.expect("serve io result");
}

#[tokio::test]
async fn virtual_key_reveal_endpoint_and_legacy_errors() {
    let app = setup().await;

    // Reveal requires admin auth.
    let (status, _, unauth) = send(
        &app.router,
        request("GET", "/api/virtual-keys/some-id/key", None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["error"]["code"], "invalid_admin_token");

    let (status, _, created) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys",
            Some(&app.token),
            Some(json!({"name": "reveal-client"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create vkey: {created}");
    let plaintext = created["key"].as_str().expect("plaintext key").to_string();
    let vk_id = created["id"].as_str().expect("vkey id").to_string();
    assert_eq!(created["has_plaintext"], true);
    assert_eq!(created["active_concurrency"], 0);

    // List and get DTOs expose has_plaintext/last_used_at but never the plaintext itself.
    app.core
        .store()
        .touch_virtual_key(&vk_id, 1_234_567)
        .await
        .expect("touch vkey");
    let (status, _, listed) = send(
        &app.router,
        request("GET", "/api/virtual-keys", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["has_plaintext"], true);
    assert_eq!(listed[0]["last_used_at"], 1_234_567);
    assert_eq!(listed[0]["active_concurrency"], 0);
    assert!(!listed.to_string().contains(&plaintext));

    let (status, _, fetched) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["has_plaintext"], true);
    assert_eq!(fetched["active_concurrency"], 0);
    assert!(fetched.get("key").is_none());
    assert!(!fetched.to_string().contains(&plaintext));

    // Reveal returns the same plaintext.
    let (status, _, revealed) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}/key"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "reveal: {revealed}");
    assert_eq!(revealed, json!({"key": plaintext}));

    // Unknown id -> 404.
    let (status, _, missing) = send(
        &app.router,
        request(
            "GET",
            "/api/virtual-keys/does-not-exist/key",
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");

    // Legacy row without stored plaintext -> 422 with a clear recovery message.
    let legacy = app
        .core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "legacy-client".to_string(),
            key_prefix: "rk-legacy001".to_string(),
            key_hash: "legacy-hash-http".to_string(),
            key_hint: "rk-***acy1".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create legacy vkey");
    let (status, _, fetched_legacy) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{}", legacy.id),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched_legacy["has_plaintext"], false);
    assert_eq!(fetched_legacy["active_concurrency"], 0);

    let (status, _, legacy_reveal) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{}/key", legacy.id),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(legacy_reveal["error"]["code"], "validation_error");
    assert_eq!(
        legacy_reveal["error"]["message"],
        "该虚拟 Key 创建于旧版本，仅保存了哈希，无法恢复明文，请新建虚拟 Key"
    );
}

#[tokio::test]
async fn rotate_virtual_key_endpoint_replaces_key_and_preserves_config() {
    let app = setup().await;
    let (status, provider) =
        create_provider(&app, "http://127.0.0.1:9/v1", "sk-1234567890abcdef").await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, model) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-one",
                "provider_id": provider_id,
                "upstream_name": "upstream-one"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let model_id = model["id"].as_str().expect("model id").to_string();

    let (status, _, group) = send(
        &app.router,
        request(
            "POST",
            "/api/model-groups",
            Some(&app.token),
            Some(json!({
                "name": "rotate-group",
                "model_ids": [model_id]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create group: {group}");
    let group_id = group["id"].as_i64().expect("group id");

    let (status, _, unauth) = send(
        &app.router,
        request("POST", "/api/virtual-keys/some-id/rotate", None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    assert_eq!(unauth["error"]["code"], "invalid_admin_token");

    let (status, _, missing) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys/does-not-exist/rotate",
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["error"]["code"], "not_found");

    let expires_at = relay_core::now_ms() + 3_600_000;
    let (status, _, created) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys",
            Some(&app.token),
            Some(json!({
                "name": "rotate-client",
                "expires_at": expires_at,
                "allowed_model_ids": [model_id],
                "group_id": group_id
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "create vkey: {created}");
    assert_eq!(created["active_concurrency"], 0);
    let old_key = created["key"]
        .as_str()
        .expect("old plaintext key")
        .to_string();
    let vk_id = created["id"].as_str().expect("vkey id").to_string();

    let (status, _, rotated) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/virtual-keys/{vk_id}/rotate"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "rotate: {rotated}");
    let new_key = rotated["key"]
        .as_str()
        .expect("rotated plaintext key")
        .to_string();
    assert_ne!(new_key, old_key);
    assert_eq!(new_key.len(), 67);
    assert!(new_key.starts_with("rk-"));
    assert!(new_key[3..]
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    assert_eq!(rotated["id"], created["id"]);
    assert_eq!(rotated["name"], "rotate-client");
    assert_eq!(rotated["enabled"], true);
    assert_eq!(rotated["expires_at"], json!(expires_at));
    assert_eq!(rotated["created_at"], created["created_at"]);
    assert_eq!(rotated["allowed_model_ids"], created["allowed_model_ids"]);
    assert_eq!(rotated["allowed_models"], created["allowed_models"]);
    assert_eq!(rotated["group_id"], group_id);
    assert_eq!(rotated["group_name"], "rotate-group");
    assert_eq!(rotated["has_plaintext"], true);
    assert_eq!(rotated["active_concurrency"], 0);
    assert_eq!(rotated["last_used_at"], Value::Null);
    assert_eq!(rotated["key_prefix"], new_key[..11]);
    assert_eq!(
        rotated["key_hint"],
        relay_core::secrets::redact::hint(&new_key)
    );
    assert!(rotated.get("key_hash").is_none());
    assert!(!rotated.to_string().contains(&old_key));

    let (status, _, listed) = send(
        &app.router,
        request("GET", "/api/virtual-keys", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed.as_array().expect("vkeys").len(), 1);
    let listed_str = listed.to_string();
    assert!(!listed_str.contains(&new_key));
    assert!(!listed_str.contains(&old_key));
    assert_eq!(listed[0]["key_prefix"], new_key[..11]);
    assert_eq!(
        listed[0]["key_hint"],
        relay_core::secrets::redact::hint(&new_key)
    );
    assert_eq!(listed[0]["has_plaintext"], true);
    assert_eq!(listed[0]["active_concurrency"], 0);
    assert!(listed[0].get("key_hash").is_none());

    let (status, _, revealed) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}/key"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(revealed, json!({"key": new_key}));
    assert!(app.core.find_virtual_key(&old_key).is_none());
    assert_eq!(
        app.core
            .find_virtual_key(&new_key)
            .expect("new key in snapshot")
            .id,
        vk_id
    );

    let (status, _, rotated_again) = send(
        &app.router,
        request(
            "POST",
            &format!("/api/virtual-keys/{vk_id}/rotate"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second rotate: {rotated_again}");
    let third_key = rotated_again["key"]
        .as_str()
        .expect("second rotated plaintext key")
        .to_string();
    assert_ne!(third_key, new_key);
    assert_ne!(third_key, old_key);
    assert_eq!(third_key.len(), 67);
    assert_eq!(rotated_again["id"], created["id"]);
    assert_eq!(rotated_again["active_concurrency"], 0);
    assert!(app.core.find_virtual_key(&new_key).is_none());
    assert!(app.core.find_virtual_key(&third_key).is_some());
    let (status, _, revealed) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}/key"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(revealed, json!({"key": third_key}));
}

#[tokio::test]
async fn active_concurrency_reflects_held_stream_and_releases_on_drop() {
    let mock = MockServer::start(Script::new(vec![Action::ChatStream {
        chunks: vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n".to_string(),
            "data: [DONE]\n\n".to_string(),
        ],
        delays_ms: vec![0, 60_000],
        status: 200,
        include_usage_in_final: false,
        usage: None,
        break_after_chunks: None,
        error_event_after_chunks: None,
        hold_open_after_done_ms: None,
    }]));
    let app = setup().await;
    let (status, provider) = create_provider(
        &app,
        &format!("{}/v1", mock.base_url),
        "sk-1234567890abcdef",
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let provider_id = provider["id"].as_str().expect("provider id").to_string();

    let (status, _, model) = send(
        &app.router,
        request(
            "POST",
            "/api/models",
            Some(&app.token),
            Some(json!({
                "public_name": "public-chat",
                "provider_id": provider_id,
                "upstream_name": "upstream-chat"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let model_id = model["id"].as_str().expect("model id").to_string();

    let (status, _, created) = send(
        &app.router,
        request(
            "POST",
            "/api/virtual-keys",
            Some(&app.token),
            Some(json!({
                "name": "stream-client",
                "allowed_model_ids": [model_id]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["active_concurrency"], 0);
    let vkey = created["key"].as_str().expect("vkey plaintext").to_string();
    let vk_id = created["id"].as_str().expect("vkey id").to_string();

    let (status, _, fetched) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["active_concurrency"], 0);

    // Hold a real streaming response open through the router.
    let auth_header = format!("Bearer {vkey}");
    let response = app
        .router
        .clone()
        .oneshot(request_with_headers(
            "POST",
            "/v1/chat/completions",
            &[("authorization", auth_header.as_str())],
            Some(json!({
                "model": "public-chat",
                "stream": true,
                "messages": [{"role": "user", "content": "hello"}]
            })),
        ))
        .await
        .expect("stream request");
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(app.core.active_concurrency(&vk_id), 1);

    let (status, _, listed) = send(
        &app.router,
        request("GET", "/api/virtual-keys", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["active_concurrency"], 1);

    let (status, _, fetched) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["active_concurrency"], 1);

    // Dropping the response drops the downstream stream and releases the slot.
    drop(response);
    assert_eq!(app.core.active_concurrency(&vk_id), 0);

    let (status, _, listed) = send(
        &app.router,
        request("GET", "/api/virtual-keys", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["active_concurrency"], 0);

    let (status, _, fetched) = send(
        &app.router,
        request(
            "GET",
            &format!("/api/virtual-keys/{vk_id}"),
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(fetched["active_concurrency"], 0);
}
