//! Shared folders in File Explorer, each a folder of its own beside that of the drive. This looks which ones the
//! person is in, keeps those in sync, and takes away what they are not in any more.
//!
//! Two things are decided without a question, as they are about files that others use too. If many files are
//! deleted here at once, they come back: the app is the place to delete so much for everybody. If many were
//! deleted elsewhere, they go to the Recycle Bin here, and are in the trash of the shared folder as well.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, RecvTimeoutError, Sender},
        Arc,
    },
    thread::{Scope, ScopedJoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use serde::Serialize;
use uuid::Uuid;

use super::{
    account::{data_dir, log, mark_folder, shared_place, shared_places, take_shared_place, PendingDeletes},
    folder::{unregister, ExplorerFolder},
    runner::{apply_put_back, free_up_space, keep_pins, watch_server, Event, Shared, State, NOT_LIVE},
};
use crate::{
    delete_guard::DeleteGuard,
    engine::{Engine, LocalFolder, Report},
    free_space::Policy,
    freshness::{self, Freshness, Shown},
    ignore::Rules,
    leave,
    settings::Settings,
    vault::{has_new_key, is_gone, Role, SharedFolder, Vault},
};

/// How often to look which folders there are, and what is new in one if the server does not tell by itself.
const LOOK: Duration = Duration::from_secs(15);
const FULL_CHECK: Duration = Duration::from_secs(10 * 60);
const QUIET: Duration = Duration::from_millis(1500);
const LONGEST_WAIT: Duration = Duration::from_secs(20);
const FIRST_RETRY: Duration = Duration::from_secs(2);
const LAST_RETRY: Duration = Duration::from_secs(60);
const FREE_SPACE_EVERY: Duration = Duration::from_secs(10 * 60);

/// How one of them is, for the app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FolderStatus {
    pub id: Uuid,
    pub name: String,
    pub folder: Option<PathBuf>,
    #[serde(serialize_with = "as_name")]
    pub state: State,
    pub message: String,
}

fn as_name<S: serde::Serializer>(state: &State, to: S) -> Result<S::Ok, S::Error> {
    to.serialize_str(state.name())
}

enum Ask {
    Now,
    AcceptOlder,
    Stop,
}

const NOT_THERE_ANY_MORE: &str = "The server was restored from a backup that does not have this folder. Your files in it stay \
    on this PC, and are not stored anywhere else. Ask whoever shared it to invite you again.";

/// Everything ends some time after this is dropped.
pub struct Handle(Sender<Ask>);

impl Handle {
    pub fn now(&self) {
        let _ = self.0.send(Ask::Now);
    }

    pub fn accept_older(&self) {
        let _ = self.0.send(Ask::AcceptOlder);
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = self.0.send(Ask::Stop);
    }
}

struct Open<'s> {
    fingerprint: String,
    role: Role,
    key: i64,
    events: Sender<Event>,
    accept_older: Arc<AtomicBool>,
    worker: ScopedJoinHandle<'s, ()>,
}

impl Open<'_> {
    fn stop(self) -> String {
        let _ = self.events.send(Event::Quit);
        let _ = self.worker.join();
        self.fingerprint
    }
}

pub fn start<'s>(scope: &'s Scope<'s, '_>, vault: Arc<Vault>, shared: &'s Shared, icon: PathBuf) -> Handle {
    let (sender, asked) = channel();
    scope.spawn(move || {
        let owner = vault.fingerprint();
        let mut open: HashMap<Uuid, Open<'s>> = HashMap::new();
        loop {
            // While the drive itself is not settled, such as when the server shows an older copy, nothing it says
            // about these folders counts either.
            if !shared.is_paused()
                && let Err(err) = look(scope, &vault, shared, &icon, &mut open)
            {
                log(&format!("could not look which shared folders there are: {err:#}"));
            }
            match asked.recv_timeout(LOOK) {
                Ok(Ask::Stop) | Err(RecvTimeoutError::Disconnected) => break,
                Ok(Ask::Now) => open.values().for_each(|one| drop(one.events.send(Event::SyncNow))),
                Ok(Ask::AcceptOlder) => {
                    for (fingerprint, _) in shared_places().into_iter().filter(|(_, place)| place.owner == owner) {
                        if let Err(err) = shared_place(&fingerprint, |place| place.went_back = true) {
                            log(&format!("could not note that a shared folder went back: {err:#}"));
                        }
                    }
                    open.values().for_each(|one| {
                        one.accept_older.store(true, Ordering::Release);
                        let _ = one.events.send(Event::SyncNow);
                    });
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
        }
        for (_, one) in open {
            one.stop();
        }
        shared.set_shared(|folders| folders.clear());
    });
    Handle(sender)
}

fn look<'s>(
    scope: &'s Scope<'s, '_>,
    vault: &Arc<Vault>,
    shared: &'s Shared,
    icon: &Path,
    open: &mut HashMap<Uuid, Open<'s>>,
) -> Result<()> {
    // A server from before there were any says nothing about those that this PC knows.
    let Some(folders) = vault.shared_folders()? else { return Ok(()) };
    let now = |id: &Uuid| folders.iter().find(|folder| folder.id == *id).map(|folder| (folder.role, folder.key));
    let ended: Vec<Uuid> = open
        .iter()
        .filter(|(id, one)| now(id) != Some((one.role, one.key)) || one.worker.is_finished())
        .map(|(id, _)| *id)
        .collect();
    for id in ended {
        open.remove(&id).expect("it was there").stop();
        shared.set_shared(|all| all.retain(|one| one.id != id));
    }
    let owner = vault.fingerprint();
    for (fingerprint, place) in shared_places().into_iter().filter(|(_, place)| place.owner == owner && !place.gone) {
        let done = if now(&place.id).is_none() {
            // The server can have gone back since anybody looked last. Then it says nothing about who is in what.
            if !place.went_back && super::leave::stored_now(vault)?.is_none() {
                return Ok(());
            }
            retire(shared, &fingerprint)
        } else if place.went_back && open.get(&place.id).is_some_and(|one| !one.accept_older.load(Ordering::Acquire)) {
            // That folder knows of it now.
            shared_place(&fingerprint, |place| place.went_back = false)
        } else {
            Ok(())
        };
        // One that is stuck must not keep the others waiting.
        if let Err(err) = done {
            log(&format!("could not take away a shared folder: {err:#}"));
        }
    }
    for folder in folders.iter().filter(|folder| !open.contains_key(&folder.id)).collect::<Vec<_>>() {
        // One that cannot be opened is left alone, and so is what this PC has of it.
        let Some(name) = folder.name() else { continue };
        match begin(scope, vault, shared, icon, folder, name) {
            Ok(one) => drop(open.insert(folder.id, one)),
            Err(err) if is_gone(&err) => {}
            Err(err) => {
                log(&format!("could not open a shared folder: {err:#}"));
                tell(shared, folder.id, name, None, State::Problem, "Could not open it. It will be tried again.");
            }
        }
    }
    Ok(())
}

fn tell(shared: &Shared, id: Uuid, name: &str, folder: Option<PathBuf>, state: State, message: &str) {
    let now = FolderStatus { id, name: name.to_string(), folder, state, message: message.to_string() };
    shared.set_shared(|all| match all.iter_mut().find(|one| one.id == id) {
        Some(one) => *one = now,
        None => all.push(now),
    });
}

fn begin<'s>(
    scope: &'s Scope<'s, '_>,
    own: &Vault,
    shared: &'s Shared,
    icon: &Path,
    folder: &SharedFolder,
    name: &str,
) -> Result<Open<'s>> {
    let vault = own.open_shared(folder)?;
    let fingerprint = vault.fingerprint();
    let data = data_dir()?;
    // Progress of uploads is noted by the id of the file, which can be in the drive as well.
    let notes = data.join(format!("shared-{fingerprint}"));
    fs::create_dir_all(&notes)?;
    let vault = Arc::new(vault.with_data_dir(notes));
    let root = take_shared_place(&fingerprint, &own.fingerprint(), folder.id, name)?;
    freshness::check_older_keys(&data, vault.current_key(), vault.older_keys() > 0)?;
    let freshness = vault.freshness(data.join(format!("freshness-{fingerprint}.bin")), &data)?;
    let pending = PendingDeletes::new(&fingerprint)?;
    let deleted_before = pending.load_for(&root)?;
    let (events, inbox) = channel();
    let (explorer, connection) = ExplorerFolder::connect(&root, icon, vault.clone(), events.clone())?;
    if let Err(err) = mark_folder(&root, &fingerprint) {
        log(&format!("could not mark a shared folder: {err:#}"));
    }
    explorer.know_deleted(&deleted_before);
    // The person may have said so while it was not open.
    let went_back = shared_places().get(&fingerprint).is_some_and(|place| place.went_back);
    let accept_older = Arc::new(AtomicBool::new(went_back));
    let one = Synced {
        folder: Arc::new(explorer),
        deleted: deleted_before.keys().copied().collect(),
        guard: DeleteGuard::load(data.join(format!("delete-guard-{fingerprint}.json"))),
        went_back: data.join(format!("went-back-{fingerprint}")),
        accept_older: accept_older.clone(),
        id: folder.id,
        name: name.to_string(),
        root,
        vault,
        freshness,
        pending,
        shared,
    };
    let sender = events.clone();
    let worker = scope.spawn(move || {
        // As long as this is there, Windows can ask for the contents of files.
        let _connection = connection;
        one.keep(&inbox, &sender);
    });
    Ok(Open { fingerprint, role: folder.role, key: folder.key, events, accept_older, worker })
}

/// The person was taken out of it, has left it, or it was deleted. Or the server went back to before all that.
fn retire(shared: &Shared, fingerprint: &str) -> Result<()> {
    let Some(place) = shared_places().remove(fingerprint) else { return Ok(()) };
    if place.path.is_dir() {
        let folder = ExplorerFolder::unconnected(&place.path);
        if place.went_back {
            leave::keep_all(&folder)?;
        }
        let left = leave::retire(&folder)?;
        if place.went_back && !left.is_empty() {
            let name = place.path.file_name().unwrap_or_default().to_string_lossy();
            tell(shared, place.id, &name, Some(place.path.clone()), State::Problem, NOT_THERE_ANY_MORE);
        }
        if left.is_empty() {
            // Not if there is something in it that nobody has looked at.
            let _ = fs::remove_dir(&place.path);
            let _ = place.path.parent().map(fs::remove_dir);
        } else {
            log(&format!("{} file(s) of a shared folder that is gone were never sent, and stay", left.len()));
        }
    }
    let _ = unregister(fingerprint);
    let data = data_dir()?;
    for note in ["deleted-", "delete-guard-", "went-back-"] {
        let _ = fs::remove_file(data.join(format!("{note}{fingerprint}.json")));
    }
    let _ = fs::remove_file(data.join(format!("went-back-{fingerprint}")));
    let _ = fs::remove_dir_all(data.join(format!("shared-{fingerprint}")));
    // Where it was is still needed for the Recycle Bin when somebody signs out.
    shared_place(fingerprint, |place| place.gone = true)
}

struct Synced<'s> {
    vault: Arc<Vault>,
    folder: Arc<ExplorerFolder>,
    root: PathBuf,
    id: Uuid,
    name: String,
    /// Deleted here, and not yet on the server.
    deleted: HashSet<Uuid>,
    pending: PendingDeletes,
    guard: DeleteGuard,
    freshness: Freshness,
    went_back: PathBuf,
    accept_older: Arc<AtomicBool>,
    shared: &'s Shared,
}

struct Done {
    change: i64,
    report: Report,
    older_copy: bool,
}

impl Synced<'_> {
    fn tell(&self, state: State, message: &str) {
        tell(self.shared, self.id, &self.name, Some(self.root.clone()), state, message);
    }

    /// Until told to end, or until the person is not in the folder any more.
    fn keep(mut self, inbox: &std::sync::mpsc::Receiver<Event>, events: &Sender<Event>) {
        let remote = watch_server(self.vault.clone(), events.clone());
        let (pinning, freeing) = (Arc::default(), Arc::default());
        let (mut last_change, mut last_run) = (None, Instant::now());
        let mut last_free_space: Option<Instant> = None;
        let (mut due, mut retry) = (true, FIRST_RETRY);
        self.tell(State::Syncing, "Getting ready");
        loop {
            let settings = Settings::load();
            let is_paused = self.shared.is_paused();
            let mut pause = LOOK;
            if !self.root.is_dir() {
                // The next look brings it back.
                return self.note_deleted();
            }
            if is_paused {
                due = true;
            } else if due {
                let mut is_settled = false;
                match self.run(&Rules::from_settings(&settings)) {
                    Ok(done) => {
                        is_settled = !done.older_copy;
                        last_change = Some(done.change);
                        due = done.report.again;
                        retry = if due { (retry * 2).min(LAST_RETRY) } else { FIRST_RETRY };
                        self.say(&done);
                        if !done.older_copy {
                            keep_pins(&self.folder, &pinning);
                        }
                    }
                    // Whoever looks which folders there are deals with it.
                    Err(err) if is_gone(&err) => return,
                    // The next look opens it with that one.
                    Err(err) if has_new_key(&err) => return self.note_deleted(),
                    Err(err) => {
                        log(&format!("a shared folder: {err:#}"));
                        self.tell(State::Problem, "Could not update. It will be tried again.");
                        retry = (retry * 2).min(LAST_RETRY);
                    }
                }
                last_run = Instant::now();
                if due {
                    pause = retry;
                }
                let policy = Policy::from_settings(&settings);
                // Not while the server may not have what is here.
                if policy.enabled
                    && is_settled
                    && !self.went_back.exists()
                    && last_free_space.is_none_or(|at| at.elapsed() >= FREE_SPACE_EVERY)
                {
                    last_free_space = Some(Instant::now());
                    free_up_space(&self.folder, &self.root, &policy, &freeing);
                }
            }
            match inbox.recv_timeout(pause) {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => return self.note_deleted(),
                // The next look starts it again.
                Ok(Event::Reconnect) => return self.note_deleted(),
                Ok(Event::Changed) => {
                    due = true;
                    let until = Instant::now() + LONGEST_WAIT;
                    while Instant::now() < until {
                        match inbox.recv_timeout(QUIET) {
                            Ok(Event::Quit | Event::Reconnect) => return self.note_deleted(),
                            Ok(_) => {}
                            Err(_) => break,
                        }
                    }
                }
                Ok(Event::Remote) => {
                    let change = remote.load(Ordering::Acquire);
                    due |= change != NOT_LIVE && Some(change) != last_change;
                }
                Ok(_) => due = true,
                Err(RecvTimeoutError::Timeout) if due => {}
                Err(RecvTimeoutError::Timeout) => {
                    let change = match remote.load(Ordering::Acquire) {
                        NOT_LIVE => self.vault.latest_change().ok(),
                        change => Some(change),
                    };
                    due = self.folder.has_deleted() || change != last_change || last_run.elapsed() > FULL_CHECK;
                }
            }
        }
    }

    /// What was deleted in the last moments is not forgotten, unless the folder itself is gone. Whoever deletes that
    /// wants it away from this PC, and not its files from everybody else's.
    fn note_deleted(&mut self) {
        self.deleted.extend(self.folder.take_deleted());
        if !self.root.is_dir() {
            self.deleted.clear();
        }
        if let Err(err) = self.pending.save(&self.deleted, |id| self.folder.deleted_contents(id)) {
            log(&format!("could not note what was deleted from a shared folder: {err:#}"));
        }
    }

    /// As in [`super::runner`], for one folder.
    fn run(&mut self, rules: &Rules) -> Result<Done> {
        apply_put_back(&mut self.guard, &mut self.deleted, &self.pending, &self.folder)?;
        let (change, history) = self.vault.history()?;
        let listed = self.vault.list()?;
        let seen: Vec<_> = listed.0.values().map(|node| (node.id, node.version)).collect();
        let shown = Shown { change, history, older_keys: self.vault.older_keys(), items: &seen };
        if self.accept_older.load(Ordering::Acquire) {
            fs::write(&self.went_back, b"").context("could not note that the server went back")?;
            self.freshness.accept(shown)?;
            self.accept_older.store(false, Ordering::Release);
        } else if let Some(backwards) = self.freshness.check(shown) {
            log(&format!("a shared folder went backwards: {backwards:?}"));
            return Ok(Done { change, report: Report::default(), older_copy: true });
        } else {
            self.freshness.record(shown)?;
        }
        let taken = self.folder.take_deleted();
        self.deleted.extend(taken.iter().copied());
        let folder = self.folder.clone();
        if let Err(err) = self.pending.save(&self.deleted, |id| folder.deleted_contents(id)) {
            self.folder.restore_deleted(taken);
            return Err(err).context("could not save pending deletions");
        }
        let after = self.went_back.exists();
        let engine = Engine { vault: &self.vault, folder: &*folder };
        let result = engine.sync_restored(listed, &mut self.deleted, &self.guard, &HashSet::new(), rules, after);
        self.pending.save(&self.deleted, |id| folder.deleted_contents(id))?;
        let mut report = result?;
        if let Some(held) = report.held_deletions.as_ref() {
            report.again = true;
            if held.elsewhere {
                self.guard.approve(held.ids.iter().copied())?;
            } else {
                self.guard.put_back(held.ids.iter().copied())?;
                self.shared.add_activity([format!(
                    "Many files deleted from {} came back. To delete so many for everybody, use OpsDesk Drive.",
                    self.name
                )]);
            }
        }
        if !report.again {
            if after {
                fs::remove_file(&self.went_back).context("could not finish after the restore")?;
            }
            self.guard.clear_keep()?;
        }
        self.guard.retain_pending(&self.deleted)?;
        Ok(Done { change, report, older_copy: false })
    }

    fn say(&self, done: &Done) {
        let report = &done.report;
        report.problems.iter().for_each(|line| log(line));
        self.shared.add_activity(report.activity.iter().map(|line| format!("{}: {line}", self.name)));
        if done.older_copy {
            return self.tell(State::OlderCopy, freshness::MESSAGE);
        }
        match (report.only_here.len(), report.problems.len()) {
            (0, 0) if report.again => self.tell(State::Syncing, "Updating files"),
            (0, 0) => self.tell(State::UpToDate, "Up to date"),
            (0, _) => self.tell(State::Problem, "Could not update every file. It will be tried again."),
            (1, _) => self.tell(
                State::Problem,
                "1 file is only on this PC, as you can only look at this folder. Move it elsewhere to keep it.",
            ),
            (count, _) => self.tell(
                State::Problem,
                &format!("{count} files are only on this PC, as you can only look at this folder. Move them elsewhere to keep them."),
            ),
        }
    }
}
