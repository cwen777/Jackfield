use axum::body::{to_bytes, Body};
use axum::extract::Request;
use axum::http::{header, HeaderName, HeaderValue, StatusCode};
use axum::middleware::Next;
use axum::response::Response;
use serde_json::{json, Value};
use uuid::Uuid;

const MAX_REQUEST_ID_LEN: usize = 64;
const MAX_ERROR_BODY_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Response marker: do not rewrite an error-status body as a relay envelope.
/// Used for raw upstream 4xx passthrough responses.
#[derive(Debug, Clone, Copy)]
pub struct PreserveErrorBody;

pub fn is_valid_request_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= MAX_REQUEST_ID_LEN
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
}

fn error_type_for_status(status: StatusCode) -> &'static str {
    match status.as_u16() {
        409 => "conflict_error",
        429 => "rate_limit_error",
        500..=599 => "server_error",
        _ => "invalid_request_error",
    }
}

fn default_code_for_status(status: StatusCode) -> &'static str {
    match status.as_u16() {
        400 | 422 => "validation_error",
        404 => "not_found",
        405 => "method_not_allowed",
        409 => "conflict",
        413 => "payload_too_large",
        429 => "rate_limit_error",
        500..=599 => "internal_error",
        _ => "http_error",
    }
}

fn set_request_id_header(response: &mut Response, id: &str) {
    if let Ok(value) = HeaderValue::from_str(id) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-request-id"), value);
    }
}

async fn finalize_response(mut response: Response, id: &str) -> Response {
    if response.extensions().get::<PreserveErrorBody>().is_some() {
        set_request_id_header(&mut response, id);
        return response;
    }
    let status = response.status();
    let (mut parts, body) = response.into_parts();
    if status.is_client_error() || status.is_server_error() {
        let bytes = to_bytes(body, MAX_ERROR_BODY_BYTES)
            .await
            .unwrap_or_default();
        let parsed = serde_json::from_slice::<Value>(&bytes).ok();
        let is_envelope = parsed
            .as_ref()
            .and_then(|value| value.get("error"))
            .is_some_and(Value::is_object);
        let value = if let (true, Some(mut value)) = (is_envelope, parsed) {
            if let Some(error) = value.get_mut("error").and_then(Value::as_object_mut) {
                error.insert("request_id".to_string(), Value::String(id.to_string()));
                if !error.contains_key("type") {
                    error.insert(
                        "type".to_string(),
                        Value::String(error_type_for_status(status).to_string()),
                    );
                }
                if !error.contains_key("code") {
                    error.insert(
                        "code".to_string(),
                        Value::String(default_code_for_status(status).to_string()),
                    );
                }
                if !error.contains_key("message") {
                    error.insert(
                        "message".to_string(),
                        Value::String(status.canonical_reason().unwrap_or("error").to_string()),
                    );
                }
            }
            value
        } else {
            let message = if bytes.is_empty() {
                status.canonical_reason().unwrap_or("error").to_string()
            } else {
                String::from_utf8_lossy(&bytes).to_string()
            };
            json!({
                "error": {
                    "message": message,
                    "type": error_type_for_status(status),
                    "code": default_code_for_status(status),
                    "request_id": id
                }
            })
        };
        let new_body = Body::from(value.to_string());
        parts.headers.remove(header::CONTENT_LENGTH);
        parts.headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        let mut rebuilt = Response::from_parts(parts, new_body);
        set_request_id_header(&mut rebuilt, id);
        return rebuilt;
    }
    let mut rebuilt = Response::from_parts(parts, body);
    set_request_id_header(&mut rebuilt, id);
    rebuilt
}

/// Generate or propagate X-Request-Id, store it in request extensions, and
/// stamp it on the response header and any error envelope.
pub async fn request_id_middleware(mut req: Request, next: Next) -> Response {
    let id = req
        .headers()
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .filter(|value| is_valid_request_id(value))
        .map(str::to_string)
        .unwrap_or_else(|| Uuid::new_v4().to_string());
    req.extensions_mut().insert(RequestId(id.clone()));
    let response = next.run(req).await;
    finalize_response(response, &id).await
}
