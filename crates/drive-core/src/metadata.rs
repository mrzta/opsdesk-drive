use serde::{Deserialize, Serialize};

use crate::{
    crypto::{decrypt_bytes, encrypt_bytes, KEY_LEN},
    error::CoreError,
    pq::{pq_open, pq_seal, PqPublicKey, PqSecretKey},
};

/// Client-only file metadata, serialized and encrypted before leaving the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub file_key: [u8; KEY_LEN],
    pub blake3_hash: String,
}

/// Serialize `metadata` to JSON and seal it with hybrid post-quantum encryption
/// (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`) — the default wire format for nodes.
pub fn encrypt_metadata_pq(
    recipient_pk: &PqPublicKey,
    metadata: &FileMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = serde_json::to_vec(metadata)?;
    pq_seal(&json, recipient_pk)
}

/// Open a hybrid post-quantum sealed metadata envelope and deserialize [`FileMetadata`].
pub fn decrypt_metadata_pq(
    recipient_sk: &PqSecretKey,
    envelope: &[u8],
) -> Result<FileMetadata, CoreError> {
    let json = pq_open(envelope, recipient_sk)?;
    let metadata = serde_json::from_slice(&json)?;
    Ok(metadata)
}

/// Serialize `metadata` to JSON and encrypt it symmetrically with `master_key` using AES-256-GCM.
///
/// Output format: `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_metadata(
    master_key: &[u8; KEY_LEN],
    metadata: &FileMetadata,
) -> Result<Vec<u8>, CoreError> {
    let json = serde_json::to_vec(metadata)?;
    encrypt_bytes(master_key, &json)
}

/// Decrypt a symmetrically encrypted metadata blob with `master_key` and deserialize [`FileMetadata`].
pub fn decrypt_metadata(
    master_key: &[u8; KEY_LEN],
    encrypted: &[u8],
) -> Result<FileMetadata, CoreError> {
    let json = decrypt_bytes(master_key, encrypted)?;
    let metadata = serde_json::from_slice(&json)?;
    Ok(metadata)
}
