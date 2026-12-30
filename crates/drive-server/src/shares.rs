use axum::{
    body::Body,
    extract::{Path, State},
    http::{header, HeaderValue, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
    Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE_NO_PAD as B64_URL},
    Engine,
};
use chrono::{DateTime, Utc};
use rand::{rngs::SysRng, TryRng};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    dto::{CreateShareRequest, ShareResponse},
    error::AppError,
    gc::GC_LOCK_KEY,
    routes::AppState,
};

/// More than the apps seal for a link, and little enough to list many of them.
const MAX_OWNER_SECRET_BYTES: usize = 4096;

const CSP_TEMPLATE: &str = "default-src 'none'; script-src 'nonce-{}'; style-src 'nonce-{}'; img-src blob:; media-src blob:; connect-src 'self'; object-src 'none'; base-uri 'none'; frame-ancestors 'none'; form-action 'none'";

#[derive(Serialize)]
pub struct PublicShareManifest {
    pub id: Uuid,
    pub node_id: Uuid,
    pub node_version: i64,
    pub encrypted_payload_b64: String,
    pub expires_at: Option<i64>,
    pub chunks: Vec<PublicShareChunk>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_count: Option<i64>,
}

#[derive(Serialize)]
pub struct PublicShareChunk {
    pub chunk_index: i32,
    pub blob_id: Uuid,
    pub size_bytes: i64,
}

#[derive(Serialize)]
pub struct PublicShareFileManifest {
    pub file_id: Uuid,
    pub chunks: Vec<PublicShareChunk>,
}

#[derive(FromRow)]
struct ShareRow {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    encrypted_payload: Vec<u8>,
    expires_at: Option<DateTime<Utc>>,
    is_dir: bool,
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
    /// What the owner's app sealed to hand the link out again. Links from before have none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_secret_b64: Option<String>,
    /// This server can change when a link ends. The ones before could not, and say nothing here.
    pub can_change: bool,
}

#[derive(FromRow)]
struct ActiveShareListRow {
    id: Uuid,
    node_id: Uuid,
    created_at: DateTime<Utc>,
    expires_at: Option<DateTime<Utc>>,
    owner_secret: Option<Vec<u8>>,
}

#[derive(Deserialize)]
struct UploadSharePageRequest {
    encrypted_page_b64: String,
}

#[derive(Deserialize)]
struct OwnerSecretRequest {
    owner_secret_b64: String,
}

#[derive(Deserialize)]
struct ExpiryRequest {
    /// Left out for a link that does not end by itself.
    #[serde(default)]
    expires_at: Option<i64>,
}

pub fn public_routes() -> Router<AppState> {
    Router::new()
        .route("/s/{share_id}", get(share_page))
        .route("/api/v1/share/{share_id}", get(public_share_manifest))
        .route(
            "/api/v1/share/{share_id}/blobs/{blob_id}",
            get(public_share_blob),
        )
        .route("/api/v1/share/{share_id}/files/{file_id}", get(public_share_file))
        .route("/api/v1/share/{share_id}/pages/{page_index}", get(public_share_page))
}

pub fn protected_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/shares", get(list_shares).post(create_share))
        .route("/api/v1/shares/{share_id}", axum::routing::delete(revoke_share))
        .route("/api/v1/shares/{share_id}/pages/{page_index}", put(upload_share_page))
        .route("/api/v1/shares/{share_id}/secret", put(set_owner_secret))
        .route("/api/v1/shares/{share_id}/expiry", put(set_expiry))
}

async fn list_shares(
    State(state): State<AppState>,
) -> Result<Json<Vec<ActiveShareResponse>>, AppError> {
    let rows: Vec<ActiveShareListRow> = sqlx::query_as(
        r#"
        SELECT id, node_id, created_at, expires_at, owner_secret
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
                owner_secret_b64: row.owner_secret.map(|secret| B64_STANDARD.encode(secret)),
                can_change: true,
            })
            .collect(),
    ))
}

/// A time for a link to end, which has to be still to come.
fn end_time(seconds: Option<i64>) -> Result<Option<DateTime<Utc>>, AppError> {
    let Some(seconds) = seconds else { return Ok(None) };
    let time = DateTime::from_timestamp(seconds, 0)
        .ok_or_else(|| AppError::BadRequest("invalid expires_at".to_string()))?;
    if time <= Utc::now() {
        return Err(AppError::BadRequest("expires_at must be in the future".to_string()));
    }
    Ok(Some(time))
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

    let expires_at = end_time(req.expires_at)?;

    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    let node: Option<(i64, bool)> =
        sqlx::query_as(
            "SELECT version, is_dir FROM nodes \
             WHERE id = $1 AND deleted_at IS NULL AND purged_at IS NULL FOR UPDATE",
        )
            .bind(req.node_id)
            .fetch_optional(&mut *tx)
            .await?;
    let (node_version, is_dir) =
        node.ok_or_else(|| AppError::NotFound(format!("node {} not found", req.node_id)))?;
    let id = Uuid::new_v4();
    if is_dir {
        let file_ids: Vec<Uuid> = sqlx::query_scalar(
            r#"
            WITH RECURSIVE tree AS (
                SELECT id, parent_id, is_dir, deleted_at, 0 AS depth
                FROM nodes WHERE id = $1 AND purged_at IS NULL
                UNION ALL
                SELECT n.id, n.parent_id, n.is_dir, n.deleted_at, tree.depth + 1
                FROM nodes n JOIN tree ON n.parent_id = tree.id
                WHERE n.deleted_at IS NULL AND n.purged_at IS NULL AND tree.depth < 10000
            ) CYCLE id SET looped USING path
            SELECT id FROM tree
            WHERE NOT looped AND NOT is_dir AND deleted_at IS NULL
            ORDER BY id
            "#,
        )
        .bind(req.node_id)
        .fetch_all(&mut *tx)
        .await?;
        sqlx::query(
            r#"INSERT INTO shares (id, node_id, node_version, encrypted_payload, expires_at)
               VALUES ($1, $2, $3, $4, $5)"#
        )
        .bind(id).bind(req.node_id).bind(node_version).bind(&payload).bind(expires_at)
        .execute(&mut *tx).await?;
        if !file_ids.is_empty() {
            sqlx::query("INSERT INTO share_files (share_id, file_id) SELECT $1, UNNEST($2::uuid[])")
                .bind(id).bind(&file_ids).execute(&mut *tx).await?;
            sqlx::query(
                r#"INSERT INTO share_blobs (share_id, file_id, chunk_index, blob_id, size_bytes)
                   SELECT $1, fc.node_id, fc.chunk_index, fc.blob_id, fc.size_bytes
                   FROM file_chunks fc WHERE fc.node_id = ANY($2::uuid[])"#
            )
            .bind(id).bind(&file_ids).execute(&mut *tx).await?;
        }
        tx.commit().await?;
        return Ok(Json(ShareResponse {
            id,
            expires_at: expires_at.map(|dt| dt.timestamp()),
        }));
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
    sqlx::query("INSERT INTO share_files (share_id, file_id) VALUES ($1, $2)")
        .bind(id).bind(req.node_id).execute(&mut *tx).await?;

    sqlx::query(
        r#"
        INSERT INTO share_blobs (share_id, file_id, chunk_index, blob_id, size_bytes)
        SELECT $1, node_id, chunk_index, blob_id, size_bytes FROM file_chunks WHERE node_id = $2
        "#,
    )
    .bind(id)
    .bind(req.node_id)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;

    Ok(Json(ShareResponse {
        id,
        expires_at: expires_at.map(|dt| dt.timestamp()),
    }))
}

async fn upload_share_page(
    State(state): State<AppState>,
    Path((share_id, page_index)): Path<(Uuid, i32)>,
    Json(req): Json<UploadSharePageRequest>,
) -> Result<StatusCode, AppError> {
    if page_index < 0 {
        return Err(AppError::BadRequest("page_index must not be negative".to_string()));
    }
    let encrypted_page = B64_STANDARD
        .decode(req.encrypted_page_b64.as_bytes())
        .map_err(|_| AppError::BadRequest("invalid encrypted_page_b64".to_string()))?;
    if encrypted_page.is_empty() {
        return Err(AppError::BadRequest("encrypted_page_b64 must not be empty".to_string()));
    }
    let share = active_share(&state, share_id).await?;
    if !share.is_dir {
        return Err(AppError::BadRequest("only folder shares have payload pages".to_string()));
    }
    sqlx::query(
        r#"INSERT INTO share_pages (share_id,page_index,encrypted_page) VALUES ($1,$2,$3)
           ON CONFLICT (share_id,page_index) DO UPDATE SET encrypted_page=EXCLUDED.encrypted_page"#,
    )
    .bind(share_id).bind(page_index).bind(&encrypted_page)
    .execute(&state.pool).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/shares/{share_id}/secret` — keep what the owner's app sealed of a link that works.
async fn set_owner_secret(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
    Json(req): Json<OwnerSecretRequest>,
) -> Result<StatusCode, AppError> {
    let secret = B64_STANDARD
        .decode(req.owner_secret_b64.as_bytes())
        .map_err(|_| AppError::BadRequest("invalid owner_secret_b64".to_string()))?;
    if secret.is_empty() || secret.len() > MAX_OWNER_SECRET_BYTES {
        return Err(AppError::BadRequest(format!(
            "owner_secret_b64 must hold between 1 and {MAX_OWNER_SECRET_BYTES} bytes"
        )));
    }
    let result = sqlx::query(
        "UPDATE shares SET owner_secret = $2 WHERE id = $1 AND id IN (SELECT id FROM active_shares)",
    )
    .bind(share_id)
    .bind(&secret)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("share {share_id} not found")));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `PUT /api/v1/shares/{share_id}/expiry` — change when a link that works ends, or let it never end.
async fn set_expiry(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
    Json(req): Json<ExpiryRequest>,
) -> Result<Json<ShareResponse>, AppError> {
    let expires_at = end_time(req.expires_at)?;
    let result = sqlx::query(
        "UPDATE shares SET expires_at = $2 WHERE id = $1 AND id IN (SELECT id FROM active_shares)",
    )
    .bind(share_id)
    .bind(expires_at)
    .execute(&state.pool)
    .await?;
    if result.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("share {share_id} not found")));
    }
    Ok(Json(ShareResponse { id: share_id, expires_at: expires_at.map(|time| time.timestamp()) }))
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
        SELECT s.id, s.node_id, s.node_version, s.encrypted_payload, s.expires_at, n.is_dir
        FROM active_shares s JOIN nodes n ON n.id=s.node_id
        WHERE s.id = $1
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
    let (chunks, page_count) = if share.is_dir {
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM share_pages WHERE share_id=$1",
        ).bind(share_id).fetch_one(&state.pool).await?;
        (Vec::new(), Some(count))
    } else {
        let chunks: Vec<ShareChunkRow> = sqlx::query_as(
            r#"SELECT chunk_index,blob_id,size_bytes FROM share_blobs
               WHERE share_id=$1 AND file_id=$2 ORDER BY chunk_index ASC"#,
        )
        .bind(share_id).bind(share.node_id).fetch_all(&state.pool).await?;
        (chunks, None)
    };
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
        page_count,
    }))
}

async fn public_share_file(
    State(state): State<AppState>,
    Path((share_id, file_id)): Path<(Uuid, Uuid)>,
) -> Result<Json<PublicShareFileManifest>, AppError> {
    let _ = active_share(&state, share_id).await?;
    let present: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM share_files WHERE share_id=$1 AND file_id=$2)",
    ).bind(share_id).bind(file_id).fetch_one(&state.pool).await?;
    if !present {
        return Err(AppError::NotFound("file is not in this share".to_string()));
    }
    let chunks: Vec<ShareChunkRow> = sqlx::query_as(
        r#"SELECT chunk_index,blob_id,size_bytes FROM share_blobs
           WHERE share_id=$1 AND file_id=$2 ORDER BY chunk_index ASC"#,
    )
    .bind(share_id).bind(file_id).fetch_all(&state.pool).await?;
    Ok(Json(PublicShareFileManifest {
        file_id,
        chunks: chunks.into_iter().map(|chunk| PublicShareChunk {
            chunk_index: chunk.chunk_index,
            blob_id: chunk.blob_id,
            size_bytes: chunk.size_bytes,
        }).collect(),
    }))
}

async fn public_share_page(
    State(state): State<AppState>,
    Path((share_id, page_index)): Path<(Uuid, i32)>,
) -> Result<Response, AppError> {
    let _ = active_share(&state, share_id).await?;
    if page_index < 0 {
        return Err(AppError::NotFound("page not found in this share".to_string()));
    }
    let encrypted_page: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT encrypted_page FROM share_pages WHERE share_id=$1 AND page_index=$2",
    ).bind(share_id).bind(page_index).fetch_optional(&state.pool).await?;
    let Some(encrypted_page) = encrypted_page else {
        return Err(AppError::NotFound("page not found in this share".to_string()));
    };
    let len = encrypted_page.len();
    let mut response = Response::new(Body::from(encrypted_page));
    response.headers_mut().insert(header::CONTENT_TYPE, HeaderValue::from_static("application/octet-stream"));
    response.headers_mut().insert(header::CONTENT_LENGTH, HeaderValue::from_str(&len.to_string()).expect("valid content length"));
    Ok(response)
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
