//! Owner-side file requests: creating links, turning them off, and filing received uploads.
//!
//! The browser page encrypts to the vault's hybrid post-quantum key. The link carries the key's
//! fingerprint, so it is always worked out here from the unlocked vault, never from the server.

use std::{
    io::{self, Read},
    sync::Mutex,
};

use drive_core::{
    decode_b64, decrypt_chunk, generate_key, open_request_upload, request_key_fingerprint,
    PqPublicKey, RequestUploadMetadata, SecretKey, VaultKeys, CHUNK_SIZE, REQUEST_CHUNK_VERSION,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{check_response, parse_uuid, DriveClient, DriveError, NewFile, UnlockedVault};

const RECEIVED_ID_CONTEXT: &str = "opsdesk-drive v1 received-file-id";
const MAX_REQUEST_FILE_BYTES: u64 = 1 << 40;
const MAX_REQUEST_FILES: u32 = 10_000;

/// The contents of a received file, fetched and decrypted as they are read.
struct UploadContents<'a, C> {
    client: &'a DriveClient,
    upload_id: Uuid,
    meta: &'a RequestUploadMetadata,
    chunks: C,
    plaintext: Zeroizing<Vec<u8>>,
    /// How much of `plaintext` was handed out.
    read: usize,
    /// Why reading stopped. Passed on as an `io::Error`, it would lose what kind of problem it was.
    problem: &'a Mutex<Option<DriveError>>,
}

impl<C: Iterator<Item = (usize, UploadChunkDto)>> UploadContents<'_, C> {
    fn open(&self, position: usize, chunk: &UploadChunkDto) -> Result<Zeroizing<Vec<u8>>, DriveError> {
        let integrity = |message: &str| DriveError::Integrity {
            message: message.to_string(),
        };
        let index = u32::try_from(chunk.chunk_index)
            .map_err(|_| integrity("negative chunk index from server"))?;
        if index as usize != position {
            return Err(integrity("non-contiguous upload chunks"));
        }
        let encrypted = self.client.get_blob(chunk.blob_id).map_err(|error| match error {
            DriveError::NotFound { .. } => integrity("the server lost a piece of this upload"),
            other => other,
        })?;
        if i64::try_from(encrypted.len()).ok() != Some(chunk.size_bytes) {
            return Err(integrity("upload chunk size mismatch"));
        }
        let plaintext = Zeroizing::new(decrypt_chunk(
            &self.meta.file_key,
            self.upload_id,
            index,
            REQUEST_CHUNK_VERSION,
            &encrypted,
        )?);
        let expected_len = if index + 1 < self.meta.chunk_count {
            CHUNK_SIZE as u64
        } else {
            self.meta.size_bytes - u64::from(self.meta.chunk_count - 1) * CHUNK_SIZE as u64
        };
        if plaintext.len() as u64 != expected_len {
            return Err(integrity("upload chunk has the wrong plaintext size"));
        }
        Ok(plaintext)
    }
}

impl<C: Iterator<Item = (usize, UploadChunkDto)>> Read for UploadContents<'_, C> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.read == self.plaintext.len()
            && let Some((position, chunk)) = self.chunks.next()
        {
            self.plaintext = self.open(position, &chunk).map_err(|error| {
                let told = io::Error::other(error.to_string());
                if let Ok(mut problem) = self.problem.lock() {
                    *problem = Some(error);
                }
                told
            })?;
            self.read = 0;
        }
        let read = (&self.plaintext[self.read..]).read(buf)?;
        self.read += read;
        Ok(read)
    }
}

#[derive(Debug, Clone, Serialize)]
struct CreateFileRequestDto {
    folder_id: Uuid,
    max_file_bytes: u64,
    max_files: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct FileRequestDto {
    id: Uuid,
    folder_id: Uuid,
    max_file_bytes: u64,
    max_files: u32,
    #[serde(default)]
    expires_at: Option<i64>,
    created_at: i64,
    uploads_received: u64,
    uploads_pending: u64,
    #[serde(default)]
    ended: bool,
}

/// The part of a request's public details that its link depends on. Older servers leave it out.
#[derive(Debug, Clone, Deserialize)]
struct OfferedKeyDto {
    #[serde(default)]
    public_key_b64: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
struct FileRequestUploadsDto {
    folder_id: Uuid,
    max_file_bytes: u64,
    uploads: Vec<PendingUploadDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct PendingUploadDto {
    id: Uuid,
    encrypted_meta_b64: String,
    size_bytes: u64,
    chunk_count: u32,
    chunks: Vec<UploadChunkDto>,
}

#[derive(Debug, Clone, Deserialize)]
struct UploadChunkDto {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileRequestResult {
    pub request_id: String,
    pub url: String,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileRequestSummary {
    pub request_id: String,
    pub folder_id: String,
    pub max_file_bytes: u64,
    pub max_files: u32,
    pub expires_at: Option<i64>,
    pub created: i64,
    pub uploads_received: u64,
    pub uploads_pending: u64,
    /// It accepts no more files. Some that were sent before are still waiting.
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ReceivedFile {
    pub upload_id: String,
    pub node_id: String,
    pub name: String,
    pub size_bytes: u64,
    pub folder_id: String,
}

/// What there was to collect.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct CollectedFiles {
    pub files: Vec<ReceivedFile>,
    /// The uploads that do not open. They stay on the server until somebody removes them with
    /// [`DriveClient::remove_unreadable_uploads`].
    pub unreadable: Vec<String>,
}

#[uniffi::export]
impl DriveClient {
    /// Create a link that lets someone without an account send files into `folder_id`.
    pub fn create_file_request(
        &self,
        folder_id: String,
        max_file_bytes: u64,
        max_files: u32,
        expires_at: Option<i64>,
    ) -> Result<FileRequestResult, DriveError> {
        let parsed_folder = parse_uuid(&folder_id, "folder_id")?;
        if max_file_bytes == 0 || max_file_bytes > MAX_REQUEST_FILE_BYTES {
            return Err(DriveError::InvalidArgument {
                message: format!(
                    "max_file_bytes must be between 1 and {MAX_REQUEST_FILE_BYTES}"
                ),
            });
        }
        if max_files == 0 || max_files > MAX_REQUEST_FILES {
            return Err(DriveError::InvalidArgument {
                message: format!("max_files must be between 1 and {MAX_REQUEST_FILES}"),
            });
        }

        self.refuse_older_copy(None)?;
        let vault = self.fetch_and_unlock_vault()?;
        let pq = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no public key for file requests".to_string(),
            })?;

        let request = CreateFileRequestDto {
            folder_id: parsed_folder,
            max_file_bytes,
            max_files,
            expires_at,
        };
        let url = format!("{}/api/v1/file-requests", self.base_url);
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&request)
            .send()?;
        let created: FileRequestDto = check_response(resp)?.json()?;
        let link = match self.request_link(created.id, &pq.public) {
            Ok(link) => link,
            Err(error) => {
                // Without its link, the request is of no use to anyone.
                let _ = self.disable_file_request(created.id.to_string());
                return Err(error);
            }
        };
        Ok(FileRequestResult {
            request_id: created.id.to_string(),
            url: link,
            expires_at: created.expires_at,
        })
    }

    /// The link of a file request that still accepts files.
    pub fn file_request_link(&self, request_id: String) -> Result<String, DriveError> {
        let parsed_id = parse_uuid(&request_id, "request_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let pq = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no public key for file requests".to_string(),
            })?;
        self.request_link(parsed_id, &pq.public)
    }

    /// List active file request links, newest first.
    pub fn list_file_requests(&self) -> Result<Vec<FileRequestSummary>, DriveError> {
        let entries: Vec<FileRequestDto> = self.get_json("file-requests")?;
        Ok(entries
            .into_iter()
            .map(|entry| FileRequestSummary {
                request_id: entry.id.to_string(),
                folder_id: entry.folder_id.to_string(),
                max_file_bytes: entry.max_file_bytes,
                max_files: entry.max_files,
                expires_at: entry.expires_at,
                created: entry.created_at,
                uploads_received: entry.uploads_received,
                uploads_pending: entry.uploads_pending,
                ended: entry.ended,
            })
            .collect())
    }

    /// Turn off a file request link. Files already sent can still be fetched and filed.
    pub fn disable_file_request(&self, request_id: String) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&request_id, "request_id")?;
        let url = format!("{}/api/v1/file-requests/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    /// Fetch, verify under the request's limits, decrypt, and file every pending upload for
    /// `request_id` into its chosen folder. Each upload is acknowledged only after the file has
    /// been committed to the vault.
    pub fn fetch_file_request_uploads(
        &self,
        request_id: String,
    ) -> Result<CollectedFiles, DriveError> {
        let parsed_request = parse_uuid(&request_id, "request_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        if vault.pq_keypair.is_none() {
            return Err(DriveError::InvalidArgument {
                message: "this vault has no key for file requests".to_string(),
            });
        }

        let url = format!(
            "{}/api/v1/file-requests/{parsed_request}/uploads",
            self.base_url
        );
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(crate::NODE_REQUEST_TIMEOUT)
            .send()?;
        let listing: FileRequestUploadsDto = check_response(resp)?.json()?;
        // In the trash, nobody would find them.
        let folder = self.find_node(listing.folder_id)?.filter(|node| node.deleted_at.is_none()).map(|node| node.id);
        let mut files = Vec::new();
        let mut unreadable = Vec::new();
        for upload in listing.uploads {
            let id = upload.id;
            match self.receive_upload(
                &vault,
                parsed_request,
                folder,
                listing.max_file_bytes,
                upload,
            ) {
                Ok(file) => files.push(file),
                // Anyone with the link can send something that does not open. It must not keep the
                // files after it from arriving.
                Err(
                    DriveError::Integrity { .. }
                    | DriveError::Crypto { .. }
                    | DriveError::InvalidArgument { .. },
                ) => unreadable.push(id.to_string()),
                Err(error) => return Err(error),
            }
        }
        Ok(CollectedFiles { files, unreadable })
    }

    /// Remove uploads that did not open from the server, for good. `upload_ids` are those that
    /// [`DriveClient::fetch_file_request_uploads`] just named.
    pub fn remove_unreadable_uploads(
        &self,
        request_id: String,
        upload_ids: Vec<String>,
    ) -> Result<(), DriveError> {
        let request = parse_uuid(&request_id, "request_id")?;
        for id in upload_ids {
            self.let_go_of_upload(request, parse_uuid(&id, "upload_id")?)?;
        }
        Ok(())
    }
}

impl DriveClient {
    /// Check, decrypt and file one upload, then tell the server that it may let go of it.
    fn receive_upload(
        &self,
        vault: &UnlockedVault,
        parsed_request: Uuid,
        folder: Option<Uuid>,
        max_file_bytes: u64,
        upload: PendingUploadDto,
    ) -> Result<ReceivedFile, DriveError> {
        // Empty for the top level.
        let folder_id = folder.map(|id| id.to_string()).unwrap_or_default();
        let PendingUploadDto {
            id: upload_id,
            encrypted_meta_b64,
            size_bytes: declared_size,
            chunk_count,
            chunks,
        } = upload;
        if declared_size > max_file_bytes {
            return Err(DriveError::Integrity {
                message: format!(
                    "upload {upload_id} exceeds this request's size limit"
                ),
            });
        }
        let meta_bytes = decode_b64(&encrypted_meta_b64)?;
        let open = |keys: &VaultKeys| {
            let pq = keys.pq_keypair.as_ref()?;
            open_request_upload(&pq.secret, parsed_request, upload_id, &meta_bytes).ok()
        };
        // It may have been sent before the vault got its current keys.
        let meta = std::iter::once(&vault.keys)
            .chain(vault.older.iter().map(|older| &older.keys))
            .find_map(open)
            .ok_or_else(|| DriveError::Integrity {
                message: format!("upload {upload_id} cannot be opened with this vault's keys"),
            })?;
        if meta.chunk_count != chunk_count || meta.size_bytes != declared_size {
            return Err(DriveError::Integrity {
                message: format!(
                    "upload {upload_id} metadata does not match its envelope"
                ),
            });
        }
        if meta.name.trim().is_empty()
            || meta.name.contains('/')
            || meta.name.contains('\\')
            || meta.name.contains('\0')
        {
            return Err(DriveError::Integrity {
                message: format!("upload {upload_id} has an invalid file name"),
            });
        }
        let expected_chunks = if meta.size_bytes == 0 {
            0
        } else {
            (meta.size_bytes - 1) / CHUNK_SIZE as u64 + 1
        };
        if u64::from(meta.chunk_count) != expected_chunks {
            return Err(DriveError::Integrity {
                message: format!("upload {upload_id} has an invalid chunk count"),
            });
        }

        // Also what was filed under older keys, just before the vault got its current ones.
        let older = vault.older.iter().map(|older| &older.keys.master_key);
        let mut ids = std::iter::once(&vault.master_key)
            .chain(older)
            .map(|key| received_node_id(key, parsed_request, upload_id));
        let new_id = ids.next().expect("the current key");
        let stored = std::iter::once(new_id)
            .chain(ids)
            .find_map(|id| self.node_exists(id).map(|exists| exists.then_some(id)).transpose())
            .transpose()?;
        let node_id = stored.unwrap_or(new_id);
        // Stored by an earlier try that could not be acknowledged. It may have been renamed,
        // moved, edited or deleted since, all of which must be left alone.
        if stored.is_some() {
            self.let_go_of_upload(parsed_request, upload_id)?;
            return Ok(ReceivedFile {
                upload_id: upload_id.to_string(),
                node_id: node_id.to_string(),
                name: meta.name,
                size_bytes: meta.size_bytes,
                folder_id,
            });
        }

        let mut chunks = chunks;
        chunks.sort_by_key(|chunk| chunk.chunk_index);
        if chunks.len() != meta.chunk_count as usize {
            return Err(DriveError::Integrity {
                message: format!("upload {upload_id} is missing chunks"),
            });
        }

        // Decrypted a chunk at a time as it is stored, so that nothing readable is on disk.
        let problem = Mutex::new(None);
        let contents = UploadContents {
            client: self,
            upload_id,
            meta: &meta,
            chunks: chunks.into_iter().enumerate(),
            plaintext: Zeroizing::new(Vec::new()),
            read: 0,
            problem: &problem,
        };
        let new = NewFile {
            node_id,
            version: super::DEFAULT_FILE_VERSION,
            parent_id: folder,
            name: meta.name.clone(),
            mime_type: meta.mime_type.clone(),
            size_bytes: meta.size_bytes,
            file_key: generate_key(),
            marks: Default::default(),
            taken_at: None,
            resume_digest: None,
        };
        let stored = self.store_contents(vault, new, contents, None);
        let problem = problem.into_inner().unwrap_or_default();
        let uploaded = stored.map_err(|error| problem.unwrap_or(error))?;

        self.let_go_of_upload(parsed_request, upload_id)?;

        Ok(ReceivedFile {
            upload_id: upload_id.to_string(),
            node_id: uploaded.node_id,
            name: meta.name,
            size_bytes: meta.size_bytes,
            folder_id,
        })
    }

    /// The server no longer has to keep it.
    fn let_go_of_upload(&self, request: Uuid, upload: Uuid) -> Result<(), DriveError> {
        let url = format!("{}/api/v1/file-requests/{request}/uploads/{upload}", self.base_url);
        check_response(self.with_auth(self.http.delete(&url)).send()?)?;
        Ok(())
    }

    /// The link of a request, once the server is known to offer senders this very key.
    fn request_link(&self, id: Uuid, public_key: &PqPublicKey) -> Result<String, DriveError> {
        let url = format!("{}/api/v1/request/{id}", self.base_url);
        let resp = self.http.get(&url).send()?;
        let offered: OfferedKeyDto = check_response(resp)?.json()?;
        let Some(offered) = offered.public_key_b64 else {
            return Err(DriveError::InvalidArgument {
                message: "update your server first: it does not support post-quantum file requests"
                    .to_string(),
            });
        };
        if decode_b64(&offered)? != public_key.to_bytes() {
            return Err(DriveError::Integrity {
                message: "the server offers senders a key that is not this vault's".to_string(),
            });
        }
        let fingerprint = request_key_fingerprint(public_key);
        Ok(format!("{}/r/{id}#{fingerprint}", self.base_url))
    }

    /// Whether the server knows the item, including one in the trash or deleted for good.
    fn node_exists(&self, id: Uuid) -> Result<bool, DriveError> {
        let url = format!("{}/api/v1/nodes/{id}", self.base_url);
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(crate::NODE_REQUEST_TIMEOUT)
            .send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        check_response(resp)?;
        Ok(true)
    }
}

/// The id a received file is stored under: always the same for one upload, so that it cannot be
/// stored twice, and not something the server or the sender can work out.
fn received_node_id(master_key: &SecretKey, request_id: Uuid, upload_id: Uuid) -> Uuid {
    let key = Zeroizing::new(blake3::derive_key(RECEIVED_ID_CONTEXT, master_key.as_bytes()));
    let mut hasher = blake3::Hasher::new_keyed(&key);
    hasher.update(request_id.as_bytes());
    hasher.update(upload_id.as_bytes());
    let mut id = [0u8; 16];
    id.copy_from_slice(&hasher.finalize().as_bytes()[..16]);
    uuid::Builder::from_random_bytes(id).into_uuid()
}
