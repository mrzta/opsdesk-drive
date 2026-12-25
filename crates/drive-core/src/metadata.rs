use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
    pq::{pq_open_with_aad, pq_seal_with_aad, PqPublicKey, PqSecretKey},
};

/// Fixed bucket size (in bytes) used to pad serialized metadata before encryption so filename
/// lengths are concealed on disk.
pub const METADATA_PADDING_BUCKET: usize = 256;

const PADDING_HEADER_LEN: usize = 4;

/// Client-only file metadata, padded to fixed 256-byte buckets and encrypted before leaving the
/// device. `file_key` is redacted in `Debug` output and zeroized on drop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub file_key: SecretKey,
    pub blake3_hash: String,
    /// Node version the chunks were encrypted under, when that differs from the node's own
    /// version: renaming or moving a file raises its version without re-uploading its chunks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_version: Option<u64>,
}

impl FileMetadata {
    /// Version to decrypt this file's chunks with, given the version of its node.
    pub fn chunk_version(&self, node_version: u64) -> u64 {
        self.content_version.unwrap_or(node_version)
    }
}

/// Pad `payload` to a multiple of [`METADATA_PADDING_BUCKET`] (minimum 256 bytes).
///
/// Format: `[4-byte big-endian u32 payload_len][payload bytes][0x00 padding bytes]`.
pub fn pad_metadata(payload: &[u8]) -> Result<Vec<u8>, CoreError> {
    let payload_len = u32::try_from(payload.len()).map_err(|_| CoreError::EncryptionFailed)?;
    let raw_len = PADDING_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(CoreError::EncryptionFailed)?;
    let padded_len = raw_len
        .div_ceil(METADATA_PADDING_BUCKET)
        .max(1)
        .checked_mul(METADATA_PADDING_BUCKET)
        .ok_or(CoreError::EncryptionFailed)?;

    let mut out = vec![0u8; padded_len];
    out[..PADDING_HEADER_LEN].copy_from_slice(&payload_len.to_be_bytes());
    out[PADDING_HEADER_LEN..PADDING_HEADER_LEN + payload.len()].copy_from_slice(payload);
    Ok(out)
}

/// Strip padding produced by [`pad_metadata`], validating bucket alignment, length bounds, and
/// canonical zero fill.
pub fn unpad_metadata(padded: &[u8]) -> Result<&[u8], CoreError> {
    if padded.len() < METADATA_PADDING_BUCKET
        || !padded.len().is_multiple_of(METADATA_PADDING_BUCKET)
    {
        return Err(CoreError::InvalidPadding);
    }

    let len_bytes: [u8; PADDING_HEADER_LEN] = padded[..PADDING_HEADER_LEN]
        .try_into()
        .map_err(|_| CoreError::InvalidPadding)?;
    let payload_len = u32::from_be_bytes(len_bytes) as usize;
    let end = PADDING_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(CoreError::InvalidPadding)?;

    if end > padded.len() {
        return Err(CoreError::InvalidPadding);
    }

    if padded[end..].iter().any(|&b| b != 0) {
        return Err(CoreError::InvalidPadding);
    }

    Ok(&padded[PADDING_HEADER_LEN..end])
}

/// Serialize `metadata` to JSON, pad to a 256-byte bucket, and seal it with hybrid post-quantum
/// encryption (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`) bound to `aad`.
pub fn encrypt_metadata_pq(
    recipient_pk: &PqPublicKey,
    metadata: &FileMetadata,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(metadata)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    pq_seal_with_aad(&padded, recipient_pk, aad)
}

/// Open a hybrid post-quantum sealed metadata envelope, verify `aad`, strip padding, and
/// deserialize [`FileMetadata`].
pub fn decrypt_metadata_pq(
    recipient_sk: &PqSecretKey,
    envelope: &[u8],
    aad: &[u8],
) -> Result<FileMetadata, CoreError> {
    let padded = Zeroizing::new(pq_open_with_aad(envelope, recipient_sk, aad)?);
    let json = unpad_metadata(&padded)?;
    Ok(serde_json::from_slice(json)?)
}

/// Serialize `metadata` to JSON, pad to a 256-byte bucket, and encrypt it symmetrically with
/// `master_key` using versioned AES-256-GCM bound to `aad`.
pub fn encrypt_metadata(
    master_key: &SecretKey,
    metadata: &FileMetadata,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(metadata)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    encrypt_bytes_with_aad(master_key, &padded, aad)
}

/// Decrypt a symmetrically encrypted metadata blob, verify `aad`, strip padding, and deserialize
/// [`FileMetadata`].
pub fn decrypt_metadata(
    master_key: &SecretKey,
    encrypted: &[u8],
    aad: &[u8],
) -> Result<FileMetadata, CoreError> {
    let padded = Zeroizing::new(decrypt_bytes_with_aad(master_key, encrypted, aad)?);
    let json = unpad_metadata(&padded)?;
    Ok(serde_json::from_slice(json)?)
}

impl FileMetadata {
    /// This file with the contents it had in `old`, read from the node at `old_node_version`.
    /// The name stays. Commit the result as a new version with the old version's chunks.
    pub fn with_contents_of(&self, old: &FileMetadata, old_node_version: u64) -> FileMetadata {
        FileMetadata {
            name: self.name.clone(),
            content_version: Some(old.chunk_version(old_node_version)),
            ..old.clone()
        }
    }
}
