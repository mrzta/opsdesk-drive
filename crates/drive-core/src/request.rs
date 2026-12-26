//! File request uploads. A browser seals a file to the vault's X25519 key (the classical half of
//! the vault key) because WebCrypto has no ML-KEM-1024; `requests.html` and this module share the
//! same wire format, AAD and fingerprint. See REPORT.md for the post-quantum limitation.

use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encode_b64, SecretKey, KEY_LEN, MIN_BLOB_LEN},
    error::CoreError,
    pq::{PqPublicKey, PqSecretKey, X25519_KEY_LEN},
};

/// Prefix of an upload's sealed metadata: `[b"FR01"][32-byte ephemeral X25519 key][AES envelope]`.
pub const REQUEST_META_MAGIC: &[u8; 4] = b"FR01";

/// AAD domain for the metadata envelope; request and upload IDs follow it.
pub const REQUEST_META_AAD_DOMAIN: &[u8] = b"opsdesk-request-meta-v1";

/// Version bound into every upload chunk's `chunk_aad`.
pub const REQUEST_CHUNK_VERSION: u64 = 1;

/// The link's fingerprint is the first 16 bytes of the vault's X25519 public key.
pub const REQUEST_FINGERPRINT_BYTES: usize = 16;

#[derive(Serialize, Deserialize)]
struct RequestUploadPayload {
    file_key_b64: String,
    name: String,
    size_bytes: u64,
    mime_type: String,
    chunk_count: u32,
}

/// Decrypted details of one pending file request upload.
pub struct RequestUploadMetadata {
    pub file_key: SecretKey,
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub chunk_count: u32,
}

/// The X25519 public key stored at the end of the vault's hybrid public key.
pub fn vault_x25519_public_key(public: &PqPublicKey) -> Result<[u8; X25519_KEY_LEN], CoreError> {
    let bytes = public.to_bytes();
    let start = bytes
        .len()
        .checked_sub(X25519_KEY_LEN)
        .ok_or(CoreError::InvalidPqPublicKey)?;
    bytes[start..]
        .try_into()
        .map_err(|_| CoreError::InvalidPqPublicKey)
}

/// The value placed after `#` in a file request link.
pub fn request_key_fingerprint(public_key: &[u8; X25519_KEY_LEN]) -> String {
    use std::fmt::Write as _;
    let mut hex = String::with_capacity(REQUEST_FINGERPRINT_BYTES * 2);
    for &byte in &public_key[..REQUEST_FINGERPRINT_BYTES] {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Canonical caller AAD for sealed request metadata: domain || request_id || upload_id.
pub fn request_meta_aad(request_id: Uuid, upload_id: Uuid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(REQUEST_META_AAD_DOMAIN.len() + 32);
    aad.extend_from_slice(REQUEST_META_AAD_DOMAIN);
    aad.extend_from_slice(request_id.as_bytes());
    aad.extend_from_slice(upload_id.as_bytes());
    aad
}

/// Open and authenticate metadata sealed by the browser page to the vault's X25519 public key.
pub fn open_request_upload(
    secret: &PqSecretKey,
    request_id: Uuid,
    upload_id: Uuid,
    envelope: &[u8],
) -> Result<RequestUploadMetadata, CoreError> {
    let min_len = REQUEST_META_MAGIC.len() + X25519_KEY_LEN + MIN_BLOB_LEN;
    let rest = envelope
        .strip_prefix(REQUEST_META_MAGIC.as_slice())
        .ok_or(CoreError::InvalidBlobFormat {
            min: min_len,
            actual: envelope.len(),
        })?;
    if rest.len() < X25519_KEY_LEN + MIN_BLOB_LEN {
        return Err(CoreError::InvalidBlobFormat {
            min: min_len,
            actual: envelope.len(),
        });
    }
    let (ephemeral_pk, blob) = rest.split_at(X25519_KEY_LEN);
    let shared_key = secret.x25519_shared_secret(ephemeral_pk)?;
    let aad = request_meta_aad(request_id, upload_id);
    let plaintext = Zeroizing::new(decrypt_bytes_with_aad(&shared_key, blob, &aad)?);
    let payload: RequestUploadPayload = serde_json::from_slice(&plaintext)?;

    let raw_key = Zeroizing::new(
        B64_STANDARD
            .decode(payload.file_key_b64.as_bytes())
            .map_err(CoreError::from)?,
    );
    let key_bytes: [u8; KEY_LEN] = raw_key
        .as_slice()
        .try_into()
        .map_err(|_| CoreError::InvalidKeyLength {
            expected: KEY_LEN,
            actual: raw_key.len(),
        })?;

    Ok(RequestUploadMetadata {
        file_key: SecretKey::from_bytes(key_bytes),
        name: payload.name,
        size_bytes: payload.size_bytes,
        mime_type: payload.mime_type,
        chunk_count: payload.chunk_count,
    })
}

/// Serialize and seal request metadata to `public_key` with a fresh ephemeral X25519 key.
pub fn seal_request_upload(
    public_key: &[u8; X25519_KEY_LEN],
    request_id: Uuid,
    upload_id: Uuid,
    metadata: &RequestUploadMetadata,
) -> Result<Vec<u8>, CoreError> {
    let payload = RequestUploadPayload {
        file_key_b64: encode_b64(metadata.file_key.as_bytes()),
        name: metadata.name.clone(),
        size_bytes: metadata.size_bytes,
        mime_type: metadata.mime_type.clone(),
        chunk_count: metadata.chunk_count,
    };
    let json = Zeroizing::new(serde_json::to_vec(&payload)?);
    let ephemeral = x25519_dalek::EphemeralSecret::random();
    let ephemeral_pk = x25519_dalek::PublicKey::from(&ephemeral);
    let recipient = x25519_dalek::PublicKey::from(*public_key);
    let shared = ephemeral.diffie_hellman(&recipient);
    if !shared.was_contributory() {
        return Err(CoreError::NonContributoryKeyExchange);
    }
    let shared_key = SecretKey::from_bytes(*shared.as_bytes());
    let blob = crate::encrypt_bytes_with_aad(
        &shared_key,
        &json,
        &request_meta_aad(request_id, upload_id),
    )?;
    let mut envelope = Vec::with_capacity(REQUEST_META_MAGIC.len() + X25519_KEY_LEN + blob.len());
    envelope.extend_from_slice(REQUEST_META_MAGIC);
    envelope.extend_from_slice(ephemeral_pk.as_bytes());
    envelope.extend_from_slice(&blob);
    Ok(envelope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_key, generate_pq_keypair};

    #[test]
    fn metadata_opens_only_for_its_vault_request_and_upload() {
        let vault = generate_pq_keypair();
        let other = generate_pq_keypair();
        let public_key = vault_x25519_public_key(&vault.public).unwrap();
        assert_eq!(request_key_fingerprint(&public_key).len(), 32);

        let request_id = Uuid::new_v4();
        let upload_id = Uuid::new_v4();
        let file_key = generate_key();
        let metadata = RequestUploadMetadata {
            file_key: file_key.clone(),
            name: "photo.jpg".to_string(),
            size_bytes: 1234,
            mime_type: "image/jpeg".to_string(),
            chunk_count: 1,
        };
        let sealed = seal_request_upload(&public_key, request_id, upload_id, &metadata).unwrap();
        let opened = open_request_upload(&vault.secret, request_id, upload_id, &sealed).unwrap();
        assert_eq!(opened.file_key, file_key);
        assert_eq!(opened.name, "photo.jpg");
        assert_eq!(opened.size_bytes, 1234);
        assert_eq!(opened.chunk_count, 1);

        let wrong_vault = open_request_upload(&other.secret, request_id, upload_id, &sealed);
        assert!(matches!(wrong_vault, Err(CoreError::AuthenticationFailed)));
        let wrong_request = open_request_upload(
            &vault.secret,
            Uuid::new_v4(),
            upload_id,
            &sealed,
        );
        assert!(matches!(wrong_request, Err(CoreError::AuthenticationFailed)));
        let wrong_upload = open_request_upload(
            &vault.secret,
            request_id,
            Uuid::new_v4(),
            &sealed,
        );
        assert!(matches!(wrong_upload, Err(CoreError::AuthenticationFailed)));
    }

    #[test]
    fn tampered_or_short_metadata_is_rejected() {
        let vault = generate_pq_keypair();
        let public_key = vault_x25519_public_key(&vault.public).unwrap();
        let request_id = Uuid::new_v4();
        let upload_id = Uuid::new_v4();
        let metadata = RequestUploadMetadata {
            file_key: generate_key(),
            name: "a.txt".to_string(),
            size_bytes: 1,
            mime_type: "text/plain".to_string(),
            chunk_count: 1,
        };
        let sealed = seal_request_upload(&public_key, request_id, upload_id, &metadata).unwrap();
        assert!(matches!(
            open_request_upload(&vault.secret, request_id, upload_id, &sealed[..10]),
            Err(CoreError::InvalidBlobFormat { .. })
        ));
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(matches!(
            open_request_upload(&vault.secret, request_id, upload_id, &bad),
            Err(CoreError::AuthenticationFailed)
        ));
    }
}
