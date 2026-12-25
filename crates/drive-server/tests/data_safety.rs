//! Tests that the server never loses committed data. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test data_safety -- --ignored`

use std::{
    path::PathBuf,
    time::{Duration, SystemTime},
};

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use drive_server::{build_router, run_gc_once, AppState, BlobStore, GC_LOCK_KEY};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const HOUR: Duration = Duration::from_secs(3600);
const TOKEN: &str = "test-token";
const BLOB: &[u8] = b"encrypted-chunk";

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
        let data_dir = std::env::temp_dir().join(format!("opsdesk-safety-{}", Uuid::new_v4()));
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

    async fn send(&self, method: Method, uri: String, body: Body) -> (StatusCode, Value) {
        self.send_auth(method, uri, body, Some(TOKEN)).await
    }

    async fn send_auth(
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
        if let Some(tok) = bearer {
            req = req.header("authorization", format!("Bearer {tok}"));
        }
        let resp = self.app.clone().oneshot(req.body(body).unwrap()).await.unwrap();
        let status = resp.status();
        let bytes = resp.into_body().collect().await.unwrap().to_bytes();
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn put_blob(&self) -> Uuid {
        let id = Uuid::new_v4();
        let (status, _) = self
            .send(Method::PUT, format!("/api/v1/blobs/{id}"), Body::from(BLOB))
            .await;
        assert_eq!(status, StatusCode::CREATED);
        id
    }

    async fn commit(&self, node: Uuid, version: i64, meta: &str, blobs: &[Uuid]) -> StatusCode {
        self.commit_raw(commit_body(node, version, meta, blobs)).await.0
    }

    async fn commit_raw(&self, body: Value) -> (StatusCode, Value) {
        let body = Body::from(body.to_string());
        self.send(Method::POST, "/api/v1/nodes".into(), body).await
    }

    async fn get(&self, node: Uuid) -> (StatusCode, Value) {
        self.send(Method::GET, format!("/api/v1/nodes/{node}"), Body::empty())
            .await
    }

    async fn delete(&self, node: Uuid) {
        let uri = format!("/api/v1/nodes/{node}");
        let (status, _) = self.send(Method::DELETE, uri, Body::empty()).await;
        assert_eq!(status, StatusCode::NO_CONTENT);
    }

    /// Make a blob look like it was uploaded two hours ago.
    fn age(&self, blob: Uuid) {
        let file = std::fs::File::open(self.blobs.paths_for(blob).1).unwrap();
        file.set_modified(SystemTime::now() - 2 * HOUR).unwrap();
    }

    fn on_disk(&self, blob: Uuid) -> bool {
        self.blobs.paths_for(blob).1.exists()
    }

    async fn event_count(&self) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM sync_events")
            .fetch_one(&self.pool)
            .await
            .unwrap()
    }
}

fn commit_body(node: Uuid, version: i64, meta: &str, blobs: &[Uuid]) -> Value {
    let chunks: Vec<Value> = blobs
        .iter()
        .enumerate()
        .map(|(i, id)| json!({ "chunk_index": i, "blob_id": id, "size_bytes": BLOB.len() }))
        .collect();
    json!({ "id": node, "version": version, "encrypted_meta_b64": meta, "chunks": chunks })
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn commit_rejects_chunks_that_could_not_be_downloaded(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let stored = s.put_blob().await;

    assert_eq!(s.commit(node, 1, "AAAA", &[stored, Uuid::new_v4()]).await, StatusCode::CONFLICT);

    let mut wrong_size = commit_body(node, 1, "AAAA", &[stored]);
    wrong_size["chunks"][0]["size_bytes"] = json!(BLOB.len() + 1);
    assert_eq!(s.commit_raw(wrong_size).await.0, StatusCode::CONFLICT);

    for bad_index in [-1, 1] {
        let mut gap = commit_body(node, 1, "AAAA", &[stored]);
        gap["chunks"][0]["chunk_index"] = json!(bad_index);
        assert_eq!(s.commit_raw(gap).await.0, StatusCode::BAD_REQUEST);
    }
    let mut duplicate = commit_body(node, 1, "AAAA", &[stored, stored]);
    duplicate["chunks"][1]["chunk_index"] = json!(0);
    assert_eq!(s.commit_raw(duplicate).await.0, StatusCode::BAD_REQUEST);

    // None of the rejected commits left anything behind.
    assert_eq!(s.get(node).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.event_count().await, 0);

    assert_eq!(s.commit(node, 1, "AAAA", &[stored]).await, StatusCode::OK);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn stale_or_skipped_versions_never_overwrite(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let (a, b, c) = (s.put_blob().await, s.put_blob().await, s.put_blob().await);

    assert_eq!(s.commit(node, 1, "AAAA", &[a]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "BBBB", &[b]).await, StatusCode::OK);
    for version in [1, 2, 4] {
        assert_eq!(s.commit(node, version, "CCCC", &[c]).await, StatusCode::CONFLICT);
    }

    let (_, stored) = s.get(node).await;
    assert_eq!(stored["version"], 2);
    assert_eq!(stored["encrypted_meta_b64"], "BBBB");
    assert_eq!(stored["chunks"][0]["blob_id"], json!(b));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn retrying_a_commit_is_harmless_but_deleted_nodes_stay_deleted(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let blob = s.put_blob().await;

    assert_eq!(s.commit(node, 1, "AAAA", &[blob]).await, StatusCode::OK);
    // A retry re-seals the metadata, so its bytes differ; the stored commit is kept.
    let (status, retried) = s.commit_raw(commit_body(node, 1, "BBBB", &[blob])).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(retried["encrypted_meta_b64"], "AAAA");
    assert_eq!(s.event_count().await, 1);

    // Without chunks, different metadata may be a different edit: never report it as saved.
    let empty = Uuid::new_v4();
    assert_eq!(s.commit(empty, 1, "AAAA", &[]).await, StatusCode::OK);
    assert_eq!(s.commit(empty, 1, "AAAA", &[]).await, StatusCode::OK);
    assert_eq!(s.commit(empty, 1, "BBBB", &[]).await, StatusCode::CONFLICT);

    s.delete(node).await;
    for version in [1, 2] {
        assert_eq!(s.commit(node, version, "AAAA", &[blob]).await, StatusCode::CONFLICT);
    }
    assert!(!s.get(node).await.1["deleted_at"].is_null());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn exactly_one_of_two_concurrent_edits_wins(pool: PgPool) {
    let s = Server::new(pool);
    for _ in 0..20 {
        let node = Uuid::new_v4();
        // Version 1 races two creations, version 2 races two edits of the winner.
        for version in [1, 2] {
            let (a, b) = (s.put_blob().await, s.put_blob().await);
            let (blobs_a, blobs_b) = ([a], [b]);
            let (ra, rb) = tokio::join!(
                s.commit(node, version, "AAAA", &blobs_a),
                s.commit(node, version, "BBBB", &blobs_b),
            );
            let winner = match (ra, rb) {
                (StatusCode::OK, StatusCode::CONFLICT) => a,
                (StatusCode::CONFLICT, StatusCode::OK) => b,
                other => panic!("expected exactly one winner, got {other:?}"),
            };
            assert_eq!(s.get(node).await.1["chunks"][0]["blob_id"], json!(winner));
        }
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_deletes_only_expired_orphans(pool: PgPool) {
    let s = Server::new(pool);
    let (committed, deleted, orphan, resumed, recent) = (
        s.put_blob().await,
        s.put_blob().await,
        s.put_blob().await,
        s.put_blob().await,
        s.put_blob().await,
    );
    let deleted_node = Uuid::new_v4();
    assert_eq!(s.commit(Uuid::new_v4(), 1, "AAAA", &[committed]).await, StatusCode::OK);
    assert_eq!(s.commit(deleted_node, 1, "AAAA", &[deleted]).await, StatusCode::OK);
    s.delete(deleted_node).await;
    for blob in [committed, deleted, orphan, resumed] {
        s.age(blob);
    }
    // A resumed upload asks whether its chunk is still there.
    let uri = format!("/api/v1/blobs/{resumed}");
    assert_eq!(s.send(Method::HEAD, uri, Body::empty()).await.0, StatusCode::OK);

    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();

    assert_eq!((stats.blobs_scanned, stats.blobs_deleted), (5, 2));
    assert!(s.on_disk(committed) && s.on_disk(resumed) && s.on_disk(recent));
    assert!(!s.on_disk(orphan) && !s.on_disk(deleted));

    // An upload whose chunk expired fails loudly instead of storing a broken file.
    assert_eq!(s.commit(Uuid::new_v4(), 1, "AAAA", &[orphan]).await, StatusCode::CONFLICT);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_waits_for_an_in_flight_commit_and_keeps_its_blobs(pool: PgPool) {
    let s = Server::new(pool);
    let (node, blob) = (Uuid::new_v4(), s.put_blob().await);
    s.age(blob);

    // Another transaction holds the node's row, so the commit stalls after checking its blobs.
    let mut blocker = s.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO nodes (id, encrypted_meta) VALUES ($1, 'x')")
        .bind(node)
        .execute(&mut *blocker)
        .await
        .unwrap();

    let blobs = [blob];
    let commit = s.commit(node, 1, "AAAA", &blobs);
    let gc_then_unblock = async {
        wait_for_lock(&s.pool, "ShareLock", true).await;
        let (pool, dir) = (s.pool.clone(), s.data_dir.clone());
        let gc = tokio::spawn(async move { run_gc_once(&pool, &dir, HOUR).await.unwrap() });
        // GC has found the blob unreferenced and is now queued behind the commit.
        wait_for_lock(&s.pool, "ExclusiveLock", false).await;
        assert!(s.on_disk(blob));
        blocker.rollback().await.unwrap();
        gc.await.unwrap()
    };
    let (status, stats) = tokio::join!(commit, gc_then_unblock);

    assert_eq!(status, StatusCode::OK);
    assert_eq!(stats.blobs_deleted, 0);
    assert!(s.on_disk(blob));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn replaced_keys_are_always_archived(pool: PgPool) {
    let s = Server::new(pool);
    let put = |key: &'static str| {
        let body = json!({ "salt_b64": "AAAA", "wrapped_master_key_b64": key }).to_string();
        s.send(Method::PUT, "/api/v1/keystore/default".into(), Body::from(body))
    };
    let archived = || async {
        sqlx::query_scalar::<_, String>(
            "SELECT encode(wrapped_master_key, 'base64') FROM key_store_archive ORDER BY archive_id",
        )
        .fetch_all(&s.pool)
        .await
        .unwrap()
    };

    // Even when two clients create the keystore at once, the loser's keys survive.
    let (a, b) = tokio::join!(put("AAAA"), put("BBBB"));
    assert_eq!((a.0, b.0), (StatusCode::OK, StatusCode::OK));
    let uri = "/api/v1/keystore/default";
    let (_, current) = s.send(Method::GET, uri.into(), Body::empty()).await;
    let current = current["wrapped_master_key_b64"].as_str().unwrap().to_string();
    let loser = if current == "AAAA" { "BBBB" } else { "AAAA" };
    assert_eq!(archived().await, [loser]);

    assert_eq!(put("CCCC").await.0, StatusCode::OK);
    assert_eq!(put("CCCC").await.0, StatusCode::OK); // unchanged: nothing to archive
    assert_eq!(archived().await, [loser.to_string(), current]);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn commits_files_larger_than_the_2_mib_json_limit(pool: PgPool) {
    let s = Server::new(pool);
    // 30,000 chunks is a 29 GiB file. Empty blobs keep the test fast.
    let blobs: Vec<Uuid> = (0..30_000).map(|_| Uuid::new_v4()).collect();
    for id in &blobs {
        let (shard, path) = s.blobs.paths_for(*id);
        std::fs::create_dir_all(shard).unwrap();
        std::fs::write(path, b"").unwrap();
    }
    let node = Uuid::new_v4();
    let mut body = commit_body(node, 1, "AAAA", &blobs);
    for chunk in body["chunks"].as_array_mut().unwrap() {
        chunk["size_bytes"] = json!(0);
    }
    assert!(body.to_string().len() > 2 * 1024 * 1024);
    assert_eq!(s.commit_raw(body).await.0, StatusCode::OK);

    let (_, stored) = s.get(node).await;
    let stored: Vec<&str> = stored["chunks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["blob_id"].as_str().unwrap())
        .collect();
    assert!(stored.into_iter().eq(blobs.iter().map(Uuid::to_string)));

    // Other JSON endpoints keep the small limit.
    let big = json!({ "salt_b64": "A".repeat(3 << 20), "wrapped_master_key_b64": "AAAA" });
    let uri = "/api/v1/keystore/default";
    let (status, _) = s.send(Method::PUT, uri.into(), Body::from(big.to_string())).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn zero_knowledge_auth_register_login_session_and_logout(pool: PgPool) {
    let s = Server::new(pool);

    // Initially no users, no keystore.
    let (status, body) = s
        .send_auth(Method::GET, "/api/v1/auth/status".into(), Body::empty(), None)
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["has_users"], false);
    assert_eq!(body["has_keystore"], false);

    // Register owner account with blind 64-hex account_id, 16-byte salt, and 32-byte auth_key.
    let account_id = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    let salt_b64 = "AAAAAAAAAAAAAAAAAAAAAA=="; // 16 bytes
    let auth_key_b64 = "AQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQEBAQE="; // 32 bytes
    let reg = json!({
        "account_id": account_id,
        "salt_b64": salt_b64,
        "auth_key_b64": auth_key_b64,
        "keystore": {
            "salt_b64": salt_b64,
            "wrapped_master_key_b64": "AAAA"
        }
    });
    let (status, reg_resp) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/register".into(),
            Body::from(reg.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let session_1 = reg_resp["session_token"].as_str().unwrap().to_string();
    assert!(session_1.starts_with("opsd_"));

    // Second registration is blocked with 409 Conflict.
    let (status, _) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/register".into(),
            Body::from(reg.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Session token works on protected endpoints without API_TOKEN.
    let (status, _) = s
        .send_auth(
            Method::GET,
            "/api/v1/nodes".into(),
            Body::empty(),
            Some(&session_1),
        )
        .await;
    assert_eq!(status, StatusCode::OK);

    // Challenge returns the user's salt; wrong auth_key fails login; right auth_key issues session_2.
    let (status, ch) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/challenge".into(),
            Body::from(json!({ "account_id": account_id }).to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(ch["salt_b64"], salt_b64);

    let bad_login = json!({
        "account_id": account_id,
        "auth_key_b64": "AgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI="
    });
    let (status, _) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/login".into(),
            Body::from(bad_login.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let good_login = json!({
        "account_id": account_id,
        "auth_key_b64": auth_key_b64
    });
    let (status, login_resp) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/login".into(),
            Body::from(good_login.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK);
    let session_2 = login_resp["session_token"].as_str().unwrap().to_string();
    assert_ne!(session_1, session_2);

    // Logout revokes session_2; subsequent API call with session_2 returns 401.
    let (status, _) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/logout".into(),
            Body::empty(),
            Some(&session_2),
        )
        .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, _) = s
        .send_auth(
            Method::GET,
            "/api/v1/nodes".into(),
            Body::empty(),
            Some(&session_2),
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
}

async fn wait_for_lock(pool: &PgPool, mode: &str, granted: bool) {
    for _ in 0..500 {
        let found: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks
             WHERE locktype = 'advisory' AND mode = $1 AND granted = $2
               AND database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND (classid::bigint << 32 | objid::bigint) = $3)",
        )
        .bind(mode)
        .bind(granted)
        .bind(GC_LOCK_KEY)
        .fetch_one(pool)
        .await
        .unwrap();
        if found {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("no {mode} (granted = {granted}) appeared");
}
