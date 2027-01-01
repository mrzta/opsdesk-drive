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

    fn names(&self, of: &str) -> Vec<String> {
        let inside = self.inside.lock().unwrap();
        let mut names: Vec<_> = inside.objects.keys().filter(|name| name.contains(of)).cloned().collect();
        names.sort();
        names
    }

    fn change(&self, name: &str, contents: &[u8]) {
        self.inside.lock().unwrap().objects.insert(name.to_string(), Bytes::copy_from_slice(contents));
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
        Method::GET if name.is_empty() => {
            let asked = |what: &str| {
                let query = parts.uri.query().unwrap_or_default().split('&').find_map(|part| part.strip_prefix(what));
                query.map(|text| text.replace("%2F", "/"))
            };
            assert_eq!(asked("list-type=").as_deref(), Some("2"));
            let (prefix, after) = (asked("prefix=").unwrap(), asked("continuation-token=").unwrap_or_default());
            let mut names: Vec<_> = inside.objects.keys().filter(|key| key.starts_with(&prefix) && **key > after).collect();
            names.sort();
            // Far fewer at a time than a real one.
            let more = names.len() > 3;
            names.truncate(3);
            let next = names.last().filter(|_| more).map(|last| format!("<NextContinuationToken>{last}</NextContinuationToken>"));
            let objects: String = names
                .iter()
                .map(|key| format!("<Contents><Key>{key}</Key><Size>{}</Size></Contents>", inside.objects[*key].len()))
                .collect();
            let next = next.unwrap_or_default();
            format!("<ListBucketResult><IsTruncated>{more}</IsTruncated>{next}{objects}</ListBucketResult>").into_response()
        }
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

/// Otherwise a database that is killed right after the answer has forgotten the piece.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_piece_is_confirmed_only_once_the_database_has_it_on_its_disk(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, _) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    sqlx::raw_sql(
        "CREATE TABLE waits (setting TEXT);
         CREATE FUNCTION note() RETURNS TRIGGER LANGUAGE plpgsql AS
         $$ BEGIN INSERT INTO waits VALUES (current_setting('synchronous_commit')); RETURN NEW; END $$;
         CREATE TRIGGER note AFTER INSERT ON pieces FOR EACH ROW EXECUTE FUNCTION note();",
    )
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(server.upload(&admin, b"a piece").await.0, StatusCode::CREATED);
    let settings: Vec<String> = sqlx::query_scalar("SELECT setting FROM waits").fetch_all(&pool).await.unwrap();
    assert_eq!(settings, ["on"]);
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

    // To another, empty S3 storage, which breaks down in the middle.
    lose_everything(&pool).await;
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
    lose_everything(&pool).await;
    let folder = Place::new();
    backup::restore_all(&pool, &folder.folder(), &dir, None).await.unwrap();
    let blobs = store::open(&pool, folder.folder(), None).await.unwrap();
    let back = open_with(&pool, blobs, folder.0.clone()).await;
    let anna = sign_in(&back, "anna").await;
    assert_eq!(back.piece(&anna, second).await.1, b"of anna");
}

async fn lose_everything(pool: &PgPool) {
    let drives: Vec<String> =
        sqlx::query_scalar("SELECT nspname::text FROM pg_namespace WHERE nspname LIKE 'person\\_%'")
            .fetch_all(pool)
            .await
            .unwrap();
    for drive in drives {
        sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {drive} CASCADE"))).execute(pool).await.unwrap();
    }
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(pool).await.unwrap();
    run_migrations(pool).await.unwrap();
}

/// Two backups are never made within the same second.
async fn a_second_later() {
    tokio::time::sleep(Duration::from_millis(1100)).await;
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_backup_goes_to_a_bucket_and_comes_back(pool: PgPool) {
    let (far, place) = (FakeS3::start().await, Place::new());
    let folder = place.folder();
    settle_data_folder(&pool, &folder).await;
    let server = open_with(&pool, folder.clone(), place.0.clone()).await;
    let admin = server.admin().await;
    let (_, anna) = server.join(&admin, "anna", None).await;
    let mut files = Vec::new();
    for n in 0..9 {
        let whose = if n % 3 == 0 { "anna" } else { "admin" };
        let contents = format!("file {n}").into_bytes();
        files.push((whose, server.file(if n % 3 == 0 { &anna } else { &admin }, &contents).await.1, contents));
    }
    let bucket = backup::Place::in_bucket(far.settings()).unwrap();
    assert!(backup::last_backup(&bucket).await.is_none());

    // The line breaks in the middle: that is no backup, and the next one goes on with the pieces that are there.
    far.set(Mood::BreaksAfter(30));
    assert!(backup::make_all(&pool, &folder, &bucket, 30).await.is_err());
    far.set(Mood::Fine);
    let there = far.names("/blobs/").len();
    assert!(there > 0 && there < 9, "{there}");
    assert!(backup::last_backup(&bucket).await.is_none());
    a_second_later().await;
    let made = backup::make_all(&pool, &folder, &bucket, 30).await.unwrap();
    assert_eq!((made.blobs, made.copied, made.missing), (9, 9 - there as u64, 0));
    assert!(backup::last_backup(&bucket).await.is_some());
    assert_eq!(far.names("backup.json").len(), 2, "what broke off is gone");
    assert!(!place.0.join("backup-tmp").exists());
    let found = backup::check_all(&pool, &bucket).await.unwrap();
    assert_eq!((found.blobs, found.damaged), (9, 0));

    // One that does not answer says nothing about what is in it.
    far.set(Mood::Broken);
    assert!(backup::check_all(&pool, &bucket).await.is_err());
    assert!(backup::last_backup(&bucket).await.is_some());
    far.set(Mood::Fine);
    // What went bad there is found, set aside, and copied again.
    let bad = far.names("/blobs/")[4].clone();
    let good = far.inside.lock().unwrap().objects[&bad].clone();
    far.change(&bad, &vec![b'?'; good.len()]);
    assert_eq!(backup::check_all(&pool, &bucket).await.unwrap().damaged, 1);
    a_second_later().await;
    assert_eq!(backup::make_all(&pool, &folder, &bucket, 30).await.unwrap().copied, 1);
    assert_eq!(backup::check_all(&pool, &bucket).await.unwrap().damaged, 0);

    // Another server with the same bucket, a new folder and nothing in its database.
    lose_everything(&pool).await;
    let new = Place::new();
    let fresh = backup::Place::in_bucket(far.settings()).unwrap();
    far.set(Mood::WrongKey);
    assert!(backup::restore_all(&pool, &new.folder(), &fresh, None).await.is_err());
    far.set(Mood::Fine);
    // A damaged table of the admin is noticed before anything is changed.
    let table = far.names("/nodes.copy").into_iter().rfind(|name| !name.contains("/people/")).unwrap();
    let good = far.inside.lock().unwrap().objects[&table].clone();
    far.change(&table, &good[1..]);
    let refused = backup::restore_all(&pool, &new.folder(), &fresh, None).await.unwrap_err();
    assert!(refused.to_string().contains("nodes"), "{refused}");
    far.change(&table, &good);
    backup::restore_all(&pool, &new.folder(), &fresh, None).await.unwrap();
    assert!(!new.0.join("backup-tmp").exists());
    let again = open_with(&pool, new.folder(), new.0.clone()).await;
    for (whose, piece, contents) in &files {
        let (status, back) = again.post("/api/v1/auth/login", "", common::login(whose)).await;
        assert_eq!(status, StatusCode::OK, "{back}");
        assert_eq!(&again.piece(back["session_token"].as_str().unwrap(), *piece).await.1, contents);
    }
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn old_backups_in_a_bucket_go_with_their_own_pieces(pool: PgPool) {
    let (far, place) = (FakeS3::start().await, Place::new());
    let folder = place.folder();
    settle_data_folder(&pool, &folder).await;
    let server = open_with(&pool, folder.clone(), place.0.clone()).await;
    let admin = server.admin().await;
    let (old, old_piece) = server.file(&admin, b"old").await;
    let (_, kept_piece) = server.file(&admin, b"kept").await;
    let make = async || {
        a_second_later().await;
        // As a server that was started anew, which remembers nothing.
        let bucket = backup::Place::in_bucket(far.settings()).unwrap();
        backup::make(&pool, &folder, &bucket, 30).await.unwrap()
    };
    make().await;
    let notes = far.names("backup.json").remove(0);
    let mut json: serde_json::Value = serde_json::from_slice(&far.inside.lock().unwrap().objects[&notes]).unwrap();
    json["created_at"] = "2020-01-01T00:00:00Z".into();
    far.change(&notes, json.to_string().as_bytes());
    sqlx::query("DELETE FROM nodes WHERE id = $1").bind(old).execute(&pool).await.unwrap();
    let there = |piece: Uuid| far.names(&piece.simple().to_string()).len();
    // The three newest stay whatever their age.
    for removed in [0, 0, 1] {
        assert_eq!(there(old_piece), 1);
        let made = make().await;
        assert_eq!((made.removed_copies, made.removed_blobs), (removed, removed));
    }
    assert_eq!((there(old_piece), there(kept_piece)), (0, 1));
    assert_eq!(far.names(notes.strip_suffix("backup.json").unwrap()).len(), 0);
    // While one cannot be read, nobody knows what it needs.
    far.change("opsdesk-backup/databases/20200101-000000/backup.json", b"{}");
    let notes = far.names("backup.json").remove(1);
    let mut json: serde_json::Value = serde_json::from_slice(&far.inside.lock().unwrap().objects[&notes]).unwrap();
    json["created_at"] = "2020-01-01T00:00:00Z".into();
    far.change(&notes, json.to_string().as_bytes());
    far.change(&format!("opsdesk-backup/blobs/aa/{}", Uuid::new_v4().simple()), b"whose?");
    let pieces = far.names("/blobs/").len();
    let made = make().await;
    assert_eq!((made.removed_copies, made.removed_blobs), (1, 0));
    assert_eq!(far.names("/blobs/").len(), pieces);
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

/// Each of the two drives has its own objects, so that neither takes away what the other one needs.
#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_is_shared_gets_pieces_of_its_own(pool: PgPool) {
    let s3 = FakeS3::start().await;
    let (server, _) = new_server(&pool, &s3).await;
    let admin = server.admin().await;
    let (root, id) = (server.folder(&admin).await, Uuid::new_v4());
    let (file, piece) = server.file(&admin, b"shared").await;
    let within = json!({
        "id": file, "parent_id": root, "is_dir": false, "encrypted_meta_b64": "bWV0YQ==", "version": 2,
        "chunks": [{ "chunk_index": 0, "blob_id": piece, "size_bytes": 6 }],
    });
    assert_eq!(server.post("/api/v1/nodes", &admin, within).await.0, StatusCode::OK);
    let new = json!({
        "id": id, "encrypted_name_b64": "bmFtZQ==", "member_key_b64": "bmFtZQ==", "sealed_key_b64": "bmFtZQ==", "encrypted_member_b64": "bmFtZQ==",
        "owners_name_b64": "bmFtZQ==", "guests_b64": "bmFtZQ==",
        "keystore": { "cipher_suite": "test", "salt_b64": "AAAAAAAAAAAAAAAAAAAAAA==", "wrapped_master_key_b64": "bmFtZQ==" },
        "from_existing": true,
    });
    assert_eq!(server.post("/api/v1/shared-folders", &admin, new).await.0, StatusCode::CREATED);
    let item = json!({ "id": file, "parent_id": null, "version": 2, "encrypted_meta_b64": "bWV0YQ==" });
    let path = format!("/api/v1/shared-folders/{id}");
    s3.set(Mood::Broken);
    assert!(server.post(&format!("{path}/items"), &admin, item.clone()).await.0.is_server_error());
    s3.set(Mood::Fine);
    for _ in 0..2 {
        assert_eq!(server.post(&format!("{path}/items"), &admin, item.clone()).await, (StatusCode::OK, json!({ "left": 0 })));
    }
    assert_eq!(s3.pieces().len(), 2);
    // As after a move to S3 storage in the middle of this, which knows nothing of a folder that is not finished. The
    // own one then stays where it is, and the piece comes over once more.
    let forget = format!("DELETE FROM person_{}.pieces", id.simple());
    sqlx::raw_sql(sqlx::AssertSqlSafe(forget)).execute(&pool).await.unwrap();
    assert_eq!(server.post(&format!("{path}/finish"), &admin, json!({ "from": root })).await.0, StatusCode::NOT_FOUND);
    assert_eq!(server.get("/api/v1/trash", &admin).await.1, json!([]));
    assert_eq!(server.post(&format!("{path}/items"), &admin, item).await, (StatusCode::OK, json!({ "left": 0 })));
    assert_eq!(server.post(&format!("{path}/finish"), &admin, json!({ "from": root })).await.0, StatusCode::NO_CONTENT);
    assert_eq!(server.send(Method::DELETE, "/api/v1/trash", &admin, json!(null)).await.0, StatusCode::OK);
    let read = server.in_folder(id, Method::GET, &format!("/api/v1/blobs/{piece}"), &admin, Vec::new()).await;
    assert_eq!(read, (StatusCode::OK, b"shared".to_vec()));
}
