use axum::extract::State;
use axum::http::{header, HeaderMap};
use axum::Extension;
use axum::Json;
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::middleware::request_id::RequestId;
use crate::state::AppState;

fn joined_modalities(modalities: Option<&Value>) -> Option<String> {
    let items = modalities?.as_array()?;
    let parts: Vec<&str> = items.iter().filter_map(Value::as_str).collect();
    if parts.is_empty() {
        None
    } else {
        Some(parts.join("+"))
    }
}

fn modality_array(modalities: Option<&Value>) -> Value {
    match modalities {
        Some(value @ Value::Array(_)) => value.clone(),
        _ => Value::Null,
    }
}

pub async fn list_models(
    State(state): State<AppState>,
    Extension(request_id): Extension<RequestId>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let started_at = relay_core::now_ms();
    let authorization = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());
    let models = state
        .core
        .proxy()
        .list_models(&request_id.0, started_at, authorization)
        .await
        .map_err(crate::v1::map_proxy_error)?;
    let data: Vec<Value> = models
        .into_iter()
        .map(|model| {
            let modality = match (
                joined_modalities(model.input_modalities.as_ref()),
                joined_modalities(model.output_modalities.as_ref()),
            ) {
                (Some(input), Some(output)) => Value::String(format!("{input}->{output}")),
                _ => Value::Null,
            };
            let architecture = json!({
                "modality": modality,
                "input_modalities": modality_array(model.input_modalities.as_ref()),
                "output_modalities": modality_array(model.output_modalities.as_ref())
            });
            json!({
                "id": model.id,
                "object": "model",
                "created": 0,
                "owned_by": model.provider_name,
                "provider": model.provider_name,
                "public_name": model.public_name,
                "context_window": model.context_window,
                "max_output_tokens": model.max_output_tokens,
                "input_modalities": model.input_modalities,
                "output_modalities": model.output_modalities,
                "name": model.public_name,
                "context_length": model.context_window,
                "max_completion_tokens": model.max_output_tokens,
                "top_provider": {
                    "context_length": model.context_window,
                    "max_completion_tokens": model.max_output_tokens,
                    "is_moderated": false
                },
                "architecture": architecture,
                "limit": {
                    "context": model.context_window,
                    "output": model.max_output_tokens
                }
            })
        })
        .collect();
    Ok(Json(json!({"object": "list", "data": data})))
}
