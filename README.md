# opsdesk-drive

Self-hosted, zero-knowledge, post-quantum end-to-end encrypted cloud drive built in Rust (edition 2024).

## Architecture

Cargo workspace (`resolver = "2"`) with four crates:

- **`crates/drive-core`** — Pure Rust crypto, 1 MiB streaming chunker with BLAKE3 integrity hashing, blind metadata, and shared wire DTOs (mobile-ready, zero server/DB dependencies).
- **`crates/drive-server`** — Async Axum + Tokio + SQLx (PostgreSQL) backend with an on-disk sharded blind blob store (`<DATA_DIR>/blobs/<xx>/<uuid>`), atomic `tmp/` staging, optional constant-time Bearer `API_TOKEN` auth, and graceful shutdown.
- **`crates/drive-cli`** — Blocking CLI client (`init-key`, `upload`, `download`, `changes`) for end-to-end testing and verification.
- **`crates/drive-mobile`** — Android FFI bridge (`cdylib` + `lib`) built with `UniFFI` (proc-macro mode) and `uniffi-bindgen` for `cargo-ndk` Kotlin bindings (`com.opsdesk.drive.uniffi`).

## Cryptography (Post-Quantum by Default)

Default cipher suite: **`ML-KEM-1024+X25519+SHA3-256+AES-256-GCM`**

1. **KEK derivation:** Argon2id (`64 MiB`, `3` iterations, `1` lane) over `password + 16-byte OS CSPRNG salt`.
2. **Vault identity:** Random 256-bit `master_key` + hybrid post-quantum identity keypair (**NIST FIPS 203 ML-KEM-1024** + **X25519**), wrapped with `kek` via AES-256-GCM and stored opaquely in `/api/v1/keystore/{id}`. Clients verify `pq_public_key` against the decrypted secret key to prevent server key-substitution.
3. **File chunks:** Split into fixed `1 MiB` chunks, each encrypted with a random per-file 256-bit `file_key` and fresh 12-byte nonce (`[12-byte nonce][ciphertext + 16-byte tag]`), plus a plaintext **BLAKE3** hash verified on download.
4. **Blind metadata:** `FileMetadata` is sealed in a versioned `PQ01` hybrid envelope (`ML-KEM-1024` + `X25519` combined with `SHA3-256` + `AES-256-GCM`) before upload.

## Quickstart

### 1. Run `drive-server`

```bash
export DATABASE_URL="postgres://drive:drive@127.0.0.1:5432/opsdesk_drive"
export DATA_DIR="./data"
export BIND_ADDR="127.0.0.1:8080"
export API_TOKEN="change-me" # optional Bearer auth for /api/v1/*
cargo run -p drive-server
```

### 2. Run `drive-cli`

```bash
# Initialize post-quantum keystore
cargo run -p drive-cli -- init-key \
  --server http://127.0.0.1:8080 \
  --password "your-passphrase" \
  --token "change-me"

# Upload a file (1 MiB chunks + PQ metadata)
cargo run -p drive-cli -- upload \
  --server http://127.0.0.1:8080 \
  --password "your-passphrase" \
  --token "change-me" \
  /path/to/file.bin

# Download & verify BLAKE3 integrity
cargo run -p drive-cli -- download \
  --server http://127.0.0.1:8080 \
  --password "your-passphrase" \
  --token "change-me" \
  --node-id <NODE_UUID> \
  --out /path/to/restored.bin

# Inspect delta sync events
cargo run -p drive-cli -- changes \
  --server http://127.0.0.1:8080 \
  --token "change-me" \
  --since 0
```

### 3. Generate Android Kotlin Bindings (`UniFFI` + `cargo-ndk`)

```bash
cargo build -p drive-mobile --release
cargo run -p drive-mobile --bin uniffi-bindgen -- generate \
  --library target/release/libdrive_mobile.so \
  --language kotlin \
  --out-dir android/app/src/main/java
```
