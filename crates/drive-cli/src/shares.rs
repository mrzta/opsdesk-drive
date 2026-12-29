use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateShareRequest {
    pub node_id: Uuid,
    pub encrypted_payload_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateShareResponse {
    pub id: Uuid,
    #[serde(default)]
    pub expires_at: Option<i64>,
}
