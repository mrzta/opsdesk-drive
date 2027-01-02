//! Optional authenticator app sign-in (TOTP, RFC 6238), one-time backup codes, and the short-lived
//! challenges issued between the password step and the code step. Secrets and codes never reach the
//! logs: only opaque token hashes are stored for challenges, and backup codes are stored hashed.

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64_URL, Engine};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    dto::AuthResponse,
    error::AppError,
    recovery::user_with_password,
    routes::{
        fetch_keystore_row, fill_random, hash_session_token, insert_session, AppState,
    },
};

const TOTP_PERIOD: u64 = 30;
const TOTP_DIGITS: u32 = 6;
const TOTP_SECRET_LEN: usize = 20;
const BACKUP_CODE_COUNT: usize = 10;
const BACKUP_SALT_LEN: usize = 16;
pub(crate) const CHALLENGE_PREFIX: &str = "opsd_2fa_";
const CHALLENGE_TTL_MINUTES: i64 = 5;
const SETUP_TTL_MINUTES: i64 = 10;
const MAX_CHALLENGE_ATTEMPTS: i32 = 5;
const MAX_FAILED_ATTEMPTS: i32 = 5;
const LOCK_SECONDS: i64 = 300;

const CHALLENGE_HASH_CONTEXT: &str = "opsdesk-drive v1 two-step-challenge";
const BACKUP_HASH_CONTEXT: &str = "opsdesk-drive v1 two-step-backup-code";

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/auth/two-step", get(status))
        .route("/api/v1/auth/two-step/setup", post(setup))
        .route("/api/v1/auth/two-step/confirm", post(confirm))
        .route("/api/v1/auth/two-step/disable", post(disable))
}

pub(crate) fn public_routes() -> Router<AppState> {
    Router::new().route("/api/v1/auth/two-step/verify", post(verify))
}

#[derive(Serialize)]
struct StatusResponse {
    enabled: bool,
    setup_pending: bool,
    backup_codes_remaining: u32,
    /// Lets a client keep its current session after changing a password while two-step is on.
    session_expires_at: i64,
}

#[derive(Deserialize)]
struct SetupRequest {
    auth_key_b64: String,
}

#[derive(Serialize)]
struct SetupResponse {
    secret_base32: String,
    expires_at: i64,
}

#[derive(Deserialize)]
struct CodeRequest {
    code: String,
}

#[derive(Deserialize)]
struct DisableRequest {
    auth_key_b64: String,
    code: String,
}

#[derive(Deserialize)]
struct VerifyRequest {
    challenge_token: String,
    code: String,
}

#[derive(Serialize)]
struct ConfirmResponse {
    backup_codes: Vec<String>,
}

#[derive(FromRow)]
struct SessionCaller {
    user_id: Uuid,
    expires_at: DateTime<Utc>,
}

#[derive(FromRow)]
struct TwoStepRow {
    enabled_at: Option<DateTime<Utc>>,
    secret: Option<Vec<u8>>,
    pending_secret: Option<Vec<u8>>,
    pending_expires_at: Option<DateTime<Utc>>,
    last_used_step: Option<i64>,
    backup_salt: Option<Vec<u8>>,
    locked_until: Option<DateTime<Utc>>,
}

#[derive(FromRow)]
struct ChallengeRow {
    id: Uuid,
    user_id: Uuid,
    expires_at: DateTime<Utc>,
    consumed_at: Option<DateTime<Utc>>,
    failed_attempts: i32,
}

enum VerifiedCode {
    Totp,
    Backup,
}

/// `GET /api/v1/auth/two-step` — whether two-step sign-in is on, and how many backup codes remain.
async fn status(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<StatusResponse>, AppError> {
    let mut conn = state.pool.acquire().await?;
    let caller = session_user(&mut conn, &headers).await?;
    let row = load_two_step(&mut conn, caller.user_id, false).await?;
    let enabled = row.as_ref().is_some_and(|r| r.enabled_at.is_some());
    let setup_pending = row.as_ref().is_some_and(|r| {
        r.pending_secret.is_some()
            && r.pending_expires_at
                .as_ref()
                .is_some_and(|expires| *expires > Utc::now())
    });
    let remaining: i64 = if enabled {
        sqlx::query_scalar(
            "SELECT COUNT(*) FROM two_step_backup_codes WHERE user_id = $1 AND used_at IS NULL",
        )
        .bind(caller.user_id)
        .fetch_one(&mut *conn)
        .await?
    } else {
        0
    };
    Ok(Json(StatusResponse {
        enabled,
        setup_pending,
        backup_codes_remaining: u32::try_from(remaining).unwrap_or(0),
        session_expires_at: caller.expires_at.timestamp(),
    }))
}

/// `POST /api/v1/auth/two-step/setup` — start enrolling an authenticator app. Requires the current
/// password so a borrowed session alone cannot start an enrollment.
async fn setup(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SetupRequest>,
) -> Result<Json<SetupResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    let (user, _) = user_with_password(&mut tx, &headers, &req.auth_key_b64).await?;
    let row = load_two_step(&mut tx, user.id, true).await?;
    if row.as_ref().is_some_and(|r| r.enabled_at.is_some()) {
        return Err(AppError::Conflict(
            "two-step sign-in is already on; turn it off before setting it up again".to_string(),
        ));
    }
    if let Some(retry) = row
        .as_ref()
        .and_then(|r| lock_retry(r.locked_until.as_ref()))
    {
        return Err(AppError::TooManyRequests(retry));
    }

    let mut secret = [0u8; TOTP_SECRET_LEN];
    fill_random(&mut secret);
    let expires_at = Utc::now() + Duration::minutes(SETUP_TTL_MINUTES);
    sqlx::query(
        r#"
        INSERT INTO two_step (user_id, pending_secret, pending_expires_at, updated_at)
        VALUES ($1, $2, $3, NOW())
        ON CONFLICT (user_id) DO UPDATE SET
            pending_secret = EXCLUDED.pending_secret,
            pending_expires_at = EXCLUDED.pending_expires_at,
            updated_at = NOW()
        "#,
    )
    .bind(user.id)
    .bind(secret.as_slice())
    .bind(expires_at)
    .execute(&mut *tx)
    .await?;
    let secret_base32 = base32_encode(&secret);
    secret.fill(0);
    tx.commit().await?;
    tracing::info!(user_id = %user.id, "two-step sign-in setup started");
    Ok(Json(SetupResponse {
        secret_base32,
        expires_at: expires_at.timestamp(),
    }))
}

/// `POST /api/v1/auth/two-step/confirm` — confirm the pending secret with one code. Turns two-step
/// sign-in on and returns the ten backup codes once; only their salted hashes are kept.
async fn confirm(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<CodeRequest>,
) -> Result<Json<ConfirmResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    let caller = session_user(&mut tx, &headers).await?;
    let mut row = load_two_step(&mut tx, caller.user_id, true)
        .await?
        .ok_or_else(|| {
            AppError::BadRequest("two-step sign-in setup has not been started".to_string())
        })?;
    if row.enabled_at.is_some() {
        return Err(AppError::Conflict(
            "two-step sign-in is already on".to_string(),
        ));
    }
    if let Some(retry) = lock_retry(row.locked_until.as_ref()) {
        return Err(AppError::TooManyRequests(retry));
    }
    let now = Utc::now();
    let expired = row
        .pending_expires_at
        .as_ref()
        .is_none_or(|expires| *expires <= now);
    let secret = row.pending_secret.take();
    let matched = match (&secret, expired) {
        (Some(secret), false) => match_totp(secret, &req.code, now.timestamp(), None),
        _ => None,
    };
    let Some(step) = matched else {
        let locked = record_failure(&mut tx, caller.user_id).await?;
        tx.commit().await?;
        return Err(if locked {
            AppError::TooManyRequests(LOCK_SECONDS as u64)
        } else {
            AppError::BadRequest(
                "the code is not valid or setup expired; start setup again".to_string(),
            )
        });
    };
    let secret = secret.expect("pending secret was checked above");
    let (codes, hashes, backup_salt) = generate_backup_codes();

    sqlx::query(
        r#"
        UPDATE two_step
        SET secret = $2,
            enabled_at = NOW(),
            pending_secret = NULL,
            pending_expires_at = NULL,
            last_used_step = $3,
            backup_salt = $4,
            failed_attempts = 0,
            locked_until = NULL,
            updated_at = NOW()
        WHERE user_id = $1
        "#,
    )
    .bind(caller.user_id)
    .bind(&secret)
    .bind(step)
    .bind(backup_salt.as_slice())
    .execute(&mut *tx)
    .await?;
    sqlx::query("DELETE FROM two_step_backup_codes WHERE user_id = $1")
        .bind(caller.user_id)
        .execute(&mut *tx)
        .await?;
    for hash in &hashes {
        sqlx::query("INSERT INTO two_step_backup_codes (user_id, code_hash) VALUES ($1, $2)")
            .bind(caller.user_id)
            .bind(hash.as_slice())
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM two_step_challenges WHERE user_id = $1")
        .bind(caller.user_id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(user_id = %caller.user_id, "two-step sign-in turned on");
    Ok(Json(ConfirmResponse {
        backup_codes: codes,
    }))
}

/// `POST /api/v1/auth/two-step/disable` — turn two-step sign-in off. Requires both the current
/// password and a valid authenticator or unused backup code.
async fn disable(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DisableRequest>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let (user, _) = user_with_password(&mut tx, &headers, &req.auth_key_b64).await?;
    let Some(row) = load_two_step(&mut tx, user.id, true).await? else {
        return Err(AppError::Conflict(
            "two-step sign-in is not on".to_string(),
        ));
    };
    if row.enabled_at.is_none() {
        return Err(AppError::Conflict(
            "two-step sign-in is not on".to_string(),
        ));
    }
    if let Some(retry) = lock_retry(row.locked_until.as_ref()) {
        return Err(AppError::TooManyRequests(retry));
    }
    let now = Utc::now().timestamp();
    let verified = verify_active(
        &mut tx,
        user.id,
        row.secret.as_deref(),
        row.last_used_step,
        row.backup_salt.as_deref(),
        &req.code,
        now,
    )
    .await?;
    if verified.is_none() {
        let locked = record_failure(&mut tx, user.id).await?;
        tx.commit().await?;
        return Err(if locked {
            AppError::TooManyRequests(LOCK_SECONDS as u64)
        } else {
            AppError::Forbidden("the code is wrong or has already been used".to_string())
        });
    }

    sqlx::query("DELETE FROM two_step WHERE user_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM two_step_challenges WHERE user_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    tracing::info!(user_id = %user.id, "two-step sign-in turned off");
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/auth/two-step/verify` — exchange a login challenge plus a valid code (or an unused
/// backup code) for a session. Wrong codes are limited per challenge and per account.
async fn verify(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<VerifyRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    if req.challenge_token.is_empty() || req.challenge_token.len() > 512 {
        return Err(AppError::Unauthorized);
    }
    let token_hash = challenge_hash(&req.challenge_token);
    let mut tx = state.pool.begin().await?;
    let user_id: Option<Uuid> =
        sqlx::query_scalar("SELECT user_id FROM two_step_challenges WHERE token_hash = $1")
            .bind(token_hash.as_slice())
            .fetch_optional(&mut *tx)
            .await?;
    let user_id = user_id.ok_or(AppError::Unauthorized)?;
    keep_user(&mut tx, user_id).await?;
    let row = load_two_step(&mut tx, user_id, true).await?;
    let Some(challenge) = sqlx::query_as::<_, ChallengeRow>(
        r#"
        SELECT id, user_id, expires_at, consumed_at, failed_attempts
        FROM two_step_challenges
        WHERE token_hash = $1
        FOR UPDATE
        "#,
    )
    .bind(token_hash.as_slice())
    .fetch_optional(&mut *tx)
    .await?
    else {
        return Err(AppError::Unauthorized);
    };
    if challenge.consumed_at.is_some() || challenge.expires_at <= Utc::now() {
        return Err(AppError::Unauthorized);
    }
    let Some(row) = row else {
        return Err(AppError::Unauthorized);
    };
    if row.enabled_at.is_none() {
        return Err(AppError::Unauthorized);
    }
    if let Some(retry) = lock_retry(row.locked_until.as_ref()) {
        return Err(AppError::TooManyRequests(retry));
    }
    let now = Utc::now().timestamp();
    let verified = verify_active(
        &mut tx,
        challenge.user_id,
        row.secret.as_deref(),
        row.last_used_step,
        row.backup_salt.as_deref(),
        &req.code,
        now,
    )
    .await?;

    match verified {
        Some(_) => {
            sqlx::query("UPDATE two_step_challenges SET consumed_at = NOW() WHERE id = $1")
                .bind(challenge.id)
                .execute(&mut *tx)
                .await?;
            let (session_token, expires_at) = insert_session(&mut tx, challenge.user_id, crate::web::is_browser(&headers)).await?;
            let keystore_id: String =
                sqlx::query_scalar("SELECT keystore_id FROM users WHERE id = $1")
                    .bind(challenge.user_id)
                    .fetch_one(&mut *tx)
                    .await?;
            let keystore = fetch_keystore_row(&mut tx, &keystore_id, &headers).await?;
            tx.commit().await?;
            tracing::info!(user_id = %challenge.user_id, "two-step sign-in verified");
            Ok(Json(AuthResponse {
                session_token,
                expires_at: expires_at.timestamp(),
                keystore,
                two_step_disabled: false,
                notice: None,
            }))
        }
        None => {
            let attempts = challenge.failed_attempts.saturating_add(1);
            let consumed = attempts >= MAX_CHALLENGE_ATTEMPTS;
            sqlx::query(
                r#"
                UPDATE two_step_challenges
                SET failed_attempts = $2,
                    consumed_at = CASE WHEN $3 THEN NOW() ELSE consumed_at END
                WHERE id = $1
                "#,
            )
            .bind(challenge.id)
            .bind(attempts)
            .bind(consumed)
            .execute(&mut *tx)
            .await?;
            let locked = record_failure(&mut tx, challenge.user_id).await?;
            tx.commit().await?;
            if locked || consumed {
                Err(AppError::TooManyRequests(LOCK_SECONDS as u64))
            } else {
                Err(AppError::Unauthorized)
            }
        }
    }
}

/// Every request locks in this order, so that no two can wait for each other: the user, `two_step`,
/// then `two_step_challenges`. New sessions and challenges refer to the user, which locks it too.
async fn keep_user(conn: &mut PgConnection, user_id: Uuid) -> Result<(), sqlx::Error> {
    sqlx::query("SELECT 1 FROM users WHERE id = $1 FOR KEY SHARE")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Creates a login challenge after the password check succeeded. Only its hash is stored.
pub(crate) async fn create_challenge(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<(String, DateTime<Utc>), AppError> {
    keep_user(conn, user_id).await?;
    sqlx::query(
        r#"
        DELETE FROM two_step_challenges
        WHERE user_id = $1 AND (expires_at <= NOW() OR consumed_at IS NOT NULL)
        "#,
    )
    .bind(user_id)
    .execute(&mut *conn)
    .await?;
    let mut raw = [0u8; 32];
    fill_random(&mut raw);
    let place = crate::people::token_part(conn).await?;
    let token = format!("{CHALLENGE_PREFIX}{place}{}", B64_URL.encode(raw));
    let token_hash = challenge_hash(&token);
    let expires_at = Utc::now() + Duration::minutes(CHALLENGE_TTL_MINUTES);
    sqlx::query(
        r#"
        INSERT INTO two_step_challenges (id, user_id, token_hash, expires_at)
        VALUES ($1, $2, $3, $4)
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(token_hash.as_slice())
    .bind(expires_at)
    .execute(conn)
    .await?;
    Ok((token, expires_at))
}

pub(crate) async fn is_enabled(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM two_step WHERE user_id = $1 AND enabled_at IS NOT NULL)",
    )
    .bind(user_id)
    .fetch_one(conn)
    .await
}

/// Turns two-step off while recovering an account with the recovery key, and tells the caller
/// whether it had been on so the response can say so plainly.
pub(crate) async fn disable_for_recovery(
    conn: &mut PgConnection,
    user_id: Uuid,
) -> Result<bool, sqlx::Error> {
    let was_enabled: Option<bool> = sqlx::query_scalar(
        "DELETE FROM two_step WHERE user_id = $1 RETURNING enabled_at IS NOT NULL",
    )
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    sqlx::query("DELETE FROM two_step_challenges WHERE user_id = $1")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(was_enabled.unwrap_or(false))
}

async fn session_user(
    conn: &mut PgConnection,
    headers: &HeaderMap,
) -> Result<SessionCaller, AppError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let token_hash = hash_session_token(token);
    sqlx::query_as::<_, SessionCaller>(
        r#"
        SELECT user_id, expires_at
        FROM sessions
        WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > NOW()
        "#,
    )
    .bind(token_hash.as_slice())
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| {
        AppError::Forbidden("sign in with your password to manage two-step sign-in".to_string())
    })
}

async fn load_two_step(
    conn: &mut PgConnection,
    user_id: Uuid,
    for_update: bool,
) -> Result<Option<TwoStepRow>, AppError> {
    let sql = if for_update {
        r#"
        SELECT enabled_at, secret, pending_secret, pending_expires_at, last_used_step,
               backup_salt, locked_until
        FROM two_step WHERE user_id = $1 FOR UPDATE
        "#
    } else {
        r#"
        SELECT enabled_at, secret, pending_secret, pending_expires_at, last_used_step,
               backup_salt, locked_until
        FROM two_step WHERE user_id = $1
        "#
    };
    Ok(sqlx::query_as::<_, TwoStepRow>(sql)
        .bind(user_id)
        .fetch_optional(conn)
        .await?)
}

fn lock_retry(until: Option<&DateTime<Utc>>) -> Option<u64> {
    let until = until?;
    let millis = (*until - Utc::now()).num_milliseconds();
    (millis > 0).then_some(((millis + 999) / 1000) as u64)
}

async fn record_failure(conn: &mut PgConnection, user_id: Uuid) -> Result<bool, AppError> {
    let locked: Option<bool> = sqlx::query_scalar(
        r#"
        UPDATE two_step
        SET failed_attempts = CASE WHEN failed_attempts + 1 >= $2 THEN 0 ELSE failed_attempts + 1 END,
            locked_until = CASE WHEN failed_attempts + 1 >= $2
                THEN NOW() + ($3::double precision * INTERVAL '1 second')
                ELSE locked_until END,
            updated_at = NOW()
        WHERE user_id = $1
        RETURNING COALESCE(locked_until > NOW(), FALSE)
        "#,
    )
    .bind(user_id)
    .bind(MAX_FAILED_ATTEMPTS)
    .bind(LOCK_SECONDS)
    .fetch_optional(&mut *conn)
    .await?;
    Ok(locked.unwrap_or(false))
}

async fn verify_active(
    conn: &mut PgConnection,
    user_id: Uuid,
    secret: Option<&[u8]>,
    last_used_step: Option<i64>,
    backup_salt: Option<&[u8]>,
    code: &str,
    now: i64,
) -> Result<Option<VerifiedCode>, AppError> {
    if let Some(secret) = secret
        && let Some(step) = match_totp(secret, code, now, last_used_step)
    {
        let updated: Option<i64> = sqlx::query_scalar(
            r#"
            UPDATE two_step
            SET last_used_step = $2, failed_attempts = 0, locked_until = NULL, updated_at = NOW()
            WHERE user_id = $1 AND (last_used_step IS NULL OR last_used_step < $2)
            RETURNING last_used_step
            "#,
        )
        .bind(user_id)
        .bind(step)
        .fetch_optional(&mut *conn)
        .await?;
        if updated.is_some() {
            return Ok(Some(VerifiedCode::Totp));
        }
        return Ok(None);
    }
    if let Some(salt) = backup_salt
        && let Some(hash) = find_backup_hash(&mut *conn, user_id, salt, code).await?
    {
        let used = sqlx::query(
            r#"
            UPDATE two_step_backup_codes SET used_at = NOW()
            WHERE user_id = $1 AND code_hash = $2 AND used_at IS NULL
            "#,
        )
        .bind(user_id)
        .bind(hash.as_slice())
        .execute(&mut *conn)
        .await?;
        if used.rows_affected() == 1 {
            sqlx::query(
                "UPDATE two_step SET failed_attempts = 0, locked_until = NULL, updated_at = NOW() WHERE user_id = $1",
            )
            .bind(user_id)
            .execute(conn)
            .await?;
            return Ok(Some(VerifiedCode::Backup));
        }
    }
    Ok(None)
}

async fn find_backup_hash(
    conn: &mut PgConnection,
    user_id: Uuid,
    salt: &[u8],
    code: &str,
) -> Result<Option<Vec<u8>>, AppError> {
    let Some(hash) = backup_hash(salt, code) else {
        return Ok(None);
    };
    let hashes: Vec<Vec<u8>> =
        sqlx::query_scalar("SELECT code_hash FROM two_step_backup_codes WHERE user_id = $1 AND used_at IS NULL")
            .bind(user_id)
            .fetch_all(conn)
            .await?;
    let mut found = false;
    for candidate in &hashes {
        if candidate.len() == hash.len() {
            found |= bool::from(candidate.as_slice().ct_eq(hash.as_slice()));
        }
    }
    Ok(found.then_some(hash.to_vec()))
}

fn generate_backup_codes() -> (Vec<String>, Vec<[u8; 32]>, [u8; BACKUP_SALT_LEN]) {
    let mut salt = [0u8; BACKUP_SALT_LEN];
    fill_random(&mut salt);
    let mut codes = Vec::with_capacity(BACKUP_CODE_COUNT);
    let mut hashes = Vec::with_capacity(BACKUP_CODE_COUNT);
    while codes.len() < BACKUP_CODE_COUNT {
        let mut raw = [0u8; 10];
        fill_random(&mut raw);
        let encoded = base32_encode(&raw);
        raw.fill(0);
        let code = format!(
            "{}-{}-{}-{}",
            &encoded[0..4],
            &encoded[4..8],
            &encoded[8..12],
            &encoded[12..16]
        );
        if codes.contains(&code) {
            continue;
        }
        if let Some(hash) = backup_hash(&salt, &code) {
            codes.push(code);
            hashes.push(hash);
        }
    }
    (codes, hashes, salt)
}

fn normalize_backup_code(code: &str) -> Option<String> {
    let cleaned: String = code
        .chars()
        .filter(|c| !c.is_whitespace() && *c != '-')
        .map(|c| c.to_ascii_uppercase())
        .collect();
    if cleaned.len() != 16
        || !cleaned
            .bytes()
            .all(|b| b.is_ascii_uppercase() || (b'2'..=b'7').contains(&b))
    {
        return None;
    }
    Some(cleaned)
}

fn backup_hash(salt: &[u8], code: &str) -> Option<[u8; 32]> {
    let normalized = normalize_backup_code(code)?;
    let mut input = Vec::with_capacity(salt.len() + 1 + normalized.len());
    input.extend_from_slice(salt);
    input.push(0);
    input.extend_from_slice(normalized.as_bytes());
    Some(blake3::derive_key(BACKUP_HASH_CONTEXT, &input))
}

fn challenge_hash(token: &str) -> [u8; 32] {
    blake3::derive_key(CHALLENGE_HASH_CONTEXT, token.as_bytes())
}

fn match_totp(secret: &[u8], code: &str, unix_time: i64, last_used_step: Option<i64>) -> Option<i64> {
    let code = code.trim();
    if code.len() != TOTP_DIGITS as usize || !code.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let current = unix_time.div_euclid(TOTP_PERIOD as i64);
    // Check the newest step first so a collision between one-time codes cannot pick an older step.
    for offset in [1i64, 0, -1] {
        let step = current + offset;
        if step < 0 || last_used_step.is_some_and(|last| step <= last) {
            continue;
        }
        let expected = hotp(secret, step as u64, TOTP_DIGITS);
        if bool::from(expected.as_bytes().ct_eq(code.as_bytes())) {
            return Some(step);
        }
    }
    None
}

/// The current six-digit RFC 6238 code for a secret. Exposed for diagnostics and tests.
pub fn totp_code(secret: &[u8], unix_time: i64) -> String {
    let counter = (unix_time.max(0) as u64) / TOTP_PERIOD;
    hotp(secret, counter, TOTP_DIGITS)
}

fn hotp(secret: &[u8], counter: u64, digits: u32) -> String {
    let mac = hmac_sha1(secret, &counter.to_be_bytes());
    let offset = (mac[19] & 0x0f) as usize;
    let binary = ((u32::from(mac[offset]) & 0x7f) << 24)
        | (u32::from(mac[offset + 1]) << 16)
        | (u32::from(mac[offset + 2]) << 8)
        | u32::from(mac[offset + 3]);
    let value = binary % 10u32.pow(digits);
    format!("{:0width$}", value, width = digits as usize)
}

fn hmac_sha1(key: &[u8], message: &[u8]) -> [u8; 20] {
    let mut block = [0u8; 64];
    if key.len() > 64 {
        block[..20].copy_from_slice(&sha1(key));
    } else {
        block[..key.len()].copy_from_slice(key);
    }
    let mut inner = Vec::with_capacity(64 + message.len());
    let mut outer = Vec::with_capacity(64 + 20);
    for byte in block {
        inner.push(byte ^ 0x36);
        outer.push(byte ^ 0x5c);
    }
    inner.extend_from_slice(message);
    let inner_hash = sha1(&inner);
    outer.extend_from_slice(&inner_hash);
    sha1(&outer)
}

fn sha1(data: &[u8]) -> [u8; 20] {
    let mut message = data.to_vec();
    let bit_len = (data.len() as u64).wrapping_mul(8);
    message.push(0x80);
    while message.len() % 64 != 56 {
        message.push(0);
    }
    message.extend_from_slice(&bit_len.to_be_bytes());

    let mut h0: u32 = 0x6745_2301;
    let mut h1: u32 = 0xefcd_ab89;
    let mut h2: u32 = 0x98ba_dcfe;
    let mut h3: u32 = 0x1032_5476;
    let mut h4: u32 = 0xc3d2_e1f0;

    for chunk in message.as_chunks::<64>().0 {
        let mut words = [0u32; 80];
        for (i, word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            words[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for i in 16..80 {
            words[i] =
                (words[i - 3] ^ words[i - 8] ^ words[i - 14] ^ words[i - 16]).rotate_left(1);
        }
        let (mut a, mut b, mut c, mut d, mut e) = (h0, h1, h2, h3, h4);
        for (i, &word) in words.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | ((!b) & d), 0x5a82_7999),
                20..=39 => (b ^ c ^ d, 0x6ed9_eba1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8f1b_bcdc),
                _ => (b ^ c ^ d, 0xca62_c1d6),
            };
            let temp = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            e = d;
            d = c;
            c = b.rotate_left(30);
            b = a;
            a = temp;
        }
        h0 = h0.wrapping_add(a);
        h1 = h1.wrapping_add(b);
        h2 = h2.wrapping_add(c);
        h3 = h3.wrapping_add(d);
        h4 = h4.wrapping_add(e);
    }

    let mut out = [0u8; 20];
    out[0..4].copy_from_slice(&h0.to_be_bytes());
    out[4..8].copy_from_slice(&h1.to_be_bytes());
    out[8..12].copy_from_slice(&h2.to_be_bytes());
    out[12..16].copy_from_slice(&h3.to_be_bytes());
    out[16..20].copy_from_slice(&h4.to_be_bytes());
    out
}

pub fn base32_encode(data: &[u8]) -> String {
    const ALPHABET: &[u8; 32] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";
    let mut out = String::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for &byte in data {
        buffer = (buffer << 8) | u32::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(ALPHABET[((buffer >> bits) & 31) as usize] as char);
        }
    }
    if bits > 0 {
        out.push(ALPHABET[((buffer << (5 - bits)) & 31) as usize] as char);
    }
    out
}

pub fn decode_base32(input: &str) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer: u32 = 0;
    let mut bits = 0u32;
    for byte in input.bytes() {
        if byte == b'=' || byte.is_ascii_whitespace() {
            continue;
        }
        let upper = byte.to_ascii_uppercase();
        let value = match upper {
            b'A'..=b'Z' => upper - b'A',
            b'2'..=b'7' => upper - b'2' + 26,
            _ => return None,
        };
        buffer = (buffer << 5) | u32::from(value);
        bits += 5;
        if bits >= 8 {
            bits -= 8;
            out.push(((buffer >> bits) & 0xff) as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha1_known_vectors() {
        let hex = |bytes: [u8; 20]| {
            bytes.iter().map(|b| format!("{b:02x}")).collect::<String>()
        };
        assert_eq!(hex(sha1(b"")), "da39a3ee5e6b4b0d3255bfef95601890afd80709");
        assert_eq!(hex(sha1(b"abc")), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn rfc6238_sha1_test_vectors() {
        let secret = b"12345678901234567890";
        // RFC 6238 Appendix B uses eight digits.
        for (time, expected) in [
            (59u64, "94287082"),
            (1_111_111_109, "07081804"),
            (1_111_111_111, "14050471"),
            (1_234_567_890, "89005924"),
            (2_000_000_000, "69279037"),
            (20_000_000_000, "65353130"),
        ] {
            assert_eq!(hotp(secret, time / TOTP_PERIOD, 8), expected, "time {time}");
        }
        assert_eq!(totp_code(secret, 59), "287082");
    }

    #[test]
    fn totp_rejects_reused_and_old_steps() {
        let secret = b"12345678901234567890";
        let code = totp_code(secret, 1_111_111_111);
        let step = match_totp(secret, &code, 1_111_111_111, None).unwrap();
        assert_eq!(match_totp(secret, &code, 1_111_111_111, Some(step)), None);
        let older = totp_code(secret, 1_111_111_111 - 30);
        assert_eq!(match_totp(secret, &older, 1_111_111_111, Some(step + 1)), None);
    }

    #[test]
    fn backup_codes_are_salted_and_normalized() {
        let salt = [7u8; BACKUP_SALT_LEN];
        let other_salt = [8u8; BACKUP_SALT_LEN];
        let a = backup_hash(&salt, "abcd-efgh-ijkl-mnop").unwrap();
        let b = backup_hash(&salt, " ABCDEFGHIJKLMNOP ").unwrap();
        assert_eq!(a, b);
        assert_ne!(a, backup_hash(&other_salt, "ABCD-EFGH-IJKL-MNOP").unwrap());
        assert!(backup_hash(&salt, "not-a-code").is_none());
    }

    #[test]
    fn base32_encodes_and_decodes() {
        let raw = b"12345678901234567890";
        let encoded = base32_encode(raw);
        assert_eq!(encoded, "GEZDGNBVGY3TQOJQGEZDGNBVGY3TQOJQ");
        assert_eq!(decode_base32(&encoded).unwrap(), raw);
    }
}
