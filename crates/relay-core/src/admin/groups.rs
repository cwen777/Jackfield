use serde::{Deserialize, Serialize};

use super::{AdminError, AdminService};
use crate::domain::ModelGroup;

const MAX_DESCRIPTION_CHARS: usize = 2000;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateGroupInput {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub model_ids: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateGroupInput {
    pub name: Option<String>,
    pub description: Option<String>,
    pub model_ids: Option<Vec<String>>,
}

fn validate_name(raw: &str) -> Result<String, AdminError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AdminError::Validation("name must not be empty".to_string()));
    }
    Ok(trimmed.to_string())
}

fn validate_description(raw: &str) -> Result<String, AdminError> {
    let trimmed = raw.trim();
    if trimmed.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(AdminError::Validation(format!(
            "description must be at most {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    Ok(trimmed.to_string())
}

impl AdminService {
    pub(crate) async fn ensure_group_reference(&self, group_id: i64) -> Result<(), AdminError> {
        if self.core.store().get_group(group_id).await?.is_none() {
            return Err(AdminError::Unprocessable(format!(
                "model group {group_id} does not exist"
            )));
        }
        Ok(())
    }

    pub async fn list_model_groups(&self) -> Result<Vec<ModelGroup>, AdminError> {
        Ok(self.core.store().list_groups().await?)
    }

    pub async fn get_model_group(&self, id: i64) -> Result<ModelGroup, AdminError> {
        self.core
            .store()
            .get_group(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("model group {id} not found")))
    }

    pub async fn create_model_group(
        &self,
        input: CreateGroupInput,
    ) -> Result<ModelGroup, AdminError> {
        let name = validate_name(&input.name)?;
        let description = validate_description(&input.description)?;
        let model_ids = self.validate_model_ids(&input.model_ids).await?;
        let group = self
            .core
            .store()
            .create_group(name, description, model_ids)
            .await?;
        self.reload_after_write().await;
        Ok(group)
    }

    pub async fn update_model_group(
        &self,
        id: i64,
        input: UpdateGroupInput,
    ) -> Result<ModelGroup, AdminError> {
        let _existing = self.get_model_group(id).await?;
        let name = match input.name {
            Some(name) => Some(validate_name(&name)?),
            None => None,
        };
        let description = match input.description {
            Some(description) => Some(validate_description(&description)?),
            None => None,
        };
        let model_ids = match input.model_ids {
            Some(model_ids) => Some(self.validate_model_ids(&model_ids).await?),
            None => None,
        };
        let group = self
            .core
            .store()
            .update_group(id, name, description, model_ids)
            .await?;
        self.reload_after_write().await;
        Ok(group)
    }

    pub async fn delete_model_group(&self, id: i64) -> Result<(), AdminError> {
        self.core.store().delete_group(id).await?;
        self.reload_after_write().await;
        Ok(())
    }
}
