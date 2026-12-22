use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use relay_core::admin::providers::{CreateModelInput, UpdateModelInput};
use relay_core::domain::ModelCatalogEntry;
use serde::{Deserialize, Serialize};

use crate::error::{parse_json, ApiError};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct ModelsQuery {
    pub provider_id: Option<String>,
    pub enabled: Option<String>,
}

fn parse_enabled(raw: Option<&str>) -> Result<Option<bool>, ApiError> {
    match raw {
        None => Ok(None),
        Some(value) if value == "true" || value == "1" => Ok(Some(true)),
        Some(value) if value == "false" || value == "0" => Ok(Some(false)),
        Some(_) => Err(ApiError::validation("enabled must be true or false")),
    }
}

#[derive(Debug, Serialize)]
pub struct EnrichModelsResponse {
    pub scanned: u64,
    pub updated: u64,
}

/// POST /api/models/enrich
pub async fn enrich_models(
    State(state): State<AppState>,
) -> Result<Json<EnrichModelsResponse>, ApiError> {
    let result = state.admin.enrich_models().await?;
    Ok(Json(EnrichModelsResponse {
        scanned: result.scanned,
        updated: result.updated,
    }))
}

/// GET /api/models
pub async fn list_models(
    State(state): State<AppState>,
    Query(query): Query<ModelsQuery>,
) -> Result<Json<Vec<ModelCatalogEntry>>, ApiError> {
    let enabled = parse_enabled(query.enabled.as_deref())?;
    let models = state
        .admin
        .list_models(query.provider_id.as_deref(), enabled)
        .await?;
    Ok(Json(models))
}

/// POST /api/models
pub async fn create_model(
    State(state): State<AppState>,
    payload: Result<Json<CreateModelInput>, JsonRejection>,
) -> Result<(StatusCode, Json<ModelCatalogEntry>), ApiError> {
    let input = parse_json(payload)?;
    let model = state.admin.create_model(input).await?;
    Ok((StatusCode::CREATED, Json(model)))
}

/// GET /api/models/:id
pub async fn get_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ModelCatalogEntry>, ApiError> {
    Ok(Json(state.admin.get_model(&id).await?))
}

/// PATCH /api/models/:id
pub async fn update_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateModelInput>, JsonRejection>,
) -> Result<Json<ModelCatalogEntry>, ApiError> {
    let input = parse_json(payload)?;
    Ok(Json(state.admin.update_model(&id, input).await?))
}

/// DELETE /api/models/:id
pub async fn delete_model(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.admin.delete_model(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}
