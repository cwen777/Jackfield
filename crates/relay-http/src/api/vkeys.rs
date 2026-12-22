use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use relay_core::admin::vkeys::{CreateVirtualKeyInput, UpdateVirtualKeyInput};
use relay_core::domain::VirtualKey;
use serde::{Deserialize, Serialize};

use crate::error::{parse_json, ApiError};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct VirtualKeyDto {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub key_hint: String,
    pub enabled: bool,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
    pub allowed_model_ids: Vec<String>,
    pub allowed_models: Vec<String>,
    pub group_id: Option<i64>,
    pub group_name: Option<String>,
    pub has_plaintext: bool,
    /// Runtime-only count of in-flight chat requests holding a concurrency
    /// slot for this virtual key. Not persisted; resets on restart.
    pub active_concurrency: u64,
}

impl VirtualKeyDto {
    pub fn from_virtual_key(vkey: VirtualKey, active_concurrency: u64) -> Self {
        Self {
            id: vkey.id,
            name: vkey.name,
            key_prefix: vkey.key_prefix,
            key_hint: vkey.key_hint,
            enabled: vkey.enabled,
            expires_at: vkey.expires_at,
            created_at: vkey.created_at,
            updated_at: vkey.updated_at,
            last_used_at: vkey.last_used_at,
            allowed_model_ids: vkey.allowed_model_ids,
            allowed_models: vkey.allowed_models,
            group_id: vkey.group_id,
            group_name: vkey.group_name,
            has_plaintext: vkey.has_plaintext,
            active_concurrency,
        }
    }
}

/// Response for virtual key create/rotate. Deliberately no Debug derive so the
/// one-time plaintext key cannot be printed through logging.
#[derive(Clone, Serialize)]
pub struct CreatedVirtualKeyDto {
    #[serde(flatten)]
    pub virtual_key: VirtualKeyDto,
    pub key: String,
}

/// Response for GET /api/virtual-keys/:id/key. Deliberately no Debug derive so
/// the plaintext key cannot be printed through logging.
#[derive(Clone, Serialize)]
pub struct RevealedVirtualKeyDto {
    pub key: String,
}

#[derive(Debug, Deserialize)]
pub struct SetModelsBody {
    pub model_ids: Vec<String>,
}

/// GET /api/virtual-keys
pub async fn list_virtual_keys(
    State(state): State<AppState>,
) -> Result<Json<Vec<VirtualKeyDto>>, ApiError> {
    let keys = state.admin.list_virtual_keys().await?;
    let active = state.core.active_concurrency_snapshot();
    Ok(Json(
        keys.into_iter()
            .map(|vkey| {
                let active_concurrency = active.get(&vkey.id).copied().unwrap_or(0);
                VirtualKeyDto::from_virtual_key(vkey, active_concurrency)
            })
            .collect(),
    ))
}

/// POST /api/virtual-keys
pub async fn create_virtual_key(
    State(state): State<AppState>,
    payload: Result<Json<CreateVirtualKeyInput>, JsonRejection>,
) -> Result<(StatusCode, Json<CreatedVirtualKeyDto>), ApiError> {
    let input = parse_json(payload)?;
    let created = state.admin.create_virtual_key(input).await?;
    let active_concurrency = state.core.active_concurrency(&created.virtual_key.id);
    Ok((
        StatusCode::CREATED,
        Json(CreatedVirtualKeyDto {
            virtual_key: VirtualKeyDto::from_virtual_key(created.virtual_key, active_concurrency),
            key: created.key,
        }),
    ))
}

/// POST /api/virtual-keys/:id/rotate
pub async fn rotate_virtual_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<CreatedVirtualKeyDto>, ApiError> {
    let rotated = state.admin.rotate_virtual_key(&id).await?;
    let active_concurrency = state.core.active_concurrency(&rotated.virtual_key.id);
    Ok(Json(CreatedVirtualKeyDto {
        virtual_key: VirtualKeyDto::from_virtual_key(rotated.virtual_key, active_concurrency),
        key: rotated.key,
    }))
}

/// GET /api/virtual-keys/:id
pub async fn get_virtual_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<VirtualKeyDto>, ApiError> {
    let vkey = state.admin.get_virtual_key(&id).await?;
    let active_concurrency = state.core.active_concurrency(&vkey.id);
    Ok(Json(VirtualKeyDto::from_virtual_key(
        vkey,
        active_concurrency,
    )))
}

/// GET /api/virtual-keys/:id/key
pub async fn reveal_virtual_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<RevealedVirtualKeyDto>, ApiError> {
    let key = state.admin.reveal_virtual_key(&id).await?;
    Ok(Json(RevealedVirtualKeyDto { key }))
}

/// PATCH /api/virtual-keys/:id
pub async fn update_virtual_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateVirtualKeyInput>, JsonRejection>,
) -> Result<Json<VirtualKeyDto>, ApiError> {
    let input = parse_json(payload)?;
    let vkey = state.admin.update_virtual_key(&id, input).await?;
    let active_concurrency = state.core.active_concurrency(&vkey.id);
    Ok(Json(VirtualKeyDto::from_virtual_key(
        vkey,
        active_concurrency,
    )))
}

/// DELETE /api/virtual-keys/:id
pub async fn delete_virtual_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.admin.delete_virtual_key(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// PUT /api/virtual-keys/:id/models
pub async fn set_virtual_key_models(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<SetModelsBody>, JsonRejection>,
) -> Result<Json<VirtualKeyDto>, ApiError> {
    let body = parse_json(payload)?;
    let vkey = state
        .admin
        .set_virtual_key_models(&id, &body.model_ids)
        .await?;
    let active_concurrency = state.core.active_concurrency(&vkey.id);
    Ok(Json(VirtualKeyDto::from_virtual_key(
        vkey,
        active_concurrency,
    )))
}
