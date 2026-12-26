//! Invitation codes for servers that do not allow open sign-up. Codes are random, only their
//! BLAKE3 hash is stored, and each can be used once before its end date. Admin endpoints require
//! the static server `API_TOKEN`, not an account session.

use axum::{
    extract::{Path, Request, State},
    http::{header, StatusCode},
    middleware::Next,
    response::Response,
    routing::{delete, get, post},
    Json, Router,
};
use base64::{engine::general_purpose::URL_SAFE_NO_PAD as B64_URL, Engine};
use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    error::AppError,
    routes::{constant_time_str_eq, fill_random, AppState},
};

const INVITE_HASH_CONTEXT: &str = "opsdesk-drive v1 invite-code";
const CODE_BYTES: usize = 32;
const DEFAULT_INVITE_DAYS: i64 = 7;

/// Hash an invitation code the way it is stored in PostgreSQL. The plaintext is never stored.
pub fn hash_code(code: &str) -> [u8; 32] {
    blake3::derive_key(INVITE_HASH_CONTEXT, code.trim().as_bytes())
}

fn new_code() -> String {
    let mut raw = [0u8; CODE_BYTES];
    fill_random(&mut raw);
    B64_URL.encode(raw)
}

fn invalid_invite() -> AppError {
    AppError::Forbidden(
        "an invitation code is required and must be unused, unexpired, and not revoked"
            .to_string(),
    )
}

/// Mark an invitation code as used by `user_id`, atomically. Must run inside the registration
/// transaction so a failed registration does not consume the code.
pub(crate) async fn consume(
    conn: &mut PgConnection,
    code: &str,
    user_id: Uuid,
) -> Result<(), AppError> {
    if code.trim().is_empty() {
        return Err(invalid_invite());
    }
    let code_hash = hash_code(code);
    let consumed: Option<Uuid> = sqlx::query_scalar(
        r#"
        UPDATE invites
        SET used_at = NOW(), used_by = $2
        WHERE code_hash = $1
          AND used_at IS NULL
          AND revoked_at IS NULL
          AND expires_at > NOW()
        RETURNING id
        "#,
    )
    .bind(code_hash.as_slice())
    .bind(user_id)
    .fetch_optional(&mut *conn)
    .await?;
    if consumed.is_none() {
        return Err(invalid_invite());
    }
    Ok(())
}

pub(crate) async fn require_admin_token(
    State(state): State<AppState>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    let provided = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "));
    match provided {
        Some(token) if constant_time_str_eq(token, &state.api_token) => Ok(next.run(req).await),
        Some(_) => Err(AppError::Forbidden(
            "this endpoint requires the server API token".to_string(),
        )),
        None => Err(AppError::Unauthorized),
    }
}

pub(crate) fn admin_routes() -> Router<AppState> {
    Router::new()
        .route("/api/v1/admin/invites", get(list_invites).post(create_invite))
        .route(
            "/api/v1/admin/invites/{invite_id}",
            delete(revoke_invite),
        )
        .route(
            "/api/v1/admin/invites/{invite_id}/revoke",
            post(revoke_invite),
        )
        .route("/api/v1/invites", get(list_invites).post(create_invite))
        .route("/api/v1/invites/{invite_id}", delete(revoke_invite))
        .route("/api/v1/invites/{invite_id}/revoke", post(revoke_invite))
}

#[derive(Debug, Default, Deserialize)]
pub struct CreateInviteRequest {
    /// Absolute Unix timestamp when the code stops working.
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Lifetime in seconds from now, used when `expires_at` is omitted.
    #[serde(
        default,
        alias = "expires_in_secs",
        alias = "ttl_secs",
        alias = "valid_for_secs"
    )]
    pub expires_in: Option<u64>,
}

#[derive(Debug, Serialize)]
pub struct CreatedInvite {
    pub id: Uuid,
    /// Shown only once; the server keeps only its hash.
    pub code: String,
    pub created_at: i64,
    pub expires_at: i64,
}

#[derive(Debug, Serialize)]
pub struct InviteSummary {
    pub id: Uuid,
    pub created_at: i64,
    pub expires_at: i64,
    pub used_at: Option<i64>,
    pub revoked_at: Option<i64>,
    pub active: bool,
}

async fn create_invite(
    State(state): State<AppState>,
    Json(req): Json<CreateInviteRequest>,
) -> Result<(StatusCode, Json<CreatedInvite>), AppError> {
    let now = Utc::now();
    let expires_at = match (req.expires_at, req.expires_in) {
        (Some(_), Some(_)) => {
            return Err(AppError::BadRequest(
                "provide either expires_at or expires_in, not both".to_string(),
            ));
        }
        (Some(seconds), None) => DateTime::<Utc>::from_timestamp(seconds, 0)
            .filter(|dt| dt > &now)
            .ok_or_else(|| {
                AppError::BadRequest("expires_at must be a timestamp in the future".to_string())
            })?,
        (None, Some(seconds)) => {
            if seconds == 0 {
                return Err(AppError::BadRequest(
                    "expires_in must be greater than zero".to_string(),
                ));
            }
            let seconds = i64::try_from(seconds)
                .map_err(|_| AppError::BadRequest("expires_in is too large".to_string()))?;
            let timestamp = now
                .timestamp()
                .checked_add(seconds)
                .ok_or_else(|| AppError::BadRequest("expires_in is too large".to_string()))?;
            DateTime::<Utc>::from_timestamp(timestamp, 0)
                .ok_or_else(|| AppError::BadRequest("expires_in is too large".to_string()))?
        }
        (None, None) => now + Duration::days(DEFAULT_INVITE_DAYS),
    };

    let id = Uuid::new_v4();
    let code = new_code();
    let code_hash = hash_code(&code);
    let created_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO invites (id, code_hash, expires_at)
        VALUES ($1, $2, $3)
        RETURNING created_at
        "#,
    )
    .bind(id)
    .bind(code_hash.as_slice())
    .bind(expires_at)
    .fetch_one(&state.pool)
    .await?;

    Ok((
        StatusCode::CREATED,
        Json(CreatedInvite {
            id,
            code,
            created_at: created_at.timestamp(),
            expires_at: expires_at.timestamp(),
        }),
    ))
}

#[derive(FromRow)]
struct InviteRow {
    id: Uuid,
    created_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    used_at: Option<DateTime<Utc>>,
    revoked_at: Option<DateTime<Utc>>,
}

async fn list_invites(
    State(state): State<AppState>,
) -> Result<Json<Vec<InviteSummary>>, AppError> {
    let rows: Vec<InviteRow> = sqlx::query_as(
        r#"
        SELECT id, created_at, expires_at, used_at, revoked_at
        FROM invites
        ORDER BY created_at DESC, id ASC
        "#,
    )
    .fetch_all(&state.pool)
    .await?;
    let now = Utc::now();
    Ok(Json(
        rows.into_iter()
            .map(|row| {
                let active = row.used_at.is_none()
                    && row.revoked_at.is_none()
                    && row.expires_at > now;
                InviteSummary {
                    id: row.id,
                    created_at: row.created_at.timestamp(),
                    expires_at: row.expires_at.timestamp(),
                    used_at: row.used_at.map(|at| at.timestamp()),
                    revoked_at: row.revoked_at.map(|at| at.timestamp()),
                    active,
                }
            })
            .collect(),
    ))
}

async fn revoke_invite(
    State(state): State<AppState>,
    Path(invite_id): Path<Uuid>,
) -> Result<StatusCode, AppError> {
    let updated = sqlx::query(
        "UPDATE invites SET revoked_at = COALESCE(revoked_at, NOW()) WHERE id = $1",
    )
    .bind(invite_id)
    .execute(&state.pool)
    .await?;
    if updated.rows_affected() == 0 {
        return Err(AppError::NotFound(format!("invite {invite_id} not found")));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_random_and_hashed_without_keeping_the_plaintext() {
        let first = new_code();
        let second = new_code();
        assert_ne!(first, second);
        assert!(first.len() >= 40);
        let hash = hash_code(&first);
        assert_eq!(hash, hash_code(&format!("  {first}\n")));
        assert_ne!(hash, hash_code(&second));
        assert_ne!(hash.as_slice(), first.as_bytes());
    }
}
