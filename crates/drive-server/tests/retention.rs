//! Account retention settings and safe cleanup. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test retention -- --ignored`

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use axum::{
    body::Body,
    http::{Method, Request, Response, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use drive_server::{
    build_router, history::{EVENTS_LOCK_KEY, TRASH_LOCK_KEY}, run_gc_once, AppState, BlobStore,
    GC_LOCK_KEY,
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const BLOB: &[u8] = b"encrypted-chunk";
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
        let data_dir = std::env::temp_dir().join(format!("opsdesk-retention-{}", Uuid::new_v4()));
        let blobs = BlobStore::new(&data_dir, 1024);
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

    async fn raw(
        &self,
        method: Method,
        uri: String,
        body: Body,
        bearer: Option<&str>,
    ) -> Response<Body> {
        let mut req = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if let Some(tok) = bearer {
            req = req.header("authorization", format!("Bearer {tok}"));
        }
        self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap()
    }

    async fn send(
        &self,
        method: Method,
        uri: String,
        body: Body,
        bearer: Option<&str>,
    ) -> (StatusCode, Value) {
        let resp = self.raw(method, uri, body, bearer).await;
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn send_json(&self, method: Method, uri: &str, body: Value, bearer: Option<&str>) -> (StatusCode, Value) {
        self.send(method, uri.into(), Body::from(body.to_string()), bearer).await
    }

    async fn register(&self) -> String {
        let body = json!({
            "account_id": "a".repeat(64),
            "salt_b64": B64.encode([1u8; 16]),
            "auth_key_b64": B64.encode([2u8; 32]),
            "keystore": {
                "cipher_suite": "ML-KEM-1024+X25519+SHA3-256+AES-256-GCM",
                "salt_b64": B64.encode([3u8; 16]),
                "wrapped_master_key_b64": B64.encode([4u8; 32])
            }
        });
        let (status, resp) = self
            .send(Method::POST, "/api/v1/auth/register".into(), Body::from(body.to_string()), None)
            .await;
        assert_eq!(status, StatusCode::CREATED, "{resp}");
        resp["session_token"].as_str().unwrap().to_string()
    }

    async fn put_blob(&self) -> Uuid {
        let id = Uuid::new_v4();
        let (status, _) = self
            .send(Method::PUT, format!("/api/v1/blobs/{id}"), Body::from(BLOB), Some(TOKEN))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        id
    }

    async fn commit(&self, node: Uuid, version: i64, meta: &str, blobs: &[Uuid]) -> StatusCode {
        let chunks: Vec<Value> = blobs
            .iter()
            .enumerate()
            .map(|(i, id)| json!({ "chunk_index": i, "blob_id": id, "size_bytes": BLOB.len() }))
            .collect();
        let body = json!({
            "id": node,
            "version": version,
            "encrypted_meta_b64": meta,
            "chunks": chunks,
        });
        self.send(Method::POST, "/api/v1/nodes".into(), Body::from(body.to_string()), Some(TOKEN))
            .await
            .0
    }

    async fn delete(&self, node: Uuid) {
        let (status, _) = self
            .send(Method::DELETE, format!("/api/v1/nodes/{node}"), Body::empty(), Some(TOKEN))
            .await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    async fn restore(&self, node: Uuid) -> (StatusCode, Value) {
        self.send(
            Method::POST,
            format!("/api/v1/trash/{node}/restore?contents=false"),
            Body::empty(),
            Some(TOKEN),
        )
        .await
    }

    async fn get_node(&self, node: Uuid) -> Value {
        let (status, node) = self
            .send(Method::GET, format!("/api/v1/nodes/{node}"), Body::empty(), Some(TOKEN))
            .await;
        assert_eq!(status, StatusCode::OK);
        node
    }

    async fn versions(&self, node: Uuid) -> Vec<Value> {
        let (status, versions) = self
            .send(
                Method::GET,
                format!("/api/v1/nodes/{node}/versions"),
                Body::empty(),
                Some(TOKEN),
            )
            .await;
        assert_eq!(status, StatusCode::OK);
        versions.as_array().unwrap().clone()
    }

    async fn trash(&self) -> Vec<Value> {
        let (status, trash) = self
            .send(Method::GET, "/api/v1/trash".into(), Body::empty(), Some(TOKEN))
            .await;
        assert_eq!(status, StatusCode::OK);
        trash.as_array().unwrap().clone()
    }

    async fn age(&self, blob: Uuid) {
        // Windows only changes the time of a file that is open for writing.
        let path = self.blobs.paths_for(blob).1;
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - 2 * HOUR).unwrap();
    }

    fn on_disk(&self, blob: Uuid) -> bool {
        self.blobs.paths_for(blob).1.exists()
    }

    async fn backdate_versions(&self, days: i32) {
        sqlx::query("UPDATE node_versions SET replaced_at = NOW() - make_interval(days => $1)")
            .bind(days)
            .execute(&self.pool)
            .await
            .unwrap();
    }

    async fn trash_days_ago(&self, node: Uuid, days: i32) {
        sqlx::query("UPDATE nodes SET deleted_at = NOW() - make_interval(days => $2) WHERE id = $1")
            .bind(node)
            .bind(days)
            .execute(&self.pool)
            .await
            .unwrap();
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn retention_defaults_validate_and_apply_to_cleanup(pool: PgPool) {
    let s = Server::new(pool);
    let session = s.register().await;

    // The server API token belongs to no account and cannot read or change its settings.
    assert_eq!(
        s.send(Method::GET, "/api/v1/retention".into(), Body::empty(), Some(TOKEN))
            .await
            .0,
        StatusCode::FORBIDDEN
    );
    let (status, initial) = s
        .send(Method::GET, "/api/v1/retention".into(), Body::empty(), Some(&session))
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(initial, json!({ "versions_days": 30, "trash_days": 30 }));

    // Only the offered periods, or null for always, are accepted.
    for invalid in [
        json!({ "versions_days": 45, "trash_days": 30 }),
        json!({ "versions_days": 30, "trash_days": 365 }),
    ] {
        let (status, _) = s
            .send_json(Method::PUT, "/api/v1/retention", invalid, Some(&session))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    let (status, updated) = s
        .send_json(
            Method::PUT,
            "/api/v1/retention",
            json!({ "versions_days": 365, "trash_days": 90 }),
            Some(&session),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(updated, json!({ "versions_days": 365, "trash_days": 90 }));

    let node = Uuid::new_v4();
    let (old, current, trashed) = (s.put_blob().await, s.put_blob().await, s.put_blob().await);
    assert_eq!(s.commit(node, 1, "AAAA", &[old]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "BBBB", &[current]).await, StatusCode::OK);

    let deleted = Uuid::new_v4();
    assert_eq!(s.commit(deleted, 1, "CCCC", &[trashed]).await, StatusCode::OK);
    s.delete(deleted).await;
    for blob in [old, current, trashed] {
        s.age(blob).await;
    }
    s.backdate_versions(60).await;
    s.trash_days_ago(deleted, 60).await;

    // Sixty days is past the old default but inside both chosen periods.
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!((stats.trash_expired, stats.versions_expired), (0, 0));
    assert_eq!(s.versions(node).await.len(), 1);
    let trash = s.trash().await;
    assert_eq!(trash.len(), 1);
    assert_eq!(
        trash[0]["expires_at"].as_i64().unwrap() - trash[0]["deleted_at"].as_i64().unwrap(),
        90 * 24 * 60 * 60
    );
    let versions = s.versions(node).await;
    assert_eq!(
        versions[0]["expires_at"].as_i64().unwrap() - versions[0]["replaced_at"].as_i64().unwrap(),
        365 * 24 * 60 * 60
    );
    assert!(s.on_disk(old) && s.on_disk(current) && s.on_disk(trashed));

    // Always keeps both forever, however old they become.
    let (status, always) = s
        .send_json(
            Method::PUT,
            "/api/v1/retention",
            json!({ "versions_days": null, "trash_days": null }),
            Some(&session),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(always, json!({ "versions_days": null, "trash_days": null }));
    s.backdate_versions(1000).await;
    s.trash_days_ago(deleted, 1000).await;
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!((stats.trash_expired, stats.versions_expired, stats.blobs_deleted), (0, 0, 0));
    assert_eq!(s.versions(node).await.len(), 1);
    assert_eq!(s.trash().await.len(), 1);
    assert_eq!(s.trash().await[0]["expires_at"], json!(i64::MAX));
    assert_eq!(s.versions(node).await[0]["expires_at"], json!(i64::MAX));

    // Back to thirty days, everything old expires and only unshared blobs are removed.
    let (status, _) = s
        .send_json(
            Method::PUT,
            "/api/v1/retention",
            json!({ "versions_days": 30, "trash_days": 30 }),
            Some(&session),
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!((stats.trash_expired, stats.versions_expired, stats.blobs_deleted), (1, 1, 2));
    assert!(!s.on_disk(old) && !s.on_disk(trashed) && s.on_disk(current));
    assert!(s.trash().await.is_empty());
    assert!(s.versions(node).await.is_empty());
    assert_eq!(s.get_node(node).await["version"], 2);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_keeps_an_upload_that_commits_while_old_versions_expire(pool: PgPool) {
    let s = Server::new(pool);
    let shared_file = Uuid::new_v4();
    let (old, current) = (s.put_blob().await, s.put_blob().await);
    assert_eq!(s.commit(shared_file, 1, "AAAA", &[old]).await, StatusCode::OK);
    assert_eq!(s.commit(shared_file, 2, "BBBB", &[current]).await, StatusCode::OK);
    s.backdate_versions(40).await;
    s.age(old).await;
    s.age(current).await;

    // An upload is about to commit a new file with a chunk already older than the grace period.
    let incoming_file = Uuid::new_v4();
    let incoming = s.put_blob().await;
    s.age(incoming).await;
    let mut blocker = s.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO nodes (id, encrypted_meta) VALUES ($1, 'x')")
        .bind(incoming_file)
        .execute(&mut *blocker)
        .await
        .unwrap();

    let incoming_chunks = [incoming];
    let commit = s.commit(incoming_file, 1, "CCCC", &incoming_chunks);
    let gc_then_unblock = async {
        wait_for_lock(&s.pool, "ShareLock", true, GC_LOCK_KEY).await;
        let (pool, dir) = (s.pool.clone(), s.data_dir.clone());
        let gc = tokio::spawn(async move { run_gc_once(&pool, &dir, HOUR).await.unwrap() });
        // Expiry has removed the old version; blob deletion is queued behind the commit.
        wait_for_lock(&s.pool, "ExclusiveLock", false, GC_LOCK_KEY).await;
        assert!(s.on_disk(old) && s.on_disk(incoming));
        assert!(s.versions(shared_file).await.is_empty());
        blocker.rollback().await.unwrap();
        gc.await.unwrap()
    };
    let (status, stats) = tokio::join!(commit, gc_then_unblock);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats.versions_expired, 1);
    assert_eq!(stats.blobs_deleted, 1);
    assert!(!s.on_disk(old));
    assert!(s.on_disk(incoming));
    assert_eq!(s.get_node(incoming_file).await["chunks"][0]["blob_id"], json!(incoming));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_does_not_expire_an_item_while_it_is_being_restored(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let blob = s.put_blob().await;
    assert_eq!(s.commit(node, 1, "AAAA", &[blob]).await, StatusCode::OK);
    s.delete(node).await;
    s.trash_days_ago(node, 40).await;
    s.age(blob).await;

    // Hold the event lock so the restore pauses after taking the GC and trash locks.
    let mut blocker = s.pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(EVENTS_LOCK_KEY)
        .execute(&mut *blocker)
        .await
        .unwrap();

    let restore = s.restore(node);
    let gc_then_unblock = async {
        wait_for_lock(&s.pool, "ShareLock", true, GC_LOCK_KEY).await;
        wait_for_lock(&s.pool, "ExclusiveLock", true, TRASH_LOCK_KEY).await;
        let (pool, dir) = (s.pool.clone(), s.data_dir.clone());
        let gc = tokio::spawn(async move { run_gc_once(&pool, &dir, HOUR).await.unwrap() });
        wait_for_lock(&s.pool, "ExclusiveLock", false, TRASH_LOCK_KEY).await;
        assert!(s.on_disk(blob));
        blocker.rollback().await.unwrap();
        gc.await.unwrap()
    };
    let ((status, body), stats) = tokio::join!(restore, gc_then_unblock);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["restored"], json!([node]));
    assert_eq!((stats.trash_expired, stats.blobs_deleted), (0, 0));
    assert!(s.on_disk(blob));
    assert!(s.get_node(node).await["deleted_at"].is_null());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_keeps_blobs_used_by_a_share_link_while_it_is_active(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let (shared, current) = (s.put_blob().await, s.put_blob().await);
    assert_eq!(s.commit(node, 1, "AAAA", &[shared]).await, StatusCode::OK);

    let body = json!({
        "node_id": node,
        "encrypted_payload_b64": B64.encode(b"sealed-share"),
        "expires_at": null,
    });
    let (status, created) = s
        .send_json(Method::POST, "/api/v1/shares", body, Some(TOKEN))
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let share_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();

    // The file moves on; the key blob is now only kept by the old version and the share link.
    assert_eq!(s.commit(node, 2, "BBBB", &[current]).await, StatusCode::OK);
    s.backdate_versions(40).await;
    s.age(shared).await;
    s.age(current).await;

    let blob_uri = format!("/api/v1/share/{share_id}/blobs/{shared}");
    let (gc_result, response) = tokio::join!(
        run_gc_once(&s.pool, &s.data_dir, HOUR),
        s.raw(Method::GET, blob_uri, Body::empty(), None),
    );
    let stats = gc_result.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    assert_eq!(bytes.as_ref(), BLOB);
    assert_eq!((stats.versions_expired, stats.blobs_deleted), (1, 0));
    assert!(s.on_disk(shared) && s.on_disk(current));

    // Once the link is turned off, the unreferenced version blob can be reclaimed.
    let uri = format!("/api/v1/shares/{share_id}");
    let (status, _) = s.send(Method::DELETE, uri, Body::empty(), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!(stats.blobs_deleted, 1);
    assert!(!s.on_disk(shared) && s.on_disk(current));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_link_keeps_what_its_owner_sealed_and_can_end_later_or_never(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let blob = s.put_blob().await;
    assert_eq!(s.commit(node, 1, "AAAA", &[blob]).await, StatusCode::OK);
    let body = json!({ "node_id": node, "encrypted_payload_b64": B64.encode(b"sealed-share") });
    let (status, created) = s.send_json(Method::POST, "/api/v1/shares", body, Some(TOKEN)).await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let id = created["id"].as_str().unwrap().to_string();
    let (secret, expiry) = (format!("/api/v1/shares/{id}/secret"), format!("/api/v1/shares/{id}/expiry"));
    let public = format!("/api/v1/share/{id}");
    let listed = || async {
        let (status, list) = s.send(Method::GET, "/api/v1/shares".into(), Body::empty(), Some(TOKEN)).await;
        assert_eq!(status, StatusCode::OK);
        list.as_array().unwrap().first().cloned().unwrap_or(Value::Null)
    };
    let put = |uri: &str, body: Value| {
        let uri = uri.to_string();
        let s = &s;
        async move { s.send_json(Method::PUT, &uri, body, Some(TOKEN)).await }
    };

    // A link from an app that seals nothing has nothing, and says that this server can change it.
    let link = listed().await;
    assert_eq!((link.get("owner_secret_b64"), &link["can_change"]), (None, &json!(true)));

    let sealed = B64.encode([7u8; 300]);
    assert_eq!(put(&secret, json!({ "owner_secret_b64": sealed })).await.0, StatusCode::NO_CONTENT);
    assert_eq!(listed().await["owner_secret_b64"], sealed);
    for (bad, why) in [
        (json!({ "owner_secret_b64": "not base64!" }), "not base64"),
        (json!({ "owner_secret_b64": "" }), "empty"),
        (json!({ "owner_secret_b64": B64.encode(vec![7u8; 4097]) }), "too long"),
    ] {
        assert_eq!(put(&secret, bad).await.0, StatusCode::BAD_REQUEST, "{why}");
    }
    assert_eq!(listed().await["owner_secret_b64"], sealed);
    // Nobody reads it without signing in, and the page of the link does not hand it out.
    assert_eq!(s.send_json(Method::PUT, &secret, json!({ "owner_secret_b64": sealed }), None).await.0, StatusCode::UNAUTHORIZED);
    let (status, shown) = s.send(Method::GET, public.clone(), Body::empty(), None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!shown.to_string().contains(&sealed), "{shown}");

    let later = chrono::Utc::now().timestamp() + 3600;
    let (status, changed) = put(&expiry, json!({ "expires_at": later })).await;
    assert_eq!((status, &changed["expires_at"]), (StatusCode::OK, &json!(later)));
    assert_eq!(listed().await["expires"], later);
    for past in [0, chrono::Utc::now().timestamp() - 1] {
        assert_eq!(put(&expiry, json!({ "expires_at": past })).await.0, StatusCode::BAD_REQUEST);
    }
    assert_eq!(listed().await["expires"], later);
    let (status, changed) = put(&expiry, json!({})).await;
    assert_eq!((status, &changed["expires_at"]), (StatusCode::OK, &Value::Null));
    assert_eq!(listed().await["expires"], Value::Null);
    assert_eq!(s.send(Method::GET, public.clone(), Body::empty(), None).await.0, StatusCode::OK);

    // Neither for a link that is not there, nor for one that has ended, was turned off or is in the trash.
    let other = Uuid::new_v4();
    let refused = || async {
        for (uri, body) in [
            (secret.clone(), json!({ "owner_secret_b64": sealed })),
            (expiry.clone(), json!({ "expires_at": later })),
        ] {
            assert_eq!(put(&uri, body).await.0, StatusCode::NOT_FOUND, "{uri}");
        }
    };
    assert_eq!(
        put(&format!("/api/v1/shares/{other}/secret"), json!({ "owner_secret_b64": sealed })).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(put(&format!("/api/v1/shares/{other}/expiry"), json!({})).await.0, StatusCode::NOT_FOUND);
    s.delete(node).await;
    refused().await;
    assert_eq!(s.restore(node).await.0, StatusCode::OK);
    assert_eq!(put(&expiry, json!({ "expires_at": later })).await.0, StatusCode::OK);
    sqlx::query("UPDATE shares SET expires_at = NOW() - INTERVAL '1 second' WHERE id = $1::UUID")
        .bind(&id)
        .execute(&s.pool)
        .await
        .unwrap();
    // One that has ended stays ended.
    refused().await;
    assert_eq!(s.send(Method::GET, public.clone(), Body::empty(), None).await.0, StatusCode::NOT_FOUND);
    sqlx::query("UPDATE shares SET expires_at = NULL WHERE id = $1::UUID").bind(&id).execute(&s.pool).await.unwrap();
    let (status, _) = s.send(Method::DELETE, format!("/api/v1/shares/{id}"), Body::empty(), Some(TOKEN)).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    refused().await;
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn expired_or_inaccessible_folder_share_rejects_page_changes(pool: PgPool) {
    let s = Server::new(pool);
    let folder = Uuid::new_v4();
    let (status, _) = s
        .send_json(
            Method::POST,
            "/api/v1/nodes",
            json!({
                "id": folder,
                "is_dir": true,
                "encrypted_meta_b64": B64.encode(b"folder"),
                "version": 1,
                "chunks": []
            }),
            Some(TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    let (status, created) = s
        .send_json(
            Method::POST,
            "/api/v1/shares",
            json!({
                "node_id": folder,
                "encrypted_payload_b64": B64.encode(b"sealed-folder-share"),
                "expires_at": null
            }),
            Some(TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{created}");
    let share_id = Uuid::parse_str(created["id"].as_str().unwrap()).unwrap();
    let manifest = format!("/api/v1/share/{share_id}");
    let page = format!("/api/v1/shares/{share_id}/pages/0");
    let page_body = json!({ "encrypted_page_b64": B64.encode(b"sealed-page") });

    assert_eq!(
        s.send_json(Method::PUT, &page, page_body.clone(), Some(TOKEN))
            .await
            .0,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        s.send(Method::GET, manifest.clone(), Body::empty(), None)
            .await
            .0,
        StatusCode::OK
    );

    s.delete(folder).await;
    assert_eq!(
        s.send(Method::GET, manifest.clone(), Body::empty(), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send_json(Method::PUT, &page, page_body.clone(), Some(TOKEN))
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    assert_eq!(s.restore(folder).await.0, StatusCode::OK);
    sqlx::query("UPDATE shares SET expires_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(share_id)
        .execute(&s.pool)
        .await
        .unwrap();
    assert_eq!(
        s.send(Method::GET, manifest.clone(), Body::empty(), None)
            .await
            .0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send_json(Method::PUT, &page, page_body.clone(), Some(TOKEN))
            .await
            .0,
        StatusCode::NOT_FOUND
    );

    sqlx::query(
        "UPDATE nodes SET deleted_at = NOW(), purged_at = NOW() WHERE id = $1",
    )
    .bind(folder)
    .execute(&s.pool)
    .await
    .unwrap();
    assert_eq!(
        s.send(Method::GET, manifest, Body::empty(), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        s.send_json(Method::PUT, &page, page_body, Some(TOKEN))
            .await
            .0,
        StatusCode::NOT_FOUND
    );
}

async fn wait_for_lock(pool: &PgPool, mode: &str, granted: bool, key: i64) {
    for _ in 0..500 {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
             WHERE locktype = 'advisory' AND mode = $1 AND granted = $2
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND (classid::bigint << 32 | objid::bigint) = $3)",
        )
        .bind(mode)
        .bind(granted)
        .bind(key)
        .fetch_one(pool)
        .await
        .unwrap();
        if found {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {mode} (granted = {granted}) appeared for key {key}");
}
