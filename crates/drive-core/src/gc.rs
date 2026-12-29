use std::collections::HashSet;

use uuid::Uuid;

use crate::{error::CoreError, manifest::FileManifest, storage::BlobStore};

/// Reference to blobs belonging to a recently deleted file version within a retention window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeletedManifestRef {
    pub blob_ids: Vec<Uuid>,
    pub deleted_at: i64,
}

/// Summary of a mark-and-sweep garbage-collection pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GcReport {
    pub scanned_blobs: usize,
    pub protected_blobs: usize,
    pub swept_blobs: HashSet<Uuid>,
}

/// Build the set of blob UUIDs protected during the GC grace period:
/// - All `in_flight_blobs` belonging to currently uploading files.
/// - All blobs referenced by `recently_deleted` versions whose age (`now_unix - deleted_at`) is
///   strictly less than `retention_seconds`.
pub fn collect_grace_period_refs(
    in_flight_blobs: &HashSet<Uuid>,
    recently_deleted: &[DeletedManifestRef],
    now_unix: i64,
    retention_seconds: i64,
) -> HashSet<Uuid> {
    let mut protected = in_flight_blobs.clone();
    let retention = retention_seconds.max(0);

    for entry in recently_deleted {
        let age = now_unix.saturating_sub(entry.deleted_at);
        if age < retention {
            protected.extend(entry.blob_ids.iter().copied());
        }
    }

    protected
}

/// Compute the set of orphaned blobs that are present in `stored_blobs` but referenced by neither
/// any active [`FileManifest`] nor `grace_period_refs`.
pub fn find_orphaned_blobs(
    active_manifests: &[&FileManifest],
    stored_blobs: &HashSet<Uuid>,
    grace_period_refs: &HashSet<Uuid>,
) -> HashSet<Uuid> {
    let mut marked: HashSet<Uuid> = grace_period_refs.clone();
    for manifest in active_manifests {
        for chunk in &manifest.chunks {
            marked.insert(chunk.blob_id);
        }
    }

    stored_blobs.difference(&marked).copied().collect()
}

/// Run a complete mark-and-sweep GC pass against `store`, deleting every orphaned blob not
/// referenced by `active_manifests` or `grace_period_refs`.
pub fn mark_and_sweep<S: BlobStore>(
    store: &S,
    active_manifests: &[&FileManifest],
    stored_blobs: &HashSet<Uuid>,
    grace_period_refs: &HashSet<Uuid>,
) -> Result<GcReport, CoreError> {
    let orphaned = find_orphaned_blobs(active_manifests, stored_blobs, grace_period_refs);
    let mut swept_blobs = HashSet::with_capacity(orphaned.len());

    for blob_id in orphaned {
        store.delete_blob(blob_id)?;
        swept_blobs.insert(blob_id);
    }

    let scanned_blobs = stored_blobs.len();
    let protected_blobs = scanned_blobs.saturating_sub(swept_blobs.len());

    Ok(GcReport {
        scanned_blobs,
        protected_blobs,
        swept_blobs,
    })
}
