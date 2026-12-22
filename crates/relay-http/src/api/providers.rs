use axum::body::Bytes;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use relay_core::adapter::TestResult;
use relay_core::admin::providers::{
    CreateKeyInput, CreateProviderInput, DiscoverInput, DiscoveredModelDetail, ProviderDetail,
    UpdateKeyInput, UpdateProviderInput,
};
use relay_core::domain::{KeyStrategy, ModelCatalogEntry, Provider, ProviderKey, ProxyMode};
use serde::{Deserialize, Serialize};

use crate::error::{parse_json, parse_optional_json, ApiError};
use crate::state::AppState;

#[derive(Debug, Clone, Serialize)]
pub struct ProviderKeyDto {
    pub id: String,
    pub provider_id: String,
    pub label: String,
    pub key_hint: String,
    pub weight: i64,
    pub enabled: bool,
    pub cooldown_until: i64,
    pub last_error_code: Option<u16>,
    pub created_at: i64,
    pub updated_at: i64,
}

impl From<ProviderKey> for ProviderKeyDto {
    fn from(key: ProviderKey) -> Self {
        Self {
            id: key.id,
            provider_id: key.provider_id,
            label: key.label,
            key_hint: key.key_hint,
            weight: key.weight,
            enabled: key.enabled,
            cooldown_until: key.cooldown_until,
            last_error_code: key.last_error_code,
            created_at: key.created_at,
            updated_at: key.updated_at,
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ProviderDto {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub key_strategy: KeyStrategy,
    pub timeout_ms: i64,
    pub max_retries: i64,
    pub max_concurrency: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub has_proxy_password: bool,
    pub keys: Vec<ProviderKeyDto>,
}

impl From<ProviderDetail> for ProviderDto {
    fn from(detail: ProviderDetail) -> Self {
        let Provider {
            id,
            name,
            base_url,
            enabled,
            key_strategy,
            timeout_ms,
            max_retries,
            max_concurrency,
            created_at,
            updated_at,
            proxy_mode,
            proxy_url,
            proxy_username,
            has_proxy_password,
        } = detail.provider;
        Self {
            id,
            name,
            base_url,
            enabled,
            key_strategy,
            timeout_ms,
            max_retries,
            max_concurrency,
            created_at,
            updated_at,
            proxy_mode,
            proxy_url,
            proxy_username,
            has_proxy_password,
            keys: detail.keys.into_iter().map(ProviderKeyDto::from).collect(),
        }
    }
}

#[derive(Debug, Serialize)]
pub struct DiscoverResponse {
    pub models: Vec<String>,
    pub details: Vec<DiscoveredModelDetail>,
    pub imported: Vec<ModelCatalogEntry>,
}

#[derive(Debug, Default, Deserialize)]
pub struct TestProviderBody {
    pub key_id: Option<String>,
}

/// GET /api/providers
pub async fn list_providers(
    State(state): State<AppState>,
) -> Result<Json<Vec<ProviderDto>>, ApiError> {
    let providers = state.admin.list_providers().await?;
    Ok(Json(providers.into_iter().map(ProviderDto::from).collect()))
}

/// POST /api/providers
pub async fn create_provider(
    State(state): State<AppState>,
    payload: Result<Json<CreateProviderInput>, JsonRejection>,
) -> Result<(StatusCode, Json<ProviderDto>), ApiError> {
    let input = parse_json(payload)?;
    let detail = state.admin.create_provider(input).await?;
    Ok((StatusCode::CREATED, Json(ProviderDto::from(detail))))
}

/// GET /api/providers/:id
pub async fn get_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<ProviderDto>, ApiError> {
    Ok(Json(ProviderDto::from(
        state.admin.get_provider(&id).await?,
    )))
}

/// PATCH /api/providers/:id
pub async fn update_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<UpdateProviderInput>, JsonRejection>,
) -> Result<Json<ProviderDto>, ApiError> {
    let input = parse_json(payload)?;
    let detail = state.admin.update_provider(&id, input).await?;
    Ok(Json(ProviderDto::from(detail)))
}

/// DELETE /api/providers/:id
pub async fn delete_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    state.admin.delete_provider(&id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/providers/:id/test
pub async fn test_provider(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<TestResult>, ApiError> {
    let parsed: Option<TestProviderBody> = parse_optional_json(&body)?;
    let key_id = parsed.as_ref().and_then(|body| body.key_id.as_deref());
    let result = state.admin.test_provider(&id, key_id).await?;
    Ok(Json(result))
}

/// POST /api/providers/:id/keys
pub async fn add_key(
    State(state): State<AppState>,
    Path(id): Path<String>,
    payload: Result<Json<CreateKeyInput>, JsonRejection>,
) -> Result<(StatusCode, Json<ProviderKeyDto>), ApiError> {
    let input = parse_json(payload)?;
    let key = state.admin.add_key(&id, input).await?;
    Ok((StatusCode::CREATED, Json(ProviderKeyDto::from(key))))
}

/// PATCH /api/providers/:id/keys/:key_id
pub async fn update_key(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
    payload: Result<Json<UpdateKeyInput>, JsonRejection>,
) -> Result<Json<ProviderKeyDto>, ApiError> {
    let input = parse_json(payload)?;
    let key = state.admin.update_key(&id, &key_id, input).await?;
    Ok(Json(ProviderKeyDto::from(key)))
}

/// DELETE /api/providers/:id/keys/:key_id
pub async fn delete_key(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    state.admin.delete_key(&id, &key_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// POST /api/providers/:id/keys/:key_id/reset-cooldown
pub async fn reset_cooldown(
    State(state): State<AppState>,
    Path((id, key_id)): Path<(String, String)>,
) -> Result<Json<ProviderKeyDto>, ApiError> {
    let key = state.admin.reset_cooldown(&id, &key_id).await?;
    Ok(Json(ProviderKeyDto::from(key)))
}

/// POST /api/providers/:id/discover
pub async fn discover_models(
    State(state): State<AppState>,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<DiscoverResponse>, ApiError> {
    let input: DiscoverInput = parse_optional_json(&body)?.unwrap_or_default();
    let result = state.admin.discover_models(&id, input).await?;
    Ok(Json(DiscoverResponse {
        models: result.upstream_models,
        details: result.details,
        imported: result.imported,
    }))
}
