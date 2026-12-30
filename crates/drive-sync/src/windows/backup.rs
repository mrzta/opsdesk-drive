//! Runs [`crate::backup`] in the background, next to the two-way sync.

use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
        Arc,
    },
    thread::{self, Scope},
    time::{Duration, Instant},
};

use anyhow::Result;
use windows::{
    core::{GUID, PCWSTR},
    Win32::{
        Foundation::{HANDLE, WAIT_FAILED, WAIT_TIMEOUT},
        Storage::FileSystem::{
            FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
            FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_RECALL_ON_OPEN, FILE_FLAG_OPEN_NO_RECALL, FILE_FLAG_SEQUENTIAL_SCAN,
            FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME,
            FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
        },
        System::{Com::CoTaskMemFree, Threading::WaitForMultipleObjects},
        UI::Shell::{
            FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Pictures, SHGetKnownFolderPath,
            KNOWN_FOLDER_FLAG,
        },
    },
};

use super::{
    account::{data_dir, drive_folders, log},
    notify, reach,
    runner::Shared,
    wide,
};
use crate::{
    backup::{self, Backup, Disk, Entry, EntryKind, Files, FolderStatus, Kind, Progress, Settings, State},
    engine::Stamp,
    status,
    vault::Vault,
};

/// Look at everything this often, in case Windows did not report a change.
const FULL_CHECK: Duration = Duration::from_secs(10 * 60);
/// The same if some folders are not watched, see [`Watcher`].
const UNWATCHED_CHECK: Duration = Duration::from_secs(2 * 60);
/// Wait for the folders to be quiet this long, so that programs can finish saving.
const QUIET: Duration = Duration::from_secs(3);
const MAX_WAIT: Duration = Duration::from_secs(30);
const MIN_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(5 * 60);

/// What the user asked for on the app's Backup page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Request {
    On(PathBuf),
    Off(PathBuf),
    /// Move the copies of missing files to the trash, of which the user saw this many.
    Remove(PathBuf, usize),
    Keep(PathBuf),
}

pub enum Message {
    /// Something in a folder changed.
    Changed,
    Now,
    /// The server lost some of what was stored before.
    Afresh,
    Request(Request),
    Quit,
}

#[derive(Debug, Clone, Default)]
pub struct Status {
    pub folders: Vec<FolderStatus>,
    /// Why the last request was refused.
    pub notice: Option<String>,
    /// How many requests were dealt with.
    pub requests: u64,
    pub files_left: usize,
    pub problem: Option<String>,
}

/// Reaches the running backup from other threads.
#[derive(Clone)]
pub struct Handle {
    messages: Sender<Message>,
    /// Ends the current run early, so that a message is heard soon.
    interrupt: Arc<AtomicBool>,
    quit: Arc<AtomicBool>,
}

impl Handle {
    pub fn tell(&self, message: Message) -> bool {
        self.interrupt.store(true, Ordering::Release);
        self.messages.send(message).is_ok()
    }
}

/// Stops the backup when dropped.
pub struct Worker<'a> {
    handle: Handle,
    shared: &'a Shared,
}

impl Drop for Worker<'_> {
    fn drop(&mut self) {
        self.shared.set_backup(None);
        self.handle.quit.store(true, Ordering::Release);
        self.handle.tell(Message::Quit);
    }
}

pub fn start<'s>(
    scope: &'s Scope<'s, '_>,
    vault: Arc<Vault>,
    shared: &'s Shared,
) -> Worker<'s> {
    let (messages, receiver) = mpsc::channel();
    let handle = Handle {
        messages,
        interrupt: Arc::default(),
        quit: Arc::default(),
    };
    shared.set_backup(Some(handle.clone()));
    let worker = Worker {
        handle: handle.clone(),
        shared,
    };
    scope.spawn(move || {
        // Fails only if its own files cannot be used, such as when the disk is full.
        while let Err(err) = work(&vault, shared, &handle, &receiver) {
            log(&format!("backup stopped: {err:#}"));
            shared.update_backup(|status| {
                status.problem = Some("Backup had to stop. It will be tried again.".into());
            });
            thread::sleep(MIN_RETRY);
            if handle.quit.load(Ordering::Acquire) {
                return;
            }
        }
    });
    worker
}

/// Damaged settings are set aside. Others that cannot be read now may be fine later.
fn load_settings(files: &Files) -> Result<(Settings, Option<String>)> {
    match Settings::load(&files.settings) {
        Ok(settings) => Ok((settings, None)),
        Err(err) if err.chain().any(|cause| cause.is::<serde_json::Error>()) => {
            log(&format!("{err:#}"));
            fs::rename(&files.settings, files.settings.with_extension("damaged"))?;
            let notice = "Your backup choices were damaged. Choose the folders again.";
            Ok((Settings::default(), Some(notice.into())))
        }
        Err(err) => Err(err),
    }
}

fn work(
    vault: &Vault,
    shared: &Shared,
    handle: &Handle,
    messages: &Receiver<Message>,
) -> Result<()> {
    let files = Files::new(&data_dir()?, &vault.fingerprint());
    let mut private = drive_folders();
    private.push(data_dir()?);
    let pc_name = std::env::var("COMPUTERNAME").unwrap_or_else(|_| "PC".into());
    let (mut settings, mut notice) = load_settings(&files)?;
    let mut requests = 0;
    let mut waiting = VecDeque::new();
    let mut watcher: Option<Watcher> = None;
    let mut report = None;
    let mut problem = None;
    let mut asking = false;
    let mut due = true;
    let mut retry = Duration::ZERO;
    loop {
        // Cleared first: a message sent after this ends the next run at once.
        handle.interrupt.store(false, Ordering::Release);
        waiting.extend(messages.try_iter());
        let known = known_folders();
        settings.follow(&known);
        for message in waiting.drain(..) {
            due = true;
            match message {
                Message::Quit => return Ok(()),
                Message::Changed => {}
                Message::Now => retry = Duration::ZERO,
                Message::Afresh => {
                    retry = Duration::ZERO;
                    settings.look_afresh();
                    settings.save(&files.settings)?;
                }
                Message::Request(request) => {
                    retry = Duration::ZERO;
                    let action = match &request {
                        Request::On(_) => crate::event_log::BackupAction::Enabled,
                        Request::Off(_) => crate::event_log::BackupAction::Disabled,
                        Request::Remove(_, _) => crate::event_log::BackupAction::RemovedMissing,
                        Request::Keep(_) => crate::event_log::BackupAction::KeptMissing,
                    };
                    notice = apply(&mut settings, request, &known, &private).err();
                    requests += 1;
                    settings.save(&files.settings)?;
                    if notice.is_none() {
                        let active = u32::try_from(settings.active().count()).unwrap_or(u32::MAX);
                        crate::event_log::global().log_backup_state_changed(action, active);
                    }
                }
            }
        }
        // At once, so that the switches in the app show what was chosen.
        let show = |report: Option<&backup::Report>, problem: &Option<String>, left| {
            let folders = backup::status(&settings, &known, report);
            shared.update_backup(|status| {
                *status = Status {
                    folders,
                    notice: notice.clone(),
                    requests,
                    files_left: left,
                    problem: problem.clone(),
                };
            });
        };
        show(report.as_ref(), &problem, 0);

        if due && !shared.is_paused() {
            let stop = || {
                handle.quit.load(Ordering::Acquire)
                    || handle.interrupt.load(Ordering::Acquire)
                    || shared.is_paused()
            };
            let progress = |progress| match progress {
                Progress::Left(left) => shared.update_backup(|status| {
                    status.files_left = left;
                    let new = status.folders.iter_mut().filter(|f| f.state == State::Waiting);
                    if left > 0 {
                        new.for_each(|folder| folder.message = "Backing up".into());
                    }
                }),
                Progress::Did(line) => shared.add_activity([line]),
                Progress::Trouble(line) => log(&line),
            };
            let result = Backup {
                vault,
                disk: &WindowsDisk,
                pc_name: &pc_name,
                files: &files,
                private: &private,
                stop: &stop,
                progress: &progress,
            }
            .run(&mut settings);
            match result {
                Ok(done) => {
                    due = done.again;
                    retry = match due && !done.unfinished {
                        true => (retry * 2).clamp(MIN_RETRY, MAX_RETRY),
                        false => Duration::ZERO,
                    };
                    problem = None;
                    // One that was cut short knows less than the one before.
                    if !stop() {
                        report = Some(done);
                    }
                }
                Err(err) => {
                    log(&format!("cannot back up: {err:#}"));
                    crate::event_log::global().log_error_or_offline(
                        crate::event_log::SyncAction::Backup,
                        crate::event_log::OfflineOperation::Backup,
                        &err,
                    );
                    crate::event_log::global().log_retry(
                        crate::event_log::RetryOperation::Backup,
                        crate::event_log::RetryReason::Other,
                        1,
                        None,
                    );
                    problem = Some(status::plain(&format!("{err:#}")));
                    due = true;
                    retry = (retry * 2).clamp(MIN_RETRY, MAX_RETRY);
                }
            }
            let folders = backup::status(&settings, &known, report.as_ref());
            let asks = folders.iter().any(|folder| folder.state == State::Question);
            if asks && !asking {
                shared.offer(notify::Kind::BackupQuestion);
            }
            asking = asks;
            shared.update_backup(|status| {
                status.folders = folders;
                status.files_left = 0;
                status.problem = problem.clone();
            });
        }

        let (watched, unwatched) = watchable(&settings)?;
        if watcher.as_ref().is_none_or(|w| w.paths != watched || w.has_ended()) {
            watcher = Watcher::start(watched, handle.messages.clone());
        }
        let pause = match due && !shared.is_paused() {
            true => retry,
            false if unwatched => UNWATCHED_CHECK,
            false => FULL_CHECK,
        };
        match messages.recv_timeout(pause) {
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
            Err(RecvTimeoutError::Timeout) => due = true,
            Ok(Message::Changed) => {
                due = true;
                let deadline = Instant::now() + MAX_WAIT;
                while Instant::now() < deadline {
                    match messages.recv_timeout(QUIET) {
                        Ok(Message::Changed) => {}
                        Ok(other) => {
                            waiting.push_back(other);
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            Ok(other) => waiting.push_back(other),
        }
    }
}

fn apply(
    settings: &mut Settings,
    request: Request,
    known: &[(Kind, PathBuf)],
    private: &[PathBuf],
) -> Result<(), String> {
    match request {
        Request::On(path) => return settings.turn_on(&path, known, private),
        Request::Off(path) => settings.turn_off(&path),
        Request::Remove(path, shown) => settings.answer(&path, true, shown),
        Request::Keep(path) => settings.answer(&path, false, 0),
    }
    Ok(())
}

/// Desktop, Documents and Pictures, wherever this user has them.
pub fn known_folders() -> Vec<(Kind, PathBuf)> {
    let find = |id: &GUID| unsafe {
        let path = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None).ok()?;
        let text = path.to_string();
        CoTaskMemFree(Some(path.0.cast()));
        text.ok().map(PathBuf::from)
    };
    [
        (Kind::Desktop, FOLDERID_Desktop),
        (Kind::Documents, FOLDERID_Documents),
        (Kind::Pictures, FOLDERID_Pictures),
    ]
    .into_iter()
    .filter_map(|(kind, id)| Some((kind, find(&id)?)))
    .collect()
}

pub struct WindowsDisk;

impl Disk for WindowsDisk {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        const ONLINE_ONLY: u32 = FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0
            | FILE_ATTRIBUTE_RECALL_ON_OPEN.0
            | FILE_ATTRIBUTE_OFFLINE.0;
        let entries = fs::read_dir(reach(dir.to_path_buf()))?.map(|entry| {
            let entry = entry?;
            let file_type = entry.file_type()?;
            let kind = if file_type.is_symlink() {
                // Junctions as well.
                EntryKind::Other
            } else if file_type.is_dir() {
                EntryKind::Folder
            } else {
                // Comes with the listing, so the file is not opened.
                let metadata = entry.metadata()?;
                if metadata.file_attributes() & ONLINE_ONLY != 0 {
                    EntryKind::OnlineOnly(stamp_of(&metadata))
                } else {
                    EntryKind::File(stamp_of(&metadata))
                }
            };
            Ok(Entry {
                name: entry.file_name(),
                kind,
            })
        });
        entries.collect()
    }

    fn stamp(&self, path: &Path) -> io::Result<Stamp> {
        Ok(stamp_of(&fs::metadata(reach(path.to_path_buf()))?))
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>> {
        // Other programs may still write, rename and delete it, which is Rust's default.
        let file: File = OpenOptions::new()
            .read(true)
            .custom_flags(FILE_FLAG_OPEN_NO_RECALL.0 | FILE_FLAG_SEQUENTIAL_SCAN.0)
            .open(reach(path.to_path_buf()))?;
        Ok(Box::new(file))
    }
}

fn stamp_of(metadata: &fs::Metadata) -> Stamp {
    Stamp {
        size: metadata.file_size(),
        writes: 0,
        modified: metadata.last_write_time(),
    }
}

/// The folders to watch, and whether there are others. A watched disk could not be ejected, so
/// only those on the disk that holds this user's data are.
fn watchable(settings: &Settings) -> Result<(Vec<PathBuf>, bool)> {
    let disk = |path: &Path| {
        let first = path.components().next();
        first.map(|part| part.as_os_str().to_ascii_lowercase())
    };
    let own = disk(&data_dir()?);
    let (watched, other): (Vec<&Path>, Vec<&Path>) =
        settings.active().partition(|path| disk(path) == own && path.is_dir());
    let watched = watched.into_iter().map(Path::to_path_buf).collect();
    Ok((watched, !other.is_empty()))
}

/// Sends [`Message::Changed`] when something in the folders changes, until dropped.
struct Watcher {
    paths: Vec<PathBuf>,
    /// Shared with the thread for as long as that runs.
    stop: Arc<AtomicBool>,
}

impl Watcher {
    fn start(paths: Vec<PathBuf>, messages: Sender<Message>) -> Option<Self> {
        if paths.is_empty() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (folders, stopped) = (paths.clone(), stop.clone());
        thread::spawn(move || {
            let handles: Vec<HANDLE> = folders.iter().filter_map(|path| watch(path)).collect();
            // `stopped` is dropped with this thread, which `has_ended` notices.
            wait_for_changes(&handles, &stopped, &messages);
            for handle in handles {
                let _ = unsafe { FindCloseChangeNotification(handle) };
            }
        });
        Some(Self { paths, stop })
    }

    fn has_ended(&self) -> bool {
        Arc::strong_count(&self.stop) == 1
    }
}

impl Drop for Watcher {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn watch(path: &Path) -> Option<HANDLE> {
    let filter = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;
    let path = wide(path);
    unsafe { FindFirstChangeNotificationW(PCWSTR(path.as_ptr()), true, filter) }.ok()
}

fn wait_for_changes(handles: &[HANDLE], stop: &AtomicBool, messages: &Sender<Message>) {
    /// The most that Windows can wait for at once.
    const MOST: usize = 64;
    let handles = &handles[..handles.len().min(MOST)];
    while !handles.is_empty() && !stop.load(Ordering::Acquire) {
        let event = unsafe { WaitForMultipleObjects(handles, false, 1000) };
        if event == WAIT_TIMEOUT {
            continue;
        }
        if event == WAIT_FAILED || messages.send(Message::Changed).is_err() {
            return;
        }
        // Take many changes in a row together. Windows notes those that happen meanwhile.
        thread::sleep(Duration::from_millis(500));
        let Some(handle) = handles.get(event.0 as usize) else {
            return;
        };
        if unsafe { FindNextChangeNotification(*handle) }.is_err() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("backup-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn the_usual_folders_are_found() {
        let found = known_folders();
        assert!(found.iter().any(|(kind, path)| *kind == Kind::Documents && path.is_absolute()));
    }

    #[test]
    fn junctions_are_not_followed_and_files_stay_usable() {
        let dir = temp_dir();
        fs::create_dir(dir.join("Real")).unwrap();
        fs::write(dir.join("a.txt"), "a").unwrap();
        let made = std::process::Command::new("cmd.exe")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(dir.join("Loop"))
            .arg(&dir)
            .status()
            .unwrap();
        assert!(made.success());
        let mut found: Vec<(String, &str)> = WindowsDisk
            .list(&dir)
            .unwrap()
            .into_iter()
            .map(|entry| {
                let kind = match entry.kind {
                    EntryKind::Folder => "folder",
                    EntryKind::File(Stamp { size: 1, .. }) => "file",
                    EntryKind::File(_) => "wrong size",
                    EntryKind::OnlineOnly(_) => "online",
                    EntryKind::Other => "other",
                };
                (entry.name.into_string().unwrap(), kind)
            })
            .collect();
        found.sort();
        let expected = [("Loop", "other"), ("Real", "folder"), ("a.txt", "file")];
        assert_eq!(found, expected.map(|(name, kind)| (name.to_string(), kind)));

        // Being read does not get in the way of other programs.
        let mut open = WindowsDisk.open(&dir.join("a.txt")).unwrap();
        fs::write(dir.join("a.txt"), "changed").unwrap();
        fs::rename(dir.join("a.txt"), dir.join("b.txt")).unwrap();
        fs::remove_file(dir.join("b.txt")).unwrap();
        open.read_to_end(&mut Vec::new()).unwrap();
        drop(open);
        let gone = WindowsDisk.stamp(&dir.join("b.txt")).unwrap_err();
        assert_eq!(gone.kind(), io::ErrorKind::NotFound);
        fs::remove_dir(dir.join("Loop")).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn changes_deep_inside_are_noticed() {
        let dir = temp_dir();
        fs::create_dir_all(dir.join("a/b")).unwrap();
        let (sender, messages) = mpsc::channel();
        let watcher = Watcher::start(vec![dir.clone()], sender).unwrap();
        thread::sleep(Duration::from_millis(500));
        fs::write(dir.join("a/b/c.txt"), "new").unwrap();
        let message = messages.recv_timeout(Duration::from_secs(10));
        assert!(matches!(message, Ok(Message::Changed)));
        assert!(!watcher.has_ended());
        drop(watcher);
        let _ = fs::remove_dir_all(dir);
    }
}
