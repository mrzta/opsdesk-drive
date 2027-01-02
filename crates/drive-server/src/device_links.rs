//! Signing in a new device with a QR code. The server passes on what the two devices say to each other, and
//! makes a session once the one that is signed in has said yes. It never learns the secret in the code, nor the
//! key of the vault, which is sealed for the new device. There is no page for the code here, as that would give
//! the secret to whoever runs the server.
//!
//! Either the new device shows the code (`ask`, then the other one looks and answers), or the one that is signed
//! in does (`offer`, then `ask` with that id). The rest is the same.

use axum::{
    extract::{Path, State},
    http::{request::Parts, HeaderMap, StatusCode},
    Json,
};
use base64::{engine::general_purpose::STANDARD as B64_STANDARD, Engine};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    error::AppError,
    people::People,
    recovery::user_with_password,
    routes::{decode_b64, fetch_keystore_row, fill_random, hash_session_token, insert_session},
    storage::ADMIN,
    tables::Tables,
};

/// Long enough to pick up a phone, and short enough that a picture of the code is soon worth nothing.
const GOOD_FOR_SECS: f64 = 5.0 * 60.0;
/// ML-KEM-1024 and X25519.
const PUBLIC_KEY_LEN: usize = 1600;
const PROOF_LEN: usize = 32;
/// The sealed key of the vault, with what it takes to open it.
const MAX_SEALED: usize = 4096;
/// New devices that show a code at the same time, on the whole server and from one place. Nobody needs more, and
/// nobody may fill the database or take all the places. Signed-in devices have one each.
const MAX_OPEN: i64 = 5000;
const MAX_OPEN_FROM_ONE: i64 = 10;

#[derive(Deserialize)]
pub(crate) struct AskRequest {
    /// Of the one that was offered. Without it, the new device shows the code.
    id: Option<Uuid>,
    public_key_b64: String,
    proof_b64: String,
}

#[derive(Serialize)]
pub(crate) struct AskResponse {
    id: Uuid,
    collect_with: String,
    good_for_seconds: u32,
}

#[derive(Serialize)]
pub(crate) struct OfferResponse {
    id: Uuid,
    good_for_seconds: u32,
}

#[derive(Serialize)]
pub(crate) struct LookResponse {
    /// `None` while no device has asked yet.
    public_key_b64: Option<String>,
    proof_b64: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct AnswerRequest {
    sealed_b64: String,
    /// The one it was sealed for, so that nobody can put another one in its place.
    public_key_b64: String,
    /// The proof of the password. Without it, a stolen session could make more of its own kind, which would stay when
    /// the stolen one is signed out.
    auth_key_b64: String,
}

#[derive(Deserialize)]
pub(crate) struct CollectRequest {
    collect_with: String,
}

fn gone() -> AppError {
    AppError::NotFound("this code does not work any more; start again on the new device".to_string())
}

/// The tables of somebody's drive, unless they are paused or gone.
async fn tables_of(people: &People, drive: Uuid) -> Result<Tables, AppError> {
    if drive == ADMIN {
        return Ok(people.main().pool.clone());
    }
    match people.home(drive).await? {
        Some((home, false)) => Ok(home.state.pool.clone()),
        _ => Err(gone()),
    }
}

async fn drop_old(pool: &Tables) -> Result<(), AppError> {
    sqlx::query("DELETE FROM device_links WHERE created_at < NOW() - make_interval(secs => $1)")
        .bind(GOOD_FOR_SECS)
        .execute(pool)
        .await?;
    Ok(())
}

/// `POST /api/v1/device-links/offer`: a signed-in device is about to show a code.
pub(crate) async fn offer(
    State(people): State<People>,
    headers: HeaderMap,
) -> Result<(StatusCode, Json<OfferResponse>), AppError> {
    let session = people.who(&headers).await?.session;
    let pool = &people.main().pool;
    drop_old(pool).await?;
    // One at a time for each device. The code it showed before stops working.
    sqlx::query("DELETE FROM device_links WHERE offered_by = $1").bind(&session).execute(pool).await?;
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO device_links (id, offered_by) VALUES ($1, $2)")
        .bind(id)
        .bind(&session)
        .execute(pool)
        .await?;
    Ok((StatusCode::CREATED, Json(OfferResponse { id, good_for_seconds: GOOD_FOR_SECS as u32 })))
}

/// `POST /api/v1/device-links`: a new device asks to be let in.
pub(crate) async fn ask(
    State(people): State<People>,
    parts: Parts,
    Json(req): Json<AskRequest>,
) -> Result<(StatusCode, Json<AskResponse>), AppError> {
    let key = decode_b64(&req.public_key_b64, "public_key_b64")?;
    let proof = decode_b64(&req.proof_b64, "proof_b64")?;
    if key.len() != PUBLIC_KEY_LEN || proof.len() != PROOF_LEN {
        return Err(AppError::BadRequest("this is not the key of a device".to_string()));
    }
    let pool = &people.main().pool;
    let mut raw = [0u8; 32];
    fill_random(&mut raw);
    let collect_with = B64_STANDARD.encode(raw);
    let collector = hash_session_token(&collect_with);
    let id = match req.id {
        // Only the first one that asks. A second one would mean that somebody else saw the code too.
        Some(id) => sqlx::query_scalar(
            r#"
            UPDATE device_links SET public_key = $2, proof = $3, collector = $4
            WHERE id = $1 AND offered_by IS NOT NULL AND public_key IS NULL
                AND created_at > NOW() - make_interval(secs => $5)
            RETURNING id
            "#,
        )
        .bind(id)
        .bind(&key)
        .bind(&proof)
        .bind(collector.as_slice())
        .bind(GOOD_FOR_SECS)
        .fetch_optional(pool)
        .await?
        .ok_or_else(gone)?,
        None => {
            drop_old(pool).await?;
            let from = people.limiter().name_of(&parts);
            // All whose place is not known count as one, which only happens behind a proxy that is set up wrong.
            let (open, from_there): (i64, i64) = sqlx::query_as(
                r#"
                SELECT (SELECT COUNT(*) FROM (SELECT FROM device_links WHERE offered_by IS NULL LIMIT $2)),
                       (SELECT COUNT(*) FROM device_links WHERE offered_by IS NULL AND asked_from IS NOT DISTINCT FROM $1)
                "#,
            )
            .bind(from.as_ref().map(<[u8; 32]>::as_slice))
            .bind(MAX_OPEN)
            .fetch_one(pool)
            .await?;
            if from_there >= MAX_OPEN_FROM_ONE {
                return Err(AppError::TooManyRequests(GOOD_FOR_SECS as u64));
            }
            if open >= MAX_OPEN {
                return Err(AppError::Busy);
            }
            sqlx::query_scalar(
                r#"
                INSERT INTO device_links (id, public_key, proof, collector, asked_from)
                VALUES ($1, $2, $3, $4, $5) RETURNING id
                "#,
            )
            .bind(Uuid::new_v4())
            .bind(&key)
            .bind(&proof)
            .bind(collector.as_slice())
            .bind(from.as_ref().map(<[u8; 32]>::as_slice))
            .fetch_one(pool)
            .await?
        }
    };
    Ok((StatusCode::CREATED, Json(AskResponse { id, collect_with, good_for_seconds: GOOD_FOR_SECS as u32 })))
}

#[derive(sqlx::FromRow)]
struct Asking {
    public_key: Option<Vec<u8>>,
    proof: Option<Vec<u8>>,
    approved_by: Option<Vec<u8>>,
}

/// `GET /api/v1/device-links/{id}`: what the signed-in device needs to say yes. One that was offered only
/// answers the device that did.
pub(crate) async fn look(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<LookResponse>, AppError> {
    let session = people.who(&headers).await?.session;
    let found: Asking = sqlx::query_as(
        r#"
        SELECT public_key, proof, approved_by FROM device_links
        WHERE id = $1 AND (offered_by IS NULL OR offered_by = $2)
            AND created_at > NOW() - make_interval(secs => $3)
        "#,
    )
    .bind(id)
    .bind(&session)
    .bind(GOOD_FOR_SECS)
    .fetch_optional(&people.main().pool)
    .await?
    .ok_or_else(gone)?;
    match found.approved_by {
        Some(by) if by == session => return Err(gone()),
        // Whoever else has the code may have let the device into a drive of their own.
        Some(_) => {
            return Err(AppError::Conflict(
                "somebody else has answered this code already; say no on the new device, and start again with a new code".to_string(),
            ))
        }
        None => {}
    }
    let encode = |bytes: Option<Vec<u8>>| bytes.map(|bytes| B64_STANDARD.encode(bytes));
    Ok(Json(LookResponse { public_key_b64: encode(found.public_key), proof_b64: encode(found.proof) }))
}

/// `PUT /api/v1/device-links/{id}`: the signed-in device says yes, once.
pub(crate) async fn answer(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<AnswerRequest>,
) -> Result<StatusCode, AppError> {
    let who = people.who(&headers).await?;
    let sealed = decode_b64(&req.sealed_b64, "sealed_b64")?;
    if sealed.is_empty() || sealed.len() > MAX_SEALED {
        return Err(AppError::BadRequest("this is not a sealed key".to_string()));
    }
    let mut conn = tables_of(&people, who.drive).await?.acquire().await?;
    user_with_password(&mut conn, &headers, &req.auth_key_b64).await?;
    drop(conn);
    let done = sqlx::query(
        r#"
        UPDATE device_links SET sealed = $2, drive = $3, user_id = $4, approved_by = $6
        WHERE id = $1 AND public_key = $5 AND sealed IS NULL AND (offered_by IS NULL OR offered_by = $6)
            AND created_at > NOW() - make_interval(secs => $7)
        "#,
    )
    .bind(id)
    .bind(&sealed)
    .bind(who.drive)
    .bind(who.user)
    .bind(decode_b64(&req.public_key_b64, "public_key_b64")?)
    .bind(&who.session)
    .bind(GOOD_FOR_SECS)
    .execute(&people.main().pool)
    .await?;
    if done.rows_affected() == 0 { Err(gone()) } else { Ok(StatusCode::NO_CONTENT) }
}

/// `DELETE /api/v1/device-links/{id}`: the signed-in device says no, does not offer it any more, or takes its yes
/// back. `404` when the new device is in already, which then is in the list of devices.
pub(crate) async fn refuse(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let session = people.who(&headers).await?.session;
    let done = sqlx::query(
        r#"
        DELETE FROM device_links
        WHERE id = $1 AND COALESCE(offered_by, $2) = $2 AND COALESCE(approved_by, $2) = $2
        "#,
    )
    .bind(id)
    .bind(&session)
    .execute(&people.main().pool)
    .await?;
    if done.rows_affected() == 0 { Err(gone()) } else { Ok(StatusCode::NO_CONTENT) }
}

/// `POST /api/v1/device-links/{id}/collect`: the new device asks for the answer, and gets it once. `202` while
/// nobody has said anything.
pub(crate) async fn collect(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<CollectRequest>,
) -> Result<(StatusCode, Json<serde_json::Value>), AppError> {
    let pool = &people.main().pool;
    let collector = hash_session_token(&req.collect_with);
    // Used up first. If the rest fails, somebody has to scan again, which is safe.
    let answered: Option<(Uuid, Uuid, Vec<u8>, Vec<u8>)> = sqlx::query_as(
        r#"
        DELETE FROM device_links
        WHERE id = $1 AND collector = $2 AND sealed IS NOT NULL
            AND created_at > NOW() - make_interval(secs => $3)
        RETURNING drive, user_id, sealed, approved_by
        "#,
    )
    .bind(id)
    .bind(collector.as_slice())
    .bind(GOOD_FOR_SECS)
    .fetch_optional(pool)
    .await?;
    let Some((drive, user, sealed, approved_by)) = answered else {
        let waiting: bool = sqlx::query_scalar(
            r#"
            SELECT EXISTS (
                SELECT 1 FROM device_links
                WHERE id = $1 AND collector = $2 AND created_at > NOW() - make_interval(secs => $3)
            )
            "#,
        )
        .bind(id)
        .bind(collector.as_slice())
        .bind(GOOD_FOR_SECS)
        .fetch_one(pool)
        .await?;
        return if waiting { Ok((StatusCode::ACCEPTED, Json(serde_json::json!({})))) } else { Err(gone()) };
    };
    let mut tx = tables_of(&people, drive).await?.begin().await?;
    // The account may have been deleted meanwhile, or its keys replaced, which the new device finds out itself.
    let account: Option<(String, String)> = sqlx::query_as("SELECT keystore_id, account_id FROM users WHERE id = $1 FOR SHARE")
        .bind(user)
        .fetch_optional(&mut *tx)
        .await?;
    let (keystore, account_id) = account.ok_or_else(gone)?;
    // Whoever said yes may have been signed out meanwhile, because the device was lost or the password is new.
    // Then its yes counts for nothing, or a stolen session could come back with one that it prepared. After the
    // account is locked, as that is what ending the sessions locks too.
    let still_in: Option<i32> = sqlx::query_scalar(
        r#"
        SELECT 1 FROM sessions
        WHERE token_hash = $1 AND user_id = $2 AND revoked_at IS NULL AND expires_at > NOW()
        FOR SHARE
        "#,
    )
    .bind(&approved_by)
    .bind(user)
    .fetch_optional(&mut *tx)
    .await?;
    still_in.ok_or_else(gone)?;
    let (session_token, expires_at) = insert_session(&mut tx, user, false).await?;
    let keystore = fetch_keystore_row(&mut tx, &keystore, &headers).await?;
    tx.commit().await?;
    Ok((
        StatusCode::OK,
        Json(serde_json::json!({
            "session_token": session_token,
            "expires_at": expires_at.timestamp(),
            "sealed_b64": B64_STANDARD.encode(sealed),
            "keystore": keystore,
            // So that the new device shows the name of this account, and not any that the other one sent along.
            "account_id": account_id,
        })),
    ))
}
