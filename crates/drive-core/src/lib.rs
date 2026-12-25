pub mod crypto;
pub mod error;
pub mod metadata;
pub mod protocol;

pub use crypto::{
    decrypt_chunk, decrypt_master_key, derive_kek, encrypt_chunk, encrypt_master_key,
    generate_file_key, generate_master_key, generate_salt, read_next_chunk, CHUNK_SIZE, KEY_LEN,
    MIN_SALT_LEN, NONCE_LEN, SALT_LEN, TAG_LEN,
};
pub use error::CoreError;
pub use metadata::{decrypt_metadata, encrypt_metadata, FileMetadata};

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn key_derivation_and_master_key_round_trip() {
        let salt = generate_salt();
        let other_salt = generate_salt();
        assert_ne!(salt, other_salt);

        let kek_a = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_a_again = derive_kek("correct-horse-battery-staple", &salt).unwrap();
        let kek_wrong_pw = derive_kek("wrong-password", &salt).unwrap();
        let kek_other_salt = derive_kek("correct-horse-battery-staple", &other_salt).unwrap();

        assert_eq!(kek_a, kek_a_again);
        assert_ne!(kek_a, kek_wrong_pw);
        assert_ne!(kek_a, kek_other_salt);

        // Short salts must be rejected.
        let err = derive_kek("password", &[1u8; 4]).unwrap_err();
        assert!(matches!(err, CoreError::InvalidSaltLength { .. }));

        // Encrypt & decrypt master key.
        let master_key = generate_master_key();
        let wrapped = encrypt_master_key(&master_key, &kek_a).unwrap();
        assert_eq!(wrapped.len(), NONCE_LEN + KEY_LEN + TAG_LEN);

        let unwrapped = decrypt_master_key(&wrapped, &kek_a).unwrap();
        assert_eq!(unwrapped, master_key);

        // Wrong KEK fails decryption.
        let err = decrypt_master_key(&wrapped, &kek_wrong_pw).unwrap_err();
        assert!(matches!(err, CoreError::DecryptionFailed));
    }

    #[test]
    fn chunk_encryption_round_trip_and_tamper_detection() {
        let file_key = generate_file_key();
        let wrong_key = generate_file_key();

        // Empty chunk
        let enc_empty = encrypt_chunk(&[], &file_key).unwrap();
        assert_eq!(enc_empty.len(), NONCE_LEN + TAG_LEN);
        assert_eq!(decrypt_chunk(&enc_empty, &file_key).unwrap(), Vec::<u8>::new());

        // Full 1 MiB chunk
        let payload: Vec<u8> = (0..CHUNK_SIZE).map(|i| (i % 251) as u8).collect();
        let enc1 = encrypt_chunk(&payload, &file_key).unwrap();
        let enc2 = encrypt_chunk(&payload, &file_key).unwrap();

        assert_eq!(enc1.len(), NONCE_LEN + CHUNK_SIZE + TAG_LEN);
        // Fresh random nonce per encryption.
        assert_ne!(&enc1[..NONCE_LEN], &enc2[..NONCE_LEN]);
        assert_ne!(enc1, enc2);

        assert_eq!(decrypt_chunk(&enc1, &file_key).unwrap(), payload);
        assert_eq!(decrypt_chunk(&enc2, &file_key).unwrap(), payload);

        // Wrong key rejected.
        assert!(matches!(
            decrypt_chunk(&enc1, &wrong_key),
            Err(CoreError::DecryptionFailed)
        ));

        // Tampering with ciphertext or tag fails authentication.
        let mut tampered = enc1.clone();
        tampered[NONCE_LEN + 10] ^= 0x01;
        assert!(matches!(
            decrypt_chunk(&tampered, &file_key),
            Err(CoreError::DecryptionFailed)
        ));

        // Truncated payload rejected.
        assert!(matches!(
            decrypt_chunk(&enc1[..NONCE_LEN + TAG_LEN - 1], &file_key),
            Err(CoreError::CiphertextTooShort)
        ));
    }

    #[test]
    fn multi_chunk_reader_splits_at_one_mib() {
        let total = CHUNK_SIZE * 2 + 1234;
        let data: Vec<u8> = (0..total).map(|i| (i % 256) as u8).collect();
        let mut cursor = Cursor::new(&data);

        let mut chunks = Vec::new();
        while let Some(chunk) = read_next_chunk(&mut cursor).unwrap() {
            chunks.push(chunk);
        }

        assert_eq!(chunks.len(), 3);
        assert_eq!(chunks[0].len(), CHUNK_SIZE);
        assert_eq!(chunks[1].len(), CHUNK_SIZE);
        assert_eq!(chunks[2].len(), 1234);

        let reassembled: Vec<u8> = chunks.into_iter().flatten().collect();
        assert_eq!(reassembled, data);
    }

    #[test]
    fn metadata_encryption_round_trip() {
        let master_key = generate_master_key();
        let other_key = generate_master_key();
        let file_key = generate_file_key();

        let meta = FileMetadata {
            name: "secret-quarterly-report.pdf".to_string(),
            size_bytes: 3_456_789,
            mime_type: "application/pdf".to_string(),
            file_key,
        };

        let encrypted = encrypt_metadata(&meta, &master_key).unwrap();
        // Plaintext filename must not leak into ciphertext.
        assert!(
            !encrypted
                .windows(meta.name.len())
                .any(|w| w == meta.name.as_bytes()),
            "plaintext filename leaked into encrypted metadata"
        );

        let decrypted = decrypt_metadata(&encrypted, &master_key).unwrap();
        assert_eq!(decrypted, meta);

        assert!(matches!(
            decrypt_metadata(&encrypted, &other_key),
            Err(CoreError::DecryptionFailed)
        ));
    }
}
