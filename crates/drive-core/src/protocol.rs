use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Opaque zero-knowledge key envelope stored on the server so any client with the user's
/// password can re-derive the KEK and unlock the `master_key` and hybrid PQ identity keypair.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultKeyBundle {
    pub cipher_suite: String,
    pub salt: Vec<u8>,
    pub encrypted_master_key: Vec<u8>,
    pub pq_public_key: Vec<u8>,
    pub encrypted_pq_secret_key: Vec<u8>,
}

/// Ordered chunk reference supplied when committing a file node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRef {
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

/// Chunk row returned when fetching a node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRecord {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

/// Request payload for `POST /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeRequest {
    #[serde(default)]
    pub id: Option<Uuid>,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub is_dir: bool,
    pub encrypted_meta: Vec<u8>,
    #[serde(default)]
    pub chunks: Vec<ChunkRef>,
}

/// Response payload for `POST /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeResponse {
    pub id: Uuid,
    pub seq_id: i64,
}

/// Response payload for `GET /api/v1/nodes/:node_id`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeResponse {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta: Vec<u8>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
    pub chunks: Vec<ChunkRecord>,
}

/// Single delta event in `GET /api/v1/sync/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEventRecord {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: String,
    pub created_at: i64,
}

/// Response payload for `GET /api/v1/sync/changes?since=<seq_id>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncChangesResponse {
    pub cursor: i64,
    pub changes: Vec<SyncEventRecord>,
}
