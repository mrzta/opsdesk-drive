# opsdesk-drive

Pure Rust zero-knowledge, post-quantum encryption core (`crates/drive-core`) for a self-hosted end-to-end encrypted cloud drive.

## Workspace Layout

Single-crate Cargo workspace (`resolver = "2"`, Rust edition 2024) containing **`crates/drive-core`** — completely platform-agnostic with no async runtime, HTTP client, or database driver dependencies:

- **`crypto.rs`** — Argon2id (`64 MiB`, `3` iterations, `1` lane) KEK derivation, OS CSPRNG salt/key generation, AES-256-GCM `[12-byte nonce][ciphertext + 16-byte tag]`, and `EncryptedMasterKey` wrap/unwrap.
- **`pq.rs`** — Pure-Rust post-quantum hybrid KEM (**NIST FIPS 203 ML-KEM-1024** + **X25519** + **SHA3-256** + **AES-256-GCM**) and versioned `PQ01` sealed envelopes by default.
- **`chunker.rs`** — Fixed `1 MiB` (`CHUNK_SIZE`) streaming encryption/decryption over `std::io::Read` and `std::io::Write` with plaintext **BLAKE3** integrity verification.
- **`metadata.rs`** — Blind `FileMetadata` serialization with symmetric and post-quantum AEAD helpers.
- **`manifest.rs`** — Encrypted `FileManifest` & `ChunkEntry`, structural validation (`validate_manifest`), and resumable upload diffing (`missing_chunks`).
- **`tree.rs`** — Blind virtual filesystem (`NodeKind`, `DirectoryMetadata`, `NodeMetadata`, `NodeRecord`), ancestor path resolution (`resolve_path` / `resolve_path_pq`), soft-delete helpers, and cycle detection (`detect_cycle`).
- **`sync.rs`** — Deterministic delta sync engine (`SyncEvent`, `SyncCursor`, `SyncDiff`, `compute_diff`) and version conflict detection.
- **`keys.rs`** — Filen-style `Keyring` chaining, password rotation (`rotate_password`) without re-encrypting files, and master-key rotation (`rotate_master_key`).
- **`storage.rs`** — Storage-agnostic `BlobStore` trait and thread-safe `InMemoryBlobStore` for end-to-end core testing.

## Testing

```bash
cargo test
```
