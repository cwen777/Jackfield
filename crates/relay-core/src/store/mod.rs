pub mod groups;
pub mod providers;
pub mod requests;
pub mod rollups;
pub mod schema;
pub mod settings;
pub mod vkeys;

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{params, Connection, OptionalExtension};
use tokio::sync::{mpsc, oneshot};

pub type Result<T> = std::result::Result<T, StoreError>;

const READ_POOL_SIZE: usize = 4;
const WRITE_QUEUE_CAPACITY: usize = 4096;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("store is closed")]
    Closed,
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("task join error: {0}")]
    Join(String),
    #[error("schema error: {0}")]
    Schema(String),
}

type WriteCmd = Box<dyn FnOnce(&mut Connection) + Send + 'static>;

struct StoreInner {
    db_path: PathBuf,
    write_tx: Mutex<Option<mpsc::Sender<WriteCmd>>>,
    write_thread: Mutex<Option<std::thread::JoinHandle<()>>>,
    readers: Mutex<Vec<Connection>>,
}

/// SQLite store facade: one dedicated writer thread plus a small read pool.
#[derive(Clone)]
pub struct Store {
    inner: Arc<StoreInner>,
}

impl Store {
    /// Open or create the database at data_dir/relay.db and run migrations.
    pub fn open(data_dir: &Path) -> Result<Self> {
        std::fs::create_dir_all(data_dir)?;
        let db_path = data_dir.join("relay.db");
        let mut write_conn = Connection::open(&db_path)?;
        configure_connection(&write_conn)?;
        schema::migrate(&mut write_conn)?;

        let mut readers = Vec::with_capacity(READ_POOL_SIZE);
        for _ in 0..READ_POOL_SIZE {
            let conn = Connection::open(&db_path)?;
            configure_connection(&conn)?;
            conn.execute_batch("PRAGMA query_only = ON;")?;
            readers.push(conn);
        }

        let (tx, mut rx) = mpsc::channel::<WriteCmd>(WRITE_QUEUE_CAPACITY);
        let handle = std::thread::Builder::new()
            .name("relay-store-writer".to_string())
            .spawn(move || {
                while let Some(cmd) = rx.blocking_recv() {
                    cmd(&mut write_conn);
                }
            })?;

        Ok(Self {
            inner: Arc::new(StoreInner {
                db_path,
                write_tx: Mutex::new(Some(tx)),
                write_thread: Mutex::new(Some(handle)),
                readers: Mutex::new(readers),
            }),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.inner.db_path
    }

    /// Send a closure to the single writer thread and await its reply.
    pub(crate) async fn write<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let sender = {
            let guard = self
                .inner
                .write_tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone().ok_or(StoreError::Closed)?
        };
        let (reply_tx, reply_rx) = oneshot::channel();
        let cmd: WriteCmd = Box::new(move |conn| {
            let _ = reply_tx.send(f(conn));
        });
        sender.send(cmd).await.map_err(|_| StoreError::Closed)?;
        reply_rx.await.map_err(|_| StoreError::Closed)?
    }

    /// Best-effort non-blocking write: returns false when the writer queue is
    /// full or closed instead of waiting for space.
    pub(crate) fn try_write<F>(&self, f: F) -> bool
    where
        F: FnOnce(&mut Connection) + Send + 'static,
    {
        let sender = {
            let guard = self
                .inner
                .write_tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.clone()
        };
        let Some(sender) = sender else {
            return false;
        };
        let cmd: WriteCmd = Box::new(f);
        sender.try_send(cmd).is_ok()
    }

    /// Run a read-only closure on a pooled connection in a blocking task.
    pub(crate) async fn read<T, F>(&self, f: F) -> Result<T>
    where
        T: Send + 'static,
        F: FnOnce(&mut Connection) -> Result<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        tokio::task::spawn_blocking(move || {
            let pooled = {
                let mut guard = inner
                    .readers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.pop()
            };
            let from_pool = pooled.is_some();
            let mut conn = match pooled {
                Some(conn) => conn,
                None => {
                    let conn = Connection::open(&inner.db_path)?;
                    configure_connection(&conn)?;
                    conn.execute_batch("PRAGMA query_only = ON;")?;
                    conn
                }
            };
            let result = f(&mut conn);
            if from_pool {
                let mut guard = inner
                    .readers
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.push(conn);
            }
            result
        })
        .await
        .map_err(|err| StoreError::Join(err.to_string()))?
    }

    pub async fn user_version(&self) -> Result<i64> {
        self.read(|conn| Ok(conn.query_row("PRAGMA user_version", [], |row| row.get(0))?))
            .await
    }

    pub async fn foreign_keys_enabled(&self) -> Result<bool> {
        let value: i64 = self
            .read(|conn| Ok(conn.query_row("PRAGMA foreign_keys", [], |row| row.get(0))?))
            .await?;
        Ok(value != 0)
    }

    pub async fn journal_mode(&self) -> Result<String> {
        self.read(|conn| Ok(conn.query_row("PRAGMA journal_mode", [], |row| row.get(0))?))
            .await
    }

    pub async fn integrity_check(&self) -> Result<String> {
        self.read(|conn| Ok(conn.query_row("PRAGMA integrity_check", [], |row| row.get(0))?))
            .await
    }

    /// Stop the writer thread and join it. Subsequent operations return Closed.
    pub fn close(&self) -> Result<()> {
        let readers = {
            let mut guard = self
                .inner
                .readers
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *guard)
        };
        drop(readers);
        let sender = {
            let mut guard = self
                .inner
                .write_tx
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        drop(sender);
        let handle = {
            let mut guard = self
                .inner
                .write_thread
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.take()
        };
        if let Some(handle) = handle {
            handle
                .join()
                .map_err(|_| StoreError::Join("writer thread panicked".to_string()))?;
        }
        Ok(())
    }
}

pub(crate) fn configure_connection(conn: &Connection) -> Result<()> {
    let _mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
    conn.execute_batch(
        "PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;",
    )?;
    Ok(())
}

pub(crate) fn map_unique(err: rusqlite::Error, what: &str) -> StoreError {
    if let rusqlite::Error::SqliteFailure(inner, _) = &err {
        let code = inner.extended_code.get();
        if code == rusqlite::ffi::SQLITE_CONSTRAINT_UNIQUE
            || code == rusqlite::ffi::SQLITE_CONSTRAINT_PRIMARYKEY
        {
            return StoreError::Conflict(what.to_string());
        }
    }
    StoreError::Sqlite(err)
}

pub(crate) fn ensure_model_exists(conn: &Connection, model_id: &str) -> Result<()> {
    let exists: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM models WHERE id = ?1",
            params![model_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound(format!("model {model_id} not found")));
    }
    Ok(())
}

pub(crate) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}
