//! Encrypted access to the drive server: everything is encrypted and checked on this side.

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    ops::Range,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use drive_core::{
    seal_share,
    authenticate_metadata, decode_b64, decrypt_bytes, decrypt_chunk, decrypt_stored_chunk, decrypt_metadata, decrypt_metadata_pq,
    decrypt_node_metadata, decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64,
    encrypt_bytes, encrypt_chunk, encrypt_metadata, encrypt_metadata_pq, encrypt_node_metadata,
    encrypt_node_metadata_pq, generate_key, node_metadata_aad, read_chunk_into, unwrap_master_key,
    unwrap_master_key_with_kek, validate_server_url, verify_metadata, CoreError,
    DirectoryMetadata, EncryptedMasterKey, FileMetadata, NodeBinding, NodeKind, NodeMetadata,
    PqKeyPair, PqPublicKey, SealedMetadata, SecretKey, CHUNK_SIZE, KEY_LEN, NONCE_LEN,
    PQ_ENVELOPE_MAGIC,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    StatusCode,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    settings::Settings,
    transfer::{Limits, map_parallel, map_parallel_each, send_with_retry, window},
};

const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The server answers a wait within 25 seconds.
const WAIT_REQUEST_TIMEOUT: Duration = Duration::from_secs(40);
/// Unfinished uploads are forgotten after a day without progress.
const RESUME_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Deserialize)]
struct KeyStoreDto {
    salt_b64: String,
    wrapped_master_key_b64: String,
    pq_public_key_b64: Option<String>,
    wrapped_pq_secret_key_b64: Option<String>,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ResumeHeader {
    node_id: Uuid,
    version: u64,
    file_key_b64: String,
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
        self.file.write_all(&seal_line(state_key, record)?)?;
        self.file.flush()?;
        Ok(())
    }
}

enum BatchItem {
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
    pub contents: Zeroizing<Vec<u8>>,
    pub unchanged: F,
}

struct PreparedUpload {
    id: Uuid,
    parent: Option<Uuid>,
    version: u64,
    name: String,
    file_key: SecretKey,
    hash: String,
    size_bytes: u64,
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
    updated_at: i64,
    deleted_at: Option<i64>,
}

#[derive(Deserialize)]
struct ChangesDto {
    latest_seq: i64,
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
    starred: bool,
    chunks: Vec<ChunkRef>,
}

impl Node {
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

/// The local file changed while it was being uploaded, so nothing was saved.
#[derive(Debug)]
pub struct ChangedDuringUpload;

impl std::fmt::Display for ChangedDuringUpload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the file changed while it was being uploaded")
    }
}

impl std::error::Error for ChangedDuringUpload {}

pub struct Vault {
    http: Client,
    base_url: String,
    token: String,
    master_key: SecretKey,
    pq: Option<PqKeyPair>,
    limits: Arc<Limits>,
    data_dir: Option<PathBuf>,
}

#[derive(Deserialize)]
struct ShareCreated {
    id: Uuid,
}

impl Vault {
    /// Create a public link to the stored version of a file. The key after the `#` stays with
    /// whoever has the link; the server never sees it.
    pub fn share(&self, node: &Node) -> Result<String> {
        let file = node.file.as_ref().context("folders cannot be shared yet")?;
        let sealed = seal_share(file, node.version)?;
        let req = self.request(self.http.post(self.url("shares"))).json(&serde_json::json!({
            "node_id": node.id,
            "encrypted_payload_b64": sealed.encrypted_payload_b64,
        }));
        let created: ShareCreated = check(req.send()?)?.json()?;
        Ok(format!("{}/s/{}#{}", self.base_url, created.id, sealed.link_key))
    }

    /// Open a vault protected by a password alone, using the server's API token.
    pub fn unlock(server_url: &str, token: &str, password: &str) -> Result<Self> {
        Self::open_with(server_url, token, |wrapped| {
            let master_key = unwrap_master_key(password, wrapped)?;
            Ok((master_key, derive_kek(password, &wrapped.salt)?))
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
        let base_url = validate_server_url(server_url)?.base_url;
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;
        let keys: KeyStoreDto = check(
            http.get(format!("{base_url}/api/v1/keystore/default"))
                .bearer_auth(token)
                .send()?,
        )?
        .json()?;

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
        Ok(Self {
            http,
            base_url,
            token: token.to_string(),
            master_key,
            pq,
            limits: Arc::new(Limits::from_settings(&Settings::load())),
            data_dir: None,
        })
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

    /// Identifies this vault without revealing its key.
    pub fn fingerprint(&self) -> String {
        blake3::derive_key(
            "opsdesk-drive 2026-12 vault fingerprint v1",
            self.master_key.as_bytes(),
        )[..8]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect()
    }

    /// Key for a local, encrypted state file belonging to this vault and no other.
    pub fn local_state_key(&self, purpose: &str) -> SecretKey {
        SecretKey::from_bytes(blake3::derive_key(purpose, self.master_key.as_bytes()))
    }

    /// Number of the latest change on the server.
    pub fn latest_change(&self) -> Result<i64> {
        let req = self.request(self.http.get(self.url("sync/changes?since=0&limit=1")));
        Ok(check(req.send()?)?.json::<ChangesDto>()?.latest_seq)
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
        let mut offset = range.start;
        let mut piece_offset = range.start;
        // A limited download already has to wait for its data, so one chunk at a time keeps
        // the first piece from waiting behind the whole batch.
        let batch = if self.limits.download_limited() {
            1
        } else {
            window()
        };
        while offset < end {
            let mut jobs = Vec::new();
            while offset < end && jobs.len() < batch {
                let index = offset / chunk_len;
                let start = index * chunk_len;
                let chunk = &node.chunks[index as usize];
                ensure!(
                    u64::try_from(chunk.chunk_index).ok() == Some(index),
                    "the server returned chunks out of order"
                );
                jobs.push((index, start, chunk.clone()));
                offset = end.min(start + chunk_len);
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
                let plain = Zeroizing::new(decrypt_stored_chunk(
                    &file.file_key,
                    node.id,
                    *index as u32,
                    node.content_version(),
                    &sealed,
                )?);
                ensure!(
                    plain.len() as u64 == chunk_len.min(file.size_bytes - start),
                    "a chunk has the wrong size"
                );
                Ok(plain)
            })?;

            for (job, plain) in jobs.iter().zip(plains.iter()) {
                let (_, start, _) = *job;
                let stop = end.min(start + chunk_len);
                let piece_start = piece_offset.max(start);
                sink(
                    piece_start,
                    &plain[(piece_start - start) as usize..(stop - start) as usize],
                )?;
                piece_offset = stop;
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
        self.put_file_resumable(id, parent, version, name, contents, unchanged, None)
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
        mut contents: impl Read,
        unchanged: impl FnOnce() -> bool,
        resume: Option<(&str, FileStamp)>,
    ) -> Result<Node> {
        let state_key = resume_state_key(&self.master_key);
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
                    file_key_b64: encode_b64(file_key.as_bytes()),
                    stamp,
                };
                if let Ok(active) = create_journal(&path, &state_key, &header) {
                    resume_path = Some(path);
                    journal = Some(Mutex::new(active));
                }
            }
        }

        let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut hasher = blake3::Hasher::new();
        let (mut size_bytes, mut chunks) = (0u64, Vec::new());
        let mut mismatched = false;
        loop {
            let mut batch = Vec::new();
            while batch.len() < window() {
                let filled = read_chunk_into(&mut contents, &mut buf)?;
                if filled == 0 {
                    break;
                }
                let plain = &buf[..filled];
                hasher.update(plain);
                size_bytes += filled as u64;
                let index = u32::try_from(chunks.len() + batch.len())?;
                let hash = blake3::hash(plain).to_hex().to_string();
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
        let starred = version > 1 && self.node(id)?.starred;
        let file = FileMetadata {
            name: name.to_string(),
            size_bytes,
            mime_type: "application/octet-stream".to_string(),
            file_key,
            blake3_hash: hasher.finalize().to_hex().to_string(),
            content_version: None,
            starred,
        };
        let result = self.commit(node_id, parent, version, NodeMetadata::File(file), chunks);
        match result {
            Ok(node) => {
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
                    file_key,
                    hash,
                    size_bytes,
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
                let starred = if upload.version > 1 {
                    self.node(upload.id)?.starred
                } else {
                    false
                };
                let file = FileMetadata {
                    name: upload.name.clone(),
                    size_bytes: upload.size_bytes,
                    mime_type: "application/octet-stream".to_string(),
                    file_key: upload.file_key.clone(),
                    blake3_hash: upload.hash.clone(),
                    content_version: None,
                    starred,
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

    /// Delete one item. Deleting something already gone succeeds.
    pub fn delete(&self, id: Uuid) -> Result<()> {
        let resp = self
            .request(self.http.delete(self.url(&format!("nodes/{id}"))))
            .send()?;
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
        Ok(Some(check(resp)?.json()?))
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
        let SealedMetadata::Verified(sealed) = verify_metadata(&self.master_key, &binding, &raw)?
        else {
            bail!("not authenticated by this vault");
        };
        let pq = if sealed.starts_with(PQ_ENVELOPE_MAGIC) {
            Some(self.pq.as_ref().context("this vault has no PQ key")?)
        } else {
            None
        };
        let (name, file, starred) = if dto.is_dir {
            let meta = match pq {
                Some(pq) => decrypt_node_metadata_pq(&pq.secret, dto.id, version, kind, sealed)?,
                None => decrypt_node_metadata(&self.master_key, dto.id, version, kind, sealed)?,
            };
            match meta {
                NodeMetadata::Directory(directory) => (directory.name, None, directory.starred),
                NodeMetadata::File(_) => bail!("a folder has file details"),
            }
        } else {
            let aad = node_metadata_aad(dto.id, version, kind.as_u8());
            let file = match pq {
                Some(pq) => decrypt_metadata_pq(&pq.secret, sealed, &aad)?,
                None => decrypt_metadata(&self.master_key, sealed, &aad)?,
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
            updated_at: dto.updated_at,
            file,
            starred,
            chunks: dto.chunks,
        })
    }

    fn url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base_url)
    }

    fn request(&self, req: RequestBuilder) -> RequestBuilder {
        req.bearer_auth(&self.token)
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
        StatusCode::UNAUTHORIZED => bail!("signed out; open OpsDesk Drive to sign in again"),
        _ => bail!("the server answered {status}: {text}"),
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn resume_state_key(master_key: &SecretKey) -> SecretKey {
    SecretKey::from_bytes(blake3::derive_key(
        "opsdesk-drive 2026-12 resume upload state v1",
        master_key.as_bytes(),
    ))
}

fn seal_line<T: Serialize>(key: &SecretKey, value: &T) -> Result<Vec<u8>> {
    let json = serde_json::to_vec(value)?;
    let sealed = encrypt_bytes(key, &json)?;
    let mut line = encode_b64(&sealed).into_bytes();
    line.push(b'\n');
    Ok(line)
}

fn open_line<T: DeserializeOwned>(key: &SecretKey, line: &[u8]) -> Result<T> {
    let text = std::str::from_utf8(line)?.trim();
    let sealed = decode_b64(text)?;
    let json = Zeroizing::new(decrypt_bytes(key, &sealed)?);
    Ok(serde_json::from_slice(json.as_slice())?)
}

fn is_expired(modified: SystemTime) -> bool {
    SystemTime::now()
        .duration_since(modified)
        .is_ok_and(|age| age > RESUME_TTL)
}

fn cleanup_expired(dir: &Path, fingerprint: &str) {
    let prefix = format!("resume-{fingerprint}-");
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !name.starts_with(&prefix) || !name.ends_with(".jsonl") {
            continue;
        }
        let Some(modified) = entry.metadata().ok().and_then(|meta| meta.modified().ok()) else {
            continue;
        };
        if is_expired(modified) {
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
    file.write_all(&seal_line(key, header)?)?;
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
    if is_expired(modified) {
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
    let header: ResumeHeader = match open_line(key, &line) {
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
    let Ok(raw_key) = decode_b64(&header.file_key_b64) else {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    };
    let Ok(raw_key) = <[u8; KEY_LEN]>::try_from(raw_key.as_slice()) else {
        drop(reader);
        let _ = fs::remove_file(path);
        return None;
    };
    let file_key = SecretKey::from_bytes(raw_key);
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
        let record: ResumeChunk = match open_line(key, &line) {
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
    fn refuses_plain_http_to_public_servers() {
        for url in [
            "http://drive.example.com",
            "http://192.168.1.1.example.com",
            "http://localhost@example.com",
        ] {
            let err = Vault::unlock(url, "token", "pw")
                .err()
                .expect("plain HTTP to a public host must be refused");
            assert!(err.to_string().contains("plain http://"), "{url}: {err:#}");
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
                    file_key_b64: encode_b64(&[8u8; KEY_LEN]),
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
                    &ResumeHeader {
                        node_id: Uuid::new_v4(),
                        version: 1,
                        file_key_b64: encode_b64(&[10u8; KEY_LEN]),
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
                file_key_b64: encode_b64(&[12u8; KEY_LEN]),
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
        let mut line = seal_line(&key, &first).unwrap();
        assert_eq!(line.pop(), Some(b'\n'));
        let mut file = OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(&line).unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 1);
        assert!(loaded.needs_newline);
        let mut file = open_append(&path, loaded.needs_newline).unwrap();
        file.write_all(&seal_line(&key, &second).unwrap()).unwrap();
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
                file_key_b64: encode_b64(&[14u8; KEY_LEN]),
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
        file.write_all(&seal_line(&key, &first).unwrap()).unwrap();
        file.write_all(b"partial").unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 1);
        assert!(!loaded.needs_newline);
        let mut file = open_append(&path, loaded.needs_newline).unwrap();
        file.write_all(&seal_line(&key, &second).unwrap()).unwrap();
        drop(file);
        let loaded = load_resume(&path, &key, 1, stamp).unwrap();
        assert_eq!(loaded.chunks.len(), 2);
    }
}
