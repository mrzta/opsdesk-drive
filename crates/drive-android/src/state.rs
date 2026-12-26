//! Everything the screens show, and how it changes. No UI, network or disk, so it can be tested.

use drive_ffi::{NodeSummary, TrashItem};

use crate::navigation::{Navigation, Screen};

#[derive(Default)]
pub struct State {
    pub signed_in: bool,
    /// Still reading the saved session at start-up.
    pub restoring: bool,
    pub navigation: Navigation,
    pub nodes: Vec<NodeSummary>,
    pub trash: Vec<TrashItem>,
    /// ID of the item the action bar acts on.
    pub selected: Option<String>,
    pub status: String,
    /// Shown once after registering and never stored.
    pub recovery_key: String,
    /// Quick requests and file transfers still running.
    pub busy: u32,
    pub transfers: u32,
}

/// One line of a list.
#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub detail: String,
    pub is_dir: bool,
}

impl State {
    /// Start over, keeping nothing from the session.
    pub fn sign_out(&mut self, why: &str) {
        *self = State {
            status: why.into(),
            ..State::default()
        };
    }

    pub fn can_go_back(&self) -> bool {
        self.signed_in && (self.selected.is_some() || self.navigation.can_go_back())
    }

    /// The Android back button. False means the app should step aside.
    pub fn back(&mut self) -> bool {
        if !self.can_go_back() {
            return false;
        }
        if self.selected.take().is_none() {
            self.navigation.back();
        }
        true
    }

    /// Open a folder; a file is handed back to be downloaded.
    pub fn activate(&mut self, id: &str) -> Option<NodeSummary> {
        let node = self.nodes.iter().find(|n| n.node_id == id)?.clone();
        self.selected = None;
        if node.is_dir {
            self.navigation.open(node.node_id);
            return None;
        }
        Some(node)
    }

    pub fn select(&mut self, id: &str) {
        self.selected = Some(id.into());
    }

    pub fn show(&mut self, screen: Screen) {
        self.navigation.screen = screen;
        self.selected = None;
    }

    pub fn selected_node(&self) -> Option<&NodeSummary> {
        let id = self.selected.as_deref()?;
        self.nodes.iter().find(|n| n.node_id == id)
    }

    pub fn selected_trash(&self) -> Option<&TrashItem> {
        let id = self.selected.as_deref()?;
        self.trash.iter().find(|n| n.node_id == id)
    }

    /// Take in a fresh listing. `trash` is `None` when it was not asked for.
    pub fn listed(&mut self, nodes: Vec<NodeSummary>, trash: Option<Vec<TrashItem>>) {
        self.nodes = nodes;
        self.navigation.prune(&self.nodes);
        if let Some(trash) = trash {
            self.trash = trash;
        }
        let gone = match self.navigation.screen {
            Screen::Drive => self.selected_node().is_none(),
            Screen::Trash => self.selected_trash().is_none(),
            Screen::Settings => true,
        };
        if gone {
            self.selected = None;
        }
    }

    pub fn entries(&self) -> Vec<Entry> {
        if self.navigation.screen == Screen::Trash {
            return self
                .trash
                .iter()
                .map(|item| Entry {
                    id: item.node_id.clone(),
                    title: item.name.clone(),
                    detail: item.path.clone(),
                    is_dir: item.is_dir,
                })
                .collect();
        }
        let folder = self.navigation.folder();
        let mut shown: Vec<&NodeSummary> = self
            .nodes
            .iter()
            .filter(|n| n.parent_id.as_deref() == folder)
            .collect();
        shown.sort_by_cached_key(|n| (!n.is_dir, n.name.to_lowercase()));
        shown
            .into_iter()
            .map(|n| Entry {
                id: n.node_id.clone(),
                title: n.name.clone(),
                detail: if n.is_dir { "Folder".into() } else { size(n.size_bytes) },
                is_dir: n.is_dir,
            })
            .collect()
    }
}

fn size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KB", "MB", "GB", "TB"];
    if bytes < 1024 {
        return format!("{bytes} bytes");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    format!("{value:.1} {}", UNITS[unit])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::navigation::tests::node;

    fn signed_in() -> State {
        let mut state = State {
            signed_in: true,
            ..State::default()
        };
        state.listed(
            vec![
                node("file", None, false),
                node("dir", None, true),
                node("inner", Some("dir"), false),
            ],
            None,
        );
        state
    }

    fn ids(state: &State) -> Vec<String> {
        state.entries().into_iter().map(|e| e.id).collect()
    }

    #[test]
    fn opening_a_folder_shows_its_contents_and_back_returns() {
        let mut state = signed_in();
        assert_eq!(ids(&state), ["dir", "file"]);
        assert!(state.activate("dir").is_none());
        assert_eq!(ids(&state), ["inner"]);
        assert_eq!(state.activate("inner").map(|n| n.node_id), Some("inner".into()));
        assert!(state.back());
        assert_eq!(ids(&state), ["dir", "file"]);
        assert!(!state.back());
    }

    #[test]
    fn back_drops_the_selection_then_moves() {
        let mut state = signed_in();
        state.show(Screen::Trash);
        state.select("x");
        assert!(state.back());
        assert_eq!(state.selected, None);
        assert_eq!(state.navigation.screen, Screen::Trash);
        assert!(state.back());
        assert_eq!(state.navigation.screen, Screen::Drive);
    }

    #[test]
    fn a_restored_folder_waits_for_the_listing() {
        let mut state = State {
            signed_in: true,
            ..State::default()
        };
        state.navigation.folders = vec!["dir".into()];
        assert_eq!(state.navigation.folder(), Some("dir"));
        state.listed(vec![node("dir", None, true)], None);
        assert_eq!(state.navigation.folder(), Some("dir"));
        state.listed(Vec::new(), None);
        assert_eq!(state.navigation.folder(), None);
    }

    #[test]
    fn a_selection_that_disappeared_is_dropped() {
        let mut state = signed_in();
        state.select("file");
        state.listed(Vec::new(), None);
        assert_eq!(state.selected, None);
    }

    #[test]
    fn signing_out_keeps_nothing_from_the_session() {
        let mut state = signed_in();
        state.recovery_key = "secret".into();
        state.busy = 2;
        state.sign_out("Signed out.");
        assert!(state.nodes.is_empty() && state.recovery_key.is_empty());
        assert_eq!((state.signed_in, state.busy), (false, 0));
        assert!(!state.back());
    }

    #[test]
    fn sizes_are_readable() {
        assert_eq!(size(12), "12 bytes");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(5 * 1024 * 1024), "5.0 MB");
    }
}
