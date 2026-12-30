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
use drive_server::{build_router, run_gc, run_gc_once, AppState, BlobStore, GC_LOCK_KEY};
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
        // Windows only changes the time of a file that is open for writing.
        let path = self.blobs.paths_for(blob).1;
        let file = std::fs::File::options().write(true).open(path).unwrap();
        file.set_modified(SystemTime::now() - 2 * HOUR).unwrap();
    }

    fn on_disk(&self, blob: Uuid) -> bool {
        self.blobs.paths_for(blob).1.exists()
    }

    async fn commit_in(&self, parent: Option<Uuid>, is_dir: bool, blobs: &[Uuid]) -> Uuid {
        let node = Uuid::new_v4();
        let mut body = commit_body(node, 1, "AAAA", blobs);
        body["parent_id"] = json!(parent);
        body["is_dir"] = json!(is_dir);
        assert_eq!(self.commit_raw(body).await.0, StatusCode::OK);
        node
    }

    async fn restore(&self, node: Uuid, contents: bool) -> (StatusCode, Value) {
        let uri = format!("/api/v1/trash/{node}/restore?contents={contents}");
        self.send(Method::POST, uri, Body::empty()).await
    }

    async fn purge(&self, node: Uuid) -> (StatusCode, Value) {
        self.send(Method::DELETE, format!("/api/v1/trash/{node}"), Body::empty())
            .await
    }

    async fn trash_ids(&self) -> Vec<Value> {
        let (status, trash) = self
            .send(Method::GET, "/api/v1/trash".into(), Body::empty())
            .await;
        assert_eq!(status, StatusCode::OK);
        let items = trash.as_array().unwrap();
        items.iter().map(|item| item["id"].clone()).collect()
    }

    async fn version_numbers(&self, node: Uuid) -> Vec<i64> {
        let uri = format!("/api/v1/nodes/{node}/versions");
        let (status, versions) = self.send(Method::GET, uri, Body::empty()).await;
        assert_eq!(status, StatusCode::OK);
        let versions = versions.as_array().unwrap();
        versions.iter().map(|v| v["version"].as_i64().unwrap()).collect()
    }

    /// Make a node look like it was deleted `days` ago.
    async fn trashed_days_ago(&self, node: Uuid, days: i32) {
        sqlx::query("UPDATE nodes SET deleted_at = NOW() - make_interval(days => $2) WHERE id = $1")
            .bind(node)
            .bind(days)
            .execute(&self.pool)
            .await
            .unwrap();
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

    // A child cannot point at a missing node or a file.
    let mut missing_parent = commit_body(Uuid::new_v4(), 1, "AAAA", &[]);
    missing_parent["parent_id"] = json!(Uuid::new_v4());
    assert_eq!(s.commit_raw(missing_parent).await.0, StatusCode::BAD_REQUEST);

    let mut file_parent = commit_body(Uuid::new_v4(), 1, "AAAA", &[]);
    file_parent["parent_id"] = json!(node);
    assert_eq!(s.commit_raw(file_parent).await.0, StatusCode::BAD_REQUEST);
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
async fn referenced_blobs_cannot_be_replaced(pool: PgPool) {
    let s = Server::new(pool);
    let live = s.put_blob().await;
    let node = Uuid::new_v4();
    assert_eq!(s.commit(node, 1, "AAAA", &[live]).await, StatusCode::OK);

    let (status, _) = s
        .send(Method::PUT, format!("/api/v1/blobs/{live}"), Body::from("replacement"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let old = s.put_blob().await;
    assert_eq!(s.commit(node, 2, "BBBB", &[old]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 3, "CCCC", &[live]).await, StatusCode::OK);
    let (status, _) = s
        .send(Method::PUT, format!("/api/v1/blobs/{old}"), Body::from("replacement"))
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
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
async fn a_second_rename_at_the_same_version_is_a_conflict_not_a_retry(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let blob = s.put_blob().await;
    assert_eq!(s.commit(node, 1, "AAAA", &[blob]).await, StatusCode::OK);

    assert_eq!(s.commit(node, 2, "BBBB", &[blob]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "CCCC", &[blob]).await, StatusCode::CONFLICT);
    // Sending the very same rename again is still a harmless retry.
    assert_eq!(s.commit(node, 2, "BBBB", &[blob]).await, StatusCode::OK);
    assert_eq!(s.get(node).await.1["encrypted_meta_b64"], "BBBB");

    // New contents are recognised by their chunks, however the metadata was sealed.
    let edited = s.put_blob().await;
    assert_eq!(s.commit(node, 3, "DDDD", &[edited]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 3, "EEEE", &[edited]).await, StatusCode::OK);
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

    assert_eq!((stats.blobs_scanned, stats.blobs_deleted), (5, 1));
    // Deleted items can still be restored from the trash.
    assert!(s.on_disk(committed) && s.on_disk(deleted));
    assert!(s.on_disk(resumed) && s.on_disk(recent) && !s.on_disk(orphan));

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

    // Nor could a new account replace the keys while the trash still needs them.
    let trashed = s.commit_in(None, false, &[]).await;
    s.delete(trashed).await;
    sqlx::query("DELETE FROM users").execute(&s.pool).await.unwrap();
    let (status, _) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/register".into(),
            Body::from(reg.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(s.purge(trashed).await.0, StatusCode::OK);
    // An empty-server replacement of an existing bundle requires the server API token.
    let (status, _) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/register".into(),
            Body::from(reg.to_string()),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let (status, reg_resp) = s
        .send_auth(
            Method::POST,
            "/api/v1/auth/register".into(),
            Body::from(reg.to_string()),
            Some(TOKEN),
        )
        .await;
    assert_eq!(status, StatusCode::CREATED);
    let session_1 = reg_resp["session_token"].as_str().unwrap().to_string();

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

    // A name that is not there looks the same to a stranger, however often they ask.
    let mut salts = Vec::new();
    for name in ["1", "1", "2"] {
        let unknown = json!({ "account_id": name.repeat(64) });
        let ask = Body::from(unknown.to_string());
        let (status, ch) = s.send_auth(Method::POST, "/api/v1/auth/challenge".into(), ask, None).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ch.as_object().unwrap().len(), 1);
        assert_eq!(ch["salt_b64"].as_str().unwrap().len(), salt_b64.len());
        salts.push(ch["salt_b64"].clone());
        let guess = json!({ "account_id": name.repeat(64), "auth_key_b64": auth_key_b64 });
        let ask = Body::from(guess.to_string());
        let (status, _) = s.send_auth(Method::POST, "/api/v1/auth/login".into(), ask, None).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
    }
    assert!(salts[0] == salts[1] && salts[0] != salts[2]);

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

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn restoring_from_trash_brings_back_an_unchanged_reachable_node(pool: PgPool) {
    let s = Server::new(pool);
    let blob = s.put_blob().await;
    let outer = s.commit_in(None, true, &[]).await;
    let inner = s.commit_in(Some(outer), true, &[]).await;
    let file = s.commit_in(Some(inner), false, &[blob]).await;
    let sibling = s.commit_in(Some(inner), false, &[]).await;
    let (_, before) = s.get(file).await;

    assert_eq!(s.restore(file, false).await.0, StatusCode::NOT_FOUND);
    for node in [sibling, file, inner, outer] {
        s.delete(node).await;
    }
    assert!(!s.get(file).await.1["deleted_at"].is_null());
    assert_eq!(s.trash_ids().await.len(), 4);
    let events = s.event_count().await;

    // The folders above it come back first, and nothing else does.
    let (status, result) = s.restore(file, false).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(result["restored"], json!([outer, inner, file]));
    assert_eq!(s.trash_ids().await, [json!(sibling)]);
    let (_, after) = s.get(file).await;
    for field in ["parent_id", "version", "encrypted_meta_b64", "chunks", "deleted_at"] {
        assert_eq!(after[field], before[field], "{field}");
    }
    let uri = format!("/api/v1/sync/changes?since={events}");
    let (_, changes) = s.send(Method::GET, uri, Body::empty()).await;
    let changes: Vec<_> = changes["events"].as_array().unwrap().iter()
        .map(|e| (e["action"].clone(), e["node_id"].clone()))
        .collect();
    assert_eq!(changes, [outer, inner, file].map(|id| (json!("UPSERT"), json!(id))));
    // It is an ordinary node again.
    let mut edit = commit_body(file, 2, "BBBB", &[blob]);
    edit["parent_id"] = json!(inner);
    assert_eq!(s.commit_raw(edit).await.0, StatusCode::OK);

    // With its contents, except a file whose chunks were reclaimed in the past.
    s.delete(file).await;
    s.delete(inner).await;
    std::fs::remove_file(s.blobs.paths_for(blob).1).unwrap();
    let (_, result) = s.restore(inner, true).await;
    assert_eq!(result, json!({ "restored": [inner, sibling], "incomplete": [file] }));
    assert_eq!(s.restore(file, false).await.0, StatusCode::CONFLICT);
    assert_eq!(s.trash_ids().await, [json!(file)]);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn deleting_for_good_spares_live_items_and_is_remembered(pool: PgPool) {
    let s = Server::new(pool);
    let (blob, old_blob) = (s.put_blob().await, s.put_blob().await);
    let folder = s.commit_in(None, true, &[]).await;
    let file = s.commit_in(Some(folder), false, &[old_blob]).await;
    let mut edit = commit_body(file, 2, "BBBB", &[blob]);
    edit["parent_id"] = json!(folder);
    assert_eq!(s.commit_raw(edit).await.0, StatusCode::OK);
    s.age(blob);
    s.age(old_blob);

    assert_eq!(s.purge(folder).await.0, StatusCode::NOT_FOUND); // not in the trash
    s.delete(folder).await;
    assert_eq!(s.purge(folder).await.0, StatusCode::CONFLICT); // the file in it is live
    assert!(s.get(file).await.1["deleted_at"].is_null());

    s.delete(file).await;
    let (status, result) = s.purge(folder).await;
    assert_eq!((status, &result["purged"]), (StatusCode::OK, &json!(2)));
    assert!(s.trash_ids().await.is_empty());
    assert_eq!(s.restore(file, false).await.0, StatusCode::NOT_FOUND);
    assert_eq!(s.purge(file).await.0, StatusCode::NOT_FOUND);

    // A device that was offline can still tell that the file was deleted, and cannot bring it back.
    let (status, gone) = s.get(file).await;
    assert_eq!(status, StatusCode::OK);
    assert!(!gone["deleted_at"].is_null());
    assert_eq!((&gone["encrypted_meta_b64"], &gone["chunks"]), (&json!(""), &json!([])));
    assert_eq!(s.commit(file, 3, "CCCC", &[blob]).await, StatusCode::CONFLICT);

    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!(stats.blobs_deleted, 2);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn emptying_the_trash_deletes_all_of_it_and_nothing_else(pool: PgPool) {
    let s = Server::new(pool);
    let blobs = [s.put_blob().await, s.put_blob().await, s.put_blob().await, s.put_blob().await];
    let kept = s.commit_in(None, false, &[blobs[0]]).await;
    // A folder with a folder and a file in it, all in the trash, and a file of its own.
    let folder = s.commit_in(None, true, &[]).await;
    let inner = s.commit_in(Some(folder), true, &[]).await;
    let deep = s.commit_in(Some(inner), false, &[blobs[1]]).await;
    let alone = s.commit_in(None, false, &[blobs[2]]).await;
    // A folder in the trash with a file that is not.
    let holding = s.commit_in(None, true, &[]).await;
    let live = s.commit_in(Some(holding), false, &[blobs[3]]).await;
    for node in [deep, inner, folder, alone, holding] {
        s.delete(node).await;
    }
    blobs.iter().for_each(|blob| s.age(*blob));

    let empty = || s.send(Method::DELETE, "/api/v1/trash".into(), Body::empty());
    assert_eq!(empty().await, (StatusCode::OK, json!({ "purged": 4 })));
    assert_eq!(s.trash_ids().await, [json!(holding)]);
    for node in [kept, live] {
        assert!(s.get(node).await.1["deleted_at"].is_null());
    }
    // What is gone stays known as deleted, and is not counted twice.
    assert_eq!(s.get(deep).await.1["encrypted_meta_b64"], json!(""));
    assert_eq!(s.restore(alone, false).await.0, StatusCode::NOT_FOUND);
    assert_eq!(empty().await, (StatusCode::OK, json!({ "purged": 0 })));

    // Once its file is in the trash too, both go.
    s.delete(live).await;
    assert_eq!(empty().await.1, json!({ "purged": 2 }));
    assert!(s.trash_ids().await.is_empty());
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!(stats.blobs_deleted, 3);
    assert!(s.get(kept).await.1["deleted_at"].is_null());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn replaced_versions_are_kept_and_can_be_committed_again(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let (a, b, c) = (s.put_blob().await, s.put_blob().await, s.put_blob().await);
    assert_eq!(s.commit(node, 1, "AAAA", &[a, b]).await, StatusCode::OK);
    assert_eq!(s.version_numbers(node).await, [0i64; 0]);
    let (_, mut first) = s.get(node).await;
    // These are about the item, not the version.
    for only_now in ["created_at", "contents_at"] {
        assert!(first.as_object_mut().unwrap().remove(only_now).is_some());
    }
    assert_eq!(s.commit(node, 2, "BBBB", &[c]).await, StatusCode::OK);
    // Neither a retry nor a rejected commit adds a version.
    assert_eq!(s.commit(node, 2, "BBBB", &[c]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "CCCC", &[a]).await, StatusCode::CONFLICT);
    assert_eq!(s.version_numbers(node).await, [1]);

    let uri = format!("/api/v1/nodes/{node}/versions/1");
    assert_eq!(s.send(Method::GET, uri, Body::empty()).await, (StatusCode::OK, first));
    assert_eq!(s.commit(node, 3, "DDDD", &[a, b]).await, StatusCode::OK);
    assert_eq!(s.version_numbers(node).await, [2, 1]);

    for uri in [
        format!("/api/v1/nodes/{node}/versions/3"),
        format!("/api/v1/nodes/{}/versions", Uuid::new_v4()),
    ] {
        assert_eq!(s.send(Method::GET, uri, Body::empty()).await.0, StatusCode::NOT_FOUND);
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn gc_reclaims_trash_and_old_versions_only_after_30_days(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let (old, shared, trashed) = (s.put_blob().await, s.put_blob().await, s.put_blob().await);
    assert_eq!(s.commit(node, 1, "AAAA", &[old, shared]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "BBBB", &[shared]).await, StatusCode::OK);
    let full = s.commit_in(None, true, &[]).await;
    let live_child = s.commit_in(Some(full), false, &[]).await;
    let folder = s.commit_in(None, true, &[]).await;
    let file = s.commit_in(Some(folder), false, &[trashed]).await;
    for id in [full, folder, file] {
        s.delete(id).await;
    }
    for blob in [old, shared, trashed] {
        s.age(blob);
    }
    let backdate_versions = |days: i32| {
        sqlx::query("UPDATE node_versions SET replaced_at = NOW() - make_interval(days => $1)")
            .bind(days)
            .execute(&s.pool)
    };

    s.trashed_days_ago(full, 31).await;
    s.trashed_days_ago(folder, 31).await;
    s.trashed_days_ago(file, 29).await;
    backdate_versions(29).await.unwrap();
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    // The folders are older, but still needed by what is in them.
    assert_eq!((stats.trash_expired, stats.versions_expired, stats.blobs_deleted), (0, 0, 0));
    assert_eq!(s.trash_ids().await.len(), 3);
    assert_eq!(s.version_numbers(node).await, [1]);

    s.trashed_days_ago(file, 31).await;
    backdate_versions(31).await.unwrap();
    let stats = run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert_eq!((stats.trash_expired, stats.versions_expired, stats.blobs_deleted), (2, 1, 2));
    assert!(!s.on_disk(old) && !s.on_disk(trashed) && s.on_disk(shared));
    assert_eq!(s.trash_ids().await, [json!(full)]);
    assert_eq!(s.version_numbers(node).await, [0i64; 0]);
    assert!(s.get(live_child).await.1["deleted_at"].is_null());
    assert_eq!(s.get(node).await.1["version"], 2);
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

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_blob_never_changes_while_it_is_being_committed(pool: PgPool) {
    let s = Server::new(pool);
    for _ in 0..20 {
        let blob = Uuid::new_v4();
        let uri = format!("/api/v1/blobs/{blob}");
        // The same id with the same size, a different size, and a commit, all at once.
        let same_size = Body::from("ENCRYPTED-CHUNK");
        let shorter = Body::from("short");
        assert_eq!(
            s.send(Method::PUT, uri.clone(), Body::from(BLOB)).await.0,
            StatusCode::CREATED
        );
        let (a, b, committed, share) = tokio::join!(
            s.send(Method::PUT, uri.clone(), same_size),
            s.send(Method::PUT, uri.clone(), shorter),
            async {
                let node = Uuid::new_v4();
                let status = s.commit(node, 1, "AAAA", &[blob]).await;
                (node, status)
            },
            s.send(Method::PUT, uri.clone(), Body::from(BLOB)),
        );
        assert!(matches!(a.0, StatusCode::OK | StatusCode::CONFLICT));
        assert_eq!(b.0, StatusCode::CONFLICT);
        assert_eq!(committed.1, StatusCode::OK);
        assert!(matches!(share.0, StatusCode::OK | StatusCode::CONFLICT));
        assert_eq!(std::fs::read(s.blobs.paths_for(blob).1).unwrap(), BLOB);

        let body = json!({ "node_id": committed.0, "encrypted_payload_b64": "AAAA" }).to_string();
        let (shared, replaced) = tokio::join!(
            s.send(Method::POST, "/api/v1/shares".into(), Body::from(body)),
            s.send(Method::PUT, uri, Body::from("ENCRYPTED-CHUNK")),
        );
        assert_eq!((shared.0, replaced.0), (StatusCode::OK, StatusCode::CONFLICT));
        assert_eq!(std::fs::read(s.blobs.paths_for(blob).1).unwrap(), BLOB);
    }
    let staged = std::fs::read_dir(s.data_dir.join("blobs/tmp")).unwrap().count();
    assert_eq!(staged, 0);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_link_to_something_restored_from_the_trash_still_works(pool: PgPool) {
    let s = Server::new(pool);
    let (first, second) = (s.put_blob().await, s.put_blob().await);
    let node = Uuid::new_v4();
    assert_eq!(s.commit(node, 1, "AAAA", &[first]).await, StatusCode::OK);
    let body = json!({ "node_id": node, "encrypted_payload_b64": "AAAA" }).to_string();
    let (_, share) = s.send(Method::POST, "/api/v1/shares".into(), Body::from(body)).await;
    let share = share["id"].as_str().unwrap().to_string();
    // The shared version is replaced and forgotten, so that only the link still needs its blob.
    assert_eq!(s.commit(node, 2, "BBBB", &[second]).await, StatusCode::OK);
    sqlx::query("DELETE FROM node_versions").execute(&s.pool).await.unwrap();
    s.delete(node).await;
    s.age(first);

    let link = format!("/api/v1/share/{share}/blobs/{first}");
    run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert!(s.on_disk(first));
    assert_eq!(
        s.send_auth(Method::GET, link.clone(), Body::empty(), None).await.0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(s.restore(node, false).await.0, StatusCode::OK);
    assert_eq!(s.send_auth(Method::GET, link, Body::empty(), None).await.0, StatusCode::OK);

    let (_, usage) = s.send(Method::GET, "/api/v1/usage".into(), Body::empty()).await;
    assert_eq!(usage["reclaimable_bytes"], BLOB.len());

    let revoke = format!("/api/v1/shares/{share}");
    s.send(Method::DELETE, revoke, Body::empty()).await;
    s.age(first);
    run_gc_once(&s.pool, &s.data_dir, HOUR).await.unwrap();
    assert!(!s.on_disk(first));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_new_database_does_not_clean_up_the_files_of_a_lost_one(pool: PgPool) {
    let s = Server::new(pool);
    let sweep = async || run_gc(&s.pool, &s.data_dir, HOUR, 48).await.unwrap().blobs_deleted;
    let note = s.data_dir.join("database.txt");
    // From before the database was lost.
    let old = s.put_blob().await;
    s.age(old);
    assert_eq!(sweep().await, 0);
    assert!(std::fs::read_to_string(&note).unwrap().contains("put its backup back"));
    // Nor once somebody has started afresh with it.
    let new = s.put_blob().await;
    assert_eq!(s.commit(Uuid::new_v4(), 1, "AAAA", &[new]).await, StatusCode::OK);
    assert_eq!(sweep().await, 0);
    assert!(s.on_disk(old) && s.on_disk(new));

    // Until a person says that nobody needs them.
    std::fs::remove_file(&note).unwrap();
    assert_eq!(sweep().await, 1);
    assert!(!s.on_disk(old) && s.on_disk(new));
    // From then on it is known whose they are, also while nothing is stored.
    sqlx::query("DELETE FROM nodes").execute(&s.pool).await.unwrap();
    s.age(new);
    assert_eq!(sweep().await, 1);
    sqlx::query("UPDATE data_folder SET id = gen_random_uuid()").execute(&s.pool).await.unwrap();
    let other = s.put_blob().await;
    s.age(other);
    assert_eq!(sweep().await, 0);
    // A note that is left in a folder without files, such as after uninstalling, is not in the way.
    std::fs::remove_file(s.blobs.paths_for(other).1).unwrap();
    assert_eq!(sweep().await, 0);
    let new = s.put_blob().await;
    s.age(new);
    assert_eq!(sweep().await, 1);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_piece_that_the_disk_lost_can_come_back(pool: PgPool) {
    let s = Server::new(pool);
    let blob = s.put_blob().await;
    assert_eq!(s.commit(Uuid::new_v4(), 1, "AAAA", &[blob]).await, StatusCode::OK);
    let put = async |bytes: &'static [u8]| s.send(Method::PUT, format!("/api/v1/blobs/{blob}"), Body::from(bytes)).await.0;
    assert_eq!(put(BLOB).await, StatusCode::CONFLICT);
    std::fs::remove_file(s.blobs.paths_for(blob).1).unwrap();
    assert_eq!(put(b"of another size").await, if BLOB.len() == 15 { StatusCode::CREATED } else { StatusCode::CONFLICT });
    if !s.on_disk(blob) {
        assert_eq!(put(BLOB).await, StatusCode::CREATED);
    }
    assert_eq!(put(BLOB).await, StatusCode::CONFLICT);
    // One that was cut short is as good as lost.
    std::fs::write(s.blobs.paths_for(blob).1, "cut").unwrap();
    assert_eq!(put(BLOB).await, StatusCode::CREATED);
    assert_eq!(std::fs::read(s.blobs.paths_for(blob).1).unwrap(), BLOB);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_deletion_can_insist_on_what_it_saw(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    for (version, meta) in [(1, "AAAA"), (2, "BBBB")] {
        let blob = s.put_blob().await;
        assert_eq!(s.commit(node, version, meta, &[blob]).await, StatusCode::OK);
    }
    let delete = async |version: i64| {
        s.send(Method::DELETE, format!("/api/v1/nodes/{node}?version={version}"), Body::empty()).await.0
    };
    assert_eq!(delete(1).await, StatusCode::CONFLICT);
    assert_eq!(s.get(node).await.0, StatusCode::OK);
    assert_eq!(delete(2).await, StatusCode::NO_CONTENT);
    assert_eq!(delete(2).await, StatusCode::NOT_FOUND);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_second_rename_is_refused_also_without_the_history(pool: PgPool) {
    let s = Server::new(pool);
    let (node, blob) = (Uuid::new_v4(), s.put_blob().await);
    assert_eq!(s.commit(node, 1, "AAAA", &[blob]).await, StatusCode::OK);
    // The answer to an upload got lost, and it is sent again, sealed anew.
    assert_eq!(s.commit(node, 1, "CCCC", &[blob]).await, StatusCode::OK);
    assert_eq!(s.commit(node, 2, "BBBB", &[blob]).await, StatusCode::OK);
    sqlx::query("DELETE FROM node_versions").execute(&s.pool).await.unwrap();
    assert_eq!(s.commit(node, 2, "DDDD", &[blob]).await, StatusCode::CONFLICT);
    // Nobody can put megabytes into the database as the details of a folder.
    let huge = "A".repeat(2 * 1024 * 1024);
    assert_eq!(s.commit(Uuid::new_v4(), 1, &huge, &[]).await, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_new_name_leaves_the_rows_of_the_pieces_alone(pool: PgPool) {
    let s = Server::new(pool);
    let node = Uuid::new_v4();
    let pieces = [s.put_blob().await, s.put_blob().await, s.put_blob().await];
    assert_eq!(s.commit(node, 1, "AAAA", &pieces).await, StatusCode::OK);
    // Which transaction wrote each row: it changes when a row is written again.
    let written = || async {
        let rows = "SELECT chunk_index, blob_id, xmin::text FROM file_chunks WHERE node_id = $1 ORDER BY chunk_index";
        sqlx::query_as::<_, (i32, Uuid, String)>(rows).bind(node).fetch_all(&s.pool).await.unwrap()
    };
    let listed = |answer: &Value| -> Vec<(i64, String)> {
        let pieces = answer["chunks"].as_array().unwrap().iter();
        pieces.map(|c| (c["chunk_index"].as_i64().unwrap(), c["blob_id"].as_str().unwrap().to_string())).collect()
    };
    let expected = |blobs: &[Uuid]| -> Vec<(i64, String)> {
        blobs.iter().enumerate().map(|(at, blob)| (at as i64, blob.to_string())).collect()
    };
    let first = written().await;
    assert_eq!(first.len(), 3);

    // A new name or a star: the answer has the pieces, in order, and no row was touched.
    let (status, renamed) = s.commit_raw(commit_body(node, 2, "BBBB", &pieces)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((renamed["version"].as_i64(), renamed["encrypted_meta_b64"].as_str()), (Some(2), Some("BBBB")));
    assert_eq!(listed(&renamed), expected(&pieces));
    assert_eq!(written().await, first);
    let (status, read) = s.get(node).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((read["version"].as_i64(), listed(&read)), (Some(2), expected(&pieces)));
    assert!(read["chunks"].as_array().unwrap().iter().all(|c| c["size_bytes"] == json!(BLOB.len())));

    // New contents, also when only the order or the number of the pieces differs, are written.
    let turned = [pieces[2], pieces[1], pieces[0]];
    for (version, contents) in [(3, &turned[..]), (4, &pieces[..2]), (5, &[][..])] {
        let (status, changed) = s.commit_raw(commit_body(node, version, "CCCC", contents)).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(listed(&changed), expected(contents));
        let now = written().await;
        assert_eq!(now.iter().map(|row| row.1).collect::<Vec<_>>(), contents);
        assert!(now.iter().all(|row| !first.contains(row)), "written again");
        assert_eq!(listed(&s.get(node).await.1), expected(contents));
    }
    // A folder has none, and one that is not there is not found.
    let folder = Uuid::new_v4();
    let body = json!({ "id": folder, "version": 1, "is_dir": true, "encrypted_meta_b64": "AAAA", "chunks": [] });
    assert_eq!(s.commit_raw(body).await.0, StatusCode::OK);
    assert_eq!(s.get(folder).await.1["chunks"], json!([]));
    assert_eq!(s.get(Uuid::new_v4()).await.0, StatusCode::NOT_FOUND);
}
