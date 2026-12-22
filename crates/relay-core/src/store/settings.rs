use std::collections::HashMap;

use rusqlite::{params, OptionalExtension};
use serde_json::Value;

use super::{now_ms, Result, Store};

impl Store {
    pub async fn get_setting(&self, key: &str) -> Result<Option<Value>> {
        let key = key.to_string();
        self.read(move |conn| {
            let raw: Option<String> = conn
                .query_row(
                    "SELECT value FROM settings WHERE key = ?1",
                    params![key],
                    |row| row.get(0),
                )
                .optional()?;
            match raw {
                Some(text) => Ok(Some(serde_json::from_str(&text)?)),
                None => Ok(None),
            }
        })
        .await
    }

    pub async fn set_setting(&self, key: &str, value: &Value) -> Result<()> {
        let key = key.to_string();
        let encoded = value.to_string();
        self.write(move |conn| {
            conn.execute(
                "INSERT INTO settings (key, value, updated_at) VALUES (?1, ?2, ?3) ON CONFLICT(key) DO UPDATE SET value = excluded.value, updated_at = excluded.updated_at",
                params![key, encoded, now_ms()],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_setting(&self, key: &str) -> Result<()> {
        let key = key.to_string();
        self.write(move |conn| {
            conn.execute("DELETE FROM settings WHERE key = ?1", params![key])?;
            Ok(())
        })
        .await
    }

    pub async fn all_settings(&self) -> Result<HashMap<String, Value>> {
        self.read(|conn| {
            let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
            let rows = stmt.query_map([], |row| {
                let key: String = row.get(0)?;
                let raw: String = row.get(1)?;
                Ok((key, raw))
            })?;
            let mut out = HashMap::new();
            for row in rows {
                let (key, raw) = row?;
                let value: Value = serde_json::from_str(&raw)?;
                out.insert(key, value);
            }
            Ok(out)
        })
        .await
    }
}
