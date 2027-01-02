pub mod chunker;
pub mod client;
pub mod crypto;
pub mod device_link;
pub mod error;
pub mod freshness;
pub mod gc;
pub mod keys;
pub mod manifest;
pub mod media;
pub mod metadata;
pub mod node_auth;
pub mod older_keys;
pub mod photo_index;
pub mod photo_model;
pub mod photo_preview;
pub mod piece_hashes;
pub mod pq;
pub mod recovery;
pub mod request;
pub mod server_url;
pub mod share;
pub mod shared_folder;
pub mod storage;
pub mod sync;
pub mod tree;

pub use chunker::{
    blake3_hex, decrypt_chunk, decrypt_stored_chunk, decrypt_stream, encrypt_chunk, encrypt_stream, encrypt_stream_each,
    read_chunk_into, ChunkEncryptor, ChunkStreamSummary, EncryptedChunk, EncryptedStream,
    CHUNK_SIZE,
};
pub use crypto::{
    chunk_aad, decode_b64, decrypt_bytes, decrypt_bytes_with_aad, derive_account_id, derive_kek,
    derive_split_auth_keys, encode_b64, encrypt_bytes, encrypt_bytes_with_aad, generate_key,
    generate_salt, manifest_aad, node_metadata_aad, unwrap_master_key, unwrap_master_key_with_kek,
    wrap_master_key, wrap_master_key_with_kek, EncryptedMasterKey, SecretKey, SplitAuthKeys,
    ARGON2_ITERATIONS, ARGON2_MEMORY_KIB, ARGON2_PARALLELISM, ENVELOPE_VERSION_AES256_GCM,
    KEY_LEN, MIN_BLOB_LEN, MIN_SALT_LEN, NONCE_LEN, SALT_LEN, TAG_LEN, VERSION_LEN,
};
pub use device_link::{open_for_device, seal_for_device, DeviceLinkCode, DeviceLinkSecret};
pub use error::CoreError;
pub use gc::{
    collect_grace_period_refs, find_orphaned_blobs, mark_and_sweep, DeletedManifestRef, GcReport,
};
pub use keys::{
    decrypt_keyring, encrypt_keyring, rotate_master_key, rotate_password, Keyring,
};
pub use manifest::{
    build_manifest, decrypt_manifest, encrypt_manifest, missing_chunks, validate_manifest,
    ChunkEntry, FileManifest, MANIFEST_VERSION,
};
pub use media::{
    date_in_name, is_likely_date, mime_type_of, photo_facts, photo_taken_at, taken_at, video_recorded_at,
    PhotoFacts,
    UNKNOWN_MIME_TYPE,
};
pub use photo_index::{
    join_photo_packs, open_photo_pack, pack_capacity, photo_search_key, seal_photo_pack, PhotoEntry,
    PhotoIndex, PhotoKind, PhotoMatch, PhotoPack,
};
pub use photo_preview::{PreviewKey, LARGEST_PREVIEW};
pub use photo_model::{picture_numbers, WordPieces, PICTURE_SIDE, WORDS_LEN};
pub use metadata::{
    decrypt_metadata, decrypt_metadata_pq, encrypt_metadata, encrypt_metadata_pq, pad_metadata,
    unpad_metadata, album_name, EarlierPieces, FileMetadata, Marks, LONGEST_ALBUM, METADATA_PADDING_BUCKET, MOST_ALBUMS,
};
pub use node_auth::{
    authenticate_metadata, verify_metadata, NodeBinding, SealedMetadata, AUTH_ENVELOPE_MAGIC,
};
pub use piece_hashes::{PieceChecker, PieceHasher, PieceHashes};
pub use older_keys::{older_keys_for, open_older_keys, seal_older_keys, vault_fingerprint, OlderKeys, VaultKeys};
pub use pq::{
    decrypt_pq_secret_key, encrypt_pq_secret_key, generate_pq_keypair, pq_decapsulate,
    pq_encapsulate, pq_open, pq_open_with_aad, pq_seal, pq_seal_with_aad, PqKeyPair, PqPublicKey,
    PqSecretKey, PQ_CIPHERTEXT_LEN, PQ_CIPHER_SUITE, PQ_ENVELOPE_MAGIC, PQ_PUBLIC_KEY_LEN,
    PQ_SECRET_KEY_LEN,
};
pub use recovery::{
    derive_recovery_kek, format_recovery_key, generate_recovery_key, parse_recovery_key,
    recovery_key_proof, unwrap_recovery_bundle, wrap_recovery_bundle, RecoveryBundle,
    RecoveryKey, RECOVERY_KEY_LEN, RECOVERY_PROOF_LEN,
};
pub use request::{
    open_request_upload, request_key_fingerprint, request_meta_aad, seal_request_upload,
    RequestUploadMetadata, REQUEST_CHUNK_VERSION, REQUEST_META_AAD_DOMAIN,
};
pub use server_url::{validate_server_url, ServerUrlError, ServerUrlKind, ValidatedServerUrl};
pub use shared_folder::{
    key_mark, open_folder_key, open_folder_name, open_guests, seal_folder_key, seal_folder_name, seal_guests,
    FolderInvite, Guest, KeyMark,
};
pub use share::{
    open_link_secret, seal_folder_share, seal_folder_share_with_password, seal_link_secret, seal_share,
    seal_share_with_password, LinkSecret,
    FolderShareEntry, SealedFolderShare, SealedShare, FOLDER_SHARE_PAGE_SIZE,
};
pub use storage::{BlobStore, InMemoryBlobStore};
pub use sync::{
    compact_events, compute_diff, format_conflict_filename, lamport_merge, lamport_tick,
    reconcile_edit, reconcile_three_way, ReconcileOutcome, SyncAction, SyncCursor, SyncDiff,
    SyncEvent,
};
pub use tree::{
    decrypt_node_metadata, decrypt_node_metadata_pq, detect_cycle, encrypt_node_metadata,
    encrypt_node_metadata_pq, is_effectively_deleted, list_children, resolve_path,
    resolve_path_pq, resolve_path_with_keyring, DirectoryMetadata, NodeKind, NodeMetadata,
    NodeRecord,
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

        // Redacted Debug never leaks raw key material.
        assert_eq!(format!("{kek_a:?}"), "SecretKey([REDACTED])");

        let err = derive_kek("pw", &[0u8; 4]).unwrap_err();
        assert!(matches!(err, CoreError::InvalidSaltLength { .. }));
    }

    #[test]
    fn encrypted_master_key_wrap_unwrap_round_trip() {
        let master_key = generate_key();
        let wrapped = wrap_master_key("vault-passphrase", &master_key).unwrap();
        assert_eq!(wrapped.salt.len(), SALT_LEN);
        assert_eq!(
            wrapped.wrapped_key.len(),
            VERSION_LEN + NONCE_LEN + KEY_LEN + TAG_LEN
        );
        assert_eq!(wrapped.wrapped_key[0], ENVELOPE_VERSION_AES256_GCM);

        let unwrapped = unwrap_master_key("vault-passphrase", &wrapped).unwrap();
        assert_eq!(unwrapped, master_key);

        let err = unwrap_master_key("wrong-passphrase", &wrapped).unwrap_err();
        assert!(matches!(err, CoreError::AuthenticationFailed));
    }

    #[test]
    fn split_auth_keys_separate_kek_from_server_auth_key() {
        let salt = generate_salt();
        let k1 = derive_split_auth_keys("Alice@Example.com", "strong-password", &salt).unwrap();
        let k2 = derive_split_auth_keys("  alice@example.com ", "strong-password", &salt).unwrap();
        let k_other = derive_split_auth_keys("bob@example.com", "strong-password", &salt).unwrap();

        assert_eq!(k1, k2);
        assert_ne!(k1.kek, k1.auth_key);
        assert_ne!(k1.kek, k_other.kek);
        assert_ne!(k1.auth_key, k_other.auth_key);
        assert_eq!(
            derive_account_id("Alice@Example.com"),
            derive_account_id("  alice@example.com ")
        );
        assert_ne!(
            derive_account_id("alice@example.com"),
            derive_account_id("bob@example.com")
        );
        assert_eq!(derive_account_id("alice@example.com").len(), 64);

        let master_key = generate_key();
        let wrapped = wrap_master_key_with_kek(&k1.kek, salt, &master_key).unwrap();
        assert_eq!(
            unwrap_master_key_with_kek(&k1.kek, &wrapped).unwrap(),
            master_key
        );
        assert!(matches!(
            unwrap_master_key_with_kek(&k1.auth_key, &wrapped),
            Err(CoreError::AuthenticationFailed)
        ));
    }

    #[test]
    fn aes_256_gcm_round_trip_and_single_bit_tamper_detection() {
        let key = generate_key();
        let wrong_key = generate_key();
        let plaintext = b"zero-knowledge encrypted payload";

        let blob_1 = encrypt_bytes(&key, plaintext).unwrap();
        let blob_2 = encrypt_bytes(&key, plaintext).unwrap();

        assert_eq!(blob_1[0], ENVELOPE_VERSION_AES256_GCM);
        assert_eq!(blob_1.len(), VERSION_LEN + NONCE_LEN + plaintext.len() + TAG_LEN);
        assert_ne!(
            &blob_1[VERSION_LEN..VERSION_LEN + NONCE_LEN],
            &blob_2[VERSION_LEN..VERSION_LEN + NONCE_LEN]
        );
        assert_ne!(blob_1, blob_2);

        assert_eq!(decrypt_bytes(&key, &blob_1).unwrap(), plaintext);
        assert_eq!(decrypt_bytes(&key, &blob_2).unwrap(), plaintext);

        assert!(matches!(
            decrypt_bytes(&wrong_key, &blob_1),
            Err(CoreError::AuthenticationFailed)
        ));

        // Corrupting the version byte fails with UnsupportedCipherVersion.
        let mut bad_ver = blob_1.clone();
        bad_ver[0] = 0x99;
        assert!(matches!(
            decrypt_bytes(&key, &bad_ver),
            Err(CoreError::UnsupportedCipherVersion(0x99))
        ));

        // Flipping any bit in nonce, ciphertext, or tag fails with AuthenticationFailed.
        for bit_pos in [VERSION_LEN, VERSION_LEN + NONCE_LEN, blob_1.len() - 1] {
            let mut tampered = blob_1.clone();
            tampered[bit_pos] ^= 0x01;
            assert!(
                matches!(
                    decrypt_bytes(&key, &tampered),
                    Err(CoreError::AuthenticationFailed)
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
        let node_id = Uuid::new_v4();
        let version = 1;
        let expected_hash = blake3_hex(data);

        let encrypted = encrypt_stream(Cursor::new(data), &file_key, node_id, version).unwrap();
        assert_eq!(encrypted.chunks.len(), expected_chunks);
        assert_eq!(encrypted.size_bytes, data.len() as u64);
        assert_eq!(encrypted.blake3_hash, expected_hash);

        let mut output = Vec::with_capacity(data.len());
        let written = decrypt_stream(
            encrypted.chunks.iter().map(|(_, bytes)| bytes),
            &file_key,
            node_id,
            version,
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
            node_id,
            version,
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
        let aad = node_metadata_aad(Uuid::new_v4(), 1, NodeKind::File.as_u8());

        let meta = FileMetadata {
            name: "financial-report-2026.pdf".to_string(),
            size_bytes: 2_621_440,
            mime_type: "application/pdf".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"sample-file-content"),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };

        // Ensure Debug redacts file_key
        let debug_str = format!("{meta:?}");
        assert!(debug_str.contains("SecretKey([REDACTED])"));

        let encrypted = encrypt_metadata(&master_key, &meta, &aad).unwrap();
        assert!(!encrypted.windows(meta.name.len()).any(|w| w == meta.name.as_bytes()));
        assert_eq!(decrypt_metadata(&master_key, &encrypted, &aad).unwrap(), meta);
        assert!(matches!(
            decrypt_metadata(&wrong_key, &encrypted, &aad),
            Err(CoreError::AuthenticationFailed)
        ));

        let pq_sealed = encrypt_metadata_pq(&pq_kp.public, &meta, &aad).unwrap();
        assert_eq!(&pq_sealed[..4], PQ_ENVELOPE_MAGIC);
        assert_eq!(
            decrypt_metadata_pq(&pq_kp.secret, &pq_sealed, &aad).unwrap(),
            meta
        );
        assert!(matches!(
            decrypt_metadata_pq(&other_pq_kp.secret, &pq_sealed, &aad),
            Err(CoreError::AuthenticationFailed)
        ));
    }

    #[test]
    fn manifest_round_trip_validation_and_missing_chunks() {
        let file_key = generate_key();
        let node_id = Uuid::new_v4();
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

        let enc = encrypt_manifest(&file_key, node_id, 3, &valid).unwrap();
        let dec = decrypt_manifest(&file_key, node_id, 3, &enc).unwrap();
        assert_eq!(dec, valid);

        // Wrong version or wrong node_id fails AAD check.
        assert!(matches!(
            decrypt_manifest(&file_key, node_id, 2, &enc),
            Err(CoreError::AuthenticationFailed)
        ));
        assert!(matches!(
            decrypt_manifest(&file_key, Uuid::new_v4(), 3, &enc),
            Err(CoreError::AuthenticationFailed)
        ));

        let present: HashSet<Uuid> = HashSet::from([b0, b2]);
        let missing = missing_chunks(&valid, &present);
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].blob_id, b1);

        let mut non_contiguous = valid.clone();
        non_contiguous.chunks[1].index = 5;
        assert!(matches!(
            validate_manifest(&non_contiguous),
            Err(CoreError::InvalidManifest(_))
        ));

        let mut dup_blob = valid.clone();
        dup_blob.chunks[2].blob_id = b0;
        assert!(matches!(
            validate_manifest(&dup_blob),
            Err(CoreError::InvalidManifest(_))
        ));

        let mut bad_size = valid.clone();
        bad_size.total_plaintext_bytes = CHUNK_SIZE as u64;
        assert!(matches!(
            validate_manifest(&bad_size),
            Err(CoreError::InvalidManifest(_))
        ));
    }

    #[test]
    fn virtual_tree_path_resolution_soft_delete_and_cycle_detection() {
        let master_key = generate_key();
        let device = Uuid::new_v4();

        let photos_id = Uuid::new_v4();
        let year_id = Uuid::new_v4();
        let img_id = Uuid::new_v4();
        let archive_id = Uuid::new_v4();

        let photos_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "Photos".to_string(),
            created_at: 1_700_000_000,
            updated_at: 1_700_000_000,
            starred: false,
        });
        let year_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "2026".to_string(),
            created_at: 1_700_000_100,
            updated_at: 1_700_000_100,
            starred: false,
        });
        let img_meta = NodeMetadata::File(FileMetadata {
            name: "img.jpg".to_string(),
            size_bytes: 4096,
            mime_type: "image/jpeg".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"jpeg-bytes"),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        });
        let archive_meta = NodeMetadata::Directory(DirectoryMetadata {
            name: "Archive".to_string(),
            created_at: 1_700_000_200,
            updated_at: 1_700_000_200,
            starred: false,
        });

        let mut nodes = HashMap::new();
        nodes.insert(
            photos_id,
            NodeRecord {
                id: photos_id,
                parent_id: None,
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, photos_id, 1, &photos_meta)
                    .unwrap(),
                key_id: None,
                version: 1,
                device_id: device,
                deleted: false,
            },
        );
        nodes.insert(
            year_id,
            NodeRecord {
                id: year_id,
                parent_id: Some(photos_id),
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, year_id, 1, &year_meta).unwrap(),
                key_id: None,
                version: 1,
                device_id: device,
                deleted: false,
            },
        );
        nodes.insert(
            img_id,
            NodeRecord {
                id: img_id,
                parent_id: Some(year_id),
                kind: NodeKind::File,
                encrypted_meta: encrypt_node_metadata(&master_key, img_id, 1, &img_meta).unwrap(),
                key_id: None,
                version: 1,
                device_id: device,
                deleted: false,
            },
        );
        nodes.insert(
            archive_id,
            NodeRecord {
                id: archive_id,
                parent_id: None,
                kind: NodeKind::Directory,
                encrypted_meta: encrypt_node_metadata(&master_key, archive_id, 1, &archive_meta)
                    .unwrap(),
                key_id: None,
                version: 1,
                device_id: device,
                deleted: false,
            },
        );

        assert_eq!(
            resolve_path(&nodes, &master_key, img_id).unwrap(),
            "/Photos/2026/img.jpg"
        );

        assert!(detect_cycle(&nodes, photos_id, photos_id));
        assert!(detect_cycle(&nodes, photos_id, year_id));
        assert!(detect_cycle(&nodes, photos_id, img_id));
        assert!(!detect_cycle(&nodes, photos_id, archive_id));
        assert!(!detect_cycle(&nodes, year_id, None));

        nodes.get_mut(&photos_id).unwrap().deleted = true;
        assert!(is_effectively_deleted(&nodes, img_id).unwrap());
        assert_eq!(list_children(&nodes, None, false).len(), 1);
    }

    #[test]
    fn sync_compute_diff_and_conflict_reconciliation() {
        let dev_a = Uuid::new_v4();
        let dev_b = Uuid::new_v4();
        let n_stale = Uuid::new_v4();
        let n_upsert = Uuid::new_v4();
        let n_del = Uuid::new_v4();

        let events = vec![
            SyncEvent {
                seq_id: 5,
                node_id: n_stale,
                action: SyncAction::Upsert,
                version: 1,
                device_id: dev_a,
                timestamp: 100,
            },
            SyncEvent {
                seq_id: 11,
                node_id: n_upsert,
                action: SyncAction::Upsert,
                version: 1,
                device_id: dev_a,
                timestamp: 110,
            },
            SyncEvent {
                seq_id: 12,
                node_id: n_del,
                action: SyncAction::Upsert,
                version: 1,
                device_id: dev_a,
                timestamp: 111,
            },
            SyncEvent {
                seq_id: 13,
                node_id: n_del,
                action: SyncAction::Delete,
                version: 2,
                device_id: dev_b,
                timestamp: 112,
            },
        ];

        let diff = compute_diff(SyncCursor { last_seq: 10 }, &events);
        assert_eq!(diff.next_cursor, SyncCursor { last_seq: 13 });
        assert_eq!(diff.upserts, vec![n_upsert]);
        assert_eq!(diff.deletes, vec![n_del]);

        assert_eq!(
            format_conflict_filename("report.pdf", "conflict deadbeef-4"),
            "report (conflict deadbeef-4).pdf"
        );
        assert_eq!(
            format_conflict_filename("README", "conflict deadbeef-4"),
            "README (conflict deadbeef-4)"
        );
    }

    #[test]
    fn keyring_password_rotation_and_master_key_chaining() {
        let mut keyring = Keyring::new();
        let old_key_id = keyring.current_key_id;
        let old_key = keyring.current_key().unwrap().clone();
        let aad = node_metadata_aad(Uuid::new_v4(), 1, NodeKind::File.as_u8());

        let old_meta = FileMetadata {
            name: "legacy.txt".to_string(),
            size_bytes: 12,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: blake3_hex(b"hello legacy"),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let enc_old = encrypt_metadata(&old_key, &old_meta, &aad).unwrap();

        let new_key_id = rotate_master_key(&mut keyring);
        assert_ne!(new_key_id, old_key_id);

        let enc_v1 = encrypt_keyring("old-password-123", &keyring).unwrap();
        let enc_v2 =
            rotate_password("old-password-123", "new-stronger-password-456", &enc_v1).unwrap();

        assert_ne!(&enc_v1[..SALT_LEN], &enc_v2[..SALT_LEN]);
        assert!(matches!(
            decrypt_keyring("old-password-123", &enc_v2),
            Err(CoreError::AuthenticationFailed)
        ));

        let unlocked = decrypt_keyring("new-stronger-password-456", &enc_v2).unwrap();
        assert_eq!(unlocked, keyring);
        assert_eq!(
            decrypt_metadata(unlocked.get_key(old_key_id).unwrap(), &enc_old, &aad).unwrap(),
            old_meta
        );
    }
}
