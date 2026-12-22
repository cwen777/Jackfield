use rusqlite::{params, Connection, OptionalExtension, Row};
use uuid::Uuid;

use super::groups::ensure_group_exists;
use super::{ensure_model_exists, map_unique, now_ms, Result, Store, StoreError};
use crate::domain::VirtualKey;

const VK_COLS: &str = "id, name, key_prefix, key_hash, key_hint, enabled, expires_at, created_at, updated_at, last_used_at, group_id, key_plaintext IS NOT NULL";

#[derive(Debug, Clone)]
pub struct NewVirtualKey {
    pub name: String,
    pub key_prefix: String,
    pub key_hash: String,
    pub key_hint: String,
    pub enabled: bool,
    pub expires_at: Option<i64>,
    pub allowed_model_ids: Vec<String>,
    pub group_id: Option<i64>,
    pub key_plaintext: Option<String>,
}

#[derive(Debug, Clone, Default)]
pub struct VirtualKeyPatch {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub expires_at: Option<Option<i64>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    pub group_id: Option<Option<i64>>,
}

fn row_to_vk_base(row: &Row<'_>) -> rusqlite::Result<VirtualKey> {
    Ok(VirtualKey {
        id: row.get(0)?,
        name: row.get(1)?,
        key_prefix: row.get(2)?,
        key_hash: row.get(3)?,
        key_hint: row.get(4)?,
        enabled: row.get::<_, i64>(5)? != 0,
        expires_at: row.get(6)?,
        created_at: row.get(7)?,
        updated_at: row.get(8)?,
        last_used_at: row.get(9)?,
        allowed_model_ids: Vec::new(),
        allowed_models: Vec::new(),
        group_id: row.get(10)?,
        group_name: None,
        has_plaintext: row.get::<_, i64>(11)? != 0,
    })
}

fn load_allowed_models(conn: &Connection, vk: &mut VirtualKey) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT m.id, m.public_name FROM virtual_key_models vkm JOIN models m ON m.id = vkm.model_id WHERE vkm.virtual_key_id = ?1 ORDER BY m.public_name ASC",
    )?;
    let rows = stmt.query_map(params![vk.id], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
    })?;
    let mut ids = Vec::new();
    let mut names = Vec::new();
    for row in rows {
        let (id, name) = row?;
        ids.push(id);
        names.push(name);
    }
    vk.allowed_model_ids = ids;
    vk.allowed_models = names;
    vk.group_name = match vk.group_id {
        Some(group_id) => conn
            .query_row(
                "SELECT name FROM model_groups WHERE id = ?1",
                params![group_id],
                |row| row.get(0),
            )
            .optional()?,
        None => None,
    };
    Ok(())
}

fn fetch_vk_optional(conn: &Connection, id: &str) -> Result<Option<VirtualKey>> {
    let sql = format!("SELECT {VK_COLS} FROM virtual_keys WHERE id = ?1");
    let mut vk = conn
        .query_row(&sql, params![id], row_to_vk_base)
        .optional()?;
    if let Some(ref mut vk) = vk {
        load_allowed_models(conn, vk)?;
    }
    Ok(vk)
}

fn touch_virtual_key_row(conn: &Connection, id: &str, at_ms: i64) -> Result<()> {
    conn.execute(
        "UPDATE virtual_keys SET last_used_at = MAX(COALESCE(last_used_at, 0), ?2) WHERE id = ?1",
        params![id, at_ms],
    )?;
    Ok(())
}

impl Store {
    pub async fn create_virtual_key(&self, new: NewVirtualKey) -> Result<VirtualKey> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            for model_id in &new.allowed_model_ids {
                ensure_model_exists(&tx, model_id)?;
            }
            if let Some(group_id) = new.group_id {
                ensure_group_exists(&tx, group_id)?;
            }
            let id = Uuid::new_v4().to_string();
            let now = now_ms();
            tx.execute(
                "INSERT INTO virtual_keys (id, name, key_prefix, key_hash, key_hint, enabled, expires_at, created_at, updated_at, last_used_at, group_id, key_plaintext) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8, NULL, ?9, ?10)",
                params![
                    id,
                    new.name,
                    new.key_prefix,
                    new.key_hash,
                    new.key_hint,
                    i64::from(new.enabled),
                    new.expires_at,
                    now,
                    new.group_id,
                    new.key_plaintext
                ],
            )
            .map_err(|err| map_unique(err, "virtual key already exists"))?;
            for model_id in &new.allowed_model_ids {
                tx.execute(
                    "INSERT OR IGNORE INTO virtual_key_models (virtual_key_id, model_id) VALUES (?1, ?2)",
                    params![id, model_id],
                )?;
            }
            let vk = fetch_vk_optional(&tx, &id)?
                .ok_or_else(|| StoreError::NotFound(format!("virtual key {id} not found")))?;
            tx.commit()?;
            Ok(vk)
        })
        .await
    }

    pub async fn list_virtual_keys(&self) -> Result<Vec<VirtualKey>> {
        self.read(move |conn| {
            let sql =
                format!("SELECT {VK_COLS} FROM virtual_keys ORDER BY created_at ASC, name ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_vk_base)?;
            let mut out = Vec::new();
            for row in rows {
                let mut vk = row?;
                load_allowed_models(conn, &mut vk)?;
                out.push(vk);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_virtual_key(&self, id: &str) -> Result<Option<VirtualKey>> {
        let id = id.to_string();
        self.read(move |conn| fetch_vk_optional(conn, &id)).await
    }

    /// Outer None = row missing; Some(None) = legacy row stored without plaintext;
    /// Some(Some(key)) = stored plaintext.
    pub async fn get_virtual_key_plaintext(&self, id: &str) -> Result<Option<Option<String>>> {
        let id = id.to_string();
        self.read(move |conn| {
            conn.query_row(
                "SELECT key_plaintext FROM virtual_keys WHERE id = ?1",
                params![id],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .map_err(StoreError::from)
        })
        .await
    }

    pub async fn get_virtual_key_by_hash(&self, key_hash: &str) -> Result<Option<VirtualKey>> {
        let key_hash = key_hash.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {VK_COLS} FROM virtual_keys WHERE key_hash = ?1");
            let mut vk = conn
                .query_row(&sql, params![key_hash], row_to_vk_base)
                .optional()?;
            if let Some(ref mut vk) = vk {
                load_allowed_models(conn, vk)?;
            }
            Ok(vk)
        })
        .await
    }

    pub async fn update_virtual_key(&self, id: &str, patch: VirtualKeyPatch) -> Result<VirtualKey> {
        let id = id.to_string();
        self.write(move |conn| {
            let mut vk = fetch_vk_optional(conn, &id)?
                .ok_or_else(|| StoreError::NotFound(format!("virtual key {id} not found")))?;
            if let Some(name) = patch.name {
                vk.name = name;
            }
            if let Some(enabled) = patch.enabled {
                vk.enabled = enabled;
            }
            if let Some(expires_at) = patch.expires_at {
                vk.expires_at = expires_at;
            }
            match patch.group_id {
                Some(Some(group_id)) => {
                    ensure_group_exists(conn, group_id)?;
                    vk.group_id = Some(group_id);
                }
                Some(None) => vk.group_id = None,
                None => {}
            }
            vk.updated_at = now_ms();
            conn.execute(
                "UPDATE virtual_keys SET name = ?2, enabled = ?3, expires_at = ?4, updated_at = ?5, group_id = ?6 WHERE id = ?1",
                params![
                    vk.id,
                    vk.name,
                    i64::from(vk.enabled),
                    vk.expires_at,
                    vk.updated_at,
                    vk.group_id
                ],
            )?;
            fetch_vk_optional(conn, &vk.id)?
                .ok_or_else(|| StoreError::NotFound(format!("virtual key {} not found", vk.id)))
        })
        .await
    }

    /// Replace only the secret material of an existing virtual key while keeping
    /// its identity/config columns intact. Clears last_used_at.
    pub async fn rotate_virtual_key(
        &self,
        id: &str,
        key_prefix: &str,
        key_hash: &str,
        key_hint: &str,
        key_plaintext: Option<String>,
    ) -> Result<VirtualKey> {
        let id = id.to_string();
        let key_prefix = key_prefix.to_string();
        let key_hash = key_hash.to_string();
        let key_hint = key_hint.to_string();
        self.write(move |conn| {
            let now = now_ms();
            let changed = conn
                .execute(
                    "UPDATE virtual_keys SET key_prefix = ?2, key_hash = ?3, key_hint = ?4, key_plaintext = ?5, updated_at = ?6, last_used_at = NULL WHERE id = ?1",
                    params![id, key_prefix, key_hash, key_hint, key_plaintext, now],
                )
                .map_err(|err| map_unique(err, "virtual key already exists"))?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("virtual key {id} not found")));
            }
            fetch_vk_optional(conn, &id)?
                .ok_or_else(|| StoreError::NotFound(format!("virtual key {id} not found")))
        })
        .await
    }

    /// Advance last_used_at monotonically; unknown ids are a quiet no-op.
    pub async fn touch_virtual_key(&self, id: &str, at_ms: i64) -> Result<()> {
        let id = id.to_string();
        self.write(move |conn| {
            touch_virtual_key_row(conn, &id, at_ms)?;
            Ok(())
        })
        .await
    }

    /// Fire-and-forget variant for the request path: non-blocking try_send on
    /// the writer queue; drops the touch when the queue is full or closed.
    pub fn try_touch_virtual_key(&self, id: &str, at_ms: i64) {
        let id = id.to_string();
        self.try_write(move |conn| {
            let _ = touch_virtual_key_row(conn, &id, at_ms);
        });
    }

    pub async fn delete_virtual_key(&self, id: &str) -> Result<()> {
        let id = id.to_string();
        self.write(move |conn| {
            let changed = conn.execute("DELETE FROM virtual_keys WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("virtual key {id} not found")));
            }
            Ok(())
        })
        .await
    }

    pub async fn set_virtual_key_models(
        &self,
        id: &str,
        model_ids: &[String],
    ) -> Result<VirtualKey> {
        let id = id.to_string();
        let model_ids = model_ids.to_vec();
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let exists: Option<i64> = tx
                .query_row(
                    "SELECT 1 FROM virtual_keys WHERE id = ?1",
                    params![id],
                    |row| row.get(0),
                )
                .optional()?;
            if exists.is_none() {
                return Err(StoreError::NotFound(format!(
                    "virtual key {id} not found"
                )));
            }
            for model_id in &model_ids {
                ensure_model_exists(&tx, model_id)?;
            }
            tx.execute(
                "DELETE FROM virtual_key_models WHERE virtual_key_id = ?1",
                params![id],
            )?;
            for model_id in &model_ids {
                tx.execute(
                    "INSERT OR IGNORE INTO virtual_key_models (virtual_key_id, model_id) VALUES (?1, ?2)",
                    params![id, model_id],
                )?;
            }
            let vk = fetch_vk_optional(&tx, &id)?
                .ok_or_else(|| StoreError::NotFound(format!("virtual key {id} not found")))?;
            tx.commit()?;
            Ok(vk)
        })
        .await
    }

    pub async fn get_virtual_key_models(&self, id: &str) -> Result<Vec<String>> {
        let id = id.to_string();
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT model_id FROM virtual_key_models WHERE virtual_key_id = ?1 ORDER BY model_id ASC",
            )?;
            let rows = stmt.query_map(params![id], |row| row.get::<_, String>(0))?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }
}
