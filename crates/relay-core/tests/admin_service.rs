use std::sync::Arc;

use relay_core::admin::groups::CreateGroupInput;
use relay_core::admin::providers::{
    CreateModelInput, CreateProviderInput, DiscoverInput, UpdateProviderInput,
};
use relay_core::admin::vkeys::{CreateVirtualKeyInput, UpdateVirtualKeyInput};
use relay_core::admin::{AdminError, AdminService, UpdateSettingsInput};
use relay_core::domain::{ApiKeyInput, ModelSource};
use relay_core::metadata::ModelsDevConfig;
use relay_core::secrets::redact::hint;
use relay_core::secrets::{sha256_hex, unseal, MemorySecretBox, SecretBox};
use relay_core::store::vkeys::NewVirtualKey;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
use tempfile::TempDir;

async fn setup() -> (TempDir, Arc<MemorySecretBox>, Arc<RelayCore>, AdminService) {
    let dir = tempfile::tempdir().expect("tempdir");
    let secret_box = Arc::new(MemorySecretBox::new());
    let mut cfg = CoreConfig::new(dir.path(), secret_box.clone());
    cfg.test_hooks.models_dev = Some(ModelsDevConfig::disabled(dir.path()));
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
    let admin = AdminService::new(core.clone());
    (dir, secret_box, core, admin)
}

fn api_key(key: &str) -> ApiKeyInput {
    ApiKeyInput {
        label: "primary".to_string(),
        api_key: key.to_string(),
        weight: 1,
    }
}

fn provider_input(name: &str, base_url: &str, keys: Vec<ApiKeyInput>) -> CreateProviderInput {
    CreateProviderInput {
        name: name.to_string(),
        base_url: base_url.to_string(),
        enabled: None,
        key_strategy: None,
        timeout_ms: None,
        max_retries: None,
        max_concurrency: None,
        proxy_mode: None,
        proxy_url: None,
        proxy_username: None,
        proxy_password: None,
        api_keys: keys,
    }
}

fn model_input(provider_id: &str, public_name: &str, upstream_name: &str) -> CreateModelInput {
    CreateModelInput {
        public_name: public_name.to_string(),
        provider_id: provider_id.to_string(),
        upstream_name: upstream_name.to_string(),
        enabled: None,
        context_window: None,
        max_output_tokens: None,
        input_modalities: None,
        output_modalities: None,
        capabilities: None,
        pricing: None,
        source: None,
        discovered_meta: None,
    }
}

#[tokio::test]
async fn provider_keys_are_sealed_and_only_hints_are_returned() {
    let (_dir, secret_box, core, admin) = setup().await;
    let key_one = "sk-aaaaaaaaaaaaaaaa1111";
    let key_two = "sk-bbbbbbbbbbbbbbbb2222";
    let detail = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:9/v1/",
            vec![api_key(key_one), api_key(key_two)],
        ))
        .await
        .expect("create provider");
    assert_eq!(detail.provider.base_url, "http://127.0.0.1:9/v1");
    assert_eq!(detail.keys.len(), 2);
    let hints: Vec<&str> = detail
        .keys
        .iter()
        .map(|key| key.key_hint.as_str())
        .collect();
    assert!(hints.contains(&"sk-***1111"));
    assert!(hints.contains(&"sk-***2222"));

    let serialized = serde_json::to_string(&detail).expect("serialize detail");
    assert!(!serialized.contains(key_one));
    assert!(!serialized.contains(key_two));

    let listed = admin.list_providers().await.expect("list providers");
    assert_eq!(listed.len(), 1);
    let listed_json = serde_json::to_string(&listed).expect("serialize list");
    assert!(!listed_json.contains(key_one));
    assert!(!listed_json.contains(key_two));

    let master = secret_box.get_or_create_master_key().expect("master key");
    for key in &detail.keys {
        let (_, sealed) = core
            .store()
            .get_provider_key_with_sealed(&key.id)
            .await
            .expect("get sealed")
            .expect("sealed row exists");
        let opened = unseal(&master, &sealed).expect("unseal");
        let plaintext = std::str::from_utf8(&opened).expect("utf8");
        let expected_plaintext = if key.key_hint == "sk-***1111" {
            key_one
        } else {
            key_two
        };
        assert_eq!(plaintext, expected_plaintext);
    }
}

#[tokio::test]
async fn virtual_key_is_returned_once_and_verifies_via_snapshot() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:9/v1",
            vec![api_key("sk-1234567890abcdef")],
        ))
        .await
        .expect("create provider");
    let model = admin
        .create_model(model_input(&provider.provider.id, "public-a", "upstream-a"))
        .await
        .expect("create model");

    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client-a".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model.id.clone()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let plaintext = created.key.clone();
    assert!(plaintext.starts_with("rk-"));
    assert_eq!(plaintext.len(), 67);
    assert_eq!(created.virtual_key.key_prefix, &plaintext[..11]);
    assert_eq!(created.virtual_key.key_hint, hint(&plaintext));
    assert_eq!(created.virtual_key.key_hash, sha256_hex(&plaintext));
    assert_eq!(
        created.virtual_key.allowed_model_ids,
        vec![model.id.clone()]
    );

    let found = core
        .find_virtual_key(&plaintext)
        .expect("plaintext verifies via snapshot");
    assert_eq!(found.id, created.virtual_key.id);
    assert!(found.allowed_models.contains(&model.id));

    let stored = core
        .store()
        .get_virtual_key(&created.virtual_key.id)
        .await
        .expect("get vkey")
        .expect("vkey exists");
    assert_eq!(stored.key_hash, sha256_hex(&plaintext));
    assert!(!format!("{stored:?}").contains(&plaintext));
    let json = serde_json::to_string(&stored).expect("serialize vkey");
    assert!(!json.contains(&plaintext));

    let duplicate_base = admin
        .create_provider(provider_input(
            "provider-b",
            "http://127.0.0.1:9/v1",
            Vec::new(),
        ))
        .await
        .expect_err("duplicate base_url conflicts");
    assert!(matches!(duplicate_base, AdminError::Conflict(_)));

    let duplicate_name = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:10/v1",
            Vec::new(),
        ))
        .await
        .expect_err("duplicate name conflicts");
    assert!(matches!(duplicate_name, AdminError::Conflict(_)));

    let bad_timeout = admin
        .create_provider(CreateProviderInput {
            timeout_ms: Some(500),
            ..provider_input("provider-c", "http://127.0.0.1:11/v1", Vec::new())
        })
        .await
        .expect_err("timeout out of range");
    assert!(matches!(bad_timeout, AdminError::Validation(_)));

    let bad_url = admin
        .create_provider(provider_input(
            "provider-d",
            "ftp://example.com/v1",
            Vec::new(),
        ))
        .await
        .expect_err("bad scheme");
    assert!(matches!(bad_url, AdminError::Validation(_)));

    let bad_key = admin
        .add_key(
            &provider.provider.id,
            relay_core::admin::providers::CreateKeyInput {
                label: "bad".to_string(),
                api_key: "sk-bad\nkey".to_string(),
                weight: None,
            },
        )
        .await
        .expect_err("control characters rejected");
    assert!(matches!(bad_key, AdminError::Validation(_)));

    let missing_model = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client-b".to_string(),
            expires_at: None,
            allowed_model_ids: vec!["missing-model".to_string()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect_err("unknown model id rejected");
    assert!(matches!(missing_model, AdminError::Unprocessable(_)));
}

#[tokio::test]
async fn discover_models_imports_from_mock_upstream() {
    let server = MockServer::start(Script::new(vec![Action::Models {
        status: 200,
        ids: vec![
            "gpt-one".to_string(),
            "gpt-two".to_string(),
            "gpt-three".to_string(),
        ],
        items: Vec::new(),
    }]));
    let (_dir, _secret_box, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "mock-provider",
            &format!("{}/v1", server.base_url),
            vec![api_key("sk-discover1234567890")],
        ))
        .await
        .expect("create provider");

    let result = admin
        .discover_models(
            &provider.provider.id,
            DiscoverInput {
                import: true,
                default_enabled: true,
            },
        )
        .await
        .expect("discover");
    assert_eq!(
        result.upstream_models,
        vec!["gpt-one", "gpt-two", "gpt-three"]
    );
    assert_eq!(result.imported.len(), 3);

    let models = admin.list_models(None, None).await.expect("list models");
    assert_eq!(models.len(), 3);
    assert!(models
        .iter()
        .all(|model| model.source == ModelSource::Discovered));
    assert!(core.config().models_by_public.contains_key("gpt-one"));
    assert_eq!(server.request_count(), 1);
}

#[tokio::test]
async fn set_virtual_key_models_syncs_snapshot() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:9/v1",
            vec![api_key("sk-1234567890abcdef")],
        ))
        .await
        .expect("create provider");
    let model_one = admin
        .create_model(model_input(&provider.provider.id, "model-one", "up-one"))
        .await
        .expect("create model one");
    let model_two = admin
        .create_model(model_input(&provider.provider.id, "model-two", "up-two"))
        .await
        .expect("create model two");
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let hash = sha256_hex(&created.key);
    assert!(core
        .config()
        .virtual_keys
        .get(&hash)
        .expect("vkey in snapshot")
        .allowed_models
        .is_empty());

    let updated = admin
        .set_virtual_key_models(
            &created.virtual_key.id,
            &[model_one.id.clone(), model_two.id.clone()],
        )
        .await
        .expect("set whitelist");
    assert_eq!(updated.allowed_models.len(), 2);
    let snapshot = core.config();
    let allowed = &snapshot
        .virtual_keys
        .get(&hash)
        .expect("vkey in snapshot")
        .allowed_models;
    assert!(allowed.contains(&model_one.id));
    assert!(allowed.contains(&model_two.id));

    admin
        .set_virtual_key_models(&created.virtual_key.id, std::slice::from_ref(&model_one.id))
        .await
        .expect("narrow whitelist");
    let narrowed = core.config();
    let allowed = &narrowed
        .virtual_keys
        .get(&hash)
        .expect("vkey in snapshot")
        .allowed_models;
    assert!(allowed.contains(&model_one.id));
    assert!(!allowed.contains(&model_two.id));

    let second = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client-2".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model_two.id.clone()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create second vkey");
    let second_cfg = core
        .config()
        .virtual_keys
        .get(&sha256_hex(&second.key))
        .cloned()
        .expect("second vkey in snapshot");
    assert!(second_cfg.allowed_models.contains(&model_two.id));

    let updated = admin
        .update_virtual_key(
            &created.virtual_key.id,
            UpdateVirtualKeyInput {
                name: Some("renamed".to_string()),
                enabled: Some(false),
                expires_at: None,
                group_id: None,
            },
        )
        .await
        .expect("update vkey");
    assert_eq!(updated.name, "renamed");
    assert!(
        !core
            .config()
            .virtual_keys
            .get(&hash)
            .expect("vkey in snapshot")
            .enabled
    );
}

#[tokio::test]
async fn test_provider_reports_success_and_failure() {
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
        Action::Models {
            status: 200,
            ids: vec!["model-b".to_string()],
            items: Vec::new(),
        },
    ]));
    let (_dir, _secret_box, _core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "mock-provider",
            &format!("{}/v1", server.base_url),
            vec![api_key("sk-test1234567890abcdef")],
        ))
        .await
        .expect("create provider");
    let key_id = provider.keys[0].id.clone();

    let ok = admin
        .test_provider(&provider.provider.id, None)
        .await
        .expect("test provider ok");
    assert!(ok.ok);
    assert_eq!(ok.status, Some(200));
    assert!(ok.latency_ms < 60_000);
    assert!(ok.error.is_none());

    let failed = admin
        .test_provider(&provider.provider.id, None)
        .await
        .expect("test provider failure");
    assert!(!failed.ok);
    assert_eq!(failed.status, Some(500));
    assert!(failed.error.is_some());

    let explicit_key = admin
        .test_provider(&provider.provider.id, Some(&key_id))
        .await
        .expect("test provider with key id");
    assert!(explicit_key.ok);
    assert_eq!(server.request_count(), 3);

    let missing = admin
        .test_provider("no-such-provider", None)
        .await
        .expect_err("missing provider");
    assert!(matches!(missing, AdminError::NotFound(_)));
}

#[tokio::test]
async fn admin_token_rotation_and_file_update() {
    let (_dir, _secret_box, core, admin) = setup().await;
    admin.ensure_admin_token().await.expect("ensure token");
    let token_path = core.admin_token_file().to_path_buf();
    let original = std::fs::read_to_string(&token_path)
        .expect("token file")
        .trim()
        .to_string();
    assert_eq!(original.len(), 64);
    assert!(admin.verify_admin_token(&original).await.expect("verify"));
    assert!(!admin
        .verify_admin_token("wrong-token")
        .await
        .expect("verify wrong"));

    let rotated = admin.rotate_admin_token().await.expect("rotate");
    assert_ne!(rotated, original);
    assert_eq!(rotated.len(), 64);
    assert!(!admin
        .verify_admin_token(&original)
        .await
        .expect("verify old"));
    assert!(admin
        .verify_admin_token(&rotated)
        .await
        .expect("verify new"));
    let on_disk = std::fs::read_to_string(&token_path)
        .expect("token file")
        .trim()
        .to_string();
    assert_eq!(on_disk, rotated);

    // Ensure is idempotent once the hash exists.
    admin.ensure_admin_token().await.expect("ensure again");
    assert!(admin
        .verify_admin_token(&rotated)
        .await
        .expect("verify rotated after ensure"));
}

#[tokio::test]
async fn settings_validation_persists_and_marks_restart_required() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let defaults = admin.get_settings().await.expect("get settings");
    assert_eq!(defaults.bind, "127.0.0.1:8402");
    assert_eq!(defaults.log_retention_days, 90);
    assert_eq!(defaults.max_concurrency, 256);
    assert_eq!(defaults.queue_timeout_ms, 500);
    assert_eq!(defaults.usage_batch_size, 64);

    let result = admin
        .update_settings(UpdateSettingsInput {
            bind: Some("localhost:18402".to_string()),
            log_retention_days: Some(30),
            max_concurrency: Some(128),
            queue_timeout_ms: Some(50),
            usage_batch_size: Some(32),
        })
        .await
        .expect("update settings");
    assert_eq!(result.settings.bind, "localhost:18402");
    assert_eq!(result.settings.log_retention_days, 30);
    assert_eq!(result.settings.max_concurrency, 128);
    assert_eq!(result.settings.queue_timeout_ms, 50);
    assert_eq!(result.settings.usage_batch_size, 32);
    assert!(result.restart_required.contains(&"bind".to_string()));
    let snapshot = core.config();
    assert_eq!(snapshot.settings.bind, "localhost:18402");
    assert_eq!(snapshot.settings.max_concurrency, 128);

    let rejected = admin
        .update_settings(UpdateSettingsInput {
            bind: Some("0.0.0.0:8080".to_string()),
            ..Default::default()
        })
        .await
        .expect_err("non-local bind rejected");
    assert!(matches!(rejected, AdminError::Validation(_)));

    let rejected = admin
        .update_settings(UpdateSettingsInput {
            log_retention_days: Some(-1),
            ..Default::default()
        })
        .await
        .expect_err("negative retention rejected");
    assert!(matches!(rejected, AdminError::Validation(_)));

    let unchanged = admin
        .get_settings()
        .await
        .expect("settings after rejected update");
    assert_eq!(unchanged.bind, "localhost:18402");
}

#[tokio::test]
async fn update_provider_validates_and_reloads() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:9/v1",
            vec![api_key("sk-1234567890abcdef")],
        ))
        .await
        .expect("create provider");
    let updated = admin
        .update_provider(
            &provider.provider.id,
            UpdateProviderInput {
                name: Some("provider-a-renamed".to_string()),
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("update provider");
    assert_eq!(updated.provider.name, "provider-a-renamed");
    assert!(!updated.provider.enabled);
    let snapshot = core.config();
    let cfg = snapshot
        .providers
        .get(&provider.provider.id)
        .expect("provider in snapshot");
    assert_eq!(cfg.name, "provider-a-renamed");
    assert!(!cfg.enabled);
}

#[tokio::test]
async fn reveal_virtual_key_handles_plaintext_legacy_and_missing() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "reveal-client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    assert!(created.virtual_key.has_plaintext);
    assert_eq!(
        admin
            .reveal_virtual_key(&created.virtual_key.id)
            .await
            .expect("reveal created key"),
        created.key
    );

    let stored = core
        .store()
        .get_virtual_key(&created.virtual_key.id)
        .await
        .expect("get vkey")
        .expect("vkey exists");
    assert!(stored.has_plaintext);
    assert!(!format!("{stored:?}").contains(&created.key));
    assert!(!serde_json::to_string(&stored)
        .expect("serialize vkey")
        .contains(&created.key));

    let legacy = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "legacy-client".to_string(),
            key_prefix: "rk-legacy001".to_string(),
            key_hash: "legacy-hash-admin".to_string(),
            key_hint: "rk-***acy1".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create legacy vkey");
    assert!(!legacy.has_plaintext);
    let legacy_error = admin
        .reveal_virtual_key(&legacy.id)
        .await
        .expect_err("legacy key cannot be revealed");
    match legacy_error {
        AdminError::Unprocessable(message) => assert_eq!(
            message,
            "该虚拟 Key 创建于旧版本，仅保存了哈希，无法恢复明文，请新建虚拟 Key"
        ),
        other => panic!("expected unprocessable error, got {other:?}"),
    }

    let missing_error = admin
        .reveal_virtual_key("missing-id")
        .await
        .expect_err("missing key must fail");
    assert!(matches!(missing_error, AdminError::NotFound(_)));
}

#[tokio::test]
async fn rotate_virtual_key_preserves_identity_and_replaces_secret() {
    let (_dir, _secret_box, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input(
            "provider-a",
            "http://127.0.0.1:9/v1",
            vec![api_key("sk-1234567890abcdef")],
        ))
        .await
        .expect("create provider");
    let model = admin
        .create_model(model_input(&provider.provider.id, "public-a", "upstream-a"))
        .await
        .expect("create model");
    let group = admin
        .create_model_group(CreateGroupInput {
            name: "rotate-group".to_string(),
            description: String::new(),
            model_ids: vec![model.id.clone()],
        })
        .await
        .expect("create group");
    let expires_at = relay_core::now_ms() + 3_600_000;
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "rotate-client".to_string(),
            expires_at: Some(expires_at),
            allowed_model_ids: vec![model.id.clone()],
            enabled: Some(false),
            group_id: Some(group.id),
        })
        .await
        .expect("create vkey");
    let old_key = created.key.clone();
    let old = created.virtual_key.clone();
    assert!(!old.enabled);
    assert!(old.has_plaintext);

    core.store()
        .touch_virtual_key(&old.id, old.updated_at + 100)
        .await
        .expect("touch vkey");
    let touched = core
        .store()
        .get_virtual_key(&old.id)
        .await
        .expect("get touched")
        .expect("vkey exists");
    assert!(touched.last_used_at.is_some());

    let rotated = admin
        .rotate_virtual_key(&old.id)
        .await
        .expect("rotate vkey");
    let new_key = rotated.key.clone();
    assert_ne!(new_key, old_key);
    assert_eq!(new_key.len(), 67);
    assert!(new_key.starts_with("rk-"));
    assert!(new_key[3..]
        .bytes()
        .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
    let vk = &rotated.virtual_key;
    assert_eq!(vk.id, old.id);
    assert_eq!(vk.name, old.name);
    assert_eq!(vk.enabled, old.enabled);
    assert_eq!(vk.expires_at, old.expires_at);
    assert_eq!(vk.group_id, old.group_id);
    assert_eq!(vk.group_name.as_deref(), Some("rotate-group"));
    assert_eq!(vk.allowed_model_ids, old.allowed_model_ids);
    assert_eq!(vk.allowed_models, old.allowed_models);
    assert_eq!(vk.created_at, old.created_at);
    assert_eq!(vk.key_prefix, &new_key[..11]);
    assert_eq!(vk.key_hint, hint(&new_key));
    assert_eq!(vk.key_hash, sha256_hex(&new_key));
    assert_ne!(vk.key_prefix, old.key_prefix);
    assert_ne!(vk.key_hash, old.key_hash);
    assert!(vk.has_plaintext);
    assert!(vk.updated_at >= old.updated_at);
    assert_eq!(vk.last_used_at, None);

    assert!(core.find_virtual_key(&old_key).is_none());
    let found = core
        .find_virtual_key(&new_key)
        .expect("new key in snapshot");
    assert_eq!(found.id, old.id);
    assert_eq!(
        admin
            .reveal_virtual_key(&old.id)
            .await
            .expect("reveal rotated key"),
        new_key
    );

    let stored = core
        .store()
        .get_virtual_key(&old.id)
        .await
        .expect("get vkey")
        .expect("vkey exists");
    assert_eq!(stored.key_hash, sha256_hex(&new_key));
    let debug = format!("{stored:?}");
    assert!(!debug.contains(&new_key));
    assert!(!debug.contains(&old_key));
    let json = serde_json::to_string(&stored).expect("serialize vkey");
    assert!(!json.contains(&new_key));
    assert!(!json.contains(&old_key));

    let legacy = core
        .store()
        .create_virtual_key(NewVirtualKey {
            name: "legacy-rotate".to_string(),
            key_prefix: "rk-legacy000".to_string(),
            key_hash: "legacy-rotate-hash".to_string(),
            key_hint: "rk-***0000".to_string(),
            enabled: true,
            expires_at: None,
            allowed_model_ids: Vec::new(),
            group_id: None,
            key_plaintext: None,
        })
        .await
        .expect("create legacy vkey");
    assert!(!legacy.has_plaintext);
    assert!(matches!(
        admin
            .reveal_virtual_key(&legacy.id)
            .await
            .expect_err("legacy reveal fails"),
        AdminError::Unprocessable(_)
    ));
    let rotated_legacy = admin
        .rotate_virtual_key(&legacy.id)
        .await
        .expect("rotate legacy vkey");
    assert_eq!(rotated_legacy.virtual_key.id, legacy.id);
    assert!(rotated_legacy.virtual_key.has_plaintext);
    assert_eq!(
        rotated_legacy.virtual_key.key_hash,
        sha256_hex(&rotated_legacy.key)
    );
    assert_eq!(
        admin
            .reveal_virtual_key(&legacy.id)
            .await
            .expect("reveal rotated legacy key"),
        rotated_legacy.key
    );

    let missing = admin
        .rotate_virtual_key("missing-id")
        .await
        .expect_err("missing rotate must fail");
    assert!(matches!(missing, AdminError::NotFound(_)));
}
