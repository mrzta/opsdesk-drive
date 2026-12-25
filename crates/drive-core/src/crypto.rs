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

/// Argon2id memory cost: 64 MiB (65,536 KiB).
pub const ARGON2_MEMORY_KIB: u32 = 64 * 1024;

/// Argon2id time cost: 3 iterations.
pub const ARGON2_ITERATIONS: u32 = 3;

/// Argon2id parallelism: 1 lane.
pub const ARGON2_PARALLELISM: u32 = 1;

/// Wrapped master key paired with the Argon2id salt needed to re-derive its KEK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedMasterKey {
    pub salt: [u8; SALT_LEN],
    pub wrapped_key: Vec<u8>,
}

/// Generate a cryptographically secure random 16-byte salt using the OS CSPRNG.
pub fn generate_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    fill_os_random(&mut salt);
    salt
}

/// Generate a cryptographically secure random 32-byte key using the OS CSPRNG.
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
/// Output format: `[12-byte nonce][ciphertext + 16-byte auth tag]`.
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

/// Decrypt a blob produced by [`encrypt_bytes`].
///
/// Validates minimum length (`NONCE_LEN + TAG_LEN`) and returns [`CoreError::DecryptionFailed`]
/// if the key is wrong or the nonce/ciphertext/tag has been tampered with.
pub fn decrypt_bytes(key: &[u8; KEY_LEN], blob: &[u8]) -> Result<Vec<u8>, CoreError> {
    if blob.len() < NONCE_LEN + TAG_LEN {
        return Err(CoreError::CiphertextTooShort);
    }

    let (nonce_slice, ciphertext) = blob.split_at(NONCE_LEN);
    let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| CoreError::CiphertextTooShort)?;
    let nonce = Nonce::from(nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| CoreError::DecryptionFailed)?;

    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| CoreError::DecryptionFailed)
}

/// Wrap a 32-byte `master_key` using a pre-derived `kek`.
pub fn wrap_master_key_with_kek(
    master_key: &[u8; KEY_LEN],
    kek: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
    encrypt_bytes(kek, master_key)
}

/// Unwrap a 32-byte `master_key` using a pre-derived `kek`.
pub fn unwrap_master_key_with_kek(
    wrapped_key: &[u8],
    kek: &[u8; KEY_LEN],
) -> Result<[u8; KEY_LEN], CoreError> {
    let mut plaintext = decrypt_bytes(kek, wrapped_key)?;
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

/// Generate a fresh salt, derive `kek` via Argon2id, and wrap `master_key`.
pub fn wrap_master_key(
    master_key: &[u8; KEY_LEN],
    password: &str,
) -> Result<EncryptedMasterKey, CoreError> {
    let salt = generate_salt();
    let mut kek = derive_kek(password, &salt)?;
    let wrapped_key = wrap_master_key_with_kek(master_key, &kek);
    kek.zeroize();
    Ok(EncryptedMasterKey {
        salt,
        wrapped_key: wrapped_key?,
    })
}

/// Re-derive `kek` from `password` + `encrypted.salt` and unwrap the 32-byte `master_key`.
pub fn unwrap_master_key(
    encrypted: &EncryptedMasterKey,
    password: &str,
) -> Result<[u8; KEY_LEN], CoreError> {
    let mut kek = derive_kek(password, &encrypted.salt)?;
    let result = unwrap_master_key_with_kek(&encrypted.wrapped_key, &kek);
    kek.zeroize();
    result
}

/// Standard base64 encode helper shared across protocol serialization.
pub fn encode_b64(bytes: &[u8]) -> String {
    B64_STANDARD.encode(bytes)
}

/// Standard base64 decode helper shared across protocol deserialization.
pub fn decode_b64(input: &str) -> Result<Vec<u8>, CoreError> {
    Ok(B64_STANDARD.decode(input)?)
}

pub(crate) fn fill_os_random(dest: &mut [u8]) {
    SysRng
        .try_fill_bytes(dest)
        .expect("OS cryptographic random number generator failed");
}
