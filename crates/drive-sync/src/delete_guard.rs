//! Holds back large batches of local deletions until the user chooses what to do.
//!
//! Stored items are never lost just because a folder was emptied, a drive was unplugged or a
//! program cleaned up. The user can still delete everything on purpose, or put the items back.
//! A choice is saved so that a restart before it finishes does not ask again or do the opposite.

use std::{
    cell::RefCell,
    collections::{BTreeSet, HashSet},
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Deleting more than this many items at once always needs the user's answer.
pub const ALWAYS_ASK_OVER: usize = 200;
/// "More than half" is only surprising once the folder had at least this many items.
pub const HALF_MIN_TOTAL: usize = 20;
/// Deletions within this time count as one.
const LATELY: Duration = Duration::from_secs(10 * 60);

/// Whether this many local deletions out of `total` known items need to be confirmed.
pub fn needs_attention(deleted: usize, total: usize) -> bool {
    deleted > ALWAYS_ASK_OVER || (total >= HALF_MIN_TOTAL && deleted > total / 2)
}

/// Deletions the engine left undone until the user chooses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Held {
    /// Pending deletion roots, kept in the pending set while waiting.
    pub ids: Vec<Uuid>,
    pub deleted: usize,
    pub total: usize,
    /// They were deleted on another device, or the server says so, and are still on this one.
    pub elsewhere: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Saved {
    /// Deletion roots the user chose to delete everywhere despite the guard.
    #[serde(default)]
    approved: BTreeSet<Uuid>,
    /// Deletion roots the user chose to put back, not yet removed from the pending set.
    #[serde(default)]
    put_back: BTreeSet<Uuid>,
    /// Deleted elsewhere, and to be stored again from this device.
    #[serde(default)]
    keep: BTreeSet<Uuid>,
}

/// The user's decisions about held deletions, saved per vault.
#[derive(Debug, Clone)]
pub struct DeleteGuard {
    path: Option<PathBuf>,
    saved: Saved,
    /// How many were deleted lately, and when. A large deletion can be spread over several runs.
    lately: RefCell<Vec<(Instant, usize)>>,
}

impl Default for DeleteGuard {
    fn default() -> Self {
        Self::memory()
    }
}

impl DeleteGuard {
    /// A guard that keeps decisions only while this run lasts.
    pub fn memory() -> Self {
        Self {
            path: None,
            saved: Saved::default(),
            lately: RefCell::default(),
        }
    }

    /// Read saved decisions. Missing or damaged state asks again rather than deleting anything.
    pub fn load(path: impl Into<PathBuf>) -> Self {
        let path = path.into();
        let saved = fs::read(&path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Self {
            path: Some(path),
            saved,
            lately: RefCell::default(),
        }
    }

    /// Counts deletions that nobody had to be asked about.
    pub(crate) fn note(&self, deleted: usize) {
        self.lately.borrow_mut().push((Instant::now(), deleted));
    }

    pub(crate) fn lately(&self) -> usize {
        let mut lately = self.lately.borrow_mut();
        lately.retain(|(at, _)| at.elapsed() < LATELY);
        lately.iter().map(|(_, count)| count).sum()
    }

    pub fn keeps(&self, id: Uuid) -> bool {
        self.saved.keep.contains(&id)
    }

    /// "Keep them": store these again, which were deleted elsewhere.
    pub fn keep(&mut self, ids: impl IntoIterator<Item = Uuid>) -> Result<()> {
        self.saved.keep.extend(ids);
        self.save()
    }

    /// Once all of them are stored again.
    pub fn clear_keep(&mut self) -> Result<()> {
        if !self.saved.keep.is_empty() {
            self.saved.keep.clear();
            self.save()?;
        }
        Ok(())
    }

    pub fn is_approved(&self, id: Uuid) -> bool {
        self.saved.approved.contains(&id)
    }

    pub fn approved_ids(&self) -> &BTreeSet<Uuid> {
        &self.saved.approved
    }

    pub fn put_back_ids(&self) -> &BTreeSet<Uuid> {
        &self.saved.put_back
    }

    /// "Delete them everywhere": let these held roots be deleted from the vault.
    pub fn approve(&mut self, ids: impl IntoIterator<Item = Uuid>) -> Result<()> {
        let mut changed = false;
        for id in ids {
            changed |= self.saved.approved.insert(id);
            changed |= self.saved.put_back.remove(&id);
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// "Put them back": undo these local deletions and make the vault's items appear again.
    pub fn put_back(&mut self, ids: impl IntoIterator<Item = Uuid>) -> Result<()> {
        let mut changed = false;
        for id in ids {
            changed |= self.saved.put_back.insert(id);
            changed |= self.saved.approved.remove(&id);
        }
        if changed {
            self.save()?;
        }
        Ok(())
    }

    /// Forget a put-back choice after it has been removed from the pending set.
    pub fn clear_put_back(&mut self) -> Result<()> {
        if !self.saved.put_back.is_empty() {
            self.saved.put_back.clear();
            self.save()?;
        }
        Ok(())
    }

    /// Drop approvals for items that are no longer waiting, so old choices do not pile up.
    pub fn retain_pending(&mut self, pending: &HashSet<Uuid>) -> Result<()> {
        let before = self.saved.approved.len();
        self.saved.approved.retain(|id| pending.contains(id));
        if self.saved.approved.len() != before {
            self.save()?;
        }
        Ok(())
    }

    fn save(&self) -> Result<()> {
        let Some(path) = &self.path else {
            return Ok(());
        };
        write_atomically(path, &serde_json::to_vec(&self.saved)?)
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("new");
    fs::write(&tmp, bytes)?;
    Ok(fs::rename(tmp, path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("delete-guard-{name}-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn large_or_majority_deletions_need_attention() {
        assert!(needs_attention(201, 10_000));
        assert!(!needs_attention(200, 10_000));
        assert!(needs_attention(11, 20));
        assert!(!needs_attention(10, 20));
        assert!(needs_attention(13, 25));
        assert!(!needs_attention(12, 25));
        // A small folder can be emptied without asking, but 19 of 20 is still too much.
        assert!(!needs_attention(19, 19));
        assert!(needs_attention(19, 20));
        assert!(!needs_attention(0, 0));
        assert!(!needs_attention(5, 21));
        // More than half always asks once the minimum size is reached.
        assert!(!needs_attention(10, 19));
        assert!(needs_attention(11, 21));
        assert!(needs_attention(100, 199));
    }

    #[test]
    fn choices_survive_a_restart() {
        let dir = scratch("restart");
        let file = dir.join("guard.json");
        let ids: Vec<Uuid> = (1u128..=3).map(Uuid::from_u128).collect();

        let mut guard = DeleteGuard::load(file.clone());
        guard.approve(ids.iter().copied()).unwrap();
        drop(guard);

        let mut reloaded = DeleteGuard::load(file.clone());
        assert!(ids.iter().all(|id| reloaded.is_approved(*id)));

        reloaded.put_back(ids.iter().copied()).unwrap();
        drop(reloaded);

        let mut reloaded = DeleteGuard::load(file.clone());
        assert!(ids.iter().all(|id| !reloaded.is_approved(*id)));
        assert_eq!(reloaded.put_back_ids().len(), ids.len());
        reloaded.clear_put_back().unwrap();

        let pending = HashSet::from([ids[0]]);
        reloaded.retain_pending(&pending).unwrap();
        assert!(!reloaded.is_approved(ids[0]));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn approved_choices_are_pruned_once_the_deletion_is_done() {
        let dir = scratch("prune");
        let file = dir.join("guard.json");
        let (one, two) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut guard = DeleteGuard::load(file.clone());
        guard.approve([one, two]).unwrap();
        guard.retain_pending(&HashSet::from([two])).unwrap();
        drop(guard);

        let reloaded = DeleteGuard::load(file.clone());
        assert!(!reloaded.is_approved(one));
        assert!(reloaded.is_approved(two));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn damaged_state_asks_again_instead_of_deleting() {
        let dir = scratch("damaged");
        let file = dir.join("guard.json");
        fs::write(&file, b"not json").unwrap();
        let guard = DeleteGuard::load(file.clone());
        assert!(guard.approved_ids().is_empty());
        assert!(guard.put_back_ids().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
