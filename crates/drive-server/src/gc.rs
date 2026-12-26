use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sqlx::PgPool;
use thiserror::Error;
use tokio::{fs, sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::{history, storage::BlobStore};

/// PostgreSQL advisory lock key coordinating blob deletion (exclusive) with node commits (shared).
pub const GC_LOCK_KEY: i64 = 0x6f70_7364_6763;

/// Blobs re-checked and deleted per exclusive lock, so commits are never blocked for long.
const GC_BATCH_SIZE: usize = 500;

/// Below this, a slow or interrupted upload can plausibly outlive the grace period.
const MIN_RECOMMENDED_GRACE_SECS: u64 = 24 * 60 * 60;

#[derive(Debug, Error)]
pub enum GcError {
    #[error("database error during GC: {0}")]
    Database(#[from] sqlx::Error),

    #[error("filesystem error during GC: {0}")]
    Io(#[from] std::io::Error),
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

/// Spawn an opt-in background garbage-collection task that periodically sweeps orphaned blobs and
/// stale staging `.tmp` files older than `grace_secs`.
///
/// Returns `None` when `interval_secs == 0` (GC disabled).
pub fn spawn_gc_worker(
    pool: PgPool,
    data_dir: PathBuf,
    interval_secs: u64,
    grace_secs: u64,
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
    let grace_period = Duration::from_secs(grace_secs);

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
                    match run_gc_once(&pool, &data_dir, grace_period).await {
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

/// Execute a single garbage-collection pass.
///
/// 1. Drop trash and replaced versions past their retention.
/// 2. Without locking, scan the disk for blobs that no node or kept version references and that
///    are older than `grace_period`.
/// 3. In small batches, take [`GC_LOCK_KEY`] exclusively and re-check references and age before
///    deleting. Commits hold the same lock shared from the moment they verify their blobs until
///    they commit, so a blob is either seen as referenced here or seen as missing by the commit.
/// 4. Remove stale `.tmp` staging files.
pub async fn run_gc_once(
    pool: &PgPool,
    data_dir: &Path,
    grace_period: Duration,
) -> Result<GcStats, GcError> {
    let (trash_expired, versions_expired) = history::expire(pool).await?;

    // Items in the trash still have their file_chunks.
    let referenced_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT blob_id FROM file_chunks
        UNION
        SELECT blob_id FROM node_version_chunks
        UNION
        SELECT b.blob_id FROM share_blobs b JOIN active_shares s ON s.id = b.share_id
        UNION
        SELECT b.blob_id FROM people_share_chunks b JOIN active_people_shares s ON s.id = b.share_id
        UNION
        SELECT blob_id FROM file_request_upload_chunks
        "#,
    )
    .fetch_all(pool)
    .await?;
    let referenced: HashSet<Uuid> = referenced_ids.into_iter().collect();

    let blobs_dir = data_dir.join("blobs");
    let mut stats = GcStats {
        trash_expired,
        versions_expired,
        ..GcStats::default()
    };
    let candidates = find_orphan_candidates(
        &blobs_dir,
        &referenced,
        grace_period,
        SystemTime::now(),
        &mut stats,
    )
    .await?;

    for batch in candidates.chunks(GC_BATCH_SIZE) {
        reclaim_batch(pool, batch, grace_period, &mut stats).await?;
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

/// Delete the blobs in `batch` that are still unreferenced and still past the grace period.
async fn reclaim_batch(
    pool: &PgPool,
    batch: &[(Uuid, PathBuf)],
    grace_period: Duration,
    stats: &mut GcStats,
) -> Result<(), GcError> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(GC_LOCK_KEY)
        .execute(&mut *tx)
        .await?;

    let ids: Vec<Uuid> = batch.iter().map(|(id, _)| *id).collect();
    let now_referenced: HashSet<Uuid> = sqlx::query_scalar::<_, Uuid>(
        r#"
        SELECT blob_id FROM file_chunks WHERE blob_id = ANY($1)
        UNION
        SELECT blob_id FROM node_version_chunks WHERE blob_id = ANY($1)
        UNION
        SELECT b.blob_id FROM share_blobs b JOIN active_shares s ON s.id = b.share_id
        WHERE b.blob_id = ANY($1)
        UNION
        SELECT b.blob_id FROM people_share_chunks b JOIN active_people_shares s ON s.id = b.share_id
        WHERE b.blob_id = ANY($1)
        UNION
        SELECT blob_id FROM file_request_upload_chunks WHERE blob_id = ANY($1)
        "#,
    )
    .bind(&ids)
    .fetch_all(&mut *tx)
    .await?
    .into_iter()
    .collect();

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
    Ok(())
}

/// Walk `<data_dir>/blobs/<xx>/` and return unreferenced blobs at least `grace_period` old.
/// Deletes nothing.
async fn find_orphan_candidates(
    blobs_dir: &Path,
    referenced_blobs: &HashSet<Uuid>,
    grace_period: Duration,
    now: SystemTime,
    stats: &mut GcStats,
) -> Result<Vec<(Uuid, PathBuf)>, std::io::Error> {
    let mut candidates = Vec::new();

    let mut top_entries = match fs::read_dir(blobs_dir).await {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(candidates),
        Err(e) => return Err(e),
    };

    while let Some(entry) = top_entries.next_entry().await? {
        if entry.file_name() == "tmp" || !entry.file_type().await?.is_dir() {
            continue;
        }

        let mut shard_entries = fs::read_dir(entry.path()).await?;
        while let Some(blob_entry) = shard_entries.next_entry().await? {
            if !blob_entry.file_type().await?.is_file() {
                continue;
            }
            stats.blobs_scanned += 1;

            let fname = blob_entry.file_name();
            let Some(fname_str) = fname.to_str() else {
                continue;
            };
            let Ok(blob_id) = BlobStore::parse_blob_id(fname_str) else {
                continue;
            };
            if referenced_blobs.contains(&blob_id) {
                continue;
            }

            let meta = match blob_entry.metadata().await {
                Ok(meta) => meta,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            if !is_within_grace_period(&meta, grace_period, now) {
                candidates.push((blob_id, blob_entry.path()));
            }
        }
    }

    Ok(candidates)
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
        let found = find_orphan_candidates(&blobs_dir, &referenced, grace, now, &mut stats)
            .await
            .unwrap();
        sweep_stale_tmp_files(&tmp_dir, grace, now, &mut stats)
            .await
            .unwrap();
        assert!(found.is_empty());
        assert_eq!(stats.blobs_scanned, 2);
        assert_eq!(stats.tmp_files_deleted, 0);

        // Two hours later -> only the orphan is selected, and the stale `.tmp` is removed.
        let later = now + Duration::from_secs(7200);
        let mut stats = GcStats::default();
        let found = find_orphan_candidates(&blobs_dir, &referenced, grace, later, &mut stats)
            .await
            .unwrap();
        sweep_stale_tmp_files(&tmp_dir, grace, later, &mut stats)
            .await
            .unwrap();
        assert_eq!(found, vec![(orphan_id, store.paths_for(orphan_id).1)]);
        assert_eq!(stats.tmp_files_deleted, 1);
        assert_eq!(stats.bytes_reclaimed, b"partial-upload".len() as u64);
        assert!(!stale_tmp.exists());

        let _ = fs::remove_dir_all(&tmp_root).await;
    }
}
