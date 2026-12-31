//! Backups and putting them back. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-server --test backup -- --ignored`

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use axum::body::Bytes;
use drive_server::{
    backup::{self, BackupError},
    run_gc_once, run_migrations, BlobStore,
};
use futures_util::stream;
use sqlx::PgPool;
use uuid::Uuid;

struct Place(PathBuf);

impl Place {
    fn new() -> Self {
        Self(std::env::temp_dir().join(format!("opsdesk-backup-{}", Uuid::new_v4())))
    }
    fn data(&self) -> PathBuf {
        self.0.join("data")
    }
    fn backups(&self) -> PathBuf {
        self.0.join("backups")
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn store(data: &Path) -> BlobStore {
    BlobStore::new(data, 1 << 20)
}

async fn put_blob(data: &Path, content: &'static [u8]) -> Uuid {
    let id = Uuid::new_v4();
    put_blob_as(data, id, content).await;
    id
}

async fn put_blob_as(data: &Path, id: Uuid, content: &'static [u8]) {
    let store = BlobStore::new(data, 1 << 20);
    store.init().await.unwrap();
    store.put(id, stream::iter([Ok::<_, std::io::Error>(Bytes::from_static(content))])).await.unwrap();
}

async fn add_file(pool: &PgPool, parent: Option<Uuid>, blobs: &[(Uuid, usize)]) -> Uuid {
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO nodes (id, parent_id, version, encrypted_meta) VALUES ($1, $2, 1, $3)")
        .bind(id)
        .bind(parent)
        .bind(&b"\\x00\n\t\\N\r\x00\xff"[..])
        .execute(pool)
        .await
        .unwrap();
    for (index, (blob, size)) in blobs.iter().enumerate() {
        sqlx::query("INSERT INTO file_chunks (node_id, chunk_index, blob_id, size_bytes) VALUES ($1, $2, $3, $4)")
            .bind(id)
            .bind(index as i32)
            .bind(blob)
            .bind(*size as i64)
            .execute(pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO sync_events (node_id, action) VALUES ($1, 'UPSERT')")
        .bind(id)
        .execute(pool)
        .await
        .unwrap();
    id
}

async fn add_account(pool: &PgPool) {
    let user = Uuid::new_v4();
    sqlx::query("INSERT INTO users (id, account_id, salt, auth_salt, auth_verifier) VALUES ($1, $2, $3, $3, $4)")
        .bind(user)
        .bind("a".repeat(64))
        .bind(&[1u8; 16][..])
        .bind(&[2u8; 32][..])
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO sessions (id, token_hash, user_id, expires_at) VALUES ($2, $1, $2, NOW() + INTERVAL '1 day')")
        .bind(&[3u8; 32][..])
        .bind(user)
        .execute(pool)
        .await
        .unwrap();
}

/// Every row of every table.
async fn contents(pool: &PgPool) -> BTreeMap<String, Vec<String>> {
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT tablename::text FROM pg_tables WHERE schemaname = 'public' AND tablename NOT IN ('_sqlx_migrations', 'server_history', 'data_folder', 'piece_store')",
    )
    .fetch_all(pool)
    .await
    .unwrap();
    let mut all = BTreeMap::new();
    for table in tables {
        let statement = format!("SELECT t::text FROM {table} t ORDER BY 1");
        let rows = sqlx::query_scalar(sqlx::AssertSqlSafe(statement)).fetch_all(pool).await.unwrap();
        all.insert(table, rows);
    }
    all
}

async fn empty_server(pool: &PgPool, data: &Path) {
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(pool).await.unwrap();
    run_migrations(pool).await.unwrap();
    std::fs::remove_dir_all(data).unwrap();
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everything_comes_back_except_sign_ins(pool: PgPool) {
    let place = Place::new();
    let (data, dir) = (place.data(), place.backups());
    backup::prepare(&dir).await.unwrap();
    add_account(&pool).await;
    let (first, second) = (put_blob(&data, b"first piece").await, put_blob(&data, b"two").await);
    // A folder that comes after its contents in no particular order.
    let folder = add_file(&pool, None, &[]).await;
    add_file(&pool, Some(folder), &[(first, 11), (second, 3)]).await;
    let mut before = contents(&pool).await;
    let history = "SELECT id FROM server_history";
    let first_history: Uuid = sqlx::query_scalar(history).fetch_one(&pool).await.unwrap();

    let made = backup::make(&pool, &store(&data), &dir, 30).await.unwrap();
    assert_eq!((made.blobs, made.copied, made.copied_bytes, made.missing), (2, 2, 14, 0));
    // Nothing is copied twice.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    assert_eq!(backup::make(&pool, &store(&data), &dir, 30).await.unwrap().copied, 0);
    assert!(backup::last_backup(&dir).await.is_some());

    // A server with something in it is never overwritten.
    let refused = backup::restore(&pool, &store(&data), &dir, None).await.unwrap_err();
    assert!(refused.to_string().contains("not empty"), "{refused}");
    assert_eq!(contents(&pool).await, before);

    empty_server(&pool, &data).await;
    let back = backup::restore(&pool, &store(&data), &dir, Some(&made.name)).await.unwrap();
    assert_eq!(back.blobs, 2);
    // Devices notice, whatever happens on the server from now on.
    let now: Uuid = sqlx::query_scalar(history).fetch_one(&pool).await.unwrap();
    assert_ne!(now, first_history);
    before.insert("sessions".into(), Vec::new());
    assert_eq!(contents(&pool).await, before);
    let store = BlobStore::new(&data, 1 << 20);
    assert_eq!(std::fs::read(store.paths_for(first).1).unwrap(), b"first piece");
    assert_eq!(std::fs::read(store.paths_for(second).1).unwrap(), b"two");

    // Change numbers go on where they were, or devices would take the server for an older one.
    add_file(&pool, None, &[]).await;
    let newest: i64 = sqlx::query_scalar("SELECT max(seq_id) FROM sync_events").fetch_one(&pool).await.unwrap();
    assert_eq!(newest, 3);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn damage_and_a_missing_disk_are_noticed(pool: PgPool) {
    let place = Place::new();
    let (data, dir) = (place.data(), place.backups());
    let piece = put_blob(&data, b"piece").await;
    let gone = Uuid::new_v4();
    add_file(&pool, None, &[(piece, 5), (gone, 9)]).await;

    // Without the disk nothing is written in its place.
    assert!(matches!(backup::make(&pool, &store(&data), &dir, 30).await, Err(BackupError::Refused(_))));
    assert!(!dir.exists());

    backup::prepare(&dir).await.unwrap();
    let made = backup::make(&pool, &store(&data), &dir, 30).await.unwrap();
    assert_eq!((made.blobs, made.missing), (1, 1));
    let copy = dir.join("databases").join(&made.name);

    let blob = BlobStore::new(&dir, 1 << 20).paths_for(piece).1;
    std::fs::write(&blob, b"cut").unwrap();
    assert_eq!(backup::check(&dir, None).await.unwrap().damaged, 1);
    empty_server(&pool, &data).await;
    assert!(backup::restore(&pool, &store(&data), &dir, None).await.is_err());
    // Of the right size, but not what was copied: found, and copied again by the next backup.
    std::fs::write(&blob, b"pieSe").unwrap();
    assert_eq!(backup::check(&dir, None).await.unwrap().damaged, 1);
    put_blob_as(&data, piece, b"piece").await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(&pool).await.unwrap();
    run_migrations(&pool).await.unwrap();
    add_file(&pool, None, &[(piece, 5)]).await;
    let again = backup::make(&pool, &store(&data), &dir, 30).await.unwrap();
    assert_eq!((again.copied, again.missing), (1, 0));
    assert_eq!(backup::check(&dir, None).await.unwrap().damaged, 0);
    std::fs::remove_dir_all(dir.join("databases").join(&again.name)).unwrap();
    empty_server(&pool, &data).await;
    assert_eq!(backup::check(&dir, None).await.unwrap().damaged, 0);

    let table = copy.join("nodes.copy");
    let good = std::fs::read(&table).unwrap();
    std::fs::write(&table, &good[1..]).unwrap();
    assert!(backup::restore(&pool, &store(&data), &dir, None).await.unwrap_err().to_string().contains("nodes"));
    assert!(contents(&pool).await.values().all(Vec::is_empty));

    // A copy without its last file does not count.
    std::fs::remove_file(copy.join("backup.json")).unwrap();
    assert!(backup::last_backup(&dir).await.is_none());
    assert!(backup::check(&dir, None).await.is_err());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn old_copies_go_and_take_only_their_own_pieces_along(pool: PgPool) {
    let place = Place::new();
    let (data, dir) = (place.data(), place.backups());
    backup::prepare(&dir).await.unwrap();
    let (old, kept) = (put_blob(&data, b"old").await, put_blob(&data, b"kept").await);
    let node = add_file(&pool, None, &[(old, 3)]).await;
    add_file(&pool, None, &[(kept, 4)]).await;
    let first = backup::make(&pool, &store(&data), &dir, 30).await.unwrap();
    sqlx::query("DELETE FROM nodes WHERE id = $1").bind(node).execute(&pool).await.unwrap();

    // As if it was made 40 days ago.
    let notes = dir.join("databases").join(&first.name).join("backup.json");
    let mut json: serde_json::Value = serde_json::from_slice(&std::fs::read(&notes).unwrap()).unwrap();
    json["created_at"] = (chrono::Utc::now() - chrono::Duration::days(40)).to_rfc3339().into();
    std::fs::write(&notes, json.to_string()).unwrap();

    let in_backup = |id| BlobStore::new(&dir, 1 << 20).paths_for(id).1.exists();
    // The three newest stay whatever their age.
    for removed in [0, 0, 1] {
        assert!(in_backup(old));
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let made = backup::make(&pool, &store(&data), &dir, 30).await.unwrap();
        assert_eq!((made.removed_copies, made.removed_blobs), (removed, removed));
    }
    assert!(!in_backup(old) && in_backup(kept));
    assert_eq!(backup::check(&dir, None).await.unwrap().damaged, 0);
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn clean_up_waits_for_a_running_backup(pool: PgPool) {
    let place = Place::new();
    let data = place.data();
    let unused = put_blob(&data, b"unused").await;
    let path = BlobStore::new(&data, 1 << 20).paths_for(unused).1;
    let file = std::fs::File::options().write(true).open(&path).unwrap();
    file.set_modified(SystemTime::now() - Duration::from_secs(7200)).unwrap();
    drop(file);

    let mut backup = pool.acquire().await.unwrap();
    let key = backup::BACKUP_LOCK_KEY;
    sqlx::query("SELECT pg_advisory_lock($1)").bind(key).execute(&mut *backup).await.unwrap();
    let hour = Duration::from_secs(3600);
    assert_eq!(run_gc_once(&pool, &store(&data), hour).await.unwrap().blobs_deleted, 0);
    // Nor do two backups run at once.
    backup::prepare(&place.backups()).await.unwrap();
    assert!(backup::make(&pool, &store(&data), &place.backups(), 30).await.is_err());

    sqlx::query("SELECT pg_advisory_unlock($1)").bind(key).execute(&mut *backup).await.unwrap();
    assert_eq!(run_gc_once(&pool, &store(&data), hour).await.unwrap().blobs_deleted, 1);
    assert!(!path.exists());
}

#[sqlx::test]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_that_was_only_started_can_be_filled_and_makes_no_backup(pool: PgPool) {
    let place = Place::new();
    let (data, dir) = (place.data(), place.backups());
    backup::prepare(&dir).await.unwrap();
    let piece = put_blob(&data, b"piece").await;
    add_file(&pool, None, &[(piece, 5)]).await;
    backup::make_all(&pool, &store(&data), &dir, 30).await.unwrap();

    // The database is lost, the server was started again since, and the copy of the piece is damaged.
    sqlx::raw_sql("DROP SCHEMA public CASCADE; CREATE SCHEMA public").execute(&pool).await.unwrap();
    run_migrations(&pool).await.unwrap();
    sqlx::query("INSERT INTO server_days (day) VALUES (CURRENT_DATE)").execute(&pool).await.unwrap();
    let hour = Duration::from_secs(3600);
    let whole = BlobStore::new(&data, 1 << 20).paths_for(piece).1;
    let file = std::fs::File::options().write(true).open(&whole).unwrap();
    file.set_modified(SystemTime::now() - 2 * hour).unwrap();
    drop(file);
    assert_eq!(drive_server::run_gc(&pool, &store(&data), hour, 48).await.unwrap().blobs_deleted, 0);
    // An empty server must not take the place of the good backup with one of nothing.
    let refused = backup::make_all(&pool, &store(&data), &dir, 30).await.unwrap_err();
    assert!(refused.to_string().contains("nothing to back up"), "{refused}");
    let copy = BlobStore::new(&dir, 1 << 20).paths_for(piece).1;
    std::fs::write(&copy, b"pieSe").unwrap();

    let back = backup::restore(&pool, &store(&data), &dir, None).await.unwrap();
    assert_eq!((back.blobs, back.damaged), (1, 0));
    assert_eq!(std::fs::read(&whole).unwrap(), b"piece");
    assert_eq!(drive_server::run_gc(&pool, &store(&data), hour, 48).await.unwrap().blobs_deleted, 0);
    let rows = contents(&pool).await["nodes"].len();
    assert_eq!(rows, 1);
}
