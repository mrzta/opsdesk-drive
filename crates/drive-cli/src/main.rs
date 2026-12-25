use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use anyhow::{bail, Context, Result};
use clap::{Parser, Subcommand};
use drive_core::{
    decode_b64, decrypt_chunk, decrypt_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64,
    encrypt_metadata_pq, encrypt_pq_secret_key, generate_key, generate_pq_keypair, generate_salt,
    protocol::{ChangesResponse, ChunkRef, CommitNodeRequest, KeyStoreRecord, NodeResponse},
    unwrap_master_key_with_kek, wrap_master_key_with_kek, ChunkEncryptor, FileMetadata, PqKeyPair,
    PqPublicKey, PQ_CIPHER_SUITE,
};
use reqwest::blocking::{Client, RequestBuilder, Response};
use uuid::Uuid;

const DEFAULT_KEYSTORE_ID: &str = "default";

#[derive(Parser)]
#[command(
    name = "drive-cli",
    about = "Post-quantum (ML-KEM-1024 + X25519 + AES-256-GCM) zero-knowledge drive CLI client"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Generate a random master key + hybrid PQ keypair, wrap with Argon2id KEK, and upload to /api/v1/keystore/default.
    InitKey {
        /// Base URL of the drive server (e.g. http://127.0.0.1:8080).
        #[arg(long)]
        server: String,

        /// Vault password used for Argon2id KEK derivation.
        #[arg(long)]
        password: String,

        /// Optional Bearer API token (when server API_TOKEN is configured).
        #[arg(long)]
        token: Option<String>,
    },

    /// Chunk, encrypt (AES-256-GCM + ML-KEM-1024/X25519 metadata), upload blobs, and commit node.
    Upload {
        /// Base URL of the drive server.
        #[arg(long)]
        server: String,

        /// Vault password used to unlock the keystore.
        #[arg(long)]
        password: String,

        /// Optional Bearer API token.
        #[arg(long)]
        token: Option<String>,

        /// Path to the local file to upload.
        file_path: PathBuf,
    },

    /// Fetch node metadata, decrypt with hybrid PQ key, download/decrypt chunks, and verify BLAKE3 integrity.
    Download {
        /// Base URL of the drive server.
        #[arg(long)]
        server: String,

        /// Vault password used to unlock the keystore.
        #[arg(long)]
        password: String,

        /// Optional Bearer API token.
        #[arg(long)]
        token: Option<String>,

        /// UUID of the node to download.
        #[arg(long)]
        node_id: Uuid,

        /// Output file path.
        #[arg(long)]
        out: PathBuf,
    },

    /// Print delta sync events from /api/v1/sync/changes.
    Changes {
        /// Base URL of the drive server.
        #[arg(long)]
        server: String,

        /// Optional Bearer API token.
        #[arg(long)]
        token: Option<String>,

        /// Cursor sequence ID (events strictly greater than this value are returned).
        #[arg(long, default_value_t = 0)]
        since: i64,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    match cli.command {
        Command::InitKey {
            server,
            password,
            token,
        } => cmd_init_key(&server, &password, token.as_deref()),
        Command::Upload {
            server,
            password,
            token,
            file_path,
        } => cmd_upload(&server, &password, token.as_deref(), &file_path),
        Command::Download {
            server,
            password,
            token,
            node_id,
            out,
        } => cmd_download(&server, &password, token.as_deref(), node_id, &out),
        Command::Changes {
            server,
            token,
            since,
        } => cmd_changes(&server, token.as_deref(), since),
    }
}

fn cmd_init_key(server: &str, password: &str, token: Option<&str>) -> Result<()> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let salt = generate_salt();
    let kek = derive_kek(password, &salt)?;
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

    let url = format!("{base_url}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}");
    let resp = with_auth(client.put(&url), token).json(&record).send()?;
    ensure_success(resp)?;

    println!(
        "Initialized keystore '{DEFAULT_KEYSTORE_ID}' with cipher suite {PQ_CIPHER_SUITE}"
    );
    Ok(())
}

fn cmd_upload(server: &str, password: &str, token: Option<&str>, file_path: &Path) -> Result<()> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("file path must have a valid UTF-8 filename")?
        .to_string();

    let file = File::open(file_path)
        .with_context(|| format!("failed to open input file {}", file_path.display()))?;
    let mime_type = guess_mime_type(file_path).to_string();

    let pq_keypair = fetch_and_unlock_keystore(&client, base_url, password, token)?;
    let file_key = generate_key();

    let mut encryptor = ChunkEncryptor::new(BufReader::new(file), file_key);
    let mut chunks = Vec::new();

    while let Some(chunk) = encryptor.next_chunk()? {
        let blob_id = Uuid::new_v4();
        let size_bytes = i64::try_from(chunk.ciphertext.len()).context("chunk size overflow")?;

        let url = format!("{base_url}/api/v1/blobs/{blob_id}");
        let resp = with_auth(client.put(&url), token)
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
        mime_type,
        file_key,
        blake3_hash: summary.blake3_hash,
    };

    // Post-quantum hybrid sealed metadata by default (ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM).
    let encrypted_meta = encrypt_metadata_pq(&pq_keypair.public, &metadata)?;
    let node_id = Uuid::new_v4();

    let req = CommitNodeRequest {
        id: node_id,
        parent_id: None,
        is_dir: false,
        encrypted_meta_b64: encode_b64(&encrypted_meta),
        chunks,
    };

    let url = format!("{base_url}/api/v1/nodes");
    let resp = with_auth(client.post(&url), token).json(&req).send()?;
    let resp = ensure_success(resp)?;
    let stored: NodeResponse = resp.json()?;

    println!("node_id: {}", stored.id);
    println!("chunks: {}", stored.chunks.len());
    println!("blake3: {}", metadata.blake3_hash);
    Ok(())
}

fn cmd_download(
    server: &str,
    password: &str,
    token: Option<&str>,
    node_id: Uuid,
    out_path: &Path,
) -> Result<()> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let pq_keypair = fetch_and_unlock_keystore(&client, base_url, password, token)?;

    let url = format!("{base_url}/api/v1/nodes/{node_id}");
    let resp = with_auth(client.get(&url), token).send()?;
    let resp = ensure_success(resp)?;
    let mut node: NodeResponse = resp.json()?;

    if node.is_dir {
        bail!("node {node_id} is a directory, not a file");
    }

    let raw_meta = decode_b64(&node.encrypted_meta_b64)?;
    let metadata = decrypt_metadata_pq(&pq_keypair.secret, &raw_meta)?;

    node.chunks.sort_by_key(|c| c.chunk_index);

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let out_file = File::create(out_path)
        .with_context(|| format!("failed to create output file {}", out_path.display()))?;
    let mut writer = BufWriter::new(out_file);
    let mut hasher = blake3::Hasher::new();
    let mut total_written: u64 = 0;

    for chunk in &node.chunks {
        let blob_url = format!("{base_url}/api/v1/blobs/{}", chunk.blob_id);
        let resp = with_auth(client.get(&blob_url), token).send()?;
        let resp = ensure_success(resp)?;
        let encrypted_bytes = resp.bytes()?;

        let plaintext = decrypt_chunk(&metadata.file_key, &encrypted_bytes)?;
        hasher.update(&plaintext);
        writer.write_all(&plaintext)?;
        total_written += plaintext.len() as u64;
    }

    writer.flush()?;

    if total_written != metadata.size_bytes {
        bail!(
            "decrypted size mismatch: expected {} bytes, got {}",
            metadata.size_bytes,
            total_written
        );
    }

    let actual_blake3 = hasher.finalize().to_hex().to_string();
    if actual_blake3 != metadata.blake3_hash {
        bail!(
            "BLAKE3 integrity mismatch: expected {}, got {}",
            metadata.blake3_hash,
            actual_blake3
        );
    }

    println!(
        "Downloaded {} ({} bytes, blake3: {}) -> {}",
        metadata.name,
        total_written,
        actual_blake3,
        out_path.display()
    );
    Ok(())
}

fn cmd_changes(server: &str, token: Option<&str>, since: i64) -> Result<()> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let url = format!("{base_url}/api/v1/sync/changes?since={since}");
    let resp = with_auth(client.get(&url), token).send()?;
    let resp = ensure_success(resp)?;
    let changes: ChangesResponse = resp.json()?;

    println!("latest_seq: {}", changes.latest_seq);
    for ev in &changes.events {
        println!(
            "seq={} action={} node_id={} created_at={}",
            ev.seq_id, ev.action, ev.node_id, ev.created_at
        );
    }
    Ok(())
}

fn fetch_and_unlock_keystore(
    client: &Client,
    base_url: &str,
    password: &str,
    token: Option<&str>,
) -> Result<PqKeyPair> {
    let url = format!("{base_url}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}");
    let resp = with_auth(client.get(&url), token).send()?;
    let resp = ensure_success(resp).context("keystore not initialized; run `init-key` first")?;
    let record: KeyStoreRecord = resp.json()?;

    if record.cipher_suite != PQ_CIPHER_SUITE {
        bail!(
            "unsupported cipher suite '{}' (expected '{}')",
            record.cipher_suite,
            PQ_CIPHER_SUITE
        );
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
        bail!("server pq_public_key does not match decrypted PQ secret key");
    }

    Ok(PqKeyPair { public, secret })
}

fn with_auth(builder: RequestBuilder, token: Option<&str>) -> RequestBuilder {
    match token {
        Some(t) => builder.bearer_auth(t),
        None => builder,
    }
}

fn ensure_success(resp: Response) -> Result<Response> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().unwrap_or_default();
    bail!("server returned status {status}: {body}");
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
