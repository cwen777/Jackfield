//! Aggregated usage statistics over the usage_rollup table.

use serde::{Deserialize, Serialize};

use super::{AdminError, AdminService};
use crate::store::rollups::{BreakdownAggregate, RollupDimension};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const MINUTE_MS: i64 = 60 * 1000;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct OverviewPoint {
    pub bucket_start_ms: i64,
    pub request_count: i64,
    pub success_count: i64,
    pub error_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_count: i64,
    pub retry_total: i64,
    pub latency_avg_ms: Option<f64>,
    pub latency_max_ms: i64,
    pub ttft_avg_ms: Option<f64>,
    pub headers_avg_ms: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BreakdownRow {
    pub key: String,
    pub label: String,
    pub request_count: i64,
    pub success_count: i64,
    pub error_count: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub reasoning_tokens: i64,
    pub estimated_count: i64,
    pub retry_total: i64,
    pub latency_sum_ms: i64,
    pub latency_max_ms: i64,
    pub latency_avg_ms: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupBy {
    Provider,
    Model,
    VirtualKey,
    Outcome,
    ErrorCode,
}

impl GroupBy {
    pub fn parse(value: &str) -> Result<Self, AdminError> {
        match value {
            "provider" => Ok(Self::Provider),
            "model" => Ok(Self::Model),
            "virtual_key" => Ok(Self::VirtualKey),
            "outcome" => Ok(Self::Outcome),
            "error_code" => Ok(Self::ErrorCode),
            _ => Err(AdminError::Validation(
                "group_by must be one of provider, model, virtual_key, outcome, error_code"
                    .to_string(),
            )),
        }
    }
}

pub fn parse_bucket_minutes(bucket: &str) -> Result<i64, AdminError> {
    match bucket {
        "1m" => Ok(1),
        "5m" => Ok(5),
        "15m" => Ok(15),
        "1h" => Ok(60),
        "1d" => Ok(1440),
        _ => Err(AdminError::Validation(
            "bucket must be one of 1m, 5m, 15m, 1h, 1d".to_string(),
        )),
    }
}

fn resolve_range(from: Option<i64>, to: Option<i64>) -> Result<(i64, i64), AdminError> {
    let now = crate::now_ms();
    let to = to.unwrap_or(now);
    let from = from.unwrap_or(to - DAY_MS);
    if from > to {
        return Err(AdminError::Validation(
            "from must be less than or equal to to".to_string(),
        ));
    }
    Ok((from, to))
}

fn avg(sum: i64, count: i64) -> Option<f64> {
    if count > 0 {
        Some(sum as f64 / count as f64)
    } else {
        None
    }
}

impl AdminService {
    /// Time-bucketed overview aggregated from usage_rollup.
    pub async fn stats_overview(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        bucket: &str,
    ) -> Result<Vec<OverviewPoint>, AdminError> {
        let bucket_minutes = parse_bucket_minutes(bucket)?;
        let (from_ms, to_ms) = resolve_range(from, to)?;
        let from_minute = from_ms.div_euclid(MINUTE_MS);
        let to_minute = to_ms.div_euclid(MINUTE_MS);
        let rows = self
            .core
            .store()
            .stats_overview(bucket_minutes, from_minute, to_minute)
            .await?;
        let bucket_ms = bucket_minutes * MINUTE_MS;
        Ok(rows
            .into_iter()
            .map(|row| OverviewPoint {
                bucket_start_ms: row.bucket_group * bucket_ms,
                request_count: row.request_count,
                success_count: row.success_count,
                error_count: row.error_count,
                input_tokens: row.input_tokens,
                output_tokens: row.output_tokens,
                cache_read_tokens: row.cache_read_tokens,
                cache_write_tokens: row.cache_write_tokens,
                reasoning_tokens: row.reasoning_tokens,
                estimated_count: row.estimated_count,
                retry_total: row.retry_total,
                latency_avg_ms: avg(row.latency_sum_ms, row.request_count),
                latency_max_ms: row.latency_max_ms,
                ttft_avg_ms: avg(row.ttft_sum_ms, row.ttft_count),
                headers_avg_ms: avg(row.headers_sum_ms, row.headers_count),
            })
            .collect())
    }

    /// Grouped aggregate over the selected dimension.
    pub async fn stats_breakdown(
        &self,
        from: Option<i64>,
        to: Option<i64>,
        group_by: &str,
    ) -> Result<Vec<BreakdownRow>, AdminError> {
        let group = GroupBy::parse(group_by)?;
        let (from_ms, to_ms) = resolve_range(from, to)?;
        let aggregates = match group {
            GroupBy::Provider => {
                self.core
                    .store()
                    .stats_breakdown(
                        RollupDimension::Provider,
                        from_ms.div_euclid(MINUTE_MS),
                        to_ms.div_euclid(MINUTE_MS),
                    )
                    .await?
            }
            GroupBy::Model => {
                self.core
                    .store()
                    .stats_breakdown(
                        RollupDimension::Model,
                        from_ms.div_euclid(MINUTE_MS),
                        to_ms.div_euclid(MINUTE_MS),
                    )
                    .await?
            }
            GroupBy::VirtualKey => {
                self.core
                    .store()
                    .stats_breakdown(
                        RollupDimension::VirtualKey,
                        from_ms.div_euclid(MINUTE_MS),
                        to_ms.div_euclid(MINUTE_MS),
                    )
                    .await?
            }
            GroupBy::Outcome => {
                self.core
                    .store()
                    .stats_breakdown(
                        RollupDimension::Outcome,
                        from_ms.div_euclid(MINUTE_MS),
                        to_ms.div_euclid(MINUTE_MS),
                    )
                    .await?
            }
            GroupBy::ErrorCode => {
                self.core
                    .store()
                    .breakdown_by_error_code(from_ms, to_ms)
                    .await?
            }
        };
        let snapshot = self.core.config();
        Ok(aggregates
            .into_iter()
            .map(|mut aggregate| {
                let label = match group {
                    GroupBy::Provider => snapshot
                        .providers
                        .get(&aggregate.key)
                        .map(|provider| provider.name.clone())
                        .unwrap_or_else(|| aggregate.key.clone()),
                    GroupBy::VirtualKey => snapshot
                        .virtual_keys
                        .values()
                        .find(|vkey| vkey.id == aggregate.key)
                        .map(|vkey| vkey.name.clone())
                        .unwrap_or_else(|| aggregate.key.clone()),
                    GroupBy::Model => match aggregate.provider_id.clone() {
                        Some(provider_id) => {
                            let provider_name = snapshot
                                .providers
                                .get(&provider_id)
                                .map(|provider| provider.name.clone())
                                .unwrap_or_else(|| provider_id.clone());
                            let qualified = format!("{provider_name}/{}", aggregate.key);
                            aggregate.key = qualified.clone();
                            qualified
                        }
                        None => aggregate.key.clone(),
                    },
                    GroupBy::Outcome | GroupBy::ErrorCode => aggregate.key.clone(),
                };
                breakdown_row(aggregate, label)
            })
            .collect())
    }
}

fn breakdown_row(aggregate: BreakdownAggregate, label: String) -> BreakdownRow {
    let latency_avg_ms = avg(aggregate.latency_sum_ms, aggregate.request_count);
    BreakdownRow {
        key: aggregate.key,
        label,
        request_count: aggregate.request_count,
        success_count: aggregate.success_count,
        error_count: aggregate.error_count,
        input_tokens: aggregate.input_tokens,
        output_tokens: aggregate.output_tokens,
        cache_read_tokens: aggregate.cache_read_tokens,
        cache_write_tokens: aggregate.cache_write_tokens,
        reasoning_tokens: aggregate.reasoning_tokens,
        estimated_count: aggregate.estimated_count,
        retry_total: aggregate.retry_total,
        latency_sum_ms: aggregate.latency_sum_ms,
        latency_max_ms: aggregate.latency_max_ms,
        latency_avg_ms,
    }
}
