use std::time::Duration;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::config::DEFAULT_LOG_RETENTION_DAYS;
use crate::store::{Result, Store};

/// Settings key holding the request-log retention window in days.
pub const RETENTION_SETTING_KEY: &str = "log.retention_days";

#[derive(Debug, Clone)]
pub struct RetentionCfg {
    pub initial_delay: Duration,
    pub interval: Duration,
}

impl Default for RetentionCfg {
    fn default() -> Self {
        Self {
            initial_delay: Duration::from_secs(60),
            interval: Duration::from_secs(24 * 60 * 60),
        }
    }
}

/// Read the configured retention window, falling back to the 90-day default.
pub async fn configured_retention_days(store: &Store) -> Result<i64> {
    let value = store.get_setting(RETENTION_SETTING_KEY).await?;
    Ok(value
        .and_then(|value| value.as_i64())
        .unwrap_or(DEFAULT_LOG_RETENTION_DAYS))
}

/// Run one cleanup pass using the current `log.retention_days` setting.
pub async fn run_once(store: &Store) -> Result<u64> {
    let days = configured_retention_days(store).await?;
    if days <= 0 {
        tracing::debug!("request retention cleanup is disabled");
        return Ok(0);
    }
    let deleted = store.purge_older_than(days).await?;
    if deleted > 0 {
        tracing::info!(retention_days = days, deleted, "purged old request logs");
    }
    Ok(deleted)
}

/// Spawn the daily retention task. It runs once after `initial_delay`, then
/// every `interval`, and exits when `shutdown` is cancelled.
pub fn spawn(store: Store, cfg: RetentionCfg, shutdown: CancellationToken) -> JoinHandle<()> {
    tokio::spawn(async move {
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(cfg.initial_delay) => {}
        }
        loop {
            if let Err(err) = run_once(&store).await {
                tracing::warn!(error = %err, "request retention cleanup failed");
            }
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = tokio::time::sleep(cfg.interval) => {}
            }
        }
    })
}
