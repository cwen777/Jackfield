use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelSource {
    #[default]
    Manual,
    Discovered,
}

impl ModelSource {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Discovered => "discovered",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "manual" => Some(Self::Manual),
            "discovered" => Some(Self::Discovered),
            _ => None,
        }
    }
}

/// Model catalog entry: public name routing plus metadata.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ModelCatalogEntry {
    pub id: String,
    pub public_name: String,
    pub provider_id: String,
    pub upstream_name: String,
    pub enabled: bool,
    pub context_window: Option<i64>,
    pub max_output_tokens: Option<i64>,
    pub input_modalities: Option<Value>,
    pub output_modalities: Option<Value>,
    pub capabilities: Option<Value>,
    pub pricing: Option<Value>,
    pub source: ModelSource,
    pub discovered_meta: Option<Value>,
    pub created_at: i64,
    pub updated_at: i64,
}
