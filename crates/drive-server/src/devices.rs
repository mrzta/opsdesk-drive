//! The signed-in devices of an account: listing them and signing one out. A device is a session.
//! Its name and platform arrive already encrypted, so the server only stores and returns them.

use axum::{
    extract::{Path, State},
    http::{header, HeaderMap, StatusCode},
    routing::{get, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::FromRow;
use uuid::Uuid;

use crate::{
    error::AppError,
    routes::{decode_b64, hash_session_token, AppState},
    tables::Tables,
};

/// Room for the padded and sealed name and platform, and no more.
const MAX_INFO_BYTES: usize = 1024;

#[derive(Serialize)]
struct DeviceDto {
    id: Uuid,
    encrypted_info_b64: Option<String>,
    created_at: i64,
    last_used_at: Option<i64>,
    current: bool,
}

#[derive(Deserialize)]
struct DeviceInfoRequest {
    encrypted_info_b64: String,
}

#[derive(FromRow)]
struct Caller {
    id: Uuid,
    user_id: Uuid,
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/devices", get(list_devices))
        .route(
            "/api/v1/devices/{id}",
            put(describe_device).delete(sign_out_device),
        )
}

/// Note that a session was just used. The interval avoids a write per request.
pub(crate) async fn touch(pool: &Tables, token_hash: &[u8]) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE sessions SET last_used_at = NOW()
        WHERE token_hash = $1
          AND (last_used_at IS NULL OR last_used_at < NOW() - INTERVAL '5 minutes')
        "#,
    )
    .bind(token_hash)
    .execute(pool)
    .await?;
    Ok(())
}

/// The session making the request. The server's `API_TOKEN` belongs to no account, so it gets 403:
/// 401 would tell a client that its session has ended.
async fn caller(pool: &Tables, headers: &HeaderMap) -> Result<Caller, AppError> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or(AppError::Unauthorized)?;
    sqlx::query_as(
        r#"
        SELECT id, user_id FROM sessions
        WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > NOW()
        "#,
    )
    .bind(hash_session_token(token).as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or_else(|| AppError::Forbidden("sign in with your password to manage devices".to_string()))
}

/// `GET /api/v1/devices` — every session of the caller's account that still works.
async fn list_devices(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Json<Vec<DeviceDto>>, AppError> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        encrypted_info: Option<Vec<u8>>,
        created_at: DateTime<Utc>,
        last_used_at: Option<DateTime<Utc>>,
    }

    let caller = caller(&state.pool, &headers).await?;
    let rows: Vec<Row> = sqlx::query_as(sqlx::AssertSqlSafe(format!(
        r#"
        SELECT id, encrypted_info, created_at, last_used_at
        FROM sessions
        WHERE user_id = $1 AND {}
        ORDER BY last_used_at DESC NULLS LAST, created_at DESC, id
        "#,
        crate::web::STILL_WORKS
    )))
    .bind(caller.user_id)
    .fetch_all(&state.pool)
    .await?;

    Ok(Json(
        rows.into_iter()
            .map(|row| DeviceDto {
                current: row.id == caller.id,
                id: row.id,
                encrypted_info_b64: row.encrypted_info.map(|info| B64.encode(info)),
                created_at: row.created_at.timestamp(),
                last_used_at: row.last_used_at.map(|at| at.timestamp()),
            })
            .collect(),
    ))
}

/// `PUT /api/v1/devices/{id}` — store the calling device's encrypted name and platform.
async fn describe_device(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<DeviceInfoRequest>,
) -> Result<StatusCode, AppError> {
    let info = decode_b64(&req.encrypted_info_b64, "encrypted_info_b64")?;
    if info.is_empty() || info.len() > MAX_INFO_BYTES {
        return Err(AppError::BadRequest(format!(
            "encrypted_info_b64 must decode to 1..={MAX_INFO_BYTES} bytes"
        )));
    }
    if caller(&state.pool, &headers).await?.id != id {
        return Err(AppError::Forbidden(
            "a device can only describe itself".to_string(),
        ));
    }
    sqlx::query("UPDATE sessions SET encrypted_info = $2 WHERE id = $1")
        .bind(id)
        .bind(&info)
        .execute(&state.pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/devices/{id}` — sign a device out. The session is revoked, not deleted.
/// Repeating the request succeeds, e.g. when its response was lost.
async fn sign_out_device(
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let caller = caller(&state.pool, &headers).await?;
    let found = sqlx::query(
        r#"
        UPDATE sessions SET revoked_at = COALESCE(revoked_at, NOW())
        WHERE id = $1 AND user_id = $2
        "#,
    )
    .bind(id)
    .bind(caller.user_id)
    .execute(&state.pool)
    .await?;
    if found.rows_affected() == 0 {
        return Err(AppError::NotFound("device not found".to_string()));
    }
    Ok(StatusCode::NO_CONTENT)
}
