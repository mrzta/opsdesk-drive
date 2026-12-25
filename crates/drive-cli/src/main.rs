use std::{
    fs::{self, File},
    io::{BufReader, BufWriter, Write},
    path::{Path, PathBuf},
};

use clap::{Parser, Subcommand};
use drive_core::{
    decrypt_chunk, decrypt_master_key, decrypt_metadata, derive_kek, encrypt_chunk,
    encrypt_master_key, encrypt_metadata, generate_file_key, generate_master_key, generate_salt,
    protocol::{
        ChunkRef, CommitNodeRequest, CommitNodeResponse, NodeResponse, VaultKeyBundle,
    },
    read_next_chunk, FileMetadata, KEY_LEN,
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
#[command(name = "drive-cli", about = "Zero-knowledge encrypted drive CLI client")]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Encrypt and upload a file to the blind storage server.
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

    /// Fetch, decrypt, and reconstruct a file from the blind storage server.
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

    let master_key = load_or_init_master_key(&client, base_url, password).await?;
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
    let encrypted_meta = encrypt_metadata(&metadata, &master_key)?;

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

    let master_key = load_master_key(&client, base_url, password).await?;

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

    let metadata = decrypt_metadata(&node.encrypted_meta, &master_key)?;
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
        "Downloaded {} ({} bytes) -> {}",
        metadata.name,
        total_written,
        out_path.display()
    );
    Ok(())
}

async fn load_master_key(
    client: &Client,
    base_url: &str,
    password: &str,
) -> Result<[u8; KEY_LEN], CliError> {
    let resp = client
        .get(format!("{base_url}/api/v1/vault/key"))
        .send()
        .await?;
    let resp = ensure_success(resp).await?;
    let bundle: VaultKeyBundle = resp.json().await?;

    let kek = derive_kek(password, &bundle.salt)?;
    let master_key = decrypt_master_key(&bundle.encrypted_master_key, &kek)?;
    Ok(master_key)
}

async fn load_or_init_master_key(
    client: &Client,
    base_url: &str,
    password: &str,
) -> Result<[u8; KEY_LEN], CliError> {
    let url = format!("{base_url}/api/v1/vault/key");
    let resp = client.get(&url).send().await?;

    if resp.status() == StatusCode::NOT_FOUND {
        let salt = generate_salt();
        let kek = derive_kek(password, &salt)?;
        let master_key = generate_master_key();
        let encrypted_master_key = encrypt_master_key(&master_key, &kek)?;

        let bundle = VaultKeyBundle {
            salt: salt.to_vec(),
            encrypted_master_key,
        };

        let put_resp = client.put(&url).json(&bundle).send().await?;
        if put_resp.status() == StatusCode::CONFLICT {
            // Another client initialized the vault concurrently; fetch and unlock it.
            return load_master_key(client, base_url, password).await;
        }
        ensure_success(put_resp).await?;
        return Ok(master_key);
    }

    let resp = ensure_success(resp).await?;
    let bundle: VaultKeyBundle = resp.json().await?;
    let kek = derive_kek(password, &bundle.salt)?;
    let master_key = decrypt_master_key(&bundle.encrypted_master_key, &kek)?;
    Ok(master_key)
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
