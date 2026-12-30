//! Several people on one server: nobody reaches anybody else's drive. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test people -- --ignored`

use std::path::PathBuf;

use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
    Router,
};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use drive_server::{admin_login, backup, build_server, Access, AppState, BlobStore, People};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use sqlx::PgPool;
use tower::ServiceExt;
use uuid::Uuid;

const SALT: &str = "AAAAAAAAAAAAAAAAAAAAAA==";

struct Server {
    app: Router,
    people: People,
    pool: PgPool,
    dir: PathBuf,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

async fn open(pool: &PgPool, dir: PathBuf) -> Server {
    let blobs = BlobStore::new(&dir, 1 << 20);
    blobs.init().await.unwrap();
    let state = AppState { pool: pool.clone(), blobs, api_token: "test-token".to_string() };
    let access = Access { needs_admin_login: true, ..Access::default() };
    let people = People::open(state, access, &dir, 1 << 20).await.unwrap();
    Server { app: build_server(people.clone()), people, pool: pool.clone(), dir }
}

async fn new_server(pool: &PgPool) -> Server {
    open(pool, std::env::temp_dir().join(format!("opsdesk-people-{}", Uuid::new_v4()))).await
}

impl Server {
    async fn raw(&self, method: Method, path: &str, token: &str, body: Vec<u8>) -> (StatusCode, Vec<u8>) {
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
        let response = self.app.clone().oneshot(request.body(Body::from(body)).unwrap()).await.unwrap();
        let status = response.status();
        (status, response.into_body().collect().await.unwrap().to_bytes().to_vec())
    }

    async fn send(&self, method: Method, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        let body = if body.is_null() { Vec::new() } else { body.to_string().into_bytes() };
        let (status, bytes) = self.raw(method, path, token, body).await;
        (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
    }

    async fn get(&self, path: &str, token: &str) -> (StatusCode, Value) {
        self.send(Method::GET, path, token, Value::Null).await
    }

    async fn post(&self, path: &str, token: &str, body: Value) -> (StatusCode, Value) {
        self.send(Method::POST, path, token, body).await
    }

    async fn admin(&self) -> String {
        let password = admin_login::make(&self.pool).await.unwrap().unwrap();
        let (status, made) =
            self.post("/api/v1/auth/register", "", account("admin", Some(&password))).await;
        assert_eq!(status, StatusCode::CREATED);
        made["session_token"].as_str().unwrap().to_string()
    }

    /// The id and the starting password.
    async fn invite(&self, admin: &str, limit: Option<u64>) -> (Uuid, String) {
        let id = Uuid::new_v4();
        let new = json!({ "id": id, "encrypted_label_b64": "bmFtZQ==", "limit_bytes": limit });
        let (status, invitation) = self.post("/api/v1/people", admin, new).await;
        assert_eq!(status, StatusCode::CREATED, "{invitation}");
        (id, invitation["starting_password"].as_str().unwrap().to_string())
    }

    async fn join(&self, admin: &str, name: &str, limit: Option<u64>) -> (Uuid, String) {
        let (id, code) = self.invite(admin, limit).await;
        let (status, made) = self.post("/api/v1/auth/register", "", account(name, Some(&code))).await;
        assert_eq!(status, StatusCode::CREATED, "{made}");
        (id, made["session_token"].as_str().unwrap().to_string())
    }

    async fn upload(&self, token: &str, content: &[u8]) -> (StatusCode, Uuid) {
        let id = Uuid::new_v4();
        let path = format!("/api/v1/blobs/{id}");
        (self.raw(Method::PUT, &path, token, content.to_vec()).await.0, id)
    }

    /// A file with one piece: its id and the id of the piece.
    async fn file(&self, token: &str, content: &[u8]) -> (Uuid, Uuid) {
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

    async fn folder(&self, token: &str) -> Uuid {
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
fn account_id(name: &str) -> String {
    let mut id: String = name.bytes().map(|b| format!("{b:02x}")).collect();
    id.push_str(&"0".repeat(64 - id.len()));
    id
}

fn auth_key(name: &str) -> String {
    let mut key = [7u8; 32];
    key[..name.len()].copy_from_slice(name.as_bytes());
    B64.encode(key)
}

fn account(name: &str, starting_password: Option<&str>) -> Value {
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

fn login(name: &str) -> Value {
    json!({ "account_id": account_id(name), "auth_key_b64": auth_key(name) })
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn nobody_reaches_anybody_elses_drive(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (_, ben) = server.join(&admin, "ben", None).await;
    let everybody = [("admin", &admin), ("anna", &anna), ("ben", &ben)];

    let mut things = Vec::new();
    for (name, token) in everybody {
        let (node, blob) = server.file(token, format!("content of {name}").as_bytes()).await;
        let folder = server.folder(token).await;
        let share = Uuid::new_v4();
        let (status, answer) = server
            .post("/api/v1/shares", token, json!({
                "id": share, "node_id": node, "encrypted_payload_b64": "cGF5bG9hZA==", "expires_at": null
            }))
            .await;
        assert!(status.is_success(), "{status} {answer}");
        let request = answer_id(
            server
                .post("/api/v1/file-requests", token, json!({
                    "folder_id": folder, "max_file_bytes": 1000, "max_files": 3, "expires_at": null
                }))
                .await,
        );
        let share = answer["id"].as_str().map_or(share, |id| id.parse().unwrap());
        things.push((name, token, node, blob, folder, share, request));
    }

    for (name, token, node, blob, folder, share, request) in &things {
        for (other, stranger) in everybody.iter().filter(|(other, _)| other != name) {
            let said = format!("{other} asks for something of {name}");
            // Everything that names one of these ids.
            for (method, path) in [
                (Method::GET, format!("/api/v1/nodes/{node}")),
                (Method::GET, format!("/api/v1/blobs/{blob}")),
                (Method::HEAD, format!("/api/v1/blobs/{blob}")),
                (Method::GET, format!("/api/v1/nodes/{node}/versions/1")),
                (Method::DELETE, format!("/api/v1/nodes/{node}")),
                (Method::DELETE, format!("/api/v1/trash/{node}")),
                (Method::POST, format!("/api/v1/trash/{node}/restore")),
                (Method::DELETE, format!("/api/v1/shares/{share}")),
                (Method::DELETE, format!("/api/v1/file-requests/{request}")),
                (Method::GET, format!("/api/v1/file-requests/{request}/uploads")),
            ] {
                let (status, _) = server.raw(method.clone(), &path, stranger, Vec::new()).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{said}: {method} {path}");
            }
            for part in ["secret", "expiry"] {
                let path = format!("/api/v1/shares/{share}/{part}");
                let body = br#"{"owner_secret_b64":"c2VhbGVk"}"#.to_vec();
                let (status, _) = server.raw(Method::PUT, &path, stranger, body).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{said}: PUT {path}");
            }
            // A new file may not use somebody else's piece.
            let stolen = json!({
                "id": Uuid::new_v4(), "parent_id": null, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==",
                "version": 1, "chunks": [{ "chunk_index": 0, "blob_id": blob, "size_bytes": 10 + name.len() + 1 }]
            });
            let (status, _) = server.post("/api/v1/nodes", stranger, stolen).await;
            assert!(status.is_client_error(), "{said}: a piece in a new file, {status}");
            // Nor go into somebody else's folder.
            let inside = json!({
                "id": Uuid::new_v4(), "parent_id": folder, "is_dir": true, "encrypted_meta_b64": "bWV0YQ==",
                "version": 1, "chunks": []
            });
            let (status, _) = server.post("/api/v1/nodes", stranger, inside).await;
            assert!(status.is_client_error(), "{said}: a new folder in it, {status}");
            let shared = json!({
                "id": Uuid::new_v4(), "node_id": node, "encrypted_payload_b64": "cGF5bG9hZA==", "expires_at": null
            });
            let (status, _) = server.post("/api/v1/shares", stranger, shared).await;
            assert!(status.is_client_error(), "{said}: a link to it, {status}");
        }

        // Lists have nothing but one's own.
        let (_, nodes) = server.get("/api/v1/nodes", token).await;
        let text = nodes.to_string();
        assert!(text.contains(&node.to_string()), "{name}: {text}");
        for path in [
            "/api/v1/nodes", "/api/v1/sync/changes", "/api/v1/activity", "/api/v1/shares",
            "/api/v1/file-requests", "/api/v1/devices", "/api/v1/trash", "/api/v1/photo-search/packs",
        ] {
            let (status, list) = server.get(path, token).await;
            assert_eq!(status, StatusCode::OK, "{name} {path}");
            let text = list.to_string();
            for (other, _, node, blob, folder, share, request) in things.iter().filter(|t| t.0 != *name) {
                for id in [node, blob, folder, share, request] {
                    assert!(!text.contains(&id.to_string()), "{name} sees something of {other} in {path}");
                }
            }
        }
        let (_, devices) = server.get("/api/v1/devices", token).await;
        assert_eq!(devices.as_array().map(Vec::len), Some(1), "{name}: {devices}");
        let (_, usage) = server.get("/api/v1/usage", token).await;
        assert_eq!((&usage["file_count"], &usage["folder_count"]), (&json!(1), &json!(1)), "{name}");
        assert_eq!(usage["is_admin"], json!(*name == "admin"));

        // Links work for strangers, whoever made them.
        let (status, content) =
            server.raw(Method::GET, &format!("/api/v1/share/{share}/blobs/{blob}"), "", Vec::new()).await;
        assert_eq!((status, content), (StatusCode::OK, format!("content of {name}").into_bytes()));
        for path in [format!("/api/v1/share/{share}"), format!("/api/v1/request/{request}")] {
            assert_eq!(server.get(&path, "").await.0, StatusCode::OK, "{name} {path}");
        }
    }
    // A piece of one drive does not come through a link of another.
    for (at, thing) in things.iter().enumerate() {
        let other = &things[(at + 1) % things.len()];
        let path = format!("/api/v1/share/{}/blobs/{}", thing.5, other.3);
        assert_eq!(server.get(&path, "").await.0, StatusCode::NOT_FOUND);
    }
    // On the disk they are apart too.
    let folders = std::fs::read_dir(server.dir.join("people")).unwrap().count();
    assert_eq!(folders, 2);
    // Nor does the name in a token help without its secret.
    // Naming somebody's drive does not open a way to sign up in it, nor does the admin's.
    for token in [&anna, &admin, &format!("{}x", &anna[..38])] {
        for code in [None, Some("AAAA-AAAA-AAAA-AAAA")] {
            let (status, _) = server.post("/api/v1/auth/register", token, account("eve", code)).await;
            assert!(matches!(status, StatusCode::CONFLICT | StatusCode::UNAUTHORIZED), "{status}");
        }
    }
    let forged = format!("{}x", &anna[..anna.len() - 1]);
    let moved = anna.replacen(&anna[5..37], &ben[5..37], 1);
    for token in [forged, moved, anna[..38].to_string(), format!("opsd_{}_", Uuid::new_v4().simple())] {
        assert_eq!(server.get("/api/v1/nodes", &token).await.0, StatusCode::UNAUTHORIZED);
    }
}

fn answer_id((status, answer): (StatusCode, Value)) -> Uuid {
    assert!(status.is_success(), "{status} {answer}");
    ["id", "request_id"].iter().find_map(|key| answer[*key].as_str()).unwrap().parse().unwrap()
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn only_invited_people_get_in_and_only_once(pool: PgPool) {
    let server = new_server(&pool).await;
    // Before there is an admin, nobody can be invited or join.
    assert_eq!(
        server.post("/api/v1/auth/register", "", account("eve", None)).await.0,
        StatusCode::FORBIDDEN
    );
    let admin = server.admin().await;
    for code in [None, Some("AAAA-AAAA-AAAA-AAAA"), Some("")] {
        let (status, _) = server.post("/api/v1/auth/register", "", account("eve", code)).await;
        assert!(matches!(status, StatusCode::CONFLICT | StatusCode::UNAUTHORIZED), "{code:?} {status}");
    }

    let (id, code) = server.invite(&admin, None).await;
    let check = |code: &str| json!({ "starting_password": code });
    let path = "/api/v1/auth/admin-login";
    assert_eq!(server.post(path, "", check("AAAA-AAAA-AAAA-AAAA")).await.0, StatusCode::UNAUTHORIZED);
    // However it is typed.
    assert_eq!(server.post(path, "", check(&code.to_lowercase().replace('-', " "))).await.0, StatusCode::NO_CONTENT);
    // The admin's name is taken, which does not use the invitation up.
    let (status, answer) = server.post("/api/v1/auth/register", "", account("admin", Some(&code))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{answer}");
    // Another invitation for the same person replaces the first.
    let (_, again) = server.post(&format!("/api/v1/people/{id}/invite"), &admin, Value::Null).await;
    let newer = again["starting_password"].as_str().unwrap();
    assert_eq!(server.post(path, "", check(&code)).await.0, StatusCode::UNAUTHORIZED);
    let (status, made) = server.post("/api/v1/auth/register", "", account("anna", Some(newer))).await;
    assert_eq!(status, StatusCode::CREATED);
    let anna = made["session_token"].as_str().unwrap().to_string();
    assert_eq!(
        server.post("/api/v1/auth/register", "", account("eve", Some(newer))).await.0,
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        server.post(&format!("/api/v1/people/{id}/invite"), &admin, Value::Null).await.0,
        StatusCode::CONFLICT
    );

    // Signing in, and the salt for it.
    let (status, back) = server.post("/api/v1/auth/login", "", login("anna")).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    assert_eq!(server.get("/api/v1/nodes", back["session_token"].as_str().unwrap()).await.0, StatusCode::OK);
    let wrong = json!({ "account_id": account_id("anna"), "auth_key_b64": auth_key("eve") });
    assert_eq!(server.post("/api/v1/auth/login", "", wrong).await.0, StatusCode::UNAUTHORIZED);
    for name in ["anna", "admin", "nobody"] {
        let (status, salt) =
            server.post("/api/v1/auth/challenge", "", json!({ "account_id": account_id(name) })).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(salt["salt_b64"].as_str().unwrap().len(), 24, "{name}");
    }

    // One that ran out.
    let (late, code) = server.invite(&admin, None).await;
    sqlx::query("UPDATE people SET invite_expires_at = NOW() - INTERVAL '1 second' WHERE id = $1")
        .bind(late).execute(&pool).await.unwrap();
    assert_eq!(
        server.post("/api/v1/auth/register", "", account("late", Some(&code))).await.0,
        StatusCode::UNAUTHORIZED
    );

    // Only the admin manages people, and nobody without a session.
    for (method, path) in [
        (Method::GET, "/api/v1/people".to_string()),
        (Method::POST, "/api/v1/people".to_string()),
        (Method::PUT, format!("/api/v1/people/{late}")),
        (Method::POST, format!("/api/v1/people/{late}/invite")),
        (Method::POST, format!("/api/v1/people/{late}/email")),
        (Method::POST, format!("/api/v1/people/{late}/remove")),
        (Method::GET, "/api/v1/server".to_string()),
        (Method::GET, "/api/v1/mail".to_string()),
        (Method::PUT, "/api/v1/mail".to_string()),
        (Method::DELETE, "/api/v1/mail".to_string()),
        (Method::POST, "/api/v1/mail/test".to_string()),
    ] {
        let (status, _) = server.send(method.clone(), &path, &anna, json!({})).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        let (status, _) = server.send(method.clone(), &path, "", json!({})).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
    }
    // The starting password is nowhere in the database.
    let kept: String = sqlx::query_scalar("SELECT string_agg(people::text, ' ') FROM people")
        .fetch_one(&pool).await.unwrap();
    assert!(!kept.contains(&code) && !kept.contains(&code.replace('-', "")));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn limits_pauses_and_goodbyes(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", Some(1000)).await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    server.file(&admin, b"of the admin").await;
    let (_, ben_blob) = server.file(&ben, b"of ben").await;

    // The limit holds, also for what several devices send at once.
    server.file(&anna, &[1; 600]).await;
    let (first, second) = tokio::join!(server.upload(&anna, &[2; 300]), server.upload(&anna, &[3; 300]));
    let mut both = [first.0, second.0];
    both.sort();
    assert_eq!(both[1], StatusCode::INSUFFICIENT_STORAGE);
    assert!(both[0].is_success());
    let (_, usage) = server.get("/api/v1/usage", &anna).await;
    assert_eq!(usage["limit_bytes"], json!(1000));
    let change = |limit: Option<u64>, paused: bool| {
        json!({ "encrypted_label_b64": "bmFtZQ==", "limit_bytes": limit, "paused": paused })
    };
    let path = format!("/api/v1/people/{anna_id}");
    assert_eq!(server.send(Method::PUT, &path, &admin, change(Some(5000), false)).await.0, StatusCode::NO_CONTENT);
    assert!(server.upload(&anna, &[4; 300]).await.0.is_success());

    let (_, people) = server.get("/api/v1/people", &admin).await;
    let of = |id: Uuid| people.as_array().unwrap().iter().find(|p| p["id"] == json!(id)).unwrap().clone();
    assert_eq!(of(anna_id)["used_bytes"], json!(1200));
    assert_eq!((&of(ben_id)["used_bytes"], &of(ben_id)["file_count"]), (&json!(6), &json!(1)));
    assert_eq!(of(ben_id)["devices"], json!(1));
    assert!(of(ben_id)["last_active_at"].is_i64());

    // Paused: nothing works, and only the right password says why.
    server.send(Method::PUT, &path, &admin, change(Some(5000), true)).await;
    assert_eq!(server.get("/api/v1/nodes", &anna).await.0, StatusCode::FORBIDDEN);
    assert_eq!(server.post("/api/v1/auth/login", "", login("anna")).await.0, StatusCode::FORBIDDEN);
    let wrong = json!({ "account_id": account_id("anna"), "auth_key_b64": auth_key("eve") });
    assert_eq!(server.post("/api/v1/auth/login", "", wrong).await.0, StatusCode::UNAUTHORIZED);
    // Also after a restart.
    let dir = server.dir.clone();
    let restarted = open(&pool, dir).await;
    assert_eq!(restarted.get("/api/v1/nodes", &anna).await.0, StatusCode::FORBIDDEN);
    assert_eq!(restarted.get("/api/v1/nodes", &ben).await.0, StatusCode::OK);
    std::mem::forget(restarted);
    server.send(Method::PUT, &path, &admin, change(None, false)).await;
    assert_eq!(server.get("/api/v1/nodes", &anna).await.0, StatusCode::OK);

    // The admin cannot leave while others depend on the server.
    let leave = |name: &str| json!({ "auth_key_b64": auth_key(name) });
    let gone = "/api/v1/auth/delete-account";
    assert_eq!(server.post(gone, &admin, leave("admin")).await.0, StatusCode::CONFLICT);

    // Removing somebody needs the admin's password, and takes everything of theirs and nothing else.
    let remove = format!("/api/v1/people/{anna_id}/remove");
    assert_eq!(server.post(&remove, &admin, leave("eve")).await.0, StatusCode::FORBIDDEN);
    assert_eq!(server.get("/api/v1/nodes", &anna).await.0, StatusCode::OK);
    assert_eq!(server.post(&remove, &admin, leave("admin")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/v1/nodes", &anna).await.0, StatusCode::UNAUTHORIZED);
    assert_eq!(server.post("/api/v1/auth/login", "", login("anna")).await.0, StatusCode::UNAUTHORIZED);
    let schemas = "SELECT COUNT(*) FROM pg_namespace WHERE nspname LIKE 'person_%'";
    assert_eq!(sqlx::query_scalar::<_, i64>(schemas).fetch_one(&pool).await.unwrap(), 1);
    assert!(!server.dir.join("people").join(anna_id.simple().to_string()).exists());
    let (status, content) =
        server.raw(Method::GET, &format!("/api/v1/blobs/{ben_blob}"), &ben, Vec::new()).await;
    assert_eq!((status, content), (StatusCode::OK, b"of ben".to_vec()));

    // Somebody who deletes their own account is gone from the list too.
    assert_eq!(server.post(gone, &ben, leave("ben")).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.get("/api/v1/people", &admin).await.1, json!([]));
    assert_eq!(sqlx::query_scalar::<_, i64>(schemas).fetch_one(&pool).await.unwrap(), 0);
    let (_, usage) = server.get("/api/v1/usage", &admin).await;
    assert_eq!(usage["file_count"], json!(1));
    assert_eq!(server.post(gone, &admin, leave("admin")).await.0, StatusCode::NO_CONTENT);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn the_owner_hears_of_problems_and_nobody_else_does(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", Some(1000)).await;
    // Without the disk of the machine that runs this test, which may well be full.
    let told = |token: String| {
        let server = &server;
        async move {
            let (status, usage) = server.get("/api/v1/usage", &token).await;
            assert_eq!(status, StatusCode::OK);
            usage["warnings"].as_array().map(|all| {
                all.iter().filter(|warning| warning["kind"] != "disk_full").cloned().collect::<Vec<Value>>()
            })
        }
    };
    server.people.look_for_problems().await;
    assert_eq!(told(admin.clone()).await, Some(Vec::new()));
    assert_eq!(told(anna.clone()).await, None);
    assert_eq!(server.get("/api/v1/server", &admin).await.1["warns"], json!(true));

    // Anna fills what she may store.
    server.file(&anna, &[1; 995]).await;
    server.people.look_for_problems().await;
    let reached = json!({ "kind": "limit_reached", "text": "Somebody has reached their storage limit." });
    assert_eq!(told(admin.clone()).await, Some(vec![reached]));
    assert_eq!(told(anna.clone()).await, None, "her own app shows how full her drive is");
    let detail: String =
        sqlx::query_scalar("SELECT detail FROM server_warnings WHERE kind = 'limit_reached'").fetch_one(&pool).await.unwrap();
    assert!(detail.starts_with("One person."), "{detail}");

    // With more room it is gone.
    let more = json!({ "encrypted_label_b64": "bmFtZQ==", "limit_bytes": 5000, "paused": false });
    let path = format!("/api/v1/people/{anna_id}");
    assert_eq!(server.send(Method::PUT, &path, &admin, more).await.0, StatusCode::NO_CONTENT);
    server.people.look_for_problems().await;
    assert_eq!(told(admin.clone()).await, Some(Vec::new()));

    // Where the mail about it goes: to the sender, or to an address of its own.
    let mail = |warn_to: Value| {
        json!({
            "host": "127.0.0.1", "port": 465, "security": "tls", "username": "drive",
            "sender": "Our drive <drive@example.com>", "warn_to": warn_to
        })
    };
    for bad in ["not an address", "two@example.com, addresses@example.com"] {
        assert_eq!(server.send(Method::PUT, "/api/v1/mail", &admin, mail(json!(bad))).await.0, StatusCode::BAD_REQUEST);
    }
    for (given, kept) in [(json!("me@example.com"), json!("me@example.com")), (json!("  "), Value::Null), (Value::Null, Value::Null)] {
        assert_eq!(server.send(Method::PUT, "/api/v1/mail", &admin, mail(given)).await.0, StatusCode::NO_CONTENT);
        assert_eq!(server.get("/api/v1/mail", &admin).await.1["warn_to"], kept);
    }
    assert_eq!(server.get("/api/v1/mail", &anna).await.0, StatusCode::FORBIDDEN);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn statistics_mail_and_the_invitation_page(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (id, code) = server.invite(&admin, None).await;
    server.file(&admin, &[1; 100]).await;
    server.file(&anna, &[1; 50]).await;
    server.post("/api/v1/auth/login", "", json!({ "account_id": account_id("x"), "auth_key_b64": auth_key("x") })).await;
    let (status, stats) = server.get("/api/v1/server", &admin).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!((&stats["people"], &stats["invited"]), (&json!(1), &json!(1)));
    assert_eq!((&stats["used_bytes"], &stats["admin_used_bytes"]), (&json!(150), &json!(100)));
    assert!(stats["database_bytes"].as_u64().unwrap() > 100_000);
    let today = &stats["days"][0];
    assert!(today["requests"].as_i64().unwrap() >= 8, "{today}");
    assert!(today["uploaded_bytes"].as_i64().unwrap() >= 150, "{today}");
    assert_eq!(today["failed_sign_ins"], json!(1), "{today}");

    // Email: only encrypted, the password never comes back, and it does not go to another server.
    let send = format!("/api/v1/people/{id}/email");
    let invitation = json!({ "email": "ben@example.com", "starting_password": code });
    assert_eq!(server.post(&send, &admin, invitation.clone()).await.0, StatusCode::CONFLICT);
    let mail = |host: &str, security: &str, password: Option<&str>| {
        json!({ "host": host, "port": 1, "security": security, "username": "drive",
                "password": password, "sender": "Drive <drive@example.com>" })
    };
    for bad in [mail("127.0.0.1", "none", None), mail("no server", "tls", None), mail("", "tls", None)] {
        assert_eq!(server.send(Method::PUT, "/api/v1/mail", &admin, bad).await.0, StatusCode::BAD_REQUEST);
    }
    let good = mail("127.0.0.1", "tls", Some("mail secret"));
    assert_eq!(server.send(Method::PUT, "/api/v1/mail", &admin, good).await.0, StatusCode::NO_CONTENT);
    let (_, shown) = server.get("/api/v1/mail", &admin).await;
    assert_eq!((&shown["has_password"], &shown["host"]), (&json!(true), &json!("127.0.0.1")));
    assert!(!shown.to_string().contains("secret"));
    server.send(Method::PUT, "/api/v1/mail", &admin, mail("127.0.0.1", "starttls", None)).await;
    assert_eq!(server.get("/api/v1/mail", &admin).await.1["has_password"], json!(true));
    server.send(Method::PUT, "/api/v1/mail", &admin, mail("mail.example.net", "tls", None)).await;
    assert_eq!(server.get("/api/v1/mail", &admin).await.1["has_password"], json!(false));
    // Nobody listens there.
    server.send(Method::PUT, "/api/v1/mail", &admin, mail("127.0.0.1", "tls", Some("x"))).await;
    let (status, answer) = server.post(&send, &admin, invitation).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{answer}");
    // Nothing but a real invitation of this person can be sent.
    let made_up = json!({ "email": "ben@example.com", "starting_password": "AAAA-AAAA-AAAA-AAAA" });
    assert_eq!(server.post(&send, &admin, made_up).await.0, StatusCode::CONFLICT);

    let (status, page) = server.raw(Method::GET, "/join", "", Vec::new()).await;
    let page = String::from_utf8(page).unwrap();
    assert_eq!(status, StatusCode::OK);
    assert!(page.contains("You are invited") && !page.contains("__CSP_NONCE__"));
    assert_eq!(server.raw(Method::GET, "/", "", Vec::new()).await.0, StatusCode::OK);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn everybody_comes_back_from_a_backup(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", Some(5000)).await;
    let (_, admin_blob) = server.file(&admin, b"of the admin").await;
    let (_, anna_blob) = server.file(&anna, b"of anna").await;
    let disk = server.dir.join("other-disk");
    backup::prepare(&disk).await.unwrap();
    let made = backup::make_all(&pool, &server.dir, &disk, 30).await.unwrap();
    assert_eq!((made.blobs, made.missing), (2, 0));
    assert_eq!(backup::check_all(&pool, &disk).await.unwrap().damaged, 0);

    // A new, empty server.
    for schema in ["public".to_string(), format!("person_{}", anna_id.simple())] {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE"))).execute(&pool).await.unwrap();
    }
    sqlx::raw_sql("CREATE SCHEMA public").execute(&pool).await.unwrap();
    drive_server::run_migrations(&pool).await.unwrap();
    let new_dir = server.dir.join("new-server");
    let found = backup::restore_all(&pool, &new_dir, &disk, None).await.unwrap();
    assert_eq!((found.blobs, found.damaged), (2, 0));
    let restored = open(&pool, new_dir).await;
    for (name, blob, content) in
        [("admin", admin_blob, b"of the admin".as_slice()), ("anna", anna_blob, b"of anna")]
    {
        let (status, back) = restored.post("/api/v1/auth/login", "", login(name)).await;
        assert_eq!(status, StatusCode::OK, "{name}: {back}");
        let token = back["session_token"].as_str().unwrap();
        let (status, got) =
            restored.raw(Method::GET, &format!("/api/v1/blobs/{blob}"), token, Vec::new()).await;
        assert_eq!((status, got.as_slice()), (StatusCode::OK, content), "{name}");
    }
    assert_eq!(restored.get("/api/v1/nodes", &anna).await.0, StatusCode::UNAUTHORIZED);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL"]
async fn trouble_with_one_backup_does_not_stop_the_others(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", None).await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    server.file(&anna, b"of anna").await;
    server.file(&ben, b"of ben").await;
    let disk = server.dir.join("other-disk");
    backup::prepare(&disk).await.unwrap();
    // Something is in the way of Anna's.
    let of = |id: Uuid| disk.join("people").join(id.simple().to_string());
    std::fs::create_dir_all(disk.join("people")).unwrap();
    std::fs::write(of(anna_id), b"not a folder").unwrap();
    let failed = backup::make_all(&pool, &server.dir, &disk, 30).await.unwrap_err();
    assert!(failed.to_string().contains(&anna_id.to_string()), "{failed}");
    assert!(backup::last_backup(&of(ben_id)).await.is_some());
    assert!(backup::last_backup(&disk).await.is_some());
    std::fs::remove_file(of(anna_id)).unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(1100)).await;
    backup::make_all(&pool, &server.dir, &disk, 30).await.unwrap();
    assert!(backup::last_backup(&of(anna_id)).await.is_some());
}
