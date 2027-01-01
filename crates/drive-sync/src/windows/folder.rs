//! The folder in File Explorer, using the Windows Cloud Files API as OneDrive does: files are
//! listed without being stored, download when opened, and show their state as an icon.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::windows::{
        fs::{MetadataExt, OpenOptionsExt},
        io::AsRawHandle,
    },
    path::{Path, PathBuf, MAIN_SEPARATOR},
    sync::{mpsc::Sender, Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use anyhow::{bail, ensure, Context, Result};
use cloud_filter::{
    error::{CResult, CloudErrorKind},
    filter::{info, ticket, Request, StateWatchEvent, SyncFilter},
    metadata::Metadata,
    placeholder::{ConvertOptions, PinOptions, PinState, Placeholder, UpdateOptions},
    placeholder_create_info::PlaceholderCreateInfo,
    root::{
        Connection, HydrationPolicy, HydrationType, PopulationType, SecurityId, Session,
        SyncRootId, SyncRootIdBuilder, SyncRootInfo,
    },
    usn::Usn,
    utility::WriteAt,
};
use nt_time::FileTime;
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::HANDLE,
        Storage::FileSystem::{
            MoveFileW, FILE_ATTRIBUTE_PINNED, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
            FILE_ATTRIBUTE_UNPINNED, FILE_FLAG_BACKUP_SEMANTICS, FILE_READ_ATTRIBUTES, WRITE_DAC,
        },
        System::{Ioctl::FSCTL_READ_FILE_USN_DATA, IO::DeviceIoControl},
        UI::Shell::{
            SHFileOperationW, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FO_DELETE,
            SHFILEOPSTRUCTW,
        },
    },
};

use super::{account::owner_of, reach, runner::Event, wide};
use crate::{
    engine::{LocalFolder, LocalItem, Stamp, Tag},
    shared,
    vault::{Node, Vault},
};

/// How long an approved deletion may take, for example while a program still has the file open.
const DELETE_WAIT: Duration = Duration::from_secs(60);

/// What the callbacks saw that the next run has to know.
#[derive(Default)]
pub struct Seen {
    /// Items the user deleted or moved out of the folder, also those in such a folder.
    pub deleted: HashSet<Uuid>,
    /// Deletions that were approved but not yet reported as done, by full path. Windows leaves the
    /// report out if this program was the last to have the item open.
    deleting: HashMap<PathBuf, (Uuid, Instant)>,
    /// Where each synced item was last seen, by [`known_key`]. Windows says nothing about a
    /// deletion made while this program has the item open, so then its disappearance has to do.
    known: BTreeMap<String, Tag>,
    /// The version of the contents that a deleted file had. Another device may have stored a newer one.
    deleted_contents: HashMap<Uuid, u64>,
    /// Items moved into the folder, such as from the Recycle Bin. Their tags are out of date.
    restored: HashSet<PathBuf>,
}

impl Seen {
    /// Forget what was last seen at `path` and inside it, and return it with the rest of its key.
    fn take_known(&mut self, path: &Path) -> Vec<(String, Tag)> {
        let key = known_key(path);
        let inside = format!("{key}{MAIN_SEPARATOR}");
        let below = self.known.range(inside.clone()..).map(|(key, _)| key);
        let mut keys: Vec<String> = below.take_while(|key| key.starts_with(&inside)).cloned().collect();
        keys.push(key.clone());
        let take = |at: String| Some((at[key.len()..].to_string(), self.known.remove(&at)?));
        keys.into_iter().filter_map(take).collect()
    }

    /// The user deleted what was at `path`. Windows says nothing about what was in a folder.
    fn note_deleted(&mut self, path: &Path) {
        for (_, tag) in self.take_known(path) {
            self.deleted_contents.insert(tag.id, tag.content_version);
            self.deleted.insert(tag.id);
        }
    }
}

pub struct ExplorerFolder {
    root: PathBuf,
    drive: Drive,
    seen: Arc<Mutex<Seen>>,
}

/// Windows does not tell upper from lower case in names.
fn known_key(relative: &Path) -> String {
    relative.to_string_lossy().to_lowercase()
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// How often a file was written to, as the disk itself counts. 0 if it does not.
fn writes(path: &Path) -> u64 {
    let read = || -> Option<u64> {
        let file = OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES.0)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
            .open(path)
            .ok()?;
        // Aligned as the record in it has to be.
        let mut record = [0u64; 128];
        let mut length = 0;
        unsafe {
            DeviceIoControl(
                HANDLE(file.as_raw_handle()),
                FSCTL_READ_FILE_USN_DATA,
                None,
                0,
                Some(record.as_mut_ptr().cast()),
                size_of_val(&record) as u32,
                Some(&mut length),
                None,
            )
        }
        .ok()?;
        // USN_RECORD_V2: the length, the version, two file numbers and then the count.
        let is_v2 = (record[0] >> 32) as u16 == 2;
        (is_v2 && length >= 32).then_some(record[3])
    };
    read().unwrap_or(0)
}

/// Move a file to the Recycle Bin, or fail.
pub(super) fn to_recycle_bin(path: &Path) -> Result<()> {
    // The list of files ends with an empty one.
    let mut from = wide(path);
    from.push(0);
    let mut action = SHFILEOPSTRUCTW {
        wFunc: FO_DELETE,
        pFrom: PCWSTR(from.as_ptr()),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT).0 as u16,
        ..Default::default()
    };
    let failed = unsafe { SHFileOperationW(&mut action) };
    ensure!(failed == 0 && !action.fAnyOperationsAborted.as_bool(), "Windows answered {failed:#x}");
    ensure!(fs::symlink_metadata(path).is_err(), "it is still there");
    Ok(())
}

fn root_id(fingerprint: &str) -> Result<SyncRootId> {
    Ok(SyncRootIdBuilder::new("OpsDeskDrive")
        .user_security_id(SecurityId::current_user()?)
        .account_name(fingerprint)
        .build())
}

/// Who is signed in to Windows, as it writes that itself.
pub(super) fn user_id() -> Result<std::ffi::OsString> {
    Ok(root_id("")?.to_components().1.to_os_string())
}

/// Take the folder out of File Explorer's sidebar. Downloaded files stay on disk.
pub fn unregister(fingerprint: &str) -> Result<()> {
    Ok(root_id(fingerprint)?.unregister()?)
}

impl ExplorerFolder {
    /// Show `root` in File Explorer and start answering requests for its files.
    pub fn connect(
        root: &Path,
        icon: &Path,
        vault: Arc<Vault>,
        events: Sender<Event>,
    ) -> Result<(Self, Connection<Callbacks>)> {
        let drive = Drive::of(root, Some(vault.fingerprint()));
        let id = root_id(&vault.fingerprint())?;
        let is_new = !root.exists();
        fs::create_dir_all(root)?;
        if is_new || !id.is_registered()? {
            let _ = id.unregister();
            let name = root.file_name().context("the folder has no name")?;
            let info = SyncRootInfo::default()
                .with_display_name(name)
                .with_icon(format!("{},0", icon.display()))
                .with_version(env!("CARGO_PKG_VERSION"))
                .with_hydration_type(HydrationType::Progressive)
                .with_hydration_policy(HydrationPolicy::AutoDehydrationAllowed)
                .with_population_type(PopulationType::AlwaysFull)
                .with_allow_pinning(true)
                .with_path(root)?;
            id.register(info).context("Windows refused the folder")?;
        }
        let seen = Arc::new(Mutex::new(Seen::default()));
        let callbacks = Callbacks {
            root: root.to_path_buf(),
            vault,
            seen: seen.clone(),
            events: Mutex::new(events),
            last_node: Mutex::default(),
        };
        let connection = Session::new()
            .connect(root, callbacks)
            .context("could not connect to the folder")?;
        let folder = Self { root: root.to_path_buf(), drive, seen };
        // The first run may have to wait for a connection. What is deleted until then counts as well.
        if let Err(err) = folder.scan() {
            super::account::log(&format!("could not look at the folder: {err:#}"));
        }
        Ok((folder, connection))
    }

    /// The folder without a sync session, so nothing is downloaded and nobody hears of changes.
    pub fn unconnected(root: &Path) -> Self {
        let drive = Drive::of(root, owner_of(root));
        Self { root: root.to_path_buf(), drive, seen: Arc::new(Mutex::new(Seen::default())) }
    }

    /// Read the folder without connecting a sync session, for checking a choice first.
    pub fn scan_existing(root: &Path) -> Result<Vec<LocalItem>> {
        if !root.exists() {
            return Ok(Vec::new());
        }
        Self::unconnected(root).scan()
    }

    /// Where `path` is on disk, in a form that reaches it however long or unusual it is.
    pub(super) fn full(&self, path: &Path) -> PathBuf {
        reach(self.root.join(path))
    }

    pub fn take_deleted(&self) -> HashSet<Uuid> {
        self.finish_deletes();
        let mut seen = lock(&self.seen);
        let deleted = std::mem::take(&mut seen.deleted);
        // One that is put back later is a new arrival.
        seen.known.retain(|_, tag| !deleted.contains(&tag.id));
        deleted
    }

    /// Whether deletions are waiting to be taken.
    pub fn has_deleted(&self) -> bool {
        self.finish_deletes();
        !lock(&self.seen).deleted.is_empty()
    }

    /// Look for approved deletions that Windows never reported as done.
    fn finish_deletes(&self) {
        let waiting = lock(&self.seen).deleting.clone();
        for (path, (id, since)) in waiting {
            let gone = match synced_state(&path) {
                // Something else may have taken its place.
                Ok(now) => now.is_none_or(|(tag, _)| tag.id != id),
                Err(err) => err
                    .downcast_ref::<io::Error>()
                    .is_some_and(|err| err.kind() == io::ErrorKind::NotFound),
            };
            // One that did not go through must not be mistaken for a later removal.
            if !gone && since.elapsed() < DELETE_WAIT {
                continue;
            }
            let mut seen = lock(&self.seen);
            // Unless it was reported meanwhile.
            if seen.deleting.remove(&path).is_some() && gone {
                seen.deleted.insert(id);
                if let Some(relative) = relative_to(&self.root, &path) {
                    seen.note_deleted(&relative);
                }
            }
        }
    }

    pub fn restore_deleted(&self, ids: HashSet<Uuid>) {
        lock(&self.seen).deleted.extend(ids);
    }

    /// Items deleted before this program was started, with the contents that each had if that is known.
    pub fn know_deleted(&self, saved: &HashMap<Uuid, Option<u64>>) {
        let known = saved.iter().filter_map(|(id, contents)| Some((*id, (*contents)?)));
        lock(&self.seen).deleted_contents.extend(known);
    }

    /// Carry out "Always keep on this device" and "Free up space".
    pub fn apply_pins(&self) -> Result<()> {
        for item in self.scan()? {
            let path = self.full(&item.path);
            let Ok(attributes) = fs::metadata(&path).map(|m| m.file_attributes()) else {
                continue;
            };
            let online_only = attributes & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 != 0;
            if item.is_dir || item.edited || item.tag.is_none() {
                continue;
            }
            if attributes & FILE_ATTRIBUTE_PINNED.0 != 0 && online_only {
                // One file that cannot be downloaded must not hold up the others.
                if let Err(err) = Placeholder::open(&path).and_then(|mut file| file.hydrate(..)) {
                    super::account::log(&format!("could not keep {path:?} on this device: {err}"));
                }
            } else if attributes & FILE_ATTRIBUTE_UNPINNED.0 != 0 && !online_only {
                // Fails while the file is open, in which case it is done later.
                if let Ok(mut file) = Placeholder::options().exclusive().write_access().open(&path)
                {
                    let options = UpdateOptions::default().update_if_in_sync().dehydrate();
                    let _ = file.update(options, None);
                }
            }
        }
        Ok(())
    }

    fn walk(&self, dir: &Path, items: &mut Vec<LocalItem>) -> Result<()> {
        let entries = match fs::read_dir(self.full(dir)) {
            // Deleted since its parent was read. The top folder has to exist.
            Err(e) if e.kind() == io::ErrorKind::NotFound && !dir.as_os_str().is_empty() => {
                return Ok(())
            }
            entries => entries.with_context(|| format!("could not read {}", dir.display()))?,
        };
        for entry in entries {
            let entry = entry?;
            let file_type = entry.file_type()?;
            if file_type.is_symlink() {
                crate::event_log::global()
                    .log_file_skipped(crate::event_log::FileSkipReason::ReparsePoint, 1);
                continue;
            }
            let path = dir.join(entry.file_name());
            let info = match open_for(&self.full(&path), FILE_READ_ATTRIBUTES.0) {
                Ok(handle) => handle.info()?,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("could not read {path:?}")),
            };
            let is_dir = file_type.is_dir();
            let restored = lock(&self.seen).restored.contains(&path);
            let tag = info
                .as_ref()
                .filter(|_| !restored)
                .and_then(|info| self.drive.own_tag(info.blob()));
            items.push(LocalItem {
                path: path.clone(),
                is_dir,
                edited: !is_dir && tag.is_some() && info.is_some_and(|info| !info.is_in_sync()),
                tag,
            });
            if is_dir {
                self.walk(&path, items)?;
            }
        }
        Ok(())
    }
}

fn parse_tag(blob: &[u8]) -> Option<Tag> {
    serde_json::from_slice(blob).ok()
}

/// What Windows keeps with each item.
#[derive(Serialize, Deserialize)]
struct Kept {
    /// The fingerprint of the drive that the tag is of. Not from before there were shared folders.
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    drive: Option<String>,
    #[serde(flatten)]
    tag: Tag,
}

/// The drive that a folder on this PC is of.
#[derive(Debug)]
struct Drive {
    /// `None` if nothing says so.
    fingerprint: Option<String>,
    is_shared: bool,
}

impl Drive {
    fn of(root: &Path, fingerprint: Option<String>) -> Self {
        let is_shared = root.parent().and_then(Path::file_name).is_some_and(|name| name == shared::PLACE);
        Self { fingerprint, is_shared }
    }

    fn keep(&self, tag: &Tag) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(&Kept { drive: self.fingerprint.clone(), tag: tag.clone() })?)
    }

    /// `None` if the item came from the folder of another drive. It keeps the tag from there when it is moved, and
    /// is new here.
    fn own_tag(&self, blob: &[u8]) -> Option<Tag> {
        let Kept { drive, tag } = serde_json::from_slice(blob).ok()?;
        let is_own = match (&drive, &self.fingerprint) {
            (Some(drive), Some(own)) => drive == own,
            (Some(_), None) => true,
            // In a shared folder, every tag of its own says so.
            (None, _) => !self.is_shared,
        };
        is_own.then_some(tag)
    }
}

/// Open a file or folder for its properties only, which works while programs have it open.
fn open_for(path: &Path, access: u32) -> io::Result<Placeholder> {
    let file = OpenOptions::new()
        .access_mode(access)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
        .open(path)?;
    Ok(file.into())
}

/// The tag of a synced item, and whether it is unchanged since. `None` if it was never synced.
pub(super) fn synced_state(path: &Path) -> Result<Option<(Tag, bool)>> {
    let info = open_for(path, FILE_READ_ATTRIBUTES.0)?.info()?;
    Ok(info.and_then(|info| Some((parse_tag(info.blob())?, info.is_in_sync()))))
}

/// `path` relative to `root`, or `None` if it is outside.
pub(super) fn relative_to(root: &Path, path: &Path) -> Option<PathBuf> {
    let clean = |p: &Path| p.to_string_lossy().trim_start_matches(r"\\?\").to_string();
    let (path, root) = (clean(path), clean(root));
    let head = path.get(..root.len())?;
    let rest = &path[root.len()..];
    (head.eq_ignore_ascii_case(&root) && (rest.is_empty() || rest.starts_with('\\')))
        .then(|| PathBuf::from(rest.trim_start_matches('\\')))
}

fn metadata_for(node: &Node) -> Metadata {
    let time = FileTime::from_unix_time_secs(node.updated_at).unwrap_or(FileTime::UNIX_EPOCH);
    let metadata = if node.is_dir() {
        Metadata::directory()
    } else {
        Metadata::file().size(node.size())
    };
    metadata.created(time).written(time).changed(time)
}

impl LocalFolder for ExplorerFolder {
    fn scan(&self) -> Result<Vec<LocalItem>> {
        let mut items = Vec::new();
        self.walk(Path::new(""), &mut items)?;
        // Nothing is taken out here: what is missing may be a deletion not yet reported.
        let known = items
            .iter()
            .filter_map(|item| Some((known_key(&item.path), item.tag.clone()?)));
        lock(&self.seen).known.extend(known);
        Ok(items)
    }

    fn stamp(&self, path: &Path) -> Result<Stamp> {
        let full = self.full(path);
        // First, so that a write in between shows the next time.
        let writes = writes(&full);
        let metadata = fs::metadata(full)?;
        Ok(Stamp { size: metadata.file_size(), modified: metadata.last_write_time(), writes })
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Read>> {
        Ok(Box::new(File::open(self.full(path))?))
    }

    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        let parent = path.parent().unwrap_or(Path::new(""));
        let mut info = PlaceholderCreateInfo::new(path.file_name().context("no name")?)
            .metadata(metadata_for(node))
            .blob(self.drive.keep(tag)?)
            .mark_in_sync();
        if node.is_dir() {
            info = info.has_no_children();
        }
        info.create(self.full(parent))?;
        lock(&self.seen).known.insert(known_key(path), tag.clone());
        Ok(())
    }

    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        let full = self.full(path);
        // Windows refuses to drop the contents of a file marked "Always keep on this device". The
        // mark cannot be changed through the exclusive handle used for the update.
        let set_pin = |state| -> Result<()> {
            open_for(&full, FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0)?
                .mark_pin(state, PinOptions::default())?;
            Ok(())
        };
        let info = open_for(&full, FILE_READ_ATTRIBUTES.0)?.info()?;
        let pinned = info.is_some_and(|info| matches!(info.pin_state(), PinState::Pinned));
        if pinned {
            set_pin(PinState::Unspecified)?;
        }
        let updated = (|| {
            let mut file = Placeholder::options().exclusive().write_access().open(&full)?;
            let info = file.info()?.context("not a synced file")?;
            ensure!(info.is_in_sync(), "it was edited just now");
            let blob = self.drive.keep(tag)?;
            let options = UpdateOptions::default()
                .metadata(metadata_for(node))
                .blob(&blob)
                .update_if_in_sync()
                .mark_in_sync()
                .dehydrate();
            file.update(options, None)?;
            lock(&self.seen).known.insert(known_key(path), tag.clone());
            Ok(())
        })();
        if pinned {
            set_pin(PinState::Pinned)?;
        }
        updated
    }

    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()> {
        let full = self.full(path);
        // Before the tag, which counts as a write too.
        let stamp = match stamp {
            Some(stamp) if self.stamp(path)? == stamp => Some(stamp),
            _ => None,
        };
        let is_dir = fs::metadata(&full)?.is_dir();
        let mut item = open_for(&full, FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0)?;
        let blob = self.drive.keep(tag)?;
        // Filled in below, so that Windows can tell if the file is written to after that.
        let mut usn = Usn::default();
        if item.info()?.is_none() {
            let options = ConvertOptions::default().blob(blob);
            item.convert_to_placeholder(options, &mut usn)?;
        } else {
            item.update(UpdateOptions::default().blob(&blob), &mut usn)?;
        }
        if is_dir {
            item.mark_in_sync(true, None)?;
        } else if let Some(stamp) = stamp
            && self.stamp(path)?.is_like(&stamp)
        {
            item.mark_in_sync(true, &mut usn)?;
        }
        let mut seen = lock(&self.seen);
        seen.restored.remove(path);
        seen.known.insert(known_key(path), tag.clone());
        Ok(())
    }

    fn mark_edited(&self, path: &Path) -> Result<()> {
        open_for(&self.full(path), FILE_READ_ATTRIBUTES.0 | WRITE_DAC.0)?.mark_in_sync(false, None)?;
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        // Not a deletion by the user.
        let known = lock(&self.seen).take_known(from);
        let before = synced_state(&self.full(from))?;
        let stamp = self.stamp(from)?;
        // Unlike `fs::rename`, this never replaces an existing file.
        let (old, new) = (wide(self.full(from)), wide(self.full(to)));
        unsafe { MoveFileW(PCWSTR(old.as_ptr()), PCWSTR(new.as_ptr())) }?;
        let known = known.into_iter().map(|(rest, tag)| (known_key(to) + &rest, tag));
        lock(&self.seen).known.extend(known);
        // Windows takes the rename for a change by the user, and the file would no longer accept
        // new contents from the vault.
        if let Some((tag, unchanged)) = before {
            // The new name counts as a write.
            let now = self.stamp(to)?;
            self.mark_synced(to, &tag, (unchanged && now.is_like(&stamp)).then_some(now))?;
        }
        Ok(())
    }

    fn remove(&self, path: &Path, tag: &Tag) -> Result<()> {
        let full = self.full(path);
        let info = open_for(&full, FILE_READ_ATTRIBUTES.0)?.info()?;
        let info = info.context("not a synced item")?;
        let same = parse_tag(info.blob()).is_some_and(|now| now.id == tag.id);
        ensure!(same, "it was replaced just now");
        // Not a deletion by the user.
        lock(&self.seen).known.retain(|_, other| other.id != tag.id);
        if fs::metadata(&full)?.is_dir() {
            for junk in ["desktop.ini", "Thumbs.db"] {
                let _ = fs::remove_file(full.join(junk));
            }
            fs::remove_dir(full)?;
        } else if info.is_in_sync() {
            fs::remove_file(full)?;
        } else {
            bail!("it was edited just now");
        }
        Ok(())
    }

    fn recycle(&self, path: &Path, tag: &Tag) -> Result<()> {
        // Without its contents there is nothing to get back.
        if fs::metadata(self.full(path))?.is_dir() || !self.is_here(path) {
            return self.remove(path, tag);
        }
        let (now, unchanged) = synced_state(&self.full(path))?.context("not a synced item")?;
        ensure!(now.id == tag.id, "it was replaced just now");
        ensure!(unchanged, "it was edited just now");
        // Not a deletion by the user.
        lock(&self.seen).known.retain(|_, other| other.id != tag.id);
        // The shell knows no names in the form that reaches everything.
        match to_recycle_bin(&self.root.join(path)) {
            Ok(()) => Ok(()),
            // Such as on a disk without one. The file is in the trash of the drive.
            Err(err) => {
                super::account::log(&format!("no Recycle Bin for {path:?}: {err:#}"));
                self.remove(path, tag)
            }
        }
    }

    fn is_here(&self, path: &Path) -> bool {
        fs::metadata(self.full(path))
            .is_ok_and(|metadata| metadata.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 == 0)
    }

    fn deleted_contents(&self, id: Uuid) -> Option<u64> {
        lock(&self.seen).deleted_contents.get(&id).copied()
    }

    fn removed_by_user(&self, id: Uuid) -> bool {
        self.finish_deletes();
        let mut seen = lock(&self.seen);
        if seen.deleted.contains(&id) || seen.deleting.values().any(|(other, _)| *other == id) {
            return true;
        }
        let paths = seen.known.iter().filter(|(_, other)| other.id == id);
        let paths: Vec<PathBuf> = paths.map(|(path, _)| PathBuf::from(path)).collect();
        // Never here, or everything is gone, which says nothing about this item.
        if paths.is_empty() || !self.root.is_dir() {
            return false;
        }
        let missing = |path: &PathBuf| {
            fs::symlink_metadata(self.full(path)).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        };
        // If it is still there after all, the next run finds it.
        if paths.iter().all(missing) {
            paths.iter().for_each(|path| seen.note_deleted(path));
        }
        true
    }

    fn lost_tag(&self, path: &Path) -> Option<Tag> {
        let seen = lock(&self.seen);
        // Moved here from elsewhere, so not what used to be here.
        if seen.restored.contains(path) {
            return None;
        }
        seen.known.get(&known_key(path)).cloned()
    }

    fn saved_at(&self, path: &Path) -> Option<i64> {
        // Windows counts tenths of microseconds since 1601.
        let ticks = i64::try_from(self.stamp(path).ok()?.modified).ok()?;
        Some(ticks / 10_000_000 - 11_644_473_600)
    }
}

/// Answers Windows when something happens to the folder's files.
pub struct Callbacks {
    root: PathBuf,
    vault: Arc<Vault>,
    seen: Arc<Mutex<Seen>>,
    events: Mutex<Sender<Event>>,
    /// Saves asking the server again for each part of a file.
    last_node: Mutex<Option<Node>>,
}

impl Callbacks {
    /// Take items that disappeared while the folder was being watched as deleted by the user. One
    /// that only moved within the folder is found again by its tag, which undoes this.
    fn note_missing(&self, paths: &[PathBuf]) {
        let missing = |path: &Path| {
            fs::symlink_metadata(path).is_err_and(|err| err.kind() == io::ErrorKind::NotFound)
        };
        for path in paths.iter().filter(|path| missing(path)) {
            // With the whole folder gone, nothing is known about what was in it.
            if !self.root.is_dir() {
                return;
            }
            let Some(relative) = relative_to(&self.root, path) else {
                continue;
            };
            lock(&self.seen).note_deleted(&relative);
        }
    }

    fn wake(&self) {
        let _ = lock(&self.events).send(Event::Changed);
    }

    fn node_for(&self, tag: &Tag) -> Result<Node> {
        let fits = |n: &Node| n.id == tag.id && n.content_version() == tag.content_version;
        if let Some(node) = lock(&self.last_node).as_ref().filter(|n| fits(n)) {
            return Ok(node.clone());
        }
        let node = self.vault.node(tag.id)?;
        ensure!(fits(&node), "a newer version is on its way");
        *lock(&self.last_node) = Some(node.clone());
        Ok(node)
    }

    fn download(
        &self,
        request: &Request,
        ticket: &ticket::FetchData,
        info: &info::FetchData,
    ) -> Result<()> {
        let tag = parse_tag(request.file_blob()).context("unknown file")?;
        let node = self.node_for(&tag)?;
        ensure!(node.size() == request.file_size(), "the size changed");
        self.vault
            .read(&node, info.required_file_range(), |offset, bytes| {
                ticket.write_at(bytes, offset)?;
                Ok(())
            })
    }
}

fn refused(_: windows::core::Error) -> CloudErrorKind {
    CloudErrorKind::Unsuccessful
}

/// Whether `path` is, or contains, a file whose contents are only in the vault.
fn is_online_only(path: &Path) -> bool {
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return false;
    };
    if metadata.is_dir() {
        return fs::read_dir(path)
            .is_ok_and(|mut entries| entries.any(|e| e.is_ok_and(|e| is_online_only(&e.path()))));
    }
    metadata.file_attributes() & FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS.0 != 0
}

fn collect(path: &Path, relative: &Path, into: &mut HashSet<PathBuf>) {
    into.insert(relative.to_path_buf());
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        for entry in fs::read_dir(path).into_iter().flatten().flatten() {
            collect(&entry.path(), &relative.join(entry.file_name()), into);
        }
    }
}

impl SyncFilter for Callbacks {
    fn fetch_data(
        &self,
        request: Request,
        ticket: ticket::FetchData,
        info: info::FetchData,
    ) -> CResult<()> {
        let started = Instant::now();
        match self.download(&request, &ticket, &info) {
            Ok(()) => {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                crate::event_log::global().log_downloads_finished(1, 0, 0, duration_ms);
                Ok(())
            }
            Err(err) => {
                let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
                let logger = crate::event_log::global();
                logger.log_downloads_finished(0, 1, 0, duration_ms);
                logger.log_error_or_offline(
                    crate::event_log::SyncAction::Download,
                    crate::event_log::OfflineOperation::Download,
                    &err,
                );
                super::account::log(&format!("could not open {:?}: {err:#}", request.path()));
                Err(CloudErrorKind::NetworkUnavailable)
            }
        }
    }

    fn dehydrate(
        &self,
        _: Request,
        ticket: ticket::Dehydrate,
        _: info::Dehydrate,
    ) -> CResult<()> {
        ticket.pass().map_err(refused)
    }

    fn delete(&self, request: Request, ticket: ticket::Delete, info: info::Delete) -> CResult<()> {
        if let Some(tag) = parse_tag(request.file_blob())
            && !info.is_undelete()
        {
            let mut seen = lock(&self.seen);
            seen.deleted_contents.insert(tag.id, tag.content_version);
            seen.deleting.insert(request.path(), (tag.id, Instant::now()));
            drop(seen);
            self.wake();
        }
        ticket.pass().map_err(refused)
    }

    fn deleted(&self, request: Request, _: info::Deleted) {
        let mut seen = lock(&self.seen);
        if let Some((id, _)) = seen.deleting.remove(&request.path()) {
            seen.deleted.insert(id);
            if let Some(relative) = relative_to(&self.root, &request.path()) {
                seen.note_deleted(&relative);
            }
        }
        drop(seen);
        self.wake();
    }

    fn rename(&self, request: Request, ticket: ticket::Rename, info: info::Rename) -> CResult<()> {
        let leaving = info.source_in_scope() && !info.target_in_scope();
        let target = info.target_path().to_string_lossy().to_lowercase();
        // Outside the folder nothing could download the contents any more.
        if leaving && !target.contains(r"\$recycle.bin\") && is_online_only(&request.path()) {
            return Err(CloudErrorKind::NotSupported);
        }
        ticket.pass().map_err(refused)
    }

    fn renamed(&self, request: Request, info: info::Renamed) {
        let from = relative_to(&self.root, &info.source_path());
        let to = relative_to(&self.root, &request.path());
        match (from, to) {
            (Some(from), None) => {
                if let Some(tag) = parse_tag(request.file_blob()) {
                    let mut seen = lock(&self.seen);
                    seen.note_deleted(&from);
                    seen.deleted_contents.insert(tag.id, tag.content_version);
                    seen.deleted.insert(tag.id);
                }
            }
            (None, Some(to)) => {
                collect(&request.path(), &to, &mut lock(&self.seen).restored);
            }
            _ => {}
        }
        self.wake();
    }

    fn state_changed(&self, event: StateWatchEvent) {
        match event {
            StateWatchEvent::Stopped(err) => {
                super::account::log(&format!("stopped watching the folder: {err}"));
                let _ = lock(&self.events).send(Event::Reconnect);
            }
            StateWatchEvent::Changed(paths) => {
                self.note_missing(&paths);
                self.wake();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_deleted_folder_takes_what_was_last_seen_in_it() {
        let mut seen = Seen::default();
        let ids: HashMap<&str, Uuid> = [r"Photos", r"Photos\2020\Old.jpg", r"Photos\new.jpg", r"Photos 2", r"Photos 2\x.jpg", r"photo"]
            .map(|path| (path, Uuid::new_v4()))
            .into();
        for (path, id) in &ids {
            let tag = Tag { id: *id, version: 5, content_version: 3, parent: None, name: String::new() };
            seen.known.insert(known_key(Path::new(path)), tag);
        }
        seen.note_deleted(Path::new("PHOTOS"));
        let gone = HashSet::from([ids["Photos"], ids[r"Photos\2020\Old.jpg"], ids[r"Photos\new.jpg"]]);
        assert_eq!(seen.deleted, gone);
        assert!(gone.iter().all(|id| seen.deleted_contents[id] == 3));
        assert_eq!(seen.known.len(), 3);
        // Said twice, as Windows may do.
        seen.note_deleted(Path::new("Photos"));
        assert_eq!(seen.deleted, gone);

        let moved = seen.take_known(Path::new("Photos 2"));
        let mut rest: Vec<&str> = moved.iter().map(|(rest, _)| rest.as_str()).collect();
        rest.sort();
        assert_eq!(rest, ["", r"\x.jpg"]);
    }

    #[test]
    fn a_tag_counts_only_in_the_folder_of_its_own_drive() {
        let root = |name: &str| Path::new(r"C:\Users\me").join(name);
        let (own, family) = (root("OpsDesk Drive"), root(shared::PLACE).join("Family"));
        let of = |root: &Path, drive: &str| Drive::of(root, Some(drive.to_string()));
        let tag = Tag { id: Uuid::new_v4(), version: 2, content_version: 1, parent: None, name: "a.txt".into() };
        let (mine, shared) = (of(&own, "mine"), of(&family, "family"));
        assert!(!mine.is_shared && shared.is_shared);

        assert_eq!(mine.own_tag(&mine.keep(&tag).unwrap()).as_ref(), Some(&tag));
        assert_eq!(shared.own_tag(&shared.keep(&tag).unwrap()).as_ref(), Some(&tag));
        // Moved from one to the other, in both directions.
        assert_eq!(shared.own_tag(&mine.keep(&tag).unwrap()), None);
        assert_eq!(mine.own_tag(&shared.keep(&tag).unwrap()), None);
        // From an earlier version, which only knew the own drive.
        let before = serde_json::to_vec(&tag).unwrap();
        assert_eq!(mine.own_tag(&before).as_ref(), Some(&tag));
        assert_eq!(shared.own_tag(&before), None);
        // An earlier version reads what this one writes.
        assert_eq!(parse_tag(&mine.keep(&tag).unwrap()).as_ref(), Some(&tag));
        // If nobody knows whose folder it is, every tag counts, as it did before.
        let unknown = Drive::of(&own, None);
        assert_eq!(unknown.own_tag(&shared.keep(&tag).unwrap()).as_ref(), Some(&tag));
        assert_eq!(mine.own_tag(b"something else"), None);
    }

    fn scratch(name: &str) -> PathBuf {
        let path = std::env::temp_dir().join(format!("opsdesk-{}-{name}", Uuid::new_v4()));
        fs::write(&path, b"before").unwrap();
        path
    }

    #[test]
    fn a_write_shows_although_size_and_time_stay() {
        let path = scratch("writes.txt");
        let (count, time) = (writes(&path), fs::metadata(&path).unwrap().modified().unwrap());
        assert_eq!(writes(&path), count);
        if count == 0 {
            // This disk does not count.
            return;
        }
        let mut file = OpenOptions::new().write(true).open(&path).unwrap();
        io::Write::write_all(&mut file, b"after!").unwrap();
        file.set_modified(time).unwrap();
        drop(file);
        let metadata = fs::metadata(&path).unwrap();
        assert_eq!((metadata.len(), metadata.modified().unwrap()), (6, time));
        assert!(writes(&path) > count);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn a_file_goes_to_the_recycle_bin() {
        // Not on somebody's own PC.
        if std::env::var_os("CI").is_none() {
            return;
        }
        let path = scratch("bin.txt");
        to_recycle_bin(&path).unwrap();
        assert!(!path.exists());
        assert!(to_recycle_bin(&path).is_err());
    }
}
