# opsdesk-drive

Pure Rust zero-knowledge, post-quantum encryption core (`crates/drive-core`) for a self-hosted end-to-end encrypted cloud drive.

## Workspace Layout

- **`crates/drive-core`** — Platform-agnostic, I/O-minimal Rust library (Rust edition 2024) providing:
  - **Key derivation & wrapping (`crypto.rs`)**: Argon2id (`64 MiB`, `3` iterations, `1` lane), OS CSPRNG salt/key generation, AES-256-GCM `[12-byte nonce][ciphertext + 16-byte tag]`, and `EncryptedMasterKey` wrap/unwrap.
  - **Post-quantum hybrid encryption (`pq.rs`)**: NIST FIPS 203 **ML-KEM-1024** + **X25519** hybrid KEM with **SHA3-256** combiner and `PQ01` sealed envelopes (`ML-KEM-1024+X25519+SHA3-256+AES-256-GCM`) by default.
  - **Streaming chunker (`chunker.rs`)**: Fixed `1 MiB` (`CHUNK_SIZE`) streaming encryption/decryption over `std::io::Read` and `std::io::Write` with plaintext **BLAKE3** integrity verification.
  - **Blind metadata (`metadata.rs`)**: `FileMetadata` JSON serialization with post-quantum (`encrypt_metadata_pq` / `decrypt_metadata_pq`) and symmetric (`encrypt_metadata` / `decrypt_metadata`) AEAD helpers.

## Testing

```bash
cargo test
```
