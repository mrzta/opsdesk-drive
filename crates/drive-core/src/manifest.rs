use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    chunker::{blake3_hex, EncryptedStream},
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, manifest_aad, SecretKey},
    error::CoreError,
};

/// Current schema version for [`FileManifest`].
pub const MANIFEST_VERSION: u32 = 1;

/// Metadata for a single encrypted chunk blob referenced by a [`FileManifest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkEntry {
    pub index: u32,
    pub blob_id: Uuid,
    pub ciphertext_len: u64,
    pub ciphertext_blake3: String,
}

/// Encrypted file manifest decoupling a file's logical version from individual blob UUIDs so
/// uploads can be resumed and chunks can be verified independently.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileManifest {
    pub version: u32,
    pub chunk_size: usize,
    pub total_plaintext_bytes: u64,
    pub plaintext_blake3: String,
    pub chunks: Vec<ChunkEntry>,
}

/// Build a [`FileManifest`] and `(blob_id, ciphertext)` pairs from an [`EncryptedStream`].
pub fn build_manifest(
    stream: EncryptedStream,
    chunk_size: usize,
) -> (FileManifest, Vec<(Uuid, Vec<u8>)>) {
    let mut entries = Vec::with_capacity(stream.chunks.len());
    let mut blobs = Vec::with_capacity(stream.chunks.len());

    for (index, ciphertext) in stream.chunks {
        let blob_id = Uuid::new_v4();
        let ciphertext_len = ciphertext.len() as u64;
        let ciphertext_blake3 = blake3_hex(&ciphertext);
        entries.push(ChunkEntry {
            index,
            blob_id,
            ciphertext_len,
            ciphertext_blake3,
        });
        blobs.push((blob_id, ciphertext));
    }

    let manifest = FileManifest {
        version: MANIFEST_VERSION,
        chunk_size,
        total_plaintext_bytes: stream.size_bytes,
        plaintext_blake3: stream.blake3_hash,
        chunks: entries,
    };

    (manifest, blobs)
}

/// Validate, serialize, and encrypt `manifest` with `file_key` using versioned AES-256-GCM bound
/// to AAD `(node_id || version)`.
pub fn encrypt_manifest(
    file_key: &SecretKey,
    node_id: Uuid,
    version: u64,
    manifest: &FileManifest,
) -> Result<Vec<u8>, CoreError> {
    validate_manifest(manifest)?;
    let json = Zeroizing::new(serde_json::to_vec(manifest)?);
    let aad = manifest_aad(node_id, version);
    encrypt_bytes_with_aad(file_key, &json, &aad)
}

/// Decrypt an encrypted manifest blob with `file_key`, verifying AAD `(node_id || version)` and
/// manifest structural invariants.
pub fn decrypt_manifest(
    file_key: &SecretKey,
    node_id: Uuid,
    version: u64,
    encrypted: &[u8],
) -> Result<FileManifest, CoreError> {
    let aad = manifest_aad(node_id, version);
    let json = Zeroizing::new(decrypt_bytes_with_aad(file_key, encrypted, &aad)?);
    let manifest: FileManifest = serde_json::from_slice(&json)?;
    validate_manifest(&manifest)?;
    Ok(manifest)
}

/// Return references to manifest chunk entries whose `blob_id` is not present in `existing_blobs`.
pub fn missing_chunks<'a>(
    manifest: &'a FileManifest,
    existing_blobs: &HashSet<Uuid>,
) -> Vec<&'a ChunkEntry> {
    manifest
        .chunks
        .iter()
        .filter(|entry| !existing_blobs.contains(&entry.blob_id))
        .collect()
}

/// Validate structural invariants of a [`FileManifest`]:
/// - `chunk_size` must be non-zero.
/// - `chunks` must have strictly contiguous indices `0..n`.
/// - Every `blob_id` must be unique.
/// - `total_plaintext_bytes` must be consistent with `chunks.len()` and `chunk_size`.
pub fn validate_manifest(manifest: &FileManifest) -> Result<(), CoreError> {
    if manifest.chunk_size == 0 {
        return Err(CoreError::InvalidManifest(
            "chunk_size must be greater than zero".to_string(),
        ));
    }

    let mut seen_blobs = HashSet::with_capacity(manifest.chunks.len());
    for (expected_idx, entry) in manifest.chunks.iter().enumerate() {
        let expected_u32 = u32::try_from(expected_idx)
            .map_err(|_| CoreError::InvalidManifest("chunk count exceeds u32::MAX".to_string()))?;

        if entry.index != expected_u32 {
            return Err(CoreError::InvalidManifest(format!(
                "non-contiguous chunk index at position {expected_u32}: found {}",
                entry.index
            )));
        }

        if !seen_blobs.insert(entry.blob_id) {
            return Err(CoreError::InvalidManifest(format!(
                "duplicate blob_id in manifest: {}",
                entry.blob_id
            )));
        }
    }

    let expected_chunks = if manifest.total_plaintext_bytes == 0 {
        0u64
    } else {
        manifest
            .total_plaintext_bytes
            .div_ceil(manifest.chunk_size as u64)
    };

    if manifest.chunks.len() as u64 != expected_chunks {
        return Err(CoreError::InvalidManifest(format!(
            "total_plaintext_bytes ({}) with chunk_size ({}) requires {} chunks, found {}",
            manifest.total_plaintext_bytes,
            manifest.chunk_size,
            expected_chunks,
            manifest.chunks.len()
        )));
    }

    Ok(())
}
