//! Sealed packs with what the devices worked out about the photos. Packs never change. Devices add
//! them, and now and then join several into fewer. The contents go through the blobs.
//!
//! The recognition model runs on the devices. The server only hands out its files, if whoever runs it
//! put them there, and the apps accept none but those they know.

use std::{collections::HashSet, io::SeekFrom};

use axum::{
    body::Body,
    extract::{Path, Query, State},
    http::{header, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use tokio::io::AsyncSeekExt;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    error::AppError,
    gc::GC_LOCK_KEY,
    routes::AppState,
    storage::{BlobCheck, StorageError},
};

/// Taken for every change, so that two devices that join the same packs do not both succeed.
const PACKS_LOCK_KEY: i64 = 0x6f70_7364_7073;
/// Room for more than ten million photos in full packs.
const MAX_PACKS: i64 = 10_000;

/// In `<data_dir>/photo-model`, or under the same name in S3 storage.
pub(crate) const MODEL_FILES: [&str; 5] =
    ["pictures.onnx", "pictures.data", "words.onnx", "words.data", "pieces.bin"];

#[derive(Serialize, Deserialize, FromRow)]
struct Pack {
    id: Uuid,
    size_bytes: i64,
}

#[derive(Deserialize)]
struct ChangeRequest {
    add: Vec<Pack>,
    /// Taken away in the same step.
    #[serde(default)]
    replaces: Vec<Uuid>,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new().route(
        "/api/v1/photo-search/packs",
        get(list_packs).post(change_packs).delete(remove_all_packs),
    )
}

pub(crate) fn model_routes() -> Router<AppState> {
    Router::new().route("/api/v1/photo-search/model/{name}", get(get_model_file))
}

#[derive(Deserialize)]
struct Start {
    #[serde(default)]
    from: u64,
}

/// `GET /api/v1/photo-search/model/{name}?from=<byte>` — a file of the model, or the rest of it.
async fn get_model_file(
    State(state): State<AppState>,
    Path(name): Path<String>,
    Query(Start { from }): Query<Start>,
) -> Result<Response, AppError> {
    let missing = || AppError::NotFound("this server does not have the photo search files".to_string());
    // Nothing else can be asked for, wherever a name may point.
    let name = MODEL_FILES.iter().find(|known| **known == name).ok_or_else(missing)?;
    let dir = state.blobs.model_dir();
    let mut file = match tokio::fs::File::open(dir.join(name)).await {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let pieces = state.blobs.s3().ok_or_else(missing)?;
            let key = pieces.key_of(&format!("photo-model/{name}"));
            let size = pieces.bucket().size(&key).await.map_err(StorageError::from)?.ok_or_else(missing)?;
            check_start(from, size)?;
            if from == size {
                return Ok(().into_response());
            }
            let (left, contents) = pieces.bucket().get(&key, from).await.map_err(StorageError::from)?;
            return Ok(file_response(left, Body::from_stream(contents)));
        }
        file => file.map_err(StorageError::Io)?,
    };
    let size = file.metadata().await.map_err(StorageError::Io)?.len();
    check_start(from, size)?;
    file.seek(SeekFrom::Start(from)).await.map_err(StorageError::Io)?;
    Ok(file_response(size - from, Body::from_stream(ReaderStream::new(file))))
}

fn check_start(from: u64, size: u64) -> Result<(), AppError> {
    if from > size { Err(AppError::BadRequest("the file is not that long".to_string())) } else { Ok(()) }
}

fn file_response(size: u64, body: Body) -> Response {
    let headers = [
        (header::CONTENT_TYPE, "application/octet-stream".to_string()),
        (header::CONTENT_LENGTH, size.to_string()),
    ];
    (headers, body).into_response()
}

/// `GET /api/v1/photo-search/packs`
async fn list_packs(State(state): State<AppState>) -> Result<Json<Vec<Pack>>, AppError> {
    let packs = sqlx::query_as(
        "SELECT blob_id AS id, size_bytes FROM photo_search_packs ORDER BY created_at, blob_id",
    )
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(packs))
}

/// `POST /api/v1/photo-search/packs` — add packs whose contents are stored already. With `replaces`,
/// all of it happens or nothing: 409 if one of those is gone, as another device was faster.
/// Repeating a request that succeeded succeeds.
async fn change_packs(
    State(state): State<AppState>,
    Json(req): Json<ChangeRequest>,
) -> Result<StatusCode, AppError> {
    let add: HashSet<Uuid> = req.add.iter().map(|pack| pack.id).collect();
    let replaces: HashSet<Uuid> = req.replaces.iter().copied().collect();
    if add.len() != req.add.len() || replaces.len() != req.replaces.len() || !add.is_disjoint(&replaces) {
        return Err(AppError::BadRequest("each pack may only be named once".to_string()));
    }
    let (add_ids, sizes): (Vec<Uuid>, Vec<i64>) =
        req.add.iter().map(|pack| (pack.id, pack.size_bytes)).unzip();

    let mut tx = state.pool.begin().await?;
    // Held until this transaction ends, so GC cannot delete a blob between the check and the insert.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(PACKS_LOCK_KEY).execute(&mut *tx).await?;

    let known = "SELECT COUNT(*) FROM photo_search_packs WHERE blob_id = ANY($1)";
    let added: i64 = sqlx::query_scalar(known).bind(&add_ids).fetch_one(&mut *tx).await?;
    let left: i64 = sqlx::query_scalar(known).bind(&req.replaces).fetch_one(&mut *tx).await?;
    if added == add_ids.len() as i64 && left == 0 && added > 0 {
        return Ok(StatusCode::NO_CONTENT);
    }
    if added > 0 || left != req.replaces.len() as i64 {
        return Err(AppError::Conflict(
            "another device changed these packs; look at the list again".to_string(),
        ));
    }
    let blobs = add_ids.iter().copied().zip(sizes.iter().copied()).collect();
    if state.blobs.check_blobs(&mut tx, blobs).await? != BlobCheck::default() {
        return Err(AppError::Conflict(
            "the contents of a pack are missing or have another size; send them again".to_string(),
        ));
    }
    sqlx::query("DELETE FROM photo_search_packs WHERE blob_id = ANY($1)")
        .bind(&req.replaces)
        .execute(&mut *tx)
        .await?;
    sqlx::query(
        "INSERT INTO photo_search_packs (blob_id, size_bytes) SELECT * FROM UNNEST($1::uuid[], $2::int8[])",
    )
    .bind(&add_ids)
    .bind(&sizes)
    .execute(&mut *tx)
    .await?;
    let all: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM photo_search_packs").fetch_one(&mut *tx).await?;
    if all > MAX_PACKS {
        return Err(AppError::Conflict("there are too many packs; join them first".to_string()));
    }
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/photo-search/packs` — forget all of it. The usual cleanup removes the contents.
async fn remove_all_packs(State(state): State<AppState>) -> Result<StatusCode, AppError> {
    sqlx::query("DELETE FROM photo_search_packs").execute(&state.pool).await?;
    Ok(StatusCode::NO_CONTENT)
}
