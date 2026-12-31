//! Sealed small pictures, and the date when an item was added. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test photo_previews -- --ignored`

use std::time::Duration;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{build_router, run_gc_once, AppState, BlobStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const PREVIEWS: &str = "/api/v1/photo-previews";

struct Server(Router);

impl Server {
    async fn send(&self, method: Method, uri: &str, token: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
        let req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json")
            .header("authorization", format!("Bearer {token}"))
            .body(Body::from(body))
            .unwrap();
        let resp = self.0.clone().oneshot(req).await.unwrap();
        (resp.status(), resp.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    async fn commit(&self, id: Uuid, version: u64, is_dir: bool) -> Value {
        self.commit_with(id, version, is_dir, &[]).await
    }

    async fn piece(&self) -> Uuid {
        let id = Uuid::new_v4();
        let stored = self.send(Method::PUT, &format!("/api/v1/blobs/{id}"), "token", b"piece".to_vec()).await;
        assert!(stored.0.is_success());
        id
    }

    async fn commit_with(&self, id: Uuid, version: u64, is_dir: bool, pieces: &[Uuid]) -> Value {
        let chunks: Vec<Value> = pieces
            .iter()
            .enumerate()
            .map(|(at, id)| json!({ "chunk_index": at, "blob_id": id, "size_bytes": 5 }))
            .collect();
        let body = json!({
            "id": id, "parent_id": null, "is_dir": is_dir, "encrypted_meta_b64": "c2VhbGVk",
            "version": version, "chunks": chunks,
        });
        let (status, answer) =
            self.send(Method::POST, "/api/v1/nodes", "token", body.to_string().into_bytes()).await;
        assert!(status.is_success(), "{status}: {}", String::from_utf8_lossy(&answer));
        serde_json::from_slice(&answer).unwrap()
    }

    async fn put(&self, id: Uuid, sealed: &[u8]) -> StatusCode {
        self.send(Method::PUT, &format!("{PREVIEWS}/{id}"), "token", sealed.to_vec()).await.0
    }

    async fn fetch(&self, ids: &[Uuid]) -> (StatusCode, Vec<u8>) {
        self.send(Method::POST, PREVIEWS, "token", json!({ "ids": ids }).to_string().into_bytes()).await
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn previews_come_and_go_with_their_files(pool: PgPool) {
    let data = std::env::temp_dir().join(format!("opsdesk-previews-{}", Uuid::new_v4()));
    let server = Server(build_router(AppState {
        pool: pool.clone().into(),
        blobs: BlobStore::new(&data, 1024),
        api_token: "token".to_string(),
    }));
    let (photo, other, folder) = (Uuid::new_v4(), Uuid::new_v4(), Uuid::new_v4());
    server.commit(photo, 1, false).await;
    server.commit(other, 1, false).await;
    server.commit(folder, 1, true).await;

    assert_eq!(server.put(photo, b"first").await, StatusCode::NO_CONTENT);
    assert_eq!(server.put(photo, b"sealed").await, StatusCode::NO_CONTENT);
    assert_eq!(server.put(folder, b"sealed").await, StatusCode::NOT_FOUND);
    assert_eq!(server.put(Uuid::new_v4(), b"sealed").await, StatusCode::NOT_FOUND);
    assert_eq!(server.put(photo, b"").await, StatusCode::BAD_REQUEST);
    assert_eq!(server.put(other, &[1; 70_000]).await, StatusCode::PAYLOAD_TOO_LARGE);

    let (status, answer) = server.fetch(&[photo, other, Uuid::new_v4()]).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(answer, [photo.as_bytes(), &6u32.to_be_bytes()[..], b"sealed"].concat());
    assert_eq!(server.fetch(&[photo; 121]).await.0, StatusCode::BAD_REQUEST);
    let (_, list) = server.send(Method::GET, PREVIEWS, "token", Vec::new()).await;
    assert_eq!(serde_json::from_slice::<Vec<Uuid>>(&list).unwrap(), [photo]);
    for method in [Method::GET, Method::POST] {
        let body = json!({ "ids": [photo] }).to_string().into_bytes();
        assert_eq!(server.send(method, PREVIEWS, "wrong", body).await.0, StatusCode::UNAUTHORIZED);
    }

    // Counted like everything else, there while the file is in the trash, and gone with it.
    let (_, usage) = server.send(Method::GET, "/api/v1/usage", "token", Vec::new()).await;
    assert_eq!(serde_json::from_slice::<Value>(&usage).unwrap()["used_bytes"], 6);
    let trash = server.send(Method::DELETE, &format!("/api/v1/nodes/{photo}"), "token", Vec::new()).await;
    assert!(trash.0.is_success());
    assert!(!server.fetch(&[photo]).await.1.is_empty());
    let gone = server.send(Method::DELETE, &format!("/api/v1/trash/{photo}"), "token", Vec::new()).await;
    assert!(gone.0.is_success());
    assert!(server.fetch(&[photo]).await.1.is_empty());
    assert_eq!(server.put(photo, b"again").await, StatusCode::NOT_FOUND);
    let _ = std::fs::remove_dir_all(data);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_preview_goes_with_the_contents_and_is_cleaned_up(pool: PgPool) {
    let data = std::env::temp_dir().join(format!("opsdesk-previews-{}", Uuid::new_v4()));
    let server = Server(build_router(AppState {
        pool: pool.clone().into(),
        blobs: BlobStore::new(&data, 1024),
        api_token: "token".to_string(),
    }));
    let photo = Uuid::new_v4();
    let (first, second) = (server.piece().await, server.piece().await);
    server.commit_with(photo, 1, false, &[first]).await;
    assert_eq!(server.put(photo, b"one").await, StatusCode::NO_CONTENT);
    assert_eq!(server.put(photo, b"two").await, StatusCode::NO_CONTENT);
    // Another name or star, with the same pieces.
    server.commit_with(photo, 2, false, &[first]).await;
    let clean_up = || async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        run_gc_once(&pool, &BlobStore::new(&data, 1024), Duration::ZERO).await.unwrap().blobs_deleted
    };
    // The replaced one and the piece that nothing uses yet.
    assert_eq!(clean_up().await, 2);
    assert!(server.fetch(&[photo]).await.1.ends_with(b"two"));

    // Made from contents that are no longer there.
    let late = format!("{PREVIEWS}/{photo}?contents_at=5");
    assert_eq!(server.send(Method::PUT, &late, "token", b"late".to_vec()).await.0, StatusCode::CONFLICT);
    let second = { let _ = second; server.piece().await };
    server.commit_with(photo, 3, false, &[second]).await;
    assert!(server.fetch(&[photo]).await.1.is_empty());
    let (_, list) = server.send(Method::GET, PREVIEWS, "token", Vec::new()).await;
    assert_eq!(list, b"[]");
    // With the late one, which was never needed.
    assert!(clean_up().await >= 1);

    // One that the disk lost is no longer said to be there.
    assert_eq!(server.put(photo, b"three").await, StatusCode::NO_CONTENT);
    std::fs::remove_dir_all(data.join("blobs")).unwrap();
    assert!(server.fetch(&[photo]).await.1.is_empty());
    let (_, list) = server.send(Method::GET, PREVIEWS, "token", Vec::new()).await;
    assert_eq!(list, b"[]");
    let _ = std::fs::remove_dir_all(data);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_item_keeps_the_date_when_it_came(pool: PgPool) {
    let server = Server(build_router(AppState {
        pool: pool.clone().into(),
        blobs: BlobStore::new(std::env::temp_dir().join(format!("opsdesk-dates-{}", Uuid::new_v4())), 1024),
        api_token: "token".to_string(),
    }));
    let id = Uuid::new_v4();
    server.commit(id, 1, false).await;
    sqlx::query("UPDATE nodes SET created_at = to_timestamp(1000), updated_at = to_timestamp(1000), contents_at = to_timestamp(1000)")
        .execute(&pool)
        .await
        .unwrap();
    server.commit(id, 2, false).await;
    for uri in ["/api/v1/nodes".to_string(), format!("/api/v1/nodes/{id}")] {
        let (_, answer) = server.send(Method::GET, &uri, "token", Vec::new()).await;
        let answer: Value = serde_json::from_slice(&answer).unwrap();
        let node = answer.get(0).unwrap_or(&answer);
        assert_eq!(node["created_at"], 1000);
        // A new name is no new content.
        assert_eq!(node["contents_at"], 1000);
        assert!(node["updated_at"].as_i64().unwrap() > 1000);
    }
    let piece = server.piece().await;
    server.commit_with(id, 3, false, &[piece]).await;
    let (_, answer) = server.send(Method::GET, &format!("/api/v1/nodes/{id}"), "token", Vec::new()).await;
    let answer: Value = serde_json::from_slice(&answer).unwrap();
    assert!(answer["contents_at"].as_i64().unwrap() > 1000);
}
