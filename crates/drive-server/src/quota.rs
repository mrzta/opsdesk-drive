//! Storage limit for the whole server, since stored files belong to no one account. Bytes already stored and bytes promised to in-flight uploads are
//! checked under a PostgreSQL advisory lock, so parallel uploads cannot together overrun the limit.
//! A zero limit means unlimited, which is the default for existing servers.

use std::{
    fmt,
    io,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use axum::body::Bytes;
use futures_util::{Stream, StreamExt, stream::BoxStream};
use sqlx::{PgConnection, PgPool};
use uuid::Uuid;

use crate::error::AppError;

/// Serializes quota checks and reservation updates with commits.
pub const QUOTA_LOCK_KEY: i64 = 0x6f70_7364_7175;

/// Marker inserted into request extensions by the router; zero means unlimited.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct QuotaLimit(pub u64);

fn quota_error(limit: u64, total: u64) -> AppError {
    AppError::QuotaExceeded(format!(
        "storage limit of {limit} bytes exceeded (quota would be {total} bytes)"
    ))
}

async fn cleanup_expired(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM upload_reservations WHERE expires_at <= NOW()")
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// Bytes referenced by files, trash, kept versions and pending file-request uploads. A blob shared
/// by several references is counted once.
pub async fn referenced_bytes(conn: &mut PgConnection) -> Result<u64, sqlx::Error> {
    let total: i64 = sqlx::query_scalar(
        r#"
        WITH referenced AS (
            SELECT blob_id, size_bytes FROM file_chunks
            UNION ALL
            SELECT blob_id, size_bytes FROM node_version_chunks
            UNION ALL
            SELECT c.blob_id, c.size_bytes
            FROM file_request_upload_chunks c
            JOIN file_request_uploads u ON u.id = c.upload_id
            WHERE u.completed_at IS NOT NULL
               OR NOT EXISTS (
                   SELECT 1 FROM upload_reservations r WHERE r.reservation_id = u.id
               )
        ), per_blob AS (
            SELECT blob_id, MAX(size_bytes) AS size_bytes
            FROM referenced
            GROUP BY blob_id
        )
        SELECT COALESCE(SUM(size_bytes), 0)::BIGINT FROM per_blob
        "#,
    )
    .fetch_one(&mut *conn)
    .await?;
    Ok(u64::try_from(total).unwrap_or(0))
}

async fn reserved_bytes(
    conn: &mut PgConnection,
    exclude: Option<Uuid>,
) -> Result<u64, sqlx::Error> {
    let total: i64 = match exclude {
        Some(key) => {
            sqlx::query_scalar(
                "SELECT COALESCE(SUM(bytes), 0)::BIGINT FROM upload_reservations \
                 WHERE reservation_id <> $1",
            )
            .bind(key)
            .fetch_one(&mut *conn)
            .await?
        }
        None => {
            sqlx::query_scalar(
                "SELECT COALESCE(SUM(bytes), 0)::BIGINT FROM upload_reservations",
            )
            .fetch_one(&mut *conn)
            .await?
        }
    };
    Ok(u64::try_from(total).unwrap_or(0))
}

async fn upsert_reservation(
    conn: &mut PgConnection,
    key: Uuid,
    bytes: u64,
) -> Result<(), sqlx::Error> {
    let bytes = i64::try_from(bytes).unwrap_or(i64::MAX);
    sqlx::query(
        r#"
        INSERT INTO upload_reservations (reservation_id, bytes, expires_at)
        VALUES ($1, $2, NOW() + INTERVAL '7 days')
        ON CONFLICT (reservation_id) DO UPDATE SET
            bytes = EXCLUDED.bytes,
            expires_at = EXCLUDED.expires_at
        "#,
    )
    .bind(key)
    .bind(bytes)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

async fn ensure_capacity(
    conn: &mut PgConnection,
    limit: u64,
    additional: u64,
    exclude: Option<Uuid>,
) -> Result<(), AppError> {
    cleanup_expired(&mut *conn).await?;
    let used = referenced_bytes(&mut *conn).await?;
    let reserved = reserved_bytes(&mut *conn, exclude).await?;
    let total = used.saturating_add(reserved);
    let projected = total.saturating_add(additional);
    if total.checked_add(additional).is_none_or(|value| value > limit) {
        return Err(quota_error(limit, projected));
    }
    Ok(())
}

/// Reserve the declared size of a public file-request upload at its start. The transaction must
/// already be open; the advisory lock is taken here and held until it commits.
pub async fn reserve_upload(
    conn: &mut PgConnection,
    limit: u64,
    key: Uuid,
    bytes: u64,
) -> Result<(), AppError> {
    if limit == 0 {
        return Ok(());
    }
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(QUOTA_LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    ensure_capacity(&mut *conn, limit, bytes, Some(key)).await?;
    upsert_reservation(&mut *conn, key, bytes).await?;
    Ok(())
}

/// Release reservations for blobs or request uploads that just finished committing.
pub async fn release_reservations(pool: &PgPool, keys: &[Uuid]) {
    if keys.is_empty() {
        return;
    }
    if let Err(err) = sqlx::query(
        "DELETE FROM upload_reservations WHERE reservation_id = ANY($1)",
    )
    .bind(keys)
    .execute(pool)
    .await
    {
        tracing::warn!(error = %err, "could not release upload reservations");
    }
}

/// Release one reservation after a failed finish.
pub async fn release_reservation(pool: &PgPool, key: Uuid) {
    release_reservations(pool, &[key]).await;
}

/// Final quota check for a commit or a finished file-request upload. The caller's transaction must
/// contain the new chunk rows already; reservations listed in `releasing` are not double counted
/// and are removed when the check passes. Returns an error without deleting them when over limit.
pub async fn check_commit(
    conn: &mut PgConnection,
    limit: u64,
    releasing: &[Uuid],
) -> Result<(), AppError> {
    if limit == 0 {
        return Ok(());
    }
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(QUOTA_LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    cleanup_expired(&mut *conn).await?;
    let used = referenced_bytes(&mut *conn).await?;
    let reserved: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(bytes), 0)::BIGINT FROM upload_reservations \
         WHERE NOT (reservation_id = ANY($1))",
    )
    .bind(releasing)
    .fetch_one(&mut *conn)
    .await?;
    let reserved = u64::try_from(reserved).unwrap_or(0);
    let total = used.saturating_add(reserved);
    if total > limit {
        return Err(quota_error(limit, total));
    }
    if !releasing.is_empty() {
        sqlx::query("DELETE FROM upload_reservations WHERE reservation_id = ANY($1)")
            .bind(releasing)
            .execute(&mut *conn)
            .await?;
    }
    Ok(())
}

/// A chunk upload's claim on quota. It reserves bytes as the request body streams in and keeps
/// them reserved after the blob is written, until the node commit releases them.
#[derive(Clone)]
pub struct UploadGuard {
    pool: PgPool,
    limit: u64,
    key: Uuid,
    /// Bytes already reserved at start from a known Content-Length.
    prepaid: u64,
    /// Body bytes seen by the stream so far.
    streamed: u64,
    exceeded: Arc<AtomicBool>,
}

impl UploadGuard {
    /// Check that the upload may start and register its reservation. A known Content-Length is
    /// reserved in full up front, so parallel uploads see each other's claim immediately; without
    /// it, each streamed chunk is checked as it arrives.
    pub async fn start(
        pool: PgPool,
        limit: u64,
        key: Uuid,
        expected_len: Option<u64>,
    ) -> Result<Self, AppError> {
        let prepaid = expected_len.unwrap_or(0);
        let guard = Self {
            pool,
            limit,
            key,
            prepaid,
            streamed: 0,
            exceeded: Arc::new(AtomicBool::new(false)),
        };
        if limit == 0 {
            return Ok(guard);
        }
        let mut tx = guard.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(QUOTA_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        // With no declared length only require room for the body to begin; the streamed checks
        // below decide how much it may actually store.
        let required = if expected_len.is_some() { prepaid } else { 1 };
        ensure_capacity(&mut tx, limit, required, Some(key)).await?;
        upsert_reservation(&mut tx, key, prepaid).await?;
        tx.commit().await?;
        Ok(guard)
    }

    /// Account for the bytes of one streamed body chunk. A prepaid Content-Length covers the
    /// stream up to that size; anything beyond it is checked and reserved like an unknown length.
    pub async fn reserve(&mut self, bytes: u64) -> Result<(), AppError> {
        if self.limit == 0 || bytes == 0 {
            return Ok(());
        }
        self.streamed = self.streamed.saturating_add(bytes);
        let desired = self.streamed.max(self.prepaid);
        if desired <= self.prepaid {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(QUOTA_LOCK_KEY)
            .execute(&mut *tx)
            .await?;
        cleanup_expired(&mut tx).await?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT bytes FROM upload_reservations WHERE reservation_id = $1 FOR UPDATE",
        )
        .bind(self.key)
        .fetch_optional(&mut *tx)
        .await?;
        let current = current.and_then(|value| u64::try_from(value).ok()).unwrap_or(0);
        if desired <= current {
            tx.commit().await?;
            return Ok(());
        }
        let used = referenced_bytes(&mut tx).await?;
        let reserved = reserved_bytes(&mut tx, Some(self.key)).await?;
        let projected = used.saturating_add(reserved).saturating_add(desired);
        if projected > self.limit {
            return Err(quota_error(self.limit, projected));
        }
        upsert_reservation(&mut tx, self.key, desired).await?;
        tx.commit().await?;
        Ok(())
    }

    pub fn exceeded(&self) -> bool {
        self.exceeded.load(Ordering::SeqCst)
    }

    /// Drop the reservation after a failed upload.
    pub async fn release(&self) {
        if self.limit != 0 {
            release_reservation(&self.pool, self.key).await;
        }
    }

    /// Turn an incoming body stream into one that reserves quota for each chunk before passing it
    /// to the blob store. On failure it marks [`UploadGuard::exceeded`] so the handler can return a
    /// quota error instead of a generic stream error.
    pub fn into_stream<S, E>(
        self,
        stream: S,
    ) -> BoxStream<'static, Result<Bytes, io::Error>>
    where
        S: Stream<Item = Result<Bytes, E>> + Unpin + Send + 'static,
        E: fmt::Display + Send + 'static,
    {
        futures_util::stream::unfold((self, stream), |(mut guard, mut stream)| async move {
            let item = stream.next().await?;
            let result = match item {
                Ok(bytes) => match guard.reserve(bytes.len() as u64).await {
                    Ok(()) => Ok(bytes),
                    Err(err) => {
                        if matches!(&err, AppError::QuotaExceeded(_)) {
                            guard.exceeded.store(true, Ordering::SeqCst);
                        }
                        Err(io::Error::other(err.to_string()))
                    }
                },
                Err(err) => Err(io::Error::other(err.to_string())),
            };
            Some((result, (guard, stream)))
        })
        .boxed()
    }
}
