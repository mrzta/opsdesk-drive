//! Sharing one file with another account. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test people -- --ignored`

use std::{
    path::PathBuf,
    time::Duration,
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use drive_server::{
    build_router,
    people::LOOKUP_LIMIT,
    run_gc_once, AppState, BlobStore,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const PQ_KEY_LEN: usize = 1568 + 32;

fn pq_key(tag: u8) -> Vec<u8> {
    let mut key = vec![tag; PQ_KEY_LEN];
    key[0] = tag;
    key[PQ_KEY_LEN - 1] = tag.wrapping_add(1);
    key
}

struct Server {
    app: Router,
    pool: PgPool,
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Server {
    async fn new(pool: PgPool) -> Self {
        let dir = std::env::temp_dir().join(format!("opsdesk-people-{}", Uuid::new_v4()));
        let blobs = BlobStore::new(&dir, 4 << 20);
        blobs.init().await.unwrap();
        let app = build_router(AppState {
            pool: pool.clone(),
            blobs: blobs.clone(),
            api_token: TOKEN.to_string(),
        });
        Self { app, pool, dir }
    }

    async fn send_raw(
        &self,
        method: Method,
        uri: String,
        bearer: Option<&str>,
        body: Vec<u8>,
    ) -> (StatusCode, Vec<u8>) {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(token) = bearer {
            req = req.header("authorization", format!("Bearer {token}"));
        }
        let resp = self.app.clone().oneshot(req.body(Body::from(body)).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, bytes.to_vec())
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Option<Value>,
    ) -> (StatusCode, Value) {
        let bytes = match body {
            Some(value) => value.to_string().into_bytes(),
            None => Vec::new(),
        };
        let (status, raw) = self
            .send_raw(method, uri.to_string(), bearer, bytes)
            .await;
        (status, serde_json::from_slice(&raw).unwrap_or(Value::Null))
    }

    async fn add_account(
        &self,
        account_id: &str,
        keystore_id: &str,
        public_key: Vec<u8>,
        token: &str,
    ) {
        let user_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO key_store \
             (id, cipher_suite, salt, wrapped_master_key, pq_public_key) \
             VALUES ($1, 'test', $2, $3, $4)",
        )
        .bind(keystore_id)
        .bind(vec![0u8; 16])
        .bind(vec![0u8; 48])
        .bind(public_key)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO users \
             (id, account_id, salt, auth_salt, auth_verifier, keystore_id) \
             VALUES ($1, $2, $3, $4, $5, $6)",
        )
        .bind(user_id)
        .bind(account_id)
        .bind(vec![1u8; 16])
        .bind(vec![2u8; 16])
        .bind(vec![3u8; 32])
        .bind(keystore_id)
        .execute(&self.pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO sessions (id, user_id, token_hash, expires_at) \
             VALUES ($1, $2, $3, NOW() + INTERVAL '1 day')",
        )
        .bind(Uuid::new_v4())
        .bind(user_id)
        .bind(blake3::hash(token.as_bytes()).as_bytes().to_vec())
        .execute(&self.pool)
        .await
        .unwrap();
    }

    async fn create_file(&self, token: &str, contents: &[u8]) -> (Uuid, Uuid) {
        let blob_id = Uuid::new_v4();
        let (status, raw) = self
            .send_raw(
                Method::PUT,
                format!("/api/v1/blobs/{blob_id}"),
                Some(token),
                contents.to_vec(),
            )
            .await;
        assert!(status.is_success(), "blob upload: {}", String::from_utf8_lossy(&raw));
        let node_id = Uuid::new_v4();
        let (status, body) = self
            .send(
                Method::POST,
                "/api/v1/nodes",
                Some(token),
                Some(json!({
                    "id": node_id,
                    "is_dir": false,
                    "encrypted_meta_b64": B64.encode(b"sealed-meta"),
                    "version": 1,
                    "chunks": [{
                        "chunk_index": 0,
                        "blob_id": blob_id,
                        "size_bytes": contents.len() as i64
                    }]
                })),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{body}");
        (node_id, blob_id)
    }

    async fn create_share(
        &self,
        token: &str,
        node_id: Uuid,
        node_version: i64,
        recipient: &str,
        recipient_public_key: &[u8],
    ) -> (StatusCode, Value) {
        self.send(
            Method::POST,
            "/api/v1/people/shares",
            Some(token),
            Some(json!({
                "node_id": node_id,
                "node_version": node_version,
                "recipient_account_id": recipient,
                "recipient_public_key_b64": B64.encode(recipient_public_key),
                "encrypted_payload_b64": B64.encode(b"sealed-name-and-file-key")
            })),
        )
        .await
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn lookup_requires_a_signed_in_account_and_is_rate_limited(pool: PgPool) {
    let s = Server::new(pool).await;
    let owner = "a".repeat(64);
    let recipient = "b".repeat(64);
    let recipient_key = pq_key(1);
    s.add_account(&owner, "owner-ks", pq_key(9), "opsd_owner").await;
    s.add_account(&recipient, "recipient-ks", recipient_key.clone(), "opsd_recipient")
        .await;

    let uri = format!("/api/v1/people/lookup/{recipient}");
    assert_eq!(
        s.send(Method::GET, &uri, None, None).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        s.send(Method::GET, &uri, Some(TOKEN), None).await.0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        s.send(
            Method::GET,
            "/api/v1/people/lookup/not-an-account",
            Some("opsd_owner"),
            None,
        )
        .await
        .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.send(
            Method::GET,
            &format!("/api/v1/people/lookup/{}", "c".repeat(64)),
            Some("opsd_owner"),
            None,
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    let (status, body) = s.send(Method::GET, &uri, Some("opsd_owner"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["account_id"], recipient);
    assert_eq!(body["public_key_b64"], B64.encode(&recipient_key));

    s.add_account(&"d".repeat(64), "rate-ks", pq_key(7), "opsd_rate")
        .await;
    for attempt in 0..LOOKUP_LIMIT {
        let (status, body) = s.send(Method::GET, &uri, Some("opsd_rate"), None).await;
        assert_eq!(status, StatusCode::OK, "attempt {attempt}: {body}");
    }
    let (status, body) = s.send(Method::GET, &uri, Some("opsd_rate"), None).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS, "{body}");
    // Another session is not locked out by this one.
    assert_eq!(
        s.send(Method::GET, &uri, Some("opsd_owner"), None).await.0,
        StatusCode::OK
    );
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn sharing_a_file_is_view_only_revocable_and_protects_its_chunks(pool: PgPool) {
    let s = Server::new(pool).await;
    let owner = "a".repeat(64);
    let recipient = "b".repeat(64);
    let other = "c".repeat(64);
    let owner_key = pq_key(1);
    let recipient_key = pq_key(2);
    s.add_account(&owner, "owner-ks", owner_key, "opsd_owner").await;
    s.add_account(&recipient, "recipient-ks", recipient_key.clone(), "opsd_recipient")
        .await;
    s.add_account(&other, "other-ks", pq_key(3), "opsd_other").await;

    let contents = b"ciphertext-of-the-file";
    let (node_id, blob_id) = s.create_file("opsd_owner", contents).await;
    let folder_id = Uuid::new_v4();
    let (status, body) = s
        .send(
            Method::POST,
            "/api/v1/nodes",
            Some("opsd_owner"),
            Some(json!({
                "id": folder_id,
                "is_dir": true,
                "encrypted_meta_b64": B64.encode(b"folder"),
                "version": 1,
                "chunks": []
            })),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Bad targets and stale versions are refused.
    assert_eq!(
        s.create_share("opsd_owner", node_id, 1, &owner, &recipient_key)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.create_share("opsd_owner", node_id, 1, &"e".repeat(64), &recipient_key)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.create_share("opsd_owner", node_id, 1, &recipient, &pq_key(8))
            .await
            .0,
        StatusCode::CONFLICT
    );
    assert_eq!(
        s.create_share("opsd_owner", folder_id, 1, &recipient, &recipient_key)
            .await
            .0,
        StatusCode::BAD_REQUEST
    );
    assert_eq!(
        s.create_share("opsd_owner", node_id, 2, &recipient, &recipient_key)
            .await
            .0,
        StatusCode::CONFLICT
    );

    let (status, created) = s
        .create_share("opsd_owner", node_id, 1, &recipient, &recipient_key)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let share_id = created["id"].as_str().unwrap().to_string();
    // A recipient cannot pass the file on as if it were their own.
    assert_eq!(
        s.create_share("opsd_recipient", node_id, 1, &other, &pq_key(3))
            .await
            .0,
        StatusCode::FORBIDDEN
    );

    let (status, incoming) = s
        .send(Method::GET, "/api/v1/people/shared-with-me", Some("opsd_recipient"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{incoming}");
    let incoming = incoming.as_array().unwrap();
    assert_eq!(incoming.len(), 1);
    assert_eq!(incoming[0]["id"], share_id);
    assert_eq!(incoming[0]["sender_account_id"], owner);
    assert_eq!(incoming[0]["recipient_account_id"], recipient);
    assert_eq!(incoming[0]["node_id"], node_id.to_string());

    let (_, outgoing) = s
        .send(Method::GET, "/api/v1/people/shares", Some("opsd_owner"), None)
        .await;
    assert_eq!(outgoing.as_array().unwrap().len(), 1);
    let (_, other_incoming) = s
        .send(Method::GET, "/api/v1/people/shared-with-me", Some("opsd_other"), None)
        .await;
    assert_eq!(other_incoming.as_array().unwrap().len(), 0);

    let manifest_uri = format!("/api/v1/people/shares/{share_id}");
    let (status, manifest) = s
        .send(Method::GET, &manifest_uri, Some("opsd_recipient"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{manifest}");
    let chunks = manifest["chunks"].as_array().unwrap();
    assert_eq!(chunks.len(), 1);
    assert_eq!(chunks[0]["blob_id"], blob_id.to_string());
    assert_eq!(chunks[0]["size_bytes"], contents.len() as i64);
    for denied in [Some("opsd_owner"), Some("opsd_other"), None] {
        assert_eq!(
            s.send(Method::GET, &manifest_uri, denied, None).await.0,
            if denied.is_none() {
                StatusCode::UNAUTHORIZED
            } else {
                StatusCode::NOT_FOUND
            }
        );
    }

    let blob_uri = format!("/api/v1/people/shares/{share_id}/blobs/{blob_id}");
    let (status, raw) = s
        .send_raw(Method::GET, blob_uri.clone(), Some("opsd_recipient"), Vec::new())
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(raw, contents);
    for denied in [Some("opsd_owner"), Some("opsd_other")] {
        assert_eq!(
            s.send_raw(Method::GET, blob_uri.clone(), denied, Vec::new())
                .await
                .0,
            StatusCode::NOT_FOUND
        );
    }
    assert_eq!(
        s.send_raw(
            Method::GET,
            format!(
                "/api/v1/people/shares/{share_id}/blobs/{}",
                Uuid::new_v4()
            ),
            Some("opsd_recipient"),
            Vec::new(),
        )
        .await
        .0,
        StatusCode::NOT_FOUND
    );

    // The recipient cannot turn the share off; only the sender can.
    assert_eq!(
        s.send(Method::DELETE, &manifest_uri, Some("opsd_recipient"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send(Method::GET, &manifest_uri, Some("opsd_recipient"), None)
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        s.send(Method::DELETE, &manifest_uri, Some("opsd_owner"), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.send(Method::GET, &manifest_uri, Some("opsd_recipient"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send(Method::GET, "/api/v1/people/shared-with-me", Some("opsd_recipient"), None)
            .await
            .1
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Trashing the file hides the share; restoring it brings the share back.
    let (status, created) = s
        .create_share("opsd_owner", node_id, 1, &recipient, &recipient_key)
        .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    let second_id = created["id"].as_str().unwrap().to_string();
    let second_manifest = format!("/api/v1/people/shares/{second_id}");
    let second_blob = format!("/api/v1/people/shares/{second_id}/blobs/{blob_id}");
    assert_eq!(
        s.send(
            Method::DELETE,
            &format!("/api/v1/nodes/{node_id}"),
            Some("opsd_owner"),
            None,
        )
        .await
        .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.send(Method::GET, &second_manifest, Some("opsd_recipient"), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send(
            Method::POST,
            &format!("/api/v1/trash/{node_id}/restore"),
            Some("opsd_owner"),
            None,
        )
        .await
        .0,
        StatusCode::OK
    );
    assert_eq!(
        s.send(Method::GET, &second_manifest, Some("opsd_recipient"), None)
            .await
            .0,
        StatusCode::OK
    );

    // GC keeps chunks referenced only by an active share, and reclaims them once it is off.
    sqlx::query("DELETE FROM file_chunks WHERE node_id = $1")
        .bind(node_id)
        .execute(&s.pool)
        .await
        .unwrap();
    run_gc_once(&s.pool, &s.dir, Duration::ZERO).await.unwrap();
    assert_eq!(
        s.send_raw(Method::GET, second_blob.clone(), Some("opsd_recipient"), Vec::new())
            .await
            .0,
        StatusCode::OK
    );
    assert_eq!(
        s.send(Method::DELETE, &second_manifest, Some("opsd_owner"), None)
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    run_gc_once(&s.pool, &s.dir, Duration::ZERO).await.unwrap();
    assert_eq!(
        s.send_raw(Method::GET, second_blob, Some("opsd_recipient"), Vec::new())
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}
