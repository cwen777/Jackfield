use serde::{Deserialize, Serialize};

/// Downstream virtual key metadata. key_hash is stored for lookup and the
/// plaintext is never part of this struct; has_plaintext only records whether
/// a stored plaintext exists for the admin reveal endpoint.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VirtualKey {
    pub id: String,
    pub name: String,
    pub key_prefix: String,
    pub key_hash: String,
    pub key_hint: String,
    pub enabled: bool,
    pub expires_at: Option<i64>,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: Option<i64>,
    pub allowed_model_ids: Vec<String>,
    pub allowed_models: Vec<String>,
    pub group_id: Option<i64>,
    pub group_name: Option<String>,
    pub has_plaintext: bool,
}
