//! Keeps syncing in the background and tells the tray icon how it is going.

use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc::{Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, PoisonError,
    },
    thread::{self, Scope},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use uuid::Uuid;

use super::{
    account::{data_dir, folder_for, log, mark_folder, selection_path, Account, PendingDeletes},
    backup,
    folder::ExplorerFolder,
    icon, menu, package,
    notify::{Notification, Notifier},
    power,
    shared::{self, FolderStatus as SharedStatus},
};
use crate::{
    backup::State as FolderState,
    delete_guard::DeleteGuard,
    engine::{Engine, LocalFolder, Report},
    event_log::{
        self, ConflictResolution, FileSkipReason, OfflineOperation, PauseReason, ResumeReason,
        RetryOperation, RetryReason, SyncAction, SyncCycleCounts, SyncCycleOutcome, SyncTrigger,
    },
    free_space::Policy,
    freshness::{self, Freshness, Shown},
    ignore::Rules,
    selective::Selection,
    settings::Settings,
    status::{self, BackupStatus, Progress, StatusFile},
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
/// Every file that is backed up is news from the server. Take those together too.
const BETWEEN_BACKUPS: Duration = Duration::from_secs(30);
/// The server is not being waited on, so it has to be polled.
pub(super) const NOT_LIVE: i64 = -1;

pub enum Event {
    /// Something in the folder changed.
    Changed,
    /// The server has news.
    Remote,
    SyncNow,
    SetPaused(bool),
    DeleteEverywhere,
    PutBack,
    /// About what was deleted elsewhere: remove it here too, or store it again.
    RemoveHere,
    KeepHere,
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
    /// Many files that are on this PC were deleted on another device, or the server says so.
    DeletedElsewhere,
    /// The server shows an older copy than this PC has seen. Nothing happens until the user decides.
    OlderCopy,
    Problem,
}

impl State {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Starting => "starting",
            Self::Syncing => "syncing",
            Self::UpToDate => "up_to_date",
            Self::Paused => "paused",
            Self::NeedsAttention => "needs_attention",
            Self::DeletedElsewhere => "deleted_elsewhere",
            Self::OlderCopy => "older_copy",
            Self::Problem => "problem",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Status {
    pub state: State,
    pub message: String,
    /// Paused by the settings, such as on a metered connection, so resuming has no effect.
    pub waiting: bool,
    /// Newest first.
    pub activity: VecDeque<String>,
    pub folder: Option<PathBuf>,
    /// Files still waiting to be uploaded.
    pub files_left: usize,
    /// `None` until backups have started.
    pub backup: Option<backup::Status>,
    pub shared: Vec<SharedStatus>,
}

impl Status {
    /// The state and message for the user, with backups taken into account.
    pub fn overall(&self) -> (State, String) {
        let own = match self.state {
            State::Problem => status::plain(&self.message),
            _ => self.message.clone(),
        };
        if self.state != State::UpToDate {
            return (self.state, own);
        }
        // The worst first. What is wrong with one folder is said with its name.
        for state in [State::OlderCopy, State::Problem] {
            if let Some(folder) = self.shared.iter().find(|folder| folder.state == state) {
                return match state {
                    State::OlderCopy => (state, folder.message.clone()),
                    _ => (state, format!("{}: {}", folder.name, folder.message)),
                };
            }
        }
        if let Some(folder) = self.shared.iter().find(|folder| folder.state == State::Syncing) {
            return (State::Syncing, format!("Updating {}", folder.name));
        }
        let Some(backup) = self.backup.as_ref() else {
            return (self.state, own);
        };
        let folder = |state| backup.folders.iter().find(|folder| folder.state == state);
        if let Some(problem) = &backup.problem {
            (State::Problem, problem.clone())
        } else if let Some(folder) = folder(FolderState::Question) {
            let message = format!("Many files are missing from {}. See the Backup page.", folder.name);
            (State::Problem, message)
        } else if let Some(folder) = folder(FolderState::Problem) {
            let message = format!("{} is not fully backed up. See the Backup page.", folder.name);
            (State::Problem, message)
        } else if backup.files_left > 0 {
            (State::Syncing, "Backing up".to_string())
        } else {
            (self.state, own)
        }
    }

    fn is_backing_up(&self) -> bool {
        self.backup.as_ref().is_some_and(|backup| backup.files_left > 0)
    }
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
    backup: Mutex<Option<backup::Handle>>,
    /// For backups, which run beside the sync and stop at once.
    paused: AtomicBool,
    /// Set while the settings say to wait, apart from the pause the user asked for.
    waiting: AtomicBool,
    /// Set until the server is known not to show an older copy, which a backup would add to.
    unchecked: AtomicBool,
}

impl Shared {
    pub fn new(notify: impl Fn() + Send + Sync + 'static) -> Self {
        Self {
            status: Mutex::new(Status {
                state: State::Starting,
                message: "Getting ready".to_string(),
                waiting: false,
                activity: VecDeque::new(),
                folder: None,
                files_left: 0,
                backup: None,
                shared: Vec::new(),
            }),
            notifier: Mutex::new(Notifier::new()),
            notify: Box::new(notify),
            show_notification: Box::new(|_| {}),
            status_file: None,
            written: Mutex::default(),
            backup: Mutex::default(),
            paused: AtomicBool::new(false),
            waiting: AtomicBool::new(false),
            unchecked: AtomicBool::new(false),
        }
    }

    pub(super) fn set_backup(&self, handle: Option<backup::Handle>) {
        *self.backup.lock().unwrap_or_else(PoisonError::into_inner) = handle;
    }

    /// False if there is no backup to tell, such as while connecting.
    pub fn tell_backup(&self, message: backup::Message) -> bool {
        let handle = self.backup.lock().unwrap_or_else(PoisonError::into_inner);
        handle.as_ref().is_some_and(|handle| handle.tell(message))
    }

    pub fn pause_backup(&self, on: bool) {
        self.paused.store(on, Ordering::Release);
        self.tell_backup(backup::Message::Now);
    }

    /// The settings say to wait, such as while the battery is low.
    fn hold_backup(&self, on: bool) {
        if self.waiting.swap(on, Ordering::AcqRel) != on {
            self.tell_backup(backup::Message::Now);
        }
    }

    pub(super) fn is_paused(&self) -> bool {
        [&self.paused, &self.waiting, &self.unchecked].iter().any(|on| on.load(Ordering::Acquire))
    }

    /// Whether the server may be showing an older copy.
    fn is_unchecked(&self) -> bool {
        self.unchecked.load(Ordering::Acquire)
    }

    fn set_unchecked(&self, on: bool) {
        if self.unchecked.swap(on, Ordering::AcqRel) != on {
            self.tell_backup(backup::Message::Now);
        }
    }

    pub(super) fn update_backup(&self, change: impl FnOnce(&mut backup::Status)) {
        self.update(|status| change(status.backup.get_or_insert_default()));
    }

    pub(super) fn set_shared(&self, change: impl FnOnce(&mut Vec<SharedStatus>)) {
        let mut folders = self.get().shared;
        change(&mut folders);
        if self.get().shared != folders {
            self.update(|status| status.shared = folders);
        }
    }

    pub(super) fn add_activity(&self, lines: impl IntoIterator<Item = String>) {
        self.update(|status| {
            for line in lines {
                status.activity.push_front(line);
            }
            status.activity.truncate(8);
        });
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
        let (state, message) = status.overall();
        let backup = status.backup.as_ref();
        let file = StatusFile {
            state: state.name(),
            message: &message,
            waiting: status.waiting,
            folder: status.folder.as_deref().and_then(|folder| folder.to_str()),
            activity: status.activity.iter().map(String::as_str).collect(),
            files_left: status.files_left + backup.map_or(0, |backup| backup.files_left),
            backup: backup.map(|backup| BackupStatus {
                folders: &backup.folders,
                notice: backup.notice.as_deref(),
                requests: backup.requests,
            }),
            shared: &status.shared,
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

    pub(super) fn set(&self, state: State, message: impl Into<String>) {
        let message = message.into();
        self.update(|status| (status.state, status.message) = (state, message));
    }

    fn show(&self, notification: Notification) {
        (self.show_notification)(notification);
    }

    pub(super) fn offer(&self, kind: super::notify::Kind) {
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
        let result =
            thread::scope(|scope| session(scope, account, shared, events, sender, &mut paused));
        match result {
            Ok(Next::Quit) => return,
            Ok(Next::Reconnect) => {}
            Err(err) => {
                log(&format!("{err:#}"));
                event_log::global().log_error_or_offline(
                    SyncAction::Connect,
                    OfflineOperation::Sync,
                    &err,
                );
                event_log::global().log_retry(
                    RetryOperation::Connect,
                    RetryReason::Other,
                    1,
                    None,
                );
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

fn session<'s>(
    scope: &'s Scope<'s, '_>,
    account: &Account,
    shared: &'s Shared,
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
    let icon = match package::shared_dir() {
        Some(dir) => {
            std::fs::create_dir_all(&dir)?;
            icon::save(&dir)?
        }
        None => icon::save(&data)?,
    };
    let pending = PendingDeletes::new(&fingerprint)?;
    let choice_path = selection_path(&fingerprint)?;
    let deleted_before = pending.load_for(&root)?;
    let mut deleted: HashSet<Uuid> = deleted_before.keys().copied().collect();
    let mut guard = DeleteGuard::load(data.join(format!("delete-guard-{fingerprint}.json")));
    freshness::check_older_keys(&data, vault.current_key(), vault.older_keys() > 0)?;
    let mut freshness = Freshness::open(
        data.join(format!("freshness-{fingerprint}.bin")),
        vault.local_state_key(freshness::KEY_CONTEXT),
    )?;
    let (folder, _connection) =
        ExplorerFolder::connect(&root, &icon, vault.clone(), sender.clone())?;
    folder.know_deleted(&deleted_before);
    let folder = Arc::new(folder);
    if let Err(err) = apply_put_back(&mut guard, &mut deleted, &pending, &folder) {
        log(&format!("could not put deleted items back: {err:#}"));
    }
    // Not on drives that cannot keep it, where the folder works all the same.
    if let Err(err) = mark_folder(&root, &fingerprint) {
        log(&format!("could not mark the folder: {err:#}"));
    }
    let remote = watch_server(vault.clone(), sender.clone());
    shared.update(|status| status.folder = Some(root.clone()));
    log(&format!("connected {}", root.display()));
    // Syncing matters more than the menu entries.
    if let Err(err) = menu::register(&root) {
        log(&format!("could not add the File Explorer menu entries: {err:#}"));
    }

    shared.set_unchecked(true);
    let _backup = backup::start(scope, vault.clone(), shared);
    let shared_folders = shared::start(scope, vault.clone(), shared, icon);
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
    let mut trigger = SyncTrigger::Initial;
    let mut pause_state: Option<PauseReason> = if *paused {
        Some(PauseReason::User)
    } else {
        None
    };
    let mut accept_older = false;
    // The last run could not leave out a folder yet, which another one was to do.
    let mut waited = false;
    // There until everything that only this PC has is stored again, also after a restart.
    let went_back = data.join(format!("went-back-{fingerprint}"));
    loop {
        shared.publish();
        if !root.is_dir() {
            // It is made again, with everything in it.
            return Ok(Next::Reconnect);
        }
        let settings = Settings::load();
        let rules = Rules::from_settings(&settings);
        vault.set_speed_limits(
            settings.max_upload_bytes_per_second,
            settings.max_download_bytes_per_second,
        );
        let auto_pause = power::pause_reason(&settings);
        let current_pause = if *paused {
            Some(PauseReason::User)
        } else {
            auto_pause.map(|reason| {
                if reason.contains("battery") {
                    PauseReason::BatterySaver
                } else {
                    PauseReason::MeteredConnection
                }
            })
        };
        if current_pause != pause_state {
            match (pause_state, current_pause) {
                (_, Some(reason)) => event_log::global().log_sync_paused(reason),
                (Some(PauseReason::User), None) => {
                    event_log::global().log_sync_resumed(ResumeReason::User)
                }
                (Some(_), None) => {
                    event_log::global().log_sync_resumed(ResumeReason::ConditionsCleared)
                }
                (None, None) => {}
            }
            pause_state = current_pause;
        }
        let stopped = *paused || auto_pause.is_some();
        shared.hold_backup(auto_pause.is_some());
        if shared.get().waiting != auto_pause.is_some() {
            shared.update(|status| status.waiting = auto_pause.is_some());
        }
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
            let cycle_started = Instant::now();
            event_log::global().log_sync_cycle_started(trigger);
            if let Err(err) = apply_put_back(&mut guard, &mut deleted, &pending, &folder) {
                log(&format!("could not put deleted items back: {err:#}"));
            }
            // Read first, so that a change made during the run is picked up by the next one.
            let mut accepted_now = false;
            let result = vault.history().and_then(|(change, history)| {
                let listed = vault.list()?;
                let seen: Vec<_> = listed
                    .0
                    .values()
                    .map(|node| (node.id, node.version))
                    .collect();
                let shown =
                    Shown { change, history, older_keys: vault.older_keys(), items: &seen };
                if accept_older {
                    // First, or a crash after this could let the older files replace the newer ones.
                    std::fs::write(&went_back, b"").context("could not note that the server went back")?;
                    freshness.accept(shown)?;
                    accepted_now = true;
                    shared.tell_backup(backup::Message::Afresh);
                } else if let Some(backwards) = freshness.check(shown) {
                    log(&format!("server went backwards: {backwards:?}"));
                    shared.set_unchecked(true);
                    return Ok((
                        change,
                        Report {
                            problems: vec![backwards.message().to_string()],
                            ..Report::default()
                        },
                    ));
                } else {
                    freshness.record(shown)?;
                }
                shared.set_unchecked(false);
                let taken = folder.take_deleted();
                deleted.extend(taken.iter().copied());
                if let Err(err) = pending.save(&deleted, |id| folder.deleted_contents(id)) {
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
                let after = went_back.exists();
                let report =
                    engine.sync_restored(listed, &mut deleted, &guard, choice.hidden(), &rules, after);
                pending.save(&deleted, |id| folder.deleted_contents(id))?;
                let report = report?;
                if !report.again {
                    if after {
                        std::fs::remove_file(&went_back).context("could not finish after the restore")?;
                    }
                    guard.clear_keep()?;
                }
                Ok((change, report))
            });
            if let Err(err) = guard.retain_pending(&deleted) {
                log(&format!("could not save delete choices: {err:#}"));
            }
            if accepted_now {
                accept_older = false;
            }
            last_sync = Some(Instant::now());
            let duration_ms = u64::try_from(cycle_started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match result {
                Ok((change, report)) => {
                    last_change = Some(change);
                    // Once more. After that it takes news, or an answer.
                    let leaves_out = report.leave_out_later && !report.again;
                    due = report.again || leaves_out && !waited;
                    waited = leaves_out;
                    if due {
                        trigger = SyncTrigger::Retry;
                    }
                    last_held = report.held_deletions.clone();
                    if let Some(held) = &last_held {
                        shared.offer(if held.elsewhere {
                            super::notify::Kind::DeletedElsewhere
                        } else {
                            super::notify::Kind::NeedsAttention
                        });
                    }
                    let stats = report.stats;
                    let logger = event_log::global();
                    if stats.uploaded > 0 {
                        logger.log_uploads_finished(stats.uploaded, stats.errors, 0, duration_ms);
                    }
                    if stats.deleted > 0 {
                        logger.log_item_deleted(stats.deleted);
                    }
                    if stats.conflicts_resolved > 0 {
                        logger.log_sync_conflict(
                            ConflictResolution::NewestWinsVersionKept,
                            stats.conflicts_resolved,
                        );
                    }
                    if stats.conflicts_retry > 0 {
                        logger.log_sync_conflict(
                            ConflictResolution::RetryNeeded,
                            stats.conflicts_retry,
                        );
                    }
                    if stats.skipped_ignored > 0 {
                        logger.log_file_skipped(FileSkipReason::IgnoredPattern, stats.skipped_ignored);
                    }
                    if stats.skipped_in_use > 0 {
                        logger.log_file_skipped(FileSkipReason::InUse, stats.skipped_in_use);
                    }
                    if stats.skipped_different_vault > 0 {
                        logger.log_file_skipped(
                            FileSkipReason::DifferentVault,
                            stats.skipped_different_vault,
                        );
                    }
                    if stats.skipped_damaged > 0 {
                        logger.log_file_skipped(
                            FileSkipReason::DamagedMetadata,
                            stats.skipped_damaged,
                        );
                    }
                    let total_skipped = stats
                        .skipped_ignored
                        .saturating_add(stats.skipped_in_use)
                        .saturating_add(stats.skipped_different_vault)
                        .saturating_add(stats.skipped_damaged);
                    let total_conflicts = stats
                        .conflicts_resolved
                        .saturating_add(stats.conflicts_retry);
                    let outcome = match (&last_held, report.problems.first()) {
                        (Some(_), _) => SyncCycleOutcome::NeedsAttention,
                        (None, Some(_)) => SyncCycleOutcome::Partial,
                        (None, None) => SyncCycleOutcome::UpToDate,
                    };
                    logger.log_sync_cycle_finished(
                        outcome,
                        duration_ms,
                        SyncCycleCounts {
                            uploaded: stats.uploaded,
                            downloaded: stats.downloaded,
                            deleted: stats.deleted,
                            conflicts: total_conflicts,
                            skipped: total_skipped,
                            errors: stats.errors,
                        },
                    );
                    if report.again && retry > Duration::ZERO {
                        logger.log_retry(RetryOperation::Sync, RetryReason::Other, 1, None);
                    }
                    report.problems.iter().for_each(|line| log(line));
                    shared.observe_activity(&report.activity);
                    shared.observe_problem(!report.problems.is_empty());
                    let state = match (&last_held, report.problems.first()) {
                        (Some(held), _) if held.elsewhere => (
                            State::DeletedElsewhere,
                            format!(
                                "{} of the {} items on this PC were deleted on another device. Choose in the tray menu.",
                                held.deleted, held.total
                            ),
                        ),
                        (Some(held), _) => (
                            State::NeedsAttention,
                            format!(
                                "Needs attention: {} of {} items were deleted on this device. Choose in the tray menu.",
                                held.deleted, held.total
                            ),
                        ),
                        (None, Some(problem)) if problem == freshness::MESSAGE => {
                            (State::OlderCopy, problem.clone())
                        }
                        (None, Some(_)) => (
                            State::Problem,
                            "Could not update every file. Open the folder.".to_string(),
                        ),
                        (None, None) => (State::UpToDate, "Up to date".to_string()),
                    };
                    shared.add_activity(report.activity);
                    // Until somebody has decided, what is on this PC may be the only copy.
                    if state.0 != State::OlderCopy {
                        keep_pins(&folder, &pinning);
                    }
                    shared.set(state.0, state.1);
                }
                Err(err) => {
                    log(&format!("{err:#}"));
                    event_log::global().log_error_or_offline(
                        SyncAction::Sync,
                        OfflineOperation::Sync,
                        &err,
                    );
                    event_log::global().log_sync_cycle_finished(
                        SyncCycleOutcome::Failed,
                        duration_ms,
                        SyncCycleCounts {
                            errors: 1,
                            ..SyncCycleCounts::default()
                        },
                    );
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
            && !shared.is_unchecked()
            && !went_back.exists()
            && last_free_space.is_none_or(|at| at.elapsed() >= FREE_SPACE_EVERY)
        {
            last_free_space = Some(Instant::now());
            free_up_space(&folder, &root, &space_policy, &freeing);
        }

        let pause = if due && !stopped { retry } else { POLL };
        let hold = |last_sync: Option<Instant>| {
            shared.get().is_backing_up()
                && last_sync.is_some_and(|at| at.elapsed() < BETWEEN_BACKUPS)
        };
        match events.recv_timeout(pause) {
            Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return Ok(Next::Quit),
            Ok(Event::Reconnect) => return Ok(Next::Reconnect),
            Ok(Event::SyncNow) => {
                shared_folders.now();
                due = true;
                trigger = SyncTrigger::Manual;
            }
            Ok(Event::AcceptOlderState) => {
                shared_folders.accept_older();
                // It can be about a shared folder alone.
                accept_older = shared.get().state == State::OlderCopy;
                due = true;
                trigger = SyncTrigger::Manual;
            }
            Ok(Event::Remote) => {
                // The newest number, as a sync may already have covered what this event was for.
                let change = remote.load(Ordering::Acquire);
                // If held back, it is taken up when nothing else happens for a while.
                if change != NOT_LIVE && Some(change) != last_change && !hold(last_sync) {
                    due = true;
                    trigger = SyncTrigger::RemoteChange;
                }
            }
            Ok(Event::SetPaused(on)) => {
                *paused = on;
                due = true;
                if on {
                    shared.set(State::Paused, "Paused");
                } else {
                    trigger = SyncTrigger::Manual;
                }
            }
            Ok(Event::DeleteEverywhere) => {
                if let Some(held) = last_held.clone().filter(|held| !held.elsewhere) {
                    match guard.approve(held.ids.iter().copied()) {
                        Ok(()) => {
                            last_held = None;
                            due = true;
                            trigger = SyncTrigger::Manual;
                        }
                        Err(err) => {
                            log(&format!("could not save delete choice: {err:#}"));
                            event_log::global().log_action_failed(SyncAction::Delete, Some(&err));
                            shared.set(State::Problem, format!("Could not save that choice: {err:#}"));
                            due = true;
                        }
                    }
                }
            }
            Ok(choice @ (Event::RemoveHere | Event::KeepHere)) => {
                if let Some(held) = last_held.take_if(|held| held.elsewhere) {
                    let ids = held.ids.iter().copied();
                    let keep = matches!(choice, Event::KeepHere);
                    if let Err(err) = if keep { guard.keep(ids) } else { guard.approve(ids) } {
                        log(&format!("could not save delete choice: {err:#}"));
                        event_log::global().log_action_failed(SyncAction::Delete, Some(&err));
                        shared.set(State::Problem, format!("Could not save that choice: {err:#}"));
                    }
                    due = true;
                    trigger = SyncTrigger::Manual;
                }
            }
            Ok(Event::PutBack) => {
                if let Some(held) = last_held.clone().filter(|held| !held.elsewhere) {
                    let count = u32::try_from(held.ids.len()).unwrap_or(u32::MAX);
                    let result = guard
                        .put_back(held.ids.iter().copied())
                        .and_then(|()| apply_put_back(&mut guard, &mut deleted, &pending, &folder));
                    match result {
                        Ok(()) => {
                            event_log::global().log_item_restored(count);
                            last_held = None;
                            due = true;
                            trigger = SyncTrigger::Manual;
                        }
                        Err(err) => {
                            log(&format!("could not save put-back choice: {err:#}"));
                            event_log::global().log_action_failed(SyncAction::Restore, Some(&err));
                            shared.set(State::Problem, format!("Could not save that choice: {err:#}"));
                            due = true;
                        }
                    }
                }
            }
            Ok(Event::Changed) => {
                due = true;
                trigger = SyncTrigger::LocalChange;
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
            Err(RecvTimeoutError::Timeout) if folder.has_deleted() => {
                due = true;
                trigger = SyncTrigger::LocalChange;
            }
            Err(RecvTimeoutError::Timeout) if hold(last_sync) => {}
            Err(RecvTimeoutError::Timeout) => {
                // While the server is being waited on, its latest number is already known.
                let latest = match remote.load(Ordering::Acquire) {
                    NOT_LIVE => vault.latest_change(),
                    change => Ok(change),
                };
                match latest {
                    Ok(change) => {
                        if Some(change) != last_change {
                            due = true;
                            trigger = SyncTrigger::RemoteChange;
                        } else if last_sync.is_none_or(|at| at.elapsed() > FULL_CHECK) {
                            due = true;
                            trigger = SyncTrigger::Periodic;
                        }
                    }
                    // The next run reports what is wrong.
                    Err(_) => {
                        due = true;
                        trigger = SyncTrigger::Retry;
                    }
                }
            }
        }
    }
}

/// Apply a saved "Put them back" choice, including one from before a restart.
pub(super) fn apply_put_back(
    guard: &mut DeleteGuard,
    deleted: &mut HashSet<Uuid>,
    pending: &PendingDeletes,
    folder: &ExplorerFolder,
) -> Result<()> {
    if guard.put_back_ids().is_empty() {
        return Ok(());
    }
    for id in guard.put_back_ids() {
        deleted.remove(id);
    }
    pending.save(deleted, |id| folder.deleted_contents(id))?;
    guard.clear_put_back()
}

/// Wait on the server in the background, sending [`Event::Remote`] when something changes there.
/// Returns the latest change number, or [`NOT_LIVE`] while it has to be polled for instead.
/// Stops some time after that is dropped.
pub(super) fn watch_server(vault: Arc<Vault>, events: Sender<Event>) -> Arc<AtomicI64> {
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
pub(super) fn keep_pins(folder: &Arc<ExplorerFolder>, busy: &Arc<AtomicBool>) {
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
pub(super) fn free_up_space(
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
