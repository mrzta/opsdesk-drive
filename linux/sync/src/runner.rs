//! Decides when to sync, and says how it is going.

use std::{
    collections::HashSet,
    fs,
    io,
    os::{
        fd::OwnedFd,
        unix::{fs::DirBuilderExt, net::UnixListener},
    },
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        atomic::{AtomicBool, AtomicI64, Ordering},
        mpsc::{channel, Receiver, RecvTimeoutError, Sender},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use drive_desktop::{
    leave,
    places::Places,
    session::Session,
    snap::{build, Snap},
    sync::{self, Choices, Question, Request, State, Status, WhyLeftOut},
};
use drive_sync::{
    ignore::Rules,
    linux::{Answer, Bin, Done, Fetching, FolderProblem, Interrupted, LeftOut, Local, Mirror},
    vault::{Unauthorized, Vault},
};
use uuid::Uuid;

use crate::{
    desktop::{self, SignIn},
    log, setup,
    shared::Shared,
    words,
};

/// Compare everything this often, even if nothing seems to have changed.
pub(crate) const FULL_CHECK: Duration = Duration::from_secs(10 * 60);
/// The same if Linux does not tell about all changes in the folder.
pub(crate) const OFTEN: Duration = Duration::from_secs(60);
/// How often to ask a server that does not tell about changes by itself.
const POLL: Duration = Duration::from_secs(30);
/// Wait for the folder to be quiet this long, so that programs can finish saving.
pub(crate) const QUIET: Duration = Duration::from_millis(1500);
const LONGEST_WAIT: Duration = Duration::from_secs(20);
pub(crate) const FIRST_RETRY: Duration = Duration::from_secs(2);
pub(crate) const LAST_RETRY: Duration = Duration::from_secs(60);
/// For the keyring, if the person did not want to open it.
const ASK_AGAIN: Duration = Duration::from_secs(4 * 60 * 60);
/// How long the desktop waits for this when the person logs out.
const LAST_MOMENTS: Duration = Duration::from_secs(5);
/// The server is not being waited on.
pub(crate) const NOT_LIVE: i64 = -1;

pub(crate) enum Event {
    /// Something in the folder changed.
    Changed,
    /// The server has news.
    Remote,
    /// Downloads are ready to be put in the folder.
    Ready,
    Asked(Request),
    Quit,
}

/// What the app gets to see.
#[derive(Default)]
pub(crate) struct Shown {
    status: Mutex<Status>,
    fetching: Mutex<Option<Fetching>>,
    /// Ends a run that is going on.
    stopper: Mutex<Option<Arc<AtomicBool>>>,
}

impl Shown {
    /// Of the drive itself, whatever the shared folders do.
    fn own_state(&self) -> State {
        self.status.lock().unwrap_or_else(PoisonError::into_inner).state
    }

    pub(crate) fn get(&self) -> Status {
        let mut status = self.status.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(fetching) = &*self.fetching.lock().unwrap_or_else(PoisonError::into_inner) {
            let left = fetching.left();
            (status.to_fetch, status.bytes_to_fetch) = (left.files, left.bytes);
        }
        // The person has to decide about that, and does so for all of them at once.
        if status.state == State::InSync && status.shared.iter().any(|one| one.state == State::OlderCopy) {
            status.state = State::OlderCopy;
        }
        status
    }

    pub(crate) fn change(&self, change: impl FnOnce(&mut Status)) {
        change(&mut self.status.lock().unwrap_or_else(PoisonError::into_inner));
    }

    fn stop(&self, on: bool) {
        if let Some(stopper) = &*self.stopper.lock().unwrap_or_else(PoisonError::into_inner) {
            stopper.store(on, Ordering::Release);
        }
    }

    fn follow(&self, fetching: Option<Fetching>) {
        *self.fetching.lock().unwrap_or_else(PoisonError::into_inner) = fetching;
    }
}

struct Runner {
    places: Places,
    choices: Choices,
    shown: Arc<Shown>,
    events: Sender<Event>,
    inbox: Receiver<Event>,
    /// The folder, also while there is no connection.
    local: Option<Local>,
    rules: Rules,
    /// What the person was last told in a message.
    told: State,
}

enum Next {
    Quit,
    /// Connect again, such as with another sign-in.
    Connect,
}

pub fn run(places: Places) -> ExitCode {
    let (events, inbox) = channel();
    let shown = Arc::new(Shown::default());
    let (quit, running) = (events.clone(), shown.clone());
    desktop::when_asked_to_stop(move || {
        running.stop(true);
        let _ = quit.send(Event::Quit);
        // Being stopped at any moment does no harm, so a large upload does not hold up logging out.
        thread::sleep(LAST_MOMENTS);
        std::process::exit(0);
    });
    let choices = Choices::load(&places);
    // While somebody is being signed out, a folder with little in it says nothing.
    if choices.on_for.is_none() || leave::begun(&places).is_some() {
        return ExitCode::SUCCESS;
    }
    shown.change(|status| status.program = build());
    let _lock = match listen(&places, shown.clone(), events.clone()) {
        Ok(Some(lock)) => lock,
        // Another one is running, which will do.
        Ok(None) => return ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("could not make a place for the app to ask at: {err:#}");
            return ExitCode::FAILURE;
        }
    };
    let rules = Mirror::rules([]);
    Runner { places, choices, shown, events, inbox, local: None, rules, told: State::InSync }.run();
    ExitCode::SUCCESS
}

/// Answers the app from now on. `None` if another copy of this program does already.
fn listen(places: &Places, shown: Arc<Shown>, events: Sender<Event>) -> Result<Option<OwnedFd>> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(&places.runtime)?;
    let lock = OwnedFd::from(fs::File::create(places.runtime.join("sync.lock"))?);
    // SAFETY: the descriptor is open.
    if unsafe { libc::flock(std::os::fd::AsRawFd::as_raw_fd(&lock), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
        return Ok(None);
    }
    let socket = places.sync_socket();
    match fs::remove_file(&socket) {
        Err(err) if err.kind() != io::ErrorKind::NotFound => return Err(err.into()),
        _ => {}
    }
    let listener = UnixListener::bind(&socket).context("could not listen")?;
    thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answered = sync::talk::answer(stream, |request| {
                // Pausing works at once, and so do other folders. Before the event, which takes it back.
                if request == Request::Reload {
                    shown.stop(true);
                }
                match request {
                    Request::Status => {}
                    Request::Quit => desktop::stop(),
                    _ => drop(events.send(Event::Asked(request))),
                }
                shown.get()
            });
            if let Err(err) = answered {
                eprintln!("could not answer the app: {err}");
            }
        }
    });
    Ok(Some(lock))
}

impl Runner {
    fn run(mut self) {
        let mut retry = FIRST_RETRY;
        loop {
            self.shown.stop(false);
            self.choices = Choices::load(&self.places);
            let Some(account) = self.choices.on_for.clone() else { return };
            if self.local.is_none()
                && let Some((vault, folder)) = known_folder(&self.places, &account)
            {
                // Before there is a sign-in or a connection, to see what is deleted from now on.
                match self.open_folder(&folder, &vault) {
                    Ok(local) => {
                        self.local = Some(local);
                        self.look_locally();
                    }
                    Err(err) => {
                        self.failed(&err);
                        if self.rest(retry) {
                            return;
                        }
                        retry = (retry * 2).min(LAST_RETRY);
                        continue;
                    }
                }
            }
            let asked = Instant::now();
            let session = match desktop::sign_in() {
                SignIn::Here(session) if self.choices.is_on(&session) => session,
                SignIn::Locked => {
                    self.set(State::Locked, "");
                    // In a snap, the desktop shows a window to open the keyring. Whoever has closed that is not
                    // asked again, and the app says when it is open.
                    let was_shown = Snap::here().is_some() && asked.elapsed() > Duration::from_secs(2);
                    if self.rest(if was_shown { ASK_AGAIN } else { Duration::from_secs(10) }) {
                        return;
                    }
                    continue;
                }
                SignIn::Here(_) | SignIn::Nobody => {
                    self.set(State::SignedOut, "Open OpsDesk Drive and sign in.");
                    if self.rest(Duration::from_secs(10)) {
                        return;
                    }
                    continue;
                }
            };
            let result = self.with(&session);
            self.shown.follow(None);
            match result {
                Ok(Next::Quit) => return,
                Ok(Next::Connect) => retry = FIRST_RETRY,
                Err(err) => {
                    self.failed(&err);
                    if err.chain().any(|cause| cause.is::<FolderProblem>()) {
                        // Another one may be there next time.
                        self.local = None;
                    }
                    if self.rest(retry) {
                        return;
                    }
                    retry = (retry * 2).min(LAST_RETRY);
                }
            }
        }
    }

    fn set(&mut self, state: State, message: &str) {
        self.shown.change(|status| {
            status.state = state;
            status.message = message.to_string();
            if state != State::Question {
                status.question = None;
            }
        });
        let news = match state {
            State::Question => "Many files were deleted. Nothing happens until you have decided.",
            State::OlderCopy => "The server shows an older copy of your drive. Nothing is synced until you have decided.",
            State::SignedOut => "Your folder is no longer synced. Sign in again.",
            _ => "",
        };
        // Not again each time it is tried, but again if it comes back later.
        if !news.is_empty() && self.told != state {
            desktop::tell(news);
            self.told = state;
        } else if matches!(state, State::InSync) {
            self.told = state;
        }
    }

    fn failed(&mut self, err: &anyhow::Error) {
        log::write(format_args!("{err:#}"));
        self.set(words::state_of(err), &words::problem(err));
    }

    /// Waits before trying again, and keeps an eye on the folder. True if asked to stop meanwhile.
    fn rest(&mut self, time: Duration) -> bool {
        let until = Instant::now() + time;
        loop {
            match self.inbox.recv_timeout(until.saturating_duration_since(Instant::now())) {
                Ok(Event::Quit) | Err(RecvTimeoutError::Disconnected) => {
                    self.look_locally();
                    return true;
                }
                Ok(Event::Asked(Request::Now | Request::Reload)) | Err(RecvTimeoutError::Timeout) => return false,
                Ok(Event::Changed) => {
                    self.wait_until_quiet();
                    self.look_locally();
                }
                Ok(_) => {}
            }
        }
    }

    fn look_locally(&mut self) {
        if let Some(local) = &mut self.local
            && let Err(err) = local.look(&self.rules)
        {
            log::write(format_args!("could not look at the folder: {err:#}"));
        }
    }

    fn wait_until_quiet(&self) {
        wait_until_quiet(&self.inbox, &self.events, QUIET);
    }

    fn open_folder(&self, folder: &Path, vault: &str) -> Result<Local> {
        let events = self.events.clone();
        self.shown.change(|status| status.folder = Some(folder.to_path_buf()));
        let local = Local::open(folder, vault, &sync::state_dir(&self.places, vault), bin(&self.places), move || {
            let _ = events.send(Event::Changed);
        })?;
        *self.shown.stopper.lock().unwrap_or_else(PoisonError::into_inner) = Some(local.stopper());
        Ok(local)
    }

    /// Everything while one sign-in lasts.
    fn with(&mut self, session: &Session) -> Result<Next> {
        if self.choices.paused {
            self.set(State::Paused, "");
            // Until told otherwise.
            return Ok(if self.rest(Duration::from_secs(60 * 60)) { Next::Quit } else { Next::Connect });
        }
        if self.shown.own_state() != State::InSync {
            self.set(State::Starting, "");
        }
        let vault = setup::connect(session)?;
        let fingerprint = vault.fingerprint();
        // Where a large upload finds out later how far it got.
        let vault = Arc::new(vault.with_data_dir(sync::state_dir(&self.places, &fingerprint)));
        let local = match self.local.take() {
            Some(local) => local,
            None => {
                let folder = setup::folder_of(&self.places, session, &vault)?;
                let local = self.open_folder(&folder, &fingerprint)?;
                sync::remember_folder(&self.places, &fingerprint, &folder)?;
                local
            }
        };
        remember_account(&self.places, &sync::account_of(session), &fingerprint);
        let ready = self.events.clone();
        let connected = Mirror::connect(local, vault.clone(), move || {
            let _ = ready.send(Event::Ready);
        });
        let mut mirror = match connected {
            Ok(mirror) => mirror,
            Err((local, err)) => {
                self.local = Some(*local);
                return Err(err);
            }
        };
        self.shown.follow(Some(mirror.fetching()));
        let result = self.keep_in_sync(&mut mirror, session, &vault);
        self.shown.follow(None);
        self.local = Some(mirror.disconnect());
        result
    }

    fn keep_in_sync(&mut self, mirror: &mut Mirror, session: &Session, vault: &Arc<Vault>) -> Result<Next> {
        let remote = watch_server(vault.clone(), self.events.clone());
        let settled = Arc::new(AtomicBool::new(false));
        let shared = Shared::start(&self.places, vault.clone(), self.shown.clone(), self.left_out(session), settled.clone());
        let mut last_change = None;
        let mut last_poll = Instant::now();
        let mut retry = FIRST_RETRY;
        // When to run next, if anything is known to be left to do.
        let mut next = Some(Instant::now());
        let mut last_end = Instant::now();
        let mut last_took = Duration::ZERO;
        loop {
            let often = if mirror.is_partly_watched() { OFTEN } else { FULL_CHECK };
            let live = remote.load(Ordering::Acquire) != NOT_LIVE;
            let check = if live { last_end + often } else { (last_end + often).min(last_poll + POLL) };
            let until = next.unwrap_or(check);
            let event = self.inbox.recv_timeout(until.saturating_duration_since(Instant::now()));
            match event {
                Err(RecvTimeoutError::Disconnected) | Ok(Event::Quit) => {
                    // What was deleted in the last moments is not forgotten.
                    let _ = mirror.look(&self.rules);
                    return Ok(Next::Quit);
                }
                Ok(Event::Changed) => {
                    self.wait_until_quiet();
                    // Not only once nothing happens any more, which may never be the case.
                    let is_due = until <= Instant::now();
                    if !mirror.look(&self.rules)? && !is_due {
                        continue;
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
                    // With many small files, several at a time. The person sees them come in all the same.
                    let pause = if mirror.downloading().files == 0 { Duration::ZERO } else { (last_took * 3).max(FIRST_RETRY) };
                    let at = last_end + pause;
                    next = Some(next.map_or(at, |next| next.min(at)));
                    continue;
                }
                Ok(Event::Asked(request)) => {
                    match request {
                        Request::Status | Request::Quit => continue,
                        Request::Now => {
                            shared.now();
                            mirror.try_again();
                        }
                        // The app passes on what was decided about its own view, which can differ.
                        Request::AcceptOlder if self.shown.get().state != State::OlderCopy => continue,
                        Request::AcceptOlder => {
                            shared.accept_older();
                            // It can be about a shared folder alone.
                            if self.shown.own_state() != State::OlderCopy {
                                continue;
                            }
                            mirror.accept_older();
                        }
                        Request::DeleteEverywhere => mirror.answer(Answer::DeleteEverywhere)?,
                        Request::PutBack => mirror.answer(Answer::PutBack)?,
                        Request::RemoveHere => mirror.answer(Answer::RemoveHere)?,
                        Request::KeepHere => mirror.answer(Answer::KeepHere)?,
                        Request::Reload => {
                            self.shown.stop(false);
                            let before = std::mem::replace(&mut self.choices, Choices::load(&self.places));
                            let same_person =
                                matches!(desktop::sign_in(), SignIn::Here(now) if now == *session);
                            if !self.choices.is_on(session) || self.choices.paused != before.paused || !same_person {
                                let _ = mirror.look(&self.rules);
                                return Ok(Next::Connect);
                            }
                            shared.leave_out(self.left_out(session));
                        }
                    }
                    retry = FIRST_RETRY;
                }
                Err(RecvTimeoutError::Timeout) if next.is_none() && last_end.elapsed() < often => {
                    last_poll = Instant::now();
                    match vault.latest_change() {
                        Ok(change) if Some(change) == last_change => continue,
                        // The run says what is wrong.
                        _ => {}
                    }
                }
                Err(RecvTimeoutError::Timeout) => {}
            }

            let start = Instant::now();
            if !matches!(self.shown.own_state(), State::Question | State::OlderCopy) {
                self.set(State::Busy, "");
            }
            let hidden = self.left_out(session);
            let shown = self.shown.clone();
            let result = mirror.run(&self.rules, &hidden, move |left| shown.change(|status| status.to_send = left));
            (last_end, last_took) = (Instant::now(), start.elapsed());
            last_poll = last_end;
            match result {
                Ok(done) => {
                    last_change = Some(done.change);
                    settled.store(!done.older_copy, Ordering::Release);
                    let is_fetching = mirror.downloading().files > 0;
                    let again = done.report.again;
                    let progress = !done.report.activity.is_empty();
                    self.show(mirror, done, is_fetching);
                    if progress {
                        retry = FIRST_RETRY;
                    }
                    next = (again && !is_fetching).then(|| last_end + retry);
                    if again && !is_fetching {
                        retry = (retry * 2).min(LAST_RETRY);
                    }
                    if let Some(at) = mirror.next_try() {
                        next = Some(next.map_or(at, |next| next.min(at)));
                    }
                }
                Err(err) if err.chain().any(|cause| cause.is::<Unauthorized>()) => {
                    // The app has a new sign-in, or is about to get one. Otherwise somebody has to sign in again.
                    thread::sleep(Duration::from_secs(3));
                    if matches!(desktop::sign_in(), SignIn::Here(now) if now != *session) {
                        return Ok(Next::Connect);
                    }
                    return Err(err);
                }
                Err(err) if err.chain().any(|cause| cause.is::<FolderProblem>()) => return Err(err),
                // The reason for that is waiting to be read.
                Err(err) if err.is::<Interrupted>() => next = Some(last_end + FIRST_RETRY),
                Err(err) => {
                    self.failed(&err);
                    next = Some(last_end + retry);
                    retry = (retry * 2).min(LAST_RETRY);
                }
            }
        }
    }

    /// Folders of the drive, and shared ones.
    fn left_out(&self, session: &Session) -> HashSet<Uuid> {
        self.choices.left_out(session).iter().filter_map(|id| Uuid::parse_str(id).ok()).collect()
    }

    fn show(&mut self, mirror: &Mirror, done: Done, is_fetching: bool) {
        let report = done.report;
        for problem in &report.problems {
            log::write(problem);
        }
        let problems: Vec<String> = report.problems.iter().map(|problem| words::line(problem)).collect();
        let question = report.held_deletions.as_ref().map(|held| Question {
            deleted: held.deleted,
            total: held.total,
            elsewhere: held.elsewhere,
        });
        let left_out = mirror.left_out();
        self.shown.change(|status| {
            status.question = question;
            status.problems = if done.older_copy { Vec::new() } else { problems.clone() };
            for line in report.activity {
                status.activity.insert(0, words::activity(&line));
            }
            status.activity.truncate(20);
            status.left_out = left_out
                .iter()
                .take(100)
                .map(|(path, why)| (path.to_string_lossy().into_owned(), why_in_words(*why)))
                .collect();
        });
        if done.older_copy {
            self.set(State::OlderCopy, "");
        } else if question.is_some() {
            self.set(State::Question, "");
        } else if let Some(problem) = problems.first() {
            self.set(State::Problem, problem);
        } else if is_fetching || report.again {
            self.set(State::Busy, "");
        } else {
            self.set(State::InSync, "");
        }
    }
}

fn why_in_words(why: LeftOut) -> WhyLeftOut {
    match why {
        LeftOut::Link => WhyLeftOut::Link,
        LeftOut::Special => WhyLeftOut::Special,
        LeftOut::OtherDisk => WhyLeftOut::OtherDisk,
        LeftOut::NoText => WhyLeftOut::NoText,
        LeftOut::NotReadable => WhyLeftOut::NotReadable,
        LeftOut::TooDeep => WhyLeftOut::TooDeep,
    }
}

/// Lets programs finish saving. Anything else that comes in is put back for later.
pub(crate) fn wait_until_quiet(inbox: &Receiver<Event>, events: &Sender<Event>, quiet: Duration) {
    let until = Instant::now() + LONGEST_WAIT;
    let mut others = Vec::new();
    while Instant::now() < until {
        match inbox.recv_timeout(quiet) {
            Ok(Event::Changed) => {}
            Ok(other) => {
                let is_urgent = matches!(other, Event::Quit | Event::Asked(_));
                others.push(other);
                if is_urgent {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    for other in others {
        let _ = events.send(other);
    }
}

/// Where files go that were deleted elsewhere.
pub(crate) fn bin(places: &Places) -> Bin {
    match Snap::here() {
        // The hidden folders of the person are out of its reach.
        Some(_) => Bin::Desktop(desktop::ask_for_trash()),
        None => Bin::In(places.data.parent().unwrap_or(&places.data).to_path_buf()),
    }
}

/// The vault of an account that was synced before.
pub fn vault_of_account(places: &Places, account: &str) -> Option<String> {
    fs::read_to_string(account_file(places, account)).ok()
}

/// The same, and its folder.
fn known_folder(places: &Places, account: &str) -> Option<(String, PathBuf)> {
    let vault = vault_of_account(places, account)?;
    let folder = sync::known_folders(places).remove(&vault)?;
    Some((vault, folder))
}

/// If this does not work, the folder is only opened once there is a connection.
pub fn remember_account(places: &Places, account: &str, vault: &str) {
    let file = account_file(places, account);
    if fs::read_to_string(&file).is_ok_and(|known| known == vault) {
        return;
    }
    if let Err(err) = fs::write(file, vault) {
        log::write(format_args!("could not note whose folder it is: {err}"));
    }
}

pub fn account_file(places: &Places, account: &str) -> PathBuf {
    let name = Uuid::new_v5(&Uuid::NAMESPACE_URL, account.as_bytes());
    places.data.join("sync").join(format!("account-{name}"))
}

/// Waits on the server in the background, and sends [`Event::Remote`] when something changes there. Returns the
/// number of the latest change, or [`NOT_LIVE`] while the server has to be asked instead. Stops some time
/// after that is dropped.
pub(crate) fn watch_server(vault: Arc<Vault>, events: Sender<Event>) -> Arc<AtomicI64> {
    let latest = Arc::new(AtomicI64::new(NOT_LIVE));
    let shared = Arc::downgrade(&latest);
    thread::spawn(move || {
        // Less than any number, so that the first answer comes at once.
        let mut since = NOT_LIVE;
        loop {
            let result = vault.wait_for_change(since);
            let Some(latest) = shared.upgrade() else { return };
            let pause = match result {
                Ok(Some(change)) => {
                    latest.store(change, Ordering::Release);
                    if change != since {
                        since = change;
                        if events.send(Event::Remote).is_err() {
                            return;
                        }
                    }
                    Duration::from_secs(1)
                }
                // An older server, which may be updated while this runs.
                Ok(None) => {
                    latest.store(NOT_LIVE, Ordering::Release);
                    LAST_RETRY
                }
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn waiting_for_the_folder_to_be_quiet_loses_no_news() {
        let (events, inbox) = channel();
        for event in [Event::Changed, Event::Ready, Event::Changed, Event::Remote] {
            events.send(event).unwrap();
        }
        wait_until_quiet(&inbox, &events, Duration::from_millis(5));
        assert!(matches!(inbox.try_iter().collect::<Vec<_>>()[..], [Event::Ready, Event::Remote]));

        // Being told to stop does not wait.
        let start = Instant::now();
        events.send(Event::Quit).unwrap();
        wait_until_quiet(&inbox, &events, Duration::from_secs(60));
        assert!(start.elapsed() < Duration::from_secs(30));
        assert!(matches!(inbox.try_recv(), Ok(Event::Quit)));
    }

    #[test]
    fn each_account_has_a_note_of_its_own() {
        let dir = std::env::temp_dir().join(format!("drive-runner-{}", std::process::id()));
        let of = |name: &str| dir.join(name);
        let places = Places { config: of("c"), data: of("d"), cache: of("k"), runtime: of("r"), home: of("h") };
        sync::remember_folder(&places, "vault1", Path::new("/home/anna/OpsDesk Drive")).unwrap();
        remember_account(&places, "anna@host/../x", "vault1");
        assert_eq!(known_folder(&places, "anna@host/../x").unwrap().1, Path::new("/home/anna/OpsDesk Drive"));
        assert!(known_folder(&places, "ben@host").is_none());
        fs::remove_dir_all(dir).unwrap();
    }
}
