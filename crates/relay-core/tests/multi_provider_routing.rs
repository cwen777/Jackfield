use std::collections::HashSet;
use std::sync::Arc;

use relay_core::admin::groups::CreateGroupInput;
use relay_core::admin::providers::{CreateModelInput, CreateProviderInput, DiscoverInput};
use relay_core::admin::vkeys::CreateVirtualKeyInput;
use relay_core::admin::{AdminError, AdminService};
use relay_core::domain::ApiKeyInput;
use relay_core::proxy::routing::{authenticate_vkey, resolve_model, RouteError};
use relay_core::secrets::{sha256_hex, MemorySecretBox};
use relay_core::store::providers::NewModel;
use relay_core::store::Store;
use relay_core::store::StoreError;
use relay_core::{CoreConfig, RelayCore};
use relay_mock::{Action, MockServer, Script};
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

const V2_SQL: &str = r#"
CREATE TABLE model_groups (
  id          INTEGER PRIMARY KEY AUTOINCREMENT,
  name        TEXT NOT NULL UNIQUE,
  description TEXT NOT NULL DEFAULT '',
  created_at  INTEGER NOT NULL,
  updated_at  INTEGER NOT NULL
);

CREATE TABLE model_group_models (
  group_id INTEGER NOT NULL REFERENCES model_groups(id) ON DELETE CASCADE,
  model_id TEXT NOT NULL,
  PRIMARY KEY (group_id, model_id)
) WITHOUT ROWID;

ALTER TABLE virtual_keys ADD COLUMN group_id INTEGER REFERENCES model_groups(id) ON DELETE SET NULL;
"#;

async fn setup() -> (TempDir, Arc<RelayCore>, AdminService) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = CoreConfig::new(dir.path(), Arc::new(MemorySecretBox::new()));
    cfg.test_hooks.retry_base_delay_ms = Some(0);
    cfg.test_hooks.models_dev = Some(relay_core::metadata::ModelsDevConfig::disabled(dir.path()));
    let core = Arc::new(RelayCore::open(cfg).await.expect("open core"));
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
            api_key: "sk-multi1234567890".to_string(),
            weight: 1,
        }],
    }
}

fn model_input(provider_id: &str, public_name: &str, upstream_name: &str) -> CreateModelInput {
    CreateModelInput {
        public_name: public_name.to_string(),
        provider_id: provider_id.to_string(),
        upstream_name: upstream_name.to_string(),
        enabled: Some(true),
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
async fn v2_database_migrates_to_v3_and_preserves_data() {
    let dir = tempfile::tempdir().expect("tempdir");
    {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("open raw");
        conn.execute_batch(V1_SQL).expect("v1 schema");
        conn.execute_batch(V2_SQL).expect("v2 schema");
        conn.pragma_update(None, "user_version", 2).expect("set v2");
        let now = 1_700_000_000_000i64;
        conn.execute(
            "INSERT INTO providers (id, name, base_url, created_at, updated_at) VALUES ('p1', 'provider-v2', 'http://127.0.0.1:9/v1', ?1, ?1)",
            params![now],
        )
        .expect("insert provider p1");
        conn.execute(
            "INSERT INTO providers (id, name, base_url, created_at, updated_at) VALUES ('p2', 'provider-other', 'http://127.0.0.1:10/v1', ?1, ?1)",
            params![now],
        )
        .expect("insert provider p2");
        conn.execute(
            "INSERT INTO models (id, public_name, provider_id, upstream_name, enabled, context_window, max_output_tokens, input_modalities, output_modalities, capabilities, pricing, source, discovered_meta, created_at, updated_at) VALUES ('m1', 'shared-v2', 'p1', 'upstream-v2', 1, 65536, 4096, '[\"text\"]', '[\"text\"]', '{\"tools\":true}', '{\"currency\":\"USD\"}', 'discovered', '{\"origin\":\"v2\"}', ?1, ?1)",
            params![now],
        )
        .expect("insert model m1");
        conn.execute(
            "INSERT INTO models (id, public_name, provider_id, upstream_name, created_at, updated_at) VALUES ('m2', 'other-v2', 'p2', 'upstream-other', ?1, ?1)",
            params![now],
        )
        .expect("insert model m2");
        conn.execute(
            "INSERT INTO virtual_keys (id, name, key_prefix, key_hash, key_hint, created_at, updated_at) VALUES ('vk1', 'client-v2', 'rk-v2prefix', 'hash-v2', 'rk-***v2', ?1, ?1)",
            params![now],
        )
        .expect("insert vkey");
        conn.execute(
            "INSERT INTO virtual_key_models (virtual_key_id, model_id) VALUES ('vk1', 'm1')",
            [],
        )
        .expect("insert whitelist");
        conn.execute(
            "INSERT INTO model_groups (id, name, description, created_at, updated_at) VALUES (1, 'group-v2', 'migrated', ?1, ?1)",
            params![now],
        )
        .expect("insert group");
        conn.execute(
            "INSERT INTO model_group_models (group_id, model_id) VALUES (1, 'm1')",
            [],
        )
        .expect("insert group model");
        conn.execute("UPDATE virtual_keys SET group_id = 1 WHERE id = 'vk1'", [])
            .expect("bind group");
    }

    let store = Store::open(dir.path()).expect("migrate open store");
    assert_eq!(store.user_version().await.expect("version"), 6);
    assert!(store.foreign_keys_enabled().await.expect("fk"));

    let violations = {
        let conn = rusqlite::Connection::open(dir.path().join("relay.db")).expect("raw check");
        let mut stmt = conn
            .prepare("PRAGMA foreign_key_check")
            .expect("prepare fk check");
        let mut rows = stmt.query([]).expect("run fk check");
        let mut count = 0;
        while rows.next().expect("next fk row").is_some() {
            count += 1;
        }
        count
    };
    assert_eq!(
        violations, 0,
        "foreign_key_check must be clean after v3 rebuild"
    );

    let provider = store
        .get_provider("p1")
        .await
        .expect("get provider")
        .expect("provider preserved");
    assert_eq!(provider.name, "provider-v2");

    let model = store
        .get_model("m1")
        .await
        .expect("get model")
        .expect("model preserved");
    assert_eq!(model.public_name, "shared-v2");
    assert_eq!(model.provider_id, "p1");
    assert_eq!(model.upstream_name, "upstream-v2");
    assert_eq!(model.context_window, Some(65536));
    assert_eq!(model.max_output_tokens, Some(4096));
    assert_eq!(model.input_modalities, Some(serde_json::json!(["text"])));
    assert_eq!(model.capabilities, Some(serde_json::json!({"tools": true})));
    let backfilled = store
        .get_model("m2")
        .await
        .expect("get backfilled model")
        .expect("m2 preserved");
    assert_eq!(
        backfilled.input_modalities,
        Some(serde_json::json!(["text", "image"]))
    );
    assert_eq!(
        backfilled.output_modalities,
        Some(serde_json::json!(["text"]))
    );
    assert_eq!(model.pricing, Some(serde_json::json!({"currency": "USD"})));
    assert_eq!(
        model.discovered_meta,
        Some(serde_json::json!({"origin": "v2"}))
    );
    assert_eq!(model.created_at, 1_700_000_000_000);
    assert_eq!(
        store
            .list_models(Default::default())
            .await
            .expect("models")
            .len(),
        2
    );

    let vk = store
        .get_virtual_key("vk1")
        .await
        .expect("get vkey")
        .expect("vkey preserved");
    assert_eq!(vk.allowed_model_ids, vec!["m1".to_string()]);
    assert_eq!(vk.allowed_models, vec!["shared-v2".to_string()]);
    assert_eq!(vk.group_id, Some(1));
    assert!(!vk.has_plaintext);
    assert_eq!(
        store
            .get_virtual_key_plaintext("vk1")
            .await
            .expect("legacy plaintext lookup"),
        Some(None)
    );

    let group = store
        .get_group(1)
        .await
        .expect("get group")
        .expect("group preserved");
    assert_eq!(group.name, "group-v2");
    assert_eq!(group.model_ids, vec!["m1".to_string()]);

    // Duplicate public_name is now allowed across providers, but still blocked within one provider.
    let same_name_other_provider = store
        .create_model(NewModel {
            public_name: "shared-v2".to_string(),
            provider_id: "p2".to_string(),
            upstream_name: "upstream-v2-other".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect("same public name on another provider");
    assert_eq!(same_name_other_provider.provider_id, "p2");

    let duplicate_public = store
        .create_model(NewModel {
            public_name: "shared-v2".to_string(),
            provider_id: "p1".to_string(),
            upstream_name: "another-upstream".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect_err("duplicate public name within provider must conflict");
    assert!(matches!(duplicate_public, StoreError::Conflict(_)));

    let duplicate_upstream = store
        .create_model(NewModel {
            public_name: "another-public".to_string(),
            provider_id: "p1".to_string(),
            upstream_name: "upstream-v2".to_string(),
            enabled: true,
            context_window: None,
            max_output_tokens: None,
            input_modalities: None,
            output_modalities: None,
            capabilities: None,
            pricing: None,
            source: Default::default(),
            discovered_meta: None,
        })
        .await
        .expect_err("duplicate upstream name within provider must conflict");
    assert!(matches!(duplicate_upstream, StoreError::Conflict(_)));
}

#[tokio::test]
async fn snapshot_builds_public_qualified_and_id_maps() {
    let (_dir, core, admin) = setup().await;
    let prov_a = admin
        .create_provider(provider_input("provA", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provA")
        .provider
        .id;
    let prov_b = admin
        .create_provider(provider_input("provB", "http://127.0.0.1:10/v1"))
        .await
        .expect("create provB")
        .provider
        .id;

    let model_a = admin
        .create_model(model_input(&prov_a, "foo", "up-a"))
        .await
        .expect("create foo on provA");
    let model_b = admin
        .create_model(model_input(&prov_b, "foo", "up-b"))
        .await
        .expect("create foo on provB");
    let unique = admin
        .create_model(model_input(&prov_a, "unique", "up-unique"))
        .await
        .expect("create unique on provA");

    let cfg = core.config();
    let public_routes = cfg
        .models_by_public
        .get("foo")
        .expect("public map holds duplicates");
    assert_eq!(public_routes.len(), 2);
    let ids: HashSet<&str> = public_routes.iter().map(|r| r.model_id.as_str()).collect();
    assert_eq!(
        ids,
        HashSet::from([model_a.id.as_str(), model_b.id.as_str()])
    );

    let qual_a = cfg
        .models_by_qualified
        .get("provA/foo")
        .expect("provA/foo in qualified map");
    assert_eq!(qual_a.model_id, model_a.id);
    assert_eq!(qual_a.provider_id, prov_a);
    assert_eq!(qual_a.provider_name, "provA");
    assert_eq!(qual_a.public_name, "foo");
    assert_eq!(qual_a.upstream_name, "up-a");

    let qual_b = cfg
        .models_by_qualified
        .get("provB/foo")
        .expect("provB/foo in qualified map");
    assert_eq!(qual_b.model_id, model_b.id);
    assert_eq!(qual_b.provider_id, prov_b);
    assert_eq!(qual_b.upstream_name, "up-b");

    let qual_unique = cfg
        .models_by_qualified
        .get("provA/unique")
        .expect("unique model also qualified");
    assert_eq!(qual_unique.model_id, unique.id);
    assert_eq!(
        cfg.models_by_id.get(&unique.id).expect("by id").public_name,
        "unique"
    );

    // Duplicate public_name on the same provider conflicts, including upstream clashes.
    let same_provider_public = admin
        .create_model(model_input(&prov_a, "foo", "up-other"))
        .await
        .expect_err("same provider same public_name conflicts");
    assert!(matches!(same_provider_public, AdminError::Conflict(_)));
    let same_provider_upstream = admin
        .create_model(model_input(&prov_a, "other", "up-a"))
        .await
        .expect_err("same provider same upstream_name conflicts");
    assert!(matches!(same_provider_upstream, AdminError::Conflict(_)));
}

#[tokio::test]
async fn qualified_and_bare_resolution_rules() {
    let (_dir, core, admin) = setup().await;
    let prov_a = admin
        .create_provider(provider_input("provA", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provA")
        .provider
        .id;
    let prov_b = admin
        .create_provider(provider_input("provB", "http://127.0.0.1:10/v1"))
        .await
        .expect("create provB")
        .provider
        .id;
    let model_a = admin
        .create_model(model_input(&prov_a, "deepseek-chat", "up-a"))
        .await
        .expect("model A");
    let model_b = admin
        .create_model(model_input(&prov_b, "deepseek-chat", "up-b"))
        .await
        .expect("model B");
    let unique = admin
        .create_model(model_input(&prov_a, "solo", "up-solo"))
        .await
        .expect("unique model");

    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "client".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model_a.id.clone(), model_b.id.clone(), unique.id.clone()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &created.key, 1_000).expect("auth vkey");

    let route_a = resolve_model(&cfg, &vkey, "provA/deepseek-chat").expect("qualified provA");
    assert_eq!(route_a.model_id, model_a.id);
    assert_eq!(route_a.provider_id, prov_a);
    assert_eq!(route_a.upstream_name, "up-a");

    let route_b = resolve_model(&cfg, &vkey, "provB/deepseek-chat").expect("qualified provB");
    assert_eq!(route_b.model_id, model_b.id);
    assert_eq!(route_b.provider_id, prov_b);
    assert_eq!(route_b.upstream_name, "up-b");

    let bare = resolve_model(&cfg, &vkey, "deepseek-chat").expect_err("bare name ambiguous");
    assert_eq!(
        bare,
        RouteError::AmbiguousModel {
            requested: "deepseek-chat".to_string(),
            candidates: vec![
                "provA/deepseek-chat".to_string(),
                "provB/deepseek-chat".to_string(),
            ],
        }
    );
    assert_eq!(bare.status(), 400);
    assert_eq!(bare.code(), "ambiguous_model");
    assert_eq!(
        bare.message(),
        "model 'deepseek-chat' is provided by multiple providers; use one of: provA/deepseek-chat, provB/deepseek-chat"
    );

    // Qualified id works even when the public_name is globally unique.
    let unique_bare = resolve_model(&cfg, &vkey, "solo").expect("bare unique");
    assert_eq!(unique_bare.model_id, unique.id);
    let unique_qualified = resolve_model(&cfg, &vkey, "provA/solo").expect("qualified unique");
    assert_eq!(unique_qualified.model_id, unique.id);

    assert_eq!(
        resolve_model(&cfg, &vkey, "provA/missing"),
        Err(RouteError::ModelNotFound)
    );
    assert_eq!(
        resolve_model(&cfg, &vkey, "provC/solo"),
        Err(RouteError::ModelNotFound)
    );

    // Disabling one provider leaves the remaining route unambiguous for bare calls
    // and makes the disabled qualified id unavailable.
    admin
        .update_provider(
            &prov_b,
            relay_core::admin::providers::UpdateProviderInput {
                enabled: Some(false),
                ..Default::default()
            },
        )
        .await
        .expect("disable provB");
    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &created.key, 1_000).expect("auth vkey");
    assert_eq!(
        resolve_model(&cfg, &vkey, "provB/deepseek-chat"),
        Err(RouteError::ModelNotFound)
    );
    let bare_after = resolve_model(&cfg, &vkey, "deepseek-chat").expect("only provA active");
    assert_eq!(bare_after.provider_id, prov_a);
    assert_eq!(bare_after.model_id, model_a.id);
    assert_eq!(bare_after.model_id, route_a.model_id);
    assert_ne!(bare_after.model_id, model_b.id);
}

#[tokio::test]
async fn whitelist_is_checked_by_catalog_model_id() {
    let (_dir, core, admin) = setup().await;
    let prov_a = admin
        .create_provider(provider_input("provA", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provA")
        .provider
        .id;
    let prov_b = admin
        .create_provider(provider_input("provB", "http://127.0.0.1:10/v1"))
        .await
        .expect("create provB")
        .provider
        .id;
    let model_a = admin
        .create_model(model_input(&prov_a, "foo", "up-a"))
        .await
        .expect("model A");
    let model_b = admin
        .create_model(model_input(&prov_b, "foo", "up-b"))
        .await
        .expect("model B");
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "only-a".to_string(),
            expires_at: None,
            allowed_model_ids: vec![model_a.id.clone()],
            enabled: None,
            group_id: None,
        })
        .await
        .expect("create vkey");
    let hash = sha256_hex(&created.key);
    let cfg = core.config();
    let vkey_cfg = cfg.virtual_keys.get(&hash).expect("vkey cfg");
    assert!(vkey_cfg.allowed_models.contains(&model_a.id));
    assert!(!vkey_cfg.allowed_models.contains(&model_b.id));
    let vkey = authenticate_vkey(&cfg, &created.key, 1_000).expect("auth vkey");

    let allowed = resolve_model(&cfg, &vkey, "provA/foo").expect("provider A allowed");
    assert_eq!(allowed.model_id, model_a.id);
    assert_eq!(
        resolve_model(&cfg, &vkey, "provB/foo"),
        Err(RouteError::ModelNotAllowed)
    );
    // Bare ambiguous resolution fails before the whitelist check.
    let bare = resolve_model(&cfg, &vkey, "foo").expect_err("bare ambiguous");
    assert_eq!(bare.code(), "ambiguous_model");
    assert_eq!(bare.status(), 400);
}

#[tokio::test]
async fn groups_use_catalog_model_ids_with_qualified_routing() {
    let (_dir, core, admin) = setup().await;
    let prov_a = admin
        .create_provider(provider_input("provA", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provA")
        .provider
        .id;
    let prov_b = admin
        .create_provider(provider_input("provB", "http://127.0.0.1:10/v1"))
        .await
        .expect("create provB")
        .provider
        .id;
    let model_a = admin
        .create_model(model_input(&prov_a, "foo", "up-a"))
        .await
        .expect("model A");
    let model_b = admin
        .create_model(model_input(&prov_b, "foo", "up-b"))
        .await
        .expect("model B");
    let group = admin
        .create_model_group(CreateGroupInput {
            name: "providers-group".to_string(),
            description: "catalog ids".to_string(),
            model_ids: vec![model_a.id.clone()],
        })
        .await
        .expect("create group");
    let created = admin
        .create_virtual_key(CreateVirtualKeyInput {
            name: "group-client".to_string(),
            expires_at: None,
            allowed_model_ids: Vec::new(),
            enabled: None,
            group_id: Some(group.id),
        })
        .await
        .expect("create vkey");
    let hash = sha256_hex(&created.key);
    let cfg = core.config();
    assert_eq!(
        cfg.groups.get(&group.id).expect("group cfg").model_ids,
        HashSet::from([model_a.id.clone()])
    );
    assert_eq!(
        cfg.virtual_keys
            .get(&hash)
            .expect("vkey cfg")
            .allowed_models,
        HashSet::from([model_a.id.clone()])
    );
    let vkey = authenticate_vkey(&cfg, &created.key, 1_000).expect("auth vkey");
    let route = resolve_model(&cfg, &vkey, "provA/foo").expect("group allows provA route");
    assert_eq!(route.model_id, model_a.id);
    assert_eq!(
        resolve_model(&cfg, &vkey, "provB/foo"),
        Err(RouteError::ModelNotAllowed)
    );
    let bare_err = resolve_model(&cfg, &vkey, "foo").expect_err("bare");
    assert_eq!(bare_err.code(), "ambiguous_model");

    // Adding the other provider's catalog id to the group allows its qualified route.
    let updated = admin
        .update_model_group(
            group.id,
            relay_core::admin::groups::UpdateGroupInput {
                model_ids: Some(vec![model_a.id.clone(), model_b.id.clone()]),
                ..Default::default()
            },
        )
        .await
        .expect("update group");
    assert_eq!(updated.model_ids.len(), 2);
    let cfg = core.config();
    let vkey = authenticate_vkey(&cfg, &created.key, 1_000).expect("auth vkey");
    let route_b = resolve_model(&cfg, &vkey, "provB/foo").expect("group now allows provB");
    assert_eq!(route_b.model_id, model_b.id);
    assert_eq!(route_b.provider_id, prov_b);
}

#[tokio::test]
async fn model_discovery_imports_duplicate_public_names_across_providers() {
    let mock = MockServer::start(Script::new(vec![
        Action::Models {
            status: 200,
            ids: vec!["foo".to_string(), "bar".to_string(), "baz".to_string()],
            items: Vec::new(),
        },
        Action::Models {
            status: 200,
            ids: vec!["foo".to_string(), "bar".to_string(), "baz".to_string()],
            items: Vec::new(),
        },
    ]));
    let (_dir, core, admin) = setup().await;
    let prov_a = admin
        .create_provider(provider_input("provA", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provA")
        .provider
        .id;
    let prov_b = admin
        .create_provider(provider_input("provB", &format!("{}/v1", mock.base_url)))
        .await
        .expect("create provB")
        .provider
        .id;
    admin
        .create_model(model_input(&prov_a, "foo", "up-foo"))
        .await
        .expect("existing foo on provA");

    let first = admin
        .discover_models(
            &prov_b,
            DiscoverInput {
                import: true,
                default_enabled: true,
            },
        )
        .await
        .expect("discover import");
    assert_eq!(first.upstream_models, vec!["foo", "bar", "baz"]);
    let imported_names: HashSet<&str> = first
        .imported
        .iter()
        .map(|entry| entry.public_name.as_str())
        .collect();
    assert_eq!(imported_names, HashSet::from(["foo", "bar", "baz"]));
    assert!(first
        .imported
        .iter()
        .all(|entry| entry.provider_id == prov_b));

    let cfg = core.config();
    let foo_routes = cfg.models_by_public.get("foo").expect("foo routes");
    assert_eq!(foo_routes.len(), 2);
    assert!(foo_routes.iter().any(|route| route.provider_id == prov_b));
    assert!(cfg.models_by_qualified.contains_key("provA/foo"));
    assert!(cfg.models_by_qualified.contains_key("provB/foo"));

    let second = admin
        .discover_models(
            &prov_b,
            DiscoverInput {
                import: true,
                default_enabled: true,
            },
        )
        .await
        .expect("second discover import");
    assert!(
        second.imported.is_empty(),
        "same-provider duplicates are ignored"
    );
    assert_eq!(
        core.store()
            .list_models(relay_core::store::providers::ModelFilter {
                provider_id: Some(prov_b),
                enabled: None,
            })
            .await
            .expect("models for provB")
            .len(),
        3
    );
}

#[tokio::test]
async fn provider_name_with_slash_is_rejected() {
    let (_dir, core, admin) = setup().await;
    let err = admin
        .create_provider(provider_input("bad/name", "http://127.0.0.1:9/v1"))
        .await
        .expect_err("slash in provider name rejected");
    assert!(matches!(err, AdminError::Unprocessable(_)));
    assert!(err.to_string().contains('/'));
    assert!(core
        .store()
        .list_providers()
        .await
        .expect("providers")
        .is_empty());

    let provider = admin
        .create_provider(provider_input("good-name", "http://127.0.0.1:9/v1"))
        .await
        .expect("create provider")
        .provider;
    let update_err = admin
        .update_provider(
            &provider.id,
            relay_core::admin::providers::UpdateProviderInput {
                name: Some("bad/name".to_string()),
                ..Default::default()
            },
        )
        .await
        .expect_err("slash rejected on update");
    assert!(matches!(update_err, AdminError::Unprocessable(_)));
    let unchanged = core
        .store()
        .get_provider(&provider.id)
        .await
        .expect("get provider")
        .expect("provider exists");
    assert_eq!(unchanged.name, "good-name");
}
