//! View-only file shares between two accounts on the same server.
//!
//! The server stores blind account ids, public keys, and the recipient-sealed file key/metadata.
//! It never sees an email address, file name, or file key. Session tokens are required throughout;
//! looking up an account's public key is also rate limited to slow down account enumeration.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::get,
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgPool};
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::{
    error::AppError,
    gc::GC_LOCK_KEY,
    routes::{decode_b64, hash_session_token, validate_account_id, AppState},
    storage::BlobStore,
};

/// Public key length of the hybrid `ML-KEM-1024 + X25519` key.
const PQ_PUBLIC_KEY_BYTES: usize = 1568 + 32;
const MAX_ENCRYPTED_PAYLOAD_BYTES: usize = 64 * 1024;

/// How many key lookups one signed-in token may make per window.
pub const LOOKUP_LIMIT: u32 = 20;
const LOOKUP_WINDOW: Duration = Duration::from_secs(10 * 60);
const MAX_TRACKED_TOKENS: usize = 10_000;

struct LookupWindow {
    count: u32,
    reset_at: Instant,
}

/// Limits public-key lookups per session token, whether or not the account exists.
#[derive(Clone, Default)]
pub struct PeopleLimiter {
    lookups: Arc<Mutex<HashMap<[u8; 32], LookupWindow>>>,
}

impl PeopleLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    fn check(&self, token: &str, now: Instant) -> Result<(), Duration> {
        let key = hash_session_token(token);
        let mut map = self.lookups.lock().unwrap();
        if map.len() >= MAX_TRACKED_TOKENS {
            map.retain(|_, entry| entry.reset_at > now);
            if map.len() >= MAX_TRACKED_TOKENS {
                map.clear();
            }
        }
        let entry = map.entry(key).or_insert_with(|| LookupWindow {
            count: 0,
            reset_at: now + LOOKUP_WINDOW,
        });
        if now >= entry.reset_at {
            entry.count = 0;
            entry.reset_at = now + LOOKUP_WINDOW;
        }
        if entry.count >= LOOKUP_LIMIT {
            return Err(entry.reset_at.saturating_duration_since(now));
        }
        entry.count += 1;
        Ok(())
    }
}

async fn limit_people_lookups(
    State(limiter): State<PeopleLimiter>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let token = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .unwrap_or("");
    if let Err(wait) = limiter.check(token, Instant::now()) {
        return Err(AppError::TooManyRequests(wait.as_secs() + 1));
    }
    Ok(next.run(req).await)
}

pub fn protected_routes(limiter: PeopleLimiter) -> Router<AppState> {
    let lookup = Router::new()
        .route("/api/v1/people/lookup/{account_id}", get(lookup_person))
        .layer(middleware::from_fn_with_state(limiter, limit_people_lookups));
    Router::new()
        .merge(lookup)
        .route(
            "/api/v1/people/shares",
            get(list_outgoing_shares).post(create_person_share),
        )
        .route(
            "/api/v1/people/shares/{share_id}",
            get(get_person_share).delete(revoke_person_share),
        )
        .route(
            "/api/v1/people/shares/{share_id}/blobs/{blob_id}",
            get(get_person_share_blob),
        )
        .route("/api/v1/people/shared-with-me", get(list_shared_with_me))
}

#[derive(FromRow)]
struct Caller {
    account_id: String,
}

/// The account making the request. The server's static `API_TOKEN` belongs to no account.
async fn signed_in_caller(pool: &PgPool, headers: &HeaderMap) -> Result<Caller, AppError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    sqlx::query_as(
        r#"
        SELECT u.account_id
        FROM sessions s JOIN users u ON u.id = s.user_id
        WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > NOW()
        "#,
    )
    .bind(hash_session_token(token).as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Forbidden("sign in with your password to share files".to_string()))
}

async fn account_public_key(pool: &PgPool, account_id: &str) -> Result<Option<Vec<u8>>, AppError> {
    let key: Option<Option<Vec<u8>>> = sqlx::query_scalar(
        r#"
        SELECT k.pq_public_key
        FROM users u JOIN key_store k ON k.id = u.keystore_id
        WHERE u.account_id = $1
        "#,
    )
    .bind(account_id)
    .fetch_optional(pool)
    .await?;
    Ok(key.flatten())
}

fn is_pq_public_key(key: &[u8]) -> bool {
    key.len() == PQ_PUBLIC_KEY_BYTES
}

#[derive(Serialize)]
struct PersonKeyResponse {
    account_id: String,
    public_key_b64: String,
}

/// `GET /api/v1/people/lookup/{account_id}` — look up an account's public key by blind account id.
async fn lookup_person(
    State(state): State<AppState>,
    Path(raw_account_id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<PersonKeyResponse>, AppError> {
    let _caller = signed_in_caller(&state.pool, &headers).await?;
    let account_id = validate_account_id(&raw_account_id)?;
    let key = account_public_key(&state.pool, &account_id)
        .await?
        .filter(|key| key.len() == PQ_PUBLIC_KEY_BYTES)
        .ok_or_else(|| AppError::NotFound("no account found for that email".to_string()))?;
    Ok(Json(PersonKeyResponse {
        account_id,
        public_key_b64: B64_STANDARD.encode(key),
    }))
}

#[derive(Deserialize)]
struct CreatePersonShareRequest {
    node_id: Uuid,
    node_version: i64,
    recipient_account_id: String,
    recipient_public_key_b64: String,
    encrypted_payload_b64: String,
}

#[derive(Serialize)]
struct PersonShareCreated {
    id: Uuid,
    created_at: i64,
}

#[derive(FromRow)]
struct ShareRow {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    sender_account_id: String,
    recipient_account_id: String,
    sender_public_key: Vec<u8>,
    recipient_public_key: Vec<u8>,
    encrypted_payload: Vec<u8>,
    created_at: DateTime<Utc>,
}

#[derive(Serialize)]
struct PersonShareDto {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    sender_account_id: String,
    recipient_account_id: String,
    sender_public_key_b64: String,
    recipient_public_key_b64: String,
    encrypted_payload_b64: String,
    created_at: i64,
}

impl ShareRow {
    fn into_dto(self) -> PersonShareDto {
        PersonShareDto {
            id: self.id,
            node_id: self.node_id,
            node_version: self.node_version,
            sender_account_id: self.sender_account_id,
            recipient_account_id: self.recipient_account_id,
            sender_public_key_b64: B64_STANDARD.encode(self.sender_public_key),
            recipient_public_key_b64: B64_STANDARD.encode(self.recipient_public_key),
            encrypted_payload_b64: B64_STANDARD.encode(self.encrypted_payload),
            created_at: self.created_at.timestamp(),
        }
    }
}

#[derive(FromRow)]
struct ShareChunkRow {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(FromRow)]
struct NodeShareState {
    version: i64,
    is_dir: bool,
    deleted_at: Option<DateTime<Utc>>,
    purged_at: Option<DateTime<Utc>>,
}

#[derive(Serialize)]
struct ShareChunkDto {
    chunk_index: i32,
    blob_id: Uuid,
    size_bytes: i64,
}

#[derive(Serialize)]
struct PersonShareManifest {
    id: Uuid,
    node_id: Uuid,
    node_version: i64,
    sender_account_id: String,
    recipient_account_id: String,
    sender_public_key_b64: String,
    recipient_public_key_b64: String,
    encrypted_payload_b64: String,
    created_at: i64,
    chunks: Vec<ShareChunkDto>,
}

/// `POST /api/v1/people/shares` — share one file with another account, read only.
async fn create_person_share(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CreatePersonShareRequest>,
) -> Result<(StatusCode, Json<PersonShareCreated>), AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let recipient_account_id = validate_account_id(&req.recipient_account_id)?;
    if recipient_account_id == caller.account_id {
        return Err(AppError::BadRequest(
            "you cannot share a file with yourself".to_string(),
        ));
    }
    if req.node_version < 1 {
        return Err(AppError::BadRequest(
            "node_version must be >= 1".to_string(),
        ));
    }
    let payload = decode_b64(&req.encrypted_payload_b64, "encrypted_payload_b64")?;
    if payload.is_empty() || payload.len() > MAX_ENCRYPTED_PAYLOAD_BYTES {
        return Err(AppError::BadRequest(format!(
            "encrypted_payload_b64 must decode to 1..={MAX_ENCRYPTED_PAYLOAD_BYTES} bytes"
        )));
    }
    let recipient_key = decode_b64(&req.recipient_public_key_b64, "recipient_public_key_b64")?;
    if !is_pq_public_key(&recipient_key) {
        return Err(AppError::BadRequest(
            "recipient_public_key_b64 must be a post-quantum public key".to_string(),
        ));
    }
    let sender_key = account_public_key(&state.pool, &caller.account_id)
        .await?
        .filter(|key| key.len() == PQ_PUBLIC_KEY_BYTES)
        .ok_or_else(|| {
            AppError::BadRequest("your account has no post-quantum public key".to_string())
        })?;

    let mut tx = state.pool.begin().await?;
    // Keeps GC from reclaiming a chunk between taking the snapshot and committing the share.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let stored_recipient_key: Option<Option<Vec<u8>>> = sqlx::query_scalar(
        r#"
        SELECT k.pq_public_key
        FROM users u JOIN key_store k ON k.id = u.keystore_id
        WHERE u.account_id = $1
        "#,
    )
    .bind(&recipient_account_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(stored_recipient_key) = stored_recipient_key else {
        return Err(AppError::NotFound(
            "recipient account not found".to_string(),
        ));
    };
    if stored_recipient_key.as_deref() != Some(recipient_key.as_slice()) {
        return Err(AppError::Conflict(
            "this person's public key changed; look them up again and compare the new safety \
             number before sharing"
                .to_string(),
        ));
    }

    let node: Option<NodeShareState> = sqlx::query_as(
        r#"
        SELECT version, is_dir, deleted_at, purged_at
        FROM nodes
        WHERE id = $1
        FOR UPDATE
        "#,
    )
    .bind(req.node_id)
    .fetch_optional(&mut *tx)
    .await?;
    let Some(node) = node else {
        return Err(AppError::NotFound(format!(
            "node {} not found",
            req.node_id
        )));
    };
    if node.deleted_at.is_some() || node.purged_at.is_some() {
        return Err(AppError::NotFound(format!(
            "node {} not found",
            req.node_id
        )));
    }
    if node.is_dir {
        return Err(AppError::BadRequest(
            "only files can be shared with people".to_string(),
        ));
    }
    if node.version != req.node_version {
        return Err(AppError::Conflict(
            "the file changed; share the current version again".to_string(),
        ));
    }
    let shared_by_another: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS(
            SELECT 1 FROM people_shares
            WHERE node_id = $1 AND sender_account_id <> $2
        )
        "#,
    )
    .bind(req.node_id)
    .bind(&caller.account_id)
    .fetch_one(&mut *tx)
    .await?;
    if shared_by_another {
        return Err(AppError::Forbidden(
            "only the file's owner can share it with other people".to_string(),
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
    for (expected, chunk) in chunks.iter().enumerate() {
        if i64::from(chunk.chunk_index) != i64::try_from(expected).unwrap_or(i64::MAX) {
            return Err(AppError::Conflict(
                "node has non-contiguous chunks".to_string(),
            ));
        }
    }

    let id = Uuid::new_v4();
    let created_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO people_shares
            (id, node_id, node_version, sender_account_id, recipient_account_id,
             sender_public_key, recipient_public_key, encrypted_payload)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        RETURNING created_at
        "#,
    )
    .bind(id)
    .bind(req.node_id)
    .bind(req.node_version)
    .bind(&caller.account_id)
    .bind(&recipient_account_id)
    .bind(&sender_key)
    .bind(&recipient_key)
    .bind(&payload)
    .fetch_one(&mut *tx)
    .await?;

    for chunk in &chunks {
        sqlx::query(
            r#"
            INSERT INTO people_share_chunks (share_id, chunk_index, blob_id, size_bytes)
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
    Ok((
        StatusCode::CREATED,
        Json(PersonShareCreated {
            id,
            created_at: created_at.timestamp(),
        }),
    ))
}

async fn list_outgoing_shares(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PersonShareDto>>, AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let rows: Vec<ShareRow> = sqlx::query_as(
        r#"
        SELECT id, node_id, node_version, sender_account_id, recipient_account_id,
               sender_public_key, recipient_public_key, encrypted_payload, created_at
        FROM active_people_shares
        WHERE sender_account_id = $1
        ORDER BY created_at DESC, id
        "#,
    )
    .bind(&caller.account_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows.into_iter().map(ShareRow::into_dto).collect()))
}

async fn list_shared_with_me(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<PersonShareDto>>, AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let rows: Vec<ShareRow> = sqlx::query_as(
        r#"
        SELECT id, node_id, node_version, sender_account_id, recipient_account_id,
               sender_public_key, recipient_public_key, encrypted_payload, created_at
        FROM active_people_shares
        WHERE recipient_account_id = $1
        ORDER BY created_at DESC, id
        "#,
    )
    .bind(&caller.account_id)
    .fetch_all(&state.pool)
    .await?;
    Ok(Json(rows.into_iter().map(ShareRow::into_dto).collect()))
}

async fn get_person_share(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<PersonShareManifest>, AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let row: Option<ShareRow> = sqlx::query_as(
        r#"
        SELECT id, node_id, node_version, sender_account_id, recipient_account_id,
               sender_public_key, recipient_public_key, encrypted_payload, created_at
        FROM active_people_shares
        WHERE id = $1 AND recipient_account_id = $2
        "#,
    )
    .bind(share_id)
    .bind(&caller.account_id)
    .fetch_optional(&state.pool)
    .await?;
    let row = row.ok_or_else(|| AppError::NotFound("share not found".to_string()))?;

    let chunks: Vec<ShareChunkRow> = sqlx::query_as(
        r#"
        SELECT chunk_index, blob_id, size_bytes
        FROM people_share_chunks
        WHERE share_id = $1
        ORDER BY chunk_index ASC
        "#,
    )
    .bind(share_id)
    .fetch_all(&state.pool)
    .await?;
    let dto = row.into_dto();
    Ok(Json(PersonShareManifest {
        id: dto.id,
        node_id: dto.node_id,
        node_version: dto.node_version,
        sender_account_id: dto.sender_account_id,
        recipient_account_id: dto.recipient_account_id,
        sender_public_key_b64: dto.sender_public_key_b64,
        recipient_public_key_b64: dto.recipient_public_key_b64,
        encrypted_payload_b64: dto.encrypted_payload_b64,
        created_at: dto.created_at,
        chunks: chunks
            .into_iter()
            .map(|chunk| ShareChunkDto {
                chunk_index: chunk.chunk_index,
                blob_id: chunk.blob_id,
                size_bytes: chunk.size_bytes,
            })
            .collect(),
    }))
}

async fn revoke_person_share(
    State(state): State<AppState>,
    Path(share_id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let updated = sqlx::query(
        r#"
        UPDATE people_shares
        SET revoked_at = NOW()
        WHERE id = $1 AND sender_account_id = $2 AND revoked_at IS NULL
        "#,
    )
    .bind(share_id)
    .bind(&caller.account_id)
    .execute(&state.pool)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound("share not found".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn get_person_share_blob(
    State(state): State<AppState>,
    Path((share_id, raw_blob_id)): Path<(Uuid, String)>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    let caller = signed_in_caller(&state.pool, &headers).await?;
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let allowed: Option<(i64,)> = sqlx::query_as(
        r#"
        SELECT c.size_bytes
        FROM people_share_chunks c
        JOIN active_people_shares s ON s.id = c.share_id
        WHERE c.share_id = $1 AND c.blob_id = $2 AND s.recipient_account_id = $3
        "#,
    )
    .bind(share_id)
    .bind(blob_id)
    .bind(&caller.account_id)
    .fetch_optional(&state.pool)
    .await?;
    let Some((size_bytes,)) = allowed else {
        return Err(AppError::NotFound("blob is not in this share".to_string()));
    };

    let (file, len) = state.blobs.get(blob_id).await?;
    let declared_size = i64::try_from(len)
        .map_err(|_| AppError::ServiceUnavailable("blob size overflow".to_string()))?;
    if declared_size != size_bytes {
        return Err(AppError::NotFound(
            "shared blob size mismatch".to_string(),
        ));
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lookup_limiter_allows_burst_then_waits() {
        let limiter = PeopleLimiter::new();
        let now = Instant::now();
        for _ in 0..LOOKUP_LIMIT {
            limiter.check("opsd_test", now).unwrap();
        }
        let wait = limiter.check("opsd_test", now).unwrap_err();
        assert!(wait > Duration::ZERO && wait <= LOOKUP_WINDOW);
        // Another token is not affected.
        limiter.check("opsd_other", now).unwrap();
        // Once the window passes, the token works again.
        limiter.check("opsd_test", now + LOOKUP_WINDOW).unwrap();
    }
}
