//! Handles files received through Android's share sheet.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};

use drive_ffi::{DriveClient, NodeSummary};
use slint::{ComponentHandle, ModelRc, SharedString, VecModel};

use crate::{session, App, ShareState};

#[derive(Clone)]
struct Item {
    data: PathBuf,
    meta: PathBuf,
    name: String,
    mime: String,
    size: u64,
}

#[derive(Default)]
struct State {
    batch: Option<PathBuf>,
    deferred: HashSet<PathBuf>,
    nodes: Vec<NodeSummary>,
    stack: Vec<(String, String)>,
    uploading: bool,
    checking: bool,
}

/// Passes on how many bytes were sent, and never cancels.
struct Sent<F>(F);

impl<F: Fn(u64) + Send + Sync> drive_ffi::TransferProgress for Sent<F> {
    fn on_progress(&self, done: u64, _: u64) -> bool {
        (self.0)(done);
        true
    }
}

fn staging_root() -> Option<PathBuf> {
    if cfg!(not(target_os = "android")) {
        return None;
    }
    session::cache_dir().parent().map(|app| app.join("no_backup").join("shared-uploads"))
}

fn pending(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else { return Vec::new() };
    let mut batches: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.is_dir() && path.extension().is_none())
        .collect();
    batches.sort();
    batches
}

fn read_items(batch: &Path) -> Vec<Item> {
    let Ok(entries) = fs::read_dir(batch) else { return Vec::new() };
    let mut indexes: Vec<usize> = entries
        .flatten()
        .filter_map(|entry| {
            let text = entry.file_name().to_string_lossy().into_owned();
            text.strip_suffix(".meta")?.parse().ok()
        })
        .collect();
    indexes.sort_unstable();
    indexes.dedup();
    indexes
        .into_iter()
        .filter_map(|index| {
            let meta = batch.join(format!("{index}.meta"));
            let data = batch.join(format!("{index}.data"));
            let text = fs::read_to_string(&meta).ok()?;
            let size = fs::metadata(&data).ok()?.len();
            let (mime, name) = text.split_once('\n')?;
            if name.is_empty() || mime.is_empty() {
                return None;
            }
            Some(Item {
                data,
                meta,
                name: name.to_string(),
                mime: mime.to_string(),
                size,
            })
        })
        .collect()
}

fn subfolders<'a>(nodes: &'a [NodeSummary], parent: Option<&str>) -> Vec<&'a NodeSummary> {
    let mut folders: Vec<&NodeSummary> = nodes
        .iter()
        .filter(|node| node.is_dir && node.parent_id.as_deref() == parent)
        .collect();
    folders.sort_by_key(|a| a.name.to_lowercase());
    folders
}

fn describe(items: &[Item]) -> String {
    match items {
        [one] => one.name.clone(),
        [first, rest @ ..] => format!("{} and {} more", first.name, rest.len()),
        [] => String::new(),
    }
}

fn render(app: &App, state: &State) {
    let parent = state.stack.last().map(|(id, _)| id.as_str());
    let names: Vec<SharedString> = subfolders(&state.nodes, parent)
        .into_iter()
        .map(|node| node.name.as_str().into())
        .collect();
    let location = std::iter::once("Drive")
        .chain(state.stack.iter().map(|(_, name)| name.as_str()))
        .collect::<Vec<_>>()
        .join(" / ");
    let ui = app.global::<ShareState>();
    ui.set_folders(ModelRc::new(VecModel::from(names)));
    ui.set_location(location.into());
    ui.set_can_go_up(!state.stack.is_empty());
}

fn fraction(done: u64, total: u64) -> f32 {
    if total == 0 {
        0.0
    } else {
        (done as f64 / total as f64).min(1.0) as f32
    }
}

fn show_pending(app: &App, root: &Path, state: &Arc<Mutex<State>>) {
    let batch = {
        let mut guard = state.lock().unwrap();
        if guard.checking || guard.uploading || guard.batch.is_some() {
            return;
        }
        guard.checking = true;
        pending(root)
            .into_iter()
            .find(|batch| !guard.deferred.contains(batch))
    };
    let Some(batch) = batch else {
        state.lock().unwrap().checking = false;
        return;
    };
    let weak = app.as_weak();
    let state_thread = state.clone();
    std::thread::spawn(move || {
        let stored = session::load_session();
        let items = read_items(&batch);
        let result = stored.and_then(|stored| {
            DriveClient::from_session(stored.server, stored.token, stored.kek).ok()
        });
        let _ = weak.upgrade_in_event_loop(move |app| {
            let mut guard = state_thread.lock().unwrap();
            guard.checking = false;
            if items.is_empty() {
                let _ = fs::remove_dir(&batch);
                return;
            }
            let ui = app.global::<ShareState>();
            if result.is_none() {
                app.set_status("Sign in to upload shared files.".into());
                ui.set_visible(false);
                return;
            }
            let drive = result.unwrap();
            guard.batch = Some(batch);
            guard.nodes.clear();
            guard.stack.clear();
            ui.set_summary(describe(&items).into());
            ui.set_finished(false);
            ui.set_uploading(false);
            ui.set_progress(0.0);
            ui.set_message("Loading folders…".into());
            ui.set_ready(false);
            render(&app, &guard);
            ui.set_visible(true);
            let weak = app.as_weak();
            let state_thread = state_thread.clone();
            drop(guard);
            std::thread::spawn(move || {
                let result = drive.list_nodes();
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let ui = app.global::<ShareState>();
                    match result {
                        Ok(nodes) => {
                            state_thread.lock().unwrap().nodes = nodes;
                            render(&app, &state_thread.lock().unwrap());
                            ui.set_ready(true);
                            ui.set_message("Choose a folder".into());
                        }
                        Err(error) => ui.set_message(format!("Could not list folders: {error}").into()),
                    }
                });
            });
        });
    });
}

fn upload(app: &App, state: &Arc<Mutex<State>>) {
    let (batch, parent, target) = {
        let mut guard = state.lock().unwrap();
        if guard.uploading {
            return;
        }
        let Some(batch) = guard.batch.clone() else { return };
        guard.uploading = true;
        let (parent, target) = match guard.stack.last() {
            Some((id, name)) => (Some(id.clone()), name.clone()),
            None => (None, "Drive".to_string()),
        };
        (batch, parent, target)
    };
    let ui = app.global::<ShareState>();
    ui.set_uploading(true);
    ui.set_progress(0.0);
    ui.set_message("Uploading…".into());
    let weak = app.as_weak();
    let state_thread = state.clone();
    std::thread::spawn(move || {
        let Some(stored) = session::load_session() else {
            let _ = weak.upgrade_in_event_loop(move |app| {
                state_thread.lock().unwrap().uploading = false;
                let ui = app.global::<ShareState>();
                ui.set_uploading(false);
                ui.set_message("Sign in again to upload these files.".into());
            });
            return;
        };
        let Ok(drive) = DriveClient::from_session(stored.server, stored.token, stored.kek) else {
            let _ = weak.upgrade_in_event_loop(move |app| {
                state_thread.lock().unwrap().uploading = false;
                let ui = app.global::<ShareState>();
                ui.set_uploading(false);
                ui.set_message("Could not restore the account. Sign in again.".into());
            });
            return;
        };
        let items = read_items(&batch);
        let total: u64 = items.iter().map(|item| item.size).sum();
        let mut done = 0u64;
        let mut uploaded = 0usize;
        let mut failure = None;
        for (index, item) in items.iter().enumerate() {
            let label = format!("Uploading {} ({} of {})", item.name, index + 1, items.len());
            let weak = weak.clone();
            let report = move |sent: u64| {
                let weak = weak.clone();
                let label = label.clone();
                let progress = fraction(done + sent, total);
                let _ = weak.upgrade_in_event_loop(move |app| {
                    let ui = app.global::<ShareState>();
                    ui.set_message(label.into());
                    ui.set_progress(progress);
                });
            };
            report(0);
            match drive.upload_file_with_progress(
                item.data.to_string_lossy().into_owned(),
                item.name.clone(),
                item.mime.clone(),
                parent.clone(),
                false,
                Some(Arc::new(Sent(report))),
            ) {
                Ok(_) => {
                    uploaded += 1;
                    if fs::remove_file(&item.meta).is_ok() {
                        let _ = fs::remove_file(&item.data);
                    } else {
                        failure = Some(format!("Uploaded {}, but the copy could not be removed", item.name));
                    }
                }
                Err(error) => failure = Some(format!("{}: {}", item.name, error)),
            }
            done += item.size;
        }
        let left = read_items(&batch);
        if left.is_empty() {
            let _ = fs::remove_dir(&batch);
        }
        let count = items.len();
        let _ = weak.upgrade_in_event_loop(move |app| {
            state_thread.lock().unwrap().uploading = false;
            let ui = app.global::<ShareState>();
            ui.set_uploading(false);
            if left.is_empty() {
                ui.set_finished(true);
                ui.set_message(format!("Uploaded {uploaded} of {count} to {target}").into());
                app.invoke_refresh();
            } else {
                ui.set_summary(describe(&left).into());
                ui.set_message(format!(
                    "Uploaded {uploaded} of {count}. The rest is kept on this phone. {}",
                    failure.unwrap_or_default()
                ).into());
            }
        });
    });
}

/// The timer is the keep-alive for share-sheet polling.
pub fn install(app: &App) -> slint::Timer {
    let timer = slint::Timer::default();
    let Some(root) = staging_root() else { return timer };
    let state = Arc::new(Mutex::new(State::default()));
    let ui = app.global::<ShareState>();

    let weak = app.as_weak();
    let state_cb = state.clone();
    ui.on_open(move |index| {
        let app = weak.unwrap();
        let mut guard = state_cb.lock().unwrap();
        let parent = guard.stack.last().map(|(id, _)| id.as_str());
        let chosen = subfolders(&guard.nodes, parent)
            .get(index as usize)
            .map(|node| (node.node_id.clone(), node.name.clone()));
        if let Some(folder) = chosen {
            guard.stack.push(folder);
            render(&app, &guard);
        }
    });

    let weak = app.as_weak();
    let state_cb = state.clone();
    ui.on_go_up(move || {
        let app = weak.unwrap();
        state_cb.lock().unwrap().stack.pop();
        render(&app, &state_cb.lock().unwrap());
    });

    let weak = app.as_weak();
    let state_cb = state.clone();
    let root_cb = root.clone();
    ui.on_reload(move || show_pending(&weak.unwrap(), &root_cb, &state_cb));

    let weak = app.as_weak();
    let state_cb = state.clone();
    ui.on_upload(move || upload(&weak.unwrap(), &state_cb));

    let weak = app.as_weak();
    let state_cb = state.clone();
    ui.on_later(move || {
        let mut guard = state_cb.lock().unwrap();
        if let Some(batch) = guard.batch.take() {
            guard.deferred.insert(batch);
        }
        drop(guard);
        weak.unwrap().global::<ShareState>().set_visible(false);
    });

    let weak = app.as_weak();
    let state_cb = state.clone();
    ui.on_discard(move || {
        let app = weak.unwrap();
        let ui = app.global::<ShareState>();
        let mut guard = state_cb.lock().unwrap();
        if guard.uploading {
            return;
        }
        if let Some(batch) = guard.batch.take()
            && let Err(error) = fs::remove_dir_all(&batch) {
                guard.batch = Some(batch);
                ui.set_message(format!("Could not discard: {error}").into());
                return;
            }
        ui.set_visible(false);
    });

    let weak = app.as_weak();
    let state_timer = state.clone();
    timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
        if let Some(app) = weak.upgrade() {
            show_pending(&app, &root, &state_timer);
        }
    });
    timer
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opsdesk-share-{label}-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn pending_batches_are_complete_directories_oldest_first() {
        let root = temp("pending");
        fs::create_dir(root.join("2-b")).unwrap();
        fs::create_dir(root.join("1-a")).unwrap();
        fs::create_dir(root.join("3-c.partial")).unwrap();
        assert_eq!(pending(&root), [root.join("1-a"), root.join("2-b")]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn only_complete_items_are_read() {
        let batch = temp("items");
        fs::write(batch.join("0.meta"), "text/plain\na.txt").unwrap();
        fs::write(batch.join("0.data"), b"a").unwrap();
        fs::write(batch.join("1.meta"), "image/png\nb.png").unwrap();
        fs::write(batch.join("1.data"), b"bb").unwrap();
        fs::write(batch.join("bad.meta"), "missing").unwrap();
        let items = read_items(&batch);
        assert_eq!(items.len(), 2);
        assert_eq!(items[1].name, "b.png");
        assert_eq!(items[1].size, 2);
        fs::remove_file(&items[0].meta).unwrap();
        let _ = fs::remove_file(&items[0].data);
        assert_eq!(read_items(&batch).len(), 1);
        fs::remove_dir_all(batch).unwrap();
    }

    #[test]
    fn progress_is_bounded() {
        assert_eq!(fraction(0, 0), 0.0);
        assert_eq!(fraction(1, 4), 0.25);
        assert_eq!(fraction(9, 4), 1.0);
    }
}
