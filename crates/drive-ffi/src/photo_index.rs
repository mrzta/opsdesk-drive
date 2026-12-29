//! Searching photos by what they show. The app runs the recognition model; everything it finds comes
//! here, is sealed, and is shared with the owner's other devices through the server.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use drive_core::{
    decrypt_bytes_with_aad, encrypt_bytes_with_aad, join_photo_packs, open_photo_pack, pack_capacity,
    photo_search_key, picture_numbers, seal_photo_pack, vault_fingerprint, CoreError, PhotoEntry,
    PhotoIndex, PhotoKind, PhotoPack, SecretKey, WordPieces,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{check_response, report, DriveClient, DriveError, TransferProgress, UnlockedVault};

const PACKS: &str = "photo-search/packs";
/// For one file of the model, over a slow connection.
const MODEL_TIMEOUT: Duration = Duration::from_secs(6 * 60 * 60);
const SKIPPED_AAD: &[u8] = b"opsdesk-photo-search-skipped-v1";
/// So many packs that are not full are worth joining.
const WORTH_JOINING: usize = 8;

type Content = [u8; 32];

/// A photo or video that the model has not looked at yet.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PhotoToSee {
    pub node_id: String,
    /// Names what is in the file, for [`PhotoSearch::add`].
    pub content: String,
    pub is_video: bool,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, uniffi::Record)]
pub struct PhotoPlace {
    pub latitude: f32,
    pub longitude: f32,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PhotoHit {
    pub node_id: String,
    /// Between -1 and 1.
    pub score: f32,
    /// The best moment of a video, in seconds from its start.
    pub second: Option<u16>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Record)]
pub struct PhotoSearchProgress {
    /// How many can be found.
    pub seen: u64,
    pub left: u64,
}

/// Splits words into the numbers that the model takes.
#[derive(uniffi::Object)]
pub struct PhotoWords(WordPieces);

#[uniffi::export]
impl PhotoWords {
    /// From the list of pieces that comes with the model.
    #[uniffi::constructor]
    pub fn open(path: String) -> Result<Arc<Self>, DriveError> {
        Ok(Arc::new(Self(WordPieces::open(&fs::read(path)?)?)))
    }

    pub fn numbers(&self, words: String) -> Vec<i64> {
        self.0.numbers(&words)
    }
}

/// A picture as the model takes it. `rgba` has four bytes per pixel, row by row, the right way up.
#[uniffi::export]
pub fn photo_numbers(rgba: Vec<u8>, width: u32, height: u32) -> Result<Vec<f32>, DriveError> {
    picture_numbers(&rgba, width as usize, height as usize).ok_or_else(|| {
        DriveError::InvalidArgument { message: "the picture does not have that size".to_string() }
    })
}

/// The number of the model that the files below are, for [`DriveClient::open_photo_search`].
const MODEL: u32 = 1;
const MODEL_LIST_LEN: u16 = 768;

/// The model's files with their sizes and BLAKE3 hashes. No others are used, wherever they are from.
const MODEL_FILES: [(&str, u64, &str); 5] = [
    ("pieces.bin", 2186566, "158b1e14b157b82c549cf11c8f8d5668161460e468b0f0e168d710c993e34b1a"),
    ("pictures.onnx", 140430, "c7c89d8b6ae7f3ac860a33b0f8d85be6f69c0d677fbf535fd2eab7e4a5eec595"),
    ("pictures.data", 101199392, "0f5ab7ce125cbaae08b0989ac23ac3fde74f4249513fba110cf609e9579b3a78"),
    ("words.onnx", 136527, "f2fac10f3dcef44012ae931b4b928e008618da2a0a6a6fee4a68cd44d0138434"),
    ("words.data", 284409856, "edd8d8e1b79e31ee7ca81c336cc14ce98bbf6a6da30e7ca5063ba9cefe2a78b2"),
];

/// Which model the app has to run, and what is needed to open a [`PhotoSearch`] for it.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PhotoModel {
    pub model: u32,
    pub dimensions: u16,
    pub size_bytes: u64,
    /// What scores less in [`PhotoSearch::search`] rarely shows what was asked for.
    pub lowest_score: f32,
}

#[uniffi::export]
pub fn photo_model() -> PhotoModel {
    PhotoModel {
        model: MODEL,
        dimensions: MODEL_LIST_LEN,
        size_bytes: MODEL_FILES.iter().map(|(_, size, _)| size).sum(),
        lowest_score: 0.08,
    }
}

/// Whether all files of the model are in this folder.
#[uniffi::export]
pub fn has_photo_model(folder: String) -> bool {
    // Checked in full when they arrived.
    MODEL_FILES.iter().all(|(name, size, _)| {
        fs::metadata(Path::new(&folder).join(name)).is_ok_and(|file| file.len() == *size)
    })
}

#[derive(Serialize, Deserialize)]
struct PackDto {
    id: Uuid,
    size_bytes: i64,
}

#[derive(Serialize)]
struct ChangeDto {
    add: Vec<PackDto>,
    replaces: Vec<Uuid>,
}

struct State {
    index: PhotoIndex,
    /// The packs that `index` has, or that are for another model.
    listed: HashSet<Uuid>,
    /// Listed, but not sealed with the vault's current keys, so nobody will ever use them.
    foreign: HashSet<Uuid>,
    /// Not stored yet.
    fresh: Vec<PhotoEntry>,
    /// Files of packs that are gone from the server, whose entries are in `fresh`.
    leftover: Vec<PathBuf>,
    /// What this device cannot open. Another one might.
    skipped: HashSet<Content>,
}

/// What the model made of the photos in the drive.
#[derive(uniffi::Object)]
pub struct PhotoSearch {
    client: Arc<DriveClient>,
    dir: PathBuf,
    model: u32,
    dimensions: u16,
    state: Mutex<State>,
}

#[uniffi::export]
impl DriveClient {
    /// `folder` is where this device keeps its copies of the packs, as sealed as on the server. For
    /// `model` and `dimensions` see [`photo_model`]. Lists from different models cannot be compared.
    pub fn open_photo_search(
        self: Arc<Self>,
        folder: String,
        model: u32,
        dimensions: u16,
    ) -> Result<Arc<PhotoSearch>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let dir = Path::new(&folder).join(vault_fingerprint(vault.first_master_key()));
        fs::create_dir_all(&dir)?;
        let search = PhotoSearch {
            dir,
            model,
            dimensions,
            state: Mutex::new(State {
                index: PhotoIndex::new(dimensions),
                listed: HashSet::new(),
                foreign: HashSet::new(),
                fresh: Vec::new(),
                leftover: Vec::new(),
                skipped: HashSet::new(),
            }),
            client: self,
        };
        search.lock().skipped = search.read_skipped(&key_of(&vault));
        Ok(Arc::new(search))
    }

    /// Get the files of the model from the server, and go on where an earlier attempt stopped.
    /// [`DriveError::NotFound`] if the server does not have them.
    pub fn fetch_photo_model(
        &self,
        folder: String,
        progress: Option<Arc<dyn TransferProgress>>,
    ) -> Result<(), DriveError> {
        let folder = Path::new(&folder);
        fs::create_dir_all(folder)?;
        let total = photo_model().size_bytes;
        let mut done = 0;
        for (name, size, hash) in MODEL_FILES {
            let path = folder.join(name);
            if !fs::metadata(&path).is_ok_and(|file| file.len() == size) {
                self.fetch_model_file(&path, name, size, hash, &mut |so_far| {
                    report(progress.as_ref(), done + so_far, total)
                })?;
            }
            done += size;
            report(progress.as_ref(), done, total)?;
        }
        Ok(())
    }
}

impl DriveClient {
    fn fetch_model_file(
        &self,
        path: &Path,
        name: &str,
        size: u64,
        hash: &str,
        so_far: &mut dyn FnMut(u64) -> Result<(), DriveError>,
    ) -> Result<(), DriveError> {
        let unfinished = path.with_added_extension("part");
        let mut file =
            fs::File::options().create(true).read(true).append(true).open(&unfinished)?;
        let mut hasher = blake3::Hasher::new();
        let mut done = std::io::copy(&mut file, &mut hasher)?;
        if done > size {
            file.set_len(0)?;
            (hasher, done) = (blake3::Hasher::new(), 0);
        }
        if done < size {
            let url = format!("{}/api/v1/photo-search/model/{name}?from={done}", self.base_url);
            let request = self.with_auth(self.http.get(url)).timeout(MODEL_TIMEOUT);
            let mut body = check_response(request.send()?)?.take(size - done);
            let mut buffer = vec![0; 256 * 1024];
            loop {
                let read = body.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                file.write_all(&buffer[..read])?;
                hasher.update(&buffer[..read]);
                done += read as u64;
                so_far(done)?;
            }
        }
        if done < size {
            return Err(DriveError::Network { message: "the download was interrupted".to_string() });
        }
        file.sync_all()?;
        drop(file);
        if hasher.finalize().to_hex().as_str() != hash {
            fs::remove_file(unfinished)?;
            return Err(DriveError::Integrity {
                message: "the server has other photo search files than this app expects".to_string(),
            });
        }
        Ok(fs::rename(unfinished, path)?)
    }
}

#[uniffi::export]
impl PhotoSearch {
    /// Pick up what other devices found, and which photos there are now.
    pub fn refresh(&self) -> Result<(), DriveError> {
        self.client.list_known()?;
        let vault = self.client.fetch_and_unlock_vault()?;
        let key = key_of(&vault);
        let mut state = self.lock();
        let list: Vec<PackDto> = self.client.get_json(PACKS)?;
        let list: HashSet<Uuid> = list.into_iter().map(|pack| pack.id).collect();
        let mut local = self.local_packs()?;
        let mut gone = Vec::new();
        for id in local.difference(&state.listed).copied().collect::<Vec<_>>() {
            match self.sealed_with(&vault, id)? {
                Sealed::Now if list.contains(&id) => {}
                Sealed::Before if list.contains(&id) => {
                    state.foreign.insert(id);
                    gone.push(id);
                }
                Sealed::Now | Sealed::Before => gone.push(id),
                // Damaged here, so it is fetched again.
                Sealed::Otherwise => {
                    fs::remove_file(self.path(id))?;
                    local.remove(&id);
                }
            }
        }
        gone.extend(state.listed.iter().filter(|id| !list.contains(id)));

        for id in list.iter().filter(|id| !local.contains(id)) {
            if state.foreign.contains(id) {
                continue;
            }
            let sealed = match self.client.get_blob(*id) {
                // Joined to another by a device that was faster.
                Err(DriveError::NotFound { .. }) => continue,
                sealed => sealed?,
            };
            if !is_ours(&key, *id, &sealed) {
                state.foreign.insert(*id);
                continue;
            }
            self.write(*id, &sealed)?;
        }
        if !gone.is_empty() || !state.listed.iter().all(|id| list.contains(id)) {
            // Entries cannot be taken out one by one.
            state.index = PhotoIndex::new(self.dimensions);
            state.listed.clear();
        }
        state.foreign.retain(|id| list.contains(id));
        let new: Vec<Uuid> = list.difference(&state.listed).copied().collect();
        for id in new.into_iter().filter(|id| !gone.contains(id)) {
            let Some(pack) = self.read(&key, id)? else { continue };
            if pack.model == self.model {
                state.index.add(&pack);
            }
            state.listed.insert(id);
        }
        self.rescue(&mut state, &vault, gone, list.is_empty())
    }

    /// Up to `most` photos to look at next, the newest first. Videos too, if this device can take
    /// pictures out of them.
    pub fn next_photos(&self, most: u32, videos: bool) -> Result<Vec<PhotoToSee>, DriveError> {
        let media = self.client.media()?;
        let state = self.lock();
        let mut known = state.known();
        known.extend(&state.skipped);
        Ok(media
            .into_iter()
            .filter(|media| (videos || !media.is_video) && known.insert(media.content))
            .take(most as usize)
            .map(|media| PhotoToSee {
                node_id: media.id.to_string(),
                content: hex(&media.content),
                is_video: media.is_video,
                size_bytes: media.size_bytes,
            })
            .collect())
    }

    /// `videos` as for [`Self::next_photos`].
    pub fn progress(&self, videos: bool) -> Result<PhotoSearchProgress, DriveError> {
        let media = self.client.media()?;
        let counted = media.iter().filter(|media| videos || !media.is_video);
        let all: HashSet<Content> = counted.map(|media| media.content).collect();
        let known = self.lock().known();
        let seen = all.intersection(&known).count() as u64;
        Ok(PhotoSearchProgress { seen, left: all.len() as u64 - seen })
    }

    /// Take over what the model made of a photo, or of one moment of a video. It is only safe after
    /// [`Self::store`].
    pub fn add(
        &self,
        content: String,
        second: Option<u16>,
        place: Option<PhotoPlace>,
        list: Vec<f32>,
    ) -> Result<(), DriveError> {
        let wrong = |message: &str| DriveError::InvalidArgument { message: message.to_string() };
        let content = blake3::Hash::from_hex(&content).map_err(|_| wrong("not a photo's content"))?;
        if list.len() != usize::from(self.dimensions) {
            return Err(wrong("the model gave a list of a wrong length"));
        }
        let kind = second.map_or(PhotoKind::Photo, PhotoKind::Video);
        let place = place.map(|place| (place.latitude, place.longitude));
        let entry = PhotoEntry::new(*content.as_bytes(), kind, place, &list)
            .ok_or_else(|| wrong("the model gave a list that cannot be used"))?;
        self.lock().fresh.push(entry);
        Ok(())
    }

    /// This device cannot open a photo, and is not asked to again.
    pub fn skip(&self, content: String) -> Result<(), DriveError> {
        let content = blake3::Hash::from_hex(&content).map_err(|_| DriveError::InvalidArgument {
            message: "not a photo's content".to_string(),
        })?;
        let key = key_of(&*self.client.fetch_and_unlock_vault()?);
        let mut state = self.lock();
        state.skipped.insert(*content.as_bytes());
        let plain = state.skipped.iter().flatten().copied().collect::<Vec<u8>>();
        fs::write(self.dir.join("skipped.bin"), encrypt_bytes_with_aad(&key, &plain, SKIPPED_AAD)?)?;
        Ok(())
    }

    /// Seal what was added and store it, on the server and here.
    pub fn store(&self) -> Result<(), DriveError> {
        let vault = self.client.fetch_and_unlock_vault()?;
        let mut state = self.lock();
        if !state.fresh.is_empty() {
            self.client.refuse_older_copy(None)?;
            let packs: Vec<PhotoPack> = state
                .fresh
                .chunks(pack_capacity(self.dimensions))
                .map(|entries| self.pack(entries.to_vec()))
                .collect();
            let ids = self.send(&key_of(&vault), &packs, Vec::new())?;
            for pack in &packs {
                state.index.add(pack);
            }
            state.listed.extend(ids);
            state.fresh.clear();
        }
        for path in state.leftover.drain(..) {
            let _ = fs::remove_file(path);
        }
        Ok(())
    }

    /// Join small packs, and leave out what was deleted for good. Now and then is enough. Returns
    /// whether anything changed.
    pub fn tidy(&self) -> Result<bool, DriveError> {
        self.client.refuse_older_copy(None)?;
        let vault = self.client.fetch_and_unlock_vault()?;
        let key = key_of(&vault);
        let mut state = self.lock();
        let wanted = self.client.all_contents()?;
        let full = pack_capacity(self.dimensions);
        let (mut ids, mut packs) = (Vec::new(), Vec::new());
        let (mut small, mut unwanted) = (0, 0);
        for id in state.listed.iter().copied() {
            let Some(pack) = self.read(&key, id)?.filter(|pack| pack.model == self.model) else {
                continue;
            };
            let gone = pack.entries.iter().filter(|entry| !wanted.contains(&entry.content)).count();
            if gone > 0 || pack.entries.len() < full {
                small += usize::from(pack.entries.len() < full);
                unwanted += gone;
                ids.push(id);
                packs.push(pack);
            }
        }
        if small < WORTH_JOINING && unwanted == 0 && state.foreign.is_empty() {
            return Ok(false);
        }
        let Some(joined) = join_photo_packs(&packs, |content| wanted.contains(content)) else {
            return Ok(false);
        };
        let replaces = ids.iter().chain(&state.foreign).copied().collect();
        let new = match self.send(&key, &joined, replaces) {
            // Another device was faster. The next refresh shows what it did.
            Err(DriveError::Server { status: 409, .. }) => return Ok(false),
            new => new?,
        };
        for id in &ids {
            state.listed.remove(id);
            let _ = fs::remove_file(self.path(*id));
        }
        state.foreign.clear();
        state.listed.extend(new);
        state.index = PhotoIndex::new(self.dimensions);
        for id in state.listed.iter().copied().collect::<Vec<_>>() {
            if let Some(pack) = self.read(&key, id)?.filter(|pack| pack.model == self.model) {
                state.index.add(&pack);
            }
        }
        Ok(true)
    }

    /// The photos in the drive that fit some words, best first. `list` is what the model made of the
    /// words. Needs no connection once the drive was listed.
    pub fn search(&self, list: Vec<f32>, lowest: f32, most: u32) -> Result<Vec<PhotoHit>, DriveError> {
        let mut nodes: HashMap<Content, Vec<Uuid>> = HashMap::new();
        for media in self.client.media()? {
            nodes.entry(media.content).or_default().push(media.id);
        }
        let there: HashSet<Content> = nodes.keys().copied().collect();
        let found = self.lock().index.search(&list, lowest, most as usize, Some(&there));
        Ok(found
            .into_iter()
            .flat_map(|found| {
                let second = match found.kind {
                    PhotoKind::Photo => None,
                    PhotoKind::Video(second) => Some(second),
                };
                nodes[&found.content].iter().map(move |id| PhotoHit {
                    node_id: id.to_string(),
                    score: found.score,
                    second,
                })
            })
            .take(most as usize)
            .collect())
    }

    /// Forget this device's copies, for signing out.
    pub fn forget_here(&self) -> Result<(), DriveError> {
        self.forget(&mut self.lock())
    }

    /// Forget all of it, on the server and here. Other devices forget it too.
    pub fn erase(&self) -> Result<(), DriveError> {
        let mut state = self.lock();
        let url = format!("{}/api/v1/{PACKS}", self.client.base_url);
        check_response(self.client.with_auth(self.client.http.delete(url)).send()?)?;
        self.forget(&mut state)
    }
}

impl State {
    fn known(&self) -> HashSet<Content> {
        let mut known = self.index.contents();
        known.extend(self.fresh.iter().map(|entry| entry.content));
        known
    }
}

impl PhotoSearch {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn pack(&self, entries: Vec<PhotoEntry>) -> PhotoPack {
        PhotoPack { model: self.model, dimensions: self.dimensions, entries }
    }

    fn path(&self, id: Uuid) -> PathBuf {
        self.dir.join(format!("{}.pack", id.simple()))
    }

    fn write(&self, id: Uuid, sealed: &[u8]) -> Result<(), DriveError> {
        let path = self.path(id);
        let unfinished = path.with_extension("new");
        fs::write(&unfinished, sealed)?;
        Ok(fs::rename(unfinished, path)?)
    }

    fn local_packs(&self) -> Result<HashSet<Uuid>, DriveError> {
        let mut packs = HashSet::new();
        for file in fs::read_dir(&self.dir)? {
            let name = file?.file_name();
            let id = name.to_str().and_then(|name| name.strip_suffix(".pack"));
            packs.extend(id.and_then(|id| Uuid::try_parse(id).ok()));
        }
        Ok(packs)
    }

    fn sealed_with(&self, vault: &UnlockedVault, id: Uuid) -> Result<Sealed, DriveError> {
        let sealed = fs::read(self.path(id))?;
        let fits = |key: &SecretKey| is_ours(key, id, &sealed);
        Ok(if fits(&key_of(vault)) {
            Sealed::Now
        } else if older_keys(vault).iter().any(fits) {
            Sealed::Before
        } else {
            Sealed::Otherwise
        })
    }

    /// This device's copy. `None` if there is none that can be used.
    fn read(&self, key: &SecretKey, id: Uuid) -> Result<Option<PhotoPack>, DriveError> {
        let sealed = match fs::read(self.path(id)) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            sealed => sealed?,
        };
        match open_photo_pack(key, id, &sealed) {
            Ok(pack) => Ok(Some(pack)),
            // Sealed with other keys, or from a newer version of the app.
            Err(_) => Ok(None),
        }
    }

    fn read_skipped(&self, key: &SecretKey) -> HashSet<Content> {
        fs::read(self.dir.join("skipped.bin"))
            .ok()
            .and_then(|sealed| decrypt_bytes_with_aad(key, &sealed, SKIPPED_AAD).ok())
            .map(|plain| plain.as_chunks::<32>().0.iter().copied().collect())
            .unwrap_or_default()
    }

    /// Store packs in place of others. All or nothing, except that contents which nothing names may
    /// stay behind on the server until it cleans up.
    fn send(
        &self,
        key: &SecretKey,
        packs: &[PhotoPack],
        replaces: Vec<Uuid>,
    ) -> Result<Vec<Uuid>, DriveError> {
        let mut add = Vec::new();
        for pack in packs {
            let id = Uuid::new_v4();
            let sealed = seal_photo_pack(key, id, pack)?;
            add.push(PackDto { id, size_bytes: sealed.len() as i64 });
            self.client.put_blob(id, sealed.clone())?;
            // Found and removed by the next refresh if the server does not take it.
            self.write(id, &sealed)?;
        }
        let ids = add.iter().map(|pack| pack.id).collect();
        let url = format!("{}/api/v1/{PACKS}", self.client.base_url);
        let request = self.client.http.post(url).json(&ChangeDto { add, replaces });
        check_response(self.client.with_auth(request).send()?)?;
        Ok(ids)
    }

    /// What was only in packs that are gone from the server goes into the next one. That is so after
    /// the vault got new keys, or the server was restored from a backup.
    fn rescue(
        &self,
        state: &mut State,
        vault: &UnlockedVault,
        gone: Vec<Uuid>,
        nothing_listed: bool,
    ) -> Result<(), DriveError> {
        if gone.is_empty() {
            return Ok(());
        }
        let current = key_of(vault);
        // Checked with the keys of the time when they were fetched or made here. So nobody who has the
        // replaced keys had a part in them.
        let older = older_keys(vault);
        let mut packs = Vec::new();
        let mut with_current = false;
        for id in &gone {
            let Ok(sealed) = fs::read(self.path(*id)) else { continue };
            if let Ok(pack) = open_photo_pack(&current, *id, &sealed) {
                with_current = true;
                packs.push(pack);
            } else {
                packs.extend(older.iter().find_map(|key| open_photo_pack(key, *id, &sealed).ok()));
            }
        }
        if nothing_listed && with_current {
            // Someone erased all of it.
            return self.forget(state);
        }
        let wanted = self.client.all_contents()?;
        let mut known = state.known();
        for entry in packs.into_iter().filter(|pack| pack.model == self.model).flat_map(|p| p.entries) {
            // The moments of one video come one after the other in the same pack.
            let same_video = state.fresh.last().is_some_and(|last| last.content == entry.content);
            if wanted.contains(&entry.content) && (known.insert(entry.content) || same_video) {
                state.fresh.push(entry);
            }
        }
        state.leftover.extend(gone.into_iter().map(|id| self.path(id)));
        Ok(())
    }

    fn forget(&self, state: &mut State) -> Result<(), DriveError> {
        for id in self.local_packs()? {
            fs::remove_file(self.path(id))?;
        }
        state.index = PhotoIndex::new(self.dimensions);
        state.listed.clear();
        state.foreign.clear();
        state.fresh.clear();
        state.leftover.clear();
        Ok(())
    }
}

/// Whether a pack was sealed with this key, also if a newer version of the app made it.
fn is_ours(key: &SecretKey, id: Uuid, sealed: &[u8]) -> bool {
    matches!(open_photo_pack(key, id, sealed), Ok(_) | Err(CoreError::InvalidManifest(_)))
}

/// Which keys of the vault a pack is sealed with.
enum Sealed {
    Now,
    Before,
    Otherwise,
}

fn older_keys(vault: &UnlockedVault) -> Vec<SecretKey> {
    vault.older.iter().map(|older| photo_search_key(&older.keys.master_key)).collect()
}

fn key_of(vault: &UnlockedVault) -> SecretKey {
    photo_search_key(&vault.master_key)
}

fn hex(content: &Content) -> String {
    blake3::Hash::from_bytes(*content).to_hex().to_string()
}
