//! A real server on a free port, for tests of the real client.

use std::path::{Path, PathBuf};

use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use uuid::Uuid;

pub const TOKEN: &str = "test-token";

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub async fn with_server(pool: PgPool, scenario: fn(&str, &Path)) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let app = build_router(AppState {
        pool,
        blobs,
        api_token: TOKEN.to_string(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path)).await.unwrap();
}
