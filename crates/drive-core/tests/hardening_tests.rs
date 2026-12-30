use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
};

use drive_core::{
    blake3_hex, collect_grace_period_refs, compact_events, compute_diff, decrypt_bytes,
    decrypt_chunk, decrypt_keyring, decrypt_manifest, decrypt_node_metadata,
    decrypt_node_metadata_pq, decrypt_stream, encrypt_bytes, encrypt_chunk, encrypt_keyring,
    encrypt_manifest, encrypt_node_metadata, encrypt_node_metadata_pq, encrypt_stream_each,
    find_orphaned_blobs, format_conflict_filename, generate_key, generate_pq_keypair,
    mark_and_sweep, missing_chunks, pad_metadata, pq_open, pq_open_with_aad, pq_seal_with_aad,
    reconcile_edit, reconcile_three_way, resolve_path_with_keyring, rotate_master_key,
    rotate_password, unpad_metadata, validate_manifest, BlobStore, ChunkEntry, CoreError,
    DeletedManifestRef, DirectoryMetadata, FileManifest, FileMetadata, InMemoryBlobStore, Keyring,
    NodeKind, NodeMetadata, NodeRecord, ReconcileOutcome, SecretKey, SyncAction, SyncCursor,
    SyncEvent, CHUNK_SIZE, ENVELOPE_VERSION_AES256_GCM, MANIFEST_VERSION, METADATA_PADDING_BUCKET,
    MIN_BLOB_LEN, NONCE_LEN, VERSION_LEN,
};
use proptest::prelude::*;
use uuid::Uuid;

// =============================================================================
// 1. AAD Binding Attacks (Chunk Swapping, Cross-File Transplant, Version Replay)
// =============================================================================

#[test]
fn aad_blocks_chunk_swap_cross_file_transplant_and_version_rollback() {
    let file_key = generate_key();
    let file_a = Uuid::new_v4();
    let file_b = Uuid::new_v4();

    let chunk0_v2 = encrypt_chunk(&file_key, file_a, 0, 2, b"chunk zero content").unwrap();
    let chunk1_v2 = encrypt_chunk(&file_key, file_a, 1, 2, b"chunk one content").unwrap();
    let chunk0_v1 = encrypt_chunk(&file_key, file_a, 0, 1, b"stale v1 chunk zero").unwrap();

    // Legitimate decryption succeeds.
    assert_eq!(
        decrypt_chunk(&file_key, file_a, 0, 2, &chunk0_v2).unwrap(),
        b"chunk zero content"
    );
    assert_eq!(
        decrypt_chunk(&file_key, file_a, 1, 2, &chunk1_v2).unwrap(),
        b"chunk one content"
    );

    // Attack 1: Swap chunk 0 and chunk 1.
    assert!(matches!(
        decrypt_chunk(&file_key, file_a, 0, 2, &chunk1_v2),
        Err(CoreError::AuthenticationFailed)
    ));
    assert!(matches!(
        decrypt_chunk(&file_key, file_a, 1, 2, &chunk0_v2),
        Err(CoreError::AuthenticationFailed)
    ));

    // Attack 1b: Stream decryption detects swapped chunks immediately.
    let mut out = Vec::new();
    let swapped = [&chunk1_v2, &chunk0_v2];
    assert!(matches!(
        decrypt_stream(swapped, &file_key, file_a, 2, &blake3_hex(b""), &mut out),
        Err(CoreError::AuthenticationFailed)
    ));

    // Attack 2: Cross-file chunk transplantation (file A chunk decrypted under file B's node_id).
    assert!(matches!(
        decrypt_chunk(&file_key, file_b, 0, 2, &chunk0_v2),
        Err(CoreError::AuthenticationFailed)
    ));

    // Attack 3: Version-rollback replay (v1 chunk replayed into v2).
    assert!(matches!(
        decrypt_chunk(&file_key, file_a, 0, 2, &chunk0_v1),
        Err(CoreError::AuthenticationFailed)
    ));

    // Attack 4: Node metadata AAD mismatch (wrong node_id, wrong version, or spoofed NodeKind).
    let master_key = generate_key();
    let meta = NodeMetadata::File(FileMetadata {
        name: "secret.bin".to_string(),
        size_bytes: 100,
        mime_type: "application/octet-stream".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3_hex(b"secret"),
        content_version: None,
        starred: false,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    });
    let enc_meta = encrypt_node_metadata(&master_key, file_a, 3, &meta).unwrap();

    assert!(matches!(
        decrypt_node_metadata(&master_key, file_b, 3, NodeKind::File, &enc_meta),
        Err(CoreError::AuthenticationFailed)
    ));
    assert!(matches!(
        decrypt_node_metadata(&master_key, file_a, 2, NodeKind::File, &enc_meta),
        Err(CoreError::AuthenticationFailed)
    ));
    assert!(matches!(
        decrypt_node_metadata(&master_key, file_a, 3, NodeKind::Directory, &enc_meta),
        Err(CoreError::AuthenticationFailed)
    ));

    // Attack 5: PQ envelope AAD mismatch fails loudly.
    let kp = generate_pq_keypair();
    let pq_sealed = pq_seal_with_aad(b"classified", &kp.public, b"context-v2").unwrap();
    assert_eq!(
        pq_open_with_aad(&pq_sealed, &kp.secret, b"context-v2").unwrap(),
        b"classified"
    );
    assert!(matches!(
        pq_open_with_aad(&pq_sealed, &kp.secret, b"context-v1"),
        Err(CoreError::AuthenticationFailed)
    ));
}

// =============================================================================
// 2. Cipher Envelope Hardening & Redacted Debug
// =============================================================================

#[test]
fn cipher_envelope_rejects_truncation_bad_versions_and_bit_flips() {
    let key = generate_key();
    let blob = encrypt_bytes(&key, b"integrity-critical-data").unwrap();
    assert_eq!(blob[0], ENVELOPE_VERSION_AES256_GCM);

    // Every truncated length below MIN_BLOB_LEN returns InvalidBlobFormat without panicking.
    for len in 0..MIN_BLOB_LEN {
        assert!(matches!(
            decrypt_bytes(&key, &blob[..len]),
            Err(CoreError::InvalidBlobFormat { .. })
        ));
    }

    // Unknown version bytes return UnsupportedCipherVersion.
    for bad_ver in [0x00u8, 0x02, 0x7f, 0xff] {
        let mut tampered = blob.clone();
        tampered[0] = bad_ver;
        assert!(matches!(
            decrypt_bytes(&key, &tampered),
            Err(CoreError::UnsupportedCipherVersion(v)) if v == bad_ver
        ));
    }

    // Flipping every single byte across nonce, ciphertext, and tag returns AuthenticationFailed.
    for idx in VERSION_LEN..blob.len() {
        let mut tampered = blob.clone();
        tampered[idx] ^= 0x80;
        assert!(
            matches!(decrypt_bytes(&key, &tampered), Err(CoreError::AuthenticationFailed)),
            "bit flip at index {idx} was not caught"
        );
    }

    // Verify redacted Debug never leaks secret key bytes.
    let fixed_key = SecretKey::from_bytes([0xAB; 32]);
    let debug_key = format!("{fixed_key:?}");
    assert_eq!(debug_key, "SecretKey([REDACTED])");
    assert!(!debug_key.contains("171")); // 0xAB decimal
    assert!(!debug_key.contains("ab"));

    let kp = generate_pq_keypair();
    assert_eq!(format!("{:?}", kp.secret), "PqSecretKey([REDACTED])");
    assert!(format!("{kp:?}").contains("[REDACTED]"));
}

// =============================================================================
// 3. Metadata Padding (256-Byte Buckets Conceal Filename Length)
// =============================================================================

#[test]
fn metadata_padding_conceals_short_vs_long_filenames_in_same_bucket() {
    let master_key = generate_key();
    let pq_kp = generate_pq_keypair();
    let node_short = Uuid::new_v4();
    let node_long = Uuid::new_v4();

    let short_meta = NodeMetadata::File(FileMetadata {
        name: "a.txt".to_string(), // 5 chars
        size_bytes: 1234,
        mime_type: "text/plain".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3_hex(b"short"),
        content_version: None,
        starred: false,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    });
    let long_meta = NodeMetadata::File(FileMetadata {
        name: "thirty-character-file-name.txt".to_string(), // 30 chars
        size_bytes: 1234,
        mime_type: "text/plain".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3_hex(b"long"),
        content_version: None,
        starred: false,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    });
    assert_eq!(short_meta.name().len(), 5);
    assert_eq!(long_meta.name().len(), 30);

    // Symmetric AES-256-GCM: identical ciphertext length for 5-char and 30-char filenames!
    let enc_short = encrypt_node_metadata(&master_key, node_short, 1, &short_meta).unwrap();
    let enc_long = encrypt_node_metadata(&master_key, node_long, 1, &long_meta).unwrap();
    assert_eq!(enc_short.len(), enc_long.len());
    assert_eq!(
        enc_short.len(),
        VERSION_LEN + NONCE_LEN + METADATA_PADDING_BUCKET + 16
    );

    assert_eq!(
        decrypt_node_metadata(&master_key, node_short, 1, NodeKind::File, &enc_short).unwrap(),
        short_meta
    );
    assert_eq!(
        decrypt_node_metadata(&master_key, node_long, 1, NodeKind::File, &enc_long).unwrap(),
        long_meta
    );

    // Post-Quantum hybrid envelope: ALSO identical ciphertext length!
    let pq_short = encrypt_node_metadata_pq(&pq_kp.public, node_short, 1, &short_meta).unwrap();
    let pq_long = encrypt_node_metadata_pq(&pq_kp.public, node_long, 1, &long_meta).unwrap();
    assert_eq!(pq_short.len(), pq_long.len());
    assert_eq!(
        decrypt_node_metadata_pq(&pq_kp.secret, node_short, 1, NodeKind::File, &pq_short).unwrap(),
        short_meta
    );
    assert_eq!(
        decrypt_node_metadata_pq(&pq_kp.secret, node_long, 1, NodeKind::File, &pq_long).unwrap(),
        long_meta
    );

    // Metadata exceeding 252 bytes rounds cleanly up to 512 bytes.
    let huge_name = "x".repeat(300);
    let huge_padded = pad_metadata(huge_name.as_bytes()).unwrap();
    assert_eq!(huge_padded.len(), METADATA_PADDING_BUCKET * 2);
    assert_eq!(unpad_metadata(&huge_padded).unwrap(), huge_name.as_bytes());

    // Corrupted trailing non-zero padding byte is rejected.
    let mut bad_pad = huge_padded.clone();
    *bad_pad.last_mut().unwrap() = 0x01;
    assert!(matches!(
        unpad_metadata(&bad_pad),
        Err(CoreError::InvalidPadding)
    ));
}

// =============================================================================
// 4. Keyring Crash-Safety: Mixed Old & Rotated Keys in Same Virtual Tree
// =============================================================================

#[test]
fn keyring_mixed_old_and_new_keys_in_same_tree_after_password_rotation() {
    let mut keyring = Keyring::new();
    let device = Uuid::new_v4();

    // Key generation 1: root folder "/Vault"
    let key_v1_id = keyring.current_key_id;
    let key_v1 = keyring.current_key().unwrap().clone();
    let root_id = Uuid::new_v4();
    let root_meta = NodeMetadata::Directory(DirectoryMetadata {
        name: "Vault".to_string(),
        created_at: 1000,
        updated_at: 1000,
        starred: false,
    });

    // Rotate master key -> Key generation 2: subfolder "/Vault/2026"
    let key_v2_id = rotate_master_key(&mut keyring);
    let key_v2 = keyring.current_key().unwrap().clone();
    let sub_id = Uuid::new_v4();
    let sub_meta = NodeMetadata::Directory(DirectoryMetadata {
        name: "2026".to_string(),
        created_at: 2000,
        updated_at: 2000,
        starred: false,
    });

    // Rotate master key again -> Key generation 3: file "/Vault/2026/mixed-keys.bin"
    let key_v3_id = rotate_master_key(&mut keyring);
    let key_v3 = keyring.current_key().unwrap().clone();
    let file_id = Uuid::new_v4();
    let file_meta = NodeMetadata::File(FileMetadata {
        name: "mixed-keys.bin".to_string(),
        size_bytes: 999,
        mime_type: "application/octet-stream".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3_hex(b"mixed"),
        content_version: None,
        starred: false,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    });

    let mut nodes = HashMap::new();
    nodes.insert(
        root_id,
        NodeRecord {
            id: root_id,
            parent_id: None,
            kind: NodeKind::Directory,
            encrypted_meta: encrypt_node_metadata(&key_v1, root_id, 1, &root_meta).unwrap(),
            key_id: Some(key_v1_id),
            version: 1,
            device_id: device,
            deleted: false,
        },
    );
    nodes.insert(
        sub_id,
        NodeRecord {
            id: sub_id,
            parent_id: Some(root_id),
            kind: NodeKind::Directory,
            encrypted_meta: encrypt_node_metadata(&key_v2, sub_id, 1, &sub_meta).unwrap(),
            key_id: Some(key_v2_id),
            version: 1,
            device_id: device,
            deleted: false,
        },
    );
    nodes.insert(
        file_id,
        NodeRecord {
            id: file_id,
            parent_id: Some(sub_id),
            kind: NodeKind::File,
            encrypted_meta: encrypt_node_metadata(&key_v3, file_id, 1, &file_meta).unwrap(),
            key_id: Some(key_v3_id),
            version: 1,
            device_id: device,
            deleted: false,
        },
    );

    // Persist encrypted keyring, rotate password, unlock from scratch, and resolve entire tree.
    let blob_v1 = encrypt_keyring("initial-pw", &keyring).unwrap();
    let blob_v2 = rotate_password("initial-pw", "rotated-pw", &blob_v1).unwrap();
    let recovered_keyring = decrypt_keyring("rotated-pw", &blob_v2).unwrap();

    assert_eq!(
        resolve_path_with_keyring(&nodes, &recovered_keyring, file_id).unwrap(),
        "/Vault/2026/mixed-keys.bin"
    );
}

// =============================================================================
// 5. Garbage Collection Safety (Active, In-Flight, Retention Window, Orphans)
// =============================================================================

#[test]
fn gc_protects_active_in_flight_and_retention_blobs_while_sweeping_orphans() {
    let store = InMemoryBlobStore::new();

    let active_b0 = Uuid::new_v4();
    let active_b1 = Uuid::new_v4();
    let in_flight_b = Uuid::new_v4();
    let recent_del_b = Uuid::new_v4();
    let expired_del_b = Uuid::new_v4();
    let orphan_b = Uuid::new_v4();

    for id in [
        active_b0,
        active_b1,
        in_flight_b,
        recent_del_b,
        expired_del_b,
        orphan_b,
    ] {
        store.put_blob(id, b"encrypted-blob-bytes").unwrap();
    }

    let active_manifest = FileManifest {
        version: MANIFEST_VERSION,
        chunk_size: CHUNK_SIZE,
        total_plaintext_bytes: (CHUNK_SIZE + 50) as u64,
        plaintext_blake3: blake3_hex(b"active"),
        chunks: vec![
            ChunkEntry {
                index: 0,
                blob_id: active_b0,
                ciphertext_len: (CHUNK_SIZE + MIN_BLOB_LEN) as u64,
                ciphertext_blake3: blake3_hex(b"a0"),
            },
            ChunkEntry {
                index: 1,
                blob_id: active_b1,
                ciphertext_len: (50 + MIN_BLOB_LEN) as u64,
                ciphertext_blake3: blake3_hex(b"a1"),
            },
        ],
    };

    let now = 10_000;
    let retention_secs = 3_600;
    let in_flight = HashSet::from([in_flight_b]);
    let deleted_refs = vec![
        DeletedManifestRef {
            blob_ids: vec![recent_del_b],
            deleted_at: now - 600, // 10 minutes ago -> protected
        },
        DeletedManifestRef {
            blob_ids: vec![expired_del_b],
            deleted_at: now - 7_200, // 2 hours ago -> expired -> eligible for sweep
        },
    ];

    let grace_refs = collect_grace_period_refs(&in_flight, &deleted_refs, now, retention_secs);
    let stored = store.blob_ids().unwrap();

    let orphaned = find_orphaned_blobs(&[&active_manifest], &stored, &grace_refs);
    assert_eq!(orphaned, HashSet::from([expired_del_b, orphan_b]));

    let report = mark_and_sweep(&store, &[&active_manifest], &stored, &grace_refs).unwrap();
    assert_eq!(report.scanned_blobs, 6);
    assert_eq!(report.protected_blobs, 4);
    assert_eq!(report.swept_blobs, HashSet::from([expired_del_b, orphan_b]));

    // Protected blobs remain intact.
    for kept in [active_b0, active_b1, in_flight_b, recent_del_b] {
        assert!(store.has_blob(kept).unwrap());
    }
    // Swept blobs are gone.
    for gone in [expired_del_b, orphan_b] {
        assert!(!store.has_blob(gone).unwrap());
    }
}

// =============================================================================
// 6. Bounded-Memory Streaming Check (10.5 MiB Across 11 Chunks + Resume)
// =============================================================================

/// Synthetic deterministic byte generator implementing `Read` with irregular short reads so we can
/// stream 10.5 MiB without ever allocating a giant contiguous input buffer or trusting `read()` to
/// return full buffers.
struct SyntheticStream {
    remaining: usize,
    offset: usize,
    hasher: blake3::Hasher,
}

impl SyntheticStream {
    fn new(total_bytes: usize) -> Self {
        Self {
            remaining: total_bytes,
            offset: 0,
            hasher: blake3::Hasher::new(),
        }
    }

    fn expected_blake3(&self) -> String {
        self.hasher.finalize().to_hex().to_string()
    }
}

impl Read for SyntheticStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.remaining == 0 {
            return Ok(0);
        }
        // Force odd short-read step (65,521 bytes) to stress short-read accumulation in chunker.
        let n = buf.len().min(self.remaining).min(65_521);
        for (i, slot) in buf[..n].iter_mut().enumerate() {
            let pos = self.offset + i;
            *slot = ((pos.wrapping_mul(131) ^ (pos >> 7)) & 0xFF) as u8;
        }
        self.hasher.update(&buf[..n]);
        self.offset += n;
        self.remaining -= n;
        Ok(n)
    }
}

/// Sink `Write` implementation that verifies byte count and computes BLAKE3 on the fly.
struct HashingSink {
    hasher: blake3::Hasher,
    written: u64,
}

impl HashingSink {
    fn new() -> Self {
        Self {
            hasher: blake3::Hasher::new(),
            written: 0,
        }
    }
}

impl Write for HashingSink {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.hasher.update(buf);
        self.written += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[test]
fn streaming_ten_and_a_half_mib_bounded_memory_round_trip() {
    let total_bytes = CHUNK_SIZE * 10 + (CHUNK_SIZE / 2); // 10.5 MiB -> 11 chunks
    let file_key = generate_key();
    let node_id = Uuid::new_v4();
    let version = 7;
    let store = InMemoryBlobStore::new();

    let mut source = SyntheticStream::new(total_bytes);
    let mut entries = Vec::new();
    let mut backup_chunk_5: Option<(Uuid, Vec<u8>)> = None;

    // Stream-encrypt directly into InMemoryBlobStore using the single reusable 1 MiB buffer.
    let summary = encrypt_stream_each(&mut source, &file_key, node_id, version, |chunk| {
        let blob_id = Uuid::new_v4();
        let entry = ChunkEntry {
            index: chunk.chunk_index,
            blob_id,
            ciphertext_len: chunk.ciphertext.len() as u64,
            ciphertext_blake3: blake3_hex(&chunk.ciphertext),
        };
        store.put_blob(blob_id, &chunk.ciphertext)?;
        if chunk.chunk_index == 5 {
            backup_chunk_5 = Some((blob_id, chunk.ciphertext));
        }
        entries.push(entry);
        Ok(())
    })
    .unwrap();

    assert_eq!(summary.chunk_count, 11);
    assert_eq!(summary.size_bytes, total_bytes as u64);
    assert_eq!(summary.blake3_hash, source.expected_blake3());

    let manifest = FileManifest {
        version: MANIFEST_VERSION,
        chunk_size: CHUNK_SIZE,
        total_plaintext_bytes: summary.size_bytes,
        plaintext_blake3: summary.blake3_hash.clone(),
        chunks: entries,
    };
    validate_manifest(&manifest).unwrap();

    // Encrypt & decrypt manifest with AAD bound to (node_id, version).
    let enc_manifest = encrypt_manifest(&file_key, node_id, version, &manifest).unwrap();
    let dec_manifest = decrypt_manifest(&file_key, node_id, version, &enc_manifest).unwrap();
    assert_eq!(dec_manifest, manifest);

    // Simulate losing chunk 5 and resuming upload.
    let (lost_id, lost_bytes) = backup_chunk_5.unwrap();
    store.delete_blob(lost_id).unwrap();
    let missing = missing_chunks(&dec_manifest, &store.blob_ids().unwrap());
    assert_eq!(missing.len(), 1);
    assert_eq!(missing[0].index, 5);
    store.put_blob(lost_id, &lost_bytes).unwrap();

    // Stream-decrypt directly into HashingSink one chunk at a time.
    let chunk_iter = dec_manifest.chunks.iter().map(|entry| {
        let ct = store.get_blob(entry.blob_id).unwrap();
        assert_eq!(blake3_hex(&ct), entry.ciphertext_blake3);
        ct
    });

    let mut sink = HashingSink::new();
    let written = decrypt_stream(
        chunk_iter,
        &file_key,
        node_id,
        version,
        &dec_manifest.plaintext_blake3,
        &mut sink,
    )
    .unwrap();

    assert_eq!(written, total_bytes as u64);
    assert_eq!(sink.written, total_bytes as u64);
    assert_eq!(sink.hasher.finalize().to_hex().to_string(), source.expected_blake3());
}

// =============================================================================
// 7. Property-Based Fuzzing (`proptest`): Sync Convergence, Conflicts & Parsers
// =============================================================================

fn arb_sync_events() -> impl Strategy<Value = Vec<SyncEvent>> {
    let node_pool: Vec<Uuid> = (0..5)
        .map(|i| Uuid::from_u128(0x1000 + i))
        .collect();
    let dev_pool: Vec<Uuid> = (0..3)
        .map(|i| Uuid::from_u128(0x2000 + i))
        .collect();

    prop::collection::vec(
        (
            1i64..200i64,
            0usize..node_pool.len(),
            prop_oneof![Just(SyncAction::Upsert), Just(SyncAction::Delete)],
            1u64..50u64,
            0usize..dev_pool.len(),
            1_700_000_000i64..1_800_000_000i64,
        ),
        0..40,
    )
    .prop_map(move |items| {
        // Assign distinct events per seq_id (then optionally duplicate exact events to simulate
        // network replays, because real append-only logs assign one immutable event per seq_id).
        let mut by_seq: HashMap<i64, SyncEvent> = HashMap::new();
        for (seq_id, n_idx, action, version, d_idx, ts) in items {
            by_seq.entry(seq_id).or_insert(SyncEvent {
                seq_id,
                node_id: node_pool[n_idx],
                action,
                version,
                device_id: dev_pool[d_idx],
                timestamp: ts,
            });
        }
        by_seq.into_values().collect()
    })
}

proptest! {
    #[test]
    fn prop_sync_diff_and_compaction_converge_under_reordering_and_duplicates(
        events in arb_sync_events(),
        cursor_seq in 0i64..100i64,
    ) {
        let cursor = SyncCursor { last_seq: cursor_seq };

        // Forward order
        let diff_original = compute_diff(cursor, &events);

        // Reversed order + duplicated events (simulates out-of-order & duplicate delivery)
        let mut reordered_and_duped = events.clone();
        reordered_and_duped.reverse();
        reordered_and_duped.extend(events.iter().cloned());

        let diff_replayed = compute_diff(cursor, &reordered_and_duped);
        prop_assert_eq!(&diff_original, &diff_replayed);

        // No node can ever appear in both upserts and deletes.
        let up_set: HashSet<Uuid> = diff_original.upserts.iter().copied().collect();
        let del_set: HashSet<Uuid> = diff_original.deletes.iter().copied().collect();
        prop_assert!(up_set.is_disjoint(&del_set));

        // Compaction invariants:
        // 1. Strictly increasing seq_ids, unique node_ids.
        let compacted = compact_events(&reordered_and_duped);
        for w in compacted.windows(2) {
            prop_assert!(w[0].seq_id < w[1].seq_id);
        }
        let compacted_nodes: HashSet<Uuid> = compacted.iter().map(|e| e.node_id).collect();
        prop_assert_eq!(compacted_nodes.len(), compacted.len());

        // 2. Compaction is idempotent.
        prop_assert_eq!(compact_events(&compacted), compacted.clone());

        // 3. Full replay (cursor 0) produces the exact same diff before and after compaction.
        let full_orig = compute_diff(SyncCursor { last_seq: 0 }, &events);
        let full_comp = compute_diff(SyncCursor { last_seq: 0 }, &compacted);
        prop_assert_eq!(full_orig, full_comp);
    }

    #[test]
    fn prop_concurrent_offline_edits_never_silently_overwrite_data(
        base_ver in 1u64..1000u64,
        local_delta in 1u64..10u64,
        remote_delta in 1u64..10u64,
        local_payload in prop::collection::vec(any::<u8>(), 1..32),
        remote_payload in prop::collection::vec(any::<u8>(), 1..32),
    ) {
        prop_assume!(local_payload != remote_payload);

        let node_id = Uuid::from_u128(0xABCD);
        let dev_a = Uuid::from_u128(0xAAAA_0001);
        let dev_b = Uuid::from_u128(0xBBBB_0002);

        let local = NodeRecord {
            id: node_id,
            parent_id: None,
            kind: NodeKind::File,
            encrypted_meta: local_payload.clone(),
            key_id: None,
            version: base_ver + local_delta,
            device_id: dev_a,
            deleted: false,
        };
        let remote = NodeRecord {
            id: node_id,
            parent_id: None,
            kind: NodeKind::File,
            encrypted_meta: remote_payload.clone(),
            key_id: None,
            version: base_ver + remote_delta,
            device_id: dev_b,
            deleted: false,
        };

        // Three-way reconciliation MUST detect concurrent offline edits and preserve BOTH payloads.
        match reconcile_three_way(base_ver, &local, &remote) {
            ReconcileOutcome::Conflict {
                local: out_local,
                remote: out_remote,
                suggested_rename_suffix,
            } => {
                prop_assert_eq!(out_local.encrypted_meta, local_payload);
                prop_assert_eq!(out_remote.encrypted_meta, remote_payload);
                let renamed = format_conflict_filename("report.pdf", &suggested_rename_suffix);
                prop_assert!(renamed.starts_with("report (conflict "));
                prop_assert!(renamed.ends_with(").pdf"));
            }
            other => prop_assert!(false, "expected Conflict, got {other:?}"),
        }

        // Same Lamport version on two different devices MUST also conflict in `reconcile_edit`.
        if local_delta == remote_delta {
            let is_conflict = matches!(
                reconcile_edit(&local, &remote),
                ReconcileOutcome::Conflict { .. }
            );
            prop_assert!(is_conflict, "expected Conflict on equal Lamport versions");
        }
    }

    #[test]
    fn prop_malformed_envelopes_never_panic(raw in prop::collection::vec(any::<u8>(), 0..2048)) {
        let key = SecretKey::from_bytes([0x42; 32]);
        let _ = decrypt_bytes(&key, &raw);
        let _ = unpad_metadata(&raw);
        let kp = generate_pq_keypair();
        let _ = pq_open(&raw, &kp.secret);
        if raw.len() < 45 {
            // Exercise keyring truncated-envelope parser without running 256 Argon2id derivations.
            let _ = decrypt_keyring("pw", &raw);
        }
    }
}
