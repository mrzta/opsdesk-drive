use std::path::{Path, PathBuf};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use thiserror::Error;
use tokio::{fs, io::AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("invalid blob_id")]
    InvalidBlobId,

    #[error("blob not found")]
    NotFound,

    #[error("blob exceeds maximum allowed size of {max_bytes} bytes")]
    PayloadTooLarge { max_bytes: u64 },

    #[error("stream read error: {0}")]
    Stream(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Outcome returned by [`BlobStore::put`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutOutcome {
    pub size_bytes: u64,
    pub existed_before: bool,
}

/// Outcome of [`BlobStore::check_blobs`]: how many blobs a commit cannot safely reference.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct BlobCheck {
    pub missing: usize,
    pub wrong_size: usize,
}

/// Sharded, streaming blind blob store designed for a 2 TB Linux filesystem.
///
/// - Final path: `<DATA_DIR>/blobs/<first-2-hex>/<32-char-hex-uuid>`
/// - Atomic staging path: `<DATA_DIR>/blobs/tmp/<uuid>.tmp` (flushed, synced, then renamed)
#[derive(Debug, Clone)]
pub struct BlobStore {
    blobs_dir: PathBuf,
    tmp_dir: PathBuf,
    max_blob_bytes: u64,
}

impl BlobStore {
    /// The folder on disk that holds the blobs.
    pub(crate) fn dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Create a [`BlobStore`] rooted at `<data_dir>/blobs` with a per-blob size limit.
    pub fn new(data_dir: impl AsRef<Path>, max_blob_bytes: u64) -> Self {
        let blobs_dir = data_dir.as_ref().join("blobs");
        let tmp_dir = blobs_dir.join("tmp");
        Self {
            blobs_dir,
            tmp_dir,
            max_blob_bytes,
        }
    }

    /// Ensure `<data_dir>/blobs` and `<data_dir>/blobs/tmp` exist on disk.
    pub async fn init(&self) -> Result<(), StorageError> {
        fs::create_dir_all(&self.blobs_dir).await?;
        fs::create_dir_all(&self.tmp_dir).await?;
        Ok(())
    }

    /// Strictly validate and parse a `blob_id` string as a UUID, rejecting path traversal,
    /// slashes, dots, or non-UUID characters.
    pub fn parse_blob_id(raw: &str) -> Result<Uuid, StorageError> {
        if raw.contains('/') || raw.contains('\\') || raw.contains("..") {
            return Err(StorageError::InvalidBlobId);
        }
        Uuid::parse_str(raw).map_err(|_| StorageError::InvalidBlobId)
    }

    /// Compute `(shard_dir, final_path)` for a validated `Uuid`.
    ///
    /// Example: `<data_dir>/blobs/a1/a1f8c2...`
    pub fn paths_for(&self, blob_id: Uuid) -> (PathBuf, PathBuf) {
        let hex = blob_id.simple().to_string();
        let shard = &hex[..2];
        let shard_dir = self.blobs_dir.join(shard);
        let final_path = shard_dir.join(&hex);
        (shard_dir, final_path)
    }

    /// Stream encrypted bytes to `<DATA_DIR>/blobs/tmp/<uuid>.tmp`, enforce `max_blob_bytes`,
    /// flush + `sync_data`, and atomically rename into `<DATA_DIR>/blobs/<xx>/<hex>`.
    pub async fn put<S, E>(&self, blob_id: Uuid, mut stream: S) -> Result<PutOutcome, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let (shard_dir, final_path) = self.paths_for(blob_id);
        fs::create_dir_all(&self.tmp_dir).await?;
        fs::create_dir_all(&shard_dir).await?;

        let tmp_path = self.tmp_dir.join(format!("{}.tmp", Uuid::new_v4().simple()));

        let write_result: Result<PutOutcome, StorageError> = async {
            let mut file = fs::File::create(&tmp_path).await?;
            let mut total_bytes: u64 = 0;

            while let Some(chunk) = stream.next().await {
                let bytes = chunk.map_err(|e| StorageError::Stream(e.to_string()))?;
                total_bytes = total_bytes.saturating_add(bytes.len() as u64);
                if total_bytes > self.max_blob_bytes {
                    return Err(StorageError::PayloadTooLarge {
                        max_bytes: self.max_blob_bytes,
                    });
                }
                file.write_all(&bytes).await?;
            }

            file.flush().await?;
            file.sync_data().await?;
            drop(file);

            let existed_before = fs::try_exists(&final_path).await.unwrap_or(false);
            fs::rename(&tmp_path, &final_path).await?;
            // The new names are only certain to survive a power cut once their folders are saved.
            // Windows cannot open folders this way.
            #[cfg(unix)]
            for dir in [&shard_dir, &self.blobs_dir] {
                fs::File::open(dir).await?.sync_all().await?;
            }

            Ok(PutOutcome {
                size_bytes: total_bytes,
                existed_before,
            })
        }
        .await;

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path).await;
        }

        write_result
    }

    /// Open a blob for streaming reads, returning `(tokio::fs::File, byte_len)`.
    pub async fn get(&self, blob_id: Uuid) -> Result<(fs::File, u64), StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        let file = fs::File::open(&final_path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::NotFound
            } else {
                StorageError::Io(e)
            }
        })?;
        let meta = file.metadata().await?;
        Ok((file, meta.len()))
    }

    /// Check if `blob_id` exists on disk, returning `Ok(Some(size_bytes))` or `Ok(None)`.
    pub async fn exists(&self, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        match fs::metadata(&final_path).await {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    /// Like [`BlobStore::exists`], but also resets the blob's mtime so a resumed upload that skips
    /// this chunk gets a full garbage-collection grace period to commit it.
    pub async fn touch(&self, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        run_blocking(move || {
            let file = match std::fs::File::open(&final_path) {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(e),
            };
            if let Err(err) = file.set_modified(std::time::SystemTime::now()) {
                // Not fatal: commit re-checks that every blob still exists.
                tracing::warn!(error = %err, %blob_id, "could not refresh blob mtime");
            }
            Ok(Some(file.metadata()?.len()))
        })
        .await
    }

    /// Compare `(blob_id, expected_size)` pairs with what is on disk.
    pub async fn check_blobs(&self, expected: Vec<(Uuid, i64)>) -> Result<BlobCheck, StorageError> {
        let store = self.clone();
        run_blocking(move || {
            let mut check = BlobCheck::default();
            for (blob_id, size_bytes) in expected {
                match std::fs::metadata(store.paths_for(blob_id).1) {
                    Ok(meta) if i64::try_from(meta.len()) == Ok(size_bytes) => {}
                    Ok(_) => check.wrong_size += 1,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => check.missing += 1,
                    Err(e) => return Err(e),
                }
            }
            Ok(check)
        })
        .await
    }

    /// Delete a blob from disk. Returns `Ok(true)` if removed or `Ok(false)` if absent.
    pub async fn delete(&self, blob_id: Uuid) -> Result<bool, StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        match fs::remove_file(&final_path).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}

async fn run_blocking<T, F>(work: F) -> Result<T, StorageError>
where
    T: Send + 'static,
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
{
    let result = tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?;
    Ok(result?)
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use tokio::io::AsyncReadExt;

    use super::*;

    #[test]
    fn rejects_invalid_uuids_and_path_traversal() {
        for bad in [
            "",
            "../etc/passwd",
            "..\\windows\\system32",
            "a1/../../secret",
            "not-a-uuid",
            "a1b2c3",
        ] {
            assert!(
                matches!(BlobStore::parse_blob_id(bad), Err(StorageError::InvalidBlobId)),
                "expected InvalidBlobId for {bad:?}"
            );
        }

        let valid = "a1f8c2d4-e5f6-4789-abcd-ef0123456789";
        let parsed = BlobStore::parse_blob_id(valid).unwrap();
        assert_eq!(parsed.to_string(), valid);
    }

    #[tokio::test]
    async fn put_get_exists_delete_sharding_and_size_limit() {
        let tmp_root =
            std::env::temp_dir().join(format!("opsdesk-drive-server-test-{}", Uuid::new_v4()));
        let store = BlobStore::new(&tmp_root, 64);
        store.init().await.unwrap();

        let blob_id = Uuid::parse_str("a1f8c2d4-e5f6-4789-abcd-ef0123456789").unwrap();
        let (shard_dir, final_path) = store.paths_for(blob_id);
        assert_eq!(shard_dir.file_name().unwrap(), "a1");
        assert_eq!(
            final_path.file_name().unwrap(),
            "a1f8c2d4e5f64789abcdef0123456789"
        );
        assert_eq!(store.exists(blob_id).await.unwrap(), None);

        // Streamed write
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"chunk-alpha-")),
            Ok(Bytes::from_static(b"chunk-beta")),
        ];
        let outcome = store.put(blob_id, stream::iter(chunks)).await.unwrap();
        assert_eq!(outcome.size_bytes, 22);
        assert!(!outcome.existed_before);
        assert_eq!(store.exists(blob_id).await.unwrap(), Some(22));
        assert!(final_path.exists());

        // Idempotent overwrite reports existed_before = true
        let chunks2: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"chunk-alpha-chunk-beta"))];
        let outcome2 = store.put(blob_id, stream::iter(chunks2)).await.unwrap();
        assert!(outcome2.existed_before);

        // Streamed read matches exact bytes
        let (mut file, len) = store.get(blob_id).await.unwrap();
        assert_eq!(len, 22);
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).await.unwrap();
        assert_eq!(buf, b"chunk-alpha-chunk-beta");

        // Size limit enforcement & temp file cleanup
        let oversized: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from(vec![0xAA; 40])),
            Ok(Bytes::from(vec![0xBB; 25])),
        ];
        let err = store
            .put(Uuid::new_v4(), stream::iter(oversized))
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            StorageError::PayloadTooLarge { max_bytes: 64 }
        ));

        // Stream error also cleans up staging .tmp file
        let failing_stream: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"partial")),
            Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "simulated disconnect",
            )),
        ];
        assert!(matches!(
            store.put(Uuid::new_v4(), stream::iter(failing_stream)).await,
            Err(StorageError::Stream(_))
        ));

        // Confirm tmp/ directory has zero leaked .tmp files
        let mut tmp_entries = fs::read_dir(tmp_root.join("blobs/tmp")).await.unwrap();
        assert!(tmp_entries.next_entry().await.unwrap().is_none());

        // Delete & verify NotFound
        assert!(store.delete(blob_id).await.unwrap());
        assert!(!store.delete(blob_id).await.unwrap());
        assert!(matches!(
            store.get(blob_id).await,
            Err(StorageError::NotFound)
        ));

        let _ = fs::remove_dir_all(&tmp_root).await;
    }
}
