use std::collections::HashMap;

use rusqlite::{params, OptionalExtension, Row};

use super::{map_unique, now_ms, Result, Store};
use crate::domain::{RequestOutcome, RequestRecord, RetryAttempt, TokenUsage, UsageSource};

const PURGE_BATCH_LIMIT: usize = 5000;

const REQUEST_COLS: &str = "id, seq, virtual_key_id, virtual_key_name, provider_id, provider_name, model_id, public_model, upstream_model, endpoint, stream, started_at, finished_at, total_latency_ms, upstream_headers_ms, ttft_ms, retry_count, http_status, upstream_status, outcome, error_code, error_message, retry_chain, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, usage_estimated, usage_source";

#[derive(Debug, Clone)]
pub struct RequestQuery {
    pub limit: usize,
    pub before_seq: Option<i64>,
    pub after_seq: Option<i64>,
    pub outcome: Option<String>,
    pub provider_id: Option<String>,
    pub public_model: Option<String>,
    pub virtual_key_id: Option<String>,
    pub http_status: Option<i64>,
    pub error_code: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub stream: Option<bool>,
}

impl Default for RequestQuery {
    fn default() -> Self {
        Self {
            limit: 50,
            before_seq: None,
            after_seq: None,
            outcome: None,
            provider_id: None,
            public_model: None,
            virtual_key_id: None,
            http_status: None,
            error_code: None,
            from_ms: None,
            to_ms: None,
            stream: None,
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if out.len() < text.len() && out.chars().count() == max_chars {
        // truncated; keep as-is
    } else {
        out = text.to_string();
    }
    out
}

fn row_to_request(row: &Row<'_>) -> rusqlite::Result<RequestRecord> {
    let outcome_raw: String = row.get(19)?;
    let usage_source_raw: String = row.get(29)?;
    let retry_raw: Option<String> = row.get(22)?;
    let retry_chain: Vec<RetryAttempt> = retry_raw
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default();
    let estimated_flag = row.get::<_, i64>(28)? != 0;
    let usage_source = UsageSource::parse(&usage_source_raw).unwrap_or_default();
    let usage = TokenUsage {
        input_tokens: row.get::<_, i64>(23)?.max(0) as u64,
        output_tokens: row.get::<_, i64>(24)?.max(0) as u64,
        cache_read_tokens: row.get::<_, i64>(25)?.max(0) as u64,
        cache_write_tokens: row.get::<_, i64>(26)?.max(0) as u64,
        reasoning_tokens: row.get::<_, i64>(27)?.max(0) as u64,
        estimated: estimated_flag,
    };
    Ok(RequestRecord {
        id: row.get(0)?,
        seq: row.get(1)?,
        virtual_key_id: row.get(2)?,
        virtual_key_name: row.get(3)?,
        provider_id: row.get(4)?,
        provider_name: row.get(5)?,
        model_id: row.get(6)?,
        public_model: row.get(7)?,
        upstream_model: row.get(8)?,
        endpoint: row.get(9)?,
        stream: row.get::<_, i64>(10)? != 0,
        started_at: row.get(11)?,
        finished_at: row.get(12)?,
        total_latency_ms: row.get(13)?,
        upstream_headers_ms: row.get(14)?,
        ttft_ms: row.get(15)?,
        retry_count: row.get(16)?,
        http_status: row.get::<_, Option<i64>>(17)?.map(|v| v as u16),
        upstream_status: row.get::<_, Option<i64>>(18)?.map(|v| v as u16),
        outcome: RequestOutcome::parse(&outcome_raw).unwrap_or(RequestOutcome::Error),
        error_code: row.get(20)?,
        error_message: row.get(21)?,
        retry_chain,
        usage,
        usage_source,
    })
}

fn bool_as_i64(value: bool) -> i64 {
    if value {
        1
    } else {
        0
    }
}

impl Store {
    /// Insert final request records and update usage_rollup in one transaction.
    ///
    /// Duplicate ids are ignored and do not touch the rollup (idempotent settle).
    pub async fn insert_request_batch(&self, records: Vec<RequestRecord>) -> Result<usize> {
        if records.is_empty() {
            return Ok(0);
        }
        self.write(move |conn| {
            let tx = conn.transaction()?;
            let mut next_seq: i64 = tx.query_row(
                "SELECT COALESCE(MAX(seq), 0) + 1 FROM requests",
                [],
                |row| row.get(0),
            )?;
            let mut inserted = 0usize;
            let mut vkey_touches: HashMap<&str, i64> = HashMap::new();
            for record in &records {
                if let Some(virtual_key_id) = record.virtual_key_id.as_deref() {
                    let at = record.finished_at.unwrap_or(record.started_at);
                    let entry = vkey_touches.entry(virtual_key_id).or_insert(at);
                    if at > *entry {
                        *entry = at;
                    }
                }
                let retry_json = serde_json::to_string(&record.retry_chain)?;
                let error_message = record
                    .error_message
                    .as_ref()
                    .map(|message| truncate_chars(message, 1024));
                let estimated = record.usage.estimated
                    || record.usage_source == UsageSource::Estimate;
                let changed = tx
                    .execute(
                        "INSERT INTO requests (id, seq, virtual_key_id, virtual_key_name, provider_id, provider_name, model_id, public_model, upstream_model, endpoint, stream, started_at, finished_at, total_latency_ms, upstream_headers_ms, ttft_ms, retry_count, http_status, upstream_status, outcome, error_code, error_message, retry_chain, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, usage_estimated, usage_source) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20, ?21, ?22, ?23, ?24, ?25, ?26, ?27, ?28, ?29, ?30) ON CONFLICT(id) DO NOTHING",
                        params![
                            record.id,
                            next_seq,
                            record.virtual_key_id,
                            record.virtual_key_name,
                            record.provider_id,
                            record.provider_name,
                            record.model_id,
                            record.public_model,
                            record.upstream_model,
                            record.endpoint,
                            bool_as_i64(record.stream),
                            record.started_at,
                            record.finished_at,
                            record.total_latency_ms,
                            record.upstream_headers_ms,
                            record.ttft_ms,
                            record.retry_count,
                            record.http_status.map(i64::from),
                            record.upstream_status.map(i64::from),
                            record.outcome.as_str(),
                            record.error_code,
                            error_message,
                            retry_json,
                            record.usage.input_tokens as i64,
                            record.usage.output_tokens as i64,
                            record.usage.cache_read_tokens as i64,
                            record.usage.cache_write_tokens as i64,
                            record.usage.reasoning_tokens as i64,
                            bool_as_i64(estimated),
                            record.usage_source.as_str()
                        ],
                    )
                    .map_err(|err| map_unique(err, "request id already exists"))?;
                if changed == 0 {
                    continue;
                }
                next_seq += 1;
                inserted += 1;

                let success = record.outcome == RequestOutcome::Success;
                let bucket_minute = record.started_at.div_euclid(60_000);
                let latency = record.total_latency_ms.unwrap_or(0);
                let ttft = record.ttft_ms.unwrap_or(0);
                let ttft_count = i64::from(record.ttft_ms.is_some());
                let headers = record.upstream_headers_ms.unwrap_or(0);
                let headers_count = i64::from(record.upstream_headers_ms.is_some());
                tx.execute(
                    "INSERT INTO usage_rollup (bucket_minute, provider_id, public_model, virtual_key_id, outcome, request_count, success_count, error_count, input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, reasoning_tokens, estimated_count, retry_total, latency_sum_ms, latency_max_ms, ttft_sum_ms, ttft_count, headers_sum_ms, headers_count) VALUES (?1, ?2, ?3, ?4, ?5, 1, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16, ?17, ?18, ?19) ON CONFLICT(bucket_minute, provider_id, public_model, virtual_key_id, outcome) DO UPDATE SET request_count = request_count + 1, success_count = success_count + excluded.success_count, error_count = error_count + excluded.error_count, input_tokens = input_tokens + excluded.input_tokens, output_tokens = output_tokens + excluded.output_tokens, cache_read_tokens = cache_read_tokens + excluded.cache_read_tokens, cache_write_tokens = cache_write_tokens + excluded.cache_write_tokens, reasoning_tokens = reasoning_tokens + excluded.reasoning_tokens, estimated_count = estimated_count + excluded.estimated_count, retry_total = retry_total + excluded.retry_total, latency_sum_ms = latency_sum_ms + excluded.latency_sum_ms, latency_max_ms = MAX(latency_max_ms, excluded.latency_max_ms), ttft_sum_ms = ttft_sum_ms + excluded.ttft_sum_ms, ttft_count = ttft_count + excluded.ttft_count, headers_sum_ms = headers_sum_ms + excluded.headers_sum_ms, headers_count = headers_count + excluded.headers_count",
                    params![
                        bucket_minute,
                        record.provider_id.as_deref().unwrap_or(""),
                        record.public_model.as_deref().unwrap_or(""),
                        record.virtual_key_id.as_deref().unwrap_or(""),
                        record.outcome.as_str(),
                        i64::from(success),
                        i64::from(!success),
                        record.usage.input_tokens as i64,
                        record.usage.output_tokens as i64,
                        record.usage.cache_read_tokens as i64,
                        record.usage.cache_write_tokens as i64,
                        record.usage.reasoning_tokens as i64,
                        i64::from(estimated),
                        record.retry_count,
                        latency,
                        ttft,
                        ttft_count,
                        headers,
                        headers_count
                    ],
                )?;
            }
            for (virtual_key_id, at) in vkey_touches {
                tx.execute(
                    "UPDATE virtual_keys SET last_used_at = MAX(COALESCE(last_used_at, 0), ?2) WHERE id = ?1",
                    params![virtual_key_id, at],
                )?;
            }
            tx.commit()?;
            Ok(inserted)
        })
        .await
    }

    pub async fn list_requests(&self, query: RequestQuery) -> Result<Vec<RequestRecord>> {
        self.read(move |conn| {
            let mut sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE 1 = 1");
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            if let Some(before_seq) = query.before_seq {
                sql.push_str(" AND seq < ?");
                args.push(before_seq.into());
            }
            if let Some(after_seq) = query.after_seq {
                sql.push_str(" AND seq > ?");
                args.push(after_seq.into());
            }
            if let Some(outcome) = query.outcome {
                sql.push_str(" AND outcome = ?");
                args.push(outcome.into());
            }
            if let Some(provider_id) = query.provider_id {
                sql.push_str(" AND provider_id = ?");
                args.push(provider_id.into());
            }
            if let Some(public_model) = query.public_model {
                sql.push_str(" AND public_model = ?");
                args.push(public_model.into());
            }
            if let Some(virtual_key_id) = query.virtual_key_id {
                sql.push_str(" AND virtual_key_id = ?");
                args.push(virtual_key_id.into());
            }
            if let Some(http_status) = query.http_status {
                sql.push_str(" AND http_status = ?");
                args.push(http_status.into());
            }
            if let Some(error_code) = query.error_code {
                sql.push_str(" AND error_code = ?");
                args.push(error_code.into());
            }
            if let Some(from_ms) = query.from_ms {
                sql.push_str(" AND started_at >= ?");
                args.push(from_ms.into());
            }
            if let Some(to_ms) = query.to_ms {
                sql.push_str(" AND started_at <= ?");
                args.push(to_ms.into());
            }
            if let Some(stream) = query.stream {
                sql.push_str(" AND stream = ?");
                args.push(bool_as_i64(stream).into());
            }
            let limit = query.limit.clamp(1, 200) as i64;
            sql.push_str(" ORDER BY seq DESC LIMIT ?");
            args.push(limit.into());
            let mut stmt = conn.prepare(&sql)?;
            let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), row_to_request)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
        .await
    }

    pub async fn get_request(&self, id: &str) -> Result<Option<RequestRecord>> {
        let id = id.to_string();
        self.read(move |conn| {
            let sql = format!("SELECT {REQUEST_COLS} FROM requests WHERE id = ?1");
            Ok(conn
                .query_row(&sql, params![id], row_to_request)
                .optional()?)
        })
        .await
    }

    pub async fn count_requests(&self) -> Result<i64> {
        self.read(|conn| Ok(conn.query_row("SELECT COUNT(*) FROM requests", [], |row| row.get(0))?))
            .await
    }

    /// Delete request rows older than `retention_days` in batches of
    /// [`PURGE_BATCH_LIMIT`], leaving `usage_rollup` untouched.
    ///
    /// `retention_days <= 0` disables cleanup and deletes nothing.
    pub async fn purge_older_than(&self, retention_days: i64) -> Result<u64> {
        if retention_days <= 0 {
            return Ok(0);
        }
        let window_ms = retention_days.saturating_mul(86_400_000);
        let cutoff = now_ms().saturating_sub(window_ms);
        let mut deleted_total = 0u64;
        loop {
            let deleted = self
                .write(move |conn| {
                    let tx = conn.transaction()?;
                    let count = tx.execute(
                        "DELETE FROM requests WHERE id IN (SELECT id FROM requests WHERE started_at < ?1 LIMIT ?2)",
                        params![cutoff, PURGE_BATCH_LIMIT as i64],
                    )?;
                    tx.commit()?;
                    Ok(count as u64)
                })
                .await?;
            deleted_total += deleted;
            if deleted < PURGE_BATCH_LIMIT as u64 {
                break;
            }
        }
        Ok(deleted_total)
    }
}
