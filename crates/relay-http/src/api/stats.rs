use std::collections::HashMap;

use axum::extract::{Query, State};
use axum::Json;
use relay_core::admin::stats::{BreakdownRow, OverviewPoint};

use crate::error::ApiError;
use crate::state::AppState;

fn parse_i64_param(params: &HashMap<String, String>, name: &str) -> Result<Option<i64>, ApiError> {
    match params
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        None => Ok(None),
        Some(raw) => raw
            .parse::<i64>()
            .map(Some)
            .map_err(|_| ApiError::validation(format!("{name} must be an integer"))),
    }
}

/// GET /api/stats/overview
pub async fn overview(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<OverviewPoint>>, ApiError> {
    let from = parse_i64_param(&params, "from")?;
    let to = parse_i64_param(&params, "to")?;
    let bucket = params
        .get("bucket")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .unwrap_or("1m");
    let points = state.admin.stats_overview(from, to, bucket).await?;
    Ok(Json(points))
}

/// GET /api/stats/breakdown
pub async fn breakdown(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<Vec<BreakdownRow>>, ApiError> {
    let from = parse_i64_param(&params, "from")?;
    let to = parse_i64_param(&params, "to")?;
    let group_by = params
        .get("group_by")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| ApiError::validation("group_by is required"))?;
    let rows = state.admin.stats_breakdown(from, to, group_by).await?;
    Ok(Json(rows))
}
