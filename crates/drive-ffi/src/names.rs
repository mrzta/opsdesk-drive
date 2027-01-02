//! What is stored, kept up to date from the server's list of changes: for showing it without
//! reading everything again, and so that storing a name again makes a new version of the file, or
//! uses the folder that is there, instead of a second item with the same name.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard, PoisonError},
    thread,
    time::{Duration, Instant},
};

use drive_core::{
    client::is_media,
    freshness::{self, check_older_keys, Freshness, FreshnessError, Shown},
    key_mark, vault_fingerprint, KeyMark, PreviewKey, SecretKey,
};
use uuid::Uuid;

use super::shared_folders::has_new_key;
use super::{
    decrypt_node_summary, parallel, resolve_display_path, shown_entry, ChangesResponse,
    Details, DriveClient, DriveError, NodeResponse, NodeSummary, TrashItemDto, UnlockedVault,
};

/// After this many changes elsewhere, one full list is quicker than asking for each item.
const MAX_CATCH_UP: usize = 50;
/// Read everything again after this long, in case the server went back to a backup unnoticed.
const MAX_AGE: Duration = Duration::from_secs(6 * 60 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct Place {
    pub parent: Option<Uuid>,
    pub is_dir: bool,
    pub name: String,
}

struct Item {
    parent: Option<Uuid>,
    is_dir: bool,
    /// Only if the name is authenticated.
    place: Option<Place>,
    /// With the name as it is shown.
    details: Details,
    version: i64,
    updated_at: i64,
    added_at: i64,
    contents_at: Option<i64>,
}

impl Item {
    fn open(vault: &UnlockedVault, node: &NodeResponse) -> Self {
        let opened = decrypt_node_summary(vault, node);
        let place = match &opened {
            Ok((details, true)) => {
                let name = details.name.clone();
                Some(Place { parent: node.parent_id, is_dir: node.is_dir, name })
            }
            _ => None,
        };
        Self {
            parent: node.parent_id,
            is_dir: node.is_dir,
            place,
            details: shown_entry(node.id, opened),
            version: node.version,
            updated_at: node.changed_at(),
            added_at: node.created_at.unwrap_or(node.updated_at),
            contents_at: node.contents_at,
        }
    }
}

/// A photo or video in the drive.
pub(crate) struct Media {
    pub id: Uuid,
    pub version: u64,
    pub content: [u8; 32],
    pub is_video: bool,
    pub size_bytes: u64,
    at: i64,
}

struct Index {
    /// The newest change this covers.
    seq: i64,
    /// The server's name for the history that `seq` counts in.
    history: Option<Uuid>,
    read_at: Instant,
    /// Every change made before this moment is in.
    current_at: Instant,
    by_place: HashMap<Place, Uuid>,
    by_id: HashMap<Uuid, Item>,
}

impl Index {
    fn new(
        vault: &UnlockedVault,
        current_at: Instant,
        (seq, history): (i64, Option<Uuid>),
        nodes: &[NodeResponse],
    ) -> Self {
        let mut index = Self {
            seq,
            history,
            read_at: current_at,
            current_at,
            by_place: HashMap::with_capacity(nodes.len()),
            by_id: HashMap::with_capacity(nodes.len()),
        };
        let threads = thread::available_parallelism().map_or(1, |n| n.get()).min(8);
        thread::scope(|scope| {
            let parts: Vec<_> = nodes
                .chunks(nodes.len().div_ceil(threads).max(1))
                .map(|part| {
                    scope.spawn(move || {
                        part.iter().map(|node| (node.id, Item::open(vault, node))).collect::<Vec<_>>()
                    })
                })
                .collect();
            for part in parts {
                for (id, item) in part.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)) {
                    index.insert(id, item);
                }
            }
        });
        index
    }

    fn remove(&mut self, id: Uuid) {
        if let Some(Item { place: Some(place), .. }) = self.by_id.remove(&id)
            && self.by_place.get(&place) == Some(&id)
        {
            self.by_place.remove(&place);
        }
    }

    fn insert(&mut self, id: Uuid, item: Item) {
        if let Some(place) = &item.place {
            self.by_place.insert(place.clone(), id);
        }
        self.by_id.insert(id, item);
    }

    fn versions(&self) -> Vec<(Uuid, u64)> {
        let version = |item: &Item| u64::try_from(item.version).unwrap_or(0);
        self.by_id.iter().map(|(id, item)| (*id, version(item))).collect()
    }

    /// The files in the drive that have one of these contents.
    fn having(&self, contents: &HashSet<[u8; 32]>) -> Vec<(Uuid, [u8; 32])> {
        let content = |item: &Item| item.details.content.filter(|content| contents.contains(content));
        self.by_id.iter().filter_map(|(id, item)| Some((*id, content(item)?))).collect()
    }

    /// The files with one of these contents that do not say when they were taken.
    fn undated(&self, contents: &HashMap<[u8; 32], i64>) -> Vec<(Uuid, i64)> {
        let date = |item: &Item| contents.get(&item.details.content?).copied();
        self.by_id
            .iter()
            .filter(|(_, item)| is_media(&item.details.mime_type))
            .filter(|(_, item)| item.details.dated_at().is_none())
            .filter_map(|(id, item)| Some((*id, date(item)?)))
            .collect()
    }

    /// Newest first.
    fn summaries(&self) -> Vec<NodeSummary> {
        let mut items: Vec<_> = self.by_id.iter().collect();
        items.sort_unstable_by_key(|(id, item)| (std::cmp::Reverse(item.updated_at), **id));
        items
            .into_iter()
            .map(|(id, item)| NodeSummary {
                node_id: id.to_string(),
                parent_id: item.parent.map(|id| id.to_string()),
                is_dir: item.is_dir,
                name: item.details.name.clone(),
                path: resolve_display_path(*id, |id| {
                    self.by_id.get(&id).map(|item| (item.parent, item.details.name.as_str()))
                }),
                size_bytes: item.details.size_bytes,
                mime_type: item.details.mime_type.clone(),
                version: u64::try_from(item.version).unwrap_or(1),
                updated_at: item.updated_at,
                added_at: item.added_at,
                taken_at: item.details.taken_at,
                dated_at: item.details.dated_at(),
                starred: item.details.marks.starred,
                albums: item.details.marks.albums.clone(),
                content_id: item.details.content_id(),
            })
            .collect()
    }
}

#[derive(Default)]
pub(crate) struct Names {
    index: Mutex<Option<Index>>,
    /// Where this device remembers how new the server has been, if it does.
    pub(crate) history: Mutex<Option<PathBuf>>,
    busy: Mutex<HashSet<Place>>,
    freed: Condvar,
}

/// Held while storing something at a place, so that two uploads at once do not both find it empty.
pub(crate) struct Claim<'a> {
    names: &'a Names,
    pub place: Place,
}

impl Names {
    pub fn forget(&self) {
        *lock(&self.index) = None;
    }

    pub fn claim(&self, place: Place) -> Claim<'_> {
        let mut busy = lock(&self.busy);
        while !busy.insert(place.clone()) {
            busy = self.freed.wait(busy).unwrap_or_else(PoisonError::into_inner);
        }
        Claim { names: self, place }
    }
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        lock(&self.names.busy).remove(&self.place);
        self.names.freed.notify_all();
    }
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// For this process, in which several clients can use the same record.
static RECORDING: Mutex<()> = Mutex::new(());

/// What this device knew before it asked the server.
struct Known {
    before: Freshness,
    path: PathBuf,
    key: SecretKey,
    older_keys: u32,
    folder: Option<(Uuid, Vec<KeyMark>)>,
}

impl Known {
    fn shown<'a>(&self, index: &Index, items: &'a [(Uuid, u64)]) -> Shown<'a> {
        Shown { change: index.seq, history: index.history, older_keys: self.older_keys, items }
    }

    fn is_newer_than(&self, index: &Index) -> bool {
        self.before.check(self.shown(index, &index.versions())).is_some()
    }

    fn change(
        &self,
        change: impl FnOnce(&mut Freshness) -> Result<(), FreshnessError>,
    ) -> Result<(), DriveError> {
        let _one = lock(&RECORDING);
        // Read again, as another client may have written it since.
        change(&mut open_history(&self.path, &self.key, &self.folder)?).map_err(history_error)
    }
}

/// Starts over if it is damaged. The server cannot bring that about. For a shared folder, `folder` has its id and marks
/// of its keys.
fn open_history(
    path: &Path,
    key: &SecretKey,
    folder: &Option<(Uuid, Vec<KeyMark>)>,
) -> Result<Freshness, DriveError> {
    let opened = match Freshness::open(path, key.clone()) {
        Err(FreshnessError::Damaged) => {
            std::fs::remove_file(path)?;
            Freshness::open(path, key.clone())
        }
        opened => opened,
    };
    let opened = opened.map_err(history_error)?;
    let Some((id, keys)) = folder else { return Ok(opened) };
    opened.of_folder(path.parent().unwrap_or(path), *id, keys.clone()).map_err(history_error)
}

fn history_error(err: FreshnessError) -> DriveError {
    match err {
        FreshnessError::KeysLeftOut => DriveError::Integrity { message: err.to_string() },
        _ => DriveError::Io { message: err.to_string() },
    }
}

#[uniffi::export]
impl DriveClient {
    /// Remember in this folder of the device, sealed, how new the server has been. From then on
    /// [`DriveError::OlderCopy`] says when it shows something older, and nothing is uploaded.
    pub fn remember_history_in(&self, folder: String) -> Result<(), DriveError> {
        std::fs::create_dir_all(&folder)?;
        *lock(&self.names.history) = Some(folder.into());
        Ok(())
    }

    /// Names the vault, for telling notes about one from those about another on the same device. Says
    /// nothing about its keys, and stays the same when it gets new ones.
    pub fn vault_name(&self) -> Result<String, DriveError> {
        Ok(vault_fingerprint(self.fetch_and_unlock_vault()?.first_master_key()))
    }

    /// Go on with what the server has now, for example after it was restored from a backup.
    pub fn accept_older_copy(&self) -> Result<(), DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let index = self.read_all(&vault)?;
        if let Some(known) = self.known(&vault)? {
            known.change(|history| history.accept(known.shown(&index, &index.versions())))?;
        }
        *lock(&self.names.index) = Some(index);
        Ok(())
    }
}

impl DriveClient {
    fn known(&self, vault: &UnlockedVault) -> Result<Option<Known>, DriveError> {
        let Some(folder) = lock(&self.names.history).clone() else { return Ok(None) };
        check_older_keys(&folder, &vault.master_key, !vault.older.is_empty())
            .map_err(history_error)?;
        let first = vault.first_master_key();
        let key = blake3::derive_key(freshness::KEY_CONTEXT, first.as_bytes());
        let path = folder.join(format!("{}.bin", vault_fingerprint(first)));
        let key = SecretKey::from_bytes(key);
        let folder = self.folder.as_ref().map(|inside| {
            let older = vault.older.iter().map(|older| &older.keys.master_key);
            (inside.id, std::iter::once(&vault.master_key).chain(older).map(key_mark).collect())
        });
        let _one = lock(&RECORDING);
        let before = open_history(&path, &key, &folder)?;
        let older_keys = u32::try_from(vault.older.len()).unwrap_or(u32::MAX);
        Ok(Some(Known { before, path, key, older_keys, folder }))
    }

    /// Refuse an answer that is older than what this device knew before asking, and remember it
    /// otherwise.
    fn settle(
        &self,
        vault: &UnlockedVault,
        known: Option<Known>,
        mut current: Index,
    ) -> Result<Index, DriveError> {
        // Otherwise it may have items that only the newest keys open.
        if !self.is_newest(vault) {
            return Err(has_new_key());
        }
        let Some(known) = known else { return Ok(current) };
        if known.is_newer_than(&current) {
            // The answer may still be from before something that another client noted. This one is
            // not.
            current = self.read_all(vault)?;
            if known.is_newer_than(&current) {
                return Err(DriveError::OlderCopy);
            }
        }
        known.change(|history| history.record(known.shown(&current, &current.versions())))?;
        Ok(current)
    }

    /// For before a change, which would hide that the server shows an older copy. `item` is what is
    /// about to change, as the server has it.
    pub(crate) fn refuse_older_copy(&self, item: Option<&NodeResponse>) -> Result<(), DriveError> {
        if lock(&self.names.history).is_none() {
            return Ok(());
        }
        let vault = self.fetch_and_unlock_vault()?;
        let Some(known) = self.known(&vault)? else { return Ok(()) };
        let latest = self.latest_change()?;
        let items: Vec<_> =
            item.iter().map(|node| (node.id, u64::try_from(node.version).unwrap_or(0))).collect();
        let shown = Shown {
            change: latest.latest_seq,
            history: latest.history_id,
            older_keys: known.older_keys,
            items: &items,
        };
        known.before.check(shown).map_or(Ok(()), |_| Err(DriveError::OlderCopy))
    }

    /// The same for looking at one item, without asking the server once more: whether this device has seen a newer
    /// version of it.
    pub(crate) fn refuse_older_item(&self, vault: &UnlockedVault, item: &NodeResponse) -> Result<(), DriveError> {
        let Some(known) = self.known(vault)? else { return Ok(()) };
        let version = u64::try_from(item.version).unwrap_or(0);
        if known.before.newest_seen(item.id).is_some_and(|seen| version < seen) {
            return Err(DriveError::OlderCopy);
        }
        Ok(())
    }

    /// Notes which keys the vault has now, so that a server which goes back to those before is noticed on this
    /// device, whether or not anything was looked at with the new ones.
    pub(crate) fn note_keys(&self, vault: &UnlockedVault) -> Result<(), DriveError> {
        let Some(known) = self.known(vault)? else { return Ok(()) };
        let latest = self.latest_change()?;
        let shown = Shown {
            change: latest.latest_seq,
            history: latest.history_id,
            older_keys: known.older_keys,
            items: &[],
        };
        known.change(|history| history.record(shown))
    }

    /// So that a server which goes back to what was there before it is noticed right away, and not only after
    /// the next look at everything. New items show by themselves.
    pub(crate) fn note_stored(&self, vault: &UnlockedVault, id: Uuid, version: u64) {
        // It is stored, whatever becomes of the note. The next look at the server makes up for it.
        if version > 1
            && let Ok(Some(known)) = self.known(vault)
        {
            let _ = known.change(|history| history.stored(id, version));
        }
    }

    fn latest_change(&self) -> Result<ChangesResponse, DriveError> {
        self.get_json(&format!("sync/changes?since={}&limit=1", i64::MAX))
    }

    /// What is stored at a place now.
    pub(crate) fn stored_at(
        &self,
        vault: &UnlockedVault,
        claim: &Claim<'_>,
    ) -> Result<Option<NodeResponse>, DriveError> {
        let asked_at = Instant::now();
        let id = {
            let mut index = lock(&claim.names.index);
            let known_before = self.known(vault)?;
            if let Some(known) = index.as_mut() {
                self.catch_up(vault, known, asked_at)?;
            }
            let current = match index.take() {
                Some(known) => known,
                None => self.read_all(vault)?,
            };
            index.insert(self.settle(vault, known_before, current)?).by_place.get(&claim.place).copied()
        };
        let Some(id) = id else { return Ok(None) };
        let node = self.find_node(id)?;
        Ok(node.filter(|node| node.deleted_at.is_none() && node.parent_id == claim.place.parent))
    }

    /// Photos and videos in the drive, the newest first. As they were last listed, if they were.
    pub(crate) fn media(&self) -> Result<Vec<Media>, DriveError> {
        if lock(&self.names.index).is_none() {
            self.list_known()?;
        }
        let index = lock(&self.names.index);
        let mut media: Vec<Media> = index
            .iter()
            .flat_map(|index| &index.by_id)
            .filter_map(|(id, item)| {
                let kind = &item.details.mime_type;
                let is_video = kind.starts_with("video/");
                (is_video || kind.starts_with("image/")).then_some(())?;
                Some(Media {
                    id: *id,
                    version: u64::try_from(item.version).unwrap_or(1),
                    content: item.details.content?,
                    is_video,
                    size_bytes: item.details.size_bytes,
                    at: item.details.dated_at().unwrap_or(item.added_at),
                })
            })
            .collect();
        media.sort_unstable_by_key(|media| (std::cmp::Reverse(media.at), media.id));
        Ok(media)
    }

    /// For the previews of those of `ids` that are photos or videos, with when their contents changed if the
    /// server says so. As they were last listed.
    pub(crate) fn preview_keys(
        &self,
        ids: &[Uuid],
    ) -> Result<HashMap<Uuid, (PreviewKey, Option<i64>)>, DriveError> {
        if lock(&self.names.index).is_none() {
            self.list_known()?;
        }
        let index = lock(&self.names.index);
        let key = |id: &Uuid| {
            let item = index.as_ref()?.by_id.get(id)?;
            Some((item.details.preview_key.clone()?, item.contents_at))
        };
        Ok(ids.iter().filter_map(|id| Some((*id, key(id)?))).collect())
    }

    /// The contents of all files, also of those in the trash.
    pub(crate) fn all_contents(&self) -> Result<HashSet<[u8; 32]>, DriveError> {
        self.list_known()?;
        let vault = self.fetch_and_unlock_vault()?;
        let trash: Vec<TrashItemDto> = self.get_json("trash")?;
        let trash = trash.iter().filter_map(|item| {
            let (details, authentic) = decrypt_node_summary(&vault, &item.to_node()).ok()?;
            details.content.filter(|_| authentic)
        });
        let mut contents: HashSet<_> = trash.collect();
        let index = lock(&self.names.index);
        let live = index.iter().flat_map(|index| index.by_id.values());
        contents.extend(live.filter_map(|item| item.details.content));
        Ok(contents)
    }

    /// Where each folder of the drive is and what it is called, for the path of something that is elsewhere.
    /// Asks the server what changed since the last time, and opens no name twice.
    pub(crate) fn folders(&self) -> Result<HashMap<Uuid, (Option<Uuid>, String)>, DriveError> {
        self.list_known()?;
        let index = lock(&self.names.index);
        let folders = index.iter().flat_map(|index| &index.by_id).filter(|(_, item)| item.is_dir);
        Ok(folders.map(|(id, item)| (*id, (item.parent, item.details.name.clone()))).collect())
    }

    pub(crate) fn list_known(&self) -> Result<Vec<NodeSummary>, DriveError> {
        self.with_newest_key(|| self.list_with_this_key())
    }

    fn list_with_this_key(&self) -> Result<Vec<NodeSummary>, DriveError> {
        let asked_at = Instant::now();
        let mut index = lock(&self.names.index);
        let (vault, known_before, current) = match index.as_mut() {
            Some(known) => {
                let vault = self.fetch_and_unlock_vault()?;
                let before = self.known(&vault)?;
                self.catch_up(&vault, known, asked_at)?;
                (vault, before, index.take().expect("it was there"))
            }
            None => {
                let (vault, everything) = thread::scope(|scope| {
                    let vault = scope.spawn(|| {
                        let vault = self.fetch_and_unlock_vault()?;
                        Ok::<_, DriveError>((self.known(&vault)?, vault))
                    });
                    let everything = self.fetch_all();
                    (vault.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic)), everything)
                });
                let (before, vault) = vault?;
                let (seq, nodes) = everything?;
                let current = Index::new(&vault, asked_at, seq, &nodes);
                (vault, before, current)
            }
        };
        Ok(index.insert(self.settle(&vault, known_before, current)?).summaries())
    }

    /// Which of these contents are in the drive right now. Asks the server first.
    pub(crate) fn known_contents(&self, contents: &HashSet<[u8; 32]>) -> Result<Vec<(Uuid, [u8; 32])>, DriveError> {
        self.list_known()?;
        Ok(lock(&self.names.index).as_ref().map(|index| index.having(contents)).unwrap_or_default())
    }

    pub(crate) fn undated_contents(
        &self,
        contents: &HashMap<[u8; 32], i64>,
    ) -> Result<Vec<(Uuid, i64)>, DriveError> {
        self.list_known()?;
        Ok(lock(&self.names.index).as_ref().map(|index| index.undated(contents)).unwrap_or_default())
    }

    fn read_all(&self, vault: &UnlockedVault) -> Result<Index, DriveError> {
        let asked_at = Instant::now();
        let (seq, nodes) = self.fetch_all()?;
        Ok(Index::new(vault, asked_at, seq, &nodes))
    }

    #[allow(clippy::type_complexity)]
    fn fetch_all(&self) -> Result<((i64, Option<Uuid>), Vec<NodeResponse>), DriveError> {
        // Asked for first: what changes in between is looked at again next time.
        let latest = self.latest_change()?;
        Ok(((latest.latest_seq, latest.history_id), self.get_json("nodes")?))
    }

    /// Safe to try again after an error: `seq` only moves on once every change is in.
    fn catch_up(
        &self,
        vault: &UnlockedVault,
        index: &mut Index,
        asked_at: Instant,
    ) -> Result<(), DriveError> {
        // Someone else asked the server while this waited for its turn.
        if index.current_at >= asked_at {
            return Ok(());
        }
        let current_at = Instant::now();
        if index.read_at.elapsed() > MAX_AGE {
            *index = self.read_all(vault)?;
            return Ok(());
        }
        let limit = MAX_CATCH_UP + 1;
        let changes: ChangesResponse =
            self.get_json(&format!("sync/changes?since={}&limit={limit}", index.seq))?;
        // Another history or a lower number than before: the server went back to a backup.
        if changes.events.len() > MAX_CATCH_UP
            || changes.latest_seq < index.seq
            || changes.history_id != index.history
        {
            *index = self.read_all(vault)?;
            return Ok(());
        }
        let changed: HashSet<Uuid> = changes.events.iter().map(|event| event.node_id).collect();
        let mut ids = changed.into_iter();
        parallel::in_order(
            parallel::REQUESTS,
            || Ok(ids.next()),
            |id| {
                let node = self.find_node(id)?.filter(|node| node.deleted_at.is_none());
                Ok((id, node.map(|node| Item::open(vault, &node))))
            },
            |(id, item)| {
                index.remove(id);
                if let Some(item) = item {
                    index.insert(id, item);
                }
                Ok::<_, DriveError>(())
            },
        )?;
        if let Some(last) = changes.events.last() {
            index.seq = last.seq_id;
        }
        index.current_at = current_at;
        Ok(())
    }
}
