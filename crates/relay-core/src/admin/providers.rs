use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use zeroize::Zeroizing;

use super::{AdminError, AdminService};
use crate::adapter::{DiscoveredModel, TestResult};
use crate::domain::{
    ApiKeyInput, KeyStrategy, ModelCatalogEntry, ModelSource, Provider, ProviderKey, ProxyMode,
};
use crate::metadata::Catalog;
use crate::secrets::redact;
use crate::store::providers::{
    default_input_modalities, default_output_modalities, modality_list_to_value, ModelFilter,
    ModelPatch, NewDiscoveredModel, NewModel, NewProvider, NewProviderKey, ProviderKeyPatch,
    ProviderPatch,
};

/// Fallback context window when upstream and models.dev both lack a value.
pub const DEFAULT_CONTEXT_WINDOW: i64 = 256_000;

/// Upper bound for upstream model listing during enrichment.
const ENRICH_LIST_TIMEOUT_MAX_MS: i64 = 10_000;

/// Metadata extracted from one upstream model for enrichment.
#[derive(Debug, Clone, Default)]
struct UpstreamMetadata {
    context_window: Option<i64>,
    max_output_tokens: Option<i64>,
    input_modalities: Option<Vec<String>>,
    output_modalities: Option<Vec<String>>,
}
/// Upstream model id -> extracted metadata for one provider listing.
type ProviderModelMetadata = HashMap<String, UpstreamMetadata>;

fn modality_missing(value: &Option<Value>) -> bool {
    matches!(value, None | Some(Value::Null))
}

fn deserialize_double_option<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Ok(Some(Option::deserialize(deserializer)?))
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CreateProviderInput {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub key_strategy: Option<KeyStrategy>,
    #[serde(default)]
    pub timeout_ms: Option<i64>,
    #[serde(default)]
    pub max_retries: Option<i64>,
    #[serde(default)]
    pub max_concurrency: Option<i64>,
    #[serde(default)]
    pub proxy_mode: Option<ProxyMode>,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub proxy_username: Option<String>,
    /// Write-only plaintext; sealed before storage and never returned.
    #[serde(default)]
    pub proxy_password: Option<String>,
    #[serde(default)]
    pub api_keys: Vec<ApiKeyInput>,
}

impl fmt::Debug for CreateProviderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateProviderInput")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("enabled", &self.enabled)
            .field("key_strategy", &self.key_strategy)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_retries", &self.max_retries)
            .field("max_concurrency", &self.max_concurrency)
            .field("proxy_mode", &self.proxy_mode)
            .field("proxy_url", &self.proxy_url)
            .field("proxy_username", &self.proxy_username)
            .field(
                "proxy_password",
                &self.proxy_password.as_ref().map(|_| "[REDACTED]"),
            )
            .field("api_keys", &self.api_keys)
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct UpdateProviderInput {
    pub name: Option<String>,
    pub base_url: Option<String>,
    pub enabled: Option<bool>,
    pub key_strategy: Option<KeyStrategy>,
    pub timeout_ms: Option<i64>,
    pub max_retries: Option<i64>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub max_concurrency: Option<Option<i64>>,
    #[serde(default)]
    pub proxy_mode: Option<ProxyMode>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub proxy_url: Option<Option<String>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub proxy_username: Option<Option<String>>,
    /// Outer None = unchanged, Some(None) = clear, Some(Some(v)) = set.
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub proxy_password: Option<Option<String>>,
}

impl fmt::Debug for UpdateProviderInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateProviderInput")
            .field("name", &self.name)
            .field("base_url", &self.base_url)
            .field("enabled", &self.enabled)
            .field("key_strategy", &self.key_strategy)
            .field("timeout_ms", &self.timeout_ms)
            .field("max_retries", &self.max_retries)
            .field("max_concurrency", &self.max_concurrency)
            .field("proxy_mode", &self.proxy_mode)
            .field("proxy_url", &self.proxy_url)
            .field("proxy_username", &self.proxy_username)
            .field(
                "proxy_password",
                &self
                    .proxy_password
                    .as_ref()
                    .map(|value| value.as_ref().map(|_| "[REDACTED]")),
            )
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProviderDetail {
    pub provider: Provider,
    pub keys: Vec<ProviderKey>,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct CreateKeyInput {
    #[serde(default)]
    pub label: String,
    pub api_key: String,
    #[serde(default)]
    pub weight: Option<i64>,
}

impl fmt::Debug for CreateKeyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CreateKeyInput")
            .field("label", &self.label)
            .field("api_key", &redact::hint(&self.api_key))
            .field("weight", &self.weight)
            .finish()
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct UpdateKeyInput {
    pub label: Option<String>,
    pub weight: Option<i64>,
    pub enabled: Option<bool>,
    pub api_key: Option<String>,
}

impl fmt::Debug for UpdateKeyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UpdateKeyInput")
            .field("label", &self.label)
            .field("weight", &self.weight)
            .field("enabled", &self.enabled)
            .field("api_key", &self.api_key.as_deref().map(redact::hint))
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverInput {
    #[serde(default)]
    pub import: bool,
    #[serde(default = "default_true")]
    pub default_enabled: bool,
}

fn default_true() -> bool {
    true
}

impl Default for DiscoverInput {
    fn default() -> Self {
        Self {
            import: false,
            default_enabled: true,
        }
    }
}

/// Per-model discovery result with resolved metadata for the frontend.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiscoveredModelDetail {
    pub id: String,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Vec<String>>,
    pub output_modalities: Option<Vec<String>>,
    pub context_source: String,
    pub max_output_source: Option<String>,
    pub discovered_meta: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoverResult {
    pub upstream_models: Vec<String>,
    pub details: Vec<DiscoveredModelDetail>,
    pub imported: Vec<ModelCatalogEntry>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnrichModelsResult {
    pub scanned: u64,
    pub updated: u64,
}

fn resolve_discovered_metadata(
    model: &DiscoveredModel,
    catalog: Option<&Catalog>,
    provider_name: &str,
) -> DiscoveredModelDetail {
    let mut context_window = model.context_window;
    let mut max_output_tokens = model.max_output_tokens;
    let mut context_source = model.context_window.map(|_| "upstream".to_string());
    let mut max_output_source = model.max_output_tokens.map(|_| "upstream".to_string());
    if context_window.is_none() || max_output_tokens.is_none() {
        if let Some(lookup) = catalog.and_then(|catalog| catalog.lookup(&model.id, provider_name)) {
            if context_window.is_none() {
                if let Some(context) = lookup.context {
                    context_window = Some(context);
                    context_source = Some("models_dev".to_string());
                }
            }
            if max_output_tokens.is_none() {
                if let Some(output) = lookup.output {
                    max_output_tokens = Some(output);
                    max_output_source = Some("models_dev".to_string());
                }
            }
        }
    }
    let context_source = match context_source {
        Some(source) => source,
        None => {
            context_window = Some(DEFAULT_CONTEXT_WINDOW);
            "default".to_string()
        }
    };
    DiscoveredModelDetail {
        id: model.id.clone(),
        context_window,
        max_output_tokens,
        input_modalities: model.input_modalities.clone(),
        output_modalities: model.output_modalities.clone(),
        context_source,
        max_output_source,
        discovered_meta: Some(model.raw.clone()),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateModelInput {
    pub public_name: String,
    pub provider_id: String,
    pub upstream_name: String,
    #[serde(default)]
    pub enabled: Option<bool>,
    #[serde(default)]
    pub context_window: Option<i64>,
    #[serde(default)]
    pub max_output_tokens: Option<i64>,
    #[serde(default)]
    pub input_modalities: Option<Value>,
    #[serde(default)]
    pub output_modalities: Option<Value>,
    #[serde(default)]
    pub capabilities: Option<Value>,
    #[serde(default)]
    pub pricing: Option<Value>,
    #[serde(default)]
    pub source: Option<ModelSource>,
    #[serde(default)]
    pub discovered_meta: Option<Value>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UpdateModelInput {
    pub public_name: Option<String>,
    pub provider_id: Option<String>,
    pub upstream_name: Option<String>,
    pub enabled: Option<bool>,
    #[serde(default)]
    pub context_window: Option<Option<i64>>,
    #[serde(default)]
    pub max_output_tokens: Option<Option<i64>>,
    #[serde(default)]
    pub input_modalities: Option<Option<Value>>,
    #[serde(default)]
    pub output_modalities: Option<Option<Value>>,
    #[serde(default)]
    pub capabilities: Option<Option<Value>>,
    #[serde(default)]
    pub pricing: Option<Option<Value>>,
    pub source: Option<ModelSource>,
    #[serde(default)]
    pub discovered_meta: Option<Option<Value>>,
}

fn validate_non_empty(field: &str, raw: &str) -> Result<String, AdminError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AdminError::Validation(format!("{field} must not be empty")));
    }
    Ok(trimmed.to_string())
}

fn validate_provider_name(raw: &str) -> Result<String, AdminError> {
    let name = validate_non_empty("name", raw)?;
    if name.contains('/') {
        return Err(AdminError::Unprocessable(
            "provider name must not contain '/'".to_string(),
        ));
    }
    Ok(name)
}

pub(crate) fn normalize_base_url(raw: &str) -> Result<String, AdminError> {
    let trimmed = raw.trim().trim_end_matches('/').to_string();
    if !(trimmed.starts_with("http://") || trimmed.starts_with("https://")) {
        return Err(AdminError::Validation(
            "base_url must start with http:// or https://".to_string(),
        ));
    }
    let rest = trimmed
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or("");
    if rest.is_empty()
        || rest.chars().any(char::is_whitespace)
        || rest.chars().any(char::is_control)
    {
        return Err(AdminError::Validation(
            "base_url must be a valid URL".to_string(),
        ));
    }
    Ok(trimmed)
}

fn validate_timeout_ms(value: i64) -> Result<(), AdminError> {
    if !(1000..=600_000).contains(&value) {
        return Err(AdminError::Validation(
            "timeout_ms must be between 1000 and 600000".to_string(),
        ));
    }
    Ok(())
}

fn validate_max_retries(value: i64) -> Result<(), AdminError> {
    if value < 0 {
        return Err(AdminError::Validation(
            "max_retries must be >= 0".to_string(),
        ));
    }
    Ok(())
}

fn validate_max_concurrency(value: Option<i64>) -> Result<(), AdminError> {
    if let Some(value) = value {
        if value < 1 {
            return Err(AdminError::Validation(
                "max_concurrency must be >= 1".to_string(),
            ));
        }
    }
    Ok(())
}

fn validate_weight(value: i64) -> Result<(), AdminError> {
    if value < 1 {
        return Err(AdminError::Validation("weight must be >= 1".to_string()));
    }
    Ok(())
}

fn validate_proxy_url(raw: &str) -> Result<String, AdminError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(AdminError::Validation(
            "proxy_url must not be empty in manual mode".to_string(),
        ));
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_whitespace() || ch.is_control())
    {
        return Err(AdminError::Validation(
            "proxy_url must not contain whitespace or control characters".to_string(),
        ));
    }
    let parsed = reqwest::Url::parse(trimmed)
        .map_err(|_| AdminError::Validation("proxy_url must be a valid URL".to_string()))?;
    if !matches!(parsed.scheme(), "http" | "https" | "socks5" | "socks5h") {
        return Err(AdminError::Validation(
            "proxy_url scheme must be http, https, socks5, or socks5h".to_string(),
        ));
    }
    if parsed.host_str().map(str::is_empty).unwrap_or(true) {
        return Err(AdminError::Validation(
            "proxy_url must include a host".to_string(),
        ));
    }
    reqwest::Proxy::all(parsed.as_str())
        .map_err(|_| AdminError::Validation("proxy_url is not supported".to_string()))?;
    Ok(trimmed.to_string())
}

fn validate_proxy_username(raw: &str) -> Result<Option<String>, AdminError> {
    if raw.chars().any(char::is_control) {
        return Err(AdminError::Validation(
            "proxy_username must not contain control characters".to_string(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        Ok(None)
    } else {
        Ok(Some(trimmed.to_string()))
    }
}

fn validate_proxy_password(raw: &str) -> Result<String, AdminError> {
    if raw.is_empty() {
        return Err(AdminError::Validation(
            "proxy_password must not be empty; send null to clear".to_string(),
        ));
    }
    if raw.chars().any(char::is_control) {
        return Err(AdminError::Validation(
            "proxy_password must not contain control characters".to_string(),
        ));
    }
    Ok(raw.to_string())
}

fn validate_api_key(api_key: &str) -> Result<(), AdminError> {
    if api_key.trim().is_empty() {
        return Err(AdminError::Validation(
            "api_key must not be empty".to_string(),
        ));
    }
    if api_key.chars().any(char::is_control) {
        return Err(AdminError::Validation(
            "api_key must not contain control characters".to_string(),
        ));
    }
    Ok(())
}

impl AdminService {
    async fn ensure_provider_reference(&self, provider_id: &str) -> Result<(), AdminError> {
        if self.core.store().get_provider(provider_id).await?.is_none() {
            return Err(AdminError::Unprocessable(format!(
                "provider {provider_id} does not exist"
            )));
        }
        Ok(())
    }

    async fn provider_detail(&self, provider: Provider) -> Result<ProviderDetail, AdminError> {
        let keys = self.core.store().list_provider_keys(&provider.id).await?;
        Ok(ProviderDetail { provider, keys })
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderDetail>, AdminError> {
        let providers = self.core.store().list_providers().await?;
        let mut out = Vec::with_capacity(providers.len());
        for provider in providers {
            out.push(self.provider_detail(provider).await?);
        }
        Ok(out)
    }

    pub async fn get_provider(&self, id: &str) -> Result<ProviderDetail, AdminError> {
        let provider = self
            .core
            .store()
            .get_provider(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider {id} not found")))?;
        self.provider_detail(provider).await
    }

    pub async fn create_provider(
        &self,
        input: CreateProviderInput,
    ) -> Result<ProviderDetail, AdminError> {
        let name = validate_provider_name(&input.name)?;
        let base_url = normalize_base_url(&input.base_url)?;
        let timeout_ms = input.timeout_ms.unwrap_or(60_000);
        validate_timeout_ms(timeout_ms)?;
        let max_retries = input.max_retries.unwrap_or(2);
        validate_max_retries(max_retries)?;
        validate_max_concurrency(input.max_concurrency)?;

        let existing = self.core.store().list_providers().await?;
        if existing
            .iter()
            .any(|provider| provider.base_url == base_url)
        {
            return Err(AdminError::Conflict(
                "provider with this base_url already exists".to_string(),
            ));
        }

        let proxy_mode = input.proxy_mode.unwrap_or_default();
        let (proxy_url, proxy_username, proxy_password_sealed) = if proxy_mode == ProxyMode::Manual
        {
            let proxy_url = validate_proxy_url(input.proxy_url.as_deref().unwrap_or(""))?;
            let proxy_username = input
                .proxy_username
                .as_deref()
                .map(validate_proxy_username)
                .transpose()?
                .flatten();
            let proxy_password_sealed = match input.proxy_password.as_deref() {
                Some(password) => {
                    let password = validate_proxy_password(password)?;
                    Some(self.core.seal_provider_key(&password)?)
                }
                None => None,
            };
            (Some(proxy_url), proxy_username, proxy_password_sealed)
        } else {
            (None, None, None)
        };

        let mut new_keys = Vec::with_capacity(input.api_keys.len());
        for key_input in &input.api_keys {
            validate_api_key(&key_input.api_key)?;
            validate_weight(key_input.weight)?;
            let plaintext = key_input.api_key.trim();
            let sealed_key = self.core.seal_provider_key(plaintext)?;
            new_keys.push(NewProviderKey {
                label: key_input.label.trim().to_string(),
                sealed_key,
                key_hint: redact::hint(plaintext),
                weight: key_input.weight,
                enabled: true,
            });
        }

        let (provider, keys) = self
            .core
            .store()
            .create_provider_with_keys(
                NewProvider {
                    name,
                    base_url,
                    enabled: input.enabled.unwrap_or(true),
                    key_strategy: input.key_strategy.unwrap_or_default(),
                    timeout_ms,
                    max_retries,
                    max_concurrency: input.max_concurrency,
                    proxy_mode,
                    proxy_url,
                    proxy_username,
                    proxy_password_sealed,
                },
                new_keys,
            )
            .await?;
        self.reload_after_write().await;
        Ok(ProviderDetail { provider, keys })
    }

    pub async fn update_provider(
        &self,
        id: &str,
        input: UpdateProviderInput,
    ) -> Result<ProviderDetail, AdminError> {
        let existing = self
            .core
            .store()
            .get_provider(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider {id} not found")))?;
        let mut patch = ProviderPatch::default();
        if let Some(name) = input.name {
            patch.name = Some(validate_provider_name(&name)?);
        }
        if let Some(base_url) = input.base_url {
            let normalized = normalize_base_url(&base_url)?;
            let others = self.core.store().list_providers().await?;
            if others
                .iter()
                .any(|provider| provider.id != existing.id && provider.base_url == normalized)
            {
                return Err(AdminError::Conflict(
                    "provider with this base_url already exists".to_string(),
                ));
            }
            patch.base_url = Some(normalized);
        }
        if let Some(enabled) = input.enabled {
            patch.enabled = Some(enabled);
        }
        if let Some(strategy) = input.key_strategy {
            patch.key_strategy = Some(strategy);
        }
        if let Some(timeout_ms) = input.timeout_ms {
            validate_timeout_ms(timeout_ms)?;
            patch.timeout_ms = Some(timeout_ms);
        }
        if let Some(max_retries) = input.max_retries {
            validate_max_retries(max_retries)?;
            patch.max_retries = Some(max_retries);
        }
        if let Some(max_concurrency) = input.max_concurrency {
            validate_max_concurrency(max_concurrency)?;
            patch.max_concurrency = Some(max_concurrency);
        }
        let proxy_mode = input.proxy_mode.unwrap_or(existing.proxy_mode);
        patch.proxy_mode = Some(proxy_mode);
        if proxy_mode == ProxyMode::Manual {
            let proxy_url = match input.proxy_url {
                Some(value) => value.map(|raw| validate_proxy_url(&raw)).transpose()?,
                None => existing.proxy_url,
            };
            let Some(proxy_url) = proxy_url else {
                return Err(AdminError::Validation(
                    "proxy_url is required in manual mode".to_string(),
                ));
            };
            patch.proxy_url = Some(Some(proxy_url));
            let proxy_username = match input.proxy_username {
                Some(value) => match value {
                    Some(raw) => validate_proxy_username(&raw)?,
                    None => None,
                },
                None => existing.proxy_username,
            };
            patch.proxy_username = Some(proxy_username);
            patch.proxy_password_sealed = match input.proxy_password {
                Some(None) => Some(None),
                Some(Some(raw)) => {
                    let password = validate_proxy_password(&raw)?;
                    Some(Some(self.core.seal_provider_key(&password)?))
                }
                None => None,
            };
        } else {
            patch.proxy_url = Some(None);
            patch.proxy_username = Some(None);
            patch.proxy_password_sealed = Some(None);
        }
        let provider = self.core.store().update_provider(id, patch).await?;
        self.reload_after_write().await;
        self.provider_detail(provider).await
    }

    pub async fn delete_provider(&self, id: &str) -> Result<(), AdminError> {
        self.core.store().delete_provider(id).await?;
        self.reload_after_write().await;
        Ok(())
    }

    async fn check_key_owner(
        &self,
        provider_id: &str,
        key_id: &str,
    ) -> Result<ProviderKey, AdminError> {
        let key = self
            .core
            .store()
            .get_provider_key(key_id)
            .await?
            .filter(|key| key.provider_id == provider_id)
            .ok_or_else(|| AdminError::NotFound(format!("provider key {key_id} not found")))?;
        Ok(key)
    }

    pub async fn add_key(
        &self,
        provider_id: &str,
        input: CreateKeyInput,
    ) -> Result<ProviderKey, AdminError> {
        let _provider = self
            .core
            .store()
            .get_provider(provider_id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider {provider_id} not found")))?;
        validate_api_key(&input.api_key)?;
        let weight = input.weight.unwrap_or(1);
        validate_weight(weight)?;
        let plaintext = input.api_key.trim();
        let sealed_key = self.core.seal_provider_key(plaintext)?;
        let new_key = NewProviderKey {
            label: input.label.trim().to_string(),
            sealed_key,
            key_hint: redact::hint(plaintext),
            weight,
            enabled: true,
        };
        let key = self
            .core
            .store()
            .add_provider_key(provider_id, new_key)
            .await?;
        self.reload_after_write().await;
        Ok(key)
    }

    pub async fn update_key(
        &self,
        provider_id: &str,
        key_id: &str,
        input: UpdateKeyInput,
    ) -> Result<ProviderKey, AdminError> {
        let _existing = self.check_key_owner(provider_id, key_id).await?;
        let mut patch = ProviderKeyPatch::default();
        if let Some(label) = input.label {
            patch.label = Some(label.trim().to_string());
        }
        if let Some(weight) = input.weight {
            validate_weight(weight)?;
            patch.weight = Some(weight);
        }
        if let Some(enabled) = input.enabled {
            patch.enabled = Some(enabled);
        }
        if let Some(api_key) = input.api_key {
            validate_api_key(&api_key)?;
            let plaintext = api_key.trim();
            patch.sealed_key = Some(self.core.seal_provider_key(plaintext)?);
            patch.key_hint = Some(redact::hint(plaintext));
        }
        let updated = self.core.store().update_provider_key(key_id, patch).await?;
        self.reload_after_write().await;
        Ok(updated)
    }

    pub async fn delete_key(&self, provider_id: &str, key_id: &str) -> Result<(), AdminError> {
        let _existing = self.check_key_owner(provider_id, key_id).await?;
        self.core.store().delete_provider_key(key_id).await?;
        self.reload_after_write().await;
        Ok(())
    }

    pub async fn reset_cooldown(
        &self,
        provider_id: &str,
        key_id: &str,
    ) -> Result<ProviderKey, AdminError> {
        let _existing = self.check_key_owner(provider_id, key_id).await?;
        let key = self.core.store().reset_key_cooldown(key_id).await?;
        self.reload_after_write().await;
        let snapshot = self.core.config();
        if let Some(runtime) = snapshot.key_runtime.get(provider_id) {
            runtime.reset_cooldown(key_id);
        }
        Ok(key)
    }

    async fn select_provider_key(
        &self,
        provider_id: &str,
        key_id: Option<&str>,
    ) -> Result<Option<ProviderKey>, AdminError> {
        if let Some(key_id) = key_id {
            let key = self.check_key_owner(provider_id, key_id).await?;
            return Ok(Some(key));
        }
        let keys = self.core.store().list_provider_keys(provider_id).await?;
        let now = crate::now_ms();
        let chosen = keys
            .iter()
            .find(|key| key.enabled && key.cooldown_until <= now)
            .or_else(|| keys.iter().find(|key| key.enabled))
            .cloned();
        Ok(chosen)
    }

    async fn key_plaintext(&self, key: &ProviderKey) -> Result<Zeroizing<String>, AdminError> {
        let (_, sealed) = self
            .core
            .store()
            .get_provider_key_with_sealed(&key.id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider key {} not found", key.id)))?;
        Ok(self.core.unseal_provider_key(&sealed)?)
    }

    pub async fn test_provider(
        &self,
        provider_id: &str,
        key_id: Option<&str>,
    ) -> Result<TestResult, AdminError> {
        let provider = self
            .core
            .store()
            .get_provider(provider_id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider {provider_id} not found")))?;
        let Some(key) = self.select_provider_key(provider_id, key_id).await? else {
            return Ok(TestResult {
                ok: false,
                status: None,
                latency_ms: 0,
                error: Some("no enabled api key configured".to_string()),
            });
        };
        let plaintext = self.key_plaintext(&key).await?;
        let adapter = self.core.adapter();
        let timeout_ms = provider.timeout_ms.max(0) as u64;
        let proxy = self.core.provider_proxy(&provider.id).await;
        adapter
            .test_connection(
                &provider.base_url,
                plaintext.as_str(),
                timeout_ms,
                Some(&proxy),
            )
            .await
            .map_err(|err| AdminError::Upstream(err.to_string()))
    }

    pub async fn discover_models(
        &self,
        provider_id: &str,
        input: DiscoverInput,
    ) -> Result<DiscoverResult, AdminError> {
        let provider = self
            .core
            .store()
            .get_provider(provider_id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("provider {provider_id} not found")))?;
        let Some(key) = self.select_provider_key(provider_id, None).await? else {
            return Err(AdminError::Upstream(
                "no enabled api key configured".to_string(),
            ));
        };
        let plaintext = self.key_plaintext(&key).await?;
        let adapter = self.core.adapter();
        let timeout_ms = provider.timeout_ms.max(0) as u64;
        let proxy = self.core.provider_proxy(&provider.id).await;
        let upstream_models = adapter
            .list_models(
                &provider.base_url,
                plaintext.as_str(),
                timeout_ms,
                Some(&proxy),
            )
            .await
            .map_err(|err| AdminError::Upstream(err.to_string()))?;
        let needs_lookup = upstream_models
            .iter()
            .any(|model| model.context_window.is_none() || model.max_output_tokens.is_none());
        let catalog = if needs_lookup {
            Some(self.core.models_dev().catalog().await)
        } else {
            None
        };
        let details: Vec<DiscoveredModelDetail> = upstream_models
            .iter()
            .map(|model| resolve_discovered_metadata(model, catalog.as_deref(), &provider.name))
            .collect();
        let upstream_ids = details.iter().map(|detail| detail.id.clone()).collect();
        let imported = if input.import {
            let records: Vec<NewDiscoveredModel> = details
                .iter()
                .map(|detail| NewDiscoveredModel {
                    upstream_name: detail.id.clone(),
                    context_window: detail.context_window,
                    max_output_tokens: detail.max_output_tokens,
                    input_modalities: detail.input_modalities.clone(),
                    output_modalities: detail.output_modalities.clone(),
                    discovered_meta: detail.discovered_meta.clone(),
                })
                .collect();
            let models = self
                .core
                .store()
                .insert_discovered_models(provider_id, &records, input.default_enabled)
                .await?;
            self.reload_after_write().await;
            models
        } else {
            Vec::new()
        };
        Ok(DiscoverResult {
            upstream_models: upstream_ids,
            details,
            imported,
        })
    }

    /// Fill missing context window / max output metadata for existing catalog
    /// models from upstream, then models.dev, then the default context window.
    pub async fn enrich_models(&self) -> Result<EnrichModelsResult, AdminError> {
        let models = self
            .core
            .store()
            .list_models(ModelFilter::default())
            .await?;
        let scanned = models.len() as u64;
        let needs_enrichment = |model: &ModelCatalogEntry| {
            model.context_window.is_none()
                || model.max_output_tokens.is_none()
                || modality_missing(&model.input_modalities)
                || modality_missing(&model.output_modalities)
        };
        if !models.iter().any(needs_enrichment) {
            return Ok(EnrichModelsResult {
                scanned,
                updated: 0,
            });
        }
        let providers: HashMap<String, Provider> = self
            .core
            .store()
            .list_providers()
            .await?
            .into_iter()
            .map(|provider| (provider.id.clone(), provider))
            .collect();
        let mut referenced: Vec<String> = HashSet::<String>::from_iter(
            models
                .iter()
                .filter(|model| needs_enrichment(model))
                .map(|model| model.provider_id.clone()),
        )
        .into_iter()
        .collect();
        referenced.sort();
        let adapter = self.core.adapter();
        let mut upstream_maps: HashMap<String, ProviderModelMetadata> = HashMap::new();
        for provider_id in referenced {
            let Some(provider) = providers.get(&provider_id) else {
                continue;
            };
            if !provider.enabled {
                continue;
            }
            let Some(key) = self.select_provider_key(&provider_id, None).await? else {
                continue;
            };
            let plaintext = match self.key_plaintext(&key).await {
                Ok(plaintext) => plaintext,
                Err(err) => {
                    tracing::debug!(
                        provider_id = %provider_id,
                        error = %err,
                        "enrich: provider key unavailable; skipping upstream metadata"
                    );
                    continue;
                }
            };
            let timeout_ms = provider.timeout_ms.clamp(1_000, ENRICH_LIST_TIMEOUT_MAX_MS) as u64;
            let proxy = self.core.provider_proxy(&provider_id).await;
            match adapter
                .list_models(
                    &provider.base_url,
                    plaintext.as_str(),
                    timeout_ms,
                    Some(&proxy),
                )
                .await
            {
                Ok(list) => {
                    let mut map = HashMap::new();
                    for model in list {
                        map.entry(model.id).or_insert(UpstreamMetadata {
                            context_window: model.context_window,
                            max_output_tokens: model.max_output_tokens,
                            input_modalities: model.input_modalities,
                            output_modalities: model.output_modalities,
                        });
                    }
                    upstream_maps.insert(provider_id, map);
                }
                Err(err) => {
                    tracing::debug!(
                        provider_id = %provider_id,
                        error = %err,
                        "enrich: upstream model listing failed; continuing without it"
                    );
                }
            }
        }

        struct Pending {
            model: ModelCatalogEntry,
            context_window: Option<i64>,
            max_output_tokens: Option<i64>,
            input_modalities: Option<Value>,
            output_modalities: Option<Value>,
        }
        let mut pending: Vec<Pending> = models
            .into_iter()
            .filter(|model| needs_enrichment(model))
            .map(|model| Pending {
                context_window: model.context_window,
                max_output_tokens: model.max_output_tokens,
                input_modalities: model.input_modalities.clone(),
                output_modalities: model.output_modalities.clone(),
                model,
            })
            .collect();

        for candidate in &mut pending {
            let upstream = upstream_maps
                .get(&candidate.model.provider_id)
                .and_then(|map| {
                    map.get(&candidate.model.upstream_name)
                        .or_else(|| map.get(&candidate.model.public_name))
                });
            if let Some(upstream) = upstream {
                if candidate.context_window.is_none() {
                    candidate.context_window = upstream.context_window;
                }
                if candidate.max_output_tokens.is_none() {
                    candidate.max_output_tokens = upstream.max_output_tokens;
                }
                if modality_missing(&candidate.input_modalities) {
                    if let Some(modalities) = &upstream.input_modalities {
                        candidate.input_modalities = Some(modality_list_to_value(modalities));
                    }
                }
                if modality_missing(&candidate.output_modalities) {
                    if let Some(modalities) = &upstream.output_modalities {
                        candidate.output_modalities = Some(modality_list_to_value(modalities));
                    }
                }
            }
        }

        if pending.iter().any(|candidate| {
            candidate.context_window.is_none() || candidate.max_output_tokens.is_none()
        }) {
            let catalog = self.core.models_dev().catalog().await;
            for candidate in &mut pending {
                if candidate.context_window.is_some() && candidate.max_output_tokens.is_some() {
                    continue;
                }
                let provider_name = providers
                    .get(&candidate.model.provider_id)
                    .map(|provider| provider.name.as_str())
                    .unwrap_or("");
                let found = catalog
                    .lookup(&candidate.model.upstream_name, provider_name)
                    .or_else(|| catalog.lookup(&candidate.model.public_name, provider_name));
                if let Some(found) = found {
                    if candidate.context_window.is_none() {
                        candidate.context_window = found.context;
                    }
                    if candidate.max_output_tokens.is_none() {
                        candidate.max_output_tokens = found.output;
                    }
                }
            }
        }

        let mut updated = 0u64;
        for candidate in pending {
            let new_context = candidate.context_window.or(Some(DEFAULT_CONTEXT_WINDOW));
            let new_input_modalities = Some(match candidate.input_modalities {
                None | Some(Value::Null) => default_input_modalities(),
                Some(value) => value,
            });
            let new_output_modalities = Some(match candidate.output_modalities {
                None | Some(Value::Null) => default_output_modalities(),
                Some(value) => value,
            });
            let context_changed = new_context != candidate.model.context_window;
            let max_output_changed =
                candidate.max_output_tokens != candidate.model.max_output_tokens;
            let input_modalities_changed = new_input_modalities != candidate.model.input_modalities;
            let output_modalities_changed =
                new_output_modalities != candidate.model.output_modalities;
            if !context_changed
                && !max_output_changed
                && !input_modalities_changed
                && !output_modalities_changed
            {
                continue;
            }
            let mut patch = ModelPatch::default();
            if context_changed {
                patch.context_window = Some(new_context);
            }
            if max_output_changed {
                patch.max_output_tokens = Some(candidate.max_output_tokens);
            }
            if input_modalities_changed {
                patch.input_modalities = Some(new_input_modalities);
            }
            if output_modalities_changed {
                patch.output_modalities = Some(new_output_modalities);
            }
            self.core
                .store()
                .update_model(&candidate.model.id, patch)
                .await?;
            updated += 1;
        }
        if updated > 0 {
            self.reload_after_write().await;
        }
        Ok(EnrichModelsResult { scanned, updated })
    }

    pub async fn list_models(
        &self,
        provider_id: Option<&str>,
        enabled: Option<bool>,
    ) -> Result<Vec<ModelCatalogEntry>, AdminError> {
        Ok(self
            .core
            .store()
            .list_models(ModelFilter {
                provider_id: provider_id.map(str::to_string),
                enabled,
            })
            .await?)
    }

    pub async fn create_model(
        &self,
        input: CreateModelInput,
    ) -> Result<ModelCatalogEntry, AdminError> {
        let public_name = validate_non_empty("public_name", &input.public_name)?;
        let upstream_name = validate_non_empty("upstream_name", &input.upstream_name)?;
        self.ensure_provider_reference(&input.provider_id).await?;
        let new_model = NewModel {
            public_name,
            provider_id: input.provider_id,
            upstream_name,
            enabled: input.enabled.unwrap_or(true),
            context_window: input.context_window,
            max_output_tokens: input.max_output_tokens,
            input_modalities: input.input_modalities,
            output_modalities: input.output_modalities,
            capabilities: input.capabilities,
            pricing: input.pricing,
            source: input.source.unwrap_or_default(),
            discovered_meta: input.discovered_meta,
        };
        let model = self.core.store().create_model(new_model).await?;
        self.reload_after_write().await;
        Ok(model)
    }

    pub async fn get_model(&self, id: &str) -> Result<ModelCatalogEntry, AdminError> {
        self.core
            .store()
            .get_model(id)
            .await?
            .ok_or_else(|| AdminError::NotFound(format!("model {id} not found")))
    }

    pub async fn update_model(
        &self,
        id: &str,
        input: UpdateModelInput,
    ) -> Result<ModelCatalogEntry, AdminError> {
        let _existing = self.get_model(id).await?;
        let mut patch = ModelPatch::default();
        if let Some(public_name) = input.public_name {
            patch.public_name = Some(validate_non_empty("public_name", &public_name)?);
        }
        if let Some(provider_id) = input.provider_id {
            self.ensure_provider_reference(&provider_id).await?;
            patch.provider_id = Some(provider_id);
        }
        if let Some(upstream_name) = input.upstream_name {
            patch.upstream_name = Some(validate_non_empty("upstream_name", &upstream_name)?);
        }
        if let Some(enabled) = input.enabled {
            patch.enabled = Some(enabled);
        }
        if let Some(value) = input.context_window {
            patch.context_window = Some(value);
        }
        if let Some(value) = input.max_output_tokens {
            patch.max_output_tokens = Some(value);
        }
        if let Some(value) = input.input_modalities {
            patch.input_modalities = Some(value);
        }
        if let Some(value) = input.output_modalities {
            patch.output_modalities = Some(value);
        }
        if let Some(value) = input.capabilities {
            patch.capabilities = Some(value);
        }
        if let Some(value) = input.pricing {
            patch.pricing = Some(value);
        }
        if let Some(source) = input.source {
            patch.source = Some(source);
        }
        if let Some(value) = input.discovered_meta {
            patch.discovered_meta = Some(value);
        }
        let model = self.core.store().update_model(id, patch).await?;
        self.reload_after_write().await;
        Ok(model)
    }

    pub async fn delete_model(&self, id: &str) -> Result<(), AdminError> {
        self.core.store().delete_model(id).await?;
        self.reload_after_write().await;
        Ok(())
    }
}
