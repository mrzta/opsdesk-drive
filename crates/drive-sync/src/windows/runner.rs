//! Keeps syncing in the background and tells the tray icon how it is going.

use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};

use super::{
    account::{data_dir, folder_for, log, Account, PendingDeletes},
    folder::ExplorerFolder,
    icon,
    notify::{Notification, Notifier},
};
use crate::{engine::Engine, vault::Vault};

/// How often to ask the server for changes made on other devices.
const POLL: Duration = Duration::from_secs(10);
/// Compare everything this often even if nothing seems to have changed.
const FULL_CHECK: Duration = Duration::from_secs(10 * 60);
/// Wait for the folder to be quiet this long, so that programs can finish saving.
const QUIET: Duration = Duration::from_millis(1500);
const MAX_WAIT: Duration = Duration::from_secs(20);
const MAX_RETRY: Duration = Duration::from_secs(60);

pub enum Event {
    /// Something in the folder changed.
    Changed,
    SyncNow,
    SetPaused(bool),
    Reconnect,
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum State {
    Starting,
    Syncing,
    UpToDate,
    Paused,
    Problem,
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    pub message: String,
    /// Newest first.
    pub activity: VecDeque<String>,
    pub folder: Option<PathBuf>,
}

pub struct Shared {
    status: Mutex<Status>,
    notifier: Mutex<Notifier>,
    /// Redraws the tray icon.
    notify: Box<dyn Fn() + Send + Sync>,
    show_notification: Box<dyn Fn(Notification) + Send + Sync>,
}

impl Shared {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            status: Mutex::new(Status {
                state: State::Starting,
                message: "Starting".to_string(),
                activity: VecDeque::new(),
                folder: None,
            }),
            notifier: Mutex::new(Notifier::new()),
            notify: Box::new(notify),
            show_notification: Box::new(|_| {}),
        }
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
        (self.notify)();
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
    loop {
        match session(account, shared, events, sender) {
            Ok(Next::Quit) => return,
            Ok(Next::Reconnect) => {}
            Err(err) => {
                log(&format!("{err:#}"));
                shared.set(State::Problem, format!("{err:#}"));
                if format!("{err:#}").contains("signed out") {
                    shared.offer(super::notify::Kind::SignIn);
                }
                shared.observe_problem(true);
                if wait(events, Duration::from_secs(15)) {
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
fn wait(events: &Receiver<Event>, time: Duration) -> bool {
    let until = Instant::now() + time;
    loop {
        match events.recv_timeout(until.saturating_duration_since(Instant::now())) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return true,
            Ok(Event::SyncNow) | Err(RecvTimeoutError::Timeout) => return false,
            Ok(_) => {}
        }
    }
}

fn session(
    account: &Account,
    shared: &Shared,
    events: &Receiver<Event>,
    sender: &Sender<Event>,
) -> Result<Next> {
    shared.set(State::Starting, "Connecting");
    let vault = Arc::new(Vault::from_session(
        &account.server,
        &account.session_token,
        &account.kek,
    )?);
    let fingerprint = vault.fingerprint();
    let root = folder_for(&fingerprint, &account.server)?;
    let icon = icon::save(&data_dir()?)?;
    let pending = PendingDeletes::new(&fingerprint)?;
    let mut deleted = pending.load();
    let (folder, _connection) =
        ExplorerFolder::connect(&root, &icon, vault.clone(), sender.clone())?;
    let folder = Arc::new(folder);
    shared.update(|status| status.folder = Some(root.clone()));
    log(&format!("connected {}", root.display()));

    let pinning = Arc::new(AtomicBool::new(false));
    let mut paused = false;
    let mut last_change = None;
    let mut last_sync: Option<Instant> = None;
    let mut retry = Duration::ZERO;
    let mut due = true;
    loop {
        if due && !paused {
            shared.set(State::Syncing, "Syncing");
            // Read first, so that a change made during the run is picked up by the next one.
            let result = vault.latest_change().and_then(|change| {
                deleted.extend(folder.take_deleted());
                pending.save(&deleted)?;
                let engine = Engine {
                    vault: &vault,
                    folder: &*folder,
                };
                let report = engine.sync(&mut deleted);
                pending.save(&deleted)?;
                Ok((change, report?))
            });
            last_sync = Some(Instant::now());
            match result {
                Ok((change, report)) => {
                    last_change = Some(change);
                    due = report.again;
                    report.problems.iter().for_each(|line| log(line));
                    shared.observe_activity(&report.activity);
                    shared.observe_problem(!report.problems.is_empty());
                    let state = match report.problems.first() {
                        Some(problem) => (State::Problem, problem.clone()),
                        None => (State::UpToDate, "Up to date".to_string()),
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
                    let message = format!("Cannot sync: {err:#}");
                    if message.contains("signed out") {
                        shared.offer(super::notify::Kind::SignIn);
                    }
                    shared.observe_problem(true);
                    shared.set(State::Problem, message);
                }
            }
            retry = if due {
                (retry * 2).clamp(Duration::from_secs(2), MAX_RETRY)
            } else {
                Duration::ZERO
            };
        }

        let pause = if due && !paused { retry } else { POLL };
        match events.recv_timeout(pause) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return Ok(Next::Quit),
            Ok(Event::Reconnect) => return Ok(Next::Reconnect),
            Ok(Event::SyncNow) => due = true,
            Ok(Event::SetPaused(on)) => {
                paused = on;
                due = true;
                if on {
                    shared.set(State::Paused, "Paused");
                }
            }
            Ok(Event::Changed) => {
                due = true;
                let deadline = Instant::now() + MAX_WAIT;
                while Instant::now() < deadline {
                    match events.recv_timeout(QUIET) {
                        Ok(Event::Changed | Event::SyncNow) => {}
                        Ok(other) => {
                            // Handled next time round.
                            sender.send(other).context("events closed")?;
                            break;
                        }
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) if paused || due => {}
            Err(RecvTimeoutError::Timeout) => match vault.latest_change() {
                Ok(change) => {
                    due = Some(change) != last_change
                        || last_sync.is_none_or(|at| at.elapsed() > FULL_CHECK);
                }
                // The next run reports what is wrong.
                Err(_) => due = true,
            },
        }
    }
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
