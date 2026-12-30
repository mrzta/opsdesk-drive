//! Read-only integrity verification of every stored item and kept version.
//!
//! Nothing is written to the server. A full check authenticates and opens all metadata, downloads
//! and authenticates every chunk, and verifies the recorded BLAKE3 digest. `--quick` only checks
//! that each blob exists with the size recorded for it. `--resume` keeps local progress so an
//! interrupted check continues where it stopped.

use std::{
    collections::{BTreeSet, HashMap},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use drive_core::{
    decode_b64, decrypt_metadata, decrypt_metadata_pq, decrypt_node_metadata,
    decrypt_node_metadata_pq, node_metadata_aad, verify_metadata, FileMetadata,
    NodeBinding, NodeKind, NodeMetadata, SealedMetadata, VaultKeys, PQ_ENVELOPE_MAGIC,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    client::{ApiError, ChunkRefDto, DriveApiClient, NodeResponse},
    decrypt_node_summary, fetch_and_unlock_vault, resolve_display_path, UnlockedVault,
};

const STATE_FORMAT: &str = "opsdesk-drive-verify-state-v1";

pub struct VerifyOptions<'a> {
    pub quick: bool,
    pub resume: bool,
    pub state_path: Option<&'a Path>,
}

type DecodedNodes = HashMap<Uuid, (Option<Uuid>, &'static str, u64, String)>;

trait BlobSource {
    fn head_blob(&self, blob_id: Uuid) -> std::result::Result<Option<u64>, ApiError>;
    fn get_blob(&self, blob_id: Uuid) -> std::result::Result<Vec<u8>, ApiError>;
}

struct ApiBlobs<'a>(&'a DriveApiClient);

impl BlobSource for ApiBlobs<'_> {
    fn head_blob(&self, blob_id: Uuid) -> std::result::Result<Option<u64>, ApiError> {
        self.0.head_blob(blob_id)
    }

    fn get_blob(&self, blob_id: Uuid) -> std::result::Result<Vec<u8>, ApiError> {
        self.0.get_blob(blob_id)
    }
}

enum OpenedMeta {
    File(Box<FileMetadata>),
    Directory,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct UnitCheck {
    checked_chunks: usize,
    issues: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
struct VerifyState {
    format: String,
    server: String,
    completed: BTreeSet<String>,
}

impl VerifyState {
    fn new(server: &str) -> Self {
        Self {
            format: STATE_FORMAT.to_string(),
            server: server.to_string(),
            completed: BTreeSet::new(),
        }
    }
}

struct ResumeTracker {
    enabled: bool,
    path: PathBuf,
    state: VerifyState,
}

impl ResumeTracker {
    fn new(api: &DriveApiClient, resume: bool, state_path: Option<&Path>) -> Result<Self> {
        let path = state_path
            .map(Path::to_path_buf)
            .unwrap_or_else(|| default_state_path(api));
        let state = if resume {
            load_state(&path, api.base_url())?
        } else {
            VerifyState::new(api.base_url())
        };
        Ok(Self {
            enabled: resume,
            path,
            state,
        })
    }

    fn is_done(&self, key: &str) -> bool {
        self.enabled && self.state.completed.contains(key)
    }

    fn mark_done(&mut self, key: String) -> Result<()> {
        if self.enabled {
            self.state.completed.insert(key);
            save_state(&self.path, &self.state)?;
        }
        Ok(())
    }

    fn finish_run(&self) -> Result<()> {
        if !self.enabled {
            return Ok(());
        }
        match fs::remove_file(&self.path) {
            Ok(()) => Ok(()),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err).with_context(|| {
                format!("could not remove verify progress file {}", self.path.display())
            }),
        }
    }
}

#[derive(Debug)]
struct Issue {
    item: String,
    message: String,
}

#[derive(Default)]
struct VerifyTally {
    checked_nodes: usize,
    checked_versions: usize,
    checked_chunks: usize,
    skipped: usize,
    issues: Vec<Issue>,
}

pub fn cmd_verify(
    api: &DriveApiClient,
    password: Option<&str>,
    options: VerifyOptions<'_>,
) -> Result<()> {
    let vault = match password.filter(|pw| !pw.is_empty()) {
        Some(pw) => match fetch_and_unlock_vault(api, pw) {
            Ok(vault) => Some(vault),
            Err(err) if options.quick => {
                eprintln!("warning: could not open the keystore ({err:#}); items will be shown by ID");
                None
            }
            Err(err) => return Err(err),
        },
        None if options.quick => None,
        None => bail!("the vault password is required to check authentication and hashes"),
    };

    let live = api.list_nodes().context("could not list stored items")?;
    let trash_items = api.list_trash().context("could not list items in the trash")?;
    let mut trash = Vec::with_capacity(trash_items.len());
    for item in trash_items {
        let node = api
            .get_node(item.id)
            .with_context(|| format!("could not read trashed item {}", item.id))?;
        trash.push(node);
    }

    let labels = build_labels(vault.as_ref(), live.iter().chain(trash.iter()));
    let source = ApiBlobs(api);
    let mut progress = ResumeTracker::new(api, options.resume, options.state_path)?;
    let mut tally = VerifyTally::default();

    for (scope, node) in live
        .iter()
        .map(|node| ("live", node))
        .chain(trash.iter().map(|node| ("trash", node)))
    {
        let key = format!("{scope}:{}:{}", node.id, node.version);
        if progress.is_done(&key) {
            tally.skipped += 1;
            continue;
        }
        let check = check_unit(vault.as_ref(), options.quick, node, &source);
        let label = label_for(&labels, node.id);
        record_check(&mut tally, &mut progress, key, label, check, false)?;
    }

    for node in live.iter().chain(trash.iter()).filter(|node| !node.is_dir) {
        let base_label = label_for(&labels, node.id);
        let versions = match api.list_versions(node.id) {
            Ok(versions) => versions,
            Err(err) => {
                tally.issues.push(Issue {
                    item: base_label,
                    message: format!("could not read the list of earlier versions ({err})"),
                });
                continue;
            }
        };
        for version in versions {
            let version_number = match u64::try_from(version.version) {
                Ok(number) if number >= 1 => number,
                _ => {
                    tally.issues.push(Issue {
                        item: base_label.clone(),
                        message: format!(
                            "an earlier version has an invalid version number ({})",
                            version.version
                        ),
                    });
                    continue;
                }
            };
            let key = format!("version:{}:{version_number}", node.id);
            if progress.is_done(&key) {
                tally.skipped += 1;
                continue;
            }
            let label = format!("{base_label} (version {version_number})");
            let check = match api.get_version(node.id, version_number) {
                Ok(version_node) => check_unit(vault.as_ref(), options.quick, &version_node, &source),
                Err(ApiError::NotFound { .. }) => UnitCheck {
                    checked_chunks: 0,
                    issues: vec!["this earlier version is missing on the server".to_string()],
                },
                Err(err) => UnitCheck {
                    checked_chunks: 0,
                    issues: vec![format!("this earlier version could not be downloaded ({err})")],
                },
            };
            record_check(&mut tally, &mut progress, key, label, check, true)?;
        }
    }

    progress.finish_run()?;

    if options.quick {
        println!(
            "Quick check: looked only for missing blobs and wrong stored sizes; contents and hashes were not checked."
        );
    }
    if tally.skipped > 0 {
        println!(
            "Skipped {} unit(s) that were already checked in an earlier run.",
            tally.skipped
        );
    }
    if tally.issues.is_empty() {
        println!(
            "OK: checked {} item(s), {} earlier version(s), and {} chunk(s); everything stored is intact.",
            tally.checked_nodes, tally.checked_versions, tally.checked_chunks
        );
        Ok(())
    } else {
        println!("Found {} problem(s) in stored data:", tally.issues.len());
        for issue in &tally.issues {
            println!("  - {}: {}", issue.item, issue.message);
        }
        bail!("verification failed with {} problem(s)", tally.issues.len())
    }
}

fn build_labels<'a, I>(vault: Option<&UnlockedVault>, nodes: I) -> DecodedNodes
where
    I: IntoIterator<Item = &'a NodeResponse>,
{
    nodes
        .into_iter()
        .map(|node| {
            let (kind, size, name) =
                match vault.and_then(|vault| decrypt_node_summary(vault, node).ok()) {
                    Some((kind, size, name, _)) => (kind, size, name),
                    None => (
                        if node.is_dir { "dir" } else { "file" },
                        0,
                        format!("node {}", node.id),
                    ),
                };
            (node.id, (node.parent_id, kind, size, name))
        })
        .collect()
}

fn label_for(decoded: &DecodedNodes, node_id: Uuid) -> String {
    match decoded.get(&node_id) {
        Some((_, _, _, name)) if !name.starts_with("node ") => {
            resolve_display_path(decoded, node_id)
        }
        _ => format!("node {node_id}"),
    }
}

fn check_unit(
    vault: Option<&UnlockedVault>,
    quick: bool,
    node: &NodeResponse,
    source: &dyn BlobSource,
) -> UnitCheck {
    if quick {
        check_quick(node, source)
    } else if let Some(vault) = vault {
        check_full(vault, node, source)
    } else {
        UnitCheck {
            checked_chunks: 0,
            issues: vec!["the vault password was not provided".to_string()],
        }
    }
}

fn record_check(
    tally: &mut VerifyTally,
    progress: &mut ResumeTracker,
    key: String,
    label: String,
    check: UnitCheck,
    is_version: bool,
) -> Result<()> {
    tally.checked_chunks += check.checked_chunks;
    if is_version {
        tally.checked_versions += 1;
    } else {
        tally.checked_nodes += 1;
    }
    if check.issues.is_empty() {
        progress.mark_done(key)?;
    } else {
        for message in check.issues {
            tally.issues.push(Issue {
                item: label.clone(),
                message,
            });
        }
    }
    Ok(())
}

fn check_quick(node: &NodeResponse, source: &dyn BlobSource) -> UnitCheck {
    let mut result = UnitCheck::default();
    for chunk in &node.chunks {
        let expected_size = match u64::try_from(chunk.size_bytes) {
            Ok(size) => size,
            Err(_) => {
                result.issues.push(format!(
                    "chunk {} has an invalid stored size ({})",
                    chunk.chunk_index, chunk.size_bytes
                ));
                continue;
            }
        };
        match source.head_blob(chunk.blob_id) {
            Ok(Some(actual_size)) if actual_size == expected_size => {
                result.checked_chunks += 1;
            }
            Ok(Some(actual_size)) => result.issues.push(format!(
                "chunk {} has the wrong size (expected {expected_size} bytes, server has {actual_size} bytes)",
                chunk.chunk_index
            )),
            Ok(None) => result.issues.push(format!(
                "chunk {} is missing on the server",
                chunk.chunk_index
            )),
            Err(err) => result.issues.push(format!(
                "chunk {} could not be checked ({err})",
                chunk.chunk_index
            )),
        }
    }
    result
}

fn check_full(
    vault: &UnlockedVault,
    node: &NodeResponse,
    source: &dyn BlobSource,
) -> UnitCheck {
    let mut result = UnitCheck::default();
    let version = match u64::try_from(node.version) {
        Ok(version) if version >= 1 => version,
        _ => {
            result
                .issues
                .push(format!("the item has an invalid version number ({})", node.version));
            return result;
        }
    };
    let (meta, verified) = match open_node_meta(vault, node, version) {
        Ok(opened) => opened,
        Err(message) => {
            result.issues.push(message);
            return result;
        }
    };
    if !verified {
        result.issues.push(
            "the item details are not authenticated (uploaded by an older version or forged by the server)"
                .to_string(),
        );
    }

    match meta {
        OpenedMeta::Directory => {
            if !node.chunks.is_empty() {
                result.issues.push(format!(
                    "the folder has {} stored chunk(s), which folders must not have",
                    node.chunks.len()
                ));
            }
        }
        OpenedMeta::File(meta) => {
            result.checked_chunks =
                check_file_chunks(&meta, node, version, source, &mut result.issues);
        }
    }
    result
}

fn open_node_meta(
    vault: &UnlockedVault,
    node: &NodeResponse,
    version: u64,
) -> std::result::Result<(OpenedMeta, bool), String> {
    let binding = NodeBinding {
        node_id: node.id,
        parent_id: node.parent_id,
        version,
        kind: if node.is_dir {
            NodeKind::Directory
        } else {
            NodeKind::File
        },
    };
    let raw = decode_b64(&node.encrypted_meta_b64)
        .map_err(|err| format!("the item details are damaged (cannot decode them: {err})"))?;
    let vault = vault.keys_for(&binding, &raw);
    let (sealed, verified) = match verify_metadata(&vault.master_key, &binding, &raw) {
        Ok(SealedMetadata::Verified(sealed)) => (sealed, true),
        Ok(SealedMetadata::Unverified(sealed)) => (sealed, false),
        Err(err) => {
            return Err(format!("the item details are damaged or were altered ({err})"));
        }
    };
    let meta = decode_sealed_meta(vault, node, version, binding.kind, sealed)
        .map_err(|err| format!("the item details are damaged or cannot be opened: {err}"))?;
    Ok((meta, verified))
}

fn decode_sealed_meta(
    vault: &VaultKeys,
    node: &NodeResponse,
    version: u64,
    kind: NodeKind,
    sealed: &[u8],
) -> Result<OpenedMeta> {
    if kind == NodeKind::Directory {
        let meta = decrypt_node_metadata_any(vault, node.id, version, kind, sealed)?;
        match meta {
            NodeMetadata::Directory(_) => Ok(OpenedMeta::Directory),
            NodeMetadata::File(_) => bail!("a folder is stored with file details"),
        }
    } else {
        // Files are normally stored as bare FileMetadata, but accept a wrapped NodeMetadata too.
        if let Ok(meta) = decrypt_file_metadata_any(vault, node.id, version, sealed) {
            return Ok(OpenedMeta::File(Box::new(meta)));
        }
        let meta = decrypt_node_metadata_any(vault, node.id, version, kind, sealed)?;
        match meta {
            NodeMetadata::File(file) => Ok(OpenedMeta::File(Box::new(file))),
            NodeMetadata::Directory(_) => bail!("a file is stored with folder details"),
        }
    }
}

fn decrypt_file_metadata_any(
    vault: &VaultKeys,
    node_id: Uuid,
    version: u64,
    raw: &[u8],
) -> Result<FileMetadata> {
    let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
    if raw.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .context("the details are PQ-sealed, but the keystore has no PQ secret key")?;
        Ok(decrypt_metadata_pq(&kp.secret, raw, &aad)?)
    } else {
        Ok(decrypt_metadata(&vault.master_key, raw, &aad)?)
    }
}

fn decrypt_node_metadata_any(
    vault: &VaultKeys,
    node_id: Uuid,
    version: u64,
    kind: NodeKind,
    raw: &[u8],
) -> Result<NodeMetadata> {
    if raw.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .context("the details are PQ-sealed, but the keystore has no PQ secret key")?;
        Ok(decrypt_node_metadata_pq(
            &kp.secret, node_id, version, kind, raw,
        )?)
    } else {
        Ok(decrypt_node_metadata(
            &vault.master_key,
            node_id,
            version,
            kind,
            raw,
        )?)
    }
}

fn check_file_chunks(
    meta: &FileMetadata,
    node: &NodeResponse,
    node_version: u64,
    source: &dyn BlobSource,
    issues: &mut Vec<String>,
) -> usize {
    let mut chunks: Vec<&ChunkRefDto> = node.chunks.iter().collect();
    chunks.sort_by_key(|chunk| chunk.chunk_index);
    let mut hasher = blake3::Hasher::new();
    let mut total_bytes = 0u64;
    let mut checked_chunks = 0usize;
    let mut expected_index = 0usize;

    for chunk in chunks {
        let chunk_index = match u32::try_from(chunk.chunk_index) {
            Ok(index) => index,
            Err(_) => {
                issues.push(format!(
                    "the chunk list is damaged: chunk index {} is invalid",
                    chunk.chunk_index
                ));
                continue;
            }
        };
        if chunk_index as usize != expected_index {
            issues.push(format!(
                "the chunk list is damaged: expected chunk {expected_index}, found chunk {chunk_index}"
            ));
        }
        expected_index = (chunk_index as usize).saturating_add(1);

        let encrypted = match source.get_blob(chunk.blob_id) {
            Ok(bytes) => bytes,
            Err(ApiError::NotFound { .. }) => {
                issues.push(format!("chunk {chunk_index} is missing on the server"));
                continue;
            }
            Err(err) => {
                issues.push(format!("chunk {chunk_index} could not be downloaded ({err})"));
                continue;
            }
        };
        checked_chunks += 1;

        if i64::try_from(encrypted.len()).ok() != Some(chunk.size_bytes) {
            issues.push(format!(
                "chunk {chunk_index} has the wrong size (expected {} bytes, server has {} bytes)",
                chunk.size_bytes,
                encrypted.len()
            ));
        }

        match meta.open_piece(node.id, node_version, chunk_index, &encrypted) {
            Ok(plaintext) => {
                hasher.update(&plaintext);
                total_bytes += plaintext.len() as u64;
            }
            Err(err) => {
                issues.push(format!(
                    "chunk {chunk_index} is damaged or has been altered ({err})"
                ));
            }
        }
    }

    if total_bytes != meta.size_bytes {
        issues.push(format!(
            "the file is damaged: the readable contents are {total_bytes} bytes, but its details say {} bytes",
            meta.size_bytes
        ));
    }
    let actual_hash = hasher.finalize().to_hex().to_string();
    if actual_hash != meta.blake3_hash {
        issues.push(format!(
            "the file is damaged: its contents do not match the recorded BLAKE3 hash (expected {}, got {actual_hash})",
            meta.blake3_hash
        ));
    }
    checked_chunks
}

fn default_state_path(api: &DriveApiClient) -> PathBuf {
    let digest = blake3::hash(api.base_url().as_bytes()).to_hex().to_string();
    std::env::temp_dir().join(format!("opsdesk-drive-verify-{}.json", &digest[..16]))
}

fn load_state(path: &Path, server: &str) -> Result<VerifyState> {
    let raw = match fs::read(path) {
        Ok(raw) => raw,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(VerifyState::new(server));
        }
        Err(err) => {
            return Err(err).with_context(|| {
                format!("could not read verify progress file {}", path.display())
            });
        }
    };
    let state: VerifyState = serde_json::from_slice(&raw)
        .with_context(|| format!("{} is not a valid verify progress file", path.display()))?;
    if state.format != STATE_FORMAT {
        bail!("{} is not a verify progress file", path.display());
    }
    if state.server != server {
        bail!(
            "verify progress file {} belongs to another server ({})",
            path.display(),
            state.server
        );
    }
    Ok(state)
}

fn save_state(path: &Path, state: &VerifyState) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create progress folder {}", parent.display()))?;
    }
    let tmp = {
        let mut name = path.as_os_str().to_os_string();
        name.push(".tmp");
        PathBuf::from(name)
    };
    let json = serde_json::to_vec_pretty(state)?;
    {
        let mut file = fs::File::create(&tmp)
            .with_context(|| format!("could not create verify progress file {}", tmp.display()))?;
        file.write_all(&json)
            .and_then(|()| file.sync_all())
            .with_context(|| format!("could not write verify progress file {}", tmp.display()))?;
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("could not save verify progress file {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use drive_core::{
        authenticate_metadata, encode_b64, encrypt_chunk, encrypt_metadata_pq,
        encrypt_node_metadata_pq, generate_key, generate_pq_keypair, AUTH_ENVELOPE_MAGIC,
        CHUNK_SIZE,
    };

    use super::*;

    #[derive(Clone)]
    struct MemoryBlobs {
        blobs: HashMap<Uuid, Vec<u8>>,
    }

    impl BlobSource for MemoryBlobs {
        fn head_blob(&self, blob_id: Uuid) -> std::result::Result<Option<u64>, ApiError> {
            Ok(self.blobs.get(&blob_id).map(|bytes| bytes.len() as u64))
        }

        fn get_blob(&self, blob_id: Uuid) -> std::result::Result<Vec<u8>, ApiError> {
            self.blobs
                .get(&blob_id)
                .cloned()
                .ok_or_else(|| ApiError::NotFound {
                    message: "blob not found".to_string(),
                })
        }
    }

    fn test_vault() -> UnlockedVault {
        UnlockedVault {
            keys: VaultKeys {
                master_key: generate_key(),
                pq_keypair: Some(generate_pq_keypair()),
            },
            older: Vec::new(),
        }
    }

    fn seal_file_node(
        vault: &UnlockedVault,
        id: Uuid,
        parent_id: Option<Uuid>,
        version: u64,
        meta: &FileMetadata,
        chunks: Vec<ChunkRefDto>,
    ) -> NodeResponse {
        let aad = node_metadata_aad(id, version, NodeKind::File.as_u8());
        let public = &vault.pq_keypair.as_ref().unwrap().public;
        let sealed = encrypt_metadata_pq(public, meta, &aad).unwrap();
        let binding = NodeBinding {
            node_id: id,
            parent_id,
            version,
            kind: NodeKind::File,
        };
        NodeResponse {
            id,
            parent_id,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &vault.master_key,
                &binding,
                &sealed,
            )),
            version: i64::try_from(version).unwrap(),
            chunks,
            updated_at: 0,
            deleted_at: None,
        }
    }

    fn encrypt_chunks(
        node_id: Uuid,
        file_key: &drive_core::SecretKey,
        data: &[u8],
        chunk_version: u64,
        blobs: &mut HashMap<Uuid, Vec<u8>>,
    ) -> Vec<ChunkRefDto> {
        data.chunks(CHUNK_SIZE)
            .enumerate()
            .map(|(index, plaintext)| {
                let blob_id = Uuid::new_v4();
                let encrypted =
                    encrypt_chunk(file_key, node_id, index as u32, chunk_version, plaintext)
                        .unwrap();
                let size_bytes = encrypted.len() as i64;
                blobs.insert(blob_id, encrypted);
                ChunkRefDto {
                    chunk_index: index as i32,
                    blob_id,
                    size_bytes,
                }
            })
            .collect()
    }

    fn store_file(vault: &UnlockedVault, name: &str, data: &[u8]) -> (NodeResponse, MemoryBlobs) {
        let id = Uuid::new_v4();
        let file_key = generate_key();
        let meta = FileMetadata {
            name: name.to_string(),
            size_bytes: data.len() as u64,
            mime_type: "text/plain".to_string(),
            file_key: file_key.clone(),
            blake3_hash: blake3::hash(data).to_hex().to_string(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let mut blobs = HashMap::new();
        let chunks = encrypt_chunks(id, &file_key, data, 1, &mut blobs);
        let node = seal_file_node(vault, id, None, 1, &meta, chunks);
        (node, MemoryBlobs { blobs })
    }

    #[test]
    fn intact_files_pass_full_and_quick_checks() {
        let vault = test_vault();
        for data in [&b"hello world"[..], &b""[..]] {
            let (node, blobs) = store_file(&vault, "note.txt", data);
            let full = check_full(&vault, &node, &blobs);
            assert!(full.issues.is_empty(), "{:?}", full.issues);
            let quick = check_quick(&node, &blobs);
            assert!(quick.issues.is_empty(), "{:?}", quick.issues);
        }
    }

    #[test]
    fn full_check_catches_damage_that_quick_check_ignores() {
        let vault = test_vault();
        let (node, mut blobs) = store_file(&vault, "report.txt", b"hello world");
        assert!(check_full(&vault, &node, &blobs).issues.is_empty());

        // Change one byte inside the ciphertext: the size stays right, so only decryption catches it.
        let blob_id = node.chunks[0].blob_id;
        let bytes = blobs.blobs.get_mut(&blob_id).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0x01;
        let corrupted = blobs;

        let quick = check_quick(&node, &corrupted);
        assert!(quick.issues.is_empty(), "{:?}", quick.issues);
        let full = check_full(&vault, &node, &corrupted);
        assert!(
            full.issues
                .iter()
                .any(|issue| issue.contains("damaged") || issue.contains("altered")),
            "{:?}",
            full.issues
        );
    }

    #[test]
    fn quick_check_reports_missing_and_wrong_size_blobs() {
        let vault = test_vault();
        let (node, mut blobs) = store_file(&vault, "a.bin", b"abcdef");
        let blob_id = node.chunks[0].blob_id;
        let _ = blobs.blobs.get_mut(&blob_id).unwrap().pop();
        let source = blobs;
        let quick = check_quick(&node, &source);
        assert!(
            quick.issues.iter().any(|issue| issue.contains("wrong size")),
            "{:?}",
            quick.issues
        );

        let (node, mut blobs) = store_file(&vault, "b.bin", b"abcdef");
        blobs.blobs.remove(&node.chunks[0].blob_id);
        let source = blobs;
        let quick = check_quick(&node, &source);
        assert!(
            quick.issues.iter().any(|issue| issue.contains("missing")),
            "{:?}",
            quick.issues
        );
    }

    #[test]
    fn full_check_reports_wrong_hash_unauthenticated_and_altered_metadata() {
        let vault = test_vault();
        let data = b"important bytes";
        let id = Uuid::new_v4();
        let file_key = generate_key();
        let meta = FileMetadata {
            name: "wrong-hash.txt".to_string(),
            size_bytes: data.len() as u64,
            mime_type: "text/plain".to_string(),
            file_key: file_key.clone(),
            blake3_hash: blake3::hash(b"different bytes").to_hex().to_string(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let mut blobs = HashMap::new();
        let chunks = encrypt_chunks(id, &file_key, data, 1, &mut blobs);
        let node = seal_file_node(&vault, id, None, 1, &meta, chunks);
        let source = MemoryBlobs { blobs };
        let result = check_full(&vault, &node, &source);
        assert!(
            result.issues.iter().any(|issue| issue.contains("BLAKE3")),
            "{:?}",
            result.issues
        );

        let (node, blobs) = store_file(&vault, "note.txt", b"text");
        let source = blobs;
        let raw = decode_b64(&node.encrypted_meta_b64).unwrap();

        // Remove the authentication tag: old uploads and server-forged details look like this.
        let sealed = raw[AUTH_ENVELOPE_MAGIC.len() + 32..].to_vec();
        let mut stripped = node.clone();
        stripped.encrypted_meta_b64 = encode_b64(&sealed);
        let result = check_full(&vault, &stripped, &source);
        assert!(
            result.issues.iter().any(|issue| issue.contains("not authenticated")),
            "{:?}",
            result.issues
        );

        let mut bad_tag = raw;
        bad_tag[AUTH_ENVELOPE_MAGIC.len()] ^= 0x01;
        let mut altered = node;
        altered.encrypted_meta_b64 = encode_b64(&bad_tag);
        let result = check_full(&vault, &altered, &source);
        assert!(
            result
                .issues
                .iter()
                .any(|issue| issue.contains("damaged or were altered")),
            "{:?}",
            result.issues
        );
    }

    #[test]
    fn full_check_uses_content_version_for_carried_forward_chunks() {
        let vault = test_vault();
        let data = b"carried forward";
        let id = Uuid::new_v4();
        let file_key = generate_key();
        let meta = FileMetadata {
            name: "renamed.txt".to_string(),
            size_bytes: data.len() as u64,
            mime_type: "text/plain".to_string(),
            file_key: file_key.clone(),
            blake3_hash: blake3::hash(data).to_hex().to_string(),
            content_version: Some(1),
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let mut blobs = HashMap::new();
        let chunks = encrypt_chunks(id, &file_key, data, 1, &mut blobs);
        let node = seal_file_node(&vault, id, None, 2, &meta, chunks);
        let result = check_full(&vault, &node, &MemoryBlobs { blobs });
        assert!(result.issues.is_empty(), "{:?}", result.issues);
    }

    #[test]
    fn full_check_opens_folder_details() {
        let vault = test_vault();
        let id = Uuid::new_v4();
        let meta = NodeMetadata::Directory(drive_core::DirectoryMetadata {
            name: "Docs".to_string(),
            created_at: 1,
            updated_at: 2,
            starred: false,
        });
        let public = &vault.pq_keypair.as_ref().unwrap().public;
        let sealed = encrypt_node_metadata_pq(public, id, 1, &meta).unwrap();
        let binding = NodeBinding {
            node_id: id,
            parent_id: None,
            version: 1,
            kind: NodeKind::Directory,
        };
        let node = NodeResponse {
            id,
            parent_id: None,
            is_dir: true,
            encrypted_meta_b64: encode_b64(&authenticate_metadata(
                &vault.master_key,
                &binding,
                &sealed,
            )),
            version: 1,
            chunks: Vec::new(),
            updated_at: 0,
            deleted_at: None,
        };
        let result = check_full(
            &vault,
            &node,
            &MemoryBlobs {
                blobs: HashMap::new(),
            },
        );
        assert!(result.issues.is_empty(), "{:?}", result.issues);
    }

    #[test]
    fn resume_state_round_trips_and_rejects_another_server() {
        let path = std::env::temp_dir().join(format!("opsdesk-verify-test-{}", Uuid::new_v4()));
        assert!(
            load_state(&path, "http://one")
                .unwrap()
                .completed
                .is_empty()
        );

        let mut state = VerifyState::new("http://one");
        state.completed.insert("live:abc:1".to_string());
        save_state(&path, &state).unwrap();
        let loaded = load_state(&path, "http://one").unwrap();
        assert!(loaded.completed.contains("live:abc:1"));
        assert!(load_state(&path, "http://two").is_err());

        fs::write(&path, b"not json").unwrap();
        assert!(load_state(&path, "http://one").is_err());
        fs::remove_file(&path).unwrap();
    }
}
