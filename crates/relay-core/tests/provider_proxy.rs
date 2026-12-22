use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use relay_core::admin::providers::{CreateModelInput, CreateProviderInput, UpdateProviderInput};
use relay_core::admin::vkeys::CreateVirtualKeyInput;
use relay_core::admin::{AdminError, AdminService};
use relay_core::clash::ClashStatus;
use relay_core::config::ProxyConfig;
use relay_core::domain::{ApiKeyInput, ProxyMode};
use relay_core::metadata::ModelsDevConfig;
use relay_core::secrets::{seal, unseal, MemorySecretBox, SecretBox};
use relay_core::store::providers::{NewProvider, ProviderPatch};
use relay_core::store::Store;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use serde_json::{json, Value};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;

#[derive(Debug, Clone)]
struct ProxyCapture {
    method: String,
    target: String,
    headers: HashMap<String, String>,
}

struct LocalProxy {
    url: String,
    port: u16,
    captures: Arc<Mutex<Vec<ProxyCapture>>>,
    task: JoinHandle<()>,
}

impl LocalProxy {
    async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind local proxy");
        let port = listener.local_addr().expect("proxy addr").port();
        let captures = Arc::new(Mutex::new(Vec::new()));
        let task_captures = captures.clone();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let captures = task_captures.clone();
                tokio::spawn(async move {
                    handle_proxy_connection(stream, captures).await;
                });
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            port,
            captures,
            task,
        }
    }

    fn captures(&self) -> Vec<ProxyCapture> {
        self.captures
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }
}

impl Drop for LocalProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn find_header_end(bytes: &[u8]) -> Option<usize> {
    bytes.windows(4).position(|window| window == b"\r\n\r\n")
}

async fn handle_proxy_connection(mut stream: TcpStream, captures: Arc<Mutex<Vec<ProxyCapture>>>) {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 2048];
    let header_end = loop {
        let Ok(read) = stream.read(&mut chunk).await else {
            return;
        };
        if read == 0 {
            return;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(position) = find_header_end(&buffer) {
            break position;
        }
        if buffer.len() > 128 * 1024 {
            return;
        }
    };
    let header_text = String::from_utf8_lossy(&buffer[..header_end]).to_string();
    let mut lines = header_text.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length = headers
        .get("content-length")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(0);
    let mut body_len = buffer.len().saturating_sub(header_end + 4);
    while body_len < content_length {
        let Ok(read) = stream.read(&mut chunk).await else {
            break;
        };
        if read == 0 {
            break;
        }
        body_len += read;
    }
    captures
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .push(ProxyCapture {
            method,
            target: target.clone(),
            headers,
        });

    let payload = if target.contains("/models") {
        json!({"object": "list", "data": [{"id": "upstream-model"}]})
    } else {
        json!({
            "id": "chatcmpl-proxy",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "via proxy"}}],
            "usage": {"prompt_tokens": 2, "completion_tokens": 3, "total_tokens": 5}
        })
    }
    .to_string();
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        payload.len(),
        payload
    );
    let _ = stream.write_all(response.as_bytes()).await;
    let _ = stream.shutdown().await;
}

fn api_key() -> ApiKeyInput {
    ApiKeyInput {
        label: "primary".to_string(),
        api_key: "sk-upstream-1234567890".to_string(),
        weight: 1,
    }
}

fn provider_input(name: &str, base_url: &str, mode: Option<ProxyMode>) -> CreateProviderInput {
    CreateProviderInput {
        name: name.to_string(),
        base_url: base_url.to_string(),
        enabled: None,
        key_strategy: None,
        timeout_ms: Some(5000),
        max_retries: Some(0),
        max_concurrency: None,
        proxy_mode: mode,
        proxy_url: None,
        proxy_username: None,
        proxy_password: None,
        api_keys: vec![api_key()],
    }
}

fn manual_input(
    name: &str,
    base_url: &str,
    proxy_url: &str,
    username: Option<&str>,
    password: Option<&str>,
) -> CreateProviderInput {
    let mut input = provider_input(name, base_url, Some(ProxyMode::Manual));
    input.proxy_url = Some(proxy_url.to_string());
    input.proxy_username = username.map(str::to_string);
    input.proxy_password = password.map(str::to_string);
    input
}

async fn open_core(
    dir: &TempDir,
    clash_status: Option<ClashStatus>,
) -> (Arc<RelayCore>, AdminService, Arc<MemorySecretBox>) {
    let secret_box = Arc::new(MemorySecretBox::new());
    let mut cfg = CoreConfig::new(dir.path(), secret_box.clone());
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    cfg.test_hooks.models_dev = Some(ModelsDevConfig::disabled(dir.path()));
    cfg.test_hooks.clash_status = clash_status;
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    (core, admin, secret_box)
}

async fn setup_route(admin: &AdminService, provider_id: &str) -> String {
    let model = admin
        .create_model(CreateModelInput {
            public_name: "public-model".to_string(),
            provider_id: provider_id.to_string(),
            upstream_name: "upstream-model".to_string(),
            enabled: Some(true),
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: None,
            discovered_meta: None,
        })
        .await
        .expect("create model");
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model.id],
            enabled: Some(true),
            group_id: None,
        })
        .await
        .expect("create vkey");
    created.key
}

fn chat_body() -> Vec<u8> {
    serde_json::to_vec(&json!({
        "model": "public-model",
        "messages": [{"role": "user", "content": "hello"}]
    }))
    .expect("serialize body")
}

fn active_clash_status(port: u16) -> ClashStatus {
    ClashStatus {
        detected: true,
        config_dir: Some("C:/fixture".to_string()),
        listener_name: "relay-vpn-main".to_string(),
        listener_port: port,
        listener_group: Some("Example Group".to_string()),
        listener_healthy: true,
        proxy_active: true,
        system_proxy_enabled: true,
        tun_enabled: false,
        mode: Some("rule".to_string()),
        mihomo_version: Some("v1.19.35".to_string()),
        group_current_node: Some("node-a".to_string()),
        controller_available: true,
        error: None,
    }
}

fn inactive_clash_status() -> ClashStatus {
    ClashStatus {
        detected: true,
        config_dir: Some("C:/fixture".to_string()),
        listener_name: "relay-vpn-main".to_string(),
        listener_port: 17891,
        listener_group: Some("Example Group".to_string()),
        listener_healthy: false,
        proxy_active: false,
        system_proxy_enabled: false,
        tun_enabled: false,
        mode: Some("rule".to_string()),
        mihomo_version: None,
        group_current_node: None,
        controller_available: false,
        error: None,
    }
}

#[tokio::test]
async fn v3_database_migrates_to_v4_with_direct_proxy_defaults() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("open raw");
        conn.execute_batch(
            r#"
CREATE TABLE providers (
  id            TEXT PRIMARY KEY,
  name          TEXT NOT NULL UNIQUE,
  base_url      TEXT NOT NULL,
  enabled       INTEGER NOT NULL DEFAULT 1,
  key_strategy  TEXT NOT NULL DEFAULT 'round_robin',
  timeout_ms    INTEGER NOT NULL DEFAULT 60000,
  max_retries   INTEGER NOT NULL DEFAULT 2,
  max_concurrency INTEGER,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL
);

CREATE TABLE virtual_keys (
  id            TEXT PRIMARY KEY,
  name          TEXT NOT NULL,
  key_prefix    TEXT NOT NULL,
  key_hash      TEXT NOT NULL UNIQUE,
  key_hint      TEXT NOT NULL,
  enabled       INTEGER NOT NULL DEFAULT 1,
  expires_at    INTEGER,
  created_at    INTEGER NOT NULL,
  updated_at    INTEGER NOT NULL,
  last_used_at  INTEGER
);

CREATE TABLE models (
  id                TEXT PRIMARY KEY,
  public_name       TEXT NOT NULL,
  provider_id       TEXT NOT NULL,
  upstream_name     TEXT NOT NULL,
  input_modalities  TEXT,
  output_modalities TEXT
);
"#,
        )
        .expect("v3 providers schema");
        conn.execute(
            "INSERT INTO providers (id, name, base_url, created_at, updated_at) VALUES ('p1', 'legacy', 'http://127.0.0.1:9/v1', 1, 1)",
            [],
        )
        .expect("insert legacy provider");
        conn.pragma_update(None, "user_version", 3).expect("set v3");
    }
    let store = Store::open(dir.path()).expect("open migrated store");
    assert_eq!(store.user_version().await.expect("version"), 6);
    let provider = store
        .get_provider("p1")
        .await
        .expect("get provider")
        .expect("provider exists");
    assert_eq!(provider.proxy_mode, ProxyMode::Direct);
    assert_eq!(provider.proxy_url, None);
    assert_eq!(provider.proxy_username, None);
    assert!(!provider.has_proxy_password);
    assert!(store
        .list_provider_proxy_secrets()
        .await
        .expect("secrets")
        .is_empty());
}

#[tokio::test]
async fn store_roundtrips_proxy_fields_and_sealed_password() {
    let dir = tempfile::tempdir().expect("tempdir");
    let secret_box = MemorySecretBox::new();
    let master = secret_box.get_or_create_master_key().expect("master");
    let sealed = seal(&master, b"proxy-secret").expect("seal proxy password");
    let store = Store::open(dir.path()).expect("open store");
    let (provider, _) = store
        .create_provider_with_keys(
            NewProvider {
                name: "proxied".to_string(),
                base_url: "http://127.0.0.1:9/v1".to_string(),
                enabled: true,
                key_strategy: relay_core::domain::KeyStrategy::RoundRobin,
                timeout_ms: 60_000,
                max_retries: 2,
                max_concurrency: None,
                proxy_mode: ProxyMode::Manual,
                proxy_url: Some("http://127.0.0.1:8080".to_string()),
                proxy_username: Some("user".to_string()),
                proxy_password_sealed: Some(sealed.clone()),
            },
            Vec::new(),
        )
        .await
        .expect("create provider");
    assert_eq!(provider.proxy_mode, ProxyMode::Manual);
    assert_eq!(provider.proxy_url.as_deref(), Some("http://127.0.0.1:8080"));
    assert_eq!(provider.proxy_username.as_deref(), Some("user"));
    assert!(provider.has_proxy_password);
    let serialized = serde_json::to_string(&provider).expect("serialize provider");
    assert!(!serialized.contains("proxy-secret"));
    assert!(!serialized.contains("proxy_password_sealed"));

    let secrets = store
        .list_provider_proxy_secrets()
        .await
        .expect("list sealed");
    assert_eq!(secrets, vec![(provider.id.clone(), sealed)]);
    let stored = store
        .get_provider(&provider.id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(stored, provider);

    let updated = store
        .update_provider(
            &provider.id,
            ProviderPatch {
                proxy_mode: Some(ProxyMode::Manual),
                proxy_url: Some(Some("socks5://127.0.0.1:1080".to_string())),
                proxy_username: Some(None),
                proxy_password_sealed: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("update provider");
    assert_eq!(
        updated.proxy_url.as_deref(),
        Some("socks5://127.0.0.1:1080")
    );
    assert_eq!(updated.proxy_username, None);
    assert!(!updated.has_proxy_password);
    assert!(store
        .list_provider_proxy_secrets()
        .await
        .expect("secrets")
        .is_empty());
}

#[tokio::test]
async fn create_manual_provider_seals_password_and_snapshot_redacts_it() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (core, admin, secret_box) = open_core(&dir, None).await;
    let password = "p@ssw0rd-proxy-secret";
    let detail = admin
        .create_provider(manual_input(
            "manual",
            "http://127.0.0.1:9/v1",
            "http://127.0.0.1:8899",
            Some("proxyuser"),
            Some(password),
        ))
        .await
        .expect("create manual provider");
    assert_eq!(detail.provider.proxy_mode, ProxyMode::Manual);
    assert_eq!(
        detail.provider.proxy_url.as_deref(),
        Some("http://127.0.0.1:8899")
    );
    assert_eq!(detail.provider.proxy_username.as_deref(), Some("proxyuser"));
    assert!(detail.provider.has_proxy_password);
    let detail_json = serde_json::to_string(&detail).expect("serialize detail");
    assert!(!detail_json.contains(password));
    assert!(!detail_json.contains("password_sealed"));

    let snapshot = core.config();
    let cfg = snapshot
        .providers
        .get(&detail.provider.id)
        .expect("provider in snapshot");
    assert_eq!(cfg.proxy_mode, ProxyMode::Manual);
    assert_eq!(cfg.proxy_password.expose(), Some(password));
    let debug = format!("{cfg:?}");
    assert!(!debug.contains(password), "snapshot debug leaked: {debug}");
    assert!(debug.contains("[REDACTED]"));
    assert!(!format!("{snapshot:?}").contains(password));

    let master = secret_box.get_or_create_master_key().expect("master");
    let sealed = core
        .store()
        .list_provider_proxy_secrets()
        .await
        .expect("sealed list");
    assert_eq!(sealed.len(), 1);
    let opened = unseal(&master, &sealed[0].1).expect("unseal");
    assert_eq!(opened.as_slice(), password.as_bytes());
    assert_eq!(
        core.provider_proxy(&detail.provider.id).await,
        ProxyConfig::Proxy {
            url: "http://127.0.0.1:8899".to_string(),
            username: Some("proxyuser".to_string()),
            password: Some(zeroize::Zeroizing::new(password.to_string())),
        }
    );
    let proxy_debug = format!("{:?}", core.provider_proxy(&detail.provider.id).await);
    assert!(!proxy_debug.contains(password));
    assert!(proxy_debug.contains("[REDACTED]"));
}

#[tokio::test]
async fn proxy_validation_rejects_bad_inputs_and_accepts_supported_schemes() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_core, admin, _secret_box) = open_core(&dir, None).await;

    let missing_url = admin
        .create_provider(provider_input(
            "missing-url",
            "http://127.0.0.1:9/v1",
            Some(ProxyMode::Manual),
        ))
        .await
        .expect_err("manual without url must fail");
    assert!(matches!(missing_url, AdminError::Validation(_)));

    for (index, bad_url) in [
        "ftp://127.0.0.1:21",
        "127.0.0.1:8080",
        "http://127.0.0.1:8080/ bad",
        "http://",
        "http://127.0.0.1:8080\nX",
    ]
    .iter()
    .enumerate()
    {
        let err = admin
            .create_provider(manual_input(
                &format!("bad-url-{index}"),
                &format!("http://127.0.0.1:{}/v1", 20 + index),
                bad_url,
                None,
                None,
            ))
            .await
            .expect_err("bad proxy url must fail");
        assert!(matches!(err, AdminError::Validation(_)), "url={bad_url}");
    }

    let empty_password = admin
        .create_provider(manual_input(
            "empty-password",
            "http://127.0.0.1:9/v1",
            "http://127.0.0.1:8080",
            Some("user"),
            Some(""),
        ))
        .await
        .expect_err("empty password must fail");
    assert!(matches!(empty_password, AdminError::Validation(_)));

    let control_user = admin
        .create_provider(manual_input(
            "control-user",
            "http://127.0.0.1:9/v1",
            "http://127.0.0.1:8080",
            Some("us\ner"),
            Some("pass"),
        ))
        .await
        .expect_err("control char username must fail");
    assert!(matches!(control_user, AdminError::Validation(_)));

    let control_password = admin
        .create_provider(manual_input(
            "control-password",
            "http://127.0.0.1:9/v1",
            "http://127.0.0.1:8080",
            Some("user"),
            Some("pa\rss"),
        ))
        .await
        .expect_err("control char password must fail");
    assert!(matches!(control_password, AdminError::Validation(_)));

    for (index, good_url) in [
        "http://127.0.0.1:8080",
        "https://proxy.example.com:8443",
        "socks5://127.0.0.1:1080",
        "socks5h://127.0.0.1:1080",
    ]
    .iter()
    .enumerate()
    {
        let detail = admin
            .create_provider(manual_input(
                &format!("good-url-{index}"),
                &format!("http://127.0.0.1:{}/v1", 30 + index),
                good_url,
                None,
                None,
            ))
            .await
            .expect("valid proxy url accepted");
        assert_eq!(detail.provider.proxy_url.as_deref(), Some(*good_url));
    }

    let direct = admin
        .create_provider(CreateProviderInput {
            proxy_mode: Some(ProxyMode::Direct),
            proxy_url: Some("ftp://ignored".to_string()),
            proxy_username: Some("ignored".to_string()),
            proxy_password: Some("ignored".to_string()),
            ..provider_input("direct-ignores-fields", "http://127.0.0.1:9/v1", None)
        })
        .await
        .expect("direct ignores and clears proxy fields");
    assert_eq!(direct.provider.proxy_mode, ProxyMode::Direct);
    assert_eq!(direct.provider.proxy_url, None);
    assert_eq!(direct.provider.proxy_username, None);
    assert!(!direct.provider.has_proxy_password);
}

#[test]
fn input_debug_redacts_proxy_password() {
    let secret = "proxy-plaintext-secret";
    let create = manual_input(
        "manual",
        "http://127.0.0.1:9/v1",
        "http://127.0.0.1:8080",
        Some("user"),
        Some(secret),
    );
    let debug = format!("{create:?}");
    assert!(!debug.contains(secret), "debug leaked: {debug}");
    assert!(debug.contains("[REDACTED]"));

    let update: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_password": secret})).expect("update input");
    let debug = format!("{update:?}");
    assert!(!debug.contains(secret), "debug leaked: {debug}");
    assert!(debug.contains("[REDACTED]"));
    let cleared: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_password": null})).expect("clear input");
    assert_eq!(cleared.proxy_password, Some(None));
    let missing: UpdateProviderInput = serde_json::from_value(json!({})).expect("missing");
    assert_eq!(missing.proxy_password, None);
}

#[tokio::test]
async fn update_provider_clear_semantics_and_mode_switching() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (_core, admin, _secret_box) = open_core(&dir, None).await;
    let detail = admin
        .create_provider(manual_input(
            "manual",
            "http://127.0.0.1:9/v1",
            "http://127.0.0.1:8080",
            Some("user"),
            Some("secret"),
        ))
        .await
        .expect("create");
    let id = detail.provider.id;

    let cleared_password: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_password": null})).expect("clear password input");
    let updated = admin
        .update_provider(&id, cleared_password)
        .await
        .expect("clear password");
    assert!(!updated.provider.has_proxy_password);
    assert_eq!(
        updated.provider.proxy_url.as_deref(),
        Some("http://127.0.0.1:8080")
    );
    assert_eq!(updated.provider.proxy_username.as_deref(), Some("user"));
    assert_eq!(updated.provider.proxy_mode, ProxyMode::Manual);

    let empty_password: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_password": ""})).expect("empty password input");
    let err = admin
        .update_provider(&id, empty_password)
        .await
        .expect_err("empty password must be rejected");
    assert!(matches!(err, AdminError::Validation(_)));

    let cleared_username: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_username": null})).expect("clear username");
    let updated = admin
        .update_provider(&id, cleared_username)
        .await
        .expect("clear username");
    assert_eq!(updated.provider.proxy_username, None);
    assert_eq!(
        updated.provider.proxy_url.as_deref(),
        Some("http://127.0.0.1:8080")
    );

    let set_socks: UpdateProviderInput = serde_json::from_value(
        json!({"proxy_url": "socks5://127.0.0.1:1080", "proxy_password": "newpass"}),
    )
    .expect("set socks");
    let updated = admin
        .update_provider(&id, set_socks)
        .await
        .expect("set socks");
    assert_eq!(
        updated.provider.proxy_url.as_deref(),
        Some("socks5://127.0.0.1:1080")
    );
    assert!(updated.provider.has_proxy_password);

    let clear_url: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_url": null})).expect("clear url");
    let err = admin
        .update_provider(&id, clear_url)
        .await
        .expect_err("manual mode requires url");
    assert!(matches!(err, AdminError::Validation(_)));

    let switch_clash: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_mode": "clash"})).expect("clash mode");
    let updated = admin
        .update_provider(&id, switch_clash)
        .await
        .expect("switch to clash");
    assert_eq!(updated.provider.proxy_mode, ProxyMode::Clash);
    assert_eq!(updated.provider.proxy_url, None);
    assert_eq!(updated.provider.proxy_username, None);
    assert!(!updated.provider.has_proxy_password);

    let switch_manual_without_url: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_mode": "manual"})).expect("manual mode");
    let err = admin
        .update_provider(&id, switch_manual_without_url)
        .await
        .expect_err("manual mode needs url");
    assert!(matches!(err, AdminError::Validation(_)));

    let switch_manual: UpdateProviderInput = serde_json::from_value(
        json!({"proxy_mode": "manual", "proxy_url": "http://127.0.0.1:8088"}),
    )
    .expect("manual with url");
    let updated = admin
        .update_provider(&id, switch_manual)
        .await
        .expect("switch to manual");
    assert_eq!(updated.provider.proxy_mode, ProxyMode::Manual);
    assert_eq!(
        updated.provider.proxy_url.as_deref(),
        Some("http://127.0.0.1:8088")
    );

    let switch_direct: UpdateProviderInput =
        serde_json::from_value(json!({"proxy_mode": "direct"})).expect("direct");
    let updated = admin
        .update_provider(&id, switch_direct)
        .await
        .expect("switch to direct");
    assert_eq!(updated.provider.proxy_mode, ProxyMode::Direct);
    assert_eq!(updated.provider.proxy_url, None);
    assert_eq!(updated.provider.proxy_username, None);
    assert!(!updated.provider.has_proxy_password);
}

#[tokio::test]
async fn resolution_logic_covers_direct_manual_and_clash_fallback() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = LocalProxy::start().await;
    let (core, admin, _secret_box) = open_core(&dir, Some(active_clash_status(proxy.port))).await;

    let direct = admin
        .create_provider(provider_input(
            "direct",
            "http://127.0.0.1:9/v1",
            Some(ProxyMode::Direct),
        ))
        .await
        .expect("direct");
    assert_eq!(
        core.provider_proxy(&direct.provider.id).await,
        ProxyConfig::Direct
    );

    let manual = admin
        .create_provider(manual_input(
            "manual",
            "http://127.0.0.1:10/v1",
            "http://127.0.0.1:8899",
            Some("user"),
            Some("pass"),
        ))
        .await
        .expect("manual");
    assert_eq!(
        core.provider_proxy(&manual.provider.id).await,
        ProxyConfig::Proxy {
            url: "http://127.0.0.1:8899".to_string(),
            username: Some("user".to_string()),
            password: Some(zeroize::Zeroizing::new("pass".to_string())),
        }
    );

    let clash = admin
        .create_provider(provider_input(
            "clash",
            "http://127.0.0.1:11/v1",
            Some(ProxyMode::Clash),
        ))
        .await
        .expect("clash");
    assert_eq!(
        core.provider_proxy(&clash.provider.id).await,
        ProxyConfig::Proxy {
            url: format!("http://127.0.0.1:{}", proxy.port),
            username: None,
            password: None,
        }
    );

    let inactive_dir = tempfile::tempdir().expect("tempdir");
    let (inactive_core, inactive_admin, _) =
        open_core(&inactive_dir, Some(inactive_clash_status())).await;
    let inactive = inactive_admin
        .create_provider(provider_input(
            "clash-inactive",
            "http://127.0.0.1:12/v1",
            Some(ProxyMode::Clash),
        ))
        .await
        .expect("clash inactive");
    assert_eq!(
        inactive_core.provider_proxy(&inactive.provider.id).await,
        ProxyConfig::Direct
    );
}

#[tokio::test]
async fn manual_provider_routes_through_forward_proxy_with_basic_auth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = LocalProxy::start().await;
    let (core, admin, _secret_box) = open_core(&dir, None).await;
    let detail = admin
        .create_provider(manual_input(
            "manual",
            "http://upstream.invalid/v1",
            &proxy.url,
            Some("proxyuser"),
            Some("proxypass"),
        ))
        .await
        .expect("create manual provider");
    let provider_id = detail.provider.id.clone();
    let vkey = setup_route(&admin, &provider_id).await;

    let response = core
        .proxy()
        .execute_chat(
            "req-manual",
            relay_core::now_ms(),
            Some(&format!("Bearer {vkey}")),
            &chat_body(),
        )
        .await
        .expect("chat via manual proxy");
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["choices"][0]["message"]["content"], "via proxy");

    let captures = proxy.captures();
    assert_eq!(captures.len(), 1);
    assert_eq!(captures[0].method, "POST");
    assert_eq!(
        captures[0].target,
        "http://upstream.invalid/v1/chat/completions"
    );
    assert_eq!(
        captures[0]
            .headers
            .get("proxy-authorization")
            .map(String::as_str),
        Some("Basic cHJveHl1c2VyOnByb3h5cGFzcw==")
    );

    let test_result = admin
        .test_provider(&provider_id, None)
        .await
        .expect("test provider");
    assert!(test_result.ok);
    let captures = proxy.captures();
    assert_eq!(captures.len(), 2);
    assert_eq!(captures[1].method, "GET");
    assert_eq!(captures[1].target, "http://upstream.invalid/v1/models");
    assert_eq!(
        captures[1]
            .headers
            .get("proxy-authorization")
            .map(String::as_str),
        Some("Basic cHJveHl1c2VyOnByb3h5cGFzcw==")
    );
}

#[tokio::test]
async fn direct_provider_bypasses_present_proxy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = LocalProxy::start().await;
    let mock = MockServer::start(Script::new(vec![Action::ChatNonStream {
        status: 200,
        body: json!({
            "id": "chatcmpl-direct",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "direct"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }),
        delay_ms: None,
        headers: HashMap::new(),
    }]));
    let (core, admin, _secret_box) = open_core(&dir, Some(active_clash_status(proxy.port))).await;
    let detail = admin
        .create_provider(provider_input(
            "direct",
            &format!("{}/v1", mock.base_url),
            Some(ProxyMode::Direct),
        ))
        .await
        .expect("create direct provider");
    let vkey = setup_route(&admin, &detail.provider.id).await;

    let response = core
        .proxy()
        .execute_chat(
            "req-direct",
            relay_core::now_ms(),
            Some(&format!("Bearer {vkey}")),
            &chat_body(),
        )
        .await
        .expect("direct chat");
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["choices"][0]["message"]["content"], "direct");
    assert_eq!(mock.request_count(), 1);
    assert!(proxy.captures().is_empty());
}

#[tokio::test]
async fn clash_provider_uses_listener_when_active_and_falls_back_direct_when_inactive() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = LocalProxy::start().await;
    let (core, admin, _secret_box) = open_core(&dir, Some(active_clash_status(proxy.port))).await;
    let detail = admin
        .create_provider(provider_input(
            "clash-active",
            "http://upstream.invalid/v1",
            Some(ProxyMode::Clash),
        ))
        .await
        .expect("create clash provider");
    let vkey = setup_route(&admin, &detail.provider.id).await;

    let response = core
        .proxy()
        .execute_chat(
            "req-clash-active",
            relay_core::now_ms(),
            Some(&format!("Bearer {vkey}")),
            &chat_body(),
        )
        .await
        .expect("chat via clash listener");
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["choices"][0]["message"]["content"], "via proxy");
    let captures = proxy.captures();
    assert_eq!(captures.len(), 1);
    assert_eq!(
        captures[0].target,
        "http://upstream.invalid/v1/chat/completions"
    );
    assert!(!captures[0].headers.contains_key("proxy-authorization"));

    let inactive_dir = tempfile::tempdir().expect("tempdir");
    let inactive_proxy = LocalProxy::start().await;
    let mock = MockServer::start(Script::new(vec![Action::ChatNonStream {
        status: 200,
        body: json!({
            "id": "chatcmpl-clash-direct",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "fallback"}}],
            "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
        }),
        delay_ms: None,
        headers: HashMap::new(),
    }]));
    let (inactive_core, inactive_admin, _) =
        open_core(&inactive_dir, Some(inactive_clash_status())).await;
    let inactive = inactive_admin
        .create_provider(provider_input(
            "clash-inactive",
            &format!("{}/v1", mock.base_url),
            Some(ProxyMode::Clash),
        ))
        .await
        .expect("create inactive clash provider");
    let vkey = setup_route(&inactive_admin, &inactive.provider.id).await;
    let response = inactive_core
        .proxy()
        .execute_chat(
            "req-clash-inactive",
            relay_core::now_ms(),
            Some(&format!("Bearer {vkey}")),
            &chat_body(),
        )
        .await
        .expect("chat direct fallback");
    assert_eq!(response.status, 200);
    let body: Value = serde_json::from_slice(&response.body).expect("json body");
    assert_eq!(body["choices"][0]["message"]["content"], "fallback");
    assert_eq!(mock.request_count(), 1);
    assert!(inactive_proxy.captures().is_empty());
    drop(inactive_proxy);
}

#[tokio::test]
async fn request_finishes_within_timeout_through_local_proxy() {
    let dir = tempfile::tempdir().expect("tempdir");
    let proxy = LocalProxy::start().await;
    let (core, admin, _) = open_core(&dir, None).await;
    let detail = admin
        .create_provider(manual_input(
            "fast",
            "http://upstream.invalid/v1",
            &proxy.url,
            None,
            None,
        ))
        .await
        .expect("create provider");
    let vkey = setup_route(&admin, &detail.provider.id).await;
    let started = std::time::Instant::now();
    let response = core
        .proxy()
        .execute_chat(
            "req-fast",
            relay_core::now_ms(),
            Some(&format!("Bearer {vkey}")),
            &chat_body(),
        )
        .await
        .expect("chat");
    assert_eq!(response.status, 200);
    assert!(started.elapsed() < Duration::from_secs(5));
}
