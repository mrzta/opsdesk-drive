use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Opaque zero-knowledge key envelope stored in `/api/v1/keystore/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStoreRecord {
    pub cipher_suite: String,
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    pub pq_public_key_b64: String,
    pub wrapped_pq_secret_key_b64: String,
}

/// Ordered chunk reference stored for a file node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

/// Request payload for `POST /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeRequest {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    #[serde(default)]
    pub chunks: Vec<ChunkRef>,
}

/// Response payload for `POST /api/v1/nodes` and `GET /api/v1/nodes/{node_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeResponse {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub chunks: Vec<ChunkRef>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

/// Single delta event in `GET /api/v1/sync/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEventDto {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: String,
    pub created_at: i64,
}

/// Response payload for `GET /api/v1/sync/changes?since=<seq_id>&limit=<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesResponse {
    pub events: Vec<SyncEventDto>,
    pub latest_seq: i64,
}

/// Response payload for `PUT /api/v1/blobs/{blob_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUploadResponse {
    pub blob_id: Uuid,
    pub size_bytes: u64,
}
