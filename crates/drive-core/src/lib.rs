pub mod chunker;
pub mod crypto;
pub mod error;
pub mod keys;
pub mod manifest;
pub mod metadata;
pub mod pq;
pub mod storage;
pub mod sync;
pub mod tree;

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
pub use keys::{
    decrypt_keyring, encrypt_keyring, rotate_master_key, rotate_password, Keyring,
};
pub use manifest::{
    build_manifest, decrypt_manifest, encrypt_manifest, missing_chunks, validate_manifest,
    ChunkEntry, FileManifest, MANIFEST_VERSION,
};
pub use metadata::{
    decrypt_metadata, decrypt_metadata_pq, encrypt_metadata, encrypt_metadata_pq, FileMetadata,
};
pub use pq::{
    decrypt_pq_secret_key, encrypt_pq_secret_key, generate_pq_keypair, pq_decapsulate,
    pq_encapsulate, pq_open, pq_seal, PqKeyPair, PqPublicKey, PqSecretKey, PQ_CIPHERTEXT_LEN,
    PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, PQ_PUBLIC_KEY_LEN, PQ_SECRET_KEY_LEN,
};
pub use storage::{BlobStore, InMemoryBlobStore};
pub use sync::{
    compute_diff, detect_version_conflict, ConflictStatus, SyncAction, SyncCursor, SyncDiff,
    SyncEvent,
};
pub use tree::{
    decrypt_node_metadata, decrypt_node_metadata_pq, detect_cycle, encrypt_node_metadata,
    encrypt_node_metadata_pq, is_effectively_deleted, list_children, resolve_path, resolve_path_pq,
    DirectoryMetadata, NodeKind, NodeMetadata, NodeRecord,
};

#[cfg(test)]
mod tests {
    use std::{
        collections::{HashMap, HashSet},
        io::Cursor,
    };

    use uuid::Uuid;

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

        assert!(matches!(
            decrypt_bytes(&wrong_key, &blob_1),
            Err(CoreError::DecryptionFailed)
        ));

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
        assert_stream_round_trip(&[], 0);

        let partial: Vec<u8> = (0..13_371).map(|i| (i % 251) as u8).collect();
        assert_stream_round_trip(&partial, 1);

        let exact_1mib: Vec<u8> = (0..CHUNK_SIZE).map(|i| (i % 256) as u8).collect();
        assert_stream_round_trip(&exact_1mib, 1);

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

        let mut tampered = pq_sealed.clone();
        tampered[4 + 64] ^= 0x01;
        assert!(matches!(
            decrypt_metadata_pq(&pq_kp.secret, &tampered),
            Err(CoreError::DecryptionFailed)
        ));
    }

    #[test]
    fn manifest_round_trip_validation_and_missing_chunks() {
        let file_key = generate_key();
        let b0 = Uuid::new_v4();
        let b1 = Uuid::new_v4();
        let b2 = Uuid::new_v4();

        let valid = FileManifest {
            version: MANIFEST_VERSION,
            chunk_size: CHUNK_SIZE,
            total_plaintext_bytes: (CHUNK_SIZE * 2 + 512) as u64,
            plaintext_blake3: blake3_hex(b"placeholder"),
            chunks: vec![
                ChunkEntry {
                    index: 0,
                    blob_id: b0,
                    ciphertext_len: (CHUNK_SIZE + MIN_BLOB_LEN) as u64,
                    ciphertext_blake3: blake3_hex(b"c0"),
                },
                ChunkEntry {
                    index: 1,
                    blob_id: b1,
                    ciphertext_len: (CHUNK_SIZE + MIN_BLOB_LEN) as u64,
                    ciphertext_blake3: blake3_hex(b"c1"),
                },
                ChunkEntry {
                    index: 2,
                    blob_id: b2,
                    ciphertext_len: (512 + MIN_BLOB_LEN) as u64,
                    ciphertext_blake3: blake3_hex(b"c2"),
                },
            ],
        };

        validate_manifest(&valid).unwrap();

        let enc = encrypt_manifest(&file_key, &valid).unwrap();
        let dec = decrypt_manifest(&file_key, &enc).unwrap();
        assert_eq!(dec, valid);

        // Wrong key rejected.
        let wrong_key = generate_key();
        assert!(matches!(
            decrypt_manifest(&wrong_key, &enc),
            Err(CoreError::DecryptionFailed)
        ));

        // Missing chunks filtering for resumable uploads.
        let present: HashSet<Uuid> = HashSet::from([b0, b2]);
        let missing = missing_chunks(&valid, &present);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].blob_id, b1);

        // Non-contiguous index rejected.
        let mut non_contiguous = valid.clone();
        non_contiguous.chunks[1].index = 5;
        assert!(matches!(
            validate_manifest(&non_contiguous),
            Err(CoreError::InvalidManifest(_))
        ));

        // Duplicate blob_id rejected.
        let mut dup_blob = valid.clone();
        dup_blob.chunks[2].blob_id = b0;
        assert!(matches!(
            validate_manifest(&dup_blob),
            Err(CoreError::InvalidManifest(_))
        ));

        // Inconsistent total_plaintext_bytes rejected.
        let mut bad_size = valid.clone();
        bad_size.total_plaintext_bytes = CHUNK_SIZE as u64; // requires 1 chunk, not 3
        assert!(matches!(
            validate_manifest(&bad_size),
            Err(CoreError::InvalidManifest(_))
        ));

        // Zero chunk_size rejected.
        let mut zero_cs = valid.clone();
        zero_cs.chunk_size = 0;
        assert!(matches!(
            validate_manifest(&zero_cs),
            Err(CoreError::InvalidManifest(_))
        ));
    }

    #[test]
    fn virtual_tree_path_resolution_soft_delete_and_cycle_detection() {
        let master_key = generate_key();
        let pq_kp = generate_pq_keypair();

        let photos_id = Uuid::new_v4();
        let year_id = Uuid::new_v4();
        let img_id = Uuid::new_v4();
        let other_dir_id = Uuid::new_v4();

        let photos_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "Photos".to_string(),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
        });
        let year_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "2026".to_string(),
            created_at: 1_700_000_100,
            updated_at: 1_700_000_100,
        });
        let img_meta = NodeMetadata::File(FileMetadata {
            name: "img.jpg".to_string(),
            size_bytes: 4096,
            mime_type: "image/jpeg".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"jpeg-bytes"),
        });
        let other_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "Archive".to_string(),
            created_at: 1_700_000_200,
            updated_at: 1_700_000_200,
        });

        let mut nodes = HashMap::new();
        nodes.insert(
            photos_id,
            NodeRecord {
                id: photos_id,
                parent_id: None,
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, &photos_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );
        nodes.insert(
            year_id,
            NodeRecord {
                id: year_id,
                parent_id: Some(photos_id),
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, &year_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );
        nodes.insert(
            img_id,
            NodeRecord {
                id: img_id,
                parent_id: Some(year_id),
                kind: NodeKind::File,
                encrypted_meta: encrypt_node_metadata(&master_key, &img_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );
        nodes.insert(
            other_dir_id,
            NodeRecord {
                id: other_dir_id,
                parent_id: None,
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, &other_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );

        // Nested path resolution
        assert_eq!(
            resolve_path(&nodes, &master_key, img_id).unwrap(),
            "/Photos/2026/img.jpg"
        );
        assert_eq!(
            resolve_path(&nodes, &master_key, photos_id).unwrap(),
            "/Photos"
        );

        // PQ path resolution works identically
        let mut pq_nodes = HashMap::new();
        pq_nodes.insert(
            photos_id,
            NodeRecord {
                id: photos_id,
                parent_id: None,
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata_pq(&pq_kp.public, &photos_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );
        pq_nodes.insert(
            year_id,
            NodeRecord {
                id: year_id,
                parent_id: Some(photos_id),
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata_pq(&pq_kp.public, &year_meta).unwrap(),
                version: 1,
                deleted: false,
            },
        );
        assert_eq!(
            resolve_path_pq(&pq_nodes, &pq_kp.secret, year_id).unwrap(),
            "/Photos/2026"
        );

        // Cycle detection: moving Photos into itself, into 2026, or into img.jpg creates a cycle.
        assert!(detect_cycle(&nodes, photos_id, photos_id));
        assert!(detect_cycle(&nodes, photos_id, year_id));
        assert!(detect_cycle(&nodes, photos_id, img_id));
        // Valid moves: Photos into Archive, or 2026 to root (None).
        assert!(!detect_cycle(&nodes, photos_id, other_dir_id));
        assert!(!detect_cycle(&nodes, year_id, None));

        // Soft-delete handling: deleting ancestor makes descendants effectively deleted and
        // excludes soft-deleted nodes from active child listings.
        assert!(!is_effectively_deleted(&nodes, img_id).unwrap());
        assert_eq!(list_children(&nodes, None, false).len(), 2);

        nodes.get_mut(&photos_id).unwrap().deleted = true;
        assert!(is_effectively_deleted(&nodes, photos_id).unwrap());
        assert!(is_effectively_deleted(&nodes, year_id).unwrap());
        assert!(is_effectively_deleted(&nodes, img_id).unwrap());
        assert!(!is_effectively_deleted(&nodes, other_dir_id).unwrap());

        let active_roots = list_children(&nodes, None, false);
        assert_eq!(active_roots.len(), 1);
        assert_eq!(active_roots[0].id, other_dir_id);
        assert_eq!(list_children(&nodes, None, true).len(), 2);
    }

    #[test]
    fn sync_compute_diff_deduplication_and_stale_cursor_filtering() {
        let n_stale = Uuid::new_v4();
        let n_upsert_twice = Uuid::new_v4();
        let n_upsert_then_delete = Uuid::new_v4();
        let n_delete_then_upsert = Uuid::new_v4();

        let events = vec![
            SyncEvent {
                seq_id: 5,
                node_id: n_stale,
                action: SyncAction::Upsert,
                timestamp: 100,
            },
            SyncEvent {
                seq_id: 10,
                node_id: n_stale,
                action: SyncAction::Delete,
                timestamp: 105,
            },
            SyncEvent {
                seq_id: 11,
                node_id: n_upsert_twice,
                action: SyncAction::Upsert,
                timestamp: 110,
            },
            SyncEvent {
                seq_id: 12,
                node_id: n_upsert_then_delete,
                action: SyncAction::Upsert,
                timestamp: 111,
            },
            SyncEvent {
                seq_id: 13,
                node_id: n_delete_then_upsert,
                action: SyncAction::Delete,
                timestamp: 112,
            },
            SyncEvent {
                seq_id: 14,
                node_id: n_upsert_twice,
                action: SyncAction::Upsert,
                timestamp: 113,
            },
            SyncEvent {
                seq_id: 15,
                node_id: n_upsert_then_delete,
                action: SyncAction::Delete,
                timestamp: 114,
            },
            SyncEvent {
                seq_id: 16,
                node_id: n_delete_then_upsert,
                action: SyncAction::Upsert,
                timestamp: 115,
            },
        ];

        let diff = compute_diff(SyncCursor { last_seq: 10 }, &events);
        assert_eq!(diff.next_cursor, SyncCursor { last_seq: 16 });
        assert_eq!(diff.upserts, vec![n_upsert_twice, n_delete_then_upsert]);
        assert_eq!(diff.deletes, vec![n_upsert_then_delete]);

        // All stale events -> empty diff, cursor unchanged.
        let stale_diff = compute_diff(SyncCursor { last_seq: 20 }, &events);
        assert!(stale_diff.upserts.is_empty());
        assert!(stale_diff.deletes.is_empty());
        assert_eq!(stale_diff.next_cursor, SyncCursor { last_seq: 20 });

        // Conflict detection helper.
        assert_eq!(detect_version_conflict(2, 2, 3), ConflictStatus::NoConflict);
        assert_eq!(detect_version_conflict(2, 3, 2), ConflictStatus::NoConflict);
        assert_eq!(
            detect_version_conflict(2, 3, 4),
            ConflictStatus::Conflict {
                local_version: 3,
                remote_version: 4,
            }
        );
    }

    #[test]
    fn keyring_password_rotation_and_master_key_chaining() {
        let mut keyring = Keyring::new();
        let old_key_id = keyring.current_key_id;
        let old_key = *keyring.current_key().unwrap();

        // Encrypt a file's metadata under the original master key.
        let old_file_meta = FileMetadata {
            name: "legacy.txt".to_string(),
            size_bytes: 12,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"hello legacy"),
        };
        let enc_old_meta = encrypt_metadata(&old_key, &old_file_meta).unwrap();

        // Rotate master key: new active key is used for new files, old key stays in keyring.
        let new_key_id = rotate_master_key(&mut keyring);
        assert_ne!(new_key_id, old_key_id);
        assert_eq!(keyring.current_key_id, new_key_id);
        assert_eq!(keyring.keys.len(), 2);

        let new_key = *keyring.current_key().unwrap();
        assert_ne!(new_key, old_key);

        let new_file_meta = FileMetadata {
            name: "fresh.txt".to_string(),
            size_bytes: 11,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"hello fresh"),
        };
        let enc_new_meta = encrypt_metadata(&new_key, &new_file_meta).unwrap();

        // Encrypt keyring under old password, then rotate password.
        let enc_keyring_v1 = encrypt_keyring("old-password-123", &keyring).unwrap();
        let enc_keyring_v2 =
            rotate_password("old-password-123", "new-stronger-password-456", &enc_keyring_v1)
                .unwrap();

        // Fresh Argon2id salt generated during rotation.
        assert_ne!(&enc_keyring_v1[..SALT_LEN], &enc_keyring_v2[..SALT_LEN]);

        // Old password rejected on rotated blob; wrong old password rejected during rotation.
        assert!(matches!(
            decrypt_keyring("old-password-123", &enc_keyring_v2),
            Err(CoreError::DecryptionFailed)
        ));
        assert!(matches!(
            rotate_password("wrong-old-pw", "new-pw", &enc_keyring_v1),
            Err(CoreError::DecryptionFailed)
        ));

        // New password decrypts keyring and both legacy + new files remain decryptable.
        let unlocked = decrypt_keyring("new-stronger-password-456", &enc_keyring_v2).unwrap();
        assert_eq!(unlocked, keyring);
        assert_eq!(
            decrypt_metadata(unlocked.get_key(old_key_id).unwrap(), &enc_old_meta).unwrap(),
            old_file_meta
        );
        assert_eq!(
            decrypt_metadata(unlocked.get_key(new_key_id).unwrap(), &enc_new_meta).unwrap(),
            new_file_meta
        );
    }

    #[test]
    fn end_to_end_in_memory_pipeline_with_partial_loss_and_resume() {
        let store = InMemoryBlobStore::new();
        let file_key = generate_key();

        // 1. Generate 2.5 MiB plaintext (3 chunks).
        let total = CHUNK_SIZE * 2 + (CHUNK_SIZE / 2);
        let original: Vec<u8> = (0..total).map(|i| ((i * 73 + 19) % 256) as u8).collect();

        // 2. Stream-encrypt into chunks and build + validate manifest.
        let encrypted_stream = encrypt_stream(Cursor::new(&original), &file_key).unwrap();
        let (manifest, blobs) = build_manifest(encrypted_stream, CHUNK_SIZE);
        validate_manifest(&manifest).unwrap();
        assert_eq!(manifest.chunks.len(), 3);

        // Encrypt & decrypt manifest as a client would store it.
        let encrypted_manifest = encrypt_manifest(&file_key, &manifest).unwrap();
        let recovered_manifest = decrypt_manifest(&file_key, &encrypted_manifest).unwrap();
        assert_eq!(recovered_manifest, manifest);

        // 3. Store all encrypted blobs in InMemoryBlobStore.
        let blob_lookup: HashMap<Uuid, Vec<u8>> = blobs.into_iter().collect();
        for (blob_id, bytes) in &blob_lookup {
            store.put_blob(*blob_id, bytes).unwrap();
            assert!(store.has_blob(*blob_id).unwrap());
        }

        // 4. Simulate partial upload / blob loss by deleting chunk #1.
        let lost_blob_id = manifest.chunks[1].blob_id;
        store.delete_blob(lost_blob_id).unwrap();
        assert!(!store.has_blob(lost_blob_id).unwrap());
        assert!(matches!(
            store.get_blob(lost_blob_id),
            Err(CoreError::BlobNotFound(id)) if id == lost_blob_id
        ));

        // 5. Detect missing chunks via manifest and resume upload of ONLY the missing chunk.
        let present = store.blob_ids().unwrap();
        let missing = missing_chunks(&recovered_manifest, &present);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].index, 1);
        assert_eq!(missing[0].blob_id, lost_blob_id);

        for entry in missing {
            let bytes = blob_lookup.get(&entry.blob_id).unwrap();
            assert_eq!(blake3_hex(bytes), entry.ciphertext_blake3);
            store.put_blob(entry.blob_id, bytes).unwrap();
        }
        assert!(missing_chunks(&recovered_manifest, &store.blob_ids().unwrap()).is_empty());

        // 6. Download blobs in manifest order, verify per-chunk ciphertext BLAKE3, decrypt, and
        //    verify full plaintext BLAKE3 integrity.
        let mut downloaded_chunks = Vec::with_capacity(recovered_manifest.chunks.len());
        for entry in &recovered_manifest.chunks {
            let ct = store.get_blob(entry.blob_id).unwrap();
            assert_eq!(ct.len() as u64, entry.ciphertext_len);
            assert_eq!(blake3_hex(&ct), entry.ciphertext_blake3);
            downloaded_chunks.push(ct);
        }

        let mut restored = Vec::with_capacity(total);
        let written = decrypt_stream(
            &downloaded_chunks,
            &file_key,
            &recovered_manifest.plaintext_blake3,
            &mut restored,
        )
        .unwrap();

        assert_eq!(written, total as u64);
        assert_eq!(restored, original);
    }
}
