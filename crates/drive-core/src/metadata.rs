use serde::{Deserialize, Serialize};

use crate::{
    crypto::{decrypt_aes_gcm, encrypt_aes_gcm, KEY_LEN},
    error::CoreError,
};

/// Client-only file metadata, serialized and encrypted with `master_key` before leaving the device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileMetadata {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub file_key: [u8; KEY_LEN],
}

/// Serialize `metadata` to JSON and encrypt it with `master_key` using AES-256-GCM.
///
/// Output format: `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_metadata(
    metadata: &FileMetadata,
    master_key: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
    let json = serde_json::to_vec(metadata)?;
    encrypt_aes_gcm(&json, master_key)
}

/// Decrypt an encrypted metadata blob with `master_key` and deserialize [`FileMetadata`].
pub fn decrypt_metadata(
    encrypted: &[u8],
    master_key: &[u8; KEY_LEN],
) -> Result<FileMetadata, CoreError> {
    let json = decrypt_aes_gcm(encrypted, master_key)?;
    let metadata = serde_json::from_slice(&json)?;
    Ok(metadata)
}
