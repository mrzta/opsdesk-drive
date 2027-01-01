//! A server with several people, for tests. It runs as two copies that answer in turns, so that anything one of
//! them keeps to itself shows up as a test that fails.
#![allow(dead_code)]

use std::{
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering::Relaxed},
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use drive_server::{admin_login, build_server, limits::SignInLimiter, Access, AppState, BlobStore, People};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const SALT: &str = "AAAAAAAAAAAAAAAAAAAAAA==";

pub struct Server {
    pub copies: Vec<(Router, People)>,
    next: AtomicUsize,
    pub pool: PgPool,
    pub dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One copy of a server, behind this many proxies.
pub async fn open_copy(pool: &PgPool, dir: &PathBuf, proxies: usize) -> (Router, People) {
    open_copy_with(pool, BlobStore::new(dir, 1 << 20), proxies).await
}

pub async fn open_copy_with(pool: &PgPool, blobs: BlobStore, proxies: usize) -> (Router, People) {
    blobs.init().await.unwrap();
    let state = AppState { pool: pool.clone().into(), blobs, api_token: "test-token".to_string() };
    let access =
        Access { needs_admin_login: true, limiter: SignInLimiter::new(proxies), ..Access::default() };
    let people = People::open(state, access).await.unwrap();
    (build_server(people.clone()), people)
}

pub async fn open_copies(pool: &PgPool, dir: PathBuf, how_many: usize) -> Server {
    let copies = futures_util::future::join_all((0..how_many).map(|_| open_copy(pool, &dir, 0))).await;
    Server { copies, next: AtomicUsize::new(0), pool: pool.clone(), dir }
}

/// Two copies that keep the pieces in this store.
pub async fn open_with(pool: &PgPool, blobs: BlobStore, dir: PathBuf) -> Server {
    let copies = futures_util::future::join_all((0..2).map(|_| open_copy_with(pool, blobs.clone(), 0))).await;
    Server { copies, next: AtomicUsize::new(0), pool: pool.clone(), dir }
}

pub async fn open(pool: &PgPool, dir: PathBuf) -> Server {
    open_copies(pool, dir, 2).await
}

pub async fn new_server(pool: &PgPool) -> Server {
    open(pool, std::env::temp_dir().join(format!("opsdesk-people-{}", Uuid::new_v4()))).await
}

impl Server {
    /// Asks the copy whose turn it is.
    pub async fn raw(&self, method: Method, path: &str, token: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
        self.ask(self.next.fetch_add(1, Relaxed), method, path, token, body).await
    }

    pub async fn ask(
        &self,
        copy: usize,
        method: Method,
        path: &str,
        token: &str,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("host", "drive.example.com")
            .header("content-length", body.len());
        if !token.is_empty() {
            request = request.header("authorization", format!("Bearer {token}"));
        }
        if body.first() == Some(&b'{') || body.first() == Some(&b'[') {
            request = request.header("content-type", "application/json");
        }
        let app = self.copies[copy % self.copies.len()].0.clone();
        let response = app.oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
        let status = response.status();
        (status, response.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    /// In a shared folder.
    pub async fn in_folder(&self, folder: Uuid, method: Method, path: &str, token: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
        self.with_key(1, folder, method, path, token, body).await
    }

    /// For an app that knows this one of the keys that the folder has had.
    pub async fn with_key(
        &self,
        key: i64,
        folder: Uuid,
        method: Method,
        path: &str,
        token: &str,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut request = Request::builder()
            .method(method)
            .uri(path)
            .header("content-length", body.len())
            .header("authorization", format!("Bearer {token}"))
            .header("x-opsdesk-folder", folder.to_string())
            .header("x-opsdesk-folder-key", key);
        if body.first() == Some(&b'{') {
            request = request.header("content-type", "application/json");
        }
        let app = self.copies[self.next.fetch_add(1, Relaxed) % self.copies.len()].0.clone();
        let response = app.oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
        (response.status(), response.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    pub async fn send(&self, method: Method, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        let (status, bytes) = self.raw(method, path, token, body).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    pub async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, token, Value::Null).await
    }

    pub async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, path, token, body).await
    }

    pub async fn admin(&self) -> String {
        let password = admin_login::make(&self.pool).await.unwrap().unwrap();
        let (status, made) =
            self.post("/api/v1/auth/register", "", account("admin", Some(&password))).await;
        assert_eq!(status, StatusCode::CREATED);
        made["session_token"].as_str().unwrap().to_string()
    }

    /// The id and the starting password.
    pub async fn invite(&self, admin: &str, limit: Option<u64>) -> (Uuid, String) {
        let id = Uuid::new_v4();
        let new = json!({ "id": id, "encrypted_label_b64": "bmFtZQ==", "limit_bytes": limit });
        let (status, invitation) = self.post("/api/v1/people", admin, new).await;
        assert_eq!(status, StatusCode::CREATED, "{invitation}");
        (id, invitation["starting_password"].as_str().unwrap().to_string())
    }

    pub async fn join(&self, admin: &str, name: &str, limit: Option<u64>) -> (Uuid, String) {
        let (id, code) = self.invite(admin, limit).await;
        let (status, made) = self.post("/api/v1/auth/register", "", account(name, Some(&code))).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        (id, made["session_token"].as_str().unwrap().to_string())
    }

    pub async fn upload(&self, token: &str, content: &[u8]) -> (StatusCode, Uuid) {
        let id = Uuid::new_v4();
        let path = format!("/api/v1/blobs/{id}");
        (self.raw(Method::PUT, &path, token, content.to_vec()).await.0, id)
    }

    /// A file with one piece: its id and the id of the piece.
    pub async fn file(&self, token: &str, content: &[u8]) -> (Uuid, Uuid) {
        let (status, blob) = self.upload(token, content).await;
        assert!(status.is_success(), "{status}");
        let id = Uuid::new_v4();
        let node = json!({
            "id": id, "parent_id": null, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 1,
            "chunks": [{ "chunk_index": 0, "blob_id": blob, "size_bytes": content.len() }]
        });
        let (status, answer) = self.post("/api/v1/nodes", token, node).await;
        assert!(status.is_success(), "{status} {answer}");
        (id, blob)
    }

    pub async fn folder(&self, token: &str) -> Uuid {
        let id = Uuid::new_v4();
        let node = json!({
            "id": id, "parent_id": null, "is_dir": true, "encrypted_meta_b64": "bWV0YQ==", "version": 1,
            "chunks": []
        });
        let (status, answer) = self.post("/api/v1/nodes", token, node).await;
        assert!(status.is_success(), "{status} {answer}");
        id
    }
}

/// The app sends a hash of the username.
pub fn account_id(name: &str) -> String {
    let mut id: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    id.push_str(&"0".repeat(64 - id.len()));
    id
}

pub fn auth_key(name: &str) -> String {
    let mut key = [7u8; 32];
    key[..name.len()].copy_from_slice(name.as_bytes());
    B64.encode(key)
}

pub fn account(name: &str, starting_password: Option<&str>) -> Value {
    // As long as a real one.
    let public_key = B64.encode([1u8; 1600]);
    json!({
        "account_id": account_id(name), "salt_b64": SALT, "auth_key_b64": auth_key(name),
        "keystore": {
            "salt_b64": SALT, "wrapped_master_key_b64": "AAAA", "pq_public_key_b64": public_key,
            "wrapped_pq_secret_key_b64": "CCCC"
        },
        "starting_password": starting_password
    })
}

pub fn login(name: &str) -> Value {
    json!({ "account_id": account_id(name), "auth_key_b64": auth_key(name) })
}

