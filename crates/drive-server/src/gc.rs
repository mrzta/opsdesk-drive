use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

use sqlx::PgPool;
use thiserror::Error;
use tokio::{fs, sync::watch, task::JoinHandle};
use uuid::Uuid;

use crate::storage::BlobStore;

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

/// Execute a single garbage-collection pass: query PostgreSQL for all `blob_id`s referenced by
/// active (non-deleted) `nodes`, then sweep unreferenced blobs and stale `.tmp` files older than
/// `grace_period`.
pub async fn run_gc_once(
    pool: &PgPool,
    data_dir: &Path,
    grace_period: Duration,
) -> Result<GcStats, GcError> {
    let referenced_ids: Vec<Uuid> = sqlx::query_scalar(
        r#"
        SELECT DISTINCT fc.blob_id
        FROM file_chunks fc
        INNER JOIN nodes n ON n.id = fc.node_id
        WHERE n.deleted_at IS NULL
        "#,
    )
    .fetch_all(pool)
    .await?;

    let referenced: HashSet<Uuid> = referenced_ids.into_iter().collect();
    let blobs_dir = data_dir.join("blobs");
    let stats = sweep_blobs_dir(&blobs_dir, &referenced, grace_period, SystemTime::now()).await?;
    Ok(stats)
}

/// Walk `<data_dir>/blobs/` (skipping `tmp/` for blob checks, then cleaning stale `.tmp` files in
/// `tmp/`), removing only unreferenced blobs and staging files whose `mtime` is at least
/// `grace_period` old relative to `now`.
pub async fn sweep_blobs_dir(
    blobs_dir: &Path,
    referenced_blobs: &HashSet<Uuid>,
    grace_period: Duration,
    now: SystemTime,
) -> Result<GcStats, std::io::Error> {
    let mut stats = GcStats::default();

    let mut top_entries = match fs::read_dir(blobs_dir).await {
        Ok(dir) => dir,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(stats),
        Err(e) => return Err(e),
    };

    while let Some(entry) = top_entries.next_entry().await? {
        let name = entry.file_name();
        if name == "tmp" {
            continue;
        }
        let file_type = entry.file_type().await?;
        if !file_type.is_dir() {
            continue;
        }

        let mut shard_entries = fs::read_dir(entry.path()).await?;
        while let Some(blob_entry) = shard_entries.next_entry().await? {
            let btype = blob_entry.file_type().await?;
            if !btype.is_file() {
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

            let meta = blob_entry.metadata().await?;
            if is_within_grace_period(&meta, grace_period, now) {
                continue;
            }

            let size = meta.len();
            match fs::remove_file(blob_entry.path()).await {
                Ok(()) => {
                    stats.blobs_deleted += 1;
                    stats.bytes_reclaimed += size;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }

    // Sweep stale staging files inside `<data_dir>/blobs/tmp/`.
    let tmp_dir = blobs_dir.join("tmp");
    if let Ok(mut tmp_entries) = fs::read_dir(&tmp_dir).await {
        while let Some(tmp_entry) = tmp_entries.next_entry().await? {
            let ttype = tmp_entry.file_type().await?;
            if !ttype.is_file() {
                continue;
            }
            let path = tmp_entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("tmp") {
                continue;
            }
            let meta = tmp_entry.metadata().await?;
            if is_within_grace_period(&meta, grace_period, now) {
                continue;
            }

            let size = meta.len();
            match fs::remove_file(&path).await {
                Ok(()) => {
                    stats.tmp_files_deleted += 1;
                    stats.bytes_reclaimed += size;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e),
            }
        }
    }

    Ok(stats)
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
    async fn sweep_deletes_only_old_orphans_and_stale_tmp_files() {
        let tmp_root =
            std::env::temp_dir().join(format!("opsdesk-drive-gc-test-{}", Uuid::new_v4()));
        let store = BlobStore::new(&tmp_root, 1024);
        store.init().await.unwrap();

        let active_id = Uuid::new_v4();
        let orphan_id = Uuid::new_v4();

        let active_chunks: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"active-blob-data"))];
        let orphan_chunks: Vec<Result<Bytes, std::io::Error>> =
            vec![Ok(Bytes::from_static(b"orphan-blob-bytes-123"))];

        store.put(active_id, stream::iter(active_chunks)).await.unwrap();
        store.put(orphan_id, stream::iter(orphan_chunks)).await.unwrap();

        let stale_tmp = tmp_root.join("blobs/tmp/stale.tmp");
        fs::write(&stale_tmp, b"partial-upload").await.unwrap();

        let referenced = HashSet::from([active_id]);
        let blobs_dir = tmp_root.join("blobs");

        // Pass 1: `now` is right now with a 1-hour grace window -> nothing deleted (in-flight protection).
        let stats_protected = sweep_blobs_dir(
            &blobs_dir,
            &referenced,
            Duration::from_secs(3600),
            SystemTime::now(),
        )
        .await
        .unwrap();
        assert_eq!(stats_protected.blobs_scanned, 2);
        assert_eq!(stats_protected.blobs_deleted, 0);
        assert_eq!(stats_protected.tmp_files_deleted, 0);
        assert_eq!(stats_protected.bytes_reclaimed, 0);
        assert!(store.exists(orphan_id).await.unwrap().is_some());
        assert!(stale_tmp.exists());

        // Pass 2: Simulate `now` 2 hours in the future -> orphan blob + stale `.tmp` removed, active kept.
        let future_now = SystemTime::now() + Duration::from_secs(7200);
        let stats_swept = sweep_blobs_dir(
            &blobs_dir,
            &referenced,
            Duration::from_secs(3600),
            future_now,
        )
        .await
        .unwrap();
        assert_eq!(stats_swept.blobs_scanned, 2);
        assert_eq!(stats_swept.blobs_deleted, 1);
        assert_eq!(stats_swept.tmp_files_deleted, 1);
        assert_eq!(
            stats_swept.bytes_reclaimed,
            b"orphan-blob-bytes-123".len() as u64 + b"partial-upload".len() as u64
        );

        assert!(store.exists(active_id).await.unwrap().is_some());
        assert!(store.exists(orphan_id).await.unwrap().is_none());
        assert!(!stale_tmp.exists());

        let _ = fs::remove_dir_all(&tmp_root).await;
    }
}
