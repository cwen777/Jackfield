use rusqlite::Connection;

use super::{Result, StoreError};

pub const SCHEMA_VERSION: i64 = 6;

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
CREATE INDEX idx_requests_seq ON requests(seq DESC);
CREATE INDEX idx_requests_started ON requests(started_at DESC);
CREATE INDEX idx_requests_outcome ON requests(outcome, started_at DESC);
CREATE INDEX idx_requests_vkey ON requests(virtual_key_id, seq DESC);
CREATE INDEX idx_requests_provider ON requests(provider_id, seq DESC);
CREATE INDEX idx_requests_model ON requests(public_model, seq DESC);
CREATE INDEX idx_requests_errors ON requests(outcome, seq DESC) WHERE outcome NOT IN ('success');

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

/// Rebuild the models table with provider-scoped uniqueness instead of a
/// global UNIQUE(public_name). Foreign keys must be disabled before the
/// transaction so dropping the old table neither cascades nor rejects child rows.
const V3_SQL: &str = r#"
CREATE TABLE models_new (
  id                    TEXT PRIMARY KEY,
  public_name           TEXT NOT NULL,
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
  UNIQUE(provider_id, public_name),
  UNIQUE(provider_id, upstream_name)
);

INSERT INTO models_new (
  id, public_name, provider_id, upstream_name, enabled, context_window,
  max_output_tokens, input_modalities, output_modalities, capabilities,
  pricing, source, discovered_meta, created_at, updated_at
)
SELECT
  id, public_name, provider_id, upstream_name, enabled, context_window,
  max_output_tokens, input_modalities, output_modalities, capabilities,
  pricing, source, discovered_meta, created_at, updated_at
FROM models;

DROP TABLE models;
ALTER TABLE models_new RENAME TO models;
CREATE INDEX idx_models_provider ON models(provider_id);
"#;

/// Additive v4: per-provider outbound proxy configuration.
const V4_SQL: &str = r#"
ALTER TABLE providers ADD COLUMN proxy_mode TEXT NOT NULL DEFAULT 'direct';
ALTER TABLE providers ADD COLUMN proxy_url TEXT;
ALTER TABLE providers ADD COLUMN proxy_username TEXT;
ALTER TABLE providers ADD COLUMN proxy_password_sealed BLOB;
"#;

/// Additive v5: store the virtual key plaintext for later reveal.
const V5_SQL: &str = r#"
ALTER TABLE virtual_keys ADD COLUMN key_plaintext TEXT;
"#;

/// Additive v6: backfill missing/empty model modalities with defaults.
const V6_SQL: &str = r#"
UPDATE models
SET input_modalities = '["text","image"]'
WHERE input_modalities IS NULL OR TRIM(input_modalities) IN ('', '[]');

UPDATE models
SET output_modalities = '["text"]'
WHERE output_modalities IS NULL OR TRIM(output_modalities) IN ('', '[]');
"#;

pub fn migrate(conn: &mut Connection) -> Result<()> {
    let version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version > SCHEMA_VERSION {
        return Err(StoreError::Schema(format!(
            "database schema version {version} is newer than supported version {SCHEMA_VERSION}"
        )));
    }
    if version == SCHEMA_VERSION {
        return Ok(());
    }
    if version < 3 {
        conn.execute_batch("PRAGMA foreign_keys = OFF;")?;
    }
    let result = migrate_in_transaction(conn, version);
    if version < 3 {
        conn.execute_batch("PRAGMA foreign_keys = ON;")?;
    }
    result
}

fn migrate_in_transaction(conn: &mut Connection, version: i64) -> Result<()> {
    let tx = conn.transaction()?;
    if version < 1 {
        tx.execute_batch(V1_SQL)?;
    }
    if version < 2 {
        tx.execute_batch(V2_SQL)?;
    }
    if version < 3 {
        tx.execute_batch(V3_SQL)?;
    }
    if version < 4 {
        tx.execute_batch(V4_SQL)?;
    }
    if version < 5 {
        tx.execute_batch(V5_SQL)?;
    }
    if version < 6 {
        tx.execute_batch(V6_SQL)?;
    }
    let has_violation = {
        let mut stmt = tx.prepare("PRAGMA foreign_key_check")?;
        let mut rows = stmt.query([])?;
        rows.next()?.is_some()
    };
    if has_violation {
        return Err(StoreError::Schema(
            "foreign key check failed during schema migration".to_string(),
        ));
    }
    tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
    tx.commit()?;
    Ok(())
}
