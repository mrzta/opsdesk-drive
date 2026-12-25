use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::error::CoreError;

/// Size of AES-256 keys (KEK, master key, and per-file keys) in bytes.
pub const KEY_LEN: usize = 32;

/// Standard Argon2id salt length in bytes.
pub const SALT_LEN: usize = 16;

/// Minimum accepted Argon2id salt length in bytes.
pub const MIN_SALT_LEN: usize = 8;

/// AES-256-GCM nonce length in bytes.
pub const NONCE_LEN: usize = 12;

/// AES-256-GCM authentication tag length in bytes.
pub const TAG_LEN: usize = 16;

/// Minimum valid encrypted blob size (`NONCE_LEN + TAG_LEN`).
pub const MIN_BLOB_LEN: usize = NONCE_LEN + TAG_LEN;

/// Argon2id memory cost: 64 MiB (65,536 KiB).
pub const ARGON2_MEMORY_KIB: u32 = 64 * 1024;

/// Argon2id time cost: 3 iterations.
pub const ARGON2_ITERATIONS: u32 = 3;

/// Argon2id parallelism: 1 lane.
pub const ARGON2_PARALLELISM: u32 = 1;

/// Master key wrapped under an Argon2id-derived KEK alongside its random salt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedMasterKey {
    pub salt: [u8; SALT_LEN],
    pub wrapped_key: Vec<u8>,
}

/// Generate a cryptographically secure random 16-byte salt from the OS CSPRNG.
pub fn generate_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    fill_os_random(&mut salt);
    salt
}

/// Generate a cryptographically secure random 32-byte key from the OS CSPRNG.
pub fn generate_key() -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    fill_os_random(&mut key);
    key
}

/// Derive a 32-byte Key Encryption Key (`kek`) from `password` and `salt` using **Argon2id**
/// (64 MiB memory, 3 iterations, 1 lane).
pub fn derive_kek(password: &str, salt: &[u8]) -> Result<[u8; KEY_LEN], CoreError> {
    if salt.len() < MIN_SALT_LEN {
        return Err(CoreError::InvalidSaltLength {
            min: MIN_SALT_LEN,
            actual: salt.len(),
        });
    }

    let params = Params::new(
        ARGON2_MEMORY_KIB,
        ARGON2_ITERATIONS,
        ARGON2_PARALLELISM,
        Some(KEY_LEN),
    )
    .map_err(|e| CoreError::KeyDerivation(e.to_string()))?;

    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut kek = [0u8; KEY_LEN];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut kek)
        .map_err(|e| CoreError::KeyDerivation(e.to_string()))?;

    Ok(kek)
}

/// Encrypt `plaintext` with `key` using **AES-256-GCM** and a fresh random 12-byte nonce.
///
/// Output layout: `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_bytes(key: &[u8; KEY_LEN], plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| CoreError::EncryptionFailed)?;

    let mut nonce_bytes = [0u8; NONCE_LEN];
    fill_os_random(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);

    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|_| CoreError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(NONCE_LEN + ciphertext.len());
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt a blob formatted as `[12-byte nonce][ciphertext + 16-byte tag]` using **AES-256-GCM**.
///
/// Validates minimum blob length and returns [`CoreError::DecryptionFailed`] on wrong key or
/// tampered nonce/ciphertext/tag.
pub fn decrypt_bytes(key: &[u8; KEY_LEN], blob: &[u8]) -> Result<Vec<u8>, CoreError> {
    if blob.len() < MIN_BLOB_LEN {
        return Err(CoreError::InvalidBlobFormat {
            min: MIN_BLOB_LEN,
            actual: blob.len(),
        });
    }

    let (nonce_slice, ciphertext) = blob.split_at(NONCE_LEN);
    let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| CoreError::InvalidBlobFormat {
            min: MIN_BLOB_LEN,
            actual: blob.len(),
        })?;
    let nonce = Nonce::from(nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| CoreError::DecryptionFailed)?;

    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| CoreError::DecryptionFailed)
}

/// Generate a random salt, derive `kek` via Argon2id, and wrap `master_key`.
pub fn wrap_master_key(
    password: &str,
    master_key: &[u8; KEY_LEN],
) -> Result<EncryptedMasterKey, CoreError> {
    let salt = generate_salt();
    let mut kek = derive_kek(password, &salt)?;
    let wrapped_key = encrypt_bytes(&kek, master_key);
    kek.zeroize();

    Ok(EncryptedMasterKey {
        salt,
        wrapped_key: wrapped_key?,
    })
}

/// Re-derive `kek` from `password` + `encrypted.salt` and unwrap the 32-byte `master_key`.
pub fn unwrap_master_key(
    password: &str,
    encrypted: &EncryptedMasterKey,
) -> Result<[u8; KEY_LEN], CoreError> {
    let mut kek = derive_kek(password, &encrypted.salt)?;
    let decrypted = decrypt_bytes(&kek, &encrypted.wrapped_key);
    kek.zeroize();

    let mut plaintext = decrypted?;
    let len = plaintext.len();
    if len != KEY_LEN {
        plaintext.zeroize();
        return Err(CoreError::InvalidKeyLength {
            expected: KEY_LEN,
            actual: len,
        });
    }

    let mut key = [0u8; KEY_LEN];
    key.copy_from_slice(&plaintext);
    plaintext.zeroize();
    Ok(key)
}

/// Standard base64 encode helper.
pub fn encode_b64(bytes: &[u8]) -> String {
    B64_STANDARD.encode(bytes)
}

/// Standard base64 decode helper.
pub fn decode_b64(input: &str) -> Result<Vec<u8>, CoreError> {
    Ok(B64_STANDARD.decode(input)?)
}

pub(crate) fn fill_os_random(dest: &mut [u8]) {
    SysRng
        .try_fill_bytes(dest)
        .expect("OS cryptographic random number generator failed");
}
