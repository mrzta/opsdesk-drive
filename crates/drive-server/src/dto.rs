use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Default post-quantum hybrid cipher suite recorded on key store records.
pub const DEFAULT_PQ_CIPHER_SUITE: &str = "ML-KEM-1024+X25519+SHA3-256+AES-256-GCM";

fn default_cipher_suite() -> String {
    DEFAULT_PQ_CIPHER_SUITE.to_string()
}

fn default_version() -> i64 {
    1
}

/// Encrypted key bundle stored under `/api/v1/keystore/{id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyStoreDto {
    #[serde(default = "default_cipher_suite")]
    pub cipher_suite: String,
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pq_public_key_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
    /// Keys that were replaced by these, sealed under the master key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_older_keys_b64: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<i64>,
}

/// Body of `PUT /api/v1/keystore/{id}`.
#[derive(Debug, Deserialize)]
pub struct PutKeyStoreRequest {
    #[serde(flatten)]
    pub keys: KeyStoreDto,
    /// Proves the password when a signed-in device replaces keys that are already there.
    #[serde(default)]
    pub auth_key_b64: Option<String>,
}

/// Ordered chunk reference associated with a file node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChunkRefDto {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

/// Request payload for `POST /api/v1/nodes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommitNodeRequest {
    pub id: Uuid,
    #[serde(default)]
    pub parent_id: Option<Uuid>,
    #[serde(default)]
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    #[serde(default = "default_version")]
    pub version: i64,
    #[serde(default)]
    pub chunks: Vec<ChunkRefDto>,
}

/// Response payload for `POST /api/v1/nodes` and `GET /api/v1/nodes/{node_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeResponse {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    pub chunks: Vec<ChunkRefDto>,
    /// When the item came into the drive, in lists and answers about one item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<i64>,
    /// When the contents last changed, while `updated_at` also counts a new name, star or album.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contents_at: Option<i64>,
    pub updated_at: i64,
    pub deleted_at: Option<i64>,
}

/// Entry of `GET /api/v1/trash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItemDto {
    pub id: Uuid,
    pub parent_id: Option<Uuid>,
    pub is_dir: bool,
    pub encrypted_meta_b64: String,
    pub version: i64,
    pub deleted_at: i64,
    /// When the item may be deleted for good.
    pub expires_at: i64,
}

/// Response payload for `POST /api/v1/trash/{node_id}/restore`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestoreResponse {
    pub restored: Vec<Uuid>,
    /// Items below the requested one left in the trash because their contents are gone.
    pub incomplete: Vec<Uuid>,
}

/// Response payload for `DELETE /api/v1/trash/{node_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PurgeResponse {
    pub purged: u64,
}

/// Entry of `GET /api/v1/nodes/{node_id}/versions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NodeVersionDto {
    pub version: i64,
    pub parent_id: Option<Uuid>,
    pub encrypted_meta_b64: String,
    pub created_at: i64,
    pub replaced_at: i64,
    /// When the version may be deleted for good.
    pub expires_at: i64,
}

/// A kept version of any file.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeptVersionDto {
    pub node_id: Uuid,
    pub version: i64,
    pub parent_id: Option<Uuid>,
    pub encrypted_meta_b64: String,
}

/// Single event entry returned by `GET /api/v1/sync/changes`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEventDto {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: String,
    pub created_at: i64,
}

/// Response payload for `GET /api/v1/sync/changes?since=<seq_id>&limit=<n>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangesResponse {
    pub events: Vec<SyncEventDto>,
    pub latest_seq: i64,
    /// Another one than before says that the server was filled from a backup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub history_id: Option<Uuid>,
}

/// Response payload for `PUT /api/v1/blobs/{blob_id}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BlobUploadResponse {
    pub blob_id: Uuid,
    pub size_bytes: u64,
}

/// Response payload for `GET /api/v1/usage`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsageResponse {
    pub used_bytes: u64,
    pub reclaimable_bytes: u64,
    pub file_count: u64,
    pub folder_count: u64,
    pub free_bytes: u64,
    /// Whether the server copies everything to another disk once a day.
    pub backups_on: bool,
    /// Unix time in milliseconds of the newest finished backup.
    pub last_backup_at: Option<i64>,
    /// The release that install.sh installed, if it did.
    pub server_version: Option<String>,
    /// Whether a newer one is installed without anybody doing something. Only the admin is told.
    #[serde(default)]
    pub updates_itself: bool,
    /// Whether this is the drive of the one who manages the server.
    pub is_admin: bool,
    /// The most that this drive may hold, if the admin set a limit.
    pub limit_bytes: Option<u64>,
    /// What the owner of the server should hear of, one plain line each. Not for anybody else.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub warnings: Option<Vec<crate::warnings::Warning>>,
}

/// Response payload for `GET /api/v1/auth/status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthStatusResponse {
    pub has_users: bool,
    pub has_keystore: bool,
    /// The account is still to be made, with the starting password that the setup showed.
    #[serde(default)]
    pub needs_admin_login: bool,
}

/// Request payload for `POST /api/v1/auth/admin-login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AdminLoginRequest {
    pub starting_password: String,
}

/// Request payload for `POST /api/v1/auth/register`.
/// `account_id` is a client-computed blind 64-hex-char hash so the server never sees an email.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegisterRequest {
    pub account_id: String,
    pub salt_b64: String,
    pub auth_key_b64: String,
    pub keystore: KeyStoreDto,
    /// The one that the setup of the server showed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub starting_password: Option<String>,
    /// The page in the browser makes the recovery key together with the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recovery: Option<RecoveryBundleDto>,
}

/// The vault's keys wrapped under a recovery key, and what shows later that somebody has that key.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecoveryBundleDto {
    pub recovery_proof_b64: String,
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
}

/// Request payload for `POST /api/v1/auth/challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeRequest {
    pub account_id: String,
}

/// Response payload for `POST /api/v1/auth/challenge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChallengeResponse {
    pub salt_b64: String,
}

/// Request payload for `POST /api/v1/auth/login`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LoginRequest {
    pub account_id: String,
    pub auth_key_b64: String,
}

fn is_false(value: &bool) -> bool {
    !*value
}

/// Response payload for `POST /api/v1/auth/register`, `POST /api/v1/auth/login` and the recovery
/// and two-step flows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthResponse {
    pub session_token: String,
    pub expires_at: i64,
    pub keystore: KeyStoreDto,
    /// Set when a recovery-key password reset turned off two-step sign-in.
    #[serde(default, skip_serializing_if = "is_false")]
    pub two_step_disabled: bool,
    /// Plain-language account of what a recovery changed, when there is something to say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notice: Option<String>,
}

/// What the password step of `POST /api/v1/auth/login` returns. Accounts without two-step sign-in
/// keep the original response shape.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum LoginResponse {
    Session(AuthResponse),
    TwoStepRequired(TwoStepChallengeResponse),
}

/// Returned by `POST /api/v1/auth/login` when a code is needed before a session is issued.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TwoStepChallengeResponse {
    pub two_step_required: bool,
    pub challenge_token: String,
    pub challenge_expires_at: i64,
}

/// The vault's keys wrapped under a new password, plus what signs in with that password.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RewrappedVault {
    pub salt_b64: String,
    pub auth_key_b64: String,
    pub master_key_salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
}

/// Request payload for `PUT /api/v1/auth/recovery-key`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetRecoveryKeyRequest {
    pub auth_key_b64: String,
    #[serde(flatten)]
    pub bundle: RecoveryBundleDto,
}

/// Request payload for `POST /api/v1/auth/recovery/start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryStartRequest {
    pub account_id: String,
    pub recovery_proof_b64: String,
}

/// Response payload for `POST /api/v1/auth/recovery/start`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryBundleResponse {
    pub salt_b64: String,
    pub wrapped_master_key_b64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wrapped_pq_secret_key_b64: Option<String>,
    /// Whether this recovery will turn two-step sign-in off.
    pub two_step_enabled: bool,
    /// Plain-language account of what the recovery is about to do.
    pub notice: String,
}

/// Request payload for `POST /api/v1/auth/recovery/finish`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RecoveryFinishRequest {
    pub account_id: String,
    pub recovery_proof_b64: String,
    pub vault: RewrappedVault,
}

/// Request payload for `POST /api/v1/auth/password`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangePasswordRequest {
    pub current_auth_key_b64: String,
    pub vault: RewrappedVault,
}

/// Request payload for `POST /api/v1/auth/new-keys`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReplaceKeysRequest {
    pub current_auth_key_b64: String,
    pub vault: RewrappedVault,
    pub cipher_suite: String,
    pub pq_public_key_b64: String,
    pub wrapped_older_keys_b64: String,
    /// The newest change that the list with the older keys covers.
    pub seen_change: i64,
}

/// Request payload for `POST /api/v1/auth/delete-account`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeleteAccountRequest {
    /// Proves the current password.
    pub auth_key_b64: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateShareRequest {
    pub node_id: Uuid,
    pub encrypted_payload_b64: String,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareResponse {
    pub id: Uuid,
    pub expires_at: Option<i64>,
}
