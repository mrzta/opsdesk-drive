//! Shared folders in what goes on behind the scenes: two copies of the server, backups, the move to S3 storage
//! and the end of an account. Needs PostgreSQL: `DATABASE_URL=... cargo test -p drive-server --test shared_folders -- --ignored`

mod common;

use std::{path::Path, time::Duration};

use axum::http::{Method, StatusCode};
use common::{new_server, open, Server};
use drive_server::{backup, run_gc_once, run_migrations, settle_data_folder, BlobStore};
use serde_json::{json, Value};
use sqlx::{postgres::PgPoolOptions, PgPool};
use uuid::Uuid;

const SEALED: &str = "c2VhbGVk";
/// What is sealed with the second key of a folder.
const NEW: &str = "bmV3";

/// Of `history::lock_trash`.
const TRASH_LOCK_KEY: i64 = 0x6f70_7364_7472;

fn new_folder(id: Uuid) -> Value {
    json!({
        "id": id, "encrypted_name_b64": SEALED, "member_key_b64": SEALED, "sealed_key_b64": SEALED, "encrypted_member_b64": SEALED,
        "owners_name_b64": SEALED, "guests_b64": SEALED,
        "keystore": { "cipher_suite": "test", "salt_b64": "AAAAAAAAAAAAAAAAAAAAAA==", "wrapped_master_key_b64": SEALED },
    })
}

/// A folder of whoever has this token.
async fn make(server: &Server, token: &str) -> Uuid {
    let id = Uuid::new_v4();
    let (status, said) = server.post("/api/v1/shared-folders", token, new_folder(id)).await;
    assert_eq!(status, StatusCode::CREATED, "{said}");
    id
}

/// What the owner's app sends to replace `key`, for everybody who is in the folder but those who are `out`.
async fn new_key(server: &Server, folder: Uuid, owner: &str, key: i64, out: &[Uuid]) -> Value {
    let (_, now) = server.get(&format!("/api/v1/shared-folders/{folder}/keys"), owner).await;
    let for_all = |what: &str| -> Vec<Value> {
        let all = now[what].as_array().unwrap().iter().map(|one| one["id"].clone());
        let stay = all.filter(|id| !out.iter().any(|out| *id == json!(out)));
        stay.map(|id| json!({ "id": id, "owners_copy_b64": SEALED, "sealed_key_b64": NEW, "encrypted_name_b64": SEALED })).collect()
    };
    let changes = "/api/v1/sync/changes?since=0&limit=1";
    let (status, changes) = server.in_folder(folder, Method::GET, changes, owner, Vec::new()).await;
    // With a key that was replaced, the number of the last change is not told either.
    let changes: Value = serde_json::from_slice(&changes).unwrap();
    let seen = if status == StatusCode::OK { changes["latest_seq"].as_i64().unwrap() } else { 1 };
    json!({
        "key": key, "list": now["list"], "seen_change": seen, "encrypted_name_b64": NEW, "guests_b64": NEW,
        "members": for_all("members"), "invites": for_all("invites"), "out": out,
        "keystore": {
            "cipher_suite": "test", "salt_b64": "AAAAAAAAAAAAAAAAAAAAAA==", "wrapped_master_key_b64": NEW,
            "pq_public_key_b64": NEW, "wrapped_pq_secret_key_b64": NEW, "wrapped_older_keys_b64": NEW,
        },
    })
}

async fn sign_in(server: &Server, name: &str) -> String {
    let (status, back) = server.post("/api/v1/auth/login", "", common::login(name)).await;
    assert_eq!(status, StatusCode::OK, "{back}");
    back["session_token"].as_str().unwrap().to_string()
}

fn schema(id: Uuid) -> String {
    format!("person_{}", id.simple())
}

async fn has_schema(pool: &PgPool, id: Uuid) -> bool {
    sqlx::query_scalar("SELECT EXISTS (SELECT 1 FROM pg_namespace WHERE nspname = $1)").bind(schema(id)).fetch_one(pool).await.unwrap()
}

/// An invitation as the owner's app sends it, from the list of guests that is there now.
async fn new_invite(server: &Server, folder: Uuid, owner: &str, role: &str) -> Value {
    let (_, now) = server.get(&format!("/api/v1/shared-folders/{folder}/keys"), owner).await;
    json!({
        "id": Uuid::new_v4(), "role": role, "proof": "p".repeat(43), "owners_copy_b64": SEALED, "sealed_key_b64": SEALED,
        "key": 1, "list": now["list"], "guests_b64": SEALED,
    })
}

async fn let_in(server: &Server, folder: Uuid, owner: &str, who: &str, role: &str) {
    let invite = new_invite(server, folder, owner, role).await;
    let join = json!({
        "invite": invite["id"], "proof": invite["proof"], "member_key_b64": SEALED, "encrypted_member_b64": SEALED,
        "owners_name_b64": SEALED, "key": 1,
    });
    assert_eq!(server.post(&format!("/api/v1/shared-folders/{folder}/invites"), owner, invite).await.0, StatusCode::CREATED);
    assert_eq!(server.post("/api/v1/shared-folders/join", who, join).await.0, StatusCode::CREATED);
}

/// A file in it, and the id of its piece.
async fn store(server: &Server, folder: Uuid, token: &str, contents: &[u8]) -> Uuid {
    let blob = Uuid::new_v4();
    let (status, _) = server.in_folder(folder, Method::PUT, &format!("/api/v1/blobs/{blob}"), token, contents.to_vec()).await;
    assert_eq!(status, StatusCode::CREATED);
    let commit = json!({
        "id": Uuid::new_v4(), "parent_id": null, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 1,
        "chunks": [{ "chunk_index": 0, "blob_id": blob, "size_bytes": contents.len() }],
    });
    let (status, said) = server.in_folder(folder, Method::POST, "/api/v1/nodes", token, commit.to_string().into_bytes()).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&said));
    blob
}

async fn read(server: &Server, folder: Uuid, token: &str, blob: Uuid) -> (StatusCode, Vec<u8>) {
    server.in_folder(folder, Method::GET, &format!("/api/v1/blobs/{blob}"), token, Vec::new()).await
}

async fn lose_everything(pool: &PgPool) {
    let drives: Vec<String> = sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'person\\_%'")
        .fetch_all(pool)
        .await
        .unwrap();
    for drive in drives {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {drive} CASCADE"))).execute(pool).await.unwrap();
    }
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(pool).await.unwrap();
    run_migrations(pool).await.unwrap();
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_backup_brings_shared_folders_and_their_members_back(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let folder = make(&server, &anna).await;
    let_in(&server, folder, &anna, &admin, "viewer").await;
    let of_admin = make(&server, &admin).await;
    let (first, second) = (store(&server, folder, &anna, b"of all").await, store(&server, of_admin, &admin, b"of the admin").await);
    let blobs = BlobStore::new(&server.dir, 1 << 20);
    settle_data_folder(&pool, &blobs).await;
    let dir = server.dir.with_extension("backups");
    backup::prepare(&dir).await.unwrap();
    // The admin's drive, Anna's, and the two folders.
    let made = backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();
    assert_eq!((made.blobs, made.missing), (2, 0));

    lose_everything(&pool).await;
    let new = std::env::temp_dir().join(format!("opsdesk-shared-{}", Uuid::new_v4()));
    backup::restore_all(&pool, &BlobStore::new(&new, 1 << 20), &dir, None).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let again = open(&pool, new).await;
    let (admin, anna) = (sign_in(&again, "admin").await, sign_in(&again, "anna").await);
    assert_eq!(read(&again, folder, &admin, first).await, (StatusCode::OK, b"of all".to_vec()));
    assert_eq!(read(&again, of_admin, &admin, second).await, (StatusCode::OK, b"of the admin".to_vec()));
    assert_eq!(read(&again, of_admin, &anna, second).await.0, StatusCode::NOT_FOUND);
    assert_eq!(again.in_folder(folder, Method::PUT, &format!("/api/v1/blobs/{}", Uuid::new_v4()), &admin, b"x".to_vec()).await.0, StatusCode::FORBIDDEN);
}

/// Backs up this drive alone, as its turn can come hours after that of the others.
async fn back_up_alone(pool: &PgPool, data: &Path, dir: &Path, id: Uuid) {
    // The names of backups count seconds.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let options = (*pool.connect_options()).clone().options([("search_path", schema(id))]);
    let own = PgPoolOptions::new().max_connections(3).connect_with(options).await.unwrap();
    let of_person = |dir: &Path| dir.join("people").join(id.simple().to_string());
    let place = of_person(dir);
    backup::prepare(&place).await.unwrap();
    backup::make(&own, &BlobStore::new(of_person(data), 1 << 20), &place, 30).await.unwrap();
    own.close().await;
}

/// Ben is taken out and the folder gets another key after everybody's backup, and then only the folder or only the
/// admin's drive has another one. Whichever is newer, the folder has to open afterwards.
async fn restored_with_a_new_key_in_between(pool: PgPool, folder_is_newer: bool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    let (carl_id, carl) = server.join(&admin, "carl", None).await;
    let folder = make(&server, &anna).await;
    for who in [&ben, &carl] {
        let_in(&server, folder, &anna, who, "editor").await;
    }
    let file = store(&server, folder, &ben, b"of all").await;
    let (blobs, dir) = (BlobStore::new(&server.dir, 1 << 20), server.dir.with_extension("backups"));
    settle_data_folder(&pool, &blobs).await;
    backup::prepare(&dir).await.unwrap();
    backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();

    let path = format!("/api/v1/shared-folders/{folder}");
    let viewer = json!({ "role": "viewer" });
    assert_eq!(server.send(Method::PUT, &format!("{path}/members/{carl_id}"), &anna, viewer).await.0, StatusCode::NO_CONTENT);
    let key = new_key(&server, folder, &anna, 1, &[ben_id]).await;
    assert_eq!(server.post(&format!("{path}/keys"), &anna, key).await.0, StatusCode::NO_CONTENT);
    // Carl replaced his own keys after that, and seals with the new ones what he shares with Anna.
    let again = json!({ "member_key_b64": NEW });
    assert_eq!(server.send(Method::PUT, &format!("{path}/key"), &carl, again).await.0, StatusCode::NO_CONTENT);
    // The keys that were replaced are still there for somebody who knows what they do.
    let kept = format!("SELECT wrapped_master_key FROM {}.key_store_archive", schema(folder));
    let kept: Vec<Vec<u8>> = sqlx::query_scalar(sqlx::AssertSqlSafe(kept)).fetch_all(&pool).await.unwrap();
    assert_eq!(kept, [b"sealed"]);
    if folder_is_newer {
        back_up_alone(&pool, &server.dir, &dir, folder).await;
    } else {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        backup::make(&pool, &blobs, &dir, 30).await.unwrap();
    }

    lose_everything(&pool).await;
    let new = std::env::temp_dir().join(format!("opsdesk-shared-{}", Uuid::new_v4()));
    backup::restore_all(&pool, &BlobStore::new(&new, 1 << 20), &dir, None).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let again = open(&pool, new).await;
    let (anna, ben, carl) = (sign_in(&again, "anna").await, sign_in(&again, "ben").await, sign_in(&again, "carl").await);
    let (key, sealed) = if folder_is_newer { (2, NEW) } else { (1, SEALED) };
    for who in [&anna, &carl] {
        let (_, listed) = again.get("/api/v1/shared-folders", who).await;
        let listed = &listed[0];
        assert_eq!((listed["key"].as_i64(), listed["sealed_key_b64"].as_str(), listed["encrypted_name_b64"].as_str()), (Some(key), Some(sealed), Some(sealed)));
        // As it was sealed first, which also opens with keys from before they were replaced.
        assert_eq!(listed["member_key_b64"].as_str(), Some(SEALED));
        let keystore = again.with_key(key, folder, Method::GET, "/api/v1/keystore/default", who, Vec::new()).await;
        // One that has older keys is only for apps that know of them.
        let expected = if folder_is_newer { StatusCode::BAD_REQUEST } else { StatusCode::OK };
        assert_eq!(keystore.0, expected);
        assert_eq!(read(&again, folder, who, file).await, (StatusCode::OK, b"of all".to_vec()));
    }
    let of_folder = format!("SELECT wrapped_master_key FROM {}.key_store", schema(folder));
    let of_folder: Vec<u8> = sqlx::query_scalar(sqlx::AssertSqlSafe(of_folder)).fetch_one(&pool).await.unwrap();
    assert_eq!(of_folder, if folder_is_newer { b"new".to_vec() } else { b"sealed".to_vec() });
    // Ben stays out. Anna's app gets the list that goes with the key, and sees from it whether he still knows that.
    assert_eq!(read(&again, folder, &ben, file).await.0, StatusCode::NOT_FOUND);
    let (_, listed) = again.get("/api/v1/shared-folders", &anna).await;
    assert_eq!((listed[0]["guests_b64"].as_str(), listed[0]["named"].as_array().unwrap().len()), (Some(sealed), 2));
    let (_, members) = again.get(&format!("/api/v1/shared-folders/{folder}/members"), &anna).await;
    let roles: Vec<_> = members.as_array().unwrap().iter().map(|member| member["role"].as_str().unwrap()).collect();
    assert_eq!(roles, ["owner", "viewer"]);
    // The tables of the whole server are the only ones that count from here on.
    let left = format!("SELECT (SELECT COUNT(*) FROM {0}.people) + (SELECT COUNT(*) FROM {0}.folder_members)", schema(folder));
    assert_eq!(sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(left)).fetch_one(&pool).await.unwrap(), 0);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_opens_after_a_restore_with_a_newer_backup_of_its_own(pool: PgPool) {
    restored_with_a_new_key_in_between(pool, true).await;
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_opens_after_a_restore_with_an_older_backup_of_its_own(pool: PgPool) {
    restored_with_a_new_key_in_between(pool, false).await;
}

/// After an earlier restore, the same number can stand for another key.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_rows_that_fit_are_found_by_the_key_and_not_by_its_number(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let folder = make(&server, &anna).await;
    let (blobs, dir) = (BlobStore::new(&server.dir, 1 << 20), server.dir.with_extension("backups"));
    settle_data_folder(&pool, &blobs).await;
    backup::prepare(&dir).await.unwrap();
    backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();
    sqlx::query("UPDATE folder_members SET sealed_key = 'of another key'").execute(&pool).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    backup::make(&pool, &blobs, &dir, 30).await.unwrap();

    lose_everything(&pool).await;
    let new = std::env::temp_dir().join(format!("opsdesk-shared-{}", Uuid::new_v4()));
    backup::restore_all(&pool, &BlobStore::new(&new, 1 << 20), &dir, None).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let again = open(&pool, new).await;
    let anna = sign_in(&again, "anna").await;
    let (_, listed) = again.get("/api/v1/shared-folders", &anna).await;
    assert_eq!((listed[0]["id"].as_str(), listed[0]["sealed_key_b64"].as_str()), (Some(folder.to_string().as_str()), Some(SEALED)));
}

/// Sharing a large folder can take an hour, and the backup of the admin's drive falls into it.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_was_being_filled_during_the_backup_of_the_admin_comes_back_too(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let root = server.folder(&anna).await;
    let (file, piece) = server.file(&anna, b"of anna").await;
    let within = json!({
        "id": file, "parent_id": root, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 2,
        "chunks": [{ "chunk_index": 0, "blob_id": piece, "size_bytes": 7 }],
    });
    assert_eq!(server.post("/api/v1/nodes", &anna, within).await.0, StatusCode::OK);
    let id = Uuid::new_v4();
    let mut new = new_folder(id);
    new["from_existing"] = json!(true);
    assert_eq!(server.post("/api/v1/shared-folders", &anna, new).await.0, StatusCode::CREATED);
    let (blobs, dir) = (BlobStore::new(&server.dir, 1 << 20), server.dir.with_extension("backups"));
    settle_data_folder(&pool, &blobs).await;
    backup::prepare(&dir).await.unwrap();
    backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();

    let path = format!("/api/v1/shared-folders/{id}");
    let item = json!({ "id": file, "parent_id": null, "version": 2, "encrypted_meta_b64": SEALED });
    assert_eq!(server.post(&format!("{path}/items"), &anna, item).await.0, StatusCode::OK);
    assert_eq!(server.post(&format!("{path}/finish"), &anna, json!({ "from": root })).await.0, StatusCode::NO_CONTENT);
    back_up_alone(&pool, &server.dir, &dir, id).await;

    lose_everything(&pool).await;
    let new = std::env::temp_dir().join(format!("opsdesk-shared-{}", Uuid::new_v4()));
    backup::restore_all(&pool, &BlobStore::new(&new, 1 << 20), &dir, None).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let again = open(&pool, new).await;
    let anna = sign_in(&again, "anna").await;
    let (_, listed) = again.get("/api/v1/shared-folders", &anna).await;
    assert_eq!((listed.as_array().unwrap().len(), listed[0]["id"].as_str()), (1, Some(id.to_string().as_str())));
    assert_eq!(read(&again, id, &anna, piece).await, (StatusCode::OK, b"of anna".to_vec()));
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_was_made_since_the_last_backup_of_the_admin_comes_back_too(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (blobs, dir) = (BlobStore::new(&server.dir, 1 << 20), server.dir.with_extension("backups"));
    settle_data_folder(&pool, &blobs).await;
    backup::prepare(&dir).await.unwrap();
    let deleted = make(&server, &anna).await;
    backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();
    assert_eq!(server.send(Method::DELETE, &format!("/api/v1/shared-folders/{deleted}"), &anna, json!(null)).await.0, StatusCode::NO_CONTENT);
    // As after the few minutes for which it is remembered.
    sqlx::query("DELETE FROM people WHERE id = $1").bind(deleted).execute(&pool).await.unwrap();
    tokio::time::sleep(Duration::from_millis(1100)).await;
    backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();

    // Nobody knows of these but their own backups. Dora came later too, so after a restore hers is nobody's.
    let (_, dora) = server.join(&admin, "dora", None).await;
    let (since, of_dora) = (make(&server, &anna).await, make(&server, &dora).await);
    let_in(&server, since, &anna, &admin, "viewer").await;
    let_in(&server, since, &anna, &dora, "viewer").await;
    let file = store(&server, since, &anna, b"moved here").await;
    for folder in [since, of_dora] {
        back_up_alone(&pool, &server.dir, &dir, folder).await;
    }

    lose_everything(&pool).await;
    let new = std::env::temp_dir().join(format!("opsdesk-shared-{}", Uuid::new_v4()));
    backup::restore_all(&pool, &BlobStore::new(&new, 1 << 20), &dir, None).await.unwrap();
    std::fs::remove_dir_all(dir).unwrap();
    let again = open(&pool, new).await;
    let (admin, anna) = (sign_in(&again, "admin").await, sign_in(&again, "anna").await);
    for who in [&anna, &admin] {
        let (_, listed) = again.get("/api/v1/shared-folders", who).await;
        let ids: Vec<_> = listed.as_array().unwrap().iter().map(|folder| folder["id"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, [since.to_string()]);
        assert_eq!(listed[0]["members"], 2);
        assert_eq!(read(&again, since, who, file).await, (StatusCode::OK, b"moved here".to_vec()));
    }
    assert!(!has_schema(&pool, of_dora).await && !has_schema(&pool, deleted).await);
}

/// The admin's drive has the id of nobody, and so has everything that the admin owns.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_id_that_stands_for_something_else_is_refused(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", None).await;
    let (of_admin, of_anna) = (make(&server, &admin).await, make(&server, &anna).await);
    let_in(&server, of_anna, &anna, &admin, "editor").await;
    let (first, second) = (store(&server, of_admin, &admin, b"of the admin").await, store(&server, of_anna, &anna, b"of anna").await);

    // Who asks is looked at before what they send, which can be large.
    for (token, answer) in [("nobody", StatusCode::UNAUTHORIZED), (&admin, StatusCode::FORBIDDEN)] {
        let told = server.post(&format!("/api/v1/shared-folders/{of_anna}/keys"), token, json!("no keys")).await;
        assert_eq!(told.0, answer);
    }

    let nobody = Uuid::nil();
    // With keys that are not complete, what was begun is taken away again, and everything of its id with it.
    let mut broken = new_folder(nobody);
    broken["keystore"] = json!({});
    for token in [&anna, &admin] {
        for new in [new_folder(nobody), broken.clone()] {
            assert_eq!(server.post("/api/v1/shared-folders", token, new).await.0, StatusCode::BAD_REQUEST);
        }
        assert_eq!(server.send(Method::DELETE, &format!("/api/v1/shared-folders/{nobody}"), token, json!(null)).await.0, StatusCode::NOT_FOUND);
        let give_up = format!("/api/v1/shared-folders/{nobody}/items");
        assert_eq!(server.send(Method::DELETE, &give_up, token, json!(null)).await.0, StatusCode::NOT_FOUND);
    }
    let person = json!({ "id": nobody, "encrypted_label_b64": SEALED, "limit_bytes": null });
    assert_eq!(server.post("/api/v1/people", &admin, person).await.0, StatusCode::BAD_REQUEST);
    let remove = json!({ "auth_key_b64": common::auth_key("admin") });
    assert_eq!(server.post(&format!("/api/v1/people/{nobody}/remove"), &admin, remove).await.0, StatusCode::NOT_FOUND);
    // The database would not take it either.
    let row = sqlx::query("INSERT INTO people (id, encrypted_label) VALUES ($1, 'x')").bind(nobody).execute(&pool).await;
    assert!(row.is_err());

    // Nor is an id that somebody or something has already.
    for taken in [anna_id, of_admin, of_anna] {
        let mut broken = new_folder(taken);
        broken["keystore"] = json!({});
        for new in [new_folder(taken), broken] {
            assert_eq!(server.post("/api/v1/shared-folders", &anna, new).await.0, StatusCode::CONFLICT);
        }
        let person = json!({ "id": taken, "encrypted_label_b64": SEALED, "limit_bytes": null });
        assert_eq!(server.post("/api/v1/people", &admin, person).await.0, StatusCode::CONFLICT);
    }
    // One with broken keys and an id of its own leaves nothing.
    let own = Uuid::new_v4();
    let mut broken = new_folder(own);
    broken["keystore"] = json!({});
    assert_eq!(server.post("/api/v1/shared-folders", &anna, broken).await.0, StatusCode::BAD_REQUEST);
    assert!(!has_schema(&pool, own).await);

    assert_eq!(read(&server, of_admin, &admin, first).await, (StatusCode::OK, b"of the admin".to_vec()));
    assert_eq!(read(&server, of_anna, &admin, second).await, (StatusCode::OK, b"of anna".to_vec()));
    assert_eq!(server.get("/api/v1/shared-folders", &admin).await.1.as_array().unwrap().len(), 2);
    assert_eq!(server.get("/api/v1/shared-folders", &anna).await.1.as_array().unwrap().len(), 1);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_keeps_things_as_long_as_its_owner_wants_and_tells_only_them_their_limit(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", Some(50_000_000)).await;
    let (_, ben) = server.join(&admin, "ben", None).await;
    let (_, vera) = server.join(&admin, "vera", None).await;
    let put = async |folder: Uuid, token: &str, kept: Value| {
        let (status, said) = server.in_folder(folder, Method::PUT, "/api/v1/retention", token, kept.to_string().into_bytes()).await;
        (status, serde_json::from_slice::<Value>(&said).unwrap_or_default())
    };
    let get = async |folder: Uuid, token: &str, what: &str| {
        let (status, said) = server.in_folder(folder, Method::GET, &format!("/api/v1/{what}"), token, Vec::new()).await;
        assert_eq!(status, StatusCode::OK, "{what}");
        serde_json::from_slice::<Value>(&said).unwrap()
    };
    let before = make(&server, &anna).await;
    let of_anna = json!({ "versions_days": 365, "trash_days": null });
    assert_eq!(server.send(Method::PUT, "/api/v1/retention", &anna, of_anna.clone()).await.0, StatusCode::OK);
    let folder = make(&server, &anna).await;
    let_in(&server, folder, &anna, &ben, "editor").await;
    let_in(&server, folder, &anna, &vera, "viewer").await;

    // As Anna's own drive kept things when the folder was made.
    assert_eq!(get(before, &anna, "retention").await, json!({ "versions_days": 30, "trash_days": 30 }));
    for who in [&anna, &ben, &vera] {
        assert_eq!(get(folder, who, "retention").await, of_anna);
    }
    // Only Anna changes it, for this folder alone.
    let shorter = json!({ "versions_days": 90, "trash_days": 30 });
    for who in [&ben, &vera] {
        assert_eq!(put(folder, who, shorter.clone()).await.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(put(folder, &anna, json!({ "versions_days": 7, "trash_days": 30 })).await.0, StatusCode::BAD_REQUEST);
    store(&server, folder, &ben, b"kept").await;
    let node = get(folder, &ben, "nodes").await[0]["id"].as_str().unwrap().to_string();
    let delete = format!("/api/v1/nodes/{node}");
    assert_eq!(server.in_folder(folder, Method::DELETE, &delete, &ben, Vec::new()).await.0, StatusCode::NO_CONTENT);
    assert_eq!(get(folder, &vera, "trash").await[0]["expires_at"], json!(i64::MAX));
    assert_eq!(put(folder, &anna, shorter.clone()).await, (StatusCode::OK, shorter.clone()));
    assert_eq!(get(folder, &vera, "retention").await, shorter);
    let trashed = get(folder, &vera, "trash").await[0].clone();
    assert_eq!(trashed["expires_at"].as_i64().unwrap() - trashed["deleted_at"].as_i64().unwrap(), 30 * 24 * 60 * 60);
    assert_eq!(server.get("/api/v1/retention", &anna).await.1, of_anna);

    // How much room Anna has in all is for her.
    assert_eq!(get(folder, &anna, "usage").await["limit_bytes"], json!(50_000_000));
    for who in [&ben, &vera] {
        assert_eq!(get(folder, who, "usage").await["limit_bytes"], Value::Null);
    }
    // Somebody who may only look fills nothing, however much they ask.
    let details = async || -> i64 {
        sqlx::query_scalar("SELECT details_bytes FROM drive_sizes WHERE id = $1").bind(folder).fetch_one(&pool).await.unwrap()
    };
    let (taken, ask) = (details().await, json!({ "ids": vec![Uuid::new_v4(); 1000] }).to_string());
    for _ in 0..3 {
        assert_eq!(server.in_folder(folder, Method::POST, "/api/v1/nodes/whole", &vera, ask.clone().into_bytes()).await.0, StatusCode::OK);
    }
    assert_eq!(details().await, taken);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_new_key_and_who_goes_with_it_are_one_step_and_come_from_the_owner(pool: PgPool) {
    let server = new_server(&pool).await;
    // The admin's tables are elsewhere than those of everybody else.
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", None).await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    let (carl_id, carl) = server.join(&admin, "carl", None).await;
    let folder = make(&server, &anna).await;
    for who in [&admin, &ben, &carl] {
        let_in(&server, folder, &anna, who, "editor").await;
    }
    let path = format!("/api/v1/shared-folders/{folder}");
    let keys = format!("{path}/keys");
    let listed = async |who: &str| {
        let folder = server.get("/api/v1/shared-folders", who).await.1[0].clone();
        let named = folder["named"].as_array().unwrap().len();
        (folder["key"].as_i64().unwrap(), named, folder["guests_b64"].as_str().map(str::to_string))
    };
    assert_eq!(listed(&anna).await, (1, 4, Some(SEALED.to_string())));
    assert_eq!(listed(&carl).await, (1, 0, None), "the list is for the owner");
    assert_eq!(server.get(&keys, &ben).await.0, StatusCode::FORBIDDEN);
    // A link for later, which counts only for the owner. From the same list, no second one.
    let link = new_invite(&server, folder, &anna, "viewer").await;
    let mut second = link.clone();
    second["id"] = json!(Uuid::new_v4());
    let invites = format!("{path}/invites");
    assert_eq!(server.post(&invites, &anna, link.clone()).await.0, StatusCode::CREATED);
    assert_eq!(server.post(&invites, &anna, second).await.0, StatusCode::CONFLICT);
    assert_eq!(listed(&anna).await.1, 5);
    let link: Uuid = link["id"].as_str().unwrap().parse().unwrap();

    // Nobody but a member can take that member out without a new key, not even the owner.
    for (who, whom) in [(&anna, ben_id), (&carl, ben_id), (&ben, anna_id)] {
        let member = format!("{path}/members/{whom}");
        assert_eq!(server.send(Method::DELETE, &member, who, json!(null)).await.0, StatusCode::FORBIDDEN);
    }
    let own = format!("{path}/members/{anna_id}");
    assert_eq!(server.send(Method::DELETE, &own, &anna, json!(null)).await.0, StatusCode::CONFLICT);

    let out = [ben_id, link];
    let good = new_key(&server, folder, &anna, 1, &out).await;
    assert_eq!(server.post(&keys, &carl, good.clone()).await.0, StatusCode::FORBIDDEN);
    let with = |what: &str, value: Value| {
        let mut new = good.clone();
        new[what] = value;
        new
    };
    for (wrong, status) in [
        // For somebody who goes, without somebody who stays, and from an older list.
        (with("out", json!([link])), StatusCode::CONFLICT),
        (with("members", json!([])), StatusCode::CONFLICT),
        (with("list", json!(1)), StatusCode::CONFLICT),
        (with("key", json!(2)), StatusCode::PRECONDITION_FAILED),
        // Half of it is nothing.
        (with("guests_b64", json!("")), StatusCode::BAD_REQUEST),
        (with("encrypted_name_b64", json!("")), StatusCode::BAD_REQUEST),
        // The owner stays, whatever the app says.
        (with("out", json!([ben_id, link, anna_id])), StatusCode::NO_CONTENT),
    ] {
        if status == StatusCode::NO_CONTENT {
            // What was stored since the app looked is not in its list with the older keys.
            store(&server, folder, &carl, b"meanwhile").await;
            assert_eq!(server.post(&keys, &anna, wrong).await.0, StatusCode::CONFLICT);
            continue;
        }
        assert_eq!(server.post(&keys, &anna, wrong).await.0, status);
    }
    // None of that took anybody out.
    assert_eq!(listed(&anna).await.1, 5);
    assert_eq!(server.in_folder(folder, Method::GET, "/api/v1/nodes", &ben, Vec::new()).await.0, StatusCode::OK);

    let mut good = new_key(&server, folder, &anna, 1, &out).await;
    good["out"].as_array_mut().unwrap().push(json!(anna_id));
    assert_eq!(server.post(&keys, &anna, good).await.0, StatusCode::NO_CONTENT);
    assert_eq!(listed(&anna).await, (2, 3, Some(NEW.to_string())));
    assert_eq!(listed(&admin).await.0, 2);
    assert_eq!(server.in_folder(folder, Method::GET, "/api/v1/nodes", &ben, Vec::new()).await.0, StatusCode::NOT_FOUND);
    for get in ["nodes", "trash", "versions", "sync/changes", "sync/wait", "keystore/default"] {
        let (status, _) = server.in_folder(folder, Method::GET, &format!("/api/v1/{get}"), &carl, Vec::new()).await;
        assert_eq!(status, StatusCode::PRECONDITION_FAILED, "{get}");
    }
    let rename = json!({ "encrypted_name_b64": SEALED, "key": 1 });
    assert_eq!(server.send(Method::PUT, &path, &anna, rename).await.0, StatusCode::PRECONDITION_FAILED);
    let invite = new_invite(&server, folder, &anna, "viewer").await;
    assert_eq!(server.post(&invites, &anna, invite).await.0, StatusCode::PRECONDITION_FAILED);

    // Whoever leaves does that alone, once.
    let leave = format!("{path}/members/{carl_id}");
    assert_eq!(server.send(Method::DELETE, &leave, &carl, json!(null)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.send(Method::DELETE, &leave, &carl, json!(null)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(listed(&anna).await, (2, 2, Some(NEW.to_string())));
}

/// Somebody who adds files all the time must not be able to stop the owner from taking them out.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nobody_changes_a_folder_while_its_owner_makes_a_new_key(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    let folder = make(&server, &admin).await;
    let_in(&server, folder, &admin, &ben, "editor").await;
    store(&server, folder, &ben, b"before").await;
    let (_, nodes) = server.in_folder(folder, Method::GET, "/api/v1/nodes", &ben, Vec::new()).await;
    let node = serde_json::from_slice::<Value>(&nodes).unwrap()[0]["id"].as_str().unwrap().to_string();
    let hold = format!("/api/v1/shared-folders/{folder}/hold");
    let change = async || {
        let commit = json!({ "id": Uuid::new_v4(), "parent_id": null, "is_dir": true, "encrypted_meta_b64": "bWV0YQ==", "version": 1, "chunks": [] });
        let commit = server.in_folder(folder, Method::POST, "/api/v1/nodes", &ben, commit.to_string().into_bytes()).await.0;
        let delete = server.in_folder(folder, Method::DELETE, &format!("/api/v1/nodes/{node}"), &ben, Vec::new()).await.0;
        let restore = server.in_folder(folder, Method::POST, &format!("/api/v1/trash/{node}/restore"), &ben, Vec::new()).await.0;
        [commit, delete, restore]
    };
    let fine = [StatusCode::OK, StatusCode::NO_CONTENT, StatusCode::OK];
    for method in [Method::POST, Method::DELETE] {
        assert_eq!(server.send(method, &hold, &ben, json!(null)).await.0, StatusCode::FORBIDDEN);
    }
    assert_eq!(change().await, fine);

    assert_eq!(server.send(Method::POST, &hold, &admin, json!(null)).await.0, StatusCode::NO_CONTENT);
    let held = [StatusCode::SERVICE_UNAVAILABLE, StatusCode::SERVICE_UNAVAILABLE, StatusCode::NOT_FOUND];
    assert_eq!(change().await, held);
    // Looking goes on, and so does sending what is stored afterwards.
    assert_eq!(server.in_folder(folder, Method::GET, "/api/v1/nodes", &ben, Vec::new()).await.0, StatusCode::OK);
    let piece = format!("/api/v1/blobs/{}", Uuid::new_v4());
    assert_eq!(server.in_folder(folder, Method::PUT, &piece, &ben, b"later".to_vec()).await.0, StatusCode::CREATED);
    assert_eq!(server.send(Method::DELETE, &hold, &admin, json!(null)).await.0, StatusCode::NO_CONTENT);
    assert_eq!(change().await, fine);

    // It ends with the new key, and by itself.
    assert_eq!(server.send(Method::POST, &hold, &admin, json!(null)).await.0, StatusCode::NO_CONTENT);
    sqlx::query("UPDATE people SET folder_held_until = NOW() - INTERVAL '1 second' WHERE id = $1").bind(folder).execute(&pool).await.unwrap();
    assert_eq!(change().await, fine);
    assert_eq!(server.send(Method::POST, &hold, &admin, json!(null)).await.0, StatusCode::NO_CONTENT);
    let key = new_key(&server, folder, &admin, 1, &[ben_id]).await;
    assert_eq!(server.post(&format!("/api/v1/shared-folders/{folder}/keys"), &admin, key).await.0, StatusCode::NO_CONTENT);
    let is_held: bool = sqlx::query_scalar("SELECT folder_held_until IS NOT NULL FROM people WHERE id = $1").bind(folder).fetch_one(&pool).await.unwrap();
    assert!(!is_held);
}

/// For somebody with a limit, so that they cannot fill the database of everybody.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn details_count_for_what_they_are_and_keep_nobody_in_a_folder(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", Some(1 << 30)).await;
    let (ben_id, ben) = server.join(&admin, "ben", None).await;
    let counted = async |id: Uuid| -> i64 {
        let counted = "SELECT COALESCE(SUM(details_bytes), 0)::BIGINT FROM drive_sizes WHERE id = $1";
        sqlx::query_scalar(counted).bind(id).fetch_one(&pool).await.unwrap()
    };
    let before = counted(anna_id).await;
    server.folder(&anna).await;
    let one = counted(anna_id).await - before;
    assert!((50..1000).contains(&one), "{one}");

    // Ben has sent so much to the folder that nothing more goes into it. Taking him out does.
    let folder = make(&server, &anna).await;
    let_in(&server, folder, &anna, &ben, "editor").await;
    store(&server, folder, &ben, b"of ben").await;
    let fill = async |id: Uuid| {
        let filled = sqlx::query("UPDATE drive_sizes SET details_bytes = 1000000000000 WHERE id = $1").bind(id).execute(&pool).await;
        assert_eq!(filled.unwrap().rows_affected(), 1);
    };
    fill(folder).await;
    let more = json!({ "id": Uuid::new_v4(), "parent_id": null, "is_dir": true, "encrypted_meta_b64": "bWV0YQ==", "version": 1, "chunks": [] });
    let more = server.in_folder(folder, Method::POST, "/api/v1/nodes", &ben, more.to_string().into_bytes()).await;
    assert_eq!(more.0, StatusCode::INSUFFICIENT_STORAGE);
    let keys = format!("/api/v1/shared-folders/{folder}/keys");
    let before = counted(anna_id).await;
    assert_eq!(server.post(&keys, &anna, new_key(&server, folder, &anna, 1, &[ben_id]).await).await.0, StatusCode::NO_CONTENT);
    assert!(counted(anna_id).await > before);
    // It counts all the same, for the one who sends it.
    fill(anna_id).await;
    let mut third = new_key(&server, folder, &anna, 2, &[]).await;
    third["seen_change"] = json!(1);
    assert_eq!(server.post(&keys, &anna, third).await.0, StatusCode::INSUFFICIENT_STORAGE);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nobody_shares_a_folder_while_a_server_from_before_still_answers(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let share = async || server.post("/api/v1/shared-folders", &admin, new_folder(Uuid::new_v4())).await.0;
    let there = async |version: Option<&str>, seconds: f64| {
        sqlx::query("DELETE FROM server_copies WHERE name = 'another'").execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO server_copies (id, name, version, seen_at) VALUES ($1, 'another', $2, NOW() - make_interval(secs => $3))",
        )
        .bind(Uuid::new_v4())
        .bind(version)
        .bind(seconds)
        .execute(&pool)
        .await
        .unwrap();
    };
    for old in ["1.3.0", "v1.1.5", "0.1.28"] {
        there(Some(old), 5.0).await;
        assert_eq!(share().await, StatusCode::SERVICE_UNAVAILABLE, "{old}");
        // It is gone, and did not say so.
        there(Some(old), 90.0).await;
        assert_eq!(share().await, StatusCode::CREATED, "{old}");
    }
    for fine in [Some("2.0.0"), Some("v2.1.0"), Some("10.0.0"), None] {
        there(fine, 5.0).await;
        assert_eq!(share().await, StatusCode::CREATED, "{fine:?}");
    }
}

/// Of somebody who was let in, and is taken out before it is their turn.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_request_that_waited_while_the_key_was_replaced_changes_nothing(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, ben) = server.join(&admin, "ben", None).await;
    let folder = make(&server, &admin).await;
    let_in(&server, folder, &admin, &ben, "editor").await;
    store(&server, folder, &ben, b"of all").await;
    let (_, nodes) = server.in_folder(folder, Method::GET, "/api/v1/nodes", &ben, Vec::new()).await;
    let node = serde_json::from_slice::<Value>(&nodes).unwrap()[0]["id"].as_str().unwrap().to_string();
    let (delete, restore) = (format!("/api/v1/nodes/{node}"), format!("/api/v1/trash/{node}/restore"));
    assert_eq!(server.in_folder(folder, Method::DELETE, &delete, &ben, Vec::new()).await.0, StatusCode::NO_CONTENT);

    // As [`replace_key`] does it: nothing is restored while it holds this.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(drive_server::GC_LOCK_KEY).execute(&mut *tx).await.unwrap();
    let waiting = server.in_folder(folder, Method::POST, &restore, &ben, Vec::new());
    let replace = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        sqlx::query("UPDATE people SET folder_key = 2 WHERE id = $1").bind(folder).execute(&mut *tx).await.unwrap();
        tx.commit().await.unwrap();
    };
    assert_eq!(tokio::join!(waiting, replace).0.0, StatusCode::PRECONDITION_FAILED);
    // Whoever is still in it does it with the new key, and does not have to name that.
    let again = server.with_key(1, folder, Method::POST, &restore, &admin, Vec::new()).await;
    assert_eq!(again.0, StatusCode::OK);
}

/// The last moment in which a folder becomes a shared one.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn what_comes_back_from_the_trash_just_then_is_not_lost_between_two_folders(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", None).await;
    let root = server.folder(&anna).await;
    let (file, piece) = server.file(&anna, b"of anna").await;
    let within = json!({
        "id": file, "parent_id": root, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 2,
        "chunks": [{ "chunk_index": 0, "blob_id": piece, "size_bytes": 7 }],
    });
    assert_eq!(server.post("/api/v1/nodes", &anna, within).await.0, StatusCode::OK);
    let thrown_away = server.send(Method::DELETE, &format!("/api/v1/nodes/{file}"), &anna, json!(null)).await.0;
    assert_eq!(thrown_away, StatusCode::NO_CONTENT);
    let id = Uuid::new_v4();
    let mut new = new_folder(id);
    new["from_existing"] = json!(true);
    assert_eq!(server.post("/api/v1/shared-folders", &anna, new).await.0, StatusCode::CREATED);

    // Another device of hers restores the file at this moment, which is not known to the one that shares.
    let mut tx = pool.begin().await.unwrap();
    sqlx::query("SELECT pg_advisory_xact_lock($1)").bind(TRASH_LOCK_KEY).execute(&mut *tx).await.unwrap();
    let restore = format!("UPDATE {}.nodes SET deleted_at = NULL WHERE id = $1", schema(anna_id));
    sqlx::query(sqlx::AssertSqlSafe(restore)).bind(file).execute(&mut *tx).await.unwrap();
    let path = format!("/api/v1/shared-folders/{id}/finish");
    let finish = server.post(&path, &anna, json!({ "from": root }));
    let commit = async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        tx.commit().await.unwrap();
    };
    assert_eq!(tokio::join!(finish, commit).0.0, StatusCode::CONFLICT);
    let (_, nodes) = server.get("/api/v1/nodes", &anna).await;
    assert_eq!(nodes.as_array().unwrap().len(), 2, "both are still in her drive");
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nothing_stays_when_it_is_deleted_and_nothing_of_others_goes(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (anna_id, anna) = server.join(&admin, "anna", None).await;
    let (_, ben) = server.join(&admin, "ben", None).await;
    let (gone, stays) = (make(&server, &anna).await, make(&server, &ben).await);
    let_in(&server, gone, &anna, &ben, "editor").await;
    let_in(&server, stays, &ben, &anna, "editor").await;
    store(&server, gone, &ben, b"gone").await;
    let kept = store(&server, stays, &anna, b"kept").await;
    let schemas = async || {
        let all: Vec<String> =
            sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'person\\_%'").fetch_all(&pool).await.unwrap();
        all.len()
    };
    assert_eq!(schemas().await, 4);
    // The clean-up of the whole server leaves both as they are.
    let blobs = BlobStore::new(&server.dir, 1 << 20);
    settle_data_folder(&pool, &blobs).await;
    run_gc_once(&pool, &blobs, Duration::from_secs(3600)).await.unwrap();

    // Anna goes with her own folder. What she put into Ben's stays there, and she is no member any more.
    let remove = json!({ "auth_key_b64": common::auth_key("admin") });
    assert_eq!(server.post(&format!("/api/v1/people/{anna_id}/remove"), &admin, remove).await.0, StatusCode::NO_CONTENT);
    assert_eq!(schemas().await, 2);
    assert_eq!(read(&server, gone, &ben, kept).await.0, StatusCode::NOT_FOUND);
    assert_eq!(read(&server, stays, &ben, kept).await, (StatusCode::OK, b"kept".to_vec()));
    let (_, members) = server.get(&format!("/api/v1/shared-folders/{stays}/members"), &ben).await;
    assert_eq!(members.as_array().unwrap().len(), 1);
    assert!(!server.dir.join("people").join(gone.simple().to_string()).exists());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_is_being_filled_is_there_for_nobody_and_takes_only_what_is_ones_own(pool: PgPool) {
    let server = new_server(&pool).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (_, ben) = server.join(&admin, "ben", None).await;
    let root = server.folder(&anna).await;
    let (file, piece) = server.file(&anna, b"of anna").await;
    let within = json!({
        "id": file, "parent_id": root, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 2,
        "chunks": [{ "chunk_index": 0, "blob_id": piece, "size_bytes": 7 }],
    });
    assert_eq!(server.post("/api/v1/nodes", &anna, within).await.0, StatusCode::OK);
    let preview = format!("/api/v1/photo-previews/{file}");
    assert_eq!(server.raw(Method::PUT, &preview, &anna, b"small".to_vec()).await.0, StatusCode::NO_CONTENT);
    let (of_ben, _) = server.file(&ben, b"of ben").await;

    let begin = async || {
        let id = Uuid::new_v4();
        let mut new = new_folder(id);
        new["from_existing"] = json!(true);
        assert_eq!(server.post("/api/v1/shared-folders", &anna, new).await.0, StatusCode::CREATED);
        id
    };
    let id = begin().await;
    let (items, finish) = (format!("/api/v1/shared-folders/{id}/items"), format!("/api/v1/shared-folders/{id}/finish"));
    let item = |id: Uuid, version: i64, parent: Option<Uuid>| json!({ "id": id, "parent_id": parent, "version": version, "encrypted_meta_b64": SEALED });

    // Not even its owner sees it, and nobody else can do anything with it.
    assert_eq!(server.get("/api/v1/shared-folders", &anna).await.1, json!([]));
    assert_eq!(server.in_folder(id, Method::GET, "/api/v1/nodes", &anna, Vec::new()).await.0, StatusCode::NOT_FOUND);
    for token in [&ben, &admin] {
        assert_eq!(server.post(&items, token, item(file, 2, None)).await.0, StatusCode::NOT_FOUND);
        assert_eq!(server.post(&finish, token, json!({ "from": root })).await.0, StatusCode::NOT_FOUND);
        assert_eq!(server.send(Method::DELETE, &items, token, json!(null)).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!(server.post(&items, "", item(file, 2, None)).await.0, StatusCode::UNAUTHORIZED);
    // Somebody else's file, an old version, a folder that is not there, and too early.
    for (wrong, status) in [
        (item(of_ben, 1, None), StatusCode::CONFLICT),
        (item(file, 1, None), StatusCode::CONFLICT),
        (item(file, 2, Some(Uuid::new_v4())), StatusCode::BAD_REQUEST),
    ] {
        assert_eq!(server.post(&items, &anna, wrong).await.0, status);
    }
    assert_eq!(server.post(&finish, &anna, json!({ "from": root })).await.0, StatusCode::CONFLICT);
    for from in [file, of_ben, Uuid::new_v4()] {
        assert_eq!(server.post(&finish, &anna, json!({ "from": from })).await.0, StatusCode::NOT_FOUND);
    }

    // Twice is as good as once.
    for _ in 0..2 {
        assert_eq!(server.post(&items, &anna, item(file, 2, None)).await, (StatusCode::OK, json!({ "left": 0 })));
    }
    // The files of the server are just being moved to S3 storage, and this copy of it was not told yet.
    for (kind, status) in [("s3", StatusCode::SERVICE_UNAVAILABLE), ("folder", StatusCode::NO_CONTENT)] {
        sqlx::query("UPDATE piece_store SET kind = $1").bind(kind).execute(&pool).await.unwrap();
        assert_eq!(server.post(&finish, &anna, json!({ "from": root })).await.0, status);
    }
    assert_eq!(read(&server, id, &anna, piece).await, (StatusCode::OK, b"of anna".to_vec()));
    let (_, previews) = server.in_folder(id, Method::GET, "/api/v1/photo-previews", &anna, Vec::new()).await;
    assert_eq!(serde_json::from_slice::<Vec<Uuid>>(&previews).unwrap(), [file]);
    assert_eq!(server.get("/api/v1/nodes", &anna).await.1, json!([]));
    assert_eq!(server.get("/api/v1/trash", &anna).await.1.as_array().unwrap().len(), 2);
    // Once it is finished, nothing more is taken over, and giving up does not delete it.
    assert_eq!(server.post(&items, &anna, item(file, 2, None)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(server.send(Method::DELETE, &items, &anna, json!(null)).await.0, StatusCode::NOT_FOUND);
    assert_eq!(server.get("/api/v1/shared-folders", &anna).await.1.as_array().unwrap().len(), 1);

    let given_up = begin().await;
    assert!(has_schema(&pool, given_up).await);
    let path = format!("/api/v1/shared-folders/{given_up}/items");
    assert_eq!(server.send(Method::DELETE, &path, &anna, json!(null)).await.0, StatusCode::NO_CONTENT);
    assert!(!has_schema(&pool, given_up).await);
}
