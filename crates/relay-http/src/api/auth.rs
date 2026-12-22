use axum::extract::State;
use axum::http::StatusCode;
use axum::Json;
use serde::Deserialize;
use serde_json::json;

use crate::error::{parse_json, ApiError};
use crate::state::AppState;

#[derive(Debug, Deserialize)]
pub struct LoginBody {
    pub token: String,
}

/// GET /api/health (no auth)
pub async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "ok": true,
        "version": env!("CARGO_PKG_VERSION")
    }))
}

/// POST /api/auth/login
pub async fn login(
    State(state): State<AppState>,
    payload: Result<Json<LoginBody>, axum::extract::rejection::JsonRejection>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let body = parse_json(payload)?;
    let valid = state
        .admin
        .verify_admin_token(&body.token)
        .await
        .map_err(|err| {
            tracing::error!(error = %err, "failed to verify admin token");
            ApiError::internal("failed to verify admin token")
        })?;
    if !valid {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_admin_token",
            "invalid admin token",
        ));
    }
    Ok(Json(json!({"ok": true})))
}

/// POST /api/auth/logout (protected)
pub async fn logout() -> Json<serde_json::Value> {
    Json(json!({"ok": true}))
}

/// POST /api/auth/rotate-token (protected)
pub async fn rotate_token(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, ApiError> {
    let token = state.admin.rotate_admin_token().await?;
    Ok(Json(json!({"token": token})))
}
