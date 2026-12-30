use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sqlx::{PgConnection, PgPool};
use thiserror::Error;
use tokio::{fs, sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::{
    backup::BACKUP_LOCK_KEY, config::DEFAULT_UNFINISHED_UPLOAD_HOURS, data_folder, history, storage::BlobStore,
};

/// PostgreSQL advisory lock key coordinating blob deletion (exclusive) with node commits (shared).
pub const GC_LOCK_KEY: i64 = 0x6f70_7364_6763;

/// Less than this, and an upload could lose its first pieces before it ends, whatever somebody has set.
const MIN_GRACE_SECS: u64 = 60 * 60;

/// Blobs re-checked and deleted per exclusive lock, so commits are never blocked for long.
const GC_BATCH_SIZE: usize = 100;

/// Blobs looked up at a time. There can be millions, so they are never all in memory.
const LOOKUP_SIZE: usize = 5000;

/// How often to look whether a backup has ended.
const AFTER_BACKUP: Duration = Duration::from_secs(5);

/// Below this, a slow or interrupted upload can plausibly outlive the grace period.
const MIN_RECOMMENDED_GRACE_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Error)]
pub enum GcError {
    #[error("database error during GC: {0}")]
    Database(#[from] sqlx::Error),

    #[error("filesystem error during GC: {0}")]
    Io(#[from] std::io::Error),
}

pub(crate) fn grace_period(set: u64) -> Duration {
    Duration::from_secs(set.max(MIN_GRACE_SECS))
}

/// Metrics returned by a single garbage-collection sweep.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct GcStats {
    pub trash_expired: u64,
    pub versions_expired: u64,
    pub blobs_scanned: u64,
    pub blobs_deleted: u64,
    pub tmp_files_deleted: u64,
    pub bytes_reclaimed: u64,
}

/// Spawn the background garbage-collection task that periodically sweeps orphaned blobs and
/// stale staging `.tmp` files older than `grace_secs`.
///
/// Returns `None` when `interval_secs == 0` (GC disabled).
pub fn spawn_gc_worker(
    pool: PgPool,
    data_dir: PathBuf,
    interval_secs: u64,
    grace_secs: u64,
    unfinished_upload_hours: u32,
    mut shutdown_rx: watch::Receiver<bool>,
) -> Option<JoinHandle<()>> {
    if interval_secs == 0 {
        tracing::info!("background blob garbage collection disabled (GC_INTERVAL_SECS=0)");
        return None;
    }

    if grace_secs < MIN_RECOMMENDED_GRACE_SECS {
        tracing::warn!(
            grace_secs,
            recommended_min_secs = MIN_RECOMMENDED_GRACE_SECS,
            "GC_GRACE_SECS is short: uploads that take longer than this will be rejected at commit"
        );
    }

    let interval = Duration::from_secs(interval_secs);
    let grace_period = grace_period(grace_secs);

    tracing::info!(
        interval_secs,
        grace_secs,
        data_dir = %data_dir.display(),
        "starting background blob garbage collection worker"
    );

    Some(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // Consume the immediate initial tick so startup waits one full interval.
        ticker.tick().await;

        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    match run_gc(&pool, &data_dir, grace_period, unfinished_upload_hours).await {
                        Ok(stats) => {
                            tracing::info!(
                                trash_expired = stats.trash_expired,
                                versions_expired = stats.versions_expired,
                                blobs_scanned = stats.blobs_scanned,
                                blobs_deleted = stats.blobs_deleted,
                                tmp_files_deleted = stats.tmp_files_deleted,
                                bytes_reclaimed = stats.bytes_reclaimed,
                                "garbage collection sweep complete"
                            );
                        }
                        Err(err) => {
                            tracing::error!(error = %err, "garbage collection sweep failed");
                        }
                    }
                }
                changed = shutdown_rx.changed() => {
                    if changed.is_err() || *shutdown_rx.borrow() {
                        tracing::info!("stopping background blob garbage collection worker");
                        break;
                    }
                }
            }
        }
    }))
}

/// Delete every unreferenced blob that was there at `cutoff`, without the usual grace period. Waits
/// for a running backup to end.
pub(crate) async fn delete_stored_before(
    pool: &PgPool,
    blobs_dir: &Path,
    cutoff: SystemTime,
) -> Result<GcStats, GcError> {
    let age = || cutoff.elapsed().unwrap_or_default();
    let mut stats = GcStats::default();
    if !data_folder::is_ours(pool, blobs_dir).await? {
        return Ok(stats);
    }
    for folder in blob_folders(blobs_dir).await? {
        let mut entries = fs::read_dir(&folder).await?;
        loop {
            let blobs = next_blobs(&mut entries, &mut stats).await?;
            if blobs.is_empty() {
                break;
            }
            for batch in blobs.chunks(GC_BATCH_SIZE) {
                while !reclaim_batch(pool, batch, age(), &mut stats).await? {
                    tokio::time::sleep(AFTER_BACKUP).await;
                }
            }
        }
    }
    sweep_stale_tmp_files(&blobs_dir.join("tmp"), age(), SystemTime::now(), &mut stats).await?;
    Ok(stats)
}

/// Execute a single garbage-collection pass.
///
/// 1. Drop trash and replaced versions past their retention.
/// 2. Without locking, scan the disk one folder at a time for blobs that nothing references and
///    that are older than `grace_period`.
/// 3. In small batches, take [`GC_LOCK_KEY`] exclusively and re-check references and age before
///    deleting. Commits hold the same lock shared from the moment they verify their blobs until
///    they commit, so a blob is either seen as referenced here or seen as missing by the commit.
/// 4. Remove stale `.tmp` staging files.
pub async fn run_gc_once(
    pool: &PgPool,
    data_dir: &Path,
    grace_period: Duration,
) -> Result<GcStats, GcError> {
    sweep(pool, data_dir, grace_period, DEFAULT_UNFINISHED_UPLOAD_HOURS).await
}

/// Like [`run_gc_once`], but deletes nothing in a folder with the files of another database.
pub async fn run_gc(
    pool: &PgPool,
    data_dir: &Path,
    grace_period: Duration,
    unfinished_upload_hours: u32,
) -> Result<GcStats, GcError> {
    if !data_folder::is_ours(pool, &data_dir.join("blobs")).await? {
        tracing::warn!(data_dir = %data_dir.display(), "not cleaned up: the files belong to another database");
        return Ok(GcStats::default());
    }
    sweep(pool, data_dir, grace_period, unfinished_upload_hours).await
}

async fn sweep(
    pool: &PgPool,
    data_dir: &Path,
    grace_period: Duration,
    unfinished_upload_hours: u32,
) -> Result<GcStats, GcError> {
    let (trash_expired, versions_expired) = history::expire(pool, unfinished_upload_hours).await?;

    let blobs_dir = data_dir.join("blobs");
    let mut stats = GcStats {
        trash_expired,
        versions_expired,
        ..GcStats::default()
    };
    for folder in blob_folders(&blobs_dir).await? {
        let mut entries = fs::read_dir(&folder).await?;
        loop {
            let blobs = next_blobs(&mut entries, &mut stats).await?;
            if blobs.is_empty() {
                break;
            }
            let ids: Vec<Uuid> = blobs.iter().map(|(id, _)| *id).collect();
            let referenced = referenced(&mut *pool.acquire().await?, &ids).await?;
            let orphans = old_orphans(blobs, &referenced, grace_period, SystemTime::now()).await?;
            for batch in orphans.chunks(GC_BATCH_SIZE) {
                reclaim_batch(pool, batch, grace_period, &mut stats).await?;
            }
        }
    }

    sweep_stale_tmp_files(
        &blobs_dir.join("tmp"),
        grace_period,
        SystemTime::now(),
        &mut stats,
    )
    .await?;
    Ok(stats)
}

/// Delete the blobs in `batch` that are still unreferenced and still past the grace period. False if
/// nothing could be deleted because of a backup.
async fn reclaim_batch(
    pool: &PgPool,
    batch: &[(Uuid, PathBuf)],
    grace_period: Duration,
    stats: &mut GcStats,
) -> Result<bool, GcError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    // A running backup may still have to copy these. The next sweep finds them again.
    let no_backup: bool = sqlx::query_scalar("SELECT pg_try_advisory_xact_lock_shared($1)")
        .bind(BACKUP_LOCK_KEY)
        .fetch_one(&mut *tx)
        .await?;
    if !no_backup {
        return Ok(false);
    }

    let ids: Vec<Uuid> = batch.iter().map(|(id, _)| *id).collect();
    let now_referenced = referenced(&mut tx, &ids).await?;

    for (blob_id, path) in batch {
        if now_referenced.contains(blob_id) {
            continue;
        }
        // Re-read the mtime: a resumed upload may have refreshed or replaced this blob.
        let meta = match fs::metadata(path).await {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e.into()),
        };
        if is_within_grace_period(&meta, grace_period, SystemTime::now()) {
            continue;
        }
        if remove_if_present(path).await? {
            stats.blobs_deleted += 1;
            stats.bytes_reclaimed += meta.len();
        }
    }

    // Releases the advisory lock.
    tx.commit().await?;
    Ok(true)
}

/// Everything that keeps a file piece, each with a column `blob_id`. A new kind of piece that is missing here
/// is deleted by the clean-up, so a test compares this with the tables of the database. Of the links only those
/// that have not ended keep something, which is what the view `kept_share_blobs` shows of `share_blobs`.
const KEEPS_PIECES: [&str; 6] = [
    "file_chunks",
    "node_version_chunks",
    "kept_share_blobs",
    "file_request_upload_chunks",
    "photo_search_packs",
    "photo_previews",
];

/// Which of `ids` something still needs. Items in the trash still have their file_chunks.
async fn referenced(conn: &mut PgConnection, ids: &[Uuid]) -> Result<HashSet<Uuid>, sqlx::Error> {
    let kept_by = |table: &&str| format!("SELECT blob_id FROM {table} WHERE blob_id = ANY($1)");
    let anywhere = KEEPS_PIECES.iter().map(kept_by).collect::<Vec<_>>().join(" UNION ");
    let ids: Vec<Uuid> = sqlx::query_scalar(sqlx::AssertSqlSafe(anywhere)).bind(ids).fetch_all(conn).await?;
    Ok(ids.into_iter().collect())
}

/// The folders `<data_dir>/blobs/<xx>/`.
pub(crate) async fn blob_folders(blobs_dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut folders = Vec::new();
    let mut entries = match fs::read_dir(blobs_dir).await {
        Ok(entries) => entries,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(folders),
        Err(e) => return Err(e),
    };
    while let Some(entry) = entries.next_entry().await? {
        if entry.file_name() != "tmp" && entry.file_type().await?.is_dir() {
            folders.push(entry.path());
        }
    }
    Ok(folders)
}

/// Up to [`LOOKUP_SIZE`] more blobs of a folder; none at its end.
async fn next_blobs(
    entries: &mut fs::ReadDir,
    stats: &mut GcStats,
) -> io::Result<Vec<(Uuid, PathBuf)>> {
    let mut blobs = Vec::new();
    while blobs.len() < LOOKUP_SIZE
        && let Some(entry) = entries.next_entry().await?
    {
        if !entry.file_type().await?.is_file() {
            continue;
        }
        stats.blobs_scanned += 1;
        let name = entry.file_name();
        if let Some(Ok(id)) = name.to_str().map(BlobStore::parse_blob_id) {
            blobs.push((id, entry.path()));
        }
    }
    Ok(blobs)
}

/// The blobs that are not in `referenced` and at least `grace_period` old. Deletes nothing.
async fn old_orphans(
    blobs: Vec<(Uuid, PathBuf)>,
    referenced: &HashSet<Uuid>,
    grace_period: Duration,
    now: SystemTime,
) -> io::Result<Vec<(Uuid, PathBuf)>> {
    let mut orphans = Vec::new();
    for (id, path) in blobs {
        if referenced.contains(&id) {
            continue;
        }
        match fs::metadata(&path).await {
            Ok(meta) if !is_within_grace_period(&meta, grace_period, now) => {
                orphans.push((id, path));
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(orphans)
}

/// Remove `.tmp` staging files at least `grace_period` old left behind by interrupted uploads.
async fn sweep_stale_tmp_files(
    tmp_dir: &Path,
    grace_period: Duration,
    now: SystemTime,
    stats: &mut GcStats,
) -> Result<(), std::io::Error> {
    let Ok(mut tmp_entries) = fs::read_dir(tmp_dir).await else {
        return Ok(());
    };
    while let Some(tmp_entry) = tmp_entries.next_entry().await? {
        let path = tmp_entry.path();
        if path.extension().and_then(|e| e.to_str()) != Some("tmp") {
            continue;
        }
        // An in-flight upload may rename its staging file away at any time.
        let meta = match tmp_entry.metadata().await {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        };
        if !meta.is_file() || is_within_grace_period(&meta, grace_period, now) {
            continue;
        }
        if remove_if_present(&path).await? {
            stats.tmp_files_deleted += 1;
            stats.bytes_reclaimed += meta.len();
        }
    }
    Ok(())
}

async fn remove_if_present(path: &Path) -> Result<bool, std::io::Error> {
    match fs::remove_file(path).await {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

fn is_within_grace_period(
    meta: &std::fs::Metadata,
    grace_period: Duration,
    now: SystemTime,
) -> bool {
    let Ok(mtime) = meta.modified() else {
        // Conservatively protect files whose mtime cannot be read.
        return true;
    };
    match now.duration_since(mtime) {
        Ok(age) => age < grace_period,
        // File modified in the future (clock skew) — protect conservatively.
        Err(_) => true,
    }
}

#[cfg(test)]
mod tests {
    use axum::body::Bytes;
    use futures_util::stream;

    use super::*;

    #[tokio::test]
    async fn scan_selects_only_old_orphans_and_sweeps_stale_tmp_files() {
        let tmp_root =
            std::env::temp_dir().join(format!("opsdesk-drive-gc-test-{}", Uuid::new_v4()));
        let store = BlobStore::new(&tmp_root, 1024);
        store.init().await.unwrap();

        let active_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();
        for id in [active_id, orphan_id] {
            let body: Vec<Result<Bytes, std::io::Error>> = vec![Ok(Bytes::from_static(b"blob"))];
            store.put(id, stream::iter(body)).await.unwrap();
        }
        let stale_tmp = tmp_root.join("blobs/tmp/stale.tmp");
        fs::write(&stale_tmp, b"partial-upload").await.unwrap();

        let referenced = HashSet::from([active_id]);
        let blobs_dir = tmp_root.join("blobs");
        let tmp_dir = blobs_dir.join("tmp");
        let grace = Duration::from_secs(3600);

        // Everything is younger than the grace period -> nothing selected.
        let now = SystemTime::now();
        let mut stats = GcStats::default();
        let mut blobs = Vec::new();
        for folder in blob_folders(&blobs_dir).await.unwrap() {
            let mut entries = fs::read_dir(folder).await.unwrap();
            blobs.extend(next_blobs(&mut entries, &mut stats).await.unwrap());
        }
        let found = old_orphans(blobs, &referenced, grace, now).await.unwrap();
        sweep_stale_tmp_files(&tmp_dir, grace, now, &mut stats)
            .await
            .unwrap();
        assert!(found.is_empty());
        assert_eq!(stats.blobs_scanned, 2);
        assert_eq!(stats.tmp_files_deleted, 0);

        // Two hours later -> only the orphan is selected, and the stale `.tmp` is removed.
        let later = now + Duration::from_secs(7200);
        let mut stats = GcStats::default();
        let mut blobs = Vec::new();
        for folder in blob_folders(&blobs_dir).await.unwrap() {
            let mut entries = fs::read_dir(folder).await.unwrap();
            blobs.extend(next_blobs(&mut entries, &mut stats).await.unwrap());
        }
        let found = old_orphans(blobs, &referenced, grace, later).await.unwrap();
        sweep_stale_tmp_files(&tmp_dir, grace, later, &mut stats)
            .await
            .unwrap();
        assert_eq!(found, vec![(orphan_id, store.paths_for(orphan_id).1)]);
        assert_eq!(stats.tmp_files_deleted, 1);
        assert_eq!(stats.bytes_reclaimed, b"partial-upload".len() as u64);
        assert!(!stale_tmp.exists());

        let _ = fs::remove_dir_all(&tmp_root).await;
    }

    #[sqlx::test]
    #[ignore = "needs PostgreSQL (set DATABASE_URL)"]
    async fn every_table_with_file_pieces_is_known_to_the_clean_up(pool: PgPool) {
        // What the clean-up asks, and the tables that its views read.
        let mut known: HashSet<String> = KEEPS_PIECES.iter().map(|name| name.to_string()).collect();
        let behind_views: Vec<String> = sqlx::query_scalar(
            "SELECT table_name::text FROM information_schema.view_table_usage
             WHERE view_schema = current_schema() AND view_name = ANY($1)",
        )
        .bind(&KEEPS_PIECES[..])
        .fetch_all(&pool)
        .await
        .unwrap();
        known.extend(behind_views);
        let tables: Vec<String> = sqlx::query_scalar(
            "SELECT c.table_name::text FROM information_schema.columns c
             JOIN information_schema.tables t USING (table_schema, table_name)
             WHERE c.table_schema = current_schema() AND c.column_name = 'blob_id' AND t.table_type = 'BASE TABLE'
             ORDER BY 1",
        )
        .fetch_all(&pool)
        .await
        .unwrap();
        assert!(tables.len() >= 6 && tables.contains(&"share_blobs".to_string()), "{tables:?}");
        for table in tables {
            assert!(known.contains(&table), "the clean-up would delete the file pieces of `{table}`: add it to KEEPS_PIECES");
        }
        // Each one is there and can be asked, with nothing in it and with something.
        let mut conn = pool.acquire().await.unwrap();
        assert!(referenced(&mut conn, &[Uuid::new_v4()]).await.unwrap().is_empty());
        let piece = Uuid::new_v4();
        sqlx::query("INSERT INTO photo_search_packs (blob_id, size_bytes) VALUES ($1, 1)")
            .bind(piece)
            .execute(&mut *conn)
            .await
            .unwrap();
        assert_eq!(referenced(&mut conn, &[piece, Uuid::new_v4()]).await.unwrap(), HashSet::from([piece]));
    }
}
