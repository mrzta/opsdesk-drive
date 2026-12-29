use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, node_metadata_aad, SecretKey},
    error::CoreError,
    keys::Keyring,
    metadata::{
        deserialize_starred, pad_metadata, serialize_starred, unpad_metadata, FileMetadata,
    },
    pq::{pq_open_with_aad, pq_seal_with_aad, PqPublicKey, PqSecretKey},
};

/// Discriminator for nodes stored in the blind virtual filesystem tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum NodeKind {
    File,
    Directory,
}

impl NodeKind {
    /// Stable 1-byte tag used in AAD binding for node metadata.
    pub fn as_u8(self) -> u8 {
        match self {
            NodeKind::File => 1,
            NodeKind::Directory => 2,
        }
    }
}

/// Client-only metadata for a virtual directory node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DirectoryMetadata {
    pub name: String,
    pub created_at: i64,
    pub updated_at: i64,
    /// Whether the owner starred this folder. Always serialized with the same length for either
    /// value so sealed sizes cannot reveal it; defaults to false for older metadata.
    #[serde(
        default,
        serialize_with = "serialize_starred",
        deserialize_with = "deserialize_starred"
    )]
    pub starred: bool,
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

    /// Return the [`NodeKind`] corresponding to this metadata variant.
    pub fn kind(&self) -> NodeKind {
        match self {
            NodeMetadata::File(_) => NodeKind::File,
            NodeMetadata::Directory(_) => NodeKind::Directory,
        }
    }
}

/// Blind hierarchy record stored by a backend without ever exposing filenames or paths.
///
/// Tracks Lamport logical `version`, originating `device_id`, and optional `key_id` for
/// multi-key rotation without mass re-encryption.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeRecord {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub kind: NodeKind,
    pub encrypted_meta: Vec<u8>,
    pub key_id: Option<Uuid>,
    pub version: u64,
    pub device_id: Uuid,
    pub deleted: bool,
}

/// Serialize `meta`, pad to a 256-byte bucket, and encrypt with `master_key` using versioned
/// AES-256-GCM bound to AAD `(node_id || version || node_kind)`.
pub fn encrypt_node_metadata(
    master_key: &SecretKey,
    node_id: Uuid,
    version: u64,
    meta: &NodeMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(meta)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    let aad = node_metadata_aad(node_id, version, meta.kind().as_u8());
    encrypt_bytes_with_aad(master_key, &padded, &aad)
}

/// Decrypt a symmetrically encrypted [`NodeMetadata`] payload, verifying AAD
/// `(node_id || version || kind)` and stripping 256-byte bucket padding.
pub fn decrypt_node_metadata(
    master_key: &SecretKey,
    node_id: Uuid,
    version: u64,
    kind: NodeKind,
    encrypted: &[u8],
) -> Result<NodeMetadata, CoreError> {
    let aad = node_metadata_aad(node_id, version, kind.as_u8());
    let padded = Zeroizing::new(decrypt_bytes_with_aad(master_key, encrypted, &aad)?);
    let json = unpad_metadata(&padded)?;
    let meta: NodeMetadata = serde_json::from_slice(json)?;
    if meta.kind() != kind {
        return Err(CoreError::AuthenticationFailed);
    }
    Ok(meta)
}

/// Serialize `meta`, pad to a 256-byte bucket, and seal with hybrid post-quantum encryption
/// (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`) bound to AAD `(node_id || version || kind)`.
pub fn encrypt_node_metadata_pq(
    recipient_pk: &PqPublicKey,
    node_id: Uuid,
    version: u64,
    meta: &NodeMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(meta)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    let aad = node_metadata_aad(node_id, version, meta.kind().as_u8());
    pq_seal_with_aad(&padded, recipient_pk, &aad)
}

/// Open a hybrid post-quantum sealed [`NodeMetadata`] envelope, verifying AAD
/// `(node_id || version || kind)` and stripping 256-byte bucket padding.
pub fn decrypt_node_metadata_pq(
    recipient_sk: &PqSecretKey,
    node_id: Uuid,
    version: u64,
    kind: NodeKind,
    envelope: &[u8],
) -> Result<NodeMetadata, CoreError> {
    let aad = node_metadata_aad(node_id, version, kind.as_u8());
    let padded = Zeroizing::new(pq_open_with_aad(envelope, recipient_sk, &aad)?);
    let json = unpad_metadata(&padded)?;
    let meta: NodeMetadata = serde_json::from_slice(json)?;
    if meta.kind() != kind {
        return Err(CoreError::AuthenticationFailed);
    }
    Ok(meta)
}

/// Reconstruct the absolute virtual path of `node_id` (e.g. `"/Photos/2026/img.jpg"`) by
/// walking ancestors up to the root and decrypting each node's metadata with `master_key`.
pub fn resolve_path(
    nodes: &HashMap<Uuid, NodeRecord>,
    master_key: &SecretKey,
    node_id: Uuid,
) -> Result<String, CoreError> {
    resolve_path_with(nodes, node_id, |record| {
        decrypt_node_metadata(
            master_key,
            record.id,
            record.version,
            record.kind,
            &record.encrypted_meta,
        )
    })
}

/// Reconstruct the absolute virtual path of `node_id` using a [`Keyring`] supporting mixed
/// historical and rotated master keys within the same tree.
pub fn resolve_path_with_keyring(
    nodes: &HashMap<Uuid, NodeRecord>,
    keyring: &Keyring,
    node_id: Uuid,
) -> Result<String, CoreError> {
    resolve_path_with(nodes, node_id, |record| {
        let key_id = record.key_id.unwrap_or(keyring.current_key_id);
        let key = keyring.get_key(key_id)?;
        decrypt_node_metadata(
            key,
            record.id,
            record.version,
            record.kind,
            &record.encrypted_meta,
        )
    })
}

/// Reconstruct the absolute virtual path of `node_id` using a hybrid post-quantum secret key.
pub fn resolve_path_pq(
    nodes: &HashMap<Uuid, NodeRecord>,
    recipient_sk: &PqSecretKey,
    node_id: Uuid,
) -> Result<String, CoreError> {
    resolve_path_with(nodes, node_id, |record| {
        decrypt_node_metadata_pq(
            recipient_sk,
            record.id,
            record.version,
            record.kind,
            &record.encrypted_meta,
        )
    })
}

fn resolve_path_with<F>(
    nodes: &HashMap<Uuid, NodeRecord>,
    node_id: Uuid,
    decrypt: F,
) -> Result<String, CoreError>
where
    F: Fn(&NodeRecord) -> Result<NodeMetadata, CoreError>,
{
    let mut segments = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            return Err(CoreError::CycleDetected(id));
        }

        let record = nodes.get(&id).ok_or(CoreError::NodeNotFound(id))?;
        let meta = decrypt(record)?;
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
pub fn list_children(
    nodes: &HashMap<Uuid, NodeRecord>,
    parent_id: Option<Uuid>,
    include_deleted: bool,
) -> Vec<&NodeRecord> {
    nodes
        .values()
        .filter(|n| n.parent_id == parent_id && (include_deleted || !n.deleted))
        .collect()
}
