pub mod chunker;
pub mod crypto;
pub mod error;
pub mod metadata;
pub mod pq;

pub use chunker::{
    blake3_hex, decrypt_chunk, decrypt_stream, encrypt_chunk, encrypt_stream, read_next_chunk,
    ChunkEncryptor, ChunkStreamSummary, EncryptedChunk, EncryptedStream, CHUNK_SIZE,
};
pub use crypto::{
    decode_b64, decrypt_bytes, derive_kek, encode_b64, encrypt_bytes, generate_key, generate_salt,
    unwrap_master_key, wrap_master_key, EncryptedMasterKey, ARGON2_ITERATIONS, ARGON2_MEMORY_KIB,
    ARGON2_PARALLELISM, KEY_LEN, MIN_BLOB_LEN, MIN_SALT_LEN, NONCE_LEN, SALT_LEN, TAG_LEN,
};
pub use error::CoreError;
pub use metadata::{
    decrypt_metadata, decrypt_metadata_pq, encrypt_metadata, encrypt_metadata_pq, FileMetadata,
};
pub use pq::{
    decrypt_pq_secret_key, encrypt_pq_secret_key, generate_pq_keypair, pq_decapsulate,
    pq_encapsulate, pq_open, pq_seal, PqKeyPair, PqPublicKey, PqSecretKey, PQ_CIPHERTEXT_LEN,
    PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, PQ_PUBLIC_KEY_LEN, PQ_SECRET_KEY_LEN,
};

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn argon2id_determinism_and_wrong_password_rejection() {
        let salt = generate_salt();
        let other_salt = generate_salt();
        assert_ne!(salt, other_salt);

        let kek_a = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_b = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_wrong_pw = derive_kek("wrong-password", &salt).unwrap();
        let kek_other_salt = derive_kek("correct-horse-battery-staple", &other_salt).unwrap();

        assert_eq!(kek_a, kek_b);
        assert_ne!(kek_a, kek_wrong_pw);
        assert_ne!(kek_a, kek_other_salt);

        let err = derive_kek("pw", &[0u8; 4]).unwrap_err();
        assert!(matches!(err, CoreError::InvalidSaltLength { .. }));
    }

    #[test]
    fn encrypted_master_key_wrap_unwrap_round_trip() {
        let master_key = generate_key();
        let wrapped = wrap_master_key("vault-passphrase", &master_key).unwrap();
        assert_eq!(wrapped.salt.len(), SALT_LEN);
        assert_eq!(wrapped.wrapped_key.len(), NONCE_LEN + KEY_LEN + TAG_LEN);

        let unwrapped = unwrap_master_key("vault-passphrase", &wrapped).unwrap();
        assert_eq!(unwrapped, master_key);

        let err = unwrap_master_key("wrong-passphrase", &wrapped).unwrap_err();
        assert!(matches!(err, CoreError::DecryptionFailed));
    }

    #[test]
    fn aes_256_gcm_round_trip_and_single_bit_tamper_detection() {
        let key = generate_key();
        let wrong_key = generate_key();
        let plaintext = b"zero-knowledge encrypted payload";

        let blob_1 = encrypt_bytes(&key, plaintext).unwrap();
        let blob_2 = encrypt_bytes(&key, plaintext).unwrap();

        assert_eq!(blob_1.len(), NONCE_LEN + plaintext.len() + TAG_LEN);
        assert_ne!(&blob_1[..NONCE_LEN], &blob_2[..NONCE_LEN]);
        assert_ne!(blob_1, blob_2);

        assert_eq!(decrypt_bytes(&key, &blob_1).unwrap(), plaintext);
        assert_eq!(decrypt_bytes(&key, &blob_2).unwrap(), plaintext);

        // Wrong key rejected.
        assert!(matches!(
            decrypt_bytes(&wrong_key, &blob_1),
            Err(CoreError::DecryptionFailed)
        ));

        // Single-bit flip in nonce, ciphertext, and authentication tag all fail.
        for bit_pos in [0, NONCE_LEN, NONCE_LEN + 5, blob_1.len() - 1] {
            let mut tampered = blob_1.clone();
            tampered[bit_pos] ^= 0x01;
            assert!(
                matches!(
                    decrypt_bytes(&key, &tampered),
                    Err(CoreError::DecryptionFailed)
                ),
                "tampering byte {bit_pos} was not detected"
            );
        }

        // Truncated blob rejected with InvalidBlobFormat.
        assert!(matches!(
            decrypt_bytes(&key, &blob_1[..MIN_BLOB_LEN - 1]),
            Err(CoreError::InvalidBlobFormat { .. })
        ));
    }

    fn assert_stream_round_trip(data: &[u8], expected_chunks: usize) {
        let file_key = generate_key();
        let expected_hash = blake3_hex(data);

        let encrypted = encrypt_stream(Cursor::new(data), &file_key).unwrap();
        assert_eq!(encrypted.chunks.len(), expected_chunks);
        assert_eq!(encrypted.size_bytes, data.len() as u64);
        assert_eq!(encrypted.blake3_hash, expected_hash);

        for (i, (chunk_index, _)) in encrypted.chunks.iter().enumerate() {
            assert_eq!(*chunk_index, i as u32);
        }

        let mut output = Vec::with_capacity(data.len());
        let written = decrypt_stream(
            encrypted.chunks.iter().map(|(_, bytes)| bytes),
            &file_key,
            &encrypted.blake3_hash,
            &mut output,
        )
        .unwrap();

        assert_eq!(written, data.len() as u64);
        assert_eq!(output, data);

        // Wrong expected BLAKE3 hash fails integrity verification.
        let mut bad_out = Vec::new();
        let err = decrypt_stream(
            encrypted.chunks.iter().map(|(_, bytes)| bytes),
            &file_key,
            "0000000000000000000000000000000000000000000000000000000000000000",
            &mut bad_out,
        )
        .unwrap_err();
        assert!(matches!(err, CoreError::IntegrityMismatch { .. }));
    }

    #[test]
    fn streaming_chunker_empty_partial_exact_and_multi_chunk() {
        // 1. Empty data (0 bytes -> 0 chunks)
        assert_stream_round_trip(&[], 0);

        // 2. Single partial chunk
        let partial: Vec<u8> = (0..13_371).map(|i| (i % 251) as u8).collect();
        assert_stream_round_trip(&partial, 1);

        // 3. Exact 1 MiB boundary
        let exact_1mib: Vec<u8> = (0..CHUNK_SIZE).map(|i| (i % 256) as u8).collect();
        assert_stream_round_trip(&exact_1mib, 1);

        // 4. Multi-chunk data (2.5 MiB -> 3 chunks)
        let two_point_five_mib = CHUNK_SIZE * 2 + (CHUNK_SIZE / 2);
        let multi: Vec<u8> = (0..two_point_five_mib)
            .map(|i| ((i * 31) % 256) as u8)
            .collect();
        assert_stream_round_trip(&multi, 3);
    }

    #[test]
    fn file_metadata_symmetric_and_pq_round_trip() {
        let master_key = generate_key();
        let wrong_key = generate_key();
        let pq_kp = generate_pq_keypair();
        let other_pq_kp = generate_pq_keypair();

        let meta = FileMetadata {
            name: "financial-report-2026.pdf".to_string(),
            size_bytes: 2_621_440,
            mime_type: "application/pdf".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"sample-file-content"),
        };

        // Symmetric AES-256-GCM metadata round-trip
        let encrypted = encrypt_metadata(&master_key, &meta).unwrap();
        assert!(
            !encrypted
                .windows(meta.name.len())
                .any(|w| w == meta.name.as_bytes()),
            "plaintext filename leaked into encrypted metadata"
        );
        assert_eq!(decrypt_metadata(&master_key, &encrypted).unwrap(), meta);
        assert!(matches!(
            decrypt_metadata(&wrong_key, &encrypted),
            Err(CoreError::DecryptionFailed)
        ));

        // Hybrid Post-Quantum (ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM) metadata round-trip
        let pq_sealed = encrypt_metadata_pq(&pq_kp.public, &meta).unwrap();
        assert_eq!(&pq_sealed[..4], PQ_ENVELOPE_MAGIC);
        assert!(
            !pq_sealed
                .windows(meta.name.len())
                .any(|w| w == meta.name.as_bytes()),
            "plaintext filename leaked into PQ-sealed metadata"
        );
        assert_eq!(decrypt_metadata_pq(&pq_kp.secret, &pq_sealed).unwrap(), meta);
        assert!(matches!(
            decrypt_metadata_pq(&other_pq_kp.secret, &pq_sealed),
            Err(CoreError::DecryptionFailed)
        ));

        // Tampering with ML-KEM ciphertext fails authentication
        let mut tampered = pq_sealed.clone();
        tampered[4 + 64] ^= 0x01;
        assert!(matches!(
            decrypt_metadata_pq(&pq_kp.secret, &tampered),
            Err(CoreError::DecryptionFailed)
        ));
    }
}
