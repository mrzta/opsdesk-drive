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
//! The drive of everybody else has a place for backups of its own, `<BACKUP_DIR>/people/<id>/`. In a bucket
//! the names are the same, see [`Place`].
//!
//! Everything people store is encrypted before it reaches the server, and stays so here. Sign-ins
//! are left out: a device that was signed out must not come back with an old copy.

use std::{
    collections::{HashMap, HashSet},
    io,
    path::Path,
    time::{Duration, Instant},
};

use chrono::{DateTime, Utc};
use futures_util::{StreamExt, TryStreamExt};
use serde::{Deserialize, Serialize};
use sqlx::{Connection, PgConnection, Row};
use thiserror::Error;
use tokio::{fs, io::AsyncReadExt, io::AsyncWriteExt, sync::watch, task::JoinHandle};
use uuid::Uuid;

pub use crate::backup_place::Place;
use crate::{
    backup_place::{remove_dir_if_present, short_hash, write_piece, Copied},
    copies::Duty,
    data_folder, events, health, people,
    s3::S3Error,
    storage::{BlobStore, StorageError, ADMIN, S3},
    warnings::{self, Problem},
    tables::{Shared, Tables},
};

/// Held during a backup. Unused blobs are not deleted meanwhile, as the copy may still need them.
pub const BACKUP_LOCK_KEY: i64 = 0x6f70_7364_626b;
/// What PostgreSQL calls it when somebody waited too long.
const LOCK_TIMEOUT: &str = "55P03";
/// The file that marks a folder as the place for backups.
pub const MARKER: &str = "opsdesk-backup.txt";
pub(crate) const MARKER_TEXT: &str = "OpsDesk Drive keeps its backups here. Without this file it makes none, \
because the disk is then probably not connected.\n";
/// Newest copies that are kept whatever their age.
const ALWAYS_KEEP: usize = 3;
/// Tables that hold sign-ins, which a backup must not bring back, and what the devices make again.
///
/// Nor what the server finds out again by itself, such as how much each drive holds, or where in S3 storage
/// the pieces are, which are stored anew when a backup is put back.
///
/// Nor invitations to shared folders: one that was used or taken back must not work again.
const LEFT_OUT: [&str; 15] = [
    "device_links",
    "folder_invites",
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
pub(crate) const FORMAT: u32 = 1;
/// One line of `blobs.list`: the id, the size and the start of the hash.
const ENTRY: usize = 40;
/// Have rows in every server that has been started.
const NEVER_EMPTY: [&str; 14] = [
    "device_links",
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
/// Of the tables of the whole server, those that say who is in a shared folder and seal its key for them, and the
/// column with its id. Its own backup has these rows from the same moment as its keys: after another one they may not
/// fit, and then nobody could open the folder any more. Its own tables of these names are empty.
const ABOUT_FOLDERS: [(&str, &str); 2] = [("people", "id"), ("folder_members", "folder")];
/// A backup of one drive: its name, and when it was made.
type Backup = (String, DateTime<Utc>);
/// Backups of all drives that were made one after the other belong together.
const TOGETHER: chrono::Duration = chrono::Duration::hours(12);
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
    S3(#[from] S3Error),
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
pub(crate) struct Table {
    pub(crate) name: String,
    columns: Vec<String>,
    rows: u64,
    pub(crate) blake3: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Sequence {
    name: String,
    last_value: i64,
    is_called: bool,
}

/// `backup.json`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Manifest {
    pub(crate) format: u32,
    pub(crate) created_at: DateTime<Utc>,
    /// The database that it is of. Not in those of older servers.
    #[serde(default)]
    database: Option<Uuid>,
    /// The newest migration the tables had.
    migration: i64,
    /// In an order in which each table only needs those before it.
    pub(crate) tables: Vec<Table>,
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

/// Makes `place` ready for backups. Done by a person, once, with the right disk connected.
pub async fn prepare(place: impl Into<Place>) -> Result<(), BackupError> {
    place.into().prepare().await
}

/// When the newest finished backup was made.
pub async fn last_backup(place: impl Into<Place>) -> Option<DateTime<Utc>> {
    let newest = place.into().finished_lately().await.ok()?.pop()?;
    Some(newest.1.created_at)
}

/// When each of the finished backups of the admin's drive was made, the oldest first.
pub(crate) async fn times(place: &Place) -> Vec<DateTime<Utc>> {
    place.finished_lately().await.unwrap_or_default().into_iter().map(|(_, manifest)| manifest.created_at).collect()
}

/// When the oldest of everybody's newest backups was made. None while somebody has none, although they have
/// been here for a while.
pub(crate) async fn last_backup_of_everybody(main: &Tables, place: &Place) -> Option<DateTime<Utc>> {
    let mut oldest = last_backup(place).await?;
    let new = Utc::now() - FIRST_BACKUP_WITHIN;
    let joined: Vec<(Uuid, DateTime<Utc>)> = sqlx::query_as(
        "SELECT id, joined_at FROM people WHERE joined_at IS NOT NULL AND removed_at IS NULL",
    )
    .fetch_all(main)
    .await
    .inspect_err(|err| tracing::error!(error = %err, "could not tell who needs a backup"))
    .ok()?;
    for (id, joined_at) in joined {
        match last_backup(&place.of_person(id)).await {
            Some(made) => oldest = oldest.min(made),
            None if joined_at > new => {}
            None => return None,
        }
    }
    Some(oldest)
}

/// When the newest one was made, if that is less than `time` ago.
async fn made_within(place: &Place, time: Duration) -> Result<Option<DateTime<Utc>>, BackupError> {
    // One with a date in the future, from a clock that was wrong, says nothing.
    let mut made = place.finished().await?.into_iter().map(|(_, manifest)| manifest.created_at);
    Ok(made.rfind(|at| (Utc::now() - *at).to_std().is_ok_and(|age| age < time)))
}

/// Makes a backup whenever the last one is older than `every`. Tries again soon after a failure. Of
/// several copies of the server, only the one on duty does.
pub fn spawn_backup_worker(
    pool: Tables,
    store: BlobStore,
    place: Place,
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
                result = make_due(&pool, &store, &place, keep_days, Some(every)) => result,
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
    place: impl Into<Place>,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let pool = &pool.into();
    make_due(pool, store, &place.into(), keep_days, None).await
}

/// Only if the last round is older than the time `unless`, or somebody was left out of it. Somebody's trouble does not
/// keep the others from getting theirs. The name is empty if nobody needed one.
///
/// A round begins with the admin's drive, which says who is in which shared folder, goes on with those folders, and
/// ends with the people. So everybody's own keys are from after all that is sealed with them: they still open what
/// they had sealed before they were replaced, but not the other way round.
async fn make_due(
    pool: &Tables,
    store: &BlobStore,
    place: &Place,
    keep_days: u32,
    unless: Option<Duration>,
) -> Result<Made, BackupError> {
    let mut all = Made::default();
    let mut failed = Vec::new();
    if !in_use(&mut *pool.acquire().await?).await? {
        // A backup of nothing would be the newest one, and take the place of an old one that is good.
        if unless.is_none() {
            return refused("Nobody uses this server yet, so there is nothing to back up.");
        }
        return Ok(all);
    }
    let lately = match unless {
        Some(time) => made_within(place, time).await?,
        None => None,
    };
    // Whoever has none since then is next, and the people also if a folder just got one that had been left out.
    let (mut since, mut folders_at) = (lately.unwrap_or_else(Utc::now), None);
    if lately.is_none() {
        match make(pool, store, place, keep_days).await {
            Ok(made) => all.add(made),
            Err(err) => {
                failed.push(format!("the admin's: {err}"));
                // The others may still have a good one from a try before this.
                since = Utc::now() - chrono::Duration::from_std(unless.unwrap_or_default()).unwrap_or_default();
            }
        }
    }
    let shared = Shared::beside(pool);
    let mut asked = HashSet::new();
    loop {
        // Once more at the end: a folder that was made meanwhile may have what has just left somebody's own drive.
        let drives: Vec<(Uuid, bool, DateTime<Utc>)> = sqlx::query_as(
            r#"
            SELECT id, owner IS NOT NULL, joined_at FROM people
            WHERE joined_at IS NOT NULL AND removed_at IS NULL ORDER BY owner IS NULL, joined_at
            "#,
        )
        .fetch_all(pool)
        .await?;
        let drives: Vec<_> = drives.into_iter().filter(|(id, ..)| asked.insert(*id)).collect();
        if drives.is_empty() {
            break;
        }
        for (id, is_folder, joined_at) in drives {
            // Their first turn is the next round.
            if lately.is_some_and(|round| joined_at > round) {
                continue;
            }
            let theirs = place.of_person(id);
            let own = shared.tables(&people::schema(id));
            let since = if is_folder { since } else { folders_at.unwrap_or(since) };
            let made = async {
                let last = theirs.finished().await?.pop();
                if unless.is_some() && last.is_some_and(|(_, last)| last.created_at >= since) {
                    return Ok(None);
                }
                // Not without the disk, which `place` shows.
                place.require_ready().await?;
                theirs.prepare().await?;
                make(&own, &store.for_guest(id, own.clone()), &theirs, keep_days).await.map(Some)
            }
            .await;
            match made {
                Ok(None) => {}
                Ok(Some(made)) => {
                    all.add(made);
                    if is_folder {
                        folders_at = Some(Utc::now());
                    }
                }
                Err(err) => failed.push(format!("{id}: {err}")),
            }
        }
    }
    shared.close().await;
    if !failed.is_empty() {
        return refused(format!("Not every drive has a new backup. {}", failed.join(" ")));
    }
    if !all.name.is_empty() {
        remove_old_people(pool, place, keep_days).await?;
    }
    Ok(all)
}

/// Copies of somebody who was removed go when they get too old.
async fn remove_old_people(pool: &Tables, place: &Place, keep_days: u32) -> Result<(), BackupError> {
    let known: HashSet<Uuid> =
        sqlx::query_scalar("SELECT id FROM people").fetch_all(pool).await?.into_iter().collect();
    for id in place.people().await?.difference(&known) {
        let theirs = place.of_person(*id);
        let newest = theirs.finished().await?.pop();
        let oldest = Utc::now() - chrono::Duration::days(keep_days.into());
        if newest.is_none_or(|(_, manifest)| manifest.created_at < oldest) {
            theirs.remove_all().await?;
        }
    }
    Ok(())
}

/// Checks the newest backup of every drive.
pub async fn check_all(pool: impl Into<Tables>, place: impl Into<Place>) -> Result<Checked, BackupError> {
    let (pool, place) = (&pool.into(), &place.into());
    let mut all = check(place, None).await?;
    for id in people::joined(pool).await? {
        all.add(check(&place.of_person(id), None).await?);
    }
    Ok(all)
}

/// The one of somebody's backups that was made together with the admin's of that time, or the last before, or the
/// newest if there is no such one.
async fn of_that_time(place: &Place, time: DateTime<Utc>) -> Result<Option<Backup>, BackupError> {
    let mut all: Vec<Backup> =
        place.finished().await?.into_iter().map(|(name, manifest)| (name, manifest.created_at)).collect();
    let then = all.iter().rposition(|(_, made)| *made <= time + TOGETHER).or(all.len().checked_sub(1));
    Ok(then.map(|at| all.swap_remove(at)))
}

/// Shared folders that were finished since the admin's backup of that `time`, which does not know them, with the backup
/// to take. What is in them may have been in somebody's own drive before, and be gone from there.
async fn made_since(
    pool: &Tables,
    place: &Place,
    time: DateTime<Utc>,
    newest: bool,
) -> Result<Vec<(Uuid, Option<Backup>)>, BackupError> {
    let known = "SELECT id FROM people WHERE owner IS NULL OR joined_at IS NOT NULL OR removed_at IS NOT NULL";
    let known: HashSet<Uuid> = sqlx::query_scalar(known).fetch_all(pool).await?.into_iter().collect();
    let mut found = Vec::new();
    for id in place.people().await?.difference(&known) {
        let all = place.of_person(*id).finished().await?;
        // One that is older was deleted before.
        if all.first().is_none_or(|(_, first)| first.created_at <= time) {
            continue;
        }
        let of_folder = |manifest: &Manifest| manifest.tables.iter().any(|table| table.name == "people" && table.rows > 0);
        let in_time = |manifest: &Manifest| newest || manifest.created_at <= time + TOGETHER;
        let then = all.into_iter().rfind(|(_, manifest)| of_folder(manifest) && in_time(manifest));
        found.extend(then.map(|(name, manifest)| (*id, Some((name, manifest.created_at)))));
    }
    Ok(found)
}

/// Makes the tables of the whole server fit a shared folder that was just put back, with the rows that its own backup
/// brought along. `is_newer` says whether that is from after the admin's, as it usually is. Does nothing for the drive
/// of a person, nor after a backup that has none of these rows.
async fn fit_members(main: &Tables, folder: Uuid, is_newer: bool) -> Result<(), sqlx::Error> {
    let own = people::schema(folder);
    let mut tx = main.begin().await?;
    // The owner's sealed key is another one whenever the folder got a new key, and never otherwise. The number of the
    // key can be the same again after an earlier restore.
    let same_key: Option<Option<bool>> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        r#"
        SELECT now.sealed_key = mine.sealed_key
        FROM {own}.folder_members mine LEFT JOIN (
            SELECT m.folder, m.sealed_key FROM public.folder_members m
            JOIN public.people p ON p.id = m.folder WHERE m.role = 'owner' AND p.joined_at IS NOT NULL
        ) now ON now.folder = mine.folder
        WHERE mine.role = 'owner'
        "#
    )))
    .fetch_optional(&mut *tx)
    .await?;
    let Some(same_key) = same_key else { return Ok(()) };
    let mut steps = String::new();
    // Otherwise the admin's rows are newer, and fit as they are.
    if is_newer || same_key != Some(true) {
        steps += &if is_newer {
            // What each shares with the owner never changes, only what it is sealed with. The earlier one opens with
            // everybody's keys, also if they were replaced in between.
            format!(
                "UPDATE {own}.folder_members o SET member_key = m.member_key, owners_copy = m.owners_copy
                     FROM public.folder_members m
                     WHERE m.folder = o.folder AND m.person = o.person AND m.joined_at = o.joined_at;"
            )
        } else {
            // Whoever was taken out since stays out. The owner's app then sees that the folder needs a new key.
            format!(
                "DELETE FROM {own}.folder_members o WHERE NOT EXISTS
                     (SELECT 1 FROM public.folder_members m WHERE m.folder = o.folder AND m.person = o.person);
                 UPDATE {own}.folder_members o SET role = m.role
                     FROM public.folder_members m WHERE m.folder = o.folder AND m.person = o.person;"
            )
        };
        steps += &format!(
            "DELETE FROM {own}.folder_members WHERE person <> '{ADMIN}' AND person NOT IN (SELECT id FROM public.people);
             DELETE FROM public.people WHERE id = '{folder}';
             INSERT INTO public.people SELECT * FROM {own}.people;
             INSERT INTO public.folder_members SELECT * FROM {own}.folder_members;
             -- If its owner came to the server only after the admin's backup, it belongs to nobody, and goes.
             UPDATE public.people SET removed_at = NOW()
                 WHERE id = '{folder}' AND owner <> '{ADMIN}' AND owner NOT IN (SELECT id FROM public.people);"
        );
    }
    steps += &format!("DELETE FROM {own}.folder_members; DELETE FROM {own}.people;");
    sqlx::raw_sql(sqlx::AssertSqlSafe(steps)).execute(&mut *tx).await?;
    tx.commit().await
}

/// Puts everybody's drive back, all from the same time. The names of backups are only those of the admin's.
pub async fn restore_all(
    pool: impl Into<Tables>,
    store: &BlobStore,
    place: impl Into<Place>,
    name: Option<&str>,
) -> Result<Checked, BackupError> {
    let (pool, place) = (&pool.into(), &place.into());
    let time = pick(place, name).await?.1.created_at;
    let mut all = restore(pool, store, place, name).await?;
    let mut lost = Vec::new();
    let shared = Shared::beside(pool);
    let mut drives = Vec::new();
    for id in people::joined(pool).await? {
        drives.push((id, of_that_time(&place.of_person(id), time).await?));
    }
    drives.extend(made_since(pool, place, time, name.is_none()).await?);
    for (id, then) in drives {
        let (then, is_newer) = then.map_or((None, false), |(name, made)| (Some(name), made >= time));
        people::create_schema(pool, id).await?;
        let own = shared.tables(&people::schema(id));
        crate::run_migrations(&own).await?;
        match restore(&own, &store.for_guest(id, own.clone()), &place.of_person(id), then.as_deref()).await {
            Ok(found) => {
                fit_members(pool, id, is_newer).await?;
                all.add(found);
            }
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
    place: impl Into<Place>,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let (pool, place) = (&pool.into(), &place.into());
    place.require_ready().await?;
    // Its own connection, closed at the end, so that the lock always goes with it.
    let mut lock = pool.acquire().await?.detach();
    // With a little patience: the one before may just be letting go of it, and cleaning up or looking at how the
    // server is doing holds it for a moment too.
    sqlx::query("SET lock_timeout = '30s'").execute(&mut lock).await?;
    match sqlx::query("SELECT pg_advisory_lock($1)").bind(BACKUP_LOCK_KEY).execute(&mut lock).await {
        Err(sqlx::Error::Database(err)) if err.code().as_deref() == Some(LOCK_TIMEOUT) => {
            return refused("Another backup is running.");
        }
        other => other?,
    };
    let result = make_locked(pool, store, place, keep_days).await;
    // At once, and not only when PostgreSQL notices that the connection is gone.
    let _ = sqlx::query("SELECT pg_advisory_unlock($1)").bind(BACKUP_LOCK_KEY).execute(&mut lock).await;
    let _ = lock.close().await;
    result
}

async fn make_locked(
    pool: &Tables,
    store: &BlobStore,
    place: &Place,
    keep_days: u32,
) -> Result<Made, BackupError> {
    let created_at = Utc::now();
    let name = created_at.format("%Y%m%d-%H%M%S").to_string();
    let copy = place.begin(&name, store.data_dir().join("backup-tmp")).await?;

    let mut tx = pool.begin().await?;
    sqlx::query("SET TRANSACTION ISOLATION LEVEL REPEATABLE READ, READ ONLY")
        .execute(&mut *tx)
        .await?;
    let migration = newest_migration(&mut tx).await?.unwrap_or_default();
    let database: Uuid = sqlx::query_scalar("SELECT id FROM data_folder").fetch_one(&mut *tx).await?;
    // If these are the tables of a shared folder.
    let folder: Option<Uuid> = sqlx::query_scalar(
        "SELECT id FROM public.people WHERE owner IS NOT NULL AND current_schema()::text = $1 || REPLACE(id::text, '-', '')",
    )
    .bind(people::SCHEMA)
    .fetch_optional(&mut *tx)
    .await?;
    let mut tables = Vec::new();
    for table in table_names(&mut tx).await? {
        if LEFT_OUT.contains(&table.as_str()) {
            continue;
        }
        let about = ABOUT_FOLDERS.iter().find(|(name, _)| *name == table).map(|(_, column)| *column);
        let table = save_table(&mut tx, table, about.zip(folder), &copy.folder).await?;
        copy.keep(&format!("{}.copy", table.name)).await?;
        tables.push(table);
    }
    let sequences = sequences(&mut tx).await?;
    let blobs = needed_blobs(&mut tx).await?;
    tx.commit().await?;

    // The files after the tables: whatever the tables name is there, as nothing deletes it now.
    // What the last backup noted about the pieces that are there already.
    let known = match place.finished().await?.pop() {
        Some((name, manifest)) => read_list(place, &name, &manifest).await?,
        None => Vec::new(),
    };
    let there = place.pieces().await?;
    let outcomes: Vec<(Piece, bool)> = futures_util::stream::iter(0..blobs.len())
        .map(|at| {
            let (there, known, (id, size)) = (there.as_ref(), &known, blobs[at]);
            async move {
                let (hash, now) = match place.copy_piece(store, there, id, size).await? {
                    Copied::Missing => return Ok(None),
                    Copied::Now(hash) => (hash, true),
                    Copied::Already => match known.binary_search_by_key(&id, |piece| piece.id) {
                        Ok(at) if known[at].size == size => (known[at].hash, false),
                        // From a backup that did not finish.
                        _ => match place.read_piece(id).await? {
                            Some(data) => (short_hash(&data), false),
                            None => return refused("A file piece in the backup cannot be read."),
                        },
                    },
                };
                Ok::<_, BackupError>(Some((Piece { id, size, hash }, now)))
            }
        })
        .buffered(COPIES_AT_ONCE)
        .try_filter_map(|copied| std::future::ready(Ok(copied)))
        .try_collect()
        .await?;
    place.settle(outcomes.iter().filter(|(_, now)| *now).map(|(piece, _)| piece.id)).await?;
    let missing = (blobs.len() - outcomes.len()) as u64;
    let new = outcomes.iter().filter(|(_, now)| *now).map(|(piece, _)| piece.size);
    let (copied, copied_bytes) = new.fold((0, 0), |(count, sum), size| (count + 1, sum + size));
    let blobs: Vec<Piece> = outcomes.into_iter().map(|(piece, _)| piece).collect();

    let list = encode_list(&blobs);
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
    copy.write("blobs.list", list).await?;
    copy.finish(serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?).await?;

    let (removed_copies, removed_blobs) = prune(place, keep_days, database).await?;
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
pub async fn check(place: impl Into<Place>, name: Option<&str>) -> Result<Checked, BackupError> {
    check_with(&place.into(), name, None).await
}

/// A piece that is damaged in the backup is no loss if `also` has it.
async fn check_with(place: &Place, name: Option<&str>, also: Option<&BlobStore>) -> Result<Checked, BackupError> {
    let (name, manifest) = pick(place, name).await?;
    let mut found = Checked {
        missing: manifest.missing,
        blobs: manifest.blobs,
        ..Checked::default()
    };
    for table in &manifest.tables {
        if place.hash_table(&name, &table.name).await? != table.blake3 {
            return refused(format!("The copy of the table {} is damaged.", table.name));
        }
        found.rows += table.rows;
    }
    found.damaged = futures_util::stream::iter(read_list(place, &name, &manifest).await?)
        .map(|piece| async move {
            if let Some(data) = place.read_piece(piece.id).await? {
                if short_hash(&data) == piece.hash {
                    return Ok(0);
                }
                // Out of the way, so that the next backup copies the piece again.
                place.set_aside(piece.id, data).await;
            }
            Ok::<_, BackupError>(u64::from(!is_whole(also, &piece).await))
        })
        .buffer_unordered(COPIES_AT_ONCE)
        .try_fold(0, |sum, damaged| std::future::ready(Ok(sum + damaged)))
        .await?;
    found.name = name;
    Ok(found)
}

/// Puts a backup back into an empty database and an empty or partly filled data folder or S3 storage. Refuses a
/// database that holds anything.
pub async fn restore(
    pool: impl Into<Tables>,
    store: &BlobStore,
    place: impl Into<Place>,
    name: Option<&str>,
) -> Result<Checked, BackupError> {
    let (pool, place) = (&pool.into(), &place.into());
    let (name, manifest) = pick(place, name).await?;
    let migrator = crate::migrator();
    let newest = migrator.iter().map(|m| m.version).max().unwrap_or_default();
    if manifest.migration > newest || !migrator.version_exists(manifest.migration) {
        return refused("This backup is from a newer server. Update this one first.");
    }
    // Everything is read before anything is changed.
    let found = check_with(place, Some(&name), Some(store)).await?;
    if found.damaged > 0 {
        return refused(format!(
            "{} file pieces of this backup are missing or damaged. Try an earlier one.",
            found.damaged
        ));
    }
    let mut conn = pool.acquire().await?;
    require_empty(&mut conn).await?;

    store.init().await?;
    let lost = futures_util::stream::iter(read_list(place, &name, &manifest).await?)
        .map(|piece| put_back(place, store, piece))
        .buffer_unordered(COPIES_AT_ONCE)
        .try_filter(|done| std::future::ready(!done))
        .try_fold(0u64, |sum, _| std::future::ready(Ok(sum + 1)))
        .await?;
    if lost > 0 {
        return refused(format!("{lost} file pieces disappeared from the backup."));
    }
    let scratch = store.data_dir().join("backup-tmp");
    let path = place.tables(&name, &manifest, scratch.clone()).await?;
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
    remove_dir_if_present(&scratch).await?;
    Ok(found)
}

/// Stores a piece of a backup again, unless it is there and whole. False if the backup does not have it.
async fn put_back(place: &Place, store: &BlobStore, piece: Piece) -> Result<bool, BackupError> {
    if is_whole(Some(store), &piece).await {
        return Ok(true);
    }
    let data = place.read_piece(piece.id).await?;
    let Some(data) = data.filter(|data| short_hash(data) == piece.hash) else { return Ok(false) };
    match store.s3() {
        Some(pieces) => pieces.set(piece.id, pieces.store(data).await?).await?,
        // One that is damaged here gets replaced.
        None => write_piece(store.dir(), piece.id, &data).await?,
    }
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

/// With `only`, the rows about one shared folder from the table of the whole server with this name.
async fn save_table(
    conn: &mut PgConnection,
    name: String,
    only: Option<(&str, Uuid)>,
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
    let statement = match only {
        Some((column, id)) => format!(
            "COPY (SELECT {} FROM public.{} WHERE {column} = '{id}') TO STDOUT",
            quote_all(&columns),
            quote(&name)
        ),
        None => format!("COPY {} ({}) TO STDOUT", quote(&name), quote_all(&columns)),
    };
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
async fn read_list(place: &Place, name: &str, manifest: &Manifest) -> Result<Vec<Piece>, BackupError> {
    let list = place.read_note(name, "blobs.list").await?;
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

async fn pick(place: &Place, name: Option<&str>) -> Result<(String, Manifest), BackupError> {
    place.require_ready().await?;
    let mut all = place.finished().await?;
    let found = match name {
        Some(name) => all.into_iter().find(|(found, _)| found == name),
        None => all.pop(),
    };
    found.ok_or_else(|| BackupError::Refused(format!("There is no such backup in {place}.")))
}

/// Removes copies older than `keep_days`, and then the pieces that no copy needs any more. Those of another
/// `database` stay: they may be all that is left of it.
async fn prune(place: &Place, keep_days: u32, database: Uuid) -> Result<(u64, u64), BackupError> {
    let all = place.finished().await?;
    let oldest = Utc::now() - chrono::Duration::days(keep_days.into());
    let own = |manifest: &Manifest| manifest.database.is_none_or(|of| of == database);
    let may_go = all.iter().filter(|(_, m)| own(m)).count().saturating_sub(ALWAYS_KEEP);
    let going: Vec<String> = all
        .iter()
        .filter(|(_, m)| own(m))
        .take(may_go)
        .take_while(|(_, m)| m.created_at < oldest)
        .map(|(name, _)| name.clone())
        .collect();
    if going.is_empty() {
        return Ok((0, 0));
    }
    let staying: Vec<_> = all.iter().filter(|(name, _)| !going.contains(name)).collect();
    place.remove_copies(&going).await?;
    // One without readable notes may still need pieces, so then nothing is removed.
    if place.has_unreadable(staying.len()).await? {
        tracing::warn!("not removing old file pieces: one of the backups is not readable");
        return Ok((going.len() as u64, 0));
    }
    let mut needed = HashSet::new();
    for (name, manifest) in staying {
        needed.extend(read_list(place, name, manifest).await?.into_iter().map(|piece| piece.id));
    }
    Ok((going.len() as u64, place.remove_pieces_but(&needed).await?))
}

fn quote(name: &str) -> String {
    format!("\"{}\"", name.replace('"', "\"\""))
}

fn quote_all(names: &[String]) -> String {
    names.iter().map(|name| quote(name)).collect::<Vec<_>>().join(", ")
}

#[cfg(test)]
mod tests {
    use sqlx::PgPool;

    use super::*;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);

    struct Drives {
        main: Tables,
        shared: Shared,
        store: BlobStore,
        place: Place,
    }

    impl Drives {
        /// Somebody who just joined, or a folder that they share.
        async fn add(&self, owner: Option<Uuid>) -> Uuid {
            let id = Uuid::new_v4();
            sqlx::query("INSERT INTO people (id, encrypted_label, owner, joined_at) VALUES ($1, 'x', $2, clock_timestamp())")
                .bind(id)
                .bind(owner)
                .execute(&self.main)
                .await
                .unwrap();
            people::create_schema(&self.main, id).await.unwrap();
            let own = self.shared.tables(&people::schema(id));
            crate::run_migrations(&own).await.unwrap();
            let store = self.store.for_guest(id, own.clone());
            store.init().await.unwrap();
            crate::settle_data_folder(&own, &store).await;
            id
        }

        /// How many of them got a new backup.
        async fn round(&self) -> u64 {
            // Their names count seconds.
            tokio::time::sleep(Duration::from_millis(1100)).await;
            let before = self.all().await;
            make_due(&self.main, &self.store, &self.place, 30, Some(DAY)).await.unwrap();
            self.all().await - before
        }

        async fn all(&self) -> u64 {
            let mut all = self.place.finished().await.unwrap().len();
            for id in people::joined(&self.main).await.unwrap() {
                all += self.place.of_person(id).finished().await.unwrap().len();
            }
            all as u64
        }
    }

    /// Needs PostgreSQL, see the tests of the server.
    #[sqlx::test]
    #[ignore]
    async fn all_drives_are_backed_up_in_one_round_and_the_people_last(pool: PgPool) {
        let dir = std::env::temp_dir().join(format!("opsdesk-round-{}", Uuid::new_v4()));
        let (store, disk) = (BlobStore::new(dir.join("data"), 1 << 20), dir.join("backups"));
        store.init().await.unwrap();
        let (main, place) = (Tables::from(pool), Place::from(&disk));
        place.prepare().await.unwrap();
        crate::settle_data_folder(&main, &store).await;
        let drives = Drives { shared: Shared::beside(&main), main, store, place };
        let anna = drives.add(None).await;
        let folder = drives.add(Some(anna)).await;

        assert_eq!((drives.round().await, drives.round().await), (3, 0));
        let made = async |id: Option<Uuid>| {
            let place = id.map_or(drives.place.clone(), |id| drives.place.of_person(id));
            place.finished().await.unwrap().pop().unwrap().1.created_at
        };
        let (of_admin, of_folder, of_anna) = (made(None).await, made(Some(folder)).await, made(Some(anna)).await);
        assert!(of_admin < of_folder && of_folder < of_anna);

        // Whoever comes later waits for the next one.
        drives.add(None).await;
        drives.add(Some(anna)).await;
        assert_eq!(drives.round().await, 0);
        // One that is missing is made later, and those of the people after it once more.
        let lost = people::folder(&disk, folder).join("databases");
        std::fs::remove_dir_all(lost).unwrap();
        assert_eq!(drives.round().await, 2);
        assert!(made(Some(folder)).await < made(Some(anna)).await);
        assert_eq!((made(None).await, drives.round().await), (of_admin, 0));

        // A day later.
        let name = of_admin.format("%Y%m%d-%H%M%S").to_string();
        let note = disk.join("databases").join(name).join("backup.json");
        let mut manifest: Manifest = serde_json::from_slice(&std::fs::read(&note).unwrap()).unwrap();
        manifest.created_at -= chrono::Duration::hours(25);
        std::fs::write(&note, serde_json::to_vec(&manifest).unwrap()).unwrap();
        assert_eq!((drives.round().await, drives.round().await), (5, 0));
        drives.shared.close().await;
        std::fs::remove_dir_all(dir).unwrap();
    }
}
