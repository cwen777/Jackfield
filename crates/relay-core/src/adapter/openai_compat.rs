use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use super::{
    AdapterError, AdapterRequest, AdapterResponse, DiscoveredModel, ProviderAdapter, TestResult,
};
use crate::config::ProxyConfig;
use crate::secrets::{redact, sha256_hex};
use async_trait::async_trait;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde_json::{json, Value};

const BODY_SNIPPET_CHARS: usize = 512;
const MAX_ERROR_BODY_CHARS: usize = 4 * 1024 * 1024;
const MAX_CACHED_CLIENTS: usize = 32;

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum ClientKey {
    Direct,
    Proxy {
        url: String,
        username: Option<String>,
        password_hash: Option<String>,
    },
}

fn client_key(proxy: Option<&ProxyConfig>) -> ClientKey {
    match proxy {
        None | Some(ProxyConfig::Direct) => ClientKey::Direct,
        Some(ProxyConfig::Proxy {
            url,
            username,
            password,
        }) => ClientKey::Proxy {
            url: url.clone(),
            username: username.clone(),
            password_hash: password
                .as_ref()
                .map(|secret| sha256_hex(secret.as_bytes())),
        },
    }
}

fn build_client(proxy: Option<&ProxyConfig>) -> Result<reqwest::Client, AdapterError> {
    let mut builder = reqwest::Client::builder()
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .pool_max_idle_per_host(64);
    match proxy {
        None | Some(ProxyConfig::Direct) => {
            builder = builder.no_proxy();
        }
        Some(ProxyConfig::Proxy {
            url,
            username,
            password,
        }) => {
            let mut proxy = reqwest::Proxy::all(url.as_str())
                .map_err(|err| AdapterError::InvalidRequest(format!("invalid proxy url: {err}")))?;
            if username.is_some() || password.is_some() {
                let user = username.as_deref().unwrap_or("");
                let pass = password.as_ref().map(|value| value.as_str()).unwrap_or("");
                proxy = proxy.basic_auth(user, pass);
            }
            builder = builder.proxy(proxy);
        }
    }
    builder.build().map_err(|err| {
        AdapterError::Connect(format!("failed to build upstream http client: {err}"))
    })
}

/// OpenAI-compatible upstream adapter (chat completions and model listing).
pub struct OpenAiCompat {
    clients: Mutex<HashMap<ClientKey, reqwest::Client>>,
    injected_client: Option<reqwest::Client>,
}

impl OpenAiCompat {
    pub fn new() -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            injected_client: None,
        }
    }

    pub fn with_client(client: reqwest::Client) -> Self {
        Self {
            clients: Mutex::new(HashMap::new()),
            injected_client: Some(client),
        }
    }

    fn client_for(&self, proxy: Option<&ProxyConfig>) -> Result<reqwest::Client, AdapterError> {
        if let Some(client) = &self.injected_client {
            return Ok(client.clone());
        }
        let key = client_key(proxy);
        {
            let guard = self
                .clients
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if let Some(client) = guard.get(&key) {
                return Ok(client.clone());
            }
        }
        let client = build_client(proxy)?;
        let mut guard = self
            .clients
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.len() >= MAX_CACHED_CLIENTS {
            guard.clear();
        }
        guard.insert(key, client.clone());
        Ok(client)
    }

    fn endpoint(base_url: &str, path: &str) -> String {
        format!("{}/{}", base_url.trim_end_matches('/'), path)
    }
}

impl Default for OpenAiCompat {
    fn default() -> Self {
        Self::new()
    }
}

fn map_transport_error(err: reqwest::Error) -> AdapterError {
    if err.is_timeout() {
        AdapterError::Timeout(err.to_string())
    } else {
        AdapterError::Connect(err.to_string())
    }
}

fn truncate_text(text: &str, max_chars: usize) -> String {
    text.chars().take(max_chars).collect()
}

async fn status_error(response: reqwest::Response, api_key: &str) -> AdapterError {
    let status = response.status().as_u16();
    let text = response.text().await.unwrap_or_default();
    let snippet = truncate_text(&text, BODY_SNIPPET_CHARS);
    let snippet = redact::scrub(&snippet, &[api_key]);
    AdapterError::Status {
        status,
        body_snippet: snippet,
        body: truncate_text(&text, MAX_ERROR_BODY_CHARS),
    }
}

#[async_trait]
impl ProviderAdapter for OpenAiCompat {
    fn name(&self) -> &'static str {
        "openai_compat"
    }

    async fn chat_completions(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        request: AdapterRequest,
        proxy: Option<&ProxyConfig>,
    ) -> Result<AdapterResponse, AdapterError> {
        let client = self.client_for(proxy)?;
        let url = Self::endpoint(base_url, "chat/completions");
        let mut body = request.body;
        {
            let obj = body.as_object_mut().ok_or_else(|| {
                AdapterError::InvalidRequest("request body must be a JSON object".to_string())
            })?;
            obj.insert("model".to_string(), Value::String(request.upstream_model));
            if request.stream {
                obj.insert("stream".to_string(), Value::Bool(true));
                let options = obj
                    .entry("stream_options".to_string())
                    .or_insert_with(|| json!({}));
                if !options.is_object() {
                    *options = json!({});
                }
                if let Some(map) = options.as_object_mut() {
                    map.insert("include_usage".to_string(), Value::Bool(true));
                }
            }
        }
        let builder = client
            .post(&url)
            .header(AUTHORIZATION, format!("Bearer {api_key}"))
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json")
            .json(&body);
        let timeout = Duration::from_millis(timeout_ms.max(1));
        let response = if request.stream {
            tokio::time::timeout(timeout, builder.send())
                .await
                .map_err(|_| {
                    AdapterError::Timeout(format!(
                        "upstream headers timed out after {timeout_ms}ms"
                    ))
                })?
                .map_err(map_transport_error)?
        } else {
            builder
                .timeout(timeout)
                .send()
                .await
                .map_err(map_transport_error)?
        };
        if !response.status().is_success() {
            return Err(status_error(response, api_key).await);
        }
        let status = response.status().as_u16();
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .map(str::to_string);
        Ok(AdapterResponse {
            status,
            content_type,
            response,
        })
    }

    async fn list_models(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        proxy: Option<&ProxyConfig>,
    ) -> Result<Vec<DiscoveredModel>, AdapterError> {
        let client = self.client_for(proxy)?;
        let url = Self::endpoint(base_url, "models");
        let response = client
            .get(&url)
            .header(AUTHORIZATION, format!("Bearer {api_key}"))
            .header(ACCEPT, "application/json")
            .timeout(Duration::from_millis(timeout_ms.max(1)))
            .send()
            .await
            .map_err(map_transport_error)?;
        if !response.status().is_success() {
            return Err(status_error(response, api_key).await);
        }
        let payload: Value = response
            .json()
            .await
            .map_err(|err| AdapterError::Decode(err.to_string()))?;
        let data = payload
            .get("data")
            .and_then(Value::as_array)
            .ok_or_else(|| AdapterError::Decode("model list missing data array".to_string()))?;
        let mut models = Vec::with_capacity(data.len());
        for item in data {
            if let Some(model) = DiscoveredModel::from_item(item) {
                models.push(model);
            }
        }
        Ok(models)
    }

    async fn test_connection(
        &self,
        base_url: &str,
        api_key: &str,
        timeout_ms: u64,
        proxy: Option<&ProxyConfig>,
    ) -> Result<TestResult, AdapterError> {
        let started = Instant::now();
        let result = self.list_models(base_url, api_key, timeout_ms, proxy).await;
        let latency_ms = started.elapsed().as_millis() as u64;
        Ok(match result {
            Ok(_) => TestResult {
                ok: true,
                status: Some(200),
                latency_ms,
                error: None,
            },
            Err(err) => TestResult {
                ok: false,
                status: err.status(),
                latency_ms,
                error: Some(err.to_string()),
            },
        })
    }
}
