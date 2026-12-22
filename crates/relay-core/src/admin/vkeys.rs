use std::collections::HashSet;

use rand::RngCore;
use serde::{Deserialize, Serialize};

use super::{AdminError, AdminService};
use crate::domain::VirtualKey;
use crate::secrets::{redact, sha256_hex};
use crate::store::vkeys::{NewVirtualKey, VirtualKeyPatch};

fn deserialize_double_option<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateVirtualKeyInput {
    pub name: String,
    #[serde(default)]
    pub expires_at: Option<i64>,
    #[serde(default)]
    pub allowed_model_ids: Vec<String>,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub group_id: Option<i64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateVirtualKeyInput {
    pub name: Option<String>,
    pub enabled: Option<bool>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default)]
    pub expires_at: Option<Option<i64>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub group_id: Option<Option<i64>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreatedVirtualKey {
    pub virtual_key: VirtualKey,
    pub key: String,
}

fn generate_virtual_key() -> String {
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    format!("rk-{}", hex::encode(bytes))
}

impl AdminService {
    pub(crate) async fn validate_model_ids(
        &self,
        model_ids: &[String],
    ) -> Result<Vec<String>, AdminError> {
        let models = self.core.store().list_models(Default::default()).await?;
        let existing: HashSet<&str> = models.iter().map(|model| model.id.as_str()).collect();
        let mut deduped = Vec::new();
        for model_id in model_ids {
            if !existing.contains(model_id.as_str()) {
                return Err(AdminError::Unprocessable(format!(
                    "model {model_id} does not exist"
                )));
            }
            if !deduped.contains(model_id) {
                deduped.push(model_id.clone());
            }
        }
        Ok(deduped)
    }

    pub async fn create_virtual_key(
        &self,
        input: CreateVirtualKeyInput,
    ) -> Result<CreatedVirtualKey, AdminError> {
        let name = input.name.trim().to_string();
        if name.is_empty() {
            return Err(AdminError::Validation("name must not be empty".to_string()));
        }
        let allowed_model_ids = self.validate_model_ids(&input.allowed_model_ids).await?;
        if let Some(group_id) = input.group_id {
            self.ensure_group_reference(group_id).await?;
        }
        let key = generate_virtual_key();
        let key_hash = sha256_hex(&key);
        let key_prefix = key[..11].to_string();
        let key_hint = redact::hint(&key);
        let new = NewVirtualKey {
            name,
            key_prefix,
            key_hash,
            key_hint,
            enabled: input.enabled.unwrap_or(true),
            expires_at: input.expires_at,
            allowed_model_ids,
            group_id: input.group_id,
            key_plaintext: Some(key.clone()),
        };
        let virtual_key = self.core.store().create_virtual_key(new).await?;
        self.reload_after_write().await;
        Ok(CreatedVirtualKey { virtual_key, key })
    }

    pub async fn rotate_virtual_key(&self, id: &str) -> Result<CreatedVirtualKey, AdminError> {
        let _existing = self.get_virtual_key(id).await?;
        let key = generate_virtual_key();
        let key_hash = sha256_hex(&key);
        let key_prefix = key[..11].to_string();
        let key_hint = redact::hint(&key);
        let virtual_key = self
            .core
            .store()
            .rotate_virtual_key(id, &key_prefix, &key_hash, &key_hint, Some(key.clone()))
            .await?;
        self.reload_after_write().await;
        Ok(CreatedVirtualKey { virtual_key, key })
    }

    pub async fn reveal_virtual_key(&self, id: &str) -> Result<String, AdminError> {
        match self.core.store().get_virtual_key_plaintext(id).await? {
            None => Err(AdminError::NotFound(format!("virtual key {id} not found"))),
            Some(None) => Err(AdminError::Unprocessable(
                "该虚拟 Key 创建于旧版本，仅保存了哈希，无法恢复明文，请新建虚拟 Key".to_string(),
            )),
            Some(Some(key)) => Ok(key),
        }
    }

    pub async fn list_virtual_keys(&self) -> Result<Vec<VirtualKey>, AdminError> {
        Ok(self.core.store().list_virtual_keys().await?)
    }

    pub async fn get_virtual_key(&self, id: &str) -> Result<VirtualKey, AdminError> {
        self.core
            .store()
            .get_virtual_key(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("virtual key {id} not found")))
    }

    pub async fn update_virtual_key(
        &self,
        id: &str,
        input: UpdateVirtualKeyInput,
    ) -> Result<VirtualKey, AdminError> {
        let _existing = self.get_virtual_key(id).await?;
        let group_id = match input.group_id {
            Some(Some(group_id)) => {
                self.ensure_group_reference(group_id).await?;
                Some(Some(group_id))
            }
            other => other,
        };
        let patch = VirtualKeyPatch {
            name: match input.name {
                Some(name) => {
                    let trimmed = name.trim().to_string();
                    if trimmed.is_empty() {
                        return Err(AdminError::Validation("name must not be empty".to_string()));
                    }
                    Some(trimmed)
                }
                None => None,
            },
            enabled: input.enabled,
            expires_at: input.expires_at,
            group_id,
        };
        let updated = self.core.store().update_virtual_key(id, patch).await?;
        self.reload_after_write().await;
        Ok(updated)
    }

    pub async fn delete_virtual_key(&self, id: &str) -> Result<(), AdminError> {
        self.core.store().delete_virtual_key(id).await?;
        self.reload_after_write().await;
        Ok(())
    }

    pub async fn set_virtual_key_models(
        &self,
        id: &str,
        model_ids: &[String],
    ) -> Result<VirtualKey, AdminError> {
        let _existing = self.get_virtual_key(id).await?;
        let model_ids = self.validate_model_ids(model_ids).await?;
        let updated = self
            .core
            .store()
            .set_virtual_key_models(id, &model_ids)
            .await?;
        self.reload_after_write().await;
        Ok(updated)
    }
}
