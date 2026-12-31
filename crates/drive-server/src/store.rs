//! Which place the server keeps the pieces in, and the way from a folder to S3 storage.
//!
//! The database says where they are. S3 settings alone move nothing: until the owner runs
//! `drive-server move-to-s3`, a server with files in its folder goes on using it.

use std::{path::Path, time::Duration};

use axum::body::Bytes;
use futures_util::{stream, TryStreamExt};
use sqlx::PgConnection;
use thiserror::Error;
use uuid::Uuid;

use crate::{
    backup::{in_use, BackupError},
    copies::one_at_a_time,
    gc::{GC_LOCK_KEY, KEEPS_PIECES},
    people,
    photo_search::MODEL_FILES,
    pieces::Pieces,
    s3::{S3Error, S3Settings},
    storage::{kind_in_use, BlobStore, StorageError, FOLDER, S3},
    tables::{Shared, Tables},
};

/// PostgreSQL advisory lock key: one at a time decides where the pieces are.
const PLACE_LOCK_KEY: i64 = 0x6f70_7364_706c;
/// The same for one move at a time. It is held for hours, so no server that starts may wait for it.
const MOVE_LOCK_KEY: i64 = 0x6f70_7364_6d76;
const MARKER_TEXT: &str = "OpsDesk Drive keeps encrypted file pieces here. Only its database knows which are in \
use, so please delete nothing in this place by hand.\n";
const AT_ONCE: usize = 8;
/// With no more than this left to do, the rest is done while the server takes no changes.
const FEW: usize = 100;
/// For a server that gets new files faster than they can be copied.
const MOST_ROUNDS: usize = 20;
const SAY_AFTER: usize = 1000;
const LOOK_EVERY: Duration = Duration::from_secs(5);

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("{0}")]
    Storage(#[from] StorageError),
    #[error("{0}")]
    S3(#[from] S3Error),
    #[error("{0}")]
    Backup(#[from] BackupError),
    #[error("{0}")]
    Refused(String),
}

fn refused<T>(why: impl Into<String>) -> Result<T, StoreError> {
    Err(StoreError::Refused(why.into()))
}

async fn store_id(conn: &mut PgConnection) -> Result<Uuid, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM public.piece_store").fetch_one(conn).await
}

/// The place that the server uses: `folder`, or S3 storage if the pieces are there. A new server with S3
/// settings starts there right away.
pub async fn open(
    tables: impl Into<Tables>,
    folder: BlobStore,
    s3: Option<S3Settings>,
) -> Result<BlobStore, StoreError> {
    let tables = tables.into();
    let mut turn = tables.begin().await?;
    one_at_a_time(&mut turn, PLACE_LOCK_KEY).await?;
    let in_folder = kind_in_use(&mut turn).await? == FOLDER;
    let Some(settings) = s3 else {
        if in_folder {
            return Ok(folder);
        }
        return refused(
            "The file pieces of this server are in S3 storage. Set S3_ENDPOINT, S3_BUCKET, S3_ACCESS_KEY and \
             S3_SECRET_KEY as they were.",
        );
    };
    if in_folder && in_use(&mut turn).await? {
        tracing::warn!(
            "S3 storage is set up, but the files of this server are still in its folder, which it goes on using. \
             To move them, run `drive-server move-to-s3`"
        );
        return Ok(folder);
    }
    let bucket = settings.bucket.clone();
    let pieces = Pieces::new(settings, store_id(&mut turn).await?, tables.clone())?;
    if in_folder {
        mark(&pieces).await?;
        sqlx::query("UPDATE public.piece_store SET kind = $1").bind(S3).execute(&mut *turn).await?;
        turn.commit().await?;
        tracing::info!(bucket, "this new server keeps its files in S3 storage");
        return Ok(folder.in_s3(pieces));
    }
    match pieces.bucket().size(&pieces.marker()).await {
        Ok(Some(_)) => {}
        Ok(None) => {
            return refused(format!(
                "The bucket {bucket} does not have the files of this server, or is not there. Is it the right one?"
            ));
        }
        // It may come back at any time, and until then the names and folders are of use.
        Err(S3Error::Away(why)) => tracing::error!(why, "the S3 storage cannot be reached right now"),
        Err(err) => return Err(err.into()),
    }
    Ok(folder.in_s3(pieces))
}

/// Shows that storing and reading works, and which bucket it is.
async fn mark(pieces: &Pieces) -> Result<(), StoreError> {
    let (bucket, marker) = (pieces.bucket(), pieces.marker());
    bucket.put(&marker, Bytes::from_static(MARKER_TEXT.as_bytes())).await?;
    if bucket.read(&marker).await? != MARKER_TEXT.as_bytes() {
        return refused("The S3 storage does not give back what was stored.");
    }
    Ok(())
}

/// Waits until the database says that the pieces are somewhere else than in `store`.
pub async fn moved_away(tables: impl Into<Tables>, store: &BlobStore) {
    let (tables, kind) = (tables.into(), store.room().kind());
    loop {
        tokio::time::sleep(LOOK_EVERY).await;
        let Ok(mut conn) = tables.acquire().await else { continue };
        if kind_in_use(&mut conn).await.is_ok_and(|now| now != kind) {
            return;
        }
    }
}

/// What a move did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Moved {
    pub pieces: usize,
    pub bytes: u64,
    /// Pieces that the folder had lost before.
    pub missing: usize,
}

/// Copies every piece that something needs from `folder` to S3 storage, and makes the server use that one. The
/// server goes on running, and only stops taking changes for the last few pieces. Each piece is read back and
/// compared. Nothing in the folder is changed, and until the end it stays the one in use. If this breaks off, it
/// goes on where it was the next time.
pub async fn move_to_s3(
    tables: impl Into<Tables>,
    folder: &BlobStore,
    settings: S3Settings,
    say: impl Fn(String),
) -> Result<Moved, StoreError> {
    let tables = tables.into();
    let mut turn = tables.begin().await?;
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock($1)")
        .bind(MOVE_LOCK_KEY)
        .fetch_one(&mut *turn)
        .await?;
    if !free {
        return refused("Another move is running.");
    }
    if kind_in_use(&mut turn).await? != FOLDER {
        return refused("The files are in S3 storage already.");
    }
    let pieces = Pieces::new(settings, store_id(&mut turn).await?, tables.clone())?;
    mark(&pieces).await?;
    let all = Moving { shared: Shared::beside(&tables), tables, folder, pieces, say };
    let mut done = Moved::default();
    all.copy_model().await?;
    for round in 1.. {
        let now = all.copy_new(&mut done).await?;
        if now <= FEW {
            break;
        }
        if round == MOST_ROUNDS {
            return refused("New files come in faster than they can be copied. Try again when less is going on.");
        }
    }
    (all.say)("Nearly done. The server takes no changes for a moment.".to_string());
    // Everything that stores or needs a piece holds this one too, and looks where the pieces are after it.
    one_at_a_time(&mut turn, GC_LOCK_KEY).await?;
    all.copy_new(&mut done).await?;
    done.missing = all.left().await?.iter().map(|(_, left)| left.len()).sum();
    sqlx::query("UPDATE public.piece_store SET kind = $1").bind(S3).execute(&mut *turn).await?;
    turn.commit().await?;
    all.shared.close().await;
    Ok(done)
}

struct Moving<'a, Say> {
    tables: Tables,
    shared: Shared,
    folder: &'a BlobStore,
    pieces: Pieces,
    say: Say,
}

type Drive = (Tables, BlobStore, Pieces);

impl<Say: Fn(String)> Moving<'_, Say> {
    /// Each drive with the pieces it needs that are not in S3 storage yet.
    async fn left(&self) -> Result<Vec<(Drive, Vec<(Uuid, i64)>)>, StoreError> {
        let mut drives = vec![(self.tables.clone(), self.folder.clone())];
        for id in people::joined(&self.tables).await? {
            let own = self.shared.tables(&people::schema(id));
            drives.push((own.clone(), self.folder.for_guest(id, own)));
        }
        let from = |table: &&str| format!("SELECT blob_id, size_bytes::int8 FROM {table}");
        let needed = KEEPS_PIECES.iter().map(from).collect::<Vec<_>>().join(" UNION ALL ");
        let mut all = Vec::new();
        for (tables, folder) in drives {
            let left: Vec<(Uuid, i64)> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "SELECT n.blob_id, MAX(n.size_bytes) FROM ({needed}) n LEFT JOIN pieces p USING (blob_id)
                 WHERE p.size_bytes IS DISTINCT FROM n.size_bytes GROUP BY n.blob_id"
            )))
            .fetch_all(&tables)
            .await?;
            let pieces = self.pieces.of(tables.clone());
            all.push(((tables, folder, pieces), left));
        }
        Ok(all)
    }

    /// How many pieces were copied. What the folder does not have is left out.
    async fn copy_new(&self, done: &mut Moved) -> Result<usize, StoreError> {
        let before = done.pieces;
        for ((_, folder, pieces), left) in self.left().await? {
            let copies = stream::iter(left.into_iter().map(Ok::<_, StoreError>)).map_ok(|(id, size)| {
                let (folder, pieces) = (&folder, &pieces);
                async move { copy(folder, pieces, id, size.unsigned_abs()).await }
            });
            let mut copies = copies.try_buffer_unordered(AT_ONCE);
            while let Some(copied) = copies.try_next().await? {
                let Some(size) = copied else { continue };
                done.pieces += 1;
                done.bytes += size;
                if done.pieces.is_multiple_of(SAY_AFTER) {
                    (self.say)(format!("{} pieces copied, {}.", done.pieces, crate::warnings::size(done.bytes)));
                }
            }
        }
        Ok(done.pieces - before)
    }

    async fn copy_model(&self) -> Result<(), StoreError> {
        for name in MODEL_FILES {
            let file = self.folder.model_dir().join(name);
            if tokio::fs::try_exists(&file).await.unwrap_or(false) {
                copy_model_file(&self.pieces, name, &file).await?;
            }
        }
        Ok(())
    }
}

async fn copy_model_file(pieces: &Pieces, name: &str, file: &Path) -> Result<(), StoreError> {
    let size = tokio::fs::metadata(file).await.map_err(StorageError::from)?.len();
    let key = pieces.key_of(&format!("photo-model/{name}"));
    if pieces.bucket().size(&key).await? != Some(size) {
        pieces.bucket().put_file(&key, file).await.map_err(StorageError::from)?;
    }
    Ok(())
}

/// Whether this server can hand out the files for the photo search.
pub async fn has_photo_model(store: &BlobStore) -> Result<bool, StoreError> {
    for name in MODEL_FILES {
        let there = match store.s3() {
            Some(pieces) => pieces.bucket().size(&pieces.key_of(&format!("photo-model/{name}"))).await?.is_some(),
            None => store.model_dir().join(name).is_file(),
        };
        if !there {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Puts the files for the photo search from `dir` into the S3 storage of a server that uses it. For a server
/// that never had a data folder. All of them have to be there.
pub async fn add_photo_model(store: &BlobStore, dir: &Path) -> Result<(), StoreError> {
    let Some(pieces) = store.s3() else {
        return refused("The files of this server are in its data folder. Copy them to photo-model in it.");
    };
    if let Some(name) = MODEL_FILES.iter().find(|name| !dir.join(name).is_file()) {
        return refused(format!("{name} is not in {}.", dir.display()));
    }
    for name in MODEL_FILES {
        copy_model_file(pieces, name, &dir.join(name)).await?;
    }
    Ok(())
}

async fn copy(folder: &BlobStore, pieces: &Pieces, id: Uuid, size: u64) -> Result<Option<u64>, StoreError> {
    let Some(data) = folder.read(id, size).await? else { return Ok(None) };
    let object = pieces.store(data.clone()).await?;
    if pieces.read_object(object.name).await? != data {
        return refused("The S3 storage gave back something else than was stored. Nothing was changed.");
    }
    pieces.set(id, object).await?;
    Ok(Some(size))
}
