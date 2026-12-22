//! models.dev metadata catalog: cached lookup of context window / max output tokens.
//!
//! Resolution order for the catalog source:
//! 1. in-memory cache
//! 2. fresh disk cache at `<data_dir>/models-dev-cache.json` (< 24h old)
//! 3. remote fetch from `RELAY_MODELS_DEV_URL` (comma-separated) or the built-in
//!    primary/fallback URLs; stale disk cache is used if every fetch fails.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::now_ms;

pub const DEFAULT_MODELS_DEV_URLS: [&str; 2] = [
    "https://models.opencode.ai/api.json",
    "https://models.dev/api.json",
];
pub const MODELS_DEV_CACHE_FILE: &str = "models-dev-cache.json";
pub const MODELS_DEV_CACHE_TTL_MS: i64 = 24 * 60 * 60 * 1000;

const MAX_METADATA_VALUE: i64 = 100_000_000;
const MIN_FUZZY_LENGTH: usize = 4;
const FIRST_PARTY_PROVIDERS: [&str; 7] = [
    "deepseek",
    "openai",
    "anthropic",
    "google",
    "xai",
    "meta",
    "mistral",
];

/// Trimmed metadata for one catalog model.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    #[serde(default)]
    pub context: Option<i64>,
    #[serde(default)]
    pub output: Option<i64>,
    #[serde(default)]
    pub canonical: Option<String>,
}

impl CatalogEntry {
    fn result(&self) -> Option<LookupResult> {
        if self.context.is_none() && self.output.is_none() {
            return None;
        }
        Some(LookupResult {
            context: self.context,
            output: self.output,
        })
    }
}

/// Resolved metadata from a models.dev lookup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LookupResult {
    pub context: Option<i64>,
    pub output: Option<i64>,
}

/// In-memory catalog indexed by provider slug and lowercase model id.
#[derive(Debug, Clone, Default)]
pub struct Catalog {
    index: HashMap<String, HashMap<String, CatalogEntry>>,
    canonical_index: HashMap<String, Vec<(String, String)>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CacheFile {
    fetched_at_ms: i64,
    #[serde(default)]
    index: HashMap<String, HashMap<String, CatalogEntry>>,
}

/// Configuration for the models.dev catalog service.
#[derive(Debug, Clone)]
pub struct ModelsDevConfig {
    pub disabled: bool,
    pub urls: Vec<String>,
    pub cache_path: PathBuf,
    pub cache_ttl_ms: i64,
}

impl ModelsDevConfig {
    pub fn from_env(data_dir: &Path) -> Self {
        let disabled = std::env::var("RELAY_DISABLE_MODELS_METADATA")
            .map(|value| {
                matches!(
                    value.trim().to_ascii_lowercase().as_str(),
                    "1" | "true" | "yes"
                )
            })
            .unwrap_or(false);
        let urls = match std::env::var("RELAY_MODELS_DEV_URL") {
            Ok(raw) => raw
                .split(',')
                .map(str::trim)
                .filter(|part| !part.is_empty())
                .map(str::to_string)
                .collect(),
            Err(_) => DEFAULT_MODELS_DEV_URLS
                .iter()
                .map(|url| (*url).to_string())
                .collect(),
        };
        Self {
            disabled,
            urls,
            cache_path: data_dir.join(MODELS_DEV_CACHE_FILE),
            cache_ttl_ms: MODELS_DEV_CACHE_TTL_MS,
        }
    }

    /// Offline config for tests: no disk cache, no network, always empty.
    pub fn disabled(data_dir: &Path) -> Self {
        Self {
            disabled: true,
            urls: Vec::new(),
            cache_path: data_dir.join(MODELS_DEV_CACHE_FILE),
            cache_ttl_ms: MODELS_DEV_CACHE_TTL_MS,
        }
    }

    /// Offline-safe config with explicit URLs (empty list = no network fetch).
    pub fn from_urls(data_dir: &Path, urls: Vec<String>) -> Self {
        Self {
            disabled: false,
            urls,
            cache_path: data_dir.join(MODELS_DEV_CACHE_FILE),
            cache_ttl_ms: MODELS_DEV_CACHE_TTL_MS,
        }
    }
}

/// Loads and caches the models.dev catalog; `catalog()` is cheap after the
/// first load.
pub struct ModelsDevService {
    config: ModelsDevConfig,
    client: reqwest::Client,
    cache: RwLock<Option<Arc<Catalog>>>,
    load_lock: tokio::sync::Mutex<()>,
}

impl ModelsDevService {
    pub fn new(config: ModelsDevConfig) -> Self {
        let client = reqwest::Client::builder()
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .connect_timeout(Duration::from_secs(5))
            .timeout(Duration::from_secs(15))
            .build()
            .expect("failed to build models.dev http client");
        Self {
            config,
            client,
            cache: RwLock::new(None),
            load_lock: tokio::sync::Mutex::new(()),
        }
    }

    pub fn config(&self) -> &ModelsDevConfig {
        &self.config
    }

    /// Return the catalog, loading it once from memory, disk, or network.
    pub async fn catalog(&self) -> Arc<Catalog> {
        if let Some(cached) = self.memory_cache() {
            return cached;
        }
        let _guard = self.load_lock.lock().await;
        if let Some(cached) = self.memory_cache() {
            return cached;
        }
        match self.load().await {
            Some(catalog) => {
                self.store_memory(catalog.clone());
                catalog
            }
            None => Arc::new(Catalog::default()),
        }
    }

    fn memory_cache(&self) -> Option<Arc<Catalog>> {
        self.cache
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn store_memory(&self, catalog: Arc<Catalog>) {
        *self
            .cache
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(catalog);
    }

    async fn load(&self) -> Option<Arc<Catalog>> {
        if self.config.disabled {
            return Some(Arc::new(Catalog::default()));
        }
        let now = now_ms();
        let disk = self.read_disk_cache();
        let mut stale: Option<Arc<Catalog>> = None;
        if let Some((fetched_at, catalog)) = disk {
            let catalog = Arc::new(catalog);
            if now.saturating_sub(fetched_at) < self.config.cache_ttl_ms {
                return Some(catalog);
            }
            stale = Some(catalog);
        }
        for url in &self.config.urls {
            match self.fetch_catalog(url).await {
                Ok(catalog) if !catalog.is_empty() => {
                    self.write_disk_cache(&catalog, now_ms());
                    return Some(Arc::new(catalog));
                }
                Ok(_) => {
                    tracing::debug!(url = %url, "models.dev response has no entries");
                }
                Err(err) => {
                    tracing::debug!(url = %url, error = %err, "models.dev fetch failed");
                }
            }
        }
        if let Some(stale) = stale {
            tracing::warn!("models.dev fetch failed; using stale disk cache");
            return Some(stale);
        }
        None
    }

    async fn fetch_catalog(&self, url: &str) -> Result<Catalog, String> {
        let response = self
            .client
            .get(url)
            .send()
            .await
            .map_err(|err| err.to_string())?;
        if !response.status().is_success() {
            return Err(format!("status {}", response.status().as_u16()));
        }
        let value: Value = response.json().await.map_err(|err| err.to_string())?;
        if !value.is_object() {
            return Err("response is not a JSON object".to_string());
        }
        Ok(Catalog::from_api_json(&value))
    }

    fn read_disk_cache(&self) -> Option<(i64, Catalog)> {
        let text = std::fs::read_to_string(&self.config.cache_path).ok()?;
        let value: Value = serde_json::from_str(&text).ok()?;
        let file: CacheFile = serde_json::from_value(value).ok()?;
        let catalog = Catalog::from_index(file.index);
        if catalog.is_empty() {
            return None;
        }
        Some((file.fetched_at_ms, catalog))
    }

    fn write_disk_cache(&self, catalog: &Catalog, fetched_at_ms: i64) {
        let file = CacheFile {
            fetched_at_ms,
            index: catalog.index.clone(),
        };
        if let Some(parent) = self.config.cache_path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        match serde_json::to_vec(&file) {
            Ok(bytes) => {
                if let Err(err) = std::fs::write(&self.config.cache_path, bytes) {
                    tracing::warn!(
                        path = %self.config.cache_path.display(),
                        error = %err,
                        "failed to write models.dev disk cache"
                    );
                }
            }
            Err(err) => {
                tracing::warn!(error = %err, "failed to serialize models.dev disk cache");
            }
        }
    }
}

impl Catalog {
    pub fn is_empty(&self) -> bool {
        self.index.values().all(HashMap::is_empty)
    }

    /// Parse the models.dev v1 `api.json` shape:
    /// `{ "<provider>": { "models": { "<id>": { "id", "limit": { "context", "output" }, "canonical_model_id" } } } }`.
    pub fn from_api_json(value: &Value) -> Self {
        let mut index: HashMap<String, HashMap<String, CatalogEntry>> = HashMap::new();
        let Some(root) = value.as_object() else {
            return Self::default();
        };
        for (provider_key, provider_value) in root {
            let Some(models) = provider_value.get("models").and_then(Value::as_object) else {
                continue;
            };
            let provider_slug = normalize_provider_slug(provider_key);
            if provider_slug.is_empty() {
                continue;
            }
            let target = index.entry(provider_slug).or_default();
            for (model_key, model_value) in models {
                let limit = model_value.get("limit");
                let context = limit
                    .and_then(|value| value.get("context"))
                    .and_then(parse_positive_int);
                let output = limit
                    .and_then(|value| value.get("output"))
                    .and_then(parse_positive_int);
                let canonical = model_value
                    .get("canonical_model_id")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|value| !value.is_empty())
                    .map(str::to_string);
                if context.is_none() && output.is_none() && canonical.is_none() {
                    continue;
                }
                let key_lower = model_key.trim().to_lowercase();
                if key_lower.is_empty() {
                    continue;
                }
                let entry = CatalogEntry {
                    context,
                    output,
                    canonical,
                };
                target.insert(key_lower.clone(), entry.clone());
                if let Some(id) = model_value.get("id").and_then(Value::as_str) {
                    let id_lower = id.trim().to_lowercase();
                    if !id_lower.is_empty() && id_lower != key_lower {
                        target.entry(id_lower).or_insert(entry);
                    }
                }
            }
        }
        Self::from_normalized(index)
    }

    fn from_index(index: HashMap<String, HashMap<String, CatalogEntry>>) -> Self {
        let mut normalized: HashMap<String, HashMap<String, CatalogEntry>> = HashMap::new();
        for (provider, models) in index {
            let provider_slug = normalize_provider_slug(&provider);
            if provider_slug.is_empty() {
                continue;
            }
            let target = normalized.entry(provider_slug).or_default();
            for (model_id, entry) in models {
                let key = model_id.trim().to_lowercase();
                if key.is_empty() {
                    continue;
                }
                let clean = CatalogEntry {
                    context: entry.context.filter(is_sane_value),
                    output: entry.output.filter(is_sane_value),
                    canonical: entry
                        .canonical
                        .map(|value| value.trim().to_string())
                        .filter(|value| !value.is_empty()),
                };
                target.insert(key, clean);
            }
        }
        Self::from_normalized(normalized)
    }

    fn from_normalized(index: HashMap<String, HashMap<String, CatalogEntry>>) -> Self {
        let mut canonical_index: HashMap<String, Vec<(String, String)>> = HashMap::new();
        for (provider, models) in &index {
            for (model_id, entry) in models {
                let Some(canonical) = &entry.canonical else {
                    continue;
                };
                for key in model_candidates(canonical) {
                    let list = canonical_index.entry(key).or_default();
                    let pair = (provider.clone(), model_id.clone());
                    if !list.contains(&pair) {
                        list.push(pair);
                    }
                }
            }
        }
        Self {
            index,
            canonical_index,
        }
    }

    /// Match an upstream model id + provider name against the catalog.
    pub fn lookup(&self, model_id: &str, provider_name: &str) -> Option<LookupResult> {
        let primary = model_candidates(model_id);
        if primary.is_empty() {
            return None;
        }
        let stripped = date_stripped_candidates(&primary);
        let provider_candidates = provider_slug_candidates(provider_name);

        // (a) exact provider slug + exact model id
        for candidate in primary.iter().chain(stripped.iter()) {
            for provider_slug in &provider_candidates {
                if let Some(entry) = self
                    .index
                    .get(provider_slug)
                    .and_then(|models| models.get(candidate))
                {
                    if let Some(result) = entry.result() {
                        return Some(result);
                    }
                }
            }
        }

        // (b) exact model id across all providers
        for candidate in primary.iter().chain(stripped.iter()) {
            let mut matches = Vec::new();
            for (provider, models) in &self.index {
                if let Some(entry) = models.get(candidate) {
                    if entry.result().is_some() {
                        matches.push((provider.as_str(), entry));
                    }
                }
            }
            if let Some(result) = select_cross_provider(matches, &provider_candidates) {
                return Some(result);
            }
        }

        // (c) canonical model id (full id or basename)
        for candidate in primary.iter().chain(stripped.iter()) {
            let mut matches = Vec::new();
            if let Some(entries) = self.canonical_index.get(candidate) {
                for (provider, model) in entries {
                    if let Some(entry) = self
                        .index
                        .get(provider)
                        .and_then(|models| models.get(model))
                    {
                        if entry.result().is_some() {
                            matches.push((provider.as_str(), entry));
                        }
                    }
                }
            }
            if let Some(result) = select_cross_provider(matches, &provider_candidates) {
                return Some(result);
            }
        }

        // (d) conservative fuzzy substring match: only when every match agrees.
        let needle = primary
            .iter()
            .chain(stripped.iter())
            .filter(|candidate| candidate.len() >= MIN_FUZZY_LENGTH)
            .max_by_key(|candidate| candidate.len())?;
        let mut fuzzy: Option<LookupResult> = None;
        for models in self.index.values() {
            for (model, entry) in models {
                if !(model.contains(needle.as_str()) || needle.contains(model.as_str())) {
                    continue;
                }
                let Some(result) = entry.result() else {
                    continue;
                };
                match fuzzy {
                    None => fuzzy = Some(result),
                    Some(existing) if existing == result => {}
                    Some(_) => return None,
                }
            }
        }
        fuzzy
    }
}

fn is_sane_value(value: &i64) -> bool {
    (1..=MAX_METADATA_VALUE).contains(value)
}

fn parse_positive_int(value: &Value) -> Option<i64> {
    let parsed = match value {
        Value::Number(number) => number.as_i64(),
        Value::String(text) => text.trim().parse::<i64>().ok(),
        _ => None,
    }?;
    is_sane_value(&parsed).then_some(parsed)
}

fn push_unique(out: &mut Vec<String>, value: String) {
    if !value.is_empty() && !out.contains(&value) {
        out.push(value);
    }
}

fn model_candidates(model_id: &str) -> Vec<String> {
    let lower = model_id.trim().to_lowercase();
    if lower.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    push_unique(&mut out, lower.clone());
    if let Some((_, rest)) = lower.split_once('/') {
        push_unique(&mut out, rest.trim_start_matches('/').to_string());
    }
    if let Some((_, basename)) = lower.rsplit_once('/') {
        push_unique(&mut out, basename.to_string());
    }
    out
}

fn date_suffix_regex() -> &'static regex::Regex {
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| {
        regex::Regex::new(r"[-@](?:\d{4}-\d{2}-\d{2}|\d{8})$")
            .expect("date suffix regex must compile")
    })
}

fn strip_trailing_date(candidate: &str) -> Option<String> {
    let found = date_suffix_regex().find(candidate)?;
    let stripped = &candidate[..found.start()];
    (!stripped.is_empty()).then(|| stripped.to_string())
}

fn date_stripped_candidates(primary: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for candidate in primary {
        if let Some(stripped) = strip_trailing_date(candidate) {
            push_unique(&mut out, stripped);
        }
    }
    out
}

fn normalize_provider_slug(name: &str) -> String {
    let lower = name.trim().to_lowercase();
    let mut out = String::new();
    let mut last_dash = false;
    for ch in lower.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch);
            last_dash = false;
        } else if !last_dash && !out.is_empty() {
            out.push('-');
            last_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn provider_slug_candidates(provider_name: &str) -> Vec<String> {
    let mut out = Vec::new();
    push_unique(&mut out, provider_name.trim().to_lowercase());
    push_unique(&mut out, normalize_provider_slug(provider_name));
    out
}

fn select_cross_provider(
    matches: Vec<(&str, &CatalogEntry)>,
    provider_candidates: &[String],
) -> Option<LookupResult> {
    if matches.is_empty() {
        return None;
    }
    let first_party: Vec<(&str, &CatalogEntry)> = matches
        .iter()
        .copied()
        .filter(|(provider, _)| FIRST_PARTY_PROVIDERS.contains(provider))
        .collect();
    let mut matches = if first_party.is_empty() {
        matches
    } else {
        first_party
    };
    matches.sort_by(|left, right| left.0.cmp(right.0));
    let first_result = matches[0].1.result()?;
    if matches.len() == 1
        || matches
            .iter()
            .all(|(_, entry)| entry.result() == Some(first_result))
    {
        return Some(first_result);
    }
    if let Some((_, entry)) = matches.iter().find(|(provider, _)| {
        provider_candidates
            .iter()
            .any(|candidate| candidate == provider)
    }) {
        return entry.result();
    }
    Some(first_result)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn catalog_from(value: Value) -> Catalog {
        Catalog::from_api_json(&value)
    }

    #[test]
    fn parses_api_shape_and_limit_fields() {
        let catalog = catalog_from(json!({
            "openai": {
                "models": {
                    "gpt-4o": {
                        "id": "gpt-4o",
                        "limit": {"context": 128000, "output": 16384},
                        "canonical_model_id": "openai/gpt-4o"
                    },
                    "no-limit": {"id": "no-limit"}
                }
            },
            "empty-provider": {"models": {}}
        }));
        let found = catalog.lookup("gpt-4o", "Anything").expect("lookup");
        assert_eq!(
            found,
            LookupResult {
                context: Some(128000),
                output: Some(16384)
            }
        );
        assert!(catalog.lookup("no-limit", "openai").is_none());
    }

    #[test]
    fn provider_slug_exact_match_beats_cross_provider() {
        let catalog = catalog_from(json!({
            "openai": {"models": {"shared": {"limit": {"context": 100, "output": 10}}}},
            "other": {"models": {"shared": {"limit": {"context": 200, "output": 20}}}}
        }));
        let openai = catalog.lookup("shared", "OpenAI").expect("openai");
        assert_eq!(openai.context, Some(100));
        let other = catalog.lookup("other/shared", "Other").expect("other");
        assert_eq!(other.context, Some(200));
    }

    #[test]
    fn candidate_variants_strip_provider_prefix_and_basename() {
        let catalog = catalog_from(json!({
            "deepseek": {"models": {"deepseek-chat": {"limit": {"context": 64000, "output": 8192}}}}
        }));
        assert_eq!(
            catalog
                .lookup("deepseek/deepseek-chat", "Other")
                .map(|r| r.context),
            Some(Some(64000))
        );
        assert_eq!(
            catalog
                .lookup("DeepSeek-Chat", "Unknown")
                .map(|r| r.context),
            Some(Some(64000))
        );
    }

    #[test]
    fn cross_provider_prefers_first_party_when_values_differ() {
        let catalog = catalog_from(json!({
            "openrouter": {"models": {"gpt-4o": {"limit": {"context": 999, "output": 9}}}},
            "openai": {"models": {"gpt-4o": {"limit": {"context": 128000, "output": 16384}}}}
        }));
        // Exact provider match wins when the provider slug matches.
        let exact = catalog.lookup("gpt-4o", "OpenRouter").expect("exact");
        assert_eq!(exact.context, Some(999));
        // Unknown provider falls back to first-party openai.
        let fallback = catalog.lookup("gpt-4o", "Proxy").expect("cross-provider");
        assert_eq!(fallback.context, Some(128000));
    }

    #[test]
    fn cross_provider_equal_values_are_accepted() {
        let catalog = catalog_from(json!({
            "zeta": {"models": {"shared": {"limit": {"context": 100, "output": 10}}}},
            "alpha": {"models": {"shared": {"limit": {"context": 100, "output": 10}}}}
        }));
        let found = catalog.lookup("shared", "Proxy").expect("lookup");
        assert_eq!(found.context, Some(100));
    }

    #[test]
    fn canonical_match_resolves_unknown_model_key() {
        let catalog = catalog_from(json!({
            "anthropic": {
                "models": {
                    "internal-id": {
                        "limit": {"context": 200000, "output": 8192},
                        "canonical_model_id": "anthropic/claude-sonnet"
                    }
                }
            }
        }));
        let found = catalog.lookup("claude-sonnet", "Other").expect("canonical");
        assert_eq!(found.context, Some(200000));
    }

    #[test]
    fn canonical_and_date_suffix_lookup() {
        let catalog = catalog_from(json!({
            "anthropic": {
                "models": {
                    "claude-sonnet": {
                        "limit": {"context": 200000, "output": 8192},
                        "canonical_model_id": "anthropic/claude-sonnet"
                    },
                    "canonical-alias": {
                        "limit": {"context": 150000, "output": 4096},
                        "canonical_model_id": "anthropic/claude-sonnet"
                    }
                }
            }
        }));
        let by_date = catalog
            .lookup("claude-sonnet-20241022", "Other")
            .expect("date stripped");
        assert_eq!(by_date.context, Some(200000));
        let by_canonical = catalog.lookup("claude-sonnet", "Other").expect("canonical");
        assert_eq!(by_canonical.context, Some(200000));
    }

    #[test]
    fn invalid_values_are_ignored() {
        let catalog = catalog_from(json!({
            "openai": {
                "models": {
                    "bad": {"limit": {"context": 0, "output": 200000000}},
                    "valid": {"limit": {"context": "128000", "output": 4096}}
                }
            }
        }));
        assert!(catalog.lookup("bad", "openai").is_none());
        let valid = catalog.lookup("valid", "openai").expect("valid");
        assert_eq!(valid.context, Some(128000));
        assert_eq!(valid.output, Some(4096));
    }
}
