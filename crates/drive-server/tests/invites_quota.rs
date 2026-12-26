//! Sign-up modes, invitation codes, and storage quotas. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test invites_quota -- --ignored`

use std::path::PathBuf;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{
    build_router_with, invites::hash_code, Access, AppState, BlobStore, RegistrationMode,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";

struct Server {
    app: Router,
    pool: PgPool,
    data_dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.data_dir);
    }
}

impl Server {
    fn new(pool: PgPool, access: Access) -> Self {
        let data_dir = std::env::temp_dir().join(format!("opsdesk-invites-{}", Uuid::new_v4()));
        let blobs = BlobStore::new(&data_dir, 1024);
        let app = build_router_with(
            AppState {
                pool: pool.clone(),
                blobs,
                api_token: TOKEN.to_string(),
            },
            access,
        );
        Self {
            app,
            pool,
            data_dir,
        }
    }

    async fn send(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Body,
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

    async fn send_json(
        &self,
        method: Method,
        uri: &str,
        bearer: Option<&str>,
        body: Value,
    ) -> (StatusCode, Value) {
        self.send(method, uri, bearer, Body::from(body.to_string()))
            .await
    }

    async fn put_blob_with_length(&self, blob_id: Uuid, len: usize) -> StatusCode {
        let req = Request::builder()
            .method(Method::PUT)
            .uri(format!("/api/v1/blobs/{blob_id}"))
            .header("content-length", len.to_string())
            .header("authorization", format!("Bearer {TOKEN}"))
            .body(Body::from(vec![1u8; len]))
            .unwrap();
        self.app
            .clone()
            .oneshot(req)
            .await
            .unwrap()
            .status()
    }

    async fn create_invite(&self) -> Value {
        let (status, body) = self
            .send_json(
                Method::POST,
                "/api/v1/admin/invites",
                Some(TOKEN),
                json!({ "expires_in": 3600 }),
            )
            .await;
        assert_eq!(status, StatusCode::CREATED, "{body}");
        body
    }
}

fn register_body(account_id: &str, invite_code: Option<&str>) -> Value {
    let mut body = json!({
        "account_id": account_id,
        "salt_b64": "AAAAAAAAAAAAAAAAAAAAAA==",
        "auth_key_b64": "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE=",
        "keystore": {
            "salt_b64": "AAAAAAAAAAAAAAAAAAAAAA==",
            "wrapped_master_key_b64": "AAAA"
        }
    });
    if let Some(code) = invite_code {
        body["invite_code"] = json!(code);
    }
    body
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn invitation_sign_up_is_hashed_single_use_and_gated(pool: PgPool) {
    let s = Server::new(
        pool,
        Access {
            registration_mode: RegistrationMode::Invite,
            ..Access::default()
        },
    );

    // Admin routes need the static API token, not just any reachable route.
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/admin/invites",
            None,
            json!({ "expires_in": 3600 }),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let first = s.create_invite().await;
    let first_id = Uuid::parse_str(first["id"].as_str().unwrap()).unwrap();
    let first_code = first["code"].as_str().unwrap().to_string();
    let stored_hash: Vec<u8> =
        sqlx::query_scalar("SELECT code_hash FROM invites WHERE id = $1")
            .bind(first_id)
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(stored_hash, hash_code(&first_code).to_vec());
    assert_ne!(stored_hash.as_slice(), first_code.as_bytes());

    // Revoking and expiring codes both stop sign-up.
    let (status, _) = s
        .send(
            Method::DELETE,
            &format!("/api/v1/admin/invites/{first_id}"),
            Some(TOKEN),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let second = s.create_invite().await;
    let second_id = Uuid::parse_str(second["id"].as_str().unwrap()).unwrap();
    let second_code = second["code"].as_str().unwrap();
    sqlx::query("UPDATE invites SET expires_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(second_id)
        .execute(&s.pool)
        .await
        .unwrap();
    let third = s.create_invite().await;
    let third_code = third["code"].as_str().unwrap();

    let account_id = "a".repeat(64);
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            None,
            register_body(&account_id, None),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            None,
            register_body(&account_id, Some("not-a-real-code")),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            None,
            register_body(&account_id, Some(&first_code)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            None,
            register_body(&account_id, Some(second_code)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, registered) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            None,
            register_body(&account_id, Some(third_code)),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED, "{registered}");
    let session = registered["session_token"].as_str().unwrap();

    // A session may use the drive but cannot manage invitations.
    let (status, _) = s
        .send(Method::GET, "/api/v1/admin/invites", Some(session), Body::empty())
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, listed) = s
        .send(
            Method::GET,
            "/api/v1/admin/invites",
            Some(TOKEN),
            Body::empty(),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let listed = listed.as_array().unwrap();
    assert_eq!(listed.len(), 3);
    assert!(listed.iter().all(|row| row.get("code").is_none()));

    // The used code is single use: even after removing the account, it cannot register again.
    sqlx::query("DELETE FROM users").execute(&s.pool).await.unwrap();
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/auth/register",
            Some(TOKEN),
            register_body(&account_id, Some(third_code)),
        )
        .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn quota_is_checked_at_upload_start_and_commit(pool: PgPool) {
    let s = Server::new(
        pool,
        Access {
            storage_limit_bytes: 10,
            ..Access::default()
        },
    );

    let blob1 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob1}"),
            Some(TOKEN),
            Body::from(vec![1u8; 6]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // The first chunk is not committed yet, but its reservation already holds quota.
    let blob2 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob2}"),
            Some(TOKEN),
            Body::from(vec![2u8; 5]),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let node1 = Uuid::new_v4();
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/nodes",
            Some(TOKEN),
            json!({
                "id": node1,
                "version": 1,
                "encrypted_meta_b64": "AAAA",
                "chunks": [{ "chunk_index": 0, "blob_id": blob1, "size_bytes": 6 }]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let reservations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM upload_reservations")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(reservations, 0);

    // 6 bytes are stored, so only 4 more fit.
    let blob3 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob3}"),
            Some(TOKEN),
            Body::from(vec![3u8; 5]),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let blob4 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob4}"),
            Some(TOKEN),
            Body::from(vec![4u8; 4]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let node2 = Uuid::new_v4();
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/nodes",
            Some(TOKEN),
            json!({
                "id": node2,
                "version": 1,
                "encrypted_meta_b64": "AAAA",
                "chunks": [{ "chunk_index": 0, "blob_id": blob4, "size_bytes": 4 }]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // The final commit check also rejects over-limit data when a reservation was lost/expired.
    sqlx::query("DELETE FROM users").execute(&s.pool).await.unwrap();
    sqlx::query("DELETE FROM nodes").execute(&s.pool).await.unwrap();
    sqlx::query("DELETE FROM upload_reservations")
        .execute(&s.pool)
        .await
        .unwrap();
    let blob5 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob5}"),
            Some(TOKEN),
            Body::from(vec![5u8; 6]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    sqlx::query("DELETE FROM upload_reservations")
        .execute(&s.pool)
        .await
        .unwrap();
    let blob6 = Uuid::new_v4();
    let (status, _) = s
        .send(
            Method::PUT,
            &format!("/api/v1/blobs/{blob6}"),
            Some(TOKEN),
            Body::from(vec![6u8; 6]),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let node3 = Uuid::new_v4();
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/nodes",
            Some(TOKEN),
            json!({
                "id": node3,
                "version": 1,
                "encrypted_meta_b64": "AAAA",
                "chunks": [{ "chunk_index": 0, "blob_id": blob5, "size_bytes": 6 }]
            }),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn parallel_uploads_share_one_quota(pool: PgPool) {
    let s = Server::new(
        pool,
        Access {
            storage_limit_bytes: 10,
            ..Access::default()
        },
    );
    let first_id = Uuid::new_v4();
    let second_id = Uuid::new_v4();
    let first_uri = format!("/api/v1/blobs/{first_id}");
    let second_uri = format!("/api/v1/blobs/{second_id}");
    let (first, second) = tokio::join!(
        s.send(
            Method::PUT,
            &first_uri,
            Some(TOKEN),
            Body::from(vec![1u8; 6]),
        ),
        s.send(
            Method::PUT,
            &second_uri,
            Some(TOKEN),
            Body::from(vec![2u8; 6]),
        )
    );
    let mut statuses = [first.0, second.0];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::PAYLOAD_TOO_LARGE]
    );
    let reservations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM upload_reservations")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(reservations, 1);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn declared_lengths_are_reserved_at_upload_start(pool: PgPool) {
    let s = Server::new(
        pool,
        Access {
            storage_limit_bytes: 10,
            ..Access::default()
        },
    );
    let first = Uuid::new_v4();
    let second = Uuid::new_v4();
    let (first_status, second_status) = tokio::join!(
        s.put_blob_with_length(first, 6),
        s.put_blob_with_length(second, 6),
    );
    let mut statuses = [first_status, second_status];
    statuses.sort_by_key(|status| status.as_u16());
    assert_eq!(
        statuses,
        [StatusCode::CREATED, StatusCode::PAYLOAD_TOO_LARGE]
    );
    let reserved: i64 =
        sqlx::query_scalar("SELECT COALESCE(SUM(bytes), 0)::BIGINT FROM upload_reservations")
            .fetch_one(&s.pool)
            .await
            .unwrap();
    assert_eq!(reserved, 6);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn file_request_uploads_reserve_quota_at_start_and_finish(pool: PgPool) {
    let s = Server::new(
        pool,
        Access {
            storage_limit_bytes: 50,
            ..Access::default()
        },
    );
    let folder = Uuid::new_v4();
    let request_id = Uuid::new_v4();
    sqlx::query("INSERT INTO nodes (id, is_dir, encrypted_meta, version) VALUES ($1, TRUE, $2, 1)")
        .bind(folder)
        .bind(b"folder".to_vec())
        .execute(&s.pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO file_requests (id, folder_id, max_file_bytes, max_files) \
         VALUES ($1, $2, 100, 10)",
    )
    .bind(request_id)
    .bind(folder)
    .execute(&s.pool)
    .await
    .unwrap();

    let upload = Uuid::new_v4();
    let create_body = |id: Uuid| {
        json!({
            "id": id,
            "encrypted_meta_b64": "AAAA",
            "size_bytes": 6,
            "chunk_count": 1
        })
        .to_string()
    };
    let create_uri = format!("/api/v1/request/{request_id}/uploads");
    let (status, _) = s
        .send(
            Method::POST,
            &create_uri,
            None,
            Body::from(create_body(upload)),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);

    // The 6-byte file occupies 35 encrypted bytes; a second 35 cannot also start.
    let (status, _) = s
        .send(
            Method::POST,
            &create_uri,
            None,
            Body::from(create_body(Uuid::new_v4())),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);

    let chunk_uri = format!("/api/v1/request/{request_id}/uploads/{upload}/chunks/0");
    let (status, _) = s
        .send(Method::PUT, &chunk_uri, None, Body::from(vec![1u8; 35]))
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let complete_uri = format!("/api/v1/request/{request_id}/uploads/{upload}/complete");
    let (status, _) = s
        .send(Method::POST, &complete_uri, None, Body::empty())
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let reservations: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM upload_reservations")
        .fetch_one(&s.pool)
        .await
        .unwrap();
    assert_eq!(reservations, 0);
    let (status, _) = s
        .send(
            Method::POST,
            &create_uri,
            None,
            Body::from(create_body(Uuid::new_v4())),
        )
        .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}
