//! Where the user is. Holds node IDs only, so that saving it for process death never writes a
//! file or folder name to disk.

use drive_ffi::NodeSummary;
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Screen {
    #[default]
    Drive,
    Trash,
    Settings,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Navigation {
    pub screen: Screen,
    /// Folder IDs from the top of the drive down to the open folder.
    pub folders: Vec<String>,
}

impl Navigation {
    pub fn folder(&self) -> Option<&str> {
        self.folders.last().map(String::as_str)
    }

    pub fn open(&mut self, folder_id: String) {
        self.folders.push(folder_id);
    }

    pub fn can_go_back(&self) -> bool {
        self.screen != Screen::Drive || !self.folders.is_empty()
    }

    /// One step back. False when already at the top.
    pub fn back(&mut self) -> bool {
        if self.screen != Screen::Drive {
            self.screen = Screen::Drive;
            return true;
        }
        self.folders.pop().is_some()
    }

    /// Drop the part of the path that another device trashed or moved since it was saved.
    pub fn prune(&mut self, nodes: &[NodeSummary]) {
        let mut parent: Option<&str> = None;
        let mut keep = 0;
        for id in &self.folders {
            let exists = nodes
                .iter()
                .any(|n| n.is_dir && n.node_id == *id && n.parent_id.as_deref() == parent);
            if !exists {
                break;
            }
            parent = Some(id);
            keep += 1;
        }
        self.folders.truncate(keep);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn node(id: &str, parent: Option<&str>, is_dir: bool) -> NodeSummary {
        NodeSummary {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir,
            name: format!("name-{id}"),
            path: String::new(),
            size_bytes: 1,
            mime_type: String::new(),
            version: 1,
            updated_at: 0,
        }
    }

    #[test]
    fn back_leaves_trash_first_then_climbs_folders() {
        let mut nav = Navigation::default();
        nav.open("a".into());
        nav.open("b".into());
        nav.screen = Screen::Trash;
        assert!(nav.back());
        assert_eq!((nav.screen, nav.folder()), (Screen::Drive, Some("b")));
        assert!(nav.back());
        assert_eq!(nav.folder(), Some("a"));
        assert!(nav.back());
        assert!(!nav.can_go_back());
        assert!(!nav.back());
    }

    #[test]
    fn prune_cuts_the_path_where_it_stops_existing() {
        let mut nav = Navigation {
            folders: vec!["a".into(), "b".into(), "c".into()],
            ..Navigation::default()
        };
        // "b" was moved to the top, so neither it nor "c" is below "a" any more.
        let nodes = [node("a", None, true), node("b", None, true), node("c", Some("b"), true)];
        nav.prune(&nodes);
        assert_eq!(nav.folders, vec!["a".to_string()]);
    }
}
