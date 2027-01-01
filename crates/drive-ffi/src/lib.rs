use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{BufReader, BufWriter, Read, Seek, SeekFrom, Write},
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
pub use requests::{CollectedFiles, FileRequestResult, FileRequestSummary, ReceivedFile};
mod preview;
pub use preview::FilePreview;

use drive_core::{
    authenticate_metadata, decode_b64, decrypt_metadata, decrypt_metadata_pq,
    decrypt_node_metadata, decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_account_id,
    derive_kek, derive_split_auth_keys, encode_b64, encrypt_chunk, encrypt_metadata,
    encrypt_metadata_pq, encrypt_node_metadata, encrypt_node_metadata_pq, encrypt_pq_secret_key,
    generate_key, generate_pq_keypair, generate_salt, mime_type_of, node_metadata_aad, older_keys_for, open_older_keys,
    read_chunk_into,
    unwrap_master_key_with_kek, PieceHasher,
    verify_metadata, wrap_master_key_with_kek, EncryptedMasterKey, FileMetadata,
    DirectoryMetadata, LinkSecret, Marks, PreviewKey, FolderShareEntry, NodeBinding, NodeKind, NodeMetadata, PqKeyPair, PqPublicKey,
    SealedMetadata, SecretKey, ValidatedServerUrl, OlderKeys, VaultKeys, UNKNOWN_MIME_TYPE, CHUNK_SIZE, KEY_LEN, PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, SALT_LEN,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{self, HeaderMap, HeaderName, HeaderValue},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;
use zeroize::Zeroizing;

use shared_folders::{Asked, Inside};

pub mod account;
mod devices;
pub mod release;
pub mod trust;
pub mod two_step;
pub use devices::DeviceSummary;
pub mod gallery;
mod usage;
pub use usage::UsageSummary;
mod retention;
pub use retention::RetentionSettings;
mod copy;
mod move_node;
mod names;
mod parallel;
pub mod people;
pub mod photo_index;
mod photo_previews;
pub use photo_previews::{PhotoPreview, PhotoWithoutPreview};
pub mod device_link;
pub mod qr;
pub mod shared_folders;
mod share_existing;
mod reader;
pub use reader::OpenFile;
mod stars;

uniffi::setup_scaffolding!();

const DEFAULT_KEYSTORE_ID: &str = "default";
const DEFAULT_FILE_VERSION: u64 = 1;
/// A larger file would keep somebody who only wants a link waiting for too long.
const MOST_TO_STORE_ANEW: u64 = 256 * 1024 * 1024;

/// Limit for requests whose body lists every chunk of a file: with millions of chunks these can far
/// exceed the default 30 seconds.
const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Limit for one piece of a file. Several share the connection, so on a slow one each takes longer.
const BLOB_REQUEST_TIMEOUT: Duration = Duration::from_secs(3 * 60);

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

    /// See [`DriveClient::remember_history_in`].
    #[error("the server is showing an older copy than this device has seen")]
    OlderCopy,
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
        // One of ours, on its way through something that reads files.
        err.downcast().unwrap_or_else(|err| Self::Io { message: err.to_string() })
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
    /// There was a file of this name with other contents, which are an earlier version of it now.
    pub replaced: bool,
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
    /// When it came into the drive. Older servers only know the last change.
    pub added_at: i64,
    /// When a photo or video was taken: seconds since 1970 on the clock where that was, so without
    /// a time zone. Empty if the file does not say, or was stored before this was noted.
    pub taken_at: Option<i64>,
    /// The same, or else from its name. Empty for anything but photos and videos.
    pub dated_at: Option<i64>,
    pub starred: bool,
    /// The photo albums it is in.
    pub albums: Vec<String>,
    /// The same as long as the contents of a file are the same, for what an app keeps about them: the
    /// first 32 digits of their hash. Empty for folders, and for files that are not authenticated.
    pub content_id: String,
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
    /// The owner still has to sign in for the first time, with the starting password that the setup of
    /// the server showed. See [`set_up_account`].
    pub needs_admin_login: bool,
}

/// Revocable session returned by [`set_up_account`] and [`sign_in_account`].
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
    #[serde(default)]
    needs_admin_login: bool,
}

#[derive(Serialize)]
struct AdminLoginDto {
    starting_password: String,
}

#[derive(Debug, Serialize)]
struct RegisterRequestDto {
    account_id: String,
    salt_b64: String,
    auth_key_b64: String,
    keystore: KeyStoreDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    starting_password: Option<String>,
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wrapped_older_keys_b64: Option<String>,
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
    /// Not from older servers, nor for versions.
    #[serde(default)]
    created_at: Option<i64>,
    #[serde(default)]
    contents_at: Option<i64>,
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

impl NodeResponse {
    /// When a file's contents last changed. For folders, and from older servers, when anything did.
    fn changed_at(&self) -> i64 {
        self.contents_at.filter(|_| !self.is_dir).unwrap_or(self.updated_at)
    }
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
            created_at: None,
            contents_at: None,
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
            created_at: None,
            contents_at: None,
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
    latest_seq: i64,
    #[serde(default)]
    history_id: Option<Uuid>,
}

#[derive(Debug, Deserialize)]
struct ErrorEnvelope {
    error: String,
}

struct UnlockedVault {
    keys: VaultKeys,
    /// Only for opening what was stored before the vault got its current keys. Newest first.
    older: Vec<OlderKeys>,
    /// Which of the keys that a shared folder has had opened this. `None` for somebody's own drive.
    folder_key: Option<i64>,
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
    fn first_master_key(&self) -> &SecretKey {
        &self.older.last().map_or(&self.keys, |older| &older.keys).master_key
    }

    /// The keys that open an item's details: the current ones, unless older ones vouch for it.
    fn keys_for(&self, binding: &NodeBinding, raw: &[u8]) -> &VaultKeys {
        older_keys_for(&self.older, binding, raw).unwrap_or(&self.keys)
    }
}

/// A file about to be stored. `size_bytes` is only for showing progress.
struct NewFile {
    node_id: Uuid,
    version: u64,
    parent_id: Option<Uuid>,
    name: String,
    mime_type: String,
    size_bytes: u64,
    file_key: SecretKey,
    marks: Marks,
    taken_at: Option<i64>,
    /// Of all its contents, to skip what an earlier attempt already sent.
    resume_digest: Option<[u8; 32]>,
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
    names: names::Names,
    /// Where this device keeps previews, if it does.
    previews: Mutex<Option<PathBuf>>,
    /// The shared folder that this is about, instead of the drive of whoever is signed in.
    folder: Option<Inside>,
}

/// Follows no redirects, which could send the sign-in elsewhere. Large requests set their own,
/// longer timeout.
pub(crate) fn http_builder(server: &ValidatedServerUrl) -> reqwest::blocking::ClientBuilder {
    match server.certificate.as_deref().map(reqwest::Certificate::from_der) {
        // Exactly this certificate, so the name in it adds nothing.
        Some(Ok(certificate)) => bare_builder()
            .tls_certs_only([certificate])
            .tls_danger_accept_invalid_hostnames(true),
        // An unreadable one must not end up as "trust the usual ones".
        Some(Err(_)) => bare_builder().tls_certs_only([]),
        None => public_builder(),
    }
}

fn bare_builder() -> reqwest::blocking::ClientBuilder {
    // Without this the server does not hand out a vault with older keys.
    let opens_older_keys = HeaderMap::from_iter([(
        HeaderName::from_static("x-opsdesk-older-keys"),
        HeaderValue::from_static("1"),
    )]);
    Client::builder()
        .default_headers(opens_older_keys)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
}

/// For servers with a certificate from a public authority.
pub(crate) fn public_builder() -> reqwest::blocking::ClientBuilder {
    let builder = bare_builder();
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
    let http = http_builder(&base_url)
        .timeout(Duration::from_secs(10))
        .build()?;
    let url = format!("{base_url}/api/v1/auth/status");
    let resp = http.get(&url).send()?;
    let dto: AuthStatusDto = check_response(resp)?.json()?;
    Ok(ServerAuthStatus {
        has_users: dto.has_users,
        has_keystore: dto.has_keystore,
        needs_admin_login: dto.needs_admin_login,
    })
}

/// Whether this is the starting password that the setup of the server showed. It opens nothing but the
/// way to [`set_up_account`].
#[uniffi::export]
pub fn check_starting_password(server_url: String, starting_password: String) -> Result<(), DriveError> {
    let base_url = validate_server_url(&server_url)?;
    let http = http_builder(&base_url).timeout(Duration::from_secs(20)).build()?;
    let url = format!("{base_url}/api/v1/auth/admin-login");
    check_response(http.post(&url).json(&AdminLoginDto { starting_password }).send()?)?;
    Ok(())
}

/// The first sign-in to a new server: the starting password lets the owner in, and `password`, which the
/// owner chose and the server never sees, protects the files from then on.
#[uniffi::export]
pub fn set_up_account(
    server_url: String,
    username: String,
    starting_password: String,
    password: String,
) -> Result<AuthSessionInfo, DriveError> {
    // Whoever set the server up may still have it on the screen.
    let letters = |text: &str| {
        text.chars().filter(char::is_ascii_alphanumeric).collect::<String>().to_ascii_uppercase()
    };
    if letters(&starting_password) == letters(&password) {
        return Err(DriveError::InvalidArgument {
            message: "choose a password of your own, not the starting password".to_string(),
        });
    }
    account::check_new_password(&password)?;
    create_account(server_url, username, password, Some(starting_password))
}

/// Create the account of a server that asks for no starting password, which only tests have.
pub fn register_account(
    server_url: String,
    email: String,
    password: String,
) -> Result<AuthSessionInfo, DriveError> {
    create_account(server_url, email, password, None)
}

/// Register the zero-knowledge owner account on `server_url` using split-key Argon2id derivation.
///
/// The server never sees the user's email address, password, KEK, master key, or PQ secret key:
/// - `account_id = BLAKE3_KDF(email)` is a blind lookup identifier.
/// - `kek` stays strictly local and wraps the generated `master_key` + `ML-KEM-1024/X25519` keys.
/// - `auth_key` authenticates the account to the server without revealing `kek` or `password`.
fn create_account(
    server_url: String,
    email: String,
    password: String,
    starting_password: Option<String>,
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
            wrapped_older_keys_b64: None,
        },
        starting_password,
    };

    let http = http_builder(&base_url).build()?;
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
    let http = http_builder(&base_url).build()?;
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

        let http = http_builder(&trimmed).build()?;
        Ok(Arc::new(Self {
            base_url: trimmed.base_url,
            api_token: api_token.filter(|t| !t.is_empty()),
            auth_mode: VaultAuthMode::LegacyPassword(Zeroizing::new(password)),
            http,
            vault_cache: Mutex::new(None),
            names: names::Names::default(),
            previews: Mutex::default(),
            folder: None,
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

        let http = http_builder(&trimmed).build()?;
        Ok(Arc::new(Self {
            base_url: trimmed.base_url,
            api_token: Some(session_token.trim().to_string()),
            auth_mode: VaultAuthMode::SessionKek(SecretKey::from_bytes(kek_bytes)),
            http,
            vault_cache: Mutex::new(None),
            names: names::Names::default(),
            previews: Mutex::default(),
            folder: None,
        }))
    }

    /// Revoke the active session token on the server and wipe cached keys from RAM.
    pub fn sign_out(&self) -> Result<(), DriveError> {
        if let Ok(mut guard) = self.vault_cache.lock() {
            *guard = None;
        }
        self.names.forget();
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
                let salt = generate_salt();
                let k = derive_kek(pw.as_str(), &salt)?;
                (wrap_master_key_with_kek(&k, salt, &master_key)?, k)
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
            wrapped_older_keys_b64: None,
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
    /// A name that is already in the folder gets a new version instead of a second file.
    pub fn upload_file_with_progress(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        resume: bool,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<UploadResult, DriveError> {
        self.with_newest_key(|| {
            let (path, name, mime, parent) =
                (local_path.clone(), file_name.clone(), mime_type.clone(), parent_id.clone());
            self.store_file(path, name, mime, parent, resume, None, progress.clone())
        })
    }
}

#[uniffi::export]
impl DriveClient {
    /// Upload a photo or video next to any other of the same name, as one name says nothing about
    /// whether they are the same picture. Goes on where an earlier try stopped.
    pub fn upload_photo(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        known: gallery::PhotoOrigin,
    ) -> Result<UploadResult, DriveError> {
        self.with_newest_key(|| {
            let (path, name, mime, parent) =
                (local_path.clone(), file_name.clone(), mime_type.clone(), parent_id.clone());
            self.store_file(path, name, mime, parent, true, Some(known.clone()), None)
        })
    }
}

impl DriveClient {
    #[allow(clippy::too_many_arguments)]
    fn store_file(
        &self,
        local_path: String,
        file_name: String,
        mime_type: String,
        parent_id: Option<String>,
        resume: bool,
        photo: Option<gallery::PhotoOrigin>,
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

        let same_name_is_same_file = photo.is_none();
        let origin = photo.unwrap_or_default();
        let albums = gallery::first_albums(&origin.albums);
        let path = Path::new(&local_path);
        let effective_mime = if mime_type.trim().is_empty() {
            mime_type_of(&file_name).to_string()
        } else {
            mime_type
        };

        let total = fs::metadata(path)?.len();
        report(progress.as_ref(), 0, total)?;
        // Whatever is wrong with a photo's details, the photo itself is stored.
        let taken_at = gallery::first_date(&mut File::open(path)?, &file_name, &effective_mime, &origin)
            .unwrap_or(origin.taken_at.or(origin.changed_at));

        let vault = self.fetch_and_unlock_vault()?;
        let mut digest = match resume {
            true => Some(hash_file_bounded(path)?.0),
            false => None,
        };
        // Otherwise the look at what is there already finds out.
        if !same_name_is_same_file {
            self.refuse_older_copy(None)?;
        }
        let claim = same_name_is_same_file.then(|| {
            self.names.claim(names::Place {
                parent: parsed_parent,
                is_dir: false,
                name: file_name.clone(),
            })
        });
        let mut attempts = 0;
        loop {
            attempts += 1;
            let current = match &claim {
                Some(claim) => self.stored_at(&vault, claim)?,
                None => None,
            };
            let replaces = current.is_some();
            let (node_id, version, file_key, marks) = if let Some(node) = current {
                let stored = open_verified_file_metadata(&vault, &node)?;
                let old_version = node_binding(&node)?.version;
                let contents = match digest {
                    Some(digest) => digest,
                    None => hash_file_bounded(path)?.0,
                };
                if stored.blake3_hash == blake3::Hash::from(contents).to_hex().as_str() {
                    return self.is_there(&node, stored, path);
                }
                let version = old_version + 1;
                let file_key = match &digest {
                    Some(digest) => {
                        let session = node.id.to_string();
                        derive_resume_plan(&vault.master_key, digest, version, Some(&session)).1
                    }
                    None => generate_key(),
                };
                (node.id, version, file_key, stored.marks())
            } else if let Some(digest) = &digest {
                let version = DEFAULT_FILE_VERSION;
                match self.plan_resume(&vault, digest, version)? {
                    Plan::New(id, key) => (id, version, key, Marks { albums: albums.clone(), ..Marks::default() }),
                    // Wherever the photo is by now, and whatever its name.
                    Plan::There(found) if !same_name_is_same_file => {
                        return self.is_there(&found.0, found.1, path);
                    }
                    Plan::There(found) => {
                        return Err(DriveError::InvalidArgument {
                            message: format!(
                                "identical content is already stored as '{}'; turn resume off to store a separate copy",
                                found.1.name
                            ),
                        });
                    }
                }
            } else {
                (Uuid::new_v4(), DEFAULT_FILE_VERSION, generate_key(), Marks::default())
            };
            let sealed_with = origin.preview.as_ref().map(|_| file_key.clone());
            let new = NewFile {
                node_id,
                version,
                parent_id: parsed_parent,
                name: file_name.clone(),
                mime_type: effective_mime.clone(),
                size_bytes: total,
                file_key,
                marks,
                taken_at,
                resume_digest: digest,
            };
            let reader = BufReader::new(File::open(path)?);
            match self.store_contents(&vault, new, reader, progress.clone()) {
                // Another device stored a version at the same time: go on top of that one.
                Err(DriveError::Server { status: 409, .. })
                    if (replaces || !same_name_is_same_file) && attempts < 4 => {}
                // Or it sent the same contents, for another place or name. Its file has the id that comes
                // from them, so this one gets an id of its own.
                Err(DriveError::Server { status: 409, .. })
                    if !replaces && same_name_is_same_file && digest.is_some() =>
                {
                    digest = None;
                }
                Err(error) => return Err(error),
                Ok(stored) => {
                    if let (Some(picture), Some(key)) = (&origin.preview, sealed_with)
                        && let Ok(hash) = blake3::Hash::from_hex(&stored.blake3_hash)
                    {
                        let key = PreviewKey::new(&key, hash.as_bytes());
                        // The photo is safe. Without its preview, a device makes one later.
                        let _ = self.put_preview(node_id, &key, None, picture);
                    }
                    return Ok(stored);
                }
            }
        }
    }

    /// Which of these files the server has with all their pieces.
    pub(crate) fn whole_files(&self, ids: Vec<Uuid>) -> Result<HashSet<Uuid>, DriveError> {
        let mut whole = HashSet::new();
        for some in ids.chunks(5000) {
            let url = format!("{}/api/v1/nodes/whole", self.base_url);
            let resp = self
                .with_auth(self.http.post(&url))
                .json(&serde_json::json!({ "ids": some }))
                .timeout(NODE_REQUEST_TIMEOUT)
                .send()?;
            // A server from before 1.0.1, which has to be asked about each piece.
            if [StatusCode::NOT_FOUND, StatusCode::METHOD_NOT_ALLOWED].contains(&resp.status()) {
                let mut some = some.iter().copied();
                parallel::in_order(
                    parallel::CHUNKS,
                    || Ok::<_, DriveError>(some.next()),
                    |id| {
                        let Some(node) = self.find_node(id)? else { return Ok(None) };
                        for chunk in &node.chunks {
                            let there = self.head_blob(chunk.blob_id)?.and_then(|size| i64::try_from(size).ok());
                            if there != Some(chunk.size_bytes) {
                                return Ok(None);
                            }
                        }
                        Ok(Some(id))
                    },
                    |id| {
                        whole.extend(id);
                        Ok(())
                    },
                )?;
                continue;
            }
            whole.extend(check_response(resp)?.json::<Vec<Uuid>>()?);
        }
        Ok(whole)
    }

    /// The result of uploading what the server has already.
    fn is_there(&self, node: &NodeResponse, stored: FileMetadata, path: &Path) -> Result<UploadResult, DriveError> {
        let version = node_binding(node)?.version;
        if !self.whole_files(vec![node.id])?.contains(&node.id) {
            self.send_lost_pieces(node, version, &stored, path)?;
        }
        let chunk_count = u32::try_from(node.chunks.len()).unwrap_or(u32::MAX);
        Ok(UploadResult {
            node_id: node.id.to_string(),
            version,
            chunk_count,
            resumed_skipped_chunks: chunk_count,
            size_bytes: stored.size_bytes,
            blake3_hash: stored.blake3_hash,
            replaced: false,
        })
    }

    /// The server's disk lost pieces of a file that is still here.
    fn send_lost_pieces(
        &self,
        node: &NodeResponse,
        version: u64,
        stored: &FileMetadata,
        path: &Path,
    ) -> Result<(), DriveError> {
        let mut file = File::open(path)?;
        for chunk in &node.chunks {
            let there = self.head_blob(chunk.blob_id)?.and_then(|size| i64::try_from(size).ok());
            if there == Some(chunk.size_bytes) {
                continue;
            }
            let index = u32::try_from(chunk.chunk_index)
                .map_err(|_| DriveError::Integrity { message: "negative chunk index from server".to_string() })?;
            let mut plain = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
            file.seek(SeekFrom::Start(u64::from(index) * CHUNK_SIZE as u64))?;
            let filled = read_chunk_into(&mut file, &mut plain)?;
            let (key, version) = stored.piece_key(version, index);
            self.put_blob(chunk.blob_id, encrypt_chunk(key, node.id, index, version, &plain[..filled])?)?;
        }
        Ok(())
    }

    /// Encrypt, upload and commit a new file from `reader`.
    fn store_contents(
        &self,
        vault: &UnlockedVault,
        new: NewFile,
        mut reader: impl Read,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<UploadResult, DriveError> {
        let NewFile {
            node_id,
            version,
            parent_id: parsed_parent,
            name: file_name,
            mime_type: effective_mime,
            size_bytes: total,
            file_key,
            marks,
            taken_at,
            resume_digest,
        } = new;
        // Without the first piece there is nothing to go on from, so the others need no asking.
        let resuming = match &resume_digest {
            Some(digest) if total > 0 => self
                .head_blob(derive_resume_blob_id(&file_key, node_id, version, 0, digest))?
                .is_some(),
            _ => false,
        };
        let mut hasher = PieceHasher::default();
        let mut chunks = Vec::new();
        let mut next_index: u32 = 0;
        let mut total_plaintext_bytes: u64 = 0;
        let mut stored_bytes: u64 = 0;
        let mut skipped_chunks: u32 = 0;

        report(progress.as_ref(), 0, total)?;
        parallel::in_order(
            parallel::CHUNKS,
            || {
                let mut plaintext = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
                let filled = read_chunk_into(&mut reader, plaintext.as_mut_slice())?;
                if filled == 0 {
                    return Ok(None);
                }
                hasher.add(&plaintext[..filled]);
                total_plaintext_bytes += filled as u64;
                let index = next_index;
                next_index = index.checked_add(1).ok_or_else(|| DriveError::Integrity {
                    message: "chunk count exceeded u32::MAX".to_string(),
                })?;
                Ok(Some((index, plaintext, filled)))
            },
            |(index, plaintext, filled)| {
                let blob_id = match resume_digest.as_ref() {
                    Some(digest) => {
                        derive_resume_blob_id(&file_key, node_id, version, index, digest)
                    }
                    None => Uuid::new_v4(),
                };
                let existing = if resuming { self.head_blob(blob_id)? } else { None };
                let size_bytes = match existing {
                    Some(existing_len) => {
                        i64::try_from(existing_len).map_err(|_| DriveError::Integrity {
                            message: "existing blob size overflow".to_string(),
                        })?
                    }
                    None => {
                        let encrypted =
                            encrypt_chunk(&file_key, node_id, index, version, &plaintext[..filled])?;
                        let enc_len =
                            i64::try_from(encrypted.len()).map_err(|_| DriveError::Integrity {
                                message: "chunk size overflow".to_string(),
                            })?;
                        self.put_blob(blob_id, encrypted)?;
                        enc_len
                    }
                };
                let chunk = ChunkRefDto {
                    chunk_index: i32::try_from(index).map_err(|_| DriveError::Integrity {
                        message: "chunk index overflow".to_string(),
                    })?,
                    blob_id,
                    size_bytes,
                };
                Ok((chunk, filled as u64, existing.is_some()))
            },
            |(chunk, filled, skipped)| {
                chunks.push(chunk);
                stored_bytes += filled;
                skipped_chunks += u32::from(skipped);
                report(progress.as_ref(), stored_bytes, total)
            },
        )?;

        // Pieces that an earlier attempt sent are only taken over by the name that this gave them.
        if resume_digest.is_some_and(|digest| hasher.hash() != digest) {
            return Err(DriveError::InvalidArgument {
                message: "the file was changed while it was being uploaded; try again".to_string(),
            });
        }
        let blake3_hash = hasher.hash().to_hex().to_string();
        let taken_at = marks.date(taken_at, &file_name);
        let metadata = FileMetadata {
            name: file_name,
            size_bytes: total_plaintext_bytes,
            mime_type: effective_mime,
            file_key,
            blake3_hash: blake3_hash.clone(),
            content_version: None,
            starred: marks.starred,
            taken_at,
            albums: marks.albums,
            dated_by_owner: marks.dated_by_owner,
            other: marks.other,
            earlier: Vec::new(),
            piece_hashes: hasher.finish(),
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
        let resp = self.with_auth_for(vault, self.http.post(&url)).json(&req).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        // Another device can have sent the same contents at the same moment, which the server takes for this
        // very file. That is so only if it also has the same name.
        if stored.encrypted_meta_b64 != req.encrypted_meta_b64
            && open_verified_file_metadata(vault, &stored)?.name != metadata.name
        {
            return Err(DriveError::Server {
                status: 409,
                message: "another device stored the same contents under another name".to_string(),
            });
        }
        self.note_stored(vault, node_id, version);

        Ok(UploadResult {
            node_id: stored.id.to_string(),
            version,
            chunk_count: u32::try_from(stored.chunks.len()).unwrap_or(u32::MAX),
            resumed_skipped_chunks: skipped_chunks,
            size_bytes: total_plaintext_bytes,
            blake3_hash,
            replaced: version > 1,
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

    /// The BLAKE3 hash of a file's contents, from its authenticated details. Tells whether two
    /// files are the same without downloading them.
    pub fn content_hash(&self, node_id: String) -> Result<String, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        let node: NodeResponse = check_response(resp)?.json()?;
        if node.is_dir {
            return Err(DriveError::InvalidArgument {
                message: format!("node {parsed_id} is a directory, not a file"),
            });
        }
        Ok(open_verified_file_metadata(&vault, &node)?.blake3_hash)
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

            report(progress.as_ref(), 0, metadata.size_bytes)?;
            let mut chunks = node.chunks.iter().enumerate();
            parallel::in_order(
                parallel::CHUNKS,
                || {
                    let Some((expected_idx, chunk)) = chunks.next() else {
                        return Ok(None);
                    };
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
                    Ok(Some((chunk_index, chunk.blob_id)))
                },
                |(chunk_index, blob_id)| {
                    let encrypted = self.get_blob(blob_id)?;
                    Ok(Zeroizing::new(metadata.open_piece(
                        node.id,
                        version,
                        chunk_index,
                        &encrypted,
                    )?))
                },
                |plaintext| {
                    hasher.update(&plaintext);
                    writer.write_all(&plaintext)?;
                    total_written += plaintext.len() as u64;
                    report(progress.as_ref(), total_written, metadata.size_bytes)
                },
            )?;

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

            // Replaces an existing file in one step, also on Windows.
            fs::rename(&tmp_path, dest)?;
            Ok(())
        })();

        if download_res.is_err() {
            let _ = fs::remove_file(&tmp_path);
        }

        download_res
    }

    // The apps check a fingerprint of this that includes its description: changing one needs new bindings.
    // Only the first call reads everything; later ones ask what changed since.
    /// Fetch all non-deleted nodes from `GET /api/v1/nodes` and decrypt their metadata locally.
    pub fn list_nodes(&self) -> Result<Vec<NodeSummary>, DriveError> {
        self.list_known()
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
        let changes: ChangesResponse =
            self.with_newest_key(|| Ok(check_response(self.with_auth(self.http.get(&url)).send()?)?.json()?))?;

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
        // First, as it goes on by itself if the keys were replaced.
        self.list_known()?;
        let vault = self.fetch_and_unlock_vault()?;
        let trash: Vec<TrashItemDto> = self.get_json("trash")?;
        // For the paths, from the list that is kept: to read the whole drive and open every name in it for
        // each look at the trash took long with many files.
        let folders = self.folders()?;
        let opened: HashMap<Uuid, (Option<Uuid>, Details)> = trash
            .iter()
            .map(|item| (item.id, (item.parent_id, list_entry(&vault, &item.to_node()))))
            .collect();

        Ok(trash
            .into_iter()
            .map(|item| {
                let (_, Details { name, size_bytes, mime_type, .. }) = &opened[&item.id];
                TrashItem {
                    node_id: item.id.to_string(),
                    parent_id: item.parent_id.map(|id| id.to_string()),
                    is_dir: item.is_dir,
                    name: name.clone(),
                    path: resolve_display_path(item.id, |id| {
                        let in_trash = opened.get(&id).map(|(parent, details)| (*parent, details.name.as_str()));
                        in_trash.or_else(|| folders.get(&id).map(|(parent, name)| (*parent, name.as_str())))
                    }),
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
        self.refuse_older_copy(None)?;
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
        self.refuse_older_copy(None)?;
        let url = format!("{}/api/v1/trash/{parsed_id}", self.base_url);
        let resp = self
            .with_auth(self.http.delete(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let result: PurgeResponseDto = check_response(resp)?.json()?;
        Ok(result.purged)
    }

    /// Permanently delete everything in the trash. Returns how many items were deleted. A folder that still
    /// contains items that are not in the trash stays there.
    pub fn empty_trash(&self) -> Result<u64, DriveError> {
        self.refuse_older_copy(None)?;
        let url = format!("{}/api/v1/trash", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).timeout(NODE_REQUEST_TIMEOUT).send()?;
        if resp.status() != StatusCode::METHOD_NOT_ALLOWED {
            return Ok(check_response(resp)?.json::<PurgeResponseDto>()?.purged);
        }
        // An older server, which deletes one item with what is below it at a time.
        let trash: Vec<TrashItemDto> = self.get_json("trash")?;
        let ids: HashSet<Uuid> = trash.iter().map(|item| item.id).collect();
        let mut purged = 0;
        for item in trash.iter().filter(|item| item.parent_id.is_none_or(|parent| !ids.contains(&parent))) {
            match self.delete_forever(item.id.to_string()) {
                Ok(count) => purged += count,
                // Something in it is not in the trash, or another device was faster.
                Err(DriveError::Server { status: 409, .. } | DriveError::NotFound { .. }) => {}
                Err(other) => return Err(other),
            }
        }
        Ok(purged)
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
                let Details { name, size_bytes, mime_type, .. } =
                    list_entry(&vault, &v.to_node(parsed_id));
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
        self.refuse_older_copy(Some(&current))?;
        if current.deleted_at.is_some() {
            return Err(DriveError::InvalidArgument {
                message: "this file is in the trash; restore it first".to_string(),
            });
        }
        let old: NodeResponse = self.get_json(&format!("nodes/{parsed_id}/versions/{version}"))?;
        let req = seal_restored_version(&vault, parsed_id, &current, version, old)?;

        let url = format!("{}/api/v1/nodes", self.base_url);
        let resp = self
            .with_auth_for(&vault, self.http.post(&url))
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
        self.note_stored(&vault, parsed_id, u64::try_from(stored.version).unwrap_or(0));
        u64::try_from(stored.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })
    }

    /// Move a node to the trash via `DELETE /api/v1/nodes/{node_id}`.
    pub fn delete_node(&self, node_id: String) -> Result<(), DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        self.refuse_older_copy(None)?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.delete(&url)).send()?;
        check_response(resp)?;
        Ok(())
    }

    /// Move an item to the trash with everything in it. [`Self::delete_node`] moves a folder alone,
    /// which leaves its contents without a place.
    pub fn trash_with_contents(&self, node_id: String) -> Result<(), DriveError> {
        let id = parse_uuid(&node_id, "node_id")?;
        let nodes = self.list_known()?;
        let mut inside: HashMap<&str, Vec<&str>> = HashMap::new();
        for node in &nodes {
            if let Some(parent) = &node.parent_id {
                inside.entry(parent).or_default().push(&node.node_id);
            }
        }
        let id = id.to_string();
        let (mut all, mut seen) = (vec![id.as_str()], HashSet::from([id.as_str()]));
        let mut at = 0;
        while let Some(parent) = all.get(at) {
            let more = inside.get(parent).into_iter().flatten().copied();
            all.extend(more.filter(|node| seen.insert(node)));
            at += 1;
        }
        // The innermost first, so that stopping halfway leaves nothing without its folder.
        for (at, node) in all.iter().enumerate().rev() {
            let url = format!("{}/api/v1/nodes/{node}", self.base_url);
            match check_response(self.with_auth(self.http.delete(&url)).send()?) {
                // Another device was faster.
                Err(DriveError::NotFound { .. }) if at > 0 => {}
                done => drop(done?),
            }
        }
        Ok(())
    }

    /// Create an encrypted directory at `parent_id`, or return the one already there.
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
        self.with_newest_key(|| self.make_new_folder(name.clone(), parsed_parent))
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
        self.with_newest_key(|| self.rename_to(parsed_id, new_name.clone(), parsed_parent))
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
        self.refuse_older_copy(Some(&node))?;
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
                            let (file, version) = self.with_one_key(&vault, child, file, version)?;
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
            return Ok(self.made_link(&vault, parsed_id, created, sealed.link_key, password));
        }
        let version = u64::try_from(node.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })?;
        let metadata = open_verified_file_metadata(&vault, &node)?;
        let (metadata, version) = self.with_one_key(&vault, &node, metadata, version)?;
        let sealed = drive_core::seal_share_with_password(&metadata, version, password)?;
        let created = self.create_share_record(parsed_id, sealed.encrypted_payload_b64, expires_at)?;
        Ok(self.made_link(&vault, parsed_id, created, sealed.link_key, password))
    }

    /// The link to hand out, after keeping it for its owner too.
    fn made_link(
        &self,
        vault: &UnlockedVault,
        node_id: Uuid,
        created: crate::shares::ShareCreateResponseDto,
        fragment: String,
        password: Option<&str>,
    ) -> ShareResult {
        let url = self.link(created.id, &fragment);
        // As `seal_share_with_password` sees it: an empty password is none.
        let secret = LinkSecret { fragment, password: password.is_some_and(|password| !password.is_empty()) };
        self.keep_link(&vault.master_key, created.id, node_id, &secret);
        ShareResult { share_id: created.id.to_string(), url, expires_at: created.expires_at }
    }

    /// For a link. A file that was changed in part still has the keys of its earlier contents, for the pieces
    /// that stayed the same. A link would hand those out too, so all of it is stored anew with one key.
    fn with_one_key(
        &self,
        vault: &UnlockedVault,
        node: &NodeResponse,
        metadata: FileMetadata,
        version: u64,
    ) -> Result<(FileMetadata, u64), DriveError> {
        if metadata.earlier.is_empty() || metadata.size_bytes > MOST_TO_STORE_ANEW {
            return Ok((metadata, version));
        }
        let new = NewFile {
            node_id: node.id,
            version: version + 1,
            parent_id: node.parent_id,
            name: metadata.name.clone(),
            mime_type: metadata.mime_type.clone(),
            size_bytes: metadata.size_bytes,
            file_key: generate_key(),
            marks: metadata.marks(),
            taken_at: metadata.taken_at,
            resume_digest: None,
        };
        let contents = reader::Contents::new(self, node, &metadata, version);
        self.store_contents(vault, new, contents, None)?;
        let now: NodeResponse = self.get_json(&format!("nodes/{}", node.id))?;
        Ok((open_verified_file_metadata(vault, &now)?, version + 1))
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

    fn make_new_folder(&self, name: String, parsed_parent: Option<Uuid>) -> Result<String, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let claim = self.names.claim(names::Place {
            parent: parsed_parent,
            is_dir: true,
            name: name.clone(),
        });
        if let Some(folder) = self.stored_at(&vault, &claim)? {
            return Ok(folder.id.to_string());
        }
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
            .with_auth_for(&vault, self.http.post(&url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        Ok(stored.id.to_string())
    }

    fn rename_to(&self, parsed_id: Uuid, new_name: String, parsed_parent: Option<Uuid>) -> Result<(), DriveError> {
        // A later upload would replace either of the two.
        let (id, parent, wanted) =
            (parsed_id.to_string(), parsed_parent.map(|id| id.to_string()), move_node::name_key(&new_name));
        if self.list_known()?.iter().any(|node| {
            node.node_id != id && node.parent_id == parent && move_node::name_key(&node.name) == wanted
        }) {
            return Err(DriveError::InvalidArgument {
                message: "an item with that name already exists in this folder".to_string(),
            });
        }
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).send()?;
        let current: NodeResponse = check_response(resp)?.json()?;
        self.refuse_older_copy(Some(&current))?;
        if current.deleted_at.is_some() {
            return Err(DriveError::InvalidArgument {
                message: "this item is in the trash; restore it first".to_string(),
            });
        }
        let binding = node_binding(&current)?;
        let new_version = current
            .version
            .checked_add(1)
            .and_then(|v| u64::try_from(v).ok())
            .ok_or_else(|| DriveError::Integrity {
                message: "negative or overflowing node version".to_string(),
            })?;
        let raw = decode_b64(&current.encrypted_meta_b64)?;
        let held_by = vault.keys_for(&binding, &raw);
        let verified = match verify_metadata(&held_by.master_key, &binding, &raw)? {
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
                let kp = held_by.pq_keypair.as_ref().ok_or_else(|| DriveError::Integrity {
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
                    &held_by.master_key,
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
                held_by,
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
            .with_auth_for(&vault, self.http.post(&commit_url))
            .json(&req)
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let stored: NodeResponse = check_response(resp)?.json()?;
        // Another device can store the same version at the same moment.
        if stored.encrypted_meta_b64 != req.encrypted_meta_b64 {
            return Err(DriveError::Server {
                status: StatusCode::CONFLICT.as_u16(),
                message: "this item was just changed elsewhere; try again".to_string(),
            });
        }
        Ok(())
    }

    fn with_auth(&self, builder: RequestBuilder) -> Asked<'_> {
        self.ask_with(builder, self.folder.as_ref().map(Inside::newest_key))
    }

    /// For storing something that is sealed with the keys of `vault`, which may not be the newest any more. The
    /// server then refuses it.
    fn with_auth_for(&self, vault: &UnlockedVault, builder: RequestBuilder) -> Asked<'_> {
        self.ask_with(builder, vault.folder_key)
    }

    fn ask_with(&self, builder: RequestBuilder, key: Option<i64>) -> Asked<'_> {
        let builder = match self.api_token.as_deref() {
            Some(token) => builder.bearer_auth(token),
            None => builder,
        };
        let builder = match (&self.folder, key) {
            (Some(folder), Some(key)) => builder
                .header(shared_folders::FOLDER_HEADER, folder.id.to_string())
                .header(shared_folders::KEY_HEADER, key.to_string()),
            _ => builder,
        };
        Asked { builder, folder: self.folder.as_ref() }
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
    /// Resume IDs depend only on content and version, so there may be a node already. If it is deleted, or has
    /// got other contents since, derive the next deterministic ID, so the re-upload is resumable too.
    fn plan_resume(&self, vault: &UnlockedVault, digest: &[u8; 32], version: u64) -> Result<Plan, DriveError> {
        let mut session: Option<String> = None;
        loop {
            let (node_id, file_key) =
                derive_resume_plan(&vault.master_key, digest, version, session.as_deref());
            let Some(node) = self.find_node(node_id)? else {
                return Ok(Plan::New(node_id, file_key));
            };
            if let Some(deleted_at) = node.deleted_at {
                session = Some(session_after_delete(session.as_deref(), deleted_at));
                continue;
            }
            if !decrypt_node_summary(vault, &node)?.1 {
                return Err(DriveError::Integrity {
                    message: "this content is stored without authenticated details, probably by \
                              an older version; turn resume off to store a verified copy, then \
                              delete the [UNVERIFIED] one"
                        .to_string(),
                });
            }
            let stored = open_verified_file_metadata(vault, &node)?;
            if stored.blake3_hash == blake3::Hash::from(*digest).to_hex().as_str() {
                return Ok(Plan::There(Box::new((node, stored))));
            }
            session = Some(format!("{}|after-change", session.unwrap_or_default()));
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
            .timeout(BLOB_REQUEST_TIMEOUT)
            .body(ciphertext)
            .send()?;
        check_response(resp)?;
        Ok(())
    }

    fn get_blob(&self, blob_id: Uuid) -> Result<Vec<u8>, DriveError> {
        let url = format!("{}/api/v1/blobs/{blob_id}", self.base_url);
        let resp = self.with_auth(self.http.get(&url)).timeout(BLOB_REQUEST_TIMEOUT).send()?;
        Ok(check_response(resp)?.bytes()?.into())
    }

    fn fetch_and_unlock_vault(&self) -> Result<Arc<UnlockedVault>, DriveError> {
        if let Some(folder) = &self.folder
            && folder.was_replaced()
        {
            self.open_again(folder)?;
        }
        if let Ok(guard) = self.vault_cache.lock()
            && let Some(cached) = guard.as_ref()
        {
            return Ok(Arc::clone(cached));
        }

        let newest = self.folder.as_ref().map(Inside::newest);
        let record = self
            .get_keystore_raw()?
            .ok_or_else(|| DriveError::NotFound {
                message: "keystore not initialized on server; create an account or initialize the keystore first".to_string(),
            })?;

        let unlocked = Arc::new(match (&newest, &self.auth_mode) {
            (Some((key, number)), _) => {
                UnlockedVault { folder_key: Some(*number), ..unlock_vault_with_kek(&record, key)? }
            }
            (None, VaultAuthMode::LegacyPassword(pw)) => unlock_vault_legacy(&record, pw.as_str())?,
            (None, VaultAuthMode::SessionKek(kek)) => unlock_vault_with_kek(&record, kek)?,
        });

        if let Ok(mut guard) = self.vault_cache.lock()
            && self.is_newest(&unlocked)
        {
            *guard = Some(Arc::clone(&unlocked));
        }
        Ok(unlocked)
    }
}

fn validate_server_url(server_url: &str) -> Result<ValidatedServerUrl, DriveError> {
    drive_core::validate_server_url(server_url)
        .map_err(|err| DriveError::InvalidArgument {
            message: err.to_string(),
        })
}

/// A username such as "admin", or an email address.
fn validate_email(email: &str) -> Result<String, DriveError> {
    let normalized = email.trim().to_ascii_lowercase();
    if normalized.len() < 3 || normalized.len() > 254 || normalized.contains(char::is_whitespace) {
        return Err(DriveError::InvalidArgument {
            message: "enter your username or email address".to_string(),
        });
    }
    Ok(normalized)
}

fn unlock_vault_legacy(record: &KeyStoreDto, password: &str) -> Result<UnlockedVault, DriveError> {
    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| DriveError::Integrity {
        message: format!("keystore salt must be {SALT_LEN} bytes"),
    })?;
    unlock_vault_with_kek(record, &derive_kek(password, &salt)?)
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

fn decrypt_node_file_metadata(
    vault: &VaultKeys,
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
    let vault = vault.keys_for(&binding, &raw);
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
    let vault = vault.keys_for(&binding, &raw);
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

/// What lists show of an item.
struct Details {
    name: String,
    size_bytes: u64,
    mime_type: String,
    taken_at: Option<i64>,
    marks: Marks,
    /// The hash of a file's contents, if they are proven to be the owner's.
    content: Option<[u8; 32]>,
    /// For the small picture of a photo or video.
    preview_key: Option<PreviewKey>,
}

impl Details {
    fn content_id(&self) -> String {
        let mut digits = self.content.map(|hash| blake3::Hash::from(hash).to_hex().to_string());
        digits.iter_mut().for_each(|digits| digits.truncate(32));
        digits.unwrap_or_default()
    }

    fn dated_at(&self) -> Option<i64> {
        gallery::dated(self.taken_at, &self.name, &self.mime_type)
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
            .filter(|_| gallery::is_media(&mime_type))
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
fn list_entry(vault: &UnlockedVault, node: &NodeResponse) -> Details {
    shown_entry(node.id, decrypt_node_summary(vault, node))
}

/// What to show for the result of [`decrypt_node_summary`].
fn shown_entry(node_id: Uuid, opened: Result<(Details, bool), DriveError>) -> Details {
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
fn decrypt_node_summary(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<(Details, bool), DriveError> {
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
            .ok_or_else(|| DriveError::Integrity {
                message: "node metadata is PQ-sealed, but keystore has no PQ secret key"
                    .to_string(),
            })?;
        decrypt_node_metadata_pq(&kp.secret, node.id, version, kind, raw_meta)?
    } else {
        decrypt_node_metadata(&vault.master_key, node.id, version, kind, raw_meta)?
    };

    Ok((node_meta.into(), verified))
}

/// `item` gives the folder and the name of an item.
fn resolve_display_path<'a>(
    node_id: Uuid,
    item: impl Fn(Uuid) -> Option<(Option<Uuid>, &'a str)>,
) -> String {
    let mut parts = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }
        let Some((parent_id, name)) = item(id) else {
            break;
        };
        parts.push(name);
        current = parent_id;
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

/// Where contents go, or already are.
enum Plan {
    New(Uuid, SecretKey),
    There(Box<(NodeResponse, FileMetadata)>),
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
    // Two downloads to the same place must not write into each other.
    os.push(format!(".{}.tmp", Uuid::new_v4().simple()));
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
            } else if trimmed.starts_with('<') || trimmed.len() > 500 {
                // A web page, so probably another kind of server or a proxy in front of this one.
                format!(
                    "this address did not answer like an OpsDesk Drive server (HTTP {})",
                    status.as_u16()
                )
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
            wrapped_older_keys_b64: None,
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
                if message.contains("would not be encrypted")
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

        // Plain HTTP only for a server on this very computer.
        for url in [
            "http://localhost:8080/",
            "http://127.0.0.1:8080",
            "http://[::1]:8080",
        ] {
            let client = DriveClient::new(url.into(), None, "strong-pw".into()).unwrap();
            assert!(client.base_url.starts_with("http://"));
        }
        for url in ["http://192.168.1.10:8080", "http://10.1.2.3"] {
            assert!(DriveClient::new(url.into(), None, "strong-pw".into()).is_err());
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
        let page = map_http_error(StatusCode::METHOD_NOT_ALLOWED, "<!doctype html><p>Hello");
        assert!(page.to_string().contains("did not answer like an OpsDesk Drive server"));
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
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let aad = node_metadata_aad(id, 1, NodeKind::File.as_u8());
        NodeResponse {
            id,
            parent_id: None,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&encrypt_metadata_pq(public, &metadata, &aad).unwrap()),
            version: 1,
            chunks: Vec::new(),
            created_at: None,
            contents_at: None,
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn metadata_forged_with_the_public_key_is_never_trusted() {
        let pq_keypair = generate_pq_keypair();
        let mut node = forged_node(&pq_keypair.public);
        let vault = UnlockedVault {
            folder_key: None,
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(pq_keypair),
            },
            older: Vec::new(),
        };

        // Listed, but flagged; never downloaded.
        assert!(!decrypt_node_summary(&vault, &node).unwrap().1);
        assert!(matches!(
            open_verified_file_metadata(&vault, &node),
            Err(DriveError::Integrity { .. })
        ));

        // The same bytes tagged with the master key are accepted, but only in the same folder.
        let sealed = decode_b64(&node.encrypted_meta_b64).unwrap();
        let binding = node_binding(&node).unwrap();
        node.encrypted_meta_b64 =
            encode_b64(&authenticate_metadata(&vault.master_key, &binding, &sealed));
        assert!(decrypt_node_summary(&vault, &node).unwrap().1);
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
            folder_key: None,
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(pq_keypair),
            },
            older: Vec::new(),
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
            let Details { name, size_bytes: size, .. } = list_entry(&vault, &bad);
            assert_eq!((name, size), (format!("[UNREADABLE] {}", bad.id), 0));
        }
    }
}
