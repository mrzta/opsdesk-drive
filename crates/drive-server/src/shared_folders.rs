//! Folders that several people share. Each is a drive of its own beside those of people, so that whatever a
//! drive can do works in it too, and nothing leads from there into somebody's own files.
//!
//! A member asks with the session of their own drive and says in a header which folder it is about. Whether they
//! are a member, and what they may do, is looked up here for each request. Behind this door the folder knows
//! nothing of members.

use std::collections::BTreeSet;

use axum::{
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::Response,
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
use uuid::Uuid;

use crate::{
    dto::KeyStoreDto,
    error::AppError,
    gc::GC_LOCK_KEY,
    history,
    people::{ask, create_schema, details_in, new_id, take_details, People, Who},
    routes::{decode_b64, hash_session_token, MAX_COMMIT_BODY_BYTES},
    share_existing,
    tables::Tables,
};

/// Which folder a request is about.
pub(crate) const FOLDER_HEADER: &str = "x-opsdesk-folder";
/// Which of the keys that the folder has had the app knows. It gets another when somebody is not in it any more.
const KEY_HEADER: &str = "x-opsdesk-folder-key";
/// Each has its own tables, so nobody may make them without end.
const MOST_FOLDERS: i64 = 50;
const MOST_MEMBERS: i64 = 100;
const MOST_INVITES: i64 = 50;
const INVITE_DAYS: i32 = 7;
/// A sealed key or a sealed name.
const MAX_SEALED: usize = 4096;
/// The owner's list of whom they let in, with a name for each.
const MAX_GUESTS: usize = 128 * 1024;
/// How long the owner's app may take to give a folder a new key while nobody stores anything in it.
const HELD_FOR_SECS: i32 = 5 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
pub(crate) enum Role {
    Viewer,
    Editor,
    Owner,
}

/// What it takes for a request in a folder, or `None` for what does not exist there: signing in, links to the
/// outside, and whatever else is about a person. Anything that is not named here is refused.
fn needed(method: &Method, path: &str) -> Option<Role> {
    let path = path.strip_prefix("/api/v1/")?;
    let (first, rest) = path.split_once('/').unwrap_or((path, ""));
    let looks = [Method::GET, Method::HEAD].contains(method);
    match first {
        "nodes" | "blobs" | "trash" | "photo-previews" | "versions" | "sync" | "usage" | "activity" | "retention"
            if looks =>
        {
            Some(Role::Viewer)
        }
        "keystore" if looks => Some(Role::Viewer),
        // These two only ask, with more than fits into an address.
        "nodes" if rest == "whole" && method == Method::POST => Some(Role::Viewer),
        "photo-previews" if rest.is_empty() && method == Method::POST => Some(Role::Viewer),
        // Into the trash, but not out of it for good: what an editor does can be undone.
        "nodes" | "blobs" | "photo-previews" => Some(Role::Editor),
        "trash" if method == Method::POST => Some(Role::Editor),
        "trash" | "retention" => Some(Role::Owner),
        _ => None,
    }
}

/// Whether an app needs the folder's newest key for this. Pieces of files have keys of their own, so what is being
/// sent or fetched goes on.
fn needs_key(method: &Method, path: &str) -> bool {
    let path = path.strip_prefix("/api/v1/").unwrap_or(path);
    match path.split('/').next().unwrap_or_default() {
        "nodes" => method != Method::DELETE && path != "nodes/whole",
        "trash" => method == Method::GET,
        "keystore" | "versions" | "sync" | "activity" => true,
        _ => false,
    }
}

/// The app opens the folder again and goes on by itself.
pub(crate) fn has_new_key() -> AppError {
    AppError::KeyReplaced("this shared folder just got a new key; try again".to_string())
}

/// The folder that somebody changes something in, and the key that it had when they were let in. Looked at once more
/// when it is stored.
#[derive(Debug, Clone, Copy)]
pub(crate) struct WithKey {
    folder: Uuid,
    key: i64,
}

impl WithKey {
    /// After [`crate::history::lock_events`], so that the key is not replaced before this is stored.
    pub(crate) async fn check(self, conn: &mut PgConnection) -> Result<(), AppError> {
        let now: Option<(i64, bool)> = sqlx::query_as(
            "SELECT folder_key, COALESCE(folder_held_until > NOW(), FALSE) FROM public.people WHERE id = $1",
        )
        .bind(self.folder)
        .fetch_optional(conn)
        .await?;
        let (key, is_held) = now.ok_or_else(not_there)?;
        if is_held {
            return Err(AppError::ServiceUnavailable(
                "this shared folder is just getting a new key; try again in a moment".to_string(),
            ));
        }
        if self.key == key { Ok(()) } else { Err(has_new_key()) }
    }
}

fn not_there() -> AppError {
    AppError::NotFound("this shared folder is not there, or not for you any more".to_string())
}

/// The folder that a request says it is about.
pub(crate) fn folder_of(headers: &HeaderMap) -> Result<Option<Uuid>, AppError> {
    let Some(value) = headers.get(FOLDER_HEADER) else { return Ok(None) };
    let id = value.to_str().ok().and_then(|id| Uuid::try_parse(id).ok());
    id.map(Some).ok_or_else(|| AppError::BadRequest("this is not a shared folder".to_string()))
}

/// What they may do, and which key the folder has now.
async fn role_of(people: &People, folder: Uuid, person: Uuid) -> Result<(Role, i64), AppError> {
    sqlx::query_as(
        r#"
        SELECT m.role, p.folder_key FROM folder_members m JOIN people p ON p.id = m.folder
        WHERE m.folder = $1 AND m.person = $2
            AND p.owner IS NOT NULL AND p.joined_at IS NOT NULL AND p.removed_at IS NULL
        "#,
    )
    .bind(folder)
    .bind(person)
    .fetch_optional(&people.main().pool)
    .await?
    .ok_or_else(not_there)
}

async fn require(people: &People, headers: &HeaderMap, folder: Uuid, role: Role) -> Result<(Who, Role, i64), AppError> {
    let who = people.who(headers).await?;
    let (has, key) = role_of(people, folder, who.drive).await?;
    if has < role {
        return Err(AppError::Forbidden(match role {
            Role::Owner => "only the owner of this folder can do that".to_string(),
            _ => "you can look at this folder, but not change it".to_string(),
        }));
    }
    Ok((who, has, key))
}

/// Passes a request on to a folder, for somebody who may.
pub(crate) async fn pass_on(people: &People, folder: Uuid, mut req: Request) -> Result<Response, AppError> {
    let needed = needed(req.method(), req.uri().path())
        .ok_or_else(|| AppError::Forbidden("this cannot be done in a shared folder".to_string()))?;
    let (_, role, key) = require(people, req.headers(), folder, needed).await?;
    req.extensions_mut().insert(role);
    if needs_key(req.method(), req.uri().path()) {
        let known = req.headers().get(KEY_HEADER).and_then(|key| key.to_str().ok()?.parse().ok());
        if known != Some(key) {
            return Err(has_new_key());
        }
    }
    req.extensions_mut().insert(WithKey { folder, key });
    let (home, _) = people.home(folder).await?.ok_or_else(not_there)?;
    take_details(&home, details_in(&req)).await?;
    // Behind here only this counts, which nobody else knows.
    let inside = HeaderValue::from_str(&format!("Bearer {}", home.state.api_token)).expect("only letters and digits");
    req.headers_mut().insert(header::AUTHORIZATION, inside);
    req.headers_mut().remove(FOLDER_HEADER);
    Ok(ask(home.router, req).await)
}

pub(crate) fn routes<S: Clone + Send + Sync + 'static>(people: People) -> Router<S> {
    Router::new()
        .route("/api/v1/shared-folders", get(list).post(make))
        .route("/api/v1/shared-folders/join", post(join))
        .route("/api/v1/shared-folders/join/look", post(look))
        .route("/api/v1/shared-folders/{id}", put(rename).delete(remove))
        .route("/api/v1/shared-folders/{id}/items", post(share_existing::bring).delete(share_existing::give_up))
        .route("/api/v1/shared-folders/{id}/finish", post(share_existing::finish))
        .route("/api/v1/shared-folders/{id}/key", put(seal_again))
        .route("/api/v1/shared-folders/{id}/hold", post(hold).delete(let_go))
        .route("/api/v1/shared-folders/{id}/members", get(members))
        .route("/api/v1/shared-folders/{id}/members/{person}", put(change_member).delete(leave))
        .route("/api/v1/shared-folders/{id}/invites", post(invite))
        .with_state(people)
}

/// A new key comes with a line for everything in the folder, which can take a slow connection a while.
pub(crate) fn key_routes<S: Clone + Send + Sync + 'static>(people: People) -> Router<S> {
    Router::new()
        .route("/api/v1/shared-folders/{id}/keys", get(keys).post(replace_key))
        .route_layer(middleware::from_fn_with_state(people.clone(), owner_only))
        .layer(DefaultBodyLimit::max(MAX_COMMIT_BODY_BYTES))
        .with_state(people)
}

/// Before anything of the request is read, as it can be so large that some of them would fill the memory.
async fn owner_only(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    req: Request,
    next: Next,
) -> Result<Response, AppError> {
    require(&people, req.headers(), id, Role::Owner).await?;
    Ok(next.run(req).await)
}

fn sealed(text: &str, field: &'static str) -> Result<Vec<u8>, AppError> {
    let bytes = decode_b64(text, field)?;
    if bytes.is_empty() || bytes.len() > MAX_SEALED {
        return Err(AppError::BadRequest(format!("{field} is missing or too long")));
    }
    Ok(bytes)
}

fn guests(text: &str) -> Result<Vec<u8>, AppError> {
    let bytes = decode_b64(text, "guests_b64")?;
    if bytes.is_empty() || bytes.len() > MAX_GUESTS {
        return Err(AppError::BadRequest("guests_b64 is missing or too long".to_string()));
    }
    Ok(bytes)
}

#[derive(Serialize)]
struct Folder {
    id: Uuid,
    role: Role,
    encrypted_name_b64: String,
    member_key_b64: String,
    sealed_key_b64: String,
    key: i64,
    /// For the owner: whom they let in, and the keys that they share with the members and the open invitations that
    /// there are. Somebody who is only on the list is not in the folder any more, and still knows its key.
    guests_b64: Option<String>,
    named: Vec<String>,
    members: u64,
    used_bytes: u64,
    /// Unix time in milliseconds.
    joined_at: i64,
}

/// `GET /api/v1/shared-folders`: those that whoever asks is a member of.
async fn list(State(people): State<People>, headers: HeaderMap) -> Result<Json<Vec<Folder>>, AppError> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        role: Role,
        encrypted_label: Vec<u8>,
        member_key: Vec<u8>,
        sealed_key: Vec<u8>,
        folder_key: i64,
        folder_guests: Option<Vec<u8>>,
        members: i64,
        named: Option<Vec<Vec<u8>>>,
        used_bytes: i64,
        joined_at: DateTime<Utc>,
    }
    let who = people.who(&headers).await?;
    let rows: Vec<Row> = sqlx::query_as(
        r#"
        SELECT p.id, m.role, p.encrypted_label, m.member_key, m.sealed_key, p.folder_key, m.joined_at,
               CASE WHEN m.role = 'owner' THEN p.folder_guests END AS folder_guests,
               (SELECT COUNT(*) FROM folder_members WHERE folder = p.id) AS members,
               CASE WHEN m.role = 'owner' THEN ARRAY(
                   SELECT owners_copy FROM folder_members WHERE folder = p.id
                   UNION ALL SELECT owners_copy FROM folder_invites WHERE folder = p.id AND expires_at > NOW()
               ) END AS named,
               COALESCE((SELECT used_bytes FROM drive_sizes WHERE id = p.id), 0) AS used_bytes
        FROM folder_members m JOIN people p ON p.id = m.folder
        WHERE m.person = $1 AND p.joined_at IS NOT NULL AND p.removed_at IS NULL ORDER BY m.joined_at, p.id
        "#,
    )
    .bind(who.drive)
    .fetch_all(&people.main().pool)
    .await?;
    let folder = |row: Row| Folder {
        id: row.id,
        role: row.role,
        encrypted_name_b64: B64.encode(row.encrypted_label),
        member_key_b64: B64.encode(row.member_key),
        sealed_key_b64: B64.encode(row.sealed_key),
        key: row.folder_key,
        named: row.named.unwrap_or_default().into_iter().map(|copy| B64.encode(copy)).collect(),
        guests_b64: row.folder_guests.map(|guests| B64.encode(guests)),
        members: row.members.unsigned_abs(),
        used_bytes: row.used_bytes.unsigned_abs(),
        joined_at: row.joined_at.timestamp_millis(),
    };
    Ok(Json(rows.into_iter().map(folder).collect()))
}

#[derive(Deserialize)]
struct NewFolder {
    /// Made by the app, which seals everything for this id.
    id: Uuid,
    encrypted_name_b64: String,
    member_key_b64: String,
    sealed_key_b64: String,
    /// Of whoever makes it, for the others and for themselves.
    encrypted_member_b64: String,
    owners_name_b64: String,
    guests_b64: String,
    /// The locked keys of the new drive, as `PUT /api/v1/keystore/default` takes them.
    keystore: serde_json::Value,
    /// It is first filled with a folder that is there already, see [`share_existing`]. Until then nobody sees it.
    #[serde(default)]
    from_existing: bool,
}

/// `POST /api/v1/shared-folders`
async fn make(
    State(people): State<People>,
    headers: HeaderMap,
    Json(req): Json<NewFolder>,
) -> Result<StatusCode, AppError> {
    let who = people.who(&headers).await?;
    new_id(req.id)?;
    let main = &people.main().pool;
    let (name, key) = (sealed(&req.encrypted_name_b64, "encrypted_name_b64")?, sealed(&req.sealed_key_b64, "sealed_key_b64")?);
    let member = sealed(&req.encrypted_member_b64, "encrypted_member_b64")?;
    let owners_name = sealed(&req.owners_name_b64, "owners_name_b64")?;
    let member_key = sealed(&req.member_key_b64, "member_key_b64")?;
    let guests = guests(&req.guests_b64)?;
    let keystore = serde_json::to_vec(&req.keystore).map_err(|err| AppError::BadRequest(err.to_string()))?;
    let has: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM people WHERE owner = $1 AND removed_at IS NULL")
        .bind(who.drive)
        .fetch_one(main)
        .await?;
    if has >= MOST_FOLDERS {
        return Err(AppError::Conflict(format!("you have {MOST_FOLDERS} shared folders already, which is the most there can be")));
    }
    // While one copy after the other is replaced, one from before version 2 would take what is meant for the folder for
    // something in the own drive.
    let is_mixed: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM server_copies WHERE version ~ '^v?[01][.]' AND seen_at > NOW() - INTERVAL '1 minute')",
    )
    .fetch_one(main)
    .await?;
    if is_mixed {
        return Err(AppError::ServiceUnavailable("the server is just being updated; try again in a few minutes".to_string()));
    }
    // Not joined yet, so nobody sees it until it is ready.
    let added = sqlx::query(
        "INSERT INTO people (id, encrypted_label, owner, folder_guests) VALUES ($1, $2, $3, $4) ON CONFLICT (id) DO NOTHING",
    )
    .bind(req.id)
    .bind(name)
    .bind(who.drive)
    .bind(guests)
    .execute(main)
    .await?;
    if added.rows_affected() == 0 {
        return Err(AppError::Conflict("this folder is there already".to_string()));
    }
    let made = async {
        create_schema(main, req.id).await?;
        let home = people.make_home(req.id).await?;
        let request = Request::put("/api/v1/keystore/default")
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::AUTHORIZATION, format!("Bearer {}", home.state.api_token))
            .body(axum::body::Body::from(keystore))
            .expect("a request like any other");
        let answer = ask(home.router.clone(), request).await;
        if !answer.status().is_success() {
            return Err(AppError::BadRequest("the keys of the new folder are not complete".to_string()));
        }
        let own = people.drive(who.drive).await?.ok_or(AppError::Unauthorized)?;
        history::keep_as_long_as(&own.pool, &home.state.pool).await?;
        let mut tx = main.begin().await?;
        sqlx::query(
            r#"
            INSERT INTO folder_members (folder, person, role, sealed_key, encrypted_name, member_key, owners_copy, owners_name)
            VALUES ($1, $2, 'owner', $3, $4, $5, $5, $6)
            "#,
        )
        .bind(req.id)
        .bind(who.drive)
        .bind(key)
        .bind(member)
        .bind(member_key)
        .bind(owners_name)
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE people SET joined_at = NOW() WHERE id = $1 AND removed_at IS NULL AND NOT $2")
            .bind(req.id)
            .bind(req.from_existing)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        people.keep(req.id, home);
        Ok(())
    };
    if let Err(err) = made.await {
        people.remove(req.id).await?;
        return Err(err);
    }
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
struct NewName {
    encrypted_name_b64: String,
    /// The one it is sealed with.
    key: i64,
}

/// `PUT /api/v1/shared-folders/{id}`: another name, for everybody.
async fn rename(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<NewName>,
) -> Result<StatusCode, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    let done = sqlx::query("UPDATE people SET encrypted_label = $2 WHERE id = $1 AND owner IS NOT NULL AND folder_key = $3")
        .bind(id)
        .bind(sealed(&req.encrypted_name_b64, "encrypted_name_b64")?)
        .bind(req.key)
        .execute(&people.main().pool)
        .await?;
    if done.rows_affected() == 0 {
        return Err(has_new_key());
    }
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/shared-folders/{id}`: with everything in it, for everybody.
async fn remove(State(people): State<People>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<StatusCode, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    people.remove(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct SealedAgain {
    member_key_b64: String,
}

/// `PUT /api/v1/shared-folders/{id}/key`: after a member's own keys were replaced.
async fn seal_again(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<SealedAgain>,
) -> Result<StatusCode, AppError> {
    let (who, ..) = require(&people, &headers, id, Role::Viewer).await?;
    sqlx::query("UPDATE folder_members SET member_key = $3 WHERE folder = $1 AND person = $2")
        .bind(id)
        .bind(who.drive)
        .bind(sealed(&req.member_key_b64, "member_key_b64")?)
        .execute(&people.main().pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

fn as_b64<S: serde::Serializer>(bytes: &[u8], to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(&B64.encode(bytes))
}

fn in_millis<S: serde::Serializer>(at: &DateTime<Utc>, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_i64(at.timestamp_millis())
}

#[derive(Serialize, FromRow)]
struct KeptMember {
    id: Uuid,
    role: Role,
    #[serde(serialize_with = "in_millis")]
    joined_at: DateTime<Utc>,
    #[serde(serialize_with = "as_b64", rename = "owners_copy_b64")]
    owners_copy: Vec<u8>,
    #[serde(serialize_with = "as_b64", rename = "owners_name_b64")]
    owners_name: Vec<u8>,
}

#[derive(Serialize, FromRow)]
struct KeptInvite {
    id: Uuid,
    role: Role,
    #[serde(serialize_with = "in_millis")]
    expires_at: DateTime<Utc>,
    #[serde(serialize_with = "as_b64", rename = "owners_copy_b64")]
    owners_copy: Vec<u8>,
}

#[derive(Serialize)]
struct KeptKeys {
    key: i64,
    /// How many times the list of guests was changed.
    list: i64,
    guests_b64: String,
    members: Vec<KeptMember>,
    invites: Vec<KeptInvite>,
}

/// `GET /api/v1/shared-folders/{id}/keys`: who is in the folder and who may come in, as only the owner sees it, and
/// what the owner needs to give everybody a new key.
async fn keys(State(people): State<People>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<Json<KeptKeys>, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    // All from one moment.
    let mut tx = people.main().pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY").execute(&mut *tx).await?;
    let (key, list, guests): (i64, i64, Vec<u8>) =
        sqlx::query_as("SELECT folder_key, folder_list, folder_guests FROM people WHERE id = $1")
            .bind(id)
            .fetch_one(&mut *tx)
            .await?;
    let members = sqlx::query_as(
        "SELECT person AS id, role, joined_at, owners_copy, owners_name FROM folder_members WHERE folder = $1 ORDER BY joined_at, person",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    let invites = sqlx::query_as(
        "SELECT id, role, expires_at, owners_copy FROM folder_invites WHERE folder = $1 AND expires_at > NOW() ORDER BY expires_at, id",
    )
    .bind(id)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(KeptKeys { key, list, guests_b64: B64.encode(guests), members, invites }))
}

/// `POST /api/v1/shared-folders/{id}/hold`: for a few minutes nobody stores anything in the folder, as the owner's app
/// needs it to stay as it is while it makes a new key. Otherwise somebody who adds files all the time could not be
/// taken out.
async fn hold(State(people): State<People>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<StatusCode, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    sqlx::query("UPDATE people SET folder_held_until = NOW() + make_interval(secs => $2) WHERE id = $1")
        .bind(id)
        .bind(f64::from(HELD_FOR_SECS))
        .execute(&people.main().pool)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `DELETE /api/v1/shared-folders/{id}/hold`: it did not work out. With a new key, this happens by itself.
async fn let_go(State(people): State<People>, Path(id): Path<Uuid>, headers: HeaderMap) -> Result<StatusCode, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    sqlx::query("UPDATE people SET folder_held_until = NULL WHERE id = $1").bind(id).execute(&people.main().pool).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewKeyFor {
    id: Uuid,
    sealed_key_b64: String,
    owners_copy_b64: String,
    /// Empty for an invitation.
    #[serde(default)]
    encrypted_name_b64: String,
}

#[derive(Deserialize)]
struct NewKey {
    /// The one that is replaced.
    key: i64,
    /// The list of guests that the owner's app started from.
    list: i64,
    /// The last change in the folder that the list with the older keys knows of.
    seen_change: i64,
    keystore: KeyStoreDto,
    encrypted_name_b64: String,
    members: Vec<NewKeyFor>,
    invites: Vec<NewKeyFor>,
    /// The members and the invitations that end with this.
    out: Vec<Uuid>,
    guests_b64: String,
}

fn changed() -> AppError {
    AppError::Conflict("something in this folder was changed at the same moment; try again".to_string())
}

/// `POST /api/v1/shared-folders/{id}/keys`: another key for the folder and all that is stored in it from now on, for
/// everybody who stays. Whoever is taken out goes in the same step. 409 if anything changed since the owner's app
/// looked.
async fn replace_key(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<NewKey>,
) -> Result<StatusCode, AppError> {
    let (who, ..) = require(&people, &headers, id, Role::Owner).await?;
    let (home, _) = people.home(id).await?.ok_or_else(not_there)?;
    // In the owner's own drive. Otherwise somebody who fills the folder with details could not be taken out.
    let own = people.drive(who.drive).await?.ok_or(AppError::Unauthorized)?;
    let details = req.keystore.wrapped_older_keys_b64.as_ref().map_or(0, String::len);
    own.blobs.room().take_details(&own.pool, details).await?;

    let optional = |text: &Option<String>, field| decode_b64(text.as_deref().unwrap_or_default(), field);
    let salt = decode_b64(&req.keystore.salt_b64, "salt_b64")?;
    let master = decode_b64(&req.keystore.wrapped_master_key_b64, "wrapped_master_key_b64")?;
    let public = optional(&req.keystore.pq_public_key_b64, "pq_public_key_b64")?;
    let secret = optional(&req.keystore.wrapped_pq_secret_key_b64, "wrapped_pq_secret_key_b64")?;
    let older = optional(&req.keystore.wrapped_older_keys_b64, "wrapped_older_keys_b64")?;
    if salt.len() != 16 || [&master, &public, &secret, &older].iter().any(|part| part.is_empty()) {
        return Err(AppError::BadRequest("the new keys are incomplete".to_string()));
    }
    let guests = guests(&req.guests_b64)?;

    // On a connection for the folder. The tables of everybody are named in full.
    let mut tx = home.state.pool.begin().await?;
    // Nobody joins, leaves or is invited until this is done.
    let now: Option<(i64, i64)> = sqlx::query_as(
        "SELECT folder_key, folder_list FROM public.people WHERE id = $1 AND removed_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await?;
    let (key, list) = now.ok_or_else(not_there)?;
    if key != req.key {
        return Err(has_new_key());
    }
    if list != req.list {
        return Err(changed());
    }
    for gone in [
        "DELETE FROM public.folder_members WHERE folder = $1 AND person = ANY($2) AND role <> 'owner'",
        "DELETE FROM public.folder_invites WHERE folder = $1 AND id = ANY($2)",
    ] {
        sqlx::query(gone).bind(id).bind(&req.out).execute(&mut *tx).await?;
    }
    let ids = |rows: &[NewKeyFor]| rows.iter().map(|row| row.id).collect::<BTreeSet<_>>();
    let members: Vec<Uuid> = sqlx::query_scalar("SELECT person FROM public.folder_members WHERE folder = $1")
        .bind(id)
        .fetch_all(&mut *tx)
        .await?;
    let invites: Vec<Uuid> =
        sqlx::query_scalar("SELECT id FROM public.folder_invites WHERE folder = $1 AND expires_at > NOW()")
            .bind(id)
            .fetch_all(&mut *tx)
            .await?;
    // Whoever is left out could not open the folder any more. An invitation that just ran out does not matter.
    if ids(&req.members) != members.into_iter().collect() || !ids(&req.invites).is_superset(&invites.into_iter().collect()) {
        return Err(changed());
    }
    // An item that is missing from the list with the older keys could never be opened again.
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(GC_LOCK_KEY).execute(&mut *tx).await?;
    history::lock_events(&mut tx).await?;
    if history::latest_change(&mut *tx).await? != req.seen_change {
        return Err(changed());
    }

    // The replaced ones are kept, as everywhere. They open nothing that whoever was taken out could not open before.
    sqlx::query(
        r#"
        INSERT INTO key_store_archive
            (keystore_id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, wrapped_older_keys)
        SELECT id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key, wrapped_older_keys
        FROM key_store WHERE id = 'default'
        "#,
    )
    .execute(&mut *tx)
    .await?;
    let stored = sqlx::query(
        r#"
        UPDATE key_store SET cipher_suite = $1, salt = $2, wrapped_master_key = $3, pq_public_key = $4,
            wrapped_pq_secret_key = $5, wrapped_older_keys = $6, updated_at = NOW()
        WHERE id = 'default'
        "#,
    )
    .bind(&req.keystore.cipher_suite)
    .bind(salt)
    .bind(master)
    .bind(public)
    .bind(secret)
    .bind(older)
    .execute(&mut *tx)
    .await?;
    if stored.rows_affected() != 1 {
        return Err(AppError::NotFound("this folder has no keys".to_string()));
    }
    for member in &req.members {
        sqlx::query(
            r#"
            UPDATE public.folder_members SET sealed_key = $3, owners_copy = $4, encrypted_name = $5
            WHERE folder = $1 AND person = $2
            "#,
        )
        .bind(id)
        .bind(member.id)
        .bind(sealed(&member.sealed_key_b64, "sealed_key_b64")?)
        .bind(sealed(&member.owners_copy_b64, "owners_copy_b64")?)
        .bind(sealed(&member.encrypted_name_b64, "encrypted_name_b64")?)
        .execute(&mut *tx)
        .await?;
    }
    for invite in &req.invites {
        sqlx::query("UPDATE public.folder_invites SET sealed_key = $3, owners_copy = $4 WHERE folder = $1 AND id = $2")
            .bind(id)
            .bind(invite.id)
            .bind(sealed(&invite.sealed_key_b64, "sealed_key_b64")?)
            .bind(sealed(&invite.owners_copy_b64, "owners_copy_b64")?)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        r#"
        UPDATE public.people
        SET folder_key = folder_key + 1, encrypted_label = $2, folder_guests = $3, folder_list = folder_list + 1,
            folder_held_until = NULL
        WHERE id = $1
        "#,
    )
    .bind(id)
    .bind(sealed(&req.encrypted_name_b64, "encrypted_name_b64")?)
    .bind(guests)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    // So that the apps of the others ask again and hear of it, and whoever was taken out hears nothing more.
    people.wake(id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize)]
struct Member {
    /// Says nothing about who it is outside of this list.
    id: Uuid,
    role: Role,
    encrypted_name_b64: String,
    /// Unix time in milliseconds.
    joined_at: i64,
    is_me: bool,
}

/// `GET /api/v1/shared-folders/{id}/members`: every member sees the others.
async fn members(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Json<Vec<Member>>, AppError> {
    let (who, ..) = require(&people, &headers, id, Role::Viewer).await?;
    let rows: Vec<(Uuid, Role, Vec<u8>, DateTime<Utc>)> = sqlx::query_as(
        "SELECT person, role, encrypted_name, joined_at FROM folder_members WHERE folder = $1 ORDER BY joined_at, person",
    )
    .bind(id)
    .fetch_all(&people.main().pool)
    .await?;
    let member = |(person, role, name, at): (Uuid, Role, Vec<u8>, DateTime<Utc>)| Member {
        id: person,
        role,
        encrypted_name_b64: B64.encode(name),
        joined_at: at.timestamp_millis(),
        is_me: person == who.drive,
    };
    Ok(Json(rows.into_iter().map(member).collect()))
}

#[derive(Deserialize)]
struct NewRole {
    role: Role,
}

/// `PUT /api/v1/shared-folders/{id}/members/{person}`. There is one owner, and that does not change.
async fn change_member(
    State(people): State<People>,
    Path((id, person)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
    Json(req): Json<NewRole>,
) -> Result<StatusCode, AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    if req.role == Role::Owner {
        return Err(AppError::BadRequest("a folder has one owner".to_string()));
    }
    let done = sqlx::query("UPDATE folder_members SET role = $3 WHERE folder = $1 AND person = $2 AND role <> 'owner'")
        .bind(id)
        .bind(person)
        .bind(req.role)
        .execute(&people.main().pool)
        .await?;
    if done.rows_affected() == 0 { Err(AppError::NotFound("nobody like that is in this folder".to_string())) } else { Ok(StatusCode::NO_CONTENT) }
}

/// `DELETE /api/v1/shared-folders/{id}/members/{person}`: a member leaves. Nobody can take out somebody else like this:
/// that comes with a new key, see [`replace_key`].
async fn leave(
    State(people): State<People>,
    Path((id, person)): Path<(Uuid, Uuid)>,
    headers: HeaderMap,
) -> Result<StatusCode, AppError> {
    let (who, role, _) = require(&people, &headers, id, Role::Viewer).await?;
    if person != who.drive {
        return Err(AppError::Forbidden("only they can leave, or the owner gives the folder a new key without them".to_string()));
    }
    if role == Role::Owner {
        return Err(AppError::Conflict("the owner cannot leave the folder, only delete it".to_string()));
    }
    let mut tx = people.main().pool.begin().await?;
    // First, as [`replace_key`] does.
    sqlx::query("SELECT 1 FROM people WHERE id = $1 FOR UPDATE").bind(id).execute(&mut *tx).await?;
    sqlx::query("DELETE FROM folder_members WHERE folder = $1 AND person = $2")
        .bind(id)
        .bind(person)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    // Whoever waits for changes in it hears nothing more.
    people.wake(id);
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct NewInvite {
    id: Uuid,
    role: Role,
    /// What the link proves itself with.
    proof: String,
    owners_copy_b64: String,
    sealed_key_b64: String,
    /// The one that is sealed in it.
    key: i64,
    /// The owner's list with this one on it, and the one that the app started from.
    guests_b64: String,
    list: i64,
}

#[derive(Serialize)]
struct Invite {
    id: Uuid,
    role: Role,
    /// Unix time in milliseconds.
    expires_at: i64,
}

/// `POST /api/v1/shared-folders/{id}/invites`
async fn invite(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<NewInvite>,
) -> Result<(StatusCode, Json<Invite>), AppError> {
    require(&people, &headers, id, Role::Owner).await?;
    if req.role == Role::Owner || req.proof.len() < 32 || req.proof.len() > 128 {
        return Err(AppError::BadRequest("this is not an invitation".to_string()));
    }
    let guests = guests(&req.guests_b64)?;
    let mut tx = people.main().pool.begin().await?;
    let now: Option<(i64, i64)> = sqlx::query_as("SELECT folder_key, folder_list FROM people WHERE id = $1 FOR UPDATE")
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?;
    let (key, list) = now.ok_or_else(not_there)?;
    if key != req.key {
        return Err(has_new_key());
    }
    if list != req.list {
        return Err(changed());
    }
    sqlx::query("UPDATE people SET folder_guests = $2, folder_list = folder_list + 1 WHERE id = $1")
        .bind(id)
        .bind(guests)
        .execute(&mut *tx)
        .await?;
    let (members, open): (i64, i64) = sqlx::query_as(
        r#"
        SELECT (SELECT COUNT(*) FROM folder_members WHERE folder = $1),
               (SELECT COUNT(*) FROM folder_invites WHERE folder = $1 AND expires_at > NOW())
        "#,
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?;
    if members >= MOST_MEMBERS || open >= MOST_INVITES {
        return Err(AppError::BadRequest("this folder has as many members or invitations as there can be".to_string()));
    }
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        INSERT INTO folder_invites (id, folder, role, proof, sealed_key, expires_at, owners_copy)
        VALUES ($1, $2, $3, $4, $5, NOW() + make_interval(days => $6), $7) ON CONFLICT DO NOTHING RETURNING expires_at
        "#,
    )
    .bind(req.id)
    .bind(id)
    .bind(req.role)
    .bind(hash_session_token(&req.proof).as_slice())
    .bind(sealed(&req.sealed_key_b64, "sealed_key_b64")?)
    .bind(INVITE_DAYS)
    .bind(sealed(&req.owners_copy_b64, "owners_copy_b64")?)
    .fetch_optional(&mut *tx)
    .await?
    .ok_or_else(|| AppError::BadRequest("this invitation is there already".to_string()))?;
    tx.commit().await?;
    Ok((StatusCode::CREATED, Json(Invite { id: req.id, role: req.role, expires_at: expires_at.timestamp_millis() })))
}


#[derive(Deserialize)]
struct WithLink {
    invite: Uuid,
    proof: String,
}

#[derive(Serialize)]
struct Offered {
    folder: Uuid,
    role: Role,
    encrypted_name_b64: String,
    sealed_key_b64: String,
    key: i64,
}

fn used_up() -> AppError {
    AppError::NotFound("this invitation was used already, or it ran out; ask for a new one".to_string())
}

/// `POST /api/v1/shared-folders/join/look`: what the link is for, before anybody says yes to it.
async fn look(
    State(people): State<People>,
    headers: HeaderMap,
    Json(req): Json<WithLink>,
) -> Result<Json<Offered>, AppError> {
    people.who(&headers).await?;
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        role: Role,
        encrypted_label: Vec<u8>,
        sealed_key: Vec<u8>,
        folder_key: i64,
    }
    let found: Option<Row> = sqlx::query_as(
        r#"
        SELECT p.id, i.role, p.encrypted_label, i.sealed_key, p.folder_key FROM folder_invites i JOIN people p ON p.id = i.folder
        WHERE i.id = $1 AND i.proof = $2 AND i.expires_at > NOW() AND p.removed_at IS NULL
        "#,
    )
    .bind(req.invite)
    .bind(hash_session_token(&req.proof).as_slice())
    .fetch_optional(&people.main().pool)
    .await?;
    let row = found.ok_or_else(used_up)?;
    Ok(Json(Offered {
        folder: row.id,
        role: row.role,
        encrypted_name_b64: B64.encode(row.encrypted_label),
        sealed_key_b64: B64.encode(row.sealed_key),
        key: row.folder_key,
    }))
}

#[derive(Deserialize)]
struct Join {
    invite: Uuid,
    proof: String,
    member_key_b64: String,
    /// Their name for the other members, and for the owner.
    encrypted_member_b64: String,
    owners_name_b64: String,
    /// The one that their name is sealed with.
    key: i64,
}

#[derive(FromRow)]
struct Used {
    folder: Uuid,
    role: Role,
    sealed_key: Vec<u8>,
    owners_copy: Vec<u8>,
}

/// `POST /api/v1/shared-folders/join`: uses the invitation up.
async fn join(
    State(people): State<People>,
    headers: HeaderMap,
    Json(req): Json<Join>,
) -> Result<StatusCode, AppError> {
    let who = people.who(&headers).await?;
    let mut tx = people.main().pool.begin().await?;
    // First, as [`replace_key`] does. So the key that is in the invitation is the newest one.
    let key: Option<i64> = sqlx::query_scalar(
        r#"
        SELECT folder_key FROM people
        WHERE id = (SELECT folder FROM folder_invites WHERE id = $1 AND proof = $2) FOR UPDATE
        "#,
    )
    .bind(req.invite)
    .bind(hash_session_token(&req.proof).as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    if key.ok_or_else(used_up)? != req.key {
        return Err(has_new_key());
    }
    let invite: Option<Used> = sqlx::query_as(
        r#"
        DELETE FROM folder_invites i USING people p
        WHERE i.id = $1 AND i.proof = $2 AND i.expires_at > NOW() AND p.id = i.folder AND p.removed_at IS NULL
        RETURNING i.folder, i.role, i.sealed_key, i.owners_copy
        "#,
    )
    .bind(req.invite)
    .bind(hash_session_token(&req.proof).as_slice())
    .fetch_optional(&mut *tx)
    .await?;
    let Used { folder, role, sealed_key, owners_copy } = invite.ok_or_else(used_up)?;
    let added = sqlx::query(
        r#"
        INSERT INTO folder_members (folder, person, role, sealed_key, encrypted_name, member_key, owners_copy, owners_name)
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8)
        ON CONFLICT DO NOTHING
        "#,
    )
    .bind(folder)
    .bind(who.drive)
    .bind(role)
    .bind(sealed_key)
    .bind(sealed(&req.encrypted_member_b64, "encrypted_member_b64")?)
    .bind(sealed(&req.member_key_b64, "member_key_b64")?)
    .bind(owners_copy)
    .bind(sealed(&req.owners_name_b64, "owners_name_b64")?)
    .execute(&mut *tx)
    .await?;
    if added.rows_affected() == 0 {
        // The invitation stays, for whoever it was meant for.
        return Err(AppError::Conflict("you are in this folder already".to_string()));
    }
    tx.commit().await?;
    Ok(StatusCode::CREATED)
}

/// Folders whose making broke off, and invitations that ran out.
pub(crate) async fn tidy(main: &Tables) -> Result<(), sqlx::Error> {
    sqlx::query(
        r#"
        UPDATE people SET removed_at = NOW()
        WHERE owner IS NOT NULL AND joined_at IS NULL AND removed_at IS NULL AND created_at < NOW() - INTERVAL '1 hour'
        "#,
    )
    .execute(main)
    .await?;
    sqlx::query("DELETE FROM folder_invites WHERE expires_at < NOW()").execute(main).await.map(drop)
}

/// Takes somebody out of all folders of others.
pub(crate) async fn leave_all(people: &People, person: Uuid) -> Result<(), sqlx::Error> {
    let mut tx = people.main().pool.begin().await?;
    // First, as [`replace_key`] does, and in one order.
    sqlx::query("SELECT 1 FROM people WHERE id IN (SELECT folder FROM folder_members WHERE person = $1) ORDER BY id FOR UPDATE")
        .bind(person)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM folder_members WHERE person = $1").bind(person).execute(&mut *tx).await?;
    tx.commit().await
}

/// Those that go when their owner does.
pub(crate) async fn owned_by(people: &People, person: Uuid) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar("SELECT id FROM people WHERE owner = $1 AND removed_at IS NULL")
        .bind(person)
        .fetch_all(&people.main().pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_sealed_with_the_folders_key_needs_the_newest() {
        let needs = |method: Method, path: &str| needs_key(&method, &format!("/api/v1/{path}"));
        for path in ["nodes", "nodes/x", "nodes/x/versions/2", "trash", "versions", "sync/changes", "sync/wait", "keystore/default", "activity"] {
            assert!(needs(Method::GET, path), "{path}");
        }
        assert!(needs(Method::POST, "nodes"));
        for (method, path) in [(Method::PUT, "blobs/x"), (Method::GET, "blobs/x"), (Method::DELETE, "nodes/x"), (Method::POST, "nodes/whole"), (Method::POST, "trash/x/restore"), (Method::GET, "usage"), (Method::POST, "photo-previews")] {
            assert!(!needs(method, path), "{path}");
        }
    }

    #[test]
    fn each_request_needs_the_right_role_and_unknown_ones_are_refused() {
        let of = |method: Method, path: &str| needed(&method, &format!("/api/v1/{path}"));
        for path in ["nodes", "nodes/x", "nodes/x/versions", "blobs/x", "trash", "sync/changes", "sync/wait", "usage", "keystore/default", "versions", "photo-previews"] {
            assert_eq!(of(Method::GET, path), Some(Role::Viewer), "{path}");
        }
        assert_eq!(of(Method::HEAD, "blobs/x"), Some(Role::Viewer));
        assert_eq!(of(Method::POST, "nodes/whole"), Some(Role::Viewer));
        for (method, path) in [(Method::POST, "nodes"), (Method::DELETE, "nodes/x"), (Method::PUT, "blobs/x"), (Method::POST, "trash/x/restore"), (Method::PUT, "photo-previews/x")] {
            assert_eq!(of(method, path), Some(Role::Editor), "{path}");
        }
        for (method, path) in [(Method::DELETE, "trash"), (Method::DELETE, "trash/x"), (Method::PUT, "retention")] {
            assert_eq!(of(method, path), Some(Role::Owner), "{path}");
        }
        for (method, path) in [
            (Method::PUT, "keystore/default"), (Method::POST, "auth/new-keys"), (Method::GET, "auth/two-step"),
            (Method::GET, "devices"), (Method::POST, "shares"), (Method::GET, "requests"), (Method::GET, "people"),
            (Method::GET, "server"), (Method::GET, "photo-search/packs"), (Method::GET, "shared-folders"),
            (Method::POST, "device-links/offer"), (Method::GET, "something-new"), (Method::GET, ""),
        ] {
            assert_eq!(of(method, path), None, "{path}");
        }
        assert_eq!(needed(&Method::GET, "/healthz"), None);
        assert_eq!(needed(&Method::GET, "/s/x"), None);
    }
}
