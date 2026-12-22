use axum::extract::{Query, State};
use axum::Json;
use relay_core::clash::ClashStatus;
use serde::Deserialize;

use crate::state::AppState;

#[derive(Debug, Default, Deserialize)]
pub struct ClashQuery {
    #[serde(default)]
    pub refresh: bool,
}

/// GET /api/network/clash
pub async fn clash_status(
    State(state): State<AppState>,
    Query(query): Query<ClashQuery>,
) -> Json<ClashStatus> {
    Json(state.core.clash_status(query.refresh).await)
}
