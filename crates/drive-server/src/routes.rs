use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use serde_json::json;
use sqlx::{FromRow, PgConnection, PgPool};
use subtle::ConstantTimeEq;
use tokio_util::io::ReaderStream;
use tower_http::{limit::RequestBodyLimitLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{
    dto::{
        BlobUploadResponse, ChangesResponse, ChunkRefDto, CommitNodeRequest, KeyStoreDto,
        NodeResponse, SyncEventDto,
    },
    error::AppError,
    gc::GC_LOCK_KEY,
    storage::{BlobCheck, BlobStore},
};

const CHUNK_INSERT_BATCH: usize = 10_000;

/// PostgreSQL advisory lock key serializing keystore writes.
const KEYSTORE_LOCK_KEY: i64 = 0x6f70_7364_6b73;

const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024; // 2 MiB safety cap for JSON API bodies

/// Cap for node commits, which list every chunk of a file at up to ~95 bytes per 1 MiB chunk:
/// enough for a single file of about 2.7 TiB.
const MAX_COMMIT_BODY_BYTES: usize = 256 * 1024 * 1024;

#[derive(Clone)]
pub struct AppState {
    pub pool: PgPool,
    pub blobs: BlobStore,
    pub api_token: String,
}

/// Build the HTTP API. It sends no CORS headers: every client is native, so browsers must not let
/// web pages call it.
pub fn build_router(state: AppState) -> Router {
    let blob_routes = Router::new()
        .route(
            "/api/v1/blobs/{blob_id}",
            put(put_blob).get(get_blob).head(head_blob),
        )
        // Dynamic streaming enforcement of MAX_BLOB_BYTES happens inside BlobStore::put.
        .layer(DefaultBodyLimit::disable());

    let json_routes = Router::new()
        .route("/api/v1/keystore/{id}", put(put_keystore).get(get_keystore))
        .route(
            "/api/v1/nodes/{node_id}",
            get(get_node).delete(delete_node),
        )
        .route("/api/v1/sync/changes", get(get_sync_changes))
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES));

    let commit_routes = Router::new()
        .route("/api/v1/nodes", post(commit_node).get(list_nodes))
        .layer(DefaultBodyLimit::max(MAX_COMMIT_BODY_BYTES));

    let api_routes = Router::new()
        .merge(json_routes)
        .merge(commit_routes)
        .merge(blob_routes)
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_token,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .merge(api_routes)
        .layer(TraceLayer::new_for_http())
        .with_state(state)
}

/// Constant-time Bearer token middleware applied to all `/api/v1/*` routes.
async fn require_api_token(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));

    match provided {
        Some(token) if constant_time_str_eq(token, &state.api_token) => Ok(next.run(req).await),
        _ => Err(AppError::Unauthorized),
    }
}

fn constant_time_str_eq(a: &str, b: &str) -> bool {
    let a_bytes = a.as_bytes();
    let b_bytes = b.as_bytes();
    a_bytes.len() == b_bytes.len() && bool::from(a_bytes.ct_eq(b_bytes))
}

/// `GET /healthz` — verify PostgreSQL connectivity via `SELECT 1`.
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

/// `PUT /api/v1/keystore/{id}` — store or update encrypted master key + Argon2 salt (+ optional
/// post-quantum public/wrapped-secret key).
///
/// A bundle that gets replaced is first copied to `key_store_archive`.
async fn put_keystore(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(payload): Json<KeyStoreDto>,
) -> Result<Json<KeyStoreDto>, AppError> {
    if id.is_empty() || id.len() > 128 {
        return Err(AppError::BadRequest(
            "keystore id must be 1..=128 characters".to_string(),
        ));
    }

    let salt = decode_b64(&payload.salt_b64, "salt_b64")?;
    let wrapped_master_key =
        decode_b64(&payload.wrapped_master_key_b64, "wrapped_master_key_b64")?;
    if salt.is_empty() || wrapped_master_key.is_empty() {
        return Err(AppError::BadRequest(
            "salt_b64 and wrapped_master_key_b64 must be non-empty".to_string(),
        ));
    }

    let pq_public_key = payload
        .pq_public_key_b64
        .as_deref()
        .map(|v| decode_b64(v, "pq_public_key_b64"))
        .transpose()?;
    let wrapped_pq_secret_key = payload
        .wrapped_pq_secret_key_b64
        .as_deref()
        .map(|v| decode_b64(v, "wrapped_pq_secret_key_b64"))
        .transpose()?;

    let mut tx = state.pool.begin().await?;

    // Serializes writers, including two that both create the keystore, so none is lost unarchived.
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEYSTORE_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let archived = sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key
        FROM key_store
        WHERE id = $1
          AND (cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key)
              IS DISTINCT FROM ($2, $3, $4, $5, $6)
        "#,
    )
    .bind(&id)
    .bind(&payload.cipher_suite)
    .bind(&salt)
    .bind(&wrapped_master_key)
    .bind(&pq_public_key)
    .bind(&wrapped_pq_secret_key)
    .execute(&mut *tx)
    .await?;

    let updated_at: DateTime<Utc> = sqlx::query_scalar(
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
        RETURNING updated_at
        "#,
    )
    .bind(&id)
    .bind(&payload.cipher_suite)
    .bind(&salt)
    .bind(&wrapped_master_key)
    .bind(&pq_public_key)
    .bind(&wrapped_pq_secret_key)
    .fetch_one(&mut *tx)
    .await?;

    tx.commit().await?;
    if archived.rows_affected() > 0 {
        tracing::warn!(keystore_id = %id, "keystore replaced; previous keys kept in key_store_archive");
    }

    Ok(Json(KeyStoreDto {
        updated_at: Some(updated_at.timestamp()),
        ..payload
    }))
}

/// `GET /api/v1/keystore/{id}` — fetch encrypted master key + Argon2 salt.
async fn get_keystore(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<Json<KeyStoreDto>, AppError> {
    #[derive(FromRow)]
    struct KeyStoreRow {
        cipher_suite: String,
        salt: Vec<u8>,
        wrapped_master_key: Vec<u8>,
        pq_public_key: Option<Vec<u8>>,
        wrapped_pq_secret_key: Option<Vec<u8>>,
        updated_at: DateTime<Utc>,
    }

    let row = sqlx::query_as::<_, KeyStoreRow>(
        r#"
        SELECT cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, updated_at
        FROM key_store
        WHERE id = $1
        "#,
    )
    .bind(&id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("keystore '{id}' not found")))?;

    Ok(Json(KeyStoreDto {
        cipher_suite: row.cipher_suite,
        salt_b64: B64_STANDARD.encode(&row.salt),
        wrapped_master_key_b64: B64_STANDARD.encode(&row.wrapped_master_key),
        pq_public_key_b64: row.pq_public_key.map(|b| B64_STANDARD.encode(b)),
        wrapped_pq_secret_key_b64: row.wrapped_pq_secret_key.map(|b| B64_STANDARD.encode(b)),
        updated_at: Some(row.updated_at.timestamp()),
    }))
}

/// `PUT /api/v1/blobs/{blob_id}` — stream raw encrypted chunk bytes to disk, enforcing `MAX_BLOB_BYTES`.
async fn put_blob(
    State(state): State<AppState>,
    Path(raw_blob_id): Path<String>,
    body: Body,
) -> Result<(StatusCode, Json<BlobUploadResponse>), AppError> {
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let outcome = state.blobs.put(blob_id, body.into_data_stream()).await?;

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

/// `HEAD /api/v1/blobs/{blob_id}` — check whether an encrypted blob already exists on disk, and
/// restart its GC grace period so the resumed upload asking about it can still commit it.
async fn head_blob(
    State(state): State<AppState>,
    Path(raw_blob_id): Path<String>,
) -> Result<Response, AppError> {
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let Some(size_bytes) = state.blobs.touch(blob_id).await? else {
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
    Path(raw_blob_id): Path<String>,
) -> Result<Response, AppError> {
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let (file, len) = state.blobs.get(blob_id).await?;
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
    version: i64,
    updated_at: DateTime<Utc>,
    deleted_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct ChunkRow {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

/// Reject chunk lists that could never be downloaded: gaps, duplicates, or chunks on a directory.
fn validate_chunk_list(req: &CommitNodeRequest) -> Result<(), AppError> {
    if req.is_dir && !req.chunks.is_empty() {
        return Err(AppError::BadRequest(
            "directories cannot have chunks".to_string(),
        ));
    }
    let mut indices: Vec<i32> = req.chunks.iter().map(|c| c.chunk_index).collect();
    indices.sort_unstable();
    if indices
        .iter()
        .enumerate()
        .any(|(expected, &idx)| usize::try_from(idx) != Ok(expected))
    {
        return Err(AppError::BadRequest(
            "chunk_index values must be exactly 0..n with no gaps or duplicates".to_string(),
        ));
    }
    Ok(())
}

/// Whether `req` repeats the commit already stored, e.g. because its response was lost.
///
/// Metadata is re-sealed with fresh randomness on every attempt, so an identical, non-empty chunk
/// list identifies a retry. Without chunks only byte-identical metadata is conclusive.
fn is_retry_of(req: &CommitNodeRequest, meta: &[u8], node: &NodeRow, chunks: &[ChunkRow]) -> bool {
    if req.version != node.version || req.parent_id != node.parent_id || req.is_dir != node.is_dir {
        return false;
    }
    if req.chunks.is_empty() || chunks.is_empty() {
        return req.chunks.is_empty() && chunks.is_empty() && meta == node.encrypted_meta;
    }
    let mut wanted: Vec<(i32, Uuid)> = req
        .chunks
        .iter()
        .map(|c| (c.chunk_index, c.blob_id))
        .collect();
    wanted.sort_unstable();
    wanted
        .into_iter()
        .eq(chunks.iter().map(|c| (c.chunk_index, c.blob_id)))
}

/// `POST /api/v1/nodes` — inside a PostgreSQL transaction: write `nodes`, replace `file_chunks`,
/// and append an `'UPSERT'` row to `sync_events`.
///
/// Returns `409 Conflict`, changing nothing, unless every chunk is on disk with the declared size
/// and the node is either new or live at exactly `version - 1`. Retrying an already stored commit
/// returns the stored node.
async fn commit_node(
    State(state): State<AppState>,
    Json(req): Json<CommitNodeRequest>,
) -> Result<Json<NodeResponse>, AppError> {
    let encrypted_meta = decode_b64(&req.encrypted_meta_b64, "encrypted_meta_b64")?;
    if encrypted_meta.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_meta_b64 must decode to non-empty bytes".to_string(),
        ));
    }
    if req.version < 1 {
        return Err(AppError::BadRequest(
            "version must be >= 1".to_string(),
        ));
    }

    validate_chunk_list(&req)?;

    let mut tx = state.pool.begin().await?;

    // Held until this transaction ends, so GC cannot delete a blob between the check and commit.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let expected_blobs = req
        .chunks
        .iter()
        .map(|c| (c.blob_id, c.size_bytes))
        .collect();
    let check = state.blobs.check_blobs(expected_blobs).await?;
    if check != BlobCheck::default() {
        return Err(AppError::Conflict(format!(
            "upload incomplete: of {} chunks, {} are missing and {} have the wrong size; \
             nothing was saved, upload the file again",
            req.chunks.len(),
            check.missing,
            check.wrong_size
        )));
    }

    // Waits for any concurrent insert of the same id, so `None` means a committed row exists.
    let inserted = sqlx::query_as::<_, NodeRow>(
        r#"
        INSERT INTO nodes (id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at)
        VALUES ($1, $2, $3, $4, $5, NOW(), NULL)
        ON CONFLICT (id) DO NOTHING
        RETURNING id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
        "#,
    )
    .bind(req.id)
    .bind(req.parent_id)
    .bind(req.is_dir)
    .bind(&encrypted_meta)
    .bind(req.version)
    .fetch_optional(&mut *tx)
    .await?;

    let node = match inserted {
        Some(node) => node,
        None => {
            let current = sqlx::query_as::<_, NodeRow>(
                r#"
                SELECT id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
                FROM nodes
                WHERE id = $1
                FOR UPDATE
                "#,
            )
            .bind(req.id)
            .fetch_one(&mut *tx)
            .await?;

            if current.deleted_at.is_some() {
                return Err(AppError::Conflict(format!(
                    "node {} has been deleted; upload it as a new node",
                    req.id
                )));
            }

            let current_chunks = fetch_chunks(&mut tx, req.id).await?;
            if is_retry_of(&req, &encrypted_meta, &current, &current_chunks) {
                return Ok(Json(build_node_response(current, current_chunks)));
            }
            if current.version.checked_add(1) != Some(req.version) {
                return Err(AppError::Conflict(format!(
                    "version conflict: node {} is at version {}, so version {} cannot replace it",
                    req.id, current.version, req.version
                )));
            }

            sqlx::query_as::<_, NodeRow>(
                r#"
                UPDATE nodes
                SET parent_id = $2, is_dir = $3, encrypted_meta = $4, version = $5, updated_at = NOW()
                WHERE id = $1
                RETURNING id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
                "#,
            )
            .bind(req.id)
            .bind(req.parent_id)
            .bind(req.is_dir)
            .bind(&encrypted_meta)
            .bind(req.version)
            .fetch_one(&mut *tx)
            .await?
        }
    };

    sqlx::query("DELETE FROM file_chunks WHERE node_id = $1")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    // One statement per batch: a large file has millions of chunks.
    for batch in req.chunks.chunks(CHUNK_INSERT_BATCH) {
        let indices: Vec<i32> = batch.iter().map(|c| c.chunk_index).collect();
        let blob_ids: Vec<Uuid> = batch.iter().map(|c| c.blob_id).collect();
        let sizes: Vec<i64> = batch.iter().map(|c| c.size_bytes).collect();
        sqlx::query(
            r#"
            INSERT INTO file_chunks (node_id, chunk_index, blob_id, size_bytes)
            SELECT $1, * FROM UNNEST($2::int4[], $3::uuid[], $4::int8[])
            "#,
        )
        .bind(req.id)
        .bind(&indices)
        .bind(&blob_ids)
        .bind(&sizes)
        .execute(&mut *tx)
        .await?;
    }

    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    let stored_chunks = fetch_chunks(&mut tx, req.id).await?;

    tx.commit().await?;

    Ok(Json(build_node_response(node, stored_chunks)))
}

async fn fetch_chunks(conn: &mut PgConnection, node_id: Uuid) -> Result<Vec<ChunkRow>, sqlx::Error> {
    sqlx::query_as::<_, ChunkRow>(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM file_chunks
        WHERE node_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(node_id)
    .fetch_all(conn)
    .await
}

/// `GET /api/v1/nodes` — list all non-deleted nodes with their ordered `file_chunks`.
async fn list_nodes(State(state): State<AppState>) -> Result<Json<Vec<NodeResponse>>, AppError> {
    let nodes = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
        FROM nodes
        WHERE deleted_at IS NULL
        ORDER BY updated_at DESC, id ASC
        "#,
    )
    .fetch_all(&state.pool)
    .await?;

    let mut responses = Vec::with_capacity(nodes.len());
    for node in nodes {
        let chunks = sqlx::query_as::<_, ChunkRow>(
            r#"
            SELECT chunk_index, blob_id, size_bytes
            FROM file_chunks
            WHERE node_id = $1
            ORDER BY chunk_index ASC
            "#,
        )
        .bind(node.id)
        .fetch_all(&state.pool)
        .await?;
        responses.push(build_node_response(node, chunks));
    }

    Ok(Json(responses))
}

/// `GET /api/v1/nodes/{node_id}` — fetch node metadata + ordered `file_chunks`.
async fn get_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<NodeResponse>, AppError> {
    let node = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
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

/// `DELETE /api/v1/nodes/{node_id}` — soft-delete (`deleted_at = NOW()`) and append `'DELETE'`
/// to `sync_events` inside a PostgreSQL transaction.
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

/// `GET /api/v1/sync/changes?since=<seq_id>&limit=<n>` — return ordered `sync_events` where
/// `seq_id > since` plus `latest_seq`.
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

fn decode_b64(input: &str, field: &'static str) -> Result<Vec<u8>, AppError> {
    B64_STANDARD
        .decode(input)
        .map_err(|_| AppError::BadRequest(format!("invalid base64 in {field}")))
}

fn build_node_response(node: NodeRow, chunks: Vec<ChunkRow>) -> NodeResponse {
    NodeResponse {
        id: node.id,
        parent_id: node.parent_id,
        is_dir: node.is_dir,
        encrypted_meta_b64: B64_STANDARD.encode(&node.encrypted_meta),
        version: node.version,
        chunks: chunks
            .into_iter()
            .map(|c| ChunkRefDto {
                chunk_index: c.chunk_index,
                blob_id: c.blob_id,
                size_bytes: c.size_bytes,
            })
            .collect(),
        updated_at: node.updated_at.timestamp(),
        deleted_at: node.deleted_at.map(|ts| ts.timestamp()),
    }
}
