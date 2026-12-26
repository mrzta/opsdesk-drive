//! Encrypted access to the drive server: everything is encrypted and checked on this side.

use std::{
    collections::HashMap,
    io::Read,
    ops::Range,
    sync::Arc,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use drive_core::{
    seal_share,
    authenticate_metadata, decode_b64, decrypt_chunk, decrypt_metadata, decrypt_metadata_pq,
    decrypt_node_metadata, decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64,
    encrypt_chunk, encrypt_metadata, encrypt_metadata_pq, encrypt_node_metadata,
    encrypt_node_metadata_pq, generate_key, node_metadata_aad, read_chunk_into, unwrap_master_key,
    unwrap_master_key_with_kek, validate_server_url, verify_metadata, CoreError,
    DirectoryMetadata, EncryptedMasterKey, FileMetadata, NodeBinding, NodeKind, NodeMetadata,
    PqKeyPair, PqPublicKey, SealedMetadata, SecretKey, CHUNK_SIZE, KEY_LEN, PQ_ENVELOPE_MAGIC,
};
use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    settings::Settings,
    transfer::{Limits, map_parallel, send_with_retry, window},
};

const NODE_REQUEST_TIMEOUT: Duration = Duration::from_secs(30 * 60);
/// The server answers a wait within 25 seconds.
const WAIT_REQUEST_TIMEOUT: Duration = Duration::from_secs(40);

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
        })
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
                let (index, start, chunk) = job;
                let response = send_with_retry(|| {
                    let req =
                        self.request(self.http.get(self.url(&format!("blobs/{}", chunk.blob_id))));
                    Ok(req.send()?)
                })?;
                let sealed = self.limits.read_download(check(response)?)?;
                let plain = Zeroizing::new(decrypt_chunk(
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
        mut contents: impl Read,
        unchanged: impl FnOnce() -> bool,
    ) -> Result<Node> {
        let file_key = generate_key();
        let mut buf = Zeroizing::new(vec![0u8; CHUNK_SIZE]);
        let mut hasher = blake3::Hasher::new();
        let (mut size_bytes, mut chunks) = (0u64, Vec::new());
        loop {
            let mut batch = Vec::new();
            while batch.len() < window() {
                let filled = read_chunk_into(&mut contents, &mut buf)?;
                if filled == 0 {
                    break;
                }
                hasher.update(&buf[..filled]);
                size_bytes += filled as u64;
                let index = u32::try_from(chunks.len() + batch.len())?;
                let sealed = encrypt_chunk(&file_key, id, index, version, &buf[..filled])?;
                batch.push((
                    ChunkRef {
                        chunk_index: i32::try_from(index)?,
                        blob_id: Uuid::new_v4(),
                        size_bytes: sealed.len() as i64,
                    },
                    sealed,
                ));
            }
            if batch.is_empty() {
                break;
            }
            map_parallel(&batch, &|(chunk, sealed)| {
                self.limits.before_upload(sealed.len() as u64);
                let url = self.url(&format!("blobs/{}", chunk.blob_id));
                check(send_with_retry(|| {
                    Ok(self.request(self.http.put(&url)).body(sealed.clone()).send()?)
                })?)?;
                Ok(())
            })?;
            chunks.extend(batch.into_iter().map(|(chunk, _)| chunk));
        }
        if !unchanged() {
            return Err(ChangedDuringUpload.into());
        }
        let file = FileMetadata {
            name: name.to_string(),
            size_bytes,
            mime_type: "application/octet-stream".to_string(),
            file_key,
            blake3_hash: hasher.finalize().to_hex().to_string(),
            content_version: None,
        };
        self.commit(id, parent, version, NodeMetadata::File(file), chunks)
    }

    pub fn put_folder(&self, id: Uuid, parent: Option<Uuid>, name: &str) -> Result<Node> {
        let now = now();
        let meta = DirectoryMetadata {
            name: name.to_string(),
            created_at: now,
            updated_at: now,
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
        let (name, file) = if dto.is_dir {
            let meta = match pq {
                Some(pq) => decrypt_node_metadata_pq(&pq.secret, dto.id, version, kind, sealed)?,
                None => decrypt_node_metadata(&self.master_key, dto.id, version, kind, sealed)?,
            };
            (meta.name().to_string(), None)
        } else {
            let aad = node_metadata_aad(dto.id, version, kind.as_u8());
            let file = match pq {
                Some(pq) => decrypt_metadata_pq(&pq.secret, sealed, &aad)?,
                None => decrypt_metadata(&self.master_key, sealed, &aad)?,
            };
            (file.name.clone(), Some(file))
        };
        dto.chunks.sort_by_key(|c| c.chunk_index);
        Ok(Node {
            id: dto.id,
            parent: dto.parent_id,
            name,
            version,
            updated_at: dto.updated_at,
            file,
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
}
