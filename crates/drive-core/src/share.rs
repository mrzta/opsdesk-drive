//! Public links. The link's own key opens a payload with the file's key, so the server that serves
//! the link learns neither.

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    crypto::{derive_kek, generate_salt},
    decrypt_bytes_with_aad, encode_b64, encrypt_bytes_with_aad, error::CoreError, generate_key, pad_metadata,
    unpad_metadata, FileMetadata, SecretKey, SALT_LEN,
};

const PAYLOAD_AAD: &[u8] = b"opsdesk-share-payload-v1";
const PAGE_AAD: &[u8] = b"opsdesk-share-page-v1";
const KEY_WRAP_AAD: &[u8] = b"opsdesk-share-key-v2";
const OWNER_SECRET_AAD: &str = "opsdesk-share-owner-secret-v1";
/// Links from before the salt was authenticated have "OSDSPW01". `static/share.html` opens both.
const PASSWORD_PAYLOAD_MAGIC: &[u8; 8] = b"OSDSPW02";
pub const FOLDER_SHARE_PAGE_SIZE: usize = 100;

/// What the share page needs to decrypt the file. `static/share.html` reads the same fields.
#[derive(Serialize, Deserialize)]
struct SharePayload {
    file_key_b64: String,
    name: String,
    size_bytes: u64,
    mime_type: String,
    chunk_version: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<SharedPieces>,
}

/// See [`crate::EarlierPieces`].
#[derive(Serialize, Deserialize)]
struct SharedPieces {
    file_key_b64: String,
    chunk_version: u64,
    pieces: Vec<(u32, u32)>,
}

fn shared_pieces(metadata: &FileMetadata) -> Vec<SharedPieces> {
    metadata
        .earlier
        .iter()
        .map(|earlier| SharedPieces {
            file_key_b64: encode_b64(earlier.file_key.as_bytes()),
            chunk_version: earlier.version,
            pieces: earlier.pieces.clone(),
        })
        .collect()
}

/// A file's payload for the server, and the key that goes into the link after the `#`.
pub struct SealedShare {
    pub encrypted_payload_b64: String,
    pub link_key: String,
}

/// What the owner keeps of a link, to hand it out again later. The server stores it sealed with the vault's
/// key and learns nothing from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LinkSecret {
    /// What goes into the link after the `#`.
    pub fragment: String,
    /// Whether the link opens only with a password.
    #[serde(default)]
    pub password: bool,
}

/// Bound to the link and to what it is for, so that the server cannot pass off one link as another.
fn owner_secret_aad(share_id: Uuid, node_id: Uuid) -> Vec<u8> {
    format!("{OWNER_SECRET_AAD}:{share_id}:{node_id}").into_bytes()
}

pub fn seal_link_secret(
    key: &SecretKey,
    share_id: Uuid,
    node_id: Uuid,
    secret: &LinkSecret,
) -> Result<Vec<u8>, CoreError> {
    // Padded, so that its length does not say more than the server sees anyway.
    let padded = pad_metadata(&serde_json::to_vec(secret)?)?;
    encrypt_bytes_with_aad(key, &padded, &owner_secret_aad(share_id, node_id))
}

/// None for what this key did not seal for this link.
pub fn open_link_secret(key: &SecretKey, share_id: Uuid, node_id: Uuid, sealed: &[u8]) -> Option<LinkSecret> {
    let padded = decrypt_bytes_with_aad(key, sealed, &owner_secret_aad(share_id, node_id)).ok()?;
    serde_json::from_slice(unpad_metadata(&padded).ok()?).ok()
}

pub fn seal_share(metadata: &FileMetadata, node_version: u64) -> Result<SealedShare, CoreError> {
    seal_share_with_password(metadata, node_version, None)
}

pub fn seal_share_with_password(
    metadata: &FileMetadata,
    node_version: u64,
    password: Option<&str>,
) -> Result<SealedShare, CoreError> {
    let key = generate_key();
    let payload = serde_json::to_vec(&SharePayload {
        file_key_b64: encode_b64(metadata.file_key.as_bytes()),
        name: metadata.name.clone(),
        size_bytes: metadata.size_bytes,
        mime_type: metadata.mime_type.clone(),
        chunk_version: metadata.chunk_version(node_version),
        earlier: shared_pieces(metadata),
    })?;
    let inner = encrypt_bytes_with_aad(&key, &payload, PAYLOAD_AAD)?;
    seal_payload(inner, key, password)
}

fn seal_payload(
    inner: Vec<u8>,
    key: crate::SecretKey,
    password: Option<&str>,
) -> Result<SealedShare, CoreError> {
    let Some(password) = password.filter(|value| !value.is_empty()) else {
        return Ok(SealedShare {
            encrypted_payload_b64: encode_b64(&inner),
            link_key: URL_SAFE_NO_PAD.encode(key.as_bytes()),
        });
    };
    let salt = generate_salt();
    let kek = derive_kek(password, &salt)?;
    let wrapped_key = encrypt_bytes_with_aad(&kek, key.as_bytes(), &[KEY_WRAP_AAD, &salt].concat())?;
    let mut stored = Vec::with_capacity(PASSWORD_PAYLOAD_MAGIC.len() + SALT_LEN + inner.len());
    stored.extend_from_slice(PASSWORD_PAYLOAD_MAGIC);
    stored.extend_from_slice(&salt);
    stored.extend_from_slice(&inner);
    Ok(SealedShare {
        encrypted_payload_b64: encode_b64(&stored),
        link_key: URL_SAFE_NO_PAD.encode(&wrapped_key),
    })
}

pub struct FolderShareEntry {
    pub node_id: Uuid,
    pub relative_path: String,
    pub metadata: FileMetadata,
    pub node_version: u64,
}

pub struct SealedFolderShare {
    pub encrypted_payload_b64: String,
    pub encrypted_pages_b64: Vec<String>,
    pub link_key: String,
}

#[derive(Serialize)]
struct FolderSharePayload {
    kind: &'static str,
    name: String,
    page_count: u32,
    file_count: u64,
    total_bytes: u64,
}

#[derive(Serialize)]
struct FolderPagePayload {
    files: Vec<FolderShareFilePayload>,
}

#[derive(Serialize)]
struct FolderShareFilePayload {
    id: Uuid,
    path: String,
    name: String,
    size_bytes: u64,
    mime_type: String,
    file_key_b64: String,
    chunk_version: u64,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<SharedPieces>,
}

pub fn seal_folder_share(folder_name: &str, entries: &[FolderShareEntry]) -> Result<SealedFolderShare, CoreError> {
    seal_folder_share_with_password(folder_name, entries, None)
}

pub fn seal_folder_share_with_password(
    folder_name: &str,
    entries: &[FolderShareEntry],
    password: Option<&str>,
) -> Result<SealedFolderShare, CoreError> {
    let key = generate_key();
    let page_count = entries.len().div_ceil(FOLDER_SHARE_PAGE_SIZE);
    let total_bytes = entries.iter().try_fold(0u64, |sum, entry| {
        sum.checked_add(entry.metadata.size_bytes)
    }).ok_or(CoreError::EncryptionFailed)?;
    let root = serde_json::to_vec(&FolderSharePayload {
        kind: "folder",
        name: folder_name.to_string(),
        page_count: u32::try_from(page_count).map_err(|_| CoreError::EncryptionFailed)?,
        file_count: u64::try_from(entries.len()).map_err(|_| CoreError::EncryptionFailed)?,
        total_bytes,
    })?;
    let inner = encrypt_bytes_with_aad(&key, &root, PAYLOAD_AAD)?;
    let Some(password) = password.filter(|value| !value.is_empty()) else {
        let mut encrypted_pages = Vec::with_capacity(page_count);
        encrypted_pages = make_folder_pages(&key, entries, encrypted_pages)?;
        return Ok(SealedFolderShare {
            encrypted_payload_b64: encode_b64(&inner),
            encrypted_pages_b64: encrypted_pages,
            link_key: URL_SAFE_NO_PAD.encode(key.as_bytes()),
        });
    };
    let salt = generate_salt();
    let kek = derive_kek(password, &salt)?;
    let wrapped_key = encrypt_bytes_with_aad(&kek, key.as_bytes(), &[KEY_WRAP_AAD, &salt].concat())?;
    let mut stored = Vec::with_capacity(PASSWORD_PAYLOAD_MAGIC.len() + SALT_LEN + inner.len());
    stored.extend_from_slice(PASSWORD_PAYLOAD_MAGIC);
    stored.extend_from_slice(&salt);
    stored.extend_from_slice(&inner);
    let encrypted_pages = make_folder_pages(&key, entries, Vec::with_capacity(page_count))?;
    Ok(SealedFolderShare {
        encrypted_payload_b64: encode_b64(&stored),
        encrypted_pages_b64: encrypted_pages,
        link_key: URL_SAFE_NO_PAD.encode(&wrapped_key),
    })
}

fn make_folder_pages(
    key: &crate::SecretKey,
    entries: &[FolderShareEntry],
    mut encrypted_pages: Vec<String>,
) -> Result<Vec<String>, CoreError> {
    for (index, page) in entries.chunks(FOLDER_SHARE_PAGE_SIZE).enumerate() {
        let files = page.iter().map(|entry| FolderShareFilePayload {
            id: entry.node_id,
            path: if entry.relative_path.is_empty() {
                entry.metadata.name.clone()
            } else {
                entry.relative_path.clone()
            },
            name: entry.metadata.name.clone(),
            size_bytes: entry.metadata.size_bytes,
            mime_type: entry.metadata.mime_type.clone(),
            file_key_b64: encode_b64(entry.metadata.file_key.as_bytes()),
            chunk_version: entry.metadata.chunk_version(entry.node_version),
            earlier: shared_pieces(&entry.metadata),
        }).collect();
        let plaintext = serde_json::to_vec(&FolderPagePayload { files })?;
        let mut aad = Vec::with_capacity(PAGE_AAD.len() + 4);
        aad.extend_from_slice(PAGE_AAD);
        aad.extend_from_slice(&u32::try_from(index).map_err(|_| CoreError::EncryptionFailed)?.to_be_bytes());
        encrypted_pages.push(encode_b64(&encrypt_bytes_with_aad(key, &plaintext, &aad)?));
    }
    Ok(encrypted_pages)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_the_owner_keeps_of_a_link_opens_only_for_that_link() {
        let key = generate_key();
        let (share, node) = (Uuid::new_v4(), Uuid::new_v4());
        let secret = LinkSecret { fragment: "k3J9aQ2mZp0Vx7Lw".to_string(), password: true };
        let sealed = seal_link_secret(&key, share, node, &secret).unwrap();
        assert_eq!(open_link_secret(&key, share, node, &sealed), Some(secret.clone()));

        assert_eq!(open_link_secret(&generate_key(), share, node, &sealed), None);
        assert_eq!(open_link_secret(&key, Uuid::new_v4(), node, &sealed), None);
        assert_eq!(open_link_secret(&key, share, Uuid::new_v4(), &sealed), None);
        let mut changed = sealed.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert_eq!(open_link_secret(&key, share, node, &changed), None);

        // With and without a password it is as long, and the fragment is not in it as it is.
        let open = LinkSecret { fragment: "short".to_string(), password: false };
        assert_eq!(seal_link_secret(&key, share, node, &open).unwrap().len(), sealed.len());
        assert!(!sealed.windows(secret.fragment.len()).any(|part| part == secret.fragment.as_bytes()));
    }
}
