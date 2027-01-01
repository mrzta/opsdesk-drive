//! The folder that syncs by itself. That is done by a program of its own, `opsdesk-drive-sync`, which runs
//! without the window. Here is what the app and that program tell each other.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    fs,
    io,
    path::{Path, PathBuf},
};

use drive_ffi::NodeSummary;
use serde::{Deserialize, Serialize};

use crate::{places::Places, session::Session};

/// The folder in the synced one that belongs to that program.
pub const HIDDEN: &str = ".opsdesk-drive";

/// What the person has chosen. Only the app writes it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choices {
    /// The account that is synced, by [`account_of`]. Nobody's until somebody turns it on, and after signing
    /// out.
    pub on_for: Option<String>,
    pub paused: bool,
    /// What each account that was synced here has chosen.
    pub accounts: BTreeMap<String, Account>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Account {
    /// Ids of stored folders that are not on this computer.
    pub left_out: BTreeSet<String>,
}

/// Which account a choice is for.
pub fn account_of(session: &Session) -> String {
    format!("{}@{}", session.username, session.shown_server())
}

impl Choices {
    pub fn load(places: &Places) -> Self {
        let read = fs::read(places.sync_choices()).ok();
        read.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
    }

    /// In one step, as the other program can read it at any time.
    pub fn store(&self, places: &Places) -> io::Result<()> {
        let path = places.sync_choices();
        fs::create_dir_all(&places.config)?;
        let next = path.with_extension("tmp");
        fs::write(&next, serde_json::to_vec_pretty(self)?)?;
        fs::rename(next, path)
    }

    pub fn is_on(&self, session: &Session) -> bool {
        self.on_for.as_ref() == Some(&account_of(session))
    }

    /// Once an account is signed out and its folder is gone.
    pub fn forget_if(&mut self, is_gone: impl Fn(&str) -> bool) {
        if self.on_for.as_deref().is_some_and(&is_gone) {
            (self.on_for, self.paused) = (None, false);
        }
        self.accounts.retain(|account, _| !is_gone(account));
    }

    pub fn left_out(&self, session: &Session) -> BTreeSet<String> {
        self.accounts.get(&account_of(session)).map(|account| account.left_out.clone()).unwrap_or_default()
    }
}

/// What the app can ask the program for, one per connection to [`Places::sync_socket`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Request {
    Status,
    /// The choices or the sign-in have changed.
    Reload,
    /// Now, without waiting for anything that is put off.
    Now,
    /// End, as another version is about to take over.
    Quit,
    /// Go on with the older copy that the server shows.
    AcceptOlder,
    /// About what was deleted in the folder.
    DeleteEverywhere,
    PutBack,
    /// About what was deleted elsewhere.
    RemoveHere,
    KeepHere,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum State {
    #[default]
    Starting,
    /// The keyring, which has the sign-in, is not open yet.
    Locked,
    Busy,
    InSync,
    Paused,
    /// Many deletions wait for an answer.
    Question,
    /// The server shows an older copy than this computer has seen.
    OlderCopy,
    Offline,
    SignedOut,
    Problem,
}

impl State {
    /// Whether nothing goes on until the person has done something.
    pub fn needs_person(self) -> bool {
        matches!(self, Self::Question | Self::OlderCopy | Self::SignedOut | Self::Problem)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub deleted: usize,
    pub total: usize,
    /// On another device, or the server says so.
    pub elsewhere: bool,
}

/// How the program is doing. Never written to a file, as it names the person's files.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
// A program from before an update says less, and has to be understood to be started again.
#[serde(default)]
pub struct Status {
    /// Of the program, which goes on running when the package is updated.
    pub program: String,
    pub state: State,
    /// Why, if that needs saying.
    pub message: String,
    pub folder: Option<PathBuf>,
    pub question: Option<Question>,
    pub to_send: usize,
    pub to_fetch: usize,
    pub bytes_to_fetch: u64,
    /// The latest first.
    pub activity: Vec<String>,
    pub problems: Vec<String>,
    /// What in the folder is not stored, and why.
    pub left_out: Vec<(String, WhyLeftOut)>,
    pub shared: Vec<SharedStatus>,
}

/// How one shared folder is doing, which has a folder of its own beside that of the drive.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedStatus {
    pub id: String,
    pub name: String,
    pub folder: Option<PathBuf>,
    pub state: State,
    pub message: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WhyLeftOut {
    Link,
    Special,
    OtherDisk,
    NoText,
    NotReadable,
    TooDeep,
}

impl WhyLeftOut {
    pub fn words(self) -> &'static str {
        match self {
            Self::Link => "A link to somewhere else",
            Self::Special => "Not a file or folder",
            Self::OtherDisk => "On another disk",
            Self::NoText => "Its name has signs that are no text",
            Self::NotReadable => "This computer does not let you read it",
            Self::TooDeep => "In too many folders inside each other",
        }
    }
}

/// What the program finds out before syncing is turned on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Check {
    pub folder: PathBuf,
    /// Bytes to download, without what is there already.
    pub needed: u64,
    pub free: u64,
    /// Files are in the folder already, and will be stored too.
    pub has_files: bool,
    /// Why it is not possible at all.
    pub problem: Option<String>,
}

impl Check {
    pub fn fits(&self) -> bool {
        self.needed <= self.free
    }
}

#[cfg(unix)]
pub mod talk {
    //! Over a socket that only this person can open.

    use std::{
        io::{self, Read, Write},
        net::Shutdown,
        os::unix::net::UnixStream,
        time::Duration,
    };

    use super::{Places, Request, Status};

    const PATIENCE: Duration = Duration::from_secs(5);

    /// An error means that the program does not run.
    pub fn ask(places: &Places, request: Request) -> io::Result<Status> {
        let mut stream = UnixStream::connect(places.sync_socket())?;
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        stream.write_all(&serde_json::to_vec(&request)?)?;
        stream.shutdown(Shutdown::Write)?;
        let mut answer = Vec::new();
        stream.read_to_end(&mut answer)?;
        Ok(serde_json::from_slice(&answer)?)
    }

    /// The other end of [`ask`]: reads one request and answers with what `reply` says.
    pub fn answer(mut stream: UnixStream, reply: impl FnOnce(Request) -> Status) -> io::Result<()> {
        stream.set_read_timeout(Some(PATIENCE))?;
        stream.set_write_timeout(Some(PATIENCE))?;
        let mut request = Vec::new();
        Read::by_ref(&mut stream).take(1000).read_to_end(&mut request)?;
        let status = reply(serde_json::from_slice(&request)?);
        stream.write_all(&serde_json::to_vec(&status)?)
    }
}

/// So that the windows can be worked on under Windows, where there is no such program.
#[cfg(not(unix))]
pub mod talk {
    use std::io;

    use super::{Places, Request, Status};

    pub fn ask(_: &Places, _: Request) -> io::Result<Status> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// A stored folder that can be left out, with what is in it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Branch {
    pub id: String,
    pub name: String,
    /// Of all files in it, at any depth.
    pub bytes: u64,
    pub inside: Vec<Branch>,
}

/// All stored folders, sorted by name, and the bytes of the files that are in none.
pub fn branches(nodes: &[NodeSummary]) -> (Vec<Branch>, u64) {
    let mut children: HashMap<Option<&str>, Vec<&NodeSummary>> = HashMap::new();
    for node in nodes {
        children.entry(node.parent_id.as_deref()).or_default().push(node);
    }
    fn below<'n>(
        above: Option<&'n str>,
        children: &mut HashMap<Option<&'n str>, Vec<&'n NodeSummary>>,
    ) -> (Vec<Branch>, u64) {
        // Taken out, so that two folders inside each other come to an end.
        let mut bytes = 0;
        let mut folders = Vec::new();
        for node in children.remove(&above).unwrap_or_default() {
            if node.is_dir {
                let (inside, inside_bytes) = below(Some(&node.node_id), children);
                bytes += inside_bytes;
                folders.push(Branch { id: node.node_id.clone(), name: node.name.clone(), bytes: inside_bytes, inside });
            } else {
                bytes += node.size_bytes;
            }
        }
        folders.sort_by_key(|folder| (folder.name.to_lowercase(), folder.id.clone()));
        (folders, bytes)
    }
    let (folders, all) = below(None, &mut children);
    let loose = all - folders.iter().map(|folder| folder.bytes).sum::<u64>();
    (folders, loose)
}

/// How many bytes are chosen, if the folders in `left_out` are not.
pub fn chosen_bytes(folders: &[Branch], loose: u64, left_out: &BTreeSet<String>) -> u64 {
    fn dropped(folders: &[Branch], left_out: &BTreeSet<String>) -> u64 {
        folders
            .iter()
            .map(|folder| if left_out.contains(&folder.id) { folder.bytes } else { dropped(&folder.inside, left_out) })
            .sum()
    }
    loose + folders.iter().map(|folder| folder.bytes).sum::<u64>() - dropped(folders, left_out)
}

/// The state in a few words, for the main window.
pub fn summary(status: &Status) -> String {
    let files = |count: usize| if count == 1 { "1 file".to_string() } else { format!("{count} files") };
    match status.state {
        State::Starting => "Getting ready".into(),
        State::Locked => "Waiting for your keyring".into(),
        State::Busy if status.to_fetch > 0 => format!("Downloading {}", files(status.to_fetch)),
        State::Busy if status.to_send > 0 => format!("Uploading {}", files(status.to_send)),
        State::Busy => "Syncing".into(),
        State::InSync if status.shared.iter().any(|one| one.state == State::Problem) => "Needs your attention".into(),
        State::InSync if status.shared.iter().any(|one| one.state == State::Busy) => "Syncing".into(),
        State::InSync => "In sync".into(),
        State::Paused => "Paused".into(),
        State::Question => "Waiting for your answer".into(),
        State::OlderCopy => "Older copy on the server".into(),
        State::Offline => "Cannot reach the server".into(),
        State::SignedOut => "Signed out".into(),
        State::Problem => "Needs your attention".into(),
    }
}

/// Where the program keeps what it knows about one vault.
pub fn state_dir(places: &Places, vault: &str) -> PathBuf {
    // Nothing but letters and digits, whatever the vault says.
    let name: String = vault.chars().filter(char::is_ascii_alphanumeric).collect();
    places.data.join("sync").join(name)
}

/// The folder of each vault that has had one here.
pub fn known_folders(places: &Places) -> BTreeMap<String, PathBuf> {
    let read = fs::read(folders_file(places)).ok();
    read.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

pub fn remember_folder(places: &Places, vault: &str, folder: &Path) -> io::Result<()> {
    let mut known = known_folders(places);
    if known.insert(vault.to_string(), folder.to_path_buf()).as_deref() == Some(folder) {
        return Ok(());
    }
    store_folders(places, &known)
}

/// Where a shared folder is, or was, on this computer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPlace {
    pub path: PathBuf,
    pub id: String,
    /// The vault of the drive of whoever is in it here.
    pub owner: String,
    /// It is not synced here any more. Something from it can still be in the trash, or was never sent.
    #[serde(default)]
    pub gone: bool,
    /// The server was put back from a backup, which may not know this folder. Until it lists it again.
    #[serde(default)]
    pub went_back: bool,
}

/// By the fingerprint of each shared folder.
pub fn shared_places(places: &Places) -> BTreeMap<String, SharedPlace> {
    let read = fs::read(shared_file(places)).ok();
    read.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
}

pub fn set_shared_place(places: &Places, vault: &str, place: SharedPlace) -> io::Result<()> {
    let mut known = shared_places(places);
    if known.get(vault) != Some(&place) {
        known.insert(vault.to_string(), place);
        store_json(&shared_file(places), &known)?;
    }
    Ok(())
}

pub fn forget_shared_place(places: &Places, vault: &str) -> io::Result<()> {
    let mut known = shared_places(places);
    if known.remove(vault).is_none() {
        return Ok(());
    }
    if known.is_empty() { fs::remove_file(shared_file(places)) } else { store_json(&shared_file(places), &known) }
}

fn shared_file(places: &Places) -> PathBuf {
    places.data.join("sync").join("shared-folders.json")
}

/// Once the folder is gone, after signing out.
pub fn forget_folder(places: &Places, vault: &str) -> io::Result<()> {
    let mut known = known_folders(places);
    if known.remove(vault).is_none() {
        return Ok(());
    }
    if known.is_empty() { fs::remove_file(folders_file(places)) } else { store_folders(places, &known) }
}

fn store_folders(places: &Places, known: &BTreeMap<String, PathBuf>) -> io::Result<()> {
    store_json(&folders_file(places), known)
}

fn store_json(path: &Path, what: &impl Serialize) -> io::Result<()> {
    path.parent().map_or(Ok(()), fs::create_dir_all)?;
    let next = path.with_extension("tmp");
    fs::write(&next, serde_json::to_vec_pretty(what)?)?;
    fs::rename(next, path)
}

fn folders_file(places: &Places) -> PathBuf {
    places.data.join("sync").join("folders.json")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::library::tests::node;

    fn places(dir: &Path) -> Places {
        let of = |name: &str| dir.join(name);
        Places { config: of("config"), data: of("data"), cache: of("cache"), runtime: of("run"), home: of("home") }
    }

    #[test]
    fn it_is_off_until_somebody_turns_it_on() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        assert_eq!(Choices::load(&places).on_for, None);
        let account = Account { left_out: ["a".to_string()].into() };
        let anna = "anna@host".to_string();
        let choices = Choices { on_for: Some(anna.clone()), paused: true, accounts: [(anna, account)].into() };
        choices.store(&places).unwrap();
        assert_eq!(Choices::load(&places), choices);
        fs::write(places.sync_choices(), "{").unwrap();
        assert_eq!(Choices::load(&places).on_for, None);
    }

    #[test]
    fn folders_come_with_the_size_of_all_that_is_in_them() {
        let mut nodes = vec![
            node("b", None, "Photos", true),
            node("c", Some("b"), "2026", true),
            node("a", None, "letters", true),
            node("1", Some("c"), "sun.jpg", false),
            node("2", Some("b"), "list.txt", false),
            node("3", None, "loose.txt", false),
        ];
        for (node, bytes) in nodes.iter_mut().skip(3).zip([100, 20, 3]) {
            node.size_bytes = bytes;
        }
        let (folders, loose) = branches(&nodes);
        let shown: Vec<_> = folders.iter().map(|folder| (&*folder.name, folder.bytes)).collect();
        assert_eq!((shown, loose), (vec![("letters", 0), ("Photos", 120)], 3));
        assert_eq!(folders[1].inside[0].bytes, 100);
        let chosen = |left_out: &[&str]| {
            chosen_bytes(&folders, loose, &left_out.iter().map(ToString::to_string).collect())
        };
        assert_eq!((chosen(&[]), chosen(&["c"]), chosen(&["b"]), chosen(&["b", "c"])), (123, 23, 3, 3));

        // Two folders in each other lead nowhere.
        let round = [node("x", Some("y"), "x", true), node("y", Some("x"), "y", true)];
        assert_eq!(branches(&round), (vec![], 0));
    }

    #[test]
    fn each_vault_keeps_its_folder() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        remember_folder(&places, "one", Path::new("/home/anna/OpsDesk Drive")).unwrap();
        remember_folder(&places, "two", Path::new("/home/anna/Other")).unwrap();
        assert_eq!(known_folders(&places)["one"], Path::new("/home/anna/OpsDesk Drive"));
        assert_eq!(known_folders(&places).len(), 2);
        assert_eq!(state_dir(&places, "../../x1"), places.data.join("sync/x1"));
    }

    #[cfg(unix)]
    #[test]
    fn the_app_and_the_program_understand_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let places = places(dir.path());
        assert!(talk::ask(&places, Request::Status).is_err());
        fs::create_dir_all(places.sync_socket().parent().unwrap()).unwrap();
        let listener = std::os::unix::net::UnixListener::bind(places.sync_socket()).unwrap();
        // What version 1.3.0 says, which goes on running when the package is updated.
        let before = r#"{"program":"1.3.0","state":"InSync","message":"","folder":null,"question":null,"to_send":0,
            "to_fetch":0,"bytes_to_fetch":0,"activity":[],"problems":[],"left_out":[]}"#;
        assert_eq!(serde_json::from_str::<Status>(before).unwrap().program, "1.3.0");

        let status = Status { state: State::Busy, to_fetch: 2, ..Status::default() };
        let told = status.clone();
        let program = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut asked = None;
            talk::answer(stream, |request| {
                asked = Some(request);
                told
            })
            .unwrap();
            asked
        });
        assert_eq!(talk::ask(&places, Request::KeepHere).unwrap(), status);
        assert_eq!(program.join().unwrap(), Some(Request::KeepHere));
        assert_eq!(summary(&status), "Downloading 2 files");
    }
}
