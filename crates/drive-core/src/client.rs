//! The rules that every client follows: how the keys are opened, what of an item's details is believed, and how
//! new details are sealed. The apps and the page in the browser share them, so that none is laxer than another.
//!
//! Nothing in here talks to a server or asks for the time.

use std::io::{self, Read, Seek};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    authenticate_metadata, date_in_name, decode_b64, decrypt_bytes_with_aad, encrypt_bytes_with_aad, pad_metadata,
    photo_facts, taken_at, unpad_metadata, decrypt_metadata, decrypt_metadata_pq, decrypt_node_metadata,
    decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64, encrypt_metadata, encrypt_metadata_pq,
    encrypt_node_metadata, encrypt_node_metadata_pq, is_likely_date, mime_type_of, node_metadata_aad, older_keys_for,
    open_older_keys, unwrap_master_key_with_kek, verify_metadata, CoreError, EncryptedMasterKey, FileMetadata, Marks,
    NodeBinding, NodeKind, NodeMetadata, OlderKeys, PqKeyPair, PqPublicKey, PreviewKey, SealedMetadata, SecretKey,
    VaultKeys, CHUNK_SIZE, MIN_BLOB_LEN, PQ_ENVELOPE_MAGIC, SALT_LEN, UNKNOWN_MIME_TYPE,
};

const INFO_AAD_CONTEXT: &str = "opsdesk-drive v1 device-info:";

#[derive(Debug, Error)]
pub enum ClientError {
    #[error("{0}")]
    Refused(String),

    #[error(transparent)]
    Crypto(#[from] CoreError),

    /// The server handed out something that cannot be right.
    #[error("integrity verification failed: {message}")]
    Integrity { message: String },
}

fn wrong(message: &str) -> ClientError {
    ClientError::Integrity { message: message.to_string() }
}

/// The server cannot see how good a password is, and whoever has a copy of its data can try out passwords for as long
/// as they like.
pub const SHORTEST_PASSWORD: usize = 12;

pub fn check_new_password(password: &str) -> Result<(), ClientError> {
    // An app would take it for one from an invitation, which is meant for the server.
    if looks_like_starting_password(password) {
        return Err(ClientError::Refused("that looks like a starting password; use four random words, for example".to_string()));
    }
    if password.chars().count() < SHORTEST_PASSWORD {
        return Err(ClientError::Refused(format!("use at least {SHORTEST_PASSWORD} characters, such as four random words")));
    }
    if password.chars().collect::<std::collections::HashSet<_>>().len() < 5 {
        return Err(ClientError::Refused("that is too easy to guess; use four random words, for example".to_string()));
    }
    Ok(())
}

/// Whether this is written like the starting passwords that a server makes, for the admin or in an invitation.
pub fn looks_like_starting_password(text: &str) -> bool {
    let letters: Vec<char> = text.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    letters.len() == 16 && letters.iter().all(|c| c.is_ascii_uppercase() || ('2'..='9').contains(c))
}

/// Two items in a folder with the same key count as the same name.
pub fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

pub fn is_media(mime_type: &str) -> bool {
    mime_type.starts_with("image/") || mime_type.starts_with("video/")
}

/// When a photo or video was taken, from what is noted or else from its name.
pub fn dated(taken_at: Option<i64>, name: &str, mime_type: &str) -> Option<i64> {
    if !is_media(mime_type) {
        return None;
    }
    taken_at.filter(|date| is_likely_date(*date)).or_else(|| date_in_name(name))
}

/// What goes to the server of a file's details, in base64: sealed, and bound to the file, its folder and version.
pub fn seal_file_details(
    vault: &VaultKeys,
    binding: &NodeBinding,
    metadata: &FileMetadata,
) -> Result<String, ClientError> {
    let aad = node_metadata_aad(binding.node_id, binding.version, NodeKind::File.as_u8());
    let sealed = match &vault.pq_keypair {
        Some(kp) => encrypt_metadata_pq(&kp.public, metadata, &aad)?,
        None => encrypt_metadata(&vault.master_key, metadata, &aad)?,
    };
    Ok(encode_b64(&authenticate_metadata(&vault.master_key, binding, &sealed)))
}

/// The same for a folder.
pub fn seal_folder_details(
    vault: &VaultKeys,
    binding: &NodeBinding,
    metadata: &NodeMetadata,
) -> Result<String, ClientError> {
    let sealed = match &vault.pq_keypair {
        Some(kp) => encrypt_node_metadata_pq(&kp.public, binding.node_id, binding.version, metadata)?,
        None => encrypt_node_metadata(&vault.master_key, binding.node_id, binding.version, metadata)?,
    };
    Ok(encode_b64(&authenticate_metadata(&vault.master_key, binding, &sealed)))
}

/// The next version of `item`, with another name or in another folder. `current` is what the server says it is now, and
/// `now` is in seconds since 1970.
pub fn rename_item(
    vault: &UnlockedVault,
    item: Uuid,
    current: &NodeResponse,
    new_name: String,
    parent_id: Option<Uuid>,
    now: i64,
) -> Result<CommitNodeRequest, ClientError> {
    // Otherwise the server could have another item renamed in its place.
    if current.id != item {
        return Err(wrong("the server answered with another item"));
    }
    let old = node_binding(current)?;
    let version = current
        .version
        .checked_add(1)
        .ok_or_else(|| ClientError::Integrity { message: "overflowing node version".to_string() })?;
    let binding = NodeBinding { version: old.version + 1, parent_id, ..old };
    let encrypted_meta_b64 = if current.is_dir {
        if !current.chunks.is_empty() {
            return Err(wrong("a folder has no contents"));
        }
        let mut meta = open_verified_node_metadata(vault, current)?;
        if let NodeMetadata::Directory(folder) = &mut meta {
            folder.name = new_name;
            folder.updated_at = now;
        }
        seal_folder_details(vault, &binding, &meta)?
    } else {
        let mut meta = open_verified_file_metadata(vault, current)?;
        // What is missing here would be missing in the new version too.
        pieces_of(&meta, current.chunks.clone())?;
        meta.name = new_name;
        // Renaming reuses the old chunks, so keep the version they were encrypted under.
        meta.content_version = Some(meta.chunk_version(old.version));
        seal_file_details(vault, &binding, &meta)?
    };
    Ok(CommitNodeRequest {
        id: current.id,
        parent_id,
        is_dir: current.is_dir,
        encrypted_meta_b64,
        version,
        chunks: current.chunks.clone(),
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KeyStoreDto {
    pub cipher_suite: String,
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_older_keys_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRefDto {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CommitNodeRequest {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    #[serde(default)]
    pub chunks: Vec<ChunkRefDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeResponse {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    pub chunks: Vec<ChunkRefDto>,
    /// Not from older servers, nor for versions.
    #[serde(default)]
    pub created_at: Option<i64>,
    #[serde(default)]
    pub contents_at: Option<i64>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

impl NodeResponse {
    /// When a file's contents last changed. For folders, and from older servers, when anything did.
    pub fn changed_at(&self) -> i64 {
        self.contents_at.filter(|_| !self.is_dir).unwrap_or(self.updated_at)
    }
}

pub struct UnlockedVault {
    pub keys: VaultKeys,
    /// Only for opening what was stored before the vault got its current keys. Newest first.
    pub older: Vec<OlderKeys>,
    /// Which of the keys that a shared folder has had opened this. `None` for somebody's own drive.
    pub folder_key: Option<i64>,
}

/// Everything new is made with the current keys.
impl std::ops::Deref for UnlockedVault {
    type Target = VaultKeys;

    fn deref(&self) -> &VaultKeys {
        &self.keys
    }
}

impl UnlockedVault {
    /// Stays the same when the vault gets new keys.
    pub fn first_master_key(&self) -> &SecretKey {
        &self.older.last().map_or(&self.keys, |older| &older.keys).master_key
    }

    /// The keys that open an item's details: the current ones, unless older ones vouch for it.
    pub fn keys_for(&self, binding: &NodeBinding, raw: &[u8]) -> &VaultKeys {
        older_keys_for(&self.older, binding, raw).unwrap_or(&self.keys)
    }
}

pub fn unlock_vault_legacy(record: &KeyStoreDto, password: &str) -> Result<UnlockedVault, ClientError> {
    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| ClientError::Integrity {
        message: format!("keystore salt must be {SALT_LEN} bytes"),
    })?;
    unlock_vault_with_kek(record, &derive_kek(password, &salt)?)
}

pub fn unlock_vault_with_kek(
    record: &KeyStoreDto,
    kek: &SecretKey,
) -> Result<UnlockedVault, ClientError> {
    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| ClientError::Integrity {
        message: format!("keystore salt must be {SALT_LEN} bytes"),
    })?;
    let wrapped_key = decode_b64(&record.wrapped_master_key_b64)?;
    let encrypted_mk = EncryptedMasterKey { salt, wrapped_key };

    let master_key = unwrap_master_key_with_kek(kek, &encrypted_mk)?;
    unlock_pq_with_kek(record, master_key, kek)
}

pub fn unlock_pq_with_kek(
    record: &KeyStoreDto,
    master_key: SecretKey,
    kek: &SecretKey,
) -> Result<UnlockedVault, ClientError> {
    let pq_required =
        record.cipher_suite.contains("ML-KEM") || record.cipher_suite.contains("PQ");
    if pq_required
        && (record.pq_public_key_b64.is_none()
            || record.wrapped_pq_secret_key_b64.is_none())
    {
        return Err(ClientError::Integrity {
            message: "key bundle cipher suite requires post-quantum keys".to_string(),
        });
    }

    let pq_keypair = match (
        record.pq_public_key_b64.as_deref(),
        record.wrapped_pq_secret_key_b64.as_deref(),
    ) {
        (Some(pk_b64), Some(sk_b64)) => {
            let pk_bytes = decode_b64(pk_b64)?;
            let sk_bytes = decode_b64(sk_b64)?;
            let public = PqPublicKey::from_bytes(&pk_bytes)?;
            let secret = decrypt_pq_secret_key(&sk_bytes, kek)?;
            if secret.public_key() != public {
                return Err(ClientError::Integrity {
                    message: "server pq_public_key does not match decrypted PQ secret key"
                        .to_string(),
                });
            }
            Some(PqKeyPair { public, secret })
        }
        _ => None,
    };

    let older = match &record.wrapped_older_keys_b64 {
        Some(sealed) => open_older_keys(&master_key, &decode_b64(sealed)?)?,
        None => Vec::new(),
    };
    Ok(UnlockedVault {
        keys: VaultKeys { master_key, pq_keypair },
        older,
        folder_key: None,
    })
}

/// Fields of `node` that its metadata tag must match.
pub fn node_binding(node: &NodeResponse) -> Result<NodeBinding, ClientError> {
    Ok(NodeBinding {
        node_id: node.id,
        parent_id: node.parent_id,
        version: u64::try_from(node.version).map_err(|_| ClientError::Integrity {
            message: "negative node version from server".to_string(),
        })?,
        kind: if node.is_dir {
            NodeKind::Directory
        } else {
            NodeKind::File
        },
    })
}

/// Decrypt and authenticate directory or file node metadata.
pub fn open_verified_node_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<NodeMetadata, ClientError> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let vault = vault.keys_for(&binding, &raw);
    let sealed = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => sealed,
        SealedMetadata::Unverified(_) => return Err(ClientError::Integrity {
            message: format!("node {} has no authenticated details", node.id),
        }),
    };
    if sealed.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault.pq_keypair.as_ref().ok_or_else(|| ClientError::Integrity {
            message: "node metadata is PQ-sealed, but keystore has no PQ secret key".to_string(),
        })?;
        Ok(decrypt_node_metadata_pq(
            &kp.secret, node.id, binding.version, binding.kind, sealed,
        )?)
    } else {
        Ok(decrypt_node_metadata(
            &vault.master_key, node.id, binding.version, binding.kind, sealed,
        )?)
    }
}

/// Decrypt a file's details, refusing any that are not authenticated.
pub fn open_verified_file_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<FileMetadata, ClientError> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let vault = vault.keys_for(&binding, &raw);
    match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => {
            decrypt_node_file_metadata(vault, node.id, binding.version, sealed)
        }
        SealedMetadata::Unverified(_) => Err(ClientError::Integrity {
            message: format!(
                "this file has no authenticated details: it was uploaded by an older version or \
                 forged by the server. If you trust it, run: drive-cli download --node-id {} \
                 --allow-unverified --out <file>",
                node.id
            ),
        }),
    }
}

pub fn decrypt_node_file_metadata(
    vault: &VaultKeys,
    node_id: Uuid,
    version: u64,
    raw_meta: &[u8],
) -> Result<FileMetadata, ClientError> {
    let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
    if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| ClientError::Integrity {
                message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                    .to_string(),
            })?;
        Ok(decrypt_metadata_pq(&kp.secret, raw_meta, &aad)?)
    } else {
        Ok(decrypt_metadata(&vault.master_key, raw_meta, &aad)?)
    }
}

/// What lists show of an item.
pub struct Details {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub taken_at: Option<i64>,
    pub marks: Marks,
    /// The hash of a file's contents, if they are proven to be the owner's.
    pub content: Option<[u8; 32]>,
    /// For the small picture of a photo or video.
    pub preview_key: Option<PreviewKey>,
}

impl Details {
    pub fn content_id(&self) -> String {
        let mut digits = self.content.map(|hash| blake3::Hash::from(hash).to_hex().to_string());
        digits.iter_mut().for_each(|digits| digits.truncate(32));
        digits.unwrap_or_default()
    }

    pub fn dated_at(&self) -> Option<i64> {
        dated(self.taken_at, &self.name, &self.mime_type)
    }
}

impl From<FileMetadata> for Details {
    fn from(file: FileMetadata) -> Self {
        let marks = file.marks();
        // What stored it may not have known, such as the sync of earlier versions.
        let mime_type = match file.mime_type.as_str() {
            "" | UNKNOWN_MIME_TYPE => mime_type_of(&file.name).to_string(),
            _ => file.mime_type,
        };
        let content = blake3::Hash::from_hex(&file.blake3_hash).ok().map(|hash| *hash.as_bytes());
        let preview_key = content
            .filter(|_| is_media(&mime_type))
            .map(|content| PreviewKey::new(&file.file_key, &content));
        Self {
            marks,
            name: file.name,
            size_bytes: file.size_bytes,
            mime_type,
            taken_at: file.taken_at,
            content,
            preview_key,
        }
    }
}

impl From<NodeMetadata> for Details {
    fn from(item: NodeMetadata) -> Self {
        match item {
            NodeMetadata::File(file) => file.into(),
            NodeMetadata::Directory(folder) => Self {
                name: folder.name,
                size_bytes: 0,
                mime_type: "inode/directory".to_string(),
                taken_at: None,
                marks: Marks { starred: folder.starred, ..Marks::default() },
                content: None,
                preview_key: None,
            },
        }
    }
}

/// For `list_nodes`. Never fails, so that one bad entry cannot hide all the others; downloading an
/// unreadable entry reports the actual error.
pub fn list_entry(vault: &UnlockedVault, node: &NodeResponse) -> Details {
    shown_entry(node.id, decrypt_node_summary(vault, node))
}

/// What to show for the result of [`decrypt_node_summary`].
pub fn shown_entry(node_id: Uuid, opened: Result<(Details, bool), ClientError>) -> Details {
    match opened {
        Ok((details, true)) => details,
        Ok((details, false)) => {
            let name = format!("[UNVERIFIED] {}", details.name);
            Details { name, marks: Marks::default(), content: None, preview_key: None, ..details }
        }
        Err(_) => Details {
            name: format!("[UNREADABLE] {node_id}"),
            size_bytes: 0,
            mime_type: UNKNOWN_MIME_TYPE.to_string(),
            taken_at: None,
            marks: Marks::default(),
            content: None,
            preview_key: None,
        },
    }
}

/// Also returns whether they are authenticated.
pub fn decrypt_node_summary(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<(Details, bool), ClientError> {
    let binding = node_binding(node)?;
    let NodeBinding { version, kind, .. } = binding;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let vault = vault.keys_for(&binding, &raw);
    let (raw_meta, verified) = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => (sealed, true),
        SealedMetadata::Unverified(sealed) => (sealed, false),
    };

    if !node.is_dir
        && let Ok(file_meta) = decrypt_node_file_metadata(vault, node.id, version, raw_meta)
    {
        return Ok((file_meta.into(), verified));
    }

    let node_meta: NodeMetadata = if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| ClientError::Integrity {
                message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                    .to_string(),
            })?;
        decrypt_node_metadata_pq(&kp.secret, node.id, version, kind, raw_meta)?
    } else {
        decrypt_node_metadata(&vault.master_key, node.id, version, kind, raw_meta)?
    };

    Ok((node_meta.into(), verified))
}

/// Collision-free `v2` deterministic resume plan (matches `drive-cli`).
pub fn derive_resume_plan(
    master_key: &SecretKey,
    file_blake3: &[u8; 32],
    version: u64,
    session: Option<&str>,
) -> (Uuid, SecretKey) {
    let session_bytes = session.unwrap_or("").as_bytes();

    let mut node_input = Vec::with_capacity(16 + 32 + 8 + 4 + session_bytes.len());
    node_input.extend_from_slice(b"opsdesk-r-nodev2");
    node_input.extend_from_slice(file_blake3);
    node_input.extend_from_slice(&version.to_be_bytes());
    node_input.extend_from_slice(&(session_bytes.len() as u32).to_be_bytes());
    node_input.extend_from_slice(session_bytes);
    let node_hash = blake3::keyed_hash(master_key.as_bytes(), &node_input);
    let node_id = uuid_from_hash(node_hash.as_bytes());

    let mut key_input = Vec::with_capacity(16 + 32 + 8 + 4 + session_bytes.len());
    key_input.extend_from_slice(b"opsdesk-r-fkeyv2");
    key_input.extend_from_slice(file_blake3);
    key_input.extend_from_slice(&version.to_be_bytes());
    key_input.extend_from_slice(&(session_bytes.len() as u32).to_be_bytes());
    key_input.extend_from_slice(session_bytes);
    let key_hash = blake3::keyed_hash(master_key.as_bytes(), &key_input);
    let file_key = SecretKey::from_bytes(*key_hash.as_bytes());

    (node_id, file_key)
}

/// Session salt for re-uploading content whose previous node was deleted (matches `drive-cli`).
pub fn session_after_delete(session: Option<&str>, deleted_at: i64) -> String {
    format!("{}|after-delete-{deleted_at}", session.unwrap_or(""))
}

/// Collision-free `v2` deterministic chunk `blob_id` (matches `drive-cli`).
pub fn derive_resume_blob_id(
    file_key: &SecretKey,
    node_id: Uuid,
    version: u64,
    chunk_index: u32,
    file_blake3: &[u8; 32],
) -> Uuid {
    let mut input = Vec::with_capacity(16 + 16 + 8 + 4 + 32);
    input.extend_from_slice(b"opsdesk-r-blobv2");
    input.extend_from_slice(node_id.as_bytes());
    input.extend_from_slice(&version.to_be_bytes());
    input.extend_from_slice(&chunk_index.to_be_bytes());
    input.extend_from_slice(file_blake3);
    let hash = blake3::keyed_hash(file_key.as_bytes(), &input);
    uuid_from_hash(hash.as_bytes())
}

pub fn uuid_from_hash(bytes: &[u8; 32]) -> Uuid {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&bytes[..16]);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

/// The blobs in order, if there are exactly as many as a file of this size has.
pub fn pieces_of(metadata: &FileMetadata, mut chunks: Vec<ChunkRefDto>) -> Result<Vec<Uuid>, ClientError> {
    chunks.sort_by_key(|chunk| chunk.chunk_index);
    let complete = chunks.len() as u64 == metadata.size_bytes.div_ceil(CHUNK_SIZE as u64)
        && chunks.iter().enumerate().all(|(at, chunk)| i64::from(chunk.chunk_index) == at as i64);
    if !complete {
        return Err(ClientError::Integrity { message: "the server does not have the whole file".to_string() });
    }
    Ok(chunks.into_iter().map(|chunk| chunk.blob_id).collect())
}

pub fn open_piece(
    metadata: &FileMetadata,
    node_id: Uuid,
    version: u64,
    index: u32,
    sealed: &[u8],
) -> Result<Zeroizing<Vec<u8>>, ClientError> {
    let before = u64::from(index) * CHUNK_SIZE as u64;
    let size = metadata.size_bytes.saturating_sub(before).min(CHUNK_SIZE as u64);
    // Before the work, as one of the wrong size could make a lot of it.
    if size == 0 || sealed.len() as u64 != size + MIN_BLOB_LEN as u64 {
        return Err(wrong("a piece of the file has the wrong size"));
    }
    Ok(Zeroizing::new(metadata.open_piece(node_id, version, index, sealed)?))
}

#[derive(Serialize, Deserialize)]
pub struct DeviceInfo {
    pub name: String,
    pub platform: String,
}

/// Binds sealed details to their device, so the server cannot show them as another one's.
pub fn info_aad(id: Uuid) -> Vec<u8> {
    format!("{INFO_AAD_CONTEXT}{id}").into_bytes()
}

pub fn seal_device_info(key: &SecretKey, id: Uuid, info: &DeviceInfo) -> Result<Vec<u8>, ClientError> {
    let json = serde_json::to_vec(info).map_err(|err| ClientError::Crypto(err.into()))?;
    // Padded like other metadata, so the length of a name does not show.
    Ok(encrypt_bytes_with_aad(key, &pad_metadata(&json)?, &info_aad(id))?)
}

/// `None` rather than an error: one unreadable entry must not hide a device the user may need to
/// sign out.
pub fn open_device_info(key: &SecretKey, id: Uuid, sealed_b64: &str) -> Option<DeviceInfo> {
    let sealed = decode_b64(sealed_b64).ok()?;
    let padded = decrypt_bytes_with_aad(key, &sealed, &info_aad(id)).ok()?;
    serde_json::from_slice(unpad_metadata(&padded).ok()?).ok()
}

/// Files that earlier versions stored may not have their kind noted.
pub fn kind_of<'a>(name: &str, mime_type: &'a str) -> &'a str {
    if matches!(mime_type, "" | UNKNOWN_MIME_TYPE) { mime_type_of(name) } else { mime_type }
}

/// When a photo or video that is being uploaded was taken. A picture knows the time at the place where
/// it was taken, which a phone that has come home since does not. A video only knows it in UTC, so there
/// the phone knows better.
pub fn first_date(
    contents: &mut (impl Read + Seek),
    name: &str,
    mime_type: &str,
    told: Option<i64>,
    changed_at: Option<i64>,
) -> io::Result<Option<i64>> {
    let kind = kind_of(name, mime_type);
    let from_picture =
        if kind.starts_with("image/") { photo_facts(contents)?.taken_at } else { None };
    if let Some(date) = from_picture.or(told) {
        return Ok(Some(date));
    }
    let known = taken_at(contents, name, kind)?;
    Ok(if is_media(kind) { known.or(changed_at) } else { None })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{encrypt_chunk, generate_key, generate_pq_keypair, PieceHasher};

    fn vault() -> UnlockedVault {
        let keys = VaultKeys { master_key: generate_key(), pq_keypair: Some(generate_pq_keypair()) };
        UnlockedVault { keys, older: Vec::new(), folder_key: None }
    }

    /// A file with these pieces, and its details.
    fn stored(vault: &UnlockedVault, size: u64) -> (NodeResponse, FileMetadata) {
        let binding = NodeBinding { node_id: Uuid::new_v4(), parent_id: None, version: 3, kind: NodeKind::File };
        let metadata = FileMetadata {
            name: "film.mp4".to_string(),
            size_bytes: size,
            mime_type: "video/mp4".to_string(),
            file_key: generate_key(),
            blake3_hash: PieceHasher::default().hash().to_hex().to_string(),
            content_version: None,
            starred: true,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let chunks = (0..size.div_ceil(CHUNK_SIZE as u64) as i32)
            .map(|chunk_index| ChunkRefDto { chunk_index, blob_id: Uuid::new_v4(), size_bytes: 1 })
            .collect();
        let node = NodeResponse {
            id: binding.node_id,
            parent_id: None,
            is_dir: false,
            encrypted_meta_b64: seal_file_details(vault, &binding, &metadata).unwrap(),
            version: 3,
            chunks,
            created_at: None,
            contents_at: None,
            updated_at: 0,
            deleted_at: None,
        };
        (node, metadata)
    }

    #[test]
    fn only_the_item_that_was_meant_is_renamed_and_only_if_it_is_whole() {
        let vault = vault();
        let (node, _) = stored(&vault, 3 * CHUNK_SIZE as u64);
        let parent = Some(Uuid::new_v4());
        let new = rename_item(&vault, node.id, &node, "new.mp4".to_string(), parent, 5).unwrap();
        let again = NodeResponse { parent_id: parent, version: 4, encrypted_meta_b64: new.encrypted_meta_b64, ..node.clone() };
        let opened = open_verified_file_metadata(&vault, &again).unwrap();
        assert_eq!((opened.name.as_str(), opened.content_version, opened.starred), ("new.mp4", Some(3), true));
        assert_eq!((new.version, new.chunks.len()), (4, 3));

        // The server answers with another file, which is real too.
        assert!(rename_item(&vault, Uuid::new_v4(), &node, "new.mp4".to_string(), None, 5).is_err());
        for keep in [0, 2] {
            let mut short = node.clone();
            short.chunks.truncate(keep);
            assert!(rename_item(&vault, node.id, &short, "new.mp4".to_string(), None, 5).is_err(), "{keep} pieces");
        }
    }

    #[test]
    fn a_piece_of_the_wrong_size_is_refused_before_it_is_opened() {
        let vault = vault();
        let (node, metadata) = stored(&vault, CHUNK_SIZE as u64 + 10);
        let seal = |index, size: usize| encrypt_chunk(&metadata.file_key, node.id, index, 3, &vec![1; size]).unwrap();
        let open = |index, sealed: &[u8]| open_piece(&metadata, node.id, 3, index, sealed);
        assert_eq!(open(1, &seal(1, 10)).unwrap().len(), 10);
        assert!(open(1, &seal(1, 9)).is_err());
        assert!(open(1, &seal(1, 11)).is_err());
        assert!(open(0, &seal(0, 10)).is_err());
        assert!(open(2, &seal(2, 10)).is_err(), "there is no such piece");
        assert!(open(u32::MAX, &[]).is_err());
    }

    #[test]
    fn passwords_that_are_easy_to_guess_are_refused() {
        for wrong in ["short one", "aaaaaaaaaaaaaaaa", "abababababababab"] {
            assert!(matches!(check_new_password(wrong), Err(ClientError::Refused(_))), "{wrong}");
        }
        assert!(check_new_password("green tea every morning").is_ok());
    }
}
