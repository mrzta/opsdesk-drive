use std::collections::HashMap;

use axum::{
    body::{Body, Bytes},
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE_NO_PAD as B64_URL},
    Engine,
};
use chrono::{DateTime, Utc};
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{error::AppError, routes::AppState};

const CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-{}'; style-src 'nonce-{}'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

const CHUNK_SIZE: u64 = 1024 * 1024;
const ENVELOPE_VERSION: u8 = 1;
const ENVELOPE_OVERHEAD: u64 = 1 + 12 + 16;
const MAX_CHUNK_BODY_BYTES: usize = (1024 * 1024 + 29) as usize;
const X25519_KEY_LEN: usize = 32;
/// The vault's public key: an ML-KEM-1024 key followed by an X25519 key.
const VAULT_KEY_LEN: usize = 1568 + X25519_KEY_LEN;
const MAX_REQUEST_FILE_BYTES: i64 = 1 << 40;
const MAX_REQUEST_FILES: i32 = 10_000;

#[derive(Debug, Deserialize)]
struct CreateFileRequestRequest {
    folder_id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
    #[serde(default)]
    expires_at: Option<i64>,
}

#[derive(Debug, Serialize)]
struct FileRequestSummary {
    id: Uuid,
    folder_id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
    expires_at: Option<i64>,
    created_at: i64,
    uploads_received: i64,
    uploads_pending: i64,
    /// Accepts no more files, but has some that were not fetched yet.
    ended: bool,
}

#[derive(FromRow)]
struct SummaryRow {
    id: Uuid,
    folder_id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
    expires_at: Option<DateTime<Utc>>,
    created_at: DateTime<Utc>,
    uploads_received: i64,
    uploads_pending: i64,
    /// Accepts no more files, but has some that were not fetched yet.
    ended: bool,
}

#[derive(Debug, Serialize)]
struct PublicFileRequestResponse {
    id: Uuid,
    public_key_b64: String,
    /// The end of the same key, for apps from before file requests were post-quantum.
    x25519_public_key_b64: String,
    max_file_bytes: i64,
    max_files: i32,
    remaining_files: i64,
    expires_at: Option<i64>,
}

#[derive(FromRow)]
struct ActiveRequestRow {
    id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Deserialize)]
struct CreateUploadRequest {
    id: Uuid,
    encrypted_meta_b64: String,
    size_bytes: u64,
    chunk_count: u32,
}

#[derive(Debug, Serialize)]
struct CreateUploadResponse {
    id: Uuid,
    chunk_count: u32,
}

#[derive(FromRow)]
struct LockedRequestRow {
    max_file_bytes: i64,
    max_files: i32,
    expires_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    is_dir: bool,
    deleted_at: Option<DateTime<Utc>>,
    purged_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct LockedUploadRow {
    size_bytes: i64,
    chunk_count: i32,
    completed_at: Option<DateTime<Utc>>,
    acknowledged_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
    expires_at: Option<DateTime<Utc>>,
    is_dir: bool,
    deleted_at: Option<DateTime<Utc>>,
    purged_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Serialize)]
struct UploadChunkResponse {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Debug, Serialize)]
struct PendingUploadResponse {
    id: Uuid,
    encrypted_meta_b64: String,
    size_bytes: i64,
    chunk_count: i32,
    created_at: i64,
    chunks: Vec<UploadChunkResponse>,
}

#[derive(Debug, Serialize)]
struct FileRequestUploadsResponse {
    request_id: Uuid,
    folder_id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
    uploads: Vec<PendingUploadResponse>,
}

#[derive(FromRow)]
struct RequestHeaderRow {
    id: Uuid,
    folder_id: Uuid,
    max_file_bytes: i64,
    max_files: i32,
}

#[derive(FromRow)]
struct UploadRow {
    id: Uuid,
    encrypted_meta: Vec<u8>,
    size_bytes: i64,
    chunk_count: i32,
    created_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct UploadChunkRow {
    upload_id: Uuid,
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/r/{request_id}", get(request_page))
        .route("/api/v1/request/{request_id}", get(public_request))
        .route("/api/v1/request/{request_id}/uploads", post(create_upload))
        .route(
            "/api/v1/request/{request_id}/uploads/{upload_id}/chunks/{chunk_index}",
            put(put_upload_chunk),
        )
        .route(
            "/api/v1/request/{request_id}/uploads/{upload_id}/complete",
            post(complete_upload),
        )
}

pub fn protected_routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/file-requests",
            get(list_file_requests).post(create_file_request),
        )
        .route(
            "/api/v1/file-requests/{request_id}",
            axum::routing::delete(disable_file_request),
        )
        .route(
            "/api/v1/file-requests/{request_id}/uploads",
            get(list_request_uploads),
        )
        .route(
            "/api/v1/file-requests/{request_id}/uploads/{upload_id}",
            axum::routing::delete(acknowledge_upload),
        )
}

async fn request_page(Path(request_id): Path<Uuid>) -> Response {
    let mut nonce = [0u8; 16];
    SysRng
        .try_fill_bytes(&mut nonce)
        .expect("OS random number generator failed");
    let nonce_b64 = B64_URL.encode(nonce);
    let csp = CSP_TEMPLATE.replace("{}", &nonce_b64);
    let html = include_str!("../static/request.html")
        .replace("__REQUEST_ID__", &request_id.to_string())
        .replace("__CSP_NONCE__", &nonce_b64)
        .replace("__REQUEST_CRYPTO__", include_str!("../static/request-crypto.js"));
    let mut response = (
        StatusCode::OK,
        [(
            header::CONTENT_TYPE,
            HeaderValue::from_static("text/html; charset=utf-8"),
        )],
        html,
    )
        .into_response();
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&csp).expect("valid CSP header"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    response
}

fn request_is_active(
    revoked_at: Option<&DateTime<Utc>>,
    expires_at: Option<&DateTime<Utc>>,
    is_dir: bool,
    deleted_at: Option<&DateTime<Utc>>,
    purged_at: Option<&DateTime<Utc>>,
) -> bool {
    revoked_at.is_none()
        && is_dir
        && deleted_at.is_none()
        && purged_at.is_none()
        && match expires_at {
            Some(expires) => expires > &Utc::now(),
            None => true,
        }
}

fn expected_chunk_count(size_bytes: u64) -> Option<u32> {
    if size_bytes == 0 {
        return Some(0);
    }
    let chunks = (size_bytes - 1) / CHUNK_SIZE + 1;
    u32::try_from(chunks).ok()
}

fn expected_chunk_plaintext_len(
    size_bytes: u64,
    chunk_count: u32,
    chunk_index: i32,
) -> Option<u64> {
    if chunk_count == 0 {
        return None;
    }
    let index = u32::try_from(chunk_index).ok()?;
    if index >= chunk_count {
        return None;
    }
    if index + 1 < chunk_count {
        return Some(CHUNK_SIZE);
    }
    let full = u64::from(chunk_count - 1).checked_mul(CHUNK_SIZE)?;
    let last = size_bytes.checked_sub(full)?;
    (last > 0 && last <= CHUNK_SIZE).then_some(last)
}

async fn public_request(
    State(state): State<AppState>,
    Path(request_id): Path<Uuid>,
) -> Result<Json<PublicFileRequestResponse>, AppError> {
    let request: ActiveRequestRow = sqlx::query_as(
        r#"
        SELECT id, max_file_bytes, max_files, expires_at
        FROM active_file_requests
        WHERE id = $1
        "#,
    )
    .bind(request_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| {
        AppError::NotFound("this file request does not exist or no longer accepts files".to_string())
    })?;

    let public_key: Option<Vec<u8>> =
        sqlx::query_scalar::<_, Option<Vec<u8>>>(
            "SELECT pq_public_key FROM key_store WHERE id = 'default'",
        )
        .fetch_optional(&state.pool)
        .await?
        .flatten();
    let public_key = public_key
        .filter(|bytes| bytes.len() == VAULT_KEY_LEN)
        .ok_or_else(|| {
            AppError::ServiceUnavailable("vault has no public key for file requests".to_string())
        })?;

    let received: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM file_request_uploads WHERE request_id = $1")
            .bind(request_id)
            .fetch_one(&state.pool)
            .await?;

    Ok(Json(PublicFileRequestResponse {
        id: request.id,
        public_key_b64: B64_STANDARD.encode(&public_key),
        x25519_public_key_b64: B64_STANDARD.encode(&public_key[VAULT_KEY_LEN - X25519_KEY_LEN..]),
        max_file_bytes: request.max_file_bytes,
        max_files: request.max_files,
        remaining_files: (i64::from(request.max_files) - received).max(0),
        expires_at: request.expires_at.map(|dt| dt.timestamp()),
    }))
}

async fn create_upload(
    State(state): State<AppState>,
    Path(request_id): Path<Uuid>,
    Json(req): Json<CreateUploadRequest>,
) -> Result<(StatusCode, Json<CreateUploadResponse>), AppError> {
    let encrypted_meta = B64_STANDARD
        .decode(req.encrypted_meta_b64.as_bytes())
        .map_err(|_| AppError::BadRequest("invalid encrypted_meta_b64".to_string()))?;
    if encrypted_meta.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_meta_b64 must not be empty".to_string(),
        ));
    }
    let expected_chunks = expected_chunk_count(req.size_bytes)
        .ok_or_else(|| AppError::BadRequest("file is too large".to_string()))?;
    if req.chunk_count != expected_chunks {
        return Err(AppError::BadRequest(
            "chunk_count does not match size_bytes".to_string(),
        ));
    }
    let size_bytes = i64::try_from(req.size_bytes)
        .map_err(|_| AppError::BadRequest("file is too large".to_string()))?;
    let chunk_count = i32::try_from(req.chunk_count)
        .map_err(|_| AppError::BadRequest("file is too large".to_string()))?;

    let mut tx = state.pool.begin().await?;
    let request: Option<LockedRequestRow> = sqlx::query_as(
        r#"
        SELECT r.max_file_bytes, r.max_files, r.expires_at, r.revoked_at,
               n.is_dir, n.deleted_at, n.purged_at
        FROM file_requests r
        JOIN nodes n ON n.id = r.folder_id
        WHERE r.id = $1
        FOR UPDATE OF r
        "#,
    )
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?;
    let request = request
        .filter(|r| {
            request_is_active(
                r.revoked_at.as_ref(),
                r.expires_at.as_ref(),
                r.is_dir,
                r.deleted_at.as_ref(),
                r.purged_at.as_ref(),
            )
        })
        .ok_or_else(|| {
            AppError::NotFound(
                "this file request does not exist or no longer accepts files".to_string(),
            )
        })?;

    let max_file_bytes = u64::try_from(request.max_file_bytes)
        .map_err(|_| AppError::ServiceUnavailable("file request limit is damaged".to_string()))?;
    if req.size_bytes > max_file_bytes {
        return Err(AppError::BadRequest(format!(
            "file exceeds this request's size limit of {max_file_bytes} bytes"
        )));
    }

    let uploads: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM file_request_uploads WHERE request_id = $1")
            .bind(request_id)
            .fetch_one(&mut *tx)
            .await?;
    if uploads >= i64::from(request.max_files) {
        return Err(AppError::Conflict(
            "this file request has reached its file limit".to_string(),
        ));
    }
    let id_exists: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM file_request_uploads WHERE id = $1)")
            .bind(req.id)
            .fetch_one(&mut *tx)
            .await?;
    if id_exists {
        return Err(AppError::Conflict(
            "an upload with this id already exists".to_string(),
        ));
    }

    sqlx::query(
        r#"
        INSERT INTO file_request_uploads
            (id, request_id, encrypted_meta, size_bytes, chunk_count)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(req.id)
    .bind(request_id)
    .bind(&encrypted_meta)
    .bind(size_bytes)
    .bind(chunk_count)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(CreateUploadResponse {
            id: req.id,
            chunk_count: req.chunk_count,
        }),
    ))
}

async fn put_upload_chunk(
    State(state): State<AppState>,
    Path((request_id, upload_id, chunk_index)): Path<(Uuid, Uuid, i32)>,
    body: Body,
) -> Result<StatusCode, AppError> {
    let bytes = axum::body::to_bytes(body, MAX_CHUNK_BODY_BYTES)
        .await
        .map_err(|_| AppError::BadRequest("chunk exceeds the maximum chunk size".to_string()))?;

    // Checked first, so that nothing is stored for a request that is refused anyway. The database is
    // not kept waiting for the disk.
    check_chunk(&mut *state.pool.acquire().await?, (request_id, upload_id, chunk_index), &bytes)
        .await?;
    let blob_id = Uuid::new_v4();
    let stream = futures_util::stream::iter([Ok::<Bytes, std::io::Error>(bytes.clone())]);
    let stored = state.blobs.put(blob_id, stream).await?;

    let recorded = record_chunk(
        &state,
        (request_id, upload_id, chunk_index),
        &bytes,
        (blob_id, stored.size_bytes),
    )
    .await;
    // After a database error the chunk may be on record all the same. Garbage collection can tell.
    if matches!(&recorded, Err(err) if !matches!(err, AppError::Database(_))) {
        state.blobs.delete(blob_id).await?;
    }
    recorded?;

    Ok(StatusCode::CREATED)
}

async fn record_chunk(
    state: &AppState,
    chunk: (Uuid, Uuid, i32),
    bytes: &Bytes,
    (blob_id, size_bytes): (Uuid, u64),
) -> Result<(), AppError> {
    let mut tx = state.pool.begin().await?;
    check_chunk(&mut tx, chunk, bytes).await?;
    let size_bytes = i64::try_from(size_bytes)
        .map_err(|_| AppError::ServiceUnavailable("chunk size overflow".to_string()))?;
    sqlx::query(
        r#"
        INSERT INTO file_request_upload_chunks (upload_id, chunk_index, blob_id, size_bytes)
        VALUES ($1, $2, $3, $4)
        "#,
    )
    .bind(chunk.1)
    .bind(chunk.2)
    .bind(blob_id)
    .bind(size_bytes)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(())
}

/// Whether the upload still wants this chunk. Inside a transaction, the upload stays locked.
async fn check_chunk(
    conn: &mut PgConnection,
    (request_id, upload_id, chunk_index): (Uuid, Uuid, i32),
    bytes: &Bytes,
) -> Result<(), AppError> {
    let upload: Option<LockedUploadRow> = sqlx::query_as(
        r#"
        SELECT u.size_bytes, u.chunk_count, u.completed_at, u.acknowledged_at,
               r.revoked_at, r.expires_at, n.is_dir, n.deleted_at, n.purged_at
        FROM file_request_uploads u
        JOIN file_requests r ON r.id = u.request_id
        JOIN nodes n ON n.id = r.folder_id
        WHERE u.id = $1 AND u.request_id = $2
        FOR UPDATE OF u
        "#,
    )
    .bind(upload_id)
    .bind(request_id)
    .fetch_optional(&mut *conn)
    .await?;
    let upload = upload
        .filter(|u| {
            request_is_active(
                u.revoked_at.as_ref(),
                u.expires_at.as_ref(),
                u.is_dir,
                u.deleted_at.as_ref(),
                u.purged_at.as_ref(),
            )
        })
        .ok_or_else(|| {
            AppError::NotFound(
                "this file request does not exist or no longer accepts files".to_string(),
            )
        })?;
    if upload.acknowledged_at.is_some() {
        return Err(AppError::Conflict(
            "this upload has already been received".to_string(),
        ));
    }
    if upload.completed_at.is_some() {
        return Err(AppError::Conflict(
            "this upload has already been completed".to_string(),
        ));
    }

    let size_bytes = u64::try_from(upload.size_bytes)
        .map_err(|_| AppError::ServiceUnavailable("upload size is damaged".to_string()))?;
    let chunk_count = u32::try_from(upload.chunk_count)
        .map_err(|_| AppError::ServiceUnavailable("upload chunk count is damaged".to_string()))?;
    let plaintext_len = expected_chunk_plaintext_len(size_bytes, chunk_count, chunk_index)
        .ok_or_else(|| AppError::BadRequest("chunk index is out of range".to_string()))?;
    let expected_len = plaintext_len
        .checked_add(ENVELOPE_OVERHEAD)
        .ok_or_else(|| AppError::BadRequest("chunk size overflow".to_string()))?;
    if bytes.len() as u64 != expected_len {
        return Err(AppError::BadRequest(format!(
            "chunk has the wrong size: expected {expected_len} bytes"
        )));
    }
    if bytes.first().copied() != Some(ENVELOPE_VERSION) {
        return Err(AppError::BadRequest(
            "chunk has an unknown encryption envelope version".to_string(),
        ));
    }

    let duplicate: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM file_request_upload_chunks WHERE upload_id = $1 AND chunk_index = $2)",
    )
    .bind(upload_id)
    .bind(chunk_index)
    .fetch_one(&mut *conn)
    .await?;
    if duplicate {
        return Err(AppError::Conflict(
            "this chunk has already been uploaded".to_string(),
        ));
    }
    Ok(())
}

async fn complete_upload(
    State(state): State<AppState>,
    Path((request_id, upload_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let upload: Option<LockedUploadRow> = sqlx::query_as(
        r#"
        SELECT u.size_bytes, u.chunk_count, u.completed_at, u.acknowledged_at,
               r.revoked_at, r.expires_at, n.is_dir, n.deleted_at, n.purged_at
        FROM file_request_uploads u
        JOIN file_requests r ON r.id = u.request_id
        JOIN nodes n ON n.id = r.folder_id
        WHERE u.id = $1 AND u.request_id = $2
        FOR UPDATE OF u
        "#,
    )
    .bind(upload_id)
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?;
    let upload = upload
        .filter(|u| {
            request_is_active(
                u.revoked_at.as_ref(),
                u.expires_at.as_ref(),
                u.is_dir,
                u.deleted_at.as_ref(),
                u.purged_at.as_ref(),
            )
        })
        .ok_or_else(|| {
            AppError::NotFound(
                "this file request does not exist or no longer accepts files".to_string(),
            )
        })?;
    if upload.acknowledged_at.is_some() {
        return Err(AppError::Conflict(
            "this upload has already been received".to_string(),
        ));
    }
    if upload.completed_at.is_some() {
        return Ok(StatusCode::NO_CONTENT);
    }

    let (count, first, last): (i64, Option<i32>, Option<i32>) = sqlx::query_as(
        "SELECT COUNT(*), MIN(chunk_index), MAX(chunk_index) FROM file_request_upload_chunks WHERE upload_id = $1",
    )
    .bind(upload_id)
    .fetch_one(&mut *tx)
    .await?;
    let expected = i64::from(upload.chunk_count);
    let complete = if upload.chunk_count == 0 {
        count == 0
    } else {
        count == expected && first == Some(0) && last == Some(upload.chunk_count - 1)
    };
    if !complete {
        return Err(AppError::Conflict(
            "this upload does not have all of its chunks".to_string(),
        ));
    }

    sqlx::query("UPDATE file_request_uploads SET completed_at = NOW() WHERE id = $1")
        .bind(upload_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn create_file_request(
    State(state): State<AppState>,
    Json(req): Json<CreateFileRequestRequest>,
) -> Result<(StatusCode, Json<FileRequestSummary>), AppError> {
    if req.max_file_bytes <= 0 || req.max_file_bytes > MAX_REQUEST_FILE_BYTES {
        return Err(AppError::BadRequest(format!(
            "max_file_bytes must be between 1 and {MAX_REQUEST_FILE_BYTES}"
        )));
    }
    if req.max_files <= 0 || req.max_files > MAX_REQUEST_FILES {
        return Err(AppError::BadRequest(format!(
            "max_files must be between 1 and {MAX_REQUEST_FILES}"
        )));
    }
    let expires_at = match req.expires_at {
        Some(seconds) => {
            let dt = DateTime::from_timestamp(seconds, 0)
                .ok_or_else(|| AppError::BadRequest("invalid expires_at".to_string()))?;
            if dt <= Utc::now() {
                return Err(AppError::BadRequest(
                    "expires_at must be in the future".to_string(),
                ));
            }
            Some(dt)
        }
        None => None,
    };

    let mut tx = state.pool.begin().await?;
    #[allow(clippy::type_complexity)]
    let folder: Option<(bool, Option<DateTime<Utc>>, Option<DateTime<Utc>>)> = sqlx::query_as(
        "SELECT is_dir, deleted_at, purged_at FROM nodes WHERE id = $1",
    )
    .bind(req.folder_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some((is_dir, deleted_at, purged_at)) = folder else {
        return Err(AppError::NotFound(format!(
            "folder {} not found",
            req.folder_id
        )));
    };
    if !is_dir || deleted_at.is_some() || purged_at.is_some() {
        return Err(AppError::BadRequest(
            "a file request needs a live folder".to_string(),
        ));
    }
    let public_key: Option<Vec<u8>> =
        sqlx::query_scalar::<_, Option<Vec<u8>>>(
            "SELECT pq_public_key FROM key_store WHERE id = 'default'",
        )
        .fetch_optional(&mut *tx)
        .await?
        .flatten();
    if public_key.is_none_or(|bytes| bytes.len() != VAULT_KEY_LEN) {
        return Err(AppError::Conflict(
            "vault has no public key for file requests".to_string(),
        ));
    }

    let id = Uuid::new_v4();
    let expires_timestamp = expires_at.as_ref().map(|dt| dt.timestamp());
    let created_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO file_requests (id, folder_id, max_file_bytes, max_files, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        RETURNING created_at
        "#,
    )
    .bind(id)
    .bind(req.folder_id)
    .bind(req.max_file_bytes)
    .bind(req.max_files)
    .bind(expires_at)
    .fetch_one(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(FileRequestSummary {
            id,
            folder_id: req.folder_id,
            max_file_bytes: req.max_file_bytes,
            max_files: req.max_files,
            expires_at: expires_timestamp,
            created_at: created_at.timestamp(),
            uploads_received: 0,
            uploads_pending: 0,
            ended: false,
        }),
    ))
}

async fn list_file_requests(
    State(state): State<AppState>,
) -> Result<Json<Vec<FileRequestSummary>>, AppError> {
    let rows: Vec<SummaryRow> = sqlx::query_as(
        r#"
        SELECT r.id, r.folder_id, r.max_file_bytes, r.max_files, r.expires_at, r.created_at,
               (SELECT COUNT(*) FROM file_request_uploads u WHERE u.request_id = r.id)
                   AS uploads_received,
               (SELECT COUNT(*) FROM file_request_uploads u
                WHERE u.request_id = r.id
                  AND u.completed_at IS NOT NULL
                  AND u.acknowledged_at IS NULL) AS uploads_pending,
               r.id NOT IN (SELECT id FROM active_file_requests) AS ended
        FROM file_requests r
        WHERE r.id IN (SELECT id FROM active_file_requests)
           -- Somebody has sent something that the owner has not fetched yet.
           OR EXISTS (SELECT 1 FROM file_request_uploads u
                      WHERE u.request_id = r.id AND u.completed_at IS NOT NULL AND u.acknowledged_at IS NULL)
        ORDER BY r.created_at DESC
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|row| FileRequestSummary {
                id: row.id,
                folder_id: row.folder_id,
                max_file_bytes: row.max_file_bytes,
                max_files: row.max_files,
                expires_at: row.expires_at.map(|dt| dt.timestamp()),
                created_at: row.created_at.timestamp(),
                uploads_received: row.uploads_received,
                ended: row.ended,
                uploads_pending: row.uploads_pending,
            })
            .collect(),
    ))
}

async fn disable_file_request(
    State(state): State<AppState>,
    Path(request_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query(
        "UPDATE file_requests SET revoked_at = NOW() WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(request_id)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!(
            "file request {request_id} not found"
        )));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_request_uploads(
    State(state): State<AppState>,
    Path(request_id): Path<Uuid>,
) -> Result<Json<FileRequestUploadsResponse>, AppError> {
    let header: Option<RequestHeaderRow> = sqlx::query_as(
        "SELECT id, folder_id, max_file_bytes, max_files FROM file_requests WHERE id = $1",
    )
    .bind(request_id)
    .fetch_optional(&state.pool)
    .await?;
    let header = header
        .ok_or_else(|| AppError::NotFound(format!("file request {request_id} not found")))?;

    let rows: Vec<UploadRow> = sqlx::query_as(
        r#"
        SELECT id, encrypted_meta, size_bytes, chunk_count, created_at
        FROM file_request_uploads
        WHERE request_id = $1
          AND completed_at IS NOT NULL
          AND acknowledged_at IS NULL
        ORDER BY created_at ASC
        "#,
    )
    .bind(request_id)
    .fetch_all(&state.pool)
    .await?;

    let ids: Vec<Uuid> = rows.iter().map(|row| row.id).collect();
    let chunk_rows: Vec<UploadChunkRow> = sqlx::query_as(
        r#"
        SELECT upload_id, chunk_index, blob_id, size_bytes
        FROM file_request_upload_chunks
        WHERE upload_id = ANY($1)
        ORDER BY upload_id, chunk_index
        "#,
    )
    .bind(&ids)
    .fetch_all(&state.pool)
    .await?;
    let mut chunks: HashMap<Uuid, Vec<UploadChunkResponse>> = HashMap::new();
    for chunk in chunk_rows {
        chunks.entry(chunk.upload_id).or_default().push(UploadChunkResponse {
            chunk_index: chunk.chunk_index,
            blob_id: chunk.blob_id,
            size_bytes: chunk.size_bytes,
        });
    }
    let uploads = rows
        .into_iter()
        .map(|row| PendingUploadResponse {
            id: row.id,
            encrypted_meta_b64: B64_STANDARD.encode(&row.encrypted_meta),
            size_bytes: row.size_bytes,
            chunk_count: row.chunk_count,
            created_at: row.created_at.timestamp(),
            chunks: chunks.remove(&row.id).unwrap_or_default(),
        })
        .collect();

    Ok(Json(FileRequestUploadsResponse {
        request_id: header.id,
        folder_id: header.folder_id,
        max_file_bytes: header.max_file_bytes,
        max_files: header.max_files,
        uploads,
    }))
}

async fn acknowledge_upload(
    State(state): State<AppState>,
    Path((request_id, upload_id)): Path<(Uuid, Uuid)>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let updated: Option<(Uuid,)> = sqlx::query_as(
        r#"
        UPDATE file_request_uploads
        SET acknowledged_at = COALESCE(acknowledged_at, NOW())
        WHERE id = $1 AND request_id = $2 AND completed_at IS NOT NULL
        RETURNING id
        "#,
    )
    .bind(upload_id)
    .bind(request_id)
    .fetch_optional(&mut *tx)
    .await?;
    if updated.is_none() {
        return Err(AppError::NotFound(format!(
            "upload {upload_id} not found"
        )));
    }
    sqlx::query("DELETE FROM file_request_upload_chunks WHERE upload_id = $1")
        .bind(upload_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}
