use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{delete, get, post, put},
    Extension, Json, Router,
};
use base64::{
    engine::general_purpose::{STANDARD as B64_STANDARD, URL_SAFE_NO_PAD as B64_URL},
    Engine,
};
use chrono::{DateTime, Duration, Utc};
use rand::{rngs::SysRng, TryRng};
use serde::Deserialize;
use serde_json::json;
use sqlx::{FromRow, PgConnection, PgPool};
use subtle::ConstantTimeEq;
use tokio_util::io::ReaderStream;
use tower_http::{limit::RequestBodyLimitLayer, trace::TraceLayer};
use uuid::Uuid;

use crate::{
    config::RegistrationMode,
    dto::{
        AuthResponse, AuthStatusResponse, BlobUploadResponse, ChallengeRequest, ChallengeResponse,
        ChangesResponse, ChunkRefDto, CommitNodeRequest, KeyStoreDto, LoginRequest, LoginResponse,
        NodeResponse, RegisterRequest, SyncEventDto, TwoStepChallengeResponse,
    },
    error::AppError,
    gc::GC_LOCK_KEY,
    history,
    limits::{limit_sign_in, SignInLimiter},
    live::{self, Live},
    quota::QuotaLimit,
    recovery,
    storage::{BlobCheck, BlobStore},
    upgrade,
};

const CHUNK_INSERT_BATCH: usize = 10_000;

/// PostgreSQL advisory lock key serializing keystore writes.
pub(crate) const KEYSTORE_LOCK_KEY: i64 = 0x6f70_7364_6b73;

/// PostgreSQL advisory lock key serializing user registration.
pub(crate) const AUTH_REGISTER_LOCK_KEY: i64 = 0x6f70_7364_6175;

const SESSION_TOKEN_PREFIX: &str = "opsd_";
const SESSION_TTL_DAYS: i64 = 30;
const AUTH_VERIFIER_CONTEXT: &str = "opsdesk-drive v1 server-auth-verifier";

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
    build_router_with(state, Access::default())
}

/// Who may sign in or sign up, and how fast.
#[derive(Clone, Default)]
pub struct Access {
    /// Legacy switch: when true sign-up is closed even if `registration_mode` is open.
    pub registration_closed: bool,
    pub registration_mode: RegistrationMode,
    /// Alias for `registration_mode`; a non-open value takes precedence.
    pub signup_mode: RegistrationMode,
    /// Maximum stored bytes on this server; zero means unlimited.
    pub storage_limit_bytes: u64,
    pub limiter: SignInLimiter,
    pub people_limiter: crate::people::PeopleLimiter,
    pub live: Live,
}

/// [`build_router`] with settings other than the defaults.
pub fn build_router_with(state: AppState, access: Access) -> Router {
    let registration_mode = if access.registration_closed {
        RegistrationMode::Closed
    } else if access.signup_mode != RegistrationMode::Open {
        access.signup_mode
    } else {
        access.registration_mode
    };
    let storage_limit_bytes = access.storage_limit_bytes;

    let blob_routes = Router::new()
        .route(
            "/api/v1/blobs/{blob_id}",
            put(put_blob).get(get_blob).head(head_blob),
        )
        // Dynamic streaming enforcement of MAX_BLOB_BYTES happens inside BlobStore::put.
        .layer(DefaultBodyLimit::disable());

    let register_routes = Router::new()
        .route("/api/v1/auth/register", post(auth_register))
        .layer(middleware::from_fn_with_state(
            registration_mode,
            registration_gate,
        ));
    let public_auth_routes = Router::new()
        .merge(register_routes)
        .route("/api/v1/auth/challenge", post(auth_challenge))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/recovery/start", post(recovery::recovery_start))
        .route("/api/v1/auth/recovery/finish", post(recovery::recovery_finish))
        .merge(crate::two_step::public_routes())
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES))
        .layer(middleware::from_fn_with_state(access.limiter, limit_sign_in));

    let json_routes = Router::new()
        .route("/api/v1/auth/logout", post(auth_logout))
        .route("/api/v1/auth/password", post(recovery::change_password))
        .route("/api/v1/auth/recovery-key", put(recovery::set_recovery_key))
        .route("/api/v1/auth/upgrade", post(upgrade::upgrade_vault))
        .route("/api/v1/keystore/{id}", put(put_keystore).get(get_keystore))
        .route(
            "/api/v1/nodes/{node_id}",
            get(get_node).delete(delete_node),
        )
        .route(
            "/api/v1/nodes/{node_id}/versions",
            get(history::list_versions),
        )
        .route(
            "/api/v1/nodes/{node_id}/versions/{version}",
            get(history::get_version),
        )
        .route("/api/v1/trash", get(history::list_trash))
        .route("/api/v1/trash/{node_id}", delete(history::purge_node))
        .route(
            "/api/v1/trash/{node_id}/restore",
            post(history::restore_node),
        )
        .route("/api/v1/sync/changes", get(get_sync_changes))
        .route(
            "/api/v1/retention",
            get(history::get_retention).put(history::put_retention),
        )
        .route("/api/v1/usage", get(crate::usage::get_usage))
        .merge(crate::activity::routes())
        .merge(crate::devices::routes())
        .merge(crate::two_step::routes())
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES));

    let commit_routes = Router::new()
        .route("/api/v1/nodes", post(commit_node).get(list_nodes))
        .layer(DefaultBodyLimit::max(MAX_COMMIT_BODY_BYTES));

    let admin_routes = crate::invites::admin_routes().layer(
        middleware::from_fn_with_state(state.clone(), crate::invites::require_admin_token),
    );
    let api_routes = Router::new()
        .merge(json_routes)
        .merge(commit_routes)
        .merge(blob_routes)
        .merge(admin_routes)
        .merge(crate::shares::protected_routes())
        .merge(crate::requests::protected_routes())
        .merge(crate::people::protected_routes(access.people_limiter.clone()))
        .merge(live::routes(access.live))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_token,
        ));

    Router::new()
        .route("/healthz", get(healthz))
        .route("/api/v1/auth/status", get(auth_status))
        .merge(public_auth_routes)
        .merge(api_routes)
        .merge(crate::shares::public_routes())
        .merge(crate::requests::public_routes())
        .layer(TraceLayer::new_for_http())
        .layer(Extension(QuotaLimit(storage_limit_bytes)))
        .layer(Extension(registration_mode))
        .with_state(state)
}

/// Bearer token middleware applied to all protected `/api/v1/*` routes.
/// Accepts either the server's static `API_TOKEN` (for CLI/scripts) or a valid, non-expired,
/// non-revoked session token issued by `/api/v1/auth/login` or `/api/v1/auth/register`.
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

    let Some(token) = provided else {
        return Err(AppError::Unauthorized);
    };

    if constant_time_str_eq(token, &state.api_token) {
        return Ok(next.run(req).await);
    }

    if token.starts_with(SESSION_TOKEN_PREFIX) {
        let token_hash = hash_session_token(token);
        #[derive(sqlx::FromRow)]
        struct RenewRow {
            created_at: DateTime<Utc>,
            expires_at: DateTime<Utc>,
        }
        let session: Option<RenewRow> = sqlx::query_as(
            r#"
            SELECT created_at, expires_at
            FROM sessions
            WHERE token_hash = $1
              AND revoked_at IS NULL
              AND expires_at > NOW()
            "#,
        )
        .bind(token_hash.as_slice())
        .fetch_optional(&state.pool)
        .await?;

        if let Some(session) = session {
            // A device in use stays signed in. Renewing daily avoids a write per request.
            let renewed = (Utc::now() + Duration::days(SESSION_TTL_DAYS))
                .min(session.created_at + Duration::days(180));
            if renewed - session.expires_at > Duration::days(1) {
                sqlx::query("UPDATE sessions SET expires_at = $1 WHERE token_hash = $2")
                    .bind(renewed)
                    .bind(token_hash.as_slice())
                    .execute(&state.pool)
                    .await?;
            }
            crate::devices::touch(&state.pool, &token_hash).await?;
            return Ok(next.run(req).await);
        }
    }

    Err(AppError::Unauthorized)
}

pub(crate) fn constant_time_str_eq(a: &str, b: &str) -> bool {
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

/// `GET /api/v1/auth/status` — report whether an account or keystore already exists.
async fn auth_status(
    State(state): State<AppState>,
    Extension(registration_mode): Extension<RegistrationMode>,
) -> Result<Json<AuthStatusResponse>, AppError> {
    let has_users: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&state.pool)
        .await?;
    let has_keystore: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM key_store)")
        .fetch_one(&state.pool)
        .await?;
    Ok(Json(AuthStatusResponse {
        has_users,
        has_keystore,
        registration_mode: registration_mode.as_str().to_string(),
        invite_required: registration_mode == RegistrationMode::Invite,
        signup_open: registration_mode != RegistrationMode::Closed,
    }))
}

async fn registration_gate(
    State(mode): State<RegistrationMode>,
    mut req: Request,
    next: Next,
) -> Result<Response, AppError> {
    if mode == RegistrationMode::Closed {
        return Err(AppError::Forbidden(
            "new accounts are turned off on this server".to_string(),
        ));
    }
    req.extensions_mut().insert(mode);
    Ok(next.run(req).await)
}

/// `POST /api/v1/auth/register` — create the owner's zero-knowledge account + keystore and issue
/// a 30-day session token. Rejects registration once an account already exists, and refuses to
/// replace a keystore that already protects files, including any in the trash.
async fn auth_register(
    State(state): State<AppState>,
    Extension(registration_mode): Extension<RegistrationMode>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<AuthResponse>), AppError> {
    let account_id = validate_account_id(&req.account_id)?;
    if registration_mode == RegistrationMode::Invite
        && req
            .invite_code
            .as_deref()
            .is_none_or(|code| code.trim().is_empty())
    {
        return Err(AppError::Forbidden(
            "an invitation code is required to create an account on this server".to_string(),
        ));
    }
    let salt = decode_b64(&req.salt_b64, "salt_b64")?;
    let auth_key = decode_b64(&req.auth_key_b64, "auth_key_b64")?;
    if salt.len() < 16 || auth_key.len() != 32 {
        return Err(AppError::BadRequest(
            "salt must be >= 16 bytes and auth_key must be 32 bytes".to_string(),
        ));
    }

    let ks_salt = decode_b64(&req.keystore.salt_b64, "keystore.salt_b64")?;
    let ks_wrapped = decode_b64(
        &req.keystore.wrapped_master_key_b64,
        "keystore.wrapped_master_key_b64",
    )?;
    if ks_salt.is_empty() || ks_wrapped.is_empty() {
        return Err(AppError::BadRequest(
            "keystore salt and wrapped_master_key must be non-empty".to_string(),
        ));
    }
    let pq_public_key = req
        .keystore
        .pq_public_key_b64
        .as_deref()
        .map(|v| decode_b64(v, "keystore.pq_public_key_b64"))
        .transpose()?;
    let wrapped_pq_secret_key = req
        .keystore
        .wrapped_pq_secret_key_b64
        .as_deref()
        .map(|v| decode_b64(v, "keystore.wrapped_pq_secret_key_b64"))
        .transpose()?;

    let mut tx = state.pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(AUTH_REGISTER_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEYSTORE_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let existing_users: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&mut *tx)
        .await?;
    if existing_users {
        return Err(AppError::Conflict(
            "an account is already registered on this server; sign in instead".to_string(),
        ));
    }

    let has_files: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM nodes WHERE purged_at IS NULL)")
            .fetch_one(&mut *tx)
            .await?;
    let has_keystore: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM key_store WHERE id = 'default')")
            .fetch_one(&mut *tx)
            .await?;
    if has_keystore && has_files {
        return Err(AppError::Conflict(
            "this server already has an initialized vault with files (possibly in the trash); back up and migrate before registering a new account"
                .to_string(),
        ));
    }
    if has_keystore {
        let provided = headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.strip_prefix("Bearer "));
        let authorized = provided
            .map(|token| constant_time_str_eq(token, &state.api_token))
            .unwrap_or(false);
        if !authorized {
            return Err(AppError::Unauthorized);
        }
    }

    // Archive any empty legacy keystore before replacing it so no key bundle is ever lost.
    sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key
        FROM key_store
        WHERE id = 'default'
        "#,
    )
    .execute(&mut *tx)
    .await?;

    let updated_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO key_store (id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, updated_at)
        VALUES ('default', $1, $2, $3, $4, $5, NOW())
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
    .bind(&req.keystore.cipher_suite)
    .bind(&ks_salt)
    .bind(&ks_wrapped)
    .bind(&pq_public_key)
    .bind(&wrapped_pq_secret_key)
    .fetch_one(&mut *tx)
    .await?;

    let user_id = Uuid::new_v4();
    let mut auth_salt = [0u8; 16];
    fill_random(&mut auth_salt);
    let auth_verifier = compute_auth_verifier(&auth_salt, &auth_key);

    sqlx::query(
        r#"
        INSERT INTO users (id, account_id, salt, auth_salt, auth_verifier, keystore_id)
        VALUES ($1, $2, $3, $4, $5, 'default')
        "#,
    )
    .bind(user_id)
    .bind(&account_id)
    .bind(&salt)
    .bind(auth_salt.as_slice())
    .bind(auth_verifier.as_slice())
    .execute(&mut *tx)
    .await?;

    if registration_mode == RegistrationMode::Invite {
        let code = req
            .invite_code
            .as_deref()
            .expect("invitation code checked above");
        crate::invites::consume(&mut tx, code, user_id).await?;
    }

    let (session_token, expires_at) = insert_session(&mut tx, user_id).await?;

    tx.commit().await?;
    tracing::info!(user_id = %user_id, "registered zero-knowledge owner account");

    Ok((
        StatusCode::CREATED,
        Json(AuthResponse {
            session_token,
            expires_at: expires_at.timestamp(),
            keystore: KeyStoreDto {
                updated_at: Some(updated_at.timestamp()),
                ..req.keystore
            },
            two_step_disabled: false,
            notice: None,
        }),
    ))
}

/// `POST /api/v1/auth/challenge` — return the Argon2id salt for a blind `account_id` so the
/// client can derive its split `(kek, auth_key)` locally.
async fn auth_challenge(
    State(state): State<AppState>,
    Json(req): Json<ChallengeRequest>,
) -> Result<Json<ChallengeResponse>, AppError> {
    let account_id = validate_account_id(&req.account_id)?;
    let salt: Option<Vec<u8>> = sqlx::query_scalar("SELECT salt FROM users WHERE account_id = $1")
        .bind(&account_id)
        .fetch_optional(&state.pool)
        .await?;

    let Some(salt) = salt else {
        return Err(AppError::NotFound(
            "no account found for that email; click Create Account to set up your vault"
                .to_string(),
        ));
    };

    Ok(Json(ChallengeResponse {
        salt_b64: B64_STANDARD.encode(&salt),
    }))
}

/// `POST /api/v1/auth/login` — verify the client's split `auth_key` in constant time. When two-step
/// sign-in is on, returns a short-lived challenge instead of a session until the code is verified.
async fn auth_login(
    State(state): State<AppState>,
    Json(req): Json<LoginRequest>,
) -> Result<Json<LoginResponse>, AppError> {
    let account_id = validate_account_id(&req.account_id)?;
    let auth_key = decode_b64(&req.auth_key_b64, "auth_key_b64")?;
    if auth_key.len() != 32 {
        return Err(AppError::Unauthorized);
    }

    #[derive(FromRow)]
    struct UserRow {
        id: Uuid,
        auth_salt: Vec<u8>,
        auth_verifier: Vec<u8>,
        keystore_id: String,
    }

    let user = sqlx::query_as::<_, UserRow>(
        "SELECT id, auth_salt, auth_verifier, keystore_id FROM users WHERE account_id = $1",
    )
    .bind(&account_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or(AppError::Unauthorized)?;

    let expected = compute_auth_verifier(&user.auth_salt, &auth_key);
    let matches = user.auth_verifier.len() == expected.len()
        && bool::from(user.auth_verifier.as_slice().ct_eq(expected.as_slice()));
    if !matches {
        return Err(AppError::Unauthorized);
    }

    let mut tx = state.pool.begin().await?;
    if crate::two_step::is_enabled(&mut tx, user.id).await? {
        let (challenge_token, expires_at) = crate::two_step::create_challenge(&mut tx, user.id)
            .await?;
        tx.commit().await?;
        return Ok(Json(LoginResponse::TwoStepRequired(
            TwoStepChallengeResponse {
                two_step_required: true,
                challenge_token,
                challenge_expires_at: expires_at.timestamp(),
            },
        )));
    }
    let (session_token, expires_at) = insert_session(&mut tx, user.id).await?;
    let keystore = fetch_keystore_row(&mut tx, &user.keystore_id).await?;
    tx.commit().await?;

    Ok(Json(LoginResponse::Session(AuthResponse {
        session_token,
        expires_at: expires_at.timestamp(),
        keystore,
        two_step_disabled: false,
        notice: None,
    })))
}

/// `POST /api/v1/auth/logout` — revoke the caller's session token.
async fn auth_logout(State(state): State<AppState>, req: Request) -> Result<StatusCode, AppError> {
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.strip_prefix("Bearer "));

    if let Some(token) = provided
        && token.starts_with(SESSION_TOKEN_PREFIX)
    {
        let token_hash = hash_session_token(token);
        sqlx::query(
            "UPDATE sessions SET revoked_at = NOW() WHERE token_hash = $1 AND revoked_at IS NULL",
        )
        .bind(token_hash.as_slice())
        .execute(&state.pool)
        .await?;
    }

    Ok(StatusCode::NO_CONTENT)
}

pub(crate) fn validate_account_id(raw: &str) -> Result<String, AppError> {
    let id = raw.trim().to_ascii_lowercase();
    if id.len() != 64 || !id.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::BadRequest(
            "account_id must be a 64-character hex digest".to_string(),
        ));
    }
    Ok(id)
}

pub(crate) fn fill_random(dest: &mut [u8]) {
    SysRng
        .try_fill_bytes(dest)
        .expect("OS cryptographic random number generator failed");
}

pub(crate) fn compute_auth_verifier(auth_salt: &[u8], auth_key: &[u8]) -> [u8; 32] {
    let mut input = Vec::with_capacity(auth_salt.len() + auth_key.len());
    input.extend_from_slice(auth_salt);
    input.extend_from_slice(auth_key);
    blake3::derive_key(AUTH_VERIFIER_CONTEXT, &input)
}

pub(crate) fn hash_session_token(token: &str) -> [u8; 32] {
    *blake3::hash(token.as_bytes()).as_bytes()
}

pub(crate) async fn insert_session(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<(String, DateTime<Utc>), AppError> {
    let mut raw = [0u8; 32];
    fill_random(&mut raw);
    let session_token = format!("{SESSION_TOKEN_PREFIX}{}", B64_URL.encode(raw));
    let token_hash = hash_session_token(&session_token);
    let expires_at = Utc::now() + Duration::days(SESSION_TTL_DAYS);

    sqlx::query(
        r#"
        INSERT INTO sessions (id, user_id, token_hash, expires_at)
        VALUES ($1, $2, $3, $4)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(token_hash.as_slice())
    .bind(expires_at)
    .execute(conn)
    .await?;

    Ok((session_token, expires_at))
}

pub(crate) async fn fetch_keystore_row(conn: &mut PgConnection, id: &str) -> Result<KeyStoreDto, AppError> {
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
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("keystore '{id}' not found")))?;

    Ok(KeyStoreDto {
        cipher_suite: row.cipher_suite,
        salt_b64: B64_STANDARD.encode(&row.salt),
        wrapped_master_key_b64: B64_STANDARD.encode(&row.wrapped_master_key),
        pq_public_key_b64: row.pq_public_key.map(|b| B64_STANDARD.encode(b)),
        wrapped_pq_secret_key_b64: row.wrapped_pq_secret_key.map(|b| B64_STANDARD.encode(b)),
        updated_at: Some(row.updated_at.timestamp()),
    })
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

    // A recovery key wraps the vault's own keys, so it opens nothing once those are different.
    if archived.rows_affected() > 0 {
        sqlx::query(
            "DELETE FROM recovery_keys WHERE user_id IN (SELECT id FROM users WHERE keystore_id = $1)",
        )
        .bind(&id)
        .execute(&mut *tx)
        .await?;
    }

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
    Extension(quota): Extension<QuotaLimit>,
    headers: HeaderMap,
    body: Body,
) -> Result<(StatusCode, Json<BlobUploadResponse>), AppError> {
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let referenced: bool = sqlx::query_scalar(
        r#"
        SELECT EXISTS (
            SELECT 1 FROM file_chunks WHERE blob_id = $1
            UNION ALL
            SELECT 1 FROM node_version_chunks WHERE blob_id = $1
            UNION ALL
            SELECT 1 FROM share_blobs WHERE blob_id = $1
            UNION ALL
            SELECT 1 FROM people_share_chunks WHERE blob_id = $1
            UNION ALL
            SELECT 1 FROM file_request_upload_chunks WHERE blob_id = $1
        )
        "#,
    )
    .bind(blob_id)
    .fetch_one(&state.pool)
    .await?;
    if referenced {
        return Err(AppError::Conflict(
            "blob is referenced by stored data and cannot be replaced".to_string(),
        ));
    }
    let expected_len = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.trim().parse::<u64>().ok());
    let guard =
        crate::quota::UploadGuard::start(state.pool.clone(), quota.0, blob_id, expected_len)
            .await?;
    let watched = guard.clone();
    let stream = guard.into_stream(body.into_data_stream());
    let outcome = match state.blobs.put(blob_id, stream).await {
        Ok(outcome) => outcome,
        Err(err) => {
            let exceeded = watched.exceeded();
            watched.release().await;
            if exceeded {
                return Err(AppError::QuotaExceeded(
                    "storage limit exceeded while uploading".to_string(),
                ));
            }
            return Err(err.into());
        }
    };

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
pub(crate) struct NodeRow {
    pub(crate) id: Uuid,
    pub(crate) parent_id: Option<Uuid>,
    pub(crate) is_dir: bool,
    pub(crate) encrypted_meta: Vec<u8>,
    pub(crate) version: i64,
    pub(crate) updated_at: DateTime<Utc>,
    pub(crate) deleted_at: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
pub(crate) struct ChunkRow {
    pub(crate) chunk_index: i32,
    pub(crate) blob_id: Uuid,
    pub(crate) size_bytes: i64,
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
/// returns the stored node. A replaced version of a file is kept for a while.
async fn commit_node(
    State(state): State<AppState>,
    Extension(quota): Extension<QuotaLimit>,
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

    if let Some(parent_id) = req.parent_id {
        if parent_id == req.id {
            return Err(AppError::BadRequest(
                "a node cannot be its own parent".to_string(),
            ));
        }
        let parent: Option<(bool, Option<DateTime<Utc>>)> =
            sqlx::query_as(
                r#"
                SELECT is_dir, purged_at
                FROM nodes
                WHERE id = $1
                FOR UPDATE
                "#,
            )
            .bind(parent_id)
            .fetch_optional(&mut *tx)
            .await?;
        let Some((is_dir, purged_at)) = parent else {
            return Err(AppError::BadRequest(
                "invalid parent_id foreign key reference".to_string(),
            ));
        };
        if !is_dir || purged_at.is_some() {
            return Err(AppError::BadRequest(
                "parent_id must reference a folder that has not been purged".to_string(),
            ));
        }
        // A folder moved into one that another device just moved into it is let through: the
        // apps notice such a loop and take it apart, and refusing would leave them stuck.
    }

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
                // A rename reuses the chunks of the version before it, so equal chunks do not show
                // that it is the same rename: another device may have renamed the file first.
                if encrypted_meta != current.encrypted_meta
                    && history::reuses_previous_chunks(&mut tx, current.id, current.version).await?
                {
                    return Err(AppError::Conflict(format!(
                        "version conflict: node {} was changed by another device at version {}",
                        req.id, current.version
                    )));
                }
                return Ok(Json(build_node_response(current, current_chunks)));
            }
            if current.version.checked_add(1) != Some(req.version) {
                return Err(AppError::Conflict(format!(
                    "version conflict: node {} is at version {}, so version {} cannot replace it",
                    req.id, current.version, req.version
                )));
            }

            if !current.is_dir {
                history::keep_version(&mut tx, &current).await?;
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

    history::lock_events(&mut tx).await?;
    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    if quota.0 > 0 && !req.chunks.is_empty() {
        let blob_ids: Vec<Uuid> = req.chunks.iter().map(|c| c.blob_id).collect();
        if let Err(err) = crate::quota::check_commit(&mut tx, quota.0, &blob_ids).await {
            tx.rollback().await?;
            crate::quota::release_reservations(&state.pool, &blob_ids).await;
            return Err(err);
        }
    }

    let stored_chunks = fetch_chunks(&mut tx, req.id).await?;

    tx.commit().await?;

    Ok(Json(build_node_response(node, stored_chunks)))
}

pub(crate) async fn fetch_chunks(
    conn: &mut PgConnection,
    node_id: Uuid,
) -> Result<Vec<ChunkRow>, sqlx::Error> {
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
///
/// Deleted nodes are returned with `deleted_at` set; once deleted for good, without metadata or
/// chunks.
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

/// `DELETE /api/v1/nodes/{node_id}` — move to the trash (`deleted_at = NOW()`) and append
/// `'DELETE'` to `sync_events` inside a PostgreSQL transaction.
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

    history::lock_events(&mut tx).await?;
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

pub(crate) fn decode_b64(input: &str, field: &'static str) -> Result<Vec<u8>, AppError> {
    B64_STANDARD
        .decode(input)
        .map_err(|_| AppError::BadRequest(format!("invalid base64 in {field}")))
}

pub(crate) fn build_node_response(node: NodeRow, chunks: Vec<ChunkRow>) -> NodeResponse {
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
