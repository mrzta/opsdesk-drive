# opsdesk-drive

Pure Rust zero-knowledge, post-quantum encryption and sync core (`crates/drive-core`) for a self-hosted end-to-end encrypted cloud drive.

## Workspace Layout

Single-crate Cargo workspace (`resolver = "2"`, Rust edition 2024) containing **`crates/drive-core`** — completely platform-agnostic with no async runtime, HTTP client, or database driver dependencies:

- **`crypto.rs`** — Memory-hardened `SecretKey` (`ZeroizeOnDrop` + redacted `Debug`), Argon2id (`64 MiB`, `3` iterations, `1` lane) KEK derivation, versioned AES-256-GCM envelopes (`[0x01][12B nonce][ct + 16B tag]`) with mandatory version authentication and AAD binding (`chunk_aad`, `node_metadata_aad`, `manifest_aad`), and `EncryptedMasterKey` wrap/unwrap.
- **`pq.rs`** — Pure-Rust post-quantum hybrid KEM (**NIST FIPS 203 ML-KEM-1024** + **X25519** + **SHA3-256** + **AES-256-GCM**) with AAD-bound `PQ01` sealed envelopes and redacted, zeroized `PqSecretKey`.
- **`chunker.rs`** — Bounded-memory fixed `1 MiB` (`CHUNK_SIZE`) streaming encryption/decryption using a single reusable `Zeroizing` 1 MiB buffer, per-chunk AAD `(node_id || chunk_index || file_version)`, and plaintext **BLAKE3** integrity verification.
- **`metadata.rs`** — Blind `FileMetadata` with 256-byte bucket padding (`pad_metadata` / `unpad_metadata`) concealing filename lengths across both symmetric and post-quantum envelopes.
- **`manifest.rs`** — AAD-bound encrypted `FileManifest` & `ChunkEntry`, structural validation (`validate_manifest`), and resumable upload diffing (`missing_chunks`).
- **`tree.rs`** — Blind virtual filesystem (`NodeKind`, `DirectoryMetadata`, `NodeMetadata`, `NodeRecord`), AAD-bound padded node metadata, multi-key `resolve_path_with_keyring`, `resolve_path_pq`, soft-delete helpers, and cycle detection (`detect_cycle`).
- **`sync.rs`** — Lamport logical clock reconciliation (`reconcile_edit`, `reconcile_three_way`, `format_conflict_filename`), idempotent out-of-order `compute_diff`, and `compact_events`.
- **`keys.rs`** — Filen-style `Keyring` chaining, password rotation (`rotate_password`) without re-encrypting files, and master-key rotation (`rotate_master_key`).
- **`storage.rs`** & **`gc.rs`** — Storage-agnostic `BlobStore` trait, `InMemoryBlobStore`, and mark-and-sweep garbage collection (`find_orphaned_blobs`, `collect_grace_period_refs`, `mark_and_sweep`).

## Testing & Linting

```bash
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```
