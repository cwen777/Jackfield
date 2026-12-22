use serde::{Deserialize, Serialize};

/// Model group: a reusable named set of catalog model ids bound to virtual keys.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelGroup {
    pub id: i64,
    pub name: String,
    pub description: String,
    pub model_ids: Vec<String>,
    pub created_at: i64,
    pub updated_at: i64,
}
