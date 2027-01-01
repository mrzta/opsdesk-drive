//! Sharing a folder that is in somebody's own drive already. A new shared folder is filled with what is in it
//! and stays hidden until everything is there. Then, in one step, it appears and the folder that it came from
//! goes to the trash. Whatever breaks off before that leaves the own drive as it was.
//!
//! The app seals the details of each item anew, for the key of the shared folder. The pieces of the files stay
//! as they are, as each file brings its key and its id along, so the server hands them over by itself.

use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use axum::{
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    Json,
};
use chrono::{DateTime, Utc};
use futures_util::{stream, StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sqlx::{AssertSqlSafe, FromRow};
use uuid::Uuid;

use crate::{
    error::AppError,
    gc::GC_LOCK_KEY,
    history,
    people::{schema, People},
    routes::{decode_b64, fetch_chunks, AppState, ChunkRow, MAX_DETAILS_BYTES},
    storage::{kind_in_use, BlobCheck, BlobStore, StorageError},
};

/// After this long, the app hears how far it is and asks again.
const AT_A_TIME: Duration = Duration::from_secs(8);
const PIECES_AT_ONCE: usize = 8;

/// The owner's drive, if this folder is still being filled by whoever asks. Looking also says that somebody is
/// still at it, see [`crate::shared_folders::tidy`].
async fn filled_by(people: &People, headers: &HeaderMap, folder: Uuid) -> Result<Option<Uuid>, AppError> {
    let who = people.who(headers).await?;
    let owner: Option<Uuid> = sqlx::query_scalar(
        r#"
        UPDATE people SET created_at = NOW()
        WHERE id = $1 AND owner = $2 AND joined_at IS NULL AND removed_at IS NULL RETURNING owner
        "#,
    )
    .bind(folder)
    .bind(who.drive)
    .fetch_optional(&people.main().pool)
    .await?;
    Ok(owner)
}

/// The owner's drive, and the folder that is being filled.
async fn both(people: &People, headers: &HeaderMap, folder: Uuid) -> Result<(Uuid, AppState, AppState), AppError> {
    let not_there = || AppError::NotFound("this folder is not being made any more; start again".to_string());
    let owner = filled_by(people, headers, folder).await?.ok_or_else(not_there)?;
    let own = people.drive(owner).await?.ok_or_else(not_there)?;
    Ok((owner, own, people.opened(folder).await?.state))
}

fn changed() -> AppError {
    AppError::Conflict("something in this folder was changed meanwhile".to_string())
}

#[derive(Deserialize)]
pub(crate) struct Item {
    id: Uuid,
    /// `None` for what was right in the folder that is shared.
    parent_id: Option<Uuid>,
    version: i64,
    /// Sealed for the shared folder.
    encrypted_meta_b64: String,
}

#[derive(Serialize)]
pub(crate) struct Brought {
    /// Pieces that still have to come over. The item is there once this is 0, and until then the app asks again.
    left: usize,
}

#[derive(FromRow)]
struct Original {
    is_dir: bool,
    created_at: DateTime<Utc>,
    contents_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

/// `POST /api/v1/shared-folders/{id}/items`: takes over one item of the own drive, at the version that the app
/// has seen. The folder that it is in has to be there before. Again for the same item, it is replaced.
pub(crate) async fn bring(
    State(people): State<People>,
    Path(folder): Path<Uuid>,
    headers: HeaderMap,
    Json(item): Json<Item>,
) -> Result<Json<Brought>, AppError> {
    let details = decode_b64(&item.encrypted_meta_b64, "encrypted_meta_b64")?;
    if details.is_empty() || details.len() > MAX_DETAILS_BYTES {
        return Err(AppError::BadRequest("the details of this item are missing or too large".to_string()));
    }
    let (_, own, shared) = both(&people, &headers, folder).await?;

    // In one look, so that the pieces are those of this version.
    let mut tx = own.pool.begin().await?;
    let original: Original = sqlx::query_as(
        r#"
        SELECT is_dir, created_at, contents_at, updated_at FROM nodes
        WHERE id = $1 AND version = $2 AND deleted_at IS NULL FOR SHARE
        "#,
    )
    .bind(item.id)
    .bind(item.version)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(changed)?;
    let chunks = fetch_chunks(&mut tx, item.id).await?;
    let preview: Option<(Uuid, i64)> =
        sqlx::query_as("SELECT blob_id, size_bytes FROM photo_previews WHERE node_id = $1")
            .bind(item.id)
            .fetch_optional(&mut *tx)
            .await?;
    tx.commit().await?;

    let left = bring_pieces(&own.blobs, &shared, &chunks).await?;
    if left > 0 {
        return Ok(Json(Brought { left }));
    }
    // Without its small picture, a device makes one later.
    let preview = match preview {
        Some((blob, size)) => {
            bring_piece(&own.blobs, &shared, blob, size).await.is_ok().then_some((blob, size))
        }
        None => None,
    };
    shared.blobs.room().take_details(&shared.pool, details.len()).await?;
    store(&shared, &item, &details, &original, &chunks, preview).await?;
    Ok(Json(Brought { left: 0 }))
}

/// How many are still to come when the time is up.
async fn bring_pieces(from: &BlobStore, to: &AppState, chunks: &[ChunkRow]) -> Result<usize, AppError> {
    let expected: Vec<(Uuid, i64)> = chunks.iter().map(|chunk| (chunk.blob_id, chunk.size_bytes)).collect();
    let missing = to.blobs.not_noted(&mut *to.pool.acquire().await?, expected.clone()).await?;
    let to_bring: Vec<(Uuid, i64)> = expected.into_iter().filter(|(piece, _)| missing.contains(piece)).collect();
    let since = Instant::now();
    let brought: Vec<bool> = stream::iter(to_bring)
        .map(|(piece, size)| async move {
            if since.elapsed() > AT_A_TIME {
                return Ok::<_, AppError>(false);
            }
            bring_piece(from, to, piece, size).await?;
            Ok(true)
        })
        .buffer_unordered(PIECES_AT_ONCE)
        .try_collect()
        .await?;
    Ok(brought.into_iter().filter(|there| !there).count())
}

async fn bring_piece(from: &BlobStore, to: &AppState, piece: Uuid, size: i64) -> Result<(), AppError> {
    let staged = match to.blobs.stage_from(from, piece).await {
        Ok(staged) if i64::try_from(staged.size_bytes()) == Ok(size) => staged,
        Ok(_) | Err(StorageError::NotFound) => {
            return Err(AppError::BadRequest("the server has lost a part of this file".to_string()));
        }
        Err(err) => return Err(err.into()),
    };
    let mut tx = to.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    to.blobs.place(&mut tx, staged, piece).await?;
    tx.commit().await?;
    to.blobs.sync_name(piece).await?;
    Ok(())
}

/// With the dates that it had. Nobody sees the folder yet, so there is no history to keep of it.
async fn store(
    to: &AppState,
    item: &Item,
    details: &[u8],
    original: &Original,
    chunks: &[ChunkRow],
    preview: Option<(Uuid, i64)>,
) -> Result<(), AppError> {
    let mut tx = to.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    let expected = chunks.iter().map(|chunk| (chunk.blob_id, chunk.size_bytes)).collect();
    if to.blobs.check_blobs(&mut tx, expected).await? != BlobCheck::default() {
        return Err(changed());
    }
    if let Some(parent) = item.parent_id {
        let there: Option<bool> = sqlx::query_scalar("SELECT is_dir FROM nodes WHERE id = $1 FOR SHARE")
            .bind(parent)
            .fetch_optional(&mut *tx)
            .await?;
        if there != Some(true) || parent == item.id {
            return Err(AppError::BadRequest("the folder of this item has to come first".to_string()));
        }
    }
    sqlx::query(
        r#"
        INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, version, created_at, contents_at, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT (id) DO UPDATE SET
            parent_id = EXCLUDED.parent_id, is_dir = EXCLUDED.is_dir, encrypted_meta = EXCLUDED.encrypted_meta,
            version = EXCLUDED.version, created_at = EXCLUDED.created_at, contents_at = EXCLUDED.contents_at,
            updated_at = EXCLUDED.updated_at
        "#,
    )
    .bind(item.id)
    .bind(item.parent_id)
    .bind(original.is_dir)
    .bind(details)
    .bind(item.version)
    .bind(original.created_at)
    .bind(original.contents_at)
    .bind(original.updated_at)
    .execute(&mut *tx)
    .await?;
    for table in ["file_chunks", "photo_previews"] {
        sqlx::query(AssertSqlSafe(format!("DELETE FROM {table} WHERE node_id = $1")))
            .bind(item.id)
            .execute(&mut *tx)
            .await?;
    }
    let (indices, (blobs, sizes)): (Vec<i32>, (Vec<Uuid>, Vec<i64>)) =
        chunks.iter().map(|chunk| (chunk.chunk_index, (chunk.blob_id, chunk.size_bytes))).unzip();
    sqlx::query(
        r#"
        INSERT INTO file_chunks (node_id, chunk_index, blob_id, size_bytes)
        SELECT $1, * FROM UNNEST($2::int4[], $3::uuid[], $4::int8[])
        "#,
    )
    .bind(item.id)
    .bind(indices)
    .bind(blobs)
    .bind(sizes)
    .execute(&mut *tx)
    .await?;
    if let Some((blob, size)) = preview {
        sqlx::query("INSERT INTO photo_previews (node_id, blob_id, size_bytes) VALUES ($1, $2, $3)")
            .bind(item.id)
            .bind(blob)
            .bind(size)
            .execute(&mut *tx)
            .await?;
    }
    history::lock_events(&mut tx).await?;
    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(item.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

/// `DELETE /api/v1/shared-folders/{id}/items`: gives up. Never takes away a folder that is finished, as its app may
/// not have heard of that.
pub(crate) async fn give_up(
    State(people): State<People>,
    Path(folder): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let who = people.who(&headers).await?;
    // In one statement with the question whether it is finished, which it may be this very moment.
    let gone = sqlx::query(
        "UPDATE people SET removed_at = NOW() WHERE id = $1 AND owner = $2 AND joined_at IS NULL AND removed_at IS NULL",
    )
    .bind(folder)
    .bind(who.drive)
    .execute(&people.main().pool)
    .await?;
    if gone.rows_affected() == 0 {
        return Err(AppError::NotFound("this folder is not being made any more".to_string()));
    }
    people.remove(folder).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub(crate) struct Finish {
    /// The folder in the own drive.
    from: Uuid,
}

#[derive(FromRow)]
struct There {
    id: Uuid,
    parent_id: Option<Uuid>,
    version: i64,
}

/// `POST /api/v1/shared-folders/{id}/finish`: shows the folder and moves the one that it came from to the trash,
/// both or neither. 409 if something in that one is not here yet as it is there.
pub(crate) async fn finish(
    State(people): State<People>,
    Path(folder): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<Finish>,
) -> Result<StatusCode, AppError> {
    // Everything that is not in the trash. An item that its own folder is inside of comes once.
    const INSIDE: &str = r#"
        WITH RECURSIVE inside AS (
            SELECT id, parent_id, version FROM nodes WHERE id = $1 AND is_dir AND deleted_at IS NULL
            UNION
            SELECT n.id, n.parent_id, n.version FROM nodes n JOIN inside ON n.parent_id = inside.id
            WHERE n.deleted_at IS NULL
        )
        SELECT id, parent_id, version FROM inside
    "#;
    let (owner, own, to) = both(&people, &headers, folder).await?;
    let shared = schema(folder);
    // On a connection for the own drive. The tables of the other one are named in full.
    let mut tx = own.pool.begin().await?;
    // Until this transaction ends, the files of the server do not move to S3 storage. That leaves out the pieces of a
    // folder that is not finished, so if it happened since those came over, they are missing now.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    if kind_in_use(&mut tx).await? != to.blobs.room().kind() {
        return Err(StorageError::Moved.into());
    }
    let lacks_pieces = to.blobs.s3().is_some()
        && sqlx::query_scalar(AssertSqlSafe(format!(
            "SELECT EXISTS (SELECT 1 FROM {shared}.file_chunks c WHERE NOT EXISTS
                 (SELECT 1 FROM {shared}.pieces p WHERE p.blob_id = c.blob_id AND p.size_bytes = c.size_bytes))"
        )))
        .fetch_one(&mut *tx)
        .await?;
    if lacks_pieces {
        return Err(AppError::NotFound("the files of the server were moved meanwhile; start again".to_string()));
    }
    // Nothing comes back into it from the trash until this is done. It would be in neither folder then.
    history::lock_trash(&mut tx).await?;
    let seen: Vec<There> = sqlx::query_as(INSIDE).bind(req.from).fetch_all(&mut *tx).await?;
    let ids: Vec<Uuid> = seen.iter().map(|item| item.id).collect();
    // From here on nothing in it changes, and nothing is put into it. What was, in between, shows below.
    sqlx::query("SELECT id FROM nodes WHERE id = ANY($1) ORDER BY id FOR UPDATE").bind(ids).execute(&mut *tx).await?;
    let inside: Vec<There> = sqlx::query_as(INSIDE).bind(req.from).fetch_all(&mut *tx).await?;
    if inside.is_empty() {
        return Err(AppError::NotFound("the folder to share is not in your drive any more".to_string()));
    }
    let brought: Vec<There> =
        sqlx::query_as(AssertSqlSafe(format!("SELECT id, parent_id, version FROM {shared}.nodes")))
            .fetch_all(&mut *tx)
            .await?;
    let brought: HashMap<Uuid, There> = brought.into_iter().map(|item| (item.id, item)).collect();
    let all_there = inside.iter().filter(|item| item.id != req.from).all(|item| {
        let parent = item.parent_id.filter(|parent| *parent != req.from);
        brought.get(&item.id).is_some_and(|it| (it.version, it.parent_id) == (item.version, parent))
    });
    if !all_there {
        return Err(changed());
    }
    // What was deleted or taken out of the folder since it was brought over. Nothing that stays is in it.
    let wanted: HashSet<Uuid> = inside.iter().map(|item| item.id).filter(|id| *id != req.from).collect();
    let too_many: Vec<Uuid> = brought.into_keys().filter(|id| !wanted.contains(id)).collect();
    sqlx::query(AssertSqlSafe(format!("DELETE FROM {shared}.nodes WHERE id = ANY($1)")))
        .bind(too_many)
        .execute(&mut *tx)
        .await?;

    // As the apps move a folder to the trash: the innermost first.
    let ids: Vec<Uuid> = inside.iter().rev().map(|item| item.id).collect();
    sqlx::query("UPDATE nodes SET deleted_at = NOW(), updated_at = NOW() WHERE id = ANY($1)")
        .bind(&ids)
        .execute(&mut *tx)
        .await?;
    let shown = sqlx::query(
        r#"
        UPDATE public.people SET joined_at = NOW()
        WHERE id = $1 AND owner = $2 AND joined_at IS NULL AND removed_at IS NULL
        "#,
    )
    .bind(folder)
    .bind(owner)
    .execute(&mut *tx)
    .await?;
    if shown.rows_affected() == 0 {
        return Err(AppError::NotFound("this folder is not being made any more; start again".to_string()));
    }
    history::lock_events(&mut tx).await?;
    sqlx::query(
        r#"
        INSERT INTO sync_events (node_id, action)
        SELECT id, 'DELETE' FROM UNNEST($1::uuid[]) WITH ORDINALITY AS t(id, position) ORDER BY position
        "#,
    )
    .bind(&ids)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
