//! Request log queries exposed through the admin service.

use super::{AdminError, AdminService};
use crate::domain::{RequestOutcome, RequestRecord};
use crate::store::requests::RequestQuery;

#[derive(Debug, Clone, Default)]
pub struct LogsQuery {
    pub limit: Option<usize>,
    pub before_seq: Option<i64>,
    pub after_seq: Option<i64>,
    pub outcome: Option<String>,
    pub provider_id: Option<String>,
    pub model: Option<String>,
    pub virtual_key_id: Option<String>,
    pub status: Option<i64>,
    pub error_code: Option<String>,
    pub from_ms: Option<i64>,
    pub to_ms: Option<i64>,
    pub stream: Option<bool>,
}

#[derive(Debug, Clone)]
pub struct LogsPage {
    pub items: Vec<RequestRecord>,
    pub next_before_seq: Option<i64>,
}

impl AdminService {
    /// Query request logs with seq keyset pagination (newest first).
    pub async fn list_logs(&self, query: LogsQuery) -> Result<LogsPage, AdminError> {
        if let Some(outcome) = query.outcome.as_deref() {
            if RequestOutcome::parse(outcome).is_none() {
                return Err(AdminError::Validation(
                    "outcome must be one of success, error, client_abort, timeout, cancelled_shutdown, in_progress".to_string(),
                ));
            }
        }
        let limit = query.limit.unwrap_or(50).clamp(1, 200);
        let store_query = RequestQuery {
            limit,
            before_seq: query.before_seq,
            after_seq: query.after_seq,
            outcome: query.outcome,
            provider_id: query.provider_id,
            public_model: query.model,
            virtual_key_id: query.virtual_key_id,
            http_status: query.status,
            error_code: query.error_code,
            from_ms: query.from_ms,
            to_ms: query.to_ms,
            stream: query.stream,
        };
        let items = self.core.store().list_requests(store_query).await?;
        let next_before_seq = if items.len() == limit {
            items.last().map(|item| item.seq)
        } else {
            None
        };
        Ok(LogsPage {
            items,
            next_before_seq,
        })
    }

    /// Fetch one request log row including its full retry chain.
    pub async fn get_log(&self, id: &str) -> Result<RequestRecord, AdminError> {
        self.core
            .store()
            .get_request(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("request {id} not found")))
    }
}
