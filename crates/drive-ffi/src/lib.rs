use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
mod activity;
pub use activity::{ActivityEntry, ActivityList};
mod share_links;
mod shares;
pub use shares::{ShareResult, ShareSummary};
mod requests;
pub use requests::{FileRequestResult, FileRequestSummary, ReceivedFile};
mod preview;
pub use preview::FilePreview;

use drive_core::{
    authenticate_metadata, decode_b64, decrypt_stored_chunk, decrypt_metadata, decrypt_metadata_pq,
    decrypt_node_metadata, decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_account_id,
    derive_kek, derive_split_auth_keys, encode_b64, encrypt_chunk, encrypt_metadata,
    encrypt_metadata_pq, encrypt_node_metadata, encrypt_node_metadata_pq, encrypt_pq_secret_key,
    generate_key, generate_pq_keypair, generate_salt, node_metadata_aad, read_chunk_into,
    unwrap_master_key, unwrap_master_key_with_kek,
    verify_metadata, wrap_master_key, wrap_master_key_with_kek, EncryptedMasterKey, FileMetadata,
    DirectoryMetadata, FolderShareEntry, NodeBinding, NodeKind, NodeMetadata, PqKeyPair, PqPublicKey,
    SealedMetadata, SecretKey, CHUNK_SIZE, KEY_LEN, PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, SALT_LEN,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header, StatusCode,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

pub mod account;
mod devices;
pub mod two_step;
pub use devices::DeviceSummary;
mod usage;
pub use usage::UsageSummary;
mod retention;
pub use retention::RetentionSettings;
mod move_node;
mod stars;

uniffi::setup_scaffolding!();

const DEFAULT_KEYSTORE_ID: &str = "default";
const DEFAULT_FILE_VERSION: u64 = 1;

/// Limit for requests whose body lists every chunk of a file: with millions of chunks these can far
/// exceed the default 30 seconds.
const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Errors exposed across the UniFFI boundary to Windows (C#), Android (Kotlin), and other hosts.
#[derive(Debug, Error, uniffi::Error)]
pub enum DriveError {
    #[error("invalid argument: {message}")]
    InvalidArgument { message: String },

    #[error("crypto error: {message}")]
    Crypto { message: String },

    #[error("network error: {message}")]
    Network { message: String },

    #[error("unauthorized: {message}")]
    Unauthorized { message: String },

    #[error("not found: {message}")]
    NotFound { message: String },

    #[error("keystore already exists on server (pass force=true to overwrite)")]
    KeystoreAlreadyExists,

    #[error("server returned HTTP {status}: {message}")]
    Server { status: u16, message: String },

    #[error("I/O error: {message}")]
    Io { message: String },

    #[error("integrity verification failed: {message}")]
    Integrity { message: String },

    #[error("transfer cancelled")]
    Cancelled,
}

/// Watches an upload or download. It only ever sees byte counts.
#[uniffi::export(with_foreign)]
pub trait TransferProgress: Send + Sync {
    /// Called between chunks on the transferring thread. Return `false` to cancel.
    fn on_progress(&self, done_bytes: u64, total_bytes: u64) -> bool;
}

fn report(
    progress: Option<&Arc<dyn TransferProgress>>,
    done: u64,
    total: u64,
) -> Result<(), DriveError> {
    match progress {
        Some(progress) if !progress.on_progress(done, total) => Err(DriveError::Cancelled),
        _ => Ok(()),
    }
}

impl From<drive_core::CoreError> for DriveError {
    fn from(err: drive_core::CoreError) -> Self {
        Self::Crypto {
            message: err.to_string(),
        }
    }
}

impl From<reqwest::Error> for DriveError {
    fn from(err: reqwest::Error) -> Self {
        Self::Network {
            message: err.to_string(),
        }
    }
}

impl From<std::io::Error> for DriveError {
    fn from(err: std::io::Error) -> Self {
        Self::Io {
            message: err.to_string(),
        }
    }
}

/// Summary returned after uploading an encrypted file.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UploadResult {
    pub node_id: String,
    pub version: u64,
    pub chunk_count: u32,
    pub resumed_skipped_chunks: u32,
    pub size_bytes: u64,
    pub blake3_hash: String,
}

/// Decrypted node metadata summary returned by [`DriveClient::list_nodes`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct NodeSummary {
    pub node_id: String,
    pub parent_id: Option<String>,
    pub is_dir: bool,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub version: u64,
    pub updated_at: i64,
}

/// Deleted item returned by [`DriveClient::list_trash`]. `path` is where it was.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TrashItem {
    pub node_id: String,
    pub parent_id: Option<String>,
    pub is_dir: bool,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub deleted_at: i64,
    pub expires_at: i64,
}

/// Outcome of [`DriveClient::restore_from_trash`], as node IDs.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TrashRestoreResult {
    /// Includes folders above the item that had to come back with it.
    pub restored: Vec<String>,
    /// Contents left in the trash because the server no longer has their data.
    pub incomplete: Vec<String>,
}

/// Replaced version of a file returned by [`DriveClient::list_versions`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FileVersion {
    pub version: u64,
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub created_at: i64,
    pub replaced_at: i64,
    pub expires_at: i64,
}

/// Single delta sync event returned by [`DriveClient::list_changes`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct MobileSyncEvent {
    pub seq_id: i64,
    pub node_id: String,
    pub action: String,
    pub created_at: i64,
}

/// Server account/vault onboarding status returned by [`check_server_auth_status`].
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ServerAuthStatus {
    pub has_users: bool,
    pub has_keystore: bool,
}

/// Revocable session returned by [`register_account`] and [`sign_in_account`].
/// `kek_b64` is strictly client-side (never sent to the server) so desktop apps can optionally
/// persist an OS-protected session (e.g. Windows DPAPI) without ever storing the raw password.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct AuthSessionInfo {
    pub session_token: String,
    pub kek_b64: String,
    pub expires_at: i64,
}

impl std::fmt::Debug for AuthSessionInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AuthSessionInfo")
            .field("session_token", &"[REDACTED]")
            .field("kek_b64", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct AuthStatusDto {
    has_users: bool,
    has_keystore: bool,
}

#[derive(Debug, Serialize)]
struct RegisterRequestDto {
    account_id: String,
    salt_b64: String,
    auth_key_b64: String,
    keystore: KeyStoreDto,
}

#[derive(Debug, Serialize)]
struct ChallengeRequestDto {
    account_id: String,
}

#[derive(Debug, Deserialize)]
struct ChallengeResponseDto {
    salt_b64: String,
}

#[derive(Debug, Serialize)]
struct LoginRequestDto {
    account_id: String,
    auth_key_b64: String,
}

#[derive(Debug, Deserialize)]
struct AuthResponseDto {
    session_token: String,
    expires_at: i64,
    keystore: KeyStoreDto,
    #[serde(default)]
    two_step_disabled: bool,
    #[serde(default)]
    notice: Option<String>,
}

#[derive(Debug, Deserialize)]
struct LoginResponseDto {
    #[serde(default)]
    session_token: Option<String>,
    #[serde(default)]
    expires_at: Option<i64>,
    #[serde(default)]
    keystore: Option<KeyStoreDto>,
    #[serde(default)]
    two_step_required: bool,
    #[serde(default)]
    challenge_token: Option<String>,
    #[serde(default)]
    challenge_expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct KeyStoreDto {
    cipher_suite: String,
    salt_b64: String,
    wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pq_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrapped_pq_secret_key_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChunkRefDto {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CommitNodeRequest {
    id: Uuid,
    #[serde(default)]
    parent_id: Option<Uuid>,
    #[serde(default)]
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    #[serde(default)]
    chunks: Vec<ChunkRefDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct NodeResponse {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: Vec<ChunkRefDto>,
    updated_at: i64,
    deleted_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
struct TrashItemDto {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    deleted_at: i64,
    expires_at: i64,
}

impl TrashItemDto {
    /// The node as far as needed to decrypt its metadata.
    fn to_node(&self) -> NodeResponse {
        NodeResponse {
            id: self.id,
            parent_id: self.parent_id,
            is_dir: self.is_dir,
            encrypted_meta_b64: self.encrypted_meta_b64.clone(),
            version: self.version,
            chunks: Vec::new(),
            updated_at: self.deleted_at,
            deleted_at: Some(self.deleted_at),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
struct RestoreResponseDto {
    restored: Vec<Uuid>,
    incomplete: Vec<Uuid>,
}

#[derive(Debug, Clone, Deserialize)]
struct PurgeResponseDto {
    purged: u64,
}

#[derive(Debug, Clone, Deserialize)]
struct NodeVersionDto {
    version: i64,
    parent_id: Option<Uuid>,
    encrypted_meta_b64: String,
    created_at: i64,
    replaced_at: i64,
    expires_at: i64,
}

impl NodeVersionDto {
    /// The node at this version, as far as needed to decrypt its metadata.
    fn to_node(&self, node_id: Uuid) -> NodeResponse {
        NodeResponse {
            id: node_id,
            parent_id: self.parent_id,
            is_dir: false,
            encrypted_meta_b64: self.encrypted_meta_b64.clone(),
            version: self.version,
            chunks: Vec::new(),
            updated_at: self.created_at,
            deleted_at: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct SyncEventDto {
    seq_id: i64,
    node_id: Uuid,
    action: String,
    created_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ChangesResponse {
    events: Vec<SyncEventDto>,
    #[allow(dead_code)]
    latest_seq: i64,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: String,
}

struct UnlockedVault {
    master_key: SecretKey,
    pq_keypair: Option<PqKeyPair>,
}

enum VaultAuthMode {
    LegacyPassword(Zeroizing<String>),
    SessionKek(SecretKey),
}

/// Thread-safe UniFFI zero-knowledge drive client handling all file I/O, 1 MiB bounded-buffer
/// streaming, post-quantum hybrid (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`) crypto, AAD
/// binding, collision-free `v2` resumable uploads, and HTTP transport inside Rust.
#[derive(uniffi::Object)]
pub struct DriveClient {
    base_url: String,
    api_token: Option<String>,
    auth_mode: VaultAuthMode,
    http: Client,
    vault_cache: Mutex<Option<Arc<UnlockedVault>>>,
}

/// Follows no redirects, which could send the sign-in elsewhere.
pub(crate) fn http_builder() -> reqwest::blocking::ClientBuilder {
    let builder = Client::builder().redirect(reqwest::redirect::Policy::none());
    // Android's own certificate check can only be reached through Java, so bring the same public
    // authorities that browsers use.
    #[cfg(target_os = "android")]
    let builder = builder.tls_certs_only(
        webpki_root_certs::TLS_SERVER_ROOT_CERTS
            .iter()
            .filter_map(|cert| reqwest::Certificate::from_der(cert).ok()),
    );
    builder
}

/// Check whether `server_url` is reachable and whether an owner account / keystore already exists.
#[uniffi::export]
pub fn check_server_auth_status(server_url: String) -> Result<ServerAuthStatus, DriveError> {
    let base_url = validate_server_url(&server_url)?;
    let http = http_builder()
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("{base_url}/api/v1/auth/status");
    let resp = http.get(&url).send()?;
    let dto: AuthStatusDto = check_response(resp)?.json()?;
    Ok(ServerAuthStatus {
        has_users: dto.has_users,
        has_keystore: dto.has_keystore,
    })
}

/// Register the zero-knowledge owner account on `server_url` using split-key Argon2id derivation.
///
/// The server never sees the user's email address, password, KEK, master key, or PQ secret key:
/// - `account_id = BLAKE3_KDF(email)` is a blind lookup identifier.
/// - `kek` stays strictly local and wraps the generated `master_key` + `ML-KEM-1024/X25519` keys.
/// - `auth_key` authenticates the account to the server without revealing `kek` or `password`.
#[uniffi::export]
pub fn register_account(
    server_url: String,
    email: String,
    password: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base_url = validate_server_url(&server_url)?;
    let normalized_email = validate_email(&email)?;
    if password.len() < 8 {
        return Err(DriveError::InvalidArgument {
            message: "password must be at least 8 characters".to_string(),
        });
    }

    let account_id = derive_account_id(&normalized_email);
    let salt = generate_salt();
    let split = derive_split_auth_keys(&normalized_email, &password, &salt)?;
    let master_key = generate_key();
    let wrapped = wrap_master_key_with_kek(&split.kek, salt, &master_key)?;
    let pq_kp = generate_pq_keypair();
    let wrapped_pq_secret = encrypt_pq_secret_key(&pq_kp.secret, &split.kek)?;

    let req = RegisterRequestDto {
        account_id,
        salt_b64: encode_b64(&salt),
        auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        keystore: KeyStoreDto {
            cipher_suite: PQ_CIPHER_SUITE.to_string(),
            salt_b64: encode_b64(&wrapped.salt),
            wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
            pq_public_key_b64: Some(encode_b64(&pq_kp.public.to_bytes())),
            wrapped_pq_secret_key_b64: Some(encode_b64(&wrapped_pq_secret)),
        },
    };

    let http = http_builder().build()?;
    let url = format!("{base_url}/api/v1/auth/register");
    let resp = http.post(&url).json(&req).send()?;
    let auth: AuthResponseDto = check_response(resp)?.json()?;

    let _ = unlock_vault_with_kek(&auth.keystore, &split.kek)?;

    Ok(AuthSessionInfo {
        session_token: auth.session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at: auth.expires_at,
    })
}

/// Sign in to `server_url` with `email` and `password` using zero-knowledge split-key auth.
/// Sends only the blind `account_id` hash and `auth_key` — never plaintext email, password, or KEK.
#[uniffi::export]
pub fn sign_in_account(
    server_url: String,
    email: String,
    password: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base_url = validate_server_url(&server_url)?;
    let normalized_email = validate_email(&email)?;
    if password.is_empty() {
        return Err(DriveError::InvalidArgument {
            message: "password must not be empty".to_string(),
        });
    }

    let account_id = derive_account_id(&normalized_email);
    let http = http_builder().build()?;
    let challenge_url = format!("{base_url}/api/v1/auth/challenge");
    let challenge_resp = http
        .post(&challenge_url)
        .json(&ChallengeRequestDto {
            account_id: account_id.clone(),
        })
        .send()?;
    let challenge: ChallengeResponseDto = check_response(challenge_resp)?.json()?;
    let salt_vec = decode_b64(&challenge.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| DriveError::Integrity {
        message: format!("auth challenge salt must be {SALT_LEN} bytes"),
    })?;

    let split = derive_split_auth_keys(&normalized_email, &password, &salt)?;
    let login_url = format!("{base_url}/api/v1/auth/login");
    let login_resp = http
        .post(&login_url)
        .json(&LoginRequestDto {
            account_id,
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        })
        .send()?;
    let login: LoginResponseDto = check_response(login_resp)?.json()?;
    let Some(session_token) = login.session_token else {
        if login.two_step_required || login.challenge_token.is_some() {
            return Err(DriveError::Unauthorized {
                message: "two-step sign-in is turned on for this account; enter your authenticator \
                          or backup code to finish signing in"
                    .to_string(),
            });
        }
        return Err(DriveError::Integrity {
            message: "the server returned neither a session nor a two-step challenge".to_string(),
        });
    };
    let expires_at = login.expires_at.ok_or_else(|| DriveError::Integrity {
        message: "the server response is missing the session expiry".to_string(),
    })?;
    let keystore = login.keystore.ok_or_else(|| DriveError::Integrity {
        message: "the server response is missing the key bundle".to_string(),
    })?;

    let returned_salt = decode_b64(&keystore.salt_b64)?;
    if returned_salt.as_slice() != salt.as_slice() {
        return Err(DriveError::Integrity {
            message: "auth challenge salt does not match the returned key bundle salt".to_string(),
        });
    }

    // Verify local KEK unwraps the returned keystore before accepting the session.
    let _ = unlock_vault_with_kek(&keystore, &split.kek)?;

    Ok(AuthSessionInfo {
        session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at,
    })
}

#[uniffi::export]
impl DriveClient {
    /// Create a new [`DriveClient`] configured for `server_url`, optional Bearer `api_token`, and
    /// vault `password` (legacy token-based mode).
    #[uniffi::constructor]
    pub fn new(
        server_url: String,
        api_token: Option<String>,
        password: String,
    ) -> Result<Arc<Self>, DriveError> {
        let trimmed = validate_server_url(&server_url)?;
        if password.is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "password must not be empty".to_string(),
            });
        }

        let http = http_builder().build()?;
        Ok(Arc::new(Self {
            base_url: trimmed,
            api_token: api_token.filter(|t| !t.is_empty()),
            auth_mode: VaultAuthMode::LegacyPassword(Zeroizing::new(password)),
            http,
            vault_cache: Mutex::new(None),
        }))
    }

    /// Create a new [`DriveClient`] authenticated with a zero-knowledge session token and the
    /// client-side derived `kek_b64` (never storing the user's raw password).
    #[uniffi::constructor]
    pub fn from_session(
        server_url: String,
        session_token: String,
        kek_b64: String,
    ) -> Result<Arc<Self>, DriveError> {
        let trimmed = validate_server_url(&server_url)?;
        if session_token.trim().is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "session_token must not be empty".to_string(),
            });
        }
        let raw_kek = Zeroizing::new(decode_b64(kek_b64.trim())?);
        let kek_bytes: [u8; KEY_LEN] =
            raw_kek
                .as_slice()
                .try_into()
                .map_err(|_| DriveError::InvalidArgument {
                    message: format!("kek_b64 must decode to {KEY_LEN} bytes"),
                })?;

        let http = http_builder().build()?;
        Ok(Arc::new(Self {
            base_url: trimmed,
            api_token: Some(session_token.trim().to_string()),
            auth_mode: VaultAuthMode::SessionKek(SecretKey::from_bytes(kek_bytes)),
            http,
            vault_cache: Mutex::new(None),
        }))
    }

    /// Revoke the active session token on the server and wipe cached keys from RAM.
    pub fn sign_out(&self) -> Result<(), DriveError> {
        if let Ok(mut guard) = self.vault_cache.lock() {
            *guard = None;
        }
        let url = format!("{}/api/v1/auth/logout", self.base_url);
        let resp = self.with_auth(self.http.post(&url)).send()?;
        if resp.status() != StatusCode::UNAUTHORIZED {
            check_response(resp)?;
        }
        Ok(())
    }

    /// Return the default post-quantum cipher suite identifier used by this client.
    pub fn cipher_suite(&self) -> String {
        PQ_CIPHER_SUITE.to_string()
    }

    /// Generate a random 256-bit `master_key` + hybrid PQ keypair (`ML-KEM-1024 + X25519`), wrap
    /// with an Argon2id-derived KEK, and upload to `PUT /api/v1/keystore/default`.
    ///
    /// Fails with [`DriveError::KeystoreAlreadyExists`] if a keystore already exists and `force`
    /// is `false`.
    pub fn init_keystore(&self, force: bool) -> Result<(), DriveError> {
        if !force && self.get_keystore_raw()?.is_some() {
            return Err(DriveError::KeystoreAlreadyExists);
        }

        let master_key = generate_key();
        let (wrapped, kek) = match &self.auth_mode {
            VaultAuthMode::LegacyPassword(pw) => {
                let w = wrap_master_key(pw.as_str(), &master_key)?;
                let k = derive_kek(pw.as_str(), &w.salt)?;
                (w, k)
            }
            VaultAuthMode::SessionKek(k) => {
                let salt = generate_salt();
                let w = wrap_master_key_with_kek(k, salt, &master_key)?;
                (w, k.clone())
            }
        };

        let pq_kp = generate_pq_keypair();
        let wrapped_pq_secret = encrypt_pq_secret_key(&pq_kp.secret, &kek)?;

        let dto = KeyStoreDto {
            cipher_suite: PQ_CIPHER_SUITE.to_string(),
            salt_b64: encode_b64(&wrapped.salt),
            wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
            pq_public_key_b64: Some(encode_b64(&pq_kp.public.to_bytes())),
            wrapped_pq_secret_key_b64: Some(encode_b64(&wrapped_pq_secret)),
        };

        let url = format!("{}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}", self.base_url);
        let resp = self.with_auth(self.http.put(&url)).json(&dto).send()?;
        check_response(resp)?;
        if let Ok(mut guard) = self.vault_cache.lock() {
            *guard = None;
        }
        Ok(())
    }

    /// Stream-encrypt `local_path` in 1 MiB bounded-memory chunks with AES-256-GCM + AAD, upload
    /// encrypted blobs (skipping existing chunks via `HEAD` when `resume` is `true` using
    /// collision-free `v2` deterministic IDs), seal metadata with hybrid PQ encryption, and commit
    /// the node.
    pub fn upload_file(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        resume: bool,
    ) -> Result<UploadResult, DriveError> {
        self.upload_file_with_progress(
            local_path,
            file_name,
            mime_type,
            parent_id,
            resume,
            None,
        )
    }

    /// [`DriveClient::upload_file`] with progress and cancellation. Cancelling commits nothing.
    pub fn upload_file_with_progress(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        resume: bool,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<UploadResult, DriveError> {
        self.store_file(local_path, file_name, mime_type, parent_id, resume, None, progress)
    }
}

impl DriveClient {
    /// Upload a file, as `new_id` if that is given and as a fresh random id otherwise.
    #[allow(clippy::too_many_arguments)]
    fn store_file(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        resume: bool,
        new_id: Option<Uuid>,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<UploadResult, DriveError> {
        if file_name.trim().is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "file_name must not be empty".to_string(),
            });
        }
        let parsed_parent = match parent_id {
            Some(pid) if !pid.trim().is_empty() => Some(parse_uuid(&pid, "parent_id")?),
            _ => None,
        };

        let path = Path::new(&local_path);
        let effective_mime = if mime_type.trim().is_empty() {
            guess_mime_type(path).to_string()
        } else {
            mime_type
        };

        let total = fs::metadata(path)?.len();
        report(progress.as_ref(), 0, total)?;

        let vault = self.fetch_and_unlock_vault()?;
        let version = DEFAULT_FILE_VERSION;

        let (node_id, file_key, resume_digest) = if resume {
            let (digest, _) = hash_file_bounded(path)?;
            let (nid, fkey) =
                self.plan_resume(&vault, &digest, version, &file_name, parsed_parent)?;
            (nid, fkey, Some(digest))
        } else {
            (new_id.unwrap_or_else(Uuid::new_v4), generate_key(), None)
        };

        let file = File::open(path)?;
        let mut reader = BufReader::new(file);
        let mut chunk_buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut hasher = blake3::Hasher::new();
        let mut chunks = Vec::new();
        let mut chunk_index: u32 = 0;
        let mut total_plaintext_bytes: u64 = 0;
        let mut skipped_chunks: u32 = 0;

        loop {
            report(progress.as_ref(), total_plaintext_bytes, total)?;
            let filled = read_chunk_into(&mut reader, chunk_buf.as_mut_slice())?;
            if filled == 0 {
                break;
            }

            let plaintext = &chunk_buf[..filled];
            hasher.update(plaintext);
            total_plaintext_bytes += filled as u64;

            let blob_id = match resume_digest.as_ref() {
                Some(digest) => {
                    derive_resume_blob_id(&file_key, node_id, version, chunk_index, digest)
                }
                None => Uuid::new_v4(),
            };

            let size_bytes = if resume
                && let Some(existing_len) = self.head_blob(blob_id)?
            {
                skipped_chunks += 1;
                i64::try_from(existing_len).map_err(|_| DriveError::Integrity {
                    message: "existing blob size overflow".to_string(),
                })?
            } else {
                let encrypted = encrypt_chunk(&file_key, node_id, chunk_index, version, plaintext)?;
                let enc_len = i64::try_from(encrypted.len()).map_err(|_| DriveError::Integrity {
                    message: "chunk size overflow".to_string(),
                })?;
                self.put_blob(blob_id, encrypted)?;
                enc_len
            };

            let idx_i32 = i32::try_from(chunk_index).map_err(|_| DriveError::Integrity {
                message: "chunk index overflow".to_string(),
            })?;
            chunks.push(ChunkRefDto {
                chunk_index: idx_i32,
                blob_id,
                size_bytes,
            });

            chunk_index = chunk_index
                .checked_add(1)
                .ok_or_else(|| DriveError::Integrity {
                    message: "chunk count exceeded u32::MAX".to_string(),
                })?;
        }

        let blake3_hash = hasher.finalize().to_hex().to_string();
        let metadata = FileMetadata {
            name: file_name,
            size_bytes: total_plaintext_bytes,
            mime_type: effective_mime,
            file_key,
            blake3_hash: blake3_hash.clone(),
            content_version: None,
            starred: false,
        };

        let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
        let sealed_meta = match &vault.pq_keypair {
            Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
            None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
        };
        let binding = NodeBinding {
            node_id,
            parent_id: parsed_parent,
            version,
            kind: NodeKind::File,
        };
        let encrypted_meta = authenticate_metadata(&vault.master_key, &binding, &sealed_meta);

        let req = CommitNodeRequest {
            id: node_id,
            parent_id: parsed_parent,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&encrypted_meta),
            version: i64::try_from(version).map_err(|_| DriveError::Integrity {
                message: "version overflow".to_string(),
            })?,
            chunks,
        };

        // Last chance to cancel: once the commit is sent the file may exist.
        report(progress.as_ref(), total_plaintext_bytes, total)?;

        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self.with_auth(self.http.post(&url)).json(&req).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;

        Ok(UploadResult {
            node_id: stored.id.to_string(),
            version,
            chunk_count: u32::try_from(stored.chunks.len()).unwrap_or(u32::MAX),
            resumed_skipped_chunks: skipped_chunks,
            size_bytes: total_plaintext_bytes,
            blake3_hash,
        })
    }
}

#[uniffi::export]
impl DriveClient {
    /// Fetch node metadata + chunks, decrypt with AAD verification, stream plaintext into
    /// `<dest_path>.tmp`, verify full BLAKE3 hash and byte count, and atomically rename to
    /// `dest_path`. Cleans up `<dest_path>.tmp` on any failure.
    pub fn download_file(&self, node_id: String, dest_path: String) -> Result<(), DriveError> {
        self.download_file_with_progress(node_id, dest_path, None)
    }

    /// [`DriveClient::download_file`] with progress and cancellation. Cancelling leaves
    /// `dest_path` as it was.
    pub fn download_file_with_progress(
        &self,
        node_id: String,
        dest_path: String,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;

        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let mut node: NodeResponse = check_response(resp)?.json()?;

        if node.is_dir {
            return Err(DriveError::InvalidArgument {
                message: format!("node {parsed_id} is a directory, not a file"),
            });
        }

        let version = u64::try_from(node.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })?;
        let metadata = open_verified_file_metadata(&vault, &node)?;

        node.chunks.sort_by_key(|c| c.chunk_index);

        let dest = Path::new(&dest_path);
        if let Some(parent) = dest.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }

        let tmp_path = temp_output_path(dest);
        let download_res: Result<(), DriveError> = (|| {
            let tmp_file = File::create(&tmp_path)?;
            let mut writer = BufWriter::new(tmp_file);
            let mut hasher = blake3::Hasher::new();
            let mut total_written: u64 = 0;

            for (expected_idx, chunk) in node.chunks.iter().enumerate() {
                let chunk_index =
                    u32::try_from(chunk.chunk_index).map_err(|_| DriveError::Integrity {
                        message: "negative chunk_index from server".to_string(),
                    })?;
                if chunk_index as usize != expected_idx {
                    return Err(DriveError::Integrity {
                        message: format!(
                            "non-contiguous chunk index: expected {expected_idx}, got {chunk_index}"
                        ),
                    });
                }

                report(progress.as_ref(), total_written, metadata.size_bytes)?;
                let encrypted = self.get_blob(chunk.blob_id)?;
                let plaintext = Zeroizing::new(decrypt_stored_chunk(
                    &metadata.file_key,
                    node.id,
                    chunk_index,
                    metadata.chunk_version(version),
                    &encrypted,
                )?);
                hasher.update(&plaintext);
                writer.write_all(&plaintext)?;
                total_written += plaintext.len() as u64;
            }

            writer.flush()?;
            writer.get_ref().sync_data()?;
            drop(writer);

            if total_written != metadata.size_bytes {
                return Err(DriveError::Integrity {
                    message: format!(
                        "size mismatch: expected {} bytes, got {total_written}",
                        metadata.size_bytes
                    ),
                });
            }

            let actual_blake3 = hasher.finalize().to_hex().to_string();
            if actual_blake3 != metadata.blake3_hash {
                return Err(DriveError::Integrity {
                    message: format!(
                        "BLAKE3 hash mismatch: expected {}, got {actual_blake3}",
                        metadata.blake3_hash
                    ),
                });
            }

            report(progress.as_ref(), total_written, metadata.size_bytes)?;

            // On Windows `fs::rename` fails if destination exists; remove existing destination
            // right before rename when replacing an existing file.
            #[cfg(windows)]
            if dest.exists() {
                let _ = fs::remove_file(dest);
            }
            fs::rename(&tmp_path, dest)?;
            Ok(())
        })();

        if download_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }

        download_res
    }

    /// Fetch all non-deleted nodes from `GET /api/v1/nodes` and decrypt their metadata locally.
    pub fn list_nodes(&self) -> Result<Vec<NodeSummary>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let nodes: Vec<NodeResponse> = check_response(resp)?.json()?;

        let mut decoded: HashMap<Uuid, (Option<Uuid>, String, u64, String)> =
            HashMap::with_capacity(nodes.len());

        for node in &nodes {
            let (name, size_bytes, mime_type) = list_entry(&vault, node);
            decoded.insert(node.id, (node.parent_id, name, size_bytes, mime_type));
        }

        let mut summaries = Vec::with_capacity(nodes.len());
        for node in nodes {
            let (_, name, size_bytes, mime_type) = &decoded[&node.id];
            let path = resolve_display_path(&decoded, node.id);
            summaries.push(NodeSummary {
                node_id: node.id.to_string(),
                parent_id: node.parent_id.map(|id| id.to_string()),
                is_dir: node.is_dir,
                name: name.clone(),
                path,
                size_bytes: *size_bytes,
                mime_type: mime_type.clone(),
                version: u64::try_from(node.version).unwrap_or(1),
                updated_at: node.updated_at,
            });
        }

        Ok(summaries)
    }

    /// Fetch delta sync events strictly after `since_seq` from `GET /api/v1/sync/changes`.
    pub fn list_changes(
        &self,
        since_seq: i64,
        limit: u32,
    ) -> Result<Vec<MobileSyncEvent>, DriveError> {
        let mut url = format!("{}/api/v1/sync/changes?since={since_seq}", self.base_url);
        if limit > 0 {
            url.push_str(&format!("&limit={limit}"));
        }
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let changes: ChangesResponse = check_response(resp)?.json()?;

        Ok(changes
            .events
            .into_iter()
            .map(|ev| MobileSyncEvent {
                seq_id: ev.seq_id,
                node_id: ev.node_id.to_string(),
                action: ev.action,
                created_at: ev.created_at,
            })
            .collect())
    }

    /// List deleted items that can still be restored, most recently deleted first.
    pub fn list_trash(&self) -> Result<Vec<TrashItem>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let trash: Vec<TrashItemDto> = self.get_json("trash")?;
        let live: Vec<NodeResponse> = self.get_json("nodes")?;

        let mut decoded = HashMap::with_capacity(trash.len() + live.len());
        for node in live.into_iter().chain(trash.iter().map(TrashItemDto::to_node)) {
            let (name, size_bytes, mime_type) = list_entry(&vault, &node);
            decoded.insert(node.id, (node.parent_id, name, size_bytes, mime_type));
        }

        Ok(trash
            .into_iter()
            .map(|item| {
                let (_, name, size_bytes, mime_type) = &decoded[&item.id];
                TrashItem {
                    node_id: item.id.to_string(),
                    parent_id: item.parent_id.map(|id| id.to_string()),
                    is_dir: item.is_dir,
                    name: name.clone(),
                    path: resolve_display_path(&decoded, item.id),
                    size_bytes: *size_bytes,
                    mime_type: mime_type.clone(),
                    deleted_at: item.deleted_at,
                    expires_at: item.expires_at,
                }
            })
            .collect())
    }

    /// Take an item out of the trash, along with any folders above it that are in the trash.
    /// With `include_contents`, everything in the trash below a folder comes back too.
    pub fn restore_from_trash(
        &self,
        node_id: String,
        include_contents: bool,
    ) -> Result<TrashRestoreResult, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let url = format!(
            "{}/api/v1/trash/{parsed_id}/restore?contents={include_contents}",
            self.base_url
        );
        let resp = self
            .with_auth(self.http.post(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let result: RestoreResponseDto = check_response(resp)?.json()?;
        let to_strings = |ids: Vec<Uuid>| ids.iter().map(Uuid::to_string).collect();
        Ok(TrashRestoreResult {
            restored: to_strings(result.restored),
            incomplete: to_strings(result.incomplete),
        })
    }

    /// Permanently delete an item in the trash and everything below it. Returns how many items
    /// were deleted. Fails if a folder still contains items that are not in the trash.
    pub fn delete_forever(&self, node_id: String) -> Result<u64, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let url = format!("{}/api/v1/trash/{parsed_id}", self.base_url);
        let resp = self
            .with_auth(self.http.delete(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let result: PurgeResponseDto = check_response(resp)?.json()?;
        Ok(result.purged)
    }

    /// List the versions of a file that newer ones replaced and that can still be restored,
    /// newest first. The current version is not included.
    pub fn list_versions(&self, node_id: String) -> Result<Vec<FileVersion>, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let versions: Vec<NodeVersionDto> = self.get_json(&format!("nodes/{parsed_id}/versions"))?;
        Ok(versions
            .into_iter()
            .map(|v| {
                let (name, size_bytes, mime_type) = list_entry(&vault, &v.to_node(parsed_id));
                FileVersion {
                    version: u64::try_from(v.version).unwrap_or(1),
                    name,
                    size_bytes,
                    mime_type,
                    created_at: v.created_at,
                    replaced_at: v.replaced_at,
                    expires_at: v.expires_at,
                }
            })
            .collect())
    }

    /// Give a file the contents it had at `version`, keeping its current name and folder. This
    /// makes a new version, whose number is returned, so it can be undone the same way.
    pub fn restore_version(&self, node_id: String, version: u64) -> Result<u64, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let current: NodeResponse = self.get_json(&format!("nodes/{parsed_id}"))?;
        if current.deleted_at.is_some() {
            return Err(DriveError::InvalidArgument {
                message: "this file is in the trash; restore it first".to_string(),
            });
        }
        let old: NodeResponse = self.get_json(&format!("nodes/{parsed_id}/versions/{version}"))?;
        let req = seal_restored_version(&vault, parsed_id, &current, version, old)?;

        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        // The server takes a commit of the same chunks for a retry and returns what it has.
        if stored.encrypted_meta_b64 != req.encrypted_meta_b64 {
            return Err(DriveError::Server {
                status: StatusCode::CONFLICT.as_u16(),
                message: "the file was changed at the same time; try again".to_string(),
            });
        }
        u64::try_from(stored.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })
    }

    /// Move a node to the trash via `DELETE /api/v1/nodes/{node_id}`.
    pub fn delete_node(&self, node_id: String) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    /// Create an encrypted directory at `parent_id`.
    pub fn create_folder(
        &self,
        name: String,
        parent_id: Option<String>,
    ) -> Result<String, DriveError> {
        if name.trim().is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "folder name must not be empty".to_string(),
            });
        }
        let parsed_parent = match parent_id {
            Some(pid) if !pid.trim().is_empty() => Some(parse_uuid(&pid, "parent_id")?),
            _ => None,
        };
        let vault = self.fetch_and_unlock_vault()?;
        let node_id = Uuid::new_v4();
        let version = DEFAULT_FILE_VERSION;
        let now = i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs(),
        )
        .unwrap_or(0);
        let metadata = NodeMetadata::Directory(DirectoryMetadata {
            name,
            created_at: now,
            updated_at: now,
            starred: false,
        });
        let sealed_meta = match &vault.pq_keypair {
            Some(kp) => encrypt_node_metadata_pq(&kp.public, node_id, version, &metadata)?,
            None => encrypt_node_metadata(&vault.master_key, node_id, version, &metadata)?,
        };
        let binding = NodeBinding {
            node_id,
            parent_id: parsed_parent,
            version,
            kind: NodeKind::Directory,
        };
        let req = CommitNodeRequest {
            id: node_id,
            parent_id: parsed_parent,
            is_dir: true,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &vault.master_key,
                &binding,
                &sealed_meta,
            )),
            version: i64::try_from(version).map_err(|_| DriveError::InvalidArgument {
                message: "version is out of range".to_string(),
            })?,
            chunks: Vec::new(),
        };
        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth(self.http.post(&url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        Ok(stored.id.to_string())
    }

    /// Rename or move a file or directory with new encrypted metadata.
    pub fn rename_node(
        &self,
        node_id: String,
        new_name: String,
        parent_id: Option<String>,
    ) -> Result<(), DriveError> {
        if new_name.trim().is_empty() {
            return Err(DriveError::InvalidArgument {
                message: "name must not be empty".to_string(),
            });
        }
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let parsed_parent = match parent_id {
            Some(pid) if !pid.trim().is_empty() => Some(parse_uuid(&pid, "parent_id")?),
            _ => None,
        };
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let current: NodeResponse = check_response(resp)?.json()?;
        let binding = node_binding(&current)?;
        let new_version = current
            .version
            .checked_add(1)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| DriveError::Integrity {
                message: "negative or overflowing node version".to_string(),
            })?;
        let raw = decode_b64(&current.encrypted_meta_b64)?;
        let verified = match verify_metadata(&vault.master_key, &binding, &raw)? {
            SealedMetadata::Verified(sealed) => sealed,
            SealedMetadata::Unverified(_) => {
                return Err(DriveError::Integrity {
                    message: "node has no authenticated details".to_string(),
                });
            }
        };

        let chunks = current.chunks.clone();
        let sealed_meta = if current.is_dir {
            let meta = if verified.starts_with(PQ_ENVELOPE_MAGIC) {
                let kp = vault.pq_keypair.as_ref().ok_or_else(|| DriveError::Integrity {
                    message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                        .to_string(),
                })?;
                let mut meta = decrypt_node_metadata_pq(
                    &kp.secret,
                    parsed_id,
                    binding.version,
                    NodeKind::Directory,
                    verified,
                )?;
                if let NodeMetadata::Directory(dir) = &mut meta {
                    dir.name = new_name;
                    dir.updated_at = i64::try_from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs(),
                    )
                    .unwrap_or(dir.updated_at);
                }
                meta
            } else {
                let mut meta = decrypt_node_metadata(
                    &vault.master_key,
                    parsed_id,
                    binding.version,
                    NodeKind::Directory,
                    verified,
                )?;
                if let NodeMetadata::Directory(dir) = &mut meta {
                    dir.name = new_name;
                    dir.updated_at = i64::try_from(
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .unwrap_or_default()
                            .as_secs(),
                    )
                    .unwrap_or(dir.updated_at);
                }
                meta
            };
            match &vault.pq_keypair {
                Some(kp) => encrypt_node_metadata_pq(&kp.public, parsed_id, new_version, &meta)?,
                None => encrypt_node_metadata(&vault.master_key, parsed_id, new_version, &meta)?,
            }
        } else {
            let mut metadata = decrypt_node_file_metadata(
                &vault,
                parsed_id,
                binding.version,
                verified,
            )?;
            metadata.name = new_name;
            // Renaming reuses the old chunks, so keep the version they were encrypted under.
            metadata.content_version = Some(metadata.chunk_version(binding.version));
            let aad = node_metadata_aad(parsed_id, new_version, NodeKind::File.as_u8());
            match &vault.pq_keypair {
                Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
                None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
            }
        };
        let new_binding = NodeBinding {
            node_id: parsed_id,
            parent_id: parsed_parent,
            version: new_version,
            kind: if current.is_dir { NodeKind::Directory } else { NodeKind::File },
        };
        let req = CommitNodeRequest {
            id: parsed_id,
            parent_id: parsed_parent,
            is_dir: current.is_dir,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &vault.master_key,
                &new_binding,
                &sealed_meta,
            )),
            version: i64::try_from(new_version).map_err(|_| DriveError::InvalidArgument {
                message: "version is out of range".to_string(),
            })?,
            chunks,
        };
        let commit_url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth(self.http.post(&commit_url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        check_response(resp)?;
        Ok(())
    }

    /// Create a zero-knowledge public link for a file.
    pub fn share_file(
        &self,
        node_id: String,
        expires_at: Option<i64>,
    ) -> Result<ShareResult, DriveError> {
        self.share_node(node_id, expires_at, None)
    }

    /// Create a zero-knowledge public link for a folder.
    pub fn share_folder(
        &self,
        node_id: String,
        expires_at: Option<i64>,
    ) -> Result<ShareResult, DriveError> {
        self.share_node(node_id, expires_at, None)
    }

    /// Revoke a previously created public share.
    pub fn revoke_share(&self, share_id: String) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&share_id, "share_id")?;
        let url = format!("{}/api/v1/shares/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    /// List active public shares.
    pub fn list_shares(&self) -> Result<Vec<ShareSummary>, DriveError> {
        let url = format!("{}/api/v1/shares", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let entries: Vec<crate::shares::ShareListEntryDto> =
            check_response(resp)?.json()?;
        Ok(entries
            .into_iter()
            .map(|entry| ShareSummary {
                share_id: entry.id.to_string(),
                node_id: entry.node_id.to_string(),
                created: entry.created,
                expires: entry.expires,
            })
            .collect())
    }
}

impl DriveClient {
    pub(crate) fn share_node(
        &self,
        node_id: String,
        expires_at: Option<i64>,
        password: Option<&str>,
    ) -> Result<ShareResult, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let node: NodeResponse = self.get_json(&format!("nodes/{parsed_id}"))?;
        if node.deleted_at.is_some() {
            return Err(DriveError::NotFound {
                message: format!("node {parsed_id} is in the trash"),
            });
        }
        if node.is_dir {
            let nodes: Vec<NodeResponse> = self.get_json("nodes")?;
            let root_meta = open_verified_node_metadata(&vault, &node)?;
            let folder_name = match root_meta {
                NodeMetadata::Directory(dir) => dir.name,
                _ => return Err(DriveError::InvalidArgument {
                    message: format!("node {parsed_id} is not a directory"),
                }),
            };
            let mut children: HashMap<Uuid, Vec<&NodeResponse>> = HashMap::new();
            for item in &nodes {
                if let Some(parent) = item.parent_id {
                    children.entry(parent).or_default().push(item);
                }
            }
            let mut entries = Vec::new();
            let mut visited = HashSet::from([node.id]);
            let mut stack = vec![(node.id, String::new())];
            while let Some((directory_id, directory_path)) = stack.pop() {
                let Some(items) = children.get(&directory_id) else { continue };
                for &child in items {
                    if !visited.insert(child.id) {
                        return Err(DriveError::Integrity {
                            message: "folder tree contains a cycle".to_string(),
                        });
                    }
                    // Files are stored in an older form than folders.
                    let meta = if child.is_dir {
                        open_verified_node_metadata(&vault, child)?
                    } else {
                        NodeMetadata::File(open_verified_file_metadata(&vault, child)?)
                    };
                    match meta {
                        NodeMetadata::Directory(dir) => {
                            let path = if directory_path.is_empty() {
                                dir.name
                            } else {
                                format!("{directory_path}/{}", dir.name)
                            };
                            stack.push((child.id, path));
                        }
                        NodeMetadata::File(file) => {
                            let version = u64::try_from(child.version).map_err(|_| DriveError::Integrity {
                                message: "negative node version from server".to_string(),
                            })?;
                            let relative_path = if directory_path.is_empty() {
                                file.name.clone()
                            } else {
                                format!("{directory_path}/{}", file.name)
                            };
                            entries.push(FolderShareEntry {
                                node_id: child.id,
                                relative_path,
                                metadata: file,
                                node_version: version,
                            });
                        }
                    }
                }
            }
            entries.sort_by(|a, b| a.relative_path.cmp(&b.relative_path).then_with(|| a.node_id.cmp(&b.node_id)));
            let sealed = drive_core::seal_folder_share_with_password(&folder_name, &entries, password)?;
            let created = self.create_share_record(parsed_id, sealed.encrypted_payload_b64, expires_at)?;
            for (index, page) in sealed.encrypted_pages_b64.iter().enumerate() {
                let url = format!("{}/api/v1/shares/{}/pages/{index}", self.base_url, created.id);
                let resp = self.with_auth(self.http.put(&url))
                    .json(&crate::shares::SharePageUploadDto { encrypted_page_b64: page.clone() })
                    .send()?;
                if let Err(err) = check_response(resp) {
                    let _ = self.with_auth(
                        self.http.delete(format!("{}/api/v1/shares/{}", self.base_url, created.id))
                    ).send();
                    return Err(err);
                }
            }
            return Ok(ShareResult {
                share_id: created.id.to_string(),
                url: format!("{}/s/{}#{}", self.base_url, created.id, sealed.link_key),
                expires_at: created.expires_at,
            });
        }
        let version = u64::try_from(node.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })?;
        let metadata = open_verified_file_metadata(&vault, &node)?;
        let sealed = drive_core::seal_share_with_password(&metadata, version, password)?;
        let created = self.create_share_record(parsed_id, sealed.encrypted_payload_b64, expires_at)?;
        Ok(ShareResult {
            share_id: created.id.to_string(),
            url: format!("{}/s/{}#{}", self.base_url, created.id, sealed.link_key),
            expires_at: created.expires_at,
        })
    }

    fn create_share_record(
        &self,
        node_id: Uuid,
        encrypted_payload_b64: String,
        expires_at: Option<i64>,
    ) -> Result<crate::shares::ShareCreateResponseDto, DriveError> {
        let request = crate::shares::ShareCreateRequestDto { node_id, encrypted_payload_b64, expires_at };
        let resp = self.with_auth(self.http.post(format!("{}/api/v1/shares", self.base_url)))
            .json(&request).send()?;
        Ok(check_response(resp)?.json()?)
    }

    fn with_auth(&self, builder: RequestBuilder) -> RequestBuilder {
        match self.api_token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        }
    }

    /// `GET /api/v1/{path}`.
    fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T, DriveError> {
        let url = format!("{}/api/v1/{path}", self.base_url);
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        Ok(check_response(resp)?.json()?)
    }

    fn get_keystore_raw(&self) -> Result<Option<KeyStoreDto>, DriveError> {
        let url = format!("{}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(check_response(resp)?.json()?))
    }

    /// Pick the `(node_id, file_key)` for a resumable upload, taking existing nodes into account.
    ///
    /// Resume IDs depend only on content and version, so this content may already be stored:
    /// - under a deleted node: derive the next deterministic ID, so the re-upload is resumable too.
    /// - under another name: refuse, because the upload would not create a second file.
    fn plan_resume(
        &self,
        vault: &UnlockedVault,
        digest: &[u8; 32],
        version: u64,
        file_name: &str,
        parent_id: Option<Uuid>,
    ) -> Result<(Uuid, SecretKey), DriveError> {
        let mut session: Option<String> = None;
        loop {
            let (node_id, file_key) =
                derive_resume_plan(&vault.master_key, digest, version, session.as_deref());
            let Some(node) = self.find_node(node_id)? else {
                return Ok((node_id, file_key));
            };
            if let Some(deleted_at) = node.deleted_at {
                session = Some(session_after_delete(session.as_deref(), deleted_at));
                continue;
            }
            let (stored_name, _, _, verified) = decrypt_node_summary(vault, &node)?;
            if !verified {
                return Err(DriveError::Integrity {
                    message: "this content is stored without authenticated details, probably by \
                              an older version; turn resume off to store a verified copy, then \
                              delete the [UNVERIFIED] one"
                        .to_string(),
                });
            }
            if stored_name != file_name {
                return Err(DriveError::InvalidArgument {
                    message: format!(
                        "identical content is already stored as '{stored_name}'; \
                         turn resume off to store a separate copy"
                    ),
                });
            }
            if node.parent_id != parent_id {
                return Err(DriveError::InvalidArgument {
                    message: "identical content is already stored in a different folder; \
                              turn resume off to store a separate copy"
                        .to_string(),
                });
            }
            return Ok((node_id, file_key));
        }
    }

    fn find_node(&self, node_id: Uuid) -> Result<Option<NodeResponse>, DriveError> {
        let url = format!("{}/api/v1/nodes/{node_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(check_response(resp)?.json()?))
    }

    fn head_blob(&self, blob_id: Uuid) -> Result<Option<u64>, DriveError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self.with_auth(self.http.head(&url)).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let resp = check_response(resp)?;
        let len = resp
            .headers()
            .get(header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        Ok(Some(len))
    }

    fn put_blob(&self, blob_id: Uuid, ciphertext: Vec<u8>) -> Result<(), DriveError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self
            .with_auth(self.http.put(&url))
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(ciphertext)
            .send()?;
        check_response(resp)?;
        Ok(())
    }

    fn get_blob(&self, blob_id: Uuid) -> Result<Vec<u8>, DriveError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        Ok(check_response(resp)?.bytes()?.to_vec())
    }

    fn fetch_and_unlock_vault(&self) -> Result<Arc<UnlockedVault>, DriveError> {
        if let Ok(guard) = self.vault_cache.lock()
            && let Some(cached) = guard.as_ref()
        {
            return Ok(Arc::clone(cached));
        }

        let record = self
            .get_keystore_raw()?
            .ok_or_else(|| DriveError::NotFound {
                message: "keystore not initialized on server; create an account or initialize the keystore first".to_string(),
            })?;

        let unlocked = Arc::new(match &self.auth_mode {
            VaultAuthMode::LegacyPassword(pw) => unlock_vault_legacy(&record, pw.as_str())?,
            VaultAuthMode::SessionKek(kek) => unlock_vault_with_kek(&record, kek)?,
        });

        if let Ok(mut guard) = self.vault_cache.lock() {
            *guard = Some(Arc::clone(&unlocked));
        }
        Ok(unlocked)
    }
}

fn validate_server_url(server_url: &str) -> Result<String, DriveError> {
    drive_core::validate_server_url(server_url)
        .map(|validated| validated.base_url)
        .map_err(|err| DriveError::InvalidArgument {
            message: err.to_string(),
        })
}

fn validate_email(email: &str) -> Result<String, DriveError> {
    let normalized = email.trim().to_ascii_lowercase();
    if normalized.len() < 3 || normalized.len() > 254 || !normalized.contains('@') {
        return Err(DriveError::InvalidArgument {
            message: "enter a valid email address".to_string(),
        });
    }
    Ok(normalized)
}

fn unlock_vault_legacy(record: &KeyStoreDto, password: &str) -> Result<UnlockedVault, DriveError> {
    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| DriveError::Integrity {
        message: format!("keystore salt must be {SALT_LEN} bytes"),
    })?;
    let wrapped_key = decode_b64(&record.wrapped_master_key_b64)?;
    let encrypted_mk = EncryptedMasterKey { salt, wrapped_key };

    let master_key = unwrap_master_key(password, &encrypted_mk)?;
    let kek = derive_kek(password, &salt)?;
    unlock_pq_with_kek(record, master_key, &kek)
}

fn unlock_vault_with_kek(
    record: &KeyStoreDto,
    kek: &SecretKey,
) -> Result<UnlockedVault, DriveError> {
    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| DriveError::Integrity {
        message: format!("keystore salt must be {SALT_LEN} bytes"),
    })?;
    let wrapped_key = decode_b64(&record.wrapped_master_key_b64)?;
    let encrypted_mk = EncryptedMasterKey { salt, wrapped_key };

    let master_key = unwrap_master_key_with_kek(kek, &encrypted_mk)?;
    unlock_pq_with_kek(record, master_key, kek)
}

fn unlock_pq_with_kek(
    record: &KeyStoreDto,
    master_key: SecretKey,
    kek: &SecretKey,
) -> Result<UnlockedVault, DriveError> {
    let pq_required =
        record.cipher_suite.contains("ML-KEM") || record.cipher_suite.contains("PQ");
    if pq_required
        && (record.pq_public_key_b64.is_none()
            || record.wrapped_pq_secret_key_b64.is_none())
    {
        return Err(DriveError::Integrity {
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
                return Err(DriveError::Integrity {
                    message: "server pq_public_key does not match decrypted PQ secret key"
                        .to_string(),
                });
            }
            Some(PqKeyPair { public, secret })
        }
        _ => None,
    };

    Ok(UnlockedVault {
        master_key,
        pq_keypair,
    })
}

fn decrypt_node_file_metadata(
    vault: &UnlockedVault,
    node_id: Uuid,
    version: u64,
    raw_meta: &[u8],
) -> Result<FileMetadata, DriveError> {
    let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
    if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::Integrity {
                message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                    .to_string(),
            })?;
        Ok(decrypt_metadata_pq(&kp.secret, raw_meta, &aad)?)
    } else {
        Ok(decrypt_metadata(&vault.master_key, raw_meta, &aad)?)
    }
}

/// Fields of `node` that its metadata tag must match.
fn node_binding(node: &NodeResponse) -> Result<NodeBinding, DriveError> {
    Ok(NodeBinding {
        node_id: node.id,
        parent_id: node.parent_id,
        version: u64::try_from(node.version).map_err(|_| DriveError::Integrity {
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
fn open_verified_node_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<NodeMetadata, DriveError> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let sealed = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => sealed,
        SealedMetadata::Unverified(_) => return Err(DriveError::Integrity {
            message: format!("node {} has no authenticated details", node.id),
        }),
    };
    if sealed.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault.pq_keypair.as_ref().ok_or_else(|| DriveError::Integrity {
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
fn open_verified_file_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<FileMetadata, DriveError> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => {
            decrypt_node_file_metadata(vault, node.id, binding.version, sealed)
        }
        SealedMetadata::Unverified(_) => Err(DriveError::Integrity {
            message: format!(
                "this file has no authenticated details: it was uploaded by an older version or \
                 forged by the server. If you trust it, run: drive-cli download --node-id {} \
                 --allow-unverified --out <file>",
                node.id
            ),
        }),
    }
}

/// The commit that gives `current` the contents of `old`, its node at `old_version`. Refuses
/// unauthenticated details, because the commit would vouch for them.
fn seal_restored_version(
    vault: &UnlockedVault,
    node_id: Uuid,
    current: &NodeResponse,
    old_version: u64,
    old: NodeResponse,
) -> Result<CommitNodeRequest, DriveError> {
    let old_binding = node_binding(&old)?;
    let current_binding = node_binding(current)?;
    if (old_binding.node_id, old_binding.version) != (node_id, old_version)
        || current_binding.node_id != node_id
    {
        return Err(DriveError::Integrity {
            message: "the server returned a different file or version".to_string(),
        });
    }
    let metadata = open_verified_file_metadata(vault, current)?
        .with_contents_of(&open_verified_file_metadata(vault, &old)?, old_version);

    let commit_version = current.version.checked_add(1);
    let binding = NodeBinding {
        version: commit_version
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| DriveError::Integrity {
                message: "version overflow".to_string(),
            })?,
        ..current_binding
    };
    let aad = node_metadata_aad(node_id, binding.version, NodeKind::File.as_u8());
    let sealed = match &vault.pq_keypair {
        Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
        None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
    };
    Ok(CommitNodeRequest {
        id: node_id,
        parent_id: current.parent_id,
        is_dir: false,
        encrypted_meta_b64: encode_b64(&authenticate_metadata(
            &vault.master_key,
            &binding,
            &sealed,
        )),
        version: current.version + 1,
        chunks: old.chunks,
    })
}

/// `(display_name, size_bytes, mime_type)` for `list_nodes`. Never fails, so that one bad entry
/// cannot hide all the others; downloading an unreadable entry reports the actual error.
fn list_entry(vault: &UnlockedVault, node: &NodeResponse) -> (String, u64, String) {
    match decrypt_node_summary(vault, node) {
        Ok((name, size, mime, true)) => (name, size, mime),
        Ok((name, size, mime, false)) => (format!("[UNVERIFIED] {name}"), size, mime),
        Err(_) => (
            format!("[UNREADABLE] {}", node.id),
            0,
            "application/octet-stream".to_string(),
        ),
    }
}

/// Returns `(name, size_bytes, mime_type, verified)`.
fn decrypt_node_summary(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<(String, u64, String, bool), DriveError> {
    let binding = node_binding(node)?;
    let NodeBinding { version, kind, .. } = binding;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let (raw_meta, verified) = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => (sealed, true),
        SealedMetadata::Unverified(sealed) => (sealed, false),
    };

    if !node.is_dir
        && let Ok(file_meta) = decrypt_node_file_metadata(vault, node.id, version, raw_meta)
    {
        return Ok((
            file_meta.name,
            file_meta.size_bytes,
            file_meta.mime_type,
            verified,
        ));
    }

    let node_meta: NodeMetadata = if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .ok_or_else(|| DriveError::Integrity {
                message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                    .to_string(),
            })?;
        decrypt_node_metadata_pq(&kp.secret, node.id, version, kind, raw_meta)?
    } else {
        decrypt_node_metadata(&vault.master_key, node.id, version, kind, raw_meta)?
    };

    match node_meta {
        NodeMetadata::File(f) => Ok((f.name, f.size_bytes, f.mime_type, verified)),
        NodeMetadata::Directory(d) => Ok((d.name, 0, "inode/directory".to_string(), verified)),
    }
}

fn resolve_display_path(
    decoded: &HashMap<Uuid, (Option<Uuid>, String, u64, String)>,
    node_id: Uuid,
) -> String {
    let mut parts = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }
        let Some((parent_id, name, _, _)) = decoded.get(&id) else {
            break;
        };
        parts.push(name.as_str());
        current = *parent_id;
    }

    parts.reverse();
    format!("/{}", parts.join("/"))
}

fn hash_file_bounded(path: &Path) -> Result<([u8; 32], u64), DriveError> {
    let file = File::open(path)?;
    hash_reader_bounded(BufReader::new(file))
}

fn hash_reader_bounded<R: Read>(mut reader: R) -> Result<([u8; 32], u64), DriveError> {
    let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
    let mut hasher = blake3::Hasher::new();
    let mut total: u64 = 0;

    loop {
        let filled = read_chunk_into(&mut reader, buf.as_mut_slice())?;
        if filled == 0 {
            break;
        }
        hasher.update(&buf[..filled]);
        total += filled as u64;
    }

    Ok((*hasher.finalize().as_bytes(), total))
}

/// Collision-free `v2` deterministic resume plan (matches `drive-cli`).
fn derive_resume_plan(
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
fn session_after_delete(session: Option<&str>, deleted_at: i64) -> String {
    format!("{}|after-delete-{deleted_at}", session.unwrap_or(""))
}

/// Collision-free `v2` deterministic chunk `blob_id` (matches `drive-cli`).
fn derive_resume_blob_id(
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

fn uuid_from_hash(bytes: &[u8; 32]) -> Uuid {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&bytes[..16]);
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

fn parse_uuid(value: &str, field: &str) -> Result<Uuid, DriveError> {
    Uuid::parse_str(value.trim()).map_err(|_| DriveError::InvalidArgument {
        message: format!("invalid UUID for {field}: '{value}'"),
    })
}

fn temp_output_path(out: &Path) -> PathBuf {
    let mut os = out.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn check_response(resp: Response) -> Result<Response, DriveError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let raw = resp.text().unwrap_or_default();
    Err(map_http_error(status, &raw))
}

fn map_http_error(status: StatusCode, raw_body: &str) -> DriveError {
    let message = serde_json::from_str::<ErrorEnvelope>(raw_body)
        .map(|env| env.error)
        .unwrap_or_else(|_| {
            let trimmed = raw_body.trim();
            if trimmed.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("unknown error")
                    .to_string()
            } else {
                trimmed.to_string()
            }
        });

    match status {
        StatusCode::UNAUTHORIZED => DriveError::Unauthorized { message },
        StatusCode::NOT_FOUND => DriveError::NotFound { message },
        StatusCode::BAD_REQUEST => DriveError::InvalidArgument { message },
        s => DriveError::Server {
            status: s.as_u16(),
            message,
        },
    }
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
    fn create_folder_rejects_empty_names_before_network_access() {
        let client = DriveClient::new(
            "https://drive.local".into(),
            Some("token".into()),
            "strong-password".into(),
        )
        .unwrap();
        assert!(matches!(
            client.create_folder("  ".into(), None),
            Err(DriveError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn rename_node_rejects_empty_names_and_invalid_ids_before_network_access() {
        let client = DriveClient::new(
            "https://drive.local".into(),
            Some("token".into()),
            "strong-password".into(),
        )
        .unwrap();
        assert!(matches!(
            client.rename_node(Uuid::new_v4().to_string(), "  ".into(), None),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            client.rename_node("not-a-uuid".into(), "new-name".into(), None),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            client.rename_node(
                Uuid::new_v4().to_string(),
                "new-name".into(),
                Some("not-a-uuid".into()),
            ),
            Err(DriveError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn auth_session_debug_redacts_secrets() {
        let session = AuthSessionInfo {
            session_token: "opsd_secret-session".into(),
            kek_b64: "secret-kek".into(),
            expires_at: 123,
        };
        let debug = format!("{session:?}");
        assert!(!debug.contains("opsd_secret-session"));
        assert!(!debug.contains("secret-kek"));
        assert!(debug.contains("[REDACTED]"));
    }

    #[test]
    fn pq_cipher_suite_requires_both_pq_keys() {
        let record = KeyStoreDto {
            cipher_suite: PQ_CIPHER_SUITE.into(),
            salt_b64: encode_b64(&[0u8; SALT_LEN]),
            wrapped_master_key_b64: "AAAA".into(),
            pq_public_key_b64: None,
            wrapped_pq_secret_key_b64: None,
        };
        assert!(unlock_pq_with_kek(&record, generate_key(), &derive_kek("password", &[0u8; SALT_LEN]).unwrap()).is_err());
    }

    #[test]
    fn validates_client_config_and_reports_pq_suite() {
        assert!(matches!(
            DriveClient::new("ftp://invalid".into(), None, "pw".into()),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            DriveClient::new("http://drive.example.com".into(), None, "pw".into()),
            Err(DriveError::InvalidArgument { message })
                if message.contains("plain http://")
        ));
        assert!(matches!(
            DriveClient::new("http://localhost.example.com".into(), None, "pw".into()),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            DriveClient::new("https://drive.local".into(), None, "".into()),
            Err(DriveError::InvalidArgument { .. })
        ));

        let client = DriveClient::new(
            "https://drive.local/".into(),
            Some("tok".into()),
            "strong-pw".into(),
        )
        .unwrap();
        assert_eq!(client.base_url, "https://drive.local");
        assert_eq!(client.cipher_suite(), PQ_CIPHER_SUITE);

        // Plain HTTP stays available for local and private-network servers.
        for url in [
            "http://localhost:8080/",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
            "http://192.168.1.10:8080",
            "http://10.1.2.3",
        ] {
            let client = DriveClient::new(url.into(), None, "strong-pw".into()).unwrap();
            assert!(client.base_url.starts_with("http://"));
        }
    }

    #[test]
    fn v2_resume_ids_are_deterministic_and_version_isolated() {
        let mk = generate_key();
        let d1 = *blake3::hash(b"payload-v1").as_bytes();
        let d2 = *blake3::hash(b"payload-v2").as_bytes();

        let (n1, k1) = derive_resume_plan(&mk, &d1, 1, None);
        let (n1_again, k1_again) = derive_resume_plan(&mk, &d1, 1, None);
        assert_eq!(n1, n1_again);
        assert_eq!(k1, k1_again);
        assert_eq!(
            derive_resume_blob_id(&k1, n1, 1, 0, &d1),
            derive_resume_blob_id(&k1_again, n1_again, 1, 0, &d1)
        );

        let (n_ver2, k_ver2) = derive_resume_plan(&mk, &d1, 2, None);
        assert_ne!(
            derive_resume_blob_id(&k1, n1, 1, 0, &d1),
            derive_resume_blob_id(&k_ver2, n_ver2, 2, 0, &d1)
        );

        let (n_mod, k_mod) = derive_resume_plan(&mk, &d2, 1, None);
        assert_ne!(
            derive_resume_blob_id(&k1, n1, 1, 0, &d1),
            derive_resume_blob_id(&k_mod, n_mod, 1, 0, &d2)
        );
    }

    #[test]
    fn maps_http_errors_to_typed_drive_error() {
        assert!(matches!(
            map_http_error(StatusCode::UNAUTHORIZED, r#"{"error":"bad token"}"#),
            DriveError::Unauthorized { ref message } if message == "bad token"
        ));
        assert!(matches!(
            map_http_error(StatusCode::NOT_FOUND, r#"{"error":"missing"}"#),
            DriveError::NotFound { ref message } if message == "missing"
        ));
        assert!(matches!(
            map_http_error(StatusCode::INTERNAL_SERVER_ERROR, "boom"),
            DriveError::Server { status: 500, ref message } if message == "boom"
        ));
    }

    /// What a malicious server can do: seal metadata to the public key it stores.
    fn forged_node(public: &PqPublicKey) -> NodeResponse {
        let id = Uuid::new_v4();
        let metadata = FileMetadata {
            name: "invoice.txt".to_string(),
            size_bytes: 0,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3::hash(b"").to_hex().to_string(),
            content_version: None,
            starred: false,
        };
        let aad = node_metadata_aad(id, 1, NodeKind::File.as_u8());
        NodeResponse {
            id,
            parent_id: None,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&encrypt_metadata_pq(public, &metadata, &aad).unwrap()),
            version: 1,
            chunks: Vec::new(),
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn metadata_forged_with_the_public_key_is_never_trusted() {
        let pq_keypair = generate_pq_keypair();
        let mut node = forged_node(&pq_keypair.public);
        let vault = UnlockedVault {
            master_key: generate_key(),
            pq_keypair: Some(pq_keypair),
        };

        // Listed, but flagged; never downloaded.
        assert!(!decrypt_node_summary(&vault, &node).unwrap().3);
        assert!(matches!(
            open_verified_file_metadata(&vault, &node),
            Err(DriveError::Integrity { .. })
        ));

        // The same bytes tagged with the master key are accepted, but only in the same folder.
        let sealed = decode_b64(&node.encrypted_meta_b64).unwrap();
        let binding = node_binding(&node).unwrap();
        node.encrypted_meta_b64 =
            encode_b64(&authenticate_metadata(&vault.master_key, &binding, &sealed));
        assert!(decrypt_node_summary(&vault, &node).unwrap().3);
        assert!(open_verified_file_metadata(&vault, &node).is_ok());
        node.parent_id = Some(Uuid::new_v4());
        assert!(open_verified_file_metadata(&vault, &node).is_err());

        // A tag made with any other key is rejected.
        node.parent_id = None;
        node.encrypted_meta_b64 =
            encode_b64(&authenticate_metadata(&generate_key(), &binding, &sealed));
        assert!(decrypt_node_summary(&vault, &node).is_err());
    }

    #[test]
    fn damaged_entries_are_listed_as_unreadable() {
        let pq_keypair = generate_pq_keypair();
        let good = forged_node(&pq_keypair.public);
        let vault = UnlockedVault {
            master_key: generate_key(),
            pq_keypair: Some(pq_keypair),
        };
        for (meta, version) in [
            ("not base64!", 1),
            ("", 1),
            ("QVUwMQ==", 1), // "AU01" with no tag
            ("UFEwMQ==", 1), // "PQ01" with no ciphertext
            (good.encrypted_meta_b64.as_str(), 2),
            (good.encrypted_meta_b64.as_str(), -1),
        ] {
            let bad = NodeResponse {
                encrypted_meta_b64: meta.to_string(),
                version,
                ..good.clone()
            };
            let (name, size, _) = list_entry(&vault, &bad);
            assert_eq!((name, size), (format!("[UNREADABLE] {}", bad.id), 0));
        }
    }
}
