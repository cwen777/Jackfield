//! Global and per-provider concurrency permits with a bounded wait queue.

use std::collections::HashMap;
use std::sync::{Arc, RwLock};
use std::time::Duration;

use tokio::sync::{OwnedSemaphorePermit, Semaphore};

use crate::config::RelayConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LimiterError {
    Busy,
}

#[derive(Debug)]
struct SemaphoreSlot {
    limit: usize,
    sem: Arc<Semaphore>,
}

impl SemaphoreSlot {
    fn new(limit: usize) -> Self {
        let limit = limit.max(1);
        Self {
            limit,
            sem: Arc::new(Semaphore::new(limit)),
        }
    }
}

/// Combined global + per-provider permit held for the whole request lifecycle.
#[derive(Debug)]
pub struct Permit {
    _global: OwnedSemaphorePermit,
    _provider: Option<OwnedSemaphorePermit>,
}

/// Global and per-provider semaphores driven by the hot config snapshot.
#[derive(Debug)]
pub struct Limiter {
    global: RwLock<SemaphoreSlot>,
    per_provider: RwLock<HashMap<String, SemaphoreSlot>>,
}

impl Limiter {
    pub fn new() -> Self {
        let default_limit =
            usize::try_from(crate::config::DEFAULT_MAX_CONCURRENCY.max(1)).unwrap_or(256);
        Self {
            global: RwLock::new(SemaphoreSlot::new(default_limit)),
            per_provider: RwLock::new(HashMap::new()),
        }
    }

    pub fn configure_global(&self, limit: usize) {
        let limit = limit.max(1);
        let mut guard = self
            .global
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.limit != limit {
            *guard = SemaphoreSlot::new(limit);
        }
    }

    pub fn configure_provider(&self, provider_id: &str, limit: Option<usize>) {
        let mut guard = self
            .per_provider
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match limit {
            Some(limit) => {
                let limit = limit.max(1);
                let replace = guard
                    .get(provider_id)
                    .is_none_or(|slot| slot.limit != limit);
                if replace {
                    guard.insert(provider_id.to_string(), SemaphoreSlot::new(limit));
                }
            }
            None => {
                guard.remove(provider_id);
            }
        }
    }

    /// Sync semaphore capacities with the current immutable config snapshot.
    pub fn configure_from_config(&self, cfg: &RelayConfig) {
        let global_limit = usize::try_from(cfg.settings.max_concurrency.max(1)).unwrap_or(256);
        self.configure_global(global_limit);
        let mut guard = self
            .per_provider
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.retain(|provider_id, _| {
            cfg.providers
                .get(provider_id)
                .is_some_and(|provider| provider.max_concurrency.is_some())
        });
        for (provider_id, provider) in &cfg.providers {
            let Some(raw_limit) = provider.max_concurrency else {
                continue;
            };
            let limit = usize::try_from(raw_limit.max(1)).unwrap_or(1);
            let replace = guard
                .get(provider_id)
                .is_none_or(|slot| slot.limit != limit);
            if replace {
                guard.insert(provider_id.clone(), SemaphoreSlot::new(limit));
            }
        }
    }

    /// Acquire the global permit then the provider permit (when configured),
    /// each waiting at most half of `queue_timeout_ms`.
    pub async fn acquire(
        &self,
        provider_id: &str,
        queue_timeout_ms: i64,
    ) -> Result<Permit, LimiterError> {
        let global_sem = {
            let guard = self
                .global
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.sem.clone()
        };
        let provider_sem = {
            let guard = self
                .per_provider
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.get(provider_id).map(|slot| slot.sem.clone())
        };
        let total_ms = u64::try_from(queue_timeout_ms.max(0)).unwrap_or(0);
        let step = Duration::from_millis(total_ms / 2);
        let global_permit = acquire_step(global_sem, step).await?;
        let provider_permit = match provider_sem {
            Some(sem) => Some(acquire_step(sem, step).await?),
            None => None,
        };
        Ok(Permit {
            _global: global_permit,
            _provider: provider_permit,
        })
    }
}

impl Default for Limiter {
    fn default() -> Self {
        Self::new()
    }
}

async fn acquire_step(
    sem: Arc<Semaphore>,
    limit: Duration,
) -> Result<OwnedSemaphorePermit, LimiterError> {
    match sem.clone().try_acquire_owned() {
        Ok(permit) => Ok(permit),
        Err(_) => {
            if limit.is_zero() {
                return Err(LimiterError::Busy);
            }
            match tokio::time::timeout(limit, sem.acquire_owned()).await {
                Ok(Ok(permit)) => Ok(permit),
                Ok(Err(_closed)) => Err(LimiterError::Busy),
                Err(_) => Err(LimiterError::Busy),
            }
        }
    }
}
