//! Tests for waiting on changes. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test live -- --ignored`

use std::time::{Duration, Instant};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{build_router_with, live::Live, Access, AppState, BlobStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tokio::task::JoinHandle;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";
/// Far less than the 25 seconds a wait takes when nothing wakes it.
const SOON: Duration = Duration::from_secs(5);

fn server(pool: PgPool) -> (Router, Live) {
    let live = Live::default();
    let state = AppState {
        pool: pool.into(),
        // Only folders are committed, so nothing is stored here.
        blobs: BlobStore::new(std::env::temp_dir(), 1024),
        api_token: TOKEN.to_string(),
    };
    let access = Access {
        live: live.clone(),
        ..Access::default()
    };
    (build_router_with(state, access), live)
}

async fn send(app: Router, method: Method, uri: &str, body: Value) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .header("authorization", format!("Bearer {TOKEN}"))
        .body(Body::from(body.to_string()))
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    let status = resp.status();
    let bytes = resp.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn wait(app: &Router, since: i64) -> (StatusCode, Value) {
    let uri = format!("/api/v1/sync/wait?since={since}");
    send(app.clone(), Method::GET, &uri, Value::Null).await
}

/// Start waiting, and check that no answer comes while nothing happens.
async fn start_waiting(app: &Router, since: i64) -> JoinHandle<(StatusCode, Value)> {
    let app = app.clone();
    let waiting = tokio::spawn(async move { wait(&app, since).await });
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(!waiting.is_finished());
    waiting
}

async fn answer(waiting: JoinHandle<(StatusCode, Value)>) -> (StatusCode, Value) {
    tokio::time::timeout(SOON, waiting)
        .await
        .expect("not woken")
        .unwrap()
}

fn latest(seq: i64) -> (StatusCode, Value) {
    (StatusCode::OK, json!({ "latest_seq": seq }))
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn every_waiter_hears_of_a_commit_and_a_delete(pool: PgPool) {
    let (app, _) = server(pool);
    assert_eq!(wait(&app, -1).await, latest(0));

    let node = Uuid::new_v4();
    let first = start_waiting(&app, 0).await;
    let second = start_waiting(&app, 0).await;
    let body = json!({
        "id": node, "is_dir": true, "version": 1, "encrypted_meta_b64": "AAAA", "chunks": []
    });
    let (status, _) = send(app.clone(), Method::POST, "/api/v1/nodes", body).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer(first).await, latest(1));
    assert_eq!(answer(second).await, latest(1));

    let waiting = start_waiting(&app, 1).await;
    let uri = format!("/api/v1/nodes/{node}");
    let (status, _) = send(app.clone(), Method::DELETE, &uri, Value::Null).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert_eq!(answer(waiting).await, latest(2));

    // A device that is behind is answered at once.
    let behind = tokio::time::timeout(SOON, wait(&app, 0)).await.unwrap();
    assert_eq!(behind, latest(2));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_quiet_wait_ends_by_itself(pool: PgPool) {
    let (app, _) = server(pool);
    let started = Instant::now();
    assert_eq!(wait(&app, 0).await, latest(0));
    assert!(started.elapsed() >= Duration::from_secs(25));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn stopping_releases_waiters(pool: PgPool) {
    let (app, live) = server(pool);
    let waiting = start_waiting(&app, 0).await;
    live.stop();
    assert_eq!(answer(waiting).await.0, StatusCode::SERVICE_UNAVAILABLE);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn waiting_needs_a_token(pool: PgPool) {
    let (app, _) = server(pool);
    let req = Request::builder()
        .uri("/api/v1/sync/wait?since=-1")
        .body(Body::empty())
        .unwrap();
    let resp = app.oneshot(req).await.unwrap();
    assert_eq!(resp.status(), StatusCode::UNAUTHORIZED);
}
