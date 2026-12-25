use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, State},
    http::{header, HeaderValue, StatusCode},
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use drive_core::protocol::{
    ChunkRecord, CommitNodeRequest, CommitNodeResponse, NodeResponse, SyncChangesResponse,
    SyncEventRecord, VaultKeyBundle,
};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{error::AppError, storage::BlobStore};

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub blobs: BlobStore,
}

pub fn build_router(state: AppState) -> Router {
    let blob_routes = Router::new()
        .route("/api/v1/blobs/{blob_id}", put(put_blob).get(get_blob))
        .layer(DefaultBodyLimit::disable());

    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/vault/key", get(get_vault_key).put(put_vault_key))
        .route("/api/v1/nodes", post(commit_node))
        .route("/api/v1/nodes/{node_id}", get(get_node))
        .route("/api/v1/sync/changes", get(get_sync_changes))
        .merge(blob_routes)
        .with_state(state)
}

async fn healthz() -> &'static str {
    "ok"
}

#[derive(Serialize)]
struct PutBlobResponse {
    blob_id: Uuid,
    size_bytes: u64,
}

/// `PUT /api/v1/blobs/:blob_id` — stream raw encrypted chunk bytes to disk.
async fn put_blob(
    State(state): State<AppState>,
    Path(blob_id): Path<Uuid>,
    body: Body,
) -> Result<(StatusCode, Json<PutBlobResponse>), AppError> {
    let size_bytes = state
        .blobs
        .write_stream(blob_id, body.into_data_stream())
        .await?;

    Ok((
        StatusCode::CREATED,
        Json(PutBlobResponse {
            blob_id,
            size_bytes,
        }),
    ))
}

/// `GET /api/v1/blobs/:blob_id` — stream raw encrypted chunk bytes back.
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

/// `GET /api/v1/vault/key` — fetch the zero-knowledge PQ key envelope.
async fn get_vault_key(State(state): State<AppState>) -> Result<Json<VaultKeyBundle>, AppError> {
    #[derive(FromRow)]
    struct VaultKeyRow {
        cipher_suite: String,
        salt: Vec<u8>,
        encrypted_master_key: Vec<u8>,
        pq_public_key: Vec<u8>,
        encrypted_pq_secret_key: Vec<u8>,
    }

    let row = sqlx::query_as::<_, VaultKeyRow>(
        r#"
        SELECT cipher_suite, salt, encrypted_master_key, pq_public_key, encrypted_pq_secret_key
        FROM vault_keys
        WHERE id = 1
        "#,
    )
    .fetch_optional(&state.pool)
    .await?;

    match row {
        Some(r) => Ok(Json(VaultKeyBundle {
            cipher_suite: r.cipher_suite,
            salt: r.salt,
            encrypted_master_key: r.encrypted_master_key,
            pq_public_key: r.pq_public_key,
            encrypted_pq_secret_key: r.encrypted_pq_secret_key,
        })),
        None => Err(AppError::NotFound("vault key not initialized".to_string())),
    }
}

/// `PUT /api/v1/vault/key` — store the initial zero-knowledge PQ key envelope once.
async fn put_vault_key(
    State(state): State<AppState>,
    Json(payload): Json<VaultKeyBundle>,
) -> Result<(StatusCode, Json<VaultKeyBundle>), AppError> {
    if payload.salt.is_empty()
        || payload.encrypted_master_key.is_empty()
        || payload.encrypted_pq_secret_key.is_empty()
    {
        return Err(AppError::BadRequest(
            "salt, encrypted_master_key, and encrypted_pq_secret_key must be non-empty".to_string(),
        ));
    }

    if payload.pq_public_key.len() != drive_core::PQ_PUBLIC_KEY_LEN {
        return Err(AppError::BadRequest(format!(
            "pq_public_key must be {} bytes (ML-KEM-1024 + X25519)",
            drive_core::PQ_PUBLIC_KEY_LEN
        )));
    }

    if payload.cipher_suite != drive_core::PQ_CIPHER_SUITE {
        return Err(AppError::BadRequest(format!(
            "unsupported cipher_suite: expected {}",
            drive_core::PQ_CIPHER_SUITE
        )));
    }

    let result = sqlx::query(
        r#"
        INSERT INTO vault_keys (id, cipher_suite, salt, encrypted_master_key, pq_public_key, encrypted_pq_secret_key)
        VALUES (1, $1, $2, $3, $4, $5)
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(&payload.cipher_suite)
    .bind(&payload.salt)
    .bind(&payload.encrypted_master_key)
    .bind(&payload.pq_public_key)
    .bind(&payload.encrypted_pq_secret_key)
    .execute(&state.pool)
    .await?;

    if result.rows_affected() == 0 {
        return Err(AppError::Conflict(
            "vault key is already initialized".to_string(),
        ));
    }

    Ok((StatusCode::CREATED, Json(payload)))
}

/// `POST /api/v1/nodes` — commit node metadata + ordered `file_chunks` and append a `sync_events`
/// row inside a single Postgres transaction.
async fn commit_node(
    State(state): State<AppState>,
    Json(req): Json<CommitNodeRequest>,
) -> Result<(StatusCode, Json<CommitNodeResponse>), AppError> {
    if req.encrypted_meta.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_meta must be non-empty".to_string(),
        ));
    }

    let node_id = req.id.unwrap_or_else(Uuid::new_v4);

    let mut tx = state.pool.begin().await?;

    sqlx::query(
        r#"
        INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, updated_at, deleted_at)
        VALUES ($1, $2, $3, $4, NOW(), NULL)
        ON CONFLICT (id) DO UPDATE SET
            parent_id = EXCLUDED.parent_id,
            is_dir = EXCLUDED.is_dir,
            encrypted_meta = EXCLUDED.encrypted_meta,
            updated_at = NOW(),
            deleted_at = NULL
        "#,
    )
    .bind(node_id)
    .bind(req.parent_id)
    .bind(req.is_dir)
    .bind(&req.encrypted_meta)
    .execute(&mut *tx)
    .await?;

    sqlx::query("DELETE FROM file_chunks WHERE node_id = $1")
        .bind(node_id)
        .execute(&mut *tx)
        .await?;

    for (idx, chunk) in req.chunks.iter().enumerate() {
        let chunk_index = i32::try_from(idx)
            .map_err(|_| AppError::BadRequest("too many chunks for node".to_string()))?;

        sqlx::query(
            r#"
            INSERT INTO file_chunks (node_id, chunk_index, blob_id, size_bytes)
            VALUES ($1, $2, $3, $4)
            "#,
        )
        .bind(node_id)
        .bind(chunk_index)
        .bind(chunk.blob_id)
        .bind(chunk.size_bytes)
        .execute(&mut *tx)
        .await?;
    }

    let seq_id: i64 = sqlx::query_scalar(
        r#"
        INSERT INTO sync_events (node_id, action)
        VALUES ($1, 'UPSERT')
        RETURNING seq_id
        "#,
    )
    .bind(node_id)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;

    Ok((
        StatusCode::CREATED,
        Json(CommitNodeResponse {
            id: node_id,
            seq_id,
        }),
    ))
}

/// `GET /api/v1/nodes/:node_id` — fetch node metadata and ordered chunk list.
async fn get_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<NodeResponse>, AppError> {
    #[derive(FromRow)]
    struct NodeRow {
        id: Uuid,
        parent_id: Option<Uuid>,
        is_dir: bool,
        encrypted_meta: Vec<u8>,
        updated_at: i64,
        deleted_at: Option<i64>,
    }

    #[derive(FromRow)]
    struct ChunkRow {
        chunk_index: i32,
        blob_id: Uuid,
        size_bytes: i64,
    }

    let node = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT
            id,
            parent_id,
            is_dir,
            encrypted_meta,
            EXTRACT(EPOCH FROM updated_at)::BIGINT AS updated_at,
            EXTRACT(EPOCH FROM deleted_at)::BIGINT AS deleted_at
        FROM nodes
        WHERE id = $1
        "#,
    )
    .bind(node_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("node {node_id} not found")))?;

    let chunk_rows = sqlx::query_as::<_, ChunkRow>(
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

    let chunks = chunk_rows
        .into_iter()
        .map(|c| ChunkRecord {
            chunk_index: c.chunk_index,
            blob_id: c.blob_id,
            size_bytes: c.size_bytes,
        })
        .collect();

    Ok(Json(NodeResponse {
        id: node.id,
        parent_id: node.parent_id,
        is_dir: node.is_dir,
        encrypted_meta: node.encrypted_meta,
        updated_at: node.updated_at,
        deleted_at: node.deleted_at,
        chunks,
    }))
}

#[derive(Deserialize)]
struct SyncChangesQuery {
    since: Option<i64>,
    limit: Option<i64>,
}

/// `GET /api/v1/sync/changes?since=<seq_id>` — return delta events strictly after `since`.
async fn get_sync_changes(
    State(state): State<AppState>,
    Query(query): Query<SyncChangesQuery>,
) -> Result<Json<SyncChangesResponse>, AppError> {
    #[derive(FromRow)]
    struct EventRow {
        seq_id: i64,
        node_id: Uuid,
        action: String,
        created_at: i64,
    }

    let since = query.since.unwrap_or(0).max(0);
    let limit = query.limit.unwrap_or(1000).clamp(1, 10_000);

    let rows = sqlx::query_as::<_, EventRow>(
        r#"
        SELECT
            seq_id,
            node_id,
            action,
            EXTRACT(EPOCH FROM created_at)::BIGINT AS created_at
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

    let cursor = rows.last().map(|r| r.seq_id).unwrap_or(since);
    let changes = rows
        .into_iter()
        .map(|r| SyncEventRecord {
            seq_id: r.seq_id,
            node_id: r.node_id,
            action: r.action,
            created_at: r.created_at,
        })
        .collect();

    Ok(Json(SyncChangesResponse { cursor, changes }))
}
