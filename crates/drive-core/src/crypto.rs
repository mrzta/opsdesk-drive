use std::fmt;

use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::error::CoreError;

/// Size of AES-256 keys (KEK, master key, and per-file keys) in bytes.
pub const KEY_LEN: usize = 32;

/// Standard Argon2id salt length in bytes.
pub const SALT_LEN: usize = 16;

/// Minimum accepted Argon2id salt length in bytes.
pub const MIN_SALT_LEN: usize = 8;

/// Cipher envelope version prefix length in bytes.
pub const VERSION_LEN: usize = 1;

/// Envelope version `0x01`: AES-256-GCM with 12-byte random nonce and 16-byte tag.
pub const ENVELOPE_VERSION_AES256_GCM: u8 = 0x01;

/// AES-256-GCM nonce length in bytes.
pub const NONCE_LEN: usize = 12;

/// AES-256-GCM authentication tag length in bytes.
pub const TAG_LEN: usize = 16;

/// Minimum valid encrypted blob size (`[1B version][12B nonce][16B tag]`).
pub const MIN_BLOB_LEN: usize = VERSION_LEN + NONCE_LEN + TAG_LEN;

/// Argon2id memory cost: 64 MiB (65,536 KiB).
pub const ARGON2_MEMORY_KIB: u32 = 64 * 1024;

/// Argon2id time cost: 3 iterations.
pub const ARGON2_ITERATIONS: u32 = 3;

/// Argon2id parallelism: 1 lane.
pub const ARGON2_PARALLELISM: u32 = 1;

const MASTER_KEY_AAD_DOMAIN: &[u8] = b"opsdesk-master-key-v1";
const CHUNK_AAD_DOMAIN: &[u8] = b"opsdesk-chunk-v1";
const NODE_META_AAD_DOMAIN: &[u8] = b"opsdesk-node-meta-v1";
const MANIFEST_AAD_DOMAIN: &[u8] = b"opsdesk-manifest-v1";

/// Memory-hardened 32-byte symmetric key that zeroizes itself on drop and redacts itself in `Debug`.
#[derive(Clone, PartialEq, Eq, Zeroize, ZeroizeOnDrop)]
pub struct SecretKey([u8; KEY_LEN]);

impl SecretKey {
    /// Wrap a raw 32-byte array as a [`SecretKey`].
    pub fn from_bytes(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }

    /// Generate a fresh cryptographically secure random 32-byte key from the OS CSPRNG.
    pub fn generate() -> Self {
        let mut bytes = [0u8; KEY_LEN];
        fill_os_random(&mut bytes);
        Self(bytes)
    }

    /// Borrow the underlying 32-byte key material.
    pub fn as_bytes(&self) -> &[u8; KEY_LEN] {
        &self.0
    }
}

impl From<[u8; KEY_LEN]> for SecretKey {
    fn from(bytes: [u8; KEY_LEN]) -> Self {
        Self(bytes)
    }
}

impl fmt::Debug for SecretKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SecretKey([REDACTED])")
    }
}

impl Serialize for SecretKey {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        if serializer.is_human_readable() {
            let encoded = Zeroizing::new(B64_STANDARD.encode(self.0));
            serializer.serialize_str(&encoded)
        } else {
            self.0.serialize(serializer)
        }
    }
}

impl<'de> Deserialize<'de> for SecretKey {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        if deserializer.is_human_readable() {
            let encoded = Zeroizing::new(String::deserialize(deserializer)?);
            let raw = Zeroizing::new(
                B64_STANDARD
                    .decode(encoded.as_str())
                    .map_err(serde::de::Error::custom)?,
            );
            let bytes: [u8; KEY_LEN] = raw
                .as_slice()
                .try_into()
                .map_err(|_| serde::de::Error::custom("expected 32-byte base64 key"))?;
            Ok(Self(bytes))
        } else {
            let bytes = <[u8; KEY_LEN]>::deserialize(deserializer)?;
            Ok(Self(bytes))
        }
    }
}

/// Master key wrapped under an Argon2id-derived KEK alongside its random salt.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EncryptedMasterKey {
    pub salt: [u8; SALT_LEN],
    pub wrapped_key: Vec<u8>,
}

/// Independent keys derived from `(email, password, salt)` for zero-knowledge sign-in:
/// - `kek` stays strictly client-side to wrap/unwrap the vault's master key and PQ secret key.
/// - `auth_key` is sent to the server to prove knowledge of the password without revealing `kek`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitAuthKeys {
    pub kek: SecretKey,
    pub auth_key: SecretKey,
}

const SPLIT_KEK_CONTEXT: &str = "opsdesk-drive v1 vault-kek";
const SPLIT_AUTH_CONTEXT: &str = "opsdesk-drive v1 server-auth";
const ACCOUNT_ID_CONTEXT: &str = "opsdesk-drive v1 account-id";

/// Derive a blind, deterministic 64-hex-char account lookup identifier from `email` so the
/// server never stores or sees plaintext email addresses.
pub fn derive_account_id(email: &str) -> String {
    let normalized = email.trim().to_ascii_lowercase();
    let hash = blake3::derive_key(ACCOUNT_ID_CONTEXT, normalized.as_bytes());
    let mut hex = String::with_capacity(64);
    for b in hash {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    hex
}

/// Derive domain-separated client `kek` and server `auth_key` from `(email, password, salt)`.
///
/// Even if the server is compromised and learns `auth_key`, it cannot derive `kek` or the
/// user's password because both keys are derived one-way from the Argon2id output.
pub fn derive_split_auth_keys(
    email: &str,
    password: &str,
    salt: &[u8],
) -> Result<SplitAuthKeys, CoreError> {
    let normalized = email.trim().to_ascii_lowercase();
    let base_key = derive_kek(password, salt)?;
    let mut material = Zeroizing::new(Vec::with_capacity(normalized.len() + 1 + KEY_LEN));
    material.extend_from_slice(normalized.as_bytes());
    material.push(0x00);
    material.extend_from_slice(base_key.as_bytes());

    let kek = SecretKey::from_bytes(blake3::derive_key(SPLIT_KEK_CONTEXT, &material));
    let auth_key = SecretKey::from_bytes(blake3::derive_key(SPLIT_AUTH_CONTEXT, &material));
    Ok(SplitAuthKeys { kek, auth_key })
}

/// Wrap `master_key` using a pre-derived `kek` and `salt` with salt-bound AAD.
pub fn wrap_master_key_with_kek(
    kek: &SecretKey,
    salt: [u8; SALT_LEN],
    master_key: &SecretKey,
) -> Result<EncryptedMasterKey, CoreError> {
    let aad = master_key_aad(&salt);
    let wrapped_key = encrypt_bytes_with_aad(kek, master_key.as_bytes(), &aad)?;
    Ok(EncryptedMasterKey { salt, wrapped_key })
}

/// Unwrap the 32-byte `master_key` using a pre-derived `kek`.
pub fn unwrap_master_key_with_kek(
    kek: &SecretKey,
    encrypted: &EncryptedMasterKey,
) -> Result<SecretKey, CoreError> {
    let aad = master_key_aad(&encrypted.salt);
    let plaintext = Zeroizing::new(decrypt_bytes_with_aad(kek, &encrypted.wrapped_key, &aad)?);

    let len = plaintext.len();
    if len != KEY_LEN {
        return Err(CoreError::InvalidKeyLength {
            expected: KEY_LEN,
            actual: len,
        });
    }

    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&plaintext);
    Ok(SecretKey::from_bytes(*key))
}

/// Generate a cryptographically secure random 16-byte salt from the OS CSPRNG.
pub fn generate_salt() -> [u8; SALT_LEN] {
    let mut salt = [0u8; SALT_LEN];
    fill_os_random(&mut salt);
    salt
}

/// Generate a cryptographically secure random 32-byte [`SecretKey`] from the OS CSPRNG.
pub fn generate_key() -> SecretKey {
    SecretKey::generate()
}

/// Derive a memory-hardened 32-byte Key Encryption Key (`kek`) from `password` and `salt` using
/// **Argon2id** (64 MiB memory, 3 iterations, 1 lane).
pub fn derive_kek(password: &str, salt: &[u8]) -> Result<SecretKey, CoreError> {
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
    let mut kek = Zeroizing::new([0u8; KEY_LEN]);
    argon2
        .hash_password_into(password.as_bytes(), salt, kek.as_mut())
        .map_err(|e| CoreError::KeyDerivation(e.to_string()))?;

    Ok(SecretKey::from_bytes(*kek))
}

/// Encrypt `plaintext` with `key` and Associated Authenticated Data (`aad`) using **AES-256-GCM**
/// and a fresh random 12-byte nonce.
///
/// Output layout: `[0x01 version][12-byte nonce][ciphertext + 16-byte tag]`.
/// The version prefix is authenticated together with `aad` to prevent downgrade tampering.
pub fn encrypt_bytes_with_aad(
    key: &SecretKey,
    plaintext: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CoreError::EncryptionFailed)?;

    let mut nonce_bytes = [0u8; NONCE_LEN];
    fill_os_random(&mut nonce_bytes);
    let nonce = Nonce::from(nonce_bytes);

    let effective_aad = build_versioned_aad(ENVELOPE_VERSION_AES256_GCM, aad);
    let ciphertext = cipher
        .encrypt(
            &nonce,
            Payload {
                msg: plaintext,
                aad: &effective_aad,
            },
        )
        .map_err(|_| CoreError::EncryptionFailed)?;

    let mut out = Vec::with_capacity(VERSION_LEN + NONCE_LEN + ciphertext.len());
    out.push(ENVELOPE_VERSION_AES256_GCM);
    out.extend_from_slice(&nonce_bytes);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Decrypt a versioned envelope produced by [`encrypt_bytes_with_aad`] and verify `aad`.
///
/// Returns:
/// - [`CoreError::InvalidBlobFormat`] if `blob` is shorter than `MIN_BLOB_LEN`.
/// - [`CoreError::UnsupportedCipherVersion`] if the leading version byte is unknown.
/// - [`CoreError::AuthenticationFailed`] if the key, AAD, nonce, ciphertext, or tag is invalid.
pub fn decrypt_bytes_with_aad(
    key: &SecretKey,
    blob: &[u8],
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    if blob.len() < MIN_BLOB_LEN {
        return Err(CoreError::InvalidBlobFormat {
            min: MIN_BLOB_LEN,
            actual: blob.len(),
        });
    }

    let version = blob[0];
    if version != ENVELOPE_VERSION_AES256_GCM {
        return Err(CoreError::UnsupportedCipherVersion(version));
    }

    let (nonce_slice, ciphertext) = blob[VERSION_LEN..].split_at(NONCE_LEN);
    let nonce_bytes: [u8; NONCE_LEN] = nonce_slice
        .try_into()
        .map_err(|_| CoreError::InvalidBlobFormat {
            min: MIN_BLOB_LEN,
            actual: blob.len(),
        })?;
    let nonce = Nonce::from(nonce_bytes);
    let cipher =
        Aes256Gcm::new_from_slice(key.as_bytes()).map_err(|_| CoreError::AuthenticationFailed)?;

    let effective_aad = build_versioned_aad(version, aad);
    cipher
        .decrypt(
            &nonce,
            Payload {
                msg: ciphertext,
                aad: &effective_aad,
            },
        )
        .map_err(|_| CoreError::AuthenticationFailed)
}

/// Encrypt `plaintext` with empty AAD using [`encrypt_bytes_with_aad`].
pub fn encrypt_bytes(key: &SecretKey, plaintext: &[u8]) -> Result<Vec<u8>, CoreError> {
    encrypt_bytes_with_aad(key, plaintext, &[])
}

/// Decrypt a versioned blob encrypted with empty AAD using [`decrypt_bytes_with_aad`].
pub fn decrypt_bytes(key: &SecretKey, blob: &[u8]) -> Result<Vec<u8>, CoreError> {
    decrypt_bytes_with_aad(key, blob, &[])
}

/// Build canonical AAD for a file chunk: `domain || node_id || chunk_index || file_version`.
pub fn chunk_aad(node_id: Uuid, chunk_index: u32, file_version: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(CHUNK_AAD_DOMAIN.len() + 16 + 4 + 8);
    aad.extend_from_slice(CHUNK_AAD_DOMAIN);
    aad.extend_from_slice(node_id.as_bytes());
    aad.extend_from_slice(&chunk_index.to_be_bytes());
    aad.extend_from_slice(&file_version.to_be_bytes());
    aad
}

/// Build canonical AAD for node metadata: `domain || node_id || version || node_kind`.
pub fn node_metadata_aad(node_id: Uuid, version: u64, node_kind: u8) -> Vec<u8> {
    let mut aad = Vec::with_capacity(NODE_META_AAD_DOMAIN.len() + 16 + 8 + 1);
    aad.extend_from_slice(NODE_META_AAD_DOMAIN);
    aad.extend_from_slice(node_id.as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad.push(node_kind);
    aad
}

/// Build canonical AAD for a file manifest: `domain || node_id || version`.
pub fn manifest_aad(node_id: Uuid, version: u64) -> Vec<u8> {
    let mut aad = Vec::with_capacity(MANIFEST_AAD_DOMAIN.len() + 16 + 8);
    aad.extend_from_slice(MANIFEST_AAD_DOMAIN);
    aad.extend_from_slice(node_id.as_bytes());
    aad.extend_from_slice(&version.to_be_bytes());
    aad
}

/// Generate a random salt, derive `kek` via Argon2id, and wrap `master_key` with salt-bound AAD.
pub fn wrap_master_key(
    password: &str,
    master_key: &SecretKey,
) -> Result<EncryptedMasterKey, CoreError> {
    let salt = generate_salt();
    let kek = derive_kek(password, &salt)?;
    let aad = master_key_aad(&salt);
    let wrapped_key = encrypt_bytes_with_aad(&kek, master_key.as_bytes(), &aad)?;

    Ok(EncryptedMasterKey { salt, wrapped_key })
}

/// Re-derive `kek` from `password` + `encrypted.salt` and unwrap the 32-byte `master_key`.
pub fn unwrap_master_key(
    password: &str,
    encrypted: &EncryptedMasterKey,
) -> Result<SecretKey, CoreError> {
    let kek = derive_kek(password, &encrypted.salt)?;
    let aad = master_key_aad(&encrypted.salt);
    let plaintext = Zeroizing::new(decrypt_bytes_with_aad(&kek, &encrypted.wrapped_key, &aad)?);

    let len = plaintext.len();
    if len != KEY_LEN {
        return Err(CoreError::InvalidKeyLength {
            expected: KEY_LEN,
            actual: len,
        });
    }

    let mut key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&plaintext);
    Ok(SecretKey::from_bytes(*key))
}

/// Standard base64 encode helper.
pub fn encode_b64(bytes: &[u8]) -> String {
    B64_STANDARD.encode(bytes)
}

/// Standard base64 decode helper.
pub fn decode_b64(input: &str) -> Result<Vec<u8>, CoreError> {
    Ok(B64_STANDARD.decode(input)?)
}

fn build_versioned_aad(version: u8, caller_aad: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(VERSION_LEN + caller_aad.len());
    out.push(version);
    out.extend_from_slice(caller_aad);
    out
}

fn master_key_aad(salt: &[u8; SALT_LEN]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(MASTER_KEY_AAD_DOMAIN.len() + SALT_LEN);
    aad.extend_from_slice(MASTER_KEY_AAD_DOMAIN);
    aad.extend_from_slice(salt);
    aad
}

pub(crate) fn fill_os_random(dest: &mut [u8]) {
    SysRng
        .try_fill_bytes(dest)
        .expect("OS cryptographic random number generator failed");
}
