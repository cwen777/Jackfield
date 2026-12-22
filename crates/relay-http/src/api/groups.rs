use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use relay_core::admin::groups::{CreateGroupInput, UpdateGroupInput};
use relay_core::domain::ModelGroup;
use serde::Serialize;

use crate::error::{parse_json, ApiError};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct ModelGroupDto {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub model_ids: Vec<String>,
    pub model_count: usize,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<ModelGroup> for ModelGroupDto {
    fn from(group: ModelGroup) -> Self {
        Self {
            id: group.id,
            name: group.name,
            description: group.description,
            model_count: group.model_ids.len(),
            model_ids: group.model_ids,
            created_at: group.created_at,
            updated_at: group.updated_at,
        }
    }
}

fn parse_group_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse::<i64>()
        .map_err(|_| ApiError::not_found(format!("model group {raw} not found")))
}

/// GET /api/model-groups
pub async fn list_model_groups(
    State(state): State<AppState>,
) -> Result<Json<Vec<ModelGroupDto>>, ApiError> {
    let groups = state.admin.list_model_groups().await?;
    Ok(Json(groups.into_iter().map(ModelGroupDto::from).collect()))
}

/// POST /api/model-groups
pub async fn create_model_group(
    State(state): State<AppState>,
    payload: Result<Json<CreateGroupInput>, JsonRejection>,
) -> Result<(StatusCode, Json<ModelGroupDto>), ApiError> {
    let input = parse_json(payload)?;
    let group = state.admin.create_model_group(input).await?;
    Ok((StatusCode::CREATED, Json(ModelGroupDto::from(group))))
}

/// GET /api/model-groups/:id
pub async fn get_model_group(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<Json<ModelGroupDto>, ApiError> {
    let id = parse_group_id(&raw_id)?;
    Ok(Json(ModelGroupDto::from(
        state.admin.get_model_group(id).await?,
    )))
}

/// PATCH /api/model-groups/:id
pub async fn update_model_group(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
    payload: Result<Json<UpdateGroupInput>, JsonRejection>,
) -> Result<Json<ModelGroupDto>, ApiError> {
    let id = parse_group_id(&raw_id)?;
    let input = parse_json(payload)?;
    Ok(Json(ModelGroupDto::from(
        state.admin.update_model_group(id, input).await?,
    )))
}

/// DELETE /api/model-groups/:id
pub async fn delete_model_group(
    State(state): State<AppState>,
    Path(raw_id): Path<String>,
) -> Result<StatusCode, ApiError> {
    let id = parse_group_id(&raw_id)?;
    state.admin.delete_model_group(id).await?;
    Ok(StatusCode::NO_CONTENT)
}
