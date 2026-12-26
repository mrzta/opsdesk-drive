//! Sharing a file with another account on the same server.
//!
//! The owner looks up the recipient's existing hybrid post-quantum public key by a blind account
//! id derived from the email, pins the first key it sees, and seals the file's metadata (including
//! its file key) to that public key with `PQ01`. The server only sees ciphertext and public keys.

use std::{
    collections::BTreeMap,
    fmt::Write as _,
    path::Path,
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decode_b64, encode_b64},
    error::CoreError,
    metadata::{pad_metadata, unpad_metadata, FileMetadata},
    pq::{pq_open_with_aad, pq_seal_with_aad, PqPublicKey, PqSecretKey},
};

const SAFETY_DOMAIN: &str = "opsdesk-drive v1 people-safety-number";
const SHARE_AAD_DOMAIN: &[u8] = b"opsdesk-people-share-v1";
const SAFETY_NUMBER_GROUPS: usize = 6;
const SAFETY_GROUP_MODULUS: u32 = 100_000;

/// Short decimal safety number derived from both public keys in a canonical order.
///
/// Both sides compute the same value, independent of who is the sender, and compare it out of
/// band. It is 30 decimal digits in six groups of five (about 100 bits of collision resistance).
pub fn safety_number(a: &PqPublicKey, b: &PqPublicKey) -> String {
    let mut keys = [a.to_bytes(), b.to_bytes()];
    if keys[0] > keys[1] {
        keys.swap(0, 1);
    }

    let mut material =
        Vec::with_capacity(8 + keys[0].len() + keys[1].len());
    material.extend_from_slice(&(keys[0].len() as u32).to_be_bytes());
    material.extend_from_slice(&keys[0]);
    material.extend_from_slice(&(keys[1].len() as u32).to_be_bytes());
    material.extend_from_slice(&keys[1]);
    let hash = blake3::derive_key(SAFETY_DOMAIN, &material);

    let mut out = String::with_capacity(SAFETY_NUMBER_GROUPS * 6);
    for index in 0..SAFETY_NUMBER_GROUPS {
        let mut bytes = [0u8; 4];
        bytes.copy_from_slice(&hash[index * 4..index * 4 + 4]);
        let group = u32::from_be_bytes(bytes) % SAFETY_GROUP_MODULUS;
        if index > 0 {
            out.push(' ');
        }
        let _ = write!(&mut out, "{group:05}");
    }
    out
}

/// Canonical AAD binding a people-share envelope to its file version and both public keys.
pub fn person_share_aad(
    node_id: Uuid,
    node_version: u64,
    sender_pk: &PqPublicKey,
    recipient_pk: &PqPublicKey,
) -> Vec<u8> {
    let sender = sender_pk.to_bytes();
    let recipient = recipient_pk.to_bytes();
    let mut aad = Vec::with_capacity(
        SHARE_AAD_DOMAIN.len() + 16 + 8 + 8 + sender.len() + recipient.len(),
    );
    aad.extend_from_slice(SHARE_AAD_DOMAIN);
    aad.extend_from_slice(node_id.as_bytes());
    aad.extend_from_slice(&node_version.to_be_bytes());
    aad.extend_from_slice(&(sender.len() as u32).to_be_bytes());
    aad.extend_from_slice(&sender);
    aad.extend_from_slice(&(recipient.len() as u32).to_be_bytes());
    aad.extend_from_slice(&recipient);
    aad
}

/// The file details sealed to the recipient. The server only stores the resulting ciphertext.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedFilePayload {
    pub node_id: Uuid,
    pub node_version: u64,
    pub metadata: FileMetadata,
}

/// Seal a file's metadata (including its file key) to `recipient_pk` with hybrid PQ encryption.
pub fn seal_person_share(
    metadata: &FileMetadata,
    node_id: Uuid,
    node_version: u64,
    sender_pk: &PqPublicKey,
    recipient_pk: &PqPublicKey,
) -> Result<Vec<u8>, CoreError> {
    let payload = SharedFilePayload {
        node_id,
        node_version,
        metadata: metadata.clone(),
    };
    let json = Zeroizing::new(serde_json::to_vec(&payload)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    let aad = person_share_aad(node_id, node_version, sender_pk, recipient_pk);
    pq_seal_with_aad(&padded, recipient_pk, &aad)
}

/// Open and authenticate a people-share envelope addressed to `recipient_sk`.
pub fn open_person_share(
    envelope: &[u8],
    recipient_sk: &PqSecretKey,
    node_id: Uuid,
    node_version: u64,
    sender_pk: &PqPublicKey,
    recipient_pk: &PqPublicKey,
) -> Result<SharedFilePayload, CoreError> {
    let aad = person_share_aad(node_id, node_version, sender_pk, recipient_pk);
    let padded = Zeroizing::new(pq_open_with_aad(envelope, recipient_sk, &aad)?);
    let json = unpad_metadata(&padded)?;
    let payload: SharedFilePayload = serde_json::from_slice(json)?;
    if payload.node_id != node_id || payload.node_version != node_version {
        return Err(CoreError::AuthenticationFailed);
    }
    Ok(payload)
}

/// Result of checking a public key against the pinned key for one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PinnedKey {
    pub safety_number: String,
    pub newly_pinned: bool,
}

/// Local trust-on-first-use store of other people's public keys, keyed by blind account id.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeopleTrust {
    #[serde(default)]
    pinned: BTreeMap<String, String>,
}

impl PeopleTrust {
    /// Check `key` against the remembered key for `account_id`, pinning it on first sight.
    ///
    /// A changed key is refused with [`PeopleError::KeyChanged`] and leaves the old pin intact.
    pub fn verify_and_pin(
        &mut self,
        account_id: &str,
        key: &PqPublicKey,
        own_key: &PqPublicKey,
    ) -> Result<PinnedKey, PeopleError> {
        let account_id = validate_account_id(account_id)?;
        let key_bytes = key.to_bytes();
        if let Some(existing_b64) = self.pinned.get(&account_id) {
            let existing_raw = decode_b64(existing_b64)
                .map_err(|err| PeopleError::TrustStore(err.to_string()))?;
            let existing = PqPublicKey::from_bytes(&existing_raw)
                .map_err(|err| PeopleError::TrustStore(err.to_string()))?;
            if &existing != key {
                return Err(PeopleError::KeyChanged {
                    account_id,
                    old_safety: safety_number(own_key, &existing),
                    new_safety: safety_number(own_key, key),
                });
            }
            Ok(PinnedKey {
                safety_number: safety_number(own_key, key),
                newly_pinned: false,
            })
        } else {
            self.pinned.insert(account_id, encode_b64(&key_bytes));
            Ok(PinnedKey {
                safety_number: safety_number(own_key, key),
                newly_pinned: true,
            })
        }
    }

    /// The remembered key for `account_id`, if any.
    pub fn pinned_key(&self, account_id: &str) -> Result<Option<PqPublicKey>, PeopleError> {
        let account_id = validate_account_id(account_id)?;
        let Some(encoded) = self.pinned.get(&account_id) else {
            return Ok(None);
        };
        let raw = decode_b64(encoded).map_err(|err| PeopleError::TrustStore(err.to_string()))?;
        Ok(Some(
            PqPublicKey::from_bytes(&raw)
                .map_err(|err| PeopleError::TrustStore(err.to_string()))?,
        ))
    }

    /// Load pinned keys from `path`; a missing file is an empty store.
    pub fn load(path: &Path) -> Result<Self, PeopleError> {
        let bytes = match std::fs::read(path) {
            Ok(bytes) => bytes,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(err) => return Err(err.into()),
        };
        let trust: Self = serde_json::from_slice(&bytes)?;
        for (account_id, key_b64) in &trust.pinned {
            validate_account_id(account_id)?;
            let raw = decode_b64(key_b64)
                .map_err(|err| PeopleError::TrustStore(err.to_string()))?;
            PqPublicKey::from_bytes(&raw)
                .map_err(|err| PeopleError::TrustStore(err.to_string()))?;
        }
        Ok(trust)
    }

    /// Write pinned keys to `path` atomically.
    pub fn save(&self, path: &Path) -> Result<(), PeopleError> {
        let json = serde_json::to_vec_pretty(self)?;
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        let name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("people-trust");
        let tmp = path.with_file_name(format!(".{name}.{}.tmp", Uuid::new_v4()));
        std::fs::write(&tmp, &json)?;
        #[cfg(windows)]
        if path.exists() {
            let _ = std::fs::remove_file(path);
        }
        if let Err(err) = std::fs::rename(&tmp, path) {
            let _ = std::fs::remove_file(&tmp);
            return Err(err.into());
        }
        Ok(())
    }
}

/// Validate and normalize a blind 64-character hex account id.
pub fn validate_account_id(raw: &str) -> Result<String, PeopleError> {
    let id = raw.trim().to_ascii_lowercase();
    if id.len() != 64 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PeopleError::InvalidAccountId);
    }
    Ok(id)
}

#[derive(Debug, Error)]
pub enum PeopleError {
    #[error("account id must be a 64-character hex digest")]
    InvalidAccountId,

    #[error(
        "the public key for {account_id} changed since you last saw it (safety number was \
         {old_safety}, now {new_safety}). Compare the new safety number with them in person \
         before sharing; the server may be interfering"
    )]
    KeyChanged {
        account_id: String,
        old_safety: String,
        new_safety: String,
    },

    #[error("the remembered public keys file is damaged: {0}")]
    TrustStore(String),

    #[error(transparent)]
    Crypto(#[from] CoreError),

    #[error(transparent)]
    Io(#[from] std::io::Error),

    #[error(transparent)]
    Serialization(#[from] serde_json::Error),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_key, generate_pq_keypair, FileMetadata};

    fn metadata(name: &str, key: crate::SecretKey) -> FileMetadata {
        FileMetadata {
            name: name.to_string(),
            size_bytes: 4,
            mime_type: "text/plain".to_string(),
            file_key: key,
            blake3_hash: crate::blake3_hex(b"data"),
            content_version: None,
            starred: false,
        }
    }

    #[test]
    fn safety_number_is_symmetric_and_binds_both_keys() {
        let a = generate_pq_keypair().public;
        let b = generate_pq_keypair().public;
        let c = generate_pq_keypair().public;

        let ab = safety_number(&a, &b);
        assert_eq!(ab, safety_number(&b, &a));
        assert_eq!(ab.len(), 35);
        assert_eq!(ab.split(' ').count(), 6);
        assert!(ab.split(' ').all(|group| group.len() == 5));
        assert_ne!(ab, safety_number(&a, &c));
        assert_ne!(ab, safety_number(&b, &c));
    }

    #[test]
    fn share_envelope_round_trips_and_is_bound_to_both_keys_and_version() {
        let sender = generate_pq_keypair();
        let recipient = generate_pq_keypair();
        let other = generate_pq_keypair();
        let node_id = Uuid::new_v4();
        let meta = metadata("private-plan.txt", generate_key());

        let sealed =
            seal_person_share(&meta, node_id, 3, &sender.public, &recipient.public).unwrap();
        assert!(!sealed.windows(meta.name.len()).any(|w| w == meta.name.as_bytes()));

        let opened = open_person_share(
            &sealed,
            &recipient.secret,
            node_id,
            3,
            &sender.public,
            &recipient.public,
        )
        .unwrap();
        assert_eq!(opened.metadata, meta);
        assert_eq!(opened.node_id, node_id);
        assert_eq!(opened.node_version, 3);

        assert!(matches!(
            open_person_share(
                &sealed,
                &other.secret,
                node_id,
                3,
                &sender.public,
                &recipient.public,
            ),
            Err(CoreError::AuthenticationFailed)
        ));
        assert!(matches!(
            open_person_share(
                &sealed,
                &recipient.secret,
                node_id,
                4,
                &sender.public,
                &recipient.public,
            ),
            Err(CoreError::AuthenticationFailed)
        ));
        assert!(matches!(
            open_person_share(
                &sealed,
                &recipient.secret,
                node_id,
                3,
                &other.public,
                &recipient.public,
            ),
            Err(CoreError::AuthenticationFailed)
        ));
    }

    #[test]
    fn trust_store_refuses_a_changed_key_and_survives_reloading() {
        let own = generate_pq_keypair().public;
        let first = generate_pq_keypair().public;
        let changed = generate_pq_keypair().public;
        let account_id = "ab".repeat(32);

        let mut trust = PeopleTrust::default();
        let pin = trust.verify_and_pin(&account_id, &first, &own).unwrap();
        assert!(pin.newly_pinned);
        assert_eq!(pin.safety_number, safety_number(&own, &first));
        assert_eq!(trust.pinned_key(&account_id).unwrap(), Some(first.clone()));

        let again = trust.verify_and_pin(&account_id, &first, &own).unwrap();
        assert!(!again.newly_pinned);
        assert_eq!(again.safety_number, pin.safety_number);

        let err = trust.verify_and_pin(&account_id, &changed, &own).unwrap_err();
        assert!(matches!(err, PeopleError::KeyChanged { .. }));
        assert!(err.to_string().contains("changed"));
        assert_eq!(trust.pinned_key(&account_id).unwrap(), Some(first));

        let path = std::env::temp_dir().join(format!(
            "opsdesk-people-trust-{}.json",
            Uuid::new_v4()
        ));
        trust.save(&path).unwrap();
        let loaded = PeopleTrust::load(&path).unwrap();
        assert_eq!(loaded, trust);
        assert_eq!(
            PeopleTrust::load(&path.with_extension("missing"))
                .unwrap()
                .pinned_key(&account_id)
                .unwrap(),
            None
        );
        let _ = std::fs::remove_file(path);
    }
}
