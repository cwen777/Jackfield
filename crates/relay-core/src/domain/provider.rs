use std::fmt;

use serde::{Deserialize, Serialize};

use crate::secrets::redact;

/// Strategy used to pick an upstream key within a provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeyStrategy {
    #[default]
    RoundRobin,
    Weighted,
    Failover,
}

impl KeyStrategy {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RoundRobin => "round_robin",
            Self::Weighted => "weighted",
            Self::Failover => "failover",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "round_robin" => Some(Self::RoundRobin),
            "weighted" => Some(Self::Weighted),
            "failover" => Some(Self::Failover),
            _ => None,
        }
    }
}

/// Outbound proxy selection for a provider.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    #[default]
    Direct,
    Clash,
    Manual,
}

impl ProxyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Direct => "direct",
            Self::Clash => "clash",
            Self::Manual => "manual",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "direct" => Some(Self::Direct),
            "clash" => Some(Self::Clash),
            "manual" => Some(Self::Manual),
            _ => None,
        }
    }
}

/// Upstream provider definition.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub enabled: bool,
    pub key_strategy: KeyStrategy,
    pub timeout_ms: i64,
    pub max_retries: i64,
    pub max_concurrency: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub proxy_username: Option<String>,
    pub has_proxy_password: bool,
}

/// Provider key metadata. Never contains the plaintext or sealed key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderKey {
    pub id: String,
    pub provider_id: String,
    pub label: String,
    pub key_hint: String,
    pub weight: i64,
    pub enabled: bool,
    pub cooldown_until: i64,
    pub last_error_code: Option<u16>,
    pub created_at: i64,
    pub updated_at: i64,
}

fn default_weight() -> i64 {
    1
}

/// Input for adding an upstream key. Debug output is redacted.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApiKeyInput {
    #[serde(default)]
    pub label: String,
    pub api_key: String,
    #[serde(default = "default_weight")]
    pub weight: i64,
}

impl fmt::Debug for ApiKeyInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiKeyInput")
            .field("label", &self.label)
            .field("api_key", &redact::hint(&self.api_key))
            .field("weight", &self.weight)
            .finish()
    }
}
