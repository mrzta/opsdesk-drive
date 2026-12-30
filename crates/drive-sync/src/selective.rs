//! Choosing which stored folders appear in this PC's local folder.
//!
//! The choice is a set of stored folder ids kept on this PC. Hiding a folder removes its local
//! copy and stops the folder and everything below it from being pulled down, but never deletes
//! anything from the vault. A folder with local changes that have not been uploaded yet is left
//! visible so that hiding can never discard a file.

use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{engine::LocalItem, ignore::Rules, vault::Node};

/// Folder ids hidden on this PC. Missing or empty means every folder is shown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Selection {
    #[serde(default)]
    hidden: HashSet<Uuid>,
}

impl Selection {
    pub fn from_hidden(hidden: HashSet<Uuid>) -> Self {
        Self { hidden }
    }

    pub fn hidden(&self) -> &HashSet<Uuid> {
        &self.hidden
    }

    pub fn load(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let tmp = path.with_extension("new");
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(tmp, path)?;
        Ok(())
    }
}

/// The parent links and folders of the live vault tree.
#[derive(Debug, Clone, Default)]
pub struct Tree {
    parents: HashMap<Uuid, Option<Uuid>>,
    folders: HashSet<Uuid>,
}

impl Tree {
    pub fn from_remote(remote: &HashMap<Uuid, Node>) -> Self {
        Self {
            parents: remote.values().map(|node| (node.id, node.parent)).collect(),
            folders: remote
                .values()
                .filter(|node| node.is_dir())
                .map(|node| node.id)
                .collect(),
        }
    }
}

/// What applying the choice to one sync does.
#[derive(Debug, Default)]
pub struct Plan {
    /// Selected folders that will be hidden now.
    pub hidden_roots: HashSet<Uuid>,
    /// Every remote node hidden by those folders, including the folders and all contents.
    pub hidden_nodes: HashSet<Uuid>,
    /// Selected folders left visible because they still have local changes to upload.
    pub blocked: Vec<Uuid>,
}

/// Decide which remote nodes are hidden, and which selected folders must wait for an upload.
pub fn plan(
    tree: &Tree,
    selected: &HashSet<Uuid>,
    local: &HashMap<Uuid, LocalItem>,
    folder_ids: &HashMap<PathBuf, Uuid>,
    scanned: &[LocalItem],
) -> Plan {
    plan_with_rules(
        tree,
        selected,
        local,
        folder_ids,
        scanned,
        &Rules::default(),
    )
}

/// Like [`plan`], with the ignore rules from the settings file.
pub fn plan_with_rules(
    tree: &Tree,
    selected: &HashSet<Uuid>,
    local: &HashMap<Uuid, LocalItem>,
    folder_ids: &HashMap<PathBuf, Uuid>,
    scanned: &[LocalItem],
    rules: &Rules,
) -> Plan {
    let children = children_of(tree);
    let candidates: HashSet<Uuid> = selected
        .iter()
        .copied()
        .filter(|id| tree.folders.contains(id))
        .collect();
    let mut hidden_roots = HashSet::new();
    let mut blocked = Vec::new();
    for id in candidates {
        let roots = HashSet::from([id]);
        let nodes = collect_hidden(&roots, &tree.folders, &children);
        if has_pending_changes(id, &nodes, local, folder_ids, scanned, rules) {
            blocked.push(id);
        } else {
            hidden_roots.insert(id);
        }
    }
    blocked.sort();
    let hidden_nodes = collect_hidden(&hidden_roots, &tree.folders, &children);
    Plan {
        hidden_roots,
        hidden_nodes,
        blocked,
    }
}

/// Which of the selected folders have to stay visible for now. Hiding one removes its files here, so the
/// server must have everything in it. After that `went_back`, only comparing both sides can tell.
pub fn not_yet(
    tree: &Tree,
    selected: &HashSet<Uuid>,
    local: &HashMap<Uuid, LocalItem>,
    went_back: bool,
) -> HashSet<Uuid> {
    let children = children_of(tree);
    let is_needed_here = |id: &Uuid| {
        let root = local.get(id).map(|item| &item.path);
        // An older server can show something in this folder that has a newer version here elsewhere.
        let stored = match went_back {
            true => collect_hidden(&HashSet::from([*id]), &tree.folders, &children),
            false => HashSet::new(),
        };
        local.iter().any(|(id, item)| {
            let inside = root.is_some_and(|root| item.path.starts_with(root));
            stored.contains(id) || inside && (went_back || !tree.parents.contains_key(id))
        })
    };
    selected.iter().copied().filter(|id| tree.folders.contains(id) && is_needed_here(id)).collect()
}

/// Local items that belong to a hidden folder and have to be removed from this PC.
pub fn hidden_local(plan: &Plan, local: &HashMap<Uuid, LocalItem>) -> HashSet<Uuid> {
    let root_paths: Vec<PathBuf> = plan
        .hidden_roots
        .iter()
        .filter_map(|id| local.get(id))
        .filter(|item| item.is_dir)
        .map(|item| item.path.clone())
        .collect();
    local
        .iter()
        .filter(|(id, item)| {
            plan.hidden_nodes.contains(id)
                || root_paths.iter().any(|root| item.path.starts_with(root))
        })
        .map(|(id, _)| *id)
        .collect()
}

/// Hiding is not deleting: a hidden item must never stay queued as a local deletion.
pub fn forget_hidden_deletes(deleted: &mut HashSet<Uuid>, hidden_nodes: &HashSet<Uuid>) {
    deleted.retain(|id| !hidden_nodes.contains(id));
}

fn children_of(tree: &Tree) -> HashMap<Uuid, Vec<Uuid>> {
    let mut children: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for (id, parent) in &tree.parents {
        if let Some(parent) = parent {
            children.entry(*parent).or_default().push(*id);
        }
    }
    children
}

fn collect_hidden(
    roots: &HashSet<Uuid>,
    folders: &HashSet<Uuid>,
    children: &HashMap<Uuid, Vec<Uuid>>,
) -> HashSet<Uuid> {
    let mut hidden = HashSet::new();
    let mut queue = VecDeque::new();
    for id in roots {
        if folders.contains(id) && hidden.insert(*id) {
            queue.push_back(*id);
        }
    }
    while let Some(id) = queue.pop_front() {
        if let Some(kids) = children.get(&id) {
            for kid in kids {
                if hidden.insert(*kid) {
                    queue.push_back(*kid);
                }
            }
        }
    }
    hidden
}

fn has_pending_changes(
    root: Uuid,
    nodes: &HashSet<Uuid>,
    local: &HashMap<Uuid, LocalItem>,
    folder_ids: &HashMap<PathBuf, Uuid>,
    scanned: &[LocalItem],
    rules: &Rules,
) -> bool {
    let root_path = local.get(&root).map(|item| item.path.as_path());
    scanned.iter().any(|item| {
        if rules.should_skip(&item.path, item.is_dir, item.tag.is_some()) {
            return false;
        }
        let under_path = root_path.is_some_and(|root_path| item.path.starts_with(root_path));
        let in_tree = item
            .tag
            .as_ref()
            .is_some_and(|tag| nodes.contains(&tag.id));
        let copy = item.tag.as_ref().is_some_and(|tag| {
            local
                .get(&tag.id)
                .is_none_or(|known| known.path != item.path)
        });
        (under_path || in_tree) && (copy || has_unsaved_change(item, folder_ids))
    })
}

fn has_unsaved_change(item: &LocalItem, folder_ids: &HashMap<PathBuf, Uuid>) -> bool {
    let Some(tag) = &item.tag else {
        return true;
    };
    if item.edited || file_name(&item.path) != tag.name {
        return true;
    }
    let parent_matches = match item.path.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => folder_ids
            .get(dir)
            .is_some_and(|id| Some(*id) == tag.parent),
        _ => tag.parent.is_none(),
    };
    !parent_matches
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Tag;

    fn id(value: u128) -> Uuid {
        Uuid::from_u128(value)
    }

    fn tree(nodes: &[(u128, Option<u128>, bool)]) -> Tree {
        Tree {
            parents: nodes
                .iter()
                .map(|(id, parent, _)| (Uuid::from_u128(*id), parent.map(Uuid::from_u128)))
                .collect(),
            folders: nodes
                .iter()
                .filter(|(_, _, is_dir)| *is_dir)
                .map(|(id, _, _)| Uuid::from_u128(*id))
                .collect(),
        }
    }

    fn item(
        value: u128,
        path: &str,
        is_dir: bool,
        parent: Option<u128>,
        name: &str,
    ) -> LocalItem {
        LocalItem {
            path: PathBuf::from(path),
            is_dir,
            tag: Some(Tag {
                id: id(value),
                version: 1,
                content_version: 1,
                parent: parent.map(id),
                name: name.to_string(),
            }),
            edited: false,
        }
    }

    fn maps(items: &[LocalItem]) -> (HashMap<Uuid, LocalItem>, HashMap<PathBuf, Uuid>) {
        let mut local = HashMap::new();
        let mut folder_ids = HashMap::new();
        for item in items {
            if let Some(tag) = &item.tag {
                if item.is_dir {
                    folder_ids.insert(item.path.clone(), tag.id);
                }
                local.insert(tag.id, item.clone());
            }
        }
        (local, folder_ids)
    }

    fn apply(tree: &Tree, selected: &[u128], items: &[LocalItem]) -> (Plan, HashSet<Uuid>) {
        let (local, folder_ids) = maps(items);
        let selected = selected.iter().copied().map(id).collect();
        let plan = plan(tree, &selected, &local, &folder_ids, items);
        let hidden = hidden_local(&plan, &local);
        (plan, hidden)
    }

    #[test]
    fn hiding_a_folder_removes_only_its_subtree() {
        let remote = tree(&[
            (1, None, true),
            (2, Some(1), true),
            (3, Some(2), false),
            (4, None, true),
            (5, Some(4), false),
        ]);
        let items = [
            item(1, "Photos", true, None, "Photos"),
            item(2, "Photos/2026", true, Some(1), "2026"),
            item(3, "Photos/2026/big.jpg", false, Some(2), "big.jpg"),
            item(4, "Work", true, None, "Work"),
            item(5, "Work/a.txt", false, Some(4), "a.txt"),
        ];
        let (plan, hidden) = apply(&remote, &[1], &items);
        assert!(plan.blocked.is_empty());
        assert_eq!(plan.hidden_roots, HashSet::from([id(1)]));
        assert_eq!(plan.hidden_nodes, HashSet::from([id(1), id(2), id(3)]));
        assert_eq!(hidden, HashSet::from([id(1), id(2), id(3)]));
    }

    #[test]
    fn hiding_a_nested_folder_keeps_its_parent_visible() {
        let remote = tree(&[(1, None, true), (2, Some(1), true), (3, Some(2), false)]);
        let items = [
            item(1, "Photos", true, None, "Photos"),
            item(2, "Photos/2026", true, Some(1), "2026"),
            item(3, "Photos/2026/big.jpg", false, Some(2), "big.jpg"),
        ];
        let (plan, hidden) = apply(&remote, &[2], &items);
        assert_eq!(plan.hidden_nodes, HashSet::from([id(2), id(3)]));
        assert_eq!(hidden, HashSet::from([id(2), id(3)]));
    }

    #[test]
    fn only_folders_can_be_hidden() {
        let remote = tree(&[(1, None, false), (2, None, true)]);
        let items = [
            item(1, "a.txt", false, None, "a.txt"),
            item(2, "Docs", true, None, "Docs"),
        ];
        let (plan, hidden) = apply(&remote, &[1, 99], &items);
        assert!(plan.hidden_roots.is_empty());
        assert!(plan.hidden_nodes.is_empty());
        assert!(hidden.is_empty());
        assert!(plan.blocked.is_empty());
    }

    #[test]
    fn pending_uploads_block_hiding_the_folder() {
        let remote = tree(&[(1, None, true), (2, Some(1), false)]);
        let root = item(1, "Photos", true, None, "Photos");
        let clean = item(2, "Photos/a.txt", false, Some(1), "a.txt");

        let mut edited = clean.clone();
        edited.edited = true;
        let (plan, hidden) = apply(&remote, &[1], &[root.clone(), edited]);
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(plan.hidden_nodes.is_empty());
        assert!(hidden.is_empty());

        let untagged = LocalItem {
            path: "Photos/new.txt".into(),
            is_dir: false,
            tag: None,
            edited: false,
        };
        let (plan, hidden) = apply(&remote, &[1], &[root.clone(), clean.clone(), untagged]);
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(hidden.is_empty());

        let renamed = item(2, "Photos/b.txt", false, Some(1), "a.txt");
        let (plan, hidden) = apply(&remote, &[1], &[root.clone(), renamed]);
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(hidden.is_empty());

        let moved_out = item(2, "a.txt", false, Some(1), "a.txt");
        let (plan, hidden) = apply(&remote, &[1], &[root.clone(), moved_out]);
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(hidden.is_empty());

        let moved_in = item(2, "Photos/a.txt", false, None, "a.txt");
        let (plan, hidden) = apply(&remote, &[1], &[root.clone(), moved_in]);
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(hidden.is_empty());
    }

    #[test]
    fn a_copy_of_a_synced_item_counts_as_pending() {
        let remote = tree(&[(1, None, true), (2, Some(1), false)]);
        let root = item(1, "Photos", true, None, "Photos");
        let clean = item(2, "Photos/a.txt", false, Some(1), "a.txt");
        let (local, folder_ids) = maps(&[root.clone(), clean.clone()]);
        let duplicate = item(2, "Photos/copy.txt", false, Some(1), "a.txt");
        let selected = HashSet::from([id(1)]);
        let plan = plan(
            &remote,
            &selected,
            &local,
            &folder_ids,
            &[root, clean, duplicate],
        );
        assert_eq!(plan.blocked, vec![id(1)]);
        assert!(plan.hidden_nodes.is_empty());
    }

    #[test]
    fn ignored_files_and_changes_outside_do_not_block_hiding() {
        let remote = tree(&[(1, None, true), (9, None, false)]);
        let root = item(1, "Photos", true, None, "Photos");
        let desktop_ini = LocalItem {
            path: "Photos/desktop.ini".into(),
            is_dir: false,
            tag: None,
            edited: false,
        };
        let mut outside = item(9, "outside.txt", false, None, "outside.txt");
        outside.edited = true;
        let (plan, hidden) = apply(&remote, &[1], &[root, desktop_ini, outside]);
        assert!(plan.blocked.is_empty());
        assert_eq!(plan.hidden_roots, HashSet::from([id(1)]));
        assert_eq!(hidden, HashSet::from([id(1)]));
    }

    #[test]
    fn hidden_items_are_never_queued_for_deletion() {
        let mut deleted = HashSet::from([id(1), id(3), id(9)]);
        forget_hidden_deletes(&mut deleted, &HashSet::from([id(1), id(3)]));
        assert_eq!(deleted, HashSet::from([id(9)]));
    }

    #[test]
    fn selection_file_round_trips_and_damage_shows_everything() {
        let dir = std::env::temp_dir().join(format!("selective-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("selection.json");
        let hidden = HashSet::from([id(7), id(9)]);
        Selection::from_hidden(hidden.clone()).save(&path).unwrap();
        assert_eq!(Selection::load(&path).hidden(), &hidden);
        fs::write(&path, "not json").unwrap();
        assert!(Selection::load(&path).hidden().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
