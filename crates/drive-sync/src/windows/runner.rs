//! Keeps syncing in the background and tells the tray icon how it is going.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::{
    account::{data_dir, folder_for, log, selection_path, Account, PendingDeletes},
    folder::ExplorerFolder,
    icon, menu,
    notify::{Notification, Notifier},
    power,
};
use crate::{
    delete_guard::DeleteGuard,
    engine::{Engine, Report},
    free_space::Policy,
    freshness::{self, Freshness},
    ignore::Rules,
    selective::Selection,
    settings::Settings,
    status::{self, Progress, StatusFile},
    vault::Vault,
};

/// How often to check for changes made on other devices. This asks the server only if it cannot be
/// waited on.
const POLL: Duration = Duration::from_secs(10);
/// Compare everything this often even if nothing seems to have changed.
const FULL_CHECK: Duration = Duration::from_secs(10 * 60);
/// Wait for the folder to be quiet this long, so that programs can finish saving.
const QUIET: Duration = Duration::from_millis(1500);
const MAX_WAIT: Duration = Duration::from_secs(20);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// Pause between waits on the server, so that many changes in a row are taken together.
const BETWEEN_WAITS: Duration = Duration::from_secs(1);
/// How often to look for downloaded files that can safely go back to online-only.
const FREE_SPACE_EVERY: Duration = Duration::from_secs(10 * 60);
/// The server is not being waited on, so it has to be polled.
const NOT_LIVE: i64 = -1;

pub enum Event {
    /// Something in the folder changed.
    Changed,
    /// The server has news.
    Remote,
    SyncNow,
    SetPaused(bool),
    DeleteEverywhere,
    PutBack,
    /// The user accepted the server's older state, for example after restoring a backup.
    AcceptOlderState,
    Reconnect,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Starting,
    Syncing,
    UpToDate,
    Paused,
    NeedsAttention,
    Problem,
}

impl State {
    fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Syncing => "syncing",
            Self::UpToDate => "up_to_date",
            Self::Paused => "paused",
            Self::NeedsAttention => "needs_attention",
            Self::Problem => "problem",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    pub message: String,
    /// Newest first.
    pub activity: VecDeque<String>,
    pub folder: Option<PathBuf>,
    /// Files still waiting to be uploaded.
    pub files_left: usize,
}

pub struct Shared {
    status: Mutex<Status>,
    notifier: Mutex<Notifier>,
    /// Redraws the tray icon.
    notify: Box<dyn Fn() + Send + Sync>,
    show_notification: Box<dyn Fn(Notification) + Send + Sync>,
    /// Where the app reads the status from, and what was last written there.
    status_file: Option<PathBuf>,
    written: Mutex<String>,
}

impl Shared {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            status: Mutex::new(Status {
                state: State::Starting,
                message: "Getting ready".to_string(),
                activity: VecDeque::new(),
                folder: None,
                files_left: 0,
            }),
            notifier: Mutex::new(Notifier::new()),
            notify: Box::new(notify),
            show_notification: Box::new(|_| {}),
            status_file: None,
            written: Mutex::default(),
        }
    }

    /// Also keep `path` up to date for the app to show.
    pub fn writing_status(mut self, path: PathBuf) -> Self {
        self.status_file = Some(path);
        self
    }

    pub fn with_notifications(
        notify: impl Fn() + Send + Sync + 'static,
        show_notification: impl Fn(Notification) + Send + Sync + 'static,
    ) -> Self {
        let mut shared = Self::new(notify);
        shared.show_notification = Box::new(show_notification);
        shared
    }

    pub fn get(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn update(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
        self.publish();
        (self.notify)();
    }

    /// Write the status file if it is out of date, including after a write that failed.
    fn publish(&self) {
        let Some(path) = &self.status_file else {
            return;
        };
        let mut written = self.written.lock().unwrap_or_else(PoisonError::into_inner);
        let status = self.get();
        let message = match status.state {
            State::Problem => status::plain(&status.message),
            _ => status.message,
        };
        let file = StatusFile {
            state: status.state.name(),
            message: &message,
            activity: status.activity.iter().map(String::as_str).collect(),
            files_left: status.files_left,
        };
        let Ok(contents) = serde_json::to_string(&file) else {
            return;
        };
        if *written != contents && status::write(path, &contents).is_ok() {
            *written = contents;
        }
    }

    fn set_files_left(&self, left: usize) {
        if self.get().files_left != left {
            self.update(|status| status.files_left = left);
        }
    }

    fn set(&self, state: State, message: impl Into<String>) {
        let message = message.into();
        self.update(|status| (status.state, status.message) = (state, message));
    }

    fn show(&self, notification: Notification) {
        (self.show_notification)(notification);
    }

    fn offer(&self, kind: super::notify::Kind) {
        let now = std::time::SystemTime::now();
        let offered = self
            .notifier
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .offer(kind, now);
        if offered {
            self.show(Notification::for_kind(kind));
        }
    }

    fn observe_activity(&self, activity: &[String]) {
        let kinds = self
            .notifier
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .for_activity(activity, std::time::SystemTime::now());
        for kind in kinds {
            self.show(Notification::for_kind(kind));
        }
    }

    fn observe_problem(&self, is_problem: bool) {
        let kind = self
            .notifier
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .observe_problem(is_problem, std::time::SystemTime::now());
        if let Some(kind) = kind {
            self.show(Notification::for_kind(kind));
        }
    }
}

/// Run until told to quit.
pub fn run(account: &Account, shared: &Shared, events: &Receiver<Event>, sender: &Sender<Event>) {
    // Outlives sessions, so that reconnecting does not resume a paused sync.
    let mut paused = false;
    loop {
        match session(account, shared, events, sender, &mut paused) {
            Ok(Next::Quit) => return,
            Ok(Next::Reconnect) => {}
            Err(err) => {
                log(&format!("{err:#}"));
                if paused {
                    shared.set(State::Paused, "Paused");
                } else {
                    if format!("{err:#}").contains("signed out") {
                        shared.offer(super::notify::Kind::SignIn);
                        shared.set(State::Problem, "Sign in again in OpsDesk Drive");
                    } else {
                        shared.set(
                            State::Problem,
                            "Could not update. Open OpsDesk Drive and try again.",
                        );
                    }
                }
                shared.observe_problem(true);
                if wait(shared, events, Duration::from_secs(15), &mut paused) {
                    return;
                }
            }
        }
    }
}

enum Next {
    Quit,
    Reconnect,
}

/// Wait before trying again. True if asked to quit meanwhile.
fn wait(shared: &Shared, events: &Receiver<Event>, time: Duration, paused: &mut bool) -> bool {
    let until = Instant::now() + time;
    loop {
        match events.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return true,
            Ok(Event::SyncNow) | Err(RecvTimeoutError::Timeout) => return false,
            Ok(Event::SetPaused(on)) => {
                *paused = on;
                if !on {
                    return false;
                }
                shared.set(State::Paused, "Paused");
            }
            Ok(_) => {}
        }
    }
}

fn session(
    account: &Account,
    shared: &Shared,
    events: &Receiver<Event>,
    sender: &Sender<Event>,
    paused: &mut bool,
) -> Result<Next> {
    if !*paused {
        shared.set(State::Starting, "Getting ready");
    }
    let data = data_dir()?;
    let vault = Arc::new(
        Vault::from_session(&account.server, &account.session_token, &account.kek)?
            .with_data_dir(data.clone()),
    );
    let fingerprint = vault.fingerprint();
    let root = folder_for(&fingerprint, &account.server)?;
    let icon = icon::save(&data)?;
    let pending = PendingDeletes::new(&fingerprint)?;
    let choice_path = selection_path(&fingerprint)?;
    let mut deleted = pending.load();
    let mut guard = DeleteGuard::load(data.join(format!("delete-guard-{fingerprint}.json")));
    if let Err(err) = apply_put_back(&mut guard, &mut deleted, &pending) {
        log(&format!("could not put deleted items back: {err:#}"));
    }
    let mut freshness = Freshness::open(
        data.join(format!("freshness-{fingerprint}.bin")),
        vault.local_state_key(freshness::KEY_CONTEXT),
    )?;
    let (folder, _connection) =
        ExplorerFolder::connect(&root, &icon, vault.clone(), sender.clone())?;
    let folder = Arc::new(folder);
    let remote = watch_server(vault.clone(), sender.clone());
    shared.update(|status| status.folder = Some(root.clone()));
    log(&format!("connected {}", root.display()));
    // Syncing matters more than the menu entries.
    if let Err(err) = menu::register(&root) {
        log(&format!("could not add the File Explorer menu entries: {err:#}"));
    }

    let pinning = Arc::new(AtomicBool::new(false));
    let freeing = Arc::new(AtomicBool::new(false));
    if *paused {
        shared.set(State::Paused, "Paused");
    }
    let mut last_change = None;
    let mut last_sync: Option<Instant> = None;
    let mut last_free_space: Option<Instant> = None;
    let mut last_held = None;
    let mut retry = Duration::ZERO;
    let mut due = true;
    let mut accept_older = false;
    loop {
        shared.publish();
        let settings = Settings::load();
        let rules = Rules::from_settings(&settings);
        vault.set_speed_limits(
            settings.max_upload_bytes_per_second,
            settings.max_download_bytes_per_second,
        );
        let auto_pause = power::pause_reason(&settings);
        let stopped = *paused || auto_pause.is_some();
        if let Some(reason) = auto_pause {
            // Once the connection or battery allows it, sync without waiting for another change.
            due = true;
            let status = shared.get();
            if status.state != State::Paused || status.message != reason {
                shared.set(State::Paused, reason);
            }
        } else if *paused {
            let status = shared.get();
            if status.state != State::Paused || status.message != "Paused" {
                shared.set(State::Paused, "Paused");
            }
        }
        if due && !stopped {
            shared.set(State::Syncing, "Updating files");
            if let Err(err) = apply_put_back(&mut guard, &mut deleted, &pending) {
                log(&format!("could not put deleted items back: {err:#}"));
            }
            // Read first, so that a change made during the run is picked up by the next one.
            let mut accepted_now = false;
            let result = vault.latest_change().and_then(|change| {
                let (nodes, _) = vault.list()?;
                let seen: Vec<_> = nodes
                    .values()
                    .map(|node| (node.id, node.version))
                    .collect();
                if accept_older {
                    freshness.accept(change, &seen)?;
                    accepted_now = true;
                } else if let Some(backwards) = freshness.check(change, &seen) {
                    log(&format!("server went backwards: {backwards:?}"));
                    return Ok((
                        change,
                        Report {
                            problems: vec![backwards.message().to_string()],
                            ..Report::default()
                        },
                    ));
                } else {
                    freshness.record(change, &seen)?;
                }
                let taken = folder.take_deleted();
                deleted.extend(taken.iter().copied());
                if let Err(err) = pending.save(&deleted) {
                    folder.restore_deleted(taken);
                    return Err(err).context("could not save pending deletions");
                }
                let counted = Progress::with_rules(&*folder, rules.clone(), |left| {
                    shared.set_files_left(left);
                });
                let engine = Engine {
                    vault: &vault,
                    folder: &counted,
                };
                let choice = Selection::load(&choice_path);
                let report =
                    engine.sync_with_rules(&mut deleted, &guard, choice.hidden(), &rules);
                pending.save(&deleted)?;
                Ok((change, report?))
            });
            if let Err(err) = guard.retain_pending(&deleted) {
                log(&format!("could not save delete choices: {err:#}"));
            }
            if accepted_now {
                accept_older = false;
            }
            last_sync = Some(Instant::now());
            match result {
                Ok((change, report)) => {
                    last_change = Some(change);
                    due = report.again;
                    last_held = report.held_deletions.clone();
                    if last_held.is_some() {
                        shared.offer(super::notify::Kind::NeedsAttention);
                    }
                    report.problems.iter().for_each(|line| log(line));
                    shared.observe_activity(&report.activity);
                    shared.observe_problem(!report.problems.is_empty());
                    let state = match (&last_held, report.problems.first()) {
                        (Some(held), _) => (
                            State::NeedsAttention,
                            format!(
                                "Needs attention: {} of {} items were deleted on this device. Choose in the tray menu.",
                                held.deleted, held.total
                            ),
                        ),
                        (None, Some(_)) => (
                            State::Problem,
                            "Could not update every file. Open the folder.".to_string(),
                        ),
                        (None, None) => (State::UpToDate, "Up to date".to_string()),
                    };
                    shared.update(|status| {
                        (status.state, status.message) = state;
                        for line in report.activity {
                            status.activity.push_front(line);
                        }
                        status.activity.truncate(8);
                    });
                    keep_pins(&folder, &pinning);
                }
                Err(err) => {
                    log(&format!("{err:#}"));
                    if format!("{err:#}").contains("signed out") {
                        shared.offer(super::notify::Kind::SignIn);
                        shared.set(State::Problem, "Sign in again in OpsDesk Drive");
                    } else {
                        shared.set(
                            State::Problem,
                            "Could not update. Open OpsDesk Drive and try again.",
                        );
                    }
                    shared.observe_problem(true);
                }
            }
            retry = if due {
                (retry * 2).clamp(Duration::from_secs(2), MAX_RETRY)
            } else {
                Duration::ZERO
            };
        }

        let space_policy = Policy::from_settings(&settings);
        if space_policy.enabled
            && last_free_space.is_none_or(|at| at.elapsed() >= FREE_SPACE_EVERY)
        {
            last_free_space = Some(Instant::now());
            free_up_space(&folder, &root, &space_policy, &freeing);
        }

        let pause = if due && !stopped { retry } else { POLL };
        match events.recv_timeout(pause) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return Ok(Next::Quit),
            Ok(Event::Reconnect) => return Ok(Next::Reconnect),
            Ok(Event::SyncNow) => due = true,
            Ok(Event::AcceptOlderState) => {
                accept_older = true;
                due = true;
            }
            Ok(Event::Remote) => {
                // The newest number, as a sync may already have covered what this event was for.
                let change = remote.load(Ordering::Acquire);
                due |= change != NOT_LIVE && Some(change) != last_change;
            }
            Ok(Event::SetPaused(on)) => {
                *paused = on;
                due = true;
                if on {
                    shared.set(State::Paused, "Paused");
                }
            }
            Ok(Event::DeleteEverywhere) => {
                if let Some(held) = last_held.clone() {
                    match guard.approve(held.ids.iter().copied()) {
                        Ok(()) => {
                            last_held = None;
                            due = true;
                        }
                        Err(err) => {
                            log(&format!("could not save delete choice: {err:#}"));
                            shared.set(State::Problem, format!("Could not save that choice: {err:#}"));
                            due = true;
                        }
                    }
                }
            }
            Ok(Event::PutBack) => {
                if let Some(held) = last_held.clone() {
                    let result = guard
                        .put_back(held.ids.iter().copied())
                        .and_then(|()| apply_put_back(&mut guard, &mut deleted, &pending));
                    match result {
                        Ok(()) => {
                            last_held = None;
                            due = true;
                        }
                        Err(err) => {
                            log(&format!("could not save put-back choice: {err:#}"));
                            shared.set(State::Problem, format!("Could not save that choice: {err:#}"));
                            due = true;
                        }
                    }
                }
            }
            Ok(Event::Changed) => {
                due = true;
                let deadline = Instant::now() + MAX_WAIT;
                while Instant::now() < deadline {
                    match events.recv_timeout(QUIET) {
                        // A sync follows anyway, so news from the server must not cut the
                        // quiet time short.
                        Ok(Event::Changed | Event::SyncNow | Event::Remote) => {}
                        Ok(other) => {
                            // Handled next time round.
                            sender.send(other).context("events closed")?;
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) if stopped || due => {}
            Err(RecvTimeoutError::Timeout) if folder.has_deleted() => due = true,
            Err(RecvTimeoutError::Timeout) => {
                // While the server is being waited on, its latest number is already known.
                let latest = match remote.load(Ordering::Acquire) {
                    NOT_LIVE => vault.latest_change(),
                    change => Ok(change),
                };
                match latest {
                    Ok(change) => {
                        due = Some(change) != last_change
                            || last_sync.is_none_or(|at| at.elapsed() > FULL_CHECK);
                    }
                    // The next run reports what is wrong.
                    Err(_) => due = true,
                }
            }
        }
    }
}

/// Apply a saved "Put them back" choice, including one from before a restart.
fn apply_put_back(
    guard: &mut DeleteGuard,
    deleted: &mut HashSet<Uuid>,
    pending: &PendingDeletes,
) -> Result<()> {
    if guard.put_back_ids().is_empty() {
        return Ok(());
    }
    for id in guard.put_back_ids() {
        deleted.remove(id);
    }
    pending.save(deleted)?;
    guard.clear_put_back()
}

/// Wait on the server in the background, sending [`Event::Remote`] when something changes there.
/// Returns the latest change number, or [`NOT_LIVE`] while it has to be polled for instead.
/// Stops some time after that is dropped.
fn watch_server(vault: Arc<Vault>, events: Sender<Event>) -> Arc<AtomicI64> {
    let latest = Arc::new(AtomicI64::new(NOT_LIVE));
    let shared = Arc::downgrade(&latest);
    thread::spawn(move || {
        // Less than any change number, so that the first answer comes at once.
        let mut since = NOT_LIVE;
        loop {
            let result = vault.wait_for_change(since);
            // Gone once the session is over.
            let Some(latest) = shared.upgrade() else {
                return;
            };
            let pause = match result {
                Ok(Some(change)) => {
                    latest.store(change, Ordering::Release);
                    if change != since {
                        since = change;
                        if events.send(Event::Remote).is_err() {
                            return;
                        }
                    }
                    BETWEEN_WAITS
                }
                // An older server, which may be updated while this runs.
                Ok(None) => {
                    latest.store(NOT_LIVE, Ordering::Release);
                    MAX_RETRY
                }
                // Polling reports what is wrong.
                Err(_) => {
                    latest.store(NOT_LIVE, Ordering::Release);
                    POLL
                }
            };
            drop(latest);
            thread::sleep(pause);
        }
    });
    latest
}

/// Download or free up files as chosen in File Explorer, without holding up syncing.
fn keep_pins(folder: &Arc<ExplorerFolder>, busy: &Arc<AtomicBool>) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let (folder, busy) = (folder.clone(), busy.clone());
    thread::spawn(move || {
        if let Err(err) = folder.apply_pins() {
            log(&format!("could not keep files on this device: {err:#}"));
        }
        busy.store(false, Ordering::Release);
    });
}

/// Make old or low-disk files online-only again, without holding up syncing.
fn free_up_space(
    folder: &Arc<ExplorerFolder>,
    root: &Path,
    policy: &Policy,
    busy: &Arc<AtomicBool>,
) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let (folder, root, policy, busy) = (
        folder.clone(),
        root.to_path_buf(),
        *policy,
        busy.clone(),
    );
    thread::spawn(move || {
        if let Err(err) = super::free_space::run(&folder, &root, &policy) {
            log(&format!("could not free up space: {err:#}"));
        }
        busy.store(false, Ordering::Release);
    });
}
