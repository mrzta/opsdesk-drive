use std::io::{self, Read};

use aes_gcm::{
    aead::{Aead, KeyInit},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use rand::{rngs::SysRng, TryRng};

use crate::error::CoreError;

/// Size of AES-256 keys (KEK, master key, and per-file keys) in bytes.
pub const KEY_LEN: usize = 32;

/// Default length of random salts used for Argon2id key derivation.
pub const SALT_LEN: usize = 16;

/// Minimum allowed salt length for Argon2id.
pub const MIN_SALT_LEN: usize = 8;

/// Fixed plaintext chunk size: 1 MiB.
pub const CHUNK_SIZE: usize = 1024 * 1024;

/// AES-256-GCM nonce length in bytes.
pub const NONCE_LEN: usize = 12;

/// AES-256-GCM authentication tag length in bytes.
pub const TAG_LEN: usize = 16;

/// Generate a cryptographically secure random salt for Argon2id KEK derivation.
pub fn generate_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    fill_os_random(&mut salt);
    salt
}

/// Derive a 32-byte Key Encryption Key (`kek`) from a password and salt using Argon2id.
pub fn derive_kek(password: &str, salt: &[u8]) -> Result<[u8; KEY_LEN], CoreError> {
    if salt.len() < MIN_SALT_LEN {
        return Err(CoreError::InvalidSaltLength {
            min: MIN_SALT_LEN,
            actual: salt.len(),
        });
    }

    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, Params::default());
    let mut kek = [0u8; KEY_LEN];
    argon2
        .hash_password_into(password.as_bytes(), salt, &mut kek)
        .map_err(|e| CoreError::KeyDerivation(e.to_string()))?;

    Ok(kek)
}

/// Generate a cryptographically secure random 32-byte master key.
pub fn generate_master_key() -> [u8; KEY_LEN] {
    random_key()
}

/// Generate a cryptographically secure random 32-byte per-file encryption key.
pub fn generate_file_key() -> [u8; KEY_LEN] {
    random_key()
}

/// Encrypt a 32-byte `master_key` using `kek` via AES-256-GCM.
///
/// Output format: `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_master_key(
    master_key: &[u8; KEY_LEN],
    kek: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
    encrypt_aes_gcm(master_key, kek)
}

/// Decrypt an encrypted `master_key` using `kek` via AES-256-GCM.
pub fn decrypt_master_key(
    encrypted_master_key: &[u8],
    kek: &[u8; KEY_LEN],
) -> Result<[u8; KEY_LEN], CoreError> {
    let plaintext = decrypt_aes_gcm(encrypted_master_key, kek)?;
    let len = plaintext.len();
    plaintext
        .try_into()
        .map_err(|_| CoreError::InvalidKeyLength {
            expected: KEY_LEN,
            actual: len,
        })
}

/// Encrypt a plaintext chunk using AES-256-GCM with a fresh random 12-byte nonce.
///
/// Output format: `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_chunk(plaintext: &[u8], file_key: &[u8; KEY_LEN]) -> Result<Vec<u8>, CoreError> {
    encrypt_aes_gcm(plaintext, file_key)
}

/// Decrypt a chunk encrypted by [`encrypt_chunk`].
///
/// Expects `[12-byte nonce][ciphertext + 16-byte tag]`.
pub fn decrypt_chunk(encrypted: &[u8], file_key: &[u8; KEY_LEN]) -> Result<Vec<u8>, CoreError> {
    decrypt_aes_gcm(encrypted, file_key)
}

/// Read up to [`CHUNK_SIZE`] bytes from `reader`, retrying short reads until either
/// a full chunk is accumulated or EOF is reached.
///
/// Returns `Ok(None)` when at EOF with zero bytes read.
pub fn read_next_chunk<R: Read>(reader: &mut R) -> io::Result<Option<Vec<u8>>> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut filled = 0;

    while filled < CHUNK_SIZE {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }

    if filled == 0 {
        return Ok(None);
    }

    buf.truncate(filled);
    Ok(Some(buf))
}

pub(crate) fn encrypt_aes_gcm(
    plaintext: &[u8],
    key: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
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

pub(crate) fn decrypt_aes_gcm(
    encrypted: &[u8],
    key: &[u8; KEY_LEN],
) -> Result<Vec<u8>, CoreError> {
    if encrypted.len() < NONCE_LEN + TAG_LEN {
        return Err(CoreError::CiphertextTooShort);
    }

    let (nonce_slice, ciphertext) = encrypted.split_at(NONCE_LEN);
    let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| CoreError::CiphertextTooShort)?;
    let nonce = Nonce::from(nonce_bytes);
    let cipher = Aes256Gcm::new_from_slice(key).map_err(|_| CoreError::DecryptionFailed)?;

    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| CoreError::DecryptionFailed)
}

fn random_key() -> [u8; KEY_LEN] {
    let mut key = [0u8; KEY_LEN];
    fill_os_random(&mut key);
    key
}

pub(crate) fn fill_os_random(dest: &mut [u8]) {
    SysRng
        .try_fill_bytes(dest)
        .expect("OS cryptographic random number generator failed");
}
