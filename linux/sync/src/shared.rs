//! Shared folders on this computer, each a folder of its own beside that of the drive. This looks which ones the
//! person is in, keeps those in sync, and takes away what they are not in any more.
//!
//! Two things are decided without a question, as they are about files that others use too. If many files are
//! deleted here at once, they come back: the app is the place to delete so much for everybody. If many were
//! deleted elsewhere, they go to the trash of this computer, and are in the trash of the shared folder as well.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{channel, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, PoisonError,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use drive_desktop::{
    places::Places,
    sync::{self, SharedPlace, SharedStatus, State},
};
use drive_sync::{
    ignore::Rules,
    linux::{self, Answer, Done, FolderProblem, Interrupted, Leaving, Local, Mirror},
    shared::place_for,
    vault::{has_new_key, is_gone, Role, SharedFolder, Vault},
};
use uuid::Uuid;

use crate::{
    log,
    runner::{bin, wait_until_quiet, watch_server, Event, Shown, FIRST_RETRY, FULL_CHECK, LAST_RETRY, NOT_LIVE, OFTEN, QUIET},
    words,
};

/// How often to look which folders there are.
const LOOK: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 20 });
/// How often to try again what has to wait for the person, such as for more space.
const LATER: Duration = Duration::from_secs(10 * 60);

enum Ask {
    Now,
    AcceptOlder,
    /// The shared folders that are not to be on this computer.
    LeaveOut(HashSet<Uuid>),
}

pub struct Shared {
    asks: Option<Sender<Ask>>,
    stopping: Arc<AtomicBool>,
    stoppers: Stoppers,
    looker: Option<JoinHandle<()>>,
}

/// Each ends a run that is going on.
type Stoppers = Arc<Mutex<HashMap<Uuid, Arc<AtomicBool>>>>;

const NOT_THERE_ANY_MORE: &str = "The server was restored from a backup that does not have this folder. Your files in it stay \
    on this computer, and are not stored anywhere else. Ask whoever shared it to invite you again.";

impl Shared {
    /// Nothing happens before `settled`: as long as the drive itself is not, nothing the server says about these
    /// folders counts either.
    pub fn start(places: &Places, vault: Arc<Vault>, shown: Arc<Shown>, left_out: HashSet<Uuid>, settled: Arc<AtomicBool>) -> Self {
        let (asks, asked) = channel();
        let stopping = Arc::new(AtomicBool::new(false));
        let stoppers = Stoppers::default();
        let looker = Looker {
            owner: vault.fingerprint(),
            places: places.clone(),
            vault,
            shown,
            left_out,
            settled,
            stopping: stopping.clone(),
            stoppers: stoppers.clone(),
            open: HashMap::new(),
            later: HashMap::new(),
        };
        let looker = Some(thread::spawn(move || looker.run(&asked)));
        Self { asks: Some(asks), stopping, stoppers, looker }
    }

    fn ask(&self, ask: Ask) {
        let _ = self.asks.as_ref().map(|asks| asks.send(ask));
    }

    pub fn now(&self) {
        self.ask(Ask::Now);
    }

    pub fn accept_older(&self) {
        self.ask(Ask::AcceptOlder);
    }

    pub fn leave_out(&self, folders: HashSet<Uuid>) {
        self.ask(Ask::LeaveOut(folders));
    }
}

impl Drop for Shared {
    /// Waits until nothing touches the folders any more, which is soon, also in the middle of a large file.
    fn drop(&mut self) {
        self.stopping.store(true, Ordering::Release);
        self.asks = None;
        for stopper in self.stoppers.lock().unwrap_or_else(PoisonError::into_inner).values() {
            stopper.store(true, Ordering::Release);
        }
        let _ = self.looker.take().map(JoinHandle::join);
    }
}

struct Open {
    fingerprint: String,
    role: Role,
    key: i64,
    events: Sender<Event>,
    accept_older: Arc<AtomicBool>,
    stopper: Arc<AtomicBool>,
    worker: JoinHandle<()>,
}

impl Open {
    fn stop(self) -> String {
        self.stopper.store(true, Ordering::Release);
        let _ = self.events.send(Event::Quit);
        let _ = self.worker.join();
        self.fingerprint
    }
}

struct Looker {
    /// The drive of whoever is in these folders.
    owner: String,
    places: Places,
    vault: Arc<Vault>,
    shown: Arc<Shown>,
    left_out: HashSet<Uuid>,
    settled: Arc<AtomicBool>,
    stopping: Arc<AtomicBool>,
    stoppers: Stoppers,
    open: HashMap<Uuid, Open>,
    /// Not to be tried before.
    later: HashMap<Uuid, Instant>,
}

impl Looker {
    fn run(mut self, asked: &Receiver<Ask>) {
        let mut wait = Duration::from_secs(1);
        while !self.stopping.load(Ordering::Acquire) {
            if self.settled.load(Ordering::Acquire) {
                wait = LOOK;
                if let Err(err) = self.look() {
                    log::write(format_args!("could not look which shared folders there are: {err:#}"));
                }
            }
            match asked.recv_timeout(wait) {
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => {}
                Ok(Ask::Now) => {
                    self.later.clear();
                    self.open.values().for_each(|one| drop(one.events.send(Event::Asked(sync::Request::Now))));
                }
                Ok(Ask::AcceptOlder) => {
                    for (fingerprint, place) in sync::shared_places(&self.places) {
                        if place.owner == self.owner
                            && let Err(err) =
                                sync::set_shared_place(&self.places, &fingerprint, SharedPlace { went_back: true, ..place })
                        {
                            log::write(format_args!("could not note that a shared folder went back: {err}"));
                        }
                    }
                    self.open.values().for_each(|one| {
                        one.accept_older.store(true, Ordering::Release);
                        let _ = one.events.send(Event::Asked(sync::Request::Now));
                    });
                }
                Ok(Ask::LeaveOut(folders)) => {
                    self.left_out = folders;
                    self.later.clear();
                }
            }
        }
        for (_, one) in self.open.drain() {
            one.stop();
        }
        self.shown.change(|status| status.shared.clear());
    }

    fn look(&mut self) -> Result<()> {
        // A server from before there were any says nothing about those that this computer knows.
        let Some(folders) = self.vault.shared_folders()? else { return Ok(()) };
        let now = |id: &Uuid| folders.iter().find(|folder| folder.id == *id).map(|folder| (folder.role, folder.key));
        let is_in = |id: &str| folders.iter().any(|folder| folder.id.to_string() == id);
        let ended: Vec<Uuid> = self
            .open
            .iter()
            .filter(|(id, one)| now(id) != Some((one.role, one.key)) || one.worker.is_finished())
            .map(|(id, _)| *id)
            .collect();
        for id in ended {
            self.close(id);
        }
        for (fingerprint, place) in sync::shared_places(&self.places) {
            if place.owner != self.owner || place.gone {
                continue;
            }
            let knows = |one: (&Uuid, &Open)| one.0.to_string() == place.id && !one.1.accept_older.load(Ordering::Acquire);
            let done = if !is_in(&place.id) {
                // The server can have gone back since anybody looked last. Then it says nothing about who is in what.
                let own = sync::state_dir(&self.places, &self.owner);
                if !place.went_back && linux::stored_now(&self.vault, &own)?.is_none() {
                    return Ok(());
                }
                self.forget_status(&place.id);
                self.retire(&fingerprint, &place)
            } else if place.went_back && self.open.iter().any(knows) {
                sync::set_shared_place(&self.places, &fingerprint, SharedPlace { went_back: false, ..place }).map_err(Into::into)
            } else {
                Ok(())
            };
            // One that is stuck must not keep the others waiting.
            if let Err(err) = done {
                log::write(format_args!("could not take away a shared folder: {err:#}"));
            }
        }
        for folder in &folders {
            if self.stopping.load(Ordering::Acquire) {
                return Ok(());
            }
            // One that cannot be opened is left alone, and so is what this computer has of it.
            let Some(name) = folder.name() else { continue };
            let is_later = self.later.get(&folder.id).is_some_and(|at| Instant::now() < *at);
            if is_later {
                continue;
            }
            if self.left_out.contains(&folder.id) {
                if let Err(err) = self.leave_out(folder) {
                    log::write(format_args!("could not leave out a shared folder: {err:#}"));
                    self.later.insert(folder.id, Instant::now() + LATER);
                }
            } else if !self.open.contains_key(&folder.id) {
                match self.begin(folder, name) {
                    Ok(true) => {}
                    Ok(false) => drop(self.later.insert(folder.id, Instant::now() + LATER)),
                    Err(err) if is_gone(&err) => {}
                    Err(err) => {
                        log::write(format_args!("could not open a shared folder: {err:#}"));
                        self.tell(folder.id, name, None, words::state_of(&err), &words::problem(&err));
                    }
                }
            }
        }
        Ok(())
    }

    fn close(&mut self, id: Uuid) {
        if let Some(one) = self.open.remove(&id) {
            one.stop();
        }
        self.stoppers.lock().unwrap_or_else(PoisonError::into_inner).remove(&id);
        self.forget_status(&id.to_string());
    }

    fn forget_status(&self, id: &str) {
        self.shown.change(|status| status.shared.retain(|one| one.id != id));
    }

    fn tell(&self, id: Uuid, name: &str, folder: Option<PathBuf>, state: State, message: &str) {
        tell(&self.shown, SharedStatus { id: id.to_string(), name: name.into(), folder, state, message: message.into() });
    }

    /// False if there is not enough space for it.
    fn begin(&mut self, folder: &SharedFolder, name: &str) -> Result<bool> {
        let vault = self.vault.open_shared(folder)?;
        let fingerprint = vault.fingerprint();
        let state = sync::state_dir(&self.places, &fingerprint);
        let root = self.place_of(&fingerprint, name)?;
        if !root.exists() {
            let (nodes, _) = vault.list()?;
            let fits = linux::needed(&nodes, &HashSet::new()) <= linux::free_space(&root)?;
            if !fits {
                self.tell(
                    folder.id,
                    name,
                    None,
                    State::Problem,
                    "There is not enough space on this computer for it. Free some, or leave this folder out.",
                );
                return Ok(false);
            }
            // Whoever deletes the folder itself wants it away from here, and not its files from everybody else's.
            // Without the notes about it, nothing counts as deleted.
            linux::forget(&state)?;
            linux::prepare(&root, &fingerprint)?;
        }
        // The person may have said so while it was not open.
        let went_back = sync::shared_places(&self.places).get(&fingerprint).is_some_and(|place| place.went_back);
        let place = SharedPlace {
            path: root.clone(),
            id: folder.id.to_string(),
            owner: self.owner.clone(),
            gone: false,
            went_back,
        };
        sync::set_shared_place(&self.places, &fingerprint, place)?;
        let vault = Arc::new(vault.with_data_dir(state.clone()));

        let (events, inbox) = channel();
        let changed = events.clone();
        let local = Local::open(&root, &fingerprint, &state, bin(&self.places), move || {
            let _ = changed.send(Event::Changed);
        })?;
        let stopper = local.stopper();
        let ready = events.clone();
        let mirror = Mirror::connect(local, vault.clone(), move || {
            let _ = ready.send(Event::Ready);
        })
        .map_err(|(_, err)| err)?;
        let accept_older = Arc::new(AtomicBool::new(went_back));
        let one = Synced {
            id: folder.id,
            name: name.to_string(),
            accept_older: accept_older.clone(),
            has_only_here: false,
            shown: self.shown.clone(),
            rules: Mirror::rules([]),
            root,
            vault,
            mirror,
        };
        self.stoppers.lock().unwrap_or_else(PoisonError::into_inner).insert(folder.id, stopper.clone());
        let sender = events.clone();
        let worker = thread::spawn(move || one.keep(&inbox, &sender));
        let (role, key) = (folder.role, folder.key);
        self.open.insert(folder.id, Open { fingerprint, role, key, events, accept_older, stopper, worker });
        Ok(true)
    }

    /// The place of a shared folder, which stays the same as long as the person is in it, whatever it is called.
    fn place_of(&self, fingerprint: &str, name: &str) -> Result<PathBuf> {
        let places = sync::shared_places(&self.places);
        let is_ours = |path: &std::path::Path| !path.exists() || linux::vault_of(path).is_some_and(|it| it == fingerprint);
        if let Some(place) = places.get(fingerprint).filter(|place| is_ours(&place.path)) {
            return Ok(place.path.clone());
        }
        let is_taken =
            |path: &std::path::Path| places.iter().any(|(other, place)| other != fingerprint && place.path == path);
        Ok(place_for(&self.places.home, name, |path| !is_taken(path) && is_ours(path)))
    }

    /// Takes a folder off this computer that the person does not want on it, once the server has all of it.
    fn leave_out(&mut self, folder: &SharedFolder) -> Result<()> {
        let places = sync::shared_places(&self.places);
        let Some((fingerprint, place)) = places.into_iter().find(|(_, place)| place.id == folder.id.to_string() && !place.gone) else {
            return Ok(());
        };
        let is_in_sync = self.shown.get().shared.iter().any(|one| one.id == folder.id.to_string() && one.state == State::InSync);
        if self.open.contains_key(&folder.id) && !is_in_sync {
            // Soon.
            return Ok(());
        }
        self.close(folder.id);
        let state = sync::state_dir(&self.places, &fingerprint);
        let stored = linux::stored_now(&self.vault.open_shared(folder)?, &state)?.context("the server shows an older copy")?;
        if self.take_away(&fingerprint, &place, &stored)? {
            return sync::set_shared_place(&self.places, &fingerprint, SharedPlace { gone: true, ..place }).map_err(Into::into);
        }
        // Something was saved in it just now. It goes on until that is stored too.
        let name = folder.name().unwrap_or_default().to_string();
        self.begin(folder, &name)?;
        self.later.insert(folder.id, Instant::now() + LOOK);
        Ok(())
    }

    /// Removes a folder that has nothing in it but what is `stored`. False if there is more, which then stays.
    fn take_away(
        &self,
        fingerprint: &str,
        place: &SharedPlace,
        stored: &HashMap<Uuid, drive_sync::vault::Node>,
    ) -> Result<bool> {
        let state = sync::state_dir(&self.places, fingerprint);
        if let Some(leaving) = Leaving::open(&place.path, fingerprint, &state, Duration::from_secs(5))? {
            let (found, pass) = leaving.look(Some(stored))?;
            if !found.only_here.is_empty() || !found.in_use.is_empty() {
                linux::stays(&state);
                return Ok(false);
            }
            let left = leaving.remove(pass)?;
            if !left.changed.is_empty() || !left.stuck.is_empty() {
                return Ok(false);
            }
        }
        linux::forget(&state)?;
        // Only if it is empty.
        let _ = place.path.parent().map(fs::remove_dir);
        Ok(true)
    }

    /// The person was taken out of it, has left it, or it was deleted. Or the server went back to before all that.
    fn retire(&self, fingerprint: &str, place: &SharedPlace) -> Result<()> {
        if place.path.exists() {
            let state = sync::state_dir(&self.places, fingerprint);
            let mut local = Local::open(&place.path, fingerprint, &state, bin(&self.places), || {})?;
            local.look(&Mirror::rules([]))?;
            let left = local.retire(place.went_back)?;
            drop(local);
            if place.went_back && !left.is_empty() {
                let now = SharedStatus {
                    id: place.id.clone(),
                    name: place.path.file_name().unwrap_or_default().to_string_lossy().into_owned(),
                    folder: Some(place.path.clone()),
                    state: State::Problem,
                    message: NOT_THERE_ANY_MORE.into(),
                };
                tell(&self.shown, now);
            }
            if left.is_empty() {
                self.take_away(fingerprint, place, &HashMap::new())?;
            } else {
                log::write(format_args!("{} file(s) of a shared folder that is gone were never sent, and stay", left.len()));
            }
        }
        // Where it was is still needed for the trash of this computer when somebody signs out.
        sync::set_shared_place(&self.places, fingerprint, SharedPlace { gone: true, ..place.clone() })?;
        Ok(())
    }
}

fn tell(shown: &Shown, now: SharedStatus) {
    shown.change(|status| match status.shared.iter_mut().find(|one| one.id == now.id) {
        Some(one) => *one = now,
        None => status.shared.push(now),
    });
}

struct Synced {
    id: Uuid,
    name: String,
    root: PathBuf,
    vault: Arc<Vault>,
    mirror: Mirror,
    rules: Rules,
    accept_older: Arc<AtomicBool>,
    /// There are files that only this computer has. Nothing else notices when they go.
    has_only_here: bool,
    shown: Arc<Shown>,
}

impl Synced {
    fn tell(&self, state: State, message: &str) {
        let (id, name) = (self.id.to_string(), self.name.clone());
        tell(&self.shown, SharedStatus { id, name, folder: Some(self.root.clone()), state, message: message.into() });
    }

    /// Until told to end, or until the folder is not there any more, here or for this person.
    fn keep(mut self, inbox: &Receiver<Event>, events: &Sender<Event>) {
        let remote = watch_server(self.vault.clone(), events.clone());
        let mut last_change = None;
        let mut retry = FIRST_RETRY;
        // When to run next, if anything is known to be left to do.
        let mut next = Some(Instant::now());
        let (mut last_end, mut last_took) = (Instant::now(), Duration::ZERO);
        self.tell(State::Busy, "");
        loop {
            let live = remote.load(Ordering::Acquire) != NOT_LIVE;
            let check = if !live || self.mirror.is_partly_watched() { OFTEN } else { FULL_CHECK };
            let until = next.unwrap_or(last_end + check);
            match inbox.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    // What was deleted in the last moments is not forgotten.
                    let _ = self.mirror.look(&self.rules);
                    self.mirror.disconnect();
                    return;
                }
                Ok(Event::Changed) => {
                    wait_until_quiet(inbox, events, QUIET);
                    let is_due = until <= Instant::now();
                    match self.mirror.look(&self.rules) {
                        Ok(false) if !is_due && !self.has_only_here => continue,
                        // The run says what is wrong.
                        _ => {}
                    }
                }
                Ok(Event::Remote) => {
                    let change = remote.load(Ordering::Acquire);
                    if change != NOT_LIVE && Some(change) != last_change {
                        next = Some(Instant::now());
                    }
                    continue;
                }
                Ok(Event::Ready) => {
                    let pause = if self.mirror.downloading().files == 0 { Duration::ZERO } else { (last_took * 3).max(FIRST_RETRY) };
                    let at = last_end + pause;
                    next = Some(next.map_or(at, |next| next.min(at)));
                    continue;
                }
                Ok(Event::Asked(_)) => {
                    self.mirror.try_again();
                    retry = FIRST_RETRY;
                }
                Err(RecvTimeoutError::Timeout) => {}
            }
            let accepts = self.accept_older.load(Ordering::Acquire);
            if accepts {
                self.mirror.accept_older();
            }

            let start = Instant::now();
            let result = self.run();
            (last_end, last_took) = (Instant::now(), start.elapsed());
            match result {
                Ok(done) => {
                    if accepts {
                        self.accept_older.store(false, Ordering::Release);
                    }
                    last_change = Some(done.change);
                    let is_fetching = self.mirror.downloading().files > 0;
                    let again = done.report.again;
                    if !done.report.activity.is_empty() || !again {
                        retry = FIRST_RETRY;
                    }
                    self.show(done, is_fetching);
                    next = (again && !is_fetching).then(|| last_end + retry);
                    if again && !is_fetching {
                        retry = (retry * 2).min(LAST_RETRY);
                    }
                    if let Some(at) = self.mirror.next_try() {
                        next = Some(next.map_or(at, |next| next.min(at)));
                    }
                }
                Err(err) if err.is::<Interrupted>() => next = Some(last_end + FIRST_RETRY),
                // Whoever looks which folders there are deals with these.
                Err(err) if is_gone(&err) || has_new_key(&err) || err.chain().any(|cause| cause.is::<FolderProblem>()) => {
                    log::write(format_args!("a shared folder: {err:#}"));
                    self.mirror.disconnect();
                    return;
                }
                Err(err) => {
                    log::write(format_args!("a shared folder: {err:#}"));
                    self.tell(words::state_of(&err), &words::problem(&err));
                    next = Some(last_end + retry);
                    retry = (retry * 2).min(LAST_RETRY);
                }
            }
        }
    }

    fn run(&mut self) -> Result<Done> {
        let mut done = self.mirror.run(&self.rules, &HashSet::new(), |_| {})?;
        self.has_only_here = !done.report.only_here.is_empty();
        if let Some(held) = &done.report.held_deletions {
            let elsewhere = held.elsewhere;
            self.mirror.answer(if elsewhere { Answer::RemoveHere } else { Answer::PutBack })?;
            done.report.again = true;
            if !elsewhere {
                let text = format!("Many files deleted from {} came back. To delete so many for everybody, use the app", self.name);
                self.shown.change(|status| status.activity.insert(0, text));
            }
        }
        Ok(done)
    }

    fn show(&self, done: Done, is_fetching: bool) {
        let report = done.report;
        for problem in &report.problems {
            log::write(problem);
        }
        self.shown.change(|status| {
            for line in &report.activity {
                status.activity.insert(0, format!("{}: {}", self.name, words::activity(line)));
            }
            status.activity.truncate(20);
        });
        let only_here = report.only_here.len();
        if done.older_copy {
            self.tell(State::OlderCopy, "");
        } else if let Some(problem) = report.problems.first() {
            self.tell(State::Problem, &words::line(problem));
        } else if only_here > 0 {
            let (files, them) = if only_here == 1 { ("1 file is".to_string(), "it") } else { (format!("{only_here} files are"), "them") };
            let text = format!("{files} only on this computer, as you can only look at this folder. Move {them} elsewhere to keep {them}.");
            self.tell(State::Problem, &text);
        } else if is_fetching || report.again {
            self.tell(State::Busy, "");
        } else {
            self.tell(State::InSync, "");
        }
    }
}

#[cfg(test)]
mod tests {
    //! With a real server, see `scripts/test-live.sh`.

    use std::{env, path::Path};

    use drive_desktop::{
        session::Session,
        sign_in::{choose_password, sign_in, Details, Step},
        DriveClient, FolderRole,
    };

    use super::*;
    use crate::{leave, runner::remember_account, setup};

    fn join(server: &str, name: &str, code: &str) -> Session {
        let typed = Details { server: server.into(), username: String::new(), password: code.into() };
        let Step::OwnPassword(mut invited) = sign_in(typed).unwrap() else { panic!("{name} should choose a password") };
        invited.username = name.into();
        choose_password(&invited, &format!("quite a long password of {name}")).unwrap().session
    }

    #[track_caller]
    fn wait(what: &str, shown: &Shown, is_so: impl Fn() -> bool) {
        let until = Instant::now() + Duration::from_secs(40);
        while !is_so() {
            assert!(Instant::now() < until, "still not: {what}. {:?}", shown.get().shared);
            thread::sleep(Duration::from_millis(100));
        }
    }

    fn upload(drive: &DriveClient, dir: &Path, name: &str, text: &str) {
        let from = dir.join("source");
        fs::write(&from, text).unwrap();
        drive.upload_file(from.to_string_lossy().into(), name.into(), "text/plain".into(), None, false).unwrap();
    }

    fn names(drive: &DriveClient) -> Vec<String> {
        let mut names: Vec<String> = drive.list_nodes().unwrap().into_iter().map(|node| node.name).collect();
        names.sort();
        names
    }

    #[test]
    #[ignore = "needs a server, see scripts/test-live.sh"]
    fn a_shared_folder_comes_works_and_goes() {
        let Ok(server) = env::var("OPSDESK_TEST_SERVER") else { return };
        let dir = tempfile::tempdir().unwrap();
        let of = |name: &str| dir.path().join(name);
        let places = Places { config: of("c/d"), data: of("share/d"), cache: of("k/d"), runtime: of("r"), home: of("home") };
        fs::create_dir_all(&places.home).unwrap();
        let anna = join(&server, "anna", &env::var("OPSDESK_TEST_STARTING_PASSWORD").unwrap());
        let of_anna = anna.connect(&places).unwrap();
        let ben = join(&server, "ben", &of_anna.invite_person("ben".into(), None, None).unwrap().starting_password);
        let of_ben = ben.connect(&places).unwrap();
        let id = of_anna.create_shared_folder("Family".into(), "Anna".into()).unwrap();
        let family = of_anna.open_shared_folder(id.clone()).unwrap();
        for name in ["plan.txt", "list.txt", "map.txt"] {
            upload(&family, dir.path(), name, name);
        }
        let link = of_anna.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
        of_ben.accept_folder_invitation(link, "Ben".into()).unwrap();

        // Ben's own folder is there already, as nothing is synced without it.
        let vault = Arc::new(setup::connect(&ben).unwrap());
        let own = places.home.join("OpsDesk Drive");
        linux::prepare(&own, &vault.fingerprint()).unwrap();
        sync::remember_folder(&places, &vault.fingerprint(), &own).unwrap();
        remember_account(&places, &sync::account_of(&ben), &vault.fingerprint());
        let shown = Arc::new(Shown::default());
        let settled = Arc::new(AtomicBool::new(false));
        let shared = Shared::start(&places, vault.clone(), shown.clone(), HashSet::new(), settled.clone());
        let here = places.home.join("OpsDesk Drive Shared/Family");
        thread::sleep(Duration::from_secs(3));
        assert!(!here.exists(), "not before the drive itself is settled");
        settled.store(true, Ordering::Release);
        let state = || shown.get().shared.first().map(|one| one.state);
        let in_sync = || state() == Some(State::InSync);
        wait("everything here", &shown, || here.join("map.txt").exists() && in_sync());
        assert_eq!(fs::read_to_string(here.join("plan.txt")).unwrap(), "plan.txt");

        fs::write(here.join("from ben.txt"), "hello").unwrap();
        fs::remove_file(here.join("map.txt")).unwrap();
        wait("ben's changes at anna's", &shown, || names(&family) == ["from ben.txt", "list.txt", "plan.txt"]);

        // Somebody who deletes the folder itself deletes nothing at the others.
        fs::remove_dir_all(&here).unwrap();
        wait("the folder is back", &shown, || here.join("plan.txt").exists() && in_sync());
        assert_eq!(names(&family), ["from ben.txt", "list.txt", "plan.txt"]);

        // Somebody else is taken out, so the folder gets another key. Ben saves something just then, and nothing of it
        // all comes down again.
        let carl = join(&server, "carl", &of_anna.invite_person("carl".into(), None, None).unwrap().starting_password);
        let link = of_anna.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
        carl.connect(&places).unwrap().accept_folder_invitation(link, "Carl".into()).unwrap();
        let members = of_anna.list_folder_members(id.clone()).unwrap();
        let carl = members.into_iter().find(|member| member.name.as_deref() == Some("Carl")).unwrap().member_id;
        let saved = || fs::metadata(here.join("list.txt")).unwrap().modified().unwrap();
        let before = saved();
        of_anna.remove_folder_member(id.clone(), carl, true).unwrap();
        fs::write(here.join("plan.txt"), "better plan").unwrap();
        fs::write(here.join("later.txt"), "later").unwrap();
        wait("what ben saved with the new key", &shown, || names(&family) == ["from ben.txt", "later.txt", "list.txt", "plan.txt"]);
        upload(&family, dir.path(), "from anna.txt", "anna");
        wait("what anna stored with the new key", &shown, || here.join("from anna.txt").exists() && in_sync());
        assert_eq!(fs::read_to_string(here.join("plan.txt")).unwrap(), "better plan");
        assert_eq!(saved(), before);
        for name in ["from anna.txt", "later.txt"] {
            fs::remove_file(here.join(name)).unwrap();
        }
        fs::write(here.join("plan.txt"), "plan.txt").unwrap();
        wait("ben's deletions at anna's", &shown, || names(&family) == ["from ben.txt", "list.txt", "plan.txt"] && in_sync());

        // Only looking, from now on.
        let member = of_anna.list_folder_members(id.clone()).unwrap().into_iter().find(|member| !member.is_me).unwrap().member_id;
        of_anna.change_folder_member(id.clone(), member.clone(), FolderRole::Viewer).unwrap();
        thread::sleep(LOOK * 3);
        fs::remove_file(here.join("plan.txt")).unwrap();
        fs::write(here.join("mine.txt"), "mine").unwrap();
        wait("what ben deleted is back, and his own is told", &shown, || {
            here.join("plan.txt").exists() && shown.get().shared.first().is_some_and(|one| one.message.starts_with("1 file is only"))
        });
        assert_eq!(names(&family), ["from ben.txt", "list.txt", "plan.txt"]);

        // Not wanted on this computer: it goes once nothing would be lost, and comes back.
        let folder: Uuid = id.parse().unwrap();
        shared.leave_out(HashSet::from([folder]));
        thread::sleep(LOOK * 3);
        assert!(here.join("mine.txt").exists());
        fs::remove_file(here.join("mine.txt")).unwrap();
        wait("the folder is gone", &shown, || !here.exists() && state().is_none());
        assert_eq!(names(&family).len(), 3);
        shared.leave_out(HashSet::new());
        wait("the folder is back", &shown, || here.join("plan.txt").exists() && in_sync());

        // The server shows an older copy of it, as after it was restored from a backup: the newest key that this
        // computer has seen is not among those that it gives. Ben's answer counts also if it came while the folder was
        // not open.
        drop(shared);
        let inside = vault.open_shared(&vault.shared_folders().unwrap().unwrap()[0]).unwrap();
        let noted = places.data.join(format!("sync/older-keys-{}", folder.simple()));
        assert_eq!(fs::read(&noted).unwrap().len(), 16);
        fs::write(&noted, "of another key").unwrap();
        let again = || Shared::start(&places, vault.clone(), shown.clone(), HashSet::new(), settled.clone());
        let shared = again();
        wait("the older copy is noticed", &shown, || state() == Some(State::OlderCopy));
        drop(shared);
        let place = || sync::shared_places(&places).remove(&inside.fingerprint()).unwrap();
        sync::set_shared_place(&places, &inside.fingerprint(), SharedPlace { went_back: true, ..place() }).unwrap();
        let shared = again();
        wait("it goes on", &shown, in_sync);
        wait("the answer is used up", &shown, || !place().went_back);
        assert_eq!(fs::read(&noted).unwrap().len(), 16);

        // Taken out. What came goes to the trash, and what ben wrote stays. But not while the drive itself is older:
        // then nobody knows who is in the folder.
        fs::write(here.join("unsent.txt"), "unsent").unwrap();
        let went_back = sync::state_dir(&places, &vault.fingerprint()).join("went-back");
        fs::create_dir_all(went_back.parent().unwrap()).unwrap();
        fs::write(&went_back, "").unwrap();
        of_anna.remove_folder_member(id, member, true).unwrap();
        thread::sleep(LOOK * 2);
        assert!(here.join("plan.txt").exists());
        fs::remove_file(&went_back).unwrap();
        wait("the files are gone", &shown, || !here.join("plan.txt").exists() && state().is_none());
        let trash = of("share/Trash/files");
        assert_eq!(fs::read_to_string(trash.join("plan.txt")).unwrap(), "plan.txt");
        assert_eq!(fs::read_to_string(here.join("unsent.txt")).unwrap(), "unsent");
        drop(shared);

        // Signing out asks about that one, and takes everything away, also from the trash. That only after the last
        // question, as ben may stay.
        fs::write(trash.join("not of the drive.txt"), "x").unwrap();
        let risk = leave::look(&places, &ben);
        assert_eq!((risk.files, risk.names.as_slice()), (1, ["unsent.txt".to_string()].as_slice()));
        let pass = risk.pass.unwrap();
        fs::write(here.join("just now.txt"), "x").unwrap();
        let ask = leave::remove(&places, &ben, Some(&pass)).ask.unwrap();
        assert_eq!(ask.names, ["just now.txt"]);
        assert!(own.exists() && here.exists());
        fs::write(own.join("in the drive.txt"), "x").unwrap();
        let ask = leave::remove(&places, &ben, ask.pass.as_deref()).ask.unwrap();
        assert_eq!(ask.names, ["in the drive.txt"]);
        assert!(own.exists() && !here.exists() && trash.join("plan.txt").exists());
        let removed = leave::remove(&places, &ben, ask.pass.as_deref());
        assert_eq!((removed.ask, removed.problem), (None, None));
        assert!(!own.exists() && !places.home.join("OpsDesk Drive Shared").exists());
        let left: Vec<_> = fs::read_dir(&trash).unwrap().map(|entry| entry.unwrap().file_name()).collect();
        assert_eq!(left, ["not of the drive.txt"]);
        assert!(sync::shared_places(&places).is_empty());
        assert_eq!(names(&family), ["from ben.txt", "list.txt", "plan.txt"]);
    }
}
