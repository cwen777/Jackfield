use rusqlite::{params, Connection, OptionalExtension, Row};

use super::{ensure_model_exists, map_unique, now_ms, Result, Store, StoreError};
use crate::domain::ModelGroup;

const GROUP_COLS: &str = "id, name, description, created_at, updated_at";

fn row_to_group(row: &Row<'_>) -> rusqlite::Result<ModelGroup> {
    Ok(ModelGroup {
        id: row.get(0)?,
        name: row.get(1)?,
        description: row.get(2)?,
        model_ids: Vec::new(),
        created_at: row.get(3)?,
        updated_at: row.get(4)?,
    })
}

fn load_group_models(conn: &Connection, group: &mut ModelGroup) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT model_id FROM model_group_models WHERE group_id = ?1 ORDER BY model_id ASC",
    )?;
    let rows = stmt.query_map(params![group.id], |row| row.get::<_, String>(0))?;
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row?);
    }
    group.model_ids = ids;
    Ok(())
}

fn fetch_group_optional(conn: &Connection, id: i64) -> Result<Option<ModelGroup>> {
    let sql = format!("SELECT {GROUP_COLS} FROM model_groups WHERE id = ?1");
    let mut group = conn.query_row(&sql, params![id], row_to_group).optional()?;
    if let Some(ref mut group) = group {
        load_group_models(conn, group)?;
    }
    Ok(group)
}

pub(crate) fn ensure_group_exists(conn: &Connection, group_id: i64) -> Result<()> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM model_groups WHERE id = ?1",
            params![group_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound(format!(
            "model group {group_id} not found"
        )));
    }
    Ok(())
}

fn replace_group_models(conn: &Connection, group_id: i64, model_ids: &[String]) -> Result<()> {
    for model_id in model_ids {
        ensure_model_exists(conn, model_id)?;
    }
    conn.execute(
        "DELETE FROM model_group_models WHERE group_id = ?1",
        params![group_id],
    )?;
    for model_id in model_ids {
        conn.execute(
            "INSERT OR IGNORE INTO model_group_models (group_id, model_id) VALUES (?1, ?2)",
            params![group_id, model_id],
        )?;
    }
    Ok(())
}

impl Store {
    pub async fn list_groups(&self) -> Result<Vec<ModelGroup>> {
        self.read(move |conn| {
            let sql =
                format!("SELECT {GROUP_COLS} FROM model_groups ORDER BY created_at ASC, id ASC");
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map([], row_to_group)?;
            let mut out = Vec::new();
            for row in rows {
                let mut group = row?;
                load_group_models(conn, &mut group)?;
                out.push(group);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_group(&self, id: i64) -> Result<Option<ModelGroup>> {
        self.read(move |conn| fetch_group_optional(conn, id)).await
    }

    pub async fn create_group(
        &self,
        name: String,
        description: String,
        model_ids: Vec<String>,
    ) -> Result<ModelGroup> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            for model_id in &model_ids {
                ensure_model_exists(&tx, model_id)?;
            }
            let now = now_ms();
            tx.execute(
                "INSERT INTO model_groups (name, description, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                params![name, description, now],
            )
            .map_err(|err| map_unique(err, "model group name already exists"))?;
            let id = tx.last_insert_rowid();
            for model_id in &model_ids {
                tx.execute(
                    "INSERT OR IGNORE INTO model_group_models (group_id, model_id) VALUES (?1, ?2)",
                    params![id, model_id],
                )?;
            }
            let group = fetch_group_optional(&tx, id)?
                .ok_or_else(|| StoreError::NotFound(format!("model group {id} not found")))?;
            tx.commit()?;
            Ok(group)
        })
        .await
    }

    pub async fn update_group(
        &self,
        id: i64,
        name: Option<String>,
        description: Option<String>,
        model_ids: Option<Vec<String>>,
    ) -> Result<ModelGroup> {
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let sql = format!("SELECT {GROUP_COLS} FROM model_groups WHERE id = ?1");
            let mut group = tx
                .query_row(&sql, params![id], row_to_group)
                .optional()?
                .ok_or_else(|| StoreError::NotFound(format!("model group {id} not found")))?;
            if let Some(name) = name {
                group.name = name;
            }
            if let Some(description) = description {
                group.description = description;
            }
            group.updated_at = now_ms();
            tx.execute(
                "UPDATE model_groups SET name = ?2, description = ?3, updated_at = ?4 WHERE id = ?1",
                params![group.id, group.name, group.description, group.updated_at],
            )
            .map_err(|err| map_unique(err, "model group name already exists"))?;
            if let Some(model_ids) = model_ids {
                replace_group_models(&tx, group.id, &model_ids)?;
            }
            let updated = fetch_group_optional(&tx, id)?
                .ok_or_else(|| StoreError::NotFound(format!("model group {id} not found")))?;
            tx.commit()?;
            Ok(updated)
        })
        .await
    }

    pub async fn delete_group(&self, id: i64) -> Result<()> {
        self.write(move |conn| {
            let changed = conn.execute("DELETE FROM model_groups WHERE id = ?1", params![id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("model group {id} not found")));
            }
            Ok(())
        })
        .await
    }
}
