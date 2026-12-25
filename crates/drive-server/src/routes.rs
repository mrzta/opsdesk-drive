use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use chrono::{DateTime, Utc};
use drive_core::{
    decode_b64, encode_b64,
    protocol::{
        BlobUploadResponse, ChangesResponse, ChunkRef, CommitNodeRequest, KeyStoreRecord,
        NodeResponse, SyncEventDto,
    },
    PQ_CIPHER_SUITE, PQ_PUBLIC_KEY_LEN,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::{FromRow, PgPool};
use subtle::ConstantTimeEq;
use tokio_util::io::ReaderStream;
use tower_http::{cors::CorsLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{error::AppError, storage::BlobStore};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub blobs: BlobStore,
    pub api_token: Option<String>,
}

pub fn build_router(state: AppState) -> Router {
    let blob_routes = Router::new()
        .route(
            "/api/v1/blobs/{blob_id}",
            put(put_blob).get(get_blob).head(head_blob),
        )
        // Streaming enforcement of MAX_BLOB_BYTES happens inside BlobStore::write_stream.
        .layer(DefaultBodyLimit::disable());

    let api_routes = Router::new()
        .route(
            "/api/v1/keystore/{id}",
            put(put_keystore).get(get_keystore),
        )
        .route("/api/v1/nodes", post(commit_node))
        .route(
            "/api/v1/nodes/{node_id}",
            get(get_node).delete(delete_node),
        )
        .route("/api/v1/sync/changes", get(get_sync_changes))
        .merge(blob_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_token,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .merge(api_routes)
        .layer(TraceLayer::new_for_http())
        .layer(CorsLayer::permissive())
        .with_state(state)
}

/// Constant-time Bearer token middleware applied to all `/api/v1/*` routes when `API_TOKEN` is set.
async fn require_api_token(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let Some(expected) = state.api_token.as_deref() else {
        return Ok(next.run(req).await);
    };

    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));

    match provided {
        Some(token) if constant_time_str_eq(token, expected) => Ok(next.run(req).await),
        _ => Err(AppError::Unauthorized),
    }
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    a_bytes.len() == b_bytes.len() && bool::from(a_bytes.ct_eq(b_bytes))
}

/// `GET /healthz` — verify PostgreSQL connectivity with `SELECT 1`.
async fn healthz(State(state): State<AppState>) -> Result<Json<serde_json::Value>, AppError> {
    sqlx::query_scalar::<_, i32>("SELECT 1")
        .fetch_one(&state.pool)
        .await
        .map_err(|e| {
            tracing::error!(error = %e, "healthcheck database query failed");
            AppError::ServiceUnavailable("database unreachable".to_string())
        })?;

    Ok(Json(json!({ "status": "ok" })))
}

/// `PUT /api/v1/keystore/{id}` — store or update an encrypted key bundle (`salt`, `wrapped_master_key`,
/// `pq_public_key`, `wrapped_pq_secret_key`).
async fn put_keystore(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<KeyStoreRecord>,
) -> Result<(StatusCode, Json<KeyStoreRecord>), AppError> {
    if id.is_empty() || id.len() > 128 {
        return Err(AppError::BadRequest(
            "keystore id must be 1..=128 characters".to_string(),
        ));
    }

    if payload.cipher_suite != PQ_CIPHER_SUITE {
        return Err(AppError::BadRequest(format!(
            "unsupported cipher_suite: expected {PQ_CIPHER_SUITE}"
        )));
    }

    let salt = decode_b64(&payload.salt_b64)
        .map_err(|_| AppError::BadRequest("invalid salt_b64".to_string()))?;
    let wrapped_master_key = decode_b64(&payload.wrapped_master_key_b64)
        .map_err(|_| AppError::BadRequest("invalid wrapped_master_key_b64".to_string()))?;
    let pq_public_key = decode_b64(&payload.pq_public_key_b64)
        .map_err(|_| AppError::BadRequest("invalid pq_public_key_b64".to_string()))?;
    let wrapped_pq_secret_key = decode_b64(&payload.wrapped_pq_secret_key_b64)
        .map_err(|_| AppError::BadRequest("invalid wrapped_pq_secret_key_b64".to_string()))?;

    if salt.is_empty() || wrapped_master_key.is_empty() || wrapped_pq_secret_key.is_empty() {
        return Err(AppError::BadRequest(
            "salt, wrapped_master_key, and wrapped_pq_secret_key must be non-empty".to_string(),
        ));
    }

    if pq_public_key.len() != PQ_PUBLIC_KEY_LEN {
        return Err(AppError::BadRequest(format!(
            "pq_public_key must be {PQ_PUBLIC_KEY_LEN} bytes (ML-KEM-1024 + X25519)"
        )));
    }

    sqlx::query(
        r#"
        INSERT INTO key_store (id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, NOW())
        ON CONFLICT (id) DO UPDATE SET
            cipher_suite = EXCLUDED.cipher_suite,
            salt = EXCLUDED.salt,
            wrapped_master_key = EXCLUDED.wrapped_master_key,
            pq_public_key = EXCLUDED.pq_public_key,
            wrapped_pq_secret_key = EXCLUDED.wrapped_pq_secret_key,
            updated_at = NOW()
        "#,
    )
    .bind(&id)
    .bind(&payload.cipher_suite)
    .bind(&salt)
    .bind(&wrapped_master_key)
    .bind(&pq_public_key)
    .bind(&wrapped_pq_secret_key)
    .execute(&state.pool)
    .await?;

    Ok((StatusCode::OK, Json(payload)))
}

/// `GET /api/v1/keystore/{id}` — fetch an encrypted key bundle.
async fn get_keystore(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<KeyStoreRecord>, AppError> {
    #[derive(FromRow)]
    struct KeyStoreRow {
        cipher_suite: String,
        salt: Vec<u8>,
        wrapped_master_key: Vec<u8>,
        pq_public_key: Vec<u8>,
        wrapped_pq_secret_key: Vec<u8>,
    }

    let row = sqlx::query_as::<_, KeyStoreRow>(
        r#"
        SELECT cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key
        FROM key_store
        WHERE id = $1
        "#,
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("keystore '{id}' not found")))?;

    Ok(Json(KeyStoreRecord {
        cipher_suite: row.cipher_suite,
        salt_b64: encode_b64(&row.salt),
        wrapped_master_key_b64: encode_b64(&row.wrapped_master_key),
        pq_public_key_b64: encode_b64(&row.pq_public_key),
        wrapped_pq_secret_key_b64: encode_b64(&row.wrapped_pq_secret_key),
    }))
}

/// `PUT /api/v1/blobs/{blob_id}` — stream raw encrypted chunk bytes to disk, enforcing `MAX_BLOB_BYTES`.
async fn put_blob(
    State(state): State<AppState>,
    Path(blob_id): Path<Uuid>,
    body: Body,
) -> Result<(StatusCode, Json<BlobUploadResponse>), AppError> {
    let outcome = state
        .blobs
        .write_stream(blob_id, body.into_data_stream())
        .await?;

    let status = if outcome.existed_before {
        StatusCode::OK
    } else {
        StatusCode::CREATED
    };

    Ok((
        status,
        Json(BlobUploadResponse {
            blob_id,
            size_bytes: outcome.size_bytes,
        }),
    ))
}

/// `HEAD /api/v1/blobs/{blob_id}` — check if an encrypted blob already exists on disk.
async fn head_blob(
    State(state): State<AppState>,
    Path(blob_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let Some(size_bytes) = state.blobs.exists(blob_id).await? else {
        return Err(AppError::NotFound("blob not found".to_string()));
    };

    let mut resp = Response::new(Body::empty());
    *resp.status_mut() = StatusCode::OK;
    if let Ok(val) = HeaderValue::from_str(&size_bytes.to_string()) {
        resp.headers_mut().insert(header::CONTENT_LENGTH, val);
    }
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    Ok(resp)
}

/// `GET /api/v1/blobs/{blob_id}` — stream raw encrypted chunk bytes back.
async fn get_blob(
    State(state): State<AppState>,
    Path(blob_id): Path<Uuid>,
) -> Result<Response, AppError> {
    let (file, len) = state.blobs.open_read(blob_id).await?;
    let stream = ReaderStream::new(file);
    let body = Body::from_stream(stream);

    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    if let Ok(val) = HeaderValue::from_str(&len.to_string()) {
        headers.insert(header::CONTENT_LENGTH, val);
    }

    Ok(response)
}

#[derive(FromRow)]
struct NodeRow {
    id: Uuid,
    parent_id: Option<Uuid>,
    is_dir: bool,
    encrypted_meta: Vec<u8>,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct ChunkRow {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

/// `POST /api/v1/nodes` — inside a PostgreSQL transaction: upsert `nodes`, replace `file_chunks`,
/// and append an `'UPSERT'` row to `sync_events`.
async fn commit_node(
    State(state): State<AppState>,
    Json(req): Json<CommitNodeRequest>,
) -> Result<Json<NodeResponse>, AppError> {
    let encrypted_meta = decode_b64(&req.encrypted_meta_b64)
        .map_err(|_| AppError::BadRequest("invalid encrypted_meta_b64".to_string()))?;
    if encrypted_meta.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_meta_b64 must decode to non-empty bytes".to_string(),
        ));
    }

    let mut tx = state.pool.begin().await?;

    let node = sqlx::query_as::<_, NodeRow>(
        r#"
        INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, updated_at, deleted_at)
        VALUES ($1, $2, $3, $4, NOW(), NULL)
        ON CONFLICT (id) DO UPDATE SET
            parent_id = EXCLUDED.parent_id,
            is_dir = EXCLUDED.is_dir,
            encrypted_meta = EXCLUDED.encrypted_meta,
            updated_at = NOW(),
            deleted_at = NULL
        RETURNING id, parent_id, is_dir, encrypted_meta, updated_at, deleted_at
        "#,
    )
    .bind(req.id)
    .bind(req.parent_id)
    .bind(req.is_dir)
    .bind(&encrypted_meta)
    .fetch_one(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM file_chunks WHERE node_id = $1")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    for chunk in &req.chunks {
        sqlx::query(
            r#"
            INSERT INTO file_chunks (node_id, chunk_index, blob_id, size_bytes)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(req.id)
        .bind(chunk.chunk_index)
        .bind(chunk.blob_id)
        .bind(chunk.size_bytes)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    let stored_chunks = sqlx::query_as::<_, ChunkRow>(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM file_chunks
        WHERE node_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(req.id)
    .fetch_all(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok(Json(build_node_response(node, stored_chunks)))
}

/// `GET /api/v1/nodes/{node_id}` — return node metadata + ordered `file_chunks`.
async fn get_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<NodeResponse>, AppError> {
    let node = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, updated_at, deleted_at
        FROM nodes
        WHERE id = $1
        "#,
    )
    .bind(node_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("node {node_id} not found")))?;

    let chunks = sqlx::query_as::<_, ChunkRow>(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM file_chunks
        WHERE node_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(node_id)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(build_node_response(node, chunks)))
}

/// `DELETE /api/v1/nodes/{node_id}` — inside a PostgreSQL transaction: soft-delete
/// (`deleted_at = NOW()`) and append a `'DELETE'` row to `sync_events`.
async fn delete_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;

    let updated = sqlx::query(
        r#"
        UPDATE nodes
        SET deleted_at = NOW(), updated_at = NOW()
        WHERE id = $1 AND deleted_at IS NULL
        "#,
    )
    .bind(node_id)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound(format!(
            "active node {node_id} not found"
        )));
    }

    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'DELETE')")
        .bind(node_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SyncChangesQuery {
    since: Option<i64>,
    limit: Option<i64>,
}

/// `GET /api/v1/sync/changes?since=<seq_id>&limit=<n>` — return ordered `sync_events` strictly
/// greater than `since` (default limit 500) plus `latest_seq`.
async fn get_sync_changes(
    State(state): State<AppState>,
    Query(query): Query<SyncChangesQuery>,
) -> Result<Json<ChangesResponse>, AppError> {
    #[derive(FromRow)]
    struct EventRow {
        seq_id: i64,
        node_id: Uuid,
        action: String,
        created_at: DateTime<Utc>,
    }

    let since = query.since.unwrap_or(0).max(0);
    let limit = query.limit.unwrap_or(500).clamp(1, 10_000);

    let rows = sqlx::query_as::<_, EventRow>(
        r#"
        SELECT seq_id, node_id, action, created_at
        FROM sync_events
        WHERE seq_id > $1
        ORDER BY seq_id ASC
        LIMIT $2
        "#,
    )
    .bind(since)
    .bind(limit)
    .fetch_all(&state.pool)
    .await?;

    let latest_seq: i64 = sqlx::query_scalar("SELECT COALESCE(MAX(seq_id), 0) FROM sync_events")
        .fetch_one(&state.pool)
        .await?;

    let events = rows
        .into_iter()
        .map(|r| SyncEventDto {
            seq_id: r.seq_id,
            node_id: r.node_id,
            action: r.action,
            created_at: r.created_at.timestamp(),
        })
        .collect();

    Ok(Json(ChangesResponse { events, latest_seq }))
}

fn build_node_response(node: NodeRow, chunks: Vec<ChunkRow>) -> NodeResponse {
    NodeResponse {
        id: node.id,
        parent_id: node.parent_id,
        is_dir: node.is_dir,
        encrypted_meta_b64: encode_b64(&node.encrypted_meta),
        chunks: chunks
            .into_iter()
            .map(|c| ChunkRef {
                chunk_index: c.chunk_index,
                blob_id: c.blob_id,
                size_bytes: c.size_bytes,
            })
            .collect(),
        updated_at: node.updated_at.timestamp(),
        deleted_at: node.deleted_at.map(|ts| ts.timestamp()),
    }
}
