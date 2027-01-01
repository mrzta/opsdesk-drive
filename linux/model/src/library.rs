//! The drive as folders and files, from the list that the client library decrypts.

use std::collections::{HashMap, HashSet};

use drive_ffi::{NodeSummary, TrashItem};

/// What a page shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Shown {
    /// `None` is the top of the drive.
    Folder(Option<String>),
    Starred,
    /// Everything with these words in its name, wherever it is.
    Search(String),
}

#[derive(Debug, Default)]
pub struct Library {
    nodes: Vec<NodeSummary>,
    by_id: HashMap<String, usize>,
    /// What is in each folder. `None` is the top.
    inside: HashMap<Option<String>, Vec<usize>>,
}

impl Library {
    pub fn new(nodes: Vec<NodeSummary>) -> Self {
        let by_id = nodes.iter().enumerate().map(|(at, node)| (node.node_id.clone(), at)).collect();
        let mut library = Self { nodes, by_id, inside: HashMap::new() };
        let mut inside: HashMap<_, Vec<usize>> = HashMap::new();
        for (at, node) in library.nodes.iter().enumerate() {
            inside.entry(library.folder_of(node).map(str::to_string)).or_default().push(at);
        }
        library.inside = inside;
        library
    }

    pub fn get(&self, id: &str) -> Option<&NodeSummary> {
        self.by_id.get(id).map(|&at| &self.nodes[at])
    }

    /// In no order.
    pub fn all(&self) -> &[NodeSummary] {
        &self.nodes
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The folder that something is shown in. Whatever has lost its folder is at the top, as nobody
    /// could find it otherwise.
    fn folder_of(&self, node: &NodeSummary) -> Option<&str> {
        let parent = self.get(node.parent_id.as_deref()?)?;
        parent.is_dir.then_some(parent.node_id.as_str())
    }

    /// In no order.
    pub fn list(&self, shown: &Shown) -> Vec<&NodeSummary> {
        match shown {
            Shown::Folder(folder) => self.inside(folder.as_deref()).collect(),
            Shown::Starred => self.nodes.iter().filter(|node| node.starred).collect(),
            Shown::Search(words) => {
                let words: Vec<String> = words.split_whitespace().map(str::to_lowercase).collect();
                let has = |node: &&NodeSummary| {
                    let name = node.name.to_lowercase();
                    words.iter().all(|word| name.contains(word))
                };
                if words.is_empty() { Vec::new() } else { self.nodes.iter().filter(has).collect() }
            }
        }
    }

    pub fn inside(&self, folder: Option<&str>) -> impl Iterator<Item = &NodeSummary> {
        let inside = self.inside.get(&folder.map(str::to_string));
        inside.into_iter().flatten().map(|&at| &self.nodes[at])
    }

    /// Of all files in it, however deep.
    pub fn bytes_in(&self, folder: &str) -> u64 {
        let (mut bytes, mut open, mut seen) = (0, vec![folder], HashSet::new());
        while let Some(folder) = open.pop() {
            // Folders that are in each other must not go round for ever.
            if seen.insert(folder) {
                for node in self.inside(Some(folder)) {
                    bytes += node.size_bytes;
                    if node.is_dir {
                        open.push(&node.node_id);
                    }
                }
            }
        }
        bytes
    }

    /// The folders from the top down to this one, which is the last.
    pub fn path(&self, folder: Option<&str>) -> Vec<&NodeSummary> {
        let (mut path, mut seen) = (Vec::new(), HashSet::new());
        let mut next = folder.and_then(|id| self.get(id));
        while let Some(node) = next.filter(|node| seen.insert(node.node_id.as_str())) {
            path.push(node);
            next = self.folder_of(node).and_then(|id| self.get(id));
        }
        path.reverse();
        path
    }

    /// Where something is, in words.
    pub fn place(&self, node: &NodeSummary) -> String {
        let names: Vec<&str> =
            self.path(self.folder_of(node)).into_iter().map(|folder| folder.name.as_str()).collect();
        if names.is_empty() { "Files".to_string() } else { names.join(" / ") }
    }

    /// The open folder, or what is left of the way to it if another device removed it.
    /// `way` are the folders from the top down.
    pub fn still_there(&self, way: &[String]) -> Option<String> {
        way.iter().rev().find(|id| self.get(id).is_some_and(|node| node.is_dir)).cloned()
    }

    /// Whether another item in the same folder has this name already.
    pub fn is_taken(&self, folder: Option<&str>, name: &str, except: Option<&str>) -> bool {
        self.inside(folder).any(|node| node.name == name && Some(node.node_id.as_str()) != except)
    }

    /// Folders that these could be moved into from `folder`: not themselves, nor what is in them.
    pub fn folders_for(&self, moving: &[String], folder: Option<&str>) -> Vec<&NodeSummary> {
        self.inside(folder).filter(|node| node.is_dir && !moving.contains(&node.node_id)).collect()
    }

    /// Whether moving these there changes anything and is possible.
    pub fn can_move(&self, moving: &[String], to: Option<&str>) -> bool {
        let way: Vec<&str> = self.path(to).into_iter().map(|node| node.node_id.as_str()).collect();
        let known: Vec<&NodeSummary> = moving.iter().filter_map(|id| self.get(id)).collect();
        !known.is_empty()
            && known.iter().all(|node| !way.contains(&node.node_id.as_str()))
            && known.iter().any(|node| self.folder_of(node) != to)
    }
}

/// What is in a folder in the trash comes back with it, so only the folder is shown.
pub fn trash_shown(all: Vec<TrashItem>) -> Vec<TrashItem> {
    let ids: HashSet<String> = all.iter().map(|item| item.node_id.clone()).collect();
    all.into_iter()
        .filter(|item| item.parent_id.as_ref().is_none_or(|parent| !ids.contains(parent)))
        .collect()
}

/// How long something stays in the trash.
pub fn time_left(expires_at: i64, now: i64) -> String {
    if expires_at == i64::MAX {
        return "Kept until you delete it".to_string();
    }
    // A day that has begun counts as a day.
    match u64::try_from(expires_at - now).unwrap_or(0).div_ceil(86_400) {
        1 => "1 day left".to_string(),
        days => format!("{days} days left"),
    }
}

/// "report.pdf", or "3 items".
pub fn count_of(items: &[&str]) -> String {
    match items {
        [name] => format!("\"{name}\""),
        _ => format!("{} items", items.len()),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn node(id: &str, parent: Option<&str>, name: &str, is_dir: bool) -> NodeSummary {
        NodeSummary {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir,
            name: name.into(),
            path: String::new(),
            size_bytes: 1,
            mime_type: "text/plain".into(),
            version: 1,
            updated_at: 0,
            added_at: 0,
            taken_at: None,
            dated_at: None,
            starred: name.starts_with('*'),
            albums: Vec::new(),
            content_id: String::new(),
        }
    }

    pub fn library() -> Library {
        Library::new(vec![
            node("work", None, "Work", true),
            node("taxes", Some("work"), "Taxes 2026", true),
            node("bill", Some("taxes"), "Electricity Bill.pdf", false),
            node("note", None, "*note.txt", false),
            node("lost", Some("gone"), "lost.txt", false),
        ])
    }

    fn ids(nodes: Vec<&NodeSummary>) -> Vec<&str> {
        nodes.into_iter().map(|node| node.node_id.as_str()).collect()
    }

    #[test]
    fn folders_show_what_is_in_them_and_nothing_gets_lost() {
        let library = library();
        assert_eq!(ids(library.list(&Shown::Folder(None))), ["work", "note", "lost"]);
        assert_eq!(ids(library.list(&Shown::Folder(Some("work".into())))), ["taxes"]);
        assert_eq!(ids(library.list(&Shown::Starred)), ["note"]);
    }

    #[test]
    fn everything_in_a_folder_counts_for_it_once() {
        assert_eq!([library().bytes_in("work"), library().bytes_in("bill")], [2, 0]);
        let round = Library::new(vec![node("a", Some("b"), "A", true), node("b", Some("a"), "B", true)]);
        assert_eq!(round.bytes_in("a"), 2);
    }

    #[test]
    fn search_finds_all_words_anywhere_in_the_name() {
        let library = library();
        let find = |words: &str| ids(library.list(&Shown::Search(words.into())));
        assert_eq!(find("bill ELEC"), ["bill"]);
        assert_eq!(find("bill water"), Vec::<&str>::new());
        assert_eq!(find("  "), Vec::<&str>::new());
        assert_eq!(library.place(library.get("bill").unwrap()), "Work / Taxes 2026");
        assert_eq!(library.place(library.get("note").unwrap()), "Files");
    }

    #[test]
    fn the_way_to_a_folder_ends_even_if_folders_are_inside_each_other() {
        assert_eq!(ids(library().path(Some("taxes"))), ["work", "taxes"]);
        assert!(library().path(None).is_empty());
        let round = Library::new(vec![node("a", Some("b"), "a", true), node("b", Some("a"), "b", true)]);
        assert_eq!(round.path(Some("a")).len(), 2);
    }

    #[test]
    fn a_folder_that_is_gone_leads_to_the_one_above() {
        let way = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert_eq!(library().still_there(&way(&["work", "taxes"])).as_deref(), Some("taxes"));
        assert_eq!(library().still_there(&way(&["work", "old"])).as_deref(), Some("work"));
        assert_eq!(library().still_there(&way(&["old"])), None);
        assert_eq!(library().still_there(&way(&["note"])), None);
    }

    #[test]
    fn a_folder_cannot_be_moved_into_itself() {
        let library = library();
        let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
        assert!(!library.can_move(&ids(&["work"]), Some("taxes")));
        assert!(!library.can_move(&ids(&["work"]), Some("work")));
        assert!(!library.can_move(&ids(&["note"]), None));
        assert!(!library.can_move(&[], None));
        assert!(library.can_move(&ids(&["note", "bill"]), None));
        assert!(library.can_move(&ids(&["bill"]), Some("work")));
        assert!(library.folders_for(&ids(&["work"]), None).is_empty());
    }

    #[test]
    fn names_are_compared_within_one_folder() {
        assert!(library().is_taken(None, "Work", None));
        assert!(!library().is_taken(None, "Work", Some("work")));
        assert!(!library().is_taken(Some("work"), "Work", None));
    }

    #[test]
    fn a_folder_in_the_trash_stands_for_what_is_in_it() {
        let item = |id: &str, parent: Option<&str>| TrashItem {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir: false,
            name: id.into(),
            path: String::new(),
            size_bytes: 0,
            mime_type: String::new(),
            deleted_at: 0,
            expires_at: 0,
        };
        let shown = trash_shown(vec![item("folder", None), item("file", Some("folder")), item("alone", Some("live"))]);
        assert_eq!(shown.iter().map(|item| item.node_id.as_str()).collect::<Vec<_>>(), ["folder", "alone"]);
    }

    #[test]
    fn days_in_the_trash_are_counted_up() {
        assert_eq!(time_left(86_400, 0), "1 day left");
        assert_eq!(time_left(86_401, 0), "2 days left");
        assert_eq!(time_left(5, 10), "0 days left");
        assert_eq!(time_left(i64::MAX, 0), "Kept until you delete it");
    }
}
