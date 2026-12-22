use std::sync::Arc;

use relay_core::domain::{KeyStrategy, ModelCatalogEntry, ModelSource, Provider};
use relay_core::proxy::routing::{
    authenticate_vkey, extract_bearer, resolve_model, AuthError, RouteError,
};
use relay_core::proxy::ListedModel;
use relay_core::secrets::redact;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::{NewModel, NewProvider, NewProviderKey};
use relay_core::store::requests::RequestQuery;
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;

async fn open_core() -> (TempDir, Arc<RelayCore>) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    (dir, core)
}

async fn add_provider(core: &Arc<RelayCore>, name: &str, base_url: &str, key: &str) -> Provider {
    let sealed = core.seal_provider_key(key).expect("seal key");
    let new_provider = NewProvider {
        name: name.to_string(),
        base_url: base_url.to_string(),
        enabled: true,
        key_strategy: KeyStrategy::RoundRobin,
        timeout_ms: 5000,
        max_retries: 2,
        max_concurrency: None,
        proxy_mode: relay_core::domain::ProxyMode::Direct,
        proxy_url: None,
        proxy_username: None,
        proxy_password_sealed: None,
    };
    let (provider, _) = core
        .store()
        .create_provider_with_keys(
            new_provider,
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
    core.reload_config().await.expect("reload config");
    provider
}

async fn add_model(
    core: &Arc<RelayCore>,
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
    enabled: bool,
) -> ModelCatalogEntry {
    let model = core
        .store()
        .create_model(NewModel {
            public_name: public_name.to_string(),
            provider_id: provider_id.to_string(),
            upstream_name: upstream_name.to_string(),
            enabled,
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
    core.reload_config().await.expect("reload config");
    model
}

async fn add_vkey(
    core: &Arc<RelayCore>,
    name: &str,
    allowed_model_ids: Vec<String>,
    enabled: bool,
    expires_at: Option<i64>,
) -> (String, String) {
    let plaintext = format!("rk-{}", uuid::Uuid::new_v4().simple());
    let key_hash = sha256_hex(&plaintext);
    let vkey = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: name.to_string(),
            key_prefix: plaintext[..11].to_string(),
            key_hash,
            key_hint: redact::hint(&plaintext),
            enabled,
            expires_at,
            allowed_model_ids,
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create virtual key");
    core.reload_config().await.expect("reload config");
    (plaintext, vkey.id)
}

fn chat_body(model: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": model,
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize body")
}

fn bearer(plaintext: &str) -> String {
    format!("Bearer {plaintext}")
}

#[test]
fn bearer_parsing_is_strict() {
    assert_eq!(extract_bearer(Some("Bearer abc")), Ok("abc"));
    assert_eq!(extract_bearer(None), Err(AuthError::Missing));
    assert_eq!(extract_bearer(Some("Basic abc")), Err(AuthError::Malformed));
    assert_eq!(extract_bearer(Some("Bearer ")), Err(AuthError::Malformed));
    assert_eq!(
        extract_bearer(Some("Bearer  abc")),
        Err(AuthError::Malformed)
    );
}

#[tokio::test]
async fn authenticate_vkey_checks_hash_enabled_and_expiry() {
    let (_dir, core) = open_core().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model = add_model(&core, &provider.id, "public-a", "upstream-a", true).await;

    let empty = core.config();
    assert_eq!(
        authenticate_vkey(&empty, "rk-not-real", 1_000),
        Err(AuthError::Unknown)
    );

    let (key_active, active_id) =
        add_vkey(&core, "active", vec![model.id.clone()], true, None).await;
    let (key_disabled, _) = add_vkey(&core, "disabled", vec![model.id.clone()], false, None).await;
    let (key_expired, _) =
        add_vkey(&core, "expired", vec![model.id.clone()], true, Some(2_000)).await;

    let cfg = core.config();
    let identity = authenticate_vkey(&cfg, &key_active, 1_000).expect("active vkey");
    assert_eq!(identity.id, active_id);
    assert_eq!(identity.name, "active");
    assert!(identity.allowed_models.contains(&model.id));

    assert_eq!(
        authenticate_vkey(&cfg, &key_disabled, 1_000),
        Err(AuthError::Disabled)
    );
    let expired_identity =
        authenticate_vkey(&cfg, &key_expired, 1_999).expect("valid before expiry");
    assert_eq!(expired_identity.name, "expired");
    assert_eq!(
        authenticate_vkey(&cfg, &key_expired, 2_000),
        Err(AuthError::Expired)
    );
}

#[tokio::test]
async fn resolve_model_enforces_existence_provider_and_whitelist() {
    let (_dir, core) = open_core().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model_a = add_model(&core, &provider.id, "public-a", "upstream-a", true).await;
    let model_b = add_model(&core, &provider.id, "public-b", "upstream-b", true).await;
    let (key, _) = add_vkey(&core, "client", vec![model_a.id.clone()], true, None).await;

    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &key, 1_000).expect("vkey");
    let route = resolve_model(&cfg, &vkey, "public-a").expect("allowed route");
    assert_eq!(route.model_id, model_a.id);
    assert_eq!(route.provider_id, provider.id);
    assert_eq!(route.upstream_name, "upstream-a");
    assert_eq!(
        resolve_model(&cfg, &vkey, "public-b"),
        Err(RouteError::ModelNotAllowed)
    );
    assert_eq!(
        resolve_model(&cfg, &vkey, "does-not-exist"),
        Err(RouteError::ModelNotFound)
    );

    // Disabling a model makes it unavailable even for an allowed vkey.
    core.store()
        .update_model(
            &model_b.id,
            relay_core::store::providers::ModelPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable model");
    core.reload_config().await.expect("reload");
    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &key, 1_000).expect("vkey");
    assert_eq!(
        resolve_model(&cfg, &vkey, "public-b"),
        Err(RouteError::ModelNotFound)
    );

    // Disabling the provider disables all its models.
    core.store()
        .update_provider(
            &provider.id,
            relay_core::store::providers::ProviderPatch {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable provider");
    core.reload_config().await.expect("reload");
    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &key, 1_000).expect("vkey");
    assert_eq!(
        resolve_model(&cfg, &vkey, "public-a"),
        Err(RouteError::ModelNotFound)
    );
}

#[tokio::test]
async fn pipeline_auth_failures_return_401_and_record_audit_rows() {
    let (_dir, core) = open_core().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model = add_model(&core, &provider.id, "public-a", "upstream-a", true).await;
    add_vkey(&core, "client", vec![model.id.clone()], true, None).await;

    let now = relay_core::now_ms();
    let body = chat_body("public-a");
    let missing = core
        .proxy()
        .execute_chat("req-missing-auth", now, None, &body)
        .await
        .expect_err("missing authorization must fail");
    assert_eq!(missing.status, 401);
    assert_eq!(missing.code, "invalid_api_key");

    let malformed = core
        .proxy()
        .execute_chat("req-malformed-auth", now, Some("Basic abc"), &body)
        .await
        .expect_err("basic auth must fail");
    assert_eq!(malformed.status, 401);
    assert_eq!(malformed.code, "invalid_api_key");

    let unknown = core
        .proxy()
        .execute_chat(
            "req-unknown-auth",
            now,
            Some("Bearer rk-unknown-key-000000"),
            &body,
        )
        .await
        .expect_err("unknown key must fail");
    assert_eq!(unknown.status, 401);
    assert_eq!(unknown.code, "invalid_api_key");
    assert_eq!(mock.request_count(), 0);

    core.flush_usage().await;
    let rows = core
        .store()
        .list_requests(RequestQuery {
            limit: 50,
            ..Default::default()
        })
        .await
        .expect("list requests");
    for id in ["req-missing-auth", "req-malformed-auth", "req-unknown-auth"] {
        let row = rows
            .iter()
            .find(|row| row.id == id)
            .unwrap_or_else(|| panic!("missing audit row {id}"));
        assert_eq!(row.outcome.as_str(), "error");
        assert_eq!(row.http_status, Some(401));
        assert_eq!(row.upstream_status, None);
        assert_eq!(row.retry_count, 0);
        assert_eq!(row.error_code.as_deref(), Some("invalid_api_key"));
        assert!(row.virtual_key_id.is_none());
        assert_eq!(row.public_model.as_deref(), Some("public-a"));
    }
}

#[tokio::test]
async fn whitelist_rejection_returns_403_without_upstream_call() {
    let (_dir, core) = open_core().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model = add_model(
        &core,
        &provider.id,
        "public-shared",
        "upstream-shared",
        true,
    )
    .await;
    let (_allowed_key, _) = add_vkey(&core, "allow", vec![model.id.clone()], true, None).await;
    let (denied_key, denied_id) = add_vkey(&core, "deny", Vec::new(), true, None).await;

    let now = relay_core::now_ms();
    let body = chat_body("public-shared");
    let auth = bearer(&denied_key);
    let err = core
        .proxy()
        .execute_chat("req-denied", now, Some(&auth), &body)
        .await
        .expect_err("model outside whitelist must be denied");
    assert_eq!(err.status, 403);
    assert_eq!(err.code, "model_not_allowed");
    assert_eq!(mock.request_count(), 0);

    core.flush_usage().await;
    let row = core
        .store()
        .get_request("req-denied")
        .await
        .expect("get request")
        .expect("audit row exists");
    assert_eq!(row.http_status, Some(403));
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.error_code.as_deref(), Some("model_not_allowed"));
    assert_eq!(row.virtual_key_id.as_deref(), Some(denied_id.as_str()));
    assert_eq!(row.public_model.as_deref(), Some("public-shared"));
    assert!(row.retry_chain.is_empty());
}

#[tokio::test]
async fn unknown_model_returns_404_without_upstream_call() {
    let (_dir, core) = open_core().await;
    let mock = MockServer::start(Script::new(Vec::<Action>::new()));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model = add_model(&core, &provider.id, "public-a", "upstream-a", true).await;
    let (key, _) = add_vkey(&core, "allow", vec![model.id.clone()], true, None).await;

    let now = relay_core::now_ms();
    let body = chat_body("missing-model");
    let auth = bearer(&key);
    let err = core
        .proxy()
        .execute_chat("req-missing-model", now, Some(&auth), &body)
        .await
        .expect_err("unknown model must fail");
    assert_eq!(err.status, 404);
    assert_eq!(err.code, "model_not_found");
    assert_eq!(mock.request_count(), 0);

    core.flush_usage().await;
    let row = core
        .store()
        .get_request("req-missing-model")
        .await
        .expect("get request")
        .expect("audit row exists");
    assert_eq!(row.http_status, Some(404));
    assert_eq!(row.outcome.as_str(), "error");
    assert_eq!(row.upstream_status, None);
    assert_eq!(row.retry_count, 0);
    assert_eq!(row.error_code.as_deref(), Some("model_not_found"));
    assert_eq!(row.public_model.as_deref(), Some("missing-model"));
}

#[tokio::test]
async fn whitelisted_model_reaches_proxy_and_models_list_is_filtered() {
    let (_dir, core) = open_core().await;
    let upstream_body = json!({
        "id": "chatcmpl-route",
        "object": "chat.completion",
        "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 2, "completion_tokens": 1, "total_tokens": 3}
    });
    let mock = MockServer::start(Script::new(vec![Action::ChatNonStream {
        status: 200,
        body: upstream_body.clone(),
        delay_ms: None,
        headers: std::collections::HashMap::new(),
    }]));
    let base_url = format!("{}/v1", mock.base_url);
    let provider = add_provider(&core, "p1", &base_url, "sk-upstream-1234567890").await;
    let model_a = add_model(&core, &provider.id, "public-a", "upstream-a", true).await;
    let model_b = add_model(&core, &provider.id, "public-b", "upstream-b", false).await;
    let model_c = add_model(&core, &provider.id, "public-c", "upstream-c", true).await;
    let _model_d = add_model(&core, &provider.id, "public-d", "upstream-d", true).await;
    let (key, _) = add_vkey(
        &core,
        "client",
        vec![model_a.id.clone(), model_b.id.clone(), model_c.id.clone()],
        true,
        None,
    )
    .await;

    let auth = bearer(&key);
    let listed = core
        .proxy()
        .list_models("req-models", relay_core::now_ms(), Some(&auth))
        .await
        .expect("list models");
    assert_eq!(
        listed,
        vec![
            ListedModel {
                id: "p1/public-a".to_string(),
                provider_name: "p1".to_string(),
                public_name: "public-a".to_string(),
                context_window: None,
                max_output_tokens: None,
                input_modalities: Some(json!(["text", "image"])),
                output_modalities: Some(json!(["text"])),
            },
            ListedModel {
                id: "p1/public-c".to_string(),
                provider_name: "p1".to_string(),
                public_name: "public-c".to_string(),
                context_window: None,
                max_output_tokens: None,
                input_modalities: Some(json!(["text", "image"])),
                output_modalities: Some(json!(["text"])),
            },
        ]
    );

    let body = chat_body("public-a");
    let response = core
        .proxy()
        .execute_chat("req-proxied", relay_core::now_ms(), Some(&auth), &body)
        .await
        .expect("whitelisted model reaches proxy");
    assert_eq!(response.status, 200);
    let parsed: Value = serde_json::from_slice(&response.body).expect("response json");
    assert_eq!(parsed, upstream_body);
    assert_eq!(mock.request_count(), 1);
    let recorded = mock.last_request().expect("recorded request");
    assert_eq!(recorded.body["model"], "upstream-a");
    assert_eq!(
        recorded.headers.get("authorization").map(String::as_str),
        Some("Bearer sk-upstream-1234567890")
    );

    let invalid_list = core
        .proxy()
        .list_models("req-models-unauth", relay_core::now_ms(), None)
        .await
        .expect_err("models requires auth");
    assert_eq!(invalid_list.status, 401);
    assert_eq!(invalid_list.code, "invalid_api_key");

    core.flush_usage().await;
    let success = core
        .store()
        .get_request("req-proxied")
        .await
        .expect("get request")
        .expect("success row");
    assert_eq!(success.outcome.as_str(), "success");
    let unauth = core
        .store()
        .get_request("req-models-unauth")
        .await
        .expect("get request")
        .expect("models auth row");
    assert_eq!(unauth.endpoint, "/v1/models");
    assert_eq!(unauth.http_status, Some(401));
    assert_eq!(unauth.outcome.as_str(), "error");
}
