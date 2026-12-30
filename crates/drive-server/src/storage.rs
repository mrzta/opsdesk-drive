use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
};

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

    #[error("a different blob is already stored under this id")]
    AlreadyStored,

    #[error("the space for this person is used up")]
    NoRoom,

    #[error("stream read error: {0}")]
    Stream(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// How much a drive holds, and how much it may hold.
#[derive(Debug)]
pub(crate) struct Room {
    /// `u64::MAX` for no limit.
    limit: AtomicU64,
    used: AtomicU64,
    /// Of the names and other details, which are in the database.
    details: AtomicU64,
}

impl Default for Room {
    fn default() -> Self {
        Self { limit: AtomicU64::new(u64::MAX), used: AtomicU64::new(0), details: AtomicU64::new(0) }
    }
}

impl Room {
    pub(crate) fn set_limit(&self, limit: Option<u64>) {
        self.limit.store(limit.unwrap_or(u64::MAX), Relaxed);
    }

    pub(crate) fn limit(&self) -> Option<u64> {
        Some(self.limit.load(Relaxed)).filter(|limit| *limit != u64::MAX)
    }

    pub(crate) fn used(&self) -> u64 {
        self.used.load(Relaxed)
    }

    /// Far more than the details of the files that fit into the limit need. Nobody may fill the disk of the
    /// database, which is that of everybody.
    fn most_details(&self) -> u64 {
        self.limit().map_or(u64::MAX, |limit| (limit / 10).saturating_add(256 * 1024 * 1024))
    }

    pub(crate) fn set_details(&self, size: u64) {
        self.details.store(size, Relaxed);
    }

    /// Before details of this size go into the database.
    pub(crate) fn take_details(&self, size: usize) -> Result<(), StorageError> {
        let before = self.details.fetch_add(size as u64, Relaxed);
        if before.saturating_add(size as u64) <= self.most_details() {
            return Ok(());
        }
        self.details.fetch_sub(size as u64, Relaxed);
        Err(StorageError::NoRoom)
    }

    fn take(&self, size: u64) -> bool {
        self.used
            .try_update(Relaxed, Relaxed, |used| {
                used.checked_add(size).filter(|total| *total <= self.limit.load(Relaxed))
            })
            .is_ok()
    }

    fn give_back(&self, size: u64) {
        let _ = self.used.try_update(Relaxed, Relaxed, |used| Some(used.saturating_sub(size)));
    }
}

/// Outcome returned by [`BlobStore::put`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutOutcome {
    pub size_bytes: u64,
    pub existed_before: bool,
}

/// Bytes that are saved but not a blob yet. Dropping it removes them.
#[derive(Debug)]
pub struct Staged {
    path: PathBuf,
    size_bytes: u64,
}

impl Staged {
    pub fn size_bytes(&self) -> u64 {
        self.size_bytes
    }
}

impl Drop for Staged {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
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
/// - Staging path: `<DATA_DIR>/blobs/tmp/<uuid>.tmp` (flushed, synced, then linked into place)
#[derive(Debug, Clone)]
pub struct BlobStore {
    blobs_dir: PathBuf,
    tmp_dir: PathBuf,
    max_blob_bytes: u64,
    backup_dir: Option<PathBuf>,
    /// The files with which the apps find photos by what they show, the same for everybody.
    model_dir: PathBuf,
    room: Arc<Room>,
    /// Of somebody whom the admin let in, not of the admin.
    guest: bool,
}

impl BlobStore {
    /// The store of somebody whom the admin let in. `shared` is the data folder of the server.
    pub(crate) fn for_guest(mut self, shared: &Path) -> Self {
        self.model_dir = shared.join("photo-model");
        self.guest = true;
        self
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.guest
    }

    pub(crate) fn room(&self) -> &Room {
        &self.room
    }

    pub(crate) fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// Look on the disk how much there is, after something was deleted.
    pub(crate) async fn measure(&self) -> Result<u64, StorageError> {
        let dir = self.blobs_dir.clone();
        let before = self.room.used();
        let found = run_blocking(move || folder_size(&dir)).await?;
        // What came in meanwhile may count twice until the next time, but is never forgotten.
        let used = found + self.room.used().saturating_sub(before);
        self.room.used.store(used, Relaxed);
        Ok(used)
    }

    /// Where copies of the blobs go, to tell people when the last one was made.
    pub fn with_backups(mut self, dir: Option<PathBuf>) -> Self {
        self.backup_dir = dir;
        self
    }

    pub(crate) fn backup_dir(&self) -> Option<&Path> {
        self.backup_dir.as_deref()
    }

    /// The folder on disk that holds the blobs.
    pub(crate) fn dir(&self) -> &Path {
        &self.blobs_dir
    }

    /// Create a [`BlobStore`] rooted at `<data_dir>/blobs` with a per-blob size limit.
    pub fn new(data_dir: impl AsRef<Path>, max_blob_bytes: u64) -> Self {
        let model_dir = data_dir.as_ref().join("photo-model");
        let blobs_dir = data_dir.as_ref().join("blobs");
        let tmp_dir = blobs_dir.join("tmp");
        Self {
            blobs_dir,
            tmp_dir,
            max_blob_bytes,
            backup_dir: None,
            model_dir,
            room: Arc::default(),
            guest: false,
        }
    }

    pub(crate) fn blobs_dir(&self) -> &Path {
        &self.blobs_dir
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

    /// Stream encrypted bytes to `<DATA_DIR>/blobs/tmp/<uuid>.tmp`, enforcing `max_blob_bytes`, and
    /// save them. [`BlobStore::place`] makes them a blob.
    pub async fn stage<S, E>(&self, mut stream: S) -> Result<Staged, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        fs::create_dir_all(&self.tmp_dir).await?;
        let mut staged = Staged {
            path: self.tmp_dir.join(format!("{}.tmp", Uuid::new_v4().simple())),
            size_bytes: 0,
        };
        let mut file = fs::File::create(&staged.path).await?;
        while let Some(chunk) = stream.next().await {
            let bytes = chunk.map_err(|e| StorageError::Stream(e.to_string()))?;
            staged.size_bytes = staged.size_bytes.saturating_add(bytes.len() as u64);
            if staged.size_bytes > self.max_blob_bytes {
                return Err(StorageError::PayloadTooLarge {
                    max_bytes: self.max_blob_bytes,
                });
            }
            file.write_all(&bytes).await?;
        }
        file.flush().await?;
        file.sync_data().await?;
        Ok(staged)
    }

    /// Give staged bytes their final name, never replacing a blob that is already there.
    ///
    /// A blob of the same size counts as this one: a repeated upload of the same chunk is sealed
    /// anew, under the same key, so either copy will do. The one that is kept gets a full garbage
    /// collection grace period again.
    ///
    /// [`BlobStore::exists`] tells whether one that something refers to has got lost.
    pub async fn place(&self, staged: Staged, blob_id: Uuid) -> Result<PutOutcome, StorageError> {
        let (shard_dir, final_path) = self.paths_for(blob_id);
        let size_bytes = staged.size_bytes;
        if !self.room.take(size_bytes) {
            return Err(StorageError::NoRoom);
        }
        let placed = run_blocking(move || {
            std::fs::create_dir_all(&shard_dir)?;
            // Fails if the name is taken, unlike a rename.
            match std::fs::hard_link(&staged.path, &final_path) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists && !final_path.exists() => {
                    // Not every filesystem has hard links.
                    std::fs::rename(&staged.path, &final_path).map(|()| true)
                }
                Err(_) => Ok(false),
                Ok(()) => Ok(true),
            }
        })
        .await;
        if !matches!(placed, Ok(true)) {
            self.room.give_back(size_bytes);
        }
        let placed = placed?;
        if !placed && self.touch(blob_id).await? != Some(size_bytes) {
            return Err(StorageError::AlreadyStored);
        }
        Ok(PutOutcome {
            size_bytes,
            existed_before: !placed,
        })
    }

    /// Make sure that the name of a new blob survives a power cut.
    pub async fn sync_name(&self, blob_id: Uuid) -> Result<(), StorageError> {
        // Windows cannot open folders this way.
        #[cfg(unix)]
        for dir in [&self.paths_for(blob_id).0, &self.blobs_dir] {
            fs::File::open(dir).await?.sync_all().await?;
        }
        #[cfg(not(unix))]
        let _ = blob_id;
        Ok(())
    }

    /// [`BlobStore::stage`], [`BlobStore::place`] and [`BlobStore::sync_name`] in one, for an id
    /// that nothing else can know yet.
    pub async fn put<S, E>(&self, blob_id: Uuid, stream: S) -> Result<PutOutcome, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let staged = self.stage(stream).await?;
        let outcome = self.place(staged, blob_id).await?;
        self.sync_name(blob_id).await?;
        Ok(outcome)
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
            // Windows only changes the time of a file that is open for writing.
            let mut options = std::fs::File::options();
            options.read(true).write(cfg!(windows));
            let file = match options.open(&final_path) {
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

    /// Which of the `(blob_id, expected_size)` pairs are missing on disk or have another size.
    pub async fn unusable_blobs(
        &self,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<HashSet<Uuid>, StorageError> {
        let store = self.clone();
        run_blocking(move || {
            let mut unusable = HashSet::new();
            for (blob_id, size_bytes) in expected {
                match std::fs::metadata(store.paths_for(blob_id).1) {
                    Ok(meta) if i64::try_from(meta.len()) == Ok(size_bytes) => {}
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
                    _ => drop(unusable.insert(blob_id)),
                }
            }
            Ok(unusable)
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

pub(crate) async fn run_blocking<T, F>(work: F) -> Result<T, StorageError>
where
    T: Send + 'static,
    F: FnOnce() -> std::io::Result<T> + Send + 'static,
{
    let result = tokio::task::spawn_blocking(work)
        .await
        .map_err(std::io::Error::other)?;
    Ok(result?)
}

fn folder_size(dir: &Path) -> std::io::Result<u64> {
    let entries = match std::fs::read_dir(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        entries => entries?,
    };
    let mut sum = 0;
    for entry in entries {
        let entry = entry?;
        match entry.metadata() {
            Ok(meta) if meta.is_dir() => sum += folder_size(&entry.path())?,
            Ok(meta) => sum += meta.len(),
            // Gone in the meantime.
            Err(_) => {}
        }
    }
    Ok(sum)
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

        // What is stored stays, whatever else arrives under its name.
        let other = |text: &'static str| stream::iter([Ok::<_, std::io::Error>(Bytes::from(text))]);
        assert!(store.put(blob_id, other("CHUNK-ALPHA-CHUNK-BETA")).await.unwrap().existed_before);
        let refused = store.put(blob_id, other("shorter")).await;
        assert!(matches!(refused, Err(StorageError::AlreadyStored)));
        assert_eq!(std::fs::read_dir(tmp_root.join("blobs/tmp")).unwrap().count(), 0);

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

    #[test]
    fn details_have_a_limit_where_files_have_one() {
        let room = Room::default();
        assert!(room.take_details(usize::MAX / 2).is_ok());
        let room = Room::default();
        room.set_limit(Some(1000));
        let most = 256 * 1024 * 1024 + 100;
        assert!(room.take_details(most).is_ok());
        assert!(matches!(room.take_details(1), Err(StorageError::NoRoom)));
        // Counted again after something was deleted.
        room.set_details(0);
        assert!(room.take_details(1).is_ok());
        assert_eq!(room.used(), 0);
    }
}
