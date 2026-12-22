use axum::extract::rejection::JsonRejection;
use axum::extract::State;
use axum::Json;
use relay_core::admin::{SettingsView, UpdateSettingsInput};

use crate::error::{parse_json, ApiError};
use crate::state::AppState;

/// GET /api/settings
pub async fn get_settings(State(state): State<AppState>) -> Result<Json<SettingsView>, ApiError> {
    Ok(Json(state.admin.get_settings().await?))
}

/// PATCH /api/settings
pub async fn update_settings(
    State(state): State<AppState>,
    payload: Result<Json<UpdateSettingsInput>, JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let input = parse_json(payload)?;
    let result = state.admin.update_settings(input).await?;
    let mut value = serde_json::to_value(&result.settings)
        .map_err(|err| ApiError::internal(format!("failed to serialize settings: {err}")))?;
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "restart_required".to_string(),
            serde_json::Value::Array(
                result
                    .restart_required
                    .into_iter()
                    .map(serde_json::Value::String)
                    .collect(),
            ),
        );
    }
    Ok(Json(value))
}
