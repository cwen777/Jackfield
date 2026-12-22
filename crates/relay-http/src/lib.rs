//! HTTP layer for API Relay: axum 0.8 router, middleware, /v1 and /api handlers.

pub mod api;
pub mod error;
pub mod middleware;
pub mod state;
pub mod v1;

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::http::{header, HeaderName, HeaderValue, Method, StatusCode};
use axum::middleware::{from_fn, from_fn_with_state};
use axum::routing::{get, patch, post, put};
use axum::Router;
use relay_core::RelayCore;
use tokio::net::TcpListener;
use tokio_util::sync::CancellationToken;
use tower_http::cors::{AllowOrigin, CorsLayer};

use crate::error::ApiError;
use crate::middleware::access_log;
use crate::middleware::admin_auth::admin_auth;
use crate::middleware::request_id::request_id_middleware;
use crate::state::{AppState, HttpCfg};

fn is_allowed_origin(origin: &HeaderValue, extra: &[String]) -> bool {
    let Ok(value) = origin.to_str() else {
        return false;
    };
    if value == "tauri://localhost"
        || value == "http://tauri.localhost"
        || value == "https://tauri.localhost"
    {
        return true;
    }
    if extra.iter().any(|allowed| allowed == value) {
        return true;
    }
    if value == "http://localhost" || value == "http://127.0.0.1" {
        return true;
    }
    for prefix in ["http://localhost:", "http://127.0.0.1:"] {
        if let Some(port) = value.strip_prefix(prefix) {
            if !port.is_empty() && port.bytes().all(|byte| byte.is_ascii_digit()) {
                return true;
            }
        }
    }
    false
}

fn cors_layer(cfg: &HttpCfg) -> CorsLayer {
    let extra = cfg.extra_allowed_origins.clone();
    CorsLayer::new()
        .allow_origin(AllowOrigin::predicate(move |origin, _| {
            is_allowed_origin(origin, &extra)
        }))
        .allow_methods([
            Method::GET,
            Method::POST,
            Method::PATCH,
            Method::PUT,
            Method::DELETE,
            Method::OPTIONS,
        ])
        .allow_headers([
            header::AUTHORIZATION,
            header::CONTENT_TYPE,
            HeaderName::from_static("x-admin-token"),
            HeaderName::from_static("x-request-id"),
        ])
        .expose_headers([HeaderName::from_static("x-request-id")])
}

async fn api_not_found() -> ApiError {
    ApiError::not_found("api route not found")
}

async fn api_method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed",
    )
}

async fn v1_not_found() -> ApiError {
    ApiError::not_found("v1 route not found")
}

async fn root_not_found() -> ApiError {
    ApiError::not_found("route not found")
}

async fn root_method_not_allowed() -> ApiError {
    ApiError::new(
        StatusCode::METHOD_NOT_ALLOWED,
        "method_not_allowed",
        "method not allowed",
    )
}

pub fn build_router(core: Arc<RelayCore>, cfg: HttpCfg) -> Router {
    let state = AppState::new(core);
    let protected = Router::new()
        .route("/auth/logout", post(api::auth::logout))
        .route("/auth/rotate-token", post(api::auth::rotate_token))
        .route(
            "/providers",
            get(api::providers::list_providers).post(api::providers::create_provider),
        )
        .route(
            "/providers/{id}",
            get(api::providers::get_provider)
                .patch(api::providers::update_provider)
                .delete(api::providers::delete_provider),
        )
        .route("/providers/{id}/test", post(api::providers::test_provider))
        .route("/providers/{id}/keys", post(api::providers::add_key))
        .route(
            "/providers/{id}/keys/{key_id}",
            patch(api::providers::update_key).delete(api::providers::delete_key),
        )
        .route(
            "/providers/{id}/keys/{key_id}/reset-cooldown",
            post(api::providers::reset_cooldown),
        )
        .route(
            "/providers/{id}/discover",
            post(api::providers::discover_models),
        )
        .route(
            "/models",
            get(api::models::list_models).post(api::models::create_model),
        )
        .route("/models/enrich", post(api::models::enrich_models))
        .route(
            "/models/{id}",
            get(api::models::get_model)
                .patch(api::models::update_model)
                .delete(api::models::delete_model),
        )
        .route(
            "/model-groups",
            get(api::groups::list_model_groups).post(api::groups::create_model_group),
        )
        .route(
            "/model-groups/{id}",
            get(api::groups::get_model_group)
                .patch(api::groups::update_model_group)
                .delete(api::groups::delete_model_group),
        )
        .route(
            "/virtual-keys",
            get(api::vkeys::list_virtual_keys).post(api::vkeys::create_virtual_key),
        )
        .route(
            "/virtual-keys/{id}",
            get(api::vkeys::get_virtual_key)
                .patch(api::vkeys::update_virtual_key)
                .delete(api::vkeys::delete_virtual_key),
        )
        .route(
            "/virtual-keys/{id}/models",
            put(api::vkeys::set_virtual_key_models),
        )
        .route(
            "/virtual-keys/{id}/key",
            get(api::vkeys::reveal_virtual_key),
        )
        .route(
            "/virtual-keys/{id}/rotate",
            post(api::vkeys::rotate_virtual_key),
        )
        .route("/logs", get(api::logs::list_logs))
        .route("/logs/{id}", get(api::logs::get_log))
        .route("/stats/overview", get(api::stats::overview))
        .route("/stats/breakdown", get(api::stats::breakdown))
        .route(
            "/settings",
            get(api::settings::get_settings).patch(api::settings::update_settings),
        )
        .route("/network/clash", get(api::network::clash_status))
        .route_layer(from_fn_with_state(state.clone(), admin_auth));

    let public = Router::new()
        .route("/health", get(api::auth::health))
        .route("/auth/login", post(api::auth::login));

    let api = Router::new()
        .merge(public)
        .merge(protected)
        .fallback(api_not_found)
        .method_not_allowed_fallback(api_method_not_allowed)
        .layer(cors_layer(&cfg));

    let v1 = Router::new()
        .route("/chat/completions", post(v1::chat::chat_completions))
        .route("/models", get(v1::models::list_models))
        .fallback(v1_not_found)
        .method_not_allowed_fallback(root_method_not_allowed);

    Router::new()
        .nest("/api", api)
        .nest("/v1", v1)
        .fallback(root_not_found)
        .method_not_allowed_fallback(root_method_not_allowed)
        .layer(DefaultBodyLimit::max(cfg.max_body_bytes))
        .layer(from_fn(access_log))
        .layer(from_fn(request_id_middleware))
        .with_state(state)
}

/// Run the axum server on the listener until the shutdown token is cancelled.
pub async fn serve(
    listener: TcpListener,
    router: Router,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
}
