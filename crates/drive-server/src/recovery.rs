//! Recovery key and password change. Both only re-wrap the vault's existing keys, which the client
//! does locally, so no file has to be encrypted again and the server learns neither key.

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use sqlx::{FromRow, PgConnection};
use subtle::ConstantTimeEq;
use uuid::Uuid;

use crate::{
    dto::{
        RecoveryBundleDto,
        AuthResponse, ChangePasswordRequest, RecoveryBundleResponse, RecoveryFinishRequest,
        RecoveryStartRequest, ReplaceKeysRequest, RewrappedVault, SetRecoveryKeyRequest,
    },
    error::AppError,
    gc::GC_LOCK_KEY,
    routes::{
        compute_auth_verifier, decode_b64, fetch_keystore_row, fill_random, hash_session_token,
        insert_session, validate_account_id, AppState, KEYSTORE_LOCK_KEY,
    },
};

const RECOVERY_VERIFIER_CONTEXT: &str = "opsdesk-drive v1 server-recovery-verifier";

#[derive(FromRow)]
pub(crate) struct User {
    pub(crate) id: Uuid,
    pub(crate) keystore_id: String,
    auth_salt: Vec<u8>,
    auth_verifier: Vec<u8>,
}

/// The signed-in user, once the current password is proven too: a stolen session alone must not be
/// enough to take over the account.
pub(crate) async fn user_with_password(
    conn: &mut PgConnection,
    headers: &HeaderMap,
    auth_key_b64: &str,
) -> Result<(User, [u8; 32]), AppError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    let token_hash = hash_session_token(token);
    let user: User = sqlx::query_as(
        r#"
        SELECT u.id, u.keystore_id, u.auth_salt, u.auth_verifier
        FROM sessions s JOIN users u ON u.id = s.user_id
        WHERE s.token_hash = $1 AND s.revoked_at IS NULL AND s.expires_at > NOW()
        FOR UPDATE OF u
        "#,
    )
    .bind(token_hash.as_slice())
    .fetch_optional(conn)
    .await?
    .ok_or(AppError::Unauthorized)?;
    let auth_key = decode_b64(auth_key_b64, "auth_key_b64")?;
    let expected = compute_auth_verifier(&user.auth_salt, &auth_key);
    if !bool::from(user.auth_verifier.as_slice().ct_eq(expected.as_slice())) {
        // 403, because 401 means that the session itself has ended.
        return Err(AppError::Forbidden("the current password is wrong".to_string()));
    }
    Ok((user, token_hash))
}

fn recovery_verifier(proof_b64: &str) -> Result<[u8; 32], AppError> {
    let proof = decode_b64(proof_b64, "recovery_proof_b64")?;
    if proof.len() != 32 {
        return Err(AppError::BadRequest(
            "recovery_proof_b64 must be 32 bytes".to_string(),
        ));
    }
    Ok(blake3::derive_key(RECOVERY_VERIFIER_CONTEXT, &proof))
}

pub(crate) async fn store_recovery_key(
    conn: &mut PgConnection,
    user: Uuid,
    keystore_id: &str,
    bundle: &RecoveryBundleDto,
) -> Result<(), AppError> {
    let verifier = recovery_verifier(&bundle.recovery_proof_b64)?;
    let salt = decode_b64(&bundle.salt_b64, "salt_b64")?;
    let master = decode_b64(&bundle.wrapped_master_key_b64, "wrapped_master_key_b64")?;
    let pq = decode_optional(bundle.wrapped_pq_secret_key_b64.as_deref())?;
    if salt.len() != 16 || master.is_empty() {
        return Err(AppError::BadRequest(
            "the recovery bundle is incomplete".to_string(),
        ));
    }
    require_pq_key_if_vault_has_one(conn, keystore_id, pq.is_some()).await?;
    sqlx::query(
        r#"
        INSERT INTO recovery_keys (user_id, verifier, salt, wrapped_master_key, wrapped_pq_secret_key)
        VALUES ($1, $2, $3, $4, $5)
        ON CONFLICT (user_id) DO UPDATE SET
            verifier = EXCLUDED.verifier,
            salt = EXCLUDED.salt,
            wrapped_master_key = EXCLUDED.wrapped_master_key,
            wrapped_pq_secret_key = EXCLUDED.wrapped_pq_secret_key,
            created_at = NOW()
        "#,
    )
    .bind(user)
    .bind(verifier.as_slice())
    .bind(&salt)
    .bind(&master)
    .bind(&pq)
    .execute(conn)
    .await?;
    Ok(())
}

/// `PUT /api/v1/auth/recovery-key` — store the vault keys wrapped under a new recovery key. It
/// replaces an earlier one.
pub(crate) async fn set_recovery_key(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<SetRecoveryKeyRequest>,
) -> Result<StatusCode, AppError> {
    let mut tx = state.pool.begin().await?;
    let (user, _) = user_with_password(&mut tx, &headers, &req.auth_key_b64).await?;
    store_recovery_key(&mut tx, user.id, &user.keystore_id, &req.bundle).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(FromRow)]
struct RecoveryRow {
    user_id: Uuid,
    keystore_id: String,
    verifier: Vec<u8>,
    salt: Vec<u8>,
    wrapped_master_key: Vec<u8>,
    wrapped_pq_secret_key: Option<Vec<u8>>,
}

/// The recovery bundle, only for a caller who holds the recovery key. An unknown account, one
/// without a recovery key and a wrong key all look the same.
async fn proven_recovery(
    conn: &mut PgConnection,
    account_id: &str,
    proof_b64: &str,
) -> Result<RecoveryRow, AppError> {
    let account_id = validate_account_id(account_id)?;
    let verifier = recovery_verifier(proof_b64)?;
    let row: Option<RecoveryRow> = sqlx::query_as(
        r#"
        SELECT r.user_id, u.keystore_id, r.verifier, r.salt, r.wrapped_master_key,
               r.wrapped_pq_secret_key
        FROM recovery_keys r JOIN users u ON u.id = r.user_id
        WHERE u.account_id = $1
        FOR UPDATE
        "#,
    )
    .bind(account_id)
    .fetch_optional(conn)
    .await?;
    row.filter(|r| bool::from(r.verifier.as_slice().ct_eq(verifier.as_slice())))
        .ok_or(AppError::Unauthorized)
}

/// `POST /api/v1/auth/recovery/start` — return the bundle that the recovery key opens.
pub(crate) async fn recovery_start(
    State(state): State<AppState>,
    Json(req): Json<RecoveryStartRequest>,
) -> Result<Json<RecoveryBundleResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    let row = proven_recovery(&mut tx, &req.account_id, &req.recovery_proof_b64).await?;
    let two_step_enabled = crate::two_step::is_enabled(&mut tx, row.user_id).await?;
    let notice = if two_step_enabled {
        "Recovering with the recovery key will replace your password, sign out every other device, \
         and turn off two-step sign-in. You will need to set up two-step sign-in again."
    } else {
        "Recovering with the recovery key will replace your password and sign out every other device."
    };
    Ok(Json(RecoveryBundleResponse {
        salt_b64: B64.encode(row.salt),
        wrapped_master_key_b64: B64.encode(row.wrapped_master_key),
        wrapped_pq_secret_key_b64: row.wrapped_pq_secret_key.map(|v| B64.encode(v)),
        two_step_enabled,
        notice: notice.to_string(),
    }))
}

/// `POST /api/v1/auth/recovery/finish` — set a new password, sign out every device and sign in the
/// caller. The recovery key keeps working.
pub(crate) async fn recovery_finish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RecoveryFinishRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    let mut tx = state.pool.begin().await?;
    let row = proven_recovery(&mut tx, &req.account_id, &req.recovery_proof_b64).await?;
    let two_step_disabled = crate::two_step::disable_for_recovery(&mut tx, row.user_id).await?;
    replace_password(&mut tx, row.user_id, &row.keystore_id, &req.vault, None).await?;
    let (session_token, expires_at) = insert_session(&mut tx, row.user_id, false).await?;
    let keystore = fetch_keystore_row(&mut tx, &row.keystore_id, &headers).await?;
    tx.commit().await?;
    tracing::info!(
        user_id = %row.user_id,
        two_step_disabled,
        "password reset with the recovery key"
    );
    let notice = if two_step_disabled {
        "Password replaced and every other device signed out. Two-step sign-in was turned off by \
         this recovery; set it up again after signing in."
    } else {
        "Password replaced and every other device signed out."
    };
    Ok(Json(AuthResponse {
        session_token,
        expires_at: expires_at.timestamp(),
        keystore,
        two_step_disabled,
        notice: Some(notice.to_string()),
    }))
}

/// `POST /api/v1/auth/password` — change the password and sign out every other device.
pub(crate) async fn change_password(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ChangePasswordRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    let session_token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?
        .to_string();
    let mut tx = state.pool.begin().await?;
    let (user, session) = user_with_password(&mut tx, &headers, &req.current_auth_key_b64).await?;
    replace_password(&mut tx, user.id, &user.keystore_id, &req.vault, Some(&session)).await?;
    let expires_at = session_expiry(&mut tx, &session).await?;
    let keystore = fetch_keystore_row(&mut tx, &user.keystore_id, &headers).await?;
    tx.commit().await?;
    tracing::info!(user_id = %user.id, "password changed");
    Ok(Json(AuthResponse {
        session_token,
        expires_at: expires_at.timestamp(),
        keystore,
        two_step_disabled: false,
        notice: None,
    }))
}

/// `POST /api/v1/auth/new-keys` — after a device was lost: put new keys and a new password in place
/// of the current ones, sign out every device and sign in the caller again. The replaced keys come
/// back sealed under the new ones, for what was stored with them.
pub(crate) async fn replace_keys(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ReplaceKeysRequest>,
) -> Result<Json<AuthResponse>, AppError> {
    let public = decode_b64(&req.pq_public_key_b64, "pq_public_key_b64")?;
    let older = decode_b64(&req.wrapped_older_keys_b64, "wrapped_older_keys_b64")?;
    if public.is_empty() || older.is_empty() || req.vault.wrapped_pq_secret_key_b64.is_none() {
        return Err(AppError::BadRequest("the new keys are incomplete".to_string()));
    }

    let mut tx = state.pool.begin().await?;
    let (user, _) = user_with_password(&mut tx, &headers, &req.current_auth_key_b64).await?;
    // An item that is missing from the list with the older keys could never be opened again.
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    crate::history::lock_events(&mut tx).await?;
    if crate::history::latest_change(&mut *tx).await? != req.seen_change {
        return Err(AppError::Conflict(
            "something was stored at the same moment; try again".to_string(),
        ));
    }
    // Archives the current keys too. Not even this session goes on: another part of the same app
    // could still have the replaced keys open and use them for something new.
    store_wrapped(&mut tx, user.id, &user.keystore_id, &req.vault, None).await?;
    sqlx::query(
        r#"
        UPDATE key_store SET cipher_suite = $2, pq_public_key = $3, wrapped_older_keys = $4
        WHERE id = $1
        "#,
    )
    .bind(&user.keystore_id)
    .bind(&req.cipher_suite)
    .bind(&public)
    .bind(&older)
    .execute(&mut *tx)
    .await?;
    // Sealed with the replaced keys, which no longer count for these. The device seals its own copies
    // again.
    sqlx::query("DELETE FROM photo_search_packs").execute(&mut *tx).await?;
    // It holds the replaced keys.
    sqlx::query("DELETE FROM recovery_keys WHERE user_id = $1")
        .bind(user.id)
        .execute(&mut *tx)
        .await?;
    let (session_token, expires_at) = insert_session(&mut tx, user.id, false).await?;
    let keystore = fetch_keystore_row(&mut tx, &user.keystore_id, &headers).await?;
    tx.commit().await?;
    tracing::info!(user_id = %user.id, "vault keys and password replaced");
    Ok(Json(AuthResponse {
        session_token,
        expires_at: expires_at.timestamp(),
        keystore,
        two_step_disabled: false,
        notice: None,
    }))
}

async fn session_expiry(
    conn: &mut PgConnection,
    token_hash: &[u8; 32],
) -> Result<DateTime<Utc>, AppError> {
    Ok(sqlx::query_scalar("SELECT expires_at FROM sessions WHERE token_hash = $1")
        .bind(token_hash.as_slice())
        .fetch_one(conn)
        .await?)
}

/// Put the same keys, wrapped under a new password, in place of the current ones.
async fn replace_password(
    conn: &mut PgConnection,
    user_id: Uuid,
    keystore_id: &str,
    vault: &RewrappedVault,
    keep_session: Option<&[u8; 32]>,
) -> Result<(), AppError> {
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEYSTORE_LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    let provided = vault.wrapped_pq_secret_key_b64.is_some();
    require_pq_key_if_vault_has_one(conn, keystore_id, provided).await?;
    store_wrapped(conn, user_id, keystore_id, vault, keep_session).await
}

async fn store_wrapped(
    conn: &mut PgConnection,
    user_id: Uuid,
    keystore_id: &str,
    vault: &RewrappedVault,
    keep_session: Option<&[u8; 32]>,
) -> Result<(), AppError> {
    let salt = decode_b64(&vault.salt_b64, "salt_b64")?;
    let auth_key = decode_b64(&vault.auth_key_b64, "auth_key_b64")?;
    let master_salt = decode_b64(&vault.master_key_salt_b64, "master_key_salt_b64")?;
    let master = decode_b64(&vault.wrapped_master_key_b64, "wrapped_master_key_b64")?;
    let pq = decode_optional(vault.wrapped_pq_secret_key_b64.as_deref())?;
    if salt.len() != 16 || auth_key.len() != 32 || master_salt.len() != 16 || master.is_empty() {
        return Err(AppError::BadRequest(
            "the new password's key bundle is incomplete".to_string(),
        ));
    }

    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(KEYSTORE_LOCK_KEY)
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
             wrapped_older_keys)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys
        FROM key_store WHERE id = $1
        "#,
    )
    .bind(keystore_id)
    .execute(&mut *conn)
    .await?;
    sqlx::query(
        r#"
        UPDATE key_store
        SET salt = $2, wrapped_master_key = $3, wrapped_pq_secret_key = $4, updated_at = NOW()
        WHERE id = $1
        "#,
    )
    .bind(keystore_id)
    .bind(&master_salt)
    .bind(&master)
    .bind(&pq)
    .execute(&mut *conn)
    .await?;

    let mut auth_salt = [0u8; 16];
    fill_random(&mut auth_salt);
    sqlx::query("UPDATE users SET salt = $2, auth_salt = $3, auth_verifier = $4 WHERE id = $1")
        .bind(user_id)
        .bind(&salt)
        .bind(auth_salt.as_slice())
        .bind(compute_auth_verifier(&auth_salt, &auth_key).as_slice())
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        r#"
        UPDATE sessions SET revoked_at = NOW()
        WHERE user_id = $1 AND revoked_at IS NULL AND token_hash IS DISTINCT FROM $2
        "#,
    )
    .bind(user_id)
    .bind(keep_session.map(|hash| hash.as_slice()))
    .execute(&mut *conn)
    .await?;
    // A pending login challenge must not outlive the password it was issued for.
    sqlx::query("DELETE FROM two_step_challenges WHERE user_id = $1")
        .bind(user_id)
        .execute(conn)
        .await?;
    Ok(())
}

/// Dropping the wrapped post-quantum key would make every file unreadable.
async fn require_pq_key_if_vault_has_one(
    conn: &mut PgConnection,
    keystore_id: &str,
    provided: bool,
) -> Result<(), AppError> {
    let has_one: bool = sqlx::query_scalar(
        "SELECT wrapped_pq_secret_key IS NOT NULL FROM key_store WHERE id = $1",
    )
    .bind(keystore_id)
    .fetch_optional(conn)
    .await?
    .ok_or_else(|| AppError::NotFound(format!("keystore '{keystore_id}' not found")))?;
    if has_one != provided {
        return Err(AppError::BadRequest(
            "wrapped_pq_secret_key_b64 does not match the vault".to_string(),
        ));
    }
    Ok(())
}

fn decode_optional(value: Option<&str>) -> Result<Option<Vec<u8>>, AppError> {
    value
        .map(|v| decode_b64(v, "wrapped_pq_secret_key_b64"))
        .transpose()
}
