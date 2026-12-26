# opsdesk-drive

Self-hosted, zero-knowledge, post-quantum end-to-end encrypted cloud drive built in Rust (edition 2024) for a 2 TB Linux server backed by PostgreSQL.

## Workspace Architecture

- **`crates/drive-core`** — Pure Rust, platform-agnostic zero-knowledge cryptography and sync core:
  - Memory-hardened `SecretKey` (`ZeroizeOnDrop` + redacted `Debug`), Argon2id (`64 MiB`, `3` iterations, `1` lane) KEK derivation, and versioned AES-256-GCM envelopes (`[0x01][12B nonce][ct + 16B tag]`) with mandatory AAD binding (`chunk_aad`, `node_metadata_aad`, `manifest_aad`).
  - Post-quantum hybrid encryption by default (**NIST FIPS 203 ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM**) with `PQ01` envelopes and 256-byte metadata bucket padding.
  - Authenticated file details: an `AU01` envelope adds a BLAKE3 tag keyed from the master key over the node ID, parent folder, version, kind, and sealed metadata, so the server cannot forge files or move them between folders.
  - Bounded-memory `1 MiB` streaming chunker with plaintext BLAKE3 integrity verification, encrypted file manifests, blind virtual filesystem tree, Lamport conflict reconciliation, Filen-style keyring rotation, and pure mark-and-sweep GC.
- **`crates/drive-server`** — Async Axum + Tokio + SQLx (PostgreSQL) blind storage server with `<DATA_DIR>/blobs/<xx>/<uuid>` disk sharding, atomic `tmp/` staging, mandatory constant-time Bearer `API_TOKEN` auth, no cross-origin (CORS) access, graceful shutdown, and an opt-in background blob garbage collector (`GC_INTERVAL_SECS` / `GC_GRACE_SECS`).
- **`crates/drive-cli`** — End-to-end CLI test harness and zero-knowledge auditor (`init-key`, `backup-key`, `restore-key`, `upload [--resume]`, `ls`, `download`, `trash`, `restore`, `purge`, `versions`, `restore-version`, `changes`, `verify`, `verify-zk`).
- **`crates/drive-ffi`** — UniFFI (`v0.32.2`, proc-macro mode) `cdylib` + `lib` bridge exposing `DriveClient` to Windows (C# / WinUI 3 via `uniffi-bindgen-cs v0.12.1+v0.32.2`) and future mobile clients — keeping all crypto, 1 MiB chunking, `v2` resume, and HTTP inside Rust.
- **`windows/OpsDeskDrive`** — Native Windows 10/11 **WinUI 3** (.NET 11 / Windows App SDK 2.7.2) desktop client backed by `drive_ffi.dll` (`OpsDesk.Drive.Ffi`).

---

## Local Development Quickstart

### 1. Start PostgreSQL

```bash
cp .env.example .env
docker compose up -d postgres
```

### 2. Run Unit, Property (`proptest`), and Clippy Checks

```bash
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

The server's database tests need PostgreSQL and a user that may create databases. Each test runs in its own temporary database, so your data is not touched:

```bash
DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive" \
  cargo test -p drive-server -p drive-ffi -- --ignored
```

### 3. Run the Automated End-to-End Integration Suite

`scripts/test-e2e.sh` builds both binaries, starts an isolated `drive-server` with a temporary `DATA_DIR` and its own temporary database (created with `psql`, or through the `PG_CONTAINER` container, and dropped afterwards; your real database is not used), runs `init-key`, uploads a 3.5 MiB canary PDF, runs `verify-zk` + raw disk grep to assert zero plaintext leakage, downloads and checks byte-for-byte SHA-256/BLAKE3 equality, verifies `UPSERT` and `DELETE` delta sync events, and cleans up on exit:

```bash
./scripts/test-e2e.sh
```

### 4. Manual CLI Workflow & Zero-Knowledge Disk Audit

```bash
export DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive"
export DATA_DIR="./data"
export BIND_ADDR="127.0.0.1:8080"
export API_TOKEN="dev-secret-token"
cargo run -p drive-server
```

In a second terminal:

```bash
export OPS_DRIVE_SERVER="http://127.0.0.1:8080"
export OPS_DRIVE_TOKEN="dev-secret-token"
export OPS_DRIVE_PASSWORD="your-strong-passphrase"

# Initialize post-quantum keystore
cargo run -p drive-cli -- init-key

# Back up the encrypted keys, and copy the file somewhere other than the server
cargo run -p drive-cli -- backup-key --out ~/opsdesk-keystore-backup.json

# Upload a file (1 MiB bounded-buffer chunks + PQ-sealed metadata)
# Add --resume [--version N] [--session ID] for collision-free resumable uploads
cargo run -p drive-cli -- upload /path/to/report.pdf

# List non-deleted nodes with locally decrypted filenames & sizes. Entries that cannot be decrypted
# are shown as [UNREADABLE] and do not affect the rest.
cargo run -p drive-cli -- ls

# Audit raw on-disk blobs to prove zero plaintext filename/magic-header leakage
cargo run -p drive-cli -- verify-zk --node-id <NODE_UUID> --data-dir ./data

# Download, verify AAD + BLAKE3, and atomically rename into place
cargo run -p drive-cli -- download --node-id <NODE_UUID> --out /tmp/restored.pdf

# Files uploaded before file details were authenticated are listed as [UNVERIFIED], because they
# cannot be told apart from files forged by the server. To keep one: download it, check it, upload
# it again without --resume, then delete the old node.
cargo run -p drive-cli -- download --node-id <NODE_UUID> --allow-unverified --out /tmp/old.pdf

# List deleted items, restore one (--contents also restores what is in a folder), or delete one for good
cargo run -p drive-cli -- trash
cargo run -p drive-cli -- restore --node-id <NODE_UUID>
cargo run -p drive-cli -- purge --node-id <NODE_UUID>

# List earlier versions of a file and bring one back as a new version
cargo run -p drive-cli -- versions --node-id <NODE_UUID>
cargo run -p drive-cli -- restore-version --node-id <NODE_UUID> --version 1

# Inspect delta sync events
cargo run -p drive-cli -- changes --since 0

# Check everything stored: all live items, trash, and kept versions
cargo run -p drive-cli -- verify
```

### 5. Checking That Stored Data Is Intact

`drive-cli verify` reads every item and every kept earlier version without changing anything on
the server. It authenticates the item details, downloads and authenticates each chunk, checks the
recorded size and BLAKE3 hash of every file, and lists damaged or missing items in plain words.
It exits with a non-zero status if anything is wrong (or if the server cannot be reached).

```bash
# Full check of every item, trashed item, and kept version
cargo run -p drive-cli -- verify

# Quickly check only that every blob is present with the expected size (no password needed)
cargo run -p drive-cli -- verify --quick

# Continue an interrupted check; progress is kept in the system temp folder unless --state is set
cargo run -p drive-cli -- verify --resume --state /tmp/opsdesk-verify.json
```

`--quick` does not download or decrypt data, so it cannot detect corrupted or unauthentic blobs
that still have the right size. `--resume` saves the units that already passed and removes the
progress file when the run finishes.

### 6. Large-File Soak, Chaos Resume & Backup/Restore Drill

`scripts/soak-test.sh` exercises a large upload (default `256 MiB`, configurable via `SIZE_MB`), measures server RAM, simulates a mid-stream `SIGKILL` chaos resume, lists nodes with `drive-cli ls`, verifies byte-for-byte downloads and `verify-zk`, and runs a `pg_dump` + sharded blob layout check:

```bash
SIZE_MB=256 \
SERVER_URL="http://127.0.0.1:8080" \
API_TOKEN="your-api-token" \
DATA_DIR="/mnt/tank/opsdesk-drive" \
  ./scripts/soak-test.sh
```

### 7. Android Cross-Compile Check (`drive-core`)

`crates/drive-core` enables pure-Rust `blake3` (`features = ["pure"]`) automatically on `target_os = "android"` so all dependencies (`ml-kem` ML-KEM-1024, `x25519-dalek`, `argon2`, `aes-gcm`, `sha3`, `blake3`, `zeroize`) cross-compile cleanly without needing a C/clang toolchain during `cargo check`:

```bash
rustup target add aarch64-linux-android
cargo check -p drive-core --target aarch64-linux-android
```

### 8. Windows Desktop Client (`drive_ffi.dll` + WinUI 3)

On a Windows 10/11 machine with **Rust (`x86_64-pc-windows-msvc`)**, **Visual Studio 2022 Build Tools (C++ & Windows App SDK 2.7.2)**, and **.NET 11 SDK (`11.0.1+`)**:

```powershell
# Builds drive_ffi.dll, regenerates OpsDesk.Drive.Ffi C# bindings, copies DLL, and builds WinUI 3 app
.\scripts\build-windows.ps1 -Configuration Release
```

The pre-generated UniFFI C# bindings (`uniffi-bindgen-cs v0.12.1+v0.32.2` matching `uniffi = "=0.32.2"`) live at `windows/OpsDeskDrive/Ffi/drive_ffi.cs`. Pass `-SkipBindgen` if you only modified C#/XAML UI files.

---

## Deploying to a 2 TB Linux Server (Docker Compose)

`docker-compose.yml` binds both PostgreSQL (`127.0.0.1:5432`) and `drive-server` (`127.0.0.1:8080`) to localhost only so they are never exposed directly to the public internet.

### 1. Prepare Storage & Environment

```bash
sudo mkdir -p /mnt/tank/opsdesk-drive/blobs/tmp
sudo chown -R 10001:10001 /mnt/tank/opsdesk-drive

cp .env.example .env
# Edit .env:
#   POSTGRES_PASSWORD=<strong-random-password>
#   API_TOKEN=<output of: openssl rand -hex 32>   (required; the server will not start without it)
#   BLOBS_PATH=/mnt/tank/opsdesk-drive
#   GC_INTERVAL_SECS=3600
#   GC_GRACE_SECS=604800
```

### 2. Build & Start Services

```bash
docker compose up -d --build
docker compose ps
curl -sf http://127.0.0.1:8080/healthz
```

### 3. Expose Securely (Choose One)

- **Tailscale / WireGuard (recommended for private self-hosting):**
  Keep `drive-server` bound to `127.0.0.1:8080` and expose via Tailscale Serve (`tailscale serve https / http://127.0.0.1:8080`) or bind `BIND_PORT` to your WireGuard interface IP.
- **Caddy Reverse Proxy (HTTPS with automatic TLS):**
  ```caddyfile
  drive.example.com {
      request_body {
          max_size 256MB  # the final request of an upload lists every chunk (~95 bytes per MiB)
      }
      reverse_proxy 127.0.0.1:8080
  }
  ```

### Background Garbage Collection

`drive-server` runs a background sweep every `GC_INTERVAL_SECS` (default `3600` seconds; set `0` to disable). It first drops trash and replaced file versions older than the account's chosen retention (30 days by default). It then queries PostgreSQL for all `blob_id`s referenced by files (including those in the trash) and kept versions, protects any blob or staging `.tmp` file newer than `GC_GRACE_SECS` (default `604800` seconds, 7 days), and deletes only confirmed orphans while logging reclaimed bytes. References are re-checked under a PostgreSQL advisory lock shared with commits, so a sweep cannot delete a chunk that is being committed.

Chunks are unreferenced until their upload completes, so keep `GC_GRACE_SECS` longer than your slowest upload. If chunks do expire, the commit is rejected with `409` and nothing is saved; upload again with `--resume` to send only the missing chunks.

### Trash and Versions

Deleted items and replaced versions of files stay restorable for the account's chosen period, and use disk space until then. Old versions can be kept 30, 90 or 365 days or always, and the trash 30 or 90 days or always (`GET`/`PUT /api/v1/retention`, or Settings in the app). They expire during the garbage collection sweep, so with `GC_INTERVAL_SECS=0` they are kept forever.

- **Restoring from the trash** (`POST /api/v1/trash/{id}/restore`) keeps the node's ID and version, and also restores any folders above it that are in the trash. `?contents=true` restores everything in the trash below a folder. Each restored node gets an `UPSERT` sync event: a client that saw it deleted must treat it as live again.
- **Deleting for good** (`DELETE /api/v1/trash/{id}`) includes everything below a folder, and is refused with `409` while something in it is not in the trash. The server keeps only the fact that the node was deleted, so `GET /api/v1/nodes/{id}` still returns `deleted_at` to devices that were offline.
- **Restoring a version** is done by the client, because metadata is only valid under its own version number: it seals new metadata for the old chunks and commits that as the next version. `content_version` in the metadata records which version the chunks were encrypted under. Clients older than this field cannot download such files.

### Backing Up Your Keys

Every file is unreadable without the key bundle in the `key_store` table **and** your vault password. There is no way to recover from a lost password.

- **Back up:** `drive-cli backup-key --out <FILE>` saves the bundle after checking that your password opens it. The file is encrypted with your password, so a weak password makes a stolen backup dangerous. Keep it off the server.
- **Restore:** `drive-cli restore-key --in <FILE>`. It refuses to replace a different keystore unless you add `--force`.
- **Accidentally replaced keys:** the server copies any key bundle it replaces to `key_store_archive`. To turn the latest one into a backup file for `restore-key --force`, using the password it had at the time:

```bash
docker compose exec -T postgres psql -U drive -d opsdesk_drive -Atc "
  SELECT json_build_object('format', 'opsdesk-drive-keystore-v1', 'keystore', json_build_object(
    'cipher_suite', cipher_suite,
    'salt_b64', translate(encode(salt, 'base64'), E'\\n', ''),
    'wrapped_master_key_b64', translate(encode(wrapped_master_key, 'base64'), E'\\n', ''),
    'pq_public_key_b64', translate(encode(pq_public_key, 'base64'), E'\\n', ''),
    'wrapped_pq_secret_key_b64', translate(encode(wrapped_pq_secret_key, 'base64'), E'\\n', '')))
  FROM key_store_archive WHERE keystore_id = 'default' ORDER BY archive_id DESC LIMIT 1" > recovered-keystore.json
```

### Commit Rules

`POST /api/v1/nodes` returns `409 Conflict` and changes nothing unless every chunk is on disk with the declared size, and the node is either new or live at exactly `version - 1`. Deleted nodes cannot be overwritten. Repeating an already stored commit returns the stored node.

---

## License

**Proprietary — Free for Personal, Non-Commercial Use Only (All Rights Reserved).**

This repository is publicly viewable for transparency and security auditing, **not** open source. Redistribution, modification, commercial/organizational use, code extraction, and AI/ML training are strictly prohibited without prior written permission. See [LICENSE](./LICENSE) for the full agreement.
