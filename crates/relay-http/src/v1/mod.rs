//! Downstream OpenAI-compatible /v1 endpoints.

pub mod chat;
pub mod models;

use axum::http::StatusCode;

use crate::error::ApiError;

pub(crate) fn map_proxy_error(err: relay_core::proxy::ProxyError) -> ApiError {
    let status = StatusCode::from_u16(err.status).unwrap_or(StatusCode::BAD_GATEWAY);
    ApiError::new(status, err.code, err.message)
}
