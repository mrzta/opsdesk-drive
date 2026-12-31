//! Pieces in S3 storage. The S3 server here is a small one of its own that can also be out of order; real ones
//! are tested with scripts/test-copies.sh. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test s3 -- --ignored`

mod common;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use axum::{
    body::Bytes,
    extract::{Request, State},
    http::{header, Method, StatusCode},
    response::{IntoResponse, Response},
    Router,
};
use common::{open_with, Server};
use drive_server::{
    backup, delete_leftovers, run_gc, run_gc_once, run_migrations, settle_data_folder,
    store::{self, Moved},
    BlobStore, S3Settings,
};
use serde_json::json;
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use uuid::Uuid;

const HOUR: Duration = Duration::from_secs(3600);

#[derive(Clone, Copy, Default, PartialEq)]
enum Mood {
    #[default]
    Fine,
    Broken,
    /// Breaks after so many more uploads.
    BreaksAfter(usize),
    WrongKey,
    NoBucket,
}

#[derive(Default)]
struct Inside {
    objects: HashMap<String, Bytes>,
    uploads: usize,
    mood: Mood,
}

#[derive(Clone)]
struct FakeS3 {
    inside: Arc<Mutex<Inside>>,
    address: String,
}

impl FakeS3 {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let s3 = Self { inside: Arc::default(), address };
        let app = Router::new().fallback(answer).with_state(s3.clone());
        tokio::spawn(async move { axum::serve(listener, app).await });
        s3
    }

    fn settings(&self) -> S3Settings {
        S3Settings {
            endpoint: self.address.clone(),
            bucket: "drive".to_string(),
            region: "us-east-1".to_string(),
            access_key: "key".to_string(),
            secret_key: "secret".to_string(),
            limit_bytes: None,
        }
    }

    fn set(&self, mood: Mood) {
        self.inside.lock().unwrap().mood = mood;
    }

    fn uploads(&self) -> usize {
        self.inside.lock().unwrap().uploads
    }

    /// The names of all pieces.
    fn pieces(&self) -> Vec<String> {
        let inside = self.inside.lock().unwrap();
        inside.objects.keys().filter(|name| name.contains("/pieces/")).cloned().collect()
    }
}

async fn answer(State(s3): State<FakeS3>, request: Request) -> Response {
    let (parts, body) = request.into_parts();
    let body = axum::body::to_bytes(body, 1 << 24).await.unwrap();
    let head = |name| parts.headers.get(name).and_then(|value| value.to_str().ok()).unwrap_or_default();
    let hash: String = Sha256::digest(&body).iter().map(|byte| format!("{byte:02x}")).collect();
    assert_eq!(head("x-amz-content-sha256"), hash);
    assert!(head("authorization").starts_with("AWS4-HMAC-SHA256 Credential=key/"));
    let no = |status: StatusCode, code: &str| {
        let text = if parts.method == Method::HEAD { String::new() } else { format!("<Error><Code>{code}</Code></Error>") };
        (status, text).into_response()
    };
    let mut inside = s3.inside.lock().unwrap();
    match inside.mood {
        Mood::Broken | Mood::BreaksAfter(0) => return no(StatusCode::SERVICE_UNAVAILABLE, "InternalError"),
        Mood::WrongKey => return no(StatusCode::FORBIDDEN, "InvalidAccessKeyId"),
        Mood::NoBucket => return no(StatusCode::NOT_FOUND, "NoSuchBucket"),
        Mood::BreaksAfter(left) if parts.method == Method::PUT => inside.mood = Mood::BreaksAfter(left - 1),
        _ => {}
    }
    let name = parts.uri.path().strip_prefix("/drive/").expect("in the bucket").to_string();
    match parts.method {
        Method::PUT => {
            let new = inside.objects.insert(name.clone(), body).is_none();
            assert!(new || !name.contains("/pieces/"), "a piece was replaced");
            inside.uploads += 1;
            StatusCode::OK.into_response()
        }
        Method::DELETE => {
            inside.objects.remove(&name);
            StatusCode::NO_CONTENT.into_response()
        }
        _ => {
            let Some(object) = inside.objects.get(&name) else { return no(StatusCode::NOT_FOUND, "NoSuchKey") };
            match head(header::RANGE.as_str()).strip_prefix("bytes=").and_then(|range| range.strip_suffix('-')) {
                Some(from) => (StatusCode::PARTIAL_CONTENT, object.slice(from.parse::<usize>().unwrap()..)).into_response(),
                None => object.clone().into_response(),
            }
        }
    }
}

struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("opsdesk-s3-{}", Uuid::new_v4())))
    }
    fn folder(&self) -> BlobStore {
        BlobStore::new(&self.0, 1 << 20)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn files_in(dir: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    entries
        .map(|entry| entry.unwrap().path())
        .map(|path| if path.is_dir() { files_in(&path) } else { 1 })
        .sum()
}

async fn new_server(pool: &PgPool, s3: &FakeS3) -> (Server, BlobStore) {
    let place = Place::new();
    let blobs = store::open(pool, place.folder(), Some(s3.settings())).await.unwrap();
    (open_with(pool, blobs.clone(), place.0.clone()).await, blobs)
}

async fn count(pool: &PgPool, what: &str) -> i64 {
    sqlx::query_scalar(sqlx::AssertSqlSafe(format!("SELECT COUNT(*) FROM {what}"))).fetch_one(pool).await.unwrap()
}

impl Server {
    async fn piece(&self, token: &str, id: Uuid) -> (StatusCode, Vec<u8>) {
        self.raw(Method::GET, &format!("/api/v1/blobs/{id}"), token, Vec::new()).await
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everybodys_pieces_go_to_s3_and_nothing_to_the_folder(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, blobs) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (person, anna) = server.join(&admin, "anna", Some(1000)).await;
    let (_, first) = server.file(&admin, b"of the admin").await;
    let (_, second) = server.file(&anna, b"of anna").await;
    // Each copy of the server has it, and nobody else.
    for _ in 0..2 {
        assert_eq!(server.piece(&admin, first).await, (StatusCode::OK, b"of the admin".to_vec()));
        assert_eq!(server.piece(&anna, second).await, (StatusCode::OK, b"of anna".to_vec()));
        assert_eq!(server.piece(&anna, first).await.0, StatusCode::NOT_FOUND);
    }
    assert_eq!((s3.pieces().len(), files_in(&server.dir)), (2, 0));
    assert_eq!(count(&pool, "leftover_objects").await, 0);

    // Sent again after the answer got lost: fine, and only one stays. Something else is not.
    let new = Uuid::new_v4();
    let path = format!("/api/v1/blobs/{new}");
    let put = async |body: &[u8]| server.raw(Method::PUT, &path, &anna, body.to_vec()).await.0;
    assert_eq!(put(b"twice").await, StatusCode::CREATED);
    assert_eq!(put(b"TWICE").await, StatusCode::OK);
    assert_eq!(put(b"other").await, StatusCode::OK);
    assert_eq!(put(b"longer than that").await, StatusCode::CONFLICT);
    assert_eq!(server.piece(&anna, new).await.1, b"twice");
    let used = |sizes: serde_json::Value| sizes.as_array().unwrap()[0]["used_bytes"].as_u64().unwrap();
    assert_eq!(used(server.get("/api/v1/people", &admin).await.1), 7 + 5);
    // No more than somebody may have.
    assert_eq!(server.upload(&anna, &[1; 990]).await.0, StatusCode::INSUFFICIENT_STORAGE);
    assert_eq!(server.upload(&anna, &[1; 900]).await.0, StatusCode::CREATED);

    // Somebody who is removed takes everything along, right away.
    let before = s3.pieces().len();
    let sure = json!({ "auth_key_b64": common::auth_key("admin") });
    let (status, _) = server.post(&format!("/api/v1/people/{person}/remove"), &admin, sure).await;
    assert!(status.is_success(), "{status}");
    delete_leftovers(&blobs).await.unwrap();
    assert!(s3.pieces().len() < before);
    assert_eq!(count(&pool, "pieces").await, 1);
    assert_eq!(server.piece(&admin, first).await.0, StatusCode::OK);

    // How it is doing.
    let health = server.get("/api/v1/server/health", &admin).await.1;
    assert_eq!((&health["storage"]["kind"], &health["checks"][2]["state"]), (&json!("s3"), &json!("good")));
    s3.set(Mood::Broken);
    let health = server.get("/api/v1/server/health", &admin).await.1;
    assert_eq!(health["checks"][2]["state"], "trouble");
}

/// As during an update of several copies, or after a step back.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_older_server_works_beside_a_newer_one_but_deletes_nothing(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, blobs) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (_, unused) = server.upload(&admin, b"a newer server may need it").await;
    sqlx::query("UPDATE pieces SET stored_at = NOW() - INTERVAL '2 hours'").execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
         VALUES (9999, 'of a newer server', TRUE, '', 0)",
    )
    .execute(&pool)
    .await
    .unwrap();
    run_migrations(&pool).await.unwrap();
    let (_, stored) = server.file(&admin, b"stored").await;
    assert_eq!(server.piece(&admin, stored).await.1, b"stored");
    assert_eq!(run_gc(&pool, &blobs, HOUR, 48).await.unwrap().blobs_deleted, 0);
    sqlx::query("DELETE FROM _sqlx_migrations WHERE version = 9999").execute(&pool).await.unwrap();
    assert_eq!(run_gc(&pool, &blobs, HOUR, 48).await.unwrap().blobs_deleted, 1);
    assert_eq!(server.piece(&admin, unused).await.0, StatusCode::NOT_FOUND);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_without_a_folder_gets_the_photo_search_files(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, blobs) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let place = Place::new();
    let names = ["pictures.onnx", "pictures.data", "words.onnx", "words.data", "pieces.bin"];
    std::fs::create_dir_all(&place.0).unwrap();
    for name in &names[..4] {
        std::fs::write(place.0.join(name), format!("file {name}")).unwrap();
    }
    let refused = store::add_photo_model(&blobs, &place.0).await.unwrap_err().to_string();
    assert!(refused.contains("pieces.bin"), "{refused}");
    let path = "/api/v1/photo-search/model/words.data";
    assert_eq!(server.raw(Method::GET, path, &admin, Vec::new()).await.0, StatusCode::NOT_FOUND);
    assert!(!store::has_photo_model(&blobs).await.unwrap());
    std::fs::write(place.0.join("pieces.bin"), "file pieces.bin").unwrap();
    for _ in 0..2 {
        store::add_photo_model(&blobs, &place.0).await.unwrap();
        assert_eq!(server.raw(Method::GET, path, &admin, Vec::new()).await.1, b"file words.data");
    }
    assert!(store::has_photo_model(&blobs).await.unwrap());
    assert!(store::add_photo_model(&place.folder(), &place.0).await.is_err());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn what_nobody_needs_goes_late_and_nothing_else(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, blobs) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (_, needed) = server.file(&admin, b"needed").await;
    let (_, unused) = server.upload(&admin, b"unused").await;
    let clean = async || {
        let deleted = run_gc_once(&pool, &blobs, HOUR).await.unwrap().blobs_deleted;
        delete_leftovers(&blobs).await.unwrap();
        (deleted, s3.pieces().len())
    };
    assert_eq!(clean().await, (0, 2), "it is new");
    sqlx::query("UPDATE pieces SET stored_at = NOW() - INTERVAL '2 hours'").execute(&pool).await.unwrap();
    // A device that goes on with its upload asks for it, and it is new again.
    let path = format!("/api/v1/blobs/{unused}");
    let ask = || server.raw(Method::HEAD, &path, &admin, Vec::new());
    assert_eq!(ask().await.0, StatusCode::OK);
    assert_eq!(clean().await, (0, 2));
    sqlx::query("UPDATE pieces SET stored_at = NOW() - INTERVAL '2 hours'").execute(&pool).await.unwrap();
    // First only the note about it goes, for a database that is a little behind.
    assert_eq!(clean().await, (1, 2));
    assert_eq!(ask().await.0, StatusCode::NOT_FOUND);
    sqlx::query("UPDATE leftover_objects SET since = NOW() - INTERVAL '3 days'").execute(&pool).await.unwrap();
    s3.set(Mood::Broken);
    assert!(delete_leftovers(&blobs).await.is_err());
    s3.set(Mood::Fine);
    assert_eq!(clean().await, (0, 1), "not forgotten when it did not work at first");
    assert_eq!(server.piece(&admin, needed).await.1, b"needed");
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn trouble_with_s3_loses_nothing(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, _) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (node, piece) = server.file(&admin, b"contents").await;
    let whole = async || server.post("/api/v1/nodes/whole", &admin, json!({ "ids": [node] })).await;
    assert_eq!(whole().await.1, json!([node]));

    for mood in [Mood::Broken, Mood::WrongKey, Mood::NoBucket] {
        s3.set(mood);
        assert_eq!(server.upload(&admin, b"new").await.0, StatusCode::SERVICE_UNAVAILABLE);
        // Never "not found", as if it was lost.
        assert_eq!(server.piece(&admin, piece).await.0, StatusCode::SERVICE_UNAVAILABLE);
        // A phone that asks whether it may let go of its copy never hears yes.
        assert_ne!(whole().await.1, json!([node]));
    }
    s3.set(Mood::Fine);
    assert_eq!(count(&pool, "pieces").await, 1);
    assert_eq!(server.piece(&admin, piece).await.1, b"contents");

    // One that S3 has really lost may come back from a device that still has it.
    s3.inside.lock().unwrap().objects.retain(|name, _| !name.contains("/pieces/"));
    assert_eq!(server.piece(&admin, piece).await.0, StatusCode::NOT_FOUND);
    assert_eq!(whole().await.1, json!([]));
    let path = format!("/api/v1/blobs/{piece}");
    assert_eq!(server.raw(Method::PUT, &path, &admin, b"contents".to_vec()).await.0, StatusCode::CREATED);
    assert_eq!(server.piece(&admin, piece).await.1, b"contents");
    // One that is there cannot be replaced.
    assert_eq!(server.raw(Method::PUT, &path, &admin, b"CONTENTS".to_vec()).await.0, StatusCode::CONFLICT);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_never_starts_with_the_wrong_storage(pool: PgPool) {
    let (s3, place) = (FakeS3::start().await, Place::new());
    s3.set(Mood::WrongKey);
    assert!(store::open(&pool, place.folder(), Some(s3.settings())).await.is_err());
    s3.set(Mood::Fine);
    store::open(&pool, place.folder(), Some(s3.settings())).await.unwrap();
    // Without the settings, or with those of an empty bucket.
    let refused = store::open(&pool, place.folder(), None).await.unwrap_err().to_string();
    assert!(refused.contains("S3_ENDPOINT"), "{refused}");
    let refused = store::open(&pool, place.folder(), Some(FakeS3::start().await.settings())).await.unwrap_err();
    assert!(refused.to_string().contains("right one"), "{refused}");
    // One that is out of order for now does not keep the server from starting.
    s3.set(Mood::Broken);
    store::open(&pool, place.folder(), Some(s3.settings())).await.unwrap();
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_backup_is_made_from_s3_and_put_back_there(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, blobs) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let (_, first) = server.file(&admin, b"of the admin").await;
    let (_, second) = server.file(&anna, b"of anna").await;
    let place = Place::new();
    let dir = place.0.join("backups");
    backup::prepare(&dir).await.unwrap();
    let made = backup::make_all(&pool, &blobs, &dir, 30).await.unwrap();
    assert_eq!((made.blobs, made.copied, made.missing), (2, 2, 0));
    assert_eq!(backup::check_all(&pool, &dir).await.unwrap().damaged, 0);

    let sql = async |text: &'static str| sqlx::raw_sql(text).execute(&pool).await.unwrap();
    let lose_everything = async || {
        let drives: Vec<String> =
            sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'person\\_%'")
                .fetch_all(&pool)
                .await
                .unwrap();
        for drive in drives {
            sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {drive} CASCADE"))).execute(&pool).await.unwrap();
        }
        sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").await;
        run_migrations(&pool).await.unwrap();
    };
    // To another, empty S3 storage, which breaks down in the middle.
    lose_everything().await;
    let other = FakeS3::start().await;
    let (new, there) = (Place::new(), async |new: &Place| {
        store::open(&pool, new.folder(), Some(other.settings())).await.unwrap()
    });
    let blobs = there(&new).await;
    other.set(Mood::BreaksAfter(0));
    backup::restore_all(&pool, &blobs, &dir, None).await.unwrap_err();
    other.set(Mood::Fine);
    backup::restore_all(&pool, &blobs, &dir, None).await.unwrap();
    let again = open_with(&pool, there(&new).await, new.0.clone()).await;
    let sign_in = async |server: &Server, name: &str| {
        let (status, back) = server.post("/api/v1/auth/login", "", common::login(name)).await;
        assert_eq!(status, StatusCode::OK, "{back}");
        back["session_token"].as_str().unwrap().to_string()
    };
    let (admin, anna) = (sign_in(&again, "admin").await, sign_in(&again, "anna").await);
    assert_eq!(again.piece(&admin, first).await.1, b"of the admin");
    assert_eq!(again.piece(&anna, second).await.1, b"of anna");
    assert_eq!(other.pieces().len(), 2);

    // And to a folder, which is the way out of S3.
    lose_everything().await;
    let folder = Place::new();
    backup::restore_all(&pool, &folder.folder(), &dir, None).await.unwrap();
    let blobs = store::open(&pool, folder.folder(), None).await.unwrap();
    let back = open_with(&pool, blobs, folder.0.clone()).await;
    let anna = sign_in(&back, "anna").await;
    assert_eq!(back.piece(&anna, second).await.1, b"of anna");
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_moves_to_s3_while_it_runs(pool: PgPool) {
    let (s3, place) = (FakeS3::start().await, Place::new());
    let folder = place.folder();
    settle_data_folder(&pool, &folder).await;
    let server = open_with(&pool, folder.clone(), place.0.clone()).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", Some(1 << 20)).await;
    let mut files = Vec::new();
    for n in 0..150 {
        let whose = if n % 3 == 0 { &anna } else { &admin };
        let contents = format!("file {n}").into_bytes();
        files.push((whose.clone(), server.file(whose, &contents).await.1, contents));
    }
    let lost = files.pop().unwrap();
    let lost_in = if lost.0 == anna { panic!("of the admin") } else { folder.paths_for(lost.1).1 };
    std::fs::remove_file(lost_in).unwrap();
    std::fs::create_dir_all(place.0.join("photo-model")).unwrap();
    std::fs::write(place.0.join("photo-model/pieces.bin"), b"0123456789").unwrap();
    // Uploaded, but nothing refers to it yet.
    let (_, early) = server.upload(&admin, b"early").await;
    let refer_to_it = json!({
        "id": Uuid::new_v4(), "parent_id": null, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==",
        "version": 1, "chunks": [{ "chunk_index": 0, "blob_id": early, "size_bytes": 5 }],
    });
    let before = files_in(&place.0);

    // The settings alone move nothing.
    let still = store::open(&pool, folder.clone(), Some(s3.settings())).await.unwrap();
    assert!(still.touch(files[1].1).await.unwrap().is_some());
    assert_eq!(s3.uploads(), 0);

    // It breaks down in the middle. The server goes on as before.
    s3.set(Mood::BreaksAfter(60));
    let go = || store::move_to_s3(&pool, &folder, s3.settings(), |_| {});
    go().await.unwrap_err();
    assert!(server.upload(&admin, b"still works").await.0.is_success());
    let copied = count(&pool, "pieces").await;
    assert!(copied > 10, "{copied}");

    // Once more, while files are stored.
    s3.set(Mood::Fine);
    let watching = store::moved_away(&pool, &folder);
    let storing = async {
        let mut stored = Vec::new();
        for n in 0.. {
            let contents = format!("during {n}").into_bytes();
            let (status, id) = server.upload(&admin, &contents).await;
            if status == StatusCode::SERVICE_UNAVAILABLE {
                break;
            }
            assert!(status.is_success(), "{status}");
            let node = json!({
                "id": Uuid::new_v4(), "parent_id": null, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==",
                "version": 1, "chunks": [{ "chunk_index": 0, "blob_id": id, "size_bytes": contents.len() }],
            });
            if server.post("/api/v1/nodes", &admin, node).await.0.is_success() {
                stored.push((admin.clone(), id, contents));
            }
        }
        stored
    };
    let (moved, stored, ()) = tokio::join!(go(), storing, watching);
    let Moved { pieces, missing, .. } = moved.unwrap();
    assert_eq!(missing, 1);
    assert!(pieces >= stored.len() && pieces < 150 + stored.len(), "{pieces} pieces, {} stored", stored.len());
    assert!(!stored.is_empty());
    files.extend(stored);

    // The folder is as it was, and the server that still uses it takes nothing new and deletes nothing.
    assert!(files_in(&place.0) >= before);
    assert_eq!(server.upload(&anna, b"too late").await.0, StatusCode::SERVICE_UNAVAILABLE);
    // Nor does it confirm a file whose pieces came before, as they are not in S3.
    let confirm = async |server: &Server| server.post("/api/v1/nodes", &admin, refer_to_it.clone()).await.0;
    assert_eq!(confirm(&server).await, StatusCode::SERVICE_UNAVAILABLE);
    let pack = json!({ "add": [{ "id": early, "size_bytes": 5 }] });
    assert_eq!(server.post("/api/v1/photo-search/packs", &admin, pack).await.0, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(drive_server::run_gc(&pool, &folder, Duration::ZERO, 48).await.unwrap().blobs_scanned, 0);
    assert!(go().await.unwrap_err().to_string().contains("already"));
    assert!(store::open(&pool, folder.clone(), None).await.is_err());

    // Started again, without the folder.
    let empty = Place::new();
    let blobs = store::open(&pool, empty.folder(), Some(s3.settings())).await.unwrap();
    let server = open_with(&pool, blobs, empty.0.clone()).await;
    for (whose, id, contents) in &files {
        assert_eq!(server.piece(whose, *id).await, (StatusCode::OK, contents.clone()));
    }
    assert_eq!(server.piece(&lost.0, lost.1).await.0, StatusCode::NOT_FOUND);
    assert!(server.upload(&anna, b"new").await.0.is_success());
    // The device is told to send the pieces again.
    assert_eq!(confirm(&server).await, StatusCode::CONFLICT);
    let model = async |from: u32| {
        server.raw(Method::GET, &format!("/api/v1/photo-search/model/pieces.bin?from={from}"), &anna, Vec::new()).await
    };
    assert_eq!(model(0).await, (StatusCode::OK, b"0123456789".to_vec()));
    assert_eq!(model(4).await, (StatusCode::OK, b"456789".to_vec()));
    assert_eq!(model(10).await, (StatusCode::OK, Vec::new()));
    assert_eq!(model(11).await.0, StatusCode::BAD_REQUEST);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_deleted_account_leaves_nothing_in_s3(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, _) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    server.file(&admin, b"a file").await;
    server.upload(&admin, b"not a file yet").await;
    assert_eq!(s3.pieces().len(), 2);
    let sure = json!({ "auth_key_b64": common::auth_key("admin") });
    assert_eq!(server.post("/api/v1/auth/delete-account", &admin, sure).await.0, StatusCode::NO_CONTENT);
    // Goes on after the answer, without the days that others get.
    for _ in 0..100 {
        if s3.pieces().is_empty() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("still there: {:?}", s3.pieces());
}
