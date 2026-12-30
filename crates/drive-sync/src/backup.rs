//! Backs up folders of this PC to `Computers/<PC name>/<folder name>` in the vault.
//!
//! One way only: nothing here writes to the folders. A record on this device says what was stored
//! from which file. Only a file that differs from its record is looked at again, so changes made in
//! the drive are left alone until the original next changes.
//!
//! Rules that protect data:
//! - A stored copy is moved to the trash only if its original is certainly gone: its folder could
//!   be read, and the file is still missing when asked for by name.
//! - If many files vanish at once, the user is asked first.
//! - A copy that was edited, renamed or moved in the drive belongs to the user and is never removed.

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    ffi::OsString,
    fs,
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use anyhow::{bail, Context, Result};
use drive_core::{Marks, CHUNK_SIZE};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    engine::{in_use, Stamp},
    names::{fold, free_name, is_ignored},
    transfer::{map_parallel, window},
    vault::{ChangedDuringUpload, Conflict, Existence, Node, Unfinished, Vault},
};

/// The top folder in the vault that holds one folder for each PC.
const COMPUTERS: &str = "Computers";
/// Look at both sides afresh after this long, as a first backup can take days.
const ROUND: Duration = Duration::from_secs(2 * 60);
const SAVE_EVERY: Duration = Duration::from_secs(5);
/// Ask before removing at least this many files, if they are more than half of the folder.
const MANY: usize = 5;
/// Give up for now after this many files in a row could not be stored.
const MAX_FAILURES: usize = 10;

/// What a backup needs from the operating system. It only ever reads.
pub trait Disk: Sync {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>>;
    /// Size and time of a file. Also works for a folder, to see if it is there.
    fn stamp(&self, path: &Path) -> io::Result<Stamp>;
    /// Must not keep other programs from using the file.
    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>>;
}

pub struct Entry {
    pub name: OsString,
    pub kind: EntryKind,
}

pub enum EntryKind {
    Folder,
    File(Stamp),
    /// Its contents are not on this device, and reading it would download them.
    OnlineOnly(Stamp),
    /// A link, a junction or something else that is not followed.
    Other,
}

/// Folders that every Windows user has, which the app always lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Desktop,
    Documents,
    Pictures,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Documents => "Documents",
            Self::Pictures => "Pictures",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum Answer {
    /// Move the copies of up to this many missing files to the trash.
    Remove(usize),
    Keep,
}

/// A folder the user chose. Stays listed when turned off.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Folder {
    /// Names its part of the [`Record`].
    key: Uuid,
    kind: Option<Kind>,
    path: PathBuf,
    on: bool,
    /// Turned on since the last run. What went missing while it was off is not a deletion.
    fresh: bool,
    /// The folder in the vault that holds the copies.
    node: Option<Uuid>,
    /// The user was asked about missing files, and what they said.
    asked: bool,
    answer: Option<Answer>,
}

impl Folder {
    fn name(&self) -> String {
        if let Some(kind) = self.kind {
            return kind.name().to_string();
        }
        match self.path.file_name() {
            Some(name) => name.to_string_lossy().into_owned(),
            // The top of a disk, such as `D:\`.
            None => {
                let letter = self.path.to_string_lossy();
                format!("Disk {}", letter.trim_matches([':', '\\', '/', '?', '.']))
            }
        }
    }
}

/// What the user chose, for one account on this PC.
#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Settings {
    /// Identifies this PC: the random id of its folder in the vault. Names can be the same.
    pc: Option<Uuid>,
    folders: Vec<Folder>,
}

impl Settings {
    /// Fails if they exist but cannot be read, so that they are not replaced by empty ones.
    pub fn load(file: &Path) -> Result<Self> {
        match fs::read(file) {
            Err(err) if err.kind() == ErrorKind::NotFound => Ok(Self::default()),
            bytes => serde_json::from_slice(&bytes?).context("the backup settings are damaged"),
        }
    }

    pub fn save(&self, file: &Path) -> Result<()> {
        write_atomically(file, self)
    }

    /// Folders that are being backed up.
    pub fn active(&self) -> impl Iterator<Item = &Path> {
        self.folders.iter().filter(|f| f.on).map(|f| f.path.as_path())
    }

    /// Start backing up a folder. `known` are this user's own folders and `private` ones that must
    /// never be backed up, such as the drive itself. An error is meant for the user.
    pub fn turn_on(
        &mut self,
        path: &Path,
        known: &[(Kind, PathBuf)],
        private: &[PathBuf],
    ) -> Result<(), String> {
        if path.to_str().is_none() || !path.is_absolute() {
            return Err("This folder cannot be backed up.".into());
        }
        if !path.is_dir() {
            return Err("This folder cannot be found.".into());
        }
        if private.iter().any(|other| overlap(path, other)) {
            return Err("OpsDesk Drive's own folder, or a folder with it inside, \
                        cannot be backed up."
                .into());
        }
        let same = |a: &Path, b: &Path| resolved(a) == resolved(b);
        let index = self.folders.iter().position(|f| same(&f.path, path));
        let others = self.folders.iter().enumerate();
        let clash = others
            .filter(|(i, f)| f.on && Some(*i) != index)
            .find(|(_, f)| overlap(path, &f.path));
        if let Some((_, other)) = clash {
            return Err(format!(
                "This folder and {} overlap, and {} is already backed up.",
                other.name(),
                other.name()
            ));
        }
        let folder = match index {
            Some(index) => &mut self.folders[index],
            None => {
                self.folders.push(Folder {
                    key: Uuid::new_v4(),
                    kind: known.iter().find(|(_, k)| same(k, path)).map(|(kind, _)| *kind),
                    path: path.to_path_buf(),
                    on: false,
                    fresh: true,
                    node: None,
                    asked: false,
                    answer: None,
                });
                self.folders.last_mut().expect("just added")
            }
        };
        if !folder.on {
            (folder.on, folder.fresh) = (true, true);
            (folder.asked, folder.answer) = (false, None);
        }
        Ok(())
    }

    /// Stop backing up a folder. What is stored stays.
    pub fn turn_off(&mut self, path: &Path) {
        for folder in self.folders.iter_mut().filter(|f| f.path == path) {
            folder.on = false;
        }
    }

    /// The user's answer to whether copies of missing files should go to the trash. `shown` is how
    /// many files the user was told about: if more are missing by now, they are asked again.
    pub fn answer(&mut self, path: &Path, remove: bool, shown: usize) {
        for folder in self.folders.iter_mut().filter(|f| f.path == path && f.asked) {
            folder.answer = Some(if remove { Answer::Remove(shown) } else { Answer::Keep });
        }
    }

    /// Compare all folders with the drive again, instead of trusting what was noted about them.
    pub fn look_afresh(&mut self) {
        self.folders.iter_mut().for_each(|folder| folder.fresh = true);
    }

    /// Windows can move folders such as Documents elsewhere, for example into OneDrive.
    pub fn follow(&mut self, known: &[(Kind, PathBuf)]) {
        for folder in &mut self.folders {
            let now = known.iter().find(|(kind, _)| Some(*kind) == folder.kind);
            if let Some((_, path)) = now
                && *path != folder.path
            {
                folder.path = path.clone();
                folder.fresh = true;
            }
        }
    }
}

/// Whether one folder is, or contains, the other.
fn overlap(a: &Path, b: &Path) -> bool {
    let (a, b) = (resolved(a), resolved(b));
    a.iter().zip(&b).all(|(a, b)| a == b)
}

/// The parts of a path with links resolved, comparable as Windows does it.
fn resolved(path: &Path) -> Vec<String> {
    let full = fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    let text = full.to_string_lossy().replace(r"\\?\UNC\", r"\\").replace(r"\\?\", "");
    let parts = text.split(['/', '\\']).filter(|part| !part.is_empty());
    parts.map(fold).collect()
}

/// What was stored, by path inside the folder with `/` between names.
#[derive(Debug, Default, Serialize, Deserialize)]
struct FolderRecord {
    dirs: BTreeMap<String, Uuid>,
    files: BTreeMap<String, FileRecord>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
struct FileRecord {
    id: Uuid,
    /// The version that holds what this PC stored.
    version: u64,
    size: u64,
    modified: u64,
}

impl FileRecord {
    fn new(node: &Node, stamp: Stamp) -> Self {
        Self {
            id: node.id,
            version: node.content_version(),
            size: stamp.size,
            modified: stamp.modified,
        }
    }

    fn stamp(&self) -> Stamp {
        Stamp {
            size: self.size,
            writes: 0,
            modified: self.modified,
        }
    }
}

type Record = HashMap<Uuid, FolderRecord>;

/// A large file that is partly sent.
#[derive(Serialize, Deserialize)]
struct Partly {
    folder: Uuid,
    path: String,
    size: u64,
    modified: u64,
    upload: Unfinished,
}

/// Where the state of one account's backup is kept.
pub struct Files {
    pub settings: PathBuf,
    record: PathBuf,
    partly: PathBuf,
}

impl Files {
    pub fn new(data_dir: &Path, fingerprint: &str) -> Self {
        let file = |name: &str| data_dir.join(format!("{name}-{fingerprint}.json"));
        Self {
            settings: file("backup"),
            record: file("backup-record"),
            partly: file("backup-upload"),
        }
    }
}

fn read_json<T: DeserializeOwned>(file: &Path) -> Option<T> {
    serde_json::from_slice(&fs::read(file).ok()?).ok()
}

/// Replace a file in one step, surviving a power cut.
fn write_atomically(path: &Path, value: &impl Serialize) -> Result<()> {
    let tmp = path.with_extension("new");
    let mut file = fs::File::create(&tmp)?;
    file.write_all(&serde_json::to_vec(value)?)?;
    file.sync_all()?;
    drop(file);
    Ok(fs::rename(tmp, path)?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    Off,
    Waiting,
    UpToDate,
    Problem,
    /// Many files are missing, and the user has to say what to do.
    Question,
}

/// How one folder is doing, for the app.
#[derive(Debug, Clone, Serialize)]
pub struct FolderStatus {
    #[serde(skip)]
    key: Option<Uuid>,
    pub path: String,
    pub name: String,
    /// `None` for folders the user added.
    pub kind: Option<Kind>,
    pub on: bool,
    pub state: State,
    pub message: String,
    /// Files that are missing, if the user has to be asked about them.
    pub missing: usize,
}

/// What happened in a run, as it happens.
pub enum Progress {
    /// Files still waiting to be stored.
    Left(usize),
    /// For the activity list.
    Did(String),
    /// For the log only.
    Trouble(String),
}

#[derive(Default)]
pub struct Report {
    folders: HashMap<Uuid, (State, String, usize)>,
    /// Something was left for the next run.
    pub again: bool,
    /// There is more to do that need not wait.
    pub unfinished: bool,
}

/// Every folder the app should list. Without a report, those that are on are shown as waiting.
pub fn status(
    settings: &Settings,
    known: &[(Kind, PathBuf)],
    report: Option<&Report>,
) -> Vec<FolderStatus> {
    let row = |folder: &Folder| {
        let waiting = (State::Waiting, "Waiting to be checked".to_string(), 0);
        let (state, message, missing) = match report.and_then(|r| r.folders.get(&folder.key)) {
            _ if !folder.on => (State::Off, "Off".to_string(), 0),
            Some(found) => found.clone(),
            None => waiting,
        };
        FolderStatus {
            key: Some(folder.key),
            path: folder.path.to_string_lossy().into_owned(),
            name: folder.name(),
            kind: folder.kind,
            on: folder.on,
            state,
            message,
            missing,
        }
    };
    let mut rows = Vec::new();
    for (kind, path) in known {
        let chosen = settings.folders.iter().find(|f| f.kind == Some(*kind));
        rows.push(chosen.map_or_else(
            || FolderStatus {
                key: None,
                path: path.to_string_lossy().into_owned(),
                name: kind.name().to_string(),
                kind: Some(*kind),
                on: false,
                state: State::Off,
                message: "Off".to_string(),
                missing: 0,
            },
            row,
        ));
    }
    let listed: Vec<Option<Uuid>> = rows.iter().map(|row| row.key).collect();
    let rest = settings.folders.iter().filter(|f| !listed.contains(&Some(f.key)));
    rows.extend(rest.map(row));
    rows
}

/// The user paused or is quitting.
#[derive(Debug)]
struct Stopped;

impl std::fmt::Display for Stopped {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("stopped")
    }
}

impl std::error::Error for Stopped {}

pub struct Backup<'a, D> {
    pub vault: &'a Vault,
    pub disk: &'a D,
    pub pc_name: &'a str,
    pub files: &'a Files,
    /// Folders that must never be backed up, such as the drive itself.
    pub private: &'a [PathBuf],
    /// Asked often. A run ends soon after this says yes.
    pub stop: &'a (dyn Fn() -> bool + Sync),
    pub progress: &'a dyn Fn(Progress),
}

/// What was found in a folder on this PC.
#[derive(Default)]
struct Scan {
    dirs: BTreeSet<String>,
    files: BTreeMap<String, Stamp>,
    online_only: BTreeMap<String, Stamp>,
    /// Links, and folders that could not be read. There is no telling what is inside.
    unknown: HashSet<String>,
    unreadable: usize,
}

impl Scan {
    /// False only if there is certainly no such file.
    fn may_have_file(&self, path: &str) -> bool {
        self.files.contains_key(path) || self.online_only.contains_key(path) || self.is_unknown(path)
    }

    /// False only if there is certainly no such folder.
    fn may_have_dir(&self, path: &str) -> bool {
        self.dirs.contains(path) || self.is_unknown(path)
    }

    fn is_unknown(&self, path: &str) -> bool {
        ancestors(path).any(|dir| self.unknown.contains(dir))
    }

    /// Every file, also those that cannot be uploaded.
    fn all_files(&self) -> BTreeMap<String, Stamp> {
        let all = self.files.iter().chain(&self.online_only);
        all.map(|(path, stamp)| (path.clone(), *stamp)).collect()
    }
}

/// `path` and the folders it is in, except the top one.
fn ancestors(path: &str) -> impl Iterator<Item = &str> {
    std::iter::successors(Some(path), |path| path.rsplit_once('/').map(|(dir, _)| dir))
}

/// The folder and the name. The folder is empty at the top.
fn split(path: &str) -> (&str, &str) {
    path.rsplit_once('/').unwrap_or(("", path))
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// Everything under `dir` in a map sorted by path.
fn below<'a, T>(map: &'a BTreeMap<String, T>, dir: &str) -> impl Iterator<Item = (&'a String, &'a T)> {
    let prefix = format!("{dir}/");
    map.range(prefix.clone()..)
        .take_while(move |(path, _)| path.starts_with(&prefix))
}

/// The vault as last listed, plus what was changed here since.
struct Remote {
    nodes: HashMap<Uuid, Node>,
    children: HashMap<Option<Uuid>, HashSet<Uuid>>,
}

impl Remote {
    fn new(nodes: HashMap<Uuid, Node>) -> Self {
        let mut children: HashMap<_, HashSet<Uuid>> = HashMap::new();
        for node in nodes.values() {
            children.entry(node.parent).or_default().insert(node.id);
        }
        Self { nodes, children }
    }

    fn insert(&mut self, node: Node) {
        self.remove(node.id);
        self.children.entry(node.parent).or_default().insert(node.id);
        self.nodes.insert(node.id, node);
    }

    fn remove(&mut self, id: Uuid) {
        if let Some(node) = self.nodes.remove(&id)
            && let Some(siblings) = self.children.get_mut(&node.parent)
        {
            siblings.remove(&id);
        }
    }

    fn inside(&self, dir: Option<Uuid>) -> impl Iterator<Item = &Node> {
        let ids = self.children.get(&dir).into_iter().flatten();
        ids.filter_map(|id| self.nodes.get(id))
    }

    /// The item with this id, if it is where the backup put it.
    fn in_place(&self, id: Uuid, dir: Uuid, name: &str) -> Option<&Node> {
        self.nodes
            .get(&id)
            .filter(|node| node.parent == Some(dir) && node.name == name)
    }
}

struct Run<'a, D> {
    backup: &'a Backup<'a, D>,
    settings: &'a mut Settings,
    record: Record,
    remote: Remote,
    /// Ids that the current folder's record already refers to.
    claimed: HashSet<Uuid>,
    report: Report,
    until: Instant,
    saved: Instant,
    left: usize,
    failures: usize,
    /// Files of the current folder that are in use or being written, and that failed.
    busy: usize,
    failed: Vec<String>,
}

/// A file to be stored, and where.
struct Job {
    path: String,
    local: PathBuf,
    stamp: Stamp,
    id: Uuid,
    version: u64,
    parent: Uuid,
    name: String,
    marks: Marks,
}

/// Stops reading when the user pauses, also in the middle of a large file.
struct Watched<'a> {
    contents: Box<dyn Read>,
    stop: &'a (dyn Fn() -> bool + Sync),
}

impl Read for Watched<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if (self.stop)() {
            return Err(io::Error::other(Stopped));
        }
        self.contents.read(buf)
    }
}

impl<D: Disk> Backup<'_, D> {
    /// Store what changed in all folders that are on. Fails if the vault cannot be reached.
    pub fn run(&self, settings: &mut Settings) -> Result<Report> {
        let mut record: Record = read_json(&self.files.record).unwrap_or_default();
        let mut report = Report::default();
        let mut found = Vec::new();
        let mut left = 0;
        for folder in settings.folders.iter().filter(|f| f.on) {
            if (self.stop)() {
                report.again = true;
                return Ok(report);
            }
            let scan = if self.private.iter().any(|other| overlap(&folder.path, other)) {
                Err("OpsDesk Drive's own folder cannot be backed up.")
            } else {
                self.scan(&folder.path).map_err(|err| {
                    if !(self.stop)() {
                        let line = format!("{}: {err}", folder.path.display());
                        (self.progress)(Progress::Trouble(line));
                    }
                    if err.kind() == ErrorKind::NotFound {
                        "This folder cannot be found. Its copies in the drive are kept."
                    } else {
                        "This folder cannot be read. Its copies in the drive are kept."
                    }
                })
            };
            let scan = match scan {
                Ok(scan) => scan,
                // Paused while looking, which says nothing about the folder.
                Err(_) if (self.stop)() => {
                    report.again = true;
                    return Ok(report);
                }
                Err(message) => {
                    let row = (State::Problem, message.to_string(), 0);
                    report.folders.insert(folder.key, row);
                    continue;
                }
            };
            let known = record.entry(folder.key).or_default();
            let waiting = self.waiting(folder, known, &scan).count();
            left += waiting;
            let settled = waiting == 0
                && !folder.fresh
                && !folder.asked
                && scan.dirs.iter().all(|dir| known.dirs.contains_key(dir))
                && known.dirs.keys().all(|path| scan.may_have_dir(path))
                && known.files.keys().all(|path| scan.may_have_file(path));
            if settled {
                report.folders.insert(folder.key, summary(&scan, 0, &[]));
            } else {
                found.push((folder.key, scan));
            }
        }
        (self.progress)(Progress::Left(left));
        // The usual case, which costs the server nothing.
        if found.is_empty() {
            return Ok(report);
        }

        let mut run = Run {
            backup: self,
            settings,
            record,
            remote: Remote::new(self.vault.list()?.0),
            claimed: HashSet::new(),
            report,
            until: Instant::now() + ROUND,
            saved: Instant::now(),
            left,
            failures: 0,
            busy: 0,
            failed: Vec::new(),
        };
        let mut result = Ok(());
        for (key, scan) in &found {
            result = run.back_up(*key, scan);
            if result.is_err() {
                break;
            }
        }
        // Also after a failure: what was stored must not be stored again.
        run.save()?;
        run.settings.save(&self.files.settings)?;
        match result {
            Err(err) if !(self.stop)() => Err(err),
            Err(_) => {
                run.report.again = true;
                Ok(run.report)
            }
            Ok(()) => Ok(run.report),
        }
    }

    fn scan(&self, root: &Path) -> io::Result<Scan> {
        let mut scan = Scan::default();
        let mut queue = vec![(String::new(), self.disk.list(root)?)];
        while let Some((dir, entries)) = queue.pop() {
            for entry in entries {
                // Names that are not valid text cannot be stored.
                let Some(name) = entry.name.to_str() else {
                    scan.unreadable += 1;
                    continue;
                };
                if is_ignored(name) {
                    continue;
                }
                let path = join(&dir, name);
                match entry.kind {
                    EntryKind::File(stamp) => drop(scan.files.insert(path, stamp)),
                    EntryKind::OnlineOnly(stamp) => drop(scan.online_only.insert(path, stamp)),
                    EntryKind::Other => drop(scan.unknown.insert(path)),
                    EntryKind::Folder => {
                        if (self.stop)() {
                            return Err(io::Error::other(Stopped));
                        }
                        match self.disk.list(&local(root, &path)) {
                            Ok(entries) => {
                                queue.push((path.clone(), entries));
                                scan.dirs.insert(path);
                            }
                            Err(_) => {
                                scan.unknown.insert(path);
                                scan.unreadable += 1;
                            }
                        }
                    }
                }
            }
        }
        Ok(scan)
    }

    /// Files that differ from what is on record.
    fn waiting<'s>(
        &'s self,
        folder: &'s Folder,
        record: &'s FolderRecord,
        scan: &'s Scan,
    ) -> impl Iterator<Item = &'s String> {
        let changed = |path: &&String, stamp: &Stamp| {
            let Some(old) = record.files.get(*path).map(FileRecord::stamp) else {
                return true;
            };
            // Windows can list outdated details, so ask for this file's own before believing it.
            old != *stamp
                && self
                    .disk
                    .stamp(&local(&folder.path, path))
                    .map_or(true, |now| now != old)
        };
        scan.files
            .iter()
            .filter(move |(path, stamp)| changed(path, stamp))
            .map(|(path, _)| path)
    }

    fn has_contents(&self, local: &Path, node: &Node) -> io::Result<bool> {
        let mut contents = Watched {
            contents: self.disk.open(local)?,
            stop: self.stop,
        };
        let mut hasher = blake3::Hasher::new();
        io::copy(&mut contents, &mut hasher)?;
        Ok(Some(hasher.finalize().to_hex().as_str()) == node.blake3_hash())
    }
}

impl FolderRecord {
    fn move_dir(&mut self, old: &str, new: &str) {
        fn rename<T: Copy>(map: &mut BTreeMap<String, T>, old: &str, new: &str) {
            let inside: Vec<_> = below(map, old).map(|(path, item)| (path.clone(), *item)).collect();
            for (path, item) in inside {
                map.remove(&path);
                map.insert(format!("{new}{}", &path[old.len()..]), item);
            }
        }
        rename(&mut self.dirs, old, new);
        rename(&mut self.files, old, new);
        if let Some(id) = self.dirs.remove(old) {
            self.dirs.insert(new.to_string(), id);
        }
    }
}

/// Uploads one file. Apart from [`Run`], so that several can go at once.
fn send(
    vault: &Vault,
    disk: &impl Disk,
    stop: &(dyn Fn() -> bool + Sync),
    job: &Job,
    upload: Unfinished,
    sent: impl FnMut(&Unfinished),
) -> Result<Node> {
    let contents = Watched {
        contents: disk.open(&job.local)?,
        stop,
    };
    let unchanged = || disk.stamp(&job.local).is_ok_and(|now| now == job.stamp);
    let parent = Some(job.parent);
    vault.finish_file(upload, parent, &job.name, job.marks.clone(), contents, unchanged, sent)
}

/// Where a recorded path is on disk.
fn local(root: &Path, path: &str) -> PathBuf {
    let parts = path.split('/').filter(|part| !part.is_empty());
    parts.fold(root.to_path_buf(), |full, part| full.join(part))
}

fn count(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("1 {one}")
    } else {
        format!("{n} {many}")
    }
}

fn summary(scan: &Scan, busy: usize, failed: &[String]) -> (State, String, usize) {
    let mut lines = Vec::new();
    if let Some(first) = failed.first() {
        let name = split(first).1;
        lines.push(match failed.len() {
            1 => format!("Could not back up {name}. It will be tried again."),
            n => format!("Could not back up {name} and {} more. They will be tried again.", n - 1),
        });
    }
    if scan.unreadable > 0 {
        let what = count(scan.unreadable, "item in it", "items in it");
        lines.push(format!("{what} cannot be read."));
    }
    let state = if lines.is_empty() { State::UpToDate } else { State::Problem };
    if busy > 0 {
        let what = count(busy, "file is", "files are");
        lines.push(format!("{what} in use and will be backed up later."));
    }
    if !scan.online_only.is_empty() {
        let what = count(scan.online_only.len(), "file is", "files are");
        lines.push(format!(
            "{what} online-only (for example in OneDrive) and not backed up."
        ));
    }
    if lines.is_empty() {
        lines.push("Up to date".to_string());
    }
    (state, lines.join(" "), 0)
}

impl<D: Disk> Run<'_, D> {
    fn back_up(&mut self, key: Uuid, scan: &Scan) -> Result<()> {
        (self.busy, self.failed) = (0, Vec::new());
        let index = self.settings.folders.iter().position(|f| f.key == key);
        let index = index.expect("only listed folders are scanned");
        if self.settings.folders[index].fresh {
            self.start_afresh(index, scan)?;
        }
        let record = &self.record[&key];
        self.claimed = record.dirs.values().copied().collect();
        self.claimed.extend(record.files.values().map(|file| file.id));

        // One that was deleted in the drive is not put back until a file in it changes.
        if self.settings.folders[index].node.is_none() {
            self.root_node(index)?;
        }
        self.follow_case(index, scan)?;
        self.move_folders(index, scan)?;
        self.move_files(index, scan)?;
        // Before storing new files, which would make the missing ones seem fewer.
        let question = self.remove_missing(index, scan)?;
        for dir in &scan.dirs {
            self.check_stop()?;
            if !self.record[&key].dirs.contains_key(dir)
                && let Err(err) = self.dir_node(index, dir)
            {
                self.trouble(dir, err)?;
            }
        }
        self.store_files(index, scan)?;
        let row = question.unwrap_or_else(|| match self.report.unfinished {
            true => (State::Waiting, "Backing up".to_string(), 0),
            false => summary(scan, self.busy, &self.failed),
        });
        self.report.again |= self.busy > 0 || !self.failed.is_empty();
        self.report.folders.insert(key, row);
        Ok(())
    }

    fn check_stop(&self) -> Result<()> {
        if (self.backup.stop)() {
            bail!(Stopped);
        }
        Ok(())
    }

    fn did(&self, what: String) {
        (self.backup.progress)(Progress::Did(what));
    }

    /// Save the record, which can be large, so not after every file. If the last changes are
    /// lost, the files are recognised by their contents.
    fn save(&mut self) -> Result<()> {
        write_atomically(&self.backup.files.record, &self.record)?;
        self.saved = Instant::now();
        Ok(())
    }

    fn save_sometimes(&mut self) -> Result<()> {
        if self.saved.elapsed() > SAVE_EVERY {
            self.save()?;
        }
        Ok(())
    }

    fn record(&mut self, index: usize) -> &mut FolderRecord {
        let key = self.settings.folders[index].key;
        self.record.entry(key).or_default()
    }

    fn local(&self, index: usize, path: &str) -> PathBuf {
        local(&self.settings.folders[index].path, path)
    }

    /// The backup was off for a while. Store again what was deleted from the drive, and keep there
    /// what was deleted from this PC.
    fn start_afresh(&mut self, index: usize, scan: &Scan) -> Result<()> {
        let nodes = std::mem::take(&mut self.remote.nodes);
        let record = self.record(index);
        record.dirs.retain(|path, id| scan.may_have_dir(path) && nodes.contains_key(id));
        // After the server was restored from a backup, it may have an earlier one.
        let has = |f: &FileRecord| nodes.get(&f.id).is_some_and(|node| node.content_version() >= f.version);
        record.files.retain(|path, f| scan.may_have_file(path) && has(f));
        let folder = &mut self.settings.folders[index];
        folder.node = folder.node.filter(|id| nodes.contains_key(id));
        self.remote.nodes = nodes;
        // Marked as done only once saved, so that a crash in between repeats it.
        self.save()?;
        self.settings.folders[index].fresh = false;
        self.settings.save(&self.backup.files.settings)
    }

    /// Handle a failure with one file or folder. Fails if there is no point in going on.
    fn trouble(&mut self, path: &str, err: anyhow::Error) -> Result<()> {
        self.check_stop()?;
        let cause = |kind| {
            err.chain().any(|cause| {
                cause.downcast_ref::<io::Error>().is_some_and(|err| err.kind() == kind)
            })
        };
        // The user may have resumed in the meantime.
        let paused = err.chain().any(|cause| {
            let inner = cause.downcast_ref::<io::Error>().and_then(io::Error::get_ref);
            inner.is_some_and(|inner| inner.is::<Stopped>())
        });
        if paused || err.is::<Conflict>() || err.is::<ChangedDuringUpload>() || in_use(&err) {
            self.busy += 1;
            return Ok(());
        }
        if cause(ErrorKind::NotFound) {
            // Deleted or renamed just now.
            self.report.again = true;
            return Ok(());
        }
        let network = err.chain().any(|cause| cause.is::<reqwest::Error>());
        self.failures += 1;
        if network || self.failures > MAX_FAILURES || format!("{err}").contains("signed out") {
            return Err(err);
        }
        let line = format!("could not back up {path}: {err:#}");
        (self.backup.progress)(Progress::Trouble(line));
        self.failed.push(path.to_string());
        if cause(ErrorKind::PermissionDenied) {
            // Says nothing about the server.
            self.failures = 0;
        }
        Ok(())
    }

    fn put_folder(&mut self, id: Uuid, parent: Option<Uuid>, name: &str) -> Result<Uuid> {
        let node = self.backup.vault.put_folder(id, parent, name)?;
        self.remote.insert(node);
        Ok(id)
    }

    /// This PC's folder in the vault, wherever the user has moved it.
    fn pc_node(&mut self) -> Result<Uuid> {
        let id = match self.settings.pc {
            Some(id) if self.remote.nodes.contains_key(&id) => return Ok(id),
            Some(id) => match self.backup.vault.existence(id)? {
                Existence::Unknown => id,
                Existence::Deleted => Uuid::new_v4(),
                Existence::Live => bail!("this PC's folder in the drive cannot be read"),
            },
            None => Uuid::new_v4(),
        };
        // Saved first, so that this PC never ends up with two.
        self.settings.pc = Some(id);
        self.settings.save(&self.backup.files.settings)?;
        let top = self.remote.inside(None);
        let top = top.filter(|n| n.is_dir() && n.name == COMPUTERS).map(|n| n.id).min();
        let top = match top {
            Some(top) => top,
            None => self.put_folder(Uuid::new_v4(), None, COMPUTERS)?,
        };
        let name = self.free_name(top, self.backup.pc_name);
        self.put_folder(id, Some(top), &name)
    }

    fn free_name(&self, dir: Uuid, name: &str) -> String {
        let taken = self.remote.inside(Some(dir)).map(|n| fold(&n.name)).collect();
        free_name(name, &taken)
    }

    /// The vault folder that holds the copies of a backed-up folder.
    fn root_node(&mut self, index: usize) -> Result<Uuid> {
        if let Some(id) = self.settings.folders[index].node
            && let Some(node) = self.remote.nodes.get(&id)
            && node.parent.is_some()
            && node.parent == self.settings.pc
        {
            return Ok(id);
        }
        let pc = self.pc_node()?;
        let name = self.settings.folders[index].name();
        let taken: Vec<Uuid> = self.settings.folders.iter().filter_map(|f| f.node).collect();
        let left_over = self
            .remote
            .inside(Some(pc))
            .find(|n| n.is_dir() && n.name == name && !taken.contains(&n.id))
            .map(|n| n.id);
        let id = match left_over {
            Some(id) => id,
            None => {
                let name = self.free_name(pc, &name);
                self.put_folder(Uuid::new_v4(), Some(pc), &name)?
            }
        };
        self.settings.folders[index].node = Some(id);
        self.settings.save(&self.backup.files.settings)?;
        Ok(id)
    }

    /// The vault folder for a folder on this PC, made if it is not there.
    fn dir_node(&mut self, index: usize, path: &str) -> Result<Uuid> {
        if path.is_empty() {
            return self.root_node(index);
        }
        let (dir, name) = split(path);
        let parent = self.dir_node(index, dir)?;
        if let Some(id) = self.record(index).dirs.get(path).copied()
            && self.remote.in_place(id, parent, name).is_some()
        {
            return Ok(id);
        }
        let id = match self.unclaimed(parent, name, true) {
            Some(node) => node.id,
            None => self.put_folder(Uuid::new_v4(), Some(parent), name)?,
        };
        self.claimed.insert(id);
        self.record(index).dirs.insert(path.to_string(), id);
        Ok(id)
    }

    /// Something stored under this name that the record does not know about, because the record
    /// was lost or not saved in time.
    fn unclaimed(&self, parent: Uuid, name: &str, is_dir: bool) -> Option<&Node> {
        self.remote
            .inside(Some(parent))
            .filter(|n| n.name == name && n.is_dir() == is_dir && !self.claimed.contains(&n.id))
            .min_by_key(|n| n.id)
    }

    /// The stored copy of a recorded file or folder, unless it was moved or renamed in the drive.
    fn copy_of(&mut self, index: usize, path: &str, id: Uuid) -> Option<Node> {
        let (dir, name) = split(path);
        let parent = match dir {
            "" => self.settings.folders[index].node?,
            dir => *self.record(index).dirs.get(dir)?,
        };
        self.remote.in_place(id, parent, name).cloned()
    }

    fn missing_dirs(&mut self, index: usize, scan: &Scan) -> Vec<String> {
        let dirs = self.record(index).dirs.keys();
        dirs.filter(|dir| !scan.may_have_dir(dir)).cloned().collect()
    }

    fn missing_files(&mut self, index: usize, scan: &Scan) -> Vec<String> {
        let files = self.record(index).files.keys();
        files.filter(|file| !scan.may_have_file(file)).cloned().collect()
    }

    /// Follow changes of only upper and lower case. Windows finds things under the old name too, so
    /// they would seem to be there twice.
    fn follow_case(&mut self, index: usize, scan: &Scan) -> Result<()> {
        let mut missing = self.missing_dirs(index, scan);
        if missing.is_empty() && self.missing_files(index, scan).is_empty() {
            return Ok(());
        }
        let by_name = |paths: &mut dyn Iterator<Item = &String>| -> HashMap<String, String> {
            paths.map(|path| (fold(path), path.clone())).collect()
        };
        let dirs = by_name(&mut scan.dirs.iter().chain(&scan.unknown));
        // Again after each level, because what is inside moves along.
        loop {
            let mut moved = false;
            for old in missing {
                self.check_stop()?;
                let Some(new) = dirs.get(&fold(&old)) else { continue };
                let record = self.record(index);
                let Some(id) = record.dirs.get(&old).copied() else { continue };
                if record.dirs.contains_key(new) || split(&old).0 != split(new).0 {
                    continue;
                }
                if self.rename_copy(index, &old, new, id)? {
                    self.record(index).move_dir(&old, new);
                    moved = true;
                }
            }
            if !moved {
                break;
            }
            missing = self.missing_dirs(index, scan);
        }
        let files = scan.files.keys().chain(scan.online_only.keys());
        let files = by_name(&mut files.chain(&scan.unknown));
        for old in self.missing_files(index, scan) {
            self.check_stop()?;
            let Some(new) = files.get(&fold(&old)) else { continue };
            let file = self.record(index).files[&old];
            if self.record(index).files.contains_key(new) || split(&old).0 != split(new).0 {
                continue;
            }
            if self.rename_copy(index, &old, new, file.id)? {
                let record = self.record(index);
                record.files.remove(&old);
                record.files.insert(new.clone(), file);
            }
        }
        self.save_sometimes()
    }

    /// Rename a copy within its folder, unless it was moved or renamed in the drive.
    fn rename_copy(&mut self, index: usize, old: &str, new: &str, id: Uuid) -> Result<bool> {
        if let Some(node) = self.copy_of(index, old, id) {
            match self.backup.vault.relocate(&node, node.parent, split(new).1) {
                Ok(node) => self.remote.insert(node),
                Err(err) => {
                    self.trouble(new, err)?;
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }

    /// Follow folders that were renamed or moved: exactly the same files are now elsewhere.
    fn move_folders(&mut self, index: usize, scan: &Scan) -> Result<()> {
        type Contents = Vec<(String, u64, u64)>;
        fn contents<T>(map: &BTreeMap<String, T>, dir: &str, stamp: impl Fn(&T) -> Stamp) -> Contents {
            let inside = below(map, dir).map(|(path, item)| (path, stamp(item)));
            let inside = inside.map(|(path, s)| (path[dir.len()..].to_string(), s.size, s.modified));
            inside.collect()
        }
        let mut missing: HashMap<Contents, Vec<String>> = HashMap::new();
        for dir in self.missing_dirs(index, scan) {
            let inside = contents(&self.record(index).files, &dir, FileRecord::stamp);
            if !inside.is_empty() {
                missing.entry(inside).or_default().push(dir);
            }
        }
        if missing.is_empty() {
            return Ok(());
        }
        let all = scan.all_files();
        for new in &scan.dirs {
            self.check_stop()?;
            if self.record(index).dirs.contains_key(new) {
                continue;
            }
            let Some(candidates) = missing.get(&contents(&all, new, |stamp| *stamp)) else {
                continue;
            };
            let same_name = |old: &&String| split(old).1 != split(new).1;
            let mut candidates: Vec<&String> = candidates.iter().collect();
            candidates.sort_by_key(same_name);
            for old in candidates {
                // Gone if it moved along with the folder it was in.
                let Some(id) = self.record(index).dirs.get(old).copied() else {
                    continue;
                };
                let Some(node) = self.copy_of(index, old, id) else {
                    continue;
                };
                let (dir, name) = split(new);
                let result = self
                    .dir_node(index, dir)
                    .and_then(|parent| self.backup.vault.relocate(&node, Some(parent), name));
                match result {
                    Ok(node) => self.remote.insert(node),
                    Err(err) => {
                        self.trouble(new, err)?;
                        continue;
                    }
                }
                self.record(index).move_dir(old, new);
                self.did(format!("Moved {name}"));
                self.save_sometimes()?;
                break;
            }
        }
        Ok(())
    }

    /// Follow files that were renamed or moved, without uploading them again.
    fn move_files(&mut self, index: usize, scan: &Scan) -> Result<()> {
        let mut missing: HashMap<Stamp, Vec<String>> = HashMap::new();
        for path in self.missing_files(index, scan) {
            let stamp = self.record(index).files[&path].stamp();
            missing.entry(stamp).or_default().push(path);
        }
        if missing.is_empty() {
            return Ok(());
        }
        for (new, stamp) in &scan.all_files() {
            if self.record(index).files.contains_key(new) {
                continue;
            }
            let Some(candidates) = missing.get_mut(stamp) else {
                continue;
            };
            let (dir, name) = split(new);
            candidates.sort_by_key(|old| split(old).1 != name);
            // Reading it would download it, so its size, time and name have to do.
            let online_only = scan.online_only.contains_key(new);
            let only_one = candidates.len() == 1;
            for at in 0..candidates.len() {
                self.check_stop()?;
                let old = candidates[at].clone();
                let file = self.record(index).files[&old];
                let Some(node) = self.copy_of(index, &old, file.id) else {
                    continue;
                };
                let same = if online_only {
                    Ok(stamp.size > 0 && (only_one || split(&old).1 == name))
                } else {
                    self.backup.has_contents(&self.local(index, new), &node)
                };
                let result = same
                    .map_err(anyhow::Error::from)
                    .and_then(|same| {
                        if !same {
                            return Ok(false);
                        }
                        let parent = self.dir_node(index, dir)?;
                        let node = self.backup.vault.relocate(&node, Some(parent), name)?;
                        self.remote.insert(node);
                        Ok(true)
                    });
                match result {
                    Ok(true) => {
                        candidates.remove(at);
                        let record = self.record(index);
                        record.files.remove(&old);
                        record.files.insert(new.clone(), file);
                        self.did(format!("Moved {name}"));
                        if !online_only {
                            self.one_done();
                        }
                        self.save_sometimes()?;
                        break;
                    }
                    Ok(false) => {}
                    Err(err) => {
                        self.trouble(new, err)?;
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    /// Whether a file or folder is certainly not on disk any more, although the backed-up folder is.
    fn is_gone(&self, index: usize, path: &str, is_dir: bool) -> bool {
        let there = |path: &str| self.backup.disk.stamp(&self.local(index, path));
        let gone = there(path).is_err_and(|err| err.kind() == ErrorKind::NotFound)
            || self.is_replaced(index, path, is_dir);
        // Asked last: a disk that was unplugged takes everything with it.
        gone && there("").is_ok()
    }

    /// Whether something else has its name now: a folder instead of a file or the other way round,
    /// or a name that differs in case.
    fn is_replaced(&self, index: usize, path: &str, is_dir: bool) -> bool {
        let (dir, name) = split(path);
        match self.backup.disk.list(&self.local(index, dir)) {
            Ok(entries) => !entries.iter().any(|entry| {
                entry.name == name
                    && match entry.kind {
                        EntryKind::Folder => is_dir,
                        EntryKind::File(_) | EntryKind::OnlineOnly(_) => !is_dir,
                        EntryKind::Other => true,
                    }
            }),
            Err(err) if err.kind() == ErrorKind::NotADirectory => {
                !dir.is_empty() && self.is_replaced(index, dir, true)
            }
            Err(_) => false,
        }
    }

    /// Move the copies of deleted files to the trash. Returns the question if there are too many.
    fn remove_missing(&mut self, index: usize, scan: &Scan) -> Result<Option<(State, String, usize)>> {
        let files = self.missing_files(index, scan);
        let mut dirs = self.missing_dirs(index, scan);
        let total = self.record(index).files.len();
        let missing = files.len();
        let folder = &mut self.settings.folders[index];
        folder.asked |= missing >= MANY && missing * 2 > total;
        folder.asked &= missing > 0;
        let answer = if folder.asked { folder.answer } else { None };
        match answer {
            Some(Answer::Keep) => {
                let record = self.record(index);
                record.files.retain(|path, _| scan.may_have_file(path));
                record.dirs.retain(|path, _| scan.may_have_dir(path));
                self.save()?;
                self.answered(index)?;
                return Ok(None);
            }
            Some(Answer::Remove(allowed)) if missing <= allowed => {}
            _ if self.settings.folders[index].asked => {
                self.settings.save(&self.backup.files.settings)?;
                let what = count(missing, "file is", "files are");
                let message =
                    format!("{what} missing from this folder. Should the copies go to the Trash?");
                return Ok(Some((State::Question, message, missing)));
            }
            _ => {}
        }

        for path in files {
            self.check_stop()?;
            if !self.is_gone(index, &path, false) {
                self.report.again = true;
                continue;
            }
            let file = self.record(index).files[&path];
            let copy = self.copy_of(index, &path, file.id);
            // One that was edited in the drive holds work that is nowhere else.
            if copy.is_some_and(|node| node.content_version() == file.version) {
                if let Err(err) = self.backup.vault.delete(file.id) {
                    self.trouble(&path, err)?;
                    continue;
                }
                self.remote.remove(file.id);
                self.did(format!("Moved {} to the Trash", split(&path).1));
            }
            self.record(index).files.remove(&path);
            self.save_sometimes()?;
        }
        // Deepest first, so that folders are empty by the time they are removed.
        dirs.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));
        for path in dirs {
            self.check_stop()?;
            if below(&self.record(index).files, &path).next().is_some() || !self.is_gone(index, &path, true) {
                self.report.again = true;
                continue;
            }
            let id = self.record(index).dirs[&path];
            let copy = self.copy_of(index, &path, id);
            // It can hold things the user put there in the drive.
            if copy.is_some() && self.remote.inside(Some(id)).next().is_none() {
                if let Err(err) = self.backup.vault.delete(id) {
                    self.trouble(&path, err)?;
                    continue;
                }
                self.remote.remove(id);
            }
            self.record(index).dirs.remove(&path);
        }
        if self.settings.folders[index].asked && self.missing_files(index, scan).is_empty() {
            self.answered(index)?;
        }
        Ok(None)
    }

    fn answered(&mut self, index: usize) -> Result<()> {
        let folder = &mut self.settings.folders[index];
        (folder.asked, folder.answer) = (false, None);
        self.settings.save(&self.backup.files.settings)
    }

    fn store_files(&mut self, index: usize, scan: &Scan) -> Result<()> {
        let folder = &self.settings.folders[index];
        let waiting = self.backup.waiting(folder, &self.record[&folder.key], scan);
        let waiting: Vec<String> = waiting.cloned().collect();
        let mut small = Vec::new();
        for path in waiting {
            self.check_stop()?;
            if Instant::now() > self.until {
                (self.report.again, self.report.unfinished) = (true, true);
                break;
            }
            match self.job(index, &path) {
                Ok(Some(job)) if job.stamp.size > CHUNK_SIZE as u64 => {
                    // These must not wait for hours.
                    self.send_small(index, std::mem::take(&mut small))?;
                    let result = self.send_large(index, job);
                    self.stored(index, vec![result])?;
                }
                Ok(Some(job)) => {
                    small.push(job);
                    if small.len() == window() {
                        self.send_small(index, std::mem::take(&mut small))?;
                    }
                }
                Ok(None) => self.one_done(),
                Err(err) => {
                    self.trouble(&path, err)?;
                    self.one_done();
                }
            }
        }
        self.send_small(index, small)
    }

    fn one_done(&mut self) {
        self.left = self.left.saturating_sub(1);
        (self.backup.progress)(Progress::Left(self.left));
    }

    /// What to do to store a file. `None` if its contents turn out to be stored already.
    fn job(&mut self, index: usize, path: &str) -> Result<Option<Job>> {
        let (dir, name) = split(path);
        let local = self.local(index, path);
        let stamp = self.backup.disk.stamp(&local)?;
        let parent = self.dir_node(index, dir)?;
        let recorded = self.record(index).files.get(path).map(|file| file.id);
        let node = recorded
            .and_then(|id| self.remote.in_place(id, parent, name))
            .or_else(|| self.unclaimed(parent, name, false))
            .cloned();
        if let Some(node) = &node
            && node.size() == stamp.size
            && self.backup.has_contents(&local, node)?
        {
            if self.backup.disk.stamp(&local)? != stamp {
                bail!(ChangedDuringUpload);
            }
            self.claimed.insert(node.id);
            let file = FileRecord::new(node, stamp);
            self.record(index).files.insert(path.to_string(), file);
            self.save_sometimes()?;
            return Ok(None);
        }
        let marks = node.as_ref().map(Node::marks).unwrap_or_default();
        let (id, version) = node.map_or((Uuid::new_v4(), 1), |n| (n.id, n.version + 1));
        Ok(Some(Job {
            path: path.to_string(),
            local,
            stamp,
            id,
            version,
            parent,
            name: name.to_string(),
            marks,
        }))
    }

    fn send_small(&mut self, index: usize, jobs: Vec<Job>) -> Result<()> {
        let (vault, disk, stop) = (self.backup.vault, self.backup.disk, self.backup.stop);
        let results = map_parallel(&jobs, &|job| {
            let upload = Unfinished::new(job.id, job.version);
            // A failure of one file must not hold up the others.
            Ok(send(vault, disk, stop, job, upload, |_| {}))
        })?;
        self.stored(index, jobs.into_iter().zip(results).collect())
    }

    /// Send a file that can take long, noting how far it got.
    fn send_large(&mut self, index: usize, mut job: Job) -> (Job, Result<Node>) {
        let file = &self.backup.files.partly;
        let folder = self.settings.folders[index].key;
        let earlier = read_json::<Partly>(file).filter(|p| {
            (p.folder, &p.path) == (folder, &job.path)
                && (p.size, p.modified) == (job.stamp.size, job.stamp.modified)
                && p.upload.version == job.version
                && (job.version == 1 || p.upload.id == job.id)
        });
        let upload = earlier.map_or_else(|| Unfinished::new(job.id, job.version), |p| p.upload);
        job.id = upload.id;

        #[derive(Serialize)]
        struct PartlyRef<'a> {
            folder: Uuid,
            path: &'a str,
            size: u64,
            modified: u64,
            upload: &'a Unfinished,
        }
        let mut noted: Option<Instant> = None;
        let sent = |upload: &Unfinished| {
            if noted.is_none_or(|at| at.elapsed() > SAVE_EVERY) {
                noted = Some(Instant::now());
                // Without the note, the file is only sent again from the start.
                let _ = write_atomically(
                    file,
                    &PartlyRef {
                        folder,
                        path: &job.path,
                        size: job.stamp.size,
                        modified: job.stamp.modified,
                        upload,
                    },
                );
            }
        };
        let (vault, disk, stop) = (self.backup.vault, self.backup.disk, self.backup.stop);
        let result = send(vault, disk, stop, &job, upload, sent);
        let useless = match &result {
            Ok(_) => true,
            // The server may also have cleaned up the parts by now.
            Err(err) => err.is::<ChangedDuringUpload>() || err.is::<Conflict>(),
        };
        if useless {
            let _ = fs::remove_file(file);
        }
        (job, result)
    }

    /// Put finished uploads on record.
    fn stored(&mut self, index: usize, results: Vec<(Job, Result<Node>)>) -> Result<()> {
        let mut parents = HashMap::new();
        let mut stop = Ok(());
        for (job, result) in results {
            let node = match result {
                Ok(node) => node,
                Err(err) => {
                    // The others may have been stored.
                    stop = stop.and(self.trouble(&job.path, err));
                    self.one_done();
                    continue;
                }
            };
            self.failures = 0;
            let parent = match parents.get(&job.parent) {
                Some(state) => *state,
                None => {
                    let state = self.backup.vault.existence(job.parent).unwrap_or(Existence::Live);
                    parents.insert(job.parent, state);
                    state
                }
            };
            if parent == Existence::Deleted {
                // The user deleted the folder in the drive meanwhile. Without this the file would
                // turn up at the top of the drive.
                self.remote.remove(job.parent);
                self.report.again = true;
                stop = stop.and(self.backup.vault.delete(node.id));
                self.one_done();
                continue;
            }
            let file = FileRecord::new(&node, job.stamp);
            self.claimed.insert(node.id);
            self.did(format!("Backed up {}", job.name));
            self.remote.insert(node);
            self.record(index).files.insert(job.path, file);
            self.one_done();
        }
        self.save_sometimes()?;
        stop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("backup-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn folders_that_overlap_are_refused() {
        let home = temp_dir();
        for dir in ["Documents/Work", "Drive/Inside", "Pictures", "Pictures 2"] {
            fs::create_dir_all(home.join(dir)).unwrap();
        }
        let private = [home.join("Drive")];
        let known = [(Kind::Documents, home.join("Documents"))];
        let mut settings = Settings::default();
        let mut on = |path: &Path| settings.turn_on(path, &known, &private);
        assert!(on(&home.join("Drive")).is_err());
        assert!(on(&home.join("Drive/Inside")).is_err());
        assert!(on(&home).is_err());
        assert!(on(&home.join("nothing here")).is_err());
        on(&home.join("Documents")).unwrap();
        assert!(on(&home.join("Documents/Work")).unwrap_err().contains("Documents"));
        on(&home.join("Pictures")).unwrap();
        on(&home.join("Pictures 2")).unwrap();
        // Turning it on twice changes nothing.
        on(&home.join("Pictures")).unwrap();
        assert_eq!(settings.folders.len(), 3);

        // Once the outer one is off, the inner one is fine, and the other way round.
        settings.turn_off(&home.join("Documents"));
        settings.turn_on(&home.join("Documents/Work"), &known, &private).unwrap();
        assert!(settings.turn_on(&home.join("Documents"), &known, &private).is_err());
        fs::remove_dir_all(home).unwrap();
    }

    #[test]
    fn paths_are_compared_as_windows_does() {
        assert!(overlap(Path::new(r"\\?\C:\Users\Me"), Path::new(r"c:\users\me\Docs")));
        assert!(!overlap(Path::new(r"C:\Users\Me"), Path::new(r"C:\Users\Me2")));
        assert!(overlap(Path::new(r"D:\"), Path::new(r"D:\Photos")));
    }

    #[test]
    fn damaged_settings_are_not_replaced() {
        let dir = temp_dir();
        let file = dir.join("settings.json");
        assert!(Settings::load(&file).unwrap().folders.is_empty());
        fs::write(&file, "{").unwrap();
        assert!(Settings::load(&file).is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_usual_folders_are_always_listed() {
        let home = temp_dir();
        let known = [(Kind::Desktop, home.join("Desktop")), (Kind::Pictures, home.join("Pictures"))];
        for dir in ["Desktop", "Pictures", "Moved", "More"] {
            fs::create_dir(home.join(dir)).unwrap();
        }
        let mut settings = Settings::default();
        settings.turn_on(&home.join("More"), &known, &[]).unwrap();
        settings.turn_on(&home.join("Pictures"), &known, &[]).unwrap();
        // Windows moved Pictures.
        let known = [known[0].clone(), (Kind::Pictures, home.join("Moved"))];
        settings.follow(&known);
        let rows = status(&settings, &known, None);
        let rows: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.on, r.state)).collect();
        assert_eq!(
            rows,
            [
                ("Desktop", false, State::Off),
                ("Pictures", true, State::Waiting),
                ("More", true, State::Waiting)
            ]
        );
        assert_eq!(settings.active().last(), Some(home.join("Moved").as_path()));
        fs::remove_dir_all(home).unwrap();
    }
}
