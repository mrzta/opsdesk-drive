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

    #[error("stream read error: {0}")]
    Stream(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// On-disk blind blob store sharded by the first 2 hex characters of `blob_id`.
#[derive(Debug, Clone)]
pub struct BlobStore {
    blobs_dir: PathBuf,
}

impl BlobStore {
    /// Create a new [`BlobStore`] rooted at `<data_dir>/blobs`.
    pub fn new(data_dir: impl AsRef<Path>) -> Self {
        Self {
            blobs_dir: data_dir.as_ref().join("blobs"),
        }
    }

    /// Ensure the root blobs directory exists.
    pub async fn init(&self) -> Result<(), StorageError> {
        fs::create_dir_all(&self.blobs_dir).await?;
        Ok(())
    }

    /// Compute `(shard_dir, final_path)` for `blob_id`.
    ///
    /// Example: `<data_dir>/blobs/a1/a1b2c3...`
    pub fn paths_for(&self, blob_id: Uuid) -> (PathBuf, PathBuf) {
        let hex = blob_id.simple().to_string();
        let shard = &hex[..2];
        let shard_dir = self.blobs_dir.join(shard);
        let final_path = shard_dir.join(&hex);
        (shard_dir, final_path)
    }

    /// Stream raw encrypted bytes to a `.tmp` file in the shard directory, sync, and
    /// atomically rename into place.
    pub async fn write_stream<S, E>(
        &self,
        blob_id: Uuid,
        mut stream: S,
    ) -> Result<u64, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let (shard_dir, final_path) = self.paths_for(blob_id);
        fs::create_dir_all(&shard_dir).await?;

        let tmp_name = format!(
            "{}.{}.tmp",
            blob_id.simple(),
            Uuid::new_v4().simple()
        );
        let tmp_path = shard_dir.join(tmp_name);

        let write_result: Result<u64, StorageError> = async {
            let mut file = fs::File::create(&tmp_path).await?;
            let mut total_bytes: u64 = 0;

            while let Some(chunk) = stream.next().await {
                let bytes = chunk.map_err(|e| StorageError::Stream(e.to_string()))?;
                file.write_all(&bytes).await?;
                total_bytes += bytes.len() as u64;
            }

            file.flush().await?;
            file.sync_data().await?;
            drop(file);

            fs::rename(&tmp_path, &final_path).await?;
            Ok(total_bytes)
        }
        .await;

        if write_result.is_err() {
            let _ = fs::remove_file(&tmp_path).await;
        }

        write_result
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
}

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use tokio::io::AsyncReadExt;

    use super::*;

    #[tokio::test]
    async fn sharded_atomic_blob_round_trip() {
        let tmp_root = std::env::temp_dir().join(format!("opsdesk-drive-test-{}", Uuid::new_v4()));
        let store = BlobStore::new(&tmp_root);
        store.init().await.unwrap();

        let blob_id = Uuid::parse_str("a1b2c3d4-e5f6-4789-abcd-ef0123456789").unwrap();
        let (shard_dir, final_path) = store.paths_for(blob_id);
        assert_eq!(shard_dir.file_name().unwrap(), "a1");
        assert_eq!(
            final_path.file_name().unwrap(),
            "a1b2c3d4e5f64789abcdef0123456789"
        );

        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"encrypted-part-1-")),
            Ok(Bytes::from_static(b"encrypted-part-2")),
        ];
        let written = store
            .write_stream(blob_id, stream::iter(chunks))
            .await
            .unwrap();
        assert_eq!(written, 33);

        // Verify no leftover .tmp files exist in the shard directory.
        let mut entries = fs::read_dir(&shard_dir).await.unwrap();
        let mut names = Vec::new();
        while let Some(entry) = entries.next_entry().await.unwrap() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
        assert_eq!(names, vec!["a1b2c3d4e5f64789abcdef0123456789"]);

        // Stream back and verify exact bytes.
        let (mut file, len) = store.open_read(blob_id).await.unwrap();
        assert_eq!(len, 33);
        let mut buf = Vec::new();
        file.read_to_end(&mut buf).await.unwrap();
        assert_eq!(buf, b"encrypted-part-1-encrypted-part-2");

        // Missing blob returns NotFound.
        let missing = store.open_read(Uuid::new_v4()).await;
        assert!(matches!(missing, Err(StorageError::NotFound)));

        let _ = fs::remove_dir_all(&tmp_root).await;
    }
}
