use rusqlite::params;
use serde::{Deserialize, Serialize};

use super::{Result, Store};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RollupBucketRow {
    pub bucket_group: i64,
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
    pub ttft_sum_ms: i64,
    pub ttft_count: i64,
    pub headers_sum_ms: i64,
    pub headers_count: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollupDimension {
    Provider,
    Model,
    VirtualKey,
    Outcome,
}

impl RollupDimension {
    pub fn column(self) -> &'static str {
        match self {
            Self::Provider => "provider_id",
            Self::Model => "public_model",
            Self::VirtualKey => "virtual_key_id",
            Self::Outcome => "outcome",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BreakdownAggregate {
    pub key: String,
    /// Set for the model dimension so identical public names across providers stay separate.
    pub provider_id: Option<String>,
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
}

/// Totals that must match between the rollup table and raw requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct UsageTotals {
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
    pub ttft_sum_ms: i64,
    pub headers_sum_ms: i64,
}

impl Store {
    pub async fn rollup_totals(&self) -> Result<UsageTotals> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT COALESCE(SUM(request_count),0), COALESCE(SUM(success_count),0), COALESCE(SUM(error_count),0), COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(estimated_count),0), COALESCE(SUM(retry_total),0), COALESCE(SUM(latency_sum_ms),0), COALESCE(SUM(ttft_sum_ms),0), COALESCE(SUM(headers_sum_ms),0) FROM usage_rollup",
                [],
                |row| {
                    Ok(UsageTotals {
                        request_count: row.get(0)?,
                        success_count: row.get(1)?,
                        error_count: row.get(2)?,
                        input_tokens: row.get(3)?,
                        output_tokens: row.get(4)?,
                        cache_read_tokens: row.get(5)?,
                        cache_write_tokens: row.get(6)?,
                        reasoning_tokens: row.get(7)?,
                        estimated_count: row.get(8)?,
                        retry_total: row.get(9)?,
                        latency_sum_ms: row.get(10)?,
                        ttft_sum_ms: row.get(11)?,
                        headers_sum_ms: row.get(12)?,
                    })
                },
            )?)
        })
        .await
    }

    /// Aggregate usage_rollup buckets grouped by `bucket_minutes`.
    pub async fn stats_overview(
        &self,
        bucket_minutes: i64,
        from_minute: i64,
        to_minute: i64,
    ) -> Result<Vec<RollupBucketRow>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT bucket_minute / ?1 AS bucket_group, \
                 COALESCE(SUM(request_count),0), COALESCE(SUM(success_count),0), COALESCE(SUM(error_count),0), \
                 COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0), \
                 COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(estimated_count),0), \
                 COALESCE(SUM(retry_total),0), COALESCE(SUM(latency_sum_ms),0), COALESCE(MAX(latency_max_ms),0), \
                 COALESCE(SUM(ttft_sum_ms),0), COALESCE(SUM(ttft_count),0), COALESCE(SUM(headers_sum_ms),0), COALESCE(SUM(headers_count),0) \
                 FROM usage_rollup WHERE bucket_minute >= ?2 AND bucket_minute <= ?3 \
                 GROUP BY bucket_group ORDER BY bucket_group ASC",
            )?;
            let rows = stmt.query_map(params![bucket_minutes, from_minute, to_minute], |row| {
                Ok(RollupBucketRow {
                    bucket_group: row.get(0)?,
                    request_count: row.get(1)?,
                    success_count: row.get(2)?,
                    error_count: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_write_tokens: row.get(7)?,
                    reasoning_tokens: row.get(8)?,
                    estimated_count: row.get(9)?,
                    retry_total: row.get(10)?,
                    latency_sum_ms: row.get(11)?,
                    latency_max_ms: row.get(12)?,
                    ttft_sum_ms: row.get(13)?,
                    ttft_count: row.get(14)?,
                    headers_sum_ms: row.get(15)?,
                    headers_count: row.get(16)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Aggregate usage_rollup grouped by a whitelisted dimension column.
    pub async fn stats_breakdown(
        &self,
        dimension: RollupDimension,
        from_minute: i64,
        to_minute: i64,
    ) -> Result<Vec<BreakdownAggregate>> {
        let column = dimension.column();
        let (key_expr, provider_expr, group_by) = match dimension {
            RollupDimension::Model => ("public_model", "provider_id", "provider_id, public_model"),
            _ => (column, "NULL", column),
        };
        self.read(move |conn| {
            let sql = format!(
                "SELECT {key_expr} AS group_key, \
                 COALESCE(SUM(request_count),0), COALESCE(SUM(success_count),0), COALESCE(SUM(error_count),0), \
                 COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0), \
                 COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(estimated_count),0), \
                 COALESCE(SUM(retry_total),0), COALESCE(SUM(latency_sum_ms),0), COALESCE(MAX(latency_max_ms),0), \
                 {provider_expr} AS provider_id \
                 FROM usage_rollup WHERE bucket_minute >= ?1 AND bucket_minute <= ?2 \
                 GROUP BY {group_by} ORDER BY SUM(request_count) DESC, group_key ASC, provider_id ASC"
            );
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(params![from_minute, to_minute], |row| {
                Ok(BreakdownAggregate {
                    key: row.get(0)?,
                    provider_id: row.get(13)?,
                    request_count: row.get(1)?,
                    success_count: row.get(2)?,
                    error_count: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_write_tokens: row.get(7)?,
                    reasoning_tokens: row.get(8)?,
                    estimated_count: row.get(9)?,
                    retry_total: row.get(10)?,
                    latency_sum_ms: row.get(11)?,
                    latency_max_ms: row.get(12)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    /// Aggregate raw requests by error_code (not present in usage_rollup).
    pub async fn breakdown_by_error_code(
        &self,
        from_ms: i64,
        to_ms: i64,
    ) -> Result<Vec<BreakdownAggregate>> {
        self.read(move |conn| {
            let mut stmt = conn.prepare(
                "SELECT COALESCE(error_code, '') AS group_key, \
                 COUNT(*), \
                 COALESCE(SUM(CASE WHEN outcome = 'success' THEN 1 ELSE 0 END),0), \
                 COALESCE(SUM(CASE WHEN outcome = 'success' THEN 0 ELSE 1 END),0), \
                 COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0), \
                 COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(usage_estimated),0), \
                 COALESCE(SUM(retry_count),0), COALESCE(SUM(COALESCE(total_latency_ms,0)),0), COALESCE(MAX(COALESCE(total_latency_ms,0)),0), \
                 NULL AS provider_id \
                 FROM requests WHERE started_at >= ?1 AND started_at <= ?2 \
                 GROUP BY COALESCE(error_code, '') ORDER BY COUNT(*) DESC, group_key ASC",
            )?;
            let rows = stmt.query_map(params![from_ms, to_ms], |row| {
                Ok(BreakdownAggregate {
                    key: row.get(0)?,
                    provider_id: row.get(13)?,
                    request_count: row.get(1)?,
                    success_count: row.get(2)?,
                    error_count: row.get(3)?,
                    input_tokens: row.get(4)?,
                    output_tokens: row.get(5)?,
                    cache_read_tokens: row.get(6)?,
                    cache_write_tokens: row.get(7)?,
                    reasoning_tokens: row.get(8)?,
                    estimated_count: row.get(9)?,
                    retry_total: row.get(10)?,
                    latency_sum_ms: row.get(11)?,
                    latency_max_ms: row.get(12)?,
                })
            })?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn request_totals(&self) -> Result<UsageTotals> {
        self.read(|conn| {
            Ok(conn.query_row(
                "SELECT COUNT(*), COALESCE(SUM(CASE WHEN outcome = 'success' THEN 1 ELSE 0 END),0), COALESCE(SUM(CASE WHEN outcome = 'success' THEN 0 ELSE 1 END),0), COALESCE(SUM(input_tokens),0), COALESCE(SUM(output_tokens),0), COALESCE(SUM(cache_read_tokens),0), COALESCE(SUM(cache_write_tokens),0), COALESCE(SUM(reasoning_tokens),0), COALESCE(SUM(usage_estimated),0), COALESCE(SUM(retry_count),0), COALESCE(SUM(COALESCE(total_latency_ms,0)),0), COALESCE(SUM(COALESCE(ttft_ms,0)),0), COALESCE(SUM(COALESCE(upstream_headers_ms,0)),0) FROM requests",
                [],
                |row| {
                    Ok(UsageTotals {
                        request_count: row.get(0)?,
                        success_count: row.get(1)?,
                        error_count: row.get(2)?,
                        input_tokens: row.get(3)?,
                        output_tokens: row.get(4)?,
                        cache_read_tokens: row.get(5)?,
                        cache_write_tokens: row.get(6)?,
                        reasoning_tokens: row.get(7)?,
                        estimated_count: row.get(8)?,
                        retry_total: row.get(9)?,
                        latency_sum_ms: row.get(10)?,
                        ttft_sum_ms: row.get(11)?,
                        headers_sum_ms: row.get(12)?,
                    })
                },
            )?)
        })
        .await
    }
}
