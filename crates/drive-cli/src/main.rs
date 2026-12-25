mod client;

use std::{
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use drive_core::{
    decode_b64, decrypt_chunk, decrypt_metadata, decrypt_metadata_pq, decrypt_pq_secret_key,
    derive_kek, encode_b64, encrypt_chunk, encrypt_metadata, encrypt_metadata_pq,
    encrypt_pq_secret_key, generate_key, generate_pq_keypair, node_metadata_aad, read_chunk_into,
    unwrap_master_key, wrap_master_key, EncryptedMasterKey, FileMetadata, NodeKind, PqKeyPair,
    PqPublicKey, SecretKey, CHUNK_SIZE, ENVELOPE_VERSION_AES256_GCM, PQ_CIPHER_SUITE,
    PQ_ENVELOPE_MAGIC, SALT_LEN,
};
use uuid::Uuid;

use crate::client::{ChunkRefDto, CommitNodeRequest, DriveApiClient, KeyStoreDto};

const DEFAULT_KEYSTORE_ID: &str = "default";
const DEFAULT_FILE_VERSION: u64 = 1;

/// Common plaintext file magic headers that must never appear at the start of an encrypted blob.
const PLAINTEXT_MAGIC_HEADERS: &[(&str, &[u8])] = &[
    ("PDF", b"%PDF-"),
    ("PNG", b"\x89PNG\r\n\x1a\n"),
    ("JPEG", b"\xff\xd8\xff"),
    ("ZIP", b"PK\x03\x04"),
    ("GIF89a", b"GIF89a"),
    ("GIF87a", b"GIF87a"),
    ("ELF", b"\x7fELF"),
    ("HTML", b"<!DOCTYPE"),
    ("JSON", b"{\""),
    ("OGG", b"OggS"),
    ("FLAC", b"fLaC"),
    ("MP3/ID3", b"ID3"),
];

#[derive(Debug, Parser)]
#[command(
    name = "drive-cli",
    about = "End-to-end zero-knowledge CLI harness & verifier for opsdesk-drive"
)]
struct Cli {
    /// Base URL of the drive server.
    #[arg(
        long,
        global = true,
        env = "OPS_DRIVE_SERVER",
        default_value = "http://127.0.0.1:8080"
    )]
    server: String,

    /// Optional Bearer API token for `/api/v1/*` routes.
    #[arg(long, global = true, env = "OPS_DRIVE_TOKEN")]
    token: Option<String>,

    /// Vault password used to derive the Argon2id Key Encryption Key.
    #[arg(long, global = true, env = "OPS_DRIVE_PASSWORD")]
    password: Option<String>,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate a random master key + hybrid PQ keypair, wrap with Argon2id KEK, and upload to `/api/v1/keystore/default`.
    InitKey {
        /// Overwrite an existing keystore if one already exists on the server.
        #[arg(long)]
        force: bool,
    },

    /// Stream-encrypt a file in 1 MiB chunks, upload blobs, seal metadata, and commit a node.
    Upload {
        /// Path to the local file to upload.
        file_path: PathBuf,

        /// Optional parent directory node UUID.
        #[arg(long)]
        parent_id: Option<Uuid>,

        /// Check `HEAD /api/v1/blobs/{blob_id}` and skip chunks already present on disk.
        #[arg(long)]
        resume: bool,
    },

    /// Fetch node metadata, decrypt, stream-download chunks, verify BLAKE3, and atomically write to `--out`.
    Download {
        /// UUID of the node to download.
        #[arg(long)]
        node_id: Uuid,

        /// Destination file path.
        #[arg(long)]
        out: PathBuf,
    },

    /// Fetch and display delta sync events from `GET /api/v1/sync/changes`.
    Changes {
        /// Cursor sequence ID (returns events strictly greater than this value).
        #[arg(long, default_value_t = 0)]
        since: i64,

        /// Optional maximum number of events to return.
        #[arg(long)]
        limit: Option<i64>,
    },

    /// Audit raw on-disk blobs under `--data-dir` to verify zero-knowledge encryption guarantees.
    VerifyZk {
        /// UUID of the node to audit.
        #[arg(long)]
        node_id: Uuid,

        /// Server `DATA_DIR` containing `<data-dir>/blobs/...`.
        #[arg(long)]
        data_dir: PathBuf,

        /// Optional known plaintext filename to scan for if `--password` is not provided.
        #[arg(long)]
        plaintext_name: Option<String>,
    },
}

struct UnlockedVault {
    master_key: SecretKey,
    pq_keypair: Option<PqKeyPair>,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let api = DriveApiClient::new(&cli.server, cli.token.clone())?;

    match cli.command {
        Command::InitKey { force } => {
            let password = resolve_password(cli.password)?;
            cmd_init_key(&api, &password, force)
        }
        Command::Upload {
            file_path,
            parent_id,
            resume,
        } => {
            let password = resolve_password(cli.password)?;
            cmd_upload(&api, &password, &file_path, parent_id, resume)
        }
        Command::Download { node_id, out } => {
            let password = resolve_password(cli.password)?;
            cmd_download(&api, &password, node_id, &out)
        }
        Command::Changes { since, limit } => cmd_changes(&api, since, limit),
        Command::VerifyZk {
            node_id,
            data_dir,
            plaintext_name,
        } => cmd_verify_zk(
            &api,
            cli.password.as_deref(),
            node_id,
            &data_dir,
            plaintext_name.as_deref(),
        ),
    }
}

fn resolve_password(provided: Option<String>) -> Result<String> {
    if let Some(pw) = provided
        && !pw.is_empty()
    {
        return Ok(pw);
    }

    eprint!("Vault password: ");
    io::stderr().flush()?;
    let mut line = String::new();
    io::stdin().read_line(&mut line)?;
    let trimmed = line.trim_end_matches(['\r', '\n']).to_string();
    if trimmed.is_empty() {
        bail!("vault password must not be empty (pass --password or set OPS_DRIVE_PASSWORD)");
    }
    Ok(trimmed)
}

fn cmd_init_key(api: &DriveApiClient, password: &str, force: bool) -> Result<()> {
    if !force && api.get_keystore(DEFAULT_KEYSTORE_ID)?.is_some() {
        bail!(
            "keystore '{DEFAULT_KEYSTORE_ID}' already exists on server (re-run with --force to overwrite)"
        );
    }

    let master_key = generate_key();
    let wrapped = wrap_master_key(password, &master_key)?;
    let kek = derive_kek(password, &wrapped.salt)?;

    let pq_kp = generate_pq_keypair();
    let wrapped_pq_secret = encrypt_pq_secret_key(&pq_kp.secret, &kek)?;

    let dto = KeyStoreDto {
        cipher_suite: PQ_CIPHER_SUITE.to_string(),
        salt_b64: encode_b64(&wrapped.salt),
        wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
        pq_public_key_b64: Some(encode_b64(&pq_kp.public.to_bytes())),
        wrapped_pq_secret_key_b64: Some(encode_b64(&wrapped_pq_secret)),
        updated_at: None,
    };

    api.put_keystore(DEFAULT_KEYSTORE_ID, &dto)?;
    println!("Initialized keystore '{DEFAULT_KEYSTORE_ID}' ({PQ_CIPHER_SUITE})");
    Ok(())
}

fn cmd_upload(
    api: &DriveApiClient,
    password: &str,
    file_path: &Path,
    parent_id: Option<Uuid>,
    resume: bool,
) -> Result<()> {
    let start = Instant::now();
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("file_path must have a valid UTF-8 filename")?
        .to_string();
    let mime_type = guess_mime_type(file_path).to_string();

    let vault = fetch_and_unlock_vault(api, password)?;

    // In `--resume` mode, deterministically derive `(node_id, file_key)` from a secret-keyed
    // BLAKE3 hash of the plaintext stream so skipped chunks from a prior interrupted attempt
    // share the exact same key and AAD `(node_id || chunk_index || version)`.
    let (node_id, file_key) = if resume {
        let (digest, _) = hash_file_bounded(file_path)?;
        derive_resume_plan(&vault.master_key, &digest)
    } else {
        (Uuid::new_v4(), generate_key())
    };

    let file = File::open(file_path)
        .with_context(|| format!("failed to open {}", file_path.display()))?;
    let mut reader = BufReader::new(file);

    // Single reusable 1 MiB buffer — never loads the full file into RAM.
    let mut chunk_buf = vec![0u8; CHUNK_SIZE];
    let mut hasher = blake3::Hasher::new();
    let mut chunks = Vec::new();
    let mut chunk_index: u32 = 0;
    let mut total_plaintext_bytes: u64 = 0;
    let mut skipped_chunks: u32 = 0;

    loop {
        let filled = read_chunk_into(&mut reader, &mut chunk_buf)?;
        if filled == 0 {
            break;
        }

        let plaintext = &chunk_buf[..filled];
        hasher.update(plaintext);
        total_plaintext_bytes += filled as u64;

        let blob_id = if resume {
            derive_resume_blob_id(&file_key, chunk_index)
        } else {
            Uuid::new_v4()
        };

        let size_bytes = if resume
            && let Some(existing_len) = api.head_blob(blob_id)?
        {
            skipped_chunks += 1;
            i64::try_from(existing_len).context("existing blob size overflow")?
        } else {
            let encrypted =
                encrypt_chunk(&file_key, node_id, chunk_index, DEFAULT_FILE_VERSION, plaintext)?;
            let enc_len = i64::try_from(encrypted.len()).context("chunk size overflow")?;
            api.put_blob(blob_id, encrypted)?;
            enc_len
        };

        chunks.push(ChunkRefDto {
            chunk_index: i32::try_from(chunk_index).context("chunk index overflow")?,
            blob_id,
            size_bytes,
        });

        chunk_index = chunk_index
            .checked_add(1)
            .context("chunk count exceeded u32::MAX")?;
    }

    let blake3_hash = hasher.finalize().to_hex().to_string();
    let metadata = FileMetadata {
        name: file_name,
        size_bytes: total_plaintext_bytes,
        mime_type,
        file_key,
        blake3_hash: blake3_hash.clone(),
    };

    let aad = node_metadata_aad(node_id, DEFAULT_FILE_VERSION, NodeKind::File.as_u8());
    let encrypted_meta = match &vault.pq_keypair {
        Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
        None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
    };

    let req = CommitNodeRequest {
        id: node_id,
        parent_id,
        is_dir: false,
        encrypted_meta_b64: encode_b64(&encrypted_meta),
        version: DEFAULT_FILE_VERSION as i64,
        chunks,
    };
    let stored = api.commit_node(&req)?;

    let elapsed_secs = start.elapsed().as_secs_f64().max(1e-6);
    let throughput_mb_s = (total_plaintext_bytes as f64 / (1024.0 * 1024.0)) / elapsed_secs;

    println!("node_id: {}", stored.id);
    println!("chunk_count: {}", stored.chunks.len());
    if resume {
        println!("resumed_skipped_chunks: {skipped_chunks}");
    }
    println!("size_bytes: {total_plaintext_bytes}");
    println!("blake3_hash: {blake3_hash}");
    println!("throughput: {throughput_mb_s:.2} MB/s");
    Ok(())
}

fn cmd_download(api: &DriveApiClient, password: &str, node_id: Uuid, out: &Path) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    let mut node = api.get_node(node_id)?;

    if node.is_dir {
        bail!("node {node_id} is a directory, not a file");
    }

    let version = u64::try_from(node.version).context("invalid negative node version")?;
    let raw_meta = decode_b64(&node.encrypted_meta_b64)?;
    let metadata = decrypt_node_file_metadata(&vault, node.id, version, &raw_meta)?;

    node.chunks.sort_by_key(|c| c.chunk_index);

    if let Some(parent) = out.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let tmp_path = temp_output_path(out);
    let download_result: Result<u64> = (|| {
        let tmp_file = File::create(&tmp_path)
            .with_context(|| format!("failed to create temp file {}", tmp_path.display()))?;
        let mut writer = BufWriter::new(tmp_file);
        let mut hasher = blake3::Hasher::new();
        let mut total_written: u64 = 0;

        for (expected_idx, chunk) in node.chunks.iter().enumerate() {
            let chunk_index = u32::try_from(chunk.chunk_index)
                .context("negative chunk_index from server")?;
            if chunk_index as usize != expected_idx {
                bail!(
                    "non-contiguous chunk index from server: expected {expected_idx}, got {chunk_index}"
                );
            }

            let encrypted = api.get_blob(chunk.blob_id)?;
            let plaintext =
                decrypt_chunk(&metadata.file_key, node.id, chunk_index, version, &encrypted)?;
            hasher.update(&plaintext);
            writer.write_all(&plaintext)?;
            total_written += plaintext.len() as u64;
        }

        writer.flush()?;
        writer.get_ref().sync_data()?;
        drop(writer);

        if total_written != metadata.size_bytes {
            bail!(
                "size mismatch: expected {} bytes, got {total_written}",
                metadata.size_bytes
            );
        }

        let actual_blake3 = hasher.finalize().to_hex().to_string();
        if actual_blake3 != metadata.blake3_hash {
            bail!(
                "BLAKE3 hash mismatch: expected {}, got {actual_blake3}",
                metadata.blake3_hash
            );
        }

        fs::rename(&tmp_path, out)?;
        Ok(total_written)
    })();

    if download_result.is_err() {
        let _ = fs::remove_file(&tmp_path);
    }

    let bytes = download_result?;
    println!(
        "Downloaded '{}' ({bytes} bytes, blake3: {}) -> {}",
        metadata.name,
        metadata.blake3_hash,
        out.display()
    );
    Ok(())
}

fn cmd_changes(api: &DriveApiClient, since: i64, limit: Option<i64>) -> Result<()> {
    let changes = api.get_sync_changes(since, limit)?;
    println!("seq_id | action | node_id | created_at");
    println!("-------+--------+--------------------------------------+-----------");
    for ev in &changes.events {
        println!(
            "{} | {} | {} | {}",
            ev.seq_id, ev.action, ev.node_id, ev.created_at
        );
    }
    println!("latest_seq: {}", changes.latest_seq);
    Ok(())
}

fn cmd_verify_zk(
    api: &DriveApiClient,
    password: Option<&str>,
    node_id: Uuid,
    data_dir: &Path,
    plaintext_name_override: Option<&str>,
) -> Result<()> {
    let node = api.get_node(node_id)?;
    let raw_meta = decode_b64(&node.encrypted_meta_b64)?;

    let known_name: Option<String> = if let Some(name) = plaintext_name_override {
        Some(name.to_string())
    } else if let Some(pw) = password.filter(|p| !p.is_empty()) {
        let vault = fetch_and_unlock_vault(api, pw)?;
        let version = u64::try_from(node.version).context("invalid negative node version")?;
        let meta = decrypt_node_file_metadata(&vault, node.id, version, &raw_meta)?;
        Some(meta.name)
    } else {
        None
    };

    let mut findings = Vec::new();

    if let Some(ref name) = known_name
        && !name.is_empty()
        && raw_meta
            .windows(name.len())
            .any(|w| w == name.as_bytes())
    {
        findings.push(format!(
            "encrypted_meta contains unencrypted plaintext filename '{name}'"
        ));
    }

    for chunk in &node.chunks {
        let path = sharded_blob_path(data_dir, chunk.blob_id);
        if !path.exists() {
            findings.push(format!(
                "missing on-disk blob for chunk {} at {}",
                chunk.chunk_index,
                path.display()
            ));
            continue;
        }

        let raw_blob = fs::read(&path)
            .with_context(|| format!("failed to read blob {}", path.display()))?;
        if raw_blob.len() as i64 != chunk.size_bytes {
            findings.push(format!(
                "blob {} size mismatch: DB says {}, disk has {}",
                chunk.blob_id,
                chunk.size_bytes,
                raw_blob.len()
            ));
        }

        for issue in audit_zk_bytes(&raw_blob, known_name.as_deref()) {
            findings.push(format!("blob {} (chunk {}): {issue}", chunk.blob_id, chunk.chunk_index));
        }
    }

    if findings.is_empty() {
        println!(
            "PASS: node {node_id} ({} blobs audited under {}; filename_checked={})",
            node.chunks.len(),
            data_dir.display(),
            known_name.is_some()
        );
        Ok(())
    } else {
        println!("FAIL: node {node_id} failed zero-knowledge audit:");
        for f in &findings {
            println!("  - {f}");
        }
        bail!("zero-knowledge verification failed with {} finding(s)", findings.len());
    }
}

fn fetch_and_unlock_vault(api: &DriveApiClient, password: &str) -> Result<UnlockedVault> {
    let record = api
        .get_keystore(DEFAULT_KEYSTORE_ID)?
        .context("keystore not initialized on server; run `drive-cli init-key` first")?;

    let salt_vec = decode_b64(&record.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec
        .try_into()
        .map_err(|_| anyhow::anyhow!("keystore salt must be {SALT_LEN} bytes"))?;
    let wrapped_key = decode_b64(&record.wrapped_master_key_b64)?;

    let encrypted_mk = EncryptedMasterKey { salt, wrapped_key };
    let master_key = unwrap_master_key(password, &encrypted_mk)?;

    let pq_keypair = match (
        record.pq_public_key_b64.as_deref(),
        record.wrapped_pq_secret_key_b64.as_deref(),
    ) {
        (Some(pk_b64), Some(sk_b64)) => {
            let kek = derive_kek(password, &salt)?;
            let pk_bytes = decode_b64(pk_b64)?;
            let sk_bytes = decode_b64(sk_b64)?;
            let public = PqPublicKey::from_bytes(&pk_bytes)?;
            let secret = decrypt_pq_secret_key(&sk_bytes, &kek)?;
            if secret.public_key() != public {
                bail!("server pq_public_key does not match decrypted PQ secret key");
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
) -> Result<FileMetadata> {
    let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
    if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .context("node metadata is PQ-sealed, but keystore has no PQ secret key")?;
        Ok(decrypt_metadata_pq(&kp.secret, raw_meta, &aad)?)
    } else {
        Ok(decrypt_metadata(&vault.master_key, raw_meta, &aad)?)
    }
}

/// Stream-hash a file using a single reusable 1 MiB buffer without loading it into memory.
fn hash_file_bounded(path: &Path) -> Result<([u8; 32], u64)> {
    let file = File::open(path).with_context(|| format!("failed to open {}", path.display()))?;
    hash_reader_bounded(BufReader::new(file))
}

fn hash_reader_bounded<R: Read>(mut reader: R) -> Result<([u8; 32], u64)> {
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut hasher = blake3::Hasher::new();
    let mut total: u64 = 0;

    loop {
        let filled = read_chunk_into(&mut reader, &mut buf)?;
        if filled == 0 {
            break;
        }
        hasher.update(&buf[..filled]);
        total += filled as u64;
    }

    Ok((*hasher.finalize().as_bytes(), total))
}

fn derive_resume_plan(master_key: &SecretKey, file_blake3: &[u8; 32]) -> (Uuid, SecretKey) {
    let mut node_input = Vec::with_capacity(16 + 32);
    node_input.extend_from_slice(b"opsdesk-r-nodev1");
    node_input.extend_from_slice(file_blake3);
    let node_hash = blake3::keyed_hash(master_key.as_bytes(), &node_input);
    let node_id = uuid_from_hash(node_hash.as_bytes());

    let mut key_input = Vec::with_capacity(16 + 32);
    key_input.extend_from_slice(b"opsdesk-r-fkeyv1");
    key_input.extend_from_slice(file_blake3);
    let key_hash = blake3::keyed_hash(master_key.as_bytes(), &key_input);
    let file_key = SecretKey::from_bytes(*key_hash.as_bytes());

    (node_id, file_key)
}

fn derive_resume_blob_id(file_key: &SecretKey, chunk_index: u32) -> Uuid {
    let mut input = [0u8; 20];
    input[..16].copy_from_slice(b"opsdesk-r-blobv1");
    input[16..].copy_from_slice(&chunk_index.to_be_bytes());
    let hash = blake3::keyed_hash(file_key.as_bytes(), &input);
    uuid_from_hash(hash.as_bytes())
}

fn uuid_from_hash(bytes: &[u8; 32]) -> Uuid {
    let mut raw = [0u8; 16];
    raw.copy_from_slice(&bytes[..16]);
    // Set RFC 4122 version 4 and variant bits so UUID passes strict validation.
    raw[6] = (raw[6] & 0x0f) | 0x40;
    raw[8] = (raw[8] & 0x3f) | 0x80;
    Uuid::from_bytes(raw)
}

fn sharded_blob_path(data_dir: &Path, blob_id: Uuid) -> PathBuf {
    let hex = blob_id.simple().to_string();
    data_dir.join("blobs").join(&hex[..2]).join(&hex)
}

fn temp_output_path(out: &Path) -> PathBuf {
    let mut os = out.as_os_str().to_os_string();
    os.push(".tmp");
    PathBuf::from(os)
}

fn audit_zk_bytes(blob: &[u8], forbidden_name: Option<&str>) -> Vec<String> {
    let mut issues = Vec::new();

    if blob.is_empty() {
        issues.push("blob is empty".to_string());
        return issues;
    }

    if blob[0] != ENVELOPE_VERSION_AES256_GCM {
        issues.push(format!(
            "blob does not start with encrypted envelope version 0x{ENVELOPE_VERSION_AES256_GCM:02x} (found 0x{:02x})",
            blob[0]
        ));
    }

    for (label, magic) in PLAINTEXT_MAGIC_HEADERS {
        if blob.starts_with(magic) {
            issues.push(format!("blob starts with unencrypted {label} magic header"));
        }
    }

    if let Some(name) = forbidden_name
        && name.len() >= 4
        && blob.windows(name.len()).any(|w| w == name.as_bytes())
    {
        issues.push(format!(
            "blob contains unencrypted plaintext filename '{name}'"
        ));
    }

    issues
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
    use std::io::Cursor;

    use super::*;

    #[test]
    fn cli_parses_all_subcommands_and_flags() {
        let cli = Cli::try_parse_from([
            "drive-cli",
            "--server",
            "http://127.0.0.1:9090",
            "--token",
            "tok123",
            "--password",
            "pw123",
            "init-key",
            "--force",
        ])
        .unwrap();
        assert_eq!(cli.server, "http://127.0.0.1:9090");
        assert_eq!(cli.token.as_deref(), Some("tok123"));
        assert_eq!(cli.password.as_deref(), Some("pw123"));
        assert!(matches!(cli.command, Command::InitKey { force: true }));

        let parent = Uuid::new_v4();
        let cli = Cli::try_parse_from([
            "drive-cli",
            "upload",
            "/tmp/video.mp4",
            "--parent-id",
            &parent.to_string(),
            "--resume",
            "--password",
            "pw",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Upload {
                ref file_path,
                parent_id: Some(p),
                resume: true
            } if file_path == Path::new("/tmp/video.mp4") && p == parent
        ));

        let nid = Uuid::new_v4();
        let cli = Cli::try_parse_from([
            "drive-cli",
            "download",
            "--node-id",
            &nid.to_string(),
            "--out",
            "/tmp/out.bin",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Download { node_id, ref out } if node_id == nid && out == Path::new("/tmp/out.bin")
        ));

        let cli = Cli::try_parse_from([
            "drive-cli",
            "changes",
            "--since",
            "42",
            "--limit",
            "100",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Changes {
                since: 42,
                limit: Some(100)
            }
        ));

        let cli = Cli::try_parse_from([
            "drive-cli",
            "verify-zk",
            "--node-id",
            &nid.to_string(),
            "--data-dir",
            "/mnt/drive",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::VerifyZk {
                node_id,
                ref data_dir,
                plaintext_name: None
            } if node_id == nid && data_dir == Path::new("/mnt/drive")
        ));
    }

    #[test]
    fn bounded_buffer_hashing_and_resume_ids_are_deterministic_and_keyed() {
        let data: Vec<u8> = (0..(CHUNK_SIZE * 2 + 513))
            .map(|i| ((i * 19) % 256) as u8)
            .collect();
        let (digest, total) = hash_reader_bounded(Cursor::new(&data)).unwrap();
        assert_eq!(total, data.len() as u64);
        assert_eq!(digest, *blake3::hash(&data).as_bytes());

        let mk_a = generate_key();
        let mk_b = generate_key();

        let (node_a1, fk_a1) = derive_resume_plan(&mk_a, &digest);
        let (node_a2, fk_a2) = derive_resume_plan(&mk_a, &digest);
        let (node_b, fk_b) = derive_resume_plan(&mk_b, &digest);

        assert_eq!(node_a1, node_a2);
        assert_eq!(fk_a1, fk_a2);
        assert_ne!(node_a1, node_b);
        assert_ne!(fk_a1, fk_b);

        let b0 = derive_resume_blob_id(&fk_a1, 0);
        let b0_again = derive_resume_blob_id(&fk_a1, 0);
        let b1 = derive_resume_blob_id(&fk_a1, 1);
        assert_eq!(b0, b0_again);
        assert_ne!(b0, b1);
    }

    #[test]
    fn zk_audit_passes_encrypted_chunks_and_catches_plaintext_leaks() {
        let key = generate_key();
        let node_id = Uuid::new_v4();
        let encrypted =
            encrypt_chunk(&key, node_id, 0, 1, b"%PDF-1.7 secret-budget-2026.pdf").unwrap();
        assert!(audit_zk_bytes(&encrypted, Some("secret-budget-2026.pdf")).is_empty());

        // Plaintext PDF header and leaked filename are caught.
        let issues = audit_zk_bytes(
            b"%PDF-1.7 contains secret-budget-2026.pdf inside",
            Some("secret-budget-2026.pdf"),
        );
        assert!(issues.iter().any(|m| m.contains("PDF magic header")));
        assert!(issues.iter().any(|m| m.contains("secret-budget-2026.pdf")));
    }
}
