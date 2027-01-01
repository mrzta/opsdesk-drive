//! How much the drive holds and how much room is left.

use std::sync::LazyLock;

use axum::{extract::State, Extension, Json};

use crate::{
    backup::{last_backup, last_backup_of_everybody},
    dto::UsageResponse,
    error::AppError,
    routes::AppState,
    shared_folders::Role,
    storage::{run_blocking, StorageError},
    warnings,
};

/// The release this server was installed from, such as `v0.1.26`, so that the apps can say when there is
/// a newer one. install.sh fills it in.
pub(crate) static VERSION: LazyLock<Option<String>> =
    LazyLock::new(|| std::env::var("DRIVE_VERSION").ok().filter(|version| !version.is_empty()));

/// Whether install.sh set up the timer that installs newer versions.
pub(crate) static UPDATES_ITSELF: LazyLock<bool> =
    LazyLock::new(|| std::env::var("UPDATES_ITSELF").is_ok_and(|value| value == "true"));

/// `GET /api/v1/usage` — bytes in files, bytes that only the trash, older versions, share links and
/// received files still need, item counts, and free space on the server's disk.
pub(crate) async fn get_usage(
    State(state): State<AppState>,
    role: Option<Extension<Role>>,
) -> Result<Json<UsageResponse>, AppError> {
    let (used, reclaimable, files, folders): (i64, i64, i64, i64) = sqlx::query_as(
        r#"
        WITH live AS (
            SELECT DISTINCT c.blob_id, c.size_bytes
            FROM file_chunks c JOIN nodes n ON n.id = c.node_id
            WHERE n.deleted_at IS NULL
            UNION
            SELECT blob_id, size_bytes FROM photo_search_packs
            UNION
            SELECT blob_id, size_bytes FROM photo_previews
        ), kept AS (
            SELECT blob_id, size_bytes FROM file_chunks
            UNION
            SELECT blob_id, size_bytes FROM node_version_chunks
            UNION
            SELECT blob_id, size_bytes FROM kept_share_blobs
            UNION
            SELECT blob_id, size_bytes FROM file_request_upload_chunks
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
    let (mut free_bytes, total) = space(&state).await?;
    let room = state.blobs.room().look(&state.pool).await?;
    if let Some(limit) = room.limit {
        let left = limit.saturating_sub(room.used).saturating_sub(room.beside);
        free_bytes = if total == 0 { left } else { free_bytes.min(left) };
    }
    let guest = state.blobs.is_guest();
    let backups = state.blobs.backups();
    let last_backup_at = match backups {
        Some(place) if guest => last_backup(place).await.map(|at| at.timestamp_millis()),
        Some(place) => last_backup_of_everybody(&state.pool, place).await.map(|at| at.timestamp_millis()),
        None => None,
    };
    // What is wrong with the server is for the one who can do something about it.
    let warnings = if guest { None } else { Some(warnings::present(&state.pool).await?) };
    Ok(Json(UsageResponse {
        used_bytes: used as u64,
        reclaimable_bytes: reclaimable as u64,
        file_count: files as u64,
        folder_count: folders as u64,
        free_bytes,
        backups_on: backups.is_some(),
        last_backup_at,
        // Only the admin can update the server.
        server_version: VERSION.clone().filter(|_| !guest),
        updates_itself: *UPDATES_ITSELF && warnings.as_deref().is_some_and(|all| !warnings::update_failed(all)),
        is_admin: !guest,
        // Of the owner of a shared folder, which is not for its other members.
        limit_bytes: room.limit.filter(|_| role.is_none_or(|Extension(role)| role == Role::Owner)),
        warnings,
    }))
}

/// Free bytes and all bytes where the files of everybody are. All are 0 if nobody can say, as with S3 storage
/// that has no limit set.
pub(crate) async fn space(state: &AppState) -> Result<(u64, u64), StorageError> {
    let Some(pieces) = state.blobs.s3() else {
        let dir = state.blobs.dir().to_path_buf();
        return run_blocking(move || disk(&dir)).await;
    };
    let Some(limit) = pieces.bucket().limit() else { return Ok((0, 0)) };
    let used: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(used_bytes), 0)::BIGINT FROM public.drive_sizes")
        .fetch_one(&state.pool)
        .await?;
    Ok((limit.saturating_sub(used.unsigned_abs()), limit))
}

/// Free bytes and all bytes of a disk.
#[cfg(unix)]
pub(crate) fn disk(dir: &std::path::Path) -> std::io::Result<(u64, u64)> {
    let disk = rustix::fs::statvfs(dir)?;
    Ok((disk.f_bavail.saturating_mul(disk.f_frsize), disk.f_blocks.saturating_mul(disk.f_frsize)))
}

/// The server only runs on Windows for tests.
#[cfg(not(unix))]
pub(crate) fn disk(_: &std::path::Path) -> std::io::Result<(u64, u64)> {
    Ok((0, 0))
}
