use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::tree::NodeRecord;

/// Change kind emitted by the append-only sync event log.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SyncAction {
    Upsert,
    Delete,
}

/// Single immutable event in the sync log carrying a Lamport logical `version` and originating
/// `device_id` alongside an informational wall-clock `timestamp`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SyncEvent {
    pub seq_id: i64,
    pub node_id: Uuid,
    pub action: SyncAction,
    pub version: u64,
    pub device_id: Uuid,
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

/// Outcome of reconciling a local [`NodeRecord`] edit against a remote [`NodeRecord`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReconcileOutcome {
    /// Remote state strictly supersedes local state.
    AcceptRemote,
    /// Local state strictly supersedes (or already matches) remote state.
    KeepLocal,
    /// Concurrent offline edits detected — preserve both records using `suggested_rename_suffix`
    /// so user data is never silently overwritten.
    Conflict {
        local: Box<NodeRecord>,
        remote: Box<NodeRecord>,
        suggested_rename_suffix: String,
    },
}

/// Advance a Lamport logical clock on a local edit.
pub fn lamport_tick(local_clock: u64) -> u64 {
    local_clock.saturating_add(1)
}

/// Merge a remote Lamport logical clock into a local clock upon receiving an update.
pub fn lamport_merge(local_clock: u64, remote_clock: u64) -> u64 {
    local_clock.max(remote_clock).saturating_add(1)
}

/// Reconcile a local node edit against a remote node record using Lamport logical versions and
/// originating device IDs without relying on wall-clock timestamps.
///
/// - If `remote.version > local.version` -> [`ReconcileOutcome::AcceptRemote`].
/// - If `local.version > remote.version` -> [`ReconcileOutcome::KeepLocal`].
/// - If `local.version == remote.version`:
///   - Identical content (`parent_id`, `kind`, `encrypted_meta`, `deleted`) -> [`ReconcileOutcome::KeepLocal`].
///   - Divergent concurrent edits -> [`ReconcileOutcome::Conflict`] with a deterministic rename suffix.
pub fn reconcile_edit(local: &NodeRecord, remote: &NodeRecord) -> ReconcileOutcome {
    if states_equivalent(local, remote) {
        return ReconcileOutcome::KeepLocal;
    }

    match remote.version.cmp(&local.version) {
        std::cmp::Ordering::Greater => ReconcileOutcome::AcceptRemote,
        std::cmp::Ordering::Less => ReconcileOutcome::KeepLocal,
        std::cmp::Ordering::Equal => build_conflict(local, remote),
    }
}

/// Three-way offline conflict reconciliation when the last synced `base_version` is known.
///
/// Detects concurrent offline edits even when one device performed multiple edits (`v = base + 2`)
/// and the other performed one edit (`v = base + 1`) on different devices, preventing silent loss.
pub fn reconcile_three_way(
    base_version: u64,
    local: &NodeRecord,
    remote: &NodeRecord,
) -> ReconcileOutcome {
    if states_equivalent(local, remote) {
        return ReconcileOutcome::KeepLocal;
    }

    let local_changed = local.version > base_version;
    let remote_changed = remote.version > base_version;

    if local_changed && remote_changed && local.device_id != remote.device_id {
        return build_conflict(local, remote);
    }

    reconcile_edit(local, remote)
}

/// Insert a conflict suffix cleanly before a file's extension (e.g. `"report.pdf"` ->
/// `"report (conflict a1b2c3d4-7).pdf"`), or append it when there is no extension.
pub fn format_conflict_filename(original_name: &str, suffix: &str) -> String {
    if let Some((stem, ext)) = original_name.rsplit_once('.')
        && !stem.is_empty()
    {
        return format!("{stem} ({suffix}).{ext}");
    }
    format!("{original_name} ({suffix})")
}

/// Collapse redundant intermediate `Upsert`s and `Upsert -> Delete` pairs per `node_id` while
/// handling out-of-order deliveries and duplicate `seq_id`s idempotently.
///
/// The returned vector is strictly ordered by ascending `seq_id` and preserves exact replay
/// equivalence with [`compute_diff`].
pub fn compact_events(events: &[SyncEvent]) -> Vec<SyncEvent> {
    // Step 1: Deduplicate identical/duplicate `seq_id`s deterministically via BTreeMap.
    let mut by_seq: BTreeMap<i64, &SyncEvent> = BTreeMap::new();
    for ev in events {
        by_seq.entry(ev.seq_id).or_insert(ev);
    }

    // Step 2: Walk in strictly ascending `seq_id` order; keep the latest event per `node_id`.
    let mut latest_for_node: HashMap<Uuid, SyncEvent> = HashMap::new();
    for (_, ev) in by_seq {
        latest_for_node.insert(ev.node_id, ev.clone());
    }

    // Step 3: Emit compacted events in strictly ascending `seq_id` order.
    let mut compacted: Vec<SyncEvent> = latest_for_node.into_values().collect();
    compacted.sort_by_key(|ev| ev.seq_id);
    compacted
}

/// Deterministically reconcile `events` against `cursor`:
/// - Ignores events with `seq_id <= cursor.last_seq`.
/// - Handles out-of-order deliveries and duplicate `seq_id`s idempotently.
/// - Deduplicates multiple updates per `node_id` so the latest event wins.
/// - Advances `next_cursor` to the highest processed `seq_id` (or keeps `cursor` if none).
pub fn compute_diff(cursor: SyncCursor, events: &[SyncEvent]) -> SyncDiff {
    let mut fresh_by_seq: BTreeMap<i64, &SyncEvent> = BTreeMap::new();
    for ev in events {
        if ev.seq_id > cursor.last_seq {
            fresh_by_seq.entry(ev.seq_id).or_insert(ev);
        }
    }

    let mut latest_by_node: HashMap<Uuid, (i64, SyncAction)> = HashMap::new();
    let mut max_seq = cursor.last_seq;

    for (seq_id, ev) in fresh_by_seq {
        if seq_id > max_seq {
            max_seq = seq_id;
        }
        latest_by_node.insert(ev.node_id, (seq_id, ev.action));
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

fn states_equivalent(a: &NodeRecord, b: &NodeRecord) -> bool {
    a.id == b.id
        && a.parent_id == b.parent_id
        && a.kind == b.kind
        && a.encrypted_meta == b.encrypted_meta
        && a.deleted == b.deleted
}

fn build_conflict(local: &NodeRecord, remote: &NodeRecord) -> ReconcileOutcome {
    let device_hex = remote.device_id.simple().to_string();
    let short_device = &device_hex[..8];
    let suggested_rename_suffix = format!("conflict {short_device}-{}", remote.version);

    ReconcileOutcome::Conflict {
        local: Box::new(local.clone()),
        remote: Box::new(remote.clone()),
        suggested_rename_suffix,
    }
}
