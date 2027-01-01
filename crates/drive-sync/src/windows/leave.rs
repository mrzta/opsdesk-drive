//! Signing out: nothing of the drive stays on this PC, but for what the app needs to start.
//!
//! First the app looks, which also notes how each file is, and asks the person if something may be lost. After a
//! yes only that is removed, as long as it still is as it was. Whatever was saved or changed since stays and is
//! named. The sign-in goes last, so if the PC stops in the middle, the person is still signed in and syncing
//! brings back what is missing.

use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};

use anyhow::{anyhow, bail, ensure, Context, Result};
use serde::Serialize;
use uuid::Uuid;
use windows::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
};

use super::{
    account::{data_dir, known_folder, known_vaults, log, shared_places, Account},
    folder::{synced_state, unregister, ExplorerFolder},
    reach, recycle_bin,
};
use crate::{
    engine::{LocalFolder, Stamp},
    freshness::{self, FreshnessError, Shown},
    leave, status,
    vault::{Node, Vault},
};

/// What signing out would delete for good.
#[derive(Debug, Serialize)]
pub struct Before {
    /// `ready`, `unreachable` if the server could not be asked, or `older_copy` if it shows an older state
    /// than this PC has seen. Then nobody knows whether everything here is stored.
    pub state: &'static str,
    pub only_here: usize,
    /// Some of them, by name.
    pub names: Vec<String>,
}

/// So many names fit into a question.
const NAMES: usize = 5;
/// What stays in the app's own folder: settings without the sign-in, downloads that are the same for
/// everybody, and the sealed notes about how new the server was, which protect the next sign-in.
const KEEPS: [&str; 6] = ["settings.json", "details-pane.txt", "history", "photo-model", "Updates", "drive-2.ico"];

/// How each file was when somebody looked, without what it is called.
const SEEN: &str = "seen-to-leave.json";

type Seen = HashMap<String, (u64, u64, u64)>;

fn code(path: &Path) -> String {
    blake3::hash(path.as_os_str().as_encoded_bytes()).to_hex()[..32].to_owned()
}

fn as_noted(stamp: Stamp) -> (u64, u64, u64) {
    (stamp.size, stamp.modified, stamp.writes)
}

/// What Windows and Office leave around while they work. Everything else that syncing leaves out by its name, such
/// as an unfinished download, may be the only copy of something.
fn is_nobodys_work(path: &Path) -> bool {
    let name = path.file_name().unwrap_or_default().to_string_lossy().to_lowercase();
    ["desktop.ini", "thumbs.db"].contains(&name.as_str()) || name.starts_with("~$") || (name.starts_with('~') && name.ends_with(".tmp"))
}

/// All files in a folder, but not what links in it lead to.
fn files(folder: &ExplorerFolder) -> Result<Vec<PathBuf>> {
    let (mut files, mut dirs) = (Vec::new(), vec![PathBuf::new()]);
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(folder.full(&dir)).with_context(|| format!("could not read {}", dir.display()))? {
            let entry = entry?;
            let (path, kind) = (dir.join(entry.file_name()), entry.file_type()?);
            if kind.is_dir() {
                dirs.push(path);
            } else if !kind.is_symlink() {
                files.push(path);
            }
        }
    }
    Ok(files)
}

fn see(folder: &ExplorerFolder) -> Result<Seen> {
    // One that went meanwhile cannot be lost any more.
    let seen = |path: PathBuf| Some((code(&folder.full(&path)), as_noted(folder.stamp(&path).ok()?)));
    Ok(files(folder)?.into_iter().filter_map(seen).collect())
}

/// Look for files that exist only on this PC, without changing anything.
pub fn look(account: &Account) -> Result<Before> {
    let (fingerprint, stored) = ask(account);
    let folder = fingerprint.as_deref().and_then(known_folder).filter(|root| root.is_dir());
    let folder = folder.map(|root| ExplorerFolder::unconnected(&root));
    // Before looking for what is only here, so that a change from now on shows.
    let mut seen = folder.as_ref().map(see).transpose()?.unwrap_or_default();
    let shared = fingerprint.map(|owner| shared_ones(account, &owner)).unwrap_or_default();
    for one in shared.iter().filter(|one| one.root.is_dir()) {
        seen.extend(see(&ExplorerFolder::unconnected(&one.root))?);
    }
    fs::write(data_dir()?.join(SEEN), serde_json::to_vec(&seen)?)?;

    let nothing = |state| Before { state, only_here: 0, names: Vec::new() };
    let stored = match stored {
        Ok(Some(stored)) => stored,
        Ok(None) => return Ok(nothing("older_copy")),
        Err(err) => {
            log(&format!("could not ask the server before signing out: {err:#}"));
            return Ok(nothing("unreachable"));
        }
    };
    let mut only = folder.map(|folder| leave::only_here(&folder, &stored)).transpose()?.unwrap_or_default();
    for one in shared.iter().filter(|one| one.root.is_dir()) {
        let folder = ExplorerFolder::unconnected(&one.root);
        only.extend(match &one.stored {
            Stored::Now(stored) => leave::only_here(&folder, stored)?,
            Stored::AsNoted => leave::never_sent(&folder)?,
            Stored::OlderCopy => return Ok(nothing("older_copy")),
            Stored::Unknown => return Ok(nothing("unreachable")),
        });
    }
    only.retain(|path| !is_nobodys_work(path));
    let name = |path: &PathBuf| Some(path.file_name()?.to_string_lossy().into_owned());
    Ok(Before { state: "ready", only_here: only.len(), names: only.iter().filter_map(name).take(NAMES).collect() })
}

/// What is still on this PC.
#[derive(Debug, Default, Serialize)]
pub struct Left {
    /// Files in the folder.
    pub left: Vec<String>,
    /// How many items of it are in the Recycle Bin.
    pub in_bin: usize,
}

/// Remove the drive from this PC, once nothing syncs it any more. Only if the person agreed to lose
/// `everything` that was there at the last look, that goes too. What was deleted before goes from the Recycle Bin.
pub fn remove(account: &Account, everything: bool) -> Result<Left> {
    let (fingerprint, stored) = ask(account);
    let stored = match stored {
        Ok(Some(stored)) => Some(stored),
        // The person knows that nobody can tell what is stored.
        _ if everything => None,
        Ok(None) => bail!("the server shows an older copy"),
        Err(err) => return Err(err),
    };
    let agreed = everything.then(|| -> Result<Seen> {
        let seen = fs::read(data_dir()?.join(SEEN)).context("nobody has looked what is in the folder")?;
        Ok(serde_json::from_slice(&seen)?)
    });
    let agreed = agreed.transpose()?;
    // Another account may have left a folder here too, about which nobody was asked.
    let fingerprint = fingerprint.context("could not tell which folder belongs to this account")?;
    let (mut all, mut problem) = (Left::default(), None);
    for one in shared_ones(account, &fingerprint) {
        let left = if matches!(one.stored, Stored::OlderCopy | Stored::Unknown) && !everything {
            Err(anyhow!("nobody can tell whether a shared folder is stored"))
        } else {
            remove_one(&one.root, &one.fingerprint, &one.stored, agreed.as_ref())
        };
        match left {
            Ok(left) => {
                let name = one.root.file_name().unwrap_or_default().to_owned();
                all.add(left, |path| Path::new(&name).join(path));
                let _ = one.root.parent().map(fs::remove_dir);
            }
            // One that is stuck, such as with a program open in it, does not keep the others here.
            Err(err) => problem = problem.or(Some(err)),
        }
    }
    if let Some(root) = known_folder(&fingerprint) {
        let stored = stored.map_or(Stored::Unknown, Stored::Now);
        match remove_one(&root, &fingerprint, &stored, agreed.as_ref()) {
            Ok(left) => all.add(left, |path| path),
            Err(err) => problem = problem.or(Some(err)),
        }
    }
    problem.map_or(Ok(all), Err)
}

impl Left {
    fn add(&mut self, (left, in_bin): (Vec<PathBuf>, usize), name: impl Fn(PathBuf) -> PathBuf) {
        self.left.extend(left.into_iter().map(|path| name(path).to_string_lossy().into_owned()));
        self.in_bin += in_bin;
    }
}

/// Removes one folder. Returns the files that are still in it, and how many items are in the Recycle Bin.
fn remove_one(root: &Path, fingerprint: &str, stored: &Stored, agreed: Option<&Seen>) -> Result<(Vec<PathBuf>, usize)> {
    let is_there = root.is_dir();
    if is_there {
        remove_known(&ExplorerFolder::unconnected(root), stored, agreed)?;
    }
    // An ordinary folder from now on. Not registered any more if somebody removed it.
    let _ = unregister(fingerprint);
    let left = if is_there { remove_rest(root)? } else { Vec::new() };
    let in_bin = recycle_bin::forget(root).unwrap_or_else(|err| {
        log(&format!("could not look into the Recycle Bin: {err:#}"));
        1
    });
    Ok((left, in_bin))
}

/// What is known about what the server has of a folder.
enum Stored {
    Now(HashMap<Uuid, Node>),
    /// The person is not in a shared folder any more, so nobody can ask. What came from there is no loss, as far as
    /// this PC noted it.
    AsNoted,
    OlderCopy,
    Unknown,
}

struct SharedOne {
    fingerprint: String,
    root: PathBuf,
    stored: Stored,
}

/// The shared folders that whoever has this drive has had here. Those of other accounts are nobody's business, and
/// may be the last copies.
fn shared_ones(account: &Account, owner: &str) -> Vec<SharedOne> {
    let places: Vec<_> = shared_places().into_iter().filter(|(_, place)| place.owner == owner).collect();
    if places.is_empty() {
        return Vec::new();
    }
    let vault = Vault::from_session(&account.server, &account.session_token, &account.kek);
    let folders = vault.and_then(|vault| Ok((vault.shared_folders()?, vault)));
    let ask = |place: &super::account::SharedPlace| -> Result<Stored> {
        let (folders, vault) = folders.as_ref().map_err(|err| anyhow!("{err:#}"))?;
        let folders = folders.as_ref().context("the server knows no shared folders")?;
        let Some(folder) = folders.iter().find(|folder| folder.id == place.id) else {
            if place.went_back && !place.gone && place.path.is_dir() {
                leave::keep_all(&ExplorerFolder::unconnected(&place.path))?;
            }
            return Ok(Stored::AsNoted);
        };
        Ok(stored_now(&vault.open_shared(folder)?)?.map_or(Stored::OlderCopy, Stored::Now))
    };
    let one = |(fingerprint, place): (String, super::account::SharedPlace)| {
        let stored = ask(&place).unwrap_or_else(|err| {
            log(&format!("could not ask about a shared folder before signing out: {err:#}"));
            Stored::Unknown
        });
        SharedOne { fingerprint, root: place.path, stored }
    };
    places.into_iter().map(one).collect()
}

/// Remove what is safely `stored`, and what the person `agreed` to lose just as it was. What cannot go, because
/// it was changed or a program has it open, is still there afterwards.
fn remove_known(folder: &ExplorerFolder, stored: &Stored, agreed: Option<&Seen>) -> Result<()> {
    if let Some(agreed) = agreed {
        for path in files(folder)? {
            // Contents that never were on this PC are nowhere but in the vault.
            let is_only_there =
                || !folder.is_here(&path) && matches!(synced_state(&folder.full(&path)), Ok(Some((_, true))));
            let gone = match agreed.get(&code(&folder.full(&path))) {
                Some(seen) => remove_as_seen(folder, &path, Some(seen)),
                None => Err(anyhow!("nobody was asked about it")),
            };
            let gone = gone.or_else(|err| if is_only_there() { remove_as_seen(folder, &path, None) } else { Err(err) });
            if let Err(err) = gone {
                log(&format!("a file stays after signing out: {err:#}"));
            }
        }
    }
    match stored {
        Stored::Now(stored) => drop(leave::remove_stored(folder, stored)?),
        Stored::AsNoted => drop(leave::remove_sent(folder)?),
        Stored::OlderCopy | Stored::Unknown => {}
    }
    Ok(())
}

fn remove_as_seen(folder: &ExplorerFolder, path: &Path, seen: Option<&(u64, u64, u64)>) -> Result<()> {
    let full = folder.full(path);
    // While this is held, nobody can write to it. It fails while a program has it open.
    let _held = OpenOptions::new()
        .access_mode(DELETE.0 | FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_DELETE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0)
        .open(&full)?;
    if let Some(seen) = seen {
        ensure!(as_noted(folder.stamp(path)?) == *seen, "it was changed just now");
    }
    Ok(remove_file(&full)?)
}

/// The vault whose folder the sync program showed last.
fn last_shown() -> Option<String> {
    #[derive(serde::Deserialize)]
    struct Status {
        folder: Option<PathBuf>,
    }
    let known = known_vaults();
    let status = fs::read(data_dir().ok()?.join(status::FILE_NAME)).ok();
    let status: Option<Status> = status.and_then(|bytes| serde_json::from_slice(&bytes).ok());
    let shown = status.and_then(|status| status.folder);
    known.iter().find(|vault| shown.is_some() && known_folder(vault) == shown).or(known.first().filter(|_| known.len() == 1)).cloned()
}

/// Which vault it is, if anybody can tell, and what is in it now: `None` if that is older than what this PC has
/// seen.
fn ask(account: &Account) -> (Option<String>, Result<Option<HashMap<Uuid, Node>>>) {
    match Vault::from_session(&account.server, &account.session_token, &account.kek) {
        Ok(vault) => (Some(vault.fingerprint()), stored_now(&vault)),
        // Without the server, only the notes say which folder is this account's.
        Err(err) => (last_shown(), Err(err)),
    }
}

pub(super) fn stored_now(vault: &Vault) -> Result<Option<HashMap<Uuid, Node>>> {
    let (fingerprint, data) = (vault.fingerprint(), data_dir()?);
    if data.join(format!("went-back-{fingerprint}")).exists() {
        return Ok(None);
    }
    match freshness::check_older_keys(&data, vault.current_key(), vault.older_keys() > 0) {
        Err(FreshnessError::KeysLeftOut) => return Ok(None),
        checked => checked?,
    }
    let (change, history) = vault.history()?;
    let (stored, _) = vault.list()?;
    let seen: Vec<_> = stored.values().map(|node| (node.id, node.version)).collect();
    let freshness = vault.freshness(data.join(format!("freshness-{fingerprint}.bin")), &data)?;
    let shown = Shown { change, history, older_keys: vault.older_keys(), items: &seen };
    Ok(freshness.check(shown).is_none().then_some(stored))
}

/// Remove the folder itself, with links and what is nobody's work. Returns the files that are still in it, as
/// nobody has agreed to lose those.
fn remove_rest(root: &Path) -> Result<Vec<PathBuf>> {
    let (mut left, mut stuck) = (Vec::new(), Vec::new());
    clear(&reach(root.to_path_buf()), Path::new(""), &mut left, &mut stuck)?;
    if left.is_empty() && stuck.is_empty() {
        fs::remove_dir(root).with_context(|| format!("could not remove {}", root.display()))?;
    }
    // Nobody misses those, unless they are all there is to say.
    Ok(if left.is_empty() { stuck } else { left })
}

/// A link goes as a link: what it leads to is not ours.
fn clear(dir: &Path, name: &Path, left: &mut Vec<PathBuf>, stuck: &mut Vec<PathBuf>) -> io::Result<()> {
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let (path, name, kind) = (reach(entry.path()), name.join(entry.file_name()), entry.file_type()?);
        if kind.is_symlink() {
            if fs::remove_dir(&path).or_else(|_| fs::remove_file(&path)).is_err() {
                stuck.push(name);
            }
        } else if kind.is_dir() {
            let before = left.len() + stuck.len();
            clear(&path, &name, left, stuck)?;
            if left.len() + stuck.len() == before && fs::remove_dir(&path).is_err() {
                stuck.push(name);
            }
        } else if !is_nobodys_work(&name) {
            left.push(name);
        } else if remove_file(&path).is_err() {
            stuck.push(name);
        }
    }
    Ok(())
}

#[expect(clippy::permissions_set_readonly_false, reason = "it is about to be deleted, and this is Windows")]
pub(super) fn remove_file(path: &Path) -> io::Result<()> {
    let mut permissions = fs::symlink_metadata(path)?.permissions();
    if permissions.readonly() {
        permissions.set_readonly(false);
        fs::set_permissions(path, permissions)?;
    }
    fs::remove_file(path)
}

/// Remove what the app and the sync program wrote about the drive. Nothing may be syncing.
pub fn forget_notes() -> Result<()> {
    forget_in(&data_dir()?)
}

fn forget_in(data: &Path) -> Result<()> {
    let mut problem = None;
    for entry in fs::read_dir(data)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Which folders of this PC are backed up. Without it, the next sign-in would store them once more.
        let is_choice = name.starts_with("backup-") && !name.starts_with("backup-record-") && !name.starts_with("backup-upload-");
        let is_freshness = name.starts_with("freshness-") || name.starts_with("older-keys-");
        if KEEPS.contains(&name.as_str()) || is_freshness || is_choice {
            continue;
        }
        let gone = if entry.file_type()?.is_dir() { fs::remove_dir_all(entry.path()) } else { fs::remove_file(entry.path()) };
        if let Err(err) = gone
            && err.kind() != io::ErrorKind::NotFound
        {
            problem = Some(format!("{name}: {err}"));
        }
    }
    ensure!(problem.is_none(), "could not remove {}", problem.unwrap_or_default());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opsdesk-leave-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn what_was_agreed_goes_but_not_what_a_link_leads_to() {
        let (dir, other) = (temp_dir(), temp_dir());
        fs::write(other.join("mine.txt"), "not of the drive").unwrap();
        fs::create_dir_all(dir.join("Work/Old")).unwrap();
        fs::write(dir.join("Work/Old/a.txt"), "a").unwrap();
        fs::write(dir.join("Work/~$a.docx"), "Word was here").unwrap();
        fs::write(dir.join("locked.txt"), "b").unwrap();
        let mut permissions = fs::metadata(dir.join("locked.txt")).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(dir.join("locked.txt"), permissions).unwrap();
        let linked = std::process::Command::new("cmd")
            .args(["/d", "/c", "mklink", "/J"])
            .arg(dir.join("Work").join("Link"))
            .arg(&other)
            .status();
        assert!(linked.unwrap().success());

        let folder = ExplorerFolder::unconnected(&dir);
        let seen = see(&folder).unwrap();
        remove_known(&folder, &Stored::Unknown, Some(&seen)).unwrap();
        assert_eq!(remove_rest(&dir).unwrap(), Vec::<PathBuf>::new());
        assert!(!dir.exists());
        assert_eq!(fs::read_to_string(other.join("mine.txt")).unwrap(), "not of the drive");
        fs::remove_dir_all(other).unwrap();
    }

    #[test]
    fn what_nobody_agreed_to_lose_stays() {
        let dir = temp_dir();
        fs::create_dir(dir.join("Work")).unwrap();
        for name in ["seen.txt", "changed.txt", "open.txt", "Work/seen.txt"] {
            fs::write(dir.join(name), "as it was").unwrap();
        }
        let folder = ExplorerFolder::unconnected(&dir);
        let seen = see(&folder).unwrap();

        // While the question is open. The first has the same size, and the time is put back.
        let time = fs::metadata(dir.join("changed.txt")).unwrap().modified().unwrap();
        fs::write(dir.join("changed.txt"), "as it is.").unwrap();
        fs::File::options().write(true).open(dir.join("changed.txt")).unwrap().set_modified(time).unwrap();
        fs::write(dir.join("Work/new.part"), "a download").unwrap();
        let open = fs::File::options().append(true).open(dir.join("open.txt")).unwrap();

        remove_known(&folder, &Stored::Unknown, Some(&seen)).unwrap();
        let mut left = remove_rest(&dir).unwrap();
        left.sort();
        assert_eq!(left, ["Work/new.part", "changed.txt", "open.txt"].map(|path| path.split('/').collect::<PathBuf>()));
        assert_eq!(fs::read_to_string(dir.join("changed.txt")).unwrap(), "as it is.");
        assert_eq!(fs::read_to_string(dir.join("open.txt")).unwrap(), "as it was");
        assert!(!dir.join("Work/seen.txt").exists());

        // Without anybody's yes, nothing goes.
        drop(open);
        remove_known(&folder, &Stored::Unknown, None).unwrap();
        assert_eq!(remove_rest(&dir).unwrap().len(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_the_settings_and_the_sealed_notes_stay() {
        let dir = temp_dir();
        for file in ["settings.json", "sync.log", "status.json", "folders.json", "crash.log", "account.bin",
            "freshness-1.bin", "older-keys-1", "seen-to-leave.json", "deleted-1.json", "backup-1.json", "backup-record-1.json", "backup-upload-1.json", "pieces-1-2.bin"] {
            fs::write(dir.join(file), "x").unwrap();
        }
        for folder in ["history", "PhotoPreviews", "photo-search", "photo-model"] {
            fs::create_dir(dir.join(folder)).unwrap();
            fs::write(dir.join(folder).join("x"), "x").unwrap();
        }
        forget_in(&dir).unwrap();
        let mut left: Vec<String> =
            fs::read_dir(&dir).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect();
        left.sort();
        assert_eq!(left, ["backup-1.json", "freshness-1.bin", "history", "older-keys-1", "photo-model", "settings.json"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
