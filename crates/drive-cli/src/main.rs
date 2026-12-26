mod backup;
mod client;
mod history;
mod shares;
mod verify;

use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    time::Instant,
};

use anyhow::{bail, Context, Result};
use clap::{Args, Parser, Subcommand};
use drive_core::{
    authenticate_metadata, decode_b64, decrypt_stored_chunk, decrypt_metadata, decrypt_metadata_pq, decrypt_node_metadata,
    decrypt_node_metadata_pq, decrypt_pq_secret_key, derive_kek, encode_b64, encrypt_chunk,
    encrypt_metadata, encrypt_metadata_pq, encrypt_pq_secret_key, generate_key,
    generate_pq_keypair, node_metadata_aad, read_chunk_into, unwrap_master_key, verify_metadata,
    wrap_master_key, EncryptedMasterKey, FileMetadata, NodeBinding, NodeKind, NodeMetadata, PqKeyPair, PqPublicKey, SealedMetadata,
    SecretKey,
    CHUNK_SIZE, ENVELOPE_VERSION_AES256_GCM, PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, SALT_LEN,
};
use uuid::Uuid;

use crate::client::{
    ChunkRefDto, CommitNodeRequest, DriveApiClient, KeyStoreDto, NodeResponse,
};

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


#[derive(Debug, Clone, Args)]
struct RevokeInviteArgs {
    /// UUID of the invitation to revoke (positional).
    invite_id: Option<Uuid>,
    /// UUID of the invitation to revoke.
    #[arg(long = "invite-id")]
    invite_id_option: Option<Uuid>,
    /// UUID of the invitation to revoke.
    #[arg(long = "id")]
    id_option: Option<Uuid>,
}

impl RevokeInviteArgs {
    fn uuid(&self) -> Result<Uuid> {
        self.invite_id
            .or(self.invite_id_option)
            .or(self.id_option)
            .context("pass the invitation UUID (positional or --invite-id/--id)")
    }
}

#[derive(Debug, Subcommand)]
enum InviteCommand {
    /// Create a random, single-use invitation code with an end date.
    #[command(alias = "new")]
    Create {
        /// Absolute Unix timestamp when the code stops working.
        #[arg(long)]
        expires_at: Option<i64>,

        /// Lifetime in seconds from now (default: 7 days).
        #[arg(long)]
        expires_in: Option<u64>,
    },

    /// List invitation metadata; plaintext codes are never shown again.
    #[command(alias = "ls")]
    List,

    /// Revoke an invitation so it cannot be used.
    #[command(alias = "delete", alias = "remove")]
    Revoke {
        #[command(flatten)]
        args: RevokeInviteArgs,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Generate a random master key + hybrid PQ keypair, wrap with Argon2id KEK, and upload to `/api/v1/keystore/default`.
    InitKey {
        /// Overwrite an existing keystore if one already exists on the server.
        #[arg(long)]
        force: bool,
    },

    /// Save the encrypted key bundle to a local file. Without it, losing the server's database
    /// makes every file unreadable.
    BackupKey {
        /// Backup file to create (must not exist yet).
        #[arg(long)]
        out: PathBuf,
    },

    /// Put a key bundle saved by `backup-key` back on the server.
    RestoreKey {
        /// Backup file to read.
        #[arg(long = "in")]
        input: PathBuf,

        /// Replace a different keystore that is already on the server.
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

        /// Logical file version (bound into chunk AAD and `--resume` blob ID derivation).
        #[arg(long, default_value_t = DEFAULT_FILE_VERSION)]
        version: u64,

        /// Optional upload session salt for deterministic `--resume` isolation across retries.
        #[arg(long)]
        session: Option<String>,

        /// Check `HEAD /api/v1/blobs/{blob_id}` and skip chunks already present on disk.
        #[arg(long)]
        resume: bool,
    },

    /// List all non-deleted nodes by decrypting metadata locally.
    Ls,

    /// Display encrypted-drive storage usage and blob disk capacity.
    Usage,

    /// Fetch node metadata, decrypt, stream-download chunks, verify BLAKE3, and atomically write to `--out`.
    Download {
        /// UUID of the node to download.
        #[arg(long)]
        node_id: Uuid,

        /// Destination file path.
        #[arg(long)]
        out: PathBuf,

        /// Download even if the file details are not authenticated. Use only for files uploaded
        /// by an older version, and check the result: the server could have forged them.
        #[arg(long)]
        allow_unverified: bool,
    },

    /// List deleted items that can still be restored.
    Trash,

    /// Take an item out of the trash, along with any folders above it that are in the trash.
    Restore {
        /// UUID of the node to restore.
        #[arg(long)]
        node_id: Uuid,

        /// Also restore everything in the trash below this folder.
        #[arg(long)]
        contents: bool,
    },

    /// Permanently delete an item in the trash and everything below it. This cannot be undone.
    Purge {
        /// UUID of the node to delete for good.
        #[arg(long)]
        node_id: Uuid,
    },

    /// List the replaced versions of a file that can still be restored.
    Versions {
        /// UUID of the file.
        #[arg(long)]
        node_id: Uuid,
    },

    /// Give a file the contents of an earlier version, as a new version. Name and folder stay.
    RestoreVersion {
        /// UUID of the file.
        #[arg(long)]
        node_id: Uuid,

        /// Version number shown by `versions`.
        #[arg(long)]
        version: u64,
    },

    /// Create a public, zero-knowledge link for an encrypted file.
    Share {
        /// UUID of the file node.
        #[arg(long)]
        node_id: Uuid,

        /// Absolute Unix timestamp when the link expires.
        #[arg(long, conflicts_with = "expires_in")]
        expires_at: Option<i64>,

        /// Relative lifetime in seconds from now.
        #[arg(long)]
        expires_in: Option<u64>,
    },

    /// Revoke a public share link.
    RevokeShare {
        /// UUID returned by `share`.
        #[arg(long)]
        share_id: Uuid,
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

    /// Manage single-use invitation codes (create, list, revoke).
    #[command(alias = "invites")]
    Invite {
        #[command(subcommand)]
        command: InviteCommand,
    },

    /// Create a random, single-use invitation code with an end date.
    #[command(alias = "create-invite")]
    InviteCreate {
        /// Absolute Unix timestamp when the code stops working.
        #[arg(long)]
        expires_at: Option<i64>,

        /// Lifetime in seconds from now (default: 7 days).
        #[arg(long)]
        expires_in: Option<u64>,
    },

    /// List invitation metadata; plaintext codes are never shown again.
    #[command(alias = "list-invites")]
    InviteList,

    /// Revoke an invitation so it cannot be used.
    #[command(alias = "revoke-invite")]
    InviteRevoke {
        #[command(flatten)]
        args: RevokeInviteArgs,
    },

    /// Check every stored item and kept version for missing or damaged data. Changes nothing.
    Verify {
        /// Check only that blobs are present with the expected size; do not download or decrypt.
        #[arg(long)]
        quick: bool,

        /// Continue an interrupted check from its saved progress.
        #[arg(long)]
        resume: bool,

        /// Progress file used by `--resume` (defaults to a file in the system temp folder).
        #[arg(long)]
        state: Option<PathBuf>,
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
        Command::BackupKey { out } => {
            let password = resolve_password(cli.password)?;
            backup::cmd_backup_key(&api, &password, &out)
        }
        Command::RestoreKey { input, force } => {
            let password = resolve_password(cli.password)?;
            backup::cmd_restore_key(&api, &password, &input, force)
        }
        Command::Upload {
            file_path,
            parent_id,
            version,
            session,
            resume,
        } => {
            let password = resolve_password(cli.password)?;
            cmd_upload(
                &api,
                &password,
                &file_path,
                parent_id,
                version,
                session.as_deref(),
                resume,
            )
        }
        Command::Ls => {
            let password = resolve_password(cli.password)?;
            cmd_ls(&api, &password)
        }
        Command::Usage => cmd_usage(&api),
        Command::Download {
            node_id,
            out,
            allow_unverified,
        } => {
            let password = resolve_password(cli.password)?;
            cmd_download(&api, &password, node_id, &out, allow_unverified)
        }
        Command::Trash => {
            let password = resolve_password(cli.password)?;
            history::cmd_trash(&api, &password)
        }
        Command::Restore { node_id, contents } => history::cmd_restore(&api, node_id, contents),
        Command::Purge { node_id } => history::cmd_purge(&api, node_id),
        Command::Versions { node_id } => {
            let password = resolve_password(cli.password)?;
            history::cmd_versions(&api, &password, node_id)
        }
        Command::RestoreVersion { node_id, version } => {
            let password = resolve_password(cli.password)?;
            history::cmd_restore_version(&api, &password, node_id, version)
        }
        Command::Share {
            node_id,
            expires_at,
            expires_in,
        } => {
            let password = resolve_password(cli.password)?;
            cmd_share(&api, &password, node_id, expires_at, expires_in)
        }
        Command::RevokeShare { share_id } => cmd_revoke_share(&api, share_id),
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
        Command::Invite { command } => match command {
            InviteCommand::Create {
                expires_at,
                expires_in,
            } => cmd_invite_create(&api, expires_at, expires_in),
            InviteCommand::List => cmd_invite_list(&api),
            InviteCommand::Revoke { args } => cmd_invite_revoke(&api, args.uuid()?),
        },
        Command::InviteCreate {
            expires_at,
            expires_in,
        } => cmd_invite_create(&api, expires_at, expires_in),
        Command::InviteList => cmd_invite_list(&api),
        Command::InviteRevoke { args } => cmd_invite_revoke(&api, args.uuid()?),
        Command::Verify {
            quick,
            resume,
            state,
        } => {
            let password = if quick {
                cli.password.filter(|pw| !pw.is_empty())
            } else {
                Some(resolve_password(cli.password)?)
            };
            verify::cmd_verify(
                &api,
                password.as_deref(),
                verify::VerifyOptions {
                    quick,
                    resume,
                    state_path: state.as_deref(),
                },
            )
        }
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

fn cmd_invite_create(
    api: &DriveApiClient,
    expires_at: Option<i64>,
    expires_in: Option<u64>,
) -> Result<()> {
    let created = api.create_invite(expires_at, expires_in)?;
    println!("invite_id: {}", created.id);
    println!("code: {}", created.code);
    println!("expires_at: {}", created.expires_at);
    Ok(())
}

fn cmd_invite_list(api: &DriveApiClient) -> Result<()> {
    let invites = api.list_invites()?;
    println!("invite_id | expires_at | state");
    println!("----------+------------+-------");
    for invite in invites {
        let state = if invite.active {
            "active"
        } else if invite.used_at.is_some() {
            "used"
        } else if invite.revoked_at.is_some() {
            "revoked"
        } else {
            "expired"
        };
        println!("{} | {} | {}", invite.id, invite.expires_at, state);
    }
    Ok(())
}

fn cmd_invite_revoke(api: &DriveApiClient, invite_id: Uuid) -> Result<()> {
    api.revoke_invite(invite_id)?;
    println!("revoked: {invite_id}");
    Ok(())
}

fn cmd_usage(api: &DriveApiClient) -> Result<()> {
    let usage = api.get_usage()?;
    println!("Used:          {}", format_bytes(usage.used_bytes));
    println!("Reclaimable:   {}", format_bytes(usage.reclaimable_bytes));
    println!("Files:         {}", usage.file_count);
    println!("Folders:       {}", usage.folder_count);
    println!("Free disk:     {}", format_bytes(usage.free_bytes));
    Ok(())
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} {}", UNITS[unit])
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

fn cmd_init_key(api: &DriveApiClient, password: &str, force: bool) -> Result<()> {
    if !force && api.get_keystore(DEFAULT_KEYSTORE_ID)?.is_some() {
        bail!(
            "keystore '{DEFAULT_KEYSTORE_ID}' already exists on server (re-run with --force to overwrite)"
        );
    }

    api.put_keystore(DEFAULT_KEYSTORE_ID, &new_keystore(password)?)?;
    println!("Initialized keystore '{DEFAULT_KEYSTORE_ID}' ({PQ_CIPHER_SUITE})");
    println!("Back it up now: drive-cli backup-key --out <FILE>");
    Ok(())
}

/// Generate a fresh master key and PQ keypair, wrapped by `password`.
fn new_keystore(password: &str) -> Result<KeyStoreDto> {
    let master_key = generate_key();
    let wrapped = wrap_master_key(password, &master_key)?;
    let kek = derive_kek(password, &wrapped.salt)?;

    let pq_kp = generate_pq_keypair();
    let wrapped_pq_secret = encrypt_pq_secret_key(&pq_kp.secret, &kek)?;

    Ok(KeyStoreDto {
        cipher_suite: PQ_CIPHER_SUITE.to_string(),
        salt_b64: encode_b64(&wrapped.salt),
        wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
        pq_public_key_b64: Some(encode_b64(&pq_kp.public.to_bytes())),
        wrapped_pq_secret_key_b64: Some(encode_b64(&wrapped_pq_secret)),
        updated_at: None,
    })
}

fn cmd_upload(
    api: &DriveApiClient,
    password: &str,
    file_path: &Path,
    parent_id: Option<Uuid>,
    version: u64,
    session: Option<&str>,
    resume: bool,
) -> Result<()> {
    if version < 1 {
        bail!("--version must be >= 1");
    }

    let start = Instant::now();
    let file_name = file_path
        .file_name()
        .and_then(|n| n.to_str())
        .context("file_path must have a valid UTF-8 filename")?
        .to_string();
    let mime_type = guess_mime_type(file_path).to_string();

    let vault = fetch_and_unlock_vault(api, password)?;

    // In `--resume` mode, deterministically derive `(node_id, file_key, blob_id[i])` from
    // `(master_key, file_blake3, version, session)` so retries within the same version/session
    // skip already-uploaded chunks via HEAD while any modified content, bumped version, or
    // distinct session produces collision-free blob UUIDs that never overwrite older versions.
    let (node_id, file_key, resume_digest) = if resume {
        let (digest, _) = hash_file_bounded(file_path)?;
        let (nid, fkey) = plan_resume(api, &vault, &digest, version, session, &file_name)?;
        (nid, fkey, Some(digest))
    } else {
        (Uuid::new_v4(), generate_key(), None)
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

        let blob_id = match resume_digest.as_ref() {
            Some(digest) => derive_resume_blob_id(&file_key, node_id, version, chunk_index, digest),
            None => Uuid::new_v4(),
        };

        let size_bytes = if resume
            && let Some(existing_len) = api.head_blob(blob_id)?
        {
            skipped_chunks += 1;
            i64::try_from(existing_len).context("existing blob size overflow")?
        } else {
            let encrypted = encrypt_chunk(&file_key, node_id, chunk_index, version, plaintext)?;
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
        content_version: None,
        starred: false,
    };

    let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
    let sealed_meta = match &vault.pq_keypair {
        Some(kp) => encrypt_metadata_pq(&kp.public, &metadata, &aad)?,
        None => encrypt_metadata(&vault.master_key, &metadata, &aad)?,
    };
    let binding = NodeBinding {
        node_id,
        parent_id,
        version,
        kind: NodeKind::File,
    };
    let encrypted_meta = authenticate_metadata(&vault.master_key, &binding, &sealed_meta);

    let req = CommitNodeRequest {
        id: node_id,
        parent_id,
        is_dir: false,
        encrypted_meta_b64: encode_b64(&encrypted_meta),
        version: i64::try_from(version).context("version overflow")?,
        chunks,
    };
    let stored = api.commit_node(&req)?;

    let elapsed_secs = start.elapsed().as_secs_f64().max(1e-6);
    let throughput_mb_s = (total_plaintext_bytes as f64 / (1024.0 * 1024.0)) / elapsed_secs;

    println!("node_id: {}", stored.id);
    println!("version: {}", stored.version);
    println!("chunk_count: {}", stored.chunks.len());
    if resume {
        println!("resumed_skipped_chunks: {skipped_chunks}");
    }
    println!("size_bytes: {total_plaintext_bytes}");
    println!("blake3_hash: {blake3_hash}");
    println!("throughput: {throughput_mb_s:.2} MB/s");
    Ok(())
}

/// Pick the `(node_id, file_key)` for a `--resume` upload, taking existing nodes into account.
///
/// Resume IDs depend only on content, version, and session, so this content may already be stored:
/// - under a deleted node: derive the next deterministic ID, so the re-upload is itself resumable.
/// - under another name: refuse, because the upload would not create a second file.
fn plan_resume(
    api: &DriveApiClient,
    vault: &UnlockedVault,
    digest: &[u8; 32],
    version: u64,
    session: Option<&str>,
    file_name: &str,
) -> Result<(Uuid, SecretKey)> {
    let mut session = session.map(str::to_string);
    loop {
        let (node_id, file_key) =
            derive_resume_plan(&vault.master_key, digest, version, session.as_deref());
        let Some(node) = api.find_node(node_id)? else {
            return Ok((node_id, file_key));
        };
        if let Some(deleted_at) = node.deleted_at {
            session = Some(session_after_delete(session.as_deref(), deleted_at));
            continue;
        }
        let (_, _, stored_name, verified) = decrypt_node_summary(vault, &node)?;
        if !verified {
            bail!(
                "this content is stored as node {node_id} without authenticated details, probably \
                 by an older version; upload without --resume to store a verified copy, then \
                 delete the old one"
            );
        }
        if stored_name != file_name {
            bail!(
                "identical content is already stored as '{stored_name}' (node {node_id}); \
                 upload without --resume to store a separate copy"
            );
        }
        return Ok((node_id, file_key));
    }
}

/// Session salt for re-uploading content whose previous node was deleted (matches `drive-ffi`).
fn session_after_delete(session: Option<&str>, deleted_at: i64) -> String {
    format!("{}|after-delete-{deleted_at}", session.unwrap_or(""))
}

fn cmd_share(
    api: &DriveApiClient,
    password: &str,
    node_id: Uuid,
    expires_at: Option<i64>,
    expires_in: Option<u64>,
) -> Result<()> {
    let expires_at = match expires_in {
        None => expires_at,
        Some(seconds) => {
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .context("system clock is before UNIX epoch")?
                .as_secs();
            let total = now
                .checked_add(seconds)
                .and_then(|value| i64::try_from(value).ok())
                .context("expires-in is too large")?;
            Some(total)
        }
    };

    let vault = fetch_and_unlock_vault(api, password)?;
    let node = api.get_node(node_id)?;
    if node.is_dir {
        bail!("node {node_id} is a directory, not a file");
    }
    let node_version =
        u64::try_from(node.version).context("invalid negative node version")?;
    let metadata = open_file_metadata(&vault, &node, false)?;
    let sealed = drive_core::seal_share(&metadata, node_version)?;
    let created = api.create_share(&crate::shares::CreateShareRequest {
        node_id,
        encrypted_payload_b64: sealed.encrypted_payload_b64,
        expires_at,
    })?;
    println!("{}/s/{}#{}", api.base_url(), created.id, sealed.link_key);
    if let Some(expires) = created.expires_at {
        println!("expires_at: {expires}");
    }
    Ok(())
}

fn cmd_revoke_share(api: &DriveApiClient, share_id: Uuid) -> Result<()> {
    api.revoke_share(share_id)?;
    println!("revoked: {share_id}");
    Ok(())
}

fn cmd_ls(api: &DriveApiClient, password: &str) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    let nodes = api.list_nodes()?;

    let mut decoded: HashMap<Uuid, (Option<Uuid>, &'static str, u64, String)> =
        HashMap::with_capacity(nodes.len());
    let (mut unverified, mut unreadable) = (0, 0);

    for node in &nodes {
        let (kind_str, size_bytes, name, state) = list_entry(&vault, node);
        match state {
            EntryState::Verified => {}
            EntryState::Unverified => unverified += 1,
            EntryState::Unreadable => unreadable += 1,
        }
        decoded.insert(node.id, (node.parent_id, kind_str, size_bytes, name));
    }

    println!("node_id | kind | size_bytes | path/name");
    println!("--------------------------------------+------+------------+----------");
    for node in &nodes {
        let (_, kind_str, size_bytes, _) = &decoded[&node.id];
        let full_path = resolve_display_path(&decoded, node.id);
        println!("{} | {} | {} | {}", node.id, kind_str, size_bytes, full_path);
    }
    if unverified > 0 {
        eprintln!(
            "warning: {unverified} node(s) marked [UNVERIFIED] were uploaded by an older version \
             or forged by the server; do not trust their names or contents"
        );
    }
    if unreadable > 0 {
        eprintln!(
            "warning: {unreadable} node(s) marked [UNREADABLE] are damaged, altered on the server, \
             or encrypted with different keys"
        );
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EntryState {
    Verified,
    Unverified,
    Unreadable,
}

/// `(kind, size_bytes, display_name, state)` for `ls`. Never fails, so that one bad entry cannot
/// hide all the others.
fn list_entry(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> (&'static str, u64, String, EntryState) {
    match decrypt_node_summary(vault, node) {
        Ok((kind, size, name, true)) => (kind, size, name, EntryState::Verified),
        Ok((kind, size, name, false)) => {
            (kind, size, format!("[UNVERIFIED] {name}"), EntryState::Unverified)
        }
        Err(err) => {
            let kind = if node.is_dir { "dir" } else { "file" };
            (kind, 0, format!("[UNREADABLE] {err:#}"), EntryState::Unreadable)
        }
    }
}

/// Fields of `node` that its metadata tag must match.
fn node_binding(node: &NodeResponse) -> Result<NodeBinding> {
    Ok(NodeBinding {
        node_id: node.id,
        parent_id: node.parent_id,
        version: u64::try_from(node.version).context("invalid negative node version")?,
        kind: if node.is_dir {
            NodeKind::Directory
        } else {
            NodeKind::File
        },
    })
}

/// Decrypt a file's details, refusing unauthenticated ones unless `allow_unverified`.
fn open_file_metadata(
    vault: &UnlockedVault,
    node: &NodeResponse,
    allow_unverified: bool,
) -> Result<FileMetadata> {
    let binding = node_binding(node)?;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let sealed = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => sealed,
        SealedMetadata::Unverified(sealed) if allow_unverified => sealed,
        SealedMetadata::Unverified(_) => bail!(
            "node {} has no authenticated details: it was uploaded by an older version or forged \
             by the server; pass --allow-unverified to download it anyway",
            node.id
        ),
    };
    decrypt_node_file_metadata(vault, node.id, binding.version, sealed)
}

/// Returns `(kind, size_bytes, name, verified)`.
fn decrypt_node_summary(
    vault: &UnlockedVault,
    node: &NodeResponse,
) -> Result<(&'static str, u64, String, bool)> {
    let binding = node_binding(node)?;
    let NodeBinding { version, kind, .. } = binding;
    let raw = decode_b64(&node.encrypted_meta_b64)?;
    let (raw_meta, verified) = match verify_metadata(&vault.master_key, &binding, &raw)? {
        SealedMetadata::Verified(sealed) => (sealed, true),
        SealedMetadata::Unverified(sealed) => (sealed, false),
    };

    if !node.is_dir
        && let Ok(file_meta) = decrypt_node_file_metadata(vault, node.id, version, raw_meta)
    {
        return Ok(("file", file_meta.size_bytes, file_meta.name, verified));
    }

    let node_meta: NodeMetadata = if raw_meta.starts_with(PQ_ENVELOPE_MAGIC) {
        let kp = vault
            .pq_keypair
            .as_ref()
            .context("node metadata is PQ-sealed, but keystore has no PQ secret key")?;
        decrypt_node_metadata_pq(&kp.secret, node.id, version, kind, raw_meta)?
    } else {
        decrypt_node_metadata(&vault.master_key, node.id, version, kind, raw_meta)?
    };

    match node_meta {
        NodeMetadata::File(f) => Ok(("file", f.size_bytes, f.name, verified)),
        NodeMetadata::Directory(d) => Ok(("dir", 0, d.name, verified)),
    }
}

fn resolve_display_path(
    decoded: &HashMap<Uuid, (Option<Uuid>, &'static str, u64, String)>,
    node_id: Uuid,
) -> String {
    let mut parts = Vec::new();
    let mut visited = HashSet::new();
    let mut current = Some(node_id);

    while let Some(id) = current {
        if !visited.insert(id) {
            break;
        }
        let Some((parent_id, _, _, name)) = decoded.get(&id) else {
            break;
        };
        parts.push(name.as_str());
        current = *parent_id;
    }

    parts.reverse();
    format!("/{}", parts.join("/"))
}

fn cmd_download(
    api: &DriveApiClient,
    password: &str,
    node_id: Uuid,
    out: &Path,
    allow_unverified: bool,
) -> Result<()> {
    let vault = fetch_and_unlock_vault(api, password)?;
    let mut node = api.get_node(node_id)?;

    if node.is_dir {
        bail!("node {node_id} is a directory, not a file");
    }

    let version = u64::try_from(node.version).context("invalid negative node version")?;
    let metadata = open_file_metadata(&vault, &node, allow_unverified)?;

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

        let chunk_version = metadata.chunk_version(version);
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
                decrypt_stored_chunk(&metadata.file_key, node.id, chunk_index, chunk_version, &encrypted)?;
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
        // Only the name is used, to scan for leaks, so unverified details are fine here.
        let meta = open_file_metadata(&vault, &node, true)?;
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
    unlock_keystore(&record, password)
}

fn unlock_keystore(record: &KeyStoreDto, password: &str) -> Result<UnlockedVault> {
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
                bail!("keystore pq_public_key does not match decrypted PQ secret key");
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
    fn cli_parses_invite_commands() {
        let cli = Cli::try_parse_from([
            "drive-cli",
            "invite",
            "create",
            "--expires-in",
            "3600",
            "--token",
            "tok",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Invite {
                command: InviteCommand::Create {
                    expires_at: None,
                    expires_in: Some(3600)
                }
            }
        ));

        let id = Uuid::new_v4();
        let cli = Cli::try_parse_from([
            "drive-cli",
            "invite",
            "revoke",
            "--invite-id",
            &id.to_string(),
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Invite {
                command: InviteCommand::Revoke { args }
            } if args.uuid().unwrap() == id
        ));

        let cli = Cli::try_parse_from([
            "drive-cli",
            "invite-create",
            "--expires-at",
            "1700000000",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::InviteCreate {
                expires_at: Some(1_700_000_000),
                expires_in: None
            }
        ));
    }

    #[test]
    fn formats_usage_bytes_readably() {
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.50 KiB");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5.00 MiB");
    }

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
            "--version",
            "3",
            "--session",
            "sess-abc",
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
                version: 3,
                session: Some(ref s),
                resume: true
            } if file_path == Path::new("/tmp/video.mp4") && p == parent && s == "sess-abc"
        ));

        let cli = Cli::try_parse_from(["drive-cli", "ls"]).unwrap();
        assert!(matches!(cli.command, Command::Ls));

        let cli = Cli::try_parse_from(["drive-cli", "usage"]).unwrap();
        assert!(matches!(cli.command, Command::Usage));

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
            Command::Download { node_id, ref out, allow_unverified: false } if node_id == nid && out == Path::new("/tmp/out.bin")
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

        let cli = Cli::try_parse_from([
            "drive-cli",
            "verify",
            "--quick",
            "--resume",
            "--state",
            "/tmp/verify-progress.json",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Verify {
                quick: true,
                resume: true,
                ref state
            } if state.as_deref() == Some(Path::new("/tmp/verify-progress.json"))
        ));
    }

    #[test]
    fn resume_ids_stay_deterministic_within_session_and_never_collide_across_versions_or_edits() {
        let data_v1: Vec<u8> = (0..(CHUNK_SIZE * 2 + 513))
            .map(|i| ((i * 19) % 256) as u8)
            .collect();
        let mut data_modified = data_v1.clone();
        data_modified[4096] ^= 0x01;

        let (digest_v1, total) = hash_reader_bounded(Cursor::new(&data_v1)).unwrap();
        let (digest_mod, _) = hash_reader_bounded(Cursor::new(&data_modified)).unwrap();
        assert_eq!(total, data_v1.len() as u64);
        assert_eq!(digest_v1, *blake3::hash(&data_v1).as_bytes());
        assert_ne!(digest_v1, digest_mod);

        let mk_a = generate_key();
        let mk_b = generate_key();

        // 1. Same file + same version + same session -> identical IDs (resumable).
        let (node_1, fk_1) = derive_resume_plan(&mk_a, &digest_v1, 1, Some("s1"));
        let (node_1_retry, fk_1_retry) = derive_resume_plan(&mk_a, &digest_v1, 1, Some("s1"));
        assert_eq!(node_1, node_1_retry);
        assert_eq!(fk_1, fk_1_retry);
        let b0_v1 = derive_resume_blob_id(&fk_1, node_1, 1, 0, &digest_v1);
        let b0_v1_retry = derive_resume_blob_id(&fk_1_retry, node_1_retry, 1, 0, &digest_v1);
        assert_eq!(b0_v1, b0_v1_retry);
        assert_ne!(b0_v1, derive_resume_blob_id(&fk_1, node_1, 1, 1, &digest_v1));

        // 2. Modified file content -> distinct node_id, file_key, and blob_ids (no collision).
        let (node_mod, fk_mod) = derive_resume_plan(&mk_a, &digest_mod, 1, Some("s1"));
        let b0_mod = derive_resume_blob_id(&fk_mod, node_mod, 1, 0, &digest_mod);
        assert_ne!(node_1, node_mod);
        assert_ne!(fk_1, fk_mod);
        assert_ne!(b0_v1, b0_mod);

        // 3. Bumped version of identical bytes -> distinct blob_ids (never overwrites v1 before GC).
        let (node_v2, fk_v2) = derive_resume_plan(&mk_a, &digest_v1, 2, Some("s1"));
        let b0_v2 = derive_resume_blob_id(&fk_v2, node_v2, 2, 0, &digest_v1);
        assert_ne!(node_1, node_v2);
        assert_ne!(fk_1, fk_v2);
        assert_ne!(b0_v1, b0_v2);

        // 4. Distinct upload session salt -> distinct blob_ids.
        let (node_s2, fk_s2) = derive_resume_plan(&mk_a, &digest_v1, 1, Some("s2"));
        let b0_s2 = derive_resume_blob_id(&fk_s2, node_s2, 1, 0, &digest_v1);
        assert_ne!(b0_v1, b0_s2);

        // 5. Distinct master key -> distinct IDs.
        let (node_other_vault, fk_other_vault) =
            derive_resume_plan(&mk_b, &digest_v1, 1, Some("s1"));
        assert_ne!(node_1, node_other_vault);
        assert_ne!(fk_1, fk_other_vault);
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
        };
        let aad = node_metadata_aad(id, 1, NodeKind::File.as_u8());
        NodeResponse {
            id,
            parent_id: None,
            is_dir: false,
            encrypted_meta_b64: encode_b64(&encrypt_metadata_pq(public, &metadata, &aad).unwrap()),
            version: 1,
            chunks: Vec::new(),
            updated_at: 0,
            deleted_at: None,
        }
    }

    #[test]
    fn metadata_forged_with_the_public_key_is_never_trusted() {
        let pq_keypair = generate_pq_keypair();
        let mut node = forged_node(&pq_keypair.public);
        let vault = UnlockedVault {
            master_key: generate_key(),
            pq_keypair: Some(pq_keypair),
        };

        // Listed, but flagged; downloaded only on explicit request.
        assert!(!decrypt_node_summary(&vault, &node).unwrap().3);
        assert!(open_file_metadata(&vault, &node, false).is_err());
        assert_eq!(open_file_metadata(&vault, &node, true).unwrap().name, "invoice.txt");

        // The same bytes tagged with the master key are accepted, but only in the same folder.
        let sealed = decode_b64(&node.encrypted_meta_b64).unwrap();
        let binding = node_binding(&node).unwrap();
        node.encrypted_meta_b64 =
            encode_b64(&authenticate_metadata(&vault.master_key, &binding, &sealed));
        assert!(decrypt_node_summary(&vault, &node).unwrap().3);
        assert!(open_file_metadata(&vault, &node, false).is_ok());
        node.parent_id = Some(Uuid::new_v4());
        assert!(open_file_metadata(&vault, &node, false).is_err());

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
            master_key: generate_key(),
            pq_keypair: Some(pq_keypair),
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
            let (kind, size, name, state) = list_entry(&vault, &bad);
            assert_eq!((kind, size, state), ("file", 0, EntryState::Unreadable), "{name}");
            assert!(name.starts_with("[UNREADABLE] "));
        }
    }
}
