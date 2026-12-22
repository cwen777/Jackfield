use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use relay_core::admin::providers::CreateProviderInput;
use relay_core::admin::vkeys::CreateVirtualKeyInput;
use relay_core::admin::AdminService;
use relay_core::config::DEFAULT_BIND;
use relay_core::domain::{ApiKeyInput, KeyStrategy};
use relay_core::secrets::{MemorySecretBox, SecretBox, SecretError};
use relay_core::store::providers::NewProvider;
use relay_core::{CoreConfig, RelayCore};
use tempfile::tempdir;

struct FlakySecretBox {
    inner: Arc<MemorySecretBox>,
    fail: AtomicBool,
}

impl FlakySecretBox {
    fn new(inner: Arc<MemorySecretBox>) -> Self {
        Self {
            inner,
            fail: AtomicBool::new(false),
        }
    }
}

impl SecretBox for FlakySecretBox {
    fn get_or_create_master_key(&self) -> Result<[u8; 32], SecretError> {
        if self.fail.load(Ordering::SeqCst) {
            return Err(SecretError::Keyring("injected keyring failure".to_string()));
        }
        self.inner.get_or_create_master_key()
    }
}

async fn open_core(data_dir: &std::path::Path, secret_box: Arc<dyn SecretBox>) -> Arc<RelayCore> {
    Arc::new(
        RelayCore::open(CoreConfig::new(data_dir, secret_box))
            .await
            .expect("open core"),
    )
}

#[tokio::test]
async fn snapshot_reflects_writes_and_reopen() {
    let dir = tempdir().expect("tempdir");
    let secret_box = Arc::new(MemorySecretBox::new());
    let master = secret_box.get_or_create_master_key().expect("master key");
    let core = open_core(dir.path(), secret_box.clone()).await;
    let admin = AdminService::new(core.clone());

    let initial = core.config();
    assert!(initial.providers.is_empty());
    assert!(initial.models_by_public.is_empty());
    assert!(initial.virtual_keys.is_empty());
    assert_eq!(initial.settings.bind, DEFAULT_BIND);

    let provider = admin
        .create_provider(CreateProviderInput {
            name: "provider-a".to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            enabled: None,
            key_strategy: Some(KeyStrategy::Weighted),
            timeout_ms: None,
            max_retries: None,
            max_concurrency: None,
            proxy_mode: None,
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
            api_keys: vec![ApiKeyInput {
                label: "primary".to_string(),
                api_key: "sk-1234567890abcdef".to_string(),
                weight: 2,
            }],
        })
        .await
        .expect("create provider");
    let provider_id = provider.provider.id.clone();

    let after_provider = core.config();
    let provider_cfg = after_provider
        .providers
        .get(&provider_id)
        .expect("provider visible in snapshot");
    assert_eq!(provider_cfg.key_strategy, KeyStrategy::Weighted);
    assert_eq!(provider_cfg.keys.len(), 1);
    let runtime = after_provider
        .key_runtime
        .get(&provider_id)
        .expect("runtime present");
    assert_eq!(runtime.key_count(), 1);
    let key_id = provider_cfg.keys[0].id.clone();
    assert_eq!(
        runtime.key(&key_id).as_deref().map(String::as_str),
        Some("sk-1234567890abcdef")
    );

    let model = admin
        .create_model(relay_core::admin::providers::CreateModelInput {
            public_name: "public-a".to_string(),
            provider_id: provider_id.clone(),
            upstream_name: "upstream-a".to_string(),
            enabled: None,
            context_window: Some(8192),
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

    let after_model = core.config();
    let routes = after_model
        .models_by_public
        .get("public-a")
        .expect("model visible in snapshot");
    assert_eq!(routes.len(), 1);
    let route = &routes[0];
    assert_eq!(route.upstream_name, "upstream-a");
    assert_eq!(route.provider_id, provider_id);
    assert_eq!(route.model_id, model.id);
    assert_eq!(
        after_model
            .models_by_qualified
            .get("provider-a/public-a")
            .expect("qualified route in snapshot")
            .model_id,
        model.id
    );

    let created_vk = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client-a".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let vk_hash = relay_core::secrets::sha256_hex(&created_vk.key);
    let after_vk = core.config();
    let vk_cfg = after_vk
        .virtual_keys
        .get(&vk_hash)
        .expect("virtual key visible in snapshot");
    assert!(vk_cfg.enabled);
    assert!(vk_cfg.allowed_models.contains(&model.id));
    assert!(core.find_virtual_key(&created_vk.key).is_some());

    let disabled = admin
        .update_virtual_key(
            &created_vk.virtual_key.id,
            relay_core::admin::vkeys::UpdateVirtualKeyInput {
                name: None,
                enabled: Some(false),
                expires_at: None,
                group_id: None,
            },
        )
        .await
        .expect("disable vkey");
    assert!(!disabled.enabled);
    let after_disable = core.config();
    assert!(
        !after_disable
            .virtual_keys
            .get(&vk_hash)
            .expect("vkey still in snapshot")
            .enabled
    );

    let reopened_secret_box = Arc::new(MemorySecretBox::with_key(master));
    let reopened = open_core(dir.path(), reopened_secret_box).await;
    let reopened_cfg = reopened.config();
    assert_eq!(reopened_cfg.providers.len(), 1);
    assert!(reopened_cfg.providers.contains_key(&provider_id));
    assert!(reopened_cfg.models_by_public.contains_key("public-a"));
    let reopened_vk = reopened_cfg
        .virtual_keys
        .get(&vk_hash)
        .expect("vkey persisted");
    assert!(!reopened_vk.enabled);
    let reopened_runtime = reopened_cfg
        .key_runtime
        .get(&provider_id)
        .expect("runtime rebuilt");
    assert_eq!(
        reopened_runtime.key(&key_id).as_deref().map(String::as_str),
        Some("sk-1234567890abcdef")
    );
}

#[tokio::test]
async fn reload_keeps_previous_snapshot_on_secret_error() {
    let dir = tempdir().expect("tempdir");
    let inner = Arc::new(MemorySecretBox::new());
    let secret_box = Arc::new(FlakySecretBox::new(inner));
    let core = open_core(dir.path(), secret_box.clone()).await;
    let admin = AdminService::new(core.clone());

    let provider = admin
        .create_provider(CreateProviderInput {
            name: "provider-a".to_string(),
            base_url: "http://127.0.0.1:9/v1".to_string(),
            enabled: None,
            key_strategy: None,
            timeout_ms: None,
            max_retries: None,
            max_concurrency: None,
            proxy_mode: None,
            proxy_url: None,
            proxy_username: None,
            proxy_password: None,
            api_keys: vec![ApiKeyInput {
                label: "primary".to_string(),
                api_key: "sk-1234567890abcdef".to_string(),
                weight: 1,
            }],
        })
        .await
        .expect("create provider");
    let provider_id = provider.provider.id.clone();
    assert!(core.config().providers.contains_key(&provider_id));

    // Insert a new provider directly into the store while the secret box fails.
    core.store()
        .create_provider(NewProvider {
            name: "provider-b".to_string(),
            base_url: "http://127.0.0.1:10/v1".to_string(),
            enabled: true,
            key_strategy: KeyStrategy::RoundRobin,
            timeout_ms: 60_000,
            max_retries: 2,
            max_concurrency: None,
            proxy_mode: relay_core::domain::ProxyMode::Direct,
            proxy_url: None,
            proxy_username: None,
            proxy_password_sealed: None,
        })
        .await
        .expect("direct store create");

    secret_box.fail.store(true, Ordering::SeqCst);
    let result = core.reload_config().await;
    assert!(result.is_err(), "reload must fail when keyring fails");

    let snapshot = core.config();
    assert_eq!(snapshot.providers.len(), 1, "old snapshot must be retained");
    assert!(snapshot.providers.contains_key(&provider_id));
    let runtime = snapshot
        .key_runtime
        .get(&provider_id)
        .expect("runtime retained");
    assert_eq!(
        runtime.key_count(),
        1,
        "old plaintext key must remain usable"
    );

    secret_box.fail.store(false, Ordering::SeqCst);
    core.reload_config().await.expect("reload succeeds");
    assert_eq!(core.config().providers.len(), 2);
}

#[tokio::test]
async fn rotate_virtual_key_updates_snapshot_and_persists() {
    let dir = tempdir().expect("tempdir");
    let secret_box = Arc::new(MemorySecretBox::new());
    let master = secret_box.get_or_create_master_key().expect("master key");
    let core = open_core(dir.path(), secret_box.clone()).await;
    let admin = AdminService::new(core.clone());

    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "rotate-client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let id = created.virtual_key.id.clone();
    let old_hash = relay_core::secrets::sha256_hex(&created.key);
    assert!(core.config().virtual_keys.contains_key(&old_hash));

    let rotated = admin.rotate_virtual_key(&id).await.expect("rotate vkey");
    let new_hash = relay_core::secrets::sha256_hex(&rotated.key);
    assert_ne!(old_hash, new_hash);
    let snapshot = core.config();
    assert!(!snapshot.virtual_keys.contains_key(&old_hash));
    assert_eq!(
        snapshot
            .virtual_keys
            .get(&new_hash)
            .expect("rotated vkey visible in snapshot")
            .id,
        id
    );
    assert!(core.find_virtual_key(&created.key).is_none());
    assert_eq!(core.find_virtual_key(&rotated.key).expect("new key").id, id);

    let reopened_secret_box = Arc::new(MemorySecretBox::with_key(master));
    let reopened = open_core(dir.path(), reopened_secret_box).await;
    let reopened_cfg = reopened.config();
    assert!(!reopened_cfg.virtual_keys.contains_key(&old_hash));
    let reopened_vk = reopened_cfg
        .virtual_keys
        .get(&new_hash)
        .expect("rotated vkey persisted");
    assert_eq!(reopened_vk.id, id);
    assert!(reopened.find_virtual_key(&rotated.key).is_some());
    assert!(reopened.find_virtual_key(&created.key).is_none());
}
