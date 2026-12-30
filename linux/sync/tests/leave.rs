//! Signing out with the real program and a real server. `scripts/test-live.sh` starts one and runs this: it
//! needs `OPSDESK_TEST_SERVER`, which has no account yet, and its `OPSDESK_TEST_STARTING_PASSWORD`.
#![cfg(target_os = "linux")]

use std::{
    cell::RefCell,
    collections::HashSet,
    env, fs,
    io::{Read, Write},
    net::{Shutdown, TcpListener, TcpStream},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicI64, Ordering},
        Arc,
    },
    thread,
};

use drive_desktop::{
    leave::{AtRisk, Removed, Unsure, Why},
    places::Places,
    session::Session,
    sign_in::{choose_password, sign_in, Details, Step},
    sync::{account_of, known_folders, remember_folder, state_dir, Choices},
};
use drive_sync::{
    linux::{prepare, Bin, Local, Mirror},
    vault::Vault,
};
use uuid::Uuid;

const FILES: [&str; 3] = ["Work/plan of the year.odt", "Work/Old/letter to ben.txt", "shopping list.txt"];

/// Passes on so many pieces of what the program says to the server, and then nothing more.
struct Relay {
    address: String,
    left: Arc<AtomicI64>,
}

impl Relay {
    fn to(server: &str) -> Self {
        let server = server.strip_prefix("http://").unwrap().to_string();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        let left = Arc::new(AtomicI64::new(i64::MAX));
        let count = left.clone();
        thread::spawn(move || {
            for from in listener.incoming().flatten() {
                let to = TcpStream::connect(&server).unwrap();
                let (mut back, mut answer) = (to.try_clone().unwrap(), from.try_clone().unwrap());
                thread::spawn(move || std::io::copy(&mut back, &mut answer));
                let count = count.clone();
                thread::spawn(move || pass_on(from, to, &count));
            }
        });
        Self { address, left }
    }

    fn allow(&self, pieces: i64) {
        self.left.store(pieces, Ordering::SeqCst);
    }
}

fn pass_on(mut from: TcpStream, mut to: TcpStream, left: &AtomicI64) {
    let mut piece = [0; 65536];
    while let Ok(count) = from.read(&mut piece) {
        if count == 0 || left.fetch_sub(1, Ordering::SeqCst) <= 0 || to.write_all(&piece[..count]).is_err() {
            break;
        }
    }
    let _ = (from.shutdown(Shutdown::Both), to.shutdown(Shutdown::Both));
}

struct Computer {
    home: tempfile::TempDir,
    places: Places,
    pass: RefCell<Option<String>>,
}

impl Computer {
    fn new() -> Self {
        let home = tempfile::tempdir().unwrap();
        let of = |name: &str| home.path().join(name).join("opsdesk-drive");
        let places = Places {
            config: of(".config"),
            data: of(".local/share"),
            cache: of(".cache"),
            runtime: of("run"),
            home: home.path().to_path_buf(),
        };
        Self { home, places, pass: RefCell::default() }
    }

    fn drive(&self) -> PathBuf {
        self.home.path().join("OpsDesk Drive")
    }

    /// As the app does it.
    fn ask<T: serde::de::DeserializeOwned>(&self, session: &Session, words: &[&str]) -> T {
        let mut child = Command::new(env!("CARGO_BIN_EXE_opsdesk-drive-sync"))
            .args(words)
            .env_clear()
            .env("HOME", self.home.path())
            .env("XDG_RUNTIME_DIR", self.home.path().join("run"))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(session.secret().as_bytes()).unwrap();
        let told = child.wait_with_output().unwrap();
        assert!(told.status.success());
        serde_json::from_slice(&told.stdout).unwrap()
    }

    /// Keeps the pass for [`Self::remove`].
    fn take_pass(&self, mut risk: AtRisk) -> AtRisk {
        self.pass.replace(risk.pass.take());
        risk
    }

    fn look(&self, session: &Session) -> AtRisk {
        self.take_pass(self.ask(session, &["before-sign-out"]))
    }

    fn remove(&self, session: &Session) -> Removed {
        let pass = self.pass.take();
        let words: Vec<&str> = ["remove"].into_iter().chain(pass.as_deref()).collect();
        let Removed { ask, problem, was_at } = self.ask(session, &words);
        assert!(was_at.is_empty() || was_at.contains(&self.drive()), "{was_at:?}");
        Removed { ask: ask.map(|risk| self.take_pass(risk)), problem, was_at: Vec::new() }
    }

    /// As the file manager does it. Paths have no signs in them that need care but spaces.
    fn throw_away(&self, path: &Path) {
        let trash = self.home.path().join(".local/share/Trash");
        let name = path.file_name().unwrap().to_str().unwrap();
        for dir in ["files", "info"] {
            fs::create_dir_all(trash.join(dir)).unwrap();
        }
        let at = path.to_str().unwrap().replace(' ', "%20");
        let note = format!("[Trash Info]\nPath={at}\nDeletionDate=2026-12-30T12:00:00\n");
        fs::write(trash.join(format!("info/{name}.trashinfo")), note).unwrap();
        fs::rename(path, trash.join("files").join(name)).unwrap();
    }

    fn in_trash(&self) -> Vec<String> {
        let entries = fs::read_dir(self.home.path().join(".local/share/Trash/files")).into_iter().flatten().flatten();
        entries.map(|entry| entry.file_name().to_string_lossy().into_owned()).collect()
    }

    /// Syncs until both sides are the same, like the program does while it runs.
    fn sync(&self, session: &Session) {
        let (token, key) = session.keys();
        let vault = Arc::new(Vault::from_session(&session.server, token, key).unwrap());
        let fingerprint = vault.fingerprint();
        prepare(&self.drive(), &fingerprint).unwrap();
        remember_folder(&self.places, &fingerprint, &self.drive()).unwrap();
        let account = Uuid::new_v5(&Uuid::NAMESPACE_URL, account_of(session).as_bytes());
        fs::write(self.places.data.join(format!("sync/account-{account}")), &fingerprint).unwrap();
        let bin = Bin::In(self.home.path().join("trash"));
        let local = Local::open(&self.drive(), &fingerprint, &state_dir(&self.places, &fingerprint), bin, || {});
        let mut mirror = Mirror::connect(local.unwrap(), vault, || {}).map_err(|(_, err)| err).unwrap();
        for _ in 0..20 {
            let done = mirror.run(&Mirror::rules([]), &HashSet::new(), |_| {}).unwrap();
            if !done.report.again && done.report.activity.is_empty() && mirror.downloading().files == 0 {
                return;
            }
            while mirror.downloading().files > 0 {
                thread::yield_now();
            }
        }
        panic!("never settled");
    }

    fn has_everything(&self) -> bool {
        FILES.iter().all(|file| fs::read_to_string(self.drive().join(file)).is_ok_and(|text| text == *file))
    }

    /// Nothing on this computer names a file or the person any more.
    fn assert_clean(&self) {
        assert!(!self.drive().exists());
        let mut next = vec![self.home.path().to_path_buf()];
        while let Some(path) = next.pop() {
            if path.is_dir() {
                next.extend(fs::read_dir(path).unwrap().map(|entry| entry.unwrap().path()));
                continue;
            }
            let text = String::from_utf8_lossy(&fs::read(&path).unwrap()).to_lowercase();
            let shown = path.display().to_string();
            for name in ["plan", "letter", "shopping", "anna", "opsdesk drive"] {
                assert!(!text.contains(name) && !shown.contains(name), "{shown} has {name}");
            }
            let name = path.file_name().unwrap().to_string_lossy();
            assert!(name == "freshness.bin" || name.starts_with("older-keys-"), "{shown} is still there");
        }
    }
}

fn new_session(server: &str) -> Session {
    let starting = env::var("OPSDESK_TEST_STARTING_PASSWORD").unwrap();
    let typed = |password: &str| Details { server: server.into(), username: "anna".into(), password: password.into() };
    let own = "four quite random words";
    match sign_in(typed(&starting)) {
        Ok(Step::OwnPassword(invited)) => choose_password(&invited, own).unwrap().session,
        _ => match sign_in(typed(own)).unwrap() {
            Step::SignedIn(session) => session,
            _ => panic!("it asks for more"),
        },
    }
}

#[test]
#[ignore = "needs a server, see scripts/test-live.sh"]
fn signing_out_takes_the_drive_off_this_computer() {
    let Ok(server) = env::var("OPSDESK_TEST_SERVER") else { return };
    let relay = Relay::to(&server);
    let session = new_session(&relay.address);
    let here = Computer::new();

    // Nothing was ever synced here, so there is nothing to ask, also without a server.
    relay.allow(0);
    assert_eq!(here.look(&session), AtRisk::default());
    assert_eq!(here.remove(&session), Removed::default());
    relay.allow(i64::MAX);

    fs::create_dir_all(here.drive().join("Work/Old")).unwrap();
    for file in FILES {
        fs::write(here.drive().join(file), file).unwrap();
    }
    here.sync(&session);
    assert_eq!(here.look(&session), AtRisk::default());

    // Something is only here, and more comes after the question.
    fs::write(here.drive().join("new.txt"), "new").unwrap();
    assert_eq!(here.look(&session), AtRisk::of(&["new.txt".into()], Why::NotStored));
    assert!(here.has_everything());
    fs::write(here.drive().join("newer.txt"), "newer").unwrap();
    let newer = AtRisk::of(&["newer.txt".into()], Why::JustNow);
    assert_eq!(here.remove(&session), Removed { ask: Some(newer), ..Removed::default() });
    assert!(here.drive().join("newer.txt").exists() && !here.has_everything());
    // The person stays, and everything comes back. What they were asked about counts for nothing any more.
    let pass = here.pass.take().unwrap();
    here.ask::<()>(&session, &["stay"]);
    let removed: Removed = here.ask(&session, &["remove", &pass]);
    assert!(removed.problem.unwrap().contains("is still there") && here.drive().join("newer.txt").exists());
    here.sync(&session);
    assert!(here.has_everything());

    // The server goes away before, during and after each thing it is asked. Then nobody can say that everything
    // is safe, and nothing has gone.
    let unsure = |why: Unsure| AtRisk { unsure: Some(why), ..AtRisk::default() };
    let mut cut = 0;
    for pieces in 0.. {
        relay.allow(pieces);
        let looked = here.look(&session);
        assert!(here.has_everything(), "after {pieces}");
        if looked == AtRisk::default() {
            break;
        }
        assert_eq!(looked, unsure(Unsure::Unreachable), "after {pieces}");
        cut += 1;
    }
    assert!(cut >= 3, "the server was asked only {cut} things");
    // It has said that everything is there, so it is not needed any more. What was deleted here goes as well, and
    // nothing else that is in the trash.
    fs::write(here.drive().join("an old plan.txt"), "old").unwrap();
    here.throw_away(&here.drive().join("an old plan.txt"));
    let own = here.home.path().join("own notes.txt");
    fs::write(&own, "not of the drive").unwrap();
    here.throw_away(&own);
    fs::write(here.places.data.join("sync/log"), "could not store letter to ben.txt").unwrap();
    relay.allow(0);
    assert_eq!(here.remove(&session), Removed::default());
    assert_eq!(here.in_trash(), ["own notes.txt"]);
    fs::remove_dir_all(here.home.path().join(".local/share/Trash")).unwrap();
    here.assert_clean();
    relay.allow(i64::MAX);

    // Somebody else has left a folder here.
    let theirs = here.home.path().join("OpsDesk Drive - other");
    fs::create_dir(&theirs).unwrap();
    fs::write(theirs.join("the last copy.txt"), "theirs").unwrap();
    here.sync(&session);
    assert!(here.has_everything(), "it comes back with the next sign-in");
    remember_folder(&here.places, "theirs", &theirs).unwrap();
    let their_state = state_dir(&here.places, "theirs");
    fs::create_dir_all(&their_state).unwrap();
    fs::write(their_state.join("notes"), "theirs").unwrap();

    // The server has another address by now, under which this computer has never synced.
    let moved = Session::from_secret(session.secret().replace("127.0.0.1", "localhost").as_bytes()).unwrap();
    assert_ne!(account_of(&moved), account_of(&session));
    relay.allow(0);
    let problem = here.remove(&moved).problem.unwrap();
    assert!(problem.contains("Nobody could tell") && here.has_everything(), "{problem}");
    relay.allow(i64::MAX);
    let mut choices = Choices { on_for: Some(account_of(&session)), ..Choices::default() };
    choices.accounts.entry(account_of(&session)).or_default().left_out.insert("1".into());
    choices.accounts.entry("ben@elsewhere".into()).or_default().left_out.insert("2".into());
    choices.store(&here.places).unwrap();
    assert_eq!((here.look(&moved), here.remove(&moved)), (AtRisk::default(), Removed::default()));
    assert!(!here.drive().exists());
    let left = Choices::load(&here.places);
    assert_eq!((left.on_for, left.accounts.into_keys().collect::<Vec<_>>()), (None, vec!["ben@elsewhere".to_string()]));

    // The folder was moved, or its disk is not there.
    here.sync(&session);
    let elsewhere = here.home.path().join("moved");
    fs::rename(here.drive(), &elsewhere).unwrap();
    assert_eq!(here.look(&session), AtRisk::default());
    let problem = here.remove(&session).problem.unwrap();
    assert!(problem.contains("is not there"), "{problem}");
    assert!(elsewhere.join(FILES[2]).exists());
    fs::rename(&elsewhere, here.drive()).unwrap();
    here.sync(&session);
    // Or the person has thrown it away already, which is no reason to complain.
    here.throw_away(&here.drive());
    assert_eq!((here.look(&session), here.remove(&session)), (AtRisk::default(), Removed::default()));
    assert!(here.in_trash().is_empty());
    fs::remove_dir_all(here.home.path().join(".local/share/Trash")).unwrap();
    here.sync(&session);
    assert!(here.has_everything());

    // The server has ended the sign-in, or is gone for good. Then only the person can say that it all goes.
    let drive = session.connect(&here.places).unwrap();
    fs::remove_dir_all(here.places.history()).unwrap();
    drive.sign_out().unwrap();
    assert_eq!(here.look(&session), unsure(Unsure::SignedOut));
    relay.allow(0);
    assert_eq!(here.look(&session), unsure(Unsure::Unreachable));
    assert!(here.has_everything());
    symlink_to(&theirs, &here.drive().join("Work/theirs"));
    assert_eq!(here.remove(&session), Removed::default());
    assert!(!here.drive().exists());
    assert_eq!(fs::read_to_string(theirs.join("the last copy.txt")).unwrap(), "theirs");
    assert_eq!(known_folders(&here.places).into_values().collect::<Vec<_>>(), std::slice::from_ref(&theirs));
    assert!(their_state.join("notes").exists());
    for theirs in [theirs, their_state, here.places.data.join("sync/folders.json"), here.places.config.clone()] {
        fs::remove_dir_all(&theirs).or_else(|_| fs::remove_file(&theirs)).unwrap();
    }
    here.assert_clean();
}

fn symlink_to(what: &Path, at: &Path) {
    std::os::unix::fs::symlink(what, at).unwrap();
}
