//! One synced folder of one vault: everything for a run of the engine, and what has to be remembered
//! from one to the next. The program around it decides when.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs, io,
    os::{fd::OwnedFd, unix::fs::DirBuilderExt},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use rustix::fs::{flock, FlockOperation};
use uuid::Uuid;

use super::{
    downloads::{Downloads, Left},
    files::Root,
    folder::{vault_of, FolderProblem, HomeFolder, LeftOut, HIDDEN, LITTER},
    trash::Bin,
};
use crate::{
    delete_guard::{DeleteGuard, Held},
    engine::{Engine, LocalFolder, Report},
    freshness::{self, Freshness, Shown},
    ignore::Rules,
    names::safe_name,
    status::Progress,
    vault::{Node, Vault},
};

/// What the person answered to a question about many deletions, or about an older server.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Answer {
    /// They were deleted here: delete them everywhere, or get them back.
    DeleteEverywhere,
    PutBack,
    /// They were deleted elsewhere: remove them here too, or store them again.
    RemoveHere,
    KeepHere,
}

/// The run was ended early, as asked. Nothing is wrong, and the next one goes on.
#[derive(Debug)]
pub struct Interrupted;

impl std::fmt::Display for Interrupted {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("syncing was interrupted")
    }
}

impl std::error::Error for Interrupted {}

#[derive(Debug)]
pub struct Done {
    /// The server's number for the latest change that this run took in.
    pub change: i64,
    pub report: Report,
    /// The server shows an older copy than this computer has seen, so nothing was done.
    pub older_copy: bool,
}

/// The folder and what is remembered about it. This works without a connection, to take note of what the
/// person does in the meantime.
pub struct Local {
    folder: HomeFolder,
    vault: String,
    root: Root,
    state: PathBuf,
    /// Deleted here, and not yet on the server, with the contents each had.
    deleted: HashMap<Uuid, u64>,
    /// As long as these are open, no second program works on the same folder.
    _locks: Locks,
}

pub struct Mirror {
    vault: Arc<Vault>,
    local: Local,
    downloads: Arc<Downloads>,
    freshness: Freshness,
    guard: DeleteGuard,
    held: Option<Held>,
    accept_older: bool,
}

/// Tells other threads how the downloads are getting on.
#[derive(Clone)]
pub struct Fetching(Arc<Downloads>);

impl Fetching {
    pub fn left(&self) -> Left {
        self.0.left()
    }
}

/// Where the folder of a vault is, given those of all vaults that have had one here.
pub fn folder_for(home: &Path, server: &str, vault: &str, known: &BTreeMap<String, PathBuf>) -> PathBuf {
    if let Some(folder) = known.get(vault) {
        return folder.clone();
    }
    let host = server.split("://").last().unwrap_or(server);
    let host = safe_name(host.split(['/', ':', '#']).next().unwrap_or(host));
    ["OpsDesk Drive".to_string(), format!("OpsDesk Drive - {host}")]
        .into_iter()
        .chain((2..).map(|n| format!("OpsDesk Drive - {host} ({n})")))
        .map(|name| home.join(name))
        .find(|path| !known.values().any(|used| used == path) && vault_of(path).is_none_or(|owner| owner == vault))
        .expect("some name is free")
}

/// How much space the stored items need here, without those in `hidden` folders. What is in the folder
/// already is counted as well.
pub fn needed(nodes: &HashMap<Uuid, Node>, hidden: &HashSet<Uuid>) -> u64 {
    let is_hidden = |node: &Node| {
        let mut above = Some(node.id);
        // As many steps as there are items, in case two folders are in each other.
        for _ in 0..nodes.len() {
            let Some(id) = above else { return false };
            if hidden.contains(&id) {
                return true;
            }
            above = nodes.get(&id).and_then(|node| node.parent);
        }
        false
    };
    // Disks give out space in blocks.
    nodes.values().filter(|node| !is_hidden(node)).map(|node| node.size().next_multiple_of(4096)).sum()
}

/// These folders and everything in them, as the server has it.
fn below(nodes: &HashMap<Uuid, Node>, tops: &HashSet<Uuid>) -> HashSet<Uuid> {
    if tops.is_empty() {
        return HashSet::new();
    }
    let mut inside: HashMap<Uuid, Vec<Uuid>> = HashMap::new();
    for node in nodes.values() {
        if let Some(above) = node.parent {
            inside.entry(above).or_default().push(node.id);
        }
    }
    let mut found = HashSet::new();
    let mut next: Vec<Uuid> = tops.iter().copied().collect();
    while let Some(id) = next.pop() {
        if found.insert(id) {
            next.extend(inside.get(&id).into_iter().flatten());
        }
    }
    found
}

pub(super) type Locks = (OwnedFd, Option<OwnedFd>);

/// Opens a folder that nobody else is working on, and keeps others away as long as the locks are open.
/// Gives one that is about to end some time to do so.
pub(super) fn claim(folder: &Path, state: &Path, patience: Duration) -> Result<(Root, Locks)> {
    let until = Instant::now() + patience;
    let take = |lock: &OwnedFd| loop {
        if flock(lock, FlockOperation::NonBlockingLockExclusive).is_ok() {
            return true;
        }
        if Instant::now() >= until {
            return false;
        }
        thread::sleep(Duration::from_millis(100));
    };
    fs::DirBuilder::new().recursive(true).mode(0o700).create(state)?;
    let lock = OwnedFd::from(fs::File::create(state.join("lock"))?);
    if !take(&lock) {
        bail!("the folder is being synced by another program already");
    }
    let root = Root::open(folder).map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => FolderProblem::missing(folder).into(),
        _ => anyhow::Error::from(err).context(format!("could not open {}", folder.display())),
    })?;
    // The same app can be installed twice, such as from the Snap Store too, and then each has its own
    // `state`. If this folder is not there, the next step says what is wrong.
    let place = root.open_dir(Path::new(HIDDEN)).ok();
    if place.as_ref().is_some_and(|place| !take(place)) {
        bail!(FolderProblem(
            "Another OpsDesk Drive on this computer syncs this folder already. Turn syncing off in one of them.".into()
        ));
    }
    Ok((root, (lock, place)))
}

impl Local {
    /// `vault` is the fingerprint of the vault that the folder belongs to, and `state` the folder for what
    /// has to be remembered about it. `changed` is called when something in the folder may have changed.
    pub fn open(
        folder: &Path,
        vault: &str,
        state: &Path,
        bin: Bin,
        changed: impl Fn() + Send + 'static,
    ) -> Result<Self> {
        let (root, locks) = claim(folder, state, Duration::from_secs(2))?;
        super::leave::stays(state);
        let deleted = load_deleted(&state.join("deleted.json"));
        let mut folder = HomeFolder::open(root.again()?, vault, &state.join("notes"), bin)?;
        folder.watch(changed)?;
        folder.keep_deleted_contents(&deleted);
        Ok(Self { folder, vault: vault.to_string(), root, state: state.to_path_buf(), deleted, _locks: locks })
    }

    /// Looks at what the person did. True if something here differs from what is stored, as far as this
    /// computer knows.
    pub fn look(&mut self, rules: &Rules) -> Result<bool> {
        let changes = self.folder.look(|path, is_dir| rules.ignores(path, is_dir))?;
        if !changes.deleted.is_empty() {
            let mut deleted = self.deleted.clone();
            deleted.extend(&changes.deleted);
            // Safely noted before they are forgotten in the folder.
            self.save_deleted(&deleted)?;
            self.deleted = deleted;
            self.folder.forget_deleted(&changes.deleted);
        }
        self.folder.save()?;
        Ok(changes.any)
    }

    /// For a shared folder that the person is not in any more, see [`crate::leave::retire`], or that a server which
    /// `went_back` does not know. After [`Self::look`].
    pub fn retire(&self, went_back: bool) -> Result<Vec<PathBuf>> {
        if went_back {
            crate::leave::keep_all(&self.folder)?;
        }
        let left = crate::leave::retire(&self.folder);
        self.folder.save()?;
        left
    }

    /// While this is true, runs end soon with [`Interrupted`], also in the middle of a large file.
    pub fn stopper(&self) -> Arc<AtomicBool> {
        self.folder.stopper()
    }

    fn save_deleted(&self, deleted: &HashMap<Uuid, u64>) -> Result<()> {
        save_deleted(&self.state.join("deleted.json"), deleted)
    }
}

impl Mirror {
    /// `news` is called when downloads are ready to be put in the folder. If this does not work, the folder
    /// comes back with the reason.
    pub fn connect(
        local: Local,
        vault: Arc<Vault>,
        news: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, (Box<Local>, anyhow::Error)> {
        let ready = (|| {
            ensure!(local.vault == vault.fingerprint(), "the folder belongs to another vault");
            freshness::check_older_keys(&local.state, vault.current_key(), vault.older_keys() > 0)?;
            let beside = super::leave::beside(&local.state);
            Ok((vault.freshness(local.state.join("freshness.bin"), beside)?, local.root.again()?))
        })();
        let (freshness, root) = match ready {
            Ok(ready) => ready,
            Err(err) => return Err((Box::new(local), err)),
        };
        let guard = DeleteGuard::load(local.state.join("delete-guard.json"));
        let downloads = Downloads::start(vault.clone(), root, news);
        local.folder.take_from(Some(downloads.clone()));
        Ok(Self { vault, local, downloads, freshness, guard, held: None, accept_older: false })
    }

    /// Stops the downloads and gives back the folder.
    pub fn disconnect(self) -> Local {
        self.downloads.stop();
        self.local.folder.take_from(None);
        self.local
    }

    /// The names that are left out, of which `own` are the person's.
    pub fn rules<'a>(own: impl IntoIterator<Item = &'a str>) -> Rules {
        Rules::new(LITTER.into_iter().chain([".directory", ".DS_Store", ".Trash-*/"]).chain(own))
    }

    /// Like [`Local::look`]. True if a run is needed for what was found.
    pub fn look(&mut self, rules: &Rules) -> Result<bool> {
        Ok(self.local.look(rules)? || !self.local.deleted.is_empty() && self.held.is_none())
    }

    /// Like [`Local::stopper`].
    pub fn stopper(&self) -> Arc<AtomicBool> {
        self.local.stopper()
    }

    pub fn fetching(&self) -> Fetching {
        Fetching(self.downloads.clone())
    }

    /// Makes both sides the same, as far as that is possible now, without the folders in `hidden`. `left`
    /// hears how many files are still to be uploaded.
    pub fn run(&mut self, rules: &Rules, hidden: &HashSet<Uuid>, left: impl Fn(usize)) -> Result<Done> {
        // First, so that a change made during the run is taken up by the next one.
        let (change, history) = self.vault.history()?;
        let listed = self.vault.list()?;
        let seen: Vec<_> = listed.0.values().map(|node| (node.id, node.version)).collect();
        let shown = Shown { change, history, older_keys: self.vault.older_keys(), items: &seen };
        let went_back = self.local.state.join("went-back");
        if self.accept_older {
            // First, or stopping after this could let the older files replace the newer ones.
            fs::write(&went_back, b"").context("could not note that the server went back")?;
            self.freshness.accept(shown)?;
            self.accept_older = false;
        } else if let Some(backwards) = self.freshness.check(shown) {
            self.downloads.pause(true);
            let problems = vec![backwards.message().to_string()];
            return Ok(Done { change, report: Report { problems, ..Report::default() }, older_copy: true });
        } else {
            self.freshness.record(shown)?;
        }
        self.apply_put_back()?;
        self.look(rules)?;

        let after = went_back.exists();
        let nodes = &listed.0;
        // Leaving out a folder removes it here, so everything in it has to be on the server. After that was put
        // back from a backup, only the run that compares both tells. Then the server may also show something
        // in that folder that has a newer version here, in another place.
        let is_kept = |id: &&Uuid| {
            let folder = &self.local.folder;
            folder.has_more_than(nodes, **id)
                || after && below(nodes, &HashSet::from([**id])).into_iter().any(|id| folder.knows(id))
        };
        let kept: HashSet<Uuid> = hidden.iter().filter(is_kept).copied().collect();
        let mut hidden: HashSet<Uuid> = hidden.difference(&kept).copied().collect();
        let is_unknown = |id: &Uuid| {
            !below(nodes, &HashSet::from([*id])).into_iter().any(|id| self.local.folder.knows(id))
        };
        let never_shown = nodes.values().filter(|node| node.is_dir() && self.local.folder.never_shows(node));
        hidden.extend(never_shown.map(|node| node.id).filter(is_unknown));
        // They are about to be left out, so nothing more of them is needed here, but for the folders that known
        // items are in.
        let mut not_wanted = below(nodes, &kept);
        let known: Vec<Uuid> = not_wanted.iter().filter(|id| self.local.folder.knows(**id)).copied().collect();
        for id in known {
            let mut next = Some(id);
            while let Some(now) = next.filter(|id| not_wanted.remove(id)) {
                next = nodes.get(&now).and_then(|node| node.parent);
            }
        }
        self.local.folder.leave_away(not_wanted);
        let hidden_names: Vec<String> =
            kept.iter().filter_map(|id| nodes.get(id)).map(|node| node.name.clone()).collect();
        let mut deleted: HashSet<Uuid> = self.local.deleted.keys().copied().collect();
        let counted = Progress::with_rules(&self.local.folder, rules.clone(), left);
        let engine = Engine { vault: &self.vault, folder: &counted };
        let result = engine.sync_restored(listed, &mut deleted, &self.guard, &hidden, rules, after);
        // Whatever went wrong, what was done is written down.
        self.local.deleted.retain(|id, _| deleted.contains(id));
        self.local.folder.keep_deleted_contents(&self.local.deleted);
        let saved = self.local.folder.save().and_then(|()| self.local.save_deleted(&self.local.deleted));
        let (wanted, stuck) = (self.local.folder.take_wanted(), self.local.folder.take_stuck());
        let mut report = result?;
        saved?;
        if self.local.folder.stopper().load(Ordering::Acquire) {
            bail!(Interrupted);
        }
        self.downloads.want(wanted);
        self.downloads.pause(false);
        report.problems.extend(stuck);
        report.problems.extend(self.downloads.problems());
        if !report.again {
            if after {
                fs::remove_file(&went_back).context("could not finish after the restore")?;
            }
            self.guard.clear_keep()?;
        }
        if !hidden_names.is_empty() {
            report.again = true;
            if !after {
                report.problems.extend(hidden_names.iter().map(|name| {
                    format!("cannot hide {name}: it has changes that are not uploaded yet")
                }));
            }
        }
        self.guard.retain_pending(&deleted)?;
        self.held.clone_from(&report.held_deletions);
        Ok(Done { change, report, older_copy: false })
    }

    /// Go on with the older copy that the server shows. The next run does it.
    pub fn accept_older(&mut self) {
        self.accept_older = true;
    }

    pub fn answer(&mut self, answer: Answer) -> Result<()> {
        let is_about_elsewhere = matches!(answer, Answer::RemoveHere | Answer::KeepHere);
        let Some(held) = self.held.as_ref().filter(|held| held.elsewhere == is_about_elsewhere) else {
            return Ok(());
        };
        let ids = held.ids.clone();
        match answer {
            Answer::DeleteEverywhere | Answer::RemoveHere => self.guard.approve(ids)?,
            Answer::KeepHere => self.guard.keep(ids)?,
            Answer::PutBack => {
                self.guard.put_back(ids)?;
                self.apply_put_back()?;
            }
        }
        self.held = None;
        Ok(())
    }

    /// Also a choice from before this program was stopped.
    fn apply_put_back(&mut self) -> Result<()> {
        if self.guard.put_back_ids().is_empty() {
            return Ok(());
        }
        self.local.deleted.retain(|id, _| !self.guard.put_back_ids().contains(id));
        self.local.save_deleted(&self.local.deleted)?;
        self.local.folder.keep_deleted_contents(&self.local.deleted);
        self.guard.clear_put_back()
    }

    pub fn pause(&self, on: bool) {
        self.downloads.pause(on);
    }

    /// Try everything again now, whatever went wrong before.
    pub fn try_again(&self) {
        self.downloads.forget_failures();
    }

    pub fn downloading(&self) -> Left {
        self.downloads.left()
    }

    pub fn next_try(&self) -> Option<Instant> {
        self.downloads.next_try()
    }

    pub fn left_out(&self) -> Vec<(PathBuf, LeftOut)> {
        self.local.folder.left_out()
    }

    pub fn is_partly_watched(&self) -> bool {
        self.local.folder.is_partly_watched()
    }
}

fn load_deleted(path: &Path) -> HashMap<Uuid, u64> {
    fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

fn save_deleted(path: &Path, deleted: &HashMap<Uuid, u64>) -> Result<()> {
    let bytes = serde_json::to_vec(deleted)?;
    if fs::read(path).is_ok_and(|there| there == bytes) || deleted.is_empty() && !path.exists() {
        return Ok(());
    }
    let new = path.with_extension("new");
    let mut file = fs::File::create(&new)?;
    io::Write::write_all(&mut file, &bytes)?;
    file.sync_all()?;
    fs::rename(new, path).context("could not save what was deleted")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_programs_never_sync_the_same_folder() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("drive");
        super::super::prepare(&folder, "vault").unwrap();
        // The same app, installed in two ways, has two places for what it remembers.
        let open = |state: &str| {
            let state = dir.path().join(state);
            Local::open(&folder, "vault", &state, Bin::In(dir.path().join("share")), || {})
        };
        let first = open("one").unwrap();
        for state in ["one", "two"] {
            assert!(open(state).is_err_and(|err| format!("{err:#}").contains("already")));
        }
        drop(first);
        open("two").unwrap();
    }
}
