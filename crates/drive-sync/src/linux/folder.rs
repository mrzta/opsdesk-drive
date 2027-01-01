//! The folder itself, for [`crate::engine`].

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs,
    io::{self, Read},
    os::{fd::AsFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, PoisonError,
    },
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{bail, ensure, Context, Result};
use rustix::fs::{fchmod, Mode, OFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    downloads::{incoming, reserve, Downloads},
    files::{check_disk, has_writer, usual_mode, Identity, Kind, Look, Root},
    later,
    leave::AsSeen,
    notes::{Notes, Record},
    trash::{Ask, Bin, Trash},
    watch::Watcher,
};
use crate::{
    engine::{LocalFolder, LocalItem, Stamp, Tag},
    ignore::is_builtin_name,
    names::{is_ignored, safe_name},
    vault::Node,
};

/// The one folder in the synced one that belongs to this program.
pub const HIDDEN: &str = ".opsdesk-drive";
pub(super) const MARK: &str = "folder.json";
/// Something is only taken for deleted if it is missing twice, this far apart. Programs often delete a file
/// just before they write it again, and something can be missed while it is moved.
const BETWEEN_LOOKS: Duration = Duration::from_secs(1);
/// A program that has a file open but has not written to it for this long is not in the middle of saving.
const STILL_SAVING: Duration = Duration::from_secs(15);
/// Linux notes times in steps of a few milliseconds.
pub(super) const CLOCK_STEP: Duration = Duration::from_millis(20);

/// Says which vault the files in a folder belong to.
#[derive(Serialize, Deserialize)]
struct Mark {
    vault: String,
    #[serde(default)]
    about: String,
}

fn mark_file() -> PathBuf {
    Path::new(HIDDEN).join(MARK)
}

/// Which vault a folder belongs to, if it was ever synced.
pub fn vault_of(folder: &Path) -> Option<String> {
    let mark: Mark = serde_json::from_slice(&fs::read(folder.join(mark_file())).ok()?).ok()?;
    Some(mark.vault)
}

/// Why nothing is synced at all, in words for the person.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderProblem(pub String);

impl FolderProblem {
    pub fn missing(folder: &Path) -> Self {
        Self(format!("The folder {} is not there. Nothing was deleted on the server.", folder.display()))
    }
}

impl std::fmt::Display for FolderProblem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for FolderProblem {}

/// Makes the folder ready, once the person has asked for it. It may be there already, with files in it.
pub fn prepare(path: &Path, vault: &str) -> Result<()> {
    fs::create_dir_all(path).with_context(|| format!("could not make the folder {}", path.display()))?;
    let hidden = path.join(HIDDEN);
    match fs::DirBuilder::new().mode(0o700).create(&hidden) {
        Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err.into()),
        _ => {}
    }
    ensure!(fs::symlink_metadata(&hidden)?.is_dir(), "{} is in the way", hidden.display());
    let root = Root::open(path)?;
    check_disk(&root, Path::new(HIDDEN))?;
    match vault_of(path) {
        Some(owner) if owner == vault => return Ok(()),
        Some(_) => bail!(FolderProblem(format!("The folder {} belongs to another account.", path.display()))),
        None => {}
    }
    let mark = Mark {
        vault: vault.to_string(),
        about: "OpsDesk Drive keeps the folder around this one in sync, and needs this file to know it again. \
                Without it nothing is synced."
            .into(),
    };
    fs::write(root.path.join(mark_file()), serde_json::to_vec_pretty(&mark)?)?;
    Ok(())
}

/// Whether this still is the folder that was synced before. If not, nothing in it, or not in it, says
/// anything about what the person wants.
fn check(root: &Root, vault: &str) -> Result<()> {
    let place = root.path.display();
    match root.is_in_place() {
        Ok(true) => {}
        Ok(false) => bail!(FolderProblem(format!(
            "The folder {place} was replaced by another one. Nothing was deleted on the server."
        ))),
        Err(err) if err.kind() == io::ErrorKind::NotFound => bail!(FolderProblem::missing(&root.path)),
        Err(err) => return Err(err).context("could not open the folder"),
    }
    let mark = root.open_file(&mark_file()).and_then(|mut file| {
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes).map(|_| bytes)
    });
    let owner = mark.ok().and_then(|bytes| serde_json::from_slice::<Mark>(&bytes).ok());
    match owner {
        Some(mark) if mark.vault == vault => Ok(()),
        Some(_) => bail!(FolderProblem(format!("The folder {place} belongs to another account."))),
        None => bail!(FolderProblem(format!(
            "The folder {place} has lost its hidden folder {HIDDEN}, so it may not be the right one. Nothing \
             was deleted on the server."
        ))),
    }
}

/// Bytes that can be downloaded to where `folder` is or will be.
pub fn free_space(folder: &Path) -> io::Result<u64> {
    let there = folder.ancestors().find(|path| path.is_dir()).ok_or(io::ErrorKind::NotFound)?;
    let (free, all) = Root::open(there)?.space()?;
    Ok(free.saturating_sub(reserve(all)))
}

/// Why something in the folder is not stored.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum LeftOut {
    Link,
    Special,
    OtherDisk,
    NoText,
    NotReadable,
    TooDeep,
}

struct Found {
    path: PathBuf,
    look: Look,
}

impl Found {
    fn is_dir(&self) -> bool {
        self.look.kind == Kind::Dir
    }
}

#[derive(Default)]
struct Walk {
    /// Parents before what is in them.
    found: Vec<Found>,
    left_out: Vec<(PathBuf, LeftOut)>,
    /// What was known at or below these cannot be seen now, which does not mean that it is gone.
    covered: HashSet<PathBuf>,
}

impl Walk {
    fn covers(&self, path: &Path) -> bool {
        !self.covered.is_empty() && path.ancestors().any(|above| self.covered.contains(above))
    }

    fn identities(&self) -> HashSet<(Identity, bool)> {
        self.found.iter().map(|found| (found.look.identity, found.is_dir())).collect()
    }

    /// What is in a folder that cannot be entered is not gone, also if the folder has another name now.
    fn cover(&mut self, path: PathBuf, identity: Identity, notes: &Notes) {
        self.covered.extend(notes.all().filter(|it| it.identity == identity).map(|it| it.path.clone()));
        self.covered.insert(path);
    }
}

/// What reading a file to its end told.
#[derive(Clone)]
struct ReadOnce {
    identity: Identity,
    stamp: Stamp,
    hash: String,
    /// A program had it open for writing.
    was_open: bool,
}

type Reads = Arc<Mutex<HashMap<PathBuf, ReadOnce>>>;

#[derive(Default)]
struct State {
    /// Items that were here while this program ran. Only of these is a deletion believed.
    seen: HashSet<Uuid>,
    /// Another item took the place of these, which the next look settles.
    displaced: HashMap<Uuid, Record>,
    /// The contents that deleted files had.
    deleted_contents: HashMap<Uuid, u64>,
    left_out: Vec<(PathBuf, LeftOut)>,
    /// Folders whose names have to reach the disk before the notes about them do.
    touched: HashSet<PathBuf>,
    /// Files whose contents differ from what was stored, to not read them again each time.
    edited: HashMap<PathBuf, Stamp>,
    /// Contents that the engine asked for and that are not here yet.
    wanted: Vec<Node>,
    /// Items that are about to be left out, so there is no point in adding them.
    not_wanted: HashSet<Uuid>,
    /// Folders that cannot be removed, which the engine takes for something that passes.
    stuck: Vec<String>,
    /// How each file among the items looked in the last scan. Only for signing out.
    scanned: HashMap<PathBuf, Look>,
}

pub struct HomeFolder {
    pub(super) root: Root,
    vault: String,
    notes: RefCell<Notes>,
    state: RefCell<State>,
    reads: Reads,
    /// Only while there is a connection.
    downloads: RefCell<Option<Arc<Downloads>>>,
    bin: Bin,
    watcher: Option<Watcher>,
    /// Set by others to end a run soon, in the middle of a large upload too. It goes on later.
    stop: Arc<AtomicBool>,
    /// The folder is about to go, so nothing in it can wait for a next time.
    leaving: bool,
}

/// What the person did since the last look.
#[derive(Debug, Default)]
pub struct Changes {
    /// Deleted items, with the version of the contents they had.
    pub deleted: HashMap<Uuid, u64>,
    /// Something here differs from what is stored, as far as this computer knows.
    pub any: bool,
}

impl HomeFolder {
    pub fn open(root: Root, vault: &str, notes: &Path, bin: Bin) -> Result<Self> {
        let folder = Self::new(root, vault, notes, bin)?;
        folder.make_own_folders()?;
        folder.clear_leftovers();
        Ok(folder)
    }

    /// For [`super::Leaving`], which leaves nothing in the trash of the desktop, where others could read it.
    pub(super) fn open_to_leave(root: Root, vault: &str, notes: &Path) -> Result<Self> {
        let nowhere = Bin::Desktop(Box::new(|_| Err(io::ErrorKind::Unsupported.into())));
        let folder = Self { leaving: true, ..Self::new(root, vault, notes, nowhere)? };
        folder.make_own_folders()?;
        Ok(folder)
    }

    fn new(root: Root, vault: &str, notes: &Path, bin: Bin) -> Result<Self> {
        // First, because the notes start over for another folder than the one they are about.
        check(&root, vault)?;
        Ok(Self {
            notes: RefCell::new(Notes::open(notes, root.identity()?)?),
            root,
            vault: vault.to_string(),
            state: RefCell::default(),
            reads: Arc::default(),
            downloads: RefCell::default(),
            bin,
            watcher: None,
            stop: Arc::default(),
            leaving: false,
        })
    }

    pub fn stopper(&self) -> Arc<AtomicBool> {
        self.stop.clone()
    }

    fn is_stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    pub fn take_from(&self, downloads: Option<Arc<Downloads>>) {
        *self.downloads.borrow_mut() = downloads;
    }

    /// Calls `changed` whenever something in the folder may have changed.
    pub fn watch(&mut self, changed: impl Fn() + Send + 'static) -> Result<()> {
        self.watcher = Some(Watcher::start(changed)?);
        // Adds the folders that are there.
        self.walk().map(drop)
    }

    /// Whether Linux does not tell about all changes, so that looking more often is needed.
    pub fn is_partly_watched(&self) -> bool {
        self.watcher.as_ref().is_none_or(Watcher::misses_some)
    }

    fn make_own_folders(&self) -> Result<()> {
        for name in ["incoming", "outgoing"] {
            match self.root.make_dir(&Path::new(HIDDEN).join(name), 0o700) {
                Err(err) if err.kind() != io::ErrorKind::AlreadyExists => return Err(err.into()),
                _ => {}
            }
        }
        Ok(())
    }

    /// Files that were being replaced or removed when the computer stopped. They were stored, unless a
    /// program changed them in that very moment, so they go where the person can get them back from. If
    /// that does not work, they stay where they are.
    fn clear_leftovers(&self) {
        let dir = Path::new(HIDDEN).join("outgoing");
        let left = self.root.open_dir(&dir).and_then(|dir| self.root.list(&dir)).unwrap_or_default();
        if left.is_empty() {
            return;
        }
        match &self.bin {
            Bin::In(home) => {
                let Ok(trash) = Trash::open(&self.root, home) else { return };
                for (name, _) in left {
                    let _ = trash.throw(&self.root, &dir.join(name));
                }
            }
            Bin::Desktop(ask) => {
                for (name, look) in left {
                    let _ = self.hand_over(ask, &dir.join(name), &look);
                }
            }
        }
    }

    pub fn check(&self) -> Result<()> {
        check(&self.root, &self.vault)
    }

    fn walk(&self) -> Result<Walk> {
        let mut walk = Walk::default();
        let mut next = vec![(PathBuf::new(), None)];
        while let Some((dir, identity)) = next.pop() {
            let listed = self.root.open_dir(&dir).and_then(|open| {
                // First, so that nothing that happens from here on goes unnoticed.
                if let Some(watcher) = &self.watcher {
                    watcher.add(&open);
                }
                self.root.list(&open)
            });
            let listed = match listed {
                Ok(listed) => listed,
                Err(err) if dir.as_os_str().is_empty() => return Err(err).context("could not read the folder"),
                Err(err) => {
                    let why = match err.raw_os_error() {
                        Some(libc::EACCES | libc::EPERM) => LeftOut::NotReadable,
                        Some(libc::EXDEV) => LeftOut::OtherDisk,
                        Some(libc::ENAMETOOLONG) => LeftOut::TooDeep,
                        // Moved or deleted just now. What was in it is either found elsewhere, or missing.
                        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => continue,
                        _ => return Err(err).with_context(|| format!("could not read {}", dir.display())),
                    };
                    walk.left_out.push((dir.clone(), why));
                    if let Some(identity) = identity {
                        walk.cover(dir, identity, &self.notes.borrow());
                    }
                    continue;
                }
            };
            for (name, look) in listed {
                let path = dir.join(&name);
                if name.to_str().is_none() {
                    walk.cover(path.clone(), look.identity, &self.notes.borrow());
                    walk.left_out.push((path, LeftOut::NoText));
                    continue;
                }
                match look.kind {
                    // Also one of another synced folder in this one, and the trash of a whole disk, if the
                    // folder is all of it.
                    Kind::Dir if is_not_for_syncing(&path) => {
                        walk.cover(path, look.identity, &self.notes.borrow());
                    }
                    Kind::Dir => {
                        next.push((path.clone(), Some(look.identity)));
                        walk.found.push(Found { path, look });
                    }
                    Kind::File => walk.found.push(Found { path, look }),
                    Kind::OtherDisk | Kind::Link | Kind::Special => {
                        let why = match look.kind {
                            Kind::OtherDisk => LeftOut::OtherDisk,
                            Kind::Link => LeftOut::Link,
                            _ => LeftOut::Special,
                        };
                        walk.left_out.push((path.clone(), why));
                        walk.covered.insert(path);
                    }
                }
            }
        }
        Ok(walk)
    }

    /// Finds the item of each file and folder, wherever it is by now. Returns the items, and those that
    /// are missing.
    ///
    /// Unless this is `sure`, a file that now has the name of a backup copy may be about to be deleted,
    /// with a new one to come in its place. It is left out for now.
    fn match_up(&self, walk: &Walk, sure: bool) -> (Vec<LocalItem>, Vec<Record>) {
        let mut notes = self.notes.borrow_mut();
        let mut state = self.state.borrow_mut();
        let at: HashMap<&Path, &Found> = walk.found.iter().map(|found| (found.path.as_path(), found)).collect();
        let is_same = |record: &Record, found: &Found| {
            record.identity == found.look.identity && record.is_dir == found.is_dir()
        };
        let there = walk.identities();
        let is_settled = |record: &Record| {
            at.get(record.path.as_path()).is_some_and(|found| is_same(record, found))
                || walk.covers(&record.path) && !there.contains(&(record.identity, record.is_dir))
        };
        // Those that are not where they were, with whether they still have their place in the notes.
        let mut homeless: HashMap<Identity, Vec<(Record, bool)>> = HashMap::new();
        for record in notes.all().filter(|record| !is_settled(record)) {
            homeless.entry(record.identity).or_default().push((record.clone(), true));
        }
        for record in state.displaced.values() {
            homeless.entry(record.identity).or_default().push((record.clone(), false));
        }
        let wanderers: HashSet<Identity> = homeless.keys().copied().collect();
        // Whether what is at a path now is an item that was known before, wherever it was.
        let has_known = |notes: &Notes, path: &Path| {
            at.get(path).is_some_and(|now| {
                wanderers.contains(&now.look.identity) || notes.get(path).is_some_and(|record| is_same(record, now))
            })
        };

        let mut moves: Vec<(Record, bool, PathBuf)> = Vec::new();
        let mut unsure: HashSet<&Path> = HashSet::new();
        for found in &walk.found {
            if notes.get(&found.path).is_some_and(|record| is_same(record, found)) {
                continue;
            }
            let Some(records) = homeless.get_mut(&found.look.identity) else { continue };
            let Some(which) = records.iter().position(|(record, _)| record.is_dir == found.is_dir()) else { continue };
            let (Record { path: old, .. }, has_place) = &records[which];
            // Unless another known item took its place, as when two folders are exchanged by hand.
            if *has_place && is_backup_of(&found.path, old) && !has_known(&notes, old) {
                // The program has written the new version already: that one is the item, as below.
                if at.contains_key(old.as_path()) {
                    continue;
                }
                if !sure {
                    unsure.insert(&found.path);
                    continue;
                }
            }
            let (record, has_place) = records.swap_remove(which);
            moves.push((record, has_place, found.path.clone()));
        }
        // All at once, as two items can have changed places.
        for (record, _, _) in moves.iter().filter(|(_, has_place, _)| *has_place) {
            notes.forget(&record.path);
        }
        // Nobody can see what is in a closed folder, but it came along.
        let mut inside = Vec::new();
        for (record, _, to) in moves.iter().filter(|(record, _, to)| record.is_dir && walk.covered.contains(to)) {
            for mut inner in notes.take_tree(&record.path) {
                inner.path = to.join(inner.path.strip_prefix(&record.path).expect("it was inside"));
                inside.push(inner);
            }
        }
        for (mut record, _, to) in moves {
            if let Some(old) = notes.get(&to) {
                state.displaced.insert(old.tag.id, old.clone());
            }
            record.path = to;
            state.displaced.remove(&record.tag.id);
            notes.set(record);
        }
        for inner in inside {
            notes.set(inner);
        }

        let missing = notes
            .all()
            .filter(|record| {
                !walk.covers(&record.path)
                    && at.get(record.path.as_path()).is_none_or(|found| found.is_dir() != record.is_dir)
            })
            .cloned()
            .collect();

        let mut items = Vec::with_capacity(walk.found.len());
        for found in walk.found.iter().filter(|found| !unsure.contains(found.path.as_path())) {
            // Many programs save by putting a new file in the place of the old one. That is an edit.
            let record = notes.get(&found.path).filter(|record| record.is_dir == found.is_dir()).cloned();
            let (tag, edited) = match record {
                // Nobody misses these. They go with the folder that they are in.
                None if !found.is_dir() && found.path.file_name().and_then(|it| it.to_str()).is_some_and(is_litter) => {
                    continue;
                }
                None => (None, false),
                Some(record) if record.is_dir => {
                    if !is_same(&record, found) {
                        notes.set(Record { identity: found.look.identity, ..record.clone() });
                    }
                    (Some(record.tag), false)
                }
                Some(record) => {
                    let edited = self.is_edited(&record, &found.look, &mut notes, &mut state);
                    (Some(record.tag), edited)
                }
            };
            items.push(LocalItem { path: found.path.clone(), is_dir: found.is_dir(), tag, edited });
        }
        // As they were, because nothing is known about them now.
        let mut covered: Vec<&Record> = notes.all().filter(|record| walk.covers(&record.path)).collect();
        covered.sort_by(|one, other| one.path.cmp(&other.path));
        items.extend(covered.into_iter().filter(|record| !at.contains_key(record.path.as_path())).map(|record| {
            LocalItem {
                path: record.path.clone(),
                is_dir: record.is_dir,
                tag: Some(record.tag.clone()),
                edited: false,
            }
        }));
        state.left_out.clone_from(&walk.left_out);
        (items, missing)
    }

    /// Whether the contents differ from those last synced. Only the time, name or rights may have changed,
    /// which is found out by reading the file.
    fn is_edited(&self, record: &Record, look: &Look, notes: &mut Notes, state: &mut State) -> bool {
        let is_as_noted = look.stamp == record.stamp() && look.identity == record.identity;
        let is_open = || self.root.open_file(&record.path).is_ok_and(|file| has_writer(&file));
        if is_as_noted && (!record.was_open || is_open()) {
            state.edited.remove(&record.path);
            return false;
        }
        let Some(hash) = record.hash.as_ref().filter(|_| look.stamp.size == record.stamp().size) else {
            return true;
        };
        if state.edited.get(&record.path) == Some(&look.stamp) {
            return true;
        }
        // Before and after, as a program can finish in the meantime.
        let was_open = is_open();
        let same = self.hash_of(&record.path, look).is_some_and(|now| now == *hash);
        if same {
            let mut record = Record { identity: look.identity, was_open: was_open || is_open(), ..record.clone() };
            record.set_stamp(look.stamp);
            notes.set(record);
        } else {
            state.edited.insert(record.path.clone(), look.stamp);
        }
        !same
    }

    /// `None` if it cannot be read, or changes meanwhile.
    fn hash_of(&self, path: &Path, look: &Look) -> Option<String> {
        let mut file = self.root.open_file(path).ok()?;
        let mut hasher = blake3::Hasher::new();
        let settled = self.settled(|| self.root.look_at(&file)).ok()?;
        if settled.identity != look.identity || settled.stamp != look.stamp {
            return None;
        }
        io::copy(&mut file, &mut hasher).ok()?;
        let after = self.root.look_at(&file).ok()?;
        (after.stamp == look.stamp).then(|| hasher.finalize().to_hex().to_string())
    }

    /// For signing out: removes a file for good if it still is as somebody saw it. False if it is not. True if it
    /// is not there any more.
    pub(super) fn remove_as_seen(&self, path: &Path, identity: Identity, seen: AsSeen) -> io::Result<bool> {
        // One that a program writes to all the time never settles.
        let look = || self.root.look(path);
        let before = match if seen.in_use { look() } else { self.settled(look) } {
            Ok(look) => look,
            Err(err) if matches!(err.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP)) => return Ok(true),
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => return Ok(false),
            Err(err) => return Err(err),
        };
        // One that nobody may read can still be removed.
        let file = self.root.open_file(path).ok();
        let is_same = |now: &Look| now.kind == Kind::File && now.identity == identity;
        let is_free = || seen.in_use || !file.as_ref().is_some_and(has_writer);
        if !is_same(&before) || !seen.in_use && before.stamp != seen.stamp || !is_free() {
            return Ok(false);
        }
        // Out of the way first, so that nobody can open it any more, and then once more.
        let aside = Path::new(HIDDEN).join("outgoing").join(Uuid::new_v4().to_string());
        self.root.rename(path, &aside)?;
        // Whether somebody writes comes before how it looks, or what they wrote in between would not show.
        let stayed = is_free() && {
            let now = self.root.look(&aside)?;
            is_same(&now) && (seen.in_use || now.stamp.is_like(&before.stamp))
        };
        if !stayed {
            self.put_back(path, |to| self.root.rename(&aside, to)).map_err(io::Error::other)?;
            return Ok(false);
        }
        self.root.remove_file(&aside)?;
        Ok(true)
    }

    /// For signing out: removes a link, a pipe or the like for good. Something else that has its name by now stays.
    pub(super) fn remove_link(&self, path: &Path) -> io::Result<()> {
        let aside = Path::new(HIDDEN).join("outgoing").join(Uuid::new_v4().to_string());
        self.root.rename(path, &aside)?;
        if matches!(self.root.look(&aside)?.kind, Kind::Link | Kind::Special) {
            return self.root.remove_file(&aside);
        }
        self.put_back(path, |to| self.root.rename(&aside, to)).map_err(io::Error::other)
    }

    /// For signing out: how each file among the items looked in the last scan.
    pub(super) fn take_scanned(&self) -> HashMap<PathBuf, Look> {
        std::mem::take(&mut self.state.borrow_mut().scanned)
    }

    /// Looks again until a further change would show, because one within the same step of the clock as the
    /// last does not.
    pub(super) fn settled(&self, look: impl Fn() -> io::Result<Look>) -> io::Result<Look> {
        for _ in 0..10 {
            let now = look()?;
            match age_of(now.stamp.writes) {
                Some(age) if age < CLOCK_STEP => thread::sleep(CLOCK_STEP - age),
                // Older, or the clock was put back since, which says nothing.
                _ => return Ok(now),
            }
        }
        // Somebody writes to it all the time.
        Err(io::ErrorKind::WouldBlock.into())
    }

    /// Finds out what the person did. Takes a second if something seems to be missing.
    pub fn look(&self, is_left_out: impl Fn(&Path, bool) -> bool) -> Result<Changes> {
        self.check()?;
        self.reads.lock().unwrap_or_else(PoisonError::into_inner).clear();
        let mut walk = self.walk()?;
        let gone_first = self.gone(&walk);
        if self.seems_incomplete(&walk) {
            thread::sleep(BETWEEN_LOOKS);
            walk = self.walk()?;
            // The disk may have gone in the middle of it.
            self.check()?;
        }
        Ok(self.changes(&walk, &gone_first, is_left_out))
    }

    /// The items that are nowhere in the folder now.
    fn gone(&self, walk: &Walk) -> HashSet<Uuid> {
        let (notes, state) = (self.notes.borrow(), self.state.borrow());
        // Whether it is in its own place. Another name for the same file, a hard link, can be in its own too.
        let is_settled = |found: &Found| {
            notes.get(&found.path).is_some_and(|it| it.identity == found.look.identity && it.is_dir == found.is_dir())
        };
        let (settled, loose): (Vec<&Found>, Vec<&Found>) = walk.found.iter().partition(|found| is_settled(found));
        let settled: HashSet<&Path> = settled.into_iter().map(|found| found.path.as_path()).collect();
        let loose: HashSet<(Identity, bool)> =
            loose.into_iter().map(|found| (found.look.identity, found.is_dir())).collect();
        notes
            .all()
            .filter(|record| !settled.contains(record.path.as_path()) && !walk.covers(&record.path))
            .chain(state.displaced.values())
            .filter(|record| !loose.contains(&(record.identity, record.is_dir)))
            .map(|record| record.tag.id)
            .collect()
    }

    /// What changed, as of `walk`. Something can be missed while it is moved, so only what was `gone_first`
    /// too, in a walk some time before, is believed to be gone.
    fn changes(
        &self,
        walk: &Walk,
        gone_first: &HashSet<Uuid>,
        is_left_out: impl Fn(&Path, bool) -> bool,
    ) -> Changes {
        let (items, missing) = self.match_up(walk, true);
        let mut state = self.state.borrow_mut();
        let mut notes = self.notes.borrow_mut();
        let mut changes = Changes::default();
        let displaced: Vec<Record> = state.displaced.values().cloned().collect();
        for record in missing.into_iter().chain(displaced) {
            let id = record.tag.id;
            if !gone_first.contains(&id) {
                // The next look tells.
                changes.any = true;
                continue;
            }
            state.displaced.remove(&id);
            if state.seen.contains(&id) {
                changes.deleted.insert(id, record.tag.content_version);
            } else if notes.path_of(id) == Some(&record.path) {
                // Not seen here since this program started, so nobody knows who took it away. It comes back.
                notes.forget(&record.path);
            }
        }
        let folders: HashMap<&Path, Uuid> = items
            .iter()
            .filter(|item| item.is_dir)
            .filter_map(|item| Some((item.path.as_path(), item.tag.as_ref()?.id)))
            .collect();
        changes.any |= !changes.deleted.is_empty()
            || items.iter().any(|item| match &item.tag {
                None => !is_left_out(&item.path, item.is_dir),
                Some(tag) => {
                    let above = item.path.parent().filter(|above| !above.as_os_str().is_empty());
                    item.edited
                        || item.path.file_name().is_none_or(|name| *name != *tag.name)
                        || above.map(|above| folders.get(above).copied()) != tag.parent.map(Some)
                }
            });
        state.seen.extend(items.iter().filter_map(|item| item.tag.as_ref()).map(|tag| tag.id));
        changes
    }

    /// Whether an item is, or just was, in the folder.
    pub fn knows(&self, id: Uuid) -> bool {
        self.notes.borrow().path_of(id).is_some() || self.state.borrow().displaced.contains_key(&id)
    }

    /// Whether something in a folder is not on the server as it is here, going by what the server lists.
    pub fn has_more_than(&self, listed: &HashMap<Uuid, Node>, folder: Uuid) -> bool {
        let notes = self.notes.borrow();
        let Some(top) = notes.path_of(folder) else { return false };
        notes
            .all()
            .filter(|record| record.path.starts_with(top))
            .any(|record| listed.get(&record.tag.id).is_none_or(|node| node.version < record.tag.version))
    }

    /// Once deletions are safely noted elsewhere, the items are forgotten here.
    pub fn forget_deleted(&self, deleted: &HashMap<Uuid, u64>) {
        let mut notes = self.notes.borrow_mut();
        let mut state = self.state.borrow_mut();
        for (id, contents) in deleted {
            state.seen.remove(id);
            state.deleted_contents.insert(*id, *contents);
            if let Some(path) = notes.path_of(*id).map(Path::to_path_buf) {
                notes.forget(&path);
            }
        }
    }

    /// Those deletions that the server does not know about yet.
    pub fn keep_deleted_contents(&self, pending: &HashMap<Uuid, u64>) {
        self.state.borrow_mut().deleted_contents.clone_from(pending);
    }

    fn seems_incomplete(&self, walk: &Walk) -> bool {
        let notes = self.notes.borrow();
        let state = self.state.borrow();
        let at: HashMap<&Path, &Found> = walk.found.iter().map(|found| (found.path.as_path(), found)).collect();
        !state.displaced.is_empty()
            || notes.all().any(|record| {
                !walk.covers(&record.path)
                    && at.get(record.path.as_path()).is_none_or(|found| found.is_dir() != record.is_dir)
            })
    }

    pub fn left_out(&self) -> Vec<(PathBuf, LeftOut)> {
        self.state.borrow().left_out.clone()
    }

    /// From now on, these are not added, though the engine asks for them.
    pub fn leave_away(&self, items: HashSet<Uuid>) {
        self.state.borrow_mut().not_wanted = items;
    }

    /// What could not be done to folders in this run.
    pub fn take_stuck(&self) -> Vec<String> {
        std::mem::take(&mut self.state.borrow_mut().stuck)
    }

    pub fn take_wanted(&self) -> Vec<Node> {
        std::mem::take(&mut self.state.borrow_mut().wanted)
    }

    /// Writes down what is known about the folder.
    pub fn save(&self) -> Result<()> {
        let touched = std::mem::take(&mut self.state.borrow_mut().touched);
        for dir in touched {
            match self.root.settle_dir(&dir) {
                Err(err) if err.kind() == io::ErrorKind::StorageFull => return Err(err.into()),
                // Renamed or gone since.
                _ => {}
            }
        }
        self.notes.borrow_mut().save()
    }

    fn touch(&self, path: &Path) {
        let dir = path.parent().unwrap_or(Path::new("")).to_path_buf();
        self.state.borrow_mut().touched.insert(dir);
    }

    fn note(&self, record: Record) {
        self.state.borrow_mut().seen.insert(record.tag.id);
        self.notes.borrow_mut().set(record);
    }

    /// The notes about a file or folder that is as it was when it was last synced, and that nobody is
    /// writing to.
    fn untouched(&self, path: &Path, tag: &Tag) -> Result<(Record, Look)> {
        let record = self.notes.borrow().get(path).cloned().ok_or_else(later)?;
        let look = self.settled(|| self.root.look(path)).map_err(passing)?;
        let is_dir = look.kind == Kind::Dir;
        if record.tag.id != tag.id || look.identity != record.identity || is_dir != record.is_dir {
            return Err(later());
        }
        if !is_dir {
            let is_open = || self.root.open_file(path).is_ok_and(|file| has_writer(&file));
            if is_open() {
                return Err(later());
            }
            let same = look.stamp == record.stamp() && !record.was_open
                || look.stamp.size == record.stamp().size
                    && record.hash.is_some()
                    && self.hash_of(path, &look) == record.hash;
            if !same || is_open() {
                return Err(later());
            }
        }
        Ok((record, look))
    }

    /// Whether a file that was just taken out of its place is as it was before that.
    fn stayed(&self, before: &Look, now: &Look, file: Option<&fs::File>) -> bool {
        let is_like = |now: &Look| before.identity == now.identity && before.stamp.is_like(&now.stamp);
        // Once more after nobody writes, or what they wrote in between would not show.
        let is_free = |file: &fs::File| !has_writer(file) && self.root.look_at(file).is_ok_and(|now| is_like(&now));
        is_like(now) && file.is_none_or(is_free)
    }

    /// Back to where it was, or beside that if something new is there. Never replaces anything.
    fn put_back(&self, path: &Path, back: impl Fn(&Path) -> io::Result<()>) -> Result<()> {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        let name = safe_name(&name);
        let (stem, ending) = name.rfind('.').filter(|dot| *dot > 0).map_or((&*name, ""), |dot| name.split_at(dot));
        for number in 1..1000 {
            let to = if number == 1 { path.to_path_buf() } else { path.with_file_name(format!("{stem} ({number}){ending}")) };
            match back(&to) {
                Ok(()) => return Ok(()),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
                Err(err) => return Err(err).with_context(|| format!("could not put {} back", path.display())),
            }
        }
        bail!("could not put {} back", path.display())
    }

    fn forget(&self, path: &Path, tag: &Tag) {
        self.touch(path);
        let mut state = self.state.borrow_mut();
        state.seen.remove(&tag.id);
        state.edited.remove(path);
        self.notes.borrow_mut().forget(path);
    }

    /// To the trash of the desktop. If that does not take it, it stays.
    fn throw_away(&self, path: &Path, tag: &Tag) -> Result<()> {
        let (record, before) = self.untouched(path, tag)?;
        match &self.bin {
            Bin::In(home) => self.throw_in(home, path, &before)?,
            // The desktop only takes files from others.
            Bin::Desktop(ask) if record.is_dir => {
                let inside = self.root.open_dir(path).and_then(|dir| self.root.list(&dir)).map_err(passing)?;
                for (name, look) in inside {
                    self.hand_over(ask, &path.join(name), &look)?;
                }
                self.root.remove_dir(path).map_err(passing)?;
            }
            Bin::Desktop(ask) => self.hand_over(ask, path, &before)?,
        }
        self.forget(path, tag);
        Ok(())
    }

    fn throw_in(&self, home: &Path, path: &Path, before: &Look) -> Result<()> {
        let trash = Trash::open(&self.root, home).context("the trash of this computer does not work")?;
        let file = self.root.open_file(path).ok();
        let thrown = trash.throw(&self.root, path).context("the trash of this computer did not take it")?;
        // What is there now, as a program can have put a new file in its place in the last moment.
        let now = trash.look(&self.root, &thrown);
        if let Some(file) = &file
            && !now.is_ok_and(|now| self.stayed(before, &now, Some(file)))
        {
            self.put_back(path, |to| trash.take_back(&self.root, &thrown, to))?;
            return Err(later());
        }
        Ok(())
    }

    /// Asks the desktop to take a file into its trash. Nobody can look into that from here, but a file that
    /// is open can be read wherever it is.
    fn hand_over(&self, ask: &Ask, path: &Path, before: &Look) -> Result<()> {
        const REFUSED: &str = "the trash of this computer did not take it";
        let mut file = self.root.open_file(path).map_err(passing)?;
        if self.root.look_at(&file).map_err(passing)?.identity != before.identity {
            return Err(later());
        }
        // Files that nobody may write to cannot be opened as the desktop wants it.
        let is_protected = before.mode & 0o200 == 0;
        if is_protected {
            fchmod(&file, Mode::from_raw_mode(before.mode | 0o200))?;
        }
        let asked = self
            .root
            .open_at(path, OFlags::RDWR | OFlags::NONBLOCK, Mode::empty())
            .and_then(|open| if self.root.look_at(&open)?.identity == before.identity { ask(open.as_fd()) } else { Ok(()) });
        if is_protected {
            // A snap may only do that if the file is still here.
            let _ = fchmod(&file, Mode::from_raw_mode(before.mode));
        }
        asked.context(REFUSED)?;
        // What is there now is something else, or the desktop took nothing.
        match self.root.look(path) {
            Ok(now) if now.identity == before.identity => bail!(REFUSED),
            Ok(_) => return Err(later()),
            Err(_) => {}
        }
        if self.root.look_at(&file).is_ok_and(|now| before.stamp.is_like(&now.stamp)) {
            return Ok(());
        }
        // It was changed in that very moment, so the changed file comes back as well.
        let aside = Path::new(HIDDEN).join("outgoing").join(Uuid::new_v4().to_string());
        let mut copy = self.root.create_file(&aside)?;
        io::copy(&mut file, &mut copy).and_then(|_| copy.sync_all()).context("could not get a changed file back")?;
        fchmod(&copy, Mode::from_raw_mode(before.mode))?;
        self.put_back(path, |to| self.root.rename(&aside, to))?;
        Err(later())
    }

    /// Whether only such things are left in a folder that are never stored, wherever they are.
    fn has_only_leftovers(&self, path: &Path) -> bool {
        let listed = self.root.open_dir(path).and_then(|dir| self.root.list(&dir));
        listed.is_ok_and(|listed| {
            listed.iter().all(|(name, look)| match look.kind {
                Kind::Link | Kind::Special => matches!(self.bin, Bin::In(_)),
                Kind::File => name.to_str().is_some_and(is_litter),
                Kind::Dir | Kind::OtherDisk => false,
            })
        })
    }

    /// Something else has the name that an item is to get.
    fn taken(&self, path: &Path, err: io::Error) -> anyhow::Error {
        if err.kind() != io::ErrorKind::AlreadyExists {
            return passing(err);
        }
        let is_litter = path.file_name().and_then(|name| name.to_str()).is_some_and(is_litter);
        match self.root.look(path).map(|look| look.kind) {
            Ok(Kind::File | Kind::Dir) if !is_litter && !is_not_for_syncing(path) => later(),
            Ok(_) => anyhow::anyhow!("something that is not synced has this name"),
            Err(_) => later(),
        }
    }
}

impl LocalFolder for HomeFolder {
    fn scan(&self) -> Result<Vec<LocalItem>> {
        let walk = self.walk()?;
        self.check()?;
        let (items, _) = self.match_up(&walk, self.leaving);
        if self.leaving {
            // Only of the items, as nobody judges what is left out.
            let looks: HashMap<&Path, Look> = walk.found.iter().map(|it| (it.path.as_path(), it.look)).collect();
            let files = items.iter().filter(|item| !item.is_dir);
            self.state.borrow_mut().scanned =
                files.filter_map(|item| Some((item.path.clone(), *looks.get(item.path.as_path())?))).collect();
        }
        Ok(items)
    }

    fn stamp(&self, path: &Path) -> Result<Stamp> {
        let look = self.settled(|| self.root.look(path)).map_err(busy)?;
        ensure!(matches!(look.kind, Kind::File | Kind::Dir), "it is not a file any more");
        Ok(look.stamp)
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Read>> {
        if self.is_stopped() {
            return Err(later());
        }
        let file = self.root.open_file(path).map_err(busy)?;
        let look = self.settled(|| self.root.look_at(&file)).map_err(busy)?;
        let is_recent = age_of(look.stamp.modified.max(look.stamp.writes)).is_some_and(|age| age < STILL_SAVING);
        let was_open = has_writer(&file);
        if is_recent && was_open {
            return Err(later());
        }
        let told = ReadOnce { identity: look.identity, stamp: look.stamp, hash: String::new(), was_open };
        Ok(Box::new(Hashing {
            file,
            path: path.to_path_buf(),
            told,
            len: 0,
            hasher: blake3::Hasher::new(),
            reads: self.reads.clone(),
            stop: self.stop.clone(),
        }))
    }

    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        if self.state.borrow().not_wanted.contains(&node.id) {
            return Ok(());
        }
        let taken = |err| self.taken(path, err);
        if node.is_dir() {
            ensure!(!is_not_for_syncing(path), "this name is used by the program itself");
            // Which rights it gets is up to the settings of the person, as for any new folder.
            self.root.make_dir(path, 0o777).map_err(taken)?;
            let look = self.root.look(path).map_err(passing)?;
            self.touch(path);
            self.note(Record::new(path, &look, tag, None));
            return Ok(());
        }
        let Some(ready) = self.take_ready(node) else {
            self.state.borrow_mut().wanted.push(node.clone());
            return Err(later());
        };
        let staged = incoming(node);
        let file = self.ready_file(&staged, &ready)?;
        fchmod(&file, Mode::from_raw_mode(usual_mode()))?;
        self.root.rename(&staged, path).map_err(taken)?;
        self.placed(path, tag, &ready, &file, node);
        Ok(())
    }

    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        let (_, before) = self.untouched(path, tag)?;
        let Some(ready) = self.take_ready(node) else {
            self.state.borrow_mut().wanted.push(node.clone());
            return Err(later());
        };
        let staged = incoming(node);
        let file = self.ready_file(&staged, &ready)?;
        fchmod(&file, Mode::from_raw_mode(before.mode))?;
        // What is there after a power cut in the next moments is not taken for a finished download.
        let aside = Path::new(HIDDEN).join("outgoing").join(Uuid::new_v4().to_string());
        self.root.rename(&staged, &aside)?;
        let old = self.root.open_file(path);
        if let Err(err) = self.root.swap(&aside, path) {
            let _ = self.root.remove_file(&aside);
            return Err(passing(err));
        }
        let stayed = self.root.look(&aside).is_ok_and(|now| self.stayed(&before, &now, old.as_ref().ok()));
        if !stayed {
            // It was changed in that very moment, so it goes back, and both versions are kept.
            let is_new = |path: &Path| self.root.look(path).is_ok_and(|now| now.identity == ready.identity);
            if is_new(path) {
                let _ = self.root.swap(&aside, path);
            }
            // Unless a program has written to the new version as well.
            if self.root.look(&aside).is_ok_and(|now| self.stayed(&ready, &now, Some(&file))) {
                self.root.remove_file(&aside)?;
            } else {
                // The program has saved once more, or the file was deleted.
                self.put_back(path, |to| self.root.rename(&aside, to))?;
            }
            return Err(later());
        }
        self.placed(path, tag, &ready, &file, node);
        self.root.remove_file(&aside)?;
        Ok(())
    }

    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()> {
        let known = self.notes.borrow().get(path).cloned();
        let look = self.root.look(path);
        let Some(stamp) = stamp else {
            // It keeps what is known about its contents, and with that whether it is edited.
            let record = match known {
                Some(known) if known.tag.id == tag.id || look.as_ref().is_ok_and(|it| it.identity == known.identity) => {
                    Record { tag: tag.clone(), ..known }
                }
                _ => {
                    let look = look.map_err(passing)?;
                    ensure!(matches!(look.kind, Kind::File | Kind::Dir), "it is not a file any more");
                    let mut record = Record::new(path, &look, tag, None);
                    if !record.is_dir {
                        record.set_stamp(Stamp { size: 0, modified: 0, writes: 0 });
                    }
                    record
                }
            };
            self.note(record);
            return Ok(());
        };
        // What was read is what was stored, also if there is another file by now, or none.
        let read = self.reads.lock().unwrap_or_else(PoisonError::into_inner).remove(path);
        let (identity, hash, was_open) = match read {
            Some(read) if read.stamp == stamp => (read.identity, Some(read.hash), read.was_open),
            // It was saved again after it was read, so nobody knows whether these are the same contents.
            Some(_) => return Err(later()),
            None => match look {
                Ok(look) if look.kind == Kind::File && look.stamp == stamp => (look.identity, None, false),
                Ok(_) => return Err(later()),
                Err(err) => return Err(err.into()),
            },
        };
        let look = Look { kind: Kind::File, identity, stamp, modified: 0, mode: 0 };
        self.note(Record { was_open, ..Record::new(path, &look, tag, hash) });
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        let record = self.notes.borrow().get(from).cloned().ok_or_else(later)?;
        let before = self.settled(|| self.root.look(from)).map_err(passing)?;
        if (before.kind == Kind::Dir) != record.is_dir {
            return Err(later());
        }
        self.root.rename(from, to).map_err(|err| self.taken(to, err))?;
        self.touch(from);
        self.touch(to);
        let mut notes = self.notes.borrow_mut();
        notes.move_tree(from, to);
        // Renaming counts as a change to the file, though not to its contents.
        if !record.is_dir
            && before.identity == record.identity
            && before.stamp == record.stamp()
            && let Ok(after) = self.root.look(to)
            && after.identity == before.identity
            && after.stamp.is_like(&before.stamp)
        {
            let mut record = Record { path: to.to_path_buf(), ..record };
            record.set_stamp(after.stamp);
            notes.set(record);
        }
        Ok(())
    }

    /// Only for what is stored and stays stored, or for folders with nothing in them.
    fn remove(&self, path: &Path, tag: &Tag) -> Result<()> {
        let (record, before) = self.untouched(path, tag)?;
        if record.is_dir {
            return match self.root.remove_dir(path) {
                Ok(()) => {
                    self.forget(path, tag);
                    Ok(())
                }
                Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty && self.has_only_leftovers(path) => {
                    self.throw_away(path, tag)
                }
                Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty => {
                    // Unless that is about to go too, or to be stored.
                    let is_known = |record: &Record| record.path != path && record.path.starts_with(path);
                    if !self.notes.borrow().all().any(is_known) {
                        let what = format!("could not remove {}: there is something in it that is not stored", path.display());
                        self.state.borrow_mut().stuck.push(what);
                    }
                    bail!("there is something in it that is not stored")
                }
                Err(err) => Err(passing(err)),
            };
        }
        let file = self.root.open_file(path).map_err(passing)?;
        let aside = Path::new(HIDDEN).join("outgoing").join(Uuid::new_v4().to_string());
        self.root.rename(path, &aside).map_err(passing)?;
        let now = self.root.look(&aside)?;
        if !self.stayed(&before, &now, Some(&file)) {
            self.put_back(path, |to| self.root.rename(&aside, to))?;
            return Err(later());
        }
        self.forget(path, tag);
        Ok(self.root.remove_file(&aside)?)
    }

    fn recycle(&self, path: &Path, tag: &Tag) -> Result<()> {
        let is_dir = self.notes.borrow().get(path).is_some_and(|record| record.is_dir);
        // An empty folder is nothing that anybody would want back.
        if is_dir { self.remove(path, tag) } else { self.throw_away(path, tag) }
    }

    fn mark_edited(&self, path: &Path) -> Result<()> {
        let known = self.notes.borrow().get(path).cloned().context("not a synced item")?;
        let mut record = Record { hash: None, ..known };
        record.set_stamp(Stamp { size: 0, modified: 0, writes: 0 });
        self.note(record);
        Ok(())
    }

    fn is_here(&self, path: &Path) -> bool {
        // When signing out, what is not here was only moved just now, and that says nothing about the vault.
        self.leaving || self.root.look(path).is_ok_and(|look| look.kind == Kind::File)
    }

    fn deleted_contents(&self, id: Uuid) -> Option<u64> {
        self.state.borrow().deleted_contents.get(&id).copied()
    }

    fn never_shows(&self, folder: &Node) -> bool {
        let above = Path::new(if folder.parent.is_none() { "" } else { "folder" });
        is_not_for_syncing(&above.join(&folder.name))
    }

    fn removed_by_user(&self, id: Uuid) -> bool {
        self.knows(id)
    }

    /// Here, an item that was overwritten still has its tag.
    fn lost_tag(&self, _: &Path) -> Option<Tag> {
        None
    }

    fn saved_at(&self, path: &Path) -> Option<i64> {
        Some(self.root.look(path).ok()?.modified)
    }
}

impl HomeFolder {
    fn take_ready(&self, node: &Node) -> Option<Look> {
        self.downloads.borrow().as_ref()?.take_ready(node)
    }

    /// The complete download, if it still is what was checked.
    fn ready_file(&self, staged: &Path, ready: &Look) -> Result<fs::File> {
        let file = self.root.open_file(staged).map_err(passing)?;
        let now = self.root.look_at(&file)?;
        if now.identity != ready.identity || !now.stamp.is_like(&ready.stamp) {
            return Err(later());
        }
        Ok(file)
    }

    fn placed(&self, path: &Path, tag: &Tag, ready: &Look, file: &fs::File, node: &Node) {
        self.touch(path);
        // Its time of change moved on when it was renamed. Unless somebody has written to it already.
        let now = self.root.look_at(file).ok().filter(|now| now.stamp.is_like(&ready.stamp));
        let look = now.unwrap_or(*ready);
        self.note(Record::new(path, &look, tag, node.blake3_hash().map(str::to_string)));
        self.state.borrow_mut().edited.remove(path);
    }
}

/// Reads a file and remembers the hash of its contents.
struct Hashing {
    file: fs::File,
    path: PathBuf,
    told: ReadOnce,
    len: u64,
    hasher: blake3::Hasher,
    reads: Reads,
    stop: Arc<AtomicBool>,
}

impl Read for Hashing {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if self.stop.load(Ordering::Acquire) {
            return Err(io::Error::other("asked to stop"));
        }
        let count = self.file.read(buffer)?;
        self.hasher.update(&buffer[..count]);
        self.len += count as u64;
        if self.len >= self.told.stamp.size {
            let mut reads = self.reads.lock().unwrap_or_else(PoisonError::into_inner);
            if self.len == self.told.stamp.size {
                let hash = self.hasher.finalize().to_hex().to_string();
                reads.insert(self.path.clone(), ReadOnce { hash, ..self.told.clone() });
            } else {
                reads.remove(&self.path);
            }
        }
        Ok(count)
    }
}

/// How long ago that was, or `None` if it is in the future.
fn age_of(nanos: u64) -> Option<Duration> {
    let then = u64::try_from(nanos.cast_signed()).ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    now.checked_sub(Duration::from_nanos(then))
}

/// Another program has a claim on the file, or writes to it all the time.
fn busy(err: io::Error) -> anyhow::Error {
    if err.kind() == io::ErrorKind::WouldBlock { later() } else { err.into() }
}

/// Something that another program did in the same moment is not a problem, and the next run sees it.
fn passing(err: io::Error) -> anyhow::Error {
    match err.raw_os_error() {
        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP | libc::EAGAIN | libc::EBUSY | libc::ETXTBSY) => later(),
        _ => err.into(),
    }
}

/// Whether `new` is what programs call the old version of `old` while they save, or keep it as.
fn is_backup_of(new: &Path, old: &Path) -> bool {
    let (Some(name), Some(before)) = (new.file_name().and_then(|n| n.to_str()), old.file_name().and_then(|n| n.to_str()))
    else {
        return false;
    };
    if new.parent() != old.parent() {
        return false;
    }
    let stem = before.rfind('.').filter(|dot| *dot > 0).map_or(before, |dot| &before[..dot]);
    is_litter(name)
        || [".bak", ".old", ".orig", ".backup"].iter().any(|ending| {
            name.strip_suffix(ending).is_some_and(|rest| rest == before || rest == stem)
        })
}

/// Names of files that programs on Linux leave around, besides those that no computer stores.
pub const LITTER: [&str; 9] =
    ["*~", ".goutputstream-*", "*.swp", "*.swx", ".*.kate-swp", "#*#", ".#*", ".nfs*", ".fuse_hidden*"];

/// Whether a name is taken by this program, at any depth, or by the trash of a disk, at the top.
pub fn is_not_for_syncing(path: &Path) -> bool {
    let name = path.file_name().and_then(|name| name.to_str()).unwrap_or_default();
    let is_number = |person: &str| person.bytes().all(|it| it.is_ascii_digit());
    let is_trash = name == ".Trash" || name.strip_prefix(".Trash-").is_some_and(is_number);
    name == HIDDEN || is_trash && path.parent().is_none_or(|above| above.as_os_str().is_empty())
}

fn is_litter(name: &str) -> bool {
    let is_ours = LITTER.iter().any(|pattern| match pattern.split_once('*') {
        Some((start, end)) => {
            // `.*.kate-swp` and `#*#` have something on both sides.
            name.len() >= start.len() + end.len() && name.starts_with(start) && name.ends_with(end)
        }
        None => name == *pattern,
    });
    is_ours || is_builtin_name(name) || is_ignored(name) || [".directory", ".DS_Store"].contains(&name)
}

#[cfg(test)]
mod tests {
    use std::os::{
        fd::{AsRawFd, BorrowedFd},
        unix::fs::PermissionsExt,
    };

    use super::*;

    struct Home {
        dir: tempfile::TempDir,
        folder: HomeFolder,
    }

    impl Home {
        fn new() -> Self {
            Self::in_dir(tempfile::tempdir().unwrap())
        }

        fn in_dir(dir: tempfile::TempDir) -> Self {
            let bin = Bin::In(dir.path().to_path_buf());
            Self::with(dir, bin)
        }

        /// With a desktop that moves what it gets to `bin`, and does something else right after that.
        fn with_desktop(then: impl Fn(&Path) + Send + 'static) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let to = dir.path().join("bin");
            fs::create_dir(&to).unwrap();
            let ask = move |file: BorrowedFd<'_>| {
                let flags = rustix::fs::fcntl_getfl(file)?;
                assert!(flags.contains(OFlags::RDWR), "{flags:?}");
                let from = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
                let to = to.join(from.file_name().unwrap());
                fs::rename(from, &to)?;
                then(&to);
                Ok(())
            };
            Self::with(dir, Bin::Desktop(Box::new(ask)))
        }

        fn with(dir: tempfile::TempDir, bin: Bin) -> Self {
            let drive = dir.path().join("drive");
            prepare(&drive, "vault").unwrap();
            let root = Root::open(&drive).unwrap();
            let folder = HomeFolder::open(root, "vault", &dir.path().join("notes"), bin).unwrap();
            Self { dir, folder }
        }

        fn at(&self, path: &str) -> PathBuf {
            self.dir.path().join("drive").join(path)
        }

        fn tag(path: &str, id: u128) -> Tag {
            let name = path.rsplit('/').next().unwrap().to_string();
            Tag { id: Uuid::from_u128(id), version: 1, content_version: 1, parent: None, name }
        }

        /// Reads a file or takes a folder as the engine does, and notes that it is synced.
        fn sync(&self, path: &str, id: u128) -> Result<()> {
            let tag = Self::tag(path, id);
            let path = Path::new(path);
            if self.at(path.to_str().unwrap()).is_dir() {
                return self.folder.mark_synced(path, &tag, None);
            }
            let stamp = self.folder.stamp(path)?;
            io::copy(&mut self.folder.open(path)?, &mut io::sink())?;
            self.folder.mark_synced(path, &tag, Some(stamp))
        }

        fn edited(&self) -> Vec<String> {
            let items = self.folder.scan().unwrap();
            items.into_iter().filter(|it| it.edited).map(|it| it.path.display().to_string()).collect()
        }
    }

    #[test]
    fn the_desktop_takes_what_was_deleted_elsewhere() {
        let home = Home::with_desktop(|_| {});
        for (path, mode) in [("a.txt", 0o644), ("closed.txt", 0o444)] {
            fs::write(home.at(path), path).unwrap();
            fs::set_permissions(home.at(path), fs::Permissions::from_mode(mode)).unwrap();
            home.sync(path, 1).unwrap();
            home.folder.recycle(Path::new(path), &Home::tag(path, 1)).unwrap();
            let bin = home.dir.path().join("bin").join(path);
            assert!(!home.at(path).exists());
            assert_eq!(fs::read(&bin).unwrap(), path.as_bytes());
            assert_eq!(fs::metadata(&bin).unwrap().permissions().mode() & 0o777, mode);
        }

        // A folder goes once nothing is in it that anybody made, and stays with a link in it.
        for name in ["Work", "Linked"] {
            fs::create_dir(home.at(name)).unwrap();
            fs::write(home.at(name).join(format!("{name}~")), "old").unwrap();
        }
        std::os::unix::fs::symlink("/", home.at("Linked/link")).unwrap();
        for (id, name) in ["Work", "Linked"].into_iter().enumerate() {
            home.sync(name, 5 + id as u128).unwrap();
            let done = home.folder.recycle(Path::new(name), &Home::tag(name, 5 + id as u128));
            assert_eq!((done.is_ok(), home.at(name).exists()), (name == "Work", name != "Work"));
        }
        assert_eq!(fs::read(home.dir.path().join("bin/Work~")).unwrap(), b"old");
        assert!(home.at("Linked/Linked~").exists() && home.folder.take_stuck().len() == 1);
    }

    #[test]
    fn what_changes_while_the_desktop_takes_it_comes_back() {
        let home = Home::with_desktop(|taken| fs::write(taken, "changed at the last moment").unwrap());
        fs::write(home.at("a.txt"), "stored").unwrap();
        home.sync("a.txt", 1).unwrap();
        assert!(home.folder.recycle(Path::new("a.txt"), &Home::tag("a.txt", 1)).is_err());
        assert_eq!(fs::read(home.at("a.txt")).unwrap(), b"changed at the last moment");
        assert_eq!(home.edited(), ["a.txt"]);
        assert_eq!(fs::read_dir(home.at(HIDDEN).join("outgoing")).unwrap().count(), 0);
    }

    #[test]
    fn what_the_desktop_does_not_take_stays() {
        for says_yes in [false, true] {
            let ask = move |_: BorrowedFd<'_>| if says_yes { Ok(()) } else { Err(io::Error::other("no")) };
            let home = Home::with(tempfile::tempdir().unwrap(), Bin::Desktop(Box::new(ask)));
            fs::write(home.at("a.txt"), "stored").unwrap();
            home.sync("a.txt", 1).unwrap();
            let err = home.folder.recycle(Path::new("a.txt"), &Home::tag("a.txt", 1)).unwrap_err();
            assert!(format!("{err:#}").contains("the trash of this computer"), "{err:#}");
            assert_eq!(fs::read(home.at("a.txt")).unwrap(), b"stored");
        }
    }

    #[test]
    fn a_save_while_a_file_is_linked_is_not_taken_for_synced() {
        let home = Home::new();
        let path = Path::new("plan.txt");
        let tag = Tag { id: Uuid::nil(), version: 1, content_version: 1, parent: None, name: "plan.txt".into() };
        for way in ["written over", "a new file in its place"] {
            fs::write(home.at("plan.txt"), "stored").unwrap();
            // The engine compares the contents first, and looks at the file after that.
            io::copy(&mut home.folder.open(path).unwrap(), &mut io::sink()).unwrap();
            if way == "written over" {
                fs::write(home.at("plan.txt"), "newer!").unwrap();
            } else {
                fs::write(home.at("new"), "newer!").unwrap();
                fs::rename(home.at("new"), home.at("plan.txt")).unwrap();
            }
            let stamp = home.folder.stamp(path).unwrap();
            assert!(home.folder.mark_synced(path, &tag, Some(stamp)).is_err(), "{way}");
        }
    }

    #[test]
    fn what_is_missed_once_is_not_deleted() {
        let home = Home::new();
        for name in ["a.txt", "b.txt"] {
            fs::write(home.at(name), name).unwrap();
        }
        home.sync("a.txt", 1).unwrap();
        home.sync("b.txt", 2).unwrap();
        // One is deleted before both walks, and the other one is only not met in the second.
        fs::remove_file(home.at("a.txt")).unwrap();
        let first = home.folder.gone(&home.folder.walk().unwrap());
        fs::rename(home.at("b.txt"), home.dir.path().join("b.txt")).unwrap();
        let changes = home.folder.changes(&home.folder.walk().unwrap(), &first, |_, _| false);
        assert_eq!(changes.deleted.into_keys().collect::<Vec<_>>(), [Uuid::from_u128(1)]);
        assert!(changes.any && home.folder.knows(Uuid::from_u128(2)));
        fs::rename(home.dir.path().join("b.txt"), home.at("c.txt")).unwrap();
        home.folder.forget_deleted(&HashMap::from([(Uuid::from_u128(1), 1)]));
        let changes = home.folder.look(|_, _| false).unwrap();
        assert!(changes.deleted.is_empty() && home.folder.knows(Uuid::from_u128(2)));
    }

    #[test]
    fn one_of_two_names_for_a_file_can_be_deleted() {
        let home = Home::new();
        fs::write(home.at("a.txt"), "x").unwrap();
        fs::hard_link(home.at("a.txt"), home.at("b.txt")).unwrap();
        home.sync("a.txt", 1).unwrap();
        home.sync("b.txt", 2).unwrap();
        home.folder.look(|_, _| false).unwrap();
        fs::remove_file(home.at("a.txt")).unwrap();
        let changes = home.folder.look(|_, _| false).unwrap();
        assert_eq!(changes.deleted.keys().copied().collect::<Vec<_>>(), [Uuid::from_u128(1)]);
        home.folder.forget_deleted(&changes.deleted);
        assert!(!home.folder.look(|_, _| false).unwrap().any);
    }

    #[test]
    fn exchanging_two_items_by_hand_keeps_both() {
        let home = Home::new();
        fs::create_dir(home.at("site")).unwrap();
        fs::create_dir(home.at("site-new")).unwrap();
        fs::write(home.at("report.txt"), "old").unwrap();
        fs::write(home.at("draft.txt"), "new").unwrap();
        for (path, id) in [("site", 1), ("site-new", 2), ("report.txt", 3), ("draft.txt", 4)] {
            home.sync(path, id).unwrap();
        }
        home.folder.look(|_, _| false).unwrap();
        for (from, to) in [("site", "site.old"), ("site-new", "site"), ("report.txt", "report.bak"), ("draft.txt", "report.txt")] {
            fs::rename(home.at(from), home.at(to)).unwrap();
        }
        // Also when the engine is the first to see it.
        home.folder.scan().unwrap();
        assert!(home.folder.look(|_, _| false).unwrap().deleted.is_empty());
        let items = home.folder.scan().unwrap();
        let ids: HashMap<PathBuf, u128> = items.into_iter().map(|it| (it.path, it.tag.unwrap().id.as_u128())).collect();
        let expected = [("site.old", 1), ("site", 2), ("report.bak", 3), ("report.txt", 4)];
        assert_eq!(ids, expected.into_iter().map(|(path, id)| (path.into(), id)).collect());
        assert!(home.folder.state.borrow().displaced.is_empty());
    }

    #[test]
    fn a_replaced_item_that_turns_up_again_is_not_deleted() {
        let home = Home::new();
        for name in ["a.txt", "b.txt"] {
            fs::write(home.at(name), name).unwrap();
        }
        home.sync("a.txt", 1).unwrap();
        home.sync("b.txt", 2).unwrap();
        // While the engine works: b takes the place of a, which is on its way to another name.
        fs::rename(home.at("a.txt"), home.dir.path().join("a.txt")).unwrap();
        fs::rename(home.at("b.txt"), home.at("a.txt")).unwrap();
        home.folder.scan().unwrap();
        fs::rename(home.dir.path().join("a.txt"), home.at("z.txt")).unwrap();
        let changes = home.folder.look(|_, _| false).unwrap();
        assert!(changes.deleted.is_empty());
        let places: HashMap<Uuid, PathBuf> =
            home.folder.scan().unwrap().into_iter().map(|it| (it.tag.unwrap().id, it.path)).collect();
        assert_eq!(places[&Uuid::from_u128(1)], Path::new("z.txt"));
        assert_eq!(places[&Uuid::from_u128(2)], Path::new("a.txt"));
    }

    #[test]
    fn a_write_through_memory_that_shows_no_new_time_is_found() {
        // In a container, `/tmp` is on layered disks, which do not tell who writes through memory.
        let home = Home::in_dir(tempfile::tempdir_in("/dev/shm").unwrap());
        fs::write(home.at("data"), [b'-'; 4096]).unwrap();
        let file = fs::OpenOptions::new().read(true).write(true).open(home.at("data")).unwrap();
        // SAFETY: the mapping is as large as the file, and only this test uses it.
        let memory = unsafe {
            let flags = libc::PROT_READ | libc::PROT_WRITE;
            let start = libc::mmap(std::ptr::null_mut(), 4096, flags, libc::MAP_SHARED, file.as_raw_fd(), 0);
            assert_ne!(start, libc::MAP_FAILED);
            std::slice::from_raw_parts_mut(start.cast::<u8>(), 4096)
        };
        drop(file);
        memory[0] = b'1';
        // The program counts as done after a while, though it still has the file.
        let old = SystemTime::now() - Duration::from_secs(60);
        fs::File::open(home.at("data")).unwrap().set_modified(old).unwrap();
        assert!(home.sync("data", 1).is_err(), "it was changed a moment ago");
        thread::sleep(STILL_SAVING);
        home.sync("data", 1).unwrap();
        assert!(home.edited().is_empty());
        memory[0] = b'2';
        // SAFETY: nothing uses it after this.
        unsafe { libc::munmap(memory.as_mut_ptr().cast(), 4096) };
        assert_eq!(home.edited(), ["data"]);
        home.sync("data", 1).unwrap();
        assert!(home.edited().is_empty());
    }

    #[test]
    fn a_closed_folder_with_another_name_keeps_what_is_in_it() {
        let home = Home::new();
        fs::create_dir_all(home.at("Closed/In")).unwrap();
        fs::write(home.at("Closed/In/secret.txt"), "x").unwrap();
        for (path, id) in [("Closed", 1), ("Closed/In", 2), ("Closed/In/secret.txt", 3)] {
            home.sync(path, id).unwrap();
        }
        home.folder.look(|_, _| false).unwrap();
        let rights = |path: &str, mode| fs::set_permissions(home.at(path), std::os::unix::fs::PermissionsExt::from_mode(mode));
        for (name, mode) in [("Other", 0o000), ("Again", 0o755)] {
            let before = if name == "Other" { "Closed" } else { "Other" };
            fs::rename(home.at(before), home.at(name)).unwrap();
            rights(name, mode).unwrap();
            let changes = home.folder.look(|_, _| false).unwrap();
            assert!(changes.deleted.is_empty(), "{name}");
            let paths: HashSet<PathBuf> = home.folder.scan().unwrap().into_iter().map(|it| it.path).collect();
            let expected = ["", "/In", "/In/secret.txt"].map(|rest| PathBuf::from(format!("{name}{rest}")));
            assert_eq!(paths, HashSet::from(expected));
        }
        // Another folder takes its name at the same time.
        fs::create_dir(home.at("Z")).unwrap();
        home.sync("Z", 4).unwrap();
        home.folder.look(|_, _| false).unwrap();
        for name in ["Again.old", "B"] {
            rights("Again", 0o000).unwrap();
            fs::rename(home.at("Again"), home.at(name)).unwrap();
            fs::rename(home.at("Z"), home.at("Again")).unwrap();
            assert!(home.folder.look(|_, _| false).unwrap().deleted.is_empty());
            let items = home.folder.scan().unwrap();
            let ids: HashMap<PathBuf, u128> =
                items.into_iter().map(|it| (it.path, it.tag.map_or(0, |tag| tag.id.as_u128()))).collect();
            let expected = [("Again", 4), (name, 1), (&*format!("{name}/In"), 2), (&*format!("{name}/In/secret.txt"), 3)];
            assert_eq!(ids, expected.into_iter().map(|(path, id)| (path.into(), id)).collect());
            fs::rename(home.at("Again"), home.at("Z")).unwrap();
            rights(name, 0o755).unwrap();
            fs::rename(home.at(name), home.at("Again")).unwrap();
            assert!(home.folder.look(|_, _| false).unwrap().deleted.is_empty());
        }

        // One that this program does not enter at all.
        fs::rename(home.at("Again"), home.at("x")).unwrap();
        fs::create_dir(home.at("Again")).unwrap();
        fs::rename(home.at("x"), home.at("Again").join(HIDDEN)).unwrap();
        assert!(home.folder.look(|_, _| false).unwrap().deleted.is_empty());
    }
}
