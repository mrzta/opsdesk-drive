//! Preview a file without writing plaintext to disk. Returns the authenticated details and
//! decrypted bytes in memory, capped so a large file cannot exhaust the client.

use drive_core::{FileMetadata, CHUNK_SIZE};
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{
    check_response, open_verified_file_metadata, parallel, parse_uuid, ChunkRefDto, DriveClient, DriveError,
    NodeResponse, NODE_REQUEST_TIMEOUT,
};

/// Largest file that can be previewed in memory.
pub const MAX_PREVIEW_BYTES: u64 = 50 * 1024 * 1024;

/// Authenticated file details plus the decrypted contents, held only in memory.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FilePreview {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub updated_at: i64,
    pub data: Vec<u8>,
}

#[uniffi::export]
impl DriveClient {
    /// Fetch a file's authenticated details and decrypt its contents into memory for a preview.
    /// Refuses files larger than 50 MB and anything that fails AAD, chunk, size or BLAKE3 checks.
    pub fn preview_file(&self, node_id: String) -> Result<FilePreview, DriveError> {
        let parsed_id = parse_uuid(&node_id, "node_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let url = format!("{}/api/v1/nodes/{parsed_id}", self.base_url);
        let resp = self
            .with_auth(self.http.get(&url))
            .timeout(NODE_REQUEST_TIMEOUT)
            .send()?;
        let mut node: NodeResponse = check_response(resp)?.json()?;
        if node.id != parsed_id {
            return Err(DriveError::Integrity {
                message: "the server returned a different file".to_string(),
            });
        }
        if node.is_dir {
            return Err(DriveError::InvalidArgument {
                message: "folders cannot be previewed".to_string(),
            });
        }

        let version = u64::try_from(node.version).map_err(|_| DriveError::Integrity {
            message: "negative node version from server".to_string(),
        })?;
        let metadata = open_verified_file_metadata(&vault, &node)?;
        if metadata.size_bytes > MAX_PREVIEW_BYTES {
            return Err(DriveError::InvalidArgument {
                message: "this file is larger than 50 MB and cannot be previewed".to_string(),
            });
        }

        node.chunks.sort_by_key(|chunk| chunk.chunk_index);
        let data = decrypt_chunks_in_memory(node.id, version, &metadata, &node.chunks, |blob_id| {
            self.get_blob(blob_id)
        })?;

        Ok(FilePreview {
            name: metadata.name,
            size_bytes: metadata.size_bytes,
            mime_type: metadata.mime_type,
            updated_at: node.changed_at(),
            data,
        })
    }
}

/// Decrypt ordered chunks into one bounded in-memory buffer, verifying each chunk's AAD and the
/// file's recorded byte count and BLAKE3 digest before returning anything.
fn decrypt_chunks_in_memory<F>(
    node_id: Uuid,
    node_version: u64,
    metadata: &FileMetadata,
    chunks: &[ChunkRefDto],
    load_blob: F,
) -> Result<Vec<u8>, DriveError>
where
    F: Fn(Uuid) -> Result<Vec<u8>, DriveError> + Sync,
{
    if metadata.size_bytes > MAX_PREVIEW_BYTES {
        return Err(DriveError::InvalidArgument {
            message: "this file is larger than 50 MB and cannot be previewed".to_string(),
        });
    }
    let expected_len = usize::try_from(metadata.size_bytes).map_err(|_| DriveError::Integrity {
        message: "file is too large for this device".to_string(),
    })?;
    let max_chunks = metadata.size_bytes.div_ceil(CHUNK_SIZE as u64);
    if chunks.len() as u64 > max_chunks {
        return Err(DriveError::Integrity {
            message: "the file has more chunks than its recorded size".to_string(),
        });
    }

    let mut data = Zeroizing::new(Vec::with_capacity(expected_len));
    let mut hasher = blake3::Hasher::new();
    let mut total_written: u64 = 0;

    let mut waiting = chunks.iter().enumerate();
    parallel::in_order(
        parallel::CHUNKS,
        || {
            let Some((expected_idx, chunk)) = waiting.next() else {
                return Ok(None);
            };
            let chunk_index =
                u32::try_from(chunk.chunk_index).map_err(|_| DriveError::Integrity {
                    message: "negative chunk_index from server".to_string(),
                })?;
            if chunk_index as usize != expected_idx {
                return Err(DriveError::Integrity {
                    message: format!(
                        "non-contiguous chunk index: expected {expected_idx}, got {chunk_index}"
                    ),
                });
            }
            Ok(Some((chunk_index, chunk.blob_id)))
        },
        |(chunk_index, blob_id)| {
            let encrypted = load_blob(blob_id)?;
            Ok(Zeroizing::new(metadata.open_piece(
                node_id,
                node_version,
                chunk_index,
                &encrypted,
            )?))
        },
        |plaintext| {
            total_written = total_written
                .checked_add(plaintext.len() as u64)
                .ok_or_else(|| DriveError::Integrity {
                    message: "file size overflow".to_string(),
                })?;
            if total_written > metadata.size_bytes || total_written > MAX_PREVIEW_BYTES {
                return Err(DriveError::Integrity {
                    message: "the file is larger than its recorded size".to_string(),
                });
            }
            hasher.update(&plaintext);
            data.extend_from_slice(&plaintext);
            Ok(())
        },
    )?;

    if total_written != metadata.size_bytes {
        return Err(DriveError::Integrity {
            message: format!(
                "size mismatch: expected {} bytes, got {total_written}",
                metadata.size_bytes
            ),
        });
    }
    let actual_blake3 = hasher.finalize().to_hex().to_string();
    if actual_blake3 != metadata.blake3_hash {
        return Err(DriveError::Integrity {
            message: "the file contents do not match what was saved".to_string(),
        });
    }

    Ok(std::mem::take(&mut *data))
}

#[cfg(test)]
mod tests {
    use std::{
        collections::HashMap,
        sync::atomic::{AtomicBool, Ordering},
    };

    use drive_core::{encrypt_chunk, generate_key};

    use super::*;

    struct TestFile {
        node_id: Uuid,
        metadata: FileMetadata,
        chunks: Vec<ChunkRefDto>,
        blobs: HashMap<Uuid, Vec<u8>>,
    }

    fn test_file(parts: &[&[u8]]) -> TestFile {
        let node_id = Uuid::new_v4();
        let file_key = generate_key();
        let mut contents = Vec::new();
        for part in parts {
            contents.extend_from_slice(part);
        }
        let mut chunks = Vec::with_capacity(parts.len());
        let mut blobs = HashMap::new();

        for (index, part) in parts.iter().enumerate() {
            let blob_id = Uuid::new_v4();
            let encrypted = encrypt_chunk(&file_key, node_id, index as u32, 2, part).unwrap();
            blobs.insert(blob_id, encrypted.clone());
            chunks.push(ChunkRefDto {
                chunk_index: index as i32,
                blob_id,
                size_bytes: encrypted.len() as i64,
            });
        }

        let metadata = FileMetadata {
            name: "notes.html".to_string(),
            size_bytes: contents.len() as u64,
            mime_type: "text/html".to_string(),
            file_key,
            blake3_hash: blake3::hash(&contents).to_hex().to_string(),
            content_version: Some(2),
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        TestFile {
            node_id,
            metadata,
            chunks,
            blobs,
        }
    }

    #[test]
    fn preview_decrypts_into_memory_and_checks_integrity() {
        let file = test_file(&[b"hello encrypted world"]);
        let load = |id: Uuid| -> Result<Vec<u8>, DriveError> { Ok(file.blobs[&id].clone()) };
        let data = decrypt_chunks_in_memory(file.node_id, 1, &file.metadata, &file.chunks, load)
            .unwrap();
        assert_eq!(data, b"hello encrypted world".to_vec());
    }

    #[test]
    fn preview_refuses_a_file_over_the_memory_limit_before_reading_chunks() {
        let mut file = test_file(&[b"small"]);
        file.metadata.size_bytes = MAX_PREVIEW_BYTES + 1;
        let read_any = AtomicBool::new(false);
        let result = decrypt_chunks_in_memory(
            file.node_id,
            1,
            &file.metadata,
            &file.chunks,
            |_| {
                read_any.store(true, Ordering::Relaxed);
                Ok::<Vec<u8>, DriveError>(Vec::new())
            },
        );
        assert!(matches!(result, Err(DriveError::InvalidArgument { .. })));
        assert!(!read_any.into_inner());
    }

    #[test]
    fn preview_rejects_damaged_chunks_and_wrong_hashes() {
        let first = vec![b'a'; CHUNK_SIZE];
        let parts: [&[u8]; 2] = [first.as_slice(), b"tail"];
        let file = test_file(&parts);
        let load = |id: Uuid| -> Result<Vec<u8>, DriveError> { Ok(file.blobs[&id].clone()) };

        let mut tampered = file.blobs.clone();
        let first_id = file.chunks[0].blob_id;
        let blob = tampered.get_mut(&first_id).unwrap();
        let last = blob.len() - 1;
        blob[last] ^= 1;
        let result =
            decrypt_chunks_in_memory(file.node_id, 1, &file.metadata, &file.chunks, |id| {
                Ok::<Vec<u8>, DriveError>(tampered[&id].clone())
            });
        assert!(matches!(result, Err(DriveError::Crypto { .. })));

        let mut wrong_hash = file.metadata.clone();
        wrong_hash.blake3_hash = blake3::hash(b"other bytes").to_hex().to_string();
        let result =
            decrypt_chunks_in_memory(file.node_id, 1, &wrong_hash, &file.chunks, load);
        assert!(matches!(result, Err(DriveError::Integrity { .. })));

        let mut missing_chunk = file.chunks.clone();
        missing_chunk.pop();
        let result =
            decrypt_chunks_in_memory(file.node_id, 1, &file.metadata, &missing_chunk, load);
        assert!(matches!(result, Err(DriveError::Integrity { .. })));
    }

    #[test]
    fn preview_handles_an_empty_file() {
        let file = test_file(&[]);
        let data = decrypt_chunks_in_memory(
            file.node_id,
            1,
            &file.metadata,
            &file.chunks,
            |_| -> Result<Vec<u8>, DriveError> {
                unreachable!("an empty file has no blobs to load")
            },
        )
        .unwrap();
        assert!(data.is_empty());
    }

    #[test]
    fn preview_rejects_non_contiguous_or_extra_chunks() {
        let file = test_file(&[b"hello"]);
        let mut non_contiguous = file.chunks.clone();
        non_contiguous[0].chunk_index = 1;
        let result = decrypt_chunks_in_memory(
            file.node_id,
            1,
            &file.metadata,
            &non_contiguous,
            |id| Ok(file.blobs[&id].clone()),
        );
        assert!(matches!(result, Err(DriveError::Integrity { .. })));

        let mut extra = file.chunks.clone();
        extra.push(ChunkRefDto {
            chunk_index: 1,
            blob_id: Uuid::new_v4(),
            size_bytes: 1,
        });
        let result = decrypt_chunks_in_memory(
            file.node_id,
            1,
            &file.metadata,
            &extra,
            |_| Ok(Vec::new()),
        );
        assert!(matches!(result, Err(DriveError::Integrity { .. })));
    }
}
