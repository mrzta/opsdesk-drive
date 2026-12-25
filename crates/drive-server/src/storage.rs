use std::path::{Path, PathBuf};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt};
use thiserror::Error;
use tokio::{fs, io::AsyncWriteExt};
use uuid::Uuid;

#[derive(Debug, Error)]
pub enum StorageError {
    #[error("blob not found")]
    NotFound,

    #[error("blob exceeds maximum allowed size of {max_bytes} bytes")]
    PayloadTooLarge { max_bytes: u64 },

    #[error("stream read error: {0}")]
    Stream(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Result of writing an encrypted blob to disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WriteOutcome {
    pub size_bytes: u64,
    pub existed_before: bool,
}

/// On-disk blind blob store sharded by the first 2 hex characters of `blob_id` UUID.
///
/// Writes stage into `<DATA_DIR>/blobs/tmp/<uuid>.tmp`, flush/sync, then atomically rename
/// into `<DATA_DIR>/blobs/<xx>/<full-hex>`.
#[derive(Debug, Clone)]
pub struct BlobStore {
    blobs_dir: PathBuf,
    tmp_dir: PathBuf,
    max_blob_bytes: u64,
}

impl BlobStore {
    /// Create a new [`BlobStore`] rooted at `<data_dir>/blobs` with a per-blob byte cap.
    pub fn new(data_dir: impl AsRef<Path>, max_blob_bytes: u64) -> Self {
        let blobs_dir = data_dir.as_ref().join("blobs");
        let tmp_dir = blobs_dir.join("tmp");
        Self {
            blobs_dir,
            tmp_dir,
            max_blob_bytes,
        }
    }

    /// Ensure `<data_dir>/blobs` and `<data_dir>/blobs/tmp` exist.
    pub async fn init(&self) -> Result<(), StorageError> {
        fs::create_dir_all(&self.blobs_dir).await?;
        fs::create_dir_all(&self.tmp_dir).await?;
        Ok(())
    }

    /// Return the configured maximum blob size in bytes.
    pub fn max_blob_bytes(&self) -> u64 {
        self.max_blob_bytes
    }

    /// Compute `(shard_dir, final_path)` for a validated `Uuid`.
    ///
    /// Example: `<data_dir>/blobs/a1/a1b2c3...`.
    pub fn paths_for(&self, blob_id: Uuid) -> (PathBuf, PathBuf) {
        let hex = blob_id.simple().to_string();
        let shard = &hex[..2];
        let shard_dir = self.blobs_dir.join(shard);
        let final_path = shard_dir.join(&hex);
        (shard_dir, final_path)
    }

    /// Stream raw encrypted bytes to `<data_dir>/blobs/tmp/<uuid>.tmp`, enforce
    /// `max_blob_bytes`, flush/sync, and atomically rename into the sharded destination.
    pub async fn write_stream<S, E>(
        &self,
        blob_id: Uuid,
        mut stream: S,
    ) -> Result<WriteOutcome, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let (shard_dir, final_path) = self.paths_for(blob_id);
        fs::create_dir_all(&self.tmp_dir).await?;
        fs::create_dir_all(&shard_dir).await?;

        let tmp_path = self.tmp_dir.join(format!("{}.tmp", Uuid::new_v4().simple()));

        let write_result: Result<WriteOutcome, StorageError> = async {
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

            Ok(WriteOutcome {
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

    /// Check whether a blob exists on disk, returning its byte size if present.
    pub async fn exists(&self, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        match fs::metadata(&final_path).await {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    /// Open an encrypted blob for streaming reads, returning the file handle and byte length.
    pub async fn open_read(&self, blob_id: Uuid) -> Result<(fs::File, u64), StorageError> {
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

    /// Delete an orphaned blob from disk. Returns `Ok(true)` if deleted, `Ok(false)` if absent.
    pub async fn delete(&self, blob_id: Uuid) -> Result<bool, StorageError> {
        let (_, final_path) = self.paths_for(blob_id);
        match fs::remove_file(&final_path).await {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(StorageError::Io(e)),
        }
    }
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn sharded_atomic_blob_lifecycle_and_limit() {
        let tmp_root = std::env::temp_dir().join(format!("opsdesk-drive-test-{}", Uuid::new_v4()));
        let store = BlobStore::new(&tmp_root, 64);
        store.init().await.unwrap();

        let blob_id = Uuid::parse_str("a1b2c3d4-e5f6-4789-abcd-ef0123456789").unwrap();
        let (shard_dir, final_path) = store.paths_for(blob_id);
        assert_eq!(shard_dir.file_name().unwrap(), "a1");
        assert_eq!(
            final_path.file_name().unwrap(),
            "a1b2c3d4e5f64789abcdef0123456789"
        );
        assert_eq!(store.exists(blob_id).await.unwrap(), None);

        // Initial write
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"encrypted-part-1-")),
            Ok(Bytes::from_static(b"encrypted-part-2")),
        ];
        let outcome = store
            .write_stream(blob_id, stream::iter(chunks))
            .await
            .unwrap();
        assert_eq!(outcome.size_bytes, 33);
        assert!(!outcome.existed_before);
        assert_eq!(store.exists(blob_id).await.unwrap(), Some(33));

        // Idempotent overwrite reports existed_before = true
        let chunks2: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"encrypted-part-1-encrypted-part-2"))];
        let outcome2 = store
            .write_stream(blob_id, stream::iter(chunks2))
            .await
            .unwrap();
        assert!(outcome2.existed_before);

        // Oversized upload rejected & tmp cleaned up
        let oversized: Vec<Result<Bytes, std::io::Error>> = vec![Ok(Bytes::from(vec![0u8; 65]))];
        let err = store
            .write_stream(Uuid::new_v4(), stream::iter(oversized))
            .await
            .unwrap_err();
        assert!(matches!(err, StorageError::PayloadTooLarge { max_bytes: 64 }));

        // Verify tmp dir has no leaked files
        let mut tmp_entries = fs::read_dir(tmp_root.join("blobs/tmp")).await.unwrap();
        assert!(tmp_entries.next_entry().await.unwrap().is_none());

        // Stream back and verify exact bytes
        let (mut file, len) = store.open_read(blob_id).await.unwrap();
        assert_eq!(len, 33);
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).await.unwrap();
        assert_eq!(buf, b"encrypted-part-1-encrypted-part-2");

        // Delete cleanly
        assert!(store.delete(blob_id).await.unwrap());
        assert!(!store.delete(blob_id).await.unwrap());
        assert!(matches!(
            store.open_read(blob_id).await,
            Err(StorageError::NotFound)
        ));

        let _ = fs::remove_dir_all(&tmp_root).await;
    }
}
