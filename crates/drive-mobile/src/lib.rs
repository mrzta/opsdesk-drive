use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::Path,
    sync::Arc,
};

use drive_core::{
    decode_b64, decrypt_chunk, decrypt_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64,
    encrypt_metadata_pq, encrypt_pq_secret_key, generate_key, generate_pq_keypair, generate_salt,
    protocol::{ChangesResponse, ChunkRef, CommitNodeRequest, KeyStoreRecord, NodeResponse},
    unwrap_master_key_with_kek, wrap_master_key_with_kek, ChunkEncryptor, FileMetadata, PqKeyPair,
    PqPublicKey, PQ_CIPHER_SUITE,
};
use reqwest::blocking::{Client, RequestBuilder, Response};
use thiserror::Error;
use uuid::Uuid;

uniffi::setup_scaffolding!();

const DEFAULT_KEYSTORE_ID: &str = "default";

#[derive(Debug, Error, uniffi::Error)]
pub enum DriveMobileError {
    #[error("invalid argument: {message}")]
    InvalidArgument { message: String },

    #[error("crypto error: {message}")]
    Crypto { message: String },

    #[error("network error: {message}")]
    Network { message: String },

    #[error("server returned HTTP {status}: {message}")]
    Server { status: u16, message: String },

    #[error("I/O error: {message}")]
    Io { message: String },

    #[error("integrity verification failed: {message}")]
    Integrity { message: String },
}

impl From<drive_core::CoreError> for DriveMobileError {
    fn from(err: drive_core::CoreError) -> Self {
        Self::Crypto {
            message: err.to_string(),
        }
    }
}

impl From<reqwest::Error> for DriveMobileError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network {
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for DriveMobileError {
    fn from(err: std::io::Error) -> Self {
        Self::Io {
            message: err.to_string(),
        }
    }
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileUploadResult {
    pub node_id: String,
    pub chunk_count: u32,
    pub size_bytes: u64,
    pub blake3_hash: String,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileFileInfo {
    pub node_id: String,
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub blake3_hash: String,
    pub chunk_count: u32,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileSyncEvent {
    pub seq_id: i64,
    pub node_id: String,
    pub action: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, uniffi::Record)]
pub struct MobileChangesResult {
    pub events: Vec<MobileSyncEvent>,
    pub latest_seq: i64,
}

/// Thread-safe Android/mobile UniFFI client bridging `drive-core` post-quantum encryption and the
/// blind storage HTTP API.
#[derive(uniffi::Object)]
pub struct DriveClient {
    base_url: String,
    api_token: Option<String>,
    http: Client,
}

#[uniffi::export]
impl DriveClient {
    /// Create a new mobile client pointing at `server_url` with an optional Bearer `api_token`.
    #[uniffi::constructor]
    pub fn new(
        server_url: String,
        api_token: Option<String>,
    ) -> Result<Arc<Self>, DriveMobileError> {
        let trimmed = server_url.trim().trim_end_matches('/').to_string();
        if trimmed.is_empty()
            || (!trimmed.starts_with("http://") && !trimmed.starts_with("https://"))
        {
            return Err(DriveMobileError::InvalidArgument {
                message: "server_url must start with http:// or https://".to_string(),
            });
        }

        let http = Client::builder().build()?;
        Ok(Arc::new(Self {
            base_url: trimmed,
            api_token: api_token.filter(|t| !t.is_empty()),
            http,
        }))
    }

    /// Return the default post-quantum cipher suite identifier used by this client.
    pub fn cipher_suite(&self) -> String {
        PQ_CIPHER_SUITE.to_string()
    }

    /// Initialize `/api/v1/keystore/default` with a fresh random `master_key` and hybrid
    /// `ML-KEM-1024 + X25519` keypair wrapped under an Argon2id-derived KEK.
    pub fn init_key(&self, password: String) -> Result<String, DriveMobileError> {
        let salt = generate_salt();
        let kek = derive_kek(&password, &salt)?;
        let master_key = generate_key();
        let wrapped_master_key = wrap_master_key_with_kek(&master_key, &kek)?;

        let pq_keypair = generate_pq_keypair();
        let wrapped_pq_secret_key = encrypt_pq_secret_key(&pq_keypair.secret, &kek)?;

        let record = KeyStoreRecord {
            cipher_suite: PQ_CIPHER_SUITE.to_string(),
            salt_b64: encode_b64(&salt),
            wrapped_master_key_b64: encode_b64(&wrapped_master_key),
            pq_public_key_b64: encode_b64(&pq_keypair.public.to_bytes()),
            wrapped_pq_secret_key_b64: encode_b64(&wrapped_pq_secret_key),
        };

        let url = format!("{}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}", self.base_url);
        let resp = self.with_auth(self.http.put(&url)).json(&record).send()?;
        ensure_success(resp)?;
        Ok(PQ_CIPHER_SUITE.to_string())
    }

    /// Stream a local file in 1 MiB AES-256-GCM chunks, seal metadata with `ML-KEM-1024 + X25519`,
    /// upload encrypted blobs, and commit the node.
    pub fn upload_file(
        &self,
        password: String,
        local_path: String,
        parent_id: Option<String>,
    ) -> Result<MobileUploadResult, DriveMobileError> {
        let path = Path::new(&local_path);
        let file_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| DriveMobileError::InvalidArgument {
                message: "local_path must have a valid UTF-8 filename".to_string(),
            })?
            .to_string();

        let parsed_parent = match parent_id {
            Some(pid) => Some(parse_uuid(&pid, "parent_id")?),
            None => None,
        };

        let pq_keypair = self.fetch_and_unlock_keystore(&password)?;
        let file = File::open(path)?;
        let file_key = generate_key();

        let mut encryptor = ChunkEncryptor::new(BufReader::new(file), file_key);
        let mut chunks = Vec::new();

        while let Some(chunk) = encryptor.next_chunk()? {
            let blob_id = Uuid::new_v4();
            let size_bytes = i64::try_from(chunk.ciphertext.len()).map_err(|_| {
                DriveMobileError::Integrity {
                    message: "chunk size overflow".to_string(),
                }
            })?;

            let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
            let resp = self
                .with_auth(self.http.put(&url))
                .header("content-type", "application/octet-stream")
                .body(chunk.ciphertext)
                .send()?;
            ensure_success(resp)?;

            chunks.push(ChunkRef {
                chunk_index: chunk.chunk_index,
                blob_id,
                size_bytes,
            });
        }

        let summary = encryptor.finish();
        let metadata = FileMetadata {
            name: file_name,
            size_bytes: summary.total_plaintext_bytes,
            mime_type: guess_mime_type(path).to_string(),
            file_key,
            blake3_hash: summary.blake3_hash.clone(),
        };

        let encrypted_meta = encrypt_metadata_pq(&pq_keypair.public, &metadata)?;
        let node_id = Uuid::new_v4();

        let commit_req = CommitNodeRequest {
            id: node_id,
            parent_id: parsed_parent,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&encrypted_meta),
            chunks,
        };

        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&commit_req)
            .send()?;
        let resp = ensure_success(resp)?;
        let stored: NodeResponse = resp.json()?;

        Ok(MobileUploadResult {
            node_id: stored.id.to_string(),
            chunk_count: u32::try_from(stored.chunks.len()).unwrap_or(u32::MAX),
            size_bytes: summary.total_plaintext_bytes,
            blake3_hash: summary.blake3_hash,
        })
    }

    /// Fetch node metadata, decapsulate/decrypt via `ML-KEM-1024 + X25519`, download and decrypt
    /// chunks in order, write to `output_path`, and verify BLAKE3 integrity.
    pub fn download_file(
        &self,
        password: String,
        node_id: String,
        output_path: String,
    ) -> Result<MobileFileInfo, DriveMobileError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let pq_keypair = self.fetch_and_unlock_keystore(&password)?;

        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = ensure_success(resp)?;
        let mut node: NodeResponse = resp.json()?;

        if node.is_dir {
            return Err(DriveMobileError::InvalidArgument {
                message: format!("node {parsed_id} is a directory"),
            });
        }

        let raw_meta = decode_b64(&node.encrypted_meta_b64)?;
        let metadata = decrypt_metadata_pq(&pq_keypair.secret, &raw_meta)?;
        node.chunks.sort_by_key(|c| c.chunk_index);

        let out = Path::new(&output_path);
        if let Some(parent) = out.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)?;
            }
        }

        let out_file = File::create(out)?;
        let mut writer = BufWriter::new(out_file);
        let mut hasher = blake3::Hasher::new();
        let mut total_written: u64 = 0;

        for chunk in &node.chunks {
            let blob_url = format!("{}/api/v1/blobs/{}", self.base_url, chunk.blob_id);
            let resp = self.with_auth(self.http.get(&blob_url)).send()?;
            let resp = ensure_success(resp)?;
            let encrypted_bytes = resp.bytes()?;

            let plaintext = decrypt_chunk(&metadata.file_key, &encrypted_bytes)?;
            hasher.update(&plaintext);
            writer.write_all(&plaintext)?;
            total_written += plaintext.len() as u64;
        }

        writer.flush()?;

        if total_written != metadata.size_bytes {
            return Err(DriveMobileError::Integrity {
                message: format!(
                    "size mismatch: expected {} bytes, got {}",
                    metadata.size_bytes, total_written
                ),
            });
        }

        let actual_blake3 = hasher.finalize().to_hex().to_string();
        if actual_blake3 != metadata.blake3_hash {
            return Err(DriveMobileError::Integrity {
                message: format!(
                    "BLAKE3 mismatch: expected {}, got {}",
                    metadata.blake3_hash, actual_blake3
                ),
            });
        }

        Ok(MobileFileInfo {
            node_id: node.id.to_string(),
            name: metadata.name,
            size_bytes: metadata.size_bytes,
            mime_type: metadata.mime_type,
            blake3_hash: metadata.blake3_hash,
            chunk_count: u32::try_from(node.chunks.len()).unwrap_or(u32::MAX),
            updated_at: node.updated_at,
            deleted_at: node.deleted_at,
        })
    }

    /// Soft-delete a node on the server and append a `DELETE` sync event.
    pub fn delete_node(&self, node_id: String) -> Result<(), DriveMobileError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        ensure_success(resp)?;
        Ok(())
    }

    /// Fetch delta sync events strictly after `since`.
    pub fn get_sync_changes(
        &self,
        since: i64,
        limit: Option<u32>,
    ) -> Result<MobileChangesResult, DriveMobileError> {
        let mut url = format!("{}/api/v1/sync/changes?since={since}", self.base_url);
        if let Some(lim) = limit {
            url.push_str(&format!("&limit={lim}"));
        }

        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = ensure_success(resp)?;
        let changes: ChangesResponse = resp.json()?;

        Ok(MobileChangesResult {
            latest_seq: changes.latest_seq,
            events: changes
                .events
                .into_iter()
                .map(|ev| MobileSyncEvent {
                    seq_id: ev.seq_id,
                    node_id: ev.node_id.to_string(),
                    action: ev.action,
                    created_at: ev.created_at,
                })
                .collect(),
        })
    }
}

impl DriveClient {
    fn with_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match self.api_token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }

    fn fetch_and_unlock_keystore(&self, password: &str) -> Result<PqKeyPair, DriveMobileError> {
        let url = format!("{}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let resp = ensure_success(resp)?;
        let record: KeyStoreRecord = resp.json()?;

        if record.cipher_suite != PQ_CIPHER_SUITE {
            return Err(DriveMobileError::Integrity {
                message: format!(
                    "unsupported cipher suite '{}' (expected '{}')",
                    record.cipher_suite, PQ_CIPHER_SUITE
                ),
            });
        }

        let salt = decode_b64(&record.salt_b64)?;
        let wrapped_master = decode_b64(&record.wrapped_master_key_b64)?;
        let pq_public_bytes = decode_b64(&record.pq_public_key_b64)?;
        let wrapped_pq_secret = decode_b64(&record.wrapped_pq_secret_key_b64)?;

        let kek = derive_kek(password, &salt)?;
        let _master_key = unwrap_master_key_with_kek(&wrapped_master, &kek)?;
        let secret = decrypt_pq_secret_key(&wrapped_pq_secret, &kek)?;
        let public = PqPublicKey::from_bytes(&pq_public_bytes)?;

        if secret.public_key() != public {
            return Err(DriveMobileError::Integrity {
                message: "server pq_public_key does not match decrypted PQ secret key".to_string(),
            });
        }

        Ok(PqKeyPair { public, secret })
    }
}

fn parse_uuid(value: &str, field: &str) -> Result<Uuid, DriveMobileError> {
    Uuid::parse_str(value).map_err(|_| DriveMobileError::InvalidArgument {
        message: format!("invalid UUID for {field}: '{value}'"),
    })
}

fn ensure_success(resp: Response) -> Result<Response, DriveMobileError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let message = resp.text().unwrap_or_default();
    Err(DriveMobileError::Server {
        status: status.as_u16(),
        message,
    })
}

fn guess_mime_type(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("txt" | "md" | "rs" | "toml" | "sql") => "text/plain",
        Some("json") => "application/json",
        Some("pdf") => "application/pdf",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        Some("mp4") => "video/mp4",
        Some("zip") => "application/zip",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_validates_url_and_reports_pq_suite() {
        let err = DriveClient::new("ftp://invalid".to_string(), None);
        assert!(matches!(err, Err(DriveMobileError::InvalidArgument { .. })));

        let client = DriveClient::new(
            "https://drive.example.com/".to_string(),
            Some("secret-token".to_string()),
        )
        .unwrap();
        assert_eq!(client.base_url, "https://drive.example.com");
        assert_eq!(client.cipher_suite(), PQ_CIPHER_SUITE);
    }
}
