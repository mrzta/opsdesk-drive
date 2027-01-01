//! Decides how to make the local folder and the vault the same, and does it.
//!
//! Each run compares the vault with the folder. Every synced local item carries a [`Tag`] saying
//! which stored item it is and what it looked like when last synced, so the side that changed can
//! be told apart without a separate database.
//!
//! Rules that protect data:
//! - A stored item is deleted only when the user was seen deleting it, never merely because it is
//!   missing locally.
//! - A local item is deleted only when the server confirms its deletion and it has no edits.
//! - If both sides edited a file, both versions are kept.
//! - Many deletions at once, on this device or elsewhere, wait for the user's answer.
//! - A folder deleted here takes only that along which was in it here. With anything else in it, such as
//!   something new from another device, the folder comes back.
//! - After the server was put back from a backup, what only this device still has is stored again.

use std::{
    collections::{hash_map::Entry, HashMap, HashSet},
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::Result;
use drive_core::CHUNK_SIZE;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    delete_guard::{self, DeleteGuard, Held},
    ignore::Rules,
    names::{fold, free_name, is_ignored, is_shown_as, renamed_to},
    selective,
    settings::Settings,
    transfer::files_window,
    vault::{BatchUpload, ChangedDuringUpload, Conflict, Existence, FileStamp, Node, Vault},
};

/// Which stored item a local item is, and its state when last synced.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tag {
    pub id: Uuid,
    #[serde(rename = "v")]
    pub version: u64,
    #[serde(rename = "c")]
    pub content_version: u64,
    #[serde(rename = "p")]
    pub parent: Option<Uuid>,
    /// Local name, which can differ from the stored one (see [`crate::names`]).
    #[serde(rename = "n")]
    pub name: String,
}

impl Tag {
    fn new(node: &Node, local_name: &str) -> Self {
        Self {
            id: node.id,
            version: node.version,
            content_version: node.content_version(),
            parent: node.parent,
            name: local_name.to_string(),
        }
    }
}

/// Changes whenever a file is written to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Stamp {
    pub size: u64,
    pub modified: u64,
    /// Goes up with each write, also with one that leaves the size and the time as they were. 0 if the
    /// disk does not count them.
    pub writes: u64,
}

impl Stamp {
    /// Whether only the count differs, which tagging or renaming a file raises as well.
    pub fn is_like(&self, other: &Self) -> bool {
        (self.size, self.modified) == (other.size, other.modified)
    }
}

#[derive(Debug, Clone)]
pub struct LocalItem {
    /// Relative to the synced folder.
    pub path: PathBuf,
    pub is_dir: bool,
    /// `None` if this item has never been synced.
    pub tag: Option<Tag>,
    /// A synced file has been edited since.
    pub edited: bool,
}

/// The synced folder. Paths are relative to it.
pub trait LocalFolder {
    /// Everything in the folder, parents before children.
    fn scan(&self) -> Result<Vec<LocalItem>>;
    fn stamp(&self, path: &Path) -> Result<Stamp>;
    fn open(&self, path: &Path) -> Result<Box<dyn Read>>;
    /// Add an item from the vault. File contents are downloaded later, on demand.
    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()>;
    /// Point an unedited file at new contents in the vault.
    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()>;
    /// Store an item's tag. With a stamp, also clear its edited state if it still matches the
    /// stamp; without one, an edited file stays edited.
    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()>;
    /// From now on a file counts as changed here, although it came from the vault: that has other contents again.
    fn mark_edited(&self, path: &Path) -> Result<()>;
    fn rename(&self, from: &Path, to: &Path) -> Result<()>;
    /// Remove a file, or a folder if it is empty.
    fn remove(&self, path: &Path, tag: &Tag) -> Result<()>;
    /// Like [`Self::remove`], but a file that is here goes where the user can get it back from.
    fn recycle(&self, path: &Path, tag: &Tag) -> Result<()> {
        self.remove(path, tag)
    }
    /// Whether all of a file's contents are on this device.
    fn is_here(&self, path: &Path) -> bool;
    /// The version of the contents that a file had when the user deleted it, if that is known.
    fn deleted_contents(&self, _id: Uuid) -> Option<u64> {
        None
    }
    /// Whether this stored folder is one that is never shown here, whatever people choose. It goes along with a
    /// deleted folder that it is in.
    fn never_shows(&self, _folder: &Node) -> bool {
        false
    }
    /// Whether the user took this item out of the folder without that being part of this run yet.
    /// Asked before adding an item, which would otherwise undo a deletion made during the run.
    fn removed_by_user(&self, id: Uuid) -> bool;
    /// The tag last seen on the item at `path`, which now has none. Windows drops it when a
    /// program saves by overwriting the whole file.
    fn lost_tag(&self, path: &Path) -> Option<Tag>;
    /// When a file was last saved, in seconds since 1970.
    fn saved_at(&self, path: &Path) -> Option<i64>;
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct SyncStats {
    pub uploaded: u32,
    pub downloaded: u32,
    pub deleted: u32,
    pub conflicts_resolved: u32,
    pub conflicts_retry: u32,
    pub skipped_ignored: u32,
    pub skipped_in_use: u32,
    pub skipped_different_vault: u32,
    pub skipped_damaged: u32,
    pub errors: u32,
}

#[derive(Debug, Default)]
pub struct Report {
    /// What happened, in order, for the activity list.
    pub activity: Vec<String>,
    pub problems: Vec<String>,
    /// Something was left for the next run.
    pub again: bool,
    /// A folder that is to be left out is still here, because this run could not tell whether the server
    /// has all of it. The next one may.
    pub leave_out_later: bool,
    /// Deletions held back because too many were made at once, here or elsewhere.
    pub held_deletions: Option<Held>,
    /// Files that are only on this device, or were changed only here, because the person may look at the folder and
    /// no more.
    pub only_here: Vec<PathBuf>,
    /// Safe numeric counters for Event Viewer reporting.
    pub stats: SyncStats,
}

pub struct Engine<'a, F> {
    pub vault: &'a Vault,
    pub folder: &'a F,
}

struct PendingUpload {
    item: LocalItem,
    id: Uuid,
    parent: Option<Uuid>,
    version: u64,
    stored_name: String,
    stamp: Stamp,
    contents: Zeroizing<Vec<u8>>,
    quiet_conflict: bool,
    activity: String,
}

struct Run<'a, F> {
    vault: &'a Vault,
    folder: &'a F,
    remote: HashMap<Uuid, Node>,
    /// Stored folders that exist locally, by path.
    folder_ids: HashMap<PathBuf, Uuid>,
    /// Where each stored item is locally.
    local: HashMap<Uuid, LocalItem>,
    /// Remote items in folders hidden on this PC.
    hidden_nodes: HashSet<Uuid>,
    /// Built-in and user patterns for files that are not uploaded.
    rules: &'a Rules,
    uploads: Vec<PendingUpload>,
    /// Moved or renamed here by somebody who may not, so these go back to where they belong.
    undo: HashSet<Uuid>,
    /// Edited here by somebody who may not. They stay as they are.
    stay: HashSet<Uuid>,
    report: Report,
}

impl<F: LocalFolder> Engine<'_, F> {
    /// Bring both sides up to date. `deleted` holds items the user deleted locally, also those in a
    /// deleted folder. Each is removed from it once deleted from the vault, or if it is to stay there.
    ///
    /// Fails only if either side could not be read. Trouble with single items is in the report.
    pub fn sync(&self, deleted: &mut HashSet<Uuid>) -> Result<Report> {
        let rules = Rules::from_settings(&Settings::load());
        self.sync_with_rules(deleted, &DeleteGuard::memory(), &HashSet::new(), &rules)
    }

    /// Like [`Self::sync`], letting deletions the user approved through `guard`, and with folder
    /// ids in `hidden` left out of the local folder on this PC.
    pub fn sync_with(
        &self,
        deleted: &mut HashSet<Uuid>,
        guard: &DeleteGuard,
        hidden: &HashSet<Uuid>,
    ) -> Result<Report> {
        let rules = Rules::from_settings(&Settings::load());
        self.sync_with_rules(deleted, guard, hidden, &rules)
    }

    /// Like [`Self::sync_with`], with ignore rules already loaded from the settings file.
    pub fn sync_with_rules(
        &self,
        deleted: &mut HashSet<Uuid>,
        guard: &DeleteGuard,
        hidden: &HashSet<Uuid>,
        rules: &Rules,
    ) -> Result<Report> {
        self.sync_listed(self.vault.list()?, deleted, guard, hidden, rules)
    }

    /// Like [`Self::sync_with_rules`], with what [`Vault::list`] just returned.
    pub fn sync_listed(
        &self,
        listed: (HashMap<Uuid, Node>, usize),
        deleted: &mut HashSet<Uuid>,
        guard: &DeleteGuard,
        hidden: &HashSet<Uuid>,
        rules: &Rules,
    ) -> Result<Report> {
        self.sync_restored(listed, deleted, guard, hidden, rules, false)
    }

    /// Like [`Self::sync_listed`]. After the server `went_back`, because it was put back from a
    /// backup, neither its version numbers nor what it does not know say anything about what is
    /// newer. Then nothing that is on this device gives way to something older.
    pub fn sync_restored(
        &self,
        (remote, skipped): (HashMap<Uuid, Node>, usize),
        deleted: &mut HashSet<Uuid>,
        guard: &DeleteGuard,
        hidden: &HashSet<Uuid>,
        rules: &Rules,
        went_back: bool,
    ) -> Result<Report> {
        let items = self.folder.scan()?;
        let mut run = Run {
            vault: self.vault,
            folder: self.folder,
            remote,
            folder_ids: HashMap::new(),
            local: HashMap::new(),
            hidden_nodes: HashSet::new(),
            rules,
            uploads: Vec::new(),
            undo: HashSet::new(),
            stay: HashSet::new(),
            report: Report::default(),
        };
        if skipped > 0 {
            run.report.stats.skipped_damaged = run
                .report
                .stats
                .skipped_damaged
                .saturating_add(u32::try_from(skipped).unwrap_or(u32::MAX));
            run.report.problems.push(format!(
                "{skipped} stored item(s) are damaged or from an old version and are not shown"
            ));
        }

        let only_looks = self.vault.only_looks();
        if !only_looks {
            run.rescue_orphans();
            run.break_loops();
        }

        let mut untagged = Vec::new();
        let mut gone = Vec::new();
        for item in items {
            match &item.tag {
                Some(tag) if !run.local.contains_key(&tag.id) => {
                    // Also resolves the parents of items further down the scan.
                    if item.is_dir && run.remote.contains_key(&tag.id) {
                        run.folder_ids.insert(item.path.clone(), tag.id);
                    }
                    run.local.insert(tag.id, item);
                }
                // A second item with the same tag is a copy, so it is new.
                _ => untagged.push(item),
            }
        }

        let tree = selective::Tree::from_remote(&run.remote);
        let mut scanned: Vec<LocalItem> = run.local.values().cloned().collect();
        scanned.extend(untagged.iter().cloned());
        let later = selective::not_yet(&tree, hidden, &run.local, went_back);
        run.report.leave_out_later = !later.is_empty();
        let choice = selective::plan_with_rules(
            &tree,
            &hidden.difference(&later).copied().collect(),
            &run.local,
            &run.folder_ids,
            &scanned,
            run.rules,
        );
        for id in &choice.blocked {
            let path = run
                .local
                .get(id)
                .map(|item| item.path.clone())
                .or_else(|| run.remote.get(id).map(|node| PathBuf::from(&node.name)))
                .unwrap_or_default();
            run.report.again = true;
            run.report.problems.push(format!(
                "cannot hide {}: it has changes that are not uploaded yet",
                path.display()
            ));
        }
        run.hidden_nodes = choice.hidden_nodes.clone();
        selective::forget_hidden_deletes(deleted, &choice.hidden_nodes);
        run.hide_locally(&choice);

        if only_looks {
            // What was deleted here comes back.
            deleted.clear();
            run.only_look(untagged, guard, went_back);
            return Ok(run.report);
        }

        // Something still present was moved or restored, not deleted.
        deleted.retain(|id| !run.local.contains_key(id) && run.remote.contains_key(id));
        // Some programs save by writing a new file and deleting the old one. Store that as a new
        // version instead, which keeps the file's history.
        let mut unsaved_versions = HashSet::new();
        untagged.retain(|item| {
            let Some(id) = run.replaced_by(item, deleted) else {
                return true;
            };
            if run.add_version(item, id) {
                deleted.remove(&id);
            } else {
                unsaved_versions.insert(id);
            }
            false
        });
        run.delete_guarded(deleted, &unsaved_versions, guard);

        run.drop_twins();
        let mut known: Vec<LocalItem> = run.local.values().cloned().collect();
        known.sort_by_key(|item| item.path.components().count());
        for item in known {
            let tag = item.tag.clone().expect("only tagged items are known");
            match run.remote.get(&tag.id).cloned() {
                Some(node) if went_back => run.compare(&item, &tag, &node),
                Some(node) => run.push_changes(&item, &tag, &node),
                None if went_back && (item.is_dir || run.folder.is_here(&item.path)) => {
                    run.local.remove(&tag.id);
                    run.add_to_vault(&LocalItem { tag: None, ..item });
                }
                None => gone.push((item, tag)),
            }
        }
        run.flush_uploads();
        // A folder deleted elsewhere is needed again if it holds something not stored yet.
        // That includes files the user's patterns leave out: they exist nowhere else.
        let unsaved: HashSet<PathBuf> = untagged
            .iter()
            .filter(|item| !is_ignored(&file_name(&item.path)))
            .chain(gone.iter().map(|(item, _)| item).filter(|item| item.edited))
            .flat_map(|item| item.path.ancestors().map(Path::to_path_buf))
            .collect();
        let (mut kept, mut gone): (Vec<_>, Vec<_>) = gone
            .into_iter()
            .partition(|(item, _)| unsaved.contains(&item.path));
        kept.sort_by_key(|(item, _)| item.path.components().count());
        for (item, tag) in kept {
            run.store_again(&item, &tag);
        }
        untagged.sort_by_key(|item| item.path.components().count());
        for item in untagged {
            run.add_to_vault(&item);
        }
        run.flush_uploads();
        // Deepest first, so that folders are empty by the time they are removed.
        gone.sort_by_key(|(item, _)| std::cmp::Reverse(item.path.components().count()));
        run.remove_guarded(gone, guard);
        run.pull_changes(deleted);
        Ok(run.report)
    }
}

impl<F: LocalFolder> Run<'_, F> {
    /// For somebody who may look and no more: the folder becomes as it is on the server, but for what the person
    /// has written in it. That stays, and is told, as nobody else has it.
    fn only_look(&mut self, untagged: Vec<LocalItem>, guard: &DeleteGuard, went_back: bool) {
        let mut gone = Vec::new();
        for item in self.local.values().cloned().collect::<Vec<_>>() {
            let tag = item.tag.clone().expect("only tagged items are known");
            let node = self.remote.get(&tag.id).cloned();
            let same = |run: &Self, node: &Node| run.has_contents_of(&item.path, node);
            // After the server was put back from a backup, what is here can be newer, whatever the versions say.
            let is_newer = went_back
                && !item.edited
                && !item.is_dir
                && self.folder.is_here(&item.path)
                && node.as_ref().is_none_or(|node| tag.version >= node.version && !same(self, node));
            if is_newer {
                // Noted for the time after that, when the versions have gone on.
                let result = self.folder.mark_edited(&item.path);
                self.report.again |= self.attempt("keep", &item.path, result).is_none();
            }
            if item.edited || is_newer {
                // Somebody who may change files has stored the same.
                let stamp = self.folder.stamp(&item.path).ok();
                if let Some(node) = node.filter(|node| !is_newer && same(self, node)) {
                    let tag = Tag { content_version: node.content_version(), ..tag.clone() };
                    let result = self.folder.mark_synced(&item.path, &tag, stamp);
                    self.report.again |= self.attempt("link", &item.path, result).is_some();
                    self.stay.insert(tag.id);
                    continue;
                }
                self.report.only_here.push(item.path.clone());
                self.stay.insert(tag.id);
            } else if node.is_none() {
                gone.push((item, tag));
            } else if file_name(&item.path) != tag.name || self.parent_of(&item.path) != Some(tag.parent) {
                self.undo.insert(tag.id);
            }
        }
        for item in untagged.into_iter().filter(|item| !self.rules.should_skip(&item.path, item.is_dir, false)) {
            let name = file_name(&item.path);
            let same = self.parent_of(&item.path).and_then(|parent| self.same_item_in_vault(&item, parent, &name));
            if let Some(node) = same.filter(|node| item.is_dir || self.has_contents_of(&item.path, node)) {
                // Such as after installing again.
                let tag = Tag::new(&node, &name);
                let stamp = self.folder.stamp(&item.path).ok().filter(|_| !item.is_dir);
                let result = self.folder.mark_synced(&item.path, &tag, stamp);
                if self.attempt("link", &item.path, result).is_some() {
                    self.remember(&item, tag);
                }
            } else if !item.is_dir {
                self.report.only_here.push(item.path);
            }
        }
        self.report.only_here.sort();
        // Deepest first, so that folders are empty by the time they are removed.
        gone.sort_by_key(|(item, _)| std::cmp::Reverse(item.path.components().count()));
        // One with something in it that only this device has stays with that.
        let only_here = &self.report.only_here;
        gone.retain(|(item, _)| !item.is_dir || !only_here.iter().any(|path| path.starts_with(&item.path)));
        self.remove_guarded(gone, guard);
        self.pull_changes(&HashSet::new());
    }

    /// The stored folder containing `path`: `Some(None)` at the top level, `None` if that folder
    /// is not stored yet.
    fn parent_of(&self, path: &Path) -> Option<Option<Uuid>> {
        match path.parent() {
            Some(dir) if !dir.as_os_str().is_empty() => self.folder_ids.get(dir).copied().map(Some),
            _ => Some(None),
        }
    }

    /// Delete local removals from the vault, except a large batch no one approved yet.
    fn delete_guarded(
        &mut self,
        deleted: &mut HashSet<Uuid>,
        unsaved_versions: &HashSet<Uuid>,
        guard: &DeleteGuard,
    ) {
        let mut candidates: Vec<Uuid> = deleted
            .iter()
            .copied()
            .filter(|id| !unsaved_versions.contains(id) && self.remote.contains_key(id))
            .collect();
        // Stable order, so the same held batch is counted and shown on every run.
        candidates.sort();
        // Another device has stored something else in a file since it was deleted here.
        candidates.retain(|id| {
            let seen = self.folder.deleted_contents(*id);
            let changed = seen.is_some_and(|seen| {
                self.remote.get(id).is_some_and(|node| !node.is_dir() && node.content_version() != seen)
            });
            if changed {
                deleted.remove(id);
            }
            !changed
        });
        self.keep_half_deleted(deleted);
        candidates.retain(|id| deleted.contains(id));

        let (approved, unapproved): (Vec<Uuid>, Vec<Uuid>) = candidates
            .into_iter()
            .partition(|id| guard.is_approved(*id));

        let approved_affected = self.affected(&approved);
        let (already_approved, unapproved): (Vec<Uuid>, Vec<Uuid>) = unapproved
            .into_iter()
            .partition(|id| approved_affected.contains(id));
        let mut allowed: Vec<Uuid> = approved;
        allowed.extend(already_approved);

        if !unapproved.is_empty() {
            let unapproved_affected = self.affected(&unapproved);
            let mut all_affected = approved_affected.clone();
            all_affected.extend(&unapproved_affected);
            // Items this device knew about before the deletions: what is still present plus what
            // the pending deletions would remove.
            let known_locally = self
                .local
                .keys()
                .filter(|id| self.remote.contains_key(id))
                .count();
            let total = known_locally + all_affected.len();
            let deleted_count = unapproved_affected
                .difference(&approved_affected)
                .count();
            let lately = guard.lately();
            if delete_guard::needs_attention(deleted_count + lately, total + lately) {
                self.report.held_deletions = Some(Held {
                    ids: unapproved,
                    deleted: deleted_count,
                    total,
                    elsewhere: false,
                });
            } else {
                guard.note(deleted_count);
                allowed.extend(unapproved);
            }
        }

        // Folders before what is in them, which then goes along as one.
        let all: HashSet<Uuid> = allowed.iter().copied().collect();
        let is_inside = |node: &Node| node.parent.is_some_and(|parent| all.contains(&parent));
        allowed.sort_by_key(|id| (self.remote.get(id).is_some_and(is_inside), *id));
        let mut failed = HashSet::new();
        for id in allowed {
            // May already be gone, along with a folder deleted before it.
            if !self.remote.contains_key(&id) {
                deleted.remove(&id);
            } else if failed.contains(&id) {
                // The next run tries the folder again.
            } else if self.delete_stored(id) {
                deleted.remove(&id);
            } else {
                failed.extend(self.affected(&[id]));
            }
        }
    }

    /// Take folders out of `deleted` that hold something which was not deleted with them: it had not
    /// arrived here yet, is left out here, or was changed elsewhere since. Deleting such a folder would
    /// take that along, so it comes back with what is left in it.
    fn keep_half_deleted(&mut self, deleted: &mut HashSet<Uuid>) {
        let mut kept = HashSet::new();
        for node in self.remote.values() {
            let is_settled = deleted.contains(&node.id) || self.local.contains_key(&node.id);
            if is_settled || node.is_dir() && self.folder.never_shows(node) {
                continue;
            }
            let mut above = node.parent;
            while let Some(id) = above.filter(|id| deleted.remove(id)) {
                kept.insert(id);
                above = self.remote.get(&id).and_then(|folder| folder.parent);
            }
        }
        let tops = kept.iter().filter_map(|id| self.remote.get(id));
        let tops = tops.filter(|node| node.parent.is_none_or(|parent| !kept.contains(&parent)));
        let lines = tops.map(|node| format!("Kept {}: not all of it was on this device", node.name));
        self.report.activity.extend(lines);
    }

    /// Stored items by the folder they are in, without those that are still present locally.
    fn unlinked_children(&self) -> HashMap<Uuid, Vec<Uuid>> {
        let mut children: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
        for node in self.remote.values() {
            if let Some(parent) = node.parent
                && !self.local.contains_key(&node.id)
            {
                children.entry(parent).or_default().push(node.id);
            }
        }
        children
    }

    /// Every stored item that deleting `roots` would remove, using the same rules as
    /// [`Self::delete_stored`].
    fn affected(&self, roots: &[Uuid]) -> HashSet<Uuid> {
        let children = self.unlinked_children();
        let mut affected = HashSet::new();
        let mut next = roots.to_vec();
        while let Some(id) = next.pop() {
            if !self.remote.contains_key(&id) || !affected.insert(id) {
                continue;
            }
            next.extend(children.get(&id).into_iter().flatten());
        }
        affected
    }

    /// Move items whose folder was deleted without them to the top level, so they stay reachable.
    fn rescue_orphans(&mut self) {
        let orphans: Vec<Node> = self
            .remote
            .values()
            .filter(|n| n.parent.is_some_and(|p| !self.remote.contains_key(&p)))
            .cloned()
            .collect();
        for node in orphans {
            let path = PathBuf::from(&node.name);
            let result = self.vault.existence(node.parent.expect("orphans had a parent"));
            if self.attempt("check", &path, result) == Some(Existence::Deleted) {
                let result = self.vault.relocate(&node, None, &node.name);
                if let Some(node) = self.attempt("restore", &path, result) {
                    self.remote.insert(node.id, node);
                }
            }
        }
    }

    /// Two devices can each move a folder into the other's at the same time. Nothing leads to
    /// such folders any more, so move one of them to the top level.
    fn break_loops(&mut self) {
        let mut checked = HashSet::new();
        let mut loops = Vec::new();
        for start in self.remote.keys() {
            let mut trail = Vec::new();
            let mut next = Some(*start);
            while let Some(node) = next.and_then(|id| self.remote.get(&id)) {
                if !checked.insert(node.id) {
                    // Either known to be fine, or this walk has come back to where it was.
                    if let Some(at) = trail.iter().position(|id| *id == node.id) {
                        loops.extend(trail[at..].iter().min().copied());
                    }
                    break;
                }
                trail.push(node.id);
                next = node.parent;
            }
        }
        for id in loops {
            let node = self.remote[&id].clone();
            let result = self.vault.relocate(&node, None, &node.name);
            if result.as_ref().is_err_and(|err| err.is::<Conflict>()) {
                // Another device was first.
                self.report.stats.conflicts_retry =
                    self.report.stats.conflicts_retry.saturating_add(1);
                self.report.again = true;
            } else if let Some(node) = self.attempt("restore", Path::new(&node.name), result) {
                self.remote.insert(id, node);
            }
        }
    }

    /// Run one step for one item, turning failures into something to show and try again.
    fn attempt<T>(&mut self, what: &str, path: &Path, result: Result<T>) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(err) => {
                self.report.again = true;
                if in_use(&err) {
                    self.report.stats.skipped_in_use =
                        self.report.stats.skipped_in_use.saturating_add(1);
                } else if !err.is::<ChangedDuringUpload>() {
                    self.report.stats.errors = self.report.stats.errors.saturating_add(1);
                    let line = format!("could not {what} {}: {err:#}", path.display());
                    self.report.problems.push(line);
                }
                None
            }
        }
    }

    fn upload(
        &mut self,
        item: &LocalItem,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        stored_name: &str,
    ) -> Result<Node> {
        let stamp = self.folder.stamp(&item.path)?;
        self.upload_stamped(item, id, parent, version, stored_name, stamp)
    }

    #[allow(clippy::too_many_arguments)]
    fn upload_stamped(
        &mut self,
        item: &LocalItem,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        stored_name: &str,
        stamp: Stamp,
    ) -> Result<Node> {
        let path = &item.path;
        let contents = self.folder.open(path)?;
        let unchanged = || self.folder.stamp(path).is_ok_and(|now| now == stamp);
        let source = path.to_string_lossy().into_owned();
        let file_stamp = FileStamp {
            size: stamp.size,
            modified: stamp.modified,
        };
        let node = self.vault.put_file_resumable(
            id,
            parent,
            version,
            stored_name,
            self.remote.get(&id).filter(|_| version > 1).map(Node::marks).unwrap_or_default(),
            contents,
            unchanged,
            Some((&source, file_stamp)),
        )?;
        let tag = Tag::new(&node, &file_name(path));
        self.finish_upload(path, &node, &tag, stamp)?;
        // Not before it is tagged, or `pull_changes` would take it for a new item and download it
        // next to the local one. The next run links the two.
        // A resumed new upload keeps the node id from the first attempt.
        self.remote.insert(node.id, node.clone());
        self.remember(item, tag);
        Ok(node)
    }

    /// Tag a file that was just uploaded. A new one the user deleted meanwhile had no tag yet, so
    /// that deletion went unreported: move it to the trash rather than bring it back.
    fn finish_upload(&self, path: &Path, node: &Node, tag: &Tag, stamp: Stamp) -> Result<()> {
        let result = self.folder.mark_synced(path, tag, Some(stamp));
        let gone = || {
            self.folder.stamp(path).is_err_and(|err| {
                err.downcast_ref::<std::io::Error>()
                    .is_some_and(|err| err.kind() == std::io::ErrorKind::NotFound)
            })
        };
        if result.is_err() && node.version == 1 && gone() {
            self.vault.delete(node.id)?;
            return Err(ChangedDuringUpload.into());
        }
        result
    }

    /// Send a small local file through the batch. Large files keep the single-file path, which
    /// already transfers chunks in parallel and can resume.
    #[allow(clippy::too_many_arguments)]
    fn queue_upload(
        &mut self,
        item: &LocalItem,
        id: Uuid,
        parent: Option<Uuid>,
        version: u64,
        stored_name: &str,
        quiet_conflict: bool,
        activity: String,
    ) {
        let path = &item.path;
        let stamp = match self.folder.stamp(path) {
            Ok(stamp) => stamp,
            Err(err) => {
                self.note_upload(item, quiet_conflict, activity, Err(err));
                return;
            }
        };
        if stamp.size > CHUNK_SIZE as u64 {
            let result = self
                .upload_stamped(item, id, parent, version, stored_name, stamp)
                .map(drop);
            self.note_upload(item, quiet_conflict, activity, result);
            return;
        }
        let read = (|| -> Result<Zeroizing<Vec<u8>>> {
            let mut reader = self.folder.open(path)?;
            let mut contents = Zeroizing::new(Vec::with_capacity(stamp.size as usize));
            reader
                .by_ref()
                .take(CHUNK_SIZE as u64 + 1)
                .read_to_end(&mut contents)?;
            Ok(contents)
        })();
        let contents = match read {
            Ok(contents) if contents.len() <= CHUNK_SIZE => contents,
            Ok(_) => {
                let result = self.upload(item, id, parent, version, stored_name).map(drop);
                self.note_upload(item, quiet_conflict, activity, result);
                return;
            }
            Err(err) => {
                self.note_upload(item, quiet_conflict, activity, Err(err));
                return;
            }
        };
        self.uploads.push(PendingUpload {
            item: item.clone(),
            id,
            parent,
            version,
            stored_name: stored_name.to_string(),
            stamp,
            contents,
            quiet_conflict,
            activity,
        });
        if self.uploads.len() >= files_window() {
            self.flush_uploads();
        }
    }

    fn flush_uploads(&mut self) {
        if self.uploads.is_empty() {
            return;
        }
        let pending = std::mem::take(&mut self.uploads);
        let (folder, remote) = (self.folder, &self.remote);
        let mut details = Vec::with_capacity(pending.len());
        let jobs: Vec<BatchUpload<_>> = pending
            .into_iter()
            .map(|upload| {
                let PendingUpload {
                    item,
                    id,
                    parent,
                    version,
                    stored_name,
                    stamp,
                    contents,
                    quiet_conflict,
                    activity,
                } = upload;
                let path = item.path.clone();
                let unchanged = move || folder.stamp(&path).is_ok_and(|now| now == stamp);
                details.push((item, stamp, quiet_conflict, activity));
                BatchUpload {
                    id,
                    parent,
                    version,
                    name: stored_name,
                    marks: remote.get(&id).filter(|_| version > 1).map(Node::marks).unwrap_or_default(),
                    contents,
                    unchanged,
                }
            })
            .collect();
        let results = self.vault.put_files(jobs);
        for ((item, stamp, quiet_conflict, activity), result) in details.into_iter().zip(results) {
            let result = result.and_then(|node| {
                let tag = Tag::new(&node, &file_name(&item.path));
                self.finish_upload(&item.path, &node, &tag, stamp)?;
                self.remote.insert(node.id, node);
                self.remember(&item, tag);
                Ok(())
            });
            self.note_upload(&item, quiet_conflict, activity, result);
        }
    }

    fn note_upload(
        &mut self,
        item: &LocalItem,
        quiet_conflict: bool,
        activity: String,
        result: Result<()>,
    ) {
        if quiet_conflict && result.as_ref().is_err_and(|err| err.is::<Conflict>()) {
            self.report.stats.conflicts_retry =
                self.report.stats.conflicts_retry.saturating_add(1);
            self.report.again = true;
            return;
        }
        if self.attempt("upload", &item.path, result).is_some() {
            self.report.stats.uploaded = self.report.stats.uploaded.saturating_add(1);
            self.report.activity.push(activity);
        }
    }

    fn remember(&mut self, item: &LocalItem, tag: Tag) {
        if item.is_dir {
            self.folder_ids.insert(item.path.clone(), tag.id);
        }
        let item = LocalItem {
            edited: false,
            tag: Some(tag.clone()),
            ..item.clone()
        };
        self.local.insert(tag.id, item);
    }

    /// After the server was put back from a backup: what is on this device can be newer, whatever the
    /// versions say.
    fn compare(&mut self, item: &LocalItem, tag: &Tag, node: &Node) {
        let gone_there = tag.version > node.version;
        let settled = item.is_dir && !gone_there || !item.is_dir && !self.folder.is_here(&item.path);
        if item.edited || settled {
            return self.push_changes(item, tag, node);
        }
        let name = file_name(&item.path);
        let Some(parent) = self.parent_of(&item.path) else {
            self.report.again = true;
            return;
        };
        // The backup is older than the last name and place that this device knows.
        let same_name = is_shown_as(&node.name, &name);
        let moved = gone_there && (parent != node.parent || !same_name);
        let stored_name = if same_name { node.name.clone() } else { name.clone() };
        if item.is_dir || self.has_contents_of(&item.path, node) {
            if !gone_there {
                return self.push_changes(item, tag, node);
            }
            self.flush_uploads();
            let now = if moved { self.vault.relocate(node, parent, &stored_name) } else { Ok(node.clone()) };
            let result = now.and_then(|node| {
                let known = Tag::new(&node, &name);
                self.folder.mark_synced(&item.path, &known, None)?;
                Ok((node, known))
            });
            if let Some((node, tag)) = self.attempt("restore", &item.path, result) {
                self.remote.insert(node.id, node);
                self.remember(item, tag);
            }
            return;
        }
        self.flush_uploads();
        self.newest_wins(item, tag, node, moved.then_some((parent, stored_name)));
    }

    /// Send an edit, rename or move of an already stored item to the vault.
    fn push_changes(&mut self, item: &LocalItem, tag: &Tag, node: &Node) {
        let name = file_name(&item.path);
        let Some(parent) = self.parent_of(&item.path) else {
            self.report.again = true;
            return;
        };
        if node.version != tag.version {
            self.flush_uploads();
            // Changed in the vault too. `pull_changes` applies that, unless it would discard edits.
            if item.edited && node.content_version() != tag.content_version {
                // Also the case if an upload finished but recording it here did not.
                let stamp = self.folder.stamp(&item.path).ok();
                if self.has_contents_of(&item.path, node) {
                    let tag = Tag {
                        content_version: node.content_version(),
                        ..tag.clone()
                    };
                    let result = self.folder.mark_synced(&item.path, &tag, stamp);
                    if self.attempt("link", &item.path, result).is_some() {
                        self.remember(item, tag);
                    }
                    self.report.again = true;
                    return;
                }
                let moved = name != tag.name || parent != tag.parent;
                let moved_to = moved.then(|| (parent, renamed_to(&node.name, &tag.name, &name)));
                self.newest_wins(item, tag, node, moved_to);
            } else if item.edited {
                // Only renamed or moved there: apply that first, then upload the edit.
                self.report.again = true;
            }
            return;
        }
        let moved = name != tag.name || parent != tag.parent;
        // Only the built-in names: the user's patterns must not hold up something already stored.
        if moved && is_ignored(&name) {
            // Programs briefly rename the original while saving a new version. On Linux the next change in the
            // folder leads to another run by itself, also if the file is to keep this name.
            self.flush_uploads();
            self.report.again |= cfg!(not(target_os = "linux"));
            return;
        }
        // Keep the stored name if only its Windows form, or that form's case, is what we see.
        let stored_name = &renamed_to(&node.name, &tag.name, &name);
        if item.edited {
            self.queue_upload(
                item,
                node.id,
                parent,
                node.version + 1,
                stored_name,
                true,
                format!("Updated {name}"),
            );
        } else if moved {
            self.flush_uploads();
            let result = self.vault.relocate(node, parent, stored_name).and_then(|node| {
                let tag = Tag::new(&node, &name);
                self.folder.mark_synced(&item.path, &tag, None)?;
                Ok((node, tag))
            });
            if let Some((node, tag)) = self.attempt("move", &item.path, result) {
                self.remote.insert(node.id, node);
                self.remember(item, tag);
                self.report.activity.push(format!("Moved {name}"));
            }
        }
    }

    /// Changed here and in the vault: one file, showing whichever was saved last. The other is
    /// kept in its version history, so there is never a second copy to sort out.
    fn newest_wins(&mut self, item: &LocalItem, tag: &Tag, node: &Node, moved_to: Option<(Option<Uuid>, String)>) {
        let name = file_name(&item.path);
        let saved_at = self.folder.saved_at(&item.path);
        let moved = moved_to.is_some();
        let (parent, stored_name) = moved_to.unwrap_or_else(|| (node.parent, node.name.clone()));
        let result = self
            .upload(item, node.id, parent, node.version + 1, &stored_name)
            .and_then(|stored| {
                if !moved {
                    // It may have been renamed or moved there: `pull_changes` applies that next.
                    let tag = Tag {
                        content_version: stored.content_version(),
                        ..tag.clone()
                    };
                    self.folder.mark_synced(&item.path, &tag, None)?;
                    self.remember(item, tag);
                }
                if saved_at.is_some_and(|at| at < node.updated_at) {
                    let newest = self.vault.bring_back(node, &stored)?;
                    self.remote.insert(newest.id, newest);
                }
                Ok(())
            });
        if result.as_ref().is_err_and(|err| err.is::<Conflict>()) {
            // Another device was first.
            self.report.stats.conflicts_retry =
                self.report.stats.conflicts_retry.saturating_add(1);
            self.report.again = true;
        } else if self.attempt("upload", &item.path, result).is_some() {
            self.report.stats.uploaded = self.report.stats.uploaded.saturating_add(1);
            self.report.stats.conflicts_resolved =
                self.report.stats.conflicts_resolved.saturating_add(1);
            self.report.activity.push(format!(
                "{name} was changed in two places; the older one is in its version history"
            ));
        }
    }

    /// Move the spare one of two stored files with the same name, place and contents to the trash.
    fn drop_twins(&mut self) {
        let mut kept: HashMap<(Option<Uuid>, &str, &str), &Node> = HashMap::new();
        let mut spare = Vec::new();
        let mut files: Vec<&Node> = self.remote.values().filter(|node| !node.is_dir()).collect();
        // Every device has to choose the same one.
        files.sort_by_key(|node| (!node.is_marked(), node.id));
        for node in files {
            let Some(hash) = node.blake3_hash() else { continue };
            match kept.entry((node.parent, &node.name, hash)) {
                Entry::Vacant(entry) => _ = entry.insert(node),
                Entry::Occupied(_) => {
                    let edited = self.local.get(&node.id).is_some_and(|item| item.edited);
                    if !node.is_marked() && !edited && !self.hidden_nodes.contains(&node.id) {
                        spare.push((node.id, PathBuf::from(&node.name)));
                    }
                }
            }
        }
        for (id, name) in spare {
            let result = self.vault.delete(id);
            if self.attempt("tidy", &name, result).is_some() {
                self.remote.remove(&id);
            }
        }
    }

    /// The deleted file whose place a new one took.
    fn replaced_by(&self, item: &LocalItem, deleted: &HashSet<Uuid>) -> Option<Uuid> {
        let name = file_name(&item.path);
        if item.is_dir || self.rules.ignores(&item.path, false) {
            return None;
        }
        let parent = self.parent_of(&item.path)?;
        // The local name may be the Windows form of the stored one, which `add_version` keeps.
        deleted
            .iter()
            .filter_map(|id| self.remote.get(id))
            .filter(|n| !n.is_dir() && n.parent == parent && is_shown_as(&n.name, &name))
            .min_by_key(|n| n.name != name)
            .map(|n| n.id)
    }

    fn add_version(&mut self, item: &LocalItem, id: Uuid) -> bool {
        let node = self.remote[&id].clone();
        let result = self.upload(item, id, node.parent, node.version + 1, &node.name);
        if self.attempt("upload", &item.path, result).is_none() {
            return false;
        }
        self.report.stats.uploaded = self.report.stats.uploaded.saturating_add(1);
        self.report.activity.push(format!("Updated {}", node.name));
        true
    }

    fn add_to_vault(&mut self, item: &LocalItem) {
        let name = file_name(&item.path);
        if self
            .rules
            .should_skip(&item.path, item.is_dir, item.tag.is_some())
        {
            self.report.stats.skipped_ignored =
                self.report.stats.skipped_ignored.saturating_add(1);
            return;
        }
        let Some(parent) = self.parent_of(&item.path) else {
            self.report.again = true;
            return;
        };
        if let Some(node) = self.same_item_in_vault(item, parent, &name) {
            let tag = Tag::new(&node, &name);
            if !item.is_dir && !self.has_contents_of(&item.path, &node) {
                self.flush_uploads();
                let lost = self.folder.lost_tag(&item.path);
                if lost.is_some_and(|lost| {
                    lost.id == node.id && lost.content_version == node.content_version()
                }) {
                    // Saved by overwriting it, and unchanged elsewhere.
                    self.add_version(item, node.id);
                } else {
                    self.newest_wins(item, &tag, &node, None);
                }
                return;
            }
            let stamp = self.folder.stamp(&item.path).ok().filter(|_| !item.is_dir);
            let result = self.folder.mark_synced(&item.path, &tag, stamp);
            if self.attempt("link", &item.path, result).is_some() {
                self.remember(item, tag);
            }
            return;
        }
        let id = Uuid::new_v4();
        if !item.is_dir {
            self.queue_upload(
                item,
                id,
                parent,
                1,
                &name,
                false,
                format!("Added {name}"),
            );
            return;
        }
        self.flush_uploads();
        let result = self.vault.put_folder(id, parent, &name).and_then(|node| {
            let tag = Tag::new(&node, &name);
            self.folder.mark_synced(&item.path, &tag, None)?;
            self.remote.insert(id, node);
            self.remember(item, tag);
            Ok(())
        });
        if self.attempt("upload", &item.path, result).is_some() {
            self.report.stats.uploaded = self.report.stats.uploaded.saturating_add(1);
            self.report.activity.push(format!("Added {name}"));
        }
    }

    /// The stored item of that name, which has no tag here, for example after reinstalling. Linking
    /// the two avoids storing everything twice.
    fn same_item_in_vault(
        &self,
        item: &LocalItem,
        parent: Option<Uuid>,
        name: &str,
    ) -> Option<Node> {
        // An exact match first, then a stored name that Windows has to show as this one.
        self.remote
            .values()
            .filter(|node| {
                node.parent == parent
                    && is_shown_as(&node.name, name)
                    && node.is_dir() == item.is_dir
                    && !self.local.contains_key(&node.id)
                    && !self.hidden_nodes.contains(&node.id)
            })
            .min_by_key(|node| (node.name != name, node.id))
            .cloned()
    }

    fn has_contents_of(&self, path: &Path, node: &Node) -> bool {
        let hash = || {
            let mut hasher = blake3::Hasher::new();
            std::io::copy(&mut self.folder.open(path).ok()?, &mut hasher).ok()?;
            Some(hasher.finalize().to_hex().to_string())
        };
        self.folder.stamp(path).is_ok_and(|s| s.size == node.size())
            && hash().as_deref() == node.blake3_hash()
    }

    /// Delete an item and everything in it from the vault.
    fn delete_stored(&mut self, id: Uuid) -> bool {
        let children = match self.remote.get(&id) {
            Some(node) if !node.is_dir() => HashMap::new(),
            _ => self.unlinked_children(),
        };
        let mut doomed = vec![id];
        let mut seen = HashSet::from([id]);
        let mut next = 0;
        while next < doomed.len() {
            let parent = doomed[next];
            // Something moved out of the folder before it was deleted must survive.
            let inside = children.get(&parent).into_iter().flatten();
            doomed.extend(inside.filter(|id| seen.insert(**id)));
            next += 1;
        }
        let name = self.remote.get(&id).map_or(String::new(), |n| n.name.clone());
        for id in doomed.into_iter().rev() {
            let result = match self.remote.get(&id) {
                Some(node) => self.vault.delete_seen(node),
                None => self.vault.delete(id),
            };
            if result.as_ref().is_err_and(|err| err.is::<Conflict>()) {
                // Another device has just changed it, so it stays, and the folder that it is in.
                self.report.stats.conflicts_retry = self.report.stats.conflicts_retry.saturating_add(1);
                self.report.again = true;
                return true;
            }
            if self.attempt("delete", Path::new(&name), result).is_none() {
                return false;
            }
            self.remote.remove(&id);
        }
        self.report.stats.deleted = self.report.stats.deleted.saturating_add(1);
        self.report.activity.push(format!("Deleted {name}"));
        true
    }

    /// Whether the server confirms that a local item was deleted from the vault.
    fn is_deleted(&mut self, item: &LocalItem, tag: &Tag) -> bool {
        let existence = self.vault.existence(tag.id);
        let existence = self.attempt("check", &item.path, existence);
        if existence == Some(Existence::Unknown) {
            self.report.stats.skipped_different_vault =
                self.report.stats.skipped_different_vault.saturating_add(1);
            self.report.problems.push(format!(
                "{} belongs to a different vault and was left alone",
                item.path.display()
            ));
        }
        existence == Some(Existence::Deleted)
    }

    /// Store a deleted item as a new one, because it has local changes.
    fn store_again(&mut self, item: &LocalItem, tag: &Tag) {
        if self.is_deleted(item, tag) {
            self.local.remove(&tag.id);
            self.add_to_vault(&LocalItem {
                tag: None,
                ..item.clone()
            });
        }
    }

    /// Remove hidden folders and their contents from this PC. They stay in the vault.
    fn hide_locally(&mut self, plan: &selective::Plan) {
        let to_hide = selective::hidden_local(plan, &self.local);
        let mut items: Vec<LocalItem> = to_hide
            .iter()
            .filter_map(|id| self.local.get(id).cloned())
            .collect();
        // Deepest first, so every folder is empty by the time it is removed.
        items.sort_by_key(|item| std::cmp::Reverse(item.path.components().count()));
        let mut failed: Vec<PathBuf> = Vec::new();
        for item in items {
            if failed
                .iter()
                .any(|path| path != &item.path && path.starts_with(&item.path))
            {
                self.report.again = true;
                continue;
            }
            let tag = item.tag.clone().expect("known items have tags");
            let result = self.folder.remove(&item.path, &tag);
            if self.attempt("hide", &item.path, result).is_none() {
                failed.push(item.path.clone());
                continue;
            }
            self.local.remove(&tag.id);
            if item.is_dir {
                self.folder_ids.retain(|_, id| *id != tag.id);
            }
            if plan.hidden_roots.contains(&tag.id) {
                self.report
                    .activity
                    .push(format!("Hidden {}", tag.name));
            }
        }
    }

    /// Remove what was deleted elsewhere, except a large batch no one approved yet. Only the server
    /// says so, and this device may have the last copies.
    fn remove_guarded(&mut self, gone: Vec<(LocalItem, Tag)>, guard: &DeleteGuard) {
        let mut confirmed = Vec::new();
        for (item, tag) in gone {
            if self.is_deleted(&item, &tag) {
                confirmed.push((item, tag));
            }
        }
        let (kept, mut confirmed): (Vec<_>, Vec<_>) =
            confirmed.into_iter().partition(|(_, tag)| guard.keeps(tag.id));
        // Folders before what is in them.
        for (item, tag) in kept.into_iter().rev() {
            self.local.remove(&tag.id);
            if item.is_dir || self.folder.is_here(&item.path) {
                self.add_to_vault(&LocalItem { tag: None, ..item });
            } else {
                confirmed.push((item, tag));
            }
        }
        self.flush_uploads();

        let here = |item: &LocalItem| !item.is_dir && self.folder.is_here(&item.path);
        let waiting: Vec<&(LocalItem, Tag)> =
            confirmed.iter().filter(|(item, tag)| !guard.is_approved(tag.id) && here(item)).collect();
        let lately = guard.lately();
        if delete_guard::needs_attention(waiting.len() + lately, self.local.len() + lately) {
            // One question at a time.
            if self.report.held_deletions.is_none() {
                self.report.held_deletions = Some(Held {
                    ids: confirmed.iter().map(|(_, tag)| tag.id).collect(),
                    deleted: waiting.len(),
                    total: self.local.len(),
                    elsewhere: true,
                });
            }
            return;
        }
        guard.note(waiting.len());
        for (item, tag) in confirmed {
            self.remove_locally(&item, &tag);
        }
    }

    /// Remove a local item that was deleted from the vault.
    fn remove_locally(&mut self, item: &LocalItem, tag: &Tag) {
        let result = self.folder.recycle(&item.path, tag);
        if item.is_dir && result.is_err() {
            // Something in it was moved elsewhere, which `pull_changes` has yet to do.
            self.report.again = true;
        } else if self.attempt("remove", &item.path, result).is_some() {
            self.local.remove(&tag.id);
            self.report.stats.deleted = self.report.stats.deleted.saturating_add(1);
            self.report.activity.push(format!("Removed {}", tag.name));
        }
    }

    /// Apply additions, edits, renames and moves from the vault, top level first.
    fn pull_changes(&mut self, deleted: &HashSet<Uuid>) {
        let mut children: HashMap<Option<Uuid>, Vec<Node>> = HashMap::new();
        for node in self.remote.values() {
            children.entry(node.parent).or_default().push(node.clone());
        }
        let mut taken: HashMap<PathBuf, HashSet<String>> = HashMap::new();
        for item in self.folder.scan().unwrap_or_default() {
            let dir = item.path.parent().unwrap_or(Path::new("")).to_path_buf();
            let names = taken.entry(dir).or_default();
            names.insert(fold(&file_name(&item.path)));
        }

        let mut queue = vec![(None, PathBuf::new())];
        while let Some((parent, dir)) = queue.pop() {
            let mut nodes = children.remove(&parent).unwrap_or_default();
            nodes.sort_by_key(|node| node.id);
            for node in nodes {
                if deleted.contains(&node.id) || self.hidden_nodes.contains(&node.id) {
                    continue;
                }
                let names = taken.entry(dir.clone()).or_default();
                let path = match self.local.get(&node.id).cloned() {
                    None if self.folder.removed_by_user(node.id) => {
                        self.report.again = true;
                        continue;
                    }
                    None => {
                        let name = free_name(&node.name, names);
                        let path = dir.join(&name);
                        let tag = Tag::new(&node, &name);
                        let result = self.folder.create(&path, &node, &tag);
                        if self.attempt("add", &path, result).is_none() {
                            continue;
                        }
                        self.report.stats.downloaded =
                            self.report.stats.downloaded.saturating_add(1);
                        names.insert(fold(&name));
                        path
                    }
                    Some(item) => {
                        let tag = item.tag.clone().expect("known items have tags");
                        let as_stored = tag.version == node.version && !self.undo.contains(&node.id);
                        if as_stored || self.stay.contains(&node.id) {
                            item.path
                        } else {
                            match self.pull_one(&item, &tag, &node, &dir, names) {
                                Some(path) => path,
                                None => continue,
                            }
                        }
                    }
                };
                if node.is_dir() {
                    queue.push((Some(node.id), path));
                }
            }
        }
    }

    fn pull_one(
        &mut self,
        item: &LocalItem,
        tag: &Tag,
        node: &Node,
        dir: &Path,
        names: &mut HashSet<String>,
    ) -> Option<PathBuf> {
        let current = file_name(&item.path);
        let in_place = item.path.parent().unwrap_or(Path::new("")) == dir;
        // The local name can carry a number, so compare against the name it would get afresh.
        if in_place {
            names.remove(&fold(&current));
        }
        // Where every name is possible, one that Windows cannot have stays as it is.
        let keeps_name = cfg!(not(windows)) && current == node.name && !names.contains(&fold(&current));
        let name = if keeps_name { current } else { free_name(&node.name, names) };
        names.insert(fold(&name));
        let path = dir.join(&name);
        let new_tag = Tag::new(node, &name);
        let result = (|| {
            if path != item.path {
                self.folder.rename(&item.path, &path)?;
            }
            // The same contents can be stored anew, such as for a link. Those here then stay.
            let same = || !item.edited && self.folder.is_here(&path) && self.has_contents_of(&path, node);
            if node.content_version() != tag.content_version && !same() {
                self.folder.replace(&path, node, &new_tag)
            } else {
                self.folder.mark_synced(&path, &new_tag, None)
            }
        })();
        self.attempt("update", &item.path, result)?;
        if path != item.path && item.is_dir {
            // What is inside moved along. The next run looks at it again.
            for inner in self.local.values_mut() {
                if let Ok(rest) = inner.path.strip_prefix(&item.path) {
                    inner.path = path.join(rest);
                }
            }
            self.report.again = true;
        }
        self.report.stats.downloaded = self.report.stats.downloaded.saturating_add(1);
        self.report.activity.push(format!("Updated {name}"));
        (path == item.path || !item.is_dir).then_some(path)
    }
}

/// Another program has the file open and does not share it.
pub(crate) fn in_use(err: &anyhow::Error) -> bool {
    const SHARING_VIOLATION: i32 = 32;
    const LOCK_VIOLATION: i32 = 33;
    cfg!(windows)
        && err.chain().any(|cause| {
            cause
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::raw_os_error)
                .is_some_and(|code| [SHARING_VIOLATION, LOCK_VIOLATION].contains(&code))
        })
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
