pub mod chunker;
pub mod crypto;
pub mod error;
pub mod metadata;
pub mod pq;
pub mod protocol;

pub use chunker::{
    blake3_hex, decrypt_chunk, encrypt_chunk, read_next_chunk, ChunkEncryptor, ChunkStreamSummary,
    EncryptedChunk, CHUNK_SIZE,
};
pub use crypto::{
    decode_b64, decrypt_bytes, derive_kek, encode_b64, encrypt_bytes, generate_key, generate_salt,
    unwrap_master_key, unwrap_master_key_with_kek, wrap_master_key, wrap_master_key_with_kek,
    EncryptedMasterKey, ARGON2_ITERATIONS, ARGON2_MEMORY_KIB, ARGON2_PARALLELISM, KEY_LEN,
    MIN_SALT_LEN, NONCE_LEN, SALT_LEN, TAG_LEN,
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
    fn argon2id_determinism_and_master_key_wrapping() {
        let salt = generate_salt();
        let other_salt = generate_salt();
        assert_ne!(salt, other_salt);

        let kek_1 = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_2 = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_wrong_pw = derive_kek("wrong-password", &salt).unwrap();
        let kek_other_salt = derive_kek("correct-horse-battery-staple", &other_salt).unwrap();

        assert_eq!(kek_1, kek_2);
        assert_ne!(kek_1, kek_wrong_pw);
        assert_ne!(kek_1, kek_other_salt);

        let short_err = derive_kek("pw", &[0u8; 4]).unwrap_err();
        assert!(matches!(short_err, CoreError::InvalidSaltLength { .. }));

        let master_key = generate_key();
        let wrapped = wrap_master_key(&master_key, "correct-horse-battery-staple").unwrap();
        assert_eq!(wrapped.wrapped_key.len(), NONCE_LEN + KEY_LEN + TAG_LEN);

        let unwrapped = unwrap_master_key(&wrapped, "correct-horse-battery-staple").unwrap();
        assert_eq!(unwrapped, master_key);

        let wrong_err = unwrap_master_key(&wrapped, "wrong-password").unwrap_err();
        assert!(matches!(wrong_err, CoreError::DecryptionFailed));
    }

    #[test]
    fn chunk_encryption_round_trip_and_tamper_detection() {
        let file_key = generate_key();
        let wrong_key = generate_key();

        // Empty chunk
        let enc_empty = encrypt_chunk(&file_key, &[]).unwrap();
        assert_eq!(enc_empty.len(), NONCE_LEN + TAG_LEN);
        assert_eq!(decrypt_chunk(&file_key, &enc_empty).unwrap(), Vec::<u8>::new());

        // Full 1 MiB chunk
        let payload: Vec<u8> = (0..CHUNK_SIZE).map(|i| (i % 251) as u8).collect();
        let enc_a = encrypt_chunk(&file_key, &payload).unwrap();
        let enc_b = encrypt_chunk(&file_key, &payload).unwrap();

        assert_eq!(enc_a.len(), NONCE_LEN + CHUNK_SIZE + TAG_LEN);
        assert_ne!(&enc_a[..NONCE_LEN], &enc_b[..NONCE_LEN]);
        assert_ne!(enc_a, enc_b);

        assert_eq!(decrypt_chunk(&file_key, &enc_a).unwrap(), payload);
        assert_eq!(decrypt_chunk(&file_key, &enc_b).unwrap(), payload);

        // Wrong key rejected
        assert!(matches!(
            decrypt_chunk(&wrong_key, &enc_a),
            Err(CoreError::DecryptionFailed)
        ));

        // Tampered ciphertext rejected
        let mut tampered = enc_a.clone();
        tampered[NONCE_LEN + 17] ^= 0x01;
        assert!(matches!(
            decrypt_chunk(&file_key, &tampered),
            Err(CoreError::DecryptionFailed)
        ));

        // Truncated payload rejected
        assert!(matches!(
            decrypt_chunk(&file_key, &enc_a[..NONCE_LEN + TAG_LEN - 1]),
            Err(CoreError::CiphertextTooShort)
        ));
    }

    #[test]
    fn chunk_encryptor_streams_and_computes_blake3() {
        let total = CHUNK_SIZE * 2 + 4321;
        let data: Vec<u8> = (0..total).map(|i| (i % 256) as u8).collect();
        let expected_hash = blake3_hex(&data);
        let file_key = generate_key();

        let mut encryptor = ChunkEncryptor::new(Cursor::new(&data), file_key);
        let mut decrypted = Vec::with_capacity(total);
        let mut indices = Vec::new();

        while let Some(chunk) = encryptor.next_chunk().unwrap() {
            indices.push(chunk.chunk_index);
            let plain = decrypt_chunk(&file_key, &chunk.ciphertext).unwrap();
            assert_eq!(plain.len(), chunk.plaintext_len);
            decrypted.extend_from_slice(&plain);
        }

        let summary = encryptor.finish();
        assert_eq!(indices, vec![0, 1, 2]);
        assert_eq!(summary.chunk_count, 3);
        assert_eq!(summary.total_plaintext_bytes, total as u64);
        assert_eq!(summary.blake3_hash, expected_hash);
        assert_eq!(decrypted, data);
    }

    #[test]
    fn metadata_symmetric_and_pq_round_trip() {
        let master_key = generate_key();
        let other_key = generate_key();
        let kp = generate_pq_keypair();
        let other_kp = generate_pq_keypair();

        let meta = FileMetadata {
            name: "confidential-ledger.pdf".to_string(),
            size_bytes: 5_242_880,
            mime_type: "application/pdf".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"example"),
        };

        // Symmetric AES-256-GCM metadata round-trip
        let sym = encrypt_metadata(&master_key, &meta).unwrap();
        assert!(!sym.windows(meta.name.len()).any(|w| w == meta.name.as_bytes()));
        assert_eq!(decrypt_metadata(&master_key, &sym).unwrap(), meta);
        assert!(matches!(
            decrypt_metadata(&other_key, &sym),
            Err(CoreError::DecryptionFailed)
        ));

        // Hybrid Post-Quantum (ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM) metadata round-trip
        let sealed = encrypt_metadata_pq(&kp.public, &meta).unwrap();
        assert_eq!(&sealed[..4], PQ_ENVELOPE_MAGIC);
        assert!(!sealed.windows(meta.name.len()).any(|w| w == meta.name.as_bytes()));
        assert_eq!(decrypt_metadata_pq(&kp.secret, &sealed).unwrap(), meta);
        assert!(matches!(
            decrypt_metadata_pq(&other_kp.secret, &sealed),
            Err(CoreError::DecryptionFailed)
        ));

        // Tampering with ML-KEM ciphertext fails authentication
        let mut tampered = sealed.clone();
        tampered[4 + 99] ^= 0x40;
        assert!(matches!(
            decrypt_metadata_pq(&kp.secret, &tampered),
            Err(CoreError::DecryptionFailed)
        ));
    }

    #[test]
    fn pq_keypair_wrapping_and_kem_round_trip() {
        let kp = generate_pq_keypair();
        let pk_bytes = kp.public.to_bytes();
        assert_eq!(pk_bytes.len(), PQ_PUBLIC_KEY_LEN);
        assert_eq!(PqPublicKey::from_bytes(&pk_bytes).unwrap(), kp.public);

        let salt = generate_salt();
        let kek = derive_kek("post-quantum-passphrase", &salt).unwrap();
        let wrapped_sk = encrypt_pq_secret_key(&kp.secret, &kek).unwrap();
        let unwrapped_sk = decrypt_pq_secret_key(&wrapped_sk, &kek).unwrap();
        assert_eq!(unwrapped_sk.public_key(), kp.public);

        let (ct, ss_enc) = pq_encapsulate(&kp.public).unwrap();
        assert_eq!(ct.len(), PQ_CIPHERTEXT_LEN);
        let ss_dec = pq_decapsulate(&unwrapped_sk, &ct).unwrap();
        assert_eq!(ss_enc, ss_dec);
    }
}
