use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use zeroize::Zeroizing;

use crate::domain::{KeyStrategy, ProxyMode};

pub const DEFAULT_BIND: &str = "127.0.0.1:8402";
pub const DEFAULT_LOG_RETENTION_DAYS: i64 = 90;
pub const DEFAULT_MAX_CONCURRENCY: i64 = 256;
pub const DEFAULT_QUEUE_TIMEOUT_MS: i64 = 500;
pub const DEFAULT_USAGE_BATCH_SIZE: i64 = 64;

/// Immutable metadata for one provider key inside a config snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCfg {
    pub id: String,
    pub key_hint: String,
    pub weight: i64,
    pub enabled: bool,
    pub cooldown_until: i64,
    pub last_error_code: Option<u16>,
}

/// Unsealed proxy password held only inside the in-memory snapshot. Debug and
/// equality never expose or depend on the secret value.
#[derive(Clone, Default)]
pub struct ProxyPassword(Option<Zeroizing<String>>);

impl ProxyPassword {
    pub fn new(secret: Option<String>) -> Self {
        Self(secret.map(Zeroizing::new))
    }

    pub fn from_zeroizing(secret: Option<Zeroizing<String>>) -> Self {
        Self(secret)
    }

    pub fn expose(&self) -> Option<&str> {
        self.0.as_deref().map(|value| value.as_str())
    }

    pub fn is_some(&self) -> bool {
        self.0.is_some()
    }

    pub fn to_proxy_config_password(&self) -> Option<Zeroizing<String>> {
        self.0.clone()
    }
}

impl fmt::Debug for ProxyPassword {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0 {
            Some(_) => f.write_str("[REDACTED]"),
            None => f.write_str("None"),
        }
    }
}

impl PartialEq for ProxyPassword {
    fn eq(&self, other: &Self) -> bool {
        self.0.is_some() == other.0.is_some()
    }
}

impl Eq for ProxyPassword {}

/// Effective outbound proxy for one request. Password is zeroized and redacted.
#[derive(Clone, Default)]
pub enum ProxyConfig {
    #[default]
    Direct,
    Proxy {
        url: String,
        username: Option<String>,
        password: Option<Zeroizing<String>>,
    },
}

impl ProxyConfig {
    pub fn is_direct(&self) -> bool {
        matches!(self, Self::Direct)
    }
}

impl fmt::Debug for ProxyConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Direct => f.write_str("Direct"),
            Self::Proxy {
                url,
                username,
                password,
            } => f
                .debug_struct("Proxy")
                .field("url", url)
                .field("username", username)
                .field("password", &password.as_ref().map(|_| "[REDACTED]"))
                .finish(),
        }
    }
}

impl PartialEq for ProxyConfig {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Direct, Self::Direct) => true,
            (
                Self::Proxy {
                    url: left_url,
                    username: left_user,
                    password: left_pass,
                },
                Self::Proxy {
                    url: right_url,
                    username: right_user,
                    password: right_pass,
                },
            ) => left_url == right_url && left_user == right_user && left_pass == right_pass,
            _ => false,
        }
    }
}

impl Eq for ProxyConfig {}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCfg {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub key_strategy: KeyStrategy,
    pub timeout_ms: i64,
    pub max_retries: i64,
    pub max_concurrency: Option<i64>,
    pub keys: Vec<KeyCfg>,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub proxy_password: ProxyPassword,
}

/// Routing entry for one catalog model row.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRoute {
    pub model_id: String,
    pub provider_id: String,
    pub provider_name: String,
    pub public_name: String,
    pub upstream_name: String,
    pub enabled: bool,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Value>,
    pub output_modalities: Option<Value>,
}

/// Model group snapshot entry; model_ids are catalog model IDs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupCfg {
    pub id: i64,
    pub name: String,
    pub model_ids: HashSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VirtualKeyCfg {
    pub id: String,
    pub name: String,
    pub key_hash: String,
    pub enabled: bool,
    pub expires_at: Option<i64>,
    pub group_id: Option<i64>,
    /// Effective whitelist = explicit whitelist ∪ bound group, as catalog model IDs.
    pub allowed_models: HashSet<String>,
}

/// Per-provider runtime state shared across snapshot reloads.
pub struct KeyRuntime {
    keys: RwLock<HashMap<String, Zeroizing<String>>>,
    cursor: AtomicUsize,
    health: Mutex<HashMap<String, KeyHealth>>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct KeyHealth {
    pub cooldown_until: i64,
    pub last_error_code: Option<u16>,
}

impl KeyRuntime {
    pub fn new() -> Self {
        Self {
            keys: RwLock::new(HashMap::new()),
            cursor: AtomicUsize::new(0),
            health: Mutex::new(HashMap::new()),
        }
    }

    pub fn set_keys(&self, keys: HashMap<String, Zeroizing<String>>) {
        let mut guard = self
            .keys
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *guard = keys;
    }

    pub fn key(&self, key_id: &str) -> Option<Zeroizing<String>> {
        let guard = self
            .keys
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(key_id).cloned()
    }

    pub fn has_key(&self, key_id: &str) -> bool {
        let guard = self
            .keys
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.contains_key(key_id)
    }

    pub fn key_count(&self) -> usize {
        let guard = self
            .keys
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.len()
    }

    pub fn next_cursor(&self, len: usize) -> usize {
        if len == 0 {
            return 0;
        }
        self.cursor.fetch_add(1, Ordering::Relaxed) % len
    }

    pub fn health(&self, key_id: &str) -> KeyHealth {
        let guard = self
            .health
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.get(key_id).copied().unwrap_or_default()
    }

    pub fn mark_auth_failure(&self, key_id: &str, status: u16, now_ms: i64) {
        let mut guard = self
            .health
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.insert(
            key_id.to_string(),
            KeyHealth {
                cooldown_until: now_ms + 60_000,
                last_error_code: Some(status),
            },
        );
    }

    /// Record a successful key use without clearing other keys' cooldowns.
    pub fn mark_success(&self, _key_id: &str) {}

    pub fn reset_cooldown(&self, key_id: &str) {
        let mut guard = self
            .health
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.remove(key_id);
    }
}

impl Default for KeyRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for KeyRuntime {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyRuntime")
            .field("key_count", &self.key_count())
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SettingsSnapshot {
    pub bind: String,
    pub log_retention_days: i64,
    pub max_concurrency: i64,
    pub queue_timeout_ms: i64,
    pub usage_batch_size: i64,
}

impl Default for SettingsSnapshot {
    fn default() -> Self {
        Self {
            bind: DEFAULT_BIND.to_string(),
            log_retention_days: DEFAULT_LOG_RETENTION_DAYS,
            max_concurrency: DEFAULT_MAX_CONCURRENCY,
            queue_timeout_ms: DEFAULT_QUEUE_TIMEOUT_MS,
            usage_batch_size: DEFAULT_USAGE_BATCH_SIZE,
        }
    }
}

impl SettingsSnapshot {
    pub fn from_map(map: &HashMap<String, Value>) -> Self {
        let default = Self::default();
        let string_at = |key: &str, fallback: &str| -> String {
            map.get(key)
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| fallback.to_string())
        };
        let int_at = |key: &str, fallback: i64| -> i64 {
            map.get(key).and_then(Value::as_i64).unwrap_or(fallback)
        };
        Self {
            bind: string_at("server.bind", &default.bind),
            log_retention_days: int_at("log.retention_days", default.log_retention_days),
            max_concurrency: int_at("server.max_concurrency", default.max_concurrency),
            queue_timeout_ms: int_at("server.queue_timeout_ms", default.queue_timeout_ms),
            usage_batch_size: int_at("usage.batch_size", default.usage_batch_size),
        }
    }
}

/// Hot-reloaded immutable configuration snapshot.
#[derive(Debug, Default)]
pub struct RelayConfig {
    pub providers: HashMap<String, ProviderCfg>,
    pub models_by_id: HashMap<String, ModelRoute>,
    /// All catalog routes grouped by public name (may contain multiple providers).
    pub models_by_public: HashMap<String, Vec<ModelRoute>>,
    /// Routes keyed by qualified "<provider_name>/<public_name>".
    pub models_by_qualified: HashMap<String, ModelRoute>,
    pub groups: HashMap<i64, GroupCfg>,
    pub virtual_keys: HashMap<String, VirtualKeyCfg>,
    pub key_runtime: HashMap<String, Arc<KeyRuntime>>,
    pub settings: SettingsSnapshot,
}

impl RelayConfig {
    pub fn empty() -> Self {
        Self::default()
    }

    /// A route is usable when both the model row and its provider are enabled.
    pub fn route_is_active(&self, route: &ModelRoute) -> bool {
        route.enabled
            && self
                .providers
                .get(&route.provider_id)
                .is_some_and(|provider| provider.enabled)
    }
}
