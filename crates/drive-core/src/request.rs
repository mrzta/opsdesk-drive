//! File request uploads. The browser page seals each file's key and name to the vault's public key
//! in the same hybrid post-quantum envelope as everything else (`PQ01`, see [`crate::pq`]).
//! `request.html` in drive-server and this module share the AAD and the link's fingerprint.
//!
//! Uploads from before that are sealed with X25519 only (`FR01`). They can still be opened, but
//! nothing makes them any more.

use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use serde::{Deserialize, Serialize};
use sha3::{Digest, Sha3_256};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decrypt_bytes_with_aad, encode_b64, SecretKey, KEY_LEN, MIN_BLOB_LEN},
    error::CoreError,
    pq::{pq_open_with_aad, pq_seal_with_aad, PqPublicKey, PqSecretKey, X25519_KEY_LEN},
};

/// Prefix of metadata sealed with X25519 only:
/// `[b"FR01"][32-byte ephemeral X25519 key][AES envelope]`.
const LEGACY_META_MAGIC: &[u8; 4] = b"FR01";

const LEGACY_META_AAD_DOMAIN: &[u8] = b"opsdesk-request-meta-v1";

/// AAD domain for the metadata envelope; request and upload IDs follow it.
pub const REQUEST_META_AAD_DOMAIN: &[u8] = b"opsdesk-request-meta-v2";

const FINGERPRINT_DOMAIN: &[u8] = b"opsdesk-request-key-v2";

/// Version bound into every upload chunk's `chunk_aad`.
pub const REQUEST_CHUNK_VERSION: u64 = 1;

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

/// The value placed after `#` in a file request link: a SHA3-256 hash of the vault's whole public
/// key, so that the server cannot replace either half of it.
pub fn request_key_fingerprint(public_key: &PqPublicKey) -> String {
    use std::fmt::Write as _;
    let mut hasher = Sha3_256::new();
    hasher.update(FINGERPRINT_DOMAIN);
    hasher.update(public_key.to_bytes());
    let mut hex = String::with_capacity(64);
    for byte in hasher.finalize() {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Canonical caller AAD for sealed request metadata: domain || request_id || upload_id.
pub fn request_meta_aad(request_id: Uuid, upload_id: Uuid) -> Vec<u8> {
    meta_aad(REQUEST_META_AAD_DOMAIN, request_id, upload_id)
}

fn meta_aad(domain: &[u8], request_id: Uuid, upload_id: Uuid) -> Vec<u8> {
    let mut aad = Vec::with_capacity(domain.len() + 32);
    aad.extend_from_slice(domain);
    aad.extend_from_slice(request_id.as_bytes());
    aad.extend_from_slice(upload_id.as_bytes());
    aad
}

/// Open and authenticate metadata sealed by the browser page to the vault's public key.
pub fn open_request_upload(
    secret: &PqSecretKey,
    request_id: Uuid,
    upload_id: Uuid,
    envelope: &[u8],
) -> Result<RequestUploadMetadata, CoreError> {
    let plaintext = Zeroizing::new(match envelope.strip_prefix(LEGACY_META_MAGIC) {
        Some(rest) => {
            let aad = meta_aad(LEGACY_META_AAD_DOMAIN, request_id, upload_id);
            open_legacy(secret, rest, &aad)?
        }
        None => pq_open_with_aad(envelope, secret, &request_meta_aad(request_id, upload_id))?,
    });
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

/// Open what follows the magic of an X25519-only envelope.
fn open_legacy(secret: &PqSecretKey, rest: &[u8], aad: &[u8]) -> Result<Vec<u8>, CoreError> {
    if rest.len() < X25519_KEY_LEN + MIN_BLOB_LEN {
        return Err(CoreError::InvalidBlobFormat {
            min: LEGACY_META_MAGIC.len() + X25519_KEY_LEN + MIN_BLOB_LEN,
            actual: LEGACY_META_MAGIC.len() + rest.len(),
        });
    }
    let (ephemeral_pk, blob) = rest.split_at(X25519_KEY_LEN);
    decrypt_bytes_with_aad(&secret.x25519_shared_secret(ephemeral_pk)?, blob, aad)
}

/// Serialize and seal request metadata to `public_key`, as the browser page does.
pub fn seal_request_upload(
    public_key: &PqPublicKey,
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
    pq_seal_with_aad(&json, public_key, &request_meta_aad(request_id, upload_id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{generate_key, generate_pq_keypair, pq::ML_KEM_1024_EK_LEN};

    #[test]
    fn metadata_opens_only_for_its_vault_request_and_upload() {
        let vault = generate_pq_keypair();
        let other = generate_pq_keypair();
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
        let sealed = seal_request_upload(&vault.public, request_id, upload_id, &metadata).unwrap();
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
        let request_id = Uuid::new_v4();
        let upload_id = Uuid::new_v4();
        let metadata = RequestUploadMetadata {
            file_key: generate_key(),
            name: "a.txt".to_string(),
            size_bytes: 1,
            mime_type: "text/plain".to_string(),
            chunk_count: 1,
        };
        let sealed = seal_request_upload(&vault.public, request_id, upload_id, &metadata).unwrap();
        assert!(matches!(
            open_request_upload(&vault.secret, request_id, upload_id, &sealed[..10]),
            Err(CoreError::InvalidPqEnvelope)
        ));
        let mut bad = sealed.clone();
        *bad.last_mut().unwrap() ^= 1;
        assert!(matches!(
            open_request_upload(&vault.secret, request_id, upload_id, &bad),
            Err(CoreError::AuthenticationFailed)
        ));
    }

    #[test]
    fn the_fingerprint_covers_the_whole_public_key() {
        let public = generate_pq_keypair().public;
        let other = generate_pq_keypair().public.to_bytes();
        let fingerprint = request_key_fingerprint(&public);
        assert_eq!(fingerprint.len(), 64);
        for half in [0..ML_KEM_1024_EK_LEN, ML_KEM_1024_EK_LEN..other.len()] {
            let mut swapped = public.to_bytes();
            swapped[half.clone()].copy_from_slice(&other[half]);
            let swapped = PqPublicKey::from_bytes(&swapped).unwrap();
            assert_ne!(request_key_fingerprint(&swapped), fingerprint);
        }
    }
}
