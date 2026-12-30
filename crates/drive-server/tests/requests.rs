//! File request links. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test requests -- --ignored`

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use axum::{
    body::{Body, Bytes},
    http::{Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use drive_server::{build_router, run_gc_once, AppState, BlobStore};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const HOUR: Duration = Duration::from_secs(3600);

struct Server {
    app: Router,
    pool: PgPool,
    blobs: BlobStore,
    data_dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

impl Server {
    fn new(pool: PgPool) -> Self {
        let data_dir = std::env::temp_dir().join(format!("opsdesk-requests-{}", Uuid::new_v4()));
        let blobs = BlobStore::new(&data_dir, 4 << 20);
        let app = build_router(AppState {
            pool: pool.clone(),
            blobs: blobs.clone(),
            api_token: TOKEN.to_string(),
        });
        Self {
            app,
            pool,
            blobs,
            data_dir,
        }
    }

    async fn send(
        &self,
        method: Method,
        uri: String,
        body: Body,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn owner(&self, method: Method, uri: &str, body: Body) -> (StatusCode, Value) {
        self.send(method, uri.into(), body, Some(TOKEN)).await
    }

    async fn public(&self, method: Method, uri: &str, body: Body) -> (StatusCode, Value) {
        self.send(method, uri.into(), body, None).await
    }

    async fn set_vault_key(&self) -> Vec<u8> {
        let mut key = vec![0u8; 1600];
        for (i, byte) in key[1568..].iter_mut().enumerate() {
            *byte = i as u8;
        }
        sqlx::query(
            "INSERT INTO key_store (id, cipher_suite, salt, wrapped_master_key, pq_public_key) \
             VALUES ('default', 'test', $1, $2, $3)",
        )
        .bind(vec![0u8; 16])
        .bind(vec![0u8; 48])
        .bind(key.clone())
        .execute(&self.pool)
        .await
        .unwrap();
        key
    }

    async fn create_node(&self, parent: Option<Uuid>, is_dir: bool) -> Uuid {
        let id = Uuid::new_v4();
        let (status, _) = self
            .owner(
                Method::POST,
                "/api/v1/nodes",
                Body::from(
                    json!({
                        "id": id,
                        "parent_id": parent,
                        "is_dir": is_dir,
                        "encrypted_meta_b64": "AAAA",
                        "version": 1,
                        "chunks": []
                    })
                    .to_string(),
                ),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        id
    }

    async fn create_request(
        &self,
        folder_id: Uuid,
        max_file_bytes: i64,
        max_files: i32,
        expires_at: Option<i64>,
    ) -> (StatusCode, Value) {
        self.owner(
            Method::POST,
            "/api/v1/file-requests",
            Body::from(
                json!({
                    "folder_id": folder_id,
                    "max_file_bytes": max_file_bytes,
                    "max_files": max_files,
                    "expires_at": expires_at
                })
                .to_string(),
            ),
        )
        .await
    }

    async fn start_upload(
        &self,
        request_id: Uuid,
        id: Uuid,
        size_bytes: u64,
        chunk_count: u32,
    ) -> StatusCode {
        self.public(
            Method::POST,
            &format!("/api/v1/request/{request_id}/uploads"),
            Body::from(
                json!({
                    "id": id,
                    "encrypted_meta_b64": B64.encode(b"sealed-name-and-key"),
                    "size_bytes": size_bytes,
                    "chunk_count": chunk_count
                })
                .to_string(),
            ),
        )
        .await
        .0
    }

    async fn put_chunk(
        &self,
        request_id: Uuid,
        upload_id: Uuid,
        index: i32,
        body: Vec<u8>,
    ) -> StatusCode {
        self.public(
            Method::PUT,
            &format!(
                "/api/v1/request/{request_id}/uploads/{upload_id}/chunks/{index}"
            ),
            Body::from(Bytes::from(body)),
        )
        .await
        .0
    }
}

fn chunk_body(plaintext_len: usize, fill: u8) -> Vec<u8> {
    let mut body = vec![fill; plaintext_len + 29];
    body[0] = 1;
    body
}

async fn complete(server: &Server, request_id: Uuid, upload_id: Uuid) -> StatusCode {
    server
        .public(
            Method::POST,
            &format!("/api/v1/request/{request_id}/uploads/{upload_id}/complete"),
            Body::empty(),
        )
        .await
        .0
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn upload_limits_chunks_auth_and_disable(pool: PgPool) {
    let s = Server::new(pool);
    let vault_key = s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let file = s.create_node(Some(folder), false).await;

    // Only a live folder works, limits are positive, and an end date must be in the future.
    assert_eq!(s.create_request(file, 100, 1, None).await.0, StatusCode::BAD_REQUEST);
    assert_eq!(
        s.create_request(folder, 0, 1, None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.create_request(folder, 100, 0, None).await.0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.create_request(folder, 100, 1, Some(1)).await.0,
        StatusCode::BAD_REQUEST
    );

    let (status, created) = s.create_request(folder, 100, 1, None).await;
    assert_eq!(status, StatusCode::CREATED);
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();

    // The public page manifest carries the vault's public key and limits, never the folder id.
    let (status, manifest) = s
        .public(Method::GET, &format!("/api/v1/request/{request_id}"), Body::empty())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(manifest["max_file_bytes"], 100);
    assert_eq!(manifest["max_files"], 1);
    assert_eq!(manifest["remaining_files"], 1);
    assert!(manifest.get("folder_id").is_none());
    assert_eq!(
        manifest["public_key_b64"].as_str().unwrap(),
        B64.encode(&vault_key)
    );
    assert_eq!(
        manifest["x25519_public_key_b64"].as_str().unwrap(),
        B64.encode(&vault_key[1568..])
    );

    // Size and chunk-count limits are enforced; duplicate ids cannot overwrite an upload.
    let first = Uuid::new_v4();
    assert_eq!(s.start_upload(request_id, first, 101, 1).await, StatusCode::BAD_REQUEST);
    assert_eq!(s.start_upload(request_id, first, 50, 2).await, StatusCode::BAD_REQUEST);
    assert_eq!(s.start_upload(request_id, first, 50, 1).await, StatusCode::CREATED);
    assert_eq!(
        s.start_upload(request_id, first, 50, 1).await,
        StatusCode::CONFLICT
    );
    let second = Uuid::new_v4();
    assert_eq!(s.start_upload(request_id, second, 10, 1).await, StatusCode::CONFLICT);

    // Chunk envelopes must have the exact size and version, and cannot be replaced.
    assert_eq!(
        s.put_chunk(request_id, first, 0, vec![1; 78]).await,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.put_chunk(request_id, first, 0, chunk_body(50, 0)).await,
        StatusCode::CREATED
    );
    assert_eq!(
        s.put_chunk(request_id, first, 0, chunk_body(50, 0)).await,
        StatusCode::CONFLICT
    );
    assert_eq!(complete(&s, request_id, first).await, StatusCode::NO_CONTENT);
    assert_eq!(complete(&s, request_id, first).await, StatusCode::NO_CONTENT);

    // The owner must be authenticated to list uploads; the listing contains ciphertext only.
    assert_eq!(
        s.public(
            Method::GET,
            &format!("/api/v1/file-requests/{request_id}/uploads"),
            Body::empty()
        )
        .await
        .0,
        StatusCode::UNAUTHORIZED
    );
    let (status, uploads) = s
        .owner(
            Method::GET,
            &format!("/api/v1/file-requests/{request_id}/uploads"),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(uploads["folder_id"], json!(folder));
    assert_eq!(uploads["uploads"].as_array().unwrap().len(), 1);
    assert_eq!(uploads["uploads"][0]["id"], json!(first));
    assert_eq!(uploads["uploads"][0]["chunks"].as_array().unwrap().len(), 1);

    let (_, listed) = s
        .owner(Method::GET, "/api/v1/file-requests", Body::empty())
        .await;
    assert_eq!(listed[0]["uploads_received"], 1);
    assert_eq!(listed[0]["uploads_pending"], 1);

    // Acknowledging removes the ciphertext references but keeps the file count used.
    assert_eq!(
        s.owner(
            Method::DELETE,
            &format!("/api/v1/file-requests/{request_id}/uploads/{first}"),
            Body::empty()
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    let (_, uploads) = s
        .owner(
            Method::GET,
            &format!("/api/v1/file-requests/{request_id}/uploads"),
            Body::empty(),
        )
        .await;
    assert_eq!(uploads["uploads"].as_array().unwrap().len(), 0);
    assert_eq!(
        s.start_upload(request_id, Uuid::new_v4(), 10, 1).await,
        StatusCode::CONFLICT
    );

    // Turning the link off stops new uploads and hides it from active lists.
    assert_eq!(
        s.owner(
            Method::DELETE,
            &format!("/api/v1/file-requests/{request_id}"),
            Body::empty()
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.public(Method::GET, &format!("/api/v1/request/{request_id}"), Body::empty())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.start_upload(request_id, Uuid::new_v4(), 10, 1).await,
        StatusCode::NOT_FOUND
    );
    let (_, listed) = s
        .owner(Method::GET, "/api/v1/file-requests", Body::empty())
        .await;
    assert!(listed.as_array().unwrap().is_empty());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn expiry_and_folder_trash_temporarily_close_a_link(pool: PgPool) {
    let s = Server::new(pool);
    s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let (_, created) = s.create_request(folder, 100, 5, None).await;
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let manifest = format!("/api/v1/request/{request_id}");

    // A trashed folder closes the link; restoring it opens it again.
    assert_eq!(
        s.owner(Method::DELETE, &format!("/api/v1/nodes/{folder}"), Body::empty())
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.public(Method::GET, &manifest, Body::empty()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.start_upload(request_id, Uuid::new_v4(), 10, 1).await,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.owner(
            Method::POST,
            &format!("/api/v1/trash/{folder}/restore"),
            Body::empty()
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        s.public(Method::GET, &manifest, Body::empty()).await.0,
        StatusCode::OK
    );

    // Passing the end date closes it too.
    sqlx::query("UPDATE file_requests SET expires_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(request_id)
        .execute(&s.pool)
        .await
        .unwrap();
    assert_eq!(
        s.public(Method::GET, &manifest, Body::empty()).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.start_upload(request_id, Uuid::new_v4(), 10, 1).await,
        StatusCode::NOT_FOUND
    );
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_keeps_pending_request_uploads_until_acknowledged(pool: PgPool) {
    let s = Server::new(pool);
    s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let (_, created) = s.create_request(folder, 100, 1, None).await;
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let upload_id = Uuid::new_v4();
    assert_eq!(
        s.start_upload(request_id, upload_id, 10, 1).await,
        StatusCode::CREATED
    );
    assert_eq!(
        s.put_chunk(request_id, upload_id, 0, chunk_body(10, 0))
            .await,
        StatusCode::CREATED
    );
    assert_eq!(complete(&s, request_id, upload_id).await, StatusCode::NO_CONTENT);

    let blob_id: Uuid =
        sqlx::query_scalar("SELECT blob_id FROM file_request_upload_chunks WHERE upload_id = $1")
            .bind(upload_id)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    let path = s.blobs.paths_for(blob_id).1;
    // Windows only changes the time of a file that is open for writing.
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - 2 * HOUR).unwrap();

    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!(stats.blobs_deleted, 0);
    assert!(path.exists());

    // An owner upload may not replace a pending request chunk either.
    assert_eq!(
        s.owner(Method::PUT, &format!("/api/v1/blobs/{blob_id}"), Body::from("x"))
            .await
            .0,
        StatusCode::CONFLICT
    );

    assert_eq!(
        s.owner(
            Method::DELETE,
            &format!("/api/v1/file-requests/{request_id}/uploads/{upload_id}"),
            Body::empty()
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    // Windows only changes the time of a file that is open for writing.
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - 2 * HOUR).unwrap();
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!(stats.blobs_deleted, 1);
    assert!(!path.exists());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn unfinished_uploads_are_forgotten_but_received_ones_are_not(pool: PgPool) {
    let s = Server::new(pool);
    s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let (_, created) = s.create_request(folder, 100, 2, None).await;
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let (received, unfinished) = (Uuid::new_v4(), Uuid::new_v4());
    for id in [received, unfinished] {
        assert_eq!(s.start_upload(request_id, id, 10, 1).await, StatusCode::CREATED);
        let sent = s.put_chunk(request_id, id, 0, chunk_body(10, 0)).await;
        assert_eq!(sent, StatusCode::CREATED);
    }
    assert_eq!(complete(&s, request_id, received).await, StatusCode::NO_CONTENT);
    let another = || s.start_upload(request_id, Uuid::new_v4(), 10, 1);
    assert_eq!(another().await, StatusCode::CONFLICT);

    sqlx::query("UPDATE file_request_uploads SET created_at = NOW() - INTERVAL '100 days'")
        .execute(&s.pool)
        .await
        .unwrap();
    run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    let left: Vec<Uuid> = sqlx::query_scalar("SELECT id FROM file_request_uploads")
        .fetch_all(&s.pool)
        .await
        .unwrap();
    assert_eq!(left, [received]);
    assert_eq!(another().await, StatusCode::CREATED);

    // Nothing more can arrive through a link that is off.
    let link = format!("/api/v1/file-requests/{request_id}");
    s.owner(Method::DELETE, &link, Body::empty()).await;
    run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    let chunks: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM file_request_upload_chunks")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(chunks, 1);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_chunk_sent_twice_at_once_is_stored_once(pool: PgPool) {
    let s = Server::new(pool);
    s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let (_, created) = s.create_request(folder, 100, 1, None).await;
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let id = Uuid::new_v4();
    assert_eq!(s.start_upload(request_id, id, 10, 1).await, StatusCode::CREATED);
    let send = || s.put_chunk(request_id, id, 0, chunk_body(10, 0));
    let (a, b, c, d) = tokio::join!(send(), send(), send(), send());
    let stored = [a, b, c, d].iter().filter(|s| **s == StatusCode::CREATED).count();
    assert_eq!(stored, 1);
    let stats = run_gc_once(&s.pool, &s.data_dir, Duration::ZERO).await.unwrap();
    assert_eq!((stats.blobs_scanned, stats.blobs_deleted), (1, 0));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn what_was_sent_can_still_be_fetched_after_the_end(pool: PgPool) {
    let s = Server::new(pool);
    s.set_vault_key().await;
    let folder = s.create_node(None, true).await;
    let (_, created) = s.create_request(folder, 100, 5, None).await;
    let request_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let list = async || s.owner(Method::GET, "/api/v1/file-requests", Body::empty()).await.1;
    assert_eq!(list().await[0]["ended"], json!(false));
    let upload = Uuid::new_v4();
    assert_eq!(s.start_upload(request_id, upload, 10, 1).await, StatusCode::CREATED);
    assert_eq!(s.put_chunk(request_id, upload, 0, chunk_body(10, 7)).await, StatusCode::CREATED);
    assert!(complete(&s, request_id, upload).await.is_success());

    let end = format!("/api/v1/file-requests/{request_id}");
    assert_eq!(s.owner(Method::DELETE, &end, Body::empty()).await.0, StatusCode::NO_CONTENT);
    let left = list().await;
    assert_eq!((&left[0]["ended"], &left[0]["uploads_pending"]), (&json!(true), &json!(1)));
    assert_eq!(s.start_upload(request_id, Uuid::new_v4(), 10, 1).await, StatusCode::NOT_FOUND);

    let fetched = format!("{end}/uploads/{upload}");
    assert_eq!(s.owner(Method::DELETE, &fetched, Body::empty()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(list().await, json!([]));
}
