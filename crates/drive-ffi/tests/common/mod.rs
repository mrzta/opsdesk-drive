//! A real server on a free port, for tests of the real client.

use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
};

use axum::{
    extract::Request,
    http::{Method, StatusCode},
    middleware::{from_fn, Next},
    response::IntoResponse,
    Router,
};
use drive_server::{build_router_with, Access, AppState, BlobStore};
use sqlx::PgPool;
use uuid::Uuid;

pub const TOKEN: &str = "test-token";

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[allow(dead_code)]
pub async fn with_server(pool: PgPool, scenario: impl FnOnce(&str, &Path) + Send + 'static) {
    serve(pool, Access::default(), |app| app, scenario).await;
}

/// A server with something in front of it, such as what makes it answer like an earlier release.
#[allow(dead_code)]
pub async fn with_server_behind(
    pool: PgPool,
    front: impl FnOnce(Router) -> Router,
    scenario: impl FnOnce(&str, &Path) + Send + 'static,
) {
    serve(pool, Access::default(), front, scenario).await;
}

/// A server as people have it, which only lets its owner in, with the starting password.
#[allow(dead_code)]
pub async fn with_new_server(pool: PgPool, scenario: fn(&str, &Path, &str)) {
    let password = drive_server::admin_login::make(&pool).await.unwrap().unwrap();
    let access = Access { needs_admin_login: true, ..Access::default() };
    serve(pool, access, |app| app, move |server, dir| scenario(server, dir, &password)).await;
}

/// The server as it really runs, with the starting password of its admin.
#[allow(dead_code)]
pub async fn with_whole_server(pool: PgPool, scenario: fn(&str, &Path, &str)) {
    with_hostile_server(pool, move |server, dir, password, _| scenario(server, dir, password)).await;
}

/// What somebody can do who controls the server.
#[allow(dead_code)]
pub struct Hostile {
    database: PgPool,
    runtime: tokio::runtime::Handle,
    only_says_yes: Arc<AtomicBool>,
    between: Arc<Mutex<Vec<(&'static str, String)>>>,
}

#[allow(dead_code)]
impl Hostile {
    pub fn sql(&self, sql: &str) {
        let sql = sqlx::raw_sql(sqlx::AssertSqlSafe(sql.to_string())).execute(&self.database);
        self.runtime.block_on(sql).unwrap();
    }

    /// From now on, a new key for a shared folder is answered with 204, and nothing else happens.
    pub fn only_says_yes(&self, on: bool) {
        self.only_says_yes.store(on, SeqCst);
    }

    /// From now on, each answer about a path that ends like this is followed by these statements, so that the next one
    /// can say something else.
    pub fn changes_between(&self, answers: Vec<(&'static str, String)>) {
        *self.between.lock().unwrap() = answers;
    }
}

/// The same, with a way to change its database, as somebody could who controls the server.
#[allow(dead_code)]
pub async fn with_hostile_server(
    pool: PgPool,
    scenario: impl FnOnce(&str, &Path, &str, &dyn Fn(&str)) + Send + 'static,
) {
    with_lying_server(pool, move |server, dir, password, hostile| scenario(server, dir, password, &|sql| hostile.sql(sql))).await;
}

/// And with answers that are not true.
#[allow(dead_code)]
pub async fn with_lying_server(pool: PgPool, scenario: impl FnOnce(&str, &Path, &str, &Hostile) + Send + 'static) {
    let (only_says_yes, between) = (Arc::new(AtomicBool::new(false)), Arc::default());
    let hostile = Hostile {
        database: pool.clone(),
        runtime: tokio::runtime::Handle::current(),
        only_says_yes: only_says_yes.clone(),
        between: Arc::clone(&between),
    };
    let database = pool.clone();
    let front = move |request: Request, next: Next| {
        let path = request.uri().path();
        let is_lie = only_says_yes.load(SeqCst) && request.method() == Method::POST && path.ends_with("/keys");
        let then = between.lock().unwrap().iter().find(|(end, _)| path.ends_with(end)).map(|(_, then)| then.clone());
        let database = database.clone();
        async move {
            let answer = if is_lie { StatusCode::NO_CONTENT.into_response() } else { next.run(request).await };
            if let Some(then) = then {
                sqlx::raw_sql(sqlx::AssertSqlSafe(then)).execute(&database).await.unwrap();
            }
            answer
        }
    };
    let password = drive_server::admin_login::make(&pool).await.unwrap().unwrap();
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let state = AppState { pool: pool.into(), blobs, api_token: TOKEN.to_string() };
    let access = Access { needs_admin_login: true, ..Access::default() };
    let people = drive_server::People::open(state, access).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    let app = drive_server::build_server(people).layer(from_fn(front));
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path, &password, &hostile)).await.unwrap();
}

async fn serve(
    pool: PgPool,
    access: Access,
    front: impl FnOnce(Router) -> Router,
    scenario: impl FnOnce(&str, &Path) + Send + 'static,
) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let state = AppState { pool: pool.into(), blobs, api_token: TOKEN.to_string() };
    let app = front(build_router_with(state, access));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path)).await.unwrap();
}
