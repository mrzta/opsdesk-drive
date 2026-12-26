use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareCreateRequestDto {
    pub node_id: Uuid,
    pub encrypted_payload_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShareCreateResponseDto {
    pub id: Uuid,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SharePageUploadDto {
    pub encrypted_page_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShareResult {
    pub share_id: String,
    pub url: String,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareListEntryDto {
    pub id: Uuid,
    pub node_id: Uuid,
    pub created: i64,
    pub expires: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShareSummary {
    pub share_id: String,
    pub node_id: String,
    pub created: i64,
    pub expires: Option<i64>,
}
