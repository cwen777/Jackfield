//! Pure Rust core for API Relay: config, domain, store, adapters, secrets, admin.

pub mod adapter;
pub mod admin;
pub mod clash;
pub mod config;
pub mod domain;
pub mod metadata;
pub mod proxy;
pub mod secrets;
pub mod sse;
pub mod store;
pub mod usage;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use arc_swap::ArcSwap;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use crate::adapter::{OpenAiCompat, ProviderAdapter};
use crate::clash::{ClashDetector, ClashService, ClashStatus};
use crate::config::{
    GroupCfg, KeyCfg, KeyRuntime, ModelRoute, ProviderCfg, ProxyConfig, ProxyPassword, RelayConfig,
    SettingsSnapshot, VirtualKeyCfg,
};
use crate::domain::ProviderKey;
use crate::metadata::{ModelsDevConfig, ModelsDevService};
use crate::proxy::ProxyPipeline;
use crate::secrets::{sha256_hex, SecretBox, SecretError};
use crate::store::providers::ModelFilter;
use crate::store::{Store, StoreError};
use crate::usage::retention::{self, RetentionCfg};
use crate::usage::writer::{UsageWriter, WriterCfg};

/// Current wall-clock time in epoch milliseconds.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as i64)
        .unwrap_or(0)
}

#[derive(Debug, thiserror::Error)]
pub enum CoreError {
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    #[error("secret error: {0}")]
    Secret(#[from] SecretError),
}

/// Test-only hooks injected through CoreConfig. Production defaults are None.
#[derive(Debug, Clone, Default)]
pub struct TestHooks {
    /// Overrides the retry backoff base in milliseconds (Some(0) disables sleep).
    pub retry_base_delay_ms: Option<u64>,
    /// Overrides models.dev metadata configuration (tests use stubs/offline).
    pub models_dev: Option<ModelsDevConfig>,
    /// Fixed Clash status injected by tests (bypasses all system probes).
    pub clash_status: Option<ClashStatus>,
    /// Custom Clash detector injected by tests.
    pub clash_detector: Option<Arc<ClashDetector>>,
}

/// Configuration passed to RelayCore::open.
pub struct CoreConfig {
    pub data_dir: PathBuf,
    pub secret_box: Arc<dyn SecretBox>,
    pub admin_token_file: Option<PathBuf>,
    pub test_hooks: TestHooks,
}

impl CoreConfig {
    pub fn new(data_dir: impl Into<PathBuf>, secret_box: Arc<dyn SecretBox>) -> Self {
        Self {
            data_dir: data_dir.into(),
            secret_box,
            admin_token_file: None,
            test_hooks: TestHooks::default(),
        }
    }

    pub fn with_admin_token_file(mut self, path: impl Into<PathBuf>) -> Self {
        self.admin_token_file = Some(path.into());
        self
    }
}

/// Core facade owning the store, secret box, adapter, and hot config snapshot.
pub struct RelayCore {
    store: Store,
    secret_box: Arc<dyn SecretBox>,
    config: Arc<ArcSwap<RelayConfig>>,
    adapter: Arc<dyn ProviderAdapter>,
    models_dev: Arc<ModelsDevService>,
    clash: Arc<ClashService>,
    proxy: ProxyPipeline,
    writer_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    retention_task: tokio::sync::Mutex<Option<JoinHandle<()>>>,
    data_dir: PathBuf,
    admin_token_file: PathBuf,
    shutdown_token: CancellationToken,
}

impl RelayCore {
    pub async fn open(cfg: CoreConfig) -> Result<Self, CoreError> {
        let store = Store::open(&cfg.data_dir)?;
        let admin_token_file = cfg
            .admin_token_file
            .unwrap_or_else(|| cfg.data_dir.join("admin-token.txt"));
        let config = Arc::new(ArcSwap::from_pointee(RelayConfig::empty()));
        let adapter: Arc<dyn ProviderAdapter> = Arc::new(OpenAiCompat::new());
        let models_dev_config = cfg
            .test_hooks
            .models_dev
            .clone()
            .unwrap_or_else(|| ModelsDevConfig::from_env(&cfg.data_dir));
        let models_dev = Arc::new(ModelsDevService::new(models_dev_config));
        let detector = cfg
            .test_hooks
            .clash_detector
            .clone()
            .unwrap_or_else(|| Arc::new(ClashDetector::system()));
        let clash = Arc::new(ClashService::new(detector, cfg.test_hooks.clash_status));
        let (usage_writer, writer_task) = UsageWriter::spawn(store.clone(), WriterCfg::default());
        let shutdown_token = CancellationToken::new();
        let retention_task = retention::spawn(
            store.clone(),
            RetentionCfg::default(),
            shutdown_token.clone(),
        );
        let proxy = ProxyPipeline::new(
            config.clone(),
            adapter.clone(),
            clash.clone(),
            store.clone(),
            usage_writer,
            cfg.test_hooks.retry_base_delay_ms,
            shutdown_token.clone(),
        );
        let core = Self {
            store,
            secret_box: cfg.secret_box,
            config,
            adapter,
            models_dev,
            clash,
            proxy,
            writer_task: tokio::sync::Mutex::new(Some(writer_task)),
            retention_task: tokio::sync::Mutex::new(Some(retention_task)),
            data_dir: cfg.data_dir,
            admin_token_file,
            shutdown_token,
        };
        let snapshot = core.load_snapshot(None).await?;
        core.config.store(Arc::new(snapshot));
        Ok(core)
    }

    pub fn config(&self) -> Arc<RelayConfig> {
        self.config.load_full()
    }

    pub fn store(&self) -> &Store {
        &self.store
    }

    pub fn adapter(&self) -> Arc<dyn ProviderAdapter> {
        self.adapter.clone()
    }

    pub async fn clash_status(&self, refresh: bool) -> ClashStatus {
        self.clash.status(refresh).await
    }

    /// Resolve the effective outbound proxy for a provider in the current snapshot.
    pub async fn provider_proxy(&self, provider_id: &str) -> ProxyConfig {
        let snapshot = self.config.load_full();
        match snapshot.providers.get(provider_id) {
            Some(provider) => self.clash.resolve_provider_proxy(provider).await,
            None => ProxyConfig::Direct,
        }
    }

    pub fn models_dev(&self) -> &ModelsDevService {
        &self.models_dev
    }

    pub fn proxy(&self) -> &ProxyPipeline {
        &self.proxy
    }

    /// Number of in-flight chat requests currently holding a concurrency slot
    /// for the given virtual key.
    pub fn active_concurrency(&self, vkey_id: &str) -> u64 {
        self.proxy.active_concurrency(vkey_id)
    }

    /// Snapshot of non-zero active concurrency counts keyed by virtual key id.
    pub fn active_concurrency_snapshot(&self) -> HashMap<String, u64> {
        self.proxy.active_concurrency_snapshot()
    }

    /// Flush all pending usage records submitted through the batch writer.
    pub async fn flush_usage(&self) {
        self.proxy.flush_usage().await;
    }

    pub fn secret_box(&self) -> &Arc<dyn SecretBox> {
        &self.secret_box
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn admin_token_file(&self) -> &Path {
        &self.admin_token_file
    }

    pub fn shutdown_token(&self) -> CancellationToken {
        self.shutdown_token.clone()
    }

    pub fn master_key(&self) -> Result<[u8; 32], SecretError> {
        self.secret_box.get_or_create_master_key()
    }

    pub fn seal_provider_key(&self, plaintext: &str) -> Result<Vec<u8>, SecretError> {
        let master = self.master_key()?;
        crate::secrets::seal(&master, plaintext.as_bytes())
    }

    pub fn unseal_provider_key(&self, sealed: &[u8]) -> Result<Zeroizing<String>, SecretError> {
        let master = self.master_key()?;
        let plaintext = crate::secrets::unseal(&master, sealed)?;
        let text = std::str::from_utf8(&plaintext)
            .map_err(|_| SecretError::InvalidSealed)?
            .to_string();
        Ok(Zeroizing::new(text))
    }

    /// Look up a virtual key by its plaintext via the hot snapshot hash map.
    pub fn find_virtual_key(&self, plaintext_key: &str) -> Option<VirtualKeyCfg> {
        let hash = sha256_hex(plaintext_key);
        let snapshot = self.config.load();
        snapshot.virtual_keys.get(&hash).cloned()
    }

    /// Rebuild the config snapshot from SQLite and swap it in.
    ///
    /// On failure the previous snapshot is kept and a warning is logged.
    pub async fn reload_config(&self) -> Result<(), CoreError> {
        let previous = self.config.load_full();
        match self.load_snapshot(Some(&previous)).await {
            Ok(snapshot) => {
                self.config.store(Arc::new(snapshot));
                Ok(())
            }
            Err(err) => {
                tracing::warn!(error = %err, "config reload failed; keeping previous snapshot");
                Err(err)
            }
        }
    }

    async fn load_snapshot(
        &self,
        previous: Option<&RelayConfig>,
    ) -> Result<RelayConfig, CoreError> {
        let providers = self.store.list_providers().await?;
        let proxy_secrets: HashMap<String, Vec<u8>> = self
            .store
            .list_provider_proxy_secrets()
            .await?
            .into_iter()
            .collect();
        let keys_with_sealed = self.store.list_all_provider_keys_with_sealed().await?;
        let models = self.store.list_models(ModelFilter::default()).await?;
        let virtual_keys = self.store.list_virtual_keys().await?;
        let groups = self.store.list_groups().await?;
        let settings_map = self.store.all_settings().await?;

        let master = match self.secret_box.get_or_create_master_key() {
            Ok(key) => Some(key),
            Err(err) => {
                if previous.is_some() {
                    return Err(CoreError::Secret(err));
                }
                tracing::warn!(error = %err, "master key unavailable; provider keys are unusable");
                None
            }
        };

        let mut keys_by_provider: HashMap<String, Vec<(ProviderKey, Vec<u8>)>> = HashMap::new();
        for (key, sealed) in keys_with_sealed {
            keys_by_provider
                .entry(key.provider_id.clone())
                .or_default()
                .push((key, sealed));
        }

        let mut provider_cfgs = HashMap::new();
        let mut key_runtime = HashMap::new();
        for provider in providers {
            let mut key_cfgs = Vec::new();
            let mut plaintexts: HashMap<String, Zeroizing<String>> = HashMap::new();
            if let Some(keys) = keys_by_provider.remove(&provider.id) {
                for (key, sealed) in keys {
                    if let Some(master) = master {
                        match crate::secrets::unseal(&master, &sealed) {
                            Ok(plaintext) => {
                                if let Ok(text) = std::str::from_utf8(&plaintext) {
                                    plaintexts
                                        .insert(key.id.clone(), Zeroizing::new(text.to_string()));
                                } else {
                                    tracing::warn!(
                                        key_id = %key.id,
                                        "sealed provider key is not valid UTF-8"
                                    );
                                }
                            }
                            Err(err) => {
                                tracing::warn!(
                                    key_id = %key.id,
                                    error = %err,
                                    "failed to unseal provider key; key is unavailable"
                                );
                            }
                        }
                    }
                    key_cfgs.push(KeyCfg {
                        id: key.id,
                        key_hint: key.key_hint,
                        weight: key.weight,
                        enabled: key.enabled,
                        cooldown_until: key.cooldown_until,
                        last_error_code: key.last_error_code,
                    });
                }
            }
            let runtime = previous
                .and_then(|cfg| cfg.key_runtime.get(&provider.id).cloned())
                .unwrap_or_else(|| Arc::new(KeyRuntime::new()));
            runtime.set_keys(plaintexts);
            key_runtime.insert(provider.id.clone(), runtime);
            let proxy_password = match (proxy_secrets.get(&provider.id), master) {
                (Some(sealed), Some(master)) => match crate::secrets::unseal(&master, sealed) {
                    Ok(plaintext) => match String::from_utf8(plaintext.to_vec()) {
                        Ok(text) => ProxyPassword::new(Some(text)),
                        Err(_) => {
                            tracing::warn!(
                                provider_id = %provider.id,
                                "sealed proxy password is not valid UTF-8"
                            );
                            ProxyPassword::default()
                        }
                    },
                    Err(err) => {
                        tracing::warn!(
                            provider_id = %provider.id,
                            error = %err,
                            "failed to unseal provider proxy password; proxy auth is unavailable"
                        );
                        ProxyPassword::default()
                    }
                },
                (Some(_), None) => ProxyPassword::default(),
                (None, _) => ProxyPassword::default(),
            };
            provider_cfgs.insert(
                provider.id.clone(),
                ProviderCfg {
                    id: provider.id,
                    name: provider.name,
                    base_url: provider.base_url,
                    enabled: provider.enabled,
                    key_strategy: provider.key_strategy,
                    timeout_ms: provider.timeout_ms,
                    max_retries: provider.max_retries,
                    max_concurrency: provider.max_concurrency,
                    keys: key_cfgs,
                    proxy_mode: provider.proxy_mode,
                    proxy_url: provider.proxy_url,
                    proxy_username: provider.proxy_username,
                    proxy_password,
                },
            );
        }

        let mut models_by_id: HashMap<String, ModelRoute> = HashMap::new();
        let mut models_by_public: HashMap<String, Vec<ModelRoute>> = HashMap::new();
        let mut models_by_qualified: HashMap<String, ModelRoute> = HashMap::new();
        for model in models {
            let provider_name = provider_cfgs
                .get(&model.provider_id)
                .map(|provider| provider.name.clone())
                .unwrap_or_default();
            let route = ModelRoute {
                model_id: model.id.clone(),
                provider_id: model.provider_id,
                provider_name: provider_name.clone(),
                public_name: model.public_name.clone(),
                upstream_name: model.upstream_name,
                enabled: model.enabled,
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                input_modalities: model.input_modalities,
                output_modalities: model.output_modalities,
            };
            models_by_id.insert(model.id, route.clone());
            models_by_public
                .entry(model.public_name.clone())
                .or_default()
                .push(route.clone());
            if !provider_name.is_empty() {
                models_by_qualified.insert(format!("{provider_name}/{}", model.public_name), route);
            }
        }

        let mut group_cfgs = HashMap::new();
        let mut group_models_by_id: HashMap<i64, HashSet<String>> = HashMap::new();
        for group in groups {
            let model_ids: HashSet<String> = group
                .model_ids
                .into_iter()
                .filter(|model_id| models_by_id.contains_key(model_id))
                .collect();
            group_models_by_id.insert(group.id, model_ids.clone());
            group_cfgs.insert(
                group.id,
                GroupCfg {
                    id: group.id,
                    name: group.name,
                    model_ids,
                },
            );
        }

        let mut vkey_cfgs = HashMap::new();
        for vkey in virtual_keys {
            let mut allowed_models: HashSet<String> = vkey.allowed_model_ids.into_iter().collect();
            if let Some(group_models) = vkey
                .group_id
                .and_then(|group_id| group_models_by_id.get(&group_id))
            {
                allowed_models.extend(group_models.iter().cloned());
            }
            vkey_cfgs.insert(
                vkey.key_hash.clone(),
                VirtualKeyCfg {
                    id: vkey.id,
                    name: vkey.name,
                    key_hash: vkey.key_hash,
                    enabled: vkey.enabled,
                    expires_at: vkey.expires_at,
                    group_id: vkey.group_id,
                    allowed_models,
                },
            );
        }

        Ok(RelayConfig {
            providers: provider_cfgs,
            models_by_id,
            models_by_public,
            models_by_qualified,
            groups: group_cfgs,
            virtual_keys: vkey_cfgs,
            key_runtime,
            settings: SettingsSnapshot::from_map(&settings_map),
        })
    }

    /// Cancel in-flight streams, flush the usage writer and close the store.
    ///
    /// Idempotent: calling it more than once is safe.
    pub async fn shutdown(&self) {
        self.shutdown_token.cancel();
        let retention_task = {
            let mut guard = self.retention_task.lock().await;
            guard.take()
        };
        if let Some(task) = retention_task {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            self.proxy.wait_streams_idle(),
        )
        .await;
        self.proxy.usage_handle().close();
        let _ =
            tokio::time::timeout(std::time::Duration::from_secs(2), self.proxy.flush_usage()).await;
        let writer_task = {
            let mut guard = self.writer_task.lock().await;
            guard.take()
        };
        if let Some(task) = writer_task {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(2), task).await;
        }
        let _ = self.store.close();
    }
}
