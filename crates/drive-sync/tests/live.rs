//! Waiting on a real server for changes. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync --test live -- --ignored`
#![cfg(not(windows))]

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::IntoResponse,
    Router,
};
use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::vault::Vault;
use sqlx::PgPool;
use uuid::Uuid;

/// Serve `router` on a real port, then run `test` with a vault on it.
async fn with_vault(router: Router, test: impl FnOnce(Vault) + Send + 'static) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    tokio::task::spawn_blocking(move || {
        let app = DriveClient::new(url.clone(), Some("token".into()), "pw".into()).unwrap();
        app.init_keystore(false).unwrap();
        test(Vault::unlock(&url, "token", "pw").unwrap());
    })
    .await
    .unwrap();
}

fn router(pool: PgPool, data: &tempfile::TempDir) -> Router {
    build_router(AppState {
        pool,
        blobs: BlobStore::new(data.path(), 1024),
        api_token: "token".to_string(),
    })
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_vault_hears_of_changes(pool: PgPool) {
    let data = tempfile::tempdir().unwrap();
    with_vault(router(pool, &data), |vault| {
        assert_eq!(vault.wait_for_change(-1).unwrap(), Some(0));
        vault.put_folder(Uuid::new_v4(), None, "Photos").unwrap();
        assert_eq!(vault.wait_for_change(0).unwrap(), Some(1));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_older_server_is_recognised(pool: PgPool) {
    let data = tempfile::tempdir().unwrap();
    // Answers as a server without the route would.
    let older = router(pool, &data).layer(middleware::from_fn(
        |req: Request, next: Next| async move {
            if req.uri().path() == "/api/v1/sync/wait" {
                StatusCode::NOT_FOUND.into_response()
            } else {
                next.run(req).await
            }
        },
    ));
    with_vault(older, |vault| {
        assert_eq!(vault.wait_for_change(-1).unwrap(), None);
        assert_eq!(vault.latest_change().unwrap(), 0);
    })
    .await;
}
