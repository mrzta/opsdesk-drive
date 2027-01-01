//! Signing out: the synced folder goes from this computer, with everything in it.
//!
//! By then nothing syncs it any more. First somebody looks: every file that is there is either confirmed by the
//! server as it is here, or named, so that the person can be asked. What was seen is written down, and only that
//! is removed, as long as it still is as it was. Whatever is new or changed since stays, and is named in turn.
//!
//! The notes about the folder are only read here, so nothing of this ever counts as deleted by the person. Being
//! stopped at any moment does no harm: the next try goes on, and if the person decides otherwise, what is missing
//! comes back from the server.

use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    fs, io,
    os::{
        fd::AsRawFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::PermissionsExt,
        },
    },
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use rustix::fs::{Mode, OFlags};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    files::{has_writer, mount_of, Identity, Kind, Look, Root},
    folder::{vault_of, HomeFolder, CLOCK_STEP, HIDDEN, MARK},
    mirror::{claim, Locks},
};
use crate::{
    engine::Stamp,
    freshness::{self, FreshnessError, Shown},
    leave,
    vault::{Node, Vault},
};

/// Programs can put new files in a folder while it is being emptied.
const ROUNDS: usize = 5;
/// In the folder for what is remembered: what was seen, and that removing it has begun.
const SEEN: &str = "seen-to-leave";
const BEGUN: &str = "leaving";

/// What is in the folder and not safely stored, as far as anybody can tell.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Nobody could confirm that these are stored as they are here.
    pub only_here: Vec<PathBuf>,
    /// These are stored, but another program has them open and may be about to change them.
    pub in_use: Vec<PathBuf>,
}

/// What is still in the folder.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Left {
    /// For the next [`Leaving::remove`], once the person has agreed to lose what changed.
    pub pass: Option<Uuid>,
    /// These are new or were changed since somebody looked.
    pub changed: Vec<PathBuf>,
    /// Linux did not let them be removed, or they are on another disk.
    pub stuck: Vec<PathBuf>,
}

/// Files that may go, with how each looked, and nothing that says what they are called.
#[derive(Default, Serialize, Deserialize)]
struct Seen {
    /// Whoever wants them removed has to know this, so that nobody takes an older list for the one that the
    /// person was asked about.
    pass: Uuid,
    files: Vec<(Identity, (u64, u64, u64), bool)>,
    /// Folders that could not be entered. Whoever agreed to lose them agreed to lose what was in them.
    closed: Vec<Identity>,
    /// When, in billionths of a second since 1970.
    at: u64,
}

impl Seen {
    fn now() -> Self {
        // Linux notes times in steps, and with the last one that has passed.
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().saturating_sub(CLOCK_STEP);
        Self { pass: Uuid::new_v4(), at: u64::try_from(now.as_nanos()).unwrap_or(0), ..Self::default() }
    }

    fn add(&mut self, look: &Look, in_use: bool) {
        let Stamp { size, modified, writes } = look.stamp;
        self.files.push((look.identity, (size, modified, writes), in_use));
    }
}

/// What the person knows about, and may go.
#[derive(Default)]
struct Agreed {
    files: HashMap<Identity, AsSeen>,
    /// Those that went already.
    gone: HashSet<Identity>,
}

impl Agreed {
    /// How a file has to be if it is to go. `None` if nobody knew about it.
    fn about(&self, look: &Look) -> Option<AsSeen> {
        let seen = *self.files.get(&look.identity)?;
        // Of a file with two names, the other one is changed by removing the first.
        let is_other_name = self.gone.contains(&look.identity) && seen.stamp.is_like(&look.stamp);
        Some(if is_other_name { AsSeen { stamp: look.stamp, ..seen } } else { seen })
    }
}

/// A file as it was when somebody looked.
#[derive(Clone, Copy)]
pub(super) struct AsSeen {
    pub stamp: Stamp,
    /// Another program had it open already, which the person knows. Then it goes with whatever that writes.
    pub in_use: bool,
}

/// All that is in the folder.
#[derive(Default)]
struct Inside {
    files: Vec<(PathBuf, Look)>,
    links: Vec<PathBuf>,
    /// Those above come first.
    dirs: Vec<(PathBuf, Look)>,
    /// These cannot be entered.
    closed: Vec<(PathBuf, Identity)>,
    foreign: Vec<PathBuf>,
}

/// What the vault has now. `None` if that is older than what this computer has seen, or if it is not settled
/// yet what happens after such a thing.
pub fn stored_now(vault: &Vault, state: &Path) -> Result<Option<HashMap<Uuid, Node>>> {
    if state.join("went-back").exists() {
        return Ok(None);
    }
    if state.is_dir() {
        match freshness::check_older_keys(state, vault.current_key(), vault.older_keys() > 0) {
            Err(FreshnessError::KeysLeftOut) => return Ok(None),
            checked => checked?,
        }
    }
    let (change, history) = vault.history()?;
    let (stored, _) = vault.list()?;
    let seen: Vec<_> = stored.values().map(|node| (node.id, node.version)).collect();
    let freshness = vault.freshness(state.join("freshness.bin"), beside(state))?;
    let shown = Shown { change, history, older_keys: vault.older_keys(), items: &seen };
    Ok(freshness.check(shown).is_none().then_some(stored))
}

/// Where something is noted about a shared folder that must not depend on the keys which the server gives for it. The
/// name of `state` does.
pub(super) fn beside(state: &Path) -> &Path {
    state.parent().unwrap_or(state)
}

/// Whether removing a folder has begun here, so that it is no wonder if the folder is gone.
pub fn has_begun(state: &Path) -> bool {
    state.join(BEGUN).exists()
}

/// Where a folder really was that is being removed, if the person had put it elsewhere, with a link to it.
pub fn real_place(state: &Path) -> Option<PathBuf> {
    let place = fs::read(state.join(BEGUN)).ok().filter(|place| !place.is_empty())?;
    Some(OsString::from_vec(place).into())
}

/// The folder stays after all. Nobody has agreed to anything any more.
pub fn stays(state: &Path) {
    let _ = fs::remove_file(state.join(BEGUN));
    let _ = fs::remove_file(state.join(SEEN));
}

/// Removes what is remembered about a folder, which has the names of files in it. The sealed notes about how
/// new the server was stay, to protect the next sign-in.
pub fn forget(state: &Path) -> io::Result<()> {
    let entries = match fs::read_dir(state) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
        entries => entries?,
    };
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name();
        let stays = |name: &str| name == "freshness.bin" || name.starts_with("older-keys-");
        if !name.to_str().is_some_and(stays) {
            fs::remove_file(entry.path())?;
        }
    }
    Ok(())
}

/// A synced folder that is about to go.
pub struct Leaving {
    folder: HomeFolder,
    state: PathBuf,
    _locks: Locks,
}

impl Leaving {
    /// `None` if there is no such folder. One that may not be the right one is a [`super::FolderProblem`].
    ///
    /// Waits as long as `patience` for others to be done with it, such as another copy of this, if the app was
    /// closed in the middle and opened again.
    pub fn open(folder: &Path, vault: &str, state: &Path, patience: Duration) -> Result<Option<Self>> {
        if fs::metadata(folder).is_err_and(|err| err.kind() == io::ErrorKind::NotFound) {
            return Ok(None);
        }
        let (root, locks) = claim(folder, state, patience)?;
        // Without that, an empty folder is one where a disk is missing.
        if has_begun(state) && vault_of(folder).is_none() && is_as_good_as_gone(&root)? {
            // Stopped in the last moment.
            let _ = root.remove_dir(Path::new(HIDDEN));
            remove_itself(&root);
            return Ok(None);
        }
        let folder = HomeFolder::open_to_leave(root, vault, &state.join("notes"))?;
        Ok(Some(Self { folder, state: state.to_path_buf(), _locks: locks }))
    }

    /// Finds out what would be lost, and writes down what is there. Removes nothing. `stored` is what the vault
    /// has now. Without it, nobody can tell what would be lost, and the person has to know that. The number is for
    /// [`Self::remove`].
    pub fn look(&self, stored: Option<&HashMap<Uuid, Node>>) -> Result<(Found, Uuid)> {
        stays(&self.state);
        // First, so that a change from now on shows, also one that happens while this looks.
        let mut seen = Seen::now();
        let inside = self.inside()?;
        seen.closed = inside.closed.iter().map(|(_, identity)| *identity).collect();
        let mut found = Found::default();
        let confirmed = stored.map(|stored| self.confirmed(stored, &inside)).transpose()?;
        self.folder.check()?;
        for (path, look) in &inside.files {
            let in_use = self.is_in_use(path);
            // Nobody hears about a single file if the server cannot be asked, so also not that it is open.
            seen.add(look, in_use && confirmed.is_some());
            match &confirmed {
                Some(confirmed) if !confirmed.contains(path) => {
                    if !is_nobodys_work(path) {
                        found.only_here.push(path.clone());
                    }
                }
                Some(_) if in_use => found.in_use.push(path.clone()),
                _ => {}
            }
        }
        if confirmed.is_some() {
            found.only_here.extend(inside.closed.into_iter().map(|(path, _)| path));
        }
        found.only_here.sort();
        found.in_use.sort();
        self.write_down(&seen)?;
        Ok((found, seen.pass))
    }

    /// Removes the folder with all that was there at the look with this number, if nobody has to be asked about
    /// anything else. What is new or changed since stays then, and is named with another number.
    pub fn remove(self, pass: Uuid) -> Result<Left> {
        self.folder.check()?;
        let seen: Option<Seen> =
            fs::read(self.state.join(SEEN)).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let seen = seen.filter(|seen| seen.pass == pass).context("nobody has looked what is in the folder")?;
        let real = fs::canonicalize(&self.folder.root.path)?;
        fs::write(self.state.join(BEGUN), real.as_os_str().as_bytes())?;
        self.make_reachable();
        let mut agreed = self.agreed(seen)?;
        for _ in 0..ROUNDS {
            let mut left = Left::default();
            for (path, look) in self.inside()?.files.into_iter().filter(|(path, _)| !is_nobodys_work(path)) {
                // The other name of one that went looks different now.
                let look = if agreed.gone.contains(&look.identity) { self.folder.root.look(&path) } else { Ok(look) };
                let went = look
                .and_then(|look| match agreed.about(&look) {
                    Some(seen) => {
                        self.folder.remove_as_seen(&path, look.identity, seen).map(|went| went.then_some(look.identity))
                    }
                    None => Ok(None),
                });
                match went {
                    Ok(Some(identity)) => drop(agreed.gone.insert(identity)),
                    Ok(None) => {}
                    Err(err) if is_gone(&err) => {}
                    Err(_) => left.stuck.push(path),
                }
            }
            // Everything that cannot come back waits until there is nothing left to ask, as the person may decide
            // to stay.
            let inside = self.inside()?;
            if inside.files.iter().any(|(path, _)| !is_nobodys_work(path) && !left.stuck.contains(path)) {
                self.folder.check()?;
                (left.changed, left.pass) = self.name_changes(&agreed)?;
                if !left.changed.is_empty() {
                    return Ok(left);
                }
                continue;
            }
            self.remove_the_rest(inside, &mut left);
            if !left.stuck.is_empty() || is_empty(&self.folder.root)? {
                return self.finish(left);
            }
        }
        // Programs are at it all the time.
        let (changed, pass) = self.name_changes(&Agreed::default())?;
        let stuck = if changed.is_empty() { top(&self.folder.root) } else { Vec::new() };
        Ok(Left { pass, changed, stuck })
    }

    /// What was seen, with what is in folders that could not be entered then and can be now. Nothing in those can
    /// be newer than that look.
    fn agreed(&self, seen: Seen) -> Result<Agreed> {
        let mut agreed = Agreed::default();
        let closed: HashSet<Identity> = seen.closed.into_iter().collect();
        if !closed.is_empty() {
            let inside = self.inside()?;
            // Those that were closed, and all in them that nobody has put anything into since. Those above come first.
            let mut opened: HashSet<&Path> = HashSet::new();
            for (path, look) in &inside.dirs {
                let is_in_one = path.parent().is_some_and(|above| opened.contains(above));
                if look.stamp.modified < seen.at && (is_in_one || closed.contains(&look.identity)) {
                    opened.insert(path);
                }
            }
            for (path, look) in &inside.files {
                if look.stamp.writes < seen.at && path.parent().is_some_and(|dir| opened.contains(dir)) {
                    agreed.files.insert(look.identity, AsSeen { stamp: look.stamp, in_use: false });
                }
            }
        }
        agreed.files.extend(seen.files.into_iter().map(|(identity, (size, modified, writes), in_use)| {
            (identity, AsSeen { stamp: Stamp { size, modified, writes }, in_use })
        }));
        Ok(agreed)
    }

    /// Looks once more, and names what nobody has agreed to lose. All that is there counts as seen then, so what
    /// is named has to come from the same look.
    fn name_changes(&self, agreed: &Agreed) -> Result<(Vec<PathBuf>, Option<Uuid>)> {
        let mut seen = Seen::now();
        let inside = self.inside()?;
        let mut changed = Vec::new();
        for (path, look) in inside.files {
            let in_use = self.is_in_use(&path);
            let known = agreed.about(&look);
            let is_as_seen = known.is_some_and(|known| known.in_use || known.stamp == look.stamp && !in_use);
            seen.add(&look, in_use || known.is_some_and(|known| known.in_use));
            if !is_as_seen && !is_nobodys_work(&path) {
                changed.push(path);
            }
        }
        // Closed only now, so nobody has heard of what is in them.
        changed.extend(inside.closed.iter().map(|(path, _)| path.clone()));
        seen.closed = inside.closed.into_iter().map(|(_, identity)| identity).collect();
        changed.sort();
        self.write_down(&seen)?;
        Ok((changed, Some(seen.pass)))
    }

    fn is_in_use(&self, path: &Path) -> bool {
        self.folder.root.open_file(path).is_ok_and(|file| has_writer(&file))
    }

    /// What nobody has to be asked about: links, as what they lead to is not of the drive, and empty folders.
    fn remove_the_rest(&self, inside: Inside, left: &mut Left) {
        let root = &self.folder.root;
        for path in inside.links {
            // A program can have put a file in its place, which gets its turn then.
            if self.folder.remove_link(&path).is_err_and(|err| !is_gone(&err)) {
                left.stuck.push(path);
            }
        }
        for (path, _) in inside.files.into_iter().filter(|(path, _)| is_nobodys_work(path)) {
            if root.remove_file(&path).is_err_and(|err| !is_gone(&err)) {
                left.stuck.push(path);
            }
        }
        left.stuck.extend(inside.closed.into_iter().map(|(path, _)| path));
        left.stuck.extend(inside.foreign);
        for (path, _) in inside.dirs.into_iter().rev() {
            match root.remove_dir(&path) {
                // What is in it stays, which is told already, or is new and gets its turn.
                Err(err) if err.kind() == io::ErrorKind::DirectoryNotEmpty || is_gone(&err) => {}
                Err(_) => left.stuck.push(path),
                Ok(()) => {}
            }
        }
    }

    fn write_down(&self, seen: &Seen) -> Result<()> {
        let next = self.state.join(format!("{SEEN}.new"));
        fs::write(&next, serde_json::to_vec(seen)?)?;
        Ok(fs::rename(next, self.state.join(SEEN))?)
    }

    /// The files that the vault has just as they are here.
    fn confirmed(&self, stored: &HashMap<Uuid, Node>, inside: &Inside) -> Result<HashSet<PathBuf>> {
        let only_here: HashSet<PathBuf> = leave::only_here(&self.folder, stored)?.into_iter().collect();
        // In that same scan, each has to be the file that is written down, and not another one with its name.
        let scanned = self.folder.take_scanned();
        let is_same = |path: &PathBuf, look: &Look| {
            scanned.get(path).is_some_and(|then| then.identity == look.identity && then.stamp == look.stamp)
        };
        let mut confirmed: HashSet<PathBuf> = inside
            .files
            .iter()
            .filter(|(path, look)| is_same(path, look) && !only_here.contains(path))
            .map(|(path, _)| path.clone())
            .collect();
        // Files that were being replaced or removed when the program or the computer stopped. Nothing says any
        // more which ones they were, but their contents do.
        let known: HashSet<&str> = stored.values().filter_map(Node::blake3_hash).collect();
        let is_stored = |path: &Path| -> io::Result<bool> {
            let mut hasher = blake3::Hasher::new();
            io::copy(&mut self.folder.root.open_file(path)?, &mut hasher)?;
            Ok(known.contains(hasher.finalize().to_hex().as_str()))
        };
        let unfinished = inside.files.iter().map(|(path, _)| path).filter(|path| path.starts_with(HIDDEN));
        confirmed.extend(unfinished.filter(|path| is_stored(path).unwrap_or(false)).cloned());
        Ok(confirmed)
    }

    /// Goes through all of the folder, but for what this program made itself and can make again. Enters no link
    /// and no other disk, also not one that shows another folder of the same disk.
    fn inside(&self) -> Result<Inside> {
        let root = &self.folder.root;
        let mount = mount_of(&root.open_dir(Path::new(""))?).context("Linux does not say which disk this is")?;
        let mut inside = Inside::default();
        let mut next = vec![(PathBuf::new(), None)];
        while let Some((at, look)) = next.pop() {
            let listed = root.open_dir(&at).and_then(|dir| {
                if mount_of(&dir) == Some(mount) { root.list(&dir) } else { Err(io::Error::from_raw_os_error(libc::EXDEV)) }
            });
            let listed: Vec<(OsString, Look)> = match (listed, look) {
                (Ok(listed), _) => listed,
                (Err(err), None) => return Err(err).context("could not read the folder"),
                (Err(err), Some(Look { identity, .. })) => {
                    match err.raw_os_error() {
                        Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP) => {}
                        Some(libc::EXDEV) => inside.foreign.push(at),
                        // Nobody knows what is in it.
                        _ => inside.closed.push((at, identity)),
                    }
                    continue;
                }
            };
            if let Some(look) = look.filter(|_| !at.starts_with(HIDDEN)) {
                inside.dirs.push((at.clone(), look));
            }
            for (name, look) in listed {
                let path = at.join(name);
                if path.parent() == Some(Path::new(HIDDEN)) && path != Path::new(HIDDEN).join("outgoing") {
                    continue;
                }
                match look.kind {
                    Kind::Dir => next.push((path, Some(look))),
                    Kind::File => match self.folder.settled(|| root.look(&path)) {
                        Ok(look) => inside.files.push((path, look)),
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                        // A program writes to it all the time. As this is, it will not be found again.
                        Err(_) => inside.files.push((path, look)),
                    },
                    Kind::Link | Kind::Special => inside.links.push(path),
                    Kind::OtherDisk => inside.foreign.push(path),
                }
            }
        }
        Ok(inside)
    }

    /// Without the right to change a folder, nothing in it can be removed.
    fn make_reachable(&self) {
        let root = &self.folder.root;
        let mut next = vec![PathBuf::new()];
        while let Some(at) = next.pop() {
            let Ok(listed) = root.open_dir(&at).and_then(|dir| root.list(&dir)) else { continue };
            for (name, look) in listed.into_iter().filter(|(_, look)| look.kind == Kind::Dir) {
                let path = at.join(name);
                if look.mode & 0o700 != 0o700
                    && let Ok(dir) = root.open_at(&path, OFlags::PATH | OFlags::DIRECTORY, Mode::empty())
                    && mount_of(&dir) == mount_of(&root.dir)
                {
                    // Not by its name, which could lead elsewhere by now.
                    let this = format!("/proc/self/fd/{}", dir.as_raw_fd());
                    let _ = fs::set_permissions(this, fs::Permissions::from_mode(look.mode | 0o700));
                }
                next.push(path);
            }
        }
    }

    /// What belongs to this program goes last, and of that the mark by which the folder is known, so that a
    /// next try knows it again.
    fn finish(self, mut left: Left) -> Result<Left> {
        let root = &self.folder.root;
        let hidden = Path::new(HIDDEN);
        // Downloads, which nobody has changed. What is in the other one may be all that is left of a file.
        let downloads = hidden.join("incoming");
        for (name, _) in root.open_dir(&downloads).and_then(|open| root.list(&open)).unwrap_or_default() {
            let _ = root.remove_file(&downloads.join(name));
        }
        for name in ["incoming", "outgoing"] {
            let _ = root.remove_dir(&hidden.join(name));
        }
        for (name, look) in root.list(&root.open_dir(hidden)?)?.into_iter().filter(|(name, _)| name != MARK) {
            let path = hidden.join(name);
            if look.kind == Kind::Dir || root.remove_file(&path).is_err() {
                left.stuck.push(path);
            }
        }
        if left.stuck.is_empty() {
            root.remove_file(&hidden.join(MARK))?;
            let _ = root.remove_dir(hidden);
            remove_itself(root);
            // Put there in the last moment, in what is an ordinary folder now.
            left.stuck = top(root);
        }
        left.stuck.sort();
        Ok(left)
    }
}

/// Moved or removed by somebody else in the meantime, or something else by now.
fn is_gone(err: &io::Error) -> bool {
    matches!(err.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR | libc::ELOOP))
}

/// The names of what is right in the folder.
fn top(root: &Root) -> Vec<PathBuf> {
    let listed = root.open_dir(Path::new("")).and_then(|dir| root.list(&dir)).unwrap_or_default();
    listed.into_iter().map(|(name, _)| name.into()).collect()
}

fn is_empty(root: &Root) -> io::Result<bool> {
    Ok(root.list(&root.open_dir(Path::new(""))?)?.iter().all(|(name, _)| name == HIDDEN))
}

/// Whether nothing is there but, at most, an empty folder of this program.
fn is_as_good_as_gone(root: &Root) -> Result<bool> {
    if !is_empty(root)? {
        return Ok(false);
    }
    match root.open_dir(Path::new(HIDDEN)).and_then(|own| root.list(&own)) {
        Ok(own) => Ok(own.is_empty()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(err) => Err(err.into()),
    }
}

/// Only if it is empty. The top of a disk stays, as an empty folder.
fn remove_itself(root: &Root) {
    if !root.is_in_place().unwrap_or(false) {
        return;
    }
    // The person can have put the folder elsewhere, with a link to it.
    let is_link = fs::symlink_metadata(&root.path).is_ok_and(|it| it.is_symlink());
    let Ok(real) = fs::canonicalize(&root.path) else { return };
    if fs::remove_dir(real).is_ok() && is_link {
        let _ = fs::remove_file(&root.path);
    }
}

/// What desktops note about a folder, and what programs write to say that they have a file open. Everything
/// else that is left out by its name may be the only copy of something.
fn is_nobodys_work(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else { return false };
    let lower = name.to_lowercase();
    ["desktop.ini", "thumbs.db", ".ds_store", ".directory"].contains(&lower.as_str())
        || name.starts_with(".~lock.") && name.ends_with('#')
        || name.starts_with("~$")
}
