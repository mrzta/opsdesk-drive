//! Find and sort across every item on the phone, stars, and multi-select actions.

use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
};

use drive_ffi::{DriveClient, DriveError, NodeSummary};
use serde::{Deserialize, Serialize};
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::{
    errors::plain, session, transfers, App, Finder, FinderRow, FolderChoice, Transfers,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortField {
    #[default]
    Name,
    Date,
    Size,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SortPrefs {
    pub field: SortField,
    pub descending: bool,
}

impl SortPrefs {
    fn for_field(field: SortField) -> Self {
        Self {
            field,
            // Newest and largest first are the useful defaults for those fields.
            descending: matches!(field, SortField::Date | SortField::Size),
        }
    }

    fn choose(&mut self, field: SortField) {
        if self.field == field {
            self.descending = !self.descending;
        } else {
            *self = Self::for_field(field);
        }
    }

    fn load(dir: &Path) -> Self {
        fs::read(dir.join("find.json"))
            .ok()
            .and_then(|raw| serde_json::from_slice(&raw).ok())
            .unwrap_or_default()
    }

    fn save(&self, dir: &Path) -> Result<(), String> {
        fs::create_dir_all(dir).map_err(|error| error.to_string())?;
        let raw = serde_json::to_vec(self).map_err(|error| error.to_string())?;
        let tmp = dir.join("find.json.tmp");
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp).map_err(|error| error.to_string())?;
        file.write_all(&raw).map_err(|error| error.to_string())?;
        file.sync_all().map_err(|error| error.to_string())?;
        fs::rename(&tmp, dir.join("find.json")).map_err(|error| error.to_string())
    }
}

#[derive(Default)]
struct State {
    items: Vec<NodeSummary>,
    stars: HashSet<String>,
    query: String,
    prefs: SortPrefs,
    starred_only: bool,
    selected: HashSet<String>,
    selecting: bool,
    loaded: bool,
    busy: bool,
    indeterminate: bool,
    progress: f32,
    status: String,
    move_picking: bool,
    move_ids: Vec<String>,
    move_targets: Vec<NodeSummary>,
}

impl State {
    fn visible(&self) -> Vec<NodeSummary> {
        let query = self.query.trim().to_lowercase();
        let mut shown: Vec<NodeSummary> = self
            .items
            .iter()
            .filter(|node| !self.starred_only || self.stars.contains(&node.node_id))
            .filter(|node| query.is_empty() || matches_query(node, &query))
            .cloned()
            .collect();
        sort_nodes(&mut shown, &self.prefs);
        shown
    }

    fn empty_text(&self, empty: bool) -> String {
        if !empty {
            return String::new();
        }
        if self.busy {
            return "Loading…".into();
        }
        if !self.loaded {
            return String::new();
        }
        let query = self.query.trim();
        if !query.is_empty() {
            if self.starred_only {
                format!("No starred items match \"{query}\".")
            } else {
                format!("No files match \"{query}\".")
            }
        } else if self.starred_only {
            "No starred items yet. Tap the star on an item to add it.".into()
        } else if self.items.is_empty() {
            "Your drive is empty.".into()
        } else {
            "Nothing to show.".into()
        }
    }

    fn take_listing(&mut self, nodes: Vec<NodeSummary>, starred: Vec<NodeSummary>) {
        let star_ids: HashSet<String> = starred.iter().map(|n| n.node_id.clone()).collect();
        let mut items = nodes;
        for node in starred {
            if !items.iter().any(|n| n.node_id == node.node_id) {
                items.push(node);
            }
        }
        self.items = items;
        self.stars = star_ids;
        self.loaded = true;
        let visible: HashSet<String> =
            self.visible().into_iter().map(|node| node.node_id).collect();
        self.selected.retain(|id| visible.contains(id));
        if self.selected.is_empty() {
            self.selecting = false;
        }
        if self.move_picking {
            self.move_picking = false;
            self.move_targets.clear();
            self.move_ids.clear();
        }
    }
}

static STATE: LazyLock<Mutex<State>> = LazyLock::new(|| Mutex::new(State::default()));
static EPOCH: AtomicU64 = AtomicU64::new(0);

fn state() -> std::sync::MutexGuard<'static, State> {
    STATE.lock().unwrap_or_else(|error| error.into_inner())
}

#[derive(Clone)]
struct Context {
    app: slint::Weak<App>,
    client: Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: Arc<Mutex<Vec<NodeSummary>>>,
}

impl Context {
    fn render(&self) {
        if let Some(app) = self.app.upgrade() {
            render(&app);
        }
    }

    fn drive(&self) -> Option<Arc<DriveClient>> {
        self.client.lock().unwrap_or_else(|error| error.into_inner()).clone()
    }

    fn back(&self) -> bool {
        {
            let mut st = state();
            if st.move_picking {
                st.move_picking = false;
                st.move_targets.clear();
                st.move_ids.clear();
                drop(st);
                self.render();
                return true;
            }
            if st.selecting {
                st.selecting = false;
                st.selected.clear();
                drop(st);
                self.render();
                return true;
            }
        }
        if let Some(app) = self.app.upgrade() {
            app.global::<Finder>().set_shown(false);
        }
        true
    }

    fn item_clicked(&self, id: String) {
        let selecting = {
            let mut st = state();
            if st.selecting {
                if st.selected.contains(&id) {
                    st.selected.remove(&id);
                } else {
                    st.selected.insert(id.clone());
                }
                if st.selected.is_empty() {
                    st.selecting = false;
                }
                true
            } else {
                false
            }
        };
        if selecting {
            self.render();
            return;
        }
        let exists = {
            let st = state();
            st.items.iter().any(|node| node.node_id == id)
        };
        if !exists {
            return;
        }
        {
            let mut st = state();
            st.selected.clear();
            st.selecting = false;
            st.status.clear();
        }
        if let Some(app) = self.app.upgrade() {
            app.global::<Finder>().set_shown(false);
        }
        let _ = crate::update(|controller, app| {
            controller.open(&id);
            controller.remember(app);
        });
    }

    fn item_held(&self, id: String) {
        {
            let mut st = state();
            st.selecting = true;
            st.selected.insert(id);
        }
        self.render();
    }

    fn toggle_star(&self, id: String) {
        let Some(drive) = self.drive() else { return };
        let epoch = EPOCH.load(Ordering::SeqCst);
        let was_starred = {
            let mut st = state();
            if st.busy || !st.items.iter().any(|node| node.node_id == id) {
                return;
            }
            let was_starred = st.stars.contains(&id);
            st.busy = true;
            st.indeterminate = true;
            st.progress = 0.0;
            st.status = if was_starred { "Removing star…" } else { "Adding star…" }.into();
            was_starred
        };
        self.render();
        let weak = self.app.clone();
        let nodes_arc = self.nodes.clone();
        std::thread::spawn(move || {
            let result: Result<u64, Fail> =
                match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    drive.set_starred(id.clone(), !was_starred)
                })) {
                    Ok(Ok(version)) => Ok(version),
                    Ok(Err(error)) => Err(fail(error, "Couldn't update the star")),
                    Err(_) => Err(Fail::Text("Something went wrong. Please try again.".into())),
                };
            let _ = weak.upgrade_in_event_loop(move |app| {
                if epoch != EPOCH.load(Ordering::SeqCst) {
                    return;
                }
                finish_star(&app, &nodes_arc, id, was_starred, result);
            });
        });
    }

    fn start_move_picker(&self) {
        let mut st = state();
        if st.busy || st.selected.is_empty() {
            return;
        }
        let targets = move_targets(&st.items, &st.selected);
        st.move_targets = targets;
        let mut ids: Vec<String> = st.selected.iter().cloned().collect();
        ids.sort();
        st.move_ids = ids;
        st.move_picking = true;
        st.status.clear();
        drop(st);
        self.render();
    }

    fn cancel_move(&self) {
        {
            let mut st = state();
            st.move_picking = false;
            st.move_targets.clear();
            st.move_ids.clear();
        }
        self.render();
    }

    fn pick_move(&self, destination: String) {
        let target = (!destination.is_empty()).then_some(destination);
        let ids = {
            let mut st = state();
            if st.busy || !st.move_picking {
                return;
            }
            let ids = std::mem::take(&mut st.move_ids);
            st.move_picking = false;
            st.move_targets.clear();
            ids
        };
        if ids.is_empty() {
            self.render();
            return;
        }
        self.start_batch(BatchKind::Move(target), ids);
    }

    fn trash_selected(&self) {
        let ids = {
            let st = state();
            if st.busy || st.selected.is_empty() {
                return;
            }
            let mut ids: Vec<String> = st.selected.iter().cloned().collect();
            ids.sort();
            ids
        };
        self.start_batch(BatchKind::Trash, ids);
    }

    fn start_batch(&self, kind: BatchKind, ids: Vec<String>) {
        let Some(drive) = self.drive() else { return };
        if ids.is_empty() {
            return;
        }
        let epoch = EPOCH.load(Ordering::SeqCst);
        let total = ids.len();
        let initial = match &kind {
            BatchKind::Trash if total == 1 => "Moving to Trash…".to_string(),
            BatchKind::Trash => format!("Moving {total} items to Trash…"),
            BatchKind::Move(_) if total == 1 => "Moving…".to_string(),
            BatchKind::Move(_) => format!("Moving {total} items…"),
        };
        {
            let mut st = state();
            if st.busy {
                return;
            }
            st.busy = true;
            st.indeterminate = false;
            st.progress = 0.0;
            st.status = initial;
            st.selecting = false;
            st.selected.clear();
            st.move_picking = false;
            st.move_targets.clear();
            st.move_ids.clear();
        }
        self.render();
        let weak = self.app.clone();
        let nodes_arc = self.nodes.clone();
        let worker_kind = kind.clone();
        std::thread::spawn(move || {
            let outcome = match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut succeeded = 0usize;
                let mut failures: Vec<String> = Vec::new();
                let mut refresh_error: Option<String> = None;
                let mut refreshed: Option<(Vec<NodeSummary>, Vec<NodeSummary>)> = None;
                for (index, id) in ids.iter().enumerate() {
                    let result = match &worker_kind {
                        BatchKind::Trash => drive.delete_node(id.clone()),
                        BatchKind::Move(destination) => {
                            drive.move_node(id.clone(), destination.clone())
                        }
                    };
                    match result {
                        Ok(()) => succeeded += 1,
                        Err(DriveError::Unauthorized { .. }) => return Err(Fail::Expired),
                        Err(error) => failures.push(plain(&error)),
                    }
                    let done = index + 1;
                    let fraction = done as f32 / total as f32;
                    let progress_text = match &worker_kind {
                        BatchKind::Trash if total == 1 => "Finishing…".to_string(),
                        BatchKind::Trash => format!("Moving to Trash: {done} of {total}…"),
                        BatchKind::Move(_) if total == 1 => "Finishing…".to_string(),
                        BatchKind::Move(_) => format!("Moving: {done} of {total}…"),
                    };
                    let _ = weak.upgrade_in_event_loop(move |app| {
                        if epoch != EPOCH.load(Ordering::SeqCst) {
                            return;
                        }
                        {
                            let mut st = state();
                            st.progress = fraction;
                            st.indeterminate = false;
                            st.status = progress_text;
                        }
                        render(&app);
                    });
                }
                match drive.list_nodes() {
                    Ok(nodes) => match drive.list_starred() {
                        Ok(starred) => refreshed = Some((nodes, starred)),
                        Err(error) => refresh_error = Some(plain(&error)),
                    },
                    Err(error) => refresh_error = Some(plain(&error)),
                }
                Ok(BatchOutcome { succeeded, failures, refreshed, refresh_error })
            })) {
                Ok(inner) => inner,
                Err(_) => Err(Fail::Text("Something went wrong. Please try again.".into())),
            };
            let _ = weak.upgrade_in_event_loop(move |app| {
                if epoch != EPOCH.load(Ordering::SeqCst) {
                    return;
                }
                finish_batch(&app, &nodes_arc, kind, outcome);
            });
        });
    }

    fn download_selected(&self) {
        let files = {
            let st = state();
            if st.busy || st.selected.is_empty() {
                return;
            }
            files_for_download(&st.items, &st.selected)
        };
        if files.is_empty() {
            let mut st = state();
            st.status = "Select at least one file to download.".into();
            drop(st);
            self.render();
            return;
        }
        let Some(drive) = self.drive() else { return };
        for file in files {
            transfers::download(drive.clone(), file.node_id, &file.name, file.size_bytes);
        }
        {
            let mut st = state();
            st.selected.clear();
            st.selecting = false;
            st.status.clear();
        }
        if let Some(app) = self.app.upgrade() {
            app.global::<Finder>().set_shown(false);
            app.global::<Transfers>().set_open(true);
        }
        self.render();
    }
}

#[derive(Clone)]
enum BatchKind {
    Trash,
    Move(Option<String>),
}

struct BatchOutcome {
    succeeded: usize,
    failures: Vec<String>,
    refreshed: Option<(Vec<NodeSummary>, Vec<NodeSummary>)>,
    refresh_error: Option<String>,
}

enum Fail {
    Expired,
    Text(String),
}

fn fail(error: DriveError, what: &str) -> Fail {
    match error {
        DriveError::Unauthorized { .. } => Fail::Expired,
        other => Fail::Text(format!("{what}. {}", plain(&other))),
    }
}

fn signed_out(app: &App) {
    if crate::update(|controller, _| controller.sign_out("Please sign in again.")).is_none() {
        forget(app);
    }
}

fn sort_index(field: SortField) -> i32 {
    match field {
        SortField::Name => 0,
        SortField::Date => 1,
        SortField::Size => 2,
    }
}

fn field_from_index(index: i32) -> SortField {
    match index {
        1 => SortField::Date,
        2 => SortField::Size,
        _ => SortField::Name,
    }
}

fn matches_query(node: &NodeSummary, query: &str) -> bool {
    let query = query.trim().to_lowercase();
    if query.is_empty() {
        return true;
    }
    let haystack = format!("{} {}", node.name, node.path).to_lowercase();
    query.split_whitespace().all(|word| haystack.contains(word))
}

fn sort_nodes(items: &mut [NodeSummary], prefs: &SortPrefs) {
    items.sort_by(|a, b| {
        let folder = b.is_dir.cmp(&a.is_dir);
        if folder != std::cmp::Ordering::Equal {
            return folder;
        }
        let order = match prefs.field {
            SortField::Name => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            SortField::Date => a.updated_at.cmp(&b.updated_at),
            SortField::Size => a.size_bytes.cmp(&b.size_bytes),
        };
        let order = if prefs.descending { order.reverse() } else { order };
        order
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
}

fn format_size(bytes: u64) -> String {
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

fn move_targets(items: &[NodeSummary], selected: &HashSet<String>) -> Vec<NodeSummary> {
    let mut excluded: HashSet<String> = selected.clone();
    loop {
        let mut added = false;
        for node in items {
            if node.is_dir
                && !excluded.contains(&node.node_id)
                && node
                    .parent_id
                    .as_deref()
                    .is_some_and(|parent| excluded.contains(parent))
            {
                excluded.insert(node.node_id.clone());
                added = true;
            }
        }
        if !added {
            break;
        }
    }
    let mut folders: Vec<NodeSummary> = items
        .iter()
        .filter(|node| node.is_dir && !excluded.contains(&node.node_id))
        .cloned()
        .collect();
    folders.sort_by(|a, b| {
        a.path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    folders
}

fn files_for_download(items: &[NodeSummary], selected: &HashSet<String>) -> Vec<NodeSummary> {
    let mut files = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut stack: Vec<String> = selected.iter().cloned().collect();
    while let Some(id) = stack.pop() {
        if !seen.insert(id.clone()) {
            continue;
        }
        let Some(node) = items.iter().find(|node| node.node_id == id) else { continue };
        if node.is_dir {
            for child in items.iter().filter(|child| child.parent_id.as_deref() == Some(id.as_str())) {
                stack.push(child.node_id.clone());
            }
        } else {
            files.push(node.clone());
        }
    }
    files.sort_by(|a, b| {
        a.path
            .to_lowercase()
            .cmp(&b.path.to_lowercase())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.node_id.cmp(&b.node_id))
    });
    files
}

fn selection_text(count: usize) -> String {
    if count == 1 { "1 selected".into() } else { format!("{count} selected") }
}

fn move_text(count: usize) -> String {
    if count == 1 { "Move 1 item to".into() } else { format!("Move {count} items to") }
}

fn sync_shared(nodes: &Arc<Mutex<Vec<NodeSummary>>>, items: Vec<NodeSummary>) {
    *nodes.lock().unwrap_or_else(|error| error.into_inner()) = items.clone();
    let _ = crate::update(|controller, _| controller.state.listed(items, None));
}

fn render(app: &App) {
    let ui = app.global::<Finder>();
    let (
        rows,
        empty,
        folders,
        sort_index,
        descending,
        starred_only,
        selecting,
        selected_count,
        selection_label,
        move_label,
        busy,
        indeterminate,
        progress,
        status,
        move_picking,
    ) = {
        let st = state();
        let shown = st.visible();
        let search = !st.query.trim().is_empty() || st.starred_only;
        let rows: Vec<FinderRow> = shown
            .into_iter()
            .map(|node| {
                let base = if node.is_dir {
                    "Folder".to_string()
                } else {
                    format_size(node.size_bytes)
                };
                let detail = if search && !node.path.is_empty() {
                    format!("{} · {}", node.path, base)
                } else {
                    base
                };
                let is_starred = st.stars.contains(&node.node_id);
                let is_selected = st.selected.contains(&node.node_id);
                FinderRow {
                    id: node.node_id.into(),
                    title: node.name.into(),
                    detail: detail.into(),
                    is_dir: node.is_dir,
                    is_starred,
                    is_selected,
                }
            })
            .collect();
        let folders: Vec<FolderChoice> = st
            .move_targets
            .iter()
            .map(|node| FolderChoice {
                id: node.node_id.as_str().into(),
                title: node.name.as_str().into(),
                detail: node.path.as_str().into(),
            })
            .collect();
        let selected_count = st.selected.len();
        let move_count = st.move_ids.len();
        let empty = st.empty_text(rows.is_empty());
        (
            rows,
            empty,
            folders,
            sort_index(st.prefs.field),
            st.prefs.descending,
            st.starred_only,
            st.selecting,
            selected_count,
            selection_text(selected_count),
            move_text(move_count),
            st.busy,
            st.indeterminate,
            st.progress,
            st.status.clone(),
            st.move_picking,
        )
    };
    ui.set_sort_index(sort_index);
    ui.set_sort_descending(descending);
    ui.set_starred_only(starred_only);
    ui.set_selecting(selecting);
    ui.set_selected_count(selected_count as i32);
    ui.set_selection_label(selection_label.into());
    ui.set_move_label(move_label.into());
    ui.set_busy(busy);
    ui.set_indeterminate(indeterminate);
    ui.set_progress(progress);
    ui.set_status(status.into());
    ui.set_empty_text(empty.into());
    ui.set_move_picking(move_picking);
    if !slint::Model::iter(&ui.get_rows()).eq(rows.iter().cloned()) {
        ui.set_rows(ModelRc::new(VecModel::from(rows)));
    }
    ui.set_move_folders(ModelRc::new(VecModel::from(folders)));
}

fn finish_reload(
    app: &App,
    nodes_arc: &Arc<Mutex<Vec<NodeSummary>>>,
    result: Result<(Vec<NodeSummary>, Vec<NodeSummary>), Fail>,
) {
    match result {
        Ok((nodes, starred)) => {
            let items = {
                let mut st = state();
                st.take_listing(nodes, starred);
                st.busy = false;
                st.indeterminate = false;
                st.progress = 0.0;
                st.status.clear();
                st.items.clone()
            };
            sync_shared(nodes_arc, items);
            render(app);
        }
        Err(Fail::Expired) => signed_out(app),
        Err(Fail::Text(message)) => {
            {
                let mut st = state();
                st.busy = false;
                st.indeterminate = false;
                st.status = message;
            }
            render(app);
        }
    }
}

fn finish_star(
    app: &App,
    nodes_arc: &Arc<Mutex<Vec<NodeSummary>>>,
    id: String,
    was_starred: bool,
    result: Result<u64, Fail>,
) {
    match result {
        Ok(version) => {
            let items = {
                let mut st = state();
                if was_starred {
                    st.stars.remove(&id);
                } else {
                    st.stars.insert(id.clone());
                }
                if let Some(node) = st.items.iter_mut().find(|node| node.node_id == id) {
                    node.version = version;
                }
                let visible: HashSet<String> =
                    st.visible().into_iter().map(|node| node.node_id).collect();
                st.selected.retain(|id| visible.contains(id));
                if st.selected.is_empty() {
                    st.selecting = false;
                }
                st.busy = false;
                st.indeterminate = false;
                st.progress = 0.0;
                st.status = if was_starred { "Star removed." } else { "Starred." }.into();
                st.items.clone()
            };
            sync_shared(nodes_arc, items);
            render(app);
        }
        Err(Fail::Expired) => signed_out(app),
        Err(Fail::Text(message)) => {
            {
                let mut st = state();
                st.busy = false;
                st.indeterminate = false;
                st.status = message;
            }
            render(app);
        }
    }
}

fn finish_batch(
    app: &App,
    nodes_arc: &Arc<Mutex<Vec<NodeSummary>>>,
    kind: BatchKind,
    outcome: Result<BatchOutcome, Fail>,
) {
    match outcome {
        Err(Fail::Expired) => signed_out(app),
        Err(Fail::Text(message)) => {
            {
                let mut st = state();
                st.busy = false;
                st.indeterminate = false;
                st.status = message;
            }
            render(app);
        }
        Ok(done) => {
            let items = {
                let mut st = state();
                if let Some((nodes, starred)) = done.refreshed {
                    st.take_listing(nodes, starred);
                }
                st.busy = false;
                st.indeterminate = false;
                st.progress = 0.0;
                let action = match &kind {
                    BatchKind::Trash if done.succeeded == 1 => {
                        "Moved 1 item to Trash.".to_string()
                    }
                    BatchKind::Trash => format!("Moved {} items to Trash.", done.succeeded),
                    BatchKind::Move(_) if done.succeeded == 1 => "Moved 1 item.".to_string(),
                    BatchKind::Move(_) => format!("Moved {} items.", done.succeeded),
                };
                let verb = match &kind {
                    BatchKind::Trash => "Couldn't move to Trash",
                    BatchKind::Move(_) => "Couldn't move",
                };
                let mut message = if done.failures.is_empty() {
                    action
                } else if done.succeeded == 0 {
                    format!("{verb}. {}", done.failures[0])
                } else {
                    format!("{action} {} failed. {}", done.failures.len(), done.failures[0])
                };
                if let Some(error) = done.refresh_error {
                    message.push_str(&format!(" Couldn't refresh the list. {error}"));
                }
                st.status = message;
                st.items.clone()
            };
            sync_shared(nodes_arc, items);
            render(app);
        }
    }
}

fn reload(ctx: Context) {
    let Some(drive) = ctx.drive() else {
        {
            let mut st = state();
            st.busy = false;
            st.indeterminate = false;
            st.status = "Sign in first.".into();
        }
        ctx.render();
        return;
    };
    let epoch = EPOCH.load(Ordering::SeqCst);
    let cached = ctx.nodes.lock().unwrap_or_else(|error| error.into_inner()).clone();
    {
        let mut st = state();
        if st.busy {
            return;
        }
        if st.items.is_empty() && !cached.is_empty() {
            st.items = cached;
            st.loaded = true;
        }
        st.busy = true;
        st.indeterminate = true;
        st.progress = 0.0;
        st.status = "Loading your files…".into();
        st.move_picking = false;
        st.move_ids.clear();
        st.move_targets.clear();
    }
    ctx.render();
    let weak = ctx.app.clone();
    let nodes_arc = ctx.nodes.clone();
    std::thread::spawn(move || {
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let nodes = drive.list_nodes().map_err(|error| fail(error, "Couldn't load your files"))?;
            let starred =
                drive.list_starred().map_err(|error| fail(error, "Couldn't load starred items"))?;
            Ok((nodes, starred))
        }))
        .unwrap_or_else(|_| Err(Fail::Text("Something went wrong. Please try again.".into())));
        let _ = weak.upgrade_in_event_loop(move |app| {
            if epoch != EPOCH.load(Ordering::SeqCst) {
                return;
            }
            finish_reload(&app, &nodes_arc, result);
        });
    });
}

pub(crate) fn install(
    app: &App,
    client: Arc<Mutex<Option<Arc<DriveClient>>>>,
    nodes: Arc<Mutex<Vec<NodeSummary>>>,
) {
    {
        let mut st = state();
        *st = State {
            prefs: SortPrefs::load(&session::data_dir()),
            ..State::default()
        };
    }
    let ctx = Context { app: app.as_weak(), client, nodes };
    ctx.render();

    let ui = app.global::<Finder>();
    {
        let ctx = ctx.clone();
        ui.on_reload(move || reload(ctx.clone()));
    }
    {
        let ctx = ctx.clone();
        ui.on_back(move || ctx.back());
    }
    {
        let ctx = ctx.clone();
        ui.on_search(move |query| {
            {
                let mut st = state();
                st.query = query.to_string();
                let visible: HashSet<String> =
                    st.visible().into_iter().map(|node| node.node_id).collect();
                st.selected.retain(|id| visible.contains(id));
                if st.selected.is_empty() {
                    st.selecting = false;
                }
            }
            ctx.render();
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_sort_field(move |index| {
            {
                let mut st = state();
                st.prefs.choose(field_from_index(index));
                let prefs = st.prefs;
                if let Err(error) = prefs.save(&session::data_dir()) {
                    st.status = format!("Couldn't save the sort order: {error}");
                }
            }
            ctx.render();
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_toggle_starred(move || {
            {
                let mut st = state();
                st.starred_only = !st.starred_only;
                st.selected.clear();
                st.selecting = false;
            }
            ctx.render();
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_item_clicked(move |id| ctx.item_clicked(id.to_string()));
    }
    {
        let ctx = ctx.clone();
        ui.on_item_held(move |id| ctx.item_held(id.to_string()));
    }
    {
        let ctx = ctx.clone();
        ui.on_toggle_star(move |id| ctx.toggle_star(id.to_string()));
    }
    {
        let ctx = ctx.clone();
        ui.on_clear_selection(move || {
            {
                let mut st = state();
                st.selected.clear();
                st.selecting = false;
            }
            ctx.render();
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_select_all(move || {
            {
                let mut st = state();
                let ids: HashSet<String> =
                    st.visible().into_iter().map(|node| node.node_id).collect();
                st.selecting = !ids.is_empty();
                st.selected = ids;
            }
            ctx.render();
        });
    }
    {
        let ctx = ctx.clone();
        ui.on_trash_selected(move || ctx.trash_selected());
    }
    {
        let ctx = ctx.clone();
        ui.on_move_selected(move || ctx.start_move_picker());
    }
    {
        let ctx = ctx.clone();
        ui.on_download_selected(move || ctx.download_selected());
    }
    {
        let ctx = ctx.clone();
        ui.on_pick_move(move |id| ctx.pick_move(id.to_string()));
    }
    {
        let ctx = ctx.clone();
        ui.on_cancel_move(move || ctx.cancel_move());
    }
}

pub(crate) fn forget(app: &App) {
    EPOCH.fetch_add(1, Ordering::SeqCst);
    let prefs = {
        let mut st = state();
        let prefs = st.prefs;
        *st = State { prefs, ..State::default() };
        prefs
    };
    let ui = app.global::<Finder>();
    ui.set_shown(false);
    ui.set_query("".into());
    ui.set_rows(ModelRc::default());
    ui.set_move_folders(ModelRc::default());
    ui.set_selecting(false);
    ui.set_selected_count(0);
    ui.set_selection_label("".into());
    ui.set_move_label("".into());
    ui.set_busy(false);
    ui.set_indeterminate(false);
    ui.set_progress(0.0);
    ui.set_status("".into());
    ui.set_empty_text("".into());
    ui.set_move_picking(false);
    ui.set_sort_index(sort_index(prefs.field));
    ui.set_sort_descending(prefs.descending);
    ui.set_starred_only(false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, is_dir: bool, name: &str) -> NodeSummary {
        NodeSummary {
            node_id: id.into(),
            parent_id: parent.map(Into::into),
            is_dir,
            name: name.into(),
            path: format!("/{name}"),
            size_bytes: if is_dir { 0 } else { 100 },
            mime_type: String::new(),
            version: 1,
            updated_at: 0,
        }
    }

    fn ids(state: &State) -> Vec<String> {
        state.visible().into_iter().map(|node| node.node_id).collect()
    }

    #[test]
    fn sorts_folders_first_by_name_date_and_size() {
        let mut items = vec![
            NodeSummary { size_bytes: 10, updated_at: 20, ..node("b", None, false, "b.txt") },
            NodeSummary { size_bytes: 30, updated_at: 10, ..node("a", None, false, "A.txt") },
            node("z", None, true, "Zed"),
            node("c", None, true, "alpha"),
        ];
        let mut prefs = SortPrefs { field: SortField::Name, descending: false };
        sort_nodes(&mut items, &prefs);
        assert_eq!(items.iter().map(|n| n.node_id.as_str()).collect::<Vec<_>>(), ["c", "z", "a", "b"]);

        prefs = SortPrefs { field: SortField::Date, descending: true };
        sort_nodes(&mut items, &prefs);
        assert_eq!(items.iter().map(|n| n.node_id.as_str()).collect::<Vec<_>>(), ["c", "z", "b", "a"]);

        prefs = SortPrefs { field: SortField::Size, descending: true };
        sort_nodes(&mut items, &prefs);
        assert_eq!(items.iter().map(|n| n.node_id.as_str()).collect::<Vec<_>>(), ["c", "z", "a", "b"]);
    }

    #[test]
    fn choosing_the_same_field_flips_direction() {
        let mut prefs = SortPrefs::default();
        prefs.choose(SortField::Date);
        assert_eq!(prefs, SortPrefs { field: SortField::Date, descending: true });
        prefs.choose(SortField::Date);
        assert_eq!(prefs, SortPrefs { field: SortField::Date, descending: false });
        prefs.choose(SortField::Name);
        assert_eq!(prefs, SortPrefs { field: SortField::Name, descending: false });
        prefs.choose(SortField::Size);
        assert_eq!(prefs, SortPrefs { field: SortField::Size, descending: true });
    }

    #[test]
    fn search_covers_all_folders_and_matches_path_words() {
        let nested = NodeSummary {
            path: "/Work/annual report.pdf".into(),
            ..node("report", Some("work"), false, "annual report.pdf")
        };
        let state = State {
            items: vec![
                node("work", None, true, "Work"),
                nested,
                node("other", None, false, "photo.jpg"),
            ],
            query: "WORK ANNUAL".into(),
            ..State::default()
        };
        assert_eq!(ids(&state), ["report"]);
    }

    #[test]
    fn starred_filter_shows_only_starred_items() {
        let state = State {
            items: vec![node("a", None, false, "a.txt"), node("b", None, false, "b.txt")],
            stars: HashSet::from(["b".to_string()]),
            starred_only: true,
            ..State::default()
        };
        assert_eq!(ids(&state), ["b"]);
        let empty = State {
            query: "missing".into(),
            loaded: true,
            ..state
        };
        assert_eq!(empty.empty_text(true), "No starred items match \"missing\".");
    }

    #[test]
    fn empty_states_are_plain() {
        let empty = State { loaded: true, ..State::default() };
        assert_eq!(empty.empty_text(true), "Your drive is empty.");
        let no_match = State {
            items: vec![node("a", None, false, "a.txt")],
            query: "zzz".into(),
            loaded: true,
            ..State::default()
        };
        assert_eq!(no_match.empty_text(true), "No files match \"zzz\".");
        assert_eq!(no_match.empty_text(false), "");
    }

    #[test]
    fn sort_preference_is_remembered() {
        let dir = std::env::temp_dir().join(format!("opsdesk-find-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        let prefs = SortPrefs { field: SortField::Size, descending: false };
        prefs.save(&dir).unwrap();
        assert_eq!(SortPrefs::load(&dir), prefs);
        assert_eq!(SortPrefs::load(&dir.join("missing")), SortPrefs::default());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn move_targets_exclude_selected_folders_and_their_children() {
        let mut work = node("work", None, true, "Work");
        work.path = "/Work".into();
        let mut sub = node("sub", Some("work"), true, "Sub");
        sub.path = "/Work/Sub".into();
        let mut photos = node("photos", None, true, "Photos");
        photos.path = "/Photos".into();
        let items = vec![work, sub, photos, node("report", Some("work"), false, "report.pdf")];
        let selected = HashSet::from(["work".to_string()]);
        let targets = move_targets(&items, &selected);
        assert_eq!(targets.iter().map(|n| n.node_id.as_str()).collect::<Vec<_>>(), ["photos"]);
    }

    #[test]
    fn download_expands_selected_folders_without_duplicates() {
        let mut work = node("work", None, true, "Work");
        work.path = "/Work".into();
        let mut sub = node("sub", Some("work"), true, "Sub");
        sub.path = "/Work/Sub".into();
        let mut report = node("report", Some("work"), false, "report.pdf");
        report.path = "/Work/report.pdf".into();
        let mut nested = node("nested", Some("sub"), false, "nested.txt");
        nested.path = "/Work/Sub/nested.txt".into();
        let items = vec![work, sub, report, nested];
        let selected = HashSet::from(["work".to_string(), "report".to_string()]);
        let files = files_for_download(&items, &selected);
        assert_eq!(
            files.iter().map(|n| n.node_id.as_str()).collect::<Vec<_>>(),
            ["report", "nested"]
        );
    }
}
