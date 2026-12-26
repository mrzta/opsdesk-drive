use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE_NO_PAD as B64_URL},
    Engine,
};
use chrono::{DateTime, Utc};
use rand::{rngs::SysRng, TryRng};
use serde::Serialize;
use sqlx::FromRow;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    dto::{CreateShareRequest, ShareResponse},
    error::AppError,
    routes::AppState,
};

const CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-{}'; style-src 'nonce-{}'; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'";

#[derive(Serialize)]
pub struct PublicShareManifest {
    pub id: Uuid,
    pub node_id: Uuid,
    pub node_version: i64,
    pub encrypted_payload_b64: String,
    pub expires_at: Option<i64>,
    pub chunks: Vec<PublicShareChunk>,
}

#[derive(Serialize)]
pub struct PublicShareChunk {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

#[derive(FromRow)]
struct ShareRow {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    encrypted_payload: Vec<u8>,
    expires_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct ShareChunkRow {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Serialize)]
pub struct ActiveShareResponse {
    pub id: Uuid,
    pub node_id: Uuid,
    pub created: i64,
    pub expires: Option<i64>,
}

#[derive(FromRow)]
struct ActiveShareListRow {
    id: Uuid,
    node_id: Uuid,
    created_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/s/{share_id}", get(share_page))
        .route("/api/v1/share/{share_id}", get(public_share_manifest))
        .route(
            "/api/v1/share/{share_id}/blobs/{blob_id}",
            get(public_share_blob),
        )
}

pub fn protected_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/shares", get(list_shares).post(create_share))
        .route("/api/v1/shares/{share_id}", axum::routing::delete(revoke_share))
}

async fn list_shares(
    State(state): State<AppState>,
) -> Result<Json<Vec<ActiveShareResponse>>, AppError> {
    let rows: Vec<ActiveShareListRow> = sqlx::query_as(
        r#"
        SELECT id, node_id, created_at, expires_at
        FROM active_shares
        ORDER BY created_at DESC
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|row| ActiveShareResponse {
                id: row.id,
                node_id: row.node_id,
                created: row.created_at.timestamp(),
                expires: row.expires_at.map(|dt| dt.timestamp()),
            })
            .collect(),
    ))
}

async fn share_page(Path(share_id): Path<Uuid>) -> Response {
    let mut nonce = [0u8; 16];
    SysRng.try_fill_bytes(&mut nonce).expect("OS random number generator failed");
    let nonce_b64 = B64_URL.encode(nonce);
    let csp = CSP_TEMPLATE.replace("{}", &nonce_b64);
    let html = include_str!("../static/share.html")
        .replace("__SHARE_ID__", &share_id.to_string())
        .replace("__CSP_NONCE__", &nonce_b64);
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
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("no-referrer"));
    response
}

async fn create_share(
    State(state): State<AppState>,
    Json(req): Json<CreateShareRequest>,
) -> Result<Json<ShareResponse>, AppError> {
    let payload = B64_STANDARD
        .decode(req.encrypted_payload_b64.as_bytes())
        .map_err(|_| AppError::BadRequest("invalid encrypted_payload_b64".to_string()))?;
    if payload.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_payload_b64 must not be empty".to_string(),
        ));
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
    let node: Option<(i64, bool)> =
        sqlx::query_as("SELECT version, is_dir FROM nodes WHERE id = $1 AND deleted_at IS NULL FOR UPDATE")
            .bind(req.node_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (node_version, is_dir) =
        node.ok_or_else(|| AppError::NotFound(format!("node {} not found", req.node_id)))?;
    if is_dir {
        return Err(AppError::BadRequest(
            "directories cannot be shared".to_string(),
        ));
    }

    let chunks: Vec<ShareChunkRow> = sqlx::query_as(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM file_chunks
        WHERE node_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(req.node_id)
    .fetch_all(&mut *tx)
    .await?;
    if chunks.is_empty() {
        return Err(AppError::BadRequest("cannot share an empty file".to_string()));
    }
    for (expected, chunk) in chunks.iter().enumerate() {
        if chunk.chunk_index != expected as i32 {
            return Err(AppError::Conflict(
                "node has non-contiguous chunks".to_string(),
            ));
        }
    }

    let id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO shares (id, node_id, node_version, encrypted_payload, expires_at)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(id)
    .bind(req.node_id)
    .bind(node_version)
    .bind(&payload)
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;

    for chunk in &chunks {
        sqlx::query(
            r#"
            INSERT INTO share_blobs (share_id, chunk_index, blob_id, size_bytes)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(id)
        .bind(chunk.chunk_index)
        .bind(chunk.blob_id)
        .bind(chunk.size_bytes)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;

    Ok(Json(ShareResponse {
        id,
        expires_at: expires_at.map(|dt| dt.timestamp()),
    }))
}

async fn revoke_share(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let result = sqlx::query(
        "UPDATE shares SET revoked_at = NOW() WHERE id = $1 AND revoked_at IS NULL",
    )
    .bind(share_id)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("share {share_id} not found")));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn active_share(state: &AppState, share_id: Uuid) -> Result<ShareRow, AppError> {
    sqlx::query_as(
        r#"
        SELECT id, node_id, node_version, encrypted_payload, expires_at
        FROM active_shares
        WHERE id = $1
        "#,
    )
    .bind(share_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound("this link does not exist or no longer works".to_string()))
}

async fn public_share_manifest(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
) -> Result<Json<PublicShareManifest>, AppError> {
    let share = active_share(&state, share_id).await?;
    let chunks: Vec<ShareChunkRow> = sqlx::query_as(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM share_blobs
        WHERE share_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(share_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(PublicShareManifest {
        id: share.id,
        node_id: share.node_id,
        node_version: share.node_version,
        encrypted_payload_b64: B64_STANDARD.encode(&share.encrypted_payload),
        expires_at: share.expires_at.map(|dt| dt.timestamp()),
        chunks: chunks
            .into_iter()
            .map(|chunk| PublicShareChunk {
                chunk_index: chunk.chunk_index,
                blob_id: chunk.blob_id,
                size_bytes: chunk.size_bytes,
            })
            .collect(),
    }))
}

async fn public_share_blob(
    State(state): State<AppState>,
    Path((share_id, raw_blob_id)): Path<(Uuid, String)>,
) -> Result<Response, AppError> {
    let _ = active_share(&state, share_id).await?;
    let blob_id = crate::storage::BlobStore::parse_blob_id(&raw_blob_id)?;
    let allowed: Option<(i64,)> = sqlx::query_as(
        "SELECT size_bytes FROM share_blobs WHERE share_id = $1 AND blob_id = $2",
    )
    .bind(share_id)
    .bind(blob_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((size_bytes,)) = allowed else {
        return Err(AppError::NotFound("blob is not in this share".to_string()));
    };

    let (file, len) = state.blobs.get(blob_id).await?;
    let declared_size =
        i64::try_from(len).map_err(|_| AppError::ServiceUnavailable("blob size overflow".to_string()))?;
    if declared_size != size_bytes {
        return Err(AppError::NotFound("shared blob size mismatch".to_string()));
    }
    let stream = ReaderStream::new(file);
    let mut response = Response::new(Body::from_stream(stream));
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    response.headers_mut().insert(
        header::CONTENT_LENGTH,
        HeaderValue::from_str(&len.to_string()).expect("valid content length"),
    );
    Ok(response)
}
