use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    crypto::{decrypt_bytes, encrypt_bytes, KEY_LEN},
    error::CoreError,
    metadata::FileMetadata,
    pq::{pq_open, pq_seal, PqPublicKey, PqSecretKey},
};

/// Discriminator for nodes stored in the blind virtual filesystem tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    File,
    Directory,
}

/// Client-only metadata for a virtual directory node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryMetadata {
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
}

/// Encrypted payload representing either a file or a directory in the virtual tree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeMetadata {
    File(FileMetadata),
    Directory(DirectoryMetadata),
}

impl NodeMetadata {
    /// Return the plaintext display name of this node.
    pub fn name(&self) -> &str {
        match self {
            NodeMetadata::File(f) => &f.name,
            NodeMetadata::Directory(d) => &d.name,
        }
    }
}

/// Blind hierarchy record stored by a backend without ever exposing filenames or paths.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub kind: NodeKind,
    pub encrypted_meta: Vec<u8>,
    pub version: u64,
    pub deleted: bool,
}

/// Serialize `meta` to JSON and encrypt it symmetrically with `master_key` using AES-256-GCM.
pub fn encrypt_node_metadata(
    master_key: &[u8; KEY_LEN],
    meta: &NodeMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = serde_json::to_vec(meta)?;
    encrypt_bytes(master_key, &json)
}

/// Decrypt a symmetrically encrypted [`NodeMetadata`] payload using `master_key`.
pub fn decrypt_node_metadata(
    master_key: &[u8; KEY_LEN],
    encrypted: &[u8],
) -> Result<NodeMetadata, CoreError> {
    let json = decrypt_bytes(master_key, encrypted)?;
    Ok(serde_json::from_slice(&json)?)
}

/// Serialize `meta` to JSON and seal it with hybrid post-quantum encryption
/// (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`).
pub fn encrypt_node_metadata_pq(
    recipient_pk: &PqPublicKey,
    meta: &NodeMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = serde_json::to_vec(meta)?;
    pq_seal(&json, recipient_pk)
}

/// Open a hybrid post-quantum sealed [`NodeMetadata`] envelope.
pub fn decrypt_node_metadata_pq(
    recipient_sk: &PqSecretKey,
    envelope: &[u8],
) -> Result<NodeMetadata, CoreError> {
    let json = pq_open(envelope, recipient_sk)?;
    Ok(serde_json::from_slice(&json)?)
}

/// Reconstruct the absolute virtual path of `node_id` (e.g. `"/Photos/2026/img.jpg"`) by
/// walking ancestors up to the root and decrypting each node's metadata with `master_key`.
pub fn resolve_path(
    nodes: &HashMap<Uuid, NodeRecord>,
    master_key: &[u8; KEY_LEN],
    node_id: Uuid,
) -> Result<String, CoreError> {
    resolve_path_with(nodes, node_id, |encrypted| {
        decrypt_node_metadata(master_key, encrypted)
    })
}

/// Reconstruct the absolute virtual path of `node_id` using a hybrid post-quantum secret key.
pub fn resolve_path_pq(
    nodes: &HashMap<Uuid, NodeRecord>,
    recipient_sk: &PqSecretKey,
    node_id: Uuid,
) -> Result<String, CoreError> {
    resolve_path_with(nodes, node_id, |encrypted| {
        decrypt_node_metadata_pq(recipient_sk, encrypted)
    })
}

fn resolve_path_with<F>(
    nodes: &HashMap<Uuid, NodeRecord>,
    node_id: Uuid,
    decrypt: F,
) -> Result<String, CoreError>
where
    F: Fn(&[u8]) -> Result<NodeMetadata, CoreError>,
{
    let mut segments = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            return Err(CoreError::CycleDetected(id));
        }

        let record = nodes.get(&id).ok_or(CoreError::NodeNotFound(id))?;
        let meta = decrypt(&record.encrypted_meta)?;
        segments.push(meta.name().to_string());
        current = record.parent_id;
    }

    segments.reverse();
    Ok(format!("/{}", segments.join("/")))
}

/// Check whether moving `node_id` under `new_parent_id` would create a cycle in the tree
/// (including moving a node into itself or any of its descendants).
pub fn detect_cycle(
    nodes: &HashMap<Uuid, NodeRecord>,
    node_id: Uuid,
    new_parent_id: impl Into<Option<Uuid>>,
) -> bool {
    let mut visited = HashSet::new();
    let mut current = new_parent_id.into();

    while let Some(ancestor_id) = current {
        if ancestor_id == node_id {
            return true;
        }
        if !visited.insert(ancestor_id) {
            return true;
        }
        current = nodes.get(&ancestor_id).and_then(|n| n.parent_id);
    }

    false
}

/// Return `true` if `node_id` itself or any of its ancestors is soft-deleted (`deleted == true`).
pub fn is_effectively_deleted(
    nodes: &HashMap<Uuid, NodeRecord>,
    node_id: Uuid,
) -> Result<bool, CoreError> {
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            return Err(CoreError::CycleDetected(id));
        }
        let record = nodes.get(&id).ok_or(CoreError::NodeNotFound(id))?;
        if record.deleted {
            return Ok(true);
        }
        current = record.parent_id;
    }

    Ok(false)
}

/// List direct children of `parent_id`, optionally excluding soft-deleted records.
pub fn list_children<'a>(
    nodes: &'a HashMap<Uuid, NodeRecord>,
    parent_id: Option<Uuid>,
    include_deleted: bool,
) -> Vec<&'a NodeRecord> {
    nodes
        .values()
        .filter(|n| n.parent_id == parent_id && (include_deleted || !n.deleted))
        .collect()
}
