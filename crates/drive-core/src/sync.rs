use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Change kind emitted by the append-only sync event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncAction {
    Upsert,
    Delete,
}

/// Single immutable event in the sync log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEvent {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: SyncAction,
    pub timestamp: i64,
}

/// Client checkpoint representing the highest `seq_id` already reconciled locally.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SyncCursor {
    pub last_seq: i64,
}

/// Deduplicated reconciliation plan computed from a batch of [`SyncEvent`]s.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncDiff {
    pub upserts: Vec<Uuid>,
    pub deletes: Vec<Uuid>,
    pub next_cursor: SyncCursor,
}

/// Conflict classification when reconciling a local node state against a remote update.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictStatus {
    /// Local state can cleanly fast-forward or push without conflict.
    NoConflict,
    /// Both local and remote diverged from the last synced base version.
    Conflict { local_version: u64, remote_version: u64 },
}

/// Deterministically reconcile `events` against `cursor`:
/// - Ignores any event with `seq_id <= cursor.last_seq`.
/// - Processes remaining events in ascending `seq_id` order.
/// - Deduplicates multiple events per `node_id` so the latest event wins (e.g. `Upsert` followed
///   by `Delete` lands exclusively in `deletes`; `Delete` followed by `Upsert` lands exclusively
///   in `upserts`).
/// - Advances `next_cursor` to the highest processed `seq_id` (or preserves `cursor` if none).
pub fn compute_diff(cursor: SyncCursor, events: &[SyncEvent]) -> SyncDiff {
    let mut fresh: Vec<&SyncEvent> = events
        .iter()
        .filter(|ev| ev.seq_id > cursor.last_seq)
        .collect();

    fresh.sort_by_key(|ev| ev.seq_id);

    let mut latest_by_node: HashMap<Uuid, (i64, SyncAction)> = HashMap::new();
    let mut max_seq = cursor.last_seq;

    for ev in fresh {
        if ev.seq_id > max_seq {
            max_seq = ev.seq_id;
        }
        latest_by_node.insert(ev.node_id, (ev.seq_id, ev.action));
    }

    let mut ordered: Vec<(Uuid, i64, SyncAction)> = latest_by_node
        .into_iter()
        .map(|(node_id, (seq_id, action))| (node_id, seq_id, action))
        .collect();
    ordered.sort_by_key(|&(_, seq_id, _)| seq_id);

    let mut upserts = Vec::new();
    let mut deletes = Vec::new();
    for (node_id, _, action) in ordered {
        match action {
            SyncAction::Upsert => upserts.push(node_id),
            SyncAction::Delete => deletes.push(node_id),
        }
    }

    SyncDiff {
        upserts,
        deletes,
        next_cursor: SyncCursor { last_seq: max_seq },
    }
}

/// Detect whether a locally modified node conflicts with a remote version.
pub fn detect_version_conflict(
    base_version: u64,
    local_version: u64,
    remote_version: u64,
) -> ConflictStatus {
    if local_version > base_version && remote_version > base_version {
        ConflictStatus::Conflict {
            local_version,
            remote_version,
        }
    } else {
        ConflictStatus::NoConflict
    }
}
