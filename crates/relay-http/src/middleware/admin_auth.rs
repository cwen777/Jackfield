use axum::extract::{Request, State};
use axum::http::header::AUTHORIZATION;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::Response;

use crate::error::ApiError;
use crate::state::AppState;

fn extract_admin_token(req: &Request) -> Option<String> {
    if let Some(value) = req
        .headers()
        .get("x-admin-token")
        .and_then(|value| value.to_str().ok())
    {
        let trimmed = value.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_string());
        }
    }
    let auth = req
        .headers()
        .get(AUTHORIZATION)
        .and_then(|value| value.to_str().ok())?;
    let token = auth.trim().strip_prefix("Bearer ")?;
    let token = token.trim();
    if token.is_empty() {
        None
    } else {
        Some(token.to_string())
    }
}

pub async fn admin_auth(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, ApiError> {
    let Some(token) = extract_admin_token(&req) else {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "invalid_admin_token",
            "admin token is missing",
        ));
    };
    let valid = state
        .admin
        .verify_admin_token(&token)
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
    Ok(next.run(req).await)
}
