//! Everybody whom the admin lets in.
//!
//! Each person has a drive that works like a server of its own: a PostgreSQL schema with all tables,
//! sign-ins included, a folder for the encrypted files, and a [`Router`] that knows nothing but these
//! two. This module is the door in front of them. It finds out whose a request is and passes it on, so
//! no request can reach somebody else's drive, whatever the code behind the door forgets to check.
//!
//! The admin's drive is the one that was there before anybody else came: the schema `public`.

use std::{
    collections::{HashMap, VecDeque},
    path::{Path as FsPath, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc, OnceLock, RwLock,
    },
    time::{Duration, Instant},
};

use axum::{
    body::{to_bytes, Body, HttpBody},
    extract::{DefaultBodyLimit, Path, Request, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::{get, post, put},
    Json, Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{FromRow, PgConnection};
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
    copies::{self, one_at_a_time, Duty},
    device_links,
    dto::{AdminLoginRequest, RegisterRequest},
    error::AppError,
    events, gc,
    health::{self, Machine},
    mail,
    limits::{self, limit_at_once, limit_requests, limit_sign_in, RequestLimiter, SignInLimiter},
    live::Live,
    machine::{self, Tested},
    pieces,
    recovery::user_with_password,
    routes::{
        at_most, build_router_with, fill_random, hash_session_token, protect_response, require_api_token,
        takes_lists, validate_account_id, Access, AppState, BODY_STALL, MAX_AT_ONCE, MAX_COMMIT_BODY_BYTES,
        MAX_JSON_BODY_BYTES, MAX_PUBLIC_AT_ONCE, SESSION_TOKEN_PREFIX, BROWSER_TOKEN_PREFIX,
    },
    run_migrations, shared_folders,
    storage::{run_blocking, ADMIN},
    two_step::CHALLENGE_PREFIX,
    web,
    usage::{space, VERSION},
    warnings,
    tables::{Shared, Tables},
};

pub(crate) const SCHEMA: &str = "person_";
const INVITE_CONTEXT: &str = "opsdesk-drive 2026-12-29 invitation v1";
/// How long somebody has to join.
const INVITE_DAYS: i32 = 7;
const MAX_LABEL_BYTES: usize = 4096;
const SAVE_COUNTS_EVERY: Duration = Duration::from_secs(60);
const LOOK_FOR_PROBLEMS_EVERY: Duration = Duration::from_secs(5 * 60);
/// About five minutes.
const BEATS_COUNTED: usize = 20;
/// PostgreSQL advisory lock key: one at a time joins.
const JOIN_LOCK_KEY: i64 = 0x6f70_7364_6a6f;
/// Somebody who was removed is only forgotten after this. Until then another copy of the server may still
/// be busy with what they asked for last, and what it leaves behind is cleaned up too.
const REMOVED_FOR: Duration = Duration::from_secs(5 * 60);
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

pub(crate) fn schema(id: Uuid) -> String {
    format!("{SCHEMA}{}", id.simple())
}

/// The data folder of somebody's drive.
pub(crate) fn folder(data_dir: &FsPath, id: Uuid) -> PathBuf {
    data_dir.join("people").join(id.simple().to_string())
}

pub(crate) async fn create_schema(main: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    run_sql(main, format!("CREATE SCHEMA {}", schema(id))).await
}

async fn drop_schema(main: &Tables, id: Uuid) -> Result<(), sqlx::Error> {
    const DEADLOCK: &str = "40P01";
    let mut tries = 0;
    loop {
        tries += 1;
        match run_sql(main, format!("DROP SCHEMA IF EXISTS {} CASCADE", schema(id))).await {
            // Something that still read there held one table and wanted the next, as this did the other way
            // round. PostgreSQL ends one of the two. The other is done by now.
            Err(sqlx::Error::Database(err)) if tries < 5 && err.code().as_deref() == Some(DEADLOCK) => {
                tracing::debug!(person = %id, "deleting the tables of a drive is tried again");
            }
            done => return done,
        }
    }
}

/// Only for statements made here from an id, which has nothing but digits and letters.
async fn run_sql(pool: &Tables, statement: String) -> Result<(), sqlx::Error> {
    sqlx::raw_sql(sqlx::AssertSqlSafe(statement)).execute(pool).await.map(drop)
}

/// Everybody who has joined.
pub(crate) async fn joined(main: &Tables) -> Result<Vec<Uuid>, sqlx::Error> {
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
pub(crate) fn person_in_token(token: &str) -> Option<Uuid> {
    let rest = token
        .strip_prefix(CHALLENGE_PREFIX)
        .or_else(|| token.strip_prefix(SESSION_TOKEN_PREFIX))
        .or_else(|| token.strip_prefix(BROWSER_TOKEN_PREFIX))?;
    let (id, _) = rest.split_once('_')?;
    (id.len() == 32).then(|| Uuid::try_parse(id).ok()).flatten()
}

pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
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

/// What this copy of the server did since the last time it was written down.
#[derive(Default)]
struct Counts {
    requests: AtomicU64,
    failed: AtomicU64,
    uploaded: AtomicU64,
    downloaded: AtomicU64,
    failed_sign_ins: AtomicU64,
    timed: AtomicU64,
    busy_us: AtomicU64,
    slowest_us: AtomicU64,
    /// Not since the last time, but right now.
    requests_now: AtomicU64,
    /// Since the start.
    all: AtomicU64,
}

/// Somebody who is signed in.
pub(crate) struct Who {
    /// Whose drive it is, and in a way the person: the id in "people", or that of nobody for the admin.
    pub(crate) drive: Uuid,
    /// The account in it.
    pub(crate) user: Uuid,
    /// The hash of the session's token.
    pub(crate) session: Vec<u8>,
}

/// A drive that is ready. What the admin decided about it is not here but in the database, as another copy
/// of the server may have been told.
#[derive(Clone)]
pub(crate) struct Home {
    pub(crate) state: AppState,
    pub(crate) router: Router,
    live: Live,
}

struct Inner {
    /// Which copy of the server this is.
    id: Uuid,
    /// The admin's drive.
    main: AppState,
    main_router: Router,
    live: Live,
    limiter: SignInLimiter,
    data_dir: PathBuf,
    homes: RwLock<HashMap<Uuid, Home>>,
    shared: Shared,
    /// One at a time is opened.
    opening: Mutex<()>,
    /// One at a time joins here, so that those who wait for another copy do not use up the connections.
    joining: Mutex<()>,
    bodies: Semaphore,
    /// For what is looked up here before anybody has signed in.
    links: RequestLimiter,
    names: RequestLimiter,
    counts: Counts,
    /// How many requests there had been at each of the last beats.
    beats: std::sync::Mutex<VecDeque<u64>>,
    /// What this machine is good at.
    machine: OnceLock<Tested>,
    started: Instant,
}

/// The server with the drives of everybody.
#[derive(Clone)]
pub struct People(Arc<Inner>);

/// Looks through all files of a drive, which can take minutes, and writes down how much it holds.
async fn measure(state: &AppState) -> Result<(), AppError> {
    let room = state.blobs.room();
    let before = room.look(&state.pool).await?.used;
    let found = state.blobs.size().await?;
    let details = details_in_database(&state.pool).await?;
    Ok(room.measured(&state.pool, before, found, details.unsigned_abs()).await?)
}

/// Bytes of everything somebody can add to the tables of their drive as often as they like.
async fn details_in_database(pool: &Tables) -> Result<i64, sqlx::Error> {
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

/// Whether an error says that a drive is not there any more.
fn is_gone(err: &sqlx::Error) -> bool {
    // An unknown table, or an unknown schema.
    err.as_database_error().and_then(|err| err.code()).is_some_and(|code| code == "42P01" || code == "3F000")
}

/// How much a request puts into the tables of a drive, at most. What goes into files counts where it is
/// stored.
pub(crate) fn details_in(req: &Request) -> Option<usize> {
    const FILES: [&str; 3] = ["/api/v1/blobs/", "/api/v1/photo-", "/api/v1/request/"];
    let path = req.uri().path();
    let into_files = FILES.iter().any(|files| path.starts_with(files)) && !path.ends_with("/uploads");
    // It only asks, and somebody who may only look can send it too.
    let only_asks = path == "/api/v1/nodes/whole";
    if into_files || only_asks || [Method::GET, Method::HEAD, Method::DELETE].contains(req.method()) {
        return None;
    }
    // A longer one is refused, whatever it says. One that does not say how long it is counts as a long one.
    let most = if takes_lists(path) { MAX_COMMIT_BODY_BYTES } else { MAX_JSON_BODY_BYTES };
    let says = req.headers().get(header::CONTENT_LENGTH).and_then(|size| size.to_str().ok()?.parse::<u64>().ok());
    Some(says.map_or(MAX_JSON_BODY_BYTES, |size| size.min(most as u64) as usize))
}

/// Refuses what would fill the database of everybody.
pub(crate) async fn take_details(home: &Home, size: Option<usize>) -> Result<(), AppError> {
    if let Some(size) = size {
        home.state.blobs.room().take_details(&home.state.pool, size).await?;
    }
    Ok(())
}

impl People {
    /// Opens the drives of everybody who has joined, which are kept beside the one of the admin, `main`.
    pub async fn open(mut main: AppState, access: Access) -> Result<Self, sqlx::Error> {
        main.blobs = main.blobs.for_admin();
        let access = Access { limiter: access.limiter.counted_by(&main), ..access };
        let people = Self(Arc::new(Inner {
            id: Uuid::new_v4(),
            main_router: build_router_with(main.clone(), access.clone()),
            // As much as behind the door.
            links: RequestLimiter::new(access.limiter.clone(), 2000, 100),
            names: RequestLimiter::new(access.limiter.clone(), 120, 2),
            limiter: access.limiter,
            live: access.live,
            data_dir: main.blobs.data_dir(),
            homes: RwLock::default(),
            shared: Shared::beside(&main.pool),
            opening: Mutex::default(),
            joining: Mutex::default(),
            bodies: Semaphore::new(MAX_PUBLIC_AT_ONCE),
            counts: Counts::default(),
            beats: Default::default(),
            machine: OnceLock::new(),
            started: Instant::now(),
            main,
        }));
        people.finish_removing().await?;
        for id in joined(&people.0.main.pool).await? {
            // One that cannot be opened must not keep everybody else out.
            if let Err(err) = people.opened(id).await {
                tracing::error!(error = %err, person = %id, "a drive could not be opened");
            }
        }
        Ok(people)
    }

    pub(crate) fn main(&self) -> &AppState {
        &self.0.main
    }

    /// Somebody's own drive, also the admin's.
    pub(crate) async fn drive(&self, id: Uuid) -> Result<Option<AppState>, AppError> {
        Ok(match id {
            ADMIN => Some(self.main().clone()),
            id => self.home(id).await?.map(|(home, _)| home.state),
        })
    }

    pub(crate) fn limiter(&self) -> &SignInLimiter {
        &self.0.limiter
    }

    pub(crate) fn id(&self) -> Uuid {
        self.0.id
    }

    /// See [`copies::Duty`].
    pub fn seek_duty(&self, look_every: Duration, shutdown: watch::Receiver<bool>) -> (Duty, JoinHandle<()>) {
        copies::seek_duty(&self.0.main.pool, look_every, shutdown)
    }

    fn known(&self, id: Uuid) -> Option<Home> {
        self.0.homes.read().unwrap().get(&id).cloned()
    }

    /// Somebody's drive, and whether the admin has paused it. The database is asked each time, so that what
    /// one copy of the server was told holds for all of them from that moment on.
    pub(crate) async fn home(&self, id: Uuid) -> Result<Option<(Home, bool)>, AppError> {
        let paused: Option<bool> = sqlx::query_scalar(
            "SELECT paused FROM people WHERE id = $1 AND joined_at IS NOT NULL AND removed_at IS NULL",
        )
        .bind(id)
        .fetch_optional(&self.0.main.pool)
        .await?;
        let Some(paused) = paused else {
            self.close(id);
            return Ok(None);
        };
        Ok(Some((self.opened(id).await?, paused)))
    }

    /// The drive of somebody who has joined, perhaps just now and through another copy of the server.
    pub(crate) async fn opened(&self, id: Uuid) -> Result<Home, AppError> {
        if let Some(home) = self.known(id) {
            return Ok(home);
        }
        let _turn = self.0.opening.lock().await;
        if let Some(home) = self.known(id) {
            return Ok(home);
        }
        let home = self.make_home(id).await?;
        self.0.homes.write().unwrap().insert(id, home.clone());
        Ok(home)
    }

    /// Lets go of the drive of somebody who is gone.
    fn close(&self, id: Uuid) {
        let home = self.0.homes.write().unwrap().remove(&id);
        if let Some(home) = home {
            home.live.stop();
        }
    }

    /// Tell everybody who waits for changes that the server stops.
    pub fn stop(&self) {
        for home in self.0.homes.read().unwrap().values() {
            home.live.stop();
        }
    }

    pub(crate) async fn make_home(&self, id: Uuid) -> Result<Home, AppError> {
        let inner = &self.0;
        let pool = inner.shared.tables(&schema(id));
        run_migrations(&pool).await.map_err(|err| AppError::Database(sqlx::Error::from(err)))?;
        let blobs = inner.main.blobs.for_guest(id, pool.clone());
        blobs.init().await?;
        crate::settle_data_folder(&pool, &blobs).await;
        // Nobody knows it: the token for scripts only opens the admin's drive.
        let mut unknown = [0u8; 32];
        fill_random(&mut unknown);
        let state = AppState { pool, blobs, api_token: B64.encode(unknown) };
        let live = inner.live.for_another_drive(&inner.main.pool);
        let access = Access {
            needs_admin_login: false,
            limiter: inner.limiter.clone(),
            live: live.clone(),
        };
        Ok(Home { router: build_router_with(state.clone(), access), state, live })
    }

    /// Who asks, from the session that comes along. Not the token for scripts, which is nobody.
    pub(crate) async fn who(&self, headers: &HeaderMap) -> Result<Who, AppError> {
        let token = bearer(headers).ok_or(AppError::Unauthorized)?;
        let (drive, tables) = match person_in_token(token) {
            Some(id) => {
                let (home, paused) = self.home(id).await?.ok_or(AppError::Unauthorized)?;
                if paused {
                    return Err(AppError::Forbidden(PAUSED.to_string()));
                }
                (id, home.state.pool)
            }
            None => (ADMIN, self.0.main.pool.clone()),
        };
        let session = hash_session_token(token).to_vec();
        let user: Option<Uuid> = sqlx::query_scalar(
            "SELECT user_id FROM sessions WHERE token_hash = $1 AND revoked_at IS NULL AND expires_at > NOW()
             AND NOT browser",
        )
        .bind(&session)
        .fetch_optional(&tables)
        .await?;
        Ok(Who { drive, user: user.ok_or(AppError::Unauthorized)?, session })
    }

    /// One that was just made.
    pub(crate) fn keep(&self, id: Uuid, home: Home) {
        self.0.homes.write().unwrap().insert(id, home);
    }

    /// Ends what is waiting for changes in a drive, so that each asks again and is looked at anew.
    pub(crate) fn wake(&self, id: Uuid) {
        self.close(id);
    }

    /// Takes somebody's drive away with everything in it, and the folders that they shared with others.
    pub(crate) async fn remove(&self, id: Uuid) -> Result<(), AppError> {
        // What the admin shares has this id as its owner, and would go too.
        if id == ADMIN {
            return Err(AppError::Forbidden("the admin's drive cannot be removed like this".to_string()));
        }
        for folder in shared_folders::owned_by(self, id).await? {
            self.remove_drive(folder).await?;
        }
        shared_folders::leave_all(self, id).await?;
        self.remove_drive(id).await
    }

    async fn remove_drive(&self, id: Uuid) -> Result<(), AppError> {
        let found = sqlx::query("UPDATE people SET removed_at = NOW(), account_id = NULL WHERE id = $1")
            .bind(id)
            .execute(&self.0.main.pool)
            .await?;
        if found.rows_affected() == 0 {
            return Err(AppError::NotFound("nobody like that is on this server".to_string()));
        }
        self.close(id);
        // Waits for what still goes on in the tables, here and at other copies of the server.
        self.empty_removed(id).await;
        tracing::warn!(person = %id, "somebody and their drive were removed");
        Ok(())
    }

    /// Deletes what is left of everybody who was removed. The rows go last and only after a while, so that
    /// this is done again until nothing comes back.
    async fn finish_removing(&self) -> Result<(), sqlx::Error> {
        let removed: Vec<(Uuid, bool)> = sqlx::query_as(
            r#"
            SELECT id, removed_at < NOW() - make_interval(secs => $1) FROM people
            WHERE removed_at IS NOT NULL
            "#,
        )
        .bind(REMOVED_FOR.as_secs_f64())
        .fetch_all(&self.0.main.pool)
        .await?;
        for (id, long_ago) in removed {
            if self.empty_removed(id).await && long_ago {
                sqlx::query("DELETE FROM people WHERE id = $1").bind(id).execute(&self.0.main.pool).await?;
            }
        }
        Ok(())
    }

    async fn empty_removed(&self, id: Uuid) -> bool {
        let main = &self.0.main.pool;
        let done = async {
            pieces::let_go_of_all(main, &schema(id)).await?;
            drop_schema(main, id).await?;
            match tokio::fs::remove_dir_all(folder(&self.0.data_dir, id)).await {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(sqlx::Error::Io(err)),
                _ => {}
            }
            sqlx::query("DELETE FROM drive_sizes WHERE id = $1").bind(id).execute(main).await
        };
        if let Err(err) = done.await {
            tracing::error!(error = %err, person = %id, "a removed drive is not all gone yet");
            return false;
        }
        true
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
    async fn with_link(&self, link: Uuid) -> Result<Option<Uuid>, sqlx::Error> {
        let main = &self.0.main.pool;
        let mut again = true;
        loop {
            let everywhere: Vec<String> = joined(main)
                .await?
                .into_iter()
                .map(|id| {
                    let (schema, id) = (schema(id), id.simple());
                    format!(
                        "SELECT '{id}'::uuid WHERE EXISTS (SELECT 1 FROM {schema}.shares WHERE id = $1)
                         OR EXISTS (SELECT 1 FROM {schema}.file_requests WHERE id = $1)"
                    )
                })
                .collect();
            if everywhere.is_empty() {
                return Ok(None);
            }
            let found = sqlx::query_scalar(sqlx::AssertSqlSafe(everywhere.join(" UNION ALL ")))
                .bind(link)
                .fetch_optional(main)
                .await;
            match found {
                // Somebody was removed between the two.
                Err(err) if again && is_gone(&err) => again = false,
                found => return found,
            }
        }
    }

    /// What the server does in the background: cleaning up everybody's drive, and looking for what the owner should
    /// hear of.
    pub fn spawn_workers(
        &self,
        interval_secs: u64,
        grace_secs: u64,
        unfinished_upload_hours: u32,
        duty: Duty,
        shutdown: watch::Receiver<bool>,
    ) -> JoinHandle<()> {
        let people = self.clone();
        let every = Some(Duration::from_secs(interval_secs)).filter(|every| !every.is_zero());
        match every {
            Some(every) => gc::say_how_often(every, grace_secs),
            None => tracing::info!("nothing is cleaned up (GC_INTERVAL_SECS=0)"),
        }
        tokio::spawn(async move {
            let grace = gc::grace_period(grace_secs);
            tokio::join!(
                people.try_out_the_machine(),
                people.keep_beating(duty.clone(), shutdown.clone()),
                people.keep_house(duty.clone(), shutdown.clone()),
                people.keep_clean(every, grace, unfinished_upload_hours, duty, shutdown),
            );
            people.save_counts().await;
            if let Err(err) = copies::leave(&people.0.main.pool, people.0.id).await {
                tracing::warn!(error = %err, "the stop was not written down");
            }
        })
    }

    async fn try_out_the_machine(&self) {
        let blobs = &self.0.main.blobs;
        let dir = blobs.s3().is_none().then(|| blobs.dir().join("tmp"));
        let try_out = move || machine::try_out(dir.as_deref(), Machine::look().memory_total);
        let tested = tokio::task::spawn_blocking(try_out).await;
        let Ok(tested) = tested else { return };
        tracing::info!(?tested, "this machine was tried out");
        let _ = self.0.machine.set(tested);
    }

    /// Says every few seconds that this copy is there. Never waits for longer work.
    async fn keep_beating(&self, duty: Duty, mut shutdown: watch::Receiver<bool>) {
        let main = &self.0.main.pool;
        if let Err(err) = copies::arrive(main, self.0.id).await {
            tracing::warn!(error = %err, "the start was not written down");
        }
        let mut beats = tokio::time::interval(copies::BEAT_EVERY);
        beats.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        while every(&mut beats, &mut shutdown).await {
            {
                let mut beats = self.0.beats.lock().unwrap();
                beats.push_front(self.0.counts.all.load(Relaxed));
                beats.truncate(BEATS_COUNTED);
            }
            let report = serde_json::to_value(self.report()).unwrap_or_default();
            if let Err(err) = copies::beat(main, self.0.id, duty.is_on(), report).await {
                tracing::warn!(error = %err, "the server could not say that it is there");
            }
        }
    }

    async fn keep_house(&self, mut duty: Duty, mut shutdown: watch::Receiver<bool>) {
        let mut minutes = tokio::time::interval(SAVE_COUNTS_EVERY);
        minutes.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let (mut looked, mut measured) = (None::<Instant>, false);
        while every(&mut minutes, &mut shutdown).await {
            self.save_counts().await;
            self.close_the_removed().await;
            // At once when it is this copy's turn, not only a minute later.
            let on_duty = tokio::select! {
                on_duty = duty.begin(&mut shutdown) => on_duty,
                () = tokio::time::sleep(SAVE_COUNTS_EVERY) => None,
            };
            if on_duty.is_none() {
                measured = false;
                continue;
            }
            if !measured {
                measured = true;
                // How it was counted before may not be right after a power cut, or not be there at all.
                let people = self.clone();
                tokio::spawn(async move { people.measure_all().await });
            }
            if looked.is_none_or(|looked| looked.elapsed() >= LOOK_FOR_PROBLEMS_EVERY) {
                looked = Some(Instant::now());
                self.look_for_problems().await;
            }
            self.tidy().await;
        }
    }

    async fn tidy(&self) {
        let main = &self.0.main.pool;
        for (what, done) in [
            ("unfinished folders", shared_folders::tidy(main).await),
            ("removed drives", self.finish_removing().await),
            ("old failures", limits::forget_old_failures(main).await),
            ("old events", events::forget_old(main).await),
            ("old counts", health::forget_old_traffic(main).await),
        ] {
            if let Err(err) = done {
                tracing::warn!(error = %err, what, "this was not tidied up");
            }
        }
    }

    /// Another copy of the server may have removed somebody.
    async fn close_the_removed(&self) {
        // Looked up first, so that nobody who joins in between seems to be gone.
        let open: Vec<Uuid> = self.0.homes.read().unwrap().keys().copied().collect();
        let Ok(joined) = joined(&self.0.main.pool).await else { return };
        for id in open.into_iter().filter(|id| !joined.contains(id)) {
            self.close(id);
        }
    }

    /// Finds what the owner should hear of, for the apps and the mail. Every few minutes is enough.
    pub async fn look_for_problems(&self) {
        let sizes: Vec<(i64, i64)> = sqlx::query_as(
            r#"
            SELECT (
                SELECT COALESCE(SUM(size.used_bytes), 0)::BIGINT FROM drive_sizes size JOIN people drive USING (id)
                WHERE drive.id = person.id OR drive.owner = person.id
            ), person.limit_bytes FROM people person
            WHERE person.limit_bytes IS NOT NULL AND person.removed_at IS NULL
            "#,
        )
        .fetch_all(&self.0.main.pool)
        .await
        .inspect_err(|err| tracing::error!(error = %err, "could not tell who is at their limit"))
        .unwrap_or_default();
        let at_limit =
            |(used, limit): &&(i64, i64)| warnings::at_limit(used.unsigned_abs(), Some(limit.unsigned_abs()));
        let seen = warnings::Seen {
            running_for: self.0.started.elapsed(),
            at_limit: sizes.iter().filter(at_limit).count(),
        };
        warnings::look(&self.0.main, seen).await;
    }

    async fn keep_clean(
        &self,
        every: Option<Duration>,
        grace: Duration,
        unfinished_upload_hours: u32,
        mut duty: Duty,
        mut shutdown: watch::Receiver<bool>,
    ) {
        let Some(every) = every else { return };
        loop {
            tokio::select! {
                () = tokio::time::sleep(every) => {}
                _ = shutdown.wait_for(|stop| *stop) => return,
            }
            let Some(_on_duty) = duty.begin(&mut shutdown).await else { return };
            self.clean_up(grace, unfinished_upload_hours).await;
        }
    }

    /// Deletes what nobody needs any more in every drive, and measures what is left.
    async fn clean_up(&self, grace: Duration, unfinished_upload_hours: u32) {
        let started = Instant::now();
        let (mut all, mut failed) = (gc::GcStats::default(), None);
        for (whose, state) in self.everybody().await {
            match gc::run_gc(&state.pool, &state.blobs, grace, unfinished_upload_hours).await {
                Ok(stats) => {
                    all.add(stats);
                    tracing::info!(
                        whose,
                        trash_expired = stats.trash_expired,
                        versions_expired = stats.versions_expired,
                        blobs_scanned = stats.blobs_scanned,
                        blobs_deleted = stats.blobs_deleted,
                        tmp_files_deleted = stats.tmp_files_deleted,
                        bytes_reclaimed = stats.bytes_reclaimed,
                        "drive cleaned up"
                    );
                }
                Err(err) => {
                    tracing::error!(error = %err, whose, "a drive was not cleaned up");
                    failed = Some(err.to_string());
                }
            }
        }
        if let Err(err) = gc::delete_leftovers(&self.0.main.blobs).await {
            tracing::error!(error = %err, "what nobody needs any more was not deleted from the S3 storage");
            failed = Some(err.to_string());
        }
        let job = health::Job {
            seconds: started.elapsed().as_secs_f64(),
            amount: all.bytes_reclaimed,
            missing: 0,
            error: failed,
        };
        job.note_or_log(&self.0.main.pool, health::CLEAN_UP).await;
        if all.blobs_deleted > 0 {
            let detail = format!("{} deleted that nobody needed any more.", warnings::size(all.bytes_reclaimed));
            events::note_or_log(&self.0.main.pool, "cleaned_up", &detail).await;
        }
        self.measure_all().await;
    }

    async fn measure_all(&self) {
        for (whose, state) in self.everybody().await {
            if let Err(err) = measure(&state).await {
                tracing::error!(error = %err, whose, "a drive could not be measured");
            }
        }
    }

    /// Every drive: the admin's, and those of everybody who has joined.
    async fn everybody(&self) -> Vec<(String, AppState)> {
        let mut all = vec![("the admin".to_string(), self.0.main.clone())];
        let others = joined(&self.0.main.pool)
            .await
            .inspect_err(|err| tracing::error!(error = %err, "could not tell who has a drive here"))
            .unwrap_or_default();
        for id in others {
            match self.opened(id).await {
                Ok(home) => all.push((id.to_string(), home.state)),
                Err(err) => tracing::error!(error = %err, person = %id, "a drive could not be opened"),
            }
        }
        all
    }

    /// How this copy of the server is doing.
    pub(crate) fn report(&self) -> health::Report {
        let homes = self.0.homes.read().unwrap();
        let live = homes.values().map(|home| &home.live).chain([&self.0.live]);
        let lately = |all: u64| all - self.0.beats.lock().unwrap().back().copied().unwrap_or(0).min(all);
        health::Report {
            machine: self.0.machine.get().cloned(),
            requests_lately: Some(lately(self.0.counts.all.load(Relaxed))),
            requests_now: Some(self.0.counts.requests_now.load(Relaxed)),
            devices_waiting: Some(live.map(|live| live.waiting() as u64).sum()),
            database_connections: Some((self.0.main.pool.connections() + self.0.shared.size()).into()),
            ..Machine::look().into()
        }
    }

    /// How many devices are signed in, in all drives.
    pub(crate) async fn devices(&self) -> Result<i64, sqlx::Error> {
        let main = &self.0.main.pool;
        let all = joined(main).await?.into_iter().map(schema).chain(["public".to_string()]);
        let counts: Vec<String> = all
            .map(|schema| {
                format!("SELECT COUNT(*) FROM {schema}.sessions WHERE revoked_at IS NULL AND expires_at > NOW()")
            })
            .collect();
        let counts: Vec<i64> = sqlx::query_scalar(sqlx::AssertSqlSafe(counts.join(" UNION ALL ")))
            .fetch_all(main)
            .await?;
        Ok(counts.iter().sum())
    }

    /// Of everybody together.
    pub(crate) async fn used_by_all(&self) -> Result<u64, sqlx::Error> {
        let used: i64 = sqlx::query_scalar("SELECT COALESCE(SUM(used_bytes), 0)::BIGINT FROM drive_sizes")
            .fetch_one(&self.0.main.pool)
            .await?;
        Ok(used.unsigned_abs())
    }

    pub(crate) async fn save_counts(&self) {
        let counts = &self.0.counts;
        let [requests, failed, uploaded, downloaded, wrong, timed, busy, slowest] = [
            &counts.requests,
            &counts.failed,
            &counts.uploaded,
            &counts.downloaded,
            &counts.failed_sign_ins,
            &counts.timed,
            &counts.busy_us,
            &counts.slowest_us,
        ]
        .map(|count| i64::try_from(count.swap(0, Relaxed)).unwrap_or(i64::MAX));
        let saved = sqlx::query(
            r#"
            WITH day AS (
                INSERT INTO server_days
                    (day, requests, uploaded_bytes, downloaded_bytes, failed_sign_ins, used_bytes)
                VALUES (CURRENT_DATE, $1, $3, $4, $5, (SELECT SUM(used_bytes)::BIGINT FROM drive_sizes))
                ON CONFLICT (day) DO UPDATE SET
                    requests = server_days.requests + EXCLUDED.requests,
                    uploaded_bytes = server_days.uploaded_bytes + EXCLUDED.uploaded_bytes,
                    downloaded_bytes = server_days.downloaded_bytes + EXCLUDED.downloaded_bytes,
                    failed_sign_ins = server_days.failed_sign_ins + EXCLUDED.failed_sign_ins,
                    used_bytes = EXCLUDED.used_bytes
            )
            INSERT INTO server_traffic AS now
                (at, requests, failed, uploaded_bytes, downloaded_bytes, wrong_sign_ins, timed, busy_ms, slowest_ms)
            SELECT date_bin('5 minutes', NOW(), 'epoch'), $1, $2, $3, $4, $5, $6, $7, $8 WHERE $1 > 0
            ON CONFLICT (at) DO UPDATE SET
                requests = now.requests + EXCLUDED.requests,
                failed = now.failed + EXCLUDED.failed,
                uploaded_bytes = now.uploaded_bytes + EXCLUDED.uploaded_bytes,
                downloaded_bytes = now.downloaded_bytes + EXCLUDED.downloaded_bytes,
                wrong_sign_ins = now.wrong_sign_ins + EXCLUDED.wrong_sign_ins,
                timed = now.timed + EXCLUDED.timed,
                busy_ms = now.busy_ms + EXCLUDED.busy_ms,
                slowest_ms = GREATEST(now.slowest_ms, EXCLUDED.slowest_ms)
            "#,
        )
        .bind(requests)
        .bind(failed)
        .bind(uploaded)
        .bind(downloaded)
        .bind(wrong)
        .bind(timed)
        .bind(busy as f64 / 1000.0)
        .bind(slowest as f64 / 1000.0)
        .execute(&self.0.main.pool)
        .await;
        if let Err(err) = saved {
            tracing::warn!(error = %err, "today's counts were not saved");
        }
    }
}

/// Waits for the next time. False when the server stops first.
async fn every(times: &mut tokio::time::Interval, shutdown: &mut watch::Receiver<bool>) -> bool {
    tokio::select! {
        _ = times.tick() => true,
        _ = shutdown.wait_for(|stop| *stop) => false,
    }
}

/// The whole server: the door, and behind it everybody's drive.
pub fn build_server(people: People) -> Router {
    build_server_with(people, false)
}

/// Also with the page that opens a drive in the browser, if the admin wants it.
pub fn build_server_with(people: People, web_interface: bool) -> Router {
    let in_browser = match web_interface {
        true => Router::new()
            .route("/drive", get(web::page))
            .route("/", get(async || crate::routes::front_page(true).await))
            .layer(at_most(60))
            // It is more than a megabyte, for anybody who asks.
            .layer(middleware::from_fn_with_state(RequestLimiter::new(people.0.limiter.clone(), 60, 1), limit_requests)),
        false => Router::new(),
    };
    let requests = RequestLimiter::new(people.0.limiter.clone(), 60, 1);
    let joining = Router::new()
        .route(JOINING[0], post(join))
        .route(JOINING[1], post(check_invite))
        .layer(middleware::from_fn_with_state(people.0.limiter.clone(), limit_sign_in))
        .layer(at_most(60))
        .layer(middleware::from_fn_with_state(requests, limit_requests))
        .with_state(people.clone());
    // The new device has no session yet, and asks every two seconds whether somebody said yes.
    let asking = RequestLimiter::new(people.0.limiter.clone(), 60, 1);
    let device_links = Router::new()
        .route("/api/v1/device-links", post(device_links::ask))
        .route("/api/v1/device-links/offer", post(device_links::offer))
        .route(
            "/api/v1/device-links/{id}",
            get(device_links::look).put(device_links::answer).delete(device_links::refuse),
        )
        .route("/api/v1/device-links/{id}/collect", post(device_links::collect))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .layer(at_most(60))
        .layer(middleware::from_fn_with_state(asking, limit_requests))
        .with_state(people.clone());
    let shared_folders = shared_folders::routes(people.clone())
        .layer(DefaultBodyLimit::max(256 * 1024))
        .layer(at_most(60))
        .merge(shared_folders::key_routes(people.clone()));
    let for_admin = Router::new()
        .route("/api/v1/people", get(list_people).post(add_person))
        .route("/api/v1/people/{id}", put(change_person))
        .route("/api/v1/people/{id}/invite", post(invite_again))
        .route("/api/v1/people/{id}/email", post(send_invite))
        .route("/api/v1/people/{id}/remove", post(remove_person))
        .route("/api/v1/server", get(server_stats))
        .route("/api/v1/server/health", get(health::server_health))
        .route("/api/v1/mail", get(get_mail).put(put_mail).delete(delete_mail))
        .route("/api/v1/mail/test", post(test_mail))
        .layer(at_most(60))
        .layer(middleware::from_fn_with_state(people.0.main.clone(), require_api_token))
        .layer(middleware::from_fn(admin_only));
    Router::new()
        .route("/join", get(async move || page(&join_page(web_interface))))
        .route("/shared", get(async || page(include_str!("../static/shared.html"))))
        .merge(in_browser)
        .merge(device_links)
        .merge(shared_folders)
        .merge(for_admin)
        .fallback(pass_on)
        .layer(RequestBodyTimeoutLayer::new(BODY_STALL))
        .layer(middleware::from_fn_with_state(people.clone(), count))
        .layer(middleware::from_fn_with_state(Arc::new(Semaphore::new(MAX_AT_ONCE)), limit_at_once))
        // Whether this copy is alive. It never waits for the database or a free place, as starting again
        // would help with neither. Whether it can be of use is what /healthz says.
        .route("/livez", get(async || Json(serde_json::json!({ "status": "ok" }))))
        .layer(middleware::from_fn(web::end_service_workers))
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

pub(crate) async fn ask(router: Router, req: Request) -> Response {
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
    if let Some(folder) = shared_folders::folder_of(req.headers())? {
        return shared_folders::pass_on(people, folder, req).await;
    }
    if let Some(id) = bearer(req.headers()).and_then(person_in_token) {
        let (home, paused) = people.home(id).await?.ok_or(AppError::Unauthorized)?;
        if paused {
            return Err(AppError::Forbidden(PAUSED.to_string()));
        }
        take_details(&home, details_in(&req)).await?;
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
        let home = match people.with_link(link).await? {
            Some(id) => people.home(id).await?,
            None => None,
        };
        return Ok(match home {
            Some((_, true)) => {
                return Err(AppError::NotFound("this link does not work right now".to_string()));
            }
            Some((home, false)) => {
                take_details(&home, details_in(&req)).await?;
                ask(home.router, req).await
            }
            None => ask(main, req).await,
        });
    }
    if leaving {
        let others: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM people WHERE removed_at IS NULL AND owner IS NULL)")
            .fetch_one(&people.0.main.pool)
            .await?;
        if others {
            return Err(AppError::Conflict(
                "other people use this server; remove them first, since nobody else can manage it"
                    .to_string(),
            ));
        }
        let response = ask(main, req).await;
        if response.status() == StatusCode::NO_CONTENT {
            // Nobody else is there, so nobody shares them any more.
            for folder in shared_folders::owned_by(people, ADMIN).await? {
                people.remove(folder).await?;
            }
        }
        return Ok(response);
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
    let home = match person {
        Some(id) => people.home(id).await?,
        None => None,
    };
    let Some((home, paused)) = home else {
        return Ok(ask(main, req).await);
    };
    let response = ask(home.router, req).await;
    // Only somebody with the right password learns this.
    if paused && response.status().is_success() && !path.ends_with("/challenge") {
        return Err(AppError::Forbidden(PAUSED.to_string()));
    }
    Ok(response)
}

/// Counts what goes in and out, for the admin.
async fn count(State(people): State<People>, req: Request, next: Next) -> Response {
    // Also when the request is broken off.
    struct Now<'a>(&'a AtomicU64);
    impl Drop for Now<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Relaxed);
        }
    }

    let path = req.uri().path();
    // Asked by machines, day and night.
    if path == "/healthz" {
        return next.run(req).await;
    }
    let counts = &people.0.counts;
    counts.requests.fetch_add(1, Relaxed);
    counts.all.fetch_add(1, Relaxed);
    counts.requests_now.fetch_add(1, Relaxed);
    let _now = Now(&counts.requests_now);
    let sign_in = path.starts_with("/api/v1/auth/");
    // An upload takes as long as the sender's network, and waiting for changes is meant to take long.
    let timed = *req.method() != Method::PUT && path != "/api/v1/sync/wait";
    if *req.method() == Method::PUT {
        counts.uploaded.fetch_add(req.body().size_hint().lower(), Relaxed);
    }
    let started = Instant::now();
    let response = next.run(req).await;
    if timed {
        let took = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
        counts.timed.fetch_add(1, Relaxed);
        counts.busy_us.fetch_add(took, Relaxed);
        counts.slowest_us.fetch_max(took, Relaxed);
    }
    if response.status().is_server_error() {
        counts.failed.fetch_add(1, Relaxed);
    }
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

/// Where an invitation leads, or the code of another device. What is secret in it is behind the `#`, which
/// browsers keep to themselves.
/// With a way to join without an app, if there is one.
fn join_page(in_browser: bool) -> String {
    let button = if in_browser {
        r#"<p><a class="button quiet" id="browser" href="/drive">Use it in this browser</a></p>"#
    } else {
        ""
    };
    include_str!("../static/join.html").replace("<!-- browser -->", button)
}

fn page(text: &str) -> Response {
    let mut nonce = [0u8; 16];
    fill_random(&mut nonce);
    let nonce = B64.encode(nonce);
    let policy = format!(
        "default-src 'none'; style-src 'nonce-{nonce}'; script-src 'nonce-{nonce}'; base-uri 'none'; \
         form-action 'none'; frame-ancestors 'none'"
    );
    let mut response = (
        [(header::CONTENT_TYPE, "text/html; charset=utf-8")],
        text.replace("__CSP_NONCE__", &nonce),
    )
        .into_response();
    response.headers_mut().insert(
        header::CONTENT_SECURITY_POLICY,
        HeaderValue::from_str(&policy).expect("only letters and signs that are allowed"),
    );
    response
}

async fn invited(pool: &Tables, code: &str) -> Result<Uuid, AppError> {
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
    headers: HeaderMap,
    Json(mut req): Json<RegisterRequest>,
) -> Result<Response, AppError> {
    let account_id = validate_account_id(&req.account_id)?;
    let Some(code) = req.starting_password.take() else {
        return Err(AppError::Conflict(
            "this server is in use already; ask its admin for an invitation".to_string(),
        ));
    };
    let main = &people.0.main.pool;
    let _turn = people.0.joining.lock().await;
    let mut turn = main.begin().await?;
    one_at_a_time(&mut turn, JOIN_LOCK_KEY).await?;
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
    let home = people.make_home(id).await?;
    let body = serde_json::to_vec(&req).map_err(|err| AppError::BadRequest(err.to_string()))?;
    let mut made = Request::post(JOINING[0]).header(header::CONTENT_TYPE, "application/json");
    if web::is_browser(&headers) {
        made = made.header(web::BROWSER_HEADER, "1");
    }
    let made = made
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
        people.0.homes.write().unwrap().insert(id, home);
        tracing::info!(person = %id, "somebody joined");
        return Ok(response);
    }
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

async fn activity(main: &Tables, schema: &str) -> Result<Activity, sqlx::Error> {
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
        used_bytes: Option<i64>,
        created_at: DateTime<Utc>,
        joined_at: Option<DateTime<Utc>>,
        invite_expires_at: Option<DateTime<Utc>>,
        paused: bool,
    }
    let main = &people.0.main.pool;
    let rows: Vec<Row> = sqlx::query_as(
        r#"
        SELECT id, encrypted_label, limit_bytes, created_at, joined_at, invite_expires_at, paused,
               -- With the folders that they share, as those count for them.
               (SELECT SUM(used_bytes)::BIGINT FROM drive_sizes JOIN people drive USING (id)
                WHERE drive.id = person.id OR drive.owner = person.id) AS used_bytes
        FROM people person WHERE removed_at IS NULL AND owner IS NULL ORDER BY created_at, id
        "#,
    )
    .fetch_all(main)
    .await?;
    let mut list = Vec::with_capacity(rows.len());
    for row in rows {
        let activity = match row.joined_at {
            Some(_) => match activity(main, &schema(row.id)).await {
                // Removed in the meantime.
                Err(err) if is_gone(&err) => continue,
                activity => activity?,
            },
            None => Activity::default(),
        };
        let time = |at: DateTime<Utc>| at.timestamp_millis();
        list.push(Person {
            id: row.id,
            encrypted_label_b64: B64.encode(&row.encrypted_label),
            limit_bytes: row.limit_bytes.map(i64::unsigned_abs),
            used_bytes: row.used_bytes.unwrap_or_default().unsigned_abs(),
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
    .bind(new_id(req.id)?)
    .bind(label(&req.encrypted_label_b64)?)
    .bind(limit(req.limit_bytes)?)
    .execute(&people.0.main.pool)
    .await?;
    if added.rows_affected() == 0 {
        return Err(AppError::Conflict("this person is there already".to_string()));
    }
    Ok((StatusCode::CREATED, Json(new_invite(&people.0.main.pool, req.id).await?)))
}

/// An id that an app made for somebody or something new. That of the admin's drive is not in "people", so nothing
/// else would say that it is taken.
pub(crate) fn new_id(id: Uuid) -> Result<Uuid, AppError> {
    if id == ADMIN { Err(AppError::BadRequest("this id cannot be used".to_string())) } else { Ok(id) }
}

async fn new_invite(main: &Tables, id: Uuid) -> Result<Invitation, AppError> {
    let starting_password = random_password();
    let expires_at: DateTime<Utc> = sqlx::query_scalar(
        r#"
        UPDATE people SET invite_hash = $2, invite_expires_at = NOW() + make_interval(days => $3)
        WHERE id = $1 AND joined_at IS NULL AND removed_at IS NULL AND owner IS NULL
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
    // Holds for the next request, whichever copy of the server gets it.
    let changed = sqlx::query(
        r#"
        UPDATE people SET encrypted_label = $2, limit_bytes = $3, paused = $4
        WHERE id = $1 AND removed_at IS NULL AND owner IS NULL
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
    // A shared folder belongs to its owner, and goes with them.
    let is_person: bool = sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM people WHERE id = $1 AND owner IS NULL)")
        .bind(id)
        .fetch_one(&people.0.main.pool)
        .await?;
    if !is_person {
        return Err(AppError::NotFound("nobody like that is on this server".to_string()));
    }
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
        FROM people WHERE removed_at IS NULL AND owner IS NULL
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
    let (disk_free, disk_total) = space(main).await?;
    let machine = run_blocking(|| Ok(Machine::look())).await?;
    let backups = main.blobs.backups();
    Ok(Json(ServerStats {
        server_version: VERSION.clone(),
        uptime_seconds: people.0.started.elapsed().as_secs(),
        people: joined.unsigned_abs(),
        invited: invited.unsigned_abs(),
        admin_used_bytes: main.blobs.room().look(&main.pool).await?.used,
        used_bytes: people.used_by_all().await?,
        database_bytes: database.unsigned_abs(),
        disk_free_bytes: disk_free,
        disk_total_bytes: disk_total,
        memory_free_bytes: machine.memory_free,
        memory_total_bytes: machine.memory_total,
        load: machine.load,
        processors: machine::processors(),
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
    fn nobody_gets_the_id_of_the_admins_drive() {
        assert!(new_id(ADMIN).is_err());
        let id = Uuid::new_v4();
        assert_eq!(new_id(id).unwrap(), id);
    }

    #[test]
    fn only_what_is_stored_takes_room() {
        let says = |length: Option<&str>, method: Method, path: &str| {
            let request = Request::builder().method(method).uri(path);
            let request = length.into_iter().fold(request, |request, length| request.header("content-length", length));
            details_in(&request.body(Body::empty()).unwrap())
        };
        let size = |method: Method, path: &str| says(Some("5"), method, path);
        assert_eq!(size(Method::POST, "/api/v1/nodes"), Some(5));
        // What nobody would take is not counted, as anybody can say it.
        for (path, most) in [
            ("/api/v1/nodes", MAX_COMMIT_BODY_BYTES),
            ("/api/v1/auth/new-keys", MAX_COMMIT_BODY_BYTES),
            ("/api/v1/shares", MAX_JSON_BODY_BYTES),
            ("/api/v1/request/x/uploads", MAX_JSON_BODY_BYTES),
        ] {
            assert_eq!(says(Some("18446744073709551615"), Method::POST, path), Some(most), "{path}");
            for unknown in [None, Some("-1"), Some("a lot")] {
                assert_eq!(says(unknown, Method::POST, path), Some(MAX_JSON_BODY_BYTES), "{path}");
            }
        }
        for (method, path) in [(Method::POST, "/api/v1/nodes/whole"), (Method::POST, "/api/v1/photo-previews"), (Method::GET, "/api/v1/nodes")] {
            assert_eq!(size(method, path), None, "{path}");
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
}
