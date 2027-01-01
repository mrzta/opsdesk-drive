use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use axum::body::Bytes;
use futures_util::{stream::BoxStream, Stream, StreamExt};
use sqlx::PgConnection;
use thiserror::Error;
use tokio::{fs, io::AsyncWriteExt};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    backup::Place,
    pieces::{Object, Pieces},
    s3::S3Error,
    tables::Tables,
};

/// How much of a file is read at a time.
const READ_AT_ONCE: usize = 64 * 1024;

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

    /// The pieces were moved to S3 storage, and this server was not told yet.
    #[error("the file pieces are not in this folder any more")]
    Moved,

    /// It is worth trying again.
    #[error("{0}")]
    Away(String),

    #[error("{0}")]
    S3(String),

    #[error("stream read error: {0}")]
    Stream(String),

    #[error("filesystem I/O error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
}

impl From<S3Error> for StorageError {
    fn from(err: S3Error) -> Self {
        match err {
            S3Error::NotFound => Self::NotFound,
            S3Error::Away(_) => Self::Away(err.to_string()),
            S3Error::Refused(_) => Self::S3(err.to_string()),
        }
    }
}

/// The admin's drive is counted under this id, those of the others under theirs.
pub(crate) const ADMIN: Uuid = Uuid::nil();

/// How much a drive holds, and how much it may hold. That is in the database and nowhere else, as all
/// copies of the server have to count together.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Room {
    /// Nobody counts without one, as for a store that is not part of a server.
    drive: Option<Uuid>,
    /// Where this server keeps the pieces.
    in_s3: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Size {
    pub used: u64,
    /// In the other drives that count for the same person: their own, and the folders that they share.
    pub beside: u64,
    pub limit: Option<u64>,
}

impl Room {
    /// Makes room for something, in the transaction that stores it: the room comes back by itself if that
    /// does not work out.
    async fn take(self, conn: &mut PgConnection, size: u64) -> Result<(), StorageError> {
        let Some(drive) = self.drive else { return Ok(()) };
        // One statement, so that two uploads at once cannot both take the last of it.
        let taken = sqlx::query(
            r#"
            WITH who AS (
                -- What is in a shared folder counts for its owner.
                SELECT COALESCE((SELECT owner FROM public.people WHERE id = $1), $1) AS id
            ), most AS (
                SELECT COALESCE(person.limit_bytes - (
                    SELECT COALESCE(SUM(other.used_bytes), 0) FROM public.drive_sizes other
                    WHERE other.id <> $1 AND (
                        other.id = person.id OR other.id IN (SELECT id FROM public.people WHERE owner = person.id)
                    )
                ), $3)::BIGINT AS bytes
                FROM who LEFT JOIN public.people person ON person.id = who.id
            )
            INSERT INTO public.drive_sizes AS size (id, used_bytes)
            SELECT $1, $2 FROM most
            WHERE $2 <= bytes AND $4 = (SELECT kind FROM public.piece_store)
            ON CONFLICT (id) DO UPDATE SET used_bytes = size.used_bytes + $2
            WHERE size.used_bytes + $2 <= (SELECT bytes FROM most)
            "#,
        )
        .bind(drive)
        .bind(whole(size))
        .bind(i64::MAX)
        .bind(self.kind())
        .execute(&mut *conn)
        .await?;
        if taken.rows_affected() > 0 {
            return Ok(());
        }
        // Nothing may go to a place that the server does not read from any more.
        let kind = kind_in_use(conn).await?;
        Err(if kind == self.kind() { StorageError::NoRoom } else { StorageError::Moved })
    }

    pub(crate) fn kind(self) -> &'static str {
        if self.in_s3 { S3 } else { FOLDER }
    }

    async fn give_back(self, conn: &mut PgConnection, size: u64) -> Result<(), StorageError> {
        sqlx::query("UPDATE public.drive_sizes SET used_bytes = GREATEST(used_bytes - $2, 0) WHERE id = $1")
            .bind(self.drive)
            .bind(whole(size))
            .execute(conn)
            .await?;
        Ok(())
    }

    /// Before details of this size go into the database. They may be far more than the files that fit into
    /// the limit need, but nobody may fill the disk of the database, which is that of everybody.
    pub(crate) async fn take_details(self, pool: &Tables, size: usize) -> Result<(), StorageError> {
        let Some(drive) = self.drive else { return Ok(()) };
        let taken = sqlx::query(
            r#"
            INSERT INTO public.drive_sizes AS size (id, details_bytes)
            -- Not worth waiting for the disk: what a power cut takes away is counted again.
            SELECT $1, $2 FROM set_config('synchronous_commit', 'off', TRUE)
            ON CONFLICT (id) DO UPDATE SET details_bytes = size.details_bytes + $2
            WHERE size.details_bytes + $2 <=
                COALESCE((
                    SELECT person.limit_bytes / 10 + $3 FROM public.people person WHERE person.id =
                        COALESCE((SELECT owner FROM public.people WHERE id = $1), $1)
                ), $4)
            "#,
        )
        .bind(drive)
        .bind(whole(size as u64))
        .bind(MOST_DETAILS)
        .bind(i64::MAX)
        .execute(pool)
        .await?;
        if taken.rows_affected() == 0 { Err(StorageError::NoRoom) } else { Ok(()) }
    }

    pub(crate) async fn look(self, pool: &Tables) -> Result<Size, sqlx::Error> {
        let Some(drive) = self.drive else { return Ok(Size::default()) };
        let (used, beside, limit): (Option<i64>, i64, Option<i64>) = sqlx::query_as(
            r#"
            WITH who AS (SELECT COALESCE((SELECT owner FROM public.people WHERE id = $1), $1) AS id)
            SELECT (SELECT used_bytes FROM public.drive_sizes WHERE id = $1),
                   (SELECT COALESCE(SUM(other.used_bytes), 0)::BIGINT FROM public.drive_sizes other
                    WHERE other.id <> $1 AND (
                        other.id = who.id OR other.id IN (SELECT id FROM public.people WHERE owner = who.id)
                    )),
                   (SELECT limit_bytes FROM public.people WHERE id = who.id)
            FROM who
            "#,
        )
        .bind(drive)
        .fetch_one(pool)
        .await?;
        Ok(Size {
            used: used.unwrap_or_default().unsigned_abs(),
            beside: beside.unsigned_abs(),
            limit: limit.map(i64::unsigned_abs),
        })
    }

    /// Writes down what was `found`, by looking at everything that is there. What came in since there were
    /// `before` bytes may count twice until the next time, but is never forgotten.
    pub(crate) async fn measured(
        self,
        pool: &Tables,
        before: u64,
        found: u64,
        details: u64,
    ) -> Result<(), sqlx::Error> {
        let Some(drive) = self.drive else { return Ok(()) };
        sqlx::query(
            r#"
            INSERT INTO public.drive_sizes AS size (id, used_bytes, details_bytes) VALUES ($1, $3, $4)
            ON CONFLICT (id) DO UPDATE SET
                used_bytes = $3 + GREATEST(size.used_bytes - $2, 0),
                details_bytes = $4
            "#,
        )
        .bind(drive)
        .bind(whole(before))
        .bind(whole(found))
        .bind(whole(details))
        .execute(pool)
        .await?;
        Ok(())
    }
}

pub(crate) const FOLDER: &str = "folder";
pub(crate) const S3: &str = "s3";

/// Where the database says that the pieces are.
pub(crate) async fn kind_in_use(conn: &mut PgConnection) -> Result<String, sqlx::Error> {
    sqlx::query_scalar("SELECT kind FROM public.piece_store").fetch_one(conn).await
}

/// What somebody with a limit may have in details, on top of a tenth of the limit.
const MOST_DETAILS: i64 = 256 * 1024 * 1024;

fn whole(bytes: u64) -> i64 {
    i64::try_from(bytes).unwrap_or(i64::MAX)
}

/// Outcome returned by [`BlobStore::put`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PutOutcome {
    pub size_bytes: u64,
    pub existed_before: bool,
}

/// The contents of a blob, part by part.
pub type Contents = BoxStream<'static, std::io::Result<Bytes>>;

/// Bytes that are saved but not a blob yet. Dropping it removes them.
#[derive(Debug)]
pub struct Staged(Saved);

#[derive(Debug)]
enum Saved {
    File(TmpFile),
    Object(Object),
}

#[derive(Debug)]
struct TmpFile {
    path: PathBuf,
    size_bytes: u64,
}

impl Staged {
    pub fn size_bytes(&self) -> u64 {
        match &self.0 {
            Saved::File(file) => file.size_bytes,
            Saved::Object(object) => object.size,
        }
    }
}

impl Drop for TmpFile {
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

/// Where the encrypted pieces of one drive are: in a folder, or in S3 storage, see [`crate::pieces`].
///
/// - Final path: `<DATA_DIR>/blobs/<first-2-hex>/<32-char-hex-uuid>`
/// - Staging path: `<DATA_DIR>/blobs/tmp/<uuid>.tmp` (flushed, synced, then linked into place)
#[derive(Debug, Clone)]
pub struct BlobStore {
    blobs_dir: PathBuf,
    tmp_dir: PathBuf,
    max_blob_bytes: u64,
    backups: Option<Place>,
    /// The files with which the apps find photos by what they show, the same for everybody.
    model_dir: PathBuf,
    room: Room,
    /// Instead of the folder.
    s3: Option<Pieces>,
}

impl BlobStore {
    /// The store of the admin, who has no limit.
    pub(crate) fn for_admin(mut self) -> Self {
        self.room.drive = Some(ADMIN);
        self
    }

    /// The store of somebody whom the admin let in, beside that of the admin.
    pub(crate) fn for_guest(&self, id: Uuid, tables: Tables) -> Self {
        let blobs_dir = crate::people::folder(&self.data_dir(), id).join("blobs");
        Self {
            tmp_dir: blobs_dir.join("tmp"),
            blobs_dir,
            max_blob_bytes: self.max_blob_bytes,
            backups: self.backups.as_ref().map(|place| place.of_person(id)),
            model_dir: self.model_dir.clone(),
            room: Room { drive: Some(id), ..self.room },
            s3: self.s3.as_ref().map(|pieces| pieces.of(tables)),
        }
    }

    /// The same drive in S3 storage.
    pub(crate) fn in_s3(self, pieces: Pieces) -> Self {
        Self { room: Room { in_s3: true, ..self.room }, s3: Some(pieces), ..self }
    }

    pub(crate) fn s3(&self) -> Option<&Pieces> {
        self.s3.as_ref()
    }

    pub(crate) fn data_dir(&self) -> PathBuf {
        self.blobs_dir.parent().map(Path::to_path_buf).unwrap_or_default()
    }

    pub(crate) fn is_guest(&self) -> bool {
        self.room.drive.is_some_and(|drive| drive != ADMIN)
    }

    pub(crate) fn room(&self) -> Room {
        self.room
    }

    pub(crate) fn model_dir(&self) -> &Path {
        &self.model_dir
    }

    /// Look how much there is, which can take minutes in a folder. What is still on its way in does not
    /// count yet.
    pub(crate) async fn size(&self) -> Result<u64, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.size().await;
        }
        let (dir, on_its_way) = (self.blobs_dir.clone(), self.tmp_dir.clone());
        run_blocking(move || folder_size(&dir, &on_its_way)).await
    }

    /// Where copies of the blobs go, to tell people when the last one was made.
    pub fn with_backups(mut self, place: Option<Place>) -> Self {
        self.backups = place;
        self
    }

    pub(crate) fn backups(&self) -> Option<&Place> {
        self.backups.as_ref()
    }

    /// The folder on disk that holds the blobs, unless they are in S3 storage.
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
            backups: None,
            model_dir,
            room: Room::default(),
            s3: None,
        }
    }

    /// Ensure `<data_dir>/blobs` and `<data_dir>/blobs/tmp` exist on disk.
    pub async fn init(&self) -> Result<(), StorageError> {
        if self.s3.is_some() {
            return Ok(());
        }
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

    /// Save encrypted bytes, to `<DATA_DIR>/blobs/tmp/<uuid>.tmp` or in S3 storage, enforcing
    /// `max_blob_bytes`. [`BlobStore::place`] makes them a blob.
    pub async fn stage<S, E>(&self, mut stream: S) -> Result<Staged, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        if let Some(pieces) = &self.s3 {
            return Ok(Staged(Saved::Object(pieces.stage(stream, self.max_blob_bytes).await?)));
        }
        fs::create_dir_all(&self.tmp_dir).await?;
        let mut staged = TmpFile {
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
        Ok(Staged(Saved::File(staged)))
    }

    /// Save a blob of another drive on this server a second time.
    pub(crate) async fn stage_from(&self, other: &Self, blob_id: Uuid) -> Result<Staged, StorageError> {
        if self.s3.is_none() && other.s3.is_none() {
            let (from, path) = (other.paths_for(blob_id).1, self.tmp_dir.join(format!("{}.tmp", Uuid::new_v4().simple())));
            let linked = run_blocking(move || {
                // Blobs never change, so both can be the same place on the disk. It takes no time and no space.
                if std::fs::hard_link(&from, &path).is_err() {
                    return Ok(None);
                }
                let staged = TmpFile { path, size_bytes: std::fs::metadata(&from)?.len() };
                // A full garbage collection grace period, as if it had just come.
                std::fs::File::options().read(true).write(cfg!(windows)).open(&staged.path)?.set_modified(std::time::SystemTime::now())?;
                Ok(Some(staged))
            })
            .await?;
            if let Some(staged) = linked {
                return Ok(Staged(Saved::File(staged)));
            }
        }
        // Not every filesystem has hard links.
        self.stage(other.get(blob_id).await?.0).await
    }

    /// Give staged bytes their final name, never replacing a blob that is already there. They count for the
    /// limit of the drive once the transaction of `conn` commits.
    ///
    /// A blob of the same size counts as this one: a repeated upload of the same chunk is sealed
    /// anew, under the same key, so either copy will do. The one that is kept gets a full garbage
    /// collection grace period again.
    ///
    /// [`BlobStore::exists`] tells whether one that something refers to has got lost.
    pub async fn place(
        &self,
        conn: &mut PgConnection,
        staged: Staged,
        blob_id: Uuid,
    ) -> Result<PutOutcome, StorageError> {
        let size_bytes = staged.size_bytes();
        // Before it is there, so that nobody can store more than they may by breaking off.
        self.room.take(conn, size_bytes).await?;
        let outcome = match (staged.0, &self.s3) {
            (Saved::Object(object), Some(pieces)) => pieces.place(conn, object, blob_id).await?,
            (Saved::File(file), None) => self.name(file, blob_id).await?,
            _ => return Err(StorageError::Moved),
        };
        if outcome.existed_before {
            self.room.give_back(conn, size_bytes).await?;
        }
        Ok(outcome)
    }

    async fn name(&self, staged: TmpFile, blob_id: Uuid) -> Result<PutOutcome, StorageError> {
        let (shard_dir, final_path) = self.paths_for(blob_id);
        let size_bytes = staged.size_bytes;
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
        .await?;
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
        if self.s3.is_some() {
            return Ok(());
        }
        // Windows cannot open folders this way.
        #[cfg(unix)]
        for dir in [&self.paths_for(blob_id).0, &self.blobs_dir] {
            fs::File::open(dir).await?.sync_all().await?;
        }
        #[cfg(not(unix))]
        let _ = blob_id;
        Ok(())
    }

    /// [`BlobStore::stage`], [`BlobStore::place`] and [`BlobStore::sync_name`] in one, for a folder that is
    /// not part of a server: it counts for nobody's limit.
    pub async fn put<S, E>(&self, blob_id: Uuid, stream: S) -> Result<PutOutcome, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let Saved::File(staged) = self.stage(stream).await?.0 else { return Err(StorageError::Moved) };
        let outcome = self.name(staged, blob_id).await?;
        self.sync_name(blob_id).await?;
        Ok(outcome)
    }

    /// Open a blob, returning its contents and how long they are.
    pub async fn get(&self, blob_id: Uuid) -> Result<(Contents, u64), StorageError> {
        if let Some(pieces) = &self.s3 {
            let (size, data) = pieces.get(blob_id).await?;
            return Ok((data.boxed(), size));
        }
        let (_, final_path) = self.paths_for(blob_id);
        let file = fs::File::open(&final_path).await.map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::NotFound
            } else {
                StorageError::Io(e)
            }
        })?;
        let meta = file.metadata().await?;
        Ok((ReaderStream::with_capacity(file, READ_AT_ONCE).boxed(), meta.len()))
    }

    /// All of a blob, or `None` if it is not there with this size.
    pub(crate) async fn read(&self, blob_id: Uuid, size: u64) -> Result<Option<Bytes>, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.read(blob_id, size).await;
        }
        match fs::read(self.paths_for(blob_id).1).await {
            Ok(data) => Ok(Some(Bytes::from(data)).filter(|data| data.len() as u64 == size)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    // What takes a connection of the caller uses that one, as nobody may wait for a second one while they
    // have one.

    /// Look where the blob is, returning `Ok(Some(size_bytes))` or `Ok(None)`.
    pub async fn exists(&self, conn: &mut PgConnection, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.exists(conn, blob_id).await;
        }
        let (_, final_path) = self.paths_for(blob_id);
        match fs::metadata(&final_path).await {
            Ok(meta) => Ok(Some(meta.len())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(StorageError::Io(e)),
        }
    }

    /// The size of a blob. Also resets how old it is, so a resumed upload that skips
    /// this chunk gets a full garbage-collection grace period to commit it.
    pub async fn touch(&self, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.touch(blob_id).await;
        }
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

    /// Compare `(blob_id, expected_size)` pairs with what is stored, before something refers to them. The
    /// caller holds [`crate::gc::GC_LOCK_KEY`], so that none of them goes in between, and that the answer is
    /// still about the right place: what refers to a piece in a folder that everything has just been moved out
    /// of would be lost.
    pub async fn check_blobs(
        &self,
        conn: &mut PgConnection,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<BlobCheck, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.check(conn, &expected).await;
        }
        if kind_in_use(conn).await? != self.room.kind() {
            return Err(StorageError::Moved);
        }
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

    /// Which of the `(blob_id, expected_size)` pairs are missing or have another size, by looking at each one.
    pub async fn unusable_blobs(
        &self,
        conn: &mut PgConnection,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<HashSet<Uuid>, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.unusable(conn, expected).await;
        }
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

    /// Which of the `(blob_id, expected_size)` pairs still have to be stored. Unlike [`Self::unusable_blobs`],
    /// this takes the word of the database for what is in S3 storage.
    pub(crate) async fn not_noted(
        &self,
        conn: &mut PgConnection,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<HashSet<Uuid>, StorageError> {
        match &self.s3 {
            Some(pieces) => pieces.not_noted(conn, expected).await,
            None => self.unusable_blobs(conn, expected).await,
        }
    }

    /// Delete a blob. Returns `Ok(true)` if removed or `Ok(false)` if absent.
    pub async fn delete(&self, conn: &mut PgConnection, blob_id: Uuid) -> Result<bool, StorageError> {
        if let Some(pieces) = &self.s3 {
            return pieces.delete(conn, blob_id).await;
        }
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

fn folder_size(dir: &Path, but_not: &Path) -> std::io::Result<u64> {
    let entries = match std::fs::read_dir(dir) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(0),
        entries => entries?,
    };
    let mut sum = 0;
    for entry in entries {
        let entry = entry?;
        match entry.metadata() {
            Ok(meta) if meta.is_dir() && entry.path() == but_not => {}
            Ok(meta) if meta.is_dir() => sum += folder_size(&entry.path(), but_not)?,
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
    use sqlx::PgPool;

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
        assert_eq!(store.touch(blob_id).await.unwrap(), None);

        // Streamed write
        let chunks: Vec<Result<Bytes, std::io::Error>> = vec![
            Ok(Bytes::from_static(b"chunk-alpha-")),
            Ok(Bytes::from_static(b"chunk-beta")),
        ];
        let outcome = store.put(blob_id, stream::iter(chunks)).await.unwrap();
        assert_eq!(outcome.size_bytes, 22);
        assert!(!outcome.existed_before);
        assert_eq!(store.touch(blob_id).await.unwrap(), Some(22));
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
        let (contents, len) = store.get(blob_id).await.unwrap();
        assert_eq!(len, 22);
        let parts: Vec<Bytes> = contents.map(Result::unwrap).collect().await;
        assert_eq!(parts.concat(), b"chunk-alpha-chunk-beta");
        assert_eq!(store.read(blob_id, 22).await.unwrap().unwrap(), "chunk-alpha-chunk-beta");
        assert_eq!(store.read(blob_id, 21).await.unwrap(), None);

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

        fs::remove_file(final_path).await.unwrap();
        assert!(matches!(
            store.get(blob_id).await,
            Err(StorageError::NotFound)
        ));

        let _ = fs::remove_dir_all(&tmp_root).await;
    }

    /// Needs PostgreSQL, see the tests of the server.
    #[sqlx::test]
    #[ignore]
    async fn nobody_gets_more_room_than_their_limit(pool: PgPool) {
        let pool = Tables::from(pool);
        let (id, free) = (Uuid::new_v4(), Uuid::new_v4());
        for (id, limit) in [(id, Some(1000i64)), (free, None)] {
            sqlx::query("INSERT INTO people (id, encrypted_label, limit_bytes) VALUES ($1, 'x', $2)")
                .bind(id).bind(limit).execute(&pool).await.unwrap();
        }
        let room = Room { drive: Some(id), in_s3: false };
        // Forty at once, of which only ten fit.
        let tries = (0..40).map(|_| async {
            let mut tx = pool.begin().await.unwrap();
            let taken = room.take(&mut tx, 100).await.is_ok();
            tx.commit().await.unwrap();
            taken
        });
        let taken = futures_util::future::join_all(tries).await.into_iter().filter(|taken| *taken).count();
        assert_eq!((taken, room.look(&pool).await.unwrap()), (10, Size { used: 1000, limit: Some(1000), beside: 0 }));

        // What was not stored after all does not count.
        let mut conn = pool.acquire().await.unwrap();
        room.give_back(&mut conn, 300).await.unwrap();
        let mut tx = pool.begin().await.unwrap();
        room.take(&mut tx, 300).await.unwrap();
        tx.rollback().await.unwrap();
        assert_eq!(room.look(&pool).await.unwrap().used, 700);
        assert!(matches!(room.take(&mut conn, 301).await, Err(StorageError::NoRoom)));

        // Nothing fits into nothing, not even as the first.
        sqlx::query("UPDATE people SET limit_bytes = 0 WHERE id = $1").bind(id).execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM drive_sizes").execute(&pool).await.unwrap();
        assert!(matches!(room.take(&mut conn, 1).await, Err(StorageError::NoRoom)));
        sqlx::query("UPDATE people SET limit_bytes = 1000 WHERE id = $1").bind(id).execute(&pool).await.unwrap();

        // Details have a limit where files have one.
        let most = MOST_DETAILS as usize + 100;
        room.take_details(&pool, most).await.unwrap();
        assert!(matches!(room.take_details(&pool, 1).await, Err(StorageError::NoRoom)));
        // Counted again after something was deleted. What came in meanwhile stays.
        room.take(&mut conn, 50).await.unwrap();
        room.measured(&pool, 0, 400, 0).await.unwrap();
        room.take_details(&pool, 1).await.unwrap();
        assert_eq!(room.look(&pool).await.unwrap().used, 450);

        for id in [free, ADMIN] {
            let room = Room { drive: Some(id), in_s3: false };
            room.take(&mut conn, u64::MAX / 4).await.unwrap();
            room.take_details(&pool, most * 2).await.unwrap();
            assert_eq!(room.look(&pool).await.unwrap(), Size { used: u64::MAX / 4, limit: None, beside: 0 });
        }
    }
}
