use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tokio::sync::{mpsc, Notify};
use tokio::task::JoinHandle;
use tokio::time::MissedTickBehavior;

use crate::domain::RequestRecord;
use crate::store::Store;

#[derive(Debug, Clone)]
pub struct WriterCfg {
    pub batch_size: usize,
    pub flush_interval_ms: u64,
    pub queue_capacity: usize,
}

impl Default for WriterCfg {
    fn default() -> Self {
        Self {
            batch_size: 64,
            flush_interval_ms: 200,
            queue_capacity: 4096,
        }
    }
}

struct WriterShared {
    accepted: AtomicU64,
    committed: AtomicU64,
    dropped: AtomicU64,
    flush_notify: Notify,
    committed_notify: Notify,
}

struct SenderSlot {
    tx: Mutex<Option<mpsc::Sender<RequestRecord>>>,
}

pub struct UsageWriter;

impl UsageWriter {
    /// Spawn the background batch writer task.
    pub fn spawn(store: Store, cfg: WriterCfg) -> (UsageWriterHandle, JoinHandle<()>) {
        let queue_capacity = cfg.queue_capacity.max(1);
        let (tx, rx) = mpsc::channel::<RequestRecord>(queue_capacity);
        let shared = Arc::new(WriterShared {
            accepted: AtomicU64::new(0),
            committed: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            flush_notify: Notify::new(),
            committed_notify: Notify::new(),
        });
        let task_shared = shared.clone();
        let task = tokio::spawn(async move {
            run_writer(rx, store, cfg, task_shared).await;
        });
        let handle = UsageWriterHandle {
            tx: Arc::new(SenderSlot {
                tx: Mutex::new(Some(tx)),
            }),
            shared,
        };
        (handle, task)
    }

    /// Create a handle whose channel has no consumer. Used by tests to
    /// exercise bounded-queue backpressure deterministically.
    #[doc(hidden)]
    pub fn paused(cfg: WriterCfg) -> (UsageWriterHandle, mpsc::Receiver<RequestRecord>) {
        let queue_capacity = cfg.queue_capacity.max(1);
        let (tx, rx) = mpsc::channel::<RequestRecord>(queue_capacity);
        let shared = Arc::new(WriterShared {
            accepted: AtomicU64::new(0),
            committed: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            flush_notify: Notify::new(),
            committed_notify: Notify::new(),
        });
        (
            UsageWriterHandle {
                tx: Arc::new(SenderSlot {
                    tx: Mutex::new(Some(tx)),
                }),
                shared,
            },
            rx,
        )
    }
}

enum SubmitOutcome {
    Sent,
    Full,
    Closed,
}

#[derive(Clone)]
pub struct UsageWriterHandle {
    tx: Arc<SenderSlot>,
    shared: Arc<WriterShared>,
}

impl UsageWriterHandle {
    /// Non-blocking submit. A full or closed queue increments the dropped
    /// counter and logs a warning without blocking the request path.
    pub fn submit(&self, record: RequestRecord) {
        let outcome = {
            let guard = self
                .tx
                .tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(tx) => match tx.try_send(record) {
                    Ok(()) => SubmitOutcome::Sent,
                    Err(mpsc::error::TrySendError::Full(_)) => SubmitOutcome::Full,
                    Err(mpsc::error::TrySendError::Closed(_)) => SubmitOutcome::Closed,
                },
                None => SubmitOutcome::Closed,
            }
        };
        match outcome {
            SubmitOutcome::Sent => {
                self.shared.accepted.fetch_add(1, Ordering::SeqCst);
            }
            SubmitOutcome::Full => {
                self.shared.dropped.fetch_add(1, Ordering::SeqCst);
                tracing::warn!(
                    dropped = self.dropped(),
                    "usage writer queue is full; dropping request record"
                );
            }
            SubmitOutcome::Closed => {
                self.shared.dropped.fetch_add(1, Ordering::SeqCst);
                tracing::warn!(
                    dropped = self.dropped(),
                    "usage writer is closed; dropping request record"
                );
            }
        }
    }

    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::SeqCst)
    }

    pub fn committed(&self) -> u64 {
        self.shared.committed.load(Ordering::SeqCst)
    }

    /// Close the sending side of the channel. Pending records already in the
    /// queue are still drained and flushed by the writer task.
    pub fn close(&self) {
        let sender = {
            let mut guard = self
                .tx
                .tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        drop(sender);
    }

    /// Ask the writer to flush pending records and wait until all records
    /// accepted before this call have been committed (or discarded).
    pub async fn flush_and_wait(&self) {
        let target = self.shared.accepted.load(Ordering::SeqCst);
        loop {
            if self.shared.committed.load(Ordering::SeqCst) >= target {
                return;
            }
            let notified = self.shared.committed_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.shared.committed.load(Ordering::SeqCst) >= target {
                return;
            }
            self.shared.flush_notify.notify_one();
            notified.await;
        }
    }
}

async fn flush_batch(batch: &mut Vec<RequestRecord>, store: &Store, shared: &WriterShared) {
    if batch.is_empty() {
        return;
    }
    let records = std::mem::take(batch);
    let count = records.len() as u64;
    let mut attempt = 0u8;
    loop {
        match store.insert_request_batch(records.clone()).await {
            Ok(_) => break,
            Err(err) => {
                attempt += 1;
                if attempt == 1 {
                    tracing::warn!(error = %err, "usage batch insert failed; retrying once");
                } else {
                    tracing::warn!(
                        error = %err,
                        records = count,
                        "usage batch insert failed after retry; discarding batch"
                    );
                    break;
                }
            }
        }
    }
    shared.committed.fetch_add(count, Ordering::SeqCst);
    shared.committed_notify.notify_waiters();
}

async fn run_writer(
    mut rx: mpsc::Receiver<RequestRecord>,
    store: Store,
    cfg: WriterCfg,
    shared: Arc<WriterShared>,
) {
    let batch_size = cfg.batch_size.max(1);
    let mut batch: Vec<RequestRecord> = Vec::with_capacity(batch_size);
    let interval_ms = cfg.flush_interval_ms.max(1);
    let mut ticker = tokio::time::interval(Duration::from_millis(interval_ms));
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    ticker.tick().await;
    loop {
        tokio::select! {
            _ = shared.flush_notify.notified(), if !batch.is_empty() => {
                flush_batch(&mut batch, &store, &shared).await;
                batch = Vec::with_capacity(batch_size);
            }
            _ = ticker.tick() => {
                if !batch.is_empty() {
                    flush_batch(&mut batch, &store, &shared).await;
                    batch = Vec::with_capacity(batch_size);
                }
            }
            received = rx.recv() => {
                match received {
                    Some(record) => {
                        batch.push(record);
                        if batch.len() >= batch_size {
                            flush_batch(&mut batch, &store, &shared).await;
                            batch = Vec::with_capacity(batch_size);
                        }
                    }
                    None => {
                        if !batch.is_empty() {
                            flush_batch(&mut batch, &store, &shared).await;
                        }
                        break;
                    }
                }
            }
        }
    }
}
