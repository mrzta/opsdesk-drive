use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroize;

use crate::{
    crypto::{
        decrypt_bytes, derive_kek, encrypt_bytes, generate_key, generate_salt, KEY_LEN,
        MIN_BLOB_LEN, SALT_LEN,
    },
    error::CoreError,
};

/// Filen-style chained master keyring allowing master-key rotation while retaining historical keys
/// so previously encrypted files remain decryptable without mass re-encryption.
///
/// Key bytes are automatically zeroized on drop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Keyring {
    pub current_key_id: Uuid,
    pub keys: HashMap<Uuid, [u8; KEY_LEN]>,
}

impl Drop for Keyring {
    fn drop(&mut self) {
        for key in self.keys.values_mut() {
            key.zeroize();
        }
    }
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
    pub fn current_key(&self) -> Result<&[u8; KEY_LEN], CoreError> {
        self.get_key(self.current_key_id)
    }

    /// Look up any current or historical master key by its `key_id`.
    pub fn get_key(&self, key_id: Uuid) -> Result<&[u8; KEY_LEN], CoreError> {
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

/// Serialize `keyring` and encrypt it under a password-derived Argon2id KEK.
///
/// Output layout: `[16-byte Argon2id salt][12-byte nonce][ciphertext + 16-byte tag]`.
pub fn encrypt_keyring(password: &str, keyring: &Keyring) -> Result<Vec<u8>, CoreError> {
    let salt = generate_salt();
    let mut kek = derive_kek(password, &salt)?;
    let mut json = serde_json::to_vec(keyring)?;

    let encrypted = encrypt_bytes(&kek, &json);
    kek.zeroize();
    json.zeroize();
    let encrypted = encrypted?;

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

    let (salt, aead_blob) = blob.split_at(SALT_LEN);
    let mut kek = derive_kek(password, salt)?;
    let decrypted = decrypt_bytes(&kek, aead_blob);
    kek.zeroize();

    let mut json = decrypted?;
    let parsed: Result<Keyring, _> = serde_json::from_slice(&json);
    json.zeroize();
    let keyring = parsed?;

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

/// Rotate the active master key in `keyring` by inserting a new random 32-byte key as
/// `current_key_id` while retaining all previous keys so existing files remain readable.
pub fn rotate_master_key(keyring: &mut Keyring) -> Uuid {
    let new_id = Uuid::new_v4();
    let new_key = generate_key();
    keyring.keys.insert(new_id, new_key);
    keyring.current_key_id = new_id;
    new_id
}
