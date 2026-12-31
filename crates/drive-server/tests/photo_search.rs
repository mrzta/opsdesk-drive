//! The sealed packs for searching photos. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test photo_search -- --ignored`

use std::{path::PathBuf, time::Duration};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{backup, build_router, run_gc_once, AppState, BlobStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const PACKS: &str = "/api/v1/photo-search/packs";
const CONTENTS: &[u8] = b"sealed pack";

struct Server {
    app: Router,
    pool: PgPool,
    data: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data);
    }
}

impl Server {
    fn new(pool: PgPool) -> Self {
        let data = std::env::temp_dir().join(format!("opsdesk-packs-{}", Uuid::new_v4()));
        let app = build_router(AppState {
            pool: pool.clone().into(),
            blobs: BlobStore::new(data.join("data"), 1024),
            api_token: "token".to_string(),
        });
        Self { app, pool, data }
    }

    async fn send(&self, method: Method, uri: &str, token: &str, body: Body) -> (StatusCode, Value) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(body)
            .unwrap();
        let resp = self.app.clone().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn blob(&self) -> Uuid {
        let id = Uuid::new_v4();
        assert_eq!(self.put_blob(id).await, StatusCode::CREATED);
        id
    }

    async fn put_blob(&self, id: Uuid) -> StatusCode {
        self.send(Method::PUT, &format!("/api/v1/blobs/{id}"), "token", Body::from(CONTENTS)).await.0
    }

    async fn change(&self, add: &[Uuid], replaces: &[Uuid]) -> StatusCode {
        let add: Vec<Value> =
            add.iter().map(|id| json!({ "id": id, "size_bytes": CONTENTS.len() })).collect();
        let body = json!({ "add": add, "replaces": replaces }).to_string();
        self.send(Method::POST, PACKS, "token", Body::from(body)).await.0
    }

    async fn packs(&self) -> Vec<Uuid> {
        let (status, list) = self.send(Method::GET, PACKS, "token", Body::empty()).await;
        assert_eq!(status, StatusCode::OK);
        let id = |pack: &Value| pack["id"].as_str().unwrap().parse().unwrap();
        list.as_array().unwrap().iter().map(id).collect()
    }

    /// Clean up as if everything was stored long ago.
    async fn clean_up(&self) -> u64 {
        run_gc_once(&self.pool, &BlobStore::new(self.data.join("data"), 1024), Duration::ZERO).await.unwrap().blobs_deleted
    }
}

const DONE: StatusCode = StatusCode::NO_CONTENT;

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn joining_packs_happens_once_or_not_at_all(pool: PgPool) {
    let server = Server::new(pool);
    let (a, b, c) = (server.blob().await, server.blob().await, server.blob().await);
    for id in [a, b, c] {
        assert_eq!(server.change(&[id], &[]).await, DONE);
        // As after an answer that was lost.
        assert_eq!(server.change(&[id], &[]).await, DONE);
    }
    assert_eq!(server.packs().await, [a, b, c]);

    // Two devices join overlapping packs at the same time.
    let (one, two) = (server.blob().await, server.blob().await);
    let (ones, twos) = ([a, b], [b, c]);
    let (one_new, two_new) = ([one], [two]);
    let (first, second) =
        tokio::join!(server.change(&one_new, &ones), server.change(&two_new, &twos));
    let (winner, gone, left) = if first == DONE { (one, ones, c) } else { (two, twos, a) };
    assert_eq!([first, second].iter().filter(|status| **status == DONE).count(), 1);
    assert!([first, second].contains(&StatusCode::CONFLICT));
    let packs = server.packs().await;
    assert_eq!(packs.len(), 2);
    assert!(packs.contains(&winner) && packs.contains(&left));
    // The same request again still succeeds, and changes nothing.
    assert_eq!(server.change(&[winner], &gone).await, DONE);
    assert_eq!(server.packs().await.len(), 2);

    // Nor does one with something wrong in it.
    let extra = server.blob().await;
    let refused = [
        (vec![Uuid::new_v4()], vec![], StatusCode::CONFLICT),
        (vec![extra, Uuid::new_v4()], vec![left], StatusCode::CONFLICT),
        (vec![extra], vec![Uuid::new_v4()], StatusCode::CONFLICT),
        (vec![extra, extra], vec![], StatusCode::BAD_REQUEST),
        (vec![extra], vec![extra], StatusCode::BAD_REQUEST),
        (vec![extra], vec![left, left], StatusCode::BAD_REQUEST),
    ];
    for (add, replaces, status) in refused {
        assert_eq!(server.change(&add, &replaces).await, status);
        assert_eq!(server.packs().await, packs);
    }
    // Without new ones: what was in them is no longer wanted.
    assert_eq!(server.change(&[], &[left]).await, DONE);
    assert_eq!(server.packs().await, [winner]);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn packs_stay_as_long_as_they_are_listed(pool: PgPool) {
    let server = Server::new(pool);
    let (kept, unused) = (server.blob().await, server.blob().await);
    assert_eq!(server.change(&[kept], &[]).await, DONE);
    assert_eq!(server.clean_up().await, 1);
    let get = |id: Uuid| format!("/api/v1/blobs/{id}");
    assert_eq!(server.send(Method::GET, &get(kept), "token", Body::empty()).await.0, StatusCode::OK);
    assert_eq!(server.send(Method::GET, &get(unused), "token", Body::empty()).await.0, StatusCode::NOT_FOUND);
    // Nobody puts something else in its place.
    assert_eq!(server.put_blob(kept).await, StatusCode::CONFLICT);
    let (_, usage) = server.send(Method::GET, "/api/v1/usage", "token", Body::empty()).await;
    assert_eq!(usage["used_bytes"], CONTENTS.len());

    // In a backup, with its contents.
    let dir = server.data.join("backup");
    backup::prepare(&dir).await.unwrap();
    let made = backup::make(&server.pool, &BlobStore::new(server.data.join("data"), 1024), &dir, 30).await.unwrap();
    assert_eq!((made.blobs, made.missing), (1, 0));
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(&server.pool).await.unwrap();
    drive_server::run_migrations(&server.pool).await.unwrap();
    std::fs::remove_dir_all(server.data.join("data")).unwrap();
    backup::restore(&server.pool, &BlobStore::new(server.data.join("data"), 1024), &dir, None).await.unwrap();
    assert_eq!(server.packs().await, [kept]);
    assert_eq!(server.send(Method::GET, &get(kept), "token", Body::empty()).await.0, StatusCode::OK);

    assert_eq!(server.send(Method::DELETE, PACKS, "token", Body::empty()).await.0, DONE);
    assert!(server.packs().await.is_empty());
    assert_eq!(server.clean_up().await, 1);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn packs_need_a_sign_in(pool: PgPool) {
    let server = Server::new(pool);
    let id = server.blob().await;
    assert_eq!(server.change(&[id], &[]).await, DONE);
    let body = || Body::from(json!({ "add": [], "replaces": [id] }).to_string());
    for (method, body) in [
        (Method::GET, Body::empty()),
        (Method::POST, body()),
        (Method::DELETE, Body::empty()),
    ] {
        assert_eq!(server.send(method, PACKS, "wrong", body).await.0, StatusCode::UNAUTHORIZED);
    }
    assert_eq!(server.packs().await, [id]);
}
