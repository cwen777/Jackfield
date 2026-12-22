use rusqlite::{params, Connection, OptionalExtension, Row};
use serde_json::Value;
use uuid::Uuid;

use super::{map_unique, now_ms, Result, Store, StoreError};
use crate::domain::{
    KeyStrategy, ModelCatalogEntry, ModelSource, Provider, ProviderKey, ProxyMode,
};

const PROVIDER_COLS: &str = "id, name, base_url, enabled, key_strategy, timeout_ms, max_retries, max_concurrency, created_at, updated_at, proxy_mode, proxy_url, proxy_username, proxy_password_sealed";
const KEY_COLS: &str = "id, provider_id, label, key_hint, weight, enabled, cooldown_until, last_error_code, created_at, updated_at";
const MODEL_COLS: &str = "id, public_name, provider_id, upstream_name, enabled, context_window, max_output_tokens, input_modalities, output_modalities, capabilities, pricing, source, discovered_meta, created_at, updated_at";

#[derive(Debug, Clone)]
pub struct NewProvider {
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub key_strategy: KeyStrategy,
    pub timeout_ms: i64,
    pub max_retries: i64,
    pub max_concurrency: Option<i64>,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password_sealed: Option<Vec<u8>>,
}

#[derive(Debug, Clone)]
pub struct NewProviderKey {
    pub label: String,
    pub sealed_key: Vec<u8>,
    pub key_hint: String,
    pub weight: i64,
    pub enabled: bool,
}

#[derive(Debug, Clone, Default)]
pub struct ProviderPatch {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub enabled: Option<bool>,
    pub key_strategy: Option<KeyStrategy>,
    pub timeout_ms: Option<i64>,
    pub max_retries: Option<i64>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub max_concurrency: Option<Option<i64>>,
    pub proxy_mode: Option<ProxyMode>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub proxy_url: Option<Option<String>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub proxy_username: Option<Option<String>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub proxy_password_sealed: Option<Option<Vec<u8>>>,
}

#[derive(Debug, Clone, Default)]
pub struct ProviderKeyPatch {
    pub label: Option<String>,
    pub weight: Option<i64>,
    pub enabled: Option<bool>,
    pub sealed_key: Option<Vec<u8>>,
    pub key_hint: Option<String>,
}

#[derive(Debug, Clone)]
pub struct NewModel {
    pub public_name: String,
    pub provider_id: String,
    pub upstream_name: String,
    pub enabled: bool,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Value>,
    pub output_modalities: Option<Value>,
    pub capabilities: Option<Value>,
    pub pricing: Option<Value>,
    pub source: ModelSource,
    pub discovered_meta: Option<Value>,
}

#[derive(Debug, Clone, Default)]
pub struct ModelPatch {
    pub public_name: Option<String>,
    pub provider_id: Option<String>,
    pub upstream_name: Option<String>,
    pub enabled: Option<bool>,
    pub context_window: Option<Option<i64>>,
    pub max_output_tokens: Option<Option<i64>>,
    pub input_modalities: Option<Option<Value>>,
    pub output_modalities: Option<Option<Value>>,
    pub capabilities: Option<Option<Value>>,
    pub pricing: Option<Option<Value>>,
    pub source: Option<ModelSource>,
    pub discovered_meta: Option<Option<Value>>,
}

/// Resolved upstream model metadata to persist during discovery import.
#[derive(Debug, Clone)]
pub struct NewDiscoveredModel {
    pub upstream_name: String,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Vec<String>>,
    pub output_modalities: Option<Vec<String>>,
    pub discovered_meta: Option<Value>,
}

/// Default input modalities when a model does not specify any.
pub fn default_input_modalities() -> Value {
    Value::Array(vec![
        Value::String("text".to_string()),
        Value::String("image".to_string()),
    ])
}

/// Default output modalities when a model does not specify any.
pub fn default_output_modalities() -> Value {
    Value::Array(vec![Value::String("text".to_string())])
}

/// Convert an optional modality JSON value to the stored value: None/null uses the
/// default, explicit values (including an explicit empty array) are preserved.
pub fn modality_or_default(value: Option<Value>, default: fn() -> Value) -> Value {
    match value {
        None | Some(Value::Null) => default(),
        Some(value) => value,
    }
}

/// Convert a normalized modality string list into its JSON array value.
pub fn modality_list_to_value(values: &[String]) -> Value {
    Value::Array(
        values
            .iter()
            .cloned()
            .map(Value::String)
            .collect::<Vec<Value>>(),
    )
}

#[derive(Debug, Clone, Default)]
pub struct ModelFilter {
    pub provider_id: Option<String>,
    pub enabled: Option<bool>,
}

fn bool_as_i64(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

fn parse_json_col(raw: Option<String>) -> Option<Value> {
    raw.and_then(|text| serde_json::from_str(&text).ok())
}

fn json_to_db(value: Option<&Value>) -> Option<String> {
    value.map(Value::to_string)
}

fn row_to_provider(row: &Row<'_>) -> rusqlite::Result<Provider> {
    let strategy_raw: String = row.get(4)?;
    let proxy_mode_raw: String = row.get(10)?;
    let proxy_password_sealed: Option<Vec<u8>> = row.get(13)?;
    Ok(Provider {
        id: row.get(0)?,
        name: row.get(1)?,
        base_url: row.get(2)?,
        enabled: row.get::<_, i64>(3)? != 0,
        key_strategy: KeyStrategy::parse(&strategy_raw).unwrap_or_default(),
        timeout_ms: row.get(5)?,
        max_retries: row.get(6)?,
        max_concurrency: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
        proxy_mode: ProxyMode::parse(&proxy_mode_raw).unwrap_or_default(),
        proxy_url: row.get(11)?,
        proxy_username: row.get(12)?,
        has_proxy_password: proxy_password_sealed.is_some(),
    })
}

fn key_from_columns(row: &Row<'_>, offset: usize) -> rusqlite::Result<ProviderKey> {
    Ok(ProviderKey {
        id: row.get(offset)?,
        provider_id: row.get(offset + 1)?,
        label: row.get(offset + 2)?,
        key_hint: row.get(offset + 3)?,
        weight: row.get(offset + 4)?,
        enabled: row.get::<_, i64>(offset + 5)? != 0,
        cooldown_until: row.get(offset + 6)?,
        last_error_code: row
            .get::<_, Option<i64>>(offset + 7)?
            .map(|code| code as u16),
        created_at: row.get(offset + 8)?,
        updated_at: row.get(offset + 9)?,
    })
}

fn row_to_provider_key(row: &Row<'_>) -> rusqlite::Result<ProviderKey> {
    key_from_columns(row, 0)
}

fn row_to_model(row: &Row<'_>) -> rusqlite::Result<ModelCatalogEntry> {
    let source_raw: String = row.get(11)?;
    Ok(ModelCatalogEntry {
        id: row.get(0)?,
        public_name: row.get(1)?,
        provider_id: row.get(2)?,
        upstream_name: row.get(3)?,
        enabled: row.get::<_, i64>(4)? != 0,
        context_window: row.get(5)?,
        max_output_tokens: row.get(6)?,
        input_modalities: parse_json_col(row.get(7)?),
        output_modalities: parse_json_col(row.get(8)?),
        capabilities: parse_json_col(row.get(9)?),
        pricing: parse_json_col(row.get(10)?),
        source: ModelSource::parse(&source_raw).unwrap_or_default(),
        discovered_meta: parse_json_col(row.get(12)?),
        created_at: row.get(13)?,
        updated_at: row.get(14)?,
    })
}

fn ensure_provider_exists(conn: &Connection, provider_id: &str) -> Result<()> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM providers WHERE id = ?1",
            params![provider_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound(format!(
            "provider {provider_id} not found"
        )));
    }
    Ok(())
}

fn insert_key(
    conn: &Connection,
    provider_id: &str,
    key: NewProviderKey,
    now: i64,
) -> Result<ProviderKey> {
    let id = Uuid::new_v4().to_string();
    conn.execute(
        "INSERT INTO provider_keys (id, provider_id, label, sealed_key, key_hint, weight, enabled, cooldown_until, last_error_code, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, NULL, ?8, ?8)",
        params![
            id,
            provider_id,
            key.label,
            key.sealed_key,
            key.key_hint,
            key.weight,
            bool_as_i64(key.enabled),
            now
        ],
    )
    .map_err(|err| map_unique(err, "duplicate api key for provider"))?;
    Ok(ProviderKey {
        id,
        provider_id: provider_id.to_string(),
        label: key.label,
        key_hint: key.key_hint,
        weight: key.weight,
        enabled: key.enabled,
        cooldown_until: 0,
        last_error_code: None,
        created_at: now,
        updated_at: now,
    })
}

impl Store {
    pub async fn create_provider_with_keys(
        &self,
        new: NewProvider,
        keys: Vec<NewProviderKey>,
    ) -> Result<(Provider, Vec<ProviderKey>)> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let now = now_ms();
            let id = Uuid::new_v4().to_string();
            let NewProvider {
                name,
                base_url,
                enabled,
                key_strategy,
                timeout_ms,
                max_retries,
                max_concurrency,
                proxy_mode,
                proxy_url,
                proxy_username,
                proxy_password_sealed,
            } = new;
            let has_proxy_password = proxy_password_sealed.is_some();
            tx.execute(
                "INSERT INTO providers (id, name, base_url, enabled, key_strategy, timeout_ms, max_retries, max_concurrency, created_at, updated_at, proxy_mode, proxy_url, proxy_username, proxy_password_sealed) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?9, ?10, ?11, ?12, ?13)",
                params![
                    id,
                    name,
                    base_url,
                    bool_as_i64(enabled),
                    key_strategy.as_str(),
                    timeout_ms,
                    max_retries,
                    max_concurrency,
                    now,
                    proxy_mode.as_str(),
                    proxy_url,
                    proxy_username,
                    proxy_password_sealed
                ],
            )
            .map_err(|err| map_unique(err, "provider name already exists"))?;
            let provider = Provider {
                id: id.clone(),
                name,
                base_url,
                enabled,
                key_strategy,
                timeout_ms,
                max_retries,
                max_concurrency,
                created_at: now,
                updated_at: now,
                proxy_mode,
                proxy_url,
                proxy_username,
                has_proxy_password,
            };
            let mut inserted = Vec::with_capacity(keys.len());
            for key in keys {
                inserted.push(insert_key(&tx, &id, key, now)?);
            }
            tx.commit()?;
            Ok((provider, inserted))
        })
        .await
    }

    pub async fn create_provider(&self, new: NewProvider) -> Result<Provider> {
        let (provider, _) = self.create_provider_with_keys(new, Vec::new()).await?;
        Ok(provider)
    }

    pub async fn get_provider(&self, id: &str) -> Result<Option<Provider>> {
        let id = id.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {PROVIDER_COLS} FROM providers WHERE id = ?1");
            Ok(conn
                .query_row(&sql, params![id], row_to_provider)
                .optional()?)
        })
        .await
    }

    pub async fn get_provider_by_name(&self, name: &str) -> Result<Option<Provider>> {
        let name = name.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {PROVIDER_COLS} FROM providers WHERE name = ?1");
            Ok(conn
                .query_row(&sql, params![name], row_to_provider)
                .optional()?)
        })
        .await
    }

    pub async fn list_providers(&self) -> Result<Vec<Provider>> {
        self.read(move |conn| {
            let sql =
                format!("SELECT {PROVIDER_COLS} FROM providers ORDER BY created_at ASC, name ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_provider)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn update_provider(&self, id: &str, patch: ProviderPatch) -> Result<Provider> {
        let id = id.to_string();
        self.write(move |conn| {
            let sql = format!("SELECT {PROVIDER_COLS} FROM providers WHERE id = ?1");
            let (mut provider, mut proxy_password_sealed) = conn
                .query_row(&sql, params![id], |row| {
                    let provider = row_to_provider(row)?;
                    let sealed: Option<Vec<u8>> = row.get(13)?;
                    Ok((provider, sealed))
                })
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("provider {id} not found")))?;
            if let Some(name) = patch.name {
                provider.name = name;
            }
            if let Some(base_url) = patch.base_url {
                provider.base_url = base_url;
            }
            if let Some(enabled) = patch.enabled {
                provider.enabled = enabled;
            }
            if let Some(strategy) = patch.key_strategy {
                provider.key_strategy = strategy;
            }
            if let Some(timeout_ms) = patch.timeout_ms {
                provider.timeout_ms = timeout_ms;
            }
            if let Some(max_retries) = patch.max_retries {
                provider.max_retries = max_retries;
            }
            if let Some(max_concurrency) = patch.max_concurrency {
                provider.max_concurrency = max_concurrency;
            }
            if let Some(proxy_mode) = patch.proxy_mode {
                provider.proxy_mode = proxy_mode;
            }
            if let Some(proxy_url) = patch.proxy_url {
                provider.proxy_url = proxy_url;
            }
            if let Some(proxy_username) = patch.proxy_username {
                provider.proxy_username = proxy_username;
            }
            if let Some(proxy_password_sealed_patch) = patch.proxy_password_sealed {
                proxy_password_sealed = proxy_password_sealed_patch;
            }
            provider.has_proxy_password = proxy_password_sealed.is_some();
            provider.updated_at = now_ms();
            conn.execute(
                "UPDATE providers SET name = ?2, base_url = ?3, enabled = ?4, key_strategy = ?5, timeout_ms = ?6, max_retries = ?7, max_concurrency = ?8, updated_at = ?9, proxy_mode = ?10, proxy_url = ?11, proxy_username = ?12, proxy_password_sealed = ?13 WHERE id = ?1",
                params![
                    provider.id,
                    provider.name,
                    provider.base_url,
                    bool_as_i64(provider.enabled),
                    provider.key_strategy.as_str(),
                    provider.timeout_ms,
                    provider.max_retries,
                    provider.max_concurrency,
                    provider.updated_at,
                    provider.proxy_mode.as_str(),
                    provider.proxy_url,
                    provider.proxy_username,
                    proxy_password_sealed
                ],
            )
            .map_err(|err| map_unique(err, "provider name already exists"))?;
            Ok(provider)
        })
        .await
    }

    /// Sealed proxy passwords keyed by provider id. Never exposes plaintext.
    pub async fn list_provider_proxy_secrets(&self) -> Result<Vec<(String, Vec<u8>)>> {
        self.read(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, proxy_password_sealed FROM providers WHERE proxy_password_sealed IS NOT NULL",
            )?;
            let rows = stmt.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn delete_provider(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.write(move |conn| {
            let changed = conn.execute("DELETE FROM providers WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("provider {id} not found")));
            }
            Ok(())
        })
        .await
    }

    pub async fn add_provider_key(
        &self,
        provider_id: &str,
        key: NewProviderKey,
    ) -> Result<ProviderKey> {
        let provider_id = provider_id.to_string();
        self.write(move |conn| {
            ensure_provider_exists(conn, &provider_id)?;
            insert_key(conn, &provider_id, key, now_ms())
        })
        .await
    }

    pub async fn list_provider_keys(&self, provider_id: &str) -> Result<Vec<ProviderKey>> {
        let provider_id = provider_id.to_string();
        self.read(move |conn| {
            let sql = format!(
                "SELECT {KEY_COLS} FROM provider_keys WHERE provider_id = ?1 ORDER BY created_at ASC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![provider_id], row_to_provider_key)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_provider_key(&self, key_id: &str) -> Result<Option<ProviderKey>> {
        let key_id = key_id.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {KEY_COLS} FROM provider_keys WHERE id = ?1");
            Ok(conn
                .query_row(&sql, params![key_id], row_to_provider_key)
                .optional()?)
        })
        .await
    }

    pub async fn get_provider_key_with_sealed(
        &self,
        key_id: &str,
    ) -> Result<Option<(ProviderKey, Vec<u8>)>> {
        let key_id = key_id.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {KEY_COLS}, sealed_key FROM provider_keys WHERE id = ?1");
            Ok(conn
                .query_row(&sql, params![key_id], |row| {
                    let key = row_to_provider_key(row)?;
                    let sealed: Vec<u8> = row.get(10)?;
                    Ok((key, sealed))
                })
                .optional()?)
        })
        .await
    }

    pub async fn list_all_provider_keys_with_sealed(&self) -> Result<Vec<(ProviderKey, Vec<u8>)>> {
        self.read(move |conn| {
            let sql = format!(
                "SELECT {KEY_COLS}, sealed_key FROM provider_keys ORDER BY provider_id ASC, created_at ASC, id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], |row| {
                let key = row_to_provider_key(row)?;
                let sealed: Vec<u8> = row.get(10)?;
                Ok((key, sealed))
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn update_provider_key(
        &self,
        key_id: &str,
        patch: ProviderKeyPatch,
    ) -> Result<ProviderKey> {
        let key_id = key_id.to_string();
        self.write(move |conn| {
            let sql = format!("SELECT {KEY_COLS} FROM provider_keys WHERE id = ?1");
            let mut key = conn
                .query_row(&sql, params![key_id], row_to_provider_key)
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("provider key {key_id} not found")))?;
            if let Some(label) = patch.label {
                key.label = label;
            }
            if let Some(weight) = patch.weight {
                key.weight = weight;
            }
            if let Some(enabled) = patch.enabled {
                key.enabled = enabled;
            }
            if let Some(key_hint) = patch.key_hint {
                key.key_hint = key_hint;
            }
            key.updated_at = now_ms();
            if let Some(sealed) = patch.sealed_key {
                conn.execute(
                    "UPDATE provider_keys SET label = ?2, weight = ?3, enabled = ?4, sealed_key = ?5, key_hint = ?6, updated_at = ?7 WHERE id = ?1",
                    params![
                        key.id,
                        key.label,
                        key.weight,
                        bool_as_i64(key.enabled),
                        sealed,
                        key.key_hint,
                        key.updated_at
                    ],
                )
                .map_err(|err| map_unique(err, "duplicate api key for provider"))?;
            } else {
                conn.execute(
                    "UPDATE provider_keys SET label = ?2, weight = ?3, enabled = ?4, key_hint = ?5, updated_at = ?6 WHERE id = ?1",
                    params![
                        key.id,
                        key.label,
                        key.weight,
                        bool_as_i64(key.enabled),
                        key.key_hint,
                        key.updated_at
                    ],
                )
                .map_err(|err| map_unique(err, "duplicate api key for provider"))?;
            }
            Ok(key)
        })
        .await
    }

    pub async fn delete_provider_key(&self, key_id: &str) -> Result<()> {
        let key_id = key_id.to_string();
        self.write(move |conn| {
            let changed =
                conn.execute("DELETE FROM provider_keys WHERE id = ?1", params![key_id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!(
                    "provider key {key_id} not found"
                )));
            }
            Ok(())
        })
        .await
    }

    pub async fn reset_key_cooldown(&self, key_id: &str) -> Result<ProviderKey> {
        let key_id = key_id.to_string();
        self.write(move |conn| {
            let sql = format!("SELECT {KEY_COLS} FROM provider_keys WHERE id = ?1");
            let mut key = conn
                .query_row(&sql, params![key_id], row_to_provider_key)
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("provider key {key_id} not found")))?;
            key.cooldown_until = 0;
            key.last_error_code = None;
            key.updated_at = now_ms();
            conn.execute(
                "UPDATE provider_keys SET cooldown_until = 0, last_error_code = NULL, updated_at = ?2 WHERE id = ?1",
                params![key.id, key.updated_at],
            )?;
            Ok(key)
        })
        .await
    }

    pub async fn create_model(&self, new: NewModel) -> Result<ModelCatalogEntry> {
        self.write(move |conn| {
            ensure_provider_exists(conn, &new.provider_id)?;
            let id = Uuid::new_v4().to_string();
            let now = now_ms();
            let public_name = new.public_name.clone();
            let input_modalities =
                modality_or_default(new.input_modalities, default_input_modalities);
            let output_modalities =
                modality_or_default(new.output_modalities, default_output_modalities);
            conn.execute(
                "INSERT INTO models (id, public_name, provider_id, upstream_name, enabled, context_window, max_output_tokens, input_modalities, output_modalities, capabilities, pricing, source, discovered_meta, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?14)",
                params![
                    id,
                    new.public_name,
                    new.provider_id,
                    new.upstream_name,
                    bool_as_i64(new.enabled),
                    new.context_window,
                    new.max_output_tokens,
                    input_modalities.to_string(),
                    output_modalities.to_string(),
                    json_to_db(new.capabilities.as_ref()),
                    json_to_db(new.pricing.as_ref()),
                    new.source.as_str(),
                    json_to_db(new.discovered_meta.as_ref()),
                    now
                ],
            )
            .map_err(|err| map_unique(err, &format!("model {public_name} already exists")))?;
            Ok(ModelCatalogEntry {
                id,
                public_name,
                provider_id: new.provider_id,
                upstream_name: new.upstream_name,
                enabled: new.enabled,
                context_window: new.context_window,
                max_output_tokens: new.max_output_tokens,
                input_modalities: Some(input_modalities),
                output_modalities: Some(output_modalities),
                capabilities: new.capabilities,
                pricing: new.pricing,
                source: new.source,
                discovered_meta: new.discovered_meta,
                created_at: now,
                updated_at: now,
            })
        })
        .await
    }

    pub async fn list_models(&self, filter: ModelFilter) -> Result<Vec<ModelCatalogEntry>> {
        self.read(move |conn| {
            let mut sql = format!("SELECT {MODEL_COLS} FROM models WHERE 1 = 1");
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(provider_id) = filter.provider_id {
                sql.push_str(" AND provider_id = ?");
                args.push(provider_id.into());
            }
            if let Some(enabled) = filter.enabled {
                sql.push_str(" AND enabled = ?");
                args.push(i64::from(enabled).into());
            }
            sql.push_str(" ORDER BY public_name ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), row_to_model)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_model(&self, id: &str) -> Result<Option<ModelCatalogEntry>> {
        let id = id.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {MODEL_COLS} FROM models WHERE id = ?1");
            Ok(conn.query_row(&sql, params![id], row_to_model).optional()?)
        })
        .await
    }

    pub async fn get_model_by_public_name(
        &self,
        public_name: &str,
    ) -> Result<Option<ModelCatalogEntry>> {
        let public_name = public_name.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {MODEL_COLS} FROM models WHERE public_name = ?1");
            Ok(conn
                .query_row(&sql, params![public_name], row_to_model)
                .optional()?)
        })
        .await
    }

    pub async fn update_model(&self, id: &str, patch: ModelPatch) -> Result<ModelCatalogEntry> {
        let id = id.to_string();
        self.write(move |conn| {
            let sql = format!("SELECT {MODEL_COLS} FROM models WHERE id = ?1");
            let mut model = conn
                .query_row(&sql, params![id], row_to_model)
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("model {id} not found")))?;
            if let Some(provider_id) = patch.provider_id {
                ensure_provider_exists(conn, &provider_id)?;
                model.provider_id = provider_id;
            }
            if let Some(public_name) = patch.public_name {
                model.public_name = public_name;
            }
            if let Some(upstream_name) = patch.upstream_name {
                model.upstream_name = upstream_name;
            }
            if let Some(enabled) = patch.enabled {
                model.enabled = enabled;
            }
            if let Some(context_window) = patch.context_window {
                model.context_window = context_window;
            }
            if let Some(max_output_tokens) = patch.max_output_tokens {
                model.max_output_tokens = max_output_tokens;
            }
            if let Some(input_modalities) = patch.input_modalities {
                model.input_modalities = input_modalities;
            }
            if let Some(output_modalities) = patch.output_modalities {
                model.output_modalities = output_modalities;
            }
            if let Some(capabilities) = patch.capabilities {
                model.capabilities = capabilities;
            }
            if let Some(pricing) = patch.pricing {
                model.pricing = pricing;
            }
            if let Some(source) = patch.source {
                model.source = source;
            }
            if let Some(discovered_meta) = patch.discovered_meta {
                model.discovered_meta = discovered_meta;
            }
            model.updated_at = now_ms();
            conn.execute(
                "UPDATE models SET public_name = ?2, provider_id = ?3, upstream_name = ?4, enabled = ?5, context_window = ?6, max_output_tokens = ?7, input_modalities = ?8, output_modalities = ?9, capabilities = ?10, pricing = ?11, source = ?12, discovered_meta = ?13, updated_at = ?14 WHERE id = ?1",
                params![
                    model.id,
                    model.public_name,
                    model.provider_id,
                    model.upstream_name,
                    bool_as_i64(model.enabled),
                    model.context_window,
                    model.max_output_tokens,
                    json_to_db(model.input_modalities.as_ref()),
                    json_to_db(model.output_modalities.as_ref()),
                    json_to_db(model.capabilities.as_ref()),
                    json_to_db(model.pricing.as_ref()),
                    model.source.as_str(),
                    json_to_db(model.discovered_meta.as_ref()),
                    model.updated_at
                ],
            )
            .map_err(|err| map_unique(err, "model already exists"))?;
            Ok(model)
        })
        .await
    }

    pub async fn delete_model(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.write(move |conn| {
            let changed = conn.execute("DELETE FROM models WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("model {id} not found")));
            }
            Ok(())
        })
        .await
    }

    pub async fn insert_discovered_models(
        &self,
        provider_id: &str,
        models: &[NewDiscoveredModel],
        default_enabled: bool,
    ) -> Result<Vec<ModelCatalogEntry>> {
        let provider_id = provider_id.to_string();
        let models = models.to_vec();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            ensure_provider_exists(&tx, &provider_id)?;
            let now = now_ms();
            let mut inserted = Vec::new();
            for model in models {
                if model.upstream_name.trim().is_empty() {
                    continue;
                }
                let id = Uuid::new_v4().to_string();
                let input_modalities = match model.input_modalities {
                    Some(modalities) => modality_list_to_value(&modalities),
                    None => default_input_modalities(),
                };
                let output_modalities = match model.output_modalities {
                    Some(modalities) => modality_list_to_value(&modalities),
                    None => default_output_modalities(),
                };
                let changed = tx
                    .execute(
                        "INSERT OR IGNORE INTO models (id, public_name, provider_id, upstream_name, enabled, context_window, max_output_tokens, input_modalities, output_modalities, capabilities, pricing, source, discovered_meta, created_at, updated_at) VALUES (?1, ?2, ?3, ?2, ?4, ?5, ?6, ?7, ?8, NULL, NULL, 'discovered', ?9, ?10, ?10)",
                        params![
                            id,
                            model.upstream_name,
                            provider_id,
                            bool_as_i64(default_enabled),
                            model.context_window,
                            model.max_output_tokens,
                            input_modalities.to_string(),
                            output_modalities.to_string(),
                            json_to_db(model.discovered_meta.as_ref()),
                            now
                        ],
                    )
                    .map_err(|err| map_unique(err, "model already exists"))?;
                if changed == 1 {
                    inserted.push(ModelCatalogEntry {
                        id,
                        public_name: model.upstream_name.clone(),
                        provider_id: provider_id.clone(),
                        upstream_name: model.upstream_name,
                        enabled: default_enabled,
                        context_window: model.context_window,
                        max_output_tokens: model.max_output_tokens,
                        input_modalities: Some(input_modalities),
                        output_modalities: Some(output_modalities),
                        capabilities: None,
                        pricing: None,
                        source: ModelSource::Discovered,
                        discovered_meta: model.discovered_meta,
                        created_at: now,
                        updated_at: now,
                    });
                }
            }
            tx.commit()?;
            Ok(inserted)
        })
        .await
    }
}
