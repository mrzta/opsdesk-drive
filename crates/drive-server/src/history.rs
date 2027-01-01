//! Trash and replaced file versions. Each account chooses how long both are kept; the default is
//! [`RETENTION_DAYS`].

use axum::{
    extract::{Path, Query, State},
    http::{header, HeaderMap},
    Extension, Json,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    dto::{KeptVersionDto, NodeResponse, NodeVersionDto, PurgeResponse, RestoreResponse, TrashItemDto},
    error::AppError,
    gc::GC_LOCK_KEY,
    routes::{build_node_response, fetch_chunks_of, hash_session_token, AppState, ChunkRow, NodeRow},
    shared_folders::WithKey,
    tables::Tables,
};

/// Default number of days deleted items and replaced versions stay restorable.
pub const RETENTION_DAYS: i32 = 30;

/// Retention periods offered for replaced versions. `None` (always) is also allowed.
pub const VERSION_RETENTION_DAYS: [i32; 3] = [30, 90, 365];

/// Retention periods offered for the trash. `None` (always) is also allowed.
pub const TRASH_RETENTION_DAYS: [i32; 2] = [30, 90];

/// Used as `expires_at` when an account keeps items forever.
pub const NEVER_EXPIRES_AT: i64 = i64::MAX;

/// PostgreSQL advisory lock key serializing everything that takes nodes out of the trash.
pub const TRASH_LOCK_KEY: i64 = 0x6f70_7364_7472;

/// PostgreSQL advisory lock key serializing sync event inserts.
pub const EVENTS_LOCK_KEY: i64 = 0x6f70_7364_6576;

/// How long an account keeps replaced versions and trashed items. `None` means forever.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, FromRow)]
pub struct RetentionSettings {
    pub versions_days: Option<i32>,
    pub trash_days: Option<i32>,
}

impl Default for RetentionSettings {
    fn default() -> Self {
        Self {
            versions_days: Some(RETENTION_DAYS),
            trash_days: Some(RETENTION_DAYS),
        }
    }
}

fn expires_at(since: DateTime<Utc>, days: Option<i32>) -> i64 {
    match days {
        Some(days) => (since + Duration::days(days.into())).timestamp(),
        None => NEVER_EXPIRES_AT,
    }
}

fn validate_retention(settings: RetentionSettings) -> Result<(), AppError> {
    if settings
        .versions_days
        .is_some_and(|days| !VERSION_RETENTION_DAYS.contains(&days))
    {
        return Err(AppError::BadRequest(
            "old versions can be kept for 30, 90 or 365 days, or always".to_string(),
        ));
    }
    if settings
        .trash_days
        .is_some_and(|days| !TRASH_RETENTION_DAYS.contains(&days))
    {
        return Err(AppError::BadRequest(
            "the trash can be kept for 30 or 90 days, or always".to_string(),
        ));
    }
    Ok(())
}

/// The server's vault belongs to the owner account. A vault from before accounts existed has no
/// row yet and keeps the previous default. A shared folder has no account, and says it itself.
async fn load_retention(conn: &mut PgConnection) -> Result<RetentionSettings, sqlx::Error> {
    let of_folder = retention_of_folder(conn).await?;
    if let Some(of_folder) = of_folder {
        return Ok(of_folder);
    }
    let row: Option<RetentionSettings> = sqlx::query_as(
        r#"
        SELECT version_retention_days AS versions_days, trash_retention_days AS trash_days
        FROM users
        ORDER BY created_at ASC, id ASC
        LIMIT 1
        "#,
    )
    .fetch_optional(conn)
    .await?;
    Ok(row.unwrap_or_default())
}

/// None for a drive that is not a shared folder.
async fn retention_of_folder(conn: &mut PgConnection) -> Result<Option<RetentionSettings>, sqlx::Error> {
    sqlx::query_as("SELECT versions_days, trash_days FROM folder_retention").fetch_optional(conn).await
}

/// A new shared folder keeps things for as long as the drive of its `owner` does.
pub(crate) async fn keep_as_long_as(owner: &Tables, folder: &Tables) -> Result<(), sqlx::Error> {
    let owners = load_retention(&mut *owner.acquire().await?).await?;
    sqlx::query("INSERT INTO folder_retention (versions_days, trash_days) VALUES ($1, $2)")
        .bind(owners.versions_days)
        .bind(owners.trash_days)
        .execute(folder)
        .await
        .map(drop)
}

async fn signed_in_user_id(
    conn: &mut PgConnection,
    headers: &HeaderMap,
) -> Result<Uuid, AppError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    sqlx::query_scalar(
        r#"
        SELECT user_id FROM sessions
        WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > NOW()
        "#,
    )
    .bind(hash_session_token(token).as_slice())
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| {
        AppError::Forbidden(
            "sign in with your password to change how long items are kept".to_string(),
        )
    })
}

/// `GET /api/v1/retention` — how long the signed-in account keeps old versions and trash.
pub(crate) async fn get_retention(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<RetentionSettings>, AppError> {
    let mut conn = state.pool.acquire().await?;
    // Whoever gets here has been let in at the door of the folder.
    if let Some(of_folder) = retention_of_folder(&mut conn).await? {
        return Ok(Json(of_folder));
    }
    let user_id = signed_in_user_id(&mut conn, &headers).await?;
    let (versions_days, trash_days): (Option<i32>, Option<i32>) = sqlx::query_as(
        r#"
        SELECT version_retention_days, trash_retention_days
        FROM users
        WHERE id = $1
        "#,
    )
    .bind(user_id)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Json(RetentionSettings {
        versions_days,
        trash_days,
    }))
}

/// `PUT /api/v1/retention` — choose how long old versions and the trash are kept. `null` keeps
/// them forever. Changes apply at the next cleanup sweep.
pub(crate) async fn put_retention(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(settings): Json<RetentionSettings>,
) -> Result<Json<RetentionSettings>, AppError> {
    validate_retention(settings)?;
    let mut conn = state.pool.acquire().await?;
    // The door of a shared folder only lets its owner do this.
    let of_folder = sqlx::query_as(
        "UPDATE folder_retention SET versions_days = $1, trash_days = $2 RETURNING versions_days, trash_days",
    )
    .bind(settings.versions_days)
    .bind(settings.trash_days)
    .fetch_optional(&mut *conn)
    .await?;
    if let Some(of_folder) = of_folder {
        return Ok(Json(of_folder));
    }
    let user_id = signed_in_user_id(&mut conn, &headers).await?;
    let (versions_days, trash_days): (Option<i32>, Option<i32>) = sqlx::query_as(
        r#"
        UPDATE users
        SET version_retention_days = $2, trash_retention_days = $3
        WHERE id = $1
        RETURNING version_retention_days, trash_retention_days
        "#,
    )
    .bind(user_id)
    .bind(settings.versions_days)
    .bind(settings.trash_days)
    .fetch_one(&mut *conn)
    .await?;
    Ok(Json(RetentionSettings {
        versions_days,
        trash_days,
    }))
}

pub(crate) async fn lock_trash(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(TRASH_LOCK_KEY)
        .execute(conn)
        .await?;
    Ok(())
}

fn not_in_trash(node_id: Uuid) -> AppError {
    AppError::NotFound(format!("node {node_id} is not in the trash"))
}

/// `GET /api/v1/trash` — list deleted items that can still be restored, most recent first.
pub(crate) async fn list_trash(
    State(state): State<AppState>,
) -> Result<Json<Vec<TrashItemDto>>, AppError> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        parent_id: Option<Uuid>,
        is_dir: bool,
        encrypted_meta: Vec<u8>,
        version: i64,
        deleted_at: DateTime<Utc>,
    }
    let mut conn = state.pool.acquire().await?;
    let retention = load_retention(&mut conn).await?;
    let rows = sqlx::query_as::<_, Row>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, deleted_at
        FROM nodes
        WHERE deleted_at IS NOT NULL AND purged_at IS NULL
        ORDER BY deleted_at DESC, id ASC
        "#,
    )
    .fetch_all(&mut *conn)
    .await?;

    let items = rows
        .into_iter()
        .map(|r| TrashItemDto {
            id: r.id,
            parent_id: r.parent_id,
            is_dir: r.is_dir,
            encrypted_meta_b64: B64_STANDARD.encode(&r.encrypted_meta),
            version: r.version,
            deleted_at: r.deleted_at.timestamp(),
            expires_at: expires_at(r.deleted_at, retention.trash_days),
        })
        .collect();
    Ok(Json(items))
}

#[derive(Deserialize)]
pub(crate) struct RestoreQuery {
    #[serde(default)]
    contents: bool,
}

/// `POST /api/v1/trash/{node_id}/restore?contents=<bool>` — take a node out of the trash.
///
/// Its version does not change, because the client's tag on the metadata covers it. Folders above
/// it that are in the trash come back too, or it would not be reachable. With `contents`, so does
/// everything in the trash below it. Each restored node gets an `'UPSERT'` sync event, folders
/// before what they contain: for clients, a deleted node that is upserted is live again.
pub(crate) async fn restore_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
    Query(query): Query<RestoreQuery>,
    in_folder: Option<Extension<WithKey>>,
) -> Result<Json<RestoreResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    // Held until this transaction ends, so GC cannot delete a blob between the check and commit.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    lock_trash(&mut tx).await?;

    let mut wanted: Vec<Uuid> = sqlx::query_scalar(
        r#"
        WITH RECURSIVE up AS (
            SELECT id, parent_id, 0 AS depth FROM nodes WHERE id = $1
            UNION ALL
            SELECT n.id, n.parent_id, up.depth + 1 FROM nodes n JOIN up ON n.id = up.parent_id
        ) CYCLE id SET looped USING path
        SELECT up.id FROM up JOIN nodes n ON n.id = up.id
        WHERE NOT looped AND n.deleted_at IS NOT NULL AND n.purged_at IS NULL
        ORDER BY depth DESC
        "#,
    )
    .bind(node_id)
    .fetch_all(&mut *tx)
    .await?;
    if wanted.last() != Some(&node_id) {
        return Err(not_in_trash(node_id));
    }
    if query.contents {
        let below = subtree(&mut tx, node_id).await?;
        wanted.extend(
            below
                .iter()
                .filter(|n| n.in_trash && n.id != node_id)
                .map(|n| n.id),
        );
    }

    // Before items were kept in the trash, the chunks of deleted files were reclaimed.
    let (mut restored, mut incomplete) = (Vec::new(), Vec::new());
    let mut chunks = fetch_chunks_of(&mut tx, &wanted).await?;
    let expected = chunks.values().flatten().map(|c| (c.blob_id, c.size_bytes)).collect();
    let unusable = state.blobs.unusable_blobs(&mut tx, expected).await?;
    for id in wanted {
        let chunks = chunks.remove(&id).unwrap_or_default();
        if !chunks.iter().any(|c| unusable.contains(&c.blob_id)) {
            restored.push(id);
        } else if id == node_id {
            return Err(AppError::Conflict(format!(
                "node {node_id} cannot be restored: its contents are no longer stored"
            )));
        } else {
            incomplete.push(id);
        }
    }

    sqlx::query("UPDATE nodes SET deleted_at = NULL, updated_at = NOW() WHERE id = ANY($1)")
        .bind(&restored)
        .execute(&mut *tx)
        .await?;
    lock_events(&mut tx).await?;
    if let Some(Extension(in_folder)) = in_folder {
        in_folder.check(&mut tx).await?;
    }
    sqlx::query(
        r#"
        INSERT INTO sync_events (node_id, action)
        SELECT id, 'UPSERT' FROM UNNEST($1::uuid[]) WITH ORDINALITY AS t(id, position)
        ORDER BY position
        "#,
    )
    .bind(&restored)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(RestoreResponse {
        restored,
        incomplete,
    }))
}

/// `DELETE /api/v1/trash/{node_id}` — delete a node in the trash for good, with everything below
/// it. Returns `409 Conflict`, changing nothing, if anything below it is not in the trash.
pub(crate) async fn purge_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<PurgeResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    // Held until this transaction ends, so GC cannot delete a blob between the check and commit.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    lock_trash(&mut tx).await?;

    // A device may just be storing something in one of these folders. It either ends before this goes on,
    // or finds the folder gone.
    let ids: Vec<Uuid> = subtree(&mut tx, node_id).await?.iter().map(|n| n.id).collect();
    lock_nodes(&mut tx, &ids).await?;
    let nodes = subtree(&mut tx, node_id).await?;
    if !nodes.iter().any(|n| n.id == node_id && n.in_trash) {
        return Err(not_in_trash(node_id));
    }
    let live = nodes.iter().filter(|n| n.live).count();
    if live > 0 {
        return Err(AppError::Conflict(format!(
            "node {node_id} still contains {live} item(s) that are not in the trash; \
             move or delete them first"
        )));
    }

    let ids: Vec<Uuid> = nodes.iter().filter(|n| n.in_trash).map(|n| n.id).collect();
    purge(&mut tx, &ids).await?;
    tx.commit().await?;
    Ok(Json(PurgeResponse {
        purged: ids.len() as u64,
    }))
}

/// `DELETE /api/v1/trash` — delete everything in the trash for good. A folder that still holds something
/// outside the trash stays, with the folders above it.
pub(crate) async fn empty_trash(State(state): State<AppState>) -> Result<Json<PurgeResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    // As in `purge_node`.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    lock_trash(&mut tx).await?;
    let purged = purge_trashed(&mut tx, None).await?;
    tx.commit().await?;
    Ok(Json(PurgeResponse { purged }))
}

#[derive(FromRow)]
struct SubtreeNode {
    id: Uuid,
    live: bool,
    in_trash: bool,
}

/// `root` and everything below it, folders before what they contain.
async fn subtree(conn: &mut PgConnection, root: Uuid) -> Result<Vec<SubtreeNode>, sqlx::Error> {
    sqlx::query_as(
        r#"
        WITH RECURSIVE down AS (
            SELECT id, 0 AS depth FROM nodes WHERE id = $1
            UNION ALL
            SELECT n.id, down.depth + 1 FROM nodes n JOIN down ON n.parent_id = down.id
        ) CYCLE id SET looped USING path
        SELECT n.id,
               n.deleted_at IS NULL AS live,
               n.deleted_at IS NOT NULL AND n.purged_at IS NULL AS in_trash
        FROM down JOIN nodes n ON n.id = down.id
        WHERE NOT looped
        ORDER BY depth
        "#,
    )
    .bind(root)
    .fetch_all(conn)
    .await
}

/// Reduce trashed nodes to a record that they were deleted. GC reclaims their blobs.
async fn purge(conn: &mut PgConnection, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    for sql in [
        // First, as nothing can be added to a file that is marked.
        "UPDATE nodes SET purged_at = NOW(), encrypted_meta = ''::bytea WHERE id = ANY($1)",
        "DELETE FROM file_chunks WHERE node_id = ANY($1)",
        "DELETE FROM node_versions WHERE node_id = ANY($1)",
        "DELETE FROM photo_previews WHERE node_id = ANY($1)",
    ] {
        sqlx::query(sql).bind(ids).execute(&mut *conn).await?;
    }
    Ok(())
}

/// Drop trash and replaced versions older than the account's chosen retention, returning how many
/// of each. `None` keeps that kind forever.
///
/// A folder stays while anything in it is live or restorable, so restoring an item can always
/// restore the folders above it. The shared GC lock keeps blob deletion out while references are
/// removed, and the trash lock serializes with restores and manual purges.
pub(crate) async fn expire(
    pool: &Tables,
    unfinished_upload_hours: u32,
) -> Result<(u64, u64), sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    lock_trash(&mut tx).await?;
    let retention = load_retention(&mut tx).await?;

    let purged = match retention.trash_days {
        Some(days) => purge_trashed(&mut tx, Some(days)).await?,
        None => 0,
    };

    let versions = match retention.versions_days {
        Some(days) => sqlx::query(
            "DELETE FROM node_versions WHERE replaced_at < NOW() - make_interval(days => $1)",
        )
        .bind(days)
        .execute(&mut *tx)
        .await?
        .rows_affected(),
        None => 0,
    };
    // Unfinished uploads to a file request. Finished ones wait for the owner, however long.
    let abandoned = sqlx::query(
        r#"
        DELETE FROM file_request_uploads u USING file_requests r
        WHERE r.id = u.request_id AND u.completed_at IS NULL
          AND (u.created_at < NOW() - make_interval(secs => $1)
               OR r.revoked_at IS NOT NULL OR r.expires_at <= NOW())
        "#,
    )
    .bind(f64::from(unfinished_upload_hours) * 3600.0)
    .execute(&mut *tx)
    .await?
    .rows_affected();
    tx.commit().await?;
    if abandoned > 0 {
        tracing::info!(abandoned, "forgot unfinished file request uploads");
    }
    Ok((purged, versions))
}

/// Delete for good what has been in the trash for longer than `days`, or all of it, and say how many items
/// that were. What is in a folder goes before the folder.
async fn purge_trashed(conn: &mut PgConnection, days: Option<i32>) -> Result<u64, sqlx::Error> {
    let mut purged = 0;
    loop {
        let old = expired(conn, days, None).await?;
        lock_nodes(conn, &old).await?;
        // Without those that just got something new in them.
        let ids = expired(conn, days, Some(&old)).await?;
        if ids.is_empty() {
            return Ok(purged);
        }
        purge(conn, &ids).await?;
        purged += ids.len() as u64;
    }
}

/// Empty items that have been in the trash for longer than `days`, or for any time, or which of `among`
/// still are.
async fn expired(
    conn: &mut PgConnection,
    days: Option<i32>,
    among: Option<&[Uuid]>,
) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT id FROM nodes n
        WHERE deleted_at IS NOT NULL AND purged_at IS NULL
          AND ($1::INT IS NULL OR deleted_at < NOW() - make_interval(days => $1))
          AND ($2::UUID[] IS NULL OR id = ANY($2))
          AND NOT EXISTS (
              SELECT 1 FROM nodes c WHERE c.parent_id = n.id AND c.purged_at IS NULL
          )
        "#,
    )
    .bind(days)
    .bind(among)
    .fetch_all(conn)
    .await
}

/// In the same order everywhere, so that two of these never wait for each other.
async fn lock_nodes(conn: &mut PgConnection, ids: &[Uuid]) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM nodes WHERE id = ANY($1) ORDER BY id FOR UPDATE").bind(ids).execute(conn).await?;
    Ok(())
}

/// Keep what `node` is now, before a commit replaces it.
pub(crate) async fn keep_version(
    conn: &mut PgConnection,
    node: &NodeRow,
) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        INSERT INTO node_versions (node_id, version, parent_id, encrypted_meta, created_at)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(node.id)
    .bind(node.version)
    .bind(node.parent_id)
    .bind(&node.encrypted_meta)
    .bind(node.updated_at)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        r#"
        INSERT INTO node_version_chunks (node_id, version, chunk_index, blob_id, size_bytes)
        SELECT node_id, $2, chunk_index, blob_id, size_bytes FROM file_chunks WHERE node_id = $1
        "#,
    )
    .bind(node.id)
    .bind(node.version)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Take before adding to `sync_events`. Without it a change with a lower number could appear after a
/// higher one, and a client that had already read the higher one would never notice it.
///
/// Also wakes the devices waiting in [`crate::live`], once the transaction commits.
pub(crate) async fn lock_events(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(EVENTS_LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    sqlx::query("SELECT pg_notify($1, COALESCE(current_schema()::TEXT, ''))")
        .bind(crate::live::CHANNEL)
        .execute(conn)
        .await
        .map(drop)
}

/// Another one than before after the server was filled from a backup or its account was deleted.
pub(crate) async fn history_id<'a>(
    conn: impl sqlx::PgExecutor<'a>,
) -> Result<Option<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM server_history").fetch_optional(conn).await
}

pub(crate) async fn latest_change<'a>(
    conn: impl sqlx::PgExecutor<'a>,
) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COALESCE(MAX(seq_id), 0) FROM sync_events").fetch_one(conn).await
}

/// Whether `version` of a file has exactly the chunks of the version it replaced, as after a rename.
pub(crate) async fn changed_details_only(conn: &mut PgConnection, node_id: Uuid) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT contents_at < updated_at FROM nodes WHERE id = $1").bind(node_id).fetch_one(conn).await
}

/// Whether version `version` of a file has the chunks of the one before it.
pub(crate) async fn reuses_previous_chunks(
    conn: &mut PgConnection,
    node_id: Uuid,
    version: i64,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT EXISTS (SELECT 1 FROM node_versions WHERE node_id = $1 AND version = $2 - 1)
           AND NOT EXISTS (
               SELECT 1
               FROM (SELECT chunk_index, blob_id FROM file_chunks WHERE node_id = $1) now
               FULL JOIN (
                   SELECT chunk_index, blob_id FROM node_version_chunks
                   WHERE node_id = $1 AND version = $2 - 1
               ) before USING (chunk_index, blob_id)
               WHERE now.blob_id IS NULL OR before.blob_id IS NULL
           )
        "#,
    )
    .bind(node_id)
    .bind(version)
    .fetch_one(conn)
    .await
}

/// `GET /api/v1/nodes/{node_id}/versions` — list the kept versions that newer ones replaced,
/// newest first. The current version is not included.
pub(crate) async fn list_versions(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<Vec<NodeVersionDto>>, AppError> {
    #[derive(FromRow)]
    struct Row {
        version: i64,
        parent_id: Option<Uuid>,
        encrypted_meta: Vec<u8>,
        created_at: DateTime<Utc>,
        replaced_at: DateTime<Utc>,
    }
    let mut conn = state.pool.acquire().await?;
    let retention = load_retention(&mut conn).await?;
    let exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM nodes WHERE id = $1 AND purged_at IS NULL)")
            .bind(node_id)
            .fetch_one(&mut *conn)
            .await?;
    if !exists {
        return Err(AppError::NotFound(format!("node {node_id} not found")));
    }
    let rows = sqlx::query_as::<_, Row>(
        r#"
        SELECT version, parent_id, encrypted_meta, created_at, replaced_at
        FROM node_versions
        WHERE node_id = $1
        ORDER BY version DESC
        "#,
    )
    .bind(node_id)
    .fetch_all(&mut *conn)
    .await?;

    let versions = rows
        .into_iter()
        .map(|r| NodeVersionDto {
            version: r.version,
            parent_id: r.parent_id,
            encrypted_meta_b64: B64_STANDARD.encode(&r.encrypted_meta),
            created_at: r.created_at.timestamp(),
            replaced_at: r.replaced_at.timestamp(),
            expires_at: expires_at(r.replaced_at, retention.versions_days),
        })
        .collect();
    Ok(Json(versions))
}

/// `GET /api/v1/versions` — all kept versions of all files, for the list that an app seals when it replaces the
/// vault's keys.
pub(crate) async fn list_all_versions(State(state): State<AppState>) -> Result<Json<Vec<KeptVersionDto>>, AppError> {
    let rows: Vec<(Uuid, i64, Option<Uuid>, Vec<u8>)> = sqlx::query_as(
        r#"
        SELECT v.node_id, v.version, v.parent_id, v.encrypted_meta
        FROM node_versions v JOIN nodes n ON n.id = v.node_id
        WHERE n.purged_at IS NULL
        ORDER BY v.node_id, v.version
        "#,
    )
    .fetch_all(&state.pool)
    .await?;
    let kept = |(node_id, version, parent_id, meta): (Uuid, i64, Option<Uuid>, Vec<u8>)| KeptVersionDto {
        node_id,
        version,
        parent_id,
        encrypted_meta_b64: B64_STANDARD.encode(meta),
    };
    Ok(Json(rows.into_iter().map(kept).collect()))
}

/// `GET /api/v1/nodes/{node_id}/versions/{version}` — the node as it was at a kept version, with
/// its chunks. To restore it, a client seals new metadata for the same chunks and commits that as
/// the next version: the old metadata is only valid under its own version number.
pub(crate) async fn get_version(
    State(state): State<AppState>,
    Path((node_id, version)): Path<(Uuid, i64)>,
) -> Result<Json<NodeResponse>, AppError> {
    let node = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT node_id AS id, parent_id, FALSE AS is_dir, encrypted_meta, version,
               created_at AS updated_at, NULL::timestamptz AS deleted_at
        FROM node_versions
        WHERE node_id = $1 AND version = $2
        "#,
    )
    .bind(node_id)
    .bind(version)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| {
        AppError::NotFound(format!("version {version} of node {node_id} is not kept"))
    })?;
    let chunks = sqlx::query_as::<_, ChunkRow>(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM node_version_chunks
        WHERE node_id = $1 AND version = $2
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(node_id)
    .bind(version)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(build_node_response(node, chunks)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retention_accepts_only_the_offered_periods() {
        for versions in [None, Some(30), Some(90), Some(365)] {
            for trash in [None, Some(30), Some(90)] {
                assert!(validate_retention(RetentionSettings {
                    versions_days: versions,
                    trash_days: trash,
                })
                .is_ok());
            }
        }
        for settings in [
            RetentionSettings { versions_days: Some(31), trash_days: Some(30) },
            RetentionSettings { versions_days: Some(30), trash_days: Some(365) },
            RetentionSettings { versions_days: Some(0), trash_days: Some(0) },
        ] {
            assert!(validate_retention(settings).is_err());
        }
    }

    #[test]
    fn forever_expiry_is_marked_never() {
        let now = Utc::now();
        assert_eq!(
            expires_at(now, Some(30)),
            (now + Duration::days(30)).timestamp()
        );
        assert_eq!(expires_at(now, None), NEVER_EXPIRES_AT);
    }
}
