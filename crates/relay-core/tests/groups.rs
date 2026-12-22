use std::collections::HashSet;
use std::sync::Arc;

use relay_core::admin::groups::{CreateGroupInput, UpdateGroupInput};
use relay_core::admin::providers::{CreateModelInput, CreateProviderInput};
use relay_core::admin::vkeys::{CreateVirtualKeyInput, UpdateVirtualKeyInput};
use relay_core::admin::{AdminError, AdminService};
use relay_core::domain::ApiKeyInput;
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::Store;
use relay_core::store::StoreError;
use relay_core::{CoreConfig, RelayCore};
use rusqlite::params;
use tempfile::TempDir;

const V1_SQL: &str = r#"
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

CREATE TABLE provider_keys (
  id             TEXT PRIMARY KEY,
  provider_id    TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  label          TEXT NOT NULL DEFAULT '',
  sealed_key     BLOB NOT NULL,
  key_hint       TEXT NOT NULL,
  weight         INTEGER NOT NULL DEFAULT 1,
  enabled        INTEGER NOT NULL DEFAULT 1,
  cooldown_until INTEGER NOT NULL DEFAULT 0,
  last_error_code INTEGER,
  created_at     INTEGER NOT NULL,
  updated_at     INTEGER NOT NULL,
  UNIQUE(provider_id, key_hint)
);
CREATE INDEX idx_provider_keys_provider ON provider_keys(provider_id, enabled);

CREATE TABLE models (
  id                    TEXT PRIMARY KEY,
  public_name           TEXT NOT NULL UNIQUE,
  provider_id           TEXT NOT NULL REFERENCES providers(id) ON DELETE CASCADE,
  upstream_name         TEXT NOT NULL,
  enabled               INTEGER NOT NULL DEFAULT 1,
  context_window        INTEGER,
  max_output_tokens     INTEGER,
  input_modalities      TEXT,
  output_modalities     TEXT,
  capabilities          TEXT,
  pricing               TEXT,
  source                TEXT NOT NULL DEFAULT 'manual',
  discovered_meta       TEXT,
  created_at            INTEGER NOT NULL,
  updated_at            INTEGER NOT NULL,
  UNIQUE(provider_id, upstream_name)
);
CREATE INDEX idx_models_provider ON models(provider_id);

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

CREATE TABLE virtual_key_models (
  virtual_key_id TEXT NOT NULL REFERENCES virtual_keys(id) ON DELETE CASCADE,
  model_id       TEXT NOT NULL REFERENCES models(id) ON DELETE CASCADE,
  PRIMARY KEY (virtual_key_id, model_id)
);

CREATE TABLE requests (
  id               TEXT PRIMARY KEY,
  seq              INTEGER NOT NULL,
  virtual_key_id   TEXT,
  virtual_key_name TEXT,
  provider_id      TEXT,
  provider_name    TEXT,
  model_id         TEXT,
  public_model     TEXT,
  upstream_model   TEXT,
  endpoint         TEXT NOT NULL DEFAULT '/v1/chat/completions',
  stream           INTEGER NOT NULL DEFAULT 0,
  started_at       INTEGER NOT NULL,
  finished_at      INTEGER,
  total_latency_ms INTEGER,
  upstream_headers_ms INTEGER,
  ttft_ms          INTEGER,
  retry_count      INTEGER NOT NULL DEFAULT 0,
  http_status      INTEGER,
  upstream_status  INTEGER,
  outcome          TEXT NOT NULL DEFAULT 'in_progress',
  error_code       TEXT,
  error_message    TEXT,
  retry_chain      TEXT,
  input_tokens     INTEGER NOT NULL DEFAULT 0,
  output_tokens    INTEGER NOT NULL DEFAULT 0,
  cache_read_tokens INTEGER NOT NULL DEFAULT 0,
  cache_write_tokens INTEGER NOT NULL DEFAULT 0,
  reasoning_tokens INTEGER NOT NULL DEFAULT 0,
  usage_estimated  INTEGER NOT NULL DEFAULT 0,
  usage_source     TEXT NOT NULL DEFAULT 'none'
);

CREATE TABLE usage_rollup (
  bucket_minute      INTEGER NOT NULL,
  provider_id        TEXT NOT NULL DEFAULT '',
  public_model       TEXT NOT NULL DEFAULT '',
  virtual_key_id     TEXT NOT NULL DEFAULT '',
  outcome            TEXT NOT NULL DEFAULT '',
  request_count      INTEGER NOT NULL DEFAULT 0,
  success_count      INTEGER NOT NULL DEFAULT 0,
  error_count        INTEGER NOT NULL DEFAULT 0,
  input_tokens       INTEGER NOT NULL DEFAULT 0,
  output_tokens      INTEGER NOT NULL DEFAULT 0,
  cache_read_tokens  INTEGER NOT NULL DEFAULT 0,
  cache_write_tokens INTEGER NOT NULL DEFAULT 0,
  reasoning_tokens   INTEGER NOT NULL DEFAULT 0,
  estimated_count    INTEGER NOT NULL DEFAULT 0,
  retry_total        INTEGER NOT NULL DEFAULT 0,
  latency_sum_ms     INTEGER NOT NULL DEFAULT 0,
  latency_max_ms     INTEGER NOT NULL DEFAULT 0,
  ttft_sum_ms        INTEGER NOT NULL DEFAULT 0,
  ttft_count         INTEGER NOT NULL DEFAULT 0,
  headers_sum_ms     INTEGER NOT NULL DEFAULT 0,
  headers_count      INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (bucket_minute, provider_id, public_model, virtual_key_id, outcome)
);

CREATE TABLE settings (
  key        TEXT PRIMARY KEY,
  value      TEXT NOT NULL,
  updated_at INTEGER NOT NULL
);
"#;

async fn setup() -> (TempDir, Arc<RelayCore>, AdminService) {
    let dir = tempfile::tempdir().expect("tempdir");
    let core = Arc::new(
        RelayCore::open(CoreConfig::new(
            dir.path(),
            Arc::new(MemorySecretBox::new()),
        ))
        .await
        .expect("open core"),
    );
    let admin = AdminService::new(core.clone());
    (dir, core, admin)
}

fn provider_input(name: &str, base_url: &str) -> CreateProviderInput {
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
        api_keys: vec![ApiKeyInput {
            label: "primary".to_string(),
            api_key: "sk-groups1234567890".to_string(),
            weight: 1,
        }],
    }
}

fn model_input(
    provider_id: &str,
    public_name: &str,
    upstream_name: &str,
    enabled: bool,
) -> CreateModelInput {
    CreateModelInput {
        public_name: public_name.to_string(),
        provider_id: provider_id.to_string(),
        upstream_name: upstream_name.to_string(),
        enabled: Some(enabled),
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

fn group_input(name: &str, description: &str, model_ids: Vec<String>) -> CreateGroupInput {
    CreateGroupInput {
        name: name.to_string(),
        description: description.to_string(),
        model_ids,
    }
}

#[tokio::test]
async fn v1_database_migrates_to_v2_and_preserves_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("open raw");
        conn.execute_batch(V1_SQL).expect("v1 schema");
        conn.pragma_update(None, "user_version", 1).expect("set v1");
        let now = 1_700_000_000_000i64;
        conn.execute(
            "INSERT INTO providers (id, name, base_url, created_at, updated_at) VALUES ('p1', 'provider-v1', 'http://127.0.0.1:9/v1', ?1, ?1)",
            params![now],
        )
        .expect("insert provider");
        conn.execute(
            "INSERT INTO models (id, public_name, provider_id, upstream_name, created_at, updated_at) VALUES ('m1', 'public-v1', 'p1', 'upstream-v1', ?1, ?1)",
            params![now],
        )
        .expect("insert model");
        conn.execute(
            "INSERT INTO virtual_keys (id, name, key_prefix, key_hash, key_hint, created_at, updated_at) VALUES ('vk1', 'client-v1', 'rk-v1prefix', 'hash-v1', 'rk-***v1', ?1, ?1)",
            params![now],
        )
        .expect("insert vkey");
        conn.execute(
            "INSERT INTO virtual_key_models (virtual_key_id, model_id) VALUES ('vk1', 'm1')",
            [],
        )
        .expect("insert whitelist");
        conn.execute(
            "INSERT INTO settings (key, value, updated_at) VALUES ('server.bind', '\"127.0.0.1:8402\"', ?1)",
            params![now],
        )
        .expect("insert setting");
    }

    let store = Store::open(dir.path()).expect("migrate open store");
    assert_eq!(store.user_version().await.expect("version"), 6);
    assert!(store.foreign_keys_enabled().await.expect("fk"));

    let provider = store
        .get_provider("p1")
        .await
        .expect("get provider")
        .expect("provider preserved");
    assert_eq!(provider.name, "provider-v1");

    let vk = store
        .get_virtual_key("vk1")
        .await
        .expect("get vkey")
        .expect("vkey preserved");
    assert_eq!(vk.name, "client-v1");
    assert_eq!(vk.allowed_model_ids, vec!["m1".to_string()]);
    assert_eq!(vk.allowed_models, vec!["public-v1".to_string()]);
    assert_eq!(vk.group_id, None);
    assert_eq!(vk.group_name, None);
    assert!(!vk.has_plaintext);
    assert_eq!(
        store
            .get_virtual_key_plaintext("vk1")
            .await
            .expect("legacy plaintext lookup"),
        Some(None)
    );

    // The new group binding column is usable after migration.
    let group = store
        .create_group(
            "migrated-group".to_string(),
            "after migration".to_string(),
            vec!["m1".to_string()],
        )
        .await
        .expect("create group");
    let bound = store
        .update_virtual_key(
            "vk1",
            relay_core::store::vkeys::VirtualKeyPatch {
                group_id: Some(Some(group.id)),
                ..Default::default()
            },
        )
        .await
        .expect("bind group");
    assert_eq!(bound.group_id, Some(group.id));
    assert_eq!(bound.group_name.as_deref(), Some("migrated-group"));
}

#[tokio::test]
async fn group_crud_roundtrip_and_unique_name_conflict() {
    let (_dir, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input("provider-a", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provider");
    let model_a = admin
        .create_model(model_input(&provider.provider.id, "public-a", "up-a", true))
        .await
        .expect("create model a");
    let model_b = admin
        .create_model(model_input(&provider.provider.id, "public-b", "up-b", true))
        .await
        .expect("create model b");

    let created = admin
        .create_model_group(group_input(
            "  fast  ",
            "  fast models  ",
            vec![model_a.id.clone(), model_b.id.clone(), model_a.id.clone()],
        ))
        .await
        .expect("create group");
    assert_eq!(created.name, "fast");
    assert_eq!(created.description, "fast models");
    assert_eq!(created.model_ids.len(), 2);
    let expected: HashSet<String> = [model_a.id.clone(), model_b.id.clone()]
        .into_iter()
        .collect();
    assert_eq!(
        created.model_ids.iter().cloned().collect::<HashSet<_>>(),
        expected
    );
    assert!(created.created_at > 0);
    assert_eq!(created.created_at, created.updated_at);

    let duplicate = admin
        .create_model_group(group_input("fast", "", Vec::new()))
        .await
        .expect_err("duplicate name conflicts");
    assert!(matches!(duplicate, AdminError::Conflict(_)));

    let store_duplicate = core
        .store()
        .create_group("fast".to_string(), String::new(), Vec::new())
        .await
        .expect_err("store duplicate name conflicts");
    assert!(matches!(store_duplicate, StoreError::Conflict(_)));

    let listed = admin.list_model_groups().await.expect("list groups");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].id, created.id);

    let fetched = admin.get_model_group(created.id).await.expect("get group");
    assert_eq!(fetched, created);

    let updated = admin
        .update_model_group(
            created.id,
            UpdateGroupInput {
                name: Some("renamed".to_string()),
                description: Some("narrowed".to_string()),
                model_ids: Some(vec![model_b.id.clone()]),
            },
        )
        .await
        .expect("update group");
    assert_eq!(updated.name, "renamed");
    assert_eq!(updated.description, "narrowed");
    assert_eq!(updated.model_ids, vec![model_b.id.clone()]);
    assert_eq!(updated.created_at, created.created_at);
    assert!(updated.updated_at >= created.updated_at);

    let description_only = admin
        .update_model_group(
            created.id,
            UpdateGroupInput {
                description: Some("only description".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect("partial update");
    assert_eq!(description_only.name, "renamed");
    assert_eq!(description_only.description, "only description");
    assert_eq!(description_only.model_ids, vec![model_b.id.clone()]);

    let second = admin
        .create_model_group(group_input("other", "", Vec::new()))
        .await
        .expect("create second group");
    let rename_conflict = admin
        .update_model_group(
            second.id,
            UpdateGroupInput {
                name: Some("renamed".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("rename to existing name conflicts");
    assert!(matches!(rename_conflict, AdminError::Conflict(_)));

    admin
        .delete_model_group(created.id)
        .await
        .expect("delete group");
    let missing = admin
        .get_model_group(created.id)
        .await
        .expect_err("deleted group is gone");
    assert!(matches!(missing, AdminError::NotFound(_)));
    assert_eq!(admin.list_model_groups().await.expect("list").len(), 1);
}

#[tokio::test]
async fn group_validation_rejects_bad_names_models_and_group_refs() {
    let (_dir, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input("provider-a", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provider");
    let model = admin
        .create_model(model_input(&provider.provider.id, "public-a", "up-a", true))
        .await
        .expect("create model");

    let blank_name = admin
        .create_model_group(group_input("   ", "", Vec::new()))
        .await
        .expect_err("blank name rejected");
    assert!(matches!(blank_name, AdminError::Validation(_)));

    let long_description = admin
        .create_model_group(group_input("valid", &"x".repeat(2001), Vec::new()))
        .await
        .expect_err("description too long");
    assert!(matches!(long_description, AdminError::Validation(_)));

    let unknown_model = admin
        .create_model_group(group_input("valid", "", vec!["missing-model".to_string()]))
        .await
        .expect_err("unknown model id rejected");
    assert!(matches!(unknown_model, AdminError::Unprocessable(_)));

    let store_unknown_model = core
        .store()
        .create_group(
            "store-valid".to_string(),
            String::new(),
            vec!["missing-model".to_string()],
        )
        .await
        .expect_err("store rejects unknown model id");
    assert!(matches!(store_unknown_model, StoreError::NotFound(_)));

    let group = admin
        .create_model_group(group_input("valid", "", vec![model.id.clone()]))
        .await
        .expect("create group");

    let unknown_group_vkey = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: Some(999_999),
        })
        .await
        .expect_err("unknown group rejected on create");
    assert!(matches!(unknown_group_vkey, AdminError::Unprocessable(_)));

    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: Some(group.id),
        })
        .await
        .expect("create bound vkey");
    assert_eq!(created.virtual_key.group_id, Some(group.id));
    assert_eq!(created.virtual_key.group_name.as_deref(), Some("valid"));

    let unknown_group_patch = admin
        .update_virtual_key(
            &created.virtual_key.id,
            UpdateVirtualKeyInput {
                group_id: Some(Some(888_888)),
                ..Default::default()
            },
        )
        .await
        .expect_err("unknown group rejected on update");
    assert!(matches!(unknown_group_patch, AdminError::Unprocessable(_)));
}

#[tokio::test]
async fn snapshot_unions_explicit_whitelist_with_group_and_hot_reloads() {
    let (_dir, core, admin) = setup().await;
    let provider = admin
        .create_provider(provider_input("provider-a", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provider");
    let model_a = admin
        .create_model(model_input(&provider.provider.id, "public-a", "up-a", true))
        .await
        .expect("create model a");
    let model_b = admin
        .create_model(model_input(&provider.provider.id, "public-b", "up-b", true))
        .await
        .expect("create model b");
    let model_c = admin
        .create_model(model_input(&provider.provider.id, "public-c", "up-c", true))
        .await
        .expect("create model c");

    let group = admin
        .create_model_group(group_input("group-ab", "ab", vec![model_b.id.clone()]))
        .await
        .expect("create group");

    let bound = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "bound".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model_a.id.clone()],
            enabled: None,
            group_id: Some(group.id),
        })
        .await
        .expect("create bound vkey");
    let group_only = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "group-only".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: Some(group.id),
        })
        .await
        .expect("create group-only vkey");
    assert_eq!(
        bound.virtual_key.allowed_model_ids,
        vec![model_a.id.clone()]
    );

    let bound_hash = sha256_hex(&bound.key);
    let group_only_hash = sha256_hex(&group_only.key);

    let snapshot = core.config();
    let bound_cfg = snapshot
        .virtual_keys
        .get(&bound_hash)
        .expect("bound vkey in snapshot");
    assert_eq!(bound_cfg.group_id, Some(group.id));
    assert_eq!(
        bound_cfg.allowed_models,
        [model_a.id.clone(), model_b.id.clone()]
            .into_iter()
            .collect::<HashSet<_>>()
    );
    assert!(!bound_cfg.allowed_models.contains(&model_c.id));
    let group_only_cfg = snapshot
        .virtual_keys
        .get(&group_only_hash)
        .expect("group-only vkey in snapshot");
    assert_eq!(
        group_only_cfg.allowed_models,
        [model_b.id.clone()].into_iter().collect::<HashSet<_>>()
    );
    let group_cfg = snapshot.groups.get(&group.id).expect("group in snapshot");
    assert_eq!(group_cfg.name, "group-ab");
    assert!(group_cfg.model_ids.contains(&model_b.id));

    // Updating group models reloads the snapshot without restart.
    admin
        .update_model_group(
            group.id,
            UpdateGroupInput {
                model_ids: Some(vec![model_c.id.clone()]),
                ..Default::default()
            },
        )
        .await
        .expect("update group models");
    let snapshot = core.config();
    let bound_cfg = snapshot
        .virtual_keys
        .get(&bound_hash)
        .expect("bound vkey in snapshot");
    assert_eq!(
        bound_cfg.allowed_models,
        [model_a.id.clone(), model_c.id.clone()]
            .into_iter()
            .collect::<HashSet<_>>()
    );
    let group_only_cfg = snapshot
        .virtual_keys
        .get(&group_only_hash)
        .expect("group-only vkey in snapshot");
    assert_eq!(
        group_only_cfg.allowed_models,
        [model_c.id.clone()].into_iter().collect::<HashSet<_>>()
    );

    // Clearing group_id falls back to the explicit whitelist only.
    let cleared = admin
        .update_virtual_key(
            &bound.virtual_key.id,
            UpdateVirtualKeyInput {
                group_id: Some(None),
                ..Default::default()
            },
        )
        .await
        .expect("clear group binding");
    assert_eq!(cleared.group_id, None);
    assert_eq!(cleared.group_name, None);
    let snapshot = core.config();
    assert_eq!(
        snapshot
            .virtual_keys
            .get(&bound_hash)
            .expect("bound vkey in snapshot")
            .allowed_models,
        [model_a.id.clone()].into_iter().collect::<HashSet<_>>()
    );

    // Re-binding restores the union.
    admin
        .update_virtual_key(
            &bound.virtual_key.id,
            UpdateVirtualKeyInput {
                group_id: Some(Some(group.id)),
                ..Default::default()
            },
        )
        .await
        .expect("rebind group");
    let snapshot = core.config();
    assert!(snapshot
        .virtual_keys
        .get(&bound_hash)
        .expect("bound vkey in snapshot")
        .allowed_models
        .contains(&model_c.id));

    // Deleting the group nullifies bound keys and reloads the snapshot.
    admin
        .delete_model_group(group.id)
        .await
        .expect("delete group");
    assert!(core.config().groups.is_empty());
    let snapshot = core.config();
    let bound_cfg = snapshot
        .virtual_keys
        .get(&bound_hash)
        .expect("bound vkey in snapshot");
    assert_eq!(bound_cfg.group_id, None);
    assert_eq!(
        bound_cfg.allowed_models,
        [model_a.id.clone()].into_iter().collect::<HashSet<_>>()
    );
    let stored = core
        .store()
        .get_virtual_key(&bound.virtual_key.id)
        .await
        .expect("get bound vkey")
        .expect("vkey exists");
    assert_eq!(stored.group_id, None);
    assert_eq!(stored.group_name, None);
    let stored_group_only = core
        .store()
        .get_virtual_key(&group_only.virtual_key.id)
        .await
        .expect("get group-only vkey")
        .expect("vkey exists");
    assert_eq!(stored_group_only.group_id, None);
    let snapshot = core.config();
    assert!(snapshot
        .virtual_keys
        .get(&group_only_hash)
        .expect("group-only vkey in snapshot")
        .allowed_models
        .is_empty());
}
