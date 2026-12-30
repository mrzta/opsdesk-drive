//! Everybody whom the admin lets in.
//!
//! Each person has a drive that works like a server of its own: a PostgreSQL schema with all tables,
//! sign-ins included, a folder for the encrypted files, and a [`Router`] that knows nothing but these
//! two. This module is the door in front of them. It finds out whose a request is and passes it on, so
//! no request can reach somebody else's drive, whatever the code behind the door forgets to check.
//!
//! The admin's drive is the one that was there before anybody else came: the schema `public`.

use std::{
    collections::HashMap,
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
        Arc, RwLock,
    },
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body, HttpBody},
    extract::{Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{postgres::PgPoolOptions, FromRow, PgConnection, PgPool};
use tokio::{
    sync::{watch, Mutex, Semaphore},
    task::JoinHandle,
};
use tower::ServiceExt;
use tower_http::timeout::RequestBodyTimeoutLayer;
use uuid::Uuid;

use crate::{
    admin_login::random_password,
    backup::last_backup_of_everybody,
    dto::{AdminLoginRequest, RegisterRequest},
    error::AppError,
    gc, mail,
    limits::{limit_at_once, limit_requests, limit_sign_in, RequestLimiter, SignInLimiter},
    live::Live,
    recovery::user_with_password,
    routes::{
        at_most, build_router_with, fill_random, protect_response, require_api_token,
        validate_account_id, Access, AppState, BODY_STALL, MAX_AT_ONCE, MAX_JSON_BODY_BYTES,
        MAX_PUBLIC_AT_ONCE, SESSION_TOKEN_PREFIX,
    },
    run_migrations,
    storage::run_blocking,
    two_step::CHALLENGE_PREFIX,
    usage::{disk, VERSION},
    warnings, BlobStore,
};

const SCHEMA: &str = "person_";
const INVITE_CONTEXT: &str = "opsdesk-drive 2026-12-29 invitation v1";
/// How long somebody has to join.
const INVITE_DAYS: i32 = 7;
/// Per drive in use. PostgreSQL allows a hundred by default.
const CONNECTIONS: u32 = 4;
const MAX_LABEL_BYTES: usize = 4096;
const SAVE_COUNTS_EVERY: Duration = Duration::from_secs(5 * 60);
const DAYS_SHOWN: i32 = 30;
const PAUSED: &str = "the admin of this server has paused your account";
const DELETE_ACCOUNT: &str = "/api/v1/auth/delete-account";

/// The sign-in requests that say whose they are only in their body.
const NAMED_IN_BODY: [&str; 5] = [
    "/api/v1/auth/challenge",
    "/api/v1/auth/login",
    "/api/v1/auth/recovery/start",
    "/api/v1/auth/recovery/finish",
    "/api/v1/auth/two-step/verify",
];
const JOINING: [&str; 2] = ["/api/v1/auth/register", "/api/v1/auth/admin-login"];

fn schema(id: Uuid) -> String {
    format!("{SCHEMA}{}", id.simple())
}

/// The data folder of somebody's drive.
pub(crate) fn folder(data_dir: &FsPath, id: Uuid) -> PathBuf {
    data_dir.join("people").join(id.simple().to_string())
}

/// Connections that see the tables of one drive and no others.
pub(crate) fn pool(main: &PgPool, id: Uuid) -> PgPool {
    let options = (*main.connect_options()).clone().options([("search_path", schema(id))]);
    PgPoolOptions::new()
        .max_connections(CONNECTIONS)
        .idle_timeout(Duration::from_secs(5 * 60))
        .connect_lazy_with(options)
}

pub(crate) async fn create_schema(main: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    run_sql(main, format!("CREATE SCHEMA {}", schema(id))).await
}

async fn drop_schema(main: &PgPool, id: Uuid) -> Result<(), sqlx::Error> {
    run_sql(main, format!("DROP SCHEMA IF EXISTS {} CASCADE", schema(id))).await
}

/// Only for statements made here from an id, which has nothing but digits and letters.
async fn run_sql(pool: &PgPool, statement: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement)).execute(pool).await.map(drop)
}

/// Everybody who has joined.
pub(crate) async fn joined(main: &PgPool) -> Result<Vec<Uuid>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT id FROM people WHERE joined_at IS NOT NULL AND removed_at IS NULL ORDER BY joined_at",
    )
    .fetch_all(main)
    .await
}

/// Says in a token whose drive it is for. Empty in the admin's.
pub(crate) async fn token_part(conn: &mut PgConnection) -> Result<String, sqlx::Error> {
    let schema: Option<String> =
        sqlx::query_scalar("SELECT current_schema()::text").fetch_one(conn).await?;
    Ok(schema
        .as_deref()
        .and_then(|name| name.strip_prefix(SCHEMA))
        .map(|id| format!("{id}_"))
        .unwrap_or_default())
}

/// It only decides who checks the token, not whether it is right.
fn person_in_token(token: &str) -> Option<Uuid> {
    let rest = token
        .strip_prefix(CHALLENGE_PREFIX)
        .or_else(|| token.strip_prefix(SESSION_TOKEN_PREFIX))?;
    let (id, _) = rest.split_once('_')?;
    (id.len() == 32).then(|| Uuid::try_parse(id).ok()).flatten()
}

fn bearer(headers: &HeaderMap) -> Option<&str> {
    headers.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")
}

/// The id of a share link or a file request in a path that needs no sign-in.
fn link_in_path(path: &str) -> Option<Uuid> {
    let rest = ["/s/", "/r/", "/api/v1/share/", "/api/v1/request/"]
        .iter()
        .find_map(|start| path.strip_prefix(start))?;
    Uuid::try_parse(rest.split('/').next()?).ok()
}

/// How it is typed does not matter, as for the admin's first password.
fn invite_hash(code: &str) -> [u8; 32] {
    let typed: Vec<u8> = code
        .bytes()
        .filter(u8::is_ascii_alphanumeric)
        .map(|letter| letter.to_ascii_uppercase())
        .collect();
    blake3::derive_key(INVITE_CONTEXT, &typed)
}

/// What the server did since the last time it was written down.
#[derive(Default)]
struct Counts {
    requests: AtomicU64,
    uploaded: AtomicU64,
    downloaded: AtomicU64,
    failed_sign_ins: AtomicU64,
}

/// A drive that is ready.
#[derive(Clone)]
struct Home {
    state: AppState,
    router: Router,
    live: Live,
    paused: Arc<AtomicBool>,
}

struct Inner {
    /// The admin's drive.
    main: AppState,
    main_router: Router,
    limiter: SignInLimiter,
    data_dir: PathBuf,
    max_blob_bytes: u64,
    homes: RwLock<HashMap<Uuid, Home>>,
    /// One at a time joins or leaves.
    changing: Mutex<()>,
    bodies: Semaphore,
    /// For what is looked up here before anybody has signed in.
    links: RequestLimiter,
    names: RequestLimiter,
    counts: Counts,
    started: Instant,
}

/// The server with the drives of everybody.
#[derive(Clone)]
pub struct People(Arc<Inner>);

/// Looks through all files, which can take minutes and must not keep anybody waiting.
fn measure_soon(state: &AppState) {
    let state = state.clone();
    tokio::spawn(async move { measure(&state).await });
}

async fn measure(state: &AppState) {
    if let Err(err) = state.blobs.measure().await {
        tracing::error!(error = %err, "the stored files could not be measured");
    }
    match details_in_database(&state.pool).await {
        Ok(size) => state.blobs.room().set_details(size.unsigned_abs()),
        Err(err) => tracing::error!(error = %err, "the database of a drive could not be measured"),
    }
}

/// Bytes of everything somebody can add to the tables of their drive as often as they like.
async fn details_in_database(pool: &PgPool) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar(
        r#"
        SELECT COALESCE(SUM(size), 0)::BIGINT FROM (
            SELECT SUM(OCTET_LENGTH(encrypted_meta) + 200) AS size FROM nodes
            UNION ALL SELECT SUM(OCTET_LENGTH(encrypted_meta) + 200) FROM node_versions
            UNION ALL SELECT SUM(OCTET_LENGTH(encrypted_payload) + 200) FROM shares
            UNION ALL SELECT SUM(OCTET_LENGTH(encrypted_page) + 200) FROM share_pages
            UNION ALL SELECT SUM(OCTET_LENGTH(encrypted_meta) + 200) FROM file_request_uploads
            UNION ALL SELECT SUM(OCTET_LENGTH(wrapped_master_key)
                + COALESCE(OCTET_LENGTH(wrapped_older_keys), 0) + 5000) FROM key_store_archive
        ) AS sizes
        "#,
    )
    .fetch_one(pool)
    .await
}

/// Refuses what would fill the database of everybody. What goes into files counts where it is stored.
fn take_details(home: &Home, req: &Request) -> Result<(), AppError> {
    const FILES: [&str; 3] = ["/api/v1/blobs/", "/api/v1/photo-", "/api/v1/request/"];
    let path = req.uri().path();
    let into_files = FILES.iter().any(|files| path.starts_with(files)) && !path.ends_with("/uploads");
    if into_files || [Method::GET, Method::HEAD, Method::DELETE].contains(req.method()) {
        return Ok(());
    }
    // One that does not say how long it is counts as the longest there can be.
    let size = req.body().size_hint().exact().map_or(MAX_JSON_BODY_BYTES, |size| size as usize);
    Ok(home.state.blobs.room().take_details(size)?)
}

impl People {
    /// Opens the drives of everybody who has joined. `data_dir` is where `main` keeps its files too.
    pub async fn open(
        main: AppState,
        access: Access,
        data_dir: impl Into<PathBuf>,
        max_blob_bytes: u64,
    ) -> Result<Self, sqlx::Error> {
        let people = Self(Arc::new(Inner {
            main_router: build_router_with(main.clone(), access.clone()),
            main,
            // As much as behind the door.
            links: RequestLimiter::new(access.limiter.clone(), 2000, 100),
            names: RequestLimiter::new(access.limiter.clone(), 120, 2),
            limiter: access.limiter,
            data_dir: data_dir.into(),
            max_blob_bytes,
            homes: RwLock::default(),
            changing: Mutex::default(),
            bodies: Semaphore::new(MAX_PUBLIC_AT_ONCE),
            counts: Counts::default(),
            started: Instant::now(),
        }));
        let inner = &people.0;
        for id in sqlx::query_scalar("SELECT id FROM people WHERE removed_at IS NOT NULL")
            .fetch_all(&inner.main.pool)
            .await?
        {
            people.finish_removing(id).await;
        }
        for id in joined(&inner.main.pool).await? {
            // One that cannot be opened must not keep everybody else out.
            if let Err(err) = people.open_home(id).await {
                tracing::error!(error = %err, person = %id, "a drive could not be opened");
            }
        }
        measure_soon(&inner.main);
        Ok(people)
    }

    fn home(&self, id: Uuid) -> Option<Home> {
        self.0.homes.read().unwrap().get(&id).cloned()
    }

    fn homes(&self) -> Vec<(Uuid, Home)> {
        self.0.homes.read().unwrap().iter().map(|(id, home)| (*id, home.clone())).collect()
    }

    /// Tell everybody who waits for changes that the server stops.
    pub fn stop(&self) {
        for (_, home) in self.homes() {
            home.live.stop();
        }
    }

    async fn open_home(&self, id: Uuid) -> Result<Home, AppError> {
        let inner = &self.0;
        let (limit, paused): (Option<i64>, bool) =
            sqlx::query_as("SELECT limit_bytes, paused FROM people WHERE id = $1")
                .bind(id)
                .fetch_one(&inner.main.pool)
                .await?;
        let pool = pool(&inner.main.pool, id);
        run_migrations(&pool).await.map_err(|err| AppError::Database(sqlx::Error::from(err)))?;
        let backups = inner.main.blobs.backup_dir().map(|dir| folder(dir, id));
        let blobs = BlobStore::new(folder(&inner.data_dir, id), inner.max_blob_bytes)
            .with_backups(backups)
            .for_guest(&inner.data_dir);
        blobs.init().await?;
        blobs.room().set_limit(limit.map(i64::unsigned_abs));
        crate::settle_data_folder(&pool, &blobs).await;
        // Nobody knows it: the token for scripts only opens the admin's drive.
        let mut unknown = [0u8; 32];
        fill_random(&mut unknown);
        let state = AppState { pool, blobs, api_token: B64.encode(unknown) };
        measure_soon(&state);
        let live = Live::default();
        let access = Access {
            needs_admin_login: false,
            limiter: inner.limiter.clone(),
            live: live.clone(),
        };
        let home = Home {
            router: build_router_with(state.clone(), access),
            state,
            live,
            paused: Arc::new(AtomicBool::new(paused)),
        };
        inner.homes.write().unwrap().insert(id, home.clone());
        Ok(home)
    }

    /// Takes somebody's drive away with everything in it.
    async fn remove(&self, id: Uuid) -> Result<(), AppError> {
        let _turn = self.0.changing.lock().await;
        let found = sqlx::query("UPDATE people SET removed_at = NOW(), account_id = NULL WHERE id = $1")
            .bind(id)
            .execute(&self.0.main.pool)
            .await?;
        if found.rows_affected() == 0 {
            return Err(AppError::NotFound("nobody like that is on this server".to_string()));
        }
        let home = self.0.homes.write().unwrap().remove(&id);
        if let Some(home) = home {
            home.live.stop();
            // Waits for what is still going on in it.
            let _ = tokio::time::timeout(Duration::from_secs(20), home.state.pool.close()).await;
        }
        self.finish_removing(id).await;
        tracing::warn!(person = %id, "somebody and their drive were removed");
        Ok(())
    }

    /// The row goes last, so that a restart finishes what was not.
    async fn finish_removing(&self, id: Uuid) {
        let done = async {
            drop_schema(&self.0.main.pool, id).await?;
            match tokio::fs::remove_dir_all(folder(&self.0.data_dir, id)).await {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(sqlx::Error::Io(err)),
                _ => {}
            }
            sqlx::query("DELETE FROM people WHERE id = $1").bind(id).execute(&self.0.main.pool).await
        };
        if let Err(err) = done.await {
            tracing::error!(error = %err, person = %id, "a removed drive is not all gone yet");
        }
    }

    async fn admin_is_here(&self) -> Result<bool, sqlx::Error> {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)").fetch_one(&self.0.main.pool).await
    }

    async fn with_username(&self, account_id: &str) -> Result<Option<Uuid>, sqlx::Error> {
        sqlx::query_scalar("SELECT id FROM people WHERE account_id = $1")
            .bind(account_id)
            .fetch_optional(&self.0.main.pool)
            .await
    }

    /// Whose link this is, if it is not the admin's.
    async fn with_link(&self, link: Uuid) -> Result<Option<Home>, sqlx::Error> {
        let homes = self.homes();
        if homes.is_empty() {
            return Ok(None);
        }
        let everywhere: Vec<String> = homes
            .iter()
            .map(|(id, _)| {
                let (schema, id) = (schema(*id), id.simple());
                format!(
                    "SELECT '{id}'::uuid WHERE EXISTS (SELECT 1 FROM {schema}.shares WHERE id = $1)
                     OR EXISTS (SELECT 1 FROM {schema}.file_requests WHERE id = $1)"
                )
            })
            .collect();
        let owner: Option<Uuid> =
            sqlx::query_scalar(sqlx::AssertSqlSafe(everywhere.join(" UNION ALL ")))
                .bind(link)
                .fetch_optional(&self.0.main.pool)
                .await?;
        Ok(owner.and_then(|id| self.home(id)))
    }

    /// Cleans up everybody's drive as the admin's is cleaned up, and writes down the counts.
    pub fn spawn_workers(
        &self,
        interval_secs: u64,
        grace_secs: u64,
        unfinished_upload_hours: u32,
        mut shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let people = self.clone();
        tokio::spawn(async move {
            let mut counts = tokio::time::interval(SAVE_COUNTS_EVERY);
            let mut cleaned = Instant::now();
            loop {
                tokio::select! {
                    _ = counts.tick() => {}
                    _ = shutdown.changed() => break,
                }
                if interval_secs > 0 && cleaned.elapsed().as_secs() >= interval_secs {
                    cleaned = Instant::now();
                    people.clean_up(gc::grace_period(grace_secs), unfinished_upload_hours).await;
                }
                people.save_counts().await;
                people.look_for_problems().await;
            }
            people.save_counts().await;
        })
    }

    /// Finds what the owner should hear of, for the apps and the mail. Every few minutes is enough.
    pub async fn look_for_problems(&self) {
        let at_limit = |(_, home): &(Uuid, Home)| {
            let room = home.state.blobs.room();
            warnings::at_limit(room.used(), room.limit())
        };
        let seen = warnings::Seen {
            running_for: self.0.started.elapsed(),
            at_limit: self.homes().iter().filter(|home| at_limit(home)).count(),
        };
        warnings::look(&self.0.main, seen).await;
    }

    async fn clean_up(&self, grace: Duration, unfinished_upload_hours: u32) {
        for (id, home) in self.homes() {
            let dir = folder(&self.0.data_dir, id);
            match gc::run_gc(&home.state.pool, &dir, grace, unfinished_upload_hours).await {
                Ok(stats) => {
                    tracing::info!(person = %id, blobs_deleted = stats.blobs_deleted, "drive cleaned up")
                }
                Err(err) => tracing::error!(error = %err, person = %id, "a drive was not cleaned up"),
            }
        }
        let everybody = self.homes().into_iter().map(|(_, home)| home.state);
        for state in everybody.chain([self.0.main.clone()]) {
            measure(&state).await;
        }
    }

    fn used_by_all(&self) -> u64 {
        self.homes().iter().map(|(_, home)| home.state.blobs.room().used()).sum::<u64>()
            + self.0.main.blobs.room().used()
    }

    async fn save_counts(&self) {
        let counts = &self.0.counts;
        let taken = [&counts.requests, &counts.uploaded, &counts.downloaded, &counts.failed_sign_ins]
            .map(|count| i64::try_from(count.swap(0, Relaxed)).unwrap_or(i64::MAX));
        let saved = sqlx::query(
            r#"
            INSERT INTO server_days
                (day, requests, uploaded_bytes, downloaded_bytes, failed_sign_ins, used_bytes)
            VALUES (CURRENT_DATE, $1, $2, $3, $4, $5)
            ON CONFLICT (day) DO UPDATE SET
                requests = server_days.requests + EXCLUDED.requests,
                uploaded_bytes = server_days.uploaded_bytes + EXCLUDED.uploaded_bytes,
                downloaded_bytes = server_days.downloaded_bytes + EXCLUDED.downloaded_bytes,
                failed_sign_ins = server_days.failed_sign_ins + EXCLUDED.failed_sign_ins,
                used_bytes = EXCLUDED.used_bytes
            "#,
        )
        .bind(taken[0])
        .bind(taken[1])
        .bind(taken[2])
        .bind(taken[3])
        .bind(i64::try_from(self.used_by_all()).unwrap_or(i64::MAX))
        .execute(&self.0.main.pool)
        .await;
        if let Err(err) = saved {
            tracing::warn!(error = %err, "today's counts were not saved");
        }
    }
}

/// The whole server: the door, and behind it everybody's drive.
pub fn build_server(people: People) -> Router {
    let requests = RequestLimiter::new(people.0.limiter.clone(), 60, 1);
    let joining = Router::new()
        .route(JOINING[0], post(join))
        .route(JOINING[1], post(check_invite))
        .layer(middleware::from_fn_with_state(people.0.limiter.clone(), limit_sign_in))
        .layer(at_most(60))
        .layer(middleware::from_fn_with_state(requests, limit_requests))
        .with_state(people.clone());
    let for_admin = Router::new()
        .route("/api/v1/people", get(list_people).post(add_person))
        .route("/api/v1/people/{id}", put(change_person))
        .route("/api/v1/people/{id}/invite", post(invite_again))
        .route("/api/v1/people/{id}/email", post(send_invite))
        .route("/api/v1/people/{id}/remove", post(remove_person))
        .route("/api/v1/server", get(server_stats))
        .route("/api/v1/mail", get(get_mail).put(put_mail).delete(delete_mail))
        .route("/api/v1/mail/test", post(test_mail))
        .layer(at_most(60))
        .layer(middleware::from_fn_with_state(people.0.main.clone(), require_api_token))
        .layer(middleware::from_fn(admin_only));
    Router::new()
        .route("/join", get(join_page))
        .merge(for_admin)
        .fallback(pass_on)
        .layer(RequestBodyTimeoutLayer::new(BODY_STALL))
        .layer(middleware::from_fn_with_state(people.clone(), count))
        .layer(middleware::from_fn_with_state(Arc::new(Semaphore::new(MAX_AT_ONCE)), limit_at_once))
        .layer(middleware::map_response(protect_response))
        .with_state(Door { people, joining })
}

#[derive(Clone)]
struct Door {
    people: People,
    joining: Router,
}

impl axum::extract::FromRef<Door> for People {
    fn from_ref(door: &Door) -> Self {
        door.people.clone()
    }
}

async fn ask(router: Router, req: Request) -> Response {
    match router.oneshot(req).await {
        Ok(response) => response,
        Err(never) => match never {},
    }
}

async fn pass_on(State(door): State<Door>, req: Request) -> Result<Response, AppError> {
    let people = &door.people;
    let main = people.0.main_router.clone();
    let path = req.uri().path().to_string();
    let leaving = path == DELETE_ACCOUNT && req.method() == Method::POST;

    // Before anything else, so that nobody can sign up in a drive by naming it in a token.
    if JOINING.contains(&path.as_str()) {
        let router = if people.admin_is_here().await? { door.joining } else { main };
        return Ok(ask(router, req).await);
    }
    if let Some(id) = bearer(req.headers()).and_then(person_in_token) {
        let home = people.home(id).ok_or(AppError::Unauthorized)?;
        if home.paused.load(Relaxed) {
            return Err(AppError::Forbidden(PAUSED.to_string()));
        }
        take_details(&home, &req)?;
        let response = ask(home.router, req).await;
        if leaving && response.status() == StatusCode::NO_CONTENT {
            people.remove(id).await?;
        }
        return Ok(response);
    }
    if let Some(link) = link_in_path(&path) {
        if !people.0.links.allows(&req) {
            return Err(AppError::TooManyRequests(1));
        }
        return Ok(match people.with_link(link).await? {
            Some(home) if home.paused.load(Relaxed) => {
                return Err(AppError::NotFound("this link does not work right now".to_string()));
            }
            Some(home) => {
                take_details(&home, &req)?;
                ask(home.router, req).await
            }
            None => ask(main, req).await,
        });
    }
    if leaving {
        let others: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM people)")
            .fetch_one(&people.0.main.pool)
            .await?;
        if others {
            return Err(AppError::Conflict(
                "other people use this server; remove them first, since nobody else can manage it"
                    .to_string(),
            ));
        }
    }
    if req.method() != Method::POST {
        return Ok(ask(main, req).await);
    }
    if !NAMED_IN_BODY.contains(&path.as_str()) {
        return Ok(ask(main, req).await);
    }
    if !people.0.names.allows(&req) {
        return Err(AppError::TooManyRequests(1));
    }

    #[derive(Deserialize)]
    struct Named {
        account_id: Option<String>,
        challenge_token: Option<String>,
    }
    let place = people.0.bodies.try_acquire().map_err(|_| AppError::Busy)?;
    let (parts, body) = req.into_parts();
    let body = to_bytes(body, MAX_JSON_BODY_BYTES)
        .await
        .map_err(|_| AppError::BadRequest("the request did not arrive completely".to_string()))?;
    drop(place);
    let person = match serde_json::from_slice::<Named>(&body) {
        Ok(Named { challenge_token: Some(token), .. }) => person_in_token(&token),
        Ok(Named { account_id: Some(name), .. }) => {
            people.with_username(&name.trim().to_ascii_lowercase()).await?
        }
        // Whoever gets it says what is wrong with it.
        _ => None,
    };
    let req = Request::from_parts(parts, Body::from(body));
    let Some(home) = person.and_then(|id| people.home(id)) else {
        return Ok(ask(main, req).await);
    };
    let response = ask(home.router, req).await;
    // Only somebody with the right password learns this.
    if home.paused.load(Relaxed) && response.status().is_success() && !path.ends_with("/challenge") {
        return Err(AppError::Forbidden(PAUSED.to_string()));
    }
    Ok(response)
}

/// Counts what goes in and out, for the admin.
async fn count(State(people): State<People>, req: Request, next: Next) -> Response {
    let counts = &people.0.counts;
    counts.requests.fetch_add(1, Relaxed);
    let sign_in = req.uri().path().starts_with("/api/v1/auth/");
    if *req.method() == Method::PUT {
        counts.uploaded.fetch_add(req.body().size_hint().lower(), Relaxed);
    }
    let response = next.run(req).await;
    if sign_in && response.status() == StatusCode::UNAUTHORIZED {
        counts.failed_sign_ins.fetch_add(1, Relaxed);
    }
    let length = response
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse().ok())
        .unwrap_or_else(|| response.body().size_hint().lower());
    counts.downloaded.fetch_add(length, Relaxed);
    response
}

/// Somebody else's session is not a reason to sign them out.
async fn admin_only(req: Request, next: Next) -> Result<Response, AppError> {
    if bearer(req.headers()).and_then(person_in_token).is_some() {
        return Err(AppError::Forbidden("only the admin of this server can do that".to_string()));
    }
    Ok(next.run(req).await)
}

/// Where an invitation leads. The starting password is behind the `#`, which browsers keep to
/// themselves.
async fn join_page() -> Response {
    let mut nonce = [0u8; 16];
    fill_random(&mut nonce);
    let nonce = B64.encode(nonce);
    let policy = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; base-uri 'none'; \
         form-action 'none'; frame-ancestors 'none'"
    );
    let mut response = (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        include_str!("../static/join.html").replace("__CSP_NONCE__", &nonce),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).expect("only letters and signs that are allowed"),
    );
    response
}

async fn invited(pool: &PgPool, code: &str) -> Result<Uuid, AppError> {
    sqlx::query_scalar(
        r#"
        SELECT id FROM people
        WHERE invite_hash = $1 AND invite_expires_at > NOW() AND joined_at IS NULL
          AND removed_at IS NULL AND NOT paused
        "#,
    )
    .bind(invite_hash(code).as_slice())
    .fetch_optional(pool)
    .await?
    .ok_or(AppError::Unauthorized)
}

/// `POST /api/v1/auth/admin-login` — once there is an admin, whether this is the starting password
/// from an invitation.
async fn check_invite(
    State(people): State<People>,
    Json(req): Json<AdminLoginRequest>,
) -> Result<StatusCode, AppError> {
    invited(&people.0.main.pool, &req.starting_password).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// `POST /api/v1/auth/register` — once there is an admin, somebody joins with an invitation. They get a
/// new drive, and from then on the starting password is worth nothing.
async fn join(
    State(people): State<People>,
    Json(mut req): Json<RegisterRequest>,
) -> Result<Response, AppError> {
    let account_id = validate_account_id(&req.account_id)?;
    let Some(code) = req.starting_password.take() else {
        return Err(AppError::Conflict(
            "this server is in use already; ask its admin for an invitation".to_string(),
        ));
    };
    let main = &people.0.main.pool;
    let _turn = people.0.changing.lock().await;
    let id = invited(main, &code).await?;
    let taken: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM users WHERE account_id = $1)
             OR EXISTS(SELECT 1 FROM people WHERE account_id = $1)",
    )
    .bind(&account_id)
    .fetch_one(main)
    .await?;
    if taken {
        return Err(AppError::Conflict("this username is taken; choose another one".to_string()));
    }

    // Whatever an attempt that broke off left behind. Nobody can have used it.
    drop_schema(main, id).await?;
    create_schema(main, id).await?;
    let home = people.open_home(id).await?;
    let body = serde_json::to_vec(&req).map_err(|err| AppError::BadRequest(err.to_string()))?;
    let made = Request::post(JOINING[0])
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .expect("a request like any other");
    let response = ask(home.router.clone(), made).await;
    let joined = response.status() == StatusCode::CREATED
        && sqlx::query(
            r#"
            UPDATE people SET account_id = $2, joined_at = NOW(), invite_hash = NULL,
                              invite_expires_at = NULL
            WHERE id = $1 AND joined_at IS NULL AND removed_at IS NULL
            "#,
        )
        .bind(id)
        .bind(&account_id)
        .execute(main)
        .await?
        .rows_affected()
            == 1;
    if joined {
        tracing::info!(person = %id, "somebody joined");
        return Ok(response);
    }
    people.0.homes.write().unwrap().remove(&id);
    home.state.pool.close().await;
    drop_schema(main, id).await?;
    if response.status() == StatusCode::CREATED {
        return Err(AppError::Unauthorized);
    }
    Ok(response)
}

#[derive(Serialize)]
struct Person {
    id: Uuid,
    encrypted_label_b64: String,
    limit_bytes: Option<u64>,
    used_bytes: u64,
    file_count: u64,
    devices: u64,
    /// Unix times in milliseconds, here and below.
    last_active_at: Option<i64>,
    created_at: i64,
    joined_at: Option<i64>,
    /// Of an invitation that was not used yet. It may be over.
    invite_expires_at: Option<i64>,
    paused: bool,
}

#[derive(FromRow, Default)]
struct Activity {
    files: i64,
    devices: i64,
    last_active: Option<DateTime<Utc>>,
}

async fn activity(main: &PgPool, schema: &str) -> Result<Activity, sqlx::Error> {
    sqlx::query_as(sqlx::AssertSqlSafe(format!(
        r#"
        SELECT (SELECT COUNT(*) FROM {schema}.nodes WHERE deleted_at IS NULL AND NOT is_dir) AS files,
               (SELECT COUNT(*) FROM {schema}.sessions
                WHERE revoked_at IS NULL AND expires_at > NOW()) AS devices,
               (SELECT MAX(last_used_at) FROM {schema}.sessions) AS last_active
        "#
    )))
    .fetch_one(main)
    .await
}

/// `GET /api/v1/people`
async fn list_people(State(people): State<People>) -> Result<Json<Vec<Person>>, AppError> {
    #[derive(FromRow)]
    struct Row {
        id: Uuid,
        encrypted_label: Vec<u8>,
        limit_bytes: Option<i64>,
        created_at: DateTime<Utc>,
        joined_at: Option<DateTime<Utc>>,
        invite_expires_at: Option<DateTime<Utc>>,
        paused: bool,
    }
    let main = &people.0.main.pool;
    let rows: Vec<Row> = sqlx::query_as(
        r#"
        SELECT id, encrypted_label, limit_bytes, created_at, joined_at, invite_expires_at, paused
        FROM people WHERE removed_at IS NULL ORDER BY created_at, id
        "#,
    )
    .fetch_all(main)
    .await?;
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let home = people.home(row.id);
        let activity = match &home {
            Some(_) => activity(main, &schema(row.id)).await?,
            None => Activity::default(),
        };
        let time = |at: DateTime<Utc>| at.timestamp_millis();
        list.push(Person {
            id: row.id,
            encrypted_label_b64: B64.encode(&row.encrypted_label),
            limit_bytes: row.limit_bytes.map(i64::unsigned_abs),
            used_bytes: home.map_or(0, |home| home.state.blobs.room().used()),
            file_count: activity.files.unsigned_abs(),
            devices: activity.devices.unsigned_abs(),
            last_active_at: activity.last_active.map(time),
            created_at: time(row.created_at),
            joined_at: row.joined_at.map(time),
            invite_expires_at: row.invite_expires_at.map(time),
            paused: row.paused,
        });
    }
    Ok(Json(list))
}

#[derive(Deserialize)]
struct NewPerson {
    /// Made by the app, which seals the name for this id.
    id: Uuid,
    encrypted_label_b64: String,
    limit_bytes: Option<u64>,
}

#[derive(Serialize)]
struct Invitation {
    /// Shown once. The server only keeps a hash of it.
    starting_password: String,
    expires_at: i64,
    /// The page of the link knows what to do with a username behind the starting password.
    takes_name: bool,
}

fn label(encoded: &str) -> Result<Vec<u8>, AppError> {
    B64.decode(encoded)
        .ok()
        .filter(|label| !label.is_empty() && label.len() <= MAX_LABEL_BYTES)
        .ok_or_else(|| AppError::BadRequest("the name is missing or too long".to_string()))
}

fn limit(bytes: Option<u64>) -> Result<Option<i64>, AppError> {
    bytes
        .map(i64::try_from)
        .transpose()
        .map_err(|_| AppError::BadRequest("the limit is too large".to_string()))
}

/// `POST /api/v1/people` — let somebody in. Answers with their starting password.
async fn add_person(
    State(people): State<People>,
    Json(req): Json<NewPerson>,
) -> Result<(StatusCode, Json<Invitation>), AppError> {
    let added = sqlx::query(
        r#"
        INSERT INTO people (id, encrypted_label, limit_bytes) VALUES ($1, $2, $3)
        ON CONFLICT (id) DO NOTHING
        "#,
    )
    .bind(req.id)
    .bind(label(&req.encrypted_label_b64)?)
    .bind(limit(req.limit_bytes)?)
    .execute(&people.0.main.pool)
    .await?;
    if added.rows_affected() == 0 {
        return Err(AppError::Conflict("this person is there already".to_string()));
    }
    Ok((StatusCode::CREATED, Json(new_invite(&people.0.main.pool, req.id).await?)))
}

async fn new_invite(main: &PgPool, id: Uuid) -> Result<Invitation, AppError> {
    let starting_password = random_password();
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        UPDATE people SET invite_hash = $2, invite_expires_at = NOW() + make_interval(days => $3)
        WHERE id = $1 AND joined_at IS NULL AND removed_at IS NULL
        RETURNING invite_expires_at
        "#,
    )
    .bind(id)
    .bind(invite_hash(&starting_password).as_slice())
    .bind(INVITE_DAYS)
    .fetch_optional(main)
    .await?
    .ok_or_else(|| {
        AppError::Conflict("they have joined already, and only they know their password".to_string())
    })?;
    Ok(Invitation { starting_password, expires_at: expires_at.timestamp_millis(), takes_name: true })
}

/// `POST /api/v1/people/{id}/invite` — another starting password. The one before stops working.
async fn invite_again(
    State(people): State<People>,
    Path(id): Path<Uuid>,
) -> Result<Json<Invitation>, AppError> {
    Ok(Json(new_invite(&people.0.main.pool, id).await?))
}

#[derive(Deserialize)]
struct ChangedPerson {
    encrypted_label_b64: String,
    limit_bytes: Option<u64>,
    paused: bool,
}

/// `PUT /api/v1/people/{id}`
async fn change_person(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    Json(req): Json<ChangedPerson>,
) -> Result<StatusCode, AppError> {
    let _turn = people.0.changing.lock().await;
    let changed = sqlx::query(
        r#"
        UPDATE people SET encrypted_label = $2, limit_bytes = $3, paused = $4
        WHERE id = $1 AND removed_at IS NULL
        "#,
    )
    .bind(id)
    .bind(label(&req.encrypted_label_b64)?)
    .bind(limit(req.limit_bytes)?)
    .bind(req.paused)
    .execute(&people.0.main.pool)
    .await?;
    if changed.rows_affected() == 0 {
        return Err(AppError::NotFound("nobody like that is on this server".to_string()));
    }
    if let Some(home) = people.home(id) {
        home.state.blobs.room().set_limit(req.limit_bytes);
        home.paused.store(req.paused, Relaxed);
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct RemovedPerson {
    /// Proves the admin's password: a stolen phone alone must not delete people's files.
    auth_key_b64: String,
}

/// `POST /api/v1/people/{id}/remove` — with their files, for good.
async fn remove_person(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<RemovedPerson>,
) -> Result<StatusCode, AppError> {
    let mut conn = people.0.main.pool.acquire().await?;
    user_with_password(&mut conn, &headers, &req.auth_key_b64).await?;
    drop(conn);
    people.remove(id).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct InviteByEmail {
    email: String,
    starting_password: String,
}

/// The name under which people reach this server, as the admin's app just did.
fn host(headers: &HeaderMap) -> Result<&str, AppError> {
    headers
        .get(header::HOST)
        .and_then(|host| host.to_str().ok())
        .filter(|host| {
            !host.is_empty()
                && host.len() <= 255
                && host.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]".contains(&b))
        })
        .ok_or_else(|| AppError::BadRequest("the name of this server is not clear".to_string()))
}

/// `POST /api/v1/people/{id}/email` — send the invitation. The address is not kept.
async fn send_invite(
    State(people): State<People>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
    Json(req): Json<InviteByEmail>,
) -> Result<StatusCode, AppError> {
    let main = &people.0.main;
    // Nothing but real invitations can be sent like this.
    if invited(&main.pool, &req.starting_password).await.ok() != Some(id) {
        return Err(AppError::Conflict(
            "this invitation is no longer valid; make a new one".to_string(),
        ));
    }
    let host = host(&headers)?;
    let code = req.starting_password.trim();
    let text = format!(
        "Hello,\n\n\
         you are invited to a private cloud drive on {host}. Your files are encrypted on your own \
         device, so nobody else can read them, not even the admin of the server.\n\n\
         Open this link on the phone or PC where you want to use it:\n\n\
         https://{host}/join#{code}\n\n\
         It opens the app, or shows you where to get it. The link works once, for {INVITE_DAYS} days.\n\n\
         If you did not expect this, you can ignore it.\n"
    );
    mail::send(main, &req.email, "You are invited to a private cloud drive", text).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Serialize, FromRow)]
struct Day {
    day: NaiveDate,
    requests: i64,
    uploaded_bytes: i64,
    downloaded_bytes: i64,
    failed_sign_ins: i64,
    used_bytes: Option<i64>,
}

#[derive(Serialize)]
struct ServerStats {
    server_version: Option<String>,
    uptime_seconds: u64,
    people: u64,
    invited: u64,
    /// The admin's own drive.
    admin_used_bytes: u64,
    used_bytes: u64,
    database_bytes: u64,
    disk_free_bytes: u64,
    disk_total_bytes: u64,
    /// Of the machine, if it says so.
    memory_free_bytes: Option<u64>,
    memory_total_bytes: Option<u64>,
    /// Work waiting for the processors over the last five minutes. 1.0 for each of them is busy.
    load: Option<f64>,
    processors: u64,
    backups_on: bool,
    last_backup_at: Option<i64>,
    mail_ready: bool,
    /// This server tells its owner of problems, by mail too. The ones before did not, and say nothing here.
    warns: bool,
    days: Vec<Day>,
}

/// `GET /api/v1/server` — how the server is doing.
async fn server_stats(State(people): State<People>) -> Result<Json<ServerStats>, AppError> {
    people.save_counts().await;
    let main = &people.0.main;
    let (joined, invited, database, mail_ready): (i64, i64, i64, bool) = sqlx::query_as(
        r#"
        SELECT COUNT(*) FILTER (WHERE joined_at IS NOT NULL),
               COUNT(*) FILTER (WHERE joined_at IS NULL),
               pg_database_size(current_database()),
               EXISTS (SELECT 1 FROM mail_settings)
        FROM people WHERE removed_at IS NULL
        "#,
    )
    .fetch_one(&main.pool)
    .await?;
    let days = sqlx::query_as(
        r#"
        SELECT day, requests, uploaded_bytes, downloaded_bytes, failed_sign_ins, used_bytes
        FROM server_days WHERE day > CURRENT_DATE - $1 ORDER BY day
        "#,
    )
    .bind(DAYS_SHOWN)
    .fetch_all(&main.pool)
    .await?;
    let dir = main.blobs.dir().to_path_buf();
    let ((disk_free, disk_total), machine) =
        run_blocking(move || Ok((disk(&dir)?, Machine::look()))).await?;
    let backups = main.blobs.backup_dir();
    Ok(Json(ServerStats {
        server_version: VERSION.clone(),
        uptime_seconds: people.0.started.elapsed().as_secs(),
        people: joined.unsigned_abs(),
        invited: invited.unsigned_abs(),
        admin_used_bytes: main.blobs.room().used(),
        used_bytes: people.used_by_all(),
        database_bytes: database.unsigned_abs(),
        disk_free_bytes: disk_free,
        disk_total_bytes: disk_total,
        memory_free_bytes: machine.memory_free,
        memory_total_bytes: machine.memory_total,
        load: machine.load,
        processors: std::thread::available_parallelism().map_or(1, |n| n.get() as u64),
        backups_on: backups.is_some(),
        last_backup_at: match backups {
            Some(dir) => last_backup_of_everybody(&main.pool, dir).await.map(|at| at.timestamp_millis()),
            None => None,
        },
        mail_ready,
        warns: true,
        days,
    }))
}

/// What Linux says about the machine.
#[derive(Default)]
struct Machine {
    memory_free: Option<u64>,
    memory_total: Option<u64>,
    load: Option<f64>,
}

impl Machine {
    fn look() -> Self {
        let read = |path| std::fs::read_to_string(path).unwrap_or_default();
        Self::parse(&read("/proc/meminfo"), &read("/proc/loadavg"))
    }

    fn parse(memory: &str, load: &str) -> Self {
        let value = |name: &str| -> Option<u64> {
            let line = memory.lines().find_map(|line| line.strip_prefix(name))?;
            Some(line.split_whitespace().next()?.parse::<u64>().ok()? * 1024)
        };
        Self {
            memory_free: value("MemAvailable:"),
            memory_total: value("MemTotal:"),
            load: load.split_whitespace().nth(1).and_then(|load| load.parse().ok()),
        }
    }
}

async fn get_mail(State(people): State<People>) -> Result<Json<Option<mail::Settings>>, AppError> {
    Ok(Json(mail::load(&people.0.main.pool).await?.map(|(settings, _)| settings)))
}

async fn put_mail(
    State(people): State<People>,
    Json(settings): Json<mail::NewSettings>,
) -> Result<StatusCode, AppError> {
    mail::save(&people.0.main, settings).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn delete_mail(State(people): State<People>) -> Result<StatusCode, AppError> {
    sqlx::query("DELETE FROM mail_settings").execute(&people.0.main.pool).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct TestMail {
    email: String,
}

/// `POST /api/v1/mail/test`
async fn test_mail(
    State(people): State<People>,
    headers: HeaderMap,
    Json(req): Json<TestMail>,
) -> Result<StatusCode, AppError> {
    let host = host(&headers)?;
    let text = format!("Hello,\n\nthis is a test from your OpsDesk Drive server {host}. Its email works.\n");
    mail::send(&people.0.main, &req.email, "Your server's email works", text).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tokens_say_whose_they_are() {
        let id = Uuid::new_v4();
        let hex = id.simple();
        assert_eq!(person_in_token(&format!("opsd_{hex}_abc_def")), Some(id));
        assert_eq!(person_in_token(&format!("opsd_2fa_{hex}_abc")), Some(id));
        for other in ["opsd_abc_def", "opsd_2fa_abc", "opsd_", "", "secret", "opsd_2fa_"] {
            assert_eq!(person_in_token(other), None, "{other}");
        }
    }

    #[test]
    fn links_are_found_in_paths() {
        let id = Uuid::new_v4();
        for path in [
            format!("/s/{id}"),
            format!("/r/{id}"),
            format!("/api/v1/share/{id}/blobs/{}", Uuid::new_v4()),
            format!("/api/v1/request/{id}/uploads"),
        ] {
            assert_eq!(link_in_path(&path), Some(id), "{path}");
        }
        for path in ["/s/", "/api/v1/shares/x", "/", "/s/../x"] {
            assert_eq!(link_in_path(path), None, "{path}");
        }
    }

    #[test]
    fn the_machine_is_read() {
        let machine = Machine::parse(
            "MemTotal:        2021312 kB\nMemFree:  1 kB\nMemAvailable:    1000 kB\n",
            "0.10 0.25 0.30 1/200 300\n",
        );
        assert_eq!(machine.memory_total, Some(2021312 * 1024));
        assert_eq!(machine.memory_free, Some(1_024_000));
        assert_eq!(machine.load, Some(0.25));
        assert!(Machine::parse("", "").memory_total.is_none());
    }
}
