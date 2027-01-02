//! Encrypted access to the drive server: everything is encrypted and checked on this side.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Cursor, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use drive_core::{
    freshness::{self, Freshness, FreshnessError}, key_mark,
    seal_link_secret, seal_share, LinkSecret,
    authenticate_metadata, decode_b64, decrypt_bytes_with_aad, decrypt_chunk, decrypt_metadata, decrypt_metadata_pq,
    decrypt_node_metadata, decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64,
    encrypt_bytes_with_aad, encrypt_chunk, encrypt_metadata, encrypt_metadata_pq, encrypt_node_metadata,
    encrypt_node_metadata_pq, generate_key, mime_type_of, node_metadata_aad, older_keys_for, open_folder_key, open_folder_name, open_older_keys, read_chunk_into, taken_at, Marks, PieceHasher,
    unwrap_master_key_with_kek, validate_server_url, vault_fingerprint, verify_metadata, CoreError,
    DirectoryMetadata, EarlierPieces, EncryptedMasterKey, FileMetadata, NodeBinding, NodeKind, NodeMetadata,
    PqKeyPair, PqPublicKey, SealedMetadata, SecretKey, OlderKeys, CHUNK_SIZE, KEY_LEN, NONCE_LEN,
    PQ_ENVELOPE_MAGIC,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::{HeaderMap, HeaderName, HeaderValue},
    StatusCode,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    settings::Settings,
    transfer::{Limits, map_parallel, map_parallel_each, send_with_retry, window},
};

/// Larger ones keep the keys that they have. Somebody waits for the link.
const MOST_TO_STORE_ANEW: u64 = 256 * 1024 * 1024;
const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The server answers a wait within 25 seconds.
const WAIT_REQUEST_TIMEOUT: Duration = Duration::from_secs(40);
/// Unfinished uploads are forgotten after a day without progress.
const RESUME_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// A file that did not change for this long is sent whole once more when it does.
const PIECES_TTL: Duration = Duration::from_secs(365 * 24 * 60 * 60);

#[derive(Deserialize)]
struct KeyStoreDto {
    salt_b64: String,
    wrapped_master_key_b64: String,
    pq_public_key_b64: Option<String>,
    wrapped_pq_secret_key_b64: Option<String>,
    wrapped_older_keys_b64: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChunkRef {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

/// What a local file looked like when an upload started.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub size: u64,
    pub modified: u64,
}

/// What a line of a journal is, authenticated with it.
const HEADER_RECORD: &[u8] = b"opsdesk-resume-header";
const CHUNK_RECORD: &[u8] = b"opsdesk-resume-chunk";

#[derive(Serialize, Deserialize)]
struct ResumeHeader {
    node_id: Uuid,
    version: u64,
    file_key_b64: Zeroizing<String>,
    stamp: FileStamp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeChunk {
    index: u32,
    blob_id: Uuid,
    hash: String,
    nonce_b64: String,
    size_bytes: i64,
}

impl ResumeChunk {
    fn chunk_ref(&self) -> Result<ChunkRef> {
        Ok(ChunkRef {
            chunk_index: i32::try_from(self.index)?,
            blob_id: self.blob_id,
            size_bytes: self.size_bytes,
        })
    }
}

struct LoadedResume {
    node_id: Uuid,
    file_key: SecretKey,
    chunks: HashMap<u32, ResumeChunk>,
    reserved: HashSet<[u8; NONCE_LEN]>,
    needs_newline: bool,
}

struct ActiveJournal {
    file: File,
    /// All nonces used with this upload's file key, including ones from replaced records.
    reserved: HashSet<[u8; NONCE_LEN]>,
}

impl ActiveJournal {
    fn append(&mut self, state_key: &SecretKey, record: &ResumeChunk) -> Result<()> {
        self.file.write_all(&seal_line(state_key, CHUNK_RECORD, record)?)?;
        self.file.flush()?;
        Ok(())
    }
}

enum BatchItem {
    /// The server still has it, from the contents before.
    Kept(ChunkRef),
    Resume {
        index: u32,
        hash: String,
        record: ResumeChunk,
        plain: Zeroizing<Vec<u8>>,
    },
    Fresh {
        sealed: Vec<u8>,
        record: ResumeChunk,
    },
}

/// One small file for [`Vault::put_files`]. `unchanged` is asked once its data is sent and before
/// it is committed; if it says no, nothing is saved.
pub struct BatchUpload<F> {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub version: u64,
    pub name: String,
    pub marks: Marks,
    pub contents: Zeroizing<Vec<u8>>,
    pub unchanged: F,
}

struct PreparedUpload {
    id: Uuid,
    parent: Option<Uuid>,
    version: u64,
    name: String,
    marks: Marks,
    file_key: SecretKey,
    hash: String,
    size_bytes: u64,
    taken_at: Option<i64>,
    chunks: Vec<ChunkRef>,
}

struct BlobUpload {
    file: usize,
    blob_id: Uuid,
    sealed: Vec<u8>,
}

#[derive(Serialize)]
struct CommitRequest<'a> {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: &'a [ChunkRef],
}

#[derive(Deserialize)]
struct NodeDto {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta_b64: String,
    version: i64,
    chunks: Vec<ChunkRef>,
    /// When the contents changed, while `updated_at` also counts a star or an album. Not from older servers.
    #[serde(default)]
    contents_at: Option<i64>,
    updated_at: i64,
    deleted_at: Option<i64>,
}

#[derive(Deserialize)]
struct ChangesDto {
    latest_seq: i64,
    #[serde(default)]
    history_id: Option<Uuid>,
}

/// A file or folder stored on the server, with its details decrypted and authenticated.
#[derive(Debug, Clone)]
pub struct Node {
    pub id: Uuid,
    pub parent: Option<Uuid>,
    pub name: String,
    pub version: u64,
    /// Seconds since 1970.
    pub updated_at: i64,
    /// `None` for folders.
    file: Option<FileMetadata>,
    /// Kept for folders so moving one does not lose its star.
    pub(crate) starred: bool,
    chunks: Vec<ChunkRef>,
}

impl Node {
    /// What the owner said about it, to keep when it is stored again.
    pub fn marks(&self) -> Marks {
        self.file.as_ref().map(FileMetadata::marks).unwrap_or_default()
    }

    /// Whether anything of [`Node::marks`] would be lost with it.
    pub fn is_marked(&self) -> bool {
        let marks = self.marks();
        self.starred || !marks.albums.is_empty() || marks.dated_by_owner
    }

    pub fn is_dir(&self) -> bool {
        self.file.is_none()
    }

    pub fn size(&self) -> u64 {
        self.file.as_ref().map_or(0, |f| f.size_bytes)
    }

    /// Changes exactly when the contents change, unlike `version`.
    pub fn content_version(&self) -> u64 {
        self.file
            .as_ref()
            .map_or(0, |f| f.chunk_version(self.version))
    }

    pub fn blake3_hash(&self) -> Option<&str> {
        self.file.as_ref().map(|f| f.blake3_hash.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Existence {
    Live,
    Deleted,
    Unknown,
}

/// The server refused a change because someone else changed the same item first.
#[derive(Debug)]
pub struct Conflict(pub String);

impl std::fmt::Display for Conflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "changed elsewhere: {}", self.0)
    }
}

impl std::error::Error for Conflict {}

/// The server rejected the saved session token (HTTP 401).
#[derive(Debug)]
pub struct Unauthorized;

impl std::fmt::Display for Unauthorized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("signed out; open OpsDesk Drive to sign in again")
    }
}

impl std::error::Error for Unauthorized {}

/// The server returned a non-success HTTP status other than 401/409.
#[derive(Debug)]
pub struct ServerStatus {
    pub status: u16,
    reason: String,
    body: String,
}

impl ServerStatus {
    fn new(status: StatusCode, body: String) -> Self {
        Self {
            status: status.as_u16(),
            reason: status.to_string(),
            body,
        }
    }
}

impl std::fmt::Display for ServerStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the server answered {}: {}", self.reason, self.body)
    }
}

impl std::error::Error for ServerStatus {}

/// The local file changed while it was being uploaded, so nothing was saved.
#[derive(Debug)]
pub struct ChangedDuringUpload;

impl std::fmt::Display for ChangedDuringUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the file changed while it was being uploaded")
    }
}

impl std::error::Error for ChangedDuringUpload {}

/// What has been sent of a file so far, so that a large upload can carry on after a restart. Kept on
/// this device only: it holds the key of a file that is on the same disk unencrypted.
#[derive(Serialize, Deserialize)]
pub struct Unfinished {
    pub id: Uuid,
    pub version: u64,
    file_key: SecretKey,
    chunks: Vec<ChunkRef>,
    /// Of the contents of `chunks`.
    blake3_hash: String,
    /// Which of `chunks` were there before.
    #[serde(default)]
    earlier: Vec<EarlierPieces>,
}

impl Unfinished {
    pub fn new(id: Uuid, version: u64) -> Self {
        Self {
            id,
            version,
            file_key: generate_key(),
            chunks: Vec::new(),
            blake3_hash: String::new(),
            earlier: Vec::new(),
        }
    }
}

/// The current contents of a file on the server, and the hash of each of their pieces.
struct Before {
    node: Node,
    hashes: Vec<[u8; 32]>,
}

/// Finds the pieces that are the same as before, at the same place. Those stay as they are on the
/// server. All others get the new key, so whoever could open the earlier contents, through a link
/// or on a device lost since, cannot open what is new.
struct Reuse {
    before: Option<Before>,
    earlier: Vec<EarlierPieces>,
}

impl Reuse {
    /// Both are part of the file's details, which every device reads for its whole list.
    const MAX_KEYS: usize = 16;
    const MAX_RUNS: usize = 200;

    fn take(&mut self, index: u32, hash: &[u8; 32]) -> Option<ChunkRef> {
        let before = self.before.as_ref()?;
        let at = usize::try_from(index).ok()?;
        if before.hashes.get(at)? != hash {
            return None;
        }
        let file = before.node.file.as_ref()?;
        let (key, version) = file.piece_key(before.node.version, index);
        let runs: usize = self.earlier.iter().map(|earlier| earlier.pieces.len()).sum();
        let another_key = self.earlier.len() < Self::MAX_KEYS;
        let known = self
            .earlier
            .iter_mut()
            .find(|earlier| earlier.version == version && earlier.file_key == *key);
        match known {
            Some(EarlierPieces { pieces, .. }) => match pieces.last_mut() {
                Some((first, count)) if *first + *count == index => *count += 1,
                _ if runs < Self::MAX_RUNS => pieces.push((index, 1)),
                _ => return None,
            },
            None if runs < Self::MAX_RUNS && another_key => {
                self.earlier.push(EarlierPieces {
                    file_key: key.clone(),
                    version,
                    pieces: vec![(index, 1)],
                });
            }
            None => return None,
        }
        Some(before.node.chunks[at].clone())
    }
}

pub struct Vault {
    http: Client,
    base_url: String,
    token: String,
    master_key: SecretKey,
    pq: Option<PqKeyPair>,
    /// Only for opening what was stored before the vault got its current keys. Newest first.
    older: Vec<OlderKeys>,
    limits: Arc<Limits>,
    data_dir: Option<PathBuf>,
    /// The shared folder that this is, instead of somebody's own drive.
    folder: Option<Inside>,
    /// The person may look at it, and no more. The server refuses the rest.
    only_looks: bool,
}

/// A shared folder, and which of its keys this vault has.
#[derive(Debug, Clone, Copy)]
struct Inside {
    id: Uuid,
    key: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Viewer,
    Editor,
    Owner,
}

/// One that the person is in.
#[derive(Clone)]
pub struct SharedFolder {
    pub id: Uuid,
    pub role: Role,
    /// Which key it has now. It gets another when somebody is not in it any more, and has to be opened again then.
    pub key: i64,
    /// Its name and its key. `None` if it cannot be opened with the keys of this drive.
    opened: Option<(String, SecretKey)>,
}

impl SharedFolder {
    pub fn name(&self) -> Option<&str> {
        self.opened.as_ref().map(|(name, _)| name.as_str())
    }
}

#[derive(Deserialize)]
struct SharedFolderDto {
    #[serde(default)]
    named: Vec<String>,
    id: Uuid,
    role: Role,
    encrypted_name_b64: String,
    member_key_b64: String,
    sealed_key_b64: String,
    key: i64,
}

/// Whether a shared folder got another key since it was opened.
pub fn has_new_key(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ServerStatus>().is_some_and(|answer| answer.status == StatusCode::PRECONDITION_FAILED.as_u16())
}

/// Whether the server says that something is not there, or not for this person any more.
pub fn is_gone(err: &anyhow::Error) -> bool {
    err.downcast_ref::<ServerStatus>().is_some_and(|answer| answer.status == StatusCode::NOT_FOUND.as_u16())
}

#[derive(Deserialize)]
struct ShareCreated {
    id: Uuid,
}

impl Vault {
    /// Create a public link to the stored version of a file. The key after the `#` stays with
    /// whoever has the link; the server never sees it.
    pub fn share(&self, node: &Node) -> Result<String> {
        let anew;
        let mut node = node;
        // It would hand out the keys of its earlier contents too, see `DriveClient::share_file`.
        if node.file.as_ref().is_some_and(|file| !file.earlier.is_empty() && file.size_bytes <= MOST_TO_STORE_ANEW) {
            anew = self.store_anew(node)?;
            node = &anew;
        }
        let file = node.file.as_ref().context("folders cannot be shared yet")?;
        let sealed = seal_share(file, node.version)?;
        let req = self.request(self.http.post(self.url("shares"))).json(&serde_json::json!({
            "node_id": node.id,
            "encrypted_payload_b64": sealed.encrypted_payload_b64,
        }));
        let created: ShareCreated = check(req.send()?)?.json()?;
        // Kept sealed with the link, so that the app can show it again, see `DriveClient::keep_link`. The link
        // works without it, and a server from before has no place for it.
        let secret = LinkSecret { fragment: sealed.link_key.clone(), password: false };
        if let Ok(kept) = seal_link_secret(&self.master_key, created.id, node.id, &secret) {
            let kept = serde_json::json!({ "owner_secret_b64": encode_b64(&kept) });
            let _ = self.request(self.http.put(self.url(&format!("shares/{}/secret", created.id)))).json(&kept).send();
        }
        Ok(format!("{}/s/{}#{}", self.base_url, created.id, sealed.link_key))
    }

    /// The same contents as a new version, all of it with one key.
    fn store_anew(&self, node: &Node) -> Result<Node> {
        let mut contents = Zeroizing::new(Vec::with_capacity(usize::try_from(node.size())?));
        self.read(node, 0..node.size(), |_, piece| {
            contents.extend_from_slice(piece);
            Ok(())
        })?;
        // Without it, no piece is taken over from before.
        if let Some(path) = self.pieces_path(node.id) {
            let _ = fs::remove_file(path);
        }
        self.put_file(node.id, node.parent, node.version + 1, &node.name, &contents[..], || true)
    }

    /// Open a vault protected by a password alone, using the server's API token.
    pub fn unlock(server_url: &str, token: &str, password: &str) -> Result<Self> {
        Self::open_with(server_url, token, |wrapped| {
            let kek = derive_kek(password, &wrapped.salt)?;
            Ok((unwrap_master_key_with_kek(&kek, wrapped)?, kek))
        })
    }

    /// Open a vault with what signing in to an account gave: a session token, and the unlock key
    /// that never leaves this device.
    pub fn from_session(server_url: &str, session_token: &str, kek_b64: &str) -> Result<Self> {
        let kek: [u8; KEY_LEN] = Zeroizing::new(decode_b64(kek_b64)?)
            .as_slice()
            .try_into()
            .context("the saved sign-in is damaged")?;
        let kek = SecretKey::from_bytes(kek);
        Self::open_with(server_url, session_token, |wrapped| {
            Ok((unwrap_master_key_with_kek(&kek, wrapped)?, kek))
        })
    }

    /// Fetch the key bundle and open it. `unwrap` returns the master key and the key around it.
    fn open_with(
        server_url: &str,
        token: &str,
        unwrap: impl FnOnce(&EncryptedMasterKey) -> Result<(SecretKey, SecretKey), CoreError>,
    ) -> Result<Self> {
        let server = validate_server_url(server_url)?;
        let mut http = Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            // Without this the server does not hand out a vault with older keys.
            .default_headers(HeaderMap::from_iter([(
                HeaderName::from_static("x-opsdesk-older-keys"),
                HeaderValue::from_static("1"),
            )]));
        if let Some(certificate) = &server.certificate {
            http = http
                .tls_certs_only([reqwest::Certificate::from_der(certificate)?])
                .tls_danger_accept_invalid_hostnames(true);
        }
        let limits = Arc::new(Limits::from_settings(&Settings::load()));
        Self::open_keys(http.build()?, server.base_url, token, None, limits, unwrap)
    }

    fn open_keys(
        http: Client,
        base_url: String,
        token: &str,
        folder: Option<Inside>,
        limits: Arc<Limits>,
        unwrap: impl FnOnce(&EncryptedMasterKey) -> Result<(SecretKey, SecretKey), CoreError>,
    ) -> Result<Self> {
        let ask = with_sign_in(http.get(format!("{base_url}/api/v1/keystore/default")), token, folder);
        let keys: KeyStoreDto = check(ask.send()?)?.json()?;

        let salt = decode_b64(&keys.salt_b64)?
            .try_into()
            .map_err(|_| anyhow!("the server's key bundle is damaged"))?;
        let wrapped = EncryptedMasterKey {
            salt,
            wrapped_key: decode_b64(&keys.wrapped_master_key_b64)?,
        };
        let (master_key, kek) = unwrap(&wrapped).context("wrong password for this vault")?;
        let pq = match (&keys.pq_public_key_b64, &keys.wrapped_pq_secret_key_b64) {
            (Some(public), Some(secret)) => {
                let public = PqPublicKey::from_bytes(&decode_b64(public)?)?;
                let secret = decrypt_pq_secret_key(&decode_b64(secret)?, &kek)?;
                ensure!(
                    secret.public_key() == public,
                    "the server's public key does not belong to this vault"
                );
                Some(PqKeyPair { public, secret })
            }
            _ => None,
        };
        let older = match &keys.wrapped_older_keys_b64 {
            Some(sealed) => open_older_keys(&master_key, &decode_b64(sealed)?)?,
            None => Vec::new(),
        };
        Ok(Self {
            http,
            base_url,
            token: token.to_string(),
            master_key,
            pq,
            older,
            limits,
            data_dir: None,
            folder,
            only_looks: false,
        })
    }

    /// The shared folders that the person is in. `None` if the server is too old to have any.
    pub fn shared_folders(&self) -> Result<Option<Vec<SharedFolder>>> {
        let resp = self.request(self.http.get(self.url("shared-folders"))).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let folders: Vec<SharedFolderDto> = check(resp)?.json()?;
        let open = |folder: SharedFolderDto| {
            // Keys from before a device was lost only open the folders that there were.
            let older = self.older.iter().filter(|older| older.knew_folder(folder.id));
            let keys: Vec<_> = std::iter::once(&self.master_key).chain(older.map(|older| &older.keys.master_key)).collect();
            // The owner has what opens it twice, see `drive-ffi`.
            let opened = std::iter::once(&folder.member_key_b64).chain(&folder.named).find_map(|sealed| {
                let shared = keys.iter().find_map(|key| open_folder_key(key, "member-key", folder.id, sealed))?;
                let key = open_folder_key(&shared, "key", folder.id, &folder.sealed_key_b64)?;
                Some((open_folder_name(&key, "name", folder.id, &folder.encrypted_name_b64)?, key))
            });
            SharedFolder { id: folder.id, role: folder.role, key: folder.key, opened }
        };
        Ok(Some(folders.into_iter().map(open).collect()))
    }

    /// What is in a shared folder, as a drive of its own. It counts for the same speed limits.
    pub fn open_shared(&self, folder: &SharedFolder) -> Result<Self> {
        let (_, key) = folder.opened.as_ref().context("the key of this shared folder cannot be opened")?;
        let inside = Some(Inside { id: folder.id, key: folder.key });
        let vault =
            Self::open_keys(self.http.clone(), self.base_url.clone(), &self.token, inside, self.limits.clone(), |wrapped| {
                Ok((unwrap_master_key_with_kek(key, wrapped)?, key.clone()))
            })?;
        Ok(Self { only_looks: folder.role == Role::Viewer, ..vault })
    }

    /// Nothing from here may be sent.
    pub fn only_looks(&self) -> bool {
        self.only_looks
    }

    /// Keep unfinished upload progress in `dir`, next to the app's other local state.
    pub fn with_data_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.data_dir = Some(dir.into());
        self
    }

    /// Apply changed speed settings without dropping the session.
    pub fn set_speed_limits(&self, upload_bytes_per_second: u64, download_bytes_per_second: u64) {
        self.limits
            .set_speeds(upload_bytes_per_second, download_bytes_per_second);
    }

    /// Its first master key. Stays the same when the vault gets new keys, so that this device goes
    /// on with the folder and the records it has.
    fn first_master_key(&self) -> &SecretKey {
        self.older.last().map_or(&self.master_key, |older| &older.keys.master_key)
    }

    /// Identifies this vault without revealing its key.
    pub fn fingerprint(&self) -> String {
        vault_fingerprint(self.first_master_key())
    }

    /// Key for a local, encrypted state file belonging to this vault and no other.
    pub fn local_state_key(&self, purpose: &str) -> SecretKey {
        SecretKey::from_bytes(blake3::derive_key(purpose, self.first_master_key().as_bytes()))
    }

    /// How many times the vault got new keys.
    pub fn older_keys(&self) -> u32 {
        u32::try_from(self.older.len()).unwrap_or(u32::MAX)
    }

    pub fn current_key(&self) -> &SecretKey {
        &self.master_key
    }

    /// What is noted in `path` about how new the server was. For a shared folder, its newest key is noted in `beside`,
    /// which has to be the same place whatever keys the server gives.
    pub fn freshness(&self, path: PathBuf, beside: &Path) -> Result<Freshness, FreshnessError> {
        let freshness = Freshness::open(path, self.local_state_key(freshness::KEY_CONTEXT))?;
        let Some(folder) = &self.folder else { return Ok(freshness) };
        let older = self.older.iter().map(|older| &older.keys.master_key);
        freshness.of_folder(beside, folder.id, std::iter::once(&self.master_key).chain(older).map(key_mark).collect())
    }

    /// Number of the latest change on the server.
    pub fn latest_change(&self) -> Result<i64> {
        Ok(self.history()?.0)
    }

    /// Number of the latest change on the server, and the id of its history.
    pub fn history(&self) -> Result<(i64, Option<Uuid>)> {
        let req = self.request(self.http.get(self.url("sync/changes?since=0&limit=1")));
        let changes: ChangesDto = check(req.send()?)?.json()?;
        Ok((changes.latest_seq, changes.history_id))
    }

    /// Like [`Self::latest_change`], but the server answers only once that is greater than
    /// `since`, or after a while if it is not. `None` if the server is too old to do this.
    pub fn wait_for_change(&self, since: i64) -> Result<Option<i64>> {
        let req = self.request(self.http.get(self.url(&format!("sync/wait?since={since}"))));
        let resp = req.timeout(WAIT_REQUEST_TIMEOUT).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        Ok(Some(check(resp)?.json::<ChangesDto>()?.latest_seq))
    }

    /// Every live item, plus how many were left out because they are damaged or not authenticated.
    pub fn list(&self) -> Result<(HashMap<Uuid, Node>, usize)> {
        let req = self.request(self.http.get(self.url("nodes")));
        let dtos: Vec<NodeDto> = check(req.timeout(NODE_REQUEST_TIMEOUT).send()?)?.json()?;
        let total = dtos.len();
        let nodes: HashMap<Uuid, Node> = dtos
            .into_iter()
            .filter_map(|dto| self.open(dto).ok())
            .map(|node| (node.id, node))
            .collect();
        let skipped = total - nodes.len();
        Ok((nodes, skipped))
    }

    pub fn node(&self, id: Uuid) -> Result<Node> {
        let dto = self
            .fetch(id)?
            .ok_or_else(|| anyhow!("not found on the server"))?;
        self.open(dto)
    }

    pub fn existence(&self, id: Uuid) -> Result<Existence> {
        Ok(match self.fetch(id)? {
            None => Existence::Unknown,
            Some(dto) if dto.deleted_at.is_some() => Existence::Deleted,
            Some(_) => Existence::Live,
        })
    }

    /// Decrypt `range` of a file, passing `(offset, bytes)` pieces to `sink` in order. Piece
    /// boundaries fall on whole chunks except at the ends of `range`.
    pub fn read(
        &self,
        node: &Node,
        range: Range<u64>,
        mut sink: impl FnMut(u64, &[u8]) -> Result<()>,
    ) -> Result<()> {
        let file = node.file.as_ref().context("a folder has no contents")?;
        let chunk_len = CHUNK_SIZE as u64;
        ensure!(
            node.chunks.len() as u64 == file.size_bytes.div_ceil(chunk_len),
            "the server returned an incomplete file"
        );
        let end = range.end.min(file.size_bytes);
        if range.start >= end {
            return Ok(());
        }
        let mut piece_offset = range.start;
        // Each piece is bound to its place. Whether it is what was stored there is only certain once it is
        // compared with the file's hashes, for others have the key of a file too, such as from a link. Of one
        // from before 1.0.1, only the whole can be compared.
        let checker = file.piece_checker();
        let whole = checker.is_none() && range.start == 0 && end == file.size_bytes;
        let mut whole = whole.then(blake3::Hasher::new);
        let together = |offset: u64| {
            let index = u32::try_from(offset / chunk_len).unwrap_or(u32::MAX);
            checker.as_ref().map_or(index..index + 1, |checker| checker.together_with(index))
        };
        // Those that are only needed to check others are fetched as well.
        let mut offset = u64::from(together(range.start).start) * chunk_len;
        let last = file.size_bytes.min(u64::from(together(end - 1).end) * chunk_len);
        let mut unchecked: Vec<(u64, Zeroizing<Vec<u8>>)> = Vec::new();
        // A limited download already has to wait for its data, so one chunk at a time keeps
        // the first piece from waiting behind the whole batch.
        let batch = if self.limits.download_limited() {
            1
        } else {
            window()
        };
        while offset < last {
            let mut jobs = Vec::new();
            while offset < last && jobs.len() < batch {
                let index = offset / chunk_len;
                let start = index * chunk_len;
                let chunk = &node.chunks[index as usize];
                ensure!(
                    u64::try_from(chunk.chunk_index).ok() == Some(index),
                    "the server returned chunks out of order"
                );
                jobs.push((index, start, chunk.clone()));
                offset = last.min(start + chunk_len);
            }

            let plains = map_parallel(&jobs, &|job| {
                let _slot = self.limits.download_slot();
                let (index, start, chunk) = job;
                let response = send_with_retry(|| {
                    let req =
                        self.request(self.http.get(self.url(&format!("blobs/{}", chunk.blob_id))));
                    Ok(req.send()?)
                })?;
                let sealed = self.limits.read_download(check(response)?)?;
                let plain = Zeroizing::new(file.open_piece(
                    node.id,
                    node.version,
                    *index as u32,
                    &sealed,
                )?);
                ensure!(
                    plain.len() as u64 == chunk_len.min(file.size_bytes - start),
                    "a chunk has the wrong size"
                );
                Ok(plain)
            })?;

            for ((_, start, _), plain) in jobs.iter().zip(plains) {
                unchecked.push((*start, plain));
                let group = together(*start);
                if start / chunk_len + 1 < u64::from(group.end) {
                    continue;
                }
                if let Some(checker) = &checker {
                    let pieces: Vec<&[u8]> = unchecked.iter().map(|(_, plain)| plain.as_slice()).collect();
                    checker.check(group.start, &pieces)?;
                }
                for (start, plain) in unchecked.drain(..) {
                    let stop = end.min(start + chunk_len);
                    if stop <= piece_offset || start >= end {
                        continue;
                    }
                    if let Some(hasher) = &mut whole {
                        hasher.update(&plain);
                        // Before the last piece is handed out, so that nobody takes it for complete.
                        ensure!(
                            stop < end || hasher.finalize().to_hex().as_str() == file.blake3_hash,
                            "the contents are not what was stored"
                        );
                    }
                    let piece_start = piece_offset.max(start);
                    sink(
                        piece_start,
                        &plain[(piece_start - start) as usize..(stop - start) as usize],
                    )?;
                    piece_offset = stop;
                }
            }
        }
        Ok(())
    }

    /// Encrypt and store a file. `version` is 1 for a new file, or the current version plus one.
    /// `unchanged` is asked once all data is sent; if it says no, nothing is saved.
    pub fn put_file(
        &self,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        name: &str,
        contents: impl Read,
        unchanged: impl FnOnce() -> bool,
    ) -> Result<Node> {
        let marks = if version > 1 { self.node(id)?.marks() } else { Marks::default() };
        self.put_file_resumable(id, parent, version, name, marks, contents, unchanged, None)
    }

    /// Like [`Self::put_file`], but remembers finished chunks and continues them after an
    /// interrupted transfer.
    #[allow(clippy::too_many_arguments)]
    pub fn put_file_resumable(
        &self,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        name: &str,
        marks: Marks,
        mut contents: impl Read,
        unchanged: impl FnOnce() -> bool,
        resume: Option<(&str, FileStamp)>,
    ) -> Result<Node> {
        let state_key = resume_state_key(&self.master_key, resume.map_or("", |(source, _)| source));
        let mut node_id = id;
        let mut file_key = generate_key();
        let mut resume_chunks = HashMap::new();
        let mut resume_path = None;
        let mut journal = None;

        if let Some((source_key, stamp)) = resume
            && let Some(path) = self.resume_path(source_key)
        {
            if let Some(dir) = &self.data_dir {
                cleanup_expired(dir, &self.fingerprint());
            }
            let mut reused = false;
            if let Some(loaded) = load_resume(&path, &state_key, version, stamp) {
                if version > 1 && loaded.node_id != id {
                    let _ = fs::remove_file(&path);
                } else if let Ok(file) = open_append(&path, loaded.needs_newline) {
                    node_id = loaded.node_id;
                    file_key = loaded.file_key;
                    resume_chunks = loaded.chunks;
                    journal = Some(Mutex::new(ActiveJournal {
                        file,
                        reserved: loaded.reserved,
                    }));
                    resume_path = Some(path.clone());
                    reused = true;
                } else {
                    let _ = fs::remove_file(&path);
                }
            }
            if !reused {
                let header = ResumeHeader {
                    node_id: id,
                    version,
                    file_key_b64: Zeroizing::new(encode_b64(file_key.as_bytes())),
                    stamp,
                };
                if let Ok(active) = create_journal(&path, &state_key, &header) {
                    resume_path = Some(path);
                    journal = Some(Mutex::new(active));
                }
            }
        }

        let mut reuse = self.reuse_for(node_id, version, Vec::new());
        let mut hashes = Vec::new();
        let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut hasher = PieceHasher::default();
        let (mut size_bytes, mut chunks) = (0u64, Vec::new());
        let mut taken_at = None;
        let mut mismatched = false;
        loop {
            let mut batch = Vec::new();
            while batch.len() < window() {
                let filled = read_chunk_into(&mut contents, &mut buf)?;
                if filled == 0 {
                    break;
                }
                let plain = &buf[..filled];
                if size_bytes == 0 {
                    taken_at = taken_at_of(name, plain);
                }
                hasher.add(plain);
                size_bytes += filled as u64;
                let index = u32::try_from(chunks.len() + batch.len())?;
                let hash = blake3::hash(plain);
                hashes.push(*hash.as_bytes());
                if let Some(kept) = reuse.take(index, hash.as_bytes()) {
                    batch.push(BatchItem::Kept(kept));
                    continue;
                }
                let hash = hash.to_hex().to_string();
                if let Some(record) = resume_chunks.get(&index) {
                    if record.hash != hash {
                        mismatched = true;
                        break;
                    }
                    batch.push(BatchItem::Resume {
                        index,
                        hash,
                        record: record.clone(),
                        plain: Zeroizing::new(plain.to_vec()),
                    });
                } else {
                    let (sealed, record) = encrypt_new_chunk(
                        &file_key,
                        node_id,
                        index,
                        version,
                        plain,
                        &hash,
                        journal.as_ref(),
                    )?;
                    batch.push(BatchItem::Fresh { sealed, record });
                }
            }
            if mismatched {
                break;
            }
            if batch.is_empty() {
                break;
            }
            let state_ref = journal.as_ref().map(|journal| (journal, &state_key));
            let refs = map_parallel(&batch, &|item| match item {
                BatchItem::Kept(kept) => Ok(kept.clone()),
                BatchItem::Fresh { sealed, record } => {
                    self.put_blob(record.blob_id, sealed)?;
                    if let Some((journal, key)) = state_ref {
                        lock(journal).append(key, record)?;
                    }
                    record.chunk_ref()
                }
                BatchItem::Resume { index, hash, record, plain } => {
                    if self.verify_blob(record, &file_key, node_id, *index, version, plain, hash)? {
                        return record.chunk_ref();
                    }
                    let (sealed, fresh) = encrypt_new_chunk(
                        &file_key,
                        node_id,
                        *index,
                        version,
                        plain.as_slice(),
                        hash,
                        journal.as_ref(),
                    )?;
                    self.put_blob(fresh.blob_id, &sealed)?;
                    if let Some((journal, key)) = state_ref {
                        lock(journal).append(key, &fresh)?;
                    }
                    fresh.chunk_ref()
                }
            })?;
            chunks.extend(refs);
        }
        if mismatched || !unchanged() {
            drop(journal.take());
            if let Some(path) = &resume_path {
                let _ = fs::remove_file(path);
            }
            return Err(ChangedDuringUpload.into());
        }
        let file = FileMetadata {
            name: name.to_string(),
            size_bytes,
            mime_type: mime_type_of(name).to_string(),
            file_key,
            blake3_hash: hasher.hash().to_hex().to_string(),
            piece_hashes: hasher.finish(),
            content_version: None,
            starred: marks.starred,
            taken_at: marks.date(taken_at, name),
            albums: marks.albums,
            dated_by_owner: marks.dated_by_owner,
            earlier: reuse.earlier,
            other: marks.other,
        };
        let result = self.commit(node_id, parent, version, NodeMetadata::File(file), chunks);
        match result {
            Ok(node) => {
                self.remember_pieces(&node, &hashes);
                drop(journal.take());
                if let Some(path) = &resume_path {
                    let _ = fs::remove_file(path);
                }
                Ok(node)
            }
            Err(err) => {
                if err.is::<Conflict>() {
                    drop(journal.take());
                    if let Some(path) = &resume_path {
                        let _ = fs::remove_file(path);
                    }
                }
                Err(err)
            }
        }
    }

    /// Like [`Self::put_file`], but carries on where `upload` stopped. `sent` is called whenever
    /// more has been stored.
    #[allow(clippy::too_many_arguments)]
    pub fn finish_file(
        &self,
        mut upload: Unfinished,
        parent: Option<Uuid>,
        name: &str,
        marks: Marks,
        mut contents: impl Read,
        unchanged: impl FnOnce() -> bool,
        mut sent: impl FnMut(&Unfinished),
    ) -> Result<Node> {
        let (id, version) = (upload.id, upload.version);
        let mut reuse = self.reuse_for(id, version, std::mem::take(&mut upload.earlier));
        let mut hashes = Vec::new();
        let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut hasher = PieceHasher::default();
        let mut size_bytes = 0u64;
        let mut taken_at = None;
        for _ in 0..upload.chunks.len() {
            let filled = read_chunk_into(&mut contents, &mut buf)?;
            if size_bytes == 0 {
                taken_at = taken_at_of(name, &buf[..filled]);
            }
            hasher.add(&buf[..filled]);
            hashes.push(*blake3::hash(&buf[..filled]).as_bytes());
            size_bytes += filled as u64;
        }
        if !upload.chunks.is_empty() && hasher.hash().to_hex().as_str() != upload.blake3_hash {
            return Err(ChangedDuringUpload.into());
        }
        loop {
            let mut batch = Vec::new();
            while batch.len() < window() {
                let filled = read_chunk_into(&mut contents, &mut buf)?;
                if filled == 0 {
                    break;
                }
                if size_bytes == 0 {
                    taken_at = taken_at_of(name, &buf[..filled]);
                }
                hasher.add(&buf[..filled]);
                size_bytes += filled as u64;
                let index = u32::try_from(upload.chunks.len() + batch.len())?;
                let hash = blake3::hash(&buf[..filled]);
                hashes.push(*hash.as_bytes());
                if let Some(kept) = reuse.take(index, hash.as_bytes()) {
                    batch.push((kept, None));
                    continue;
                }
                let sealed = encrypt_chunk(&upload.file_key, id, index, version, &buf[..filled])?;
                batch.push((
                    ChunkRef {
                        chunk_index: i32::try_from(index)?,
                        blob_id: Uuid::new_v4(),
                        size_bytes: sealed.len() as i64,
                    },
                    Some(sealed),
                ));
            }
            if batch.is_empty() {
                break;
            }
            map_parallel(&batch, &|(chunk, sealed)| match sealed {
                Some(sealed) => self.put_blob(chunk.blob_id, sealed),
                None => Ok(()),
            })?;
            upload.chunks.extend(batch.into_iter().map(|(chunk, _)| chunk));
            upload.blake3_hash = hasher.hash().to_hex().to_string();
            upload.earlier.clone_from(&reuse.earlier);
            sent(&upload);
        }
        if !unchanged() {
            return Err(ChangedDuringUpload.into());
        }
        let file = FileMetadata {
            name: name.to_string(),
            size_bytes,
            mime_type: mime_type_of(name).to_string(),
            file_key: upload.file_key,
            blake3_hash: hasher.hash().to_hex().to_string(),
            piece_hashes: hasher.finish(),
            content_version: None,
            starred: marks.starred,
            taken_at: marks.date(taken_at, name),
            albums: marks.albums,
            dated_by_owner: marks.dated_by_owner,
            earlier: reuse.earlier,
            other: marks.other,
        };
        let node = self.commit(id, parent, version, NodeMetadata::File(file), upload.chunks)?;
        self.remember_pieces(&node, &hashes);
        Ok(node)
    }

    /// What the upload of `version` can use again from the contents before it, going on after
    /// `earlier`. Nothing if this device does not know what those consisted of.
    fn reuse_for(&self, id: Uuid, version: u64, earlier: Vec<EarlierPieces>) -> Reuse {
        let before = (version > 1).then(|| self.pieces_before(id, version)).flatten();
        Reuse { before, earlier }
    }

    fn pieces_before(&self, id: Uuid, version: u64) -> Option<Before> {
        let path = self.pieces_path(id)?;
        let sealed = fs::read(path).ok()?;
        let node = self.node(id).ok()?;
        let file = node.file.as_ref()?;
        let plain = decrypt_bytes_with_aad(&self.pieces_key(), &sealed, id.as_bytes()).ok()?;
        let (contents, hashes) = plain.split_first_chunk::<32>()?;
        let hashes = hashes.as_chunks::<32>().0.to_vec();
        // A name that an early release changed can leave the version of the contents unclear. What could not
        // be opened again must not become a part of something new.
        let opens = || {
            let first = node.chunks.iter().find(|chunk| chunk.chunk_index == 0)?;
            let req = self.request(self.http.get(self.url(&format!("blobs/{}", first.blob_id))));
            let sealed = self.limits.read_download(check(req.send().ok()?).ok()?).ok()?;
            let (key, version) = file.piece_key(node.version, 0);
            let plain = Zeroizing::new(decrypt_chunk(key, node.id, 0, version, &sealed).ok()?);
            Some(hashes.first()? == blake3::hash(&plain).as_bytes())
        };
        let fits = node.version + 1 == version
            && blake3::Hash::from_bytes(*contents).to_hex().as_str() == file.blake3_hash
            && hashes.len() == node.chunks.len()
            // Someone with a device lost since could swap these for others they made.
            && !self.older.iter().any(|older| older.knew(id, node.content_version()))
            && node.chunks.iter().enumerate().all(|(at, chunk)| i64::from(chunk.chunk_index) == at as i64)
            && opens() == Some(true);
        fits.then_some(Before { node, hashes })
    }

    /// Note what the pieces of a large file are, on this device only and sealed, so that only the
    /// changed ones have to be sent next time.
    fn remember_pieces(&self, node: &Node, hashes: &[[u8; 32]]) {
        let Some(path) = self.pieces_path(node.id) else { return };
        let contents = node.blake3_hash().and_then(|hash| blake3::Hash::from_hex(hash).ok());
        let Some(contents) = contents.filter(|_| hashes.len() > 1) else {
            let _ = fs::remove_file(path);
            return;
        };
        let plain = [&contents.as_bytes()[..], hashes.as_flattened()].concat();
        // Without it, the next change only takes longer to send.
        let _ = encrypt_bytes_with_aad(&self.pieces_key(), &plain, node.id.as_bytes())
            .map_err(anyhow::Error::from)
            .and_then(|sealed| {
                let next = path.with_extension("new");
                fs::write(&next, sealed)?;
                Ok(fs::rename(next, &path)?)
            });
    }

    fn pieces_key(&self) -> SecretKey {
        self.local_state_key("opsdesk-drive 2026-12 piece hashes v1")
    }

    fn pieces_path(&self, id: Uuid) -> Option<PathBuf> {
        let dir = self.data_dir.as_ref()?;
        Some(dir.join(format!("pieces-{}-{}.bin", self.fingerprint(), id.simple())))
    }

    /// Encrypt and store several small files at once, using a fixed number of workers. Results
    /// match `jobs` in order, and a failure on one file does not stop the others. Each `unchanged`
    /// is asked on this thread after its data is sent and before it is committed.
    pub fn put_files<F>(&self, jobs: Vec<BatchUpload<F>>) -> Vec<Result<Node>>
    where
        F: FnOnce() -> bool,
    {
        let count = jobs.len();
        let mut checks: Vec<Option<F>> = Vec::with_capacity(count);
        let mut prepared: Vec<Option<PreparedUpload>> = (0..count).map(|_| None).collect();
        let mut outcomes: Vec<Option<Result<Node>>> = (0..count).map(|_| None).collect();
        let mut blobs = Vec::new();

        for (index, job) in jobs.into_iter().enumerate() {
            let BatchUpload {
                id,
                parent,
                version,
                name,
                marks,
                contents,
                unchanged,
            } = job;
            checks.push(Some(unchanged));
            let result = (|| -> Result<PreparedUpload> {
                ensure!(
                    contents.len() <= CHUNK_SIZE,
                    "a batched upload is larger than one chunk"
                );
                let plain = contents.as_slice();
                let file_key = generate_key();
                let hash = blake3::hash(plain).to_hex().to_string();
                let size_bytes = plain.len() as u64;
                let taken_at = taken_at_of(&name, plain);
                let mut chunks = Vec::new();
                if !plain.is_empty() {
                    let (sealed, record) =
                        encrypt_new_chunk(&file_key, id, 0, version, plain, &hash, None)?;
                    let chunk_ref = record.chunk_ref()?;
                    blobs.push(BlobUpload {
                        file: index,
                        blob_id: record.blob_id,
                        sealed,
                    });
                    chunks.push(chunk_ref);
                }
                Ok(PreparedUpload {
                    id,
                    parent,
                    version,
                    name,
                    marks,
                    file_key,
                    hash,
                    size_bytes,
                    taken_at,
                    chunks,
                })
            })();
            match result {
                Ok(upload) => prepared[index] = Some(upload),
                Err(err) => outcomes[index] = Some(Err(err)),
            }
        }

        if !blobs.is_empty() {
            let blob_results = map_parallel_each(&blobs, &|job| {
                self.put_blob(job.blob_id, &job.sealed)
            });
            for (job, result) in blobs.iter().zip(blob_results) {
                if let Err(err) = result
                    && outcomes[job.file].is_none()
                {
                    outcomes[job.file] = Some(Err(err));
                }
            }
        }

        for (index, check) in checks.iter_mut().enumerate() {
            if outcomes[index].is_some() {
                continue;
            }
            let check = check.take().expect("one unchanged check per file");
            if !check() {
                outcomes[index] = Some(Err(ChangedDuringUpload.into()));
            }
        }

        let ready: Vec<usize> = (0..count)
            .filter(|&index| outcomes[index].is_none())
            .collect();
        if !ready.is_empty() {
            let commits = map_parallel_each(&ready, &|index| {
                let upload = prepared[*index].as_ref().expect("prepared upload");
                let file = FileMetadata {
                    name: upload.name.clone(),
                    size_bytes: upload.size_bytes,
                    mime_type: mime_type_of(&upload.name).to_string(),
                    file_key: upload.file_key.clone(),
                    blake3_hash: upload.hash.clone(),
                    content_version: None,
                    starred: upload.marks.starred,
                    taken_at: upload.marks.date(upload.taken_at, &upload.name),
                    albums: upload.marks.albums.clone(),
                    dated_by_owner: upload.marks.dated_by_owner,
                    earlier: Vec::new(),
                    piece_hashes: Default::default(),
                    other: upload.marks.other.clone(),
                };
                self.commit(
                    upload.id,
                    upload.parent,
                    upload.version,
                    NodeMetadata::File(file),
                    upload.chunks.clone(),
                )
            });
            for (index, result) in ready.into_iter().zip(commits) {
                outcomes[index] = Some(result);
            }
        }

        outcomes
            .into_iter()
            .map(|outcome| outcome.unwrap_or_else(|| Err(anyhow!("upload was not attempted"))))
            .collect()
    }

    pub fn put_folder(&self, id: Uuid, parent: Option<Uuid>, name: &str) -> Result<Node> {
        let now = now();
        let meta = DirectoryMetadata {
            name: name.to_string(),
            created_at: now,
            updated_at: now,
            starred: false,
        };
        self.commit(id, parent, 1, NodeMetadata::Directory(meta), Vec::new())
    }

    /// Rename and/or move an item without uploading its contents again.
    pub fn relocate(&self, node: &Node, parent: Option<Uuid>, name: &str) -> Result<Node> {
        let meta = match &node.file {
            Some(file) => NodeMetadata::File(FileMetadata {
                name: name.to_string(),
                content_version: Some(node.content_version()),
                ..file.clone()
            }),
            None => NodeMetadata::Directory(DirectoryMetadata {
                name: name.to_string(),
                created_at: node.updated_at,
                updated_at: now(),
                starred: node.starred,
            }),
        };
        let chunks = node.chunks.clone();
        self.commit(node.id, parent, node.version + 1, meta, chunks)
    }

    /// Make the contents of `old` the current ones again, on top of `current`, which becomes the
    /// previous version. Nothing is uploaded: the server still has them.
    pub fn bring_back(&self, old: &Node, current: &Node) -> Result<Node> {
        let old_file = old.file.as_ref().context("not a file")?;
        let marks = current.marks();
        let meta = NodeMetadata::File(FileMetadata {
            name: current.name.clone(),
            content_version: Some(old.content_version()),
            starred: current.starred,
            taken_at: marks.date(old_file.taken_at, &current.name),
            dated_by_owner: marks.dated_by_owner,
            albums: marks.albums,
            other: marks.other,
            ..old_file.clone()
        });
        self.commit(old.id, current.parent, current.version + 1, meta, old.chunks.clone())
    }

    /// Delete one item. Deleting something already gone succeeds.
    /// Move an item to the trash if it is still as `node` says. [`Conflict`] if another device has
    /// changed it since. Servers before 1.0.1 do not look.
    pub fn delete_seen(&self, node: &Node) -> Result<()> {
        self.delete_at(&format!("nodes/{}?version={}", node.id, node.version))
    }

    pub fn delete(&self, id: Uuid) -> Result<()> {
        self.delete_at(&format!("nodes/{id}"))
    }

    fn delete_at(&self, path: &str) -> Result<()> {
        let resp = self.request(self.http.delete(self.url(path))).send()?;
        if resp.status() != StatusCode::NOT_FOUND {
            check(resp)?;
        }
        Ok(())
    }

    fn commit(
        &self,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        meta: NodeMetadata,
        chunks: Vec<ChunkRef>,
    ) -> Result<Node> {
        let _slot = self.limits.upload_slot();
        let kind = meta.kind();
        // Files are sealed as bare `FileMetadata`, which is what the other clients expect.
        let sealed = match (&meta, &self.pq) {
            (NodeMetadata::File(file), pq) => {
                let aad = node_metadata_aad(id, version, kind.as_u8());
                match pq {
                    Some(pq) => encrypt_metadata_pq(&pq.public, file, &aad)?,
                    None => encrypt_metadata(&self.master_key, file, &aad)?,
                }
            }
            (_, Some(pq)) => encrypt_node_metadata_pq(&pq.public, id, version, &meta)?,
            (_, None) => encrypt_node_metadata(&self.master_key, id, version, &meta)?,
        };
        let binding = NodeBinding {
            node_id: id,
            parent_id: parent,
            version,
            kind,
        };
        let body = CommitRequest {
            id,
            parent_id: parent,
            is_dir: kind == NodeKind::Directory,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &self.master_key,
                &binding,
                &sealed,
            )),
            version: i64::try_from(version)?,
            chunks: &chunks,
        };
        let req = self.request(self.http.post(self.url("nodes"))).json(&body);
        let stored: NodeDto = check(req.timeout(NODE_REQUEST_TIMEOUT).send()?)?.json()?;
        self.open(stored)
    }

    fn resume_path(&self, source_key: &str) -> Option<PathBuf> {
        let dir = self.data_dir.as_ref()?;
        let digest = blake3::hash(source_key.as_bytes()).to_hex().to_string();
        Some(dir.join(format!(
            "resume-{}-{}.jsonl",
            self.fingerprint(),
            &digest[..32]
        )))
    }

    fn put_blob(&self, blob_id: Uuid, sealed: &[u8]) -> Result<()> {
        let _slot = self.limits.upload_slot();
        self.limits.before_upload(sealed.len() as u64);
        let url = self.url(&format!("blobs/{blob_id}"));
        check(send_with_retry(|| {
            Ok(self
                .request(self.http.put(&url))
                .body(sealed.to_vec())
                .send()?)
        })?)?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn verify_blob(
        &self,
        record: &ResumeChunk,
        file_key: &SecretKey,
        node_id: Uuid,
        index: u32,
        version: u64,
        plain: &[u8],
        hash: &str,
    ) -> Result<bool> {
        let _slot = self.limits.download_slot();
        let response = send_with_retry(|| {
            Ok(self
                .request(self.http.get(self.url(&format!("blobs/{}", record.blob_id))))
                .send()?)
        });
        let Ok(response) = response else {
            return Ok(false);
        };
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(false);
        }
        let Ok(response) = check(response) else {
            return Ok(false);
        };
        let Ok(sealed) = self.limits.read_download(response) else {
            return Ok(false);
        };
        if i64::try_from(sealed.len()).ok() != Some(record.size_bytes) {
            return Ok(false);
        }
        let Ok(decrypted) = decrypt_chunk(file_key, node_id, index, version, &sealed) else {
            return Ok(false);
        };
        Ok(decrypted.as_slice() == plain
            && blake3::hash(&decrypted).to_hex().to_string() == hash)
    }

    fn fetch(&self, id: Uuid) -> Result<Option<NodeDto>> {
        let resp = self
            .request(self.http.get(self.url(&format!("nodes/{id}"))))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            return Ok(None);
        }
        let node: NodeDto = check(resp)?.json()?;
        // Its details only fit its own id, so without this another item would pass for the one asked for.
        ensure!(node.id == id, "the server returned a different item");
        Ok(Some(node))
    }

    /// Decrypt a node's details, refusing any that this vault did not authenticate.
    fn open(&self, mut dto: NodeDto) -> Result<Node> {
        let version = u64::try_from(dto.version)?;
        let kind = if dto.is_dir {
            NodeKind::Directory
        } else {
            NodeKind::File
        };
        let binding = NodeBinding {
            node_id: dto.id,
            parent_id: dto.parent_id,
            version,
            kind,
        };
        let raw = decode_b64(&dto.encrypted_meta_b64)?;
        let (master_key, own_pq) = match older_keys_for(&self.older, &binding, &raw) {
            Some(keys) => (&keys.master_key, &keys.pq_keypair),
            None => (&self.master_key, &self.pq),
        };
        let SealedMetadata::Verified(sealed) = verify_metadata(master_key, &binding, &raw)?
        else {
            bail!("not authenticated by this vault");
        };
        let pq = if sealed.starts_with(PQ_ENVELOPE_MAGIC) {
            Some(own_pq.as_ref().context("this vault has no PQ key")?)
        } else {
            None
        };
        let (name, file, starred) = if dto.is_dir {
            let meta = match pq {
                Some(pq) => decrypt_node_metadata_pq(&pq.secret, dto.id, version, kind, sealed)?,
                None => decrypt_node_metadata(master_key, dto.id, version, kind, sealed)?,
            };
            match meta {
                NodeMetadata::Directory(directory) => (directory.name, None, directory.starred),
                NodeMetadata::File(_) => bail!("a folder has file details"),
            }
        } else {
            let aad = node_metadata_aad(dto.id, version, kind.as_u8());
            let file = match pq {
                Some(pq) => decrypt_metadata_pq(&pq.secret, sealed, &aad)?,
                None => decrypt_metadata(master_key, sealed, &aad)?,
            };
            let starred = file.starred;
            (file.name.clone(), Some(file), starred)
        };
        dto.chunks.sort_by_key(|c| c.chunk_index);
        Ok(Node {
            id: dto.id,
            parent: dto.parent_id,
            name,
            version,
            updated_at: dto.contents_at.filter(|_| !dto.is_dir).unwrap_or(dto.updated_at),
            file,
            starred,
            chunks: dto.chunks,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base_url)
    }

    fn request(&self, req: RequestBuilder) -> RequestBuilder {
        with_sign_in(req, &self.token, self.folder)
    }
}

fn with_sign_in(req: RequestBuilder, token: &str, folder: Option<Inside>) -> RequestBuilder {
    let req = req.bearer_auth(token);
    match folder {
        Some(Inside { id, key }) => req.header("x-opsdesk-folder", id.to_string()).header("x-opsdesk-folder-key", key),
        None => req,
    }
}

fn check(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let text: String = resp.text().unwrap_or_default().chars().take(300).collect();
    match status {
        StatusCode::CONFLICT => Err(Conflict(text).into()),
        StatusCode::UNAUTHORIZED => Err(Unauthorized.into()),
        _ => Err(ServerStatus::new(status, text).into()),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Each source file has its own, so that the progress of one is never taken for that of another.
fn resume_state_key(master_key: &SecretKey, source_key: &str) -> SecretKey {
    let mut material = Zeroizing::new(Vec::with_capacity(KEY_LEN + source_key.len()));
    material.extend_from_slice(master_key.as_bytes());
    material.extend_from_slice(source_key.as_bytes());
    SecretKey::from_bytes(blake3::derive_key(
        "opsdesk-drive 2026-12 resume upload state v2",
        &material,
    ))
}

fn seal_line<T: Serialize>(key: &SecretKey, kind: &[u8], value: &T) -> Result<Vec<u8>> {
    let json = Zeroizing::new(serde_json::to_vec(value)?);
    let sealed = encrypt_bytes_with_aad(key, &json, kind)?;
    let mut line = encode_b64(&sealed).into_bytes();
    line.push(b'\n');
    Ok(line)
}

fn open_line<T: DeserializeOwned>(key: &SecretKey, kind: &[u8], line: &[u8]) -> Result<T> {
    let text = std::str::from_utf8(line)?.trim();
    let sealed = decode_b64(text)?;
    let json = Zeroizing::new(decrypt_bytes_with_aad(key, &sealed, kind)?);
    Ok(serde_json::from_slice(json.as_slice())?)
}

/// From the photo or video itself if its start says so, or else from its name.
fn taken_at_of(name: &str, start: &[u8]) -> Option<i64> {
    taken_at(&mut Cursor::new(start), name, mime_type_of(name)).ok().flatten()
}

fn is_expired(modified: SystemTime, ttl: Duration) -> bool {
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > ttl)
}

fn cleanup_expired(dir: &Path, fingerprint: &str) {
    let (resume, pieces) = (format!("resume-{fingerprint}-"), format!("pieces-{fingerprint}-"));
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let ttl = match name {
            _ if name.starts_with(&resume) && name.ends_with(".jsonl") => RESUME_TTL,
            _ if name.starts_with(&pieces) => PIECES_TTL,
            _ => continue,
        };
        let Some(modified) = entry.metadata().ok().and_then(|meta| meta.modified().ok()) else {
            continue;
        };
        if is_expired(modified, ttl) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

fn create_journal(path: &Path, key: &SecretKey, header: &ResumeHeader) -> Result<ActiveJournal> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(path)?;
    file.write_all(&seal_line(key, HEADER_RECORD, header)?)?;
    file.flush()?;
    Ok(ActiveJournal {
        file,
        reserved: HashSet::new(),
    })
}

fn open_append(path: &Path, needs_newline: bool) -> Result<File> {
    let mut file = OpenOptions::new().append(true).open(path)?;
    if needs_newline {
        file.write_all(b"\n")?;
    }
    Ok(file)
}

fn load_resume(
    path: &Path,
    key: &SecretKey,
    version: u64,
    stamp: FileStamp,
) -> Option<LoadedResume> {
    let meta = fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?;
    if is_expired(modified, RESUME_TTL) {
        let _ = fs::remove_file(path);
        return None;
    }
    let file = File::open(path).ok()?;
    let mut reader = BufReader::new(file);
    let mut line = Vec::new();
    match reader.read_until(b'\n', &mut line) {
        Ok(0) | Err(_) => {
            let _ = fs::remove_file(path);
            return None;
        }
        Ok(_) => {}
    }
    if line.last() != Some(&b'\n') {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    }
    let mut offset = line.len() as u64;
    let header: ResumeHeader = match open_line(key, HEADER_RECORD, &line) {
        Ok(header) => header,
        Err(_) => {
            drop(reader);
            let _ = fs::remove_file(path);
            return None;
        }
    };
    if header.version != version || header.stamp != stamp {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    }
    let Ok(raw_key) = decode_b64(&header.file_key_b64).map(Zeroizing::new) else {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    };
    let Ok(raw_key) = <[u8; KEY_LEN]>::try_from(raw_key.as_slice()).map(Zeroizing::new) else {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    };
    let file_key = SecretKey::from_bytes(*raw_key);
    let mut chunks = HashMap::new();
    let mut reserved = HashSet::new();
    let mut needs_newline = false;
    loop {
        let line_start = offset;
        line.clear();
        let read = match reader.read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(read) => read,
            Err(_) => {
                drop(reader);
                let _ = fs::remove_file(path);
                return None;
            }
        };
        offset += read as u64;
        let complete_line = line.last() == Some(&b'\n');
        let record: ResumeChunk = match open_line(key, CHUNK_RECORD, &line) {
            Ok(record) => record,
            Err(_) if !complete_line => {
                // A crash can leave a partial last line: drop just that unfinished
                // record so the chunks before it stay resumable.
                drop(reader);
                let truncated = OpenOptions::new()
                    .write(true)
                    .open(path)
                    .and_then(|file| file.set_len(line_start));
                if truncated.is_err() {
                    let _ = fs::remove_file(path);
                    return None;
                }
                break;
            }
            Err(_) => {
                drop(reader);
                let _ = fs::remove_file(path);
                return None;
            }
        };
        let Ok(nonce) = decode_b64(&record.nonce_b64) else {
            drop(reader);
            let _ = fs::remove_file(path);
            return None;
        };
        let Ok(nonce) = <[u8; NONCE_LEN]>::try_from(nonce.as_slice()) else {
            drop(reader);
            let _ = fs::remove_file(path);
            return None;
        };
        if i32::try_from(record.index).is_err() || record.size_bytes <= 0 || record.hash.is_empty()
        {
            drop(reader);
            let _ = fs::remove_file(path);
            return None;
        }
        if !reserved.insert(nonce) {
            drop(reader);
            let _ = fs::remove_file(path);
            return None;
        }
        chunks.insert(record.index, record);
        if !complete_line {
            needs_newline = true;
            break;
        }
    }
    Some(LoadedResume {
        node_id: header.node_id,
        file_key,
        chunks,
        reserved,
        needs_newline,
    })
}

fn encrypt_new_chunk(
    file_key: &SecretKey,
    node_id: Uuid,
    index: u32,
    version: u64,
    plaintext: &[u8],
    hash: &str,
    journal: Option<&Mutex<ActiveJournal>>,
) -> Result<(Vec<u8>, ResumeChunk)> {
    loop {
        let sealed = encrypt_chunk(file_key, node_id, index, version, plaintext)?;
        ensure!(sealed.len() > NONCE_LEN, "the chunk envelope is too short");
        let nonce: [u8; NONCE_LEN] = sealed[1..1 + NONCE_LEN]
            .try_into()
            .map_err(|_| anyhow!("the chunk envelope is too short"))?;
        let fresh = match journal {
            Some(journal) => lock(journal).reserved.insert(nonce),
            None => true,
        };
        if !fresh {
            continue;
        }
        let record = ResumeChunk {
            index,
            blob_id: Uuid::new_v4(),
            hash: hash.to_string(),
            nonce_b64: encode_b64(&nonce),
            size_bytes: i64::try_from(sealed.len())?,
        };
        return Ok((sealed, record));
    }
}

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kept_pieces_stay_within_the_size_of_a_files_details() {
        let count = 1000u32;
        // Every piece of the contents before has one of many keys.
        let keys: Vec<SecretKey> = (0..40).map(|_| generate_key()).collect();
        let file = FileMetadata {
            name: "disk.vhdx".into(),
            size_bytes: u64::from(count) * CHUNK_SIZE as u64,
            mime_type: String::new(),
            file_key: generate_key(),
            blake3_hash: String::new(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            other: Default::default(),
            piece_hashes: Default::default(),
            earlier: keys
                .iter()
                .enumerate()
                .map(|(at, key)| EarlierPieces {
                    file_key: key.clone(),
                    version: at as u64 + 1,
                    pieces: (0..count).filter(|i| *i as usize % 41 == at).map(|i| (i, 1)).collect(),
                })
                .collect(),
        };
        let chunk = |i: u32| ChunkRef { chunk_index: i as i32, blob_id: Uuid::new_v4(), size_bytes: 1 };
        let chunks: Vec<ChunkRef> = (0..count).map(chunk).collect();
        let hash = |i: u32| *blake3::hash(&i.to_be_bytes()).as_bytes();
        let node = Node {
            id: Uuid::new_v4(),
            parent: None,
            name: file.name.clone(),
            version: 60,
            updated_at: 0,
            file: Some(file.clone()),
            starred: false,
            chunks: chunks.clone(),
        };
        let mut reuse = Reuse {
            before: Some(Before { node, hashes: (0..count).map(hash).collect() }),
            earlier: Vec::new(),
        };
        let mut kept = 0;
        for i in 0..count {
            if i % 97 == 0 {
                assert!(reuse.take(i, &hash(i + 1)).is_none(), "changed");
            } else if let Some(chunk) = reuse.take(i, &hash(i)) {
                assert_eq!(chunk.blob_id, chunks[i as usize].blob_id);
                kept += 1;
            }
        }
        assert!(kept >= Reuse::MAX_RUNS);
        assert_eq!(reuse.earlier.len(), Reuse::MAX_KEYS);
        let runs: usize = reuse.earlier.iter().map(|earlier| earlier.pieces.len()).sum();
        assert_eq!(runs, Reuse::MAX_RUNS);
        assert!(reuse.take(count, &hash(count)).is_none(), "longer than before");

        // What is kept opens with the keys it had.
        let now = FileMetadata { earlier: reuse.earlier, ..file.clone() };
        for earlier in &now.earlier {
            for &(first, count) in &earlier.pieces {
                for i in first..first + count {
                    assert_eq!(now.piece_key(61, i), file.piece_key(60, i));
                }
            }
        }
        assert!(serde_json::to_vec(&now).unwrap().len() < 6000);
    }

    #[test]
    fn refuses_plain_http_to_other_computers() {
        for url in [
            "http://drive.example.com",
            "http://192.168.1.25:8080",
            "http://192.168.1.1.example.com",
            "http://localhost@example.com",
        ] {
            let err = Vault::unlock(url, "token", "pw")
                .err()
                .expect("plain HTTP to another computer must be refused");
            assert!(err.to_string().contains("would not be encrypted"), "{url}: {err:#}");
        }
    }

    #[test]
    #[cfg(not(windows))]
    fn resume_journal_lines_are_authenticated_and_stamp_matched() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume.jsonl");
        let key = SecretKey::from_bytes([7u8; KEY_LEN]);
        let stamp = FileStamp {
                size: 123,
                modified: 456,
        };
        let active = create_journal(
                &path,
                &key,
                &ResumeHeader {
                    node_id: Uuid::new_v4(),
                    version: 1,
                    file_key_b64: Zeroizing::new(encode_b64(&[8u8; KEY_LEN])),
                    stamp,
                },
        )
        .unwrap();
        drop(active.file);
        assert!(load_resume(&path, &key, 1, stamp).is_some());
        assert!(load_resume(
                &path,
                &key,
                1,
                FileStamp {
                    size: 124,
                    modified: 456,
                }
        )
        .is_none());
        assert!(!path.exists());
    }

    #[test]
    #[cfg(not(windows))]
    fn damaged_resume_journal_is_not_partially_reused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume.jsonl");
        let key = SecretKey::from_bytes([9u8; KEY_LEN]);
        let stamp = FileStamp {
                size: 10,
                modified: 20,
        };
        let mut file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
        file.write_all(
                &seal_line(
                    &key,
                    CHUNK_RECORD,
                    &ResumeHeader {
                        node_id: Uuid::new_v4(),
                        version: 1,
                        file_key_b64: Zeroizing::new(encode_b64(&[10u8; KEY_LEN])),
                        stamp,
                    },
                )
                .unwrap(),
        )
        .unwrap();
        file.write_all(b"damaged\n").unwrap();
        drop(file);
        assert!(load_resume(&path, &key, 1, stamp).is_none());
        assert!(!path.exists());
    }

    #[test]
    #[cfg(not(windows))]
    fn resume_journal_accepts_a_complete_final_line_without_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume.jsonl");
        let key = SecretKey::from_bytes([11u8; KEY_LEN]);
        let stamp = FileStamp { size: 10, modified: 20 };
        let active = create_journal(
            &path,
            &key,
            &ResumeHeader {
                node_id: Uuid::new_v4(),
                version: 1,
                file_key_b64: Zeroizing::new(encode_b64(&[12u8; KEY_LEN])),
                stamp,
            },
        )
        .unwrap();
        drop(active.file);
        let first = ResumeChunk {
            index: 0,
            blob_id: Uuid::new_v4(),
            hash: "hash-0".to_string(),
            nonce_b64: encode_b64(&[1u8; NONCE_LEN]),
            size_bytes: 50,
        };
        let second = ResumeChunk {
            index: 1,
            blob_id: Uuid::new_v4(),
            hash: "hash-1".to_string(),
            nonce_b64: encode_b64(&[2u8; NONCE_LEN]),
            size_bytes: 50,
        };
        let mut line = seal_line(&key, CHUNK_RECORD, &first).unwrap();
        assert_eq!(line.pop(), Some(b'\n'));
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&line).unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 1);
        assert!(loaded.needs_newline);
        let mut file = open_append(&path, loaded.needs_newline).unwrap();
        file.write_all(&seal_line(&key, CHUNK_RECORD, &second).unwrap()).unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 2);
        assert!(!loaded.needs_newline);
    }

    #[test]
    #[cfg(not(windows))]
    fn resume_journal_drops_an_unfinished_final_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("resume.jsonl");
        let key = SecretKey::from_bytes([13u8; KEY_LEN]);
        let stamp = FileStamp { size: 10, modified: 20 };
        let active = create_journal(
            &path,
            &key,
            &ResumeHeader {
                node_id: Uuid::new_v4(),
                version: 1,
                file_key_b64: Zeroizing::new(encode_b64(&[14u8; KEY_LEN])),
                stamp,
            },
        )
        .unwrap();
        drop(active.file);
        let first = ResumeChunk {
            index: 0,
            blob_id: Uuid::new_v4(),
            hash: "hash-0".to_string(),
            nonce_b64: encode_b64(&[3u8; NONCE_LEN]),
            size_bytes: 50,
        };
        let second = ResumeChunk {
            index: 1,
            blob_id: Uuid::new_v4(),
            hash: "hash-1".to_string(),
            nonce_b64: encode_b64(&[4u8; NONCE_LEN]),
            size_bytes: 50,
        };
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&seal_line(&key, CHUNK_RECORD, &first).unwrap()).unwrap();
        file.write_all(b"partial").unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 1);
        assert!(!loaded.needs_newline);
        let mut file = open_append(&path, loaded.needs_newline).unwrap();
        file.write_all(&seal_line(&key, CHUNK_RECORD, &second).unwrap()).unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 2);
    }

    #[test]
    fn resume_journals_belong_to_one_file_and_lines_to_one_kind() {
        let master = SecretKey::from_bytes([5u8; KEY_LEN]);
        let (a, b) = (resume_state_key(&master, "a.bin"), resume_state_key(&master, "b.bin"));
        let line = seal_line(&a, CHUNK_RECORD, &1u32).unwrap();
        assert_eq!(open_line::<u32>(&a, CHUNK_RECORD, &line).unwrap(), 1);
        assert!(open_line::<u32>(&b, CHUNK_RECORD, &line).is_err());
        assert!(open_line::<u32>(&a, HEADER_RECORD, &line).is_err());
    }
}
