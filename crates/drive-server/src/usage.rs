//! How much the drive holds and how much room is left.

use axum::{extract::State, Json};

use crate::{dto::UsageResponse, error::AppError, routes::AppState, storage::StorageError};

/// `GET /api/v1/usage` — bytes in files, bytes that only the trash and older versions still need,
/// item counts, and free space on the server's disk.
pub(crate) async fn get_usage(
    State(state): State<AppState>,
) -> Result<Json<UsageResponse>, AppError> {
    let (used, reclaimable, files, folders): (i64, i64, i64, i64) = sqlx::query_as(
        r#"
        WITH live AS (
            SELECT DISTINCT c.blob_id, c.size_bytes
            FROM file_chunks c JOIN nodes n ON n.id = c.node_id
            WHERE n.deleted_at IS NULL
        ), kept AS (
            SELECT blob_id, size_bytes FROM file_chunks
            UNION
            SELECT blob_id, size_bytes FROM node_version_chunks
        )
        SELECT (SELECT COALESCE(SUM(size_bytes), 0)::BIGINT FROM live),
               (SELECT COALESCE(SUM(size_bytes), 0)::BIGINT FROM kept
                WHERE NOT EXISTS (SELECT 1 FROM live WHERE live.blob_id = kept.blob_id)),
               (SELECT COUNT(*) FROM nodes WHERE deleted_at IS NULL AND NOT is_dir),
               (SELECT COUNT(*) FROM nodes WHERE deleted_at IS NULL AND is_dir)
        "#,
    )
    .fetch_one(&state.pool)
    .await?;
    Ok(Json(UsageResponse {
        used_bytes: used as u64,
        reclaimable_bytes: reclaimable as u64,
        file_count: files as u64,
        folder_count: folders as u64,
        free_bytes: free_bytes(state.blobs.dir())?,
    }))
}

#[cfg(unix)]
fn free_bytes(dir: &std::path::Path) -> Result<u64, StorageError> {
    let disk = rustix::fs::statvfs(dir).map_err(|err| StorageError::Io(err.into()))?;
    Ok(disk.f_bavail.saturating_mul(disk.f_frsize))
}

/// The server only runs on Windows for tests.
#[cfg(not(unix))]
fn free_bytes(_: &std::path::Path) -> Result<u64, StorageError> {
    Ok(0)
}
