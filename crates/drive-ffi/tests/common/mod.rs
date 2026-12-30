//! A real server on a free port, for tests of the real client.

use std::path::{Path, PathBuf};

use axum::Router;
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
    let password = drive_server::admin_login::make(&pool).await.unwrap().unwrap();
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let state = AppState { pool, blobs, api_token: TOKEN.to_string() };
    let access = Access { needs_admin_login: true, ..Access::default() };
    let people = drive_server::People::open(state, access, dir.0.join("data"), 4 << 20).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, drive_server::build_server(people)).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path, &password)).await.unwrap();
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
    let state = AppState { pool, blobs, api_token: TOKEN.to_string() };
    let app = front(build_router_with(state, access));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path)).await.unwrap();
}
