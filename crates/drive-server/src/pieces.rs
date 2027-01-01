//! The pieces of one drive in S3 storage.
//!
//! The database says which pieces there are and under which name. An object is stored first, and counts only
//! once its row is there. When a piece goes, its row goes first and the object days later, so that a database
//! that is a few seconds behind, as after another one took its place, still finds everything. Until an object
//! belongs to a piece, and from when it does not any more, it is among the leftovers.

use std::{collections::HashSet, sync::Arc, time::Duration};

use axum::body::Bytes;
use futures_util::{stream, Stream, StreamExt, TryStreamExt};
use sqlx::{PgConnection, PgExecutor};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    s3::{Bucket, S3Error, S3Settings},
    storage::{BlobCheck, PutOutcome, StorageError},
    tables::Tables,
};

/// How long an object stays that belongs to no piece.
const KEEP_LEFTOVERS: Duration = Duration::from_secs(2 * 24 * 60 * 60);
/// Nobody may still turn a leftover into a piece after this, long before it is deleted.
const PLACE_WITHIN: Duration = Duration::from_secs(24 * 60 * 60);
/// Uploads that are in memory at the same time, of at most 2 MiB each. The others wait.
const UPLOADS_AT_ONCE: usize = 128;
const AT_ONCE: usize = 16;
const DELETED_IN_ONE_GO: i64 = 1000;

#[derive(Debug, Clone)]
pub(crate) struct Pieces {
    bucket: Arc<Bucket>,
    /// In front of every name, see `piece_store`.
    store: Uuid,
    pool: Tables,
    uploads: Arc<Semaphore>,
}

/// An object that is not a piece yet.
#[derive(Debug)]
pub(crate) struct Object {
    pub(crate) name: Uuid,
    pub(crate) size: u64,
}

fn signed(size: u64) -> i64 {
    i64::try_from(size).unwrap_or(i64::MAX)
}

impl Pieces {
    pub(crate) fn new(settings: S3Settings, store: Uuid, pool: Tables) -> Result<Self, S3Error> {
        let uploads = Arc::new(Semaphore::new(UPLOADS_AT_ONCE));
        Ok(Self { bucket: Arc::new(Bucket::new(settings)?), store, pool, uploads })
    }

    pub(crate) fn of(&self, pool: Tables) -> Self {
        Self { pool, ..self.clone() }
    }

    pub(crate) fn bucket(&self) -> &Bucket {
        &self.bucket
    }

    fn key(&self, object: Uuid) -> String {
        let name = object.simple().to_string();
        format!("{}/pieces/{}/{name}", self.store, &name[..2])
    }

    /// Something else than a piece, such as a file of the photo search.
    pub(crate) fn key_of(&self, what: &str) -> String {
        format!("{}/{what}", self.store)
    }

    /// Shows that this is the right bucket.
    pub(crate) fn marker(&self) -> String {
        self.key_of("opsdesk-drive.txt")
    }

    pub(crate) async fn stage<S, E>(&self, mut stream: S, max_bytes: u64) -> Result<Object, StorageError>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin,
        E: std::fmt::Display,
    {
        let _place = self.uploads.acquire().await.expect("never closed");
        let mut parts = Vec::new();
        let mut size = 0;
        while let Some(part) = stream.next().await {
            let part = part.map_err(|err| StorageError::Stream(err.to_string()))?;
            size += part.len() as u64;
            if size > max_bytes {
                return Err(StorageError::PayloadTooLarge { max_bytes });
            }
            parts.push(part);
        }
        let data = if parts.len() == 1 { parts.remove(0) } else { parts.concat().into() };
        self.store(data).await
    }

    /// Stores an object. It is noted as a leftover at the same time, so that it does not stay for ever if
    /// nothing comes of it.
    pub(crate) async fn store(&self, data: Bytes) -> Result<Object, StorageError> {
        let object = Object { name: Uuid::new_v4(), size: data.len() as u64 };
        let noted = sqlx::query(
            "INSERT INTO public.leftover_objects (object)
             SELECT $1 FROM set_config('synchronous_commit', 'off', TRUE)",
        )
        .bind(object.name)
        .execute(&self.pool);
        let key = self.key(object.name);
        let (noted, stored) = tokio::join!(noted, self.bucket.put(&key, data));
        noted?;
        stored?;
        Ok(object)
    }

    /// Makes an object the piece `blob_id`, once the transaction of `conn` commits. The one that is there
    /// already stays, if it has the same size.
    pub(crate) async fn place(
        &self,
        conn: &mut PgConnection,
        object: Object,
        blob_id: Uuid,
    ) -> Result<PutOutcome, StorageError> {
        let size = signed(object.size);
        let new = sqlx::query(
            "INSERT INTO pieces (blob_id, object, size_bytes) VALUES ($1, $2, $3) ON CONFLICT DO NOTHING",
        )
        .bind(blob_id)
        .bind(object.name)
        .bind(size)
        .execute(&mut *conn)
        .await?
        .rows_affected()
            > 0;
        let done = if new {
            sqlx::query("DELETE FROM public.leftover_objects WHERE object = $1 AND since > NOW() - make_interval(secs => $2)")
                .bind(object.name)
                .bind(PLACE_WITHIN.as_secs_f64())
                .execute(conn)
                .await?
        } else {
            let there = sqlx::query("UPDATE pieces SET stored_at = NOW() WHERE blob_id = $1 AND size_bytes = $2")
                .bind(blob_id)
                .bind(size)
                .execute(&mut *conn)
                .await?;
            if there.rows_affected() == 0 {
                return Err(StorageError::AlreadyStored);
            }
            sqlx::query("UPDATE public.leftover_objects SET since = '-infinity' WHERE object = $1")
                .bind(object.name)
                .execute(conn)
                .await?;
            there
        };
        if done.rows_affected() == 0 {
            return Err(StorageError::Away("this upload took too long".to_string()));
        }
        Ok(PutOutcome { size_bytes: object.size, existed_before: !new })
    }

    /// Makes an object the piece `blob_id`, whatever was there before.
    pub(crate) async fn set(&self, blob_id: Uuid, object: Object) -> Result<(), StorageError> {
        let mut tx = self.pool.begin().await?;
        let_go(&mut tx, &[blob_id], None, true).await?;
        self.place(&mut tx, object, blob_id).await?;
        Ok(tx.commit().await?)
    }

    async fn find(&self, conn: impl PgExecutor<'_>, blob_id: Uuid) -> Result<Option<(Uuid, u64)>, StorageError> {
        let found: Option<(Uuid, i64)> = sqlx::query_as("SELECT object, size_bytes FROM pieces WHERE blob_id = $1")
            .bind(blob_id)
            .fetch_optional(conn)
            .await?;
        Ok(found.map(|(object, size)| (object, size.unsigned_abs())))
    }

    pub(crate) async fn get(
        &self,
        blob_id: Uuid,
    ) -> Result<(u64, impl Stream<Item = std::io::Result<Bytes>> + Send + use<>), StorageError> {
        let (object, size) = self.find(&self.pool, blob_id).await?.ok_or(StorageError::NotFound)?;
        match self.bucket.get(&self.key(object), 0).await {
            Ok((there, data)) if there == size => Ok((size, data)),
            Ok(_) | Err(S3Error::NotFound) => {
                tracing::error!(%blob_id, "S3 STORAGE HAS LOST A PIECE");
                Err(StorageError::NotFound)
            }
            Err(err) => Err(err.into()),
        }
    }

    /// All of a piece, or `None` if it is not there with this size.
    pub(crate) async fn read(&self, blob_id: Uuid, size: u64) -> Result<Option<Bytes>, StorageError> {
        let Some((object, there)) = self.find(&self.pool, blob_id).await? else { return Ok(None) };
        if there != size {
            return Ok(None);
        }
        match self.bucket.read(&self.key(object)).await {
            Ok(data) => Ok(Some(data).filter(|data| data.len() as u64 == size)),
            Err(S3Error::NotFound) => Ok(None),
            Err(err) => Err(err.into()),
        }
    }

    pub(crate) async fn read_object(&self, object: Uuid) -> Result<Bytes, S3Error> {
        self.bucket.read(&self.key(object)).await
    }

    /// Its size, by asking the S3 storage itself.
    pub(crate) async fn exists(&self, conn: &mut PgConnection, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        let Some((object, _)) = self.find(conn, blob_id).await? else { return Ok(None) };
        Ok(self.bucket.size(&self.key(object)).await?)
    }

    pub(crate) async fn touch(&self, blob_id: Uuid) -> Result<Option<u64>, StorageError> {
        let size: Option<i64> = sqlx::query_scalar(
            "UPDATE pieces SET stored_at = NOW() FROM set_config('synchronous_commit', 'off', TRUE)
             WHERE blob_id = $1 RETURNING size_bytes",
        )
        .bind(blob_id)
        .fetch_optional(&self.pool)
        .await?;
        Ok(size.map(i64::unsigned_abs))
    }

    pub(crate) async fn check(
        &self,
        conn: &mut PgConnection,
        expected: &[(Uuid, i64)],
    ) -> Result<BlobCheck, StorageError> {
        let (ids, sizes): (Vec<Uuid>, Vec<i64>) = expected.iter().copied().unzip();
        let (missing, wrong_size): (i64, i64) = sqlx::query_as(
            r#"
            SELECT COUNT(*) FILTER (WHERE p.blob_id IS NULL), COUNT(*) FILTER (WHERE p.size_bytes <> e.size)
            FROM UNNEST($1::uuid[], $2::int8[]) AS e (id, size) LEFT JOIN pieces p ON p.blob_id = e.id
            "#,
        )
        .bind(ids)
        .bind(sizes)
        .fetch_one(conn)
        .await?;
        Ok(BlobCheck { missing: missing as usize, wrong_size: wrong_size as usize })
    }

    pub(crate) async fn not_noted(
        &self,
        conn: &mut PgConnection,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<HashSet<Uuid>, StorageError> {
        let (ids, sizes): (Vec<Uuid>, Vec<i64>) = expected.into_iter().unzip();
        let missing: Vec<Uuid> = sqlx::query_scalar(
            r#"
            SELECT e.id FROM UNNEST($1::uuid[], $2::int8[]) AS e (id, size)
            WHERE NOT EXISTS (SELECT 1 FROM pieces p WHERE p.blob_id = e.id AND p.size_bytes = e.size)
            "#,
        )
        .bind(ids)
        .bind(sizes)
        .fetch_all(conn)
        .await?;
        Ok(missing.into_iter().collect())
    }

    /// Which of them are not there with the right size, by asking the S3 storage itself.
    pub(crate) async fn unusable(
        &self,
        conn: &mut PgConnection,
        expected: Vec<(Uuid, i64)>,
    ) -> Result<HashSet<Uuid>, StorageError> {
        let (ids, sizes): (Vec<Uuid>, Vec<i64>) = expected.into_iter().unzip();
        let mut unusable: HashSet<Uuid> = ids.iter().copied().collect();
        let found: Vec<(Uuid, Uuid, i64)> = sqlx::query_as(
            r#"
            SELECT p.blob_id, p.object, p.size_bytes FROM pieces p
            JOIN UNNEST($1::uuid[], $2::int8[]) AS e (id, size) ON p.blob_id = e.id
            GROUP BY p.blob_id HAVING BOOL_AND(p.size_bytes = e.size)
            "#,
        )
        .bind(ids)
        .bind(sizes)
        .fetch_all(conn)
        .await?;
        let whole: Vec<Uuid> = stream::iter(found)
            .map(|(blob_id, object, size)| async move {
                let there = self.bucket.size(&self.key(object)).await?;
                Ok::<_, S3Error>((there == Some(size.unsigned_abs())).then_some(blob_id))
            })
            .buffer_unordered(AT_ONCE)
            .try_filter_map(|whole| std::future::ready(Ok(whole)))
            .try_collect()
            .await?;
        for id in whole {
            unusable.remove(&id);
        }
        Ok(unusable)
    }

    pub(crate) async fn delete(&self, conn: &mut PgConnection, blob_id: Uuid) -> Result<bool, StorageError> {
        Ok(!let_go(conn, &[blob_id], None, false).await?.is_empty())
    }

    /// Of all pieces of this drive.
    pub(crate) async fn size(&self) -> Result<u64, StorageError> {
        let size: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(size_bytes), 0)::BIGINT FROM pieces")
            .fetch_one(&self.pool)
            .await?;
        Ok(size.unsigned_abs())
    }

    /// Deletes objects that have belonged to no piece for long enough.
    pub(crate) async fn delete_leftovers(&self) -> Result<u64, StorageError> {
        let mut deleted = 0;
        loop {
            let old: Vec<Uuid> = sqlx::query_scalar(
                r#"
                SELECT object FROM public.leftover_objects
                WHERE since < NOW() - make_interval(secs => $1) ORDER BY since LIMIT $2
                "#,
            )
            .bind(KEEP_LEFTOVERS.as_secs_f64())
            .bind(DELETED_IN_ONE_GO)
            .fetch_all(&self.pool)
            .await?;
            if old.is_empty() {
                return Ok(deleted);
            }
            // The note goes last, so that nothing is forgotten if this breaks off.
            stream::iter(old.clone())
                .map(|object| async move { self.bucket.delete(&self.key(object)).await })
                .buffer_unordered(AT_ONCE)
                .try_collect::<()>()
                .await?;
            sqlx::query("DELETE FROM public.leftover_objects WHERE object = ANY($1)")
                .bind(&old)
                .execute(&self.pool)
                .await?;
            deleted += old.len() as u64;
        }
    }

    /// How long a small object takes until it is stored.
    pub(crate) async fn time_to_write(&self) -> Result<f64, S3Error> {
        let started = std::time::Instant::now();
        self.bucket.put(&self.key_of("health-check"), Bytes::from_static(&[0; 4096])).await?;
        Ok(started.elapsed().as_secs_f64() * 1000.0)
    }
}

/// All pieces of a drive that is about to be deleted. `schema` is one made here, or there is none any more.
pub(crate) async fn let_go_of_all(pool: &Tables, schema: &str) -> Result<(), sqlx::Error> {
    let there: bool = sqlx::query_scalar("SELECT to_regclass($1) IS NOT NULL")
        .bind(format!("{schema}.pieces"))
        .fetch_one(pool)
        .await?;
    if !there {
        return Ok(());
    }
    let statement = format!(
        "WITH gone AS (DELETE FROM {schema}.pieces RETURNING object)
         INSERT INTO public.leftover_objects (object, since) SELECT object, '-infinity' FROM gone"
    );
    sqlx::query(sqlx::AssertSqlSafe(statement)).execute(pool).await.map(drop)
}

/// Takes pieces out of the drive, and says how large each of them was. With `unless_newer_secs` only those that
/// are at least so old. Their objects go when they have been leftovers for long enough, or right away.
pub(crate) async fn let_go(
    conn: &mut PgConnection,
    blob_ids: &[Uuid],
    unless_newer_secs: Option<f64>,
    right_away: bool,
) -> Result<Vec<i64>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        WITH gone AS (
            DELETE FROM pieces WHERE blob_id = ANY($1)
                AND ($2::float8 IS NULL OR stored_at <= NOW() - make_interval(secs => $2))
            RETURNING object, size_bytes
        ), noted AS (
            INSERT INTO public.leftover_objects (object, since)
            SELECT object, CASE WHEN $3 THEN '-infinity' ELSE NOW() END FROM gone
        )
        SELECT size_bytes FROM gone
        "#,
    )
    .bind(blob_ids)
    .bind(unless_newer_secs)
    .bind(right_away)
    .fetch_all(conn)
    .await
}
