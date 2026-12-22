use axum::extract::rejection::JsonRejection;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use relay_core::admin::AdminError;
use serde::de::DeserializeOwned;
use serde_json::json;

#[derive(Debug, Clone)]
pub struct ApiError {
    pub status: StatusCode,
    pub code: String,
    pub message: String,
}

impl ApiError {
    pub fn new(status: StatusCode, code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            message: message.into(),
        }
    }

    pub fn validation(message: impl Into<String>) -> Self {
        Self::new(StatusCode::BAD_REQUEST, "validation_error", message)
    }

    pub fn not_found(message: impl Into<String>) -> Self {
        Self::new(StatusCode::NOT_FOUND, "not_found", message)
    }

    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(StatusCode::INTERNAL_SERVER_ERROR, "internal_error", message)
    }

    pub fn error_type(&self) -> &'static str {
        match self.status.as_u16() {
            409 => "conflict_error",
            429 => "rate_limit_error",
            500..=599 => "server_error",
            _ => "invalid_request_error",
        }
    }

    pub fn error_body(&self) -> serde_json::Value {
        json!({
            "error": {
                "message": self.message,
                "type": self.error_type(),
                "code": self.code,
                "request_id": ""
            }
        })
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        (self.status, Json(self.error_body())).into_response()
    }
}

impl From<AdminError> for ApiError {
    fn from(err: AdminError) -> Self {
        match err {
            AdminError::Validation(message) => {
                Self::new(StatusCode::BAD_REQUEST, "validation_error", message)
            }
            AdminError::Unprocessable(message) => Self::new(
                StatusCode::UNPROCESSABLE_ENTITY,
                "validation_error",
                message,
            ),
            AdminError::NotFound(message) => Self::new(StatusCode::NOT_FOUND, "not_found", message),
            AdminError::Conflict(message) => Self::new(StatusCode::CONFLICT, "conflict", message),
            AdminError::Unauthorized(message) => {
                Self::new(StatusCode::UNAUTHORIZED, "invalid_admin_token", message)
            }
            AdminError::Upstream(message) => {
                Self::new(StatusCode::BAD_GATEWAY, "upstream_error", message)
            }
            AdminError::Secret(err) => {
                tracing::error!(error = %err, "secret operation failed");
                Self::internal("secret operation failed")
            }
            AdminError::Io(err) => {
                tracing::error!(error = %err, "io operation failed");
                Self::internal("storage operation failed")
            }
            AdminError::Store(err) => {
                tracing::error!(error = %err, "store operation failed");
                Self::internal("storage operation failed")
            }
        }
    }
}

pub fn map_json_rejection(rejection: JsonRejection) -> ApiError {
    let status = rejection.status();
    let message = rejection.body_text();
    if status == StatusCode::PAYLOAD_TOO_LARGE {
        ApiError::new(status, "payload_too_large", message)
    } else {
        ApiError::new(StatusCode::BAD_REQUEST, "validation_error", message)
    }
}

/// Map an axum Json extractor result into a uniform validation error.
pub fn parse_json<T: DeserializeOwned>(
    payload: Result<Json<T>, JsonRejection>,
) -> Result<T, ApiError> {
    payload.map(|Json(value)| value).map_err(map_json_rejection)
}

/// Parse an optional JSON request body (empty body means defaults).
pub fn parse_optional_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<Option<T>, ApiError> {
    if bytes.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(None);
    }
    serde_json::from_slice(bytes)
        .map(Some)
        .map_err(|err| ApiError::validation(format!("invalid JSON body: {err}")))
}
