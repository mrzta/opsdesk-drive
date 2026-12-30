//! Deleting the account with everything in it. A server holds one vault, so this empties it.

use std::time::SystemTime;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    Json,
};

use crate::{
    dto::DeleteAccountRequest,
    error::AppError,
    gc::{delete_stored_before, GC_LOCK_KEY},
    recovery::user_with_password,
    routes::{AppState, AUTH_REGISTER_LOCK_KEY, KEYSTORE_LOCK_KEY},
};

/// `POST /api/v1/auth/delete-account` — needs the password as well as a session. The records are
/// gone when this answers; the encrypted contents go right after. Copies in the server's own
/// backups go when those get too old.
pub(crate) async fn delete_account(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<DeleteAccountRequest>,
) -> Result<StatusCode, AppError> {
    // While the database still knows them.
    crate::settle_data_folder(&state.pool, &state.blobs).await;
    let mut tx = state.pool.begin().await?;
    let (user, _) = user_with_password(&mut tx, &headers, &req.auth_key_b64).await?;
    for key in [AUTH_REGISTER_LOCK_KEY, KEYSTORE_LOCK_KEY, GC_LOCK_KEY] {
        sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(key).execute(&mut *tx).await?;
    }
    // Everything else refers to one of these.
    sqlx::query(
        r#"
        TRUNCATE users, key_store, key_store_archive, nodes, sync_events,
                 photo_search_packs CASCADE
        "#,
    )
    .execute(&mut *tx)
    .await?;
    // For uploads that waited for this to end.
    sqlx::query("UPDATE server_history SET id = gen_random_uuid()").execute(&mut *tx).await?;
    tx.commit().await?;
    tracing::warn!(user_id = %user.id, "account and everything in it deleted by its owner");

    let deleted_at = SystemTime::now();
    tokio::spawn(async move {
        match delete_stored_before(&state.pool, state.blobs.blobs_dir(), deleted_at).await {
            Ok(stats) => tracing::info!(blobs = stats.blobs_deleted, "stored contents deleted"),
            // The usual cleanup finds them later.
            Err(err) => tracing::error!(error = %err, "stored contents not all deleted yet"),
        }
    });
    Ok(StatusCode::NO_CONTENT)
}
