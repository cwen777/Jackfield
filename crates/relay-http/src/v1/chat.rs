use axum::body::{Body, Bytes};
use axum::extract::State;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Extension;
use relay_core::proxy::{ProxyReply, ProxyResponse, ProxyStream};

use crate::middleware::request_id::{PreserveErrorBody, RequestId};
use crate::state::AppState;

fn passthrough_response(resp: ProxyResponse) -> Response {
    let status = StatusCode::from_u16(resp.status).unwrap_or(StatusCode::BAD_GATEWAY);
    let mut response = Response::new(Body::from(resp.body));
    *response.status_mut() = status;
    let content_type = HeaderValue::from_str(&resp.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("application/json"));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    if status.is_client_error() || status.is_server_error() {
        response.extensions_mut().insert(PreserveErrorBody);
    }
    response
}

fn stream_response(stream: ProxyStream) -> Response {
    let status = StatusCode::from_u16(stream.status).unwrap_or(StatusCode::OK);
    let mut response = Response::new(Body::from_stream(stream.stream));
    *response.status_mut() = status;
    let content_type = HeaderValue::from_str(&stream.content_type)
        .unwrap_or_else(|_| HeaderValue::from_static("text/event-stream"));
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, content_type);
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-cache"));
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    response
}

pub async fn chat_completions(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let started_at = relay_core::now_ms();
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    match state
        .core
        .proxy()
        .execute_chat_reply(&request_id.0, started_at, authorization, &body)
        .await
    {
        Ok(ProxyReply::NonStream(resp)) => passthrough_response(resp),
        Ok(ProxyReply::Stream(stream)) => stream_response(stream),
        Err(err) => crate::v1::map_proxy_error(err).into_response(),
    }
}
