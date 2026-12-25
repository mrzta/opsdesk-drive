use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand};
use drive_core::{
    decrypt_chunk, decrypt_master_key, decrypt_metadata_pq, decrypt_pq_secret_key, derive_kek,
    encrypt_chunk, encrypt_master_key, encrypt_metadata_pq, encrypt_pq_secret_key,
    generate_file_key, generate_master_key, generate_pq_keypair, generate_salt,
    protocol::{
        ChunkRef, CommitNodeRequest, CommitNodeResponse, NodeResponse, VaultKeyBundle,
    },
    read_next_chunk, FileMetadata, PqKeyPair, PqPublicKey, PQ_CIPHER_SUITE,
};
use reqwest::{Client, StatusCode};
use thiserror::Error;
use uuid::Uuid;

#[derive(Debug, Error)]
enum CliError {
    #[error("crypto error: {0}")]
    Core(#[from] drive_core::CoreError),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("server returned status {status}: {body}")]
    Server { status: StatusCode, body: String },

    #[error("integrity error: {0}")]
    Integrity(String),

    #[error("invalid argument: {0}")]
    InvalidArg(String),
}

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
    /// Encrypt (post-quantum hybrid ML-KEM-1024 + X25519 + AES-256-GCM) and upload a file.
    Upload {
        /// Base URL of the drive server (e.g. http://127.0.0.1:8080).
        #[arg(long)]
        server: String,

        /// Vault password used to derive the Key Encryption Key via Argon2id.
        #[arg(long)]
        password: String,

        /// Path to the local file to upload.
        file_path: PathBuf,
    },

    /// Fetch, post-quantum decapsulate/decrypt, and reconstruct a file.
    Download {
        /// Base URL of the drive server (e.g. http://127.0.0.1:8080).
        #[arg(long)]
        server: String,

        /// Vault password used to derive the Key Encryption Key via Argon2id.
        #[arg(long)]
        password: String,

        /// UUID of the node to download.
        #[arg(long)]
        node_id: Uuid,

        /// Output path where the decrypted file will be written.
        #[arg(long)]
        out: PathBuf,
    },
}

#[tokio::main]
async fn main() {
    let cli = Cli::parse();
    let result = match cli.command {
        Command::Upload {
            server,
            password,
            file_path,
        } => upload(&server, &password, &file_path).await,
        Command::Download {
            server,
            password,
            node_id,
            out,
        } => download(&server, &password, node_id, &out).await,
    };

    if let Err(err) = result {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

async fn upload(server: &str, password: &str, file_path: &Path) -> Result<(), CliError> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| CliError::InvalidArg("file path must have a valid UTF-8 filename".into()))?
        .to_string();

    let file = File::open(file_path)?;
    let size_bytes = file.metadata()?.len();
    let mime_type = guess_mime_type(file_path).to_string();

    let pq_keypair = load_or_init_vault(&client, base_url, password).await?;
    let file_key = generate_file_key();

    let mut reader = BufReader::new(file);
    let mut chunks = Vec::new();

    while let Some(plaintext_chunk) = read_next_chunk(&mut reader)? {
        let encrypted_chunk = encrypt_chunk(&plaintext_chunk, &file_key)?;
        let blob_id = Uuid::new_v4();
        let encrypted_len = i64::try_from(encrypted_chunk.len())
            .map_err(|_| CliError::Integrity("chunk size overflow".into()))?;

        let url = format!("{base_url}/api/v1/blobs/{blob_id}");
        let resp = client
            .put(&url)
            .header("content-type", "application/octet-stream")
            .body(encrypted_chunk)
            .send()
            .await?;

        ensure_success(resp).await?;

        chunks.push(ChunkRef {
            blob_id,
            size_bytes: encrypted_len,
        });
    }

    let metadata = FileMetadata {
        name: file_name,
        size_bytes,
        mime_type,
        file_key,
    };
    // Default metadata protection: Hybrid ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM.
    let encrypted_meta = encrypt_metadata_pq(&metadata, &pq_keypair.public)?;

    let commit_req = CommitNodeRequest {
        id: None,
        parent_id: None,
        is_dir: false,
        encrypted_meta,
        chunks,
    };

    let resp = client
        .post(format!("{base_url}/api/v1/nodes"))
        .json(&commit_req)
        .send()
        .await?;
    let resp = ensure_success(resp).await?;
    let committed: CommitNodeResponse = resp.json().await?;

    println!("{}", committed.id);
    Ok(())
}

async fn download(
    server: &str,
    password: &str,
    node_id: Uuid,
    out_path: &Path,
) -> Result<(), CliError> {
    let base_url = server.trim_end_matches('/');
    let client = Client::new();

    let pq_keypair = load_vault(&client, base_url, password).await?;

    let resp = client
        .get(format!("{base_url}/api/v1/nodes/{node_id}"))
        .send()
        .await?;
    let resp = ensure_success(resp).await?;
    let mut node: NodeResponse = resp.json().await?;

    if node.is_dir {
        return Err(CliError::InvalidArg(format!(
            "node {node_id} is a directory, not a file"
        )));
    }

    let metadata = decrypt_metadata_pq(&node.encrypted_meta, &pq_keypair.secret)?;
    node.chunks.sort_by_key(|c| c.chunk_index);

    if let Some(parent) = out_path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }

    let out_file = File::create(out_path)?;
    let mut writer = BufWriter::new(out_file);
    let mut total_written: u64 = 0;

    for chunk in &node.chunks {
        let resp = client
            .get(format!("{base_url}/api/v1/blobs/{}", chunk.blob_id))
            .send()
            .await?;
        let resp = ensure_success(resp).await?;
        let encrypted_bytes = resp.bytes().await?;

        let plaintext = decrypt_chunk(&encrypted_bytes, &metadata.file_key)?;
        writer.write_all(&plaintext)?;
        total_written += plaintext.len() as u64;
    }

    writer.flush()?;

    if total_written != metadata.size_bytes {
        return Err(CliError::Integrity(format!(
            "decrypted size mismatch: expected {} bytes, got {}",
            metadata.size_bytes, total_written
        )));
    }

    eprintln!(
        "Downloaded {} ({} bytes, {}) -> {}",
        metadata.name,
        total_written,
        PQ_CIPHER_SUITE,
        out_path.display()
    );
    Ok(())
}

async fn load_vault(client: &Client, base_url: &str, password: &str) -> Result<PqKeyPair, CliError> {
    let resp = client
        .get(format!("{base_url}/api/v1/vault/key"))
        .send()
        .await?;
    let resp = ensure_success(resp).await?;
    let bundle: VaultKeyBundle = resp.json().await?;
    unlock_bundle(&bundle, password)
}

async fn load_or_init_vault(
    client: &Client,
    base_url: &str,
    password: &str,
) -> Result<PqKeyPair, CliError> {
    let url = format!("{base_url}/api/v1/vault/key");
    let resp = client.get(&url).send().await?;

    if resp.status() == StatusCode::NOT_FOUND {
        let salt = generate_salt();
        let kek = derive_kek(password, &salt)?;
        let master_key = generate_master_key();
        let encrypted_master_key = encrypt_master_key(&master_key, &kek)?;

        let pq_keypair = generate_pq_keypair();
        let encrypted_pq_secret_key = encrypt_pq_secret_key(&pq_keypair.secret, &kek)?;

        let bundle = VaultKeyBundle {
            cipher_suite: PQ_CIPHER_SUITE.to_string(),
            salt: salt.to_vec(),
            encrypted_master_key,
            pq_public_key: pq_keypair.public.to_bytes(),
            encrypted_pq_secret_key,
        };

        let put_resp = client.put(&url).json(&bundle).send().await?;
        if put_resp.status() == StatusCode::CONFLICT {
            return load_vault(client, base_url, password).await;
        }
        ensure_success(put_resp).await?;
        return Ok(pq_keypair);
    }

    let resp = ensure_success(resp).await?;
    let bundle: VaultKeyBundle = resp.json().await?;
    unlock_bundle(&bundle, password)
}

fn unlock_bundle(bundle: &VaultKeyBundle, password: &str) -> Result<PqKeyPair, CliError> {
    if bundle.cipher_suite != PQ_CIPHER_SUITE {
        return Err(CliError::Integrity(format!(
            "unsupported vault cipher suite: {} (expected {})",
            bundle.cipher_suite, PQ_CIPHER_SUITE
        )));
    }

    let kek = derive_kek(password, &bundle.salt)?;
    let _master_key = decrypt_master_key(&bundle.encrypted_master_key, &kek)?;
    let secret = decrypt_pq_secret_key(&bundle.encrypted_pq_secret_key, &kek)?;
    let public = PqPublicKey::from_bytes(&bundle.pq_public_key)?;

    if secret.public_key() != public {
        return Err(CliError::Integrity(
            "server pq_public_key does not match decrypted PQ secret key".into(),
        ));
    }

    Ok(PqKeyPair { public, secret })
}

async fn ensure_success(resp: reqwest::Response) -> Result<reqwest::Response, CliError> {
    let status = resp.status();
    if status.is_success() {
        return Ok(resp);
    }
    let body = resp.text().await.unwrap_or_default();
    Err(CliError::Server { status, body })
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
