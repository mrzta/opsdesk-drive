use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{
        decrypt_bytes_with_aad, derive_kek, encrypt_bytes_with_aad, generate_key, generate_salt,
        SecretKey, MIN_BLOB_LEN, SALT_LEN,
    },
    error::CoreError,
};

const KEYRING_AAD_DOMAIN: &[u8] = b"opsdesk-keyring-v1";

/// Filen-style chained master keyring allowing master-key rotation while retaining historical keys
/// so previously encrypted files remain decryptable without mass re-encryption.
///
/// All keys are stored as [`SecretKey`]s (redacted in `Debug`, zeroized on drop).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyring {
    pub current_key_id: Uuid,
    pub keys: HashMap<Uuid, SecretKey>,
}

impl Keyring {
    /// Create a new [`Keyring`] containing a single randomly generated 32-byte master key.
    pub fn new() -> Self {
        let id = Uuid::new_v4();
        let key = generate_key();
        let mut keys = HashMap::new();
        keys.insert(id, key);
        Self {
            current_key_id: id,
            keys,
        }
    }

    /// Return the active master key referenced by `current_key_id`.
    pub fn current_key(&self) -> Result<&SecretKey, CoreError> {
        self.get_key(self.current_key_id)
    }

    /// Look up any current or historical master key by its `key_id`.
    pub fn get_key(&self, key_id: Uuid) -> Result<&SecretKey, CoreError> {
        self.keys
            .get(&key_id)
            .ok_or(CoreError::KeyNotFound(key_id))
    }
}

impl Default for Keyring {
    fn default() -> Self {
        Self::new()
    }
}

/// Serialize `keyring` and encrypt it under a password-derived Argon2id KEK with salt-bound AAD.
///
/// Output layout: `[16-byte Argon2id salt][versioned AES-256-GCM blob]`.
pub fn encrypt_keyring(password: &str, keyring: &Keyring) -> Result<Vec<u8>, CoreError> {
    let salt = generate_salt();
    let kek = derive_kek(password, &salt)?;
    let json = Zeroizing::new(serde_json::to_vec(keyring)?);
    let aad = keyring_aad(&salt);

    let encrypted = encrypt_bytes_with_aad(&kek, &json, &aad)?;

    let mut out = Vec::with_capacity(SALT_LEN + encrypted.len());
    out.extend_from_slice(&salt);
    out.extend_from_slice(&encrypted);
    Ok(out)
}

/// Decrypt an encrypted [`Keyring`] blob produced by [`encrypt_keyring`].
pub fn decrypt_keyring(password: &str, blob: &[u8]) -> Result<Keyring, CoreError> {
    let min_len = SALT_LEN + MIN_BLOB_LEN;
    if blob.len() < min_len {
        return Err(CoreError::InvalidBlobFormat {
            min: min_len,
            actual: blob.len(),
        });
    }

    let (salt_slice, aead_blob) = blob.split_at(SALT_LEN);
    let salt: [u8; SALT_LEN] = salt_slice
        .try_into()
        .map_err(|_| CoreError::InvalidBlobFormat {
            min: min_len,
            actual: blob.len(),
        })?;
    let kek = derive_kek(password, &salt)?;
    let aad = keyring_aad(&salt);

    let json = Zeroizing::new(decrypt_bytes_with_aad(&kek, aead_blob, &aad)?);
    let keyring: Keyring = serde_json::from_slice(&json)?;

    if !keyring.keys.contains_key(&keyring.current_key_id) {
        return Err(CoreError::KeyNotFound(keyring.current_key_id));
    }

    Ok(keyring)
}

/// Rotate the user's password without re-encrypting any files:
/// unwraps the keyring with `old_password`, generates a fresh Argon2id salt, and re-wraps it with
/// `new_password`.
pub fn rotate_password(
    old_password: &str,
    new_password: &str,
    encrypted_blob: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let keyring = decrypt_keyring(old_password, encrypted_blob)?;
    encrypt_keyring(new_password, &keyring)
}

/// Rotate the active master key in `keyring` by inserting a new random 32-byte [`SecretKey`] as
/// `current_key_id` while retaining all previous keys so existing files remain readable.
pub fn rotate_master_key(keyring: &mut Keyring) -> Uuid {
    let new_id = Uuid::new_v4();
    let new_key = generate_key();
    keyring.keys.insert(new_id, new_key);
    keyring.current_key_id = new_id;
    new_id
}

fn keyring_aad(salt: &[u8; SALT_LEN]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(KEYRING_AAD_DOMAIN.len() + SALT_LEN);
    aad.extend_from_slice(KEYRING_AAD_DOMAIN);
    aad.extend_from_slice(salt);
    aad
}
