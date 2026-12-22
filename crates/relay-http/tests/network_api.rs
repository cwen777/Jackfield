use std::sync::Arc;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use axum::Router;
use relay_core::admin::AdminService;
use relay_core::clash::ClashStatus;
use relay_core::metadata::ModelsDevConfig;
use relay_core::secrets::MemorySecretBox;
use relay_core::{CoreConfig, RelayCore};
use relay_http::build_router;
use relay_http::state::HttpCfg;
use serde_json::{json, Value};
use tempfile::TempDir;
use tower::ServiceExt;

struct TestApp {
    _dir: TempDir,
    router: Router,
    token: String,
}

fn fixture_clash_status() -> ClashStatus {
    ClashStatus {
        detected: true,
        config_dir: Some("C:/Clash".to_string()),
        listener_name: "relay-vpn-main".to_string(),
        listener_port: 17891,
        listener_group: Some("Example Group".to_string()),
        listener_healthy: true,
        proxy_active: true,
        system_proxy_enabled: true,
        tun_enabled: true,
        mode: Some("global".to_string()),
        mihomo_version: Some("v1.19.35".to_string()),
        group_current_node: Some("Example Node".to_string()),
        controller_available: true,
        error: None,
    }
}

async fn setup() -> TestApp {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.models_dev = Some(ModelsDevConfig::disabled(dir.path()));
    cfg.test_hooks.clash_status = Some(fixture_clash_status());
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

async fn send(router: &Router, request: Request<Body>) -> (StatusCode, Value) {
    let response = router.clone().oneshot(request).await.expect("oneshot");
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .expect("read body");
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&bytes).to_string()))
    };
    (status, body)
}

#[tokio::test]
async fn clash_endpoint_requires_admin_auth_and_returns_exact_shape() {
    let app = setup().await;
    let (status, _) = send(
        &app.router,
        request("GET", "/api/network/clash", None, None),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let (status, body) = send(
        &app.router,
        request("GET", "/api/network/clash", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body,
        json!({
            "detected": true,
            "config_dir": "C:/Clash",
            "listener_name": "relay-vpn-main",
            "listener_port": 17891,
            "listener_group": "Example Group",
            "listener_healthy": true,
            "proxy_active": true,
            "system_proxy_enabled": true,
            "tun_enabled": true,
            "mode": "global",
            "mihomo_version": "v1.19.35",
            "group_current_node": "Example Node",
            "controller_available": true,
            "error": null
        })
    );

    let (status, refreshed) = send(
        &app.router,
        request(
            "GET",
            "/api/network/clash?refresh=true",
            Some(&app.token),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(refreshed, body);
}

#[tokio::test]
async fn provider_api_exposes_proxy_fields_and_clear_semantics() {
    let app = setup().await;
    let secret = "plain-proxy-password";
    let (status, created) = send(
        &app.router,
        request(
            "POST",
            "/api/providers",
            Some(&app.token),
            Some(json!({
                "name": "proxied",
                "base_url": "http://127.0.0.1:9/v1",
                "proxy_mode": "manual",
                "proxy_url": "http://127.0.0.1:8080",
                "proxy_username": "user",
                "proxy_password": secret,
                "api_keys": [{"label": "k1", "api_key": "sk-1234567890abcdef", "weight": 1}]
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(created["proxy_mode"], "manual");
    assert_eq!(created["proxy_url"], "http://127.0.0.1:8080");
    assert_eq!(created["proxy_username"], "user");
    assert_eq!(created["has_proxy_password"], true);
    assert!(created.get("proxy_password").is_none());
    assert!(created.get("proxy_password_sealed").is_none());
    assert!(!created.to_string().contains(secret));
    let id = created["id"].as_str().expect("provider id").to_string();

    let (status, updated) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{id}"),
            Some(&app.token),
            Some(json!({"proxy_password": null})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["has_proxy_password"], false);
    assert_eq!(updated["proxy_url"], "http://127.0.0.1:8080");
    assert_eq!(updated["proxy_username"], "user");
    assert_eq!(updated["proxy_mode"], "manual");

    let (status, updated) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{id}"),
            Some(&app.token),
            Some(json!({"proxy_mode": "clash"})),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["proxy_mode"], "clash");
    assert_eq!(updated["proxy_url"], Value::Null);
    assert_eq!(updated["proxy_username"], Value::Null);
    assert_eq!(updated["has_proxy_password"], false);

    let (status, error) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{id}"),
            Some(&app.token),
            Some(json!({
                "proxy_mode": "manual",
                "proxy_url": "ftp://bad:21"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "validation_error");

    let (status, updated) = send(
        &app.router,
        request(
            "PATCH",
            &format!("/api/providers/{id}"),
            Some(&app.token),
            Some(json!({
                "proxy_mode": "manual",
                "proxy_url": "socks5h://127.0.0.1:1080",
                "proxy_username": "u2",
                "proxy_password": "p2"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated["proxy_mode"], "manual");
    assert_eq!(updated["proxy_url"], "socks5h://127.0.0.1:1080");
    assert_eq!(updated["proxy_username"], "u2");
    assert_eq!(updated["has_proxy_password"], true);
    assert!(!updated.to_string().contains("p2"));

    let (status, listed) = send(
        &app.router,
        request("GET", "/api/providers", Some(&app.token), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(listed[0]["proxy_mode"], "manual");
    assert_eq!(listed[0]["has_proxy_password"], true);
}
