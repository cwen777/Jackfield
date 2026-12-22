pub mod groups;
pub mod logs;
pub mod providers;
pub mod stats;
pub mod vkeys;

use std::path::Path;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::secrets::{redact, sha256_hex, SecretError};
use crate::store::StoreError;
use crate::RelayCore;

const SETTING_ADMIN_TOKEN_HASH: &str = "admin.token_hash";
const SETTING_ADMIN_TOKEN_HINT: &str = "admin.token_hint";

#[derive(Debug, thiserror::Error)]
pub enum AdminError {
    #[error("validation error: {0}")]
    Validation(String),
    #[error("validation error: {0}")]
    Unprocessable(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("conflict: {0}")]
    Conflict(String),
    #[error("unauthorized: {0}")]
    Unauthorized(String),
    #[error("upstream error: {0}")]
    Upstream(String),
    #[error("secret error: {0}")]
    Secret(#[from] SecretError),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("store error: {0}")]
    Store(StoreError),
}

impl From<StoreError> for AdminError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::Conflict(message) => Self::Conflict(message),
            StoreError::NotFound(message) => Self::NotFound(message),
            other => Self::Store(other),
        }
    }
}

#[derive(Clone)]
pub struct AdminService {
    core: Arc<RelayCore>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsView {
    pub bind: String,
    pub log_retention_days: i64,
    pub max_concurrency: i64,
    pub queue_timeout_ms: i64,
    pub usage_batch_size: i64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateSettingsInput {
    pub bind: Option<String>,
    pub log_retention_days: Option<i64>,
    pub max_concurrency: Option<i64>,
    pub queue_timeout_ms: Option<i64>,
    pub usage_batch_size: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateSettingsResult {
    pub settings: SettingsView,
    pub restart_required: Vec<String>,
}

fn generate_admin_token() -> String {
    use rand::RngCore;
    let mut bytes = [0u8; 32];
    rand::rng().fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Constant-time byte comparison.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left, right) in a.iter().zip(b.iter()) {
        diff |= left ^ right;
    }
    diff == 0
}

fn validate_bind(bind: &str) -> Result<(), AdminError> {
    let trimmed = bind.trim();
    let (host, port) = trimmed
        .rsplit_once(':')
        .ok_or_else(|| AdminError::Validation("bind must be in host:port format".to_string()))?;
    if host != "127.0.0.1" && host != "localhost" {
        return Err(AdminError::Validation(
            "bind host must be 127.0.0.1 or localhost".to_string(),
        ));
    }
    let port: u16 = port
        .parse()
        .map_err(|_| AdminError::Validation("bind port is invalid".to_string()))?;
    if port == 0 {
        return Err(AdminError::Validation(
            "bind port must be between 1 and 65535".to_string(),
        ));
    }
    Ok(())
}

impl AdminService {
    pub fn new(core: Arc<RelayCore>) -> Self {
        Self { core }
    }

    pub fn core(&self) -> &Arc<RelayCore> {
        &self.core
    }

    pub(crate) async fn reload_after_write(&self) {
        if let Err(err) = self.core.reload_config().await {
            tracing::warn!(error = %err, "config reload after write failed");
        }
    }

    async fn write_admin_token(&self, token: &str, path: &Path) -> Result<(), AdminError> {
        let hash = sha256_hex(token);
        let hint = redact::hint(token);
        self.core
            .store()
            .set_setting(SETTING_ADMIN_TOKEN_HASH, &Value::String(hash))
            .await?;
        self.core
            .store()
            .set_setting(SETTING_ADMIN_TOKEN_HINT, &Value::String(hint))
            .await?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(path, format!("{token}\n"))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
        }
        Ok(())
    }

    /// Ensure an admin token exists: adopt an existing token file or generate one.
    pub async fn ensure_admin_token(&self) -> Result<(), AdminError> {
        let existing = self
            .core
            .store()
            .get_setting(SETTING_ADMIN_TOKEN_HASH)
            .await?;
        if existing.is_some() {
            return Ok(());
        }
        let path = self.core.admin_token_file().to_path_buf();
        let token = match std::fs::read_to_string(&path) {
            Ok(contents) if !contents.trim().is_empty() => contents.trim().to_string(),
            _ => generate_admin_token(),
        };
        self.write_admin_token(&token, &path).await?;
        Ok(())
    }

    pub async fn verify_admin_token(&self, token: &str) -> Result<bool, AdminError> {
        let stored = self
            .core
            .store()
            .get_setting(SETTING_ADMIN_TOKEN_HASH)
            .await?;
        let Some(Value::String(stored_hash)) = stored else {
            return Ok(false);
        };
        let presented = sha256_hex(token.trim());
        Ok(constant_time_eq(
            presented.as_bytes(),
            stored_hash.as_bytes(),
        ))
    }

    pub async fn rotate_admin_token(&self) -> Result<String, AdminError> {
        let token = generate_admin_token();
        let path = self.core.admin_token_file().to_path_buf();
        self.write_admin_token(&token, &path).await?;
        Ok(token)
    }

    pub async fn get_settings(&self) -> Result<SettingsView, AdminError> {
        let snapshot = self.core.config();
        let settings = &snapshot.settings;
        Ok(SettingsView {
            bind: settings.bind.clone(),
            log_retention_days: settings.log_retention_days,
            max_concurrency: settings.max_concurrency,
            queue_timeout_ms: settings.queue_timeout_ms,
            usage_batch_size: settings.usage_batch_size,
        })
    }

    pub async fn update_settings(
        &self,
        input: UpdateSettingsInput,
    ) -> Result<UpdateSettingsResult, AdminError> {
        let current = self.get_settings().await?;
        let mut restart_required = Vec::new();
        if let Some(bind) = input.bind {
            let bind = bind.trim().to_string();
            validate_bind(&bind)?;
            if bind != current.bind {
                restart_required.push("bind".to_string());
            }
            self.core
                .store()
                .set_setting("server.bind", &Value::String(bind))
                .await?;
        }
        if let Some(days) = input.log_retention_days {
            if days < 0 {
                return Err(AdminError::Validation(
                    "log_retention_days must be >= 0".to_string(),
                ));
            }
            self.core
                .store()
                .set_setting("log.retention_days", &Value::from(days))
                .await?;
        }
        if let Some(value) = input.max_concurrency {
            if value < 1 {
                return Err(AdminError::Validation(
                    "max_concurrency must be >= 1".to_string(),
                ));
            }
            self.core
                .store()
                .set_setting("server.max_concurrency", &Value::from(value))
                .await?;
        }
        if let Some(value) = input.queue_timeout_ms {
            if value < 0 {
                return Err(AdminError::Validation(
                    "queue_timeout_ms must be >= 0".to_string(),
                ));
            }
            self.core
                .store()
                .set_setting("server.queue_timeout_ms", &Value::from(value))
                .await?;
        }
        if let Some(value) = input.usage_batch_size {
            if value < 1 {
                return Err(AdminError::Validation(
                    "usage_batch_size must be >= 1".to_string(),
                ));
            }
            self.core
                .store()
                .set_setting("usage.batch_size", &Value::from(value))
                .await?;
        }
        self.reload_after_write().await;
        let settings = self.get_settings().await?;
        Ok(UpdateSettingsResult {
            settings,
            restart_required,
        })
    }
}
