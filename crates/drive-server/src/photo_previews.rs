//! Small sealed pictures of the photos and videos. The devices make them, and only they can open them.

use std::convert::Infallible;

use axum::{
    body::Bytes,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, StatusCode},
    response::IntoResponse,
    routing::{get, put},
    Json, Router,
};
use chrono::{DateTime, Utc};
use futures_util::{stream, StreamExt};
use serde::Deserialize;
use tokio::io::AsyncReadExt;
use uuid::Uuid;

use crate::{error::AppError, gc::GC_LOCK_KEY, routes::AppState, storage::StorageError};

const LARGEST: usize = 64 * 1024 + 256;
/// So that an answer stays below 8 MiB.
const MOST_AT_ONCE: usize = 120;
const FILES_AT_ONCE: usize = 16;

#[derive(Deserialize)]
struct Wanted {
    ids: Vec<Uuid>,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/photo-previews", get(list_previews).post(get_previews))
        .route(
            "/api/v1/photo-previews/{node_id}",
            put(put_preview).layer(DefaultBodyLimit::max(LARGEST)),
        )
}

/// `GET /api/v1/photo-previews` — the files that have one.
async fn list_previews(State(state): State<AppState>) -> Result<Json<Vec<Uuid>>, AppError> {
    Ok(Json(sqlx::query_scalar("SELECT node_id FROM photo_previews").fetch_all(&state.pool).await?))
}

/// `POST /api/v1/photo-previews` — those of up to 120 files, one after the other: the id of the file
/// in 16 bytes, the length in 4 (big-endian), and the sealed picture. Files without one are left out.
async fn get_previews(
    State(state): State<AppState>,
    Json(wanted): Json<Wanted>,
) -> Result<impl IntoResponse, AppError> {
    if wanted.ids.len() > MOST_AT_ONCE {
        return Err(AppError::BadRequest(format!("at most {MOST_AT_ONCE} at once")));
    }
    let found: Vec<(Uuid, Uuid)> =
        sqlx::query_as("SELECT node_id, blob_id FROM photo_previews WHERE node_id = ANY($1)")
            .bind(&wanted.ids)
            .fetch_all(&state.pool)
            .await?;
    let read = |(node_id, blob_id): (Uuid, Uuid)| {
        let blobs = &state.blobs;
        async move {
            let sealed = async {
                let (mut file, size) = blobs.get(blob_id).await?;
                let mut sealed = Vec::with_capacity(size as usize);
                file.read_to_end(&mut sealed).await?;
                Ok::<_, StorageError>(sealed)
            };
            (node_id, blob_id, sealed.await)
        }
    };
    let mut parts = stream::iter(found).map(read).buffered(FILES_AT_ONCE);
    let mut answer = Vec::new();
    while let Some((id, blob_id, sealed)) = parts.next().await {
        let sealed = match sealed {
            // The disk lost it, or a newer one took its place just now. The devices can make it again, if
            // the list does not name it any more.
            Err(StorageError::NotFound) => {
                sqlx::query("DELETE FROM photo_previews WHERE node_id = $1 AND blob_id = $2")
                    .bind(id)
                    .bind(blob_id)
                    .execute(&state.pool)
                    .await?;
                continue;
            }
            sealed => sealed?,
        };
        answer.extend_from_slice(id.as_bytes());
        answer.extend_from_slice(&(sealed.len() as u32).to_be_bytes());
        answer.extend_from_slice(&sealed);
    }
    Ok(([(header::CONTENT_TYPE, "application/octet-stream")], answer))
}

#[derive(Deserialize)]
struct Made {
    /// From contents that changed then. 409 if there are newer ones, which it would not fit.
    contents_at: Option<i64>,
}

/// `PUT /api/v1/photo-previews/{node_id}?contents_at=…` — store one, or replace the one that is there.
/// The usual cleanup removes the replaced one.
async fn put_preview(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
    Query(made): Query<Made>,
    sealed: Bytes,
) -> Result<StatusCode, AppError> {
    if sealed.is_empty() {
        return Err(AppError::BadRequest("the preview is empty".to_string()));
    }
    let staged = state.blobs.stage(stream::iter([Ok::<_, Infallible>(sealed)])).await?;
    let mut tx = state.pool.begin().await?;
    // Keeps garbage collection away until the table names the blob.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    // The lock keeps the file from being deleted for good at the same moment.
    let changed: Option<DateTime<Utc>> = sqlx::query_scalar(
        "SELECT contents_at FROM nodes WHERE id = $1 AND NOT is_dir AND purged_at IS NULL FOR SHARE",
    )
    .bind(node_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(changed) = changed else {
        return Err(AppError::NotFound(format!("file {node_id} not found")));
    };
    if made.contents_at.is_some_and(|at| at != changed.timestamp()) {
        return Err(AppError::Conflict("the file has other contents by now".to_string()));
    }
    let blob_id = Uuid::new_v4();
    let stored = state.blobs.place(staged, blob_id).await?;
    sqlx::query(
        r#"
        INSERT INTO photo_previews (node_id, blob_id, size_bytes) VALUES ($1, $2, $3)
        ON CONFLICT (node_id) DO UPDATE SET blob_id = EXCLUDED.blob_id, size_bytes = EXCLUDED.size_bytes
        "#,
    )
    .bind(node_id)
    .bind(blob_id)
    .bind(stored.size_bytes as i64)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
