//! Where the backups of one drive go: to a folder on another disk, or to a bucket in S3 storage somewhere else.
//! What a backup is, and when it counts, is the same for both, see [`crate::backup`].

use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use axum::body::Bytes;
use chrono::{DateTime, Utc};
use futures_util::{stream, StreamExt, TryStreamExt};
use tokio::{fs, io::AsyncReadExt, io::AsyncWriteExt};
use uuid::Uuid;

use crate::{
    backup::{BackupError, Manifest, FORMAT, MARKER, MARKER_TEXT},
    people,
    s3::{Bucket, S3Error, S3Settings},
    storage::BlobStore,
};

/// In front of every name in the bucket.
const ROOT: &str = "opsdesk-backup/";
/// The apps ask often when the last backup was, and it is only made once a day.
const REMEMBERED_FOR: Duration = Duration::from_secs(60);
const DELETED_AT_ONCE: usize = 8;
/// A large table may break off on its way.
const FETCH_TRIES: usize = 3;

#[derive(Debug, Clone)]
pub enum Place {
    Folder(PathBuf),
    Bucket(InBucket),
}

#[derive(Debug, Clone)]
pub struct InBucket {
    bucket: Arc<Bucket>,
    /// What all names of this drive begin with.
    prefix: String,
    remembered: Arc<Mutex<Remembered>>,
}

type Finished = Vec<(String, Manifest)>;

/// What is in the bucket, as nothing there is ever changed, for all drives.
#[derive(Debug, Default)]
struct Remembered {
    manifests: HashMap<String, Manifest>,
    finished: HashMap<String, (Instant, Finished)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Copied {
    Now([u8; 16]),
    Already,
    Missing,
}

impl From<&Path> for Place {
    fn from(dir: &Path) -> Self {
        Self::Folder(dir.to_path_buf())
    }
}

impl From<&PathBuf> for Place {
    fn from(dir: &PathBuf) -> Self {
        Self::Folder(dir.clone())
    }
}

impl From<&Place> for Place {
    fn from(place: &Place) -> Self {
        place.clone()
    }
}

impl std::fmt::Display for Place {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Folder(dir) => dir.display().fmt(f),
            Self::Bucket(place) => write!(f, "the bucket {}", place.bucket.name()),
        }
    }
}

impl Place {
    pub fn in_bucket(settings: S3Settings) -> Result<Self, S3Error> {
        let bucket = Arc::new(Bucket::new(settings)?);
        Ok(Self::Bucket(InBucket { bucket, prefix: ROOT.to_string(), remembered: Arc::default() }))
    }

    /// The place for the drive of somebody whom the admin let in.
    pub(crate) fn of_person(&self, id: Uuid) -> Self {
        match self {
            Self::Folder(dir) => Self::Folder(people::folder(dir, id)),
            Self::Bucket(place) => {
                let prefix = format!("{}people/{}/", place.prefix, id.simple());
                Self::Bucket(InBucket { prefix, ..place.clone() })
            }
        }
    }

    /// Its disk, if it is one of this machine.
    pub(crate) fn disk(&self) -> Option<&Path> {
        match self {
            Self::Folder(dir) => Some(dir),
            Self::Bucket(_) => None,
        }
    }

    /// Whether the files of `store` are on the same S3 server, which then takes both away when it breaks.
    pub(crate) fn is_beside(&self, store: &BlobStore) -> bool {
        match (self, store.s3()) {
            (Self::Bucket(place), Some(pieces)) => place.bucket.is_beside(pieces.bucket()),
            _ => false,
        }
    }

    pub(crate) async fn prepare(&self) -> Result<(), BackupError> {
        match self {
            Self::Folder(dir) => {
                fs::create_dir_all(dir).await?;
                let marker = dir.join(MARKER);
                if !fs::try_exists(&marker).await? {
                    fs::write(marker, MARKER_TEXT).await?;
                }
            }
            Self::Bucket(place) => {
                let text = "OpsDesk Drive keeps its backups here. Please delete nothing in this place by hand.\n";
                place.put(MARKER, Bytes::from_static(text.as_bytes())).await?;
            }
        }
        Ok(())
    }

    /// A folder may be there without its disk. A bucket that is not there says so by itself.
    pub(crate) async fn require_ready(&self) -> Result<(), BackupError> {
        let Self::Folder(dir) = self else { return Ok(()) };
        if fs::try_exists(dir.join(MARKER)).await.unwrap_or(false) {
            return Ok(());
        }
        Err(BackupError::Refused(format!(
            "{} is not prepared for backups. Is the backup disk connected? \
             For a new disk, run `drive-server backup-prepare` once.",
            dir.display()
        )))
    }

    /// The finished backups, oldest first.
    pub(crate) async fn finished(&self) -> Result<Finished, BackupError> {
        match self {
            Self::Folder(dir) => Ok(finished_in(dir).await?),
            Self::Bucket(place) => place.finished().await,
        }
    }

    /// The same for somebody who only looks. It may be a minute old, or older while the bucket is away.
    pub(crate) async fn finished_lately(&self) -> Result<Finished, BackupError> {
        let Self::Bucket(place) = self else { return self.finished().await };
        let last = place.remembered.lock().unwrap().finished.get(&place.prefix).cloned();
        if let Some((at, finished)) = &last
            && at.elapsed() < REMEMBERED_FOR
        {
            return Ok(finished.clone());
        }
        match (place.finished().await, last) {
            (Err(BackupError::S3(S3Error::Away(_))), Some((_, finished))) => Ok(finished),
            (now, _) => now,
        }
    }

    /// Whether there is something that looks like a finished backup and cannot be read.
    pub(crate) async fn has_unreadable(&self, readable: usize) -> Result<bool, BackupError> {
        let there = match self {
            Self::Folder(dir) => {
                let mut there = 0;
                let mut entries = fs::read_dir(dir.join("databases")).await?;
                while entries.next_entry().await?.is_some() {
                    there += 1;
                }
                there
            }
            Self::Bucket(place) => place.names().await?.len(),
        };
        Ok(there != readable)
    }

    /// Room for a new backup. `scratch` is for what is on its way to a bucket.
    pub(crate) async fn begin(&self, name: &str, scratch: PathBuf) -> Result<NewCopy<'_>, BackupError> {
        let folder = match self {
            Self::Folder(dir) => {
                let databases = dir.join("databases");
                create_private_dir(&databases).await?;
                remove_unfinished(&databases).await?;
                remove_dir_if_present(&dir.join("blobs/tmp")).await?;
                fs::create_dir_all(dir.join("blobs/tmp")).await?;
                databases.join(format!("{name}.unfinished"))
            }
            Self::Bucket(place) => {
                remove_dir_if_present(&scratch).await?;
                place.remove_unfinished().await?;
                scratch
            }
        };
        create_private_dir(&folder).await?;
        Ok(NewCopy { place: self, name: name.to_string(), folder })
    }

    /// The small notes beside the tables.
    pub(crate) async fn read_note(&self, name: &str, file: &str) -> Result<Bytes, BackupError> {
        Ok(match self {
            Self::Folder(dir) => fs::read(dir.join("databases").join(name).join(file)).await?.into(),
            Self::Bucket(place) => place.read(&format!("databases/{name}/{file}")).await?,
        })
    }

    /// The hash of the copy of a table.
    pub(crate) async fn hash_table(&self, name: &str, table: &str) -> Result<String, BackupError> {
        let mut hash = blake3::Hasher::new();
        match self {
            Self::Folder(dir) => {
                let mut file = fs::File::open(dir.join("databases").join(name).join(format!("{table}.copy"))).await?;
                let mut buffer = vec![0; 256 * 1024];
                loop {
                    match file.read(&mut buffer).await? {
                        0 => break,
                        read => hash.update(&buffer[..read]),
                    };
                }
            }
            Self::Bucket(place) => {
                let (_, mut parts) = place.bucket.get(&place.key(&format!("databases/{name}/{table}.copy")), 0).await?;
                while let Some(part) = parts.try_next().await? {
                    hash.update(&part);
                }
            }
        }
        Ok(hash.finalize().to_hex().to_string())
    }

    /// A folder of this machine with the copies of all tables, compared with their hashes. From a bucket they
    /// are fetched into `scratch` first, so that nothing can break off once the database is being filled.
    pub(crate) async fn tables(
        &self,
        name: &str,
        manifest: &Manifest,
        scratch: PathBuf,
    ) -> Result<PathBuf, BackupError> {
        let place = match self {
            Self::Folder(dir) => return Ok(dir.join("databases").join(name)),
            Self::Bucket(place) => place,
        };
        remove_dir_if_present(&scratch).await?;
        create_private_dir(&scratch).await?;
        for table in &manifest.tables {
            let file = format!("{}.copy", table.name);
            place.fetch(&format!("databases/{name}/{file}"), &scratch.join(&file), &table.blake3).await?;
        }
        Ok(scratch)
    }

    /// The pieces that are there, with their sizes, if asking for all at once is better than for each.
    pub(crate) async fn pieces(&self) -> Result<Option<HashMap<Uuid, u64>>, BackupError> {
        let Self::Bucket(place) = self else { return Ok(None) };
        let mut there = HashMap::new();
        place
            .each("blobs/", |name, size| {
                if let Some(id) = piece_of(name) {
                    there.insert(id, size);
                }
            })
            .await?;
        Ok(Some(there))
    }

    /// Copies a piece, unless it is there. It only counts once it is complete and saved.
    pub(crate) async fn copy_piece(
        &self,
        source: &BlobStore,
        there: Option<&HashMap<Uuid, u64>>,
        id: Uuid,
        size: u64,
    ) -> Result<Copied, BackupError> {
        let place = match self {
            Self::Folder(dir) => return copy_to_folder(source, &dir.join("blobs"), id, size).await,
            Self::Bucket(place) => place,
        };
        if there.is_some_and(|there| there.get(&id) == Some(&size)) {
            return Ok(Copied::Already);
        }
        let Some(data) = source.read(id, size).await? else { return Ok(Copied::Missing) };
        let hash = short_hash(&data);
        place.put(&piece_name(id), data).await?;
        Ok(Copied::Now(hash))
    }

    /// So that a power cut does not take the names of new pieces away again.
    pub(crate) async fn settle(&self, new: impl Iterator<Item = Uuid>) -> Result<(), BackupError> {
        let Self::Folder(dir) = self else { return Ok(()) };
        let blobs = dir.join("blobs");
        let shards: HashSet<PathBuf> =
            new.filter_map(|id| Some(blob_path(&blobs, id).parent()?.to_path_buf())).collect();
        for shard in &shards {
            sync_dir(shard).await?;
        }
        if !shards.is_empty() {
            sync_dir(&blobs).await?;
        }
        Ok(())
    }

    /// `None` if it is not there, or cannot be read from a disk.
    pub(crate) async fn read_piece(&self, id: Uuid) -> Result<Option<Bytes>, BackupError> {
        match self {
            Self::Folder(dir) => match fs::read(blob_path(&dir.join("blobs"), id)).await {
                Ok(data) => Ok(Some(data.into())),
                Err(err) => {
                    if err.kind() != io::ErrorKind::NotFound {
                        tracing::error!(error = %err, "a file piece in the backup cannot be read");
                    }
                    Ok(None)
                }
            },
            // A bucket that does not answer says nothing about the piece.
            Self::Bucket(place) => match place.read(&piece_name(id)).await {
                Ok(data) => Ok(Some(data)),
                Err(BackupError::S3(S3Error::NotFound)) => Ok(None),
                Err(err) => Err(err),
            },
        }
    }

    /// Takes a damaged piece out of the way, so that the next backup copies it again.
    pub(crate) async fn set_aside(&self, id: Uuid, data: Bytes) {
        let done = match self {
            Self::Folder(dir) => {
                let piece = blob_path(&dir.join("blobs"), id);
                fs::rename(&piece, piece.with_extension("damaged")).await.map_err(BackupError::from)
            }
            Self::Bucket(place) => {
                let name = piece_name(id);
                match place.put(&format!("{name}.damaged"), data).await {
                    Ok(()) => place.delete(&name).await,
                    err => err,
                }
            }
        };
        if let Err(err) = done {
            tracing::warn!(error = %err, "a damaged file piece in the backup could not be set aside");
        }
    }

    /// Removes finished backups. Their pieces stay for now, as others may need them.
    pub(crate) async fn remove_copies(&self, going: &[String]) -> Result<(), BackupError> {
        for name in going {
            match self {
                Self::Folder(dir) => {
                    let path = dir.join("databases").join(name);
                    // Renamed first, so that a half removed copy does not look finished.
                    let unfinished = path.with_extension("unfinished");
                    fs::rename(&path, &unfinished).await?;
                    fs::remove_dir_all(unfinished).await?;
                }
                Self::Bucket(place) => place.remove_copy(name).await?,
            }
        }
        Ok(())
    }

    pub(crate) async fn remove_pieces_but(&self, needed: &HashSet<Uuid>) -> Result<u64, BackupError> {
        match self {
            Self::Folder(dir) => Ok(remove_from_folder(&dir.join("blobs"), needed).await?),
            Self::Bucket(place) => {
                let mut old = Vec::new();
                place
                    .each("blobs/", |name, _| {
                        if piece_of(name).is_some_and(|id| !needed.contains(&id)) {
                            old.push(name.to_string());
                        }
                    })
                    .await?;
                place.delete_all(&old).await?;
                Ok(old.len() as u64)
            }
        }
    }

    /// Whose drives have a place here.
    pub(crate) async fn people(&self) -> Result<HashSet<Uuid>, BackupError> {
        let mut found = HashSet::new();
        match self {
            Self::Folder(dir) => {
                let mut entries = match fs::read_dir(dir.join("people")).await {
                    Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(found),
                    entries => entries?,
                };
                while let Some(entry) = entries.next_entry().await? {
                    found.extend(entry.file_name().to_str().and_then(|name| Uuid::try_parse(name).ok()));
                }
            }
            Self::Bucket(place) => {
                place
                    .each("people/", |name, _| {
                        let id = name.strip_prefix("people/").and_then(|name| name.split('/').next());
                        found.extend(id.and_then(|id| Uuid::try_parse(id).ok()));
                    })
                    .await?;
            }
        }
        Ok(found)
    }

    /// Everything of this drive.
    pub(crate) async fn remove_all(&self) -> Result<(), BackupError> {
        match self {
            Self::Folder(dir) => Ok(remove_dir_if_present(dir).await?),
            Self::Bucket(place) => {
                let mut all = Vec::new();
                place.each("", |name, _| all.push(name.to_string())).await?;
                place.delete_all(&all).await
            }
        }
    }
}

/// A backup that is being made. It counts once [`Self::finish`] is done.
pub(crate) struct NewCopy<'a> {
    place: &'a Place,
    name: String,
    /// Where files are written first.
    pub(crate) folder: PathBuf,
}

impl NewCopy<'_> {
    /// `file` is complete in the folder.
    pub(crate) async fn keep(&self, file: &str) -> Result<(), BackupError> {
        let Place::Bucket(place) = self.place else { return Ok(()) };
        let there = self.folder.join(file);
        place.bucket.put_file(&place.key(&format!("databases/{}/{file}", self.name)), &there).await?;
        // One at a time, so that a small disk is enough.
        Ok(fs::remove_file(there).await?)
    }

    pub(crate) async fn write(&self, file: &str, data: Vec<u8>) -> Result<(), BackupError> {
        match self.place {
            Place::Folder(_) => Ok(write_synced(&self.folder.join(file), &data).await?),
            Place::Bucket(place) => place.put(&format!("databases/{}/{file}", self.name), data.into()).await,
        }
    }

    /// With its notes, which come last.
    pub(crate) async fn finish(self, notes: Vec<u8>) -> Result<(), BackupError> {
        self.write("backup.json", notes).await?;
        match self.place {
            Place::Folder(dir) => {
                let databases = dir.join("databases");
                fs::rename(&self.folder, databases.join(&self.name)).await?;
                sync_dir(&databases).await?;
            }
            Place::Bucket(place) => {
                remove_dir_if_present(&self.folder).await?;
                place.remembered.lock().unwrap().finished.remove(&place.prefix);
            }
        }
        Ok(())
    }
}

impl InBucket {
    fn key(&self, name: &str) -> String {
        format!("{}{name}", self.prefix)
    }

    async fn put(&self, name: &str, data: Bytes) -> Result<(), BackupError> {
        Ok(self.bucket.put(&self.key(name), data).await?)
    }

    async fn read(&self, name: &str) -> Result<Bytes, BackupError> {
        Ok(self.bucket.read(&self.key(name)).await?)
    }

    async fn delete(&self, name: &str) -> Result<(), BackupError> {
        Ok(self.bucket.delete(&self.key(name)).await?)
    }

    async fn delete_all(&self, names: &[String]) -> Result<(), BackupError> {
        stream::iter(names.to_vec())
            .map(|name| async move { self.delete(&name).await })
            .buffer_unordered(DELETED_AT_ONCE)
            .try_collect()
            .await
    }

    /// Everything whose name begins with `start`, as it is called in this drive.
    async fn each(&self, start: &str, mut found: impl FnMut(&str, u64)) -> Result<(), BackupError> {
        let mut next = None;
        loop {
            let page = self.bucket.list(&self.key(start), next.as_deref()).await?;
            for (key, size) in &page.objects {
                if let Some(name) = key.strip_prefix(&self.prefix) {
                    found(name, *size);
                }
            }
            next = page.next;
            if next.is_none() {
                return Ok(());
            }
        }
    }

    /// Those with notes, which are written last.
    async fn names(&self) -> Result<Vec<String>, BackupError> {
        let mut names = Vec::new();
        self.each("databases/", |name, _| {
            if let Some(name) = name.strip_prefix("databases/").and_then(|name| name.strip_suffix("/backup.json")) {
                names.push(name.to_string());
            }
        })
        .await?;
        Ok(names)
    }

    async fn finished(&self) -> Result<Finished, BackupError> {
        let mut all = Vec::new();
        for name in self.names().await? {
            let key = self.key(&format!("databases/{name}/backup.json"));
            let known = self.remembered.lock().unwrap().manifests.get(&key).cloned();
            let manifest = match known {
                Some(manifest) => manifest,
                None => {
                    let json = match self.bucket.read(&key).await {
                        // Just removed.
                        Err(S3Error::NotFound) => continue,
                        json => json?,
                    };
                    let Some(manifest) = readable(&json) else { continue };
                    self.remembered.lock().unwrap().manifests.insert(key, manifest.clone());
                    manifest
                }
            };
            all.push((name, manifest));
        }
        all.sort_by_key(|(_, manifest)| manifest.created_at);
        self.remembered.lock().unwrap().finished.insert(self.prefix.clone(), (Instant::now(), all.clone()));
        Ok(all)
    }

    /// What is left of backups that broke off. Nobody else makes one meanwhile.
    async fn remove_unfinished(&self) -> Result<(), BackupError> {
        let finished: HashSet<String> = self.names().await?.into_iter().collect();
        let mut left = Vec::new();
        self.each("databases/", |name, _| {
            let of = name.strip_prefix("databases/").and_then(|name| name.split('/').next());
            if of.is_some_and(|of| !finished.contains(of)) {
                left.push(name.to_string());
            }
        })
        .await?;
        self.delete_all(&left).await
    }

    async fn remove_copy(&self, name: &str) -> Result<(), BackupError> {
        // The notes first, so that a half removed copy does not look finished.
        self.delete(&format!("databases/{name}/backup.json")).await?;
        let mut files = Vec::new();
        self.each(&format!("databases/{name}/"), |file, _| files.push(file.to_string())).await?;
        self.delete_all(&files).await
    }

    async fn fetch(&self, name: &str, to: &Path, hash: &str) -> Result<(), BackupError> {
        let mut tries = 1;
        loop {
            let got = async {
                let (_, mut parts) = self.bucket.get(&self.key(name), 0).await?;
                let (mut file, mut found) = (fs::File::create(to).await?, blake3::Hasher::new());
                while let Some(part) = parts.try_next().await? {
                    found.update(&part);
                    file.write_all(&part).await?;
                }
                file.flush().await?;
                Ok::<_, BackupError>(found.finalize().to_hex().as_str() == hash)
            };
            match got.await {
                Ok(true) => return Ok(()),
                Ok(false) if tries == FETCH_TRIES => {
                    return Err(BackupError::Refused(format!("{name} in the backup is damaged.")));
                }
                Err(err) if tries == FETCH_TRIES => return Err(err),
                _ => tries += 1,
            }
        }
    }
}

fn readable(json: &[u8]) -> Option<Manifest> {
    serde_json::from_slice::<Manifest>(json).ok().filter(|manifest| manifest.format == FORMAT)
}

pub(crate) fn short_hash(data: &[u8]) -> [u8; 16] {
    *blake3::hash(data).as_bytes().first_chunk().expect("a hash is longer")
}

fn blob_path(blobs: &Path, id: Uuid) -> PathBuf {
    let hex = id.simple().to_string();
    blobs.join(&hex[..2]).join(hex)
}

fn piece_name(id: Uuid) -> String {
    let hex = id.simple().to_string();
    format!("blobs/{}/{hex}", &hex[..2])
}

/// Not for one that was set aside.
fn piece_of(name: &str) -> Option<Uuid> {
    Uuid::try_parse(name.strip_prefix("blobs/")?.split_once('/')?.1).ok()
}

async fn finished_in(dir: &Path) -> io::Result<Finished> {
    let mut found = Vec::new();
    let mut entries = match fs::read_dir(dir.join("databases")).await {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(found),
        Err(err) => return Err(err),
    };
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().is_some() {
            continue;
        }
        let Ok(json) = fs::read(entry.path().join("backup.json")).await else { continue };
        if let Some(manifest) = readable(&json) {
            found.push((entry.file_name().to_string_lossy().into_owned(), manifest));
        }
    }
    found.sort_by_key(|(_, manifest): &(String, Manifest)| -> DateTime<Utc> { manifest.created_at });
    Ok(found)
}

async fn copy_to_folder(
    source: &BlobStore,
    blobs: &Path,
    id: Uuid,
    size: u64,
) -> Result<Copied, BackupError> {
    let to = blob_path(blobs, id);
    if file_size(&to).await? == Some(size) {
        return Ok(Copied::Already);
    }
    let Some(data) = source.read(id, size).await? else { return Ok(Copied::Missing) };
    write_piece(blobs, id, &data).await?;
    Ok(Copied::Now(short_hash(&data)))
}

/// It only gets its name once it is complete and saved.
pub(crate) async fn write_piece(blobs: &Path, id: Uuid, data: &[u8]) -> io::Result<()> {
    let to = blob_path(blobs, id);
    let staged = blobs.join("tmp").join(format!("{}.tmp", id.simple()));
    write_synced(&staged, data).await?;
    if let Some(folder) = to.parent() {
        fs::create_dir_all(folder).await?;
    }
    fs::rename(&staged, &to).await
}

async fn remove_from_folder(blobs: &Path, needed: &HashSet<Uuid>) -> io::Result<u64> {
    let mut removed = 0;
    let mut shards = fs::read_dir(blobs).await?;
    while let Some(shard) = shards.next_entry().await? {
        if shard.file_name() == "tmp" || !shard.file_type().await?.is_dir() {
            continue;
        }
        let mut blobs = fs::read_dir(shard.path()).await?;
        while let Some(blob) = blobs.next_entry().await? {
            let id = blob.file_name().to_str().and_then(|name| Uuid::try_parse(name).ok());
            if id.is_some_and(|id| !needed.contains(&id)) {
                fs::remove_file(blob.path()).await?;
                removed += 1;
            }
        }
    }
    Ok(removed)
}

async fn remove_unfinished(databases: &Path) -> io::Result<()> {
    let mut entries = fs::read_dir(databases).await?;
    while let Some(entry) = entries.next_entry().await? {
        if entry.path().extension().is_some_and(|ext| ext == "unfinished") {
            fs::remove_dir_all(entry.path()).await?;
        }
    }
    Ok(())
}

pub(crate) async fn remove_dir_if_present(path: &Path) -> io::Result<()> {
    match fs::remove_dir_all(path).await {
        Err(err) if err.kind() != io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

/// Only for the server's own user: the tables hold account details.
async fn create_private_dir(path: &Path) -> io::Result<()> {
    fs::create_dir_all(path).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        // Shared folders of other systems may not know this.
        let _ = fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await;
    }
    Ok(())
}

async fn write_synced(path: &Path, data: &[u8]) -> io::Result<()> {
    let mut file = fs::File::create(path).await?;
    file.write_all(data).await?;
    file.flush().await?;
    file.sync_all().await
}

async fn sync_dir(path: &Path) -> io::Result<()> {
    // Windows cannot open a folder this way.
    if cfg!(unix) {
        fs::File::open(path).await?.sync_all().await?;
    }
    Ok(())
}

async fn file_size(path: &Path) -> io::Result<Option<u64>> {
    match fs::metadata(path).await {
        Ok(meta) => Ok(Some(meta.len())),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err),
    }
}
