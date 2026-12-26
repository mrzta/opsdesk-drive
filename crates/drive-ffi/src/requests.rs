//! Owner-side file requests: creating links, turning them off, and filing received uploads.
//!
//! Wire encryption uses the vault's X25519 key because the browser page can only use WebCrypto
//! primitives; see REPORT.md for the post-quantum limitation.

use std::{
    fs::{self, File},
    io::{BufWriter, Write},
};

use drive_core::{
    decode_b64, decrypt_chunk, open_request_upload, request_key_fingerprint,
    vault_x25519_public_key, SecretKey, CHUNK_SIZE, REQUEST_CHUNK_VERSION,
};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{check_response, parse_uuid, DriveClient, DriveError};

const RECEIVED_ID_CONTEXT: &str = "opsdesk-drive v1 received-file-id";
const MAX_REQUEST_FILE_BYTES: u64 = 1 << 40;
const MAX_REQUEST_FILES: u32 = 10_000;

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
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ReceivedFile {
    pub upload_id: String,
    pub node_id: String,
    pub name: String,
    pub size_bytes: u64,
    pub folder_id: String,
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

        let vault = self.fetch_and_unlock_vault()?;
        let pq = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no public key for file requests".to_string(),
            })?;
        let public_key = vault_x25519_public_key(&pq.public)?;
        let fingerprint = request_key_fingerprint(&public_key);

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
        let link = format!(
            "{}/r/{}#{}",
            self.base_url, created.id, fingerprint
        );
        Ok(FileRequestResult {
            request_id: created.id.to_string(),
            url: link,
            expires_at: created.expires_at,
        })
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
    ) -> Result<Vec<ReceivedFile>, DriveError> {
        let parsed_request = parse_uuid(&request_id, "request_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let pq = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::InvalidArgument {
                message: "this vault has no key for file requests".to_string(),
            })?;

        let url = format!(
            "{}/api/v1/file-requests/{parsed_request}/uploads",
            self.base_url
        );
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(crate::NODE_REQUEST_TIMEOUT)
            .send()?;
        let listing: FileRequestUploadsDto = check_response(resp)?.json()?;
        let folder_id = listing.folder_id;
        let max_file_bytes = listing.max_file_bytes;
        let mut received = Vec::new();

        for PendingUploadDto {
            id: upload_id,
            encrypted_meta_b64,
            size_bytes: declared_size,
            chunk_count,
            chunks,
        } in listing.uploads
        {
            if declared_size > max_file_bytes {
                return Err(DriveError::Integrity {
                    message: format!(
                        "upload {upload_id} exceeds this request's size limit"
                    ),
                });
            }
            let meta_bytes = decode_b64(&encrypted_meta_b64)?;
            let meta = open_request_upload(&pq.secret, parsed_request, upload_id, &meta_bytes)?;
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

            let node_id = received_node_id(&vault.master_key, parsed_request, upload_id);
            let ack_url = format!(
                "{}/api/v1/file-requests/{}/uploads/{}",
                self.base_url, parsed_request, upload_id
            );
            // Stored by an earlier try that could not be acknowledged. It may have been renamed,
            // moved, edited or deleted since, all of which must be left alone.
            if self.node_exists(node_id)? {
                let resp = self.with_auth(self.http.delete(&ack_url)).send()?;
                check_response(resp)?;
                received.push(ReceivedFile {
                    upload_id: upload_id.to_string(),
                    node_id: node_id.to_string(),
                    name: meta.name,
                    size_bytes: meta.size_bytes,
                    folder_id: folder_id.to_string(),
                });
                continue;
            }

            let mut chunks = chunks;
            chunks.sort_by_key(|chunk| chunk.chunk_index);
            if chunks.len() != meta.chunk_count as usize {
                return Err(DriveError::Integrity {
                    message: format!("upload {upload_id} is missing chunks"),
                });
            }

            let tmp_path = std::env::temp_dir().join(format!(
                "opsdesk-request-{}-{}.tmp",
                upload_id,
                Uuid::new_v4()
            ));
            let write_result: Result<(), DriveError> = (|| {
                let file = File::create(&tmp_path)?;
                let mut writer = BufWriter::new(file);
                let mut total: u64 = 0;
                for (expected_idx, chunk) in chunks.iter().enumerate() {
                    let index = u32::try_from(chunk.chunk_index).map_err(|_| {
                        DriveError::Integrity {
                            message: "negative chunk index from server".to_string(),
                        }
                    })?;
                    if index as usize != expected_idx {
                        return Err(DriveError::Integrity {
                            message: "non-contiguous upload chunks".to_string(),
                        });
                    }
                    let encrypted = self.get_blob(chunk.blob_id)?;
                    if i64::try_from(encrypted.len()).ok() != Some(chunk.size_bytes) {
                        return Err(DriveError::Integrity {
                            message: "upload chunk size mismatch".to_string(),
                        });
                    }
                    let plaintext = Zeroizing::new(decrypt_chunk(
                        &meta.file_key,
                        upload_id,
                        index,
                        REQUEST_CHUNK_VERSION,
                        &encrypted,
                    )?);
                    let expected_len = if index + 1 < meta.chunk_count {
                        CHUNK_SIZE as u64
                    } else {
                        meta.size_bytes - u64::from(meta.chunk_count - 1) * CHUNK_SIZE as u64
                    };
                    if plaintext.len() as u64 != expected_len {
                        return Err(DriveError::Integrity {
                            message: "upload chunk has the wrong plaintext size".to_string(),
                        });
                    }
                    writer.write_all(&plaintext)?;
                    total += plaintext.len() as u64;
                }
                writer.flush()?;
                writer.get_ref().sync_data()?;
                drop(writer);
                if total != meta.size_bytes {
                    return Err(DriveError::Integrity {
                        message: "upload size mismatch".to_string(),
                    });
                }
                Ok(())
            })();

            if let Err(error) = write_result {
                let _ = fs::remove_file(&tmp_path);
                return Err(error);
            }

            let filed = self.store_file(
                tmp_path.to_string_lossy().into_owned(),
                meta.name.clone(),
                meta.mime_type.clone(),
                Some(folder_id.to_string()),
                false,
                Some(node_id),
                None,
            );
            let _ = fs::remove_file(&tmp_path);
            let uploaded = filed?;

            let resp = self.with_auth(self.http.delete(&ack_url)).send()?;
            check_response(resp)?;

            received.push(ReceivedFile {
                upload_id: upload_id.to_string(),
                node_id: uploaded.node_id,
                name: meta.name,
                size_bytes: meta.size_bytes,
                folder_id: folder_id.to_string(),
            });
        }

        Ok(received)
    }
}

impl DriveClient {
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
