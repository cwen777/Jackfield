use std::collections::HashMap;

use axum::extract::{Path, Query, State};
use axum::Json;
use relay_core::admin::logs::LogsQuery;
use relay_core::domain::{RequestOutcome, RequestRecord, RetryAttempt, UsageSource};
use serde::Serialize;

use crate::error::ApiError;
use crate::state::AppState;

#[derive(Debug, Serialize)]
pub struct LogItemDto {
    pub id: String,
    pub seq: i64,
    pub virtual_key_id: Option<String>,
    pub virtual_key_name: Option<String>,
    pub provider_id: Option<String>,
    pub provider_name: Option<String>,
    pub model_id: Option<String>,
    pub public_model: Option<String>,
    pub upstream_model: Option<String>,
    pub endpoint: String,
    pub stream: bool,
    pub started_at: i64,
    pub finished_at: Option<i64>,
    pub total_latency_ms: Option<i64>,
    pub upstream_headers_ms: Option<i64>,
    pub ttft_ms: Option<i64>,
    pub retry_count: i64,
    pub http_status: Option<u16>,
    pub upstream_status: Option<u16>,
    pub outcome: RequestOutcome,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub reasoning_tokens: u64,
    pub usage_estimated: bool,
    pub usage_source: UsageSource,
    pub retry_chain_count: usize,
    pub cache_hit_rate: Option<f64>,
    pub output_tps: Option<f64>,
}

impl From<&RequestRecord> for LogItemDto {
    fn from(record: &RequestRecord) -> Self {
        let input_tokens = record.usage.input_tokens;
        let output_tokens = record.usage.output_tokens;
        let cache_hit_rate = if input_tokens == 0 {
            None
        } else {
            Some((record.usage.cache_read_tokens as f64 / input_tokens as f64).clamp(0.0, 1.0))
        };
        let output_tps = if output_tokens == 0 {
            None
        } else {
            match record.total_latency_ms {
                Some(total) if total > 0 => {
                    let decode_ms = if record.stream {
                        match record.ttft_ms {
                            Some(ttft) if total - ttft > 0 => total - ttft,
                            _ => total,
                        }
                    } else {
                        total
                    };
                    Some(output_tokens as f64 / (decode_ms as f64 / 1000.0))
                }
                _ => None,
            }
        };
        Self {
            id: record.id.clone(),
            seq: record.seq,
            virtual_key_id: record.virtual_key_id.clone(),
            virtual_key_name: record.virtual_key_name.clone(),
            provider_id: record.provider_id.clone(),
            provider_name: record.provider_name.clone(),
            model_id: record.model_id.clone(),
            public_model: record.public_model.clone(),
            upstream_model: record.upstream_model.clone(),
            endpoint: record.endpoint.clone(),
            stream: record.stream,
            started_at: record.started_at,
            finished_at: record.finished_at,
            total_latency_ms: record.total_latency_ms,
            upstream_headers_ms: record.upstream_headers_ms,
            ttft_ms: record.ttft_ms,
            retry_count: record.retry_count,
            http_status: record.http_status,
            upstream_status: record.upstream_status,
            outcome: record.outcome,
            error_code: record.error_code.clone(),
            error_message: record.error_message.clone(),
            input_tokens: record.usage.input_tokens,
            output_tokens: record.usage.output_tokens,
            cache_read_tokens: record.usage.cache_read_tokens,
            cache_write_tokens: record.usage.cache_write_tokens,
            reasoning_tokens: record.usage.reasoning_tokens,
            usage_estimated: record.usage.estimated,
            usage_source: record.usage_source,
            retry_chain_count: record.retry_chain.len(),
            cache_hit_rate,
            output_tps,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LogDetailDto {
    #[serde(flatten)]
    pub item: LogItemDto,
    pub retry_chain: Vec<RetryAttempt>,
}

impl From<RequestRecord> for LogDetailDto {
    fn from(record: RequestRecord) -> Self {
        let retry_chain = record.retry_chain.clone();
        Self {
            item: LogItemDto::from(&record),
            retry_chain,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct LogsResponse {
    pub items: Vec<LogItemDto>,
    pub next_before_seq: Option<i64>,
}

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

fn parse_bool_param(
    params: &HashMap<String, String>,
    name: &str,
) -> Result<Option<bool>, ApiError> {
    match params
        .get(name)
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    {
        None => Ok(None),
        Some("true") | Some("1") => Ok(Some(true)),
        Some("false") | Some("0") => Ok(Some(false)),
        Some(_) => Err(ApiError::validation(format!(
            "{name} must be true or false"
        ))),
    }
}

fn parse_limit(params: &HashMap<String, String>) -> Result<Option<usize>, ApiError> {
    let Some(raw) = params
        .get("limit")
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let parsed = raw
        .parse::<i64>()
        .map_err(|_| ApiError::validation("limit must be an integer"))?;
    if parsed < 1 {
        return Err(ApiError::validation("limit must be >= 1"));
    }
    let limit = usize::try_from(parsed.min(200)).unwrap_or(200);
    Ok(Some(limit))
}

/// GET /api/logs
pub async fn list_logs(
    State(state): State<AppState>,
    Query(params): Query<HashMap<String, String>>,
) -> Result<Json<LogsResponse>, ApiError> {
    let query = LogsQuery {
        limit: parse_limit(&params)?,
        before_seq: parse_i64_param(&params, "before_seq")?,
        after_seq: parse_i64_param(&params, "after_seq")?,
        outcome: params.get("outcome").cloned(),
        provider_id: params.get("provider_id").cloned(),
        model: params.get("model").cloned(),
        virtual_key_id: params.get("virtual_key_id").cloned(),
        status: parse_i64_param(&params, "status")?,
        error_code: params.get("error_code").cloned(),
        from_ms: parse_i64_param(&params, "from")?,
        to_ms: parse_i64_param(&params, "to")?,
        stream: parse_bool_param(&params, "stream")?,
    };
    let page = state.admin.list_logs(query).await?;
    Ok(Json(LogsResponse {
        items: page.items.iter().map(LogItemDto::from).collect(),
        next_before_seq: page.next_before_seq,
    }))
}

/// GET /api/logs/:id
pub async fn get_log(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<LogDetailDto>, ApiError> {
    let record = state.admin.get_log(&id).await?;
    Ok(Json(LogDetailDto::from(record)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use relay_core::domain::{RequestRecord, TokenUsage};

    fn record(
        stream: bool,
        input_tokens: u64,
        output_tokens: u64,
        cache_read_tokens: u64,
    ) -> RequestRecord {
        let mut record = RequestRecord::new("req-unit", 0);
        record.stream = stream;
        record.usage = TokenUsage {
            input_tokens,
            output_tokens,
            cache_read_tokens,
            ..TokenUsage::default()
        };
        record
    }

    fn assert_close(actual: Option<f64>, expected: f64) {
        let actual = actual.expect("expected Some value");
        assert!((actual - expected).abs() < 1e-9, "{actual} != {expected}");
    }

    #[test]
    fn stream_success_uses_decode_window_and_cache_ratio() {
        let mut record = record(true, 100, 30, 25);
        record.total_latency_ms = Some(2000);
        record.ttft_ms = Some(500);
        let dto = LogItemDto::from(&record);
        assert_close(dto.cache_hit_rate, 0.25);
        assert_close(dto.output_tps, 20.0);
    }

    #[test]
    fn non_stream_uses_total_latency() {
        let mut record = record(false, 50, 20, 0);
        record.total_latency_ms = Some(1000);
        record.ttft_ms = Some(1000);
        let dto = LogItemDto::from(&record);
        assert_close(dto.cache_hit_rate, 0.0);
        assert_close(dto.output_tps, 20.0);
    }

    #[test]
    fn missing_input_or_output_yields_none() {
        let mut no_input = record(false, 0, 10, 5);
        no_input.total_latency_ms = Some(1000);
        let dto = LogItemDto::from(&no_input);
        assert_eq!(dto.cache_hit_rate, None);
        assert_close(dto.output_tps, 10.0);

        let mut no_output = record(false, 10, 0, 5);
        no_output.total_latency_ms = Some(1000);
        let dto = LogItemDto::from(&no_output);
        assert_close(dto.cache_hit_rate, 0.5);
        assert_eq!(dto.output_tps, None);
    }

    #[test]
    fn stream_missing_or_nonpositive_window_falls_back_to_total() {
        let mut equal = record(true, 10, 40, 0);
        equal.total_latency_ms = Some(2000);
        equal.ttft_ms = Some(2000);
        assert_close(LogItemDto::from(&equal).output_tps, 20.0);

        let mut past = record(true, 10, 40, 0);
        past.total_latency_ms = Some(2000);
        past.ttft_ms = Some(2500);
        assert_close(LogItemDto::from(&past).output_tps, 20.0);

        let mut missing = record(true, 10, 40, 0);
        missing.total_latency_ms = Some(2000);
        missing.ttft_ms = None;
        assert_close(LogItemDto::from(&missing).output_tps, 20.0);
    }

    #[test]
    fn zero_or_missing_total_latency_yields_none() {
        let mut zero = record(false, 10, 5, 0);
        zero.total_latency_ms = Some(0);
        let dto = LogItemDto::from(&zero);
        assert_close(dto.cache_hit_rate, 0.0);
        assert_eq!(dto.output_tps, None);

        let missing = record(true, 10, 5, 0);
        assert_eq!(LogItemDto::from(&missing).output_tps, None);
    }

    #[test]
    fn cache_ratio_is_clamped() {
        let dto = LogItemDto::from(&record(false, 10, 0, 20));
        assert_close(dto.cache_hit_rate, 1.0);
    }
}
