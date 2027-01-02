//! Turns a vault made before accounts existed into one with an owner account.

use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    Json,
};
use uuid::Uuid;

use crate::{
    dto::{AuthResponse, RegisterRequest},
    error::AppError,
    routes::{
        compute_auth_verifier, constant_time_str_eq, decode_b64, fetch_keystore_row, fill_random,
        insert_session, validate_account_id, AppState, AUTH_REGISTER_LOCK_KEY, KEYSTORE_LOCK_KEY,
    },
};

/// `POST /api/v1/auth/upgrade` — create the owner account of an existing vault. The client sends the
/// vault's own keys wrapped again under the new password, so every file stays readable. Needs the
/// server's `API_TOKEN`, which only the owner of such a vault has.
pub(crate) async fn upgrade_vault(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<RegisterRequest>,
) -> Result<(StatusCode, Json<AuthResponse>), AppError> {
    let is_owner = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .is_some_and(|token| constant_time_str_eq(token, &state.api_token));
    if !is_owner {
        return Err(AppError::Unauthorized);
    }

    let account_id = validate_account_id(&req.account_id)?;
    let salt = decode_b64(&req.salt_b64, "salt_b64")?;
    let auth_key = decode_b64(&req.auth_key_b64, "auth_key_b64")?;
    let ks_salt = decode_b64(&req.keystore.salt_b64, "keystore.salt_b64")?;
    let master = decode_b64(
        &req.keystore.wrapped_master_key_b64,
        "keystore.wrapped_master_key_b64",
    )?;
    let optional = |value: &Option<String>, field| {
        value.as_deref().map(|v| decode_b64(v, field)).transpose()
    };
    let pq_public = optional(&req.keystore.pq_public_key_b64, "keystore.pq_public_key_b64")?;
    let pq_secret = optional(
        &req.keystore.wrapped_pq_secret_key_b64,
        "keystore.wrapped_pq_secret_key_b64",
    )?;
    if salt.len() != 16
        || auth_key.len() != 32
        || ks_salt.len() != 16
        || master.is_empty()
        || pq_public.is_some() != pq_secret.is_some()
    {
        return Err(AppError::BadRequest(
            "the account's key bundle is incomplete".to_string(),
        ));
    }

    let mut tx = state.pool.begin().await?;
    for key in [AUTH_REGISTER_LOCK_KEY, KEYSTORE_LOCK_KEY] {
        sqlx::query("SELECT pg_advisory_xact_lock($1)")
            .bind(key)
            .execute(&mut *tx)
            .await?;
    }
    if sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)")
        .fetch_one(&mut *tx)
        .await?
    {
        return Err(AppError::Conflict(
            "an account is already registered on this server; sign in instead".to_string(),
        ));
    }
    let current: Option<Option<Vec<u8>>> =
        sqlx::query_scalar("SELECT pq_public_key FROM key_store WHERE id = 'default' FOR UPDATE")
            .fetch_optional(&mut *tx)
            .await?;
    match current {
        None => {
            return Err(AppError::Conflict(
                "this server has no vault to upgrade; create an account instead".to_string(),
            ))
        }
        Some(current) if current != pq_public => {
            return Err(AppError::Conflict(
                "the keys sent are not the ones of this vault".to_string(),
            ))
        }
        Some(_) => {}
    }

    sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
             wrapped_older_keys)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key,
               wrapped_older_keys
        FROM key_store WHERE id = 'default'
        "#,
    )
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        r#"
        UPDATE key_store
        SET salt = $1, wrapped_master_key = $2, wrapped_pq_secret_key = $3, updated_at = NOW()
        WHERE id = 'default'
        "#,
    )
    .bind(&ks_salt)
    .bind(&master)
    .bind(&pq_secret)
    .execute(&mut *tx)
    .await?;

    let user_id = Uuid::new_v4();
    let mut auth_salt = [0u8; 16];
    fill_random(&mut auth_salt);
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
    .bind(compute_auth_verifier(&auth_salt, &auth_key).as_slice())
    .execute(&mut *tx)
    .await?;
    let (session_token, expires_at) = insert_session(&mut tx, user_id, false).await?;
    let keystore = fetch_keystore_row(&mut tx, "default", &headers).await?;
    tx.commit().await?;
    tracing::info!(user_id = %user_id, "existing vault upgraded to an account");

    Ok((
        StatusCode::CREATED,
        Json(AuthResponse {
            session_token,
            expires_at: expires_at.timestamp(),
            keystore,
            two_step_disabled: false,
            notice: None,
        }),
    ))
}
