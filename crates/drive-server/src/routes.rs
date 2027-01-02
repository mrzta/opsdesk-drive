use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    body::Body,
    extract::{DefaultBodyLimit, Path, Query, Request, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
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
use sqlx::{FromRow, PgConnection};
use subtle::ConstantTimeEq;
use tower_http::{
    limit::RequestBodyLimitLayer,
    timeout::{RequestBodyTimeoutLayer, TimeoutLayer},
    trace::TraceLayer,
};
use tokio::sync::Semaphore;
use uuid::Uuid;

use crate::{
    admin_login,
    dto::{
        AuthResponse, AuthStatusResponse, BlobUploadResponse, ChallengeRequest, ChallengeResponse,
        ChangesResponse, ChunkRefDto, CommitNodeRequest, KeyStoreDto, LoginRequest, LoginResponse,
        NodeResponse, PutKeyStoreRequest, RegisterRequest, SyncEventDto, TwoStepChallengeResponse,
    },
    error::AppError,
    gc::GC_LOCK_KEY,
    history,
    limits::{limit_at_once, limit_requests, limit_sign_in, RequestLimiter, SignInLimiter},
    live::{self, Live},
    recovery,
    shared_folders::WithKey,
    storage::{BlobCheck, BlobStore},
    upgrade,
    tables::Tables,
    web,
};

const UNKNOWN_SALT_CONTEXT: &str = "opsdesk-drive 2026-12-29 salt for unknown accounts v1";
const CHUNK_INSERT_BATCH: usize = 10_000;

/// PostgreSQL advisory lock key serializing keystore writes.
pub(crate) const KEYSTORE_LOCK_KEY: i64 = 0x6f70_7364_6b73;

/// PostgreSQL advisory lock key serializing user registration.
pub(crate) const AUTH_REGISTER_LOCK_KEY: i64 = 0x6f70_7364_6175;

pub(crate) const SESSION_TOKEN_PREFIX: &str = "opsd_";
/// Of a browser's session. A server from before 2.1, which would let it do everything, does not know it.
pub(crate) const BROWSER_TOKEN_PREFIX: &str = "opsb_";
const BROWSER_TOKEN_CONTEXT: &str = "opsdesk-drive 2027-01-02 browser session v1";

/// Whether this looks like the token of a session.
fn is_session_token(token: &str) -> bool {
    token.starts_with(SESSION_TOKEN_PREFIX) || token.starts_with(BROWSER_TOKEN_PREFIX)
}
const SESSION_TTL_DAYS: i64 = 30;
const AUTH_VERIFIER_CONTEXT: &str = "opsdesk-drive v1 server-auth-verifier";

pub(crate) const MAX_JSON_BODY_BYTES: usize = 2 * 1024 * 1024; // 2 MiB safety cap for JSON API bodies

/// Real details are some hundred bytes, and at most some ten thousand for a very large file.
pub(crate) const MAX_DETAILS_BYTES: usize = 1024 * 1024;

/// Cap for node commits, which list every chunk of a file at up to ~95 bytes per 1 MiB chunk:
/// enough for a single file of about 2.7 TiB.
pub(crate) const MAX_COMMIT_BODY_BYTES: usize = 256 * 1024 * 1024;

/// Whether a path takes that much. Each other one takes [`MAX_JSON_BODY_BYTES`].
pub(crate) fn takes_lists(path: &str) -> bool {
    ["/api/v1/nodes", "/api/v1/auth/new-keys"].contains(&path)
}

#[derive(Clone)]
pub struct AppState {
    /// Of the one drive that this is about.
    pub pool: Tables,
    pub blobs: BlobStore,
    pub api_token: String,
}

/// Build the HTTP API. It sends no CORS headers: every client is native, so browsers must not let
/// web pages call it.
pub fn build_router(state: AppState) -> Router {
    build_router_with(state, Access::default())
}

/// Requests handled at once. Devices waiting for changes count too.
pub(crate) const MAX_AT_ONCE: usize = 1024;
/// The same for each kind of page that needs no sign-in.
pub(crate) const MAX_PUBLIC_AT_ONCE: usize = 64;
/// How long a body may stop arriving before the request is dropped.
pub(crate) const BODY_STALL: std::time::Duration = std::time::Duration::from_secs(60);

/// Who may sign in or sign up, and how fast.
#[derive(Clone, Default)]
pub struct Access {
    /// The account can only be created with the starting password from [`crate::admin_login`]. Only
    /// tests leave this out.
    pub needs_admin_login: bool,
    pub limiter: SignInLimiter,
    pub live: Live,
}

/// [`build_router`] with settings other than the defaults.
pub fn build_router_with(state: AppState, access: Access) -> Router {
    let access = Access { limiter: access.limiter.counted_by(&state), ..access };
    let blob_routes = Router::new()
        .route(
            "/api/v1/blobs/{blob_id}",
            put(put_blob).get(get_blob).head(head_blob),
        )
        // Dynamic streaming enforcement of MAX_BLOB_BYTES happens inside BlobStore::put.
        .layer(DefaultBodyLimit::disable());

    let public_auth_routes = Router::new()
        .route("/api/v1/auth/register", post(auth_register))
        .route("/api/v1/auth/admin-login", post(admin_login::check_admin_login))
        .route("/api/v1/auth/challenge", post(auth_challenge))
        .route("/api/v1/auth/login", post(auth_login))
        .route("/api/v1/auth/recovery/start", post(recovery::recovery_start))
        .route("/api/v1/auth/recovery/finish", post(recovery::recovery_finish))
        .merge(crate::two_step::public_routes())
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES))
        .layer(middleware::from_fn_with_state(access.limiter.clone(), limit_sign_in))
        .route("/api/v1/auth/status", get(auth_status))
        .layer(Extension(admin_login::Needed(access.needs_admin_login)));
    // Each kind has places of its own, so that visitors to a link cannot keep the owner out.
    let public = |routes: Router<AppState>, longest_secs, burst, per_second| {
        let limiter = RequestLimiter::new(access.limiter.clone(), burst, per_second);
        routes
            .layer(at_most(longest_secs))
            .layer(middleware::from_fn_with_state(
                Arc::new(Semaphore::new(MAX_PUBLIC_AT_ONCE)),
                limit_at_once,
            ))
            .layer(middleware::from_fn_with_state(limiter, limit_requests))
    };
    let public_auth_routes = public(public_auth_routes, 30, 60, 1);
    // One request for each MiB of a file, and for each file of a folder.
    let share_routes = public(crate::shares::public_routes(), 60, 2000, 100);
    let request_routes = public(crate::requests::public_routes(), 120, 600, 30);

    let json_routes = Router::new()
        .route("/api/v1/auth/logout", post(auth_logout))
        .route("/api/v1/auth/password", post(recovery::change_password))
        .route("/api/v1/auth/delete-account", post(crate::delete_account::delete_account))
        .route("/api/v1/auth/recovery-key", put(recovery::set_recovery_key))
        .route("/api/v1/auth/upgrade", post(upgrade::upgrade_vault))
        .route("/api/v1/keystore/{id}", put(put_keystore).get(get_keystore))
        .route(
            "/api/v1/nodes/{node_id}",
            get(get_node).delete(delete_node),
        )
        .route("/api/v1/nodes/list", get(web::list_nodes))
        .route("/api/v1/nodes/whole", post(whole_files))
        .route(
            "/api/v1/nodes/{node_id}/versions",
            get(history::list_versions),
        )
        .route(
            "/api/v1/nodes/{node_id}/versions/{version}",
            get(history::get_version),
        )
        .route("/api/v1/trash", get(history::list_trash).delete(history::empty_trash))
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
        .merge(crate::photo_search::routes())
        .merge(crate::photo_previews::routes())
        .merge(crate::two_step::routes())
        .layer(RequestBodyLimitLayer::new(MAX_JSON_BODY_BYTES))
        .layer(at_most(120));

    let commit_routes = Router::new()
        .route("/api/v1/nodes", post(commit_node).get(list_nodes))
        .route("/api/v1/versions", get(history::list_all_versions))
        // Has a line for every item in the vault.
        .route("/api/v1/auth/new-keys", post(recovery::replace_keys))
        .layer(DefaultBodyLimit::max(MAX_COMMIT_BODY_BYTES));

    let api_routes = Router::new()
        .merge(json_routes)
        .merge(commit_routes)
        .merge(blob_routes)
        .merge(crate::photo_search::model_routes())
        .merge(crate::shares::protected_routes())
        .merge(crate::requests::protected_routes())
        .merge(live::routes(access.live))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            require_api_token,
        ));

    Router::new()
        .route("/", get(async || front_page(false).await))
        .route("/healthz", get(healthz))
        .merge(public_auth_routes)
        .merge(api_routes)
        .merge(share_routes)
        .merge(request_routes)
        .layer(RequestBodyTimeoutLayer::new(BODY_STALL))
        .layer(middleware::from_fn_with_state(
            Arc::new(Semaphore::new(MAX_AT_ONCE)),
            limit_at_once,
        ))
        .layer(TraceLayer::new_for_http())
        .layer(middleware::map_response(protect_response))
        .with_state(state)
}

/// For people who open the server's address in a browser: where to get the app. It says nothing about
/// this server, such as its version.
pub(crate) async fn front_page(in_browser: bool) -> Response {
    const POLICY: &str = "default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";
    (
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CONTENT_SECURITY_POLICY, POLICY),
        ],
        include_str!("../static/home.html").replace(
            "<!-- browser -->",
            if in_browser { r#"<div class="apps"><a href="/drive">Open your drive in this browser</a></div>"# } else { "" },
        ),
    )
        .into_response()
}

/// Give up on a request that is not answered in time. For large bodies there is [`BODY_STALL`].
pub(crate) fn at_most(seconds: u64) -> TimeoutLayer {
    TimeoutLayer::with_status_code(
        StatusCode::REQUEST_TIMEOUT,
        std::time::Duration::from_secs(seconds),
    )
}

/// Nothing here is for browsers to guess about, link from or keep.
pub(crate) async fn protect_response(mut response: Response) -> Response {
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
        // So that no page from elsewhere that opens one of these, or is opened by it, can reach into it.
        (HeaderName::from_static("cross-origin-opener-policy"), "same-origin"),
    ] {
        response
            .headers_mut()
            .entry(name)
            .or_insert(HeaderValue::from_static(value));
    }
    response
}

/// Bearer token middleware applied to all protected `/api/v1/*` routes.
/// Accepts either the server's static `API_TOKEN` (for CLI/scripts) or a valid, non-expired,
/// non-revoked session token issued by `/api/v1/auth/login` or `/api/v1/auth/register`.
pub(crate) async fn require_api_token(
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

    if is_session_token(token) {
        let token_hash = hash_session_token(token);
        let session: Option<web::Session> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
            "SELECT id, browser, created_at, expires_at FROM sessions WHERE token_hash = $1 AND {}",
            web::STILL_WORKS
        )))
        .bind(token_hash.as_slice())
        .fetch_optional(&state.pool)
        .await?;

        if let Some(session) = session {
            if session.browser && !web::may_ask(req.method(), req.uri().path(), session.id) {
                return Err(AppError::Forbidden("use the app for this".to_string()));
            }
            // A device in use stays signed in. Renewing daily avoids a write per request.
            let renewed = (Utc::now() + Duration::days(SESSION_TTL_DAYS))
                .min(session.created_at + Duration::days(180));
            if !session.browser && renewed - session.expires_at > Duration::days(1) {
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

/// `GET /healthz` — whether this server can be of use: it reaches PostgreSQL.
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
    Extension(needed): Extension<admin_login::Needed>,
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
        needs_admin_login: needed.0 && !has_users,
    }))
}

/// `POST /api/v1/auth/register` — create the owner's zero-knowledge account + keystore and issue
/// a 30-day session token. Rejects registration once an account already exists, and refuses to
/// replace a keystore that already protects files, including any in the trash.
async fn auth_register(
    State(state): State<AppState>,
    Extension(needed): Extension<admin_login::Needed>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<AuthResponse>), AppError> {
    let account_id = validate_account_id(&req.account_id)?;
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
    if needed.0 {
        admin_login::check(&mut tx, req.starting_password.as_deref()).await?;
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
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
             wrapped_older_keys)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys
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
            wrapped_older_keys = NULL,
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

    if let Some(bundle) = &req.recovery {
        recovery::store_recovery_key(&mut tx, user_id, "default", bundle).await?;
    }
    let (session_token, expires_at) = insert_session(&mut tx, user_id, web::is_browser(&headers)).await?;
    admin_login::forget(&mut tx).await?;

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

    // For a name that is not there, a salt that always stays the same and looks like any other. The
    // password is then wrong, as for a name that is there.
    let salt = salt.unwrap_or_else(|| {
        let input = format!("{}\n{account_id}", state.api_token);
        blake3::derive_key(UNKNOWN_SALT_CONTEXT, input.as_bytes())[..16].to_vec()
    });

    Ok(Json(ChallengeResponse {
        salt_b64: B64_STANDARD.encode(&salt),
    }))
}

/// `POST /api/v1/auth/login` — verify the client's split `auth_key` in constant time. When two-step
/// sign-in is on, returns a short-lived challenge instead of a session until the code is verified.
async fn auth_login(
    State(state): State<AppState>,
    headers: HeaderMap,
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

    // Keeps the password as it is until there is a session, which a change of it would have ended.
    let mut tx = state.pool.begin().await?;
    let user = sqlx::query_as::<_, UserRow>(
        "SELECT id, auth_salt, auth_verifier, keystore_id FROM users WHERE account_id = $1 FOR SHARE",
    )
    .bind(&account_id)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or(AppError::Unauthorized)?;

    let expected = compute_auth_verifier(&user.auth_salt, &auth_key);
    let matches = user.auth_verifier.len() == expected.len()
        && bool::from(user.auth_verifier.as_slice().ct_eq(expected.as_slice()));
    if !matches {
        return Err(AppError::Unauthorized);
    }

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
    let (session_token, expires_at) = insert_session(&mut tx, user.id, web::is_browser(&headers)).await?;
    let keystore = fetch_keystore_row(&mut tx, &user.keystore_id, &headers).await?;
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
        && is_session_token(token)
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
    if token.starts_with(BROWSER_TOKEN_PREFIX) {
        return blake3::derive_key(BROWSER_TOKEN_CONTEXT, token.as_bytes());
    }
    *blake3::hash(token.as_bytes()).as_bytes()
}

pub(crate) async fn insert_session(
    conn: &mut PgConnection,
    user_id: Uuid,
    browser: bool,
) -> Result<(String, DateTime<Utc>), AppError> {
    let mut raw = [0u8; 32];
    fill_random(&mut raw);
    let place = crate::people::token_part(conn).await?;
    let prefix = if browser { BROWSER_TOKEN_PREFIX } else { SESSION_TOKEN_PREFIX };
    let session_token = format!("{prefix}{place}{}", B64_URL.encode(raw));
    let token_hash = hash_session_token(&session_token);
    let now = Utc::now();
    let expires_at = if browser { web::ends_at(now) } else { now + Duration::days(SESSION_TTL_DAYS) };

    sqlx::query(
        r#"
        INSERT INTO sessions (id, user_id, token_hash, expires_at, browser)
        VALUES ($1, $2, $3, $4, $5)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(token_hash.as_slice())
    .bind(expires_at)
    .bind(browser)
    .execute(&mut *conn)
    .await?;

    Ok((session_token, expires_at))
}

/// A client says with this that it can open what older keys protect. Any other would show those
/// files as damaged.
const OLDER_KEYS_HEADER: &str = "x-opsdesk-older-keys";

pub(crate) async fn fetch_keystore_row(
    conn: &mut PgConnection,
    id: &str,
    headers: &HeaderMap,
) -> Result<KeyStoreDto, AppError> {
    #[derive(FromRow)]
    struct KeyStoreRow {
        cipher_suite: String,
        salt: Vec<u8>,
        wrapped_master_key: Vec<u8>,
        pq_public_key: Option<Vec<u8>>,
        wrapped_pq_secret_key: Option<Vec<u8>>,
        wrapped_older_keys: Option<Vec<u8>>,
        updated_at: DateTime<Utc>,
    }

    let row = sqlx::query_as::<_, KeyStoreRow>(
        r#"
        SELECT cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys, updated_at
        FROM key_store
        WHERE id = $1
        "#,
    )
    .bind(id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("keystore '{id}' not found")))?;
    if row.wrapped_older_keys.is_some() && !headers.contains_key(OLDER_KEYS_HEADER) {
        return Err(AppError::BadRequest(
            "this vault's keys were replaced; update OpsDesk Drive on this device to open it"
                .to_string(),
        ));
    }

    Ok(KeyStoreDto {
        cipher_suite: row.cipher_suite,
        salt_b64: B64_STANDARD.encode(&row.salt),
        wrapped_master_key_b64: B64_STANDARD.encode(&row.wrapped_master_key),
        pq_public_key_b64: row.pq_public_key.map(|b| B64_STANDARD.encode(b)),
        wrapped_pq_secret_key_b64: row.wrapped_pq_secret_key.map(|b| B64_STANDARD.encode(b)),
        wrapped_older_keys_b64: row.wrapped_older_keys.map(|b| B64_STANDARD.encode(b)),
        updated_at: Some(row.updated_at.timestamp()),
    })
}

/// `PUT /api/v1/keystore/{id}` — store or update encrypted master key + Argon2 salt (+ optional
/// post-quantum public/wrapped-secret key).
///
/// A bundle that gets replaced is first copied to `key_store_archive`.
///
/// Replacing keys takes more than a session: the server's `API_TOKEN`, or the account's password.
async fn put_keystore(
    State(state): State<AppState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(PutKeyStoreRequest { keys: payload, auth_key_b64 }): Json<PutKeyStoreRequest>,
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
    let wrapped_older_keys = payload
        .wrapped_older_keys_b64
        .as_deref()
        .map(|v| decode_b64(v, "wrapped_older_keys_b64"))
        .transpose()?;

    let mut tx = state.pool.begin().await?;

    let has_api_token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|token| constant_time_str_eq(token, &state.api_token));
    let may_replace = has_api_token
        || match &auth_key_b64 {
            Some(auth_key) => {
                let (user, _) =
                    crate::recovery::user_with_password(&mut tx, &headers, auth_key).await?;
                user.keystore_id == id
            }
            None => false,
        };

    // Serializes writers, including two that both create the keystore, so none is lost unarchived.
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEYSTORE_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let archived = sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
             wrapped_older_keys)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys
        FROM key_store
        WHERE id = $1
          AND (cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys)
              IS DISTINCT FROM ($2, $3, $4, $5, $6, $7)
        "#,
    )
    .bind(&id)
    .bind(&payload.cipher_suite)
    .bind(&salt)
    .bind(&wrapped_master_key)
    .bind(&pq_public_key)
    .bind(&wrapped_pq_secret_key)
    .bind(&wrapped_older_keys)
    .execute(&mut *tx)
    .await?;
    if archived.rows_affected() > 0 && !may_replace {
        return Err(AppError::Forbidden(
            "replacing the vault's keys needs the current password".to_string(),
        ));
    }

    let updated_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO key_store (id, cipher_suite, salt, wrapped_master_key, pq_public_key,
                               wrapped_pq_secret_key, wrapped_older_keys, updated_at)
        VALUES ($1, $2, $3, $4, $5, $6, $7, NOW())
        ON CONFLICT (id) DO UPDATE SET
            cipher_suite = EXCLUDED.cipher_suite,
            salt = EXCLUDED.salt,
            wrapped_master_key = EXCLUDED.wrapped_master_key,
            pq_public_key = EXCLUDED.pq_public_key,
            wrapped_pq_secret_key = EXCLUDED.wrapped_pq_secret_key,
            wrapped_older_keys = EXCLUDED.wrapped_older_keys,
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
    .bind(&wrapped_older_keys)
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
    headers: HeaderMap,
) -> Result<Json<KeyStoreDto>, AppError> {
    let mut conn = state.pool.acquire().await?;
    Ok(Json(fetch_keystore_row(&mut conn, &id, &headers).await?))
}

/// `PUT /api/v1/blobs/{blob_id}` — stream raw encrypted chunk bytes to disk, enforcing `MAX_BLOB_BYTES`.
async fn put_blob(
    State(state): State<AppState>,
    Path(raw_blob_id): Path<String>,
    body: Body,
) -> Result<(StatusCode, Json<BlobUploadResponse>), AppError> {
    let blob_id = BlobStore::parse_blob_id(&raw_blob_id)?;
    let staged = state.blobs.stage(body.into_data_stream()).await?;
    let mut tx = state.pool.begin().await?;
    // Keeps garbage collection away until the blob has its name and a fresh date.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    if state.blobs.s3().is_none() {
        // All that is written here is then how much there is, which is not worth waiting for the disk of the
        // database. With S3 storage, only the database knows the piece, and must not forget it again.
        sqlx::query("SELECT set_config('synchronous_commit', 'off', TRUE)").execute(&mut *tx).await?;
    }
    let referenced: Option<i64> = sqlx::query_scalar(
        r#"
        SELECT MAX(size_bytes) FROM (
            SELECT size_bytes::BIGINT FROM file_chunks WHERE blob_id = $1
            UNION ALL
            SELECT size_bytes::BIGINT FROM node_version_chunks WHERE blob_id = $1
            UNION ALL
            SELECT size_bytes::BIGINT FROM share_blobs WHERE blob_id = $1
            UNION ALL
            SELECT size_bytes::BIGINT FROM file_request_upload_chunks WHERE blob_id = $1
            UNION ALL
            SELECT size_bytes::BIGINT FROM photo_search_packs WHERE blob_id = $1
            UNION ALL
            SELECT size_bytes::BIGINT FROM photo_previews WHERE blob_id = $1
        ) AS needed
        "#,
    )
    .bind(blob_id)
    .fetch_one(&mut *tx)
    .await?;
    // One that the disk has lost, or cut short, may come back from a device that still has the file.
    let lost = match referenced.and_then(|size| u64::try_from(size).ok()) {
        Some(size) => staged.size_bytes() == size && state.blobs.exists(&mut tx, blob_id).await? != Some(size),
        None => false,
    };
    if referenced.is_some() && !lost {
        return Err(AppError::Conflict(
            "blob is referenced by stored data and cannot be replaced".to_string(),
        ));
    }
    if lost {
        // Whatever is left of it would keep its name.
        state.blobs.delete(&mut tx, blob_id).await?;
    }
    let outcome = state.blobs.place(&mut tx, staged, blob_id).await?;
    tx.commit().await?;
    state.blobs.sync_name(blob_id).await?;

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
    let (contents, len) = state.blobs.get(blob_id).await?;
    let body = Body::from_stream(contents);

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
    #[sqlx(default)]
    pub(crate) created_at: Option<DateTime<Utc>>,
    #[sqlx(default)]
    pub(crate) contents_at: Option<DateTime<Utc>>,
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
    with_key: Option<Extension<WithKey>>,
    Json(req): Json<CommitNodeRequest>,
) -> Result<Json<NodeResponse>, AppError> {
    let encrypted_meta = decode_b64(&req.encrypted_meta_b64, "encrypted_meta_b64")?;
    if encrypted_meta.is_empty() {
        return Err(AppError::BadRequest(
            "encrypted_meta_b64 must decode to non-empty bytes".to_string(),
        ));
    }
    if encrypted_meta.len() > MAX_DETAILS_BYTES {
        return Err(AppError::BadRequest("the details of this item are too large".to_string()));
    }
    if req.version < 1 {
        return Err(AppError::BadRequest(
            "version must be >= 1".to_string(),
        ));
    }

    validate_chunk_list(&req)?;

    let mut tx = state.pool.begin().await?;
    let history = history::history_id(&mut *tx).await?;

    // Held until this transaction ends, so GC cannot delete a blob between the check and commit.
    sqlx::query("SELECT pg_advisory_xact_lock_shared($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    // The account may have been deleted while this waited.
    if history::history_id(&mut *tx).await? != history {
        return Err(AppError::Conflict("this account was deleted".to_string()));
    }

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
    let check = state.blobs.check_blobs(&mut tx, expected_blobs).await?;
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

    // With the pieces it has, if they stay as they are.
    let (node, same_pieces) = match inserted {
        Some(node) => (node, None),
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
                // The version before it may have left the history since then.
                if encrypted_meta != current.encrypted_meta
                    && (history::changed_details_only(&mut tx, current.id).await?
                        || history::reuses_previous_chunks(&mut tx, current.id, current.version).await?)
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
            // Otherwise it only got another name, star or the like.
            let new_contents = {
                let mut pieces: Vec<_> = req.chunks.iter().map(|c| (c.chunk_index, c.blob_id)).collect();
                pieces.sort_unstable();
                !pieces.into_iter().eq(current_chunks.iter().map(|c| (c.chunk_index, c.blob_id)))
            };
            if new_contents {
                // It shows the earlier ones, and no longer opens.
                sqlx::query("DELETE FROM photo_previews WHERE node_id = $1")
                    .bind(req.id)
                    .execute(&mut *tx)
                    .await?;
            }

            let updated = sqlx::query_as::<_, NodeRow>(
                r#"
                UPDATE nodes
                SET parent_id = $2, is_dir = $3, encrypted_meta = $4, version = $5, updated_at = NOW(),
                    contents_at = CASE WHEN $6 THEN NOW() ELSE contents_at END
                WHERE id = $1
                RETURNING id, parent_id, is_dir, encrypted_meta, version, updated_at, deleted_at
                "#,
            )
            .bind(req.id)
            .bind(req.parent_id)
            .bind(req.is_dir)
            .bind(&encrypted_meta)
            .bind(req.version)
            .bind(new_contents)
            .fetch_one(&mut *tx)
            .await?;
            (updated, (!new_contents).then_some(current_chunks))
        }
    };

    // A star or a new name leaves the rows of the pieces alone: a large video has thousands of them.
    // Their sizes are the same too, as each was just compared with what is stored.
    if same_pieces.is_none() {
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
    }

    history::lock_events(&mut tx).await?;
    if let Some(Extension(with_key)) = with_key {
        with_key.check(&mut tx).await?;
    }
    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(req.id)
        .execute(&mut *tx)
        .await?;

    let stored_chunks = match same_pieces {
        Some(same) => same,
        None => fetch_chunks(&mut tx, req.id).await?,
    };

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

/// [`fetch_chunks`] for many nodes at once.
pub(crate) async fn fetch_chunks_of(
    conn: &mut PgConnection,
    ids: &[Uuid],
) -> Result<HashMap<Uuid, Vec<ChunkRow>>, sqlx::Error> {
    #[derive(FromRow)]
    struct Row {
        node_id: Uuid,
        #[sqlx(flatten)]
        chunk: ChunkRow,
    }
    let rows: Vec<Row> = sqlx::query_as(
        r#"
        SELECT node_id, chunk_index, blob_id, size_bytes
        FROM file_chunks
        WHERE node_id = ANY($1)
        ORDER BY node_id, chunk_index
        "#,
    )
    .bind(ids)
    .fetch_all(conn)
    .await?;
    let mut chunks: HashMap<Uuid, Vec<ChunkRow>> = HashMap::new();
    for row in rows {
        chunks.entry(row.node_id).or_default().push(row.chunk);
    }
    Ok(chunks)
}

/// `GET /api/v1/nodes` — list all non-deleted nodes with their ordered `file_chunks`.
async fn list_nodes(State(state): State<AppState>) -> Result<Json<Vec<NodeResponse>>, AppError> {
    // Both queries see the same moment, so that details never come with the chunks of another version.
    let mut tx = state.pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let nodes = sqlx::query_as::<_, NodeRow>(
        r#"
        SELECT id, parent_id, is_dir, encrypted_meta, version, created_at, contents_at, updated_at,
               deleted_at
        FROM nodes
        WHERE deleted_at IS NULL
        ORDER BY updated_at DESC, id ASC
        "#,
    )
    .fetch_all(&mut *tx)
    .await?;

    let ids: Vec<Uuid> = nodes.iter().map(|node| node.id).collect();
    let mut chunks = fetch_chunks_of(&mut tx, &ids).await?;
    tx.commit().await?;

    let responses = nodes.into_iter().map(|node| {
        let chunks = chunks.remove(&node.id).unwrap_or_default();
        build_node_response(node, chunks)
    });
    Ok(Json(responses.collect()))
}

/// `GET /api/v1/nodes/{node_id}` — fetch node metadata + ordered `file_chunks`.
///
/// Deleted nodes are returned with `deleted_at` set; once deleted for good, without metadata or
/// chunks.
async fn get_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
) -> Result<Json<NodeResponse>, AppError> {
    #[derive(FromRow)]
    struct Row {
        #[sqlx(flatten)]
        node: NodeRow,
        indices: Option<Vec<i32>>,
        blobs: Option<Vec<Uuid>>,
        sizes: Option<Vec<i64>>,
    }
    // In one statement, which sees one moment: with two, a commit in between gave the details of one
    // version with the pieces of the next, and the app then took the file for damaged.
    let found: Row = sqlx::query_as(
        r#"
        SELECT n.id, n.parent_id, n.is_dir, n.encrypted_meta, n.version, n.created_at, n.contents_at,
               n.updated_at, n.deleted_at, c.indices, c.blobs, c.sizes
        FROM nodes n
        LEFT JOIN LATERAL (
            SELECT array_agg(chunk_index ORDER BY chunk_index) AS indices,
                   array_agg(blob_id ORDER BY chunk_index) AS blobs,
                   array_agg(size_bytes ORDER BY chunk_index) AS sizes
            FROM file_chunks
            WHERE node_id = n.id
        ) c ON TRUE
        WHERE n.id = $1
        "#,
    )
    .bind(node_id)
    .fetch_optional(&state.pool)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("node {node_id} not found")))?;

    let pieces = found.indices.into_iter().flatten().zip(found.blobs.into_iter().flatten());
    let chunks = pieces
        .zip(found.sizes.into_iter().flatten())
        .map(|((chunk_index, blob_id), size_bytes)| ChunkRow { chunk_index, blob_id, size_bytes })
        .collect();

    Ok(Json(build_node_response(found.node, chunks)))
}

/// `DELETE /api/v1/nodes/{node_id}` — move to the trash (`deleted_at = NOW()`) and append
/// `'DELETE'` to `sync_events` inside a PostgreSQL transaction.
///
/// With `?version=n`, only if that is still the current one: 409 if another device was there first.
async fn delete_node(
    State(state): State<AppState>,
    Path(node_id): Path<Uuid>,
    Query(seen): Query<Seen>,
    in_folder: Option<Extension<WithKey>>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;

    let updated = sqlx::query(
        r#"
        UPDATE nodes
        SET deleted_at = NOW(), updated_at = NOW()
        WHERE id = $1 AND deleted_at IS NULL AND ($2::BIGINT IS NULL OR version = $2)
        "#,
    )
    .bind(node_id)
    .bind(seen.version)
    .execute(&mut *tx)
    .await?;

    if updated.rows_affected() == 0 {
        let there: Option<i64> =
            sqlx::query_scalar("SELECT version FROM nodes WHERE id = $1 AND deleted_at IS NULL")
                .bind(node_id)
                .fetch_optional(&mut *tx)
                .await?;
        if let Some(version) = there {
            return Err(AppError::Conflict(format!(
                "version conflict: node {node_id} is at version {version} by now"
            )));
        }
        return Err(AppError::NotFound(format!(
            "active node {node_id} not found"
        )));
    }

    history::lock_events(&mut tx).await?;
    if let Some(Extension(in_folder)) = in_folder {
        in_folder.check(&mut tx).await?;
    }
    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'DELETE')")
        .bind(node_id)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct WholeFilesRequest {
    ids: Vec<Uuid>,
}

/// `POST /api/v1/nodes/whole` — which of these files, outside the trash, the server can hand out completely:
/// every piece is on its disk. For a phone, before it lets go of its own copy.
async fn whole_files(
    State(state): State<AppState>,
    Json(req): Json<WholeFilesRequest>,
) -> Result<Json<Vec<Uuid>>, AppError> {
    let pieces: Vec<(Uuid, Option<Uuid>, Option<i64>)> = sqlx::query_as(
        r#"
        SELECT n.id, c.blob_id, c.size_bytes
        FROM nodes n LEFT JOIN file_chunks c ON c.node_id = n.id
        WHERE n.id = ANY($1) AND n.deleted_at IS NULL AND NOT n.is_dir
        "#,
    )
    .bind(&req.ids)
    .fetch_all(&state.pool)
    .await?;
    let expected = pieces.iter().filter_map(|(_, blob, size)| blob.zip(*size)).collect();
    let unusable = state.blobs.unusable_blobs(&mut *state.pool.acquire().await?, expected).await?;
    let mut whole: HashSet<Uuid> = pieces.iter().map(|(id, ..)| *id).collect();
    for (id, blob, _) in &pieces {
        if blob.is_some_and(|blob| unusable.contains(&blob)) {
            whole.remove(id);
        }
    }
    Ok(Json(whole.into_iter().collect()))
}

#[derive(Deserialize)]
struct Seen {
    version: Option<i64>,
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

    let latest_seq = history::latest_change(&state.pool).await?;
    let history_id = history::history_id(&state.pool).await?;

    let events = rows
        .into_iter()
        .map(|r| SyncEventDto {
            seq_id: r.seq_id,
            node_id: r.node_id,
            action: r.action,
            created_at: r.created_at.timestamp(),
        })
        .collect();

    Ok(Json(ChangesResponse { events, latest_seq, history_id }))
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
        created_at: node.created_at.map(|ts| ts.timestamp()),
        contents_at: node.contents_at.map(|ts| ts.timestamp()),
        updated_at: node.updated_at.timestamp(),
        deleted_at: node.deleted_at.map(|ts| ts.timestamp()),
    }
}
