use std::collections::HashSet;

use crate::config::{ModelRoute, RelayConfig};
use crate::secrets::sha256_hex;

/// Authenticated virtual key identity resolved from the hot snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VKeyIdentity {
    pub id: String,
    pub name: String,
    pub allowed_models: HashSet<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AuthError {
    Missing,
    Malformed,
    Unknown,
    Disabled,
    Expired,
}

impl AuthError {
    pub fn code(self) -> &'static str {
        "invalid_api_key"
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Missing => "Authorization header is missing",
            Self::Malformed => "Authorization header must be Bearer <virtual_key>",
            Self::Unknown => "virtual key is not recognized",
            Self::Disabled => "virtual key is disabled",
            Self::Expired => "virtual key is expired",
        }
    }

    pub fn status(self) -> u16 {
        401
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RouteError {
    ModelNotFound,
    ModelNotAllowed,
    AmbiguousModel {
        requested: String,
        candidates: Vec<String>,
    },
}

impl RouteError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::ModelNotFound => "model_not_found",
            Self::ModelNotAllowed => "model_not_allowed",
            Self::AmbiguousModel { .. } => "ambiguous_model",
        }
    }

    pub fn message(&self) -> String {
        match self {
            Self::ModelNotFound => "requested model does not exist or is disabled".to_string(),
            Self::ModelNotAllowed => {
                "requested model is not allowed for this virtual key".to_string()
            }
            Self::AmbiguousModel {
                requested,
                candidates,
            } => format!(
                "model '{requested}' is provided by multiple providers; use one of: {}",
                candidates.join(", ")
            ),
        }
    }

    pub fn status(&self) -> u16 {
        match self {
            Self::ModelNotFound => 404,
            Self::ModelNotAllowed => 403,
            Self::AmbiguousModel { .. } => 400,
        }
    }
}

/// Strictly parse an Authorization header value as `Bearer <token>`.
pub fn extract_bearer(header: Option<&str>) -> Result<&str, AuthError> {
    let value = header.ok_or(AuthError::Missing)?;
    let token = value.strip_prefix("Bearer ").ok_or(AuthError::Malformed)?;
    if token.is_empty()
        || token
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
    {
        return Err(AuthError::Malformed);
    }
    Ok(token)
}

/// Authenticate a virtual key bearer token against the snapshot.
pub fn authenticate_vkey(
    cfg: &RelayConfig,
    bearer: &str,
    now_ms: i64,
) -> Result<VKeyIdentity, AuthError> {
    if bearer.is_empty() {
        return Err(AuthError::Unknown);
    }
    let hash = sha256_hex(bearer);
    let vkey = cfg.virtual_keys.get(&hash).ok_or(AuthError::Unknown)?;
    if !vkey.enabled {
        return Err(AuthError::Disabled);
    }
    if let Some(expires_at) = vkey.expires_at {
        if expires_at <= now_ms {
            return Err(AuthError::Expired);
        }
    }
    Ok(VKeyIdentity {
        id: vkey.id.clone(),
        name: vkey.name.clone(),
        allowed_models: vkey.allowed_models.clone(),
    })
}

/// Resolve a requested model string to an active route.
///
/// 1. Exact qualified id `<provider_name>/<public_name>` wins when active.
/// 2. Otherwise the requested string is treated as a public name; exactly one
///    active route resolves, multiple active routes are ambiguous, none is 404.
pub fn resolve_route(cfg: &RelayConfig, requested: &str) -> Result<ModelRoute, RouteError> {
    if let Some(route) = cfg.models_by_qualified.get(requested) {
        if cfg.route_is_active(route) {
            return Ok(route.clone());
        }
    }
    let mut active: Vec<ModelRoute> = cfg
        .models_by_public
        .get(requested)
        .into_iter()
        .flatten()
        .filter(|route| cfg.route_is_active(route))
        .cloned()
        .collect();
    match active.len() {
        0 => Err(RouteError::ModelNotFound),
        1 => Ok(active.remove(0)),
        _ => {
            let mut candidates: Vec<String> = active
                .iter()
                .map(|route| format!("{}/{}", route.provider_name, route.public_name))
                .collect();
            candidates.sort();
            Err(RouteError::AmbiguousModel {
                requested: requested.to_string(),
                candidates,
            })
        }
    }
}

/// Resolve a requested model string and enforce the virtual key whitelist at
/// the catalog model row level before any upstream call is attempted.
pub fn resolve_model(
    cfg: &RelayConfig,
    vkey: &VKeyIdentity,
    requested: &str,
) -> Result<ModelRoute, RouteError> {
    let route = resolve_route(cfg, requested)?;
    if !vkey.allowed_models.contains(&route.model_id) {
        return Err(RouteError::ModelNotAllowed);
    }
    Ok(route)
}
