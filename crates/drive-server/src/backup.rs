//! Copies of the database and the encrypted files on another disk, and the way back.
//!
//! ```text
//! <BACKUP_DIR>/opsdesk-backup.txt            made once, shows that the right disk is connected
//! <BACKUP_DIR>/blobs/<xx>/<id>               each encrypted file piece, copied once
//! <BACKUP_DIR>/databases/<time>/<table>.copy one consistent copy of all tables
//! <BACKUP_DIR>/databases/<time>/blobs.list   the pieces that copy needs, sorted
//! <BACKUP_DIR>/databases/<time>/backup.json  written last, so an unfinished copy never counts
//! ```
//!
//! The drive of everybody else has a place for backups of its own, `<BACKUP_DIR>/people/<id>/`.
//!
//! Everything people store is encrypted before it reaches the server, and stays so here. Sign-ins
//! are left out: a device that was signed out must not come back with an old copy.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, Row};
use thiserror::Error;
use tokio::{fs, io::AsyncReadExt, io::AsyncWriteExt, sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::{
    copies::Duty,
    data_folder, events, health, people,
    storage::{BlobStore, StorageError, S3},
    warnings::{self, Problem},
    tables::{Shared, Tables},
};

/// Held during a backup. Unused blobs are not deleted meanwhile, as the copy may still need them.
pub const BACKUP_LOCK_KEY: i64 = 0x6f70_7364_626b;
/// The file that marks a folder as the place for backups.
pub const MARKER: &str = "opsdesk-backup.txt";
const MARKER_TEXT: &str = "OpsDesk Drive keeps its backups here. Without this file it makes none, \
because the disk is then probably not connected.\n";
/// Newest copies that are kept whatever their age.
const ALWAYS_KEEP: usize = 3;
/// Tables that hold sign-ins, which a backup must not bring back, and what the devices make again.
///
/// Nor what the server finds out again by itself, such as how much each drive holds, or where in S3 storage
/// the pieces are, which are stored anew when a backup is put back.
const LEFT_OUT: [&str; 13] = [
    "sessions",
    "two_step_challenges",
    "admin_login",
    "photo_previews",
    "drive_sizes",
    "failed_sign_ins",
    "server_copies",
    "server_traffic",
    "server_jobs",
    "server_events",
    "piece_store",
    "pieces",
    "leftover_objects",
];
const FORMAT: u32 = 1;
/// One line of `blobs.list`: the id, the size and the start of the hash.
const ENTRY: usize = 40;
/// Have rows in every server that has been started.
const NEVER_EMPTY: [&str; 13] = [
    "server_history",
    "data_folder",
    "server_days",
    "admin_login",
    "drive_sizes",
    "failed_sign_ins",
    "server_copies",
    "server_traffic",
    "server_jobs",
    "server_events",
    "piece_store",
    "pieces",
    "leftover_objects",
];
/// Somebody who joined less than this ago may have no backup yet.
const FIRST_BACKUP_WITHIN: Duration = Duration::from_secs(2 * 24 * 60 * 60);
const COPIES_AT_ONCE: usize = 8;
const CHECK_EVERY: Duration = Duration::from_secs(15 * 60);
/// After a failure, the first tries come sooner than that, as many a trouble is over in a minute.
const TRY_AGAIN_AFTER: [Duration; 2] = [Duration::from_secs(60), Duration::from_secs(5 * 60)];

#[derive(Debug, Error)]
pub enum BackupError {
    #[error("database error: {0}")]
    Database(#[from] sqlx::Error),
    #[error("could not prepare the database: {0}")]
    Migration(#[from] sqlx::migrate::MigrateError),
    #[error("could not read or write a file: {0}")]
    Io(#[from] io::Error),
    #[error("{0}")]
    Storage(#[from] StorageError),
    #[error("{0}")]
    Refused(String),
}

/// A piece of a file in a backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Piece {
    id: Uuid,
    size: u64,
    hash: [u8; 16],
}

fn refused<T>(why: impl Into<String>) -> Result<T, BackupError> {
    Err(BackupError::Refused(why.into()))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Table {
    name: String,
    columns: Vec<String>,
    rows: u64,
    blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Sequence {
    name: String,
    last_value: i64,
    is_called: bool,
}

/// `backup.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Manifest {
    format: u32,
    created_at: DateTime<Utc>,
    /// The database that it is of. Not in those of older servers.
    #[serde(default)]
    database: Option<Uuid>,
    /// The newest migration the tables had.
    migration: i64,
    /// In an order in which each table only needs those before it.
    tables: Vec<Table>,
    sequences: Vec<Sequence>,
    blobs: u64,
    blobs_blake3: String,
    /// Pieces that the server itself no longer had.
    missing: u64,
}

/// What a backup did.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Made {
    pub name: String,
    pub blobs: u64,
    pub copied: u64,
    pub copied_bytes: u64,
    /// Pieces that the server itself does not have, or has with another size.
    pub missing: u64,
    pub removed_copies: u64,
    pub removed_blobs: u64,
}

impl Made {
    fn add(&mut self, other: Self) {
        if self.name.is_empty() {
            self.name = other.name;
        }
        self.blobs += other.blobs;
        self.copied += other.copied;
        self.copied_bytes += other.copied_bytes;
        self.missing += other.missing;
        self.removed_copies += other.removed_copies;
        self.removed_blobs += other.removed_blobs;
    }
}

/// What a check found.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Checked {
    pub name: String,
    pub rows: u64,
    pub blobs: u64,
    /// Pieces that this backup should have and does not.
    pub damaged: u64,
    /// Pieces that the server had already lost when the backup was made.
    pub missing: u64,
}

impl Checked {
    fn add(&mut self, other: Self) {
        self.rows += other.rows;
        self.blobs += other.blobs;
        self.damaged += other.damaged;
        self.missing += other.missing;
    }
}

/// Makes `dir` a place for backups. Done by a person, once, with the right disk connected.
pub async fn prepare(dir: &Path) -> Result<(), BackupError> {
    fs::create_dir_all(dir).await?;
    let marker = dir.join(MARKER);
    if !fs::try_exists(&marker).await? {
        fs::write(marker, MARKER_TEXT).await?;
    }
    Ok(())
}

async fn require_marker(dir: &Path) -> Result<(), BackupError> {
    if fs::try_exists(dir.join(MARKER)).await.unwrap_or(false) {
        return Ok(());
    }
    refused(format!(
        "{} is not prepared for backups. Is the backup disk connected? \
         For a new disk, run `drive-server backup-prepare` once.",
        dir.display()
    ))
}

/// When the newest finished backup was made.
pub async fn last_backup(dir: &Path) -> Option<DateTime<Utc>> {
    let newest = finished(dir).await.ok()?.pop()?;
    Some(newest.1.created_at)
}

/// When each of the finished backups of the admin's drive was made, the oldest first.
pub(crate) async fn times(dir: &Path) -> Vec<DateTime<Utc>> {
    finished(dir).await.unwrap_or_default().into_iter().map(|(_, manifest)| manifest.created_at).collect()
}

/// When the oldest of everybody's newest backups was made. None while somebody has none, although they have
/// been here for a while.
pub(crate) async fn last_backup_of_everybody(main: &Tables, dir: &Path) -> Option<DateTime<Utc>> {
    let mut oldest = last_backup(dir).await?;
    let new = Utc::now() - FIRST_BACKUP_WITHIN;
    let joined: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, joined_at FROM people WHERE joined_at IS NOT NULL AND removed_at IS NULL",
    )
    .fetch_all(main)
    .await
    .inspect_err(|err| tracing::error!(error = %err, "could not tell who needs a backup"))
    .ok()?;
    for (id, joined_at) in joined {
        match last_backup(&people::folder(dir, id)).await {
            Some(made) => oldest = oldest.min(made),
            None if joined_at > new => {}
            None => return None,
        }
    }
    Some(oldest)
}

async fn made_within(dir: &Path, time: Duration) -> bool {
    // One with a date in the future, from a clock that was wrong, says nothing.
    let made = finished(dir).await.unwrap_or_default();
    made.iter().any(|(_, manifest)| (Utc::now() - manifest.created_at).to_std().is_ok_and(|age| age < time))
}

/// Makes a backup whenever the last one is older than `every`. Tries again soon after a failure. Of
/// several copies of the server, only the one on duty does.
pub fn spawn_backup_worker(
    pool: Tables,
    store: BlobStore,
    backup_dir: PathBuf,
    every: Duration,
    keep_days: u32,
    mut duty: Duty,
    mut shutdown: watch::Receiver<bool>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let (mut wait, mut failures) = (Duration::ZERO, 0);
        loop {
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = shutdown.changed() => break,
            }
            let Some(_on_duty) = duty.begin(&mut shutdown).await else { break };
            let started = Instant::now();
            // Dropping an unfinished backup is safe: it has no `backup.json` yet.
            let result = tokio::select! {
                result = make_due(&pool, &store, &backup_dir, keep_days, Some(every)) => result,
                _ = shutdown.changed() => break,
            };
            failures = if result.is_err() { failures + 1 } else { 0 };
            wait = match failures {
                0 => CHECK_EVERY,
                many => TRY_AGAIN_AFTER.get(many - 1).copied().unwrap_or(CHECK_EVERY),
            };
            // The owner hears of it too, in the apps and by mail.
            let failed = match &result {
                // Nobody needed one.
                Ok(made) if made.name.is_empty() => continue,
                Ok(made) if made.missing > 0 => {
                    Some(format!("The server itself is missing {} file pieces.", made.missing))
                }
                Ok(_) => None,
                Err(err) => Some(format!("The server says: {err}")),
            };
            warnings::note_or_log(&pool, Problem::BackupFailed, failed.as_deref()).await;
            let made = result.as_ref().ok();
            let job = health::Job {
                seconds: started.elapsed().as_secs_f64(),
                amount: made.map_or(0, |made| made.copied),
                missing: made.map_or(0, |made| made.missing),
                error: result.as_ref().err().map(BackupError::to_string),
            };
            job.note_or_log(&pool, health::BACKUP).await;
            match made {
                Some(made) => {
                    let detail = format!("{} new file pieces.", made.copied);
                    events::note_or_log(&pool, "backup_made", &detail).await;
                }
                // Each of the tries after a failure is not news.
                None if failures == 1 => {
                    events::note_or_log(&pool, "backup_failed", job.error.as_deref().unwrap_or_default()).await;
                }
                None => {}
            }
            match result {
                Ok(made) if made.missing > 0 => tracing::error!(
                    missing = made.missing, name = made.name,
                    "backup made, but the server itself is missing file pieces"
                ),
                Ok(made) => tracing::info!(
                    name = made.name, blobs = made.blobs, copied = made.copied,
                    copied_bytes = made.copied_bytes, removed_copies = made.removed_copies,
                    removed_blobs = made.removed_blobs, "backup complete"
                ),
                Err(err) => tracing::error!(error = %err, "BACKUP FAILED"),
            }
        }
    })
}

/// Makes a backup of every drive now: the admin's, and those of everybody else.
pub async fn make_all(
    pool: impl Into<Tables>,
    store: &BlobStore,
    dir: &Path,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let pool = &pool.into();
    make_due(pool, store, dir, keep_days, None).await
}

/// Only for those who had none within the time `unless`. Somebody's trouble does not keep the others from
/// getting theirs. The name is empty if nobody needed one.
async fn make_due(
    pool: &Tables,
    store: &BlobStore,
    dir: &Path,
    keep_days: u32,
    unless: Option<Duration>,
) -> Result<Made, BackupError> {
    let due = async |place: &Path| match unless {
        Some(time) => !made_within(place, time).await,
        None => true,
    };
    let mut all = Made::default();
    let mut failed = Vec::new();
    if !in_use(&mut *pool.acquire().await?).await? {
        // A backup of nothing would be the newest one, and take the place of an old one that is good.
        if unless.is_none() {
            return refused("Nobody uses this server yet, so there is nothing to back up.");
        }
        return Ok(all);
    }
    if due(dir).await {
        match make(pool, store, dir, keep_days).await {
            Ok(made) => all.add(made),
            Err(err) => failed.push(format!("the admin's: {err}")),
        }
    }
    let shared = Shared::beside(pool);
    for id in people::joined(pool).await? {
        let place = people::folder(dir, id);
        if !due(&place).await {
            continue;
        }
        let own = shared.tables(&people::schema(id));
        let made = async {
            // Not without the disk, which `dir` shows.
            require_marker(dir).await?;
            prepare(&place).await?;
            make(&own, &store.for_guest(id, own.clone()), &place, keep_days).await
        }
        .await;
        match made {
            Ok(made) => all.add(made),
            Err(err) => failed.push(format!("{id}: {err}")),
        }
    }
    shared.close().await;
    if !failed.is_empty() {
        return refused(format!("Not every drive has a new backup. {}", failed.join(" ")));
    }
    if !all.name.is_empty() {
        remove_old_people(pool, dir, keep_days).await?;
    }
    Ok(all)
}

/// Copies of somebody who was removed go when they get too old.
async fn remove_old_people(pool: &Tables, dir: &Path, keep_days: u32) -> Result<(), BackupError> {
    let known: HashSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM people").fetch_all(pool).await?.into_iter().collect();
    let mut entries = match fs::read_dir(dir.join("people")).await {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    while let Some(entry) = entries.next_entry().await? {
        let Some(id) = entry.file_name().to_str().and_then(|name| Uuid::try_parse(name).ok()) else {
            continue;
        };
        let newest = last_backup(&entry.path()).await;
        let old = newest.is_none_or(|at| Utc::now() - at > chrono::Duration::days(keep_days.into()));
        if old && !known.contains(&id) {
            remove_dir_if_present(&entry.path()).await?;
        }
    }
    Ok(())
}

/// Checks the newest backup of every drive.
pub async fn check_all(pool: impl Into<Tables>, dir: &Path) -> Result<Checked, BackupError> {
    let pool = &pool.into();
    let mut all = check(dir, None).await?;
    for id in people::joined(pool).await? {
        all.add(check(&people::folder(dir, id), None).await?);
    }
    Ok(all)
}

/// The one of somebody's backups that was made together with the admin's of that time, or the last before.
async fn of_that_time(dir: &Path, time: DateTime<Utc>) -> io::Result<Option<String>> {
    // Everybody's are made one after the other.
    let until = time + chrono::Duration::hours(12);
    let all = finished(dir).await?;
    Ok(all.iter().rfind(|(_, manifest)| manifest.created_at <= until).map(|(path, _)| file_name(path)))
}

/// Puts everybody's drive back, all from the same time. The names of backups are only those of the admin's.
pub async fn restore_all(
    pool: impl Into<Tables>,
    store: &BlobStore,
    dir: &Path,
    name: Option<&str>,
) -> Result<Checked, BackupError> {
    let pool = &pool.into();
    let time = pick(dir, name).await?.1.created_at;
    let mut all = restore(pool, store, dir, name).await?;
    let mut lost = Vec::new();
    let shared = Shared::beside(pool);
    for id in people::joined(pool).await? {
        people::create_schema(pool, id).await?;
        let own = shared.tables(&people::schema(id));
        crate::run_migrations(&own).await?;
        let place = people::folder(dir, id);
        let then = of_that_time(&place, time).await?;
        match restore(&own, &store.for_guest(id, own.clone()), &place, then.as_deref()).await {
            Ok(found) => all.add(found),
            Err(err) => lost.push(format!("{id}: {err}")),
        }
    }
    shared.close().await;
    if !lost.is_empty() {
        return refused(format!(
            "The admin's drive is back, but not that of everybody else. {}",
            lost.join(" ")
        ));
    }
    Ok(all)
}

/// Makes one backup now, and removes copies older than `keep_days`.
pub async fn make(
    pool: impl Into<Tables>,
    store: &BlobStore,
    dir: &Path,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let pool = &pool.into();
    require_marker(dir).await?;
    // Its own connection, closed at the end, so that the lock always goes with it.
    let mut lock = pool.acquire().await?.detach();
    let free: bool = sqlx::query_scalar("SELECT pg_try_advisory_lock($1)")
        .bind(BACKUP_LOCK_KEY)
        .fetch_one(&mut lock)
        .await?;
    if !free {
        return refused("Another backup is running.");
    }
    let result = make_locked(pool, store, dir, keep_days).await;
    let _ = lock.close().await;
    result
}

async fn make_locked(
    pool: &Tables,
    store: &BlobStore,
    dir: &Path,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let databases = dir.join("databases");
    create_private_dir(&databases).await?;
    remove_unfinished(&databases).await?;
    remove_dir_if_present(&dir.join("blobs/tmp")).await?;
    fs::create_dir_all(dir.join("blobs/tmp")).await?;

    let created_at = Utc::now();
    let name = created_at.format("%Y%m%d-%H%M%S").to_string();
    let unfinished = databases.join(format!("{name}.unfinished"));
    create_private_dir(&unfinished).await?;

    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let migration = newest_migration(&mut tx).await?.unwrap_or_default();
    let database: Uuid = sqlx::query_scalar("SELECT id FROM data_folder").fetch_one(&mut *tx).await?;
    let mut tables = Vec::new();
    for table in table_names(&mut tx).await? {
        if LEFT_OUT.contains(&table.as_str()) {
            continue;
        }
        tables.push(save_table(&mut tx, table, &unfinished).await?);
    }
    let sequences = sequences(&mut tx).await?;
    let blobs = needed_blobs(&mut tx).await?;
    tx.commit().await?;

    // The files after the tables: whatever the tables name is there, as nothing deletes it now.
    let target = dir.join("blobs");
    // What the last backup noted about the pieces that are there already.
    let known = match finished(dir).await?.pop() {
        Some((path, manifest)) => read_list(&path, &manifest).await?,
        None => Vec::new(),
    };
    let outcomes: Vec<(Piece, bool)> = futures_util::stream::iter(0..blobs.len())
        .map(|at| {
            let (target, known, (id, size)) = (&target, &known, blobs[at]);
            async move {
                let (hash, now) = match copy_blob(store, target, id, size).await? {
                    Copied::Missing => return Ok(None),
                    Copied::Now(hash) => (hash, true),
                    Copied::Already => match known.binary_search_by_key(&id, |piece| piece.id) {
                        Ok(at) if known[at].size == size => (known[at].hash, false),
                        // From a backup that did not finish.
                        _ => (short_hash(&fs::read(blob_path(target, id)).await?), false),
                    },
                };
                Ok::<_, BackupError>(Some((Piece { id, size, hash }, now)))
            }
        })
        .buffered(COPIES_AT_ONCE)
        .try_filter_map(|copied| std::future::ready(Ok(copied)))
        .try_collect()
        .await?;
    // So that a power cut does not take the names away again.
    let shards: HashSet<PathBuf> = outcomes
        .iter()
        .filter(|(_, now)| *now)
        .filter_map(|(piece, _)| Some(blob_path(&target, piece.id).parent()?.to_path_buf()))
        .collect();
    for shard in &shards {
        sync_dir(shard).await?;
    }
    if !shards.is_empty() {
        sync_dir(&target).await?;
    }
    let missing = (blobs.len() - outcomes.len()) as u64;
    let new = outcomes.iter().filter(|(_, now)| *now).map(|(piece, _)| piece.size);
    let (copied, copied_bytes) = new.fold((0, 0), |(count, sum), size| (count + 1, sum + size));
    let blobs: Vec<Piece> = outcomes.into_iter().map(|(piece, _)| piece).collect();

    let list = encode_list(&blobs);
    write_synced(&unfinished.join("blobs.list"), &list).await?;
    let manifest = Manifest {
        format: FORMAT,
        created_at,
        database: Some(database),
        migration,
        tables,
        sequences,
        blobs: blobs.len() as u64,
        blobs_blake3: blake3::hash(&list).to_hex().to_string(),
        missing,
    };
    let json = serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?;
    write_synced(&unfinished.join("backup.json"), &json).await?;
    fs::rename(&unfinished, databases.join(&name)).await?;
    sync_dir(&databases).await?;

    let (removed_copies, removed_blobs) = prune(dir, keep_days, database).await?;
    Ok(Made {
        name,
        blobs: manifest.blobs,
        copied,
        copied_bytes,
        missing: manifest.missing,
        removed_copies,
        removed_blobs,
    })
}

/// Reads a whole backup, the newest or the one with this name, and compares it with its own notes.
pub async fn check(dir: &Path, name: Option<&str>) -> Result<Checked, BackupError> {
    check_with(dir, name, None).await
}

/// A piece that is damaged in the backup is no loss if `also` has it.
async fn check_with(dir: &Path, name: Option<&str>, also: Option<&BlobStore>) -> Result<Checked, BackupError> {
    let (path, manifest) = pick(dir, name).await?;
    let mut found = Checked {
        name: file_name(&path),
        missing: manifest.missing,
        blobs: manifest.blobs,
        ..Checked::default()
    };
    for table in &manifest.tables {
        let hash = hash_file(&path.join(format!("{}.copy", table.name))).await?;
        if hash != table.blake3 {
            return refused(format!("The copy of the table {} is damaged.", table.name));
        }
        found.rows += table.rows;
    }
    let blobs = dir.join("blobs");
    found.damaged = futures_util::stream::iter(read_list(&path, &manifest).await?)
        .map(|piece| {
            let copy = blob_path(&blobs, piece.id);
            async move {
                let hash = match fs::read(&copy).await {
                    Ok(data) => short_hash(&data),
                    Err(err) => {
                        if err.kind() != io::ErrorKind::NotFound {
                            tracing::error!(error = %err, "a file piece in the backup cannot be read");
                        }
                        return !is_whole(also, &piece).await;
                    }
                };
                if hash == piece.hash {
                    return false;
                }
                // Out of the way, so that the next backup copies the piece again.
                let _ = fs::rename(&copy, copy.with_extension("damaged")).await;
                !is_whole(also, &piece).await
            }
        })
        .buffer_unordered(COPIES_AT_ONCE)
        .filter(|damaged| std::future::ready(*damaged))
        .count()
        .await as u64;
    Ok(found)
}

/// Puts a backup back into an empty database and an empty or partly filled data folder or S3 storage. Refuses a
/// database that holds anything.
pub async fn restore(
    pool: impl Into<Tables>,
    store: &BlobStore,
    dir: &Path,
    name: Option<&str>,
) -> Result<Checked, BackupError> {
    let pool = &pool.into();
    let (path, manifest) = pick(dir, name).await?;
    let migrator = crate::migrator();
    let newest = migrator.iter().map(|m| m.version).max().unwrap_or_default();
    if manifest.migration > newest || !migrator.version_exists(manifest.migration) {
        return refused("This backup is from a newer server. Update this one first.");
    }
    // Everything is read before anything is changed.
    let found = check_with(dir, Some(&file_name(&path)), Some(store)).await?;
    if found.damaged > 0 {
        return refused(format!(
            "{} file pieces of this backup are missing or damaged. Try an earlier one.",
            found.damaged
        ));
    }
    let mut conn = pool.acquire().await?;
    require_empty(&mut conn).await?;

    store.init().await?;
    // A backup keeps its pieces as a drive in a folder does.
    let source = &BlobStore::new(dir, u64::MAX);
    let lost = futures_util::stream::iter(read_list(&path, &manifest).await?)
        .map(|piece| put_back(source, store, piece))
        .buffer_unordered(COPIES_AT_ONCE)
        .try_filter(|done| std::future::ready(!done))
        .try_fold(0u64, |sum, _| std::future::ready(Ok(sum + 1)))
        .await?;
    if lost > 0 {
        return refused(format!("{lost} file pieces disappeared from the backup."));
    }
    let in_s3 = match store.s3() {
        Some(_) => Some(InS3::note(&mut conn).await?),
        None => None,
    };

    // The tables as they were then, their rows, and then the changes that came later.
    let mut tx = conn.begin().await?;
    require_empty(&mut tx).await?;
    let schema: String =
        sqlx::query_scalar("SELECT current_schema()::text").fetch_one(&mut *tx).await?;
    let schema = quote(&schema);
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE; CREATE SCHEMA {schema}")))
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    drop(conn);
    migrator.run_direct(Some(manifest.migration), &mut *pool.acquire().await?, false).await?;
    let mut tx = pool.begin().await?;
    for table in &manifest.tables {
        load_table(&mut tx, table, &path).await?;
    }
    for sequence in &manifest.sequences {
        sqlx::query("SELECT setval(to_regclass($1), $2, $3)")
            .bind(quote(&sequence.name))
            .bind(sequence.last_value)
            .bind(sequence.is_called)
            .execute(&mut *tx)
            .await?;
    }
    tx.commit().await?;
    migrator.run_direct(None, &mut *pool.acquire().await?, false).await?;
    sqlx::query("UPDATE server_history SET id = gen_random_uuid()").execute(pool).await?;
    match in_s3 {
        Some(noted) => noted.write(pool).await?,
        None => data_folder::claim(&mut *pool.acquire().await?, store.dir()).await.map_err(io::Error::other)?,
    }
    Ok(found)
}

/// Stores a piece of a backup again, unless it is there and whole. False if the backup does not have it.
async fn put_back(source: &BlobStore, store: &BlobStore, piece: Piece) -> Result<bool, BackupError> {
    if is_whole(Some(store), &piece).await {
        return Ok(true);
    }
    let Some(pieces) = store.s3() else {
        let there = blob_path(store.dir(), piece.id);
        if file_size(&there).await? == Some(piece.size) {
            // Damaged here, and whole in the backup.
            fs::remove_file(there).await?;
        }
        return Ok(copy_blob(source, store.dir(), piece.id, piece.size).await? != Copied::Missing);
    };
    let Some(data) = source.read(piece.id, piece.size).await? else { return Ok(false) };
    pieces.set(piece.id, pieces.store(data).await?).await?;
    Ok(true)
}

/// What the tables say about S3 storage, to be kept while they are made anew.
struct InS3 {
    /// Of the whole server, if this is about the admin's drive.
    server: Option<(Uuid, Vec<Uuid>)>,
    pieces: Vec<(Uuid, Uuid, i64)>,
}

impl InS3 {
    async fn note(conn: &mut PgConnection) -> Result<Self, sqlx::Error> {
        let whole_server: bool =
            sqlx::query_scalar("SELECT current_schema() = 'public'").fetch_one(&mut *conn).await?;
        let server = if whole_server {
            let id = sqlx::query_scalar("SELECT id FROM public.piece_store").fetch_one(&mut *conn).await?;
            let left = sqlx::query_scalar("SELECT object FROM public.leftover_objects").fetch_all(&mut *conn).await?;
            Some((id, left))
        } else {
            None
        };
        let pieces =
            sqlx::query_as("SELECT blob_id, object, size_bytes FROM pieces").fetch_all(conn).await?;
        Ok(Self { server, pieces })
    }

    async fn write(self, pool: &Tables) -> Result<(), sqlx::Error> {
        let mut tx = pool.begin().await?;
        if let Some((id, left)) = self.server {
            sqlx::query("UPDATE public.piece_store SET kind = $1, id = $2")
                .bind(S3)
                .bind(id)
                .execute(&mut *tx)
                .await?;
            sqlx::query("INSERT INTO public.leftover_objects (object) SELECT UNNEST($1::uuid[])")
                .bind(left)
                .execute(&mut *tx)
                .await?;
        }
        let (mut ids, mut objects, mut sizes) = (Vec::new(), Vec::new(), Vec::new());
        for (id, object, size) in self.pieces {
            ids.push(id);
            objects.push(object);
            sizes.push(size);
        }
        sqlx::query(
            "INSERT INTO pieces (blob_id, object, size_bytes)
             SELECT * FROM UNNEST($1::uuid[], $2::uuid[], $3::int8[])",
        )
        .bind(ids)
        .bind(objects)
        .bind(sizes)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }
}

async fn save_table(
    conn: &mut PgConnection,
    name: String,
    folder: &Path,
) -> Result<Table, BackupError> {
    let columns: Vec<String> = sqlx::query_scalar(
        "SELECT attname::text FROM pg_attribute
         WHERE attrelid = to_regclass($1) AND attnum > 0 AND NOT attisdropped AND attgenerated = ''
         ORDER BY attnum",
    )
    .bind(quote(&name))
    .fetch_all(&mut *conn)
    .await?;
    let statement = format!("COPY {} ({}) TO STDOUT", quote(&name), quote_all(&columns));
    let mut file = fs::File::create(folder.join(format!("{name}.copy"))).await?;
    let mut hash = blake3::Hasher::new();
    let mut rows = 0;
    let mut data = conn.copy_out_raw(&statement).await?;
    while let Some(part) = data.try_next().await? {
        // In this format a line break inside a value is written as \n.
        rows += part.iter().filter(|byte| **byte == b'\n').count() as u64;
        hash.update(&part);
        file.write_all(&part).await?;
    }
    file.flush().await?;
    file.sync_all().await?;
    Ok(Table { name, columns, rows, blake3: hash.finalize().to_hex().to_string() })
}

async fn load_table(
    conn: &mut PgConnection,
    table: &Table,
    folder: &Path,
) -> Result<(), BackupError> {
    // Some migrations put in rows of their own, which are in the copy too.
    sqlx::raw_sql(sqlx::AssertSqlSafe(format!("DELETE FROM {}", quote(&table.name))))
        .execute(&mut *conn)
        .await?;
    let statement =
        format!("COPY {} ({}) FROM STDIN", quote(&table.name), quote_all(&table.columns));
    let mut file = fs::File::open(folder.join(format!("{}.copy", table.name))).await?;
    let mut copy = conn.copy_in_raw(&statement).await?;
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = match file.read(&mut buffer).await {
            Ok(read) => read,
            Err(err) => {
                copy.abort("the backup could not be read").await?;
                return Err(err.into());
            }
        };
        if read == 0 {
            break;
        }
        copy.send(&buffer[..read]).await?;
    }
    let rows = copy.finish().await?;
    if rows != table.rows {
        return refused(format!("The table {} has {rows} rows instead of {}.", table.name, table.rows));
    }
    Ok(())
}

/// All tables, each after those it refers to.
async fn table_names(conn: &mut PgConnection) -> Result<Vec<String>, BackupError> {
    let mut left: Vec<String> = sqlx::query_scalar(
        "SELECT relname::text FROM pg_class
         WHERE relkind = 'r' AND relnamespace = to_regnamespace(current_schema()::text)
           AND relname <> '_sqlx_migrations' ORDER BY relname",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut needs: HashMap<String, HashSet<String>> = HashMap::new();
    for row in sqlx::query(
        "SELECT a.relname::text, b.relname::text FROM pg_constraint c
         JOIN pg_class a ON a.oid = c.conrelid JOIN pg_class b ON b.oid = c.confrelid
         WHERE c.contype = 'f' AND a.oid <> b.oid AND a.relnamespace = to_regnamespace(current_schema()::text)",
    )
    .fetch_all(conn)
    .await?
    {
        needs.entry(row.get(0)).or_default().insert(row.get(1));
    }
    let mut ordered: Vec<String> = Vec::new();
    while !left.is_empty() {
        let ready = |table: &String| {
            needs.get(table).is_none_or(|others| others.iter().all(|other| ordered.contains(other)))
        };
        let (mut next, later): (Vec<_>, Vec<_>) = left.into_iter().partition(ready);
        if next.is_empty() {
            return refused("The tables refer to each other in a circle.");
        }
        ordered.append(&mut next);
        left = later;
    }
    Ok(ordered)
}

async fn sequences(conn: &mut PgConnection) -> Result<Vec<Sequence>, BackupError> {
    let names: Vec<String> = sqlx::query_scalar(
        "SELECT relname::text FROM pg_class
         WHERE relkind = 'S' AND relnamespace = to_regnamespace(current_schema()::text) ORDER BY relname",
    )
    .fetch_all(&mut *conn)
    .await?;
    let mut found = Vec::new();
    for name in names {
        let statement = format!("SELECT last_value, is_called FROM {}", quote(&name));
        let row = sqlx::query(sqlx::AssertSqlSafe(statement)).fetch_one(&mut *conn).await?;
        found.push(Sequence { name, last_value: row.get(0), is_called: row.get(1) });
    }
    Ok(found)
}

/// Every piece that something in the database needs, sorted by id.
async fn needed_blobs(conn: &mut PgConnection) -> Result<Vec<(Uuid, u64)>, BackupError> {
    let mut rows = sqlx::query(
        "SELECT blob_id, max(size_bytes)::bigint FROM (
             SELECT blob_id, size_bytes::bigint FROM file_chunks
             UNION ALL SELECT blob_id, size_bytes::bigint FROM node_version_chunks
             UNION ALL SELECT blob_id, size_bytes::bigint FROM share_blobs
                 WHERE blob_id IN (SELECT blob_id FROM kept_share_blobs)
             UNION ALL SELECT blob_id, size_bytes::bigint FROM file_request_upload_chunks
             UNION ALL SELECT blob_id, size_bytes FROM photo_search_packs
         ) AS needed GROUP BY blob_id",
    )
    .fetch(conn);
    let mut blobs = Vec::new();
    while let Some(row) = rows.try_next().await? {
        blobs.push((row.get(0), row.get::<i64, _>(1).unsigned_abs()));
    }
    blobs.sort_unstable();
    Ok(blobs)
}

pub(crate) async fn newest_migration(conn: &mut PgConnection) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar("SELECT max(version) FROM _sqlx_migrations").fetch_one(conn).await
}

/// A database with an account, a file or a vault in it is never overwritten.
async fn require_empty(conn: &mut PgConnection) -> Result<(), BackupError> {
    match used_table(conn).await? {
        Some(table) => refused(format!(
            "The database is not empty: {table} has rows. A backup is only put back into a new, \
             empty server, so that nothing is overwritten."
        )),
        None => Ok(()),
    }
}

/// Whether anybody uses this server.
pub async fn in_use(conn: &mut PgConnection) -> Result<bool, BackupError> {
    Ok(used_table(conn).await?.is_some())
}

/// A table with rows that say that somebody uses this server.
async fn used_table(conn: &mut PgConnection) -> Result<Option<String>, BackupError> {
    for table in table_names(conn).await? {
        if NEVER_EMPTY.contains(&table.as_str()) {
            continue;
        }
        let statement = format!("SELECT EXISTS (SELECT 1 FROM {})", quote(&table));
        if sqlx::query_scalar(sqlx::AssertSqlSafe(statement)).fetch_one(&mut *conn).await? {
            return Ok(Some(table));
        }
    }
    Ok(None)
}

/// Whether the piece is in `store` as it was when the backup was made.
async fn is_whole(store: Option<&BlobStore>, piece: &Piece) -> bool {
    let Some(store) = store else { return false };
    let there = store.read(piece.id, piece.size).await;
    there.is_ok_and(|data| data.is_some_and(|data| short_hash(&data) == piece.hash))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Copied {
    Now([u8; 16]),
    Already,
    Missing,
}

/// Copies a piece, unless it is there. It only gets its name once it is complete and saved.
async fn copy_blob(source: &BlobStore, target: &Path, id: Uuid, size: u64) -> Result<Copied, BackupError> {
    let to = blob_path(target, id);
    if file_size(&to).await? == Some(size) {
        return Ok(Copied::Already);
    }
    let Some(data) = source.read(id, size).await? else { return Ok(Copied::Missing) };
    let staged = target.join("tmp").join(format!("{}.tmp", id.simple()));
    write_synced(&staged, &data).await?;
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder).await?;
    }
    fs::rename(&staged, &to).await?;
    Ok(Copied::Now(short_hash(&data)))
}

fn short_hash(data: &[u8]) -> [u8; 16] {
    *blake3::hash(data).as_bytes().first_chunk().expect("a hash is longer")
}

fn blob_path(blobs: &Path, id: Uuid) -> PathBuf {
    let hex = id.simple().to_string();
    blobs.join(&hex[..2]).join(hex)
}

fn encode_list(blobs: &[Piece]) -> Vec<u8> {
    let mut list = Vec::with_capacity(blobs.len() * ENTRY);
    for piece in blobs {
        list.extend_from_slice(piece.id.as_bytes());
        list.extend_from_slice(&piece.size.to_le_bytes());
        list.extend_from_slice(&piece.hash);
    }
    list
}

/// Sorted by id.
async fn read_list(folder: &Path, manifest: &Manifest) -> Result<Vec<Piece>, BackupError> {
    let list = fs::read(folder.join("blobs.list")).await?;
    if blake3::hash(&list).to_hex().as_str() != manifest.blobs_blake3 {
        return refused("The backup's list of file pieces is damaged.");
    }
    Ok(list
        .as_chunks::<ENTRY>()
        .0
        .iter()
        .map(|entry| {
            let (id, rest) = entry.split_first_chunk().expect("long enough");
            let (size, hash) = rest.split_first_chunk().expect("long enough");
            Piece {
                id: Uuid::from_bytes(*id),
                size: u64::from_le_bytes(*size),
                hash: *hash.first_chunk().expect("long enough"),
            }
        })
        .collect())
}

/// The finished backups, oldest first.
async fn finished(dir: &Path) -> io::Result<Vec<(PathBuf, Manifest)>> {
    let mut found = Vec::new();
    let mut entries = match fs::read_dir(dir.join("databases")).await {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(err) => return Err(err),
    };
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().is_some() {
            continue;
        }
        let Ok(json) = fs::read(entry.path().join("backup.json")).await else { continue };
        if let Ok(manifest) = serde_json::from_slice::<Manifest>(&json)
            && manifest.format == FORMAT
        {
            found.push((entry.path(), manifest));
        }
    }
    found.sort_by_key(|(_, manifest)| manifest.created_at);
    Ok(found)
}

async fn pick(dir: &Path, name: Option<&str>) -> Result<(PathBuf, Manifest), BackupError> {
    require_marker(dir).await?;
    let mut all = finished(dir).await?;
    let found = match name {
        Some(name) => all.into_iter().find(|(path, _)| file_name(path) == name),
        None => all.pop(),
    };
    found.ok_or_else(|| BackupError::Refused(format!("There is no such backup in {}.", dir.display())))
}

/// Removes copies older than `keep_days`, and then the pieces that no copy needs any more. Those of another
/// `database` stay: they may be all that is left of it.
async fn prune(dir: &Path, keep_days: u32, database: Uuid) -> Result<(u64, u64), BackupError> {
    let all = finished(dir).await?;
    let oldest = Utc::now() - chrono::Duration::days(keep_days.into());
    let own = |manifest: &Manifest| manifest.database.is_none_or(|of| of == database);
    let may_go = all.iter().filter(|(_, m)| own(m)).count().saturating_sub(ALWAYS_KEEP);
    let going: HashSet<PathBuf> = all
        .iter()
        .filter(|(_, m)| own(m))
        .take(may_go)
        .take_while(|(_, m)| m.created_at < oldest)
        .map(|(path, _)| path.clone())
        .collect();
    let old = going.len();
    let all: Vec<_> = all.into_iter().filter(|(path, _)| !going.contains(path)).collect();
    for path in going {
        // Renamed first, so that a half removed copy does not look finished.
        let going = path.with_extension("unfinished");
        fs::rename(&path, &going).await?;
        fs::remove_dir_all(going).await?;
    }
    if old == 0 {
        return Ok((0, 0));
    }
    // A folder without readable notes may still need pieces, so then nothing is removed.
    let mut folders = 0;
    let mut entries = fs::read_dir(dir.join("databases")).await?;
    while entries.next_entry().await?.is_some() {
        folders += 1;
    }
    if folders != all.len() {
        tracing::warn!("not removing old file pieces: a folder in the backup is not readable");
        return Ok((old as u64, 0));
    }
    let mut needed = HashSet::new();
    for (path, manifest) in &all {
        needed.extend(read_list(path, manifest).await?.into_iter().map(|piece| piece.id));
    }
    let mut removed = 0;
    let mut shards = fs::read_dir(dir.join("blobs")).await?;
    while let Some(shard) = shards.next_entry().await? {
        if shard.file_name() == "tmp" || !shard.file_type().await?.is_dir() {
            continue;
        }
        let mut blobs = fs::read_dir(shard.path()).await?;
        while let Some(blob) = blobs.next_entry().await? {
            let id = blob.file_name().to_str().and_then(|name| Uuid::try_parse(name).ok());
            if id.is_some_and(|id| !needed.contains(&id)) {
                fs::remove_file(blob.path()).await?;
                removed += 1;
            }
        }
    }
    Ok((old as u64, removed))
}

async fn remove_unfinished(databases: &Path) -> io::Result<()> {
    let mut entries = fs::read_dir(databases).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().is_some_and(|ext| ext == "unfinished") {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}

async fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path).await {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Only for the server's own user: the tables hold account details.
async fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Shared folders of other systems may not know this.
        let _ = fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await;
    }
    Ok(())
}

async fn write_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path).await?;
    file.write_all(data).await?;
    file.flush().await?;
    file.sync_all().await
}

async fn sync_dir(path: &Path) -> io::Result<()> {
    // Windows cannot open a folder this way.
    if cfg!(unix) {
        fs::File::open(path).await?.sync_all().await?;
    }
    Ok(())
}

async fn file_size(path: &Path) -> io::Result<Option<u64>> {
    match fs::metadata(path).await {
        Ok(meta) => Ok(Some(meta.len())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}

async fn hash_file(path: &Path) -> io::Result<String> {
    let mut file = fs::File::open(path).await?;
    let mut hash = blake3::Hasher::new();
    let mut buffer = vec![0; 256 * 1024];
    loop {
        let read = file.read(&mut buffer).await?;
        if read == 0 {
            return Ok(hash.finalize().to_hex().to_string());
        }
        hash.update(&buffer[..read]);
    }
}

fn file_name(path: &Path) -> String {
    path.file_name().unwrap_or_default().to_string_lossy().into_owned()
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote_all(names: &[String]) -> String {
    names.iter().map(|name| quote(name)).collect::<Vec<_>>().join(", ")
}
