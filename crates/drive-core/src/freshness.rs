//! Remembers how new the server has been, so a server that goes backwards is noticed before
//! anything local is deleted or replaced.
//!
//! The record holds the highest change number and the newest version of every item this device
//! has seen. It is encrypted with a key derived from the vault key, so it never leaves the
//! device in the clear. A restored backup is refused until the user explicitly accepts it.

use std::{
    collections::BTreeMap,
    fs, io,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::{
    crypto::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey},
    shared_folder::KeyMark,
};

/// Domain for the local state key. The record is usable by this vault only.
pub const KEY_CONTEXT: &str = "opsdesk-drive 2026-12 sync freshness v1";
const AAD: &[u8] = b"opsdesk-drive 2026-12 sync freshness v1";

/// Plain words shown when the server is older than this device remembers.
pub const MESSAGE: &str = concat!(
    "The server went backwards and is showing an older copy of your drive. ",
    "Nothing on this device was changed, deleted or replaced. ",
    "If you restored the server from a backup, open OpsDesk Drive to go on with the older copy."
);

#[derive(Debug, Error)]
pub enum FreshnessError {
    #[error("the saved server history is damaged or belongs to another vault")]
    Damaged,
    #[error("the server left out some of the vault's keys")]
    KeysLeftOut,
    #[error("could not read or write {}: {error}", path.display())]
    Io { path: PathBuf, error: io::Error },
}

type Result<T> = std::result::Result<T, FreshnessError>;

/// Why a snapshot from the server is older than one already seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rollback {
    /// The server gave the vault's keys from before a device was locked out.
    Keys { seen: u32, now: u32 },
    /// The newest keys of a shared folder that this device has seen are not among those that the server gave.
    OtherKeys,
    /// The server was filled from a backup.
    History,
    /// The server's latest change number is lower than one already seen.
    Change { seen: i64, now: i64 },
    /// An item is at a lower version than this device already saw.
    Item { id: Uuid, seen: u64, now: u64 },
}

impl Rollback {
    /// Explanation for the user, without ids or other private details.
    pub fn message(&self) -> &'static str {
        MESSAGE
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Snapshot {
    #[serde(rename = "change", default)]
    change: i64,
    /// Names the server's history up to `change`.
    #[serde(default)]
    history: Option<Uuid>,
    /// How many times the vault got new keys.
    #[serde(default)]
    older_keys: u32,
    /// Newest version seen for each item, including items no longer listed as live.
    #[serde(rename = "versions", default)]
    versions: BTreeMap<Uuid, u64>,
}

/// What the server shows now.
#[derive(Debug, Clone, Copy)]
pub struct Shown<'a> {
    pub change: i64,
    /// `None` from a server that does not have one yet.
    pub history: Option<Uuid>,
    pub older_keys: u32,
    /// Items and their versions.
    pub items: &'a [(Uuid, u64)],
}

pub struct Freshness {
    path: PathBuf,
    key: SecretKey,
    state: Snapshot,
    folder: Option<OfFolder>,
}

/// The keys of a shared folder. Counting them is not enough: whoever was taken out knows those from before, and can
/// make a set from them that looks like the next one, or like that of a folder which nobody here has seen.
struct OfFolder {
    path: PathBuf,
    /// A mark of the newest key seen so far. Anything else in the file fits no key.
    noted: Option<Vec<u8>>,
    /// Of the keys that there are now, the newest first.
    now: Vec<KeyMark>,
}

impl OfFolder {
    fn is_other(&self) -> bool {
        self.noted.as_ref().is_some_and(|noted| !self.now.iter().any(|mark| noted == mark))
    }

    fn note(&mut self) -> Result<()> {
        let Some(newest) = self.now.first().filter(|newest| self.noted.as_deref() != Some(&newest[..])) else {
            return Ok(());
        };
        write(&self.path, newest)?;
        self.noted = Some(newest.to_vec());
        Ok(())
    }
}

impl Freshness {
    /// Open the saved record at `path`, or start with an empty one. A missing file is normal;
    /// a damaged or foreign one is an error and is left untouched.
    pub fn open(path: impl Into<PathBuf>, key: SecretKey) -> Result<Self> {
        let path = path.into();
        let state = match fs::read(&path) {
            Ok(bytes) => {
                let plain = decrypt_bytes_with_aad(&key, &bytes, AAD)
                    .map_err(|_| FreshnessError::Damaged)?;
                serde_json::from_slice(&plain).map_err(|_| FreshnessError::Damaged)?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Snapshot::default(),
            Err(err) => {
                return Err(FreshnessError::Io { path, error: err });
            }
        };
        Ok(Self { path, key, state, folder: None })
    }

    /// For a shared folder, with marks of its master key and of those before, the newest first. What this device saw
    /// last is noted in `dir` by the id of the folder, and by nothing that the server could make up.
    pub fn of_folder(self, dir: &Path, id: Uuid, now: Vec<KeyMark>) -> Result<Self> {
        let path = dir.join(format!("older-keys-{}", id.simple()));
        let noted = match fs::read(&path) {
            Ok(noted) => Some(noted),
            Err(err) if err.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(FreshnessError::Io { path, error }),
        };
        Ok(Self { folder: Some(OfFolder { path, noted, now }), ..self })
    }

    /// Where the record is kept.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The newest version of an item that was seen.
    pub fn newest_seen(&self, id: Uuid) -> Option<u64> {
        self.state.versions.get(&id).copied()
    }

    /// Whether the server's snapshot has gone backwards from what was already seen.
    pub fn check(&self, shown: Shown<'_>) -> Option<Rollback> {
        let Shown { change, history, older_keys, items } = shown;
        if self.folder.as_ref().is_some_and(OfFolder::is_other) {
            return Some(Rollback::OtherKeys);
        }
        if older_keys < self.state.older_keys {
            return Some(Rollback::Keys { seen: self.state.older_keys, now: older_keys });
        }
        // One that said so before and says nothing now has something to hide.
        if self.state.history.is_some_and(|seen| history != Some(seen)) {
            return Some(Rollback::History);
        }
        if change < self.state.change {
            return Some(Rollback::Change {
                seen: self.state.change,
                now: change,
            });
        }
        let mut oldest: Option<(Uuid, u64, u64)> = None;
        for &(id, version) in items {
            let Some(&seen) = self.state.versions.get(&id) else {
                continue;
            };
            if version < seen && oldest.is_none_or(|(best, _, _)| id < best) {
                oldest = Some((id, seen, version));
            }
        }
        oldest.map(|(id, seen, now)| Rollback::Item { id, seen, now })
    }

    /// Remember a snapshot that passed [`Self::check`]. Only raises remembered values, and saves
    /// before returning so the caller can safely act on the snapshot afterwards.
    pub fn record(&mut self, shown: Shown<'_>) -> Result<()> {
        let Shown { change, history, older_keys, items } = shown;
        // Another client may have seen newer ones since.
        if let Some(folder) = self.folder.as_mut().filter(|folder| !folder.is_other()) {
            folder.note()?;
        }
        let mut next = self.state.clone();
        next.history = history.or(next.history);
        next.older_keys = next.older_keys.max(older_keys);
        next.change = next.change.max(change);
        for &(id, version) in items {
            let remembered = next.versions.entry(id).or_insert(0);
            *remembered = (*remembered).max(version);
        }
        if next == self.state {
            return Ok(());
        }
        self.write(&next)?;
        self.state = next;
        Ok(())
    }

    /// Remember what this device has just stored, without waiting for the next look at the server.
    pub fn stored(&mut self, id: Uuid, version: u64) -> Result<()> {
        if self.state.versions.get(&id).is_some_and(|seen| *seen >= version) {
            return Ok(());
        }
        let mut next = self.state.clone();
        next.versions.insert(id, version);
        self.write(&next)?;
        self.state = next;
        Ok(())
    }

    /// Explicitly accept the server's current snapshot, even if it is older, for example after
    /// restoring the server from a backup. This replaces the remembered baseline.
    pub fn accept(&mut self, shown: Shown<'_>) -> Result<()> {
        let Shown { change, history, older_keys, items } = shown;
        let mut versions = BTreeMap::new();
        for &(id, version) in items {
            let remembered = versions.entry(id).or_insert(0);
            *remembered = (*remembered).max(version);
        }
        let next = Snapshot { change, history, older_keys, versions };
        self.write(&next)?;
        self.state = next;
        self.folder.as_mut().map_or(Ok(()), OfFolder::note)
    }

    fn write(&self, state: &Snapshot) -> Result<()> {
        let plain = serde_json::to_vec(state).map_err(|_| FreshnessError::Damaged)?;
        let sealed = encrypt_bytes_with_aad(&self.key, &plain, AAD)
            .map_err(|_| FreshnessError::Damaged)?;
        write(&self.path, &sealed)
    }
}

fn write(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, bytes)
        .and_then(|()| fs::rename(&tmp, path))
        .map_err(|error| FreshnessError::Io { path: path.to_path_buf(), error })
}

/// Remember in `dir` that a vault with this current key also has older ones, and refuse the vault if
/// the server later leaves those out. Without them it would look like another vault, one that this
/// device knows nothing about.
pub fn check_older_keys(dir: &Path, current: &SecretKey, has_older: bool) -> Result<()> {
    let name = blake3::derive_key("opsdesk-drive 2026-12 vault with older keys v1", current.as_bytes());
    let name: String = name[..8].iter().map(|b| format!("{b:02x}")).collect();
    let path = dir.join(format!("older-keys-{name}"));
    match (path.exists(), has_older) {
        (true, false) => Err(FreshnessError::KeysLeftOut),
        (false, true) => fs::write(&path, []).map_err(|error| FreshnessError::Io { path, error }),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shown(change: i64, items: &[(Uuid, u64)]) -> Shown<'_> {
        Shown { change, history: None, older_keys: 0, items }
    }

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("freshness-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn remembers_change_and_versions_encrypted() {
        let dir = temp_dir();
        let path = dir.join("freshness.bin");
        let key = SecretKey::generate();
        let id = Uuid::from_u128(7);
        let items = [(id, 3)];

        let mut freshness = Freshness::open(&path, key.clone()).unwrap();
        assert_eq!(freshness.check(shown(10, &items)), None);
        freshness.record(shown(10, &items)).unwrap();
        assert!(path.exists());

        let bytes = fs::read(&path).unwrap();
        let id_text = id.to_string();
        assert!(!bytes.windows(id_text.len()).any(|w| w == id_text.as_bytes()));
        assert!(!bytes.windows(8).any(|w| w == b"versions".as_slice()));

        let reopened = Freshness::open(&path, key.clone()).unwrap();
        assert_eq!(
            reopened.check(shown(9, &items)),
            Some(Rollback::Change { seen: 10, now: 9 })
        );
        assert_eq!(
            reopened.check(shown(10, &[(id, 2)])),
            Some(Rollback::Item { id, seen: 3, now: 2 })
        );
        assert_eq!(reopened.check(shown(10, &[(id, 3)])), None);
        assert_eq!(reopened.check(shown(11, &[(id, 4)])), None);

        // A wrong key or damaged file is refused without changing what is saved.
        assert!(Freshness::open(&path, SecretKey::generate()).is_err());
        assert_eq!(fs::read(&path).unwrap(), bytes);
        let mut damaged = bytes.clone();
        damaged[4] ^= 0x01;
        fs::write(&path, damaged).unwrap();
        assert!(Freshness::open(&path, key).is_err());

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn old_items_stay_remembered_after_they_leave_the_list() {
        let dir = temp_dir();
        let path = dir.join("freshness.bin");
        let key = SecretKey::generate();
        let (a, b) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut freshness = Freshness::open(&path, key.clone()).unwrap();
        freshness.record(shown(3, &[(a, 2), (b, 5)])).unwrap();
        // `b` was deleted, so it is missing from the next live list.
        freshness.record(shown(5, &[(a, 4)])).unwrap();

        let reopened = Freshness::open(&path, key).unwrap();
        assert_eq!(reopened.check(shown(6, &[(a, 4), (b, 5)])), None);
        assert_eq!(
            reopened.check(shown(6, &[(a, 4), (b, 4)])),
            Some(Rollback::Item { id: b, seen: 5, now: 4 })
        );
        assert_eq!(
            reopened.check(shown(4, &[(a, 4)])),
            Some(Rollback::Change { seen: 5, now: 4 })
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn rollback_is_refused_until_explicitly_accepted() {
        let dir = temp_dir();
        let path = dir.join("freshness.bin");
        let key = SecretKey::generate();
        let id = Uuid::from_u128(9);
        let mut freshness = Freshness::open(&path, key.clone()).unwrap();
        freshness.record(shown(10, &[(id, 4)])).unwrap();
        let before = fs::read(&path).unwrap();

        assert_eq!(
            freshness.check(shown(7, &[(id, 4)])),
            Some(Rollback::Change { seen: 10, now: 7 })
        );
        assert_eq!(
            freshness.check(shown(11, &[(id, 3)])),
            Some(Rollback::Item { id, seen: 4, now: 3 })
        );
        // Checking never changes the saved record.
        assert_eq!(fs::read(&path).unwrap(), before);

        freshness.accept(shown(7, &[(id, 3)])).unwrap();
        assert_eq!(freshness.check(shown(7, &[(id, 3)])), None);
        assert_eq!(freshness.check(shown(7, &[(id, 2)])).map(|r| r.message()), Some(MESSAGE));

        let reopened = Freshness::open(&path, key).unwrap();
        assert_eq!(reopened.check(shown(7, &[(id, 3)])), None);
        assert_eq!(
            reopened.check(shown(6, &[(id, 3)])),
            Some(Rollback::Change { seen: 7, now: 6 })
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_restored_server_and_earlier_keys_are_noticed() {
        let dir = temp_dir();
        let path = dir.join("freshness.bin");
        let key = SecretKey::generate();
        let (first, second) = (Uuid::from_u128(1), Uuid::from_u128(2));
        let mut freshness = Freshness::open(&path, key.clone()).unwrap();
        // A record from before servers had an id.
        freshness.record(shown(5, &[])).unwrap();
        let now = Shown { history: Some(first), older_keys: 1, ..shown(6, &[]) };
        assert_eq!(freshness.check(now), None);
        freshness.record(now).unwrap();
        assert_eq!(freshness.check(Shown { history: None, ..now }), Some(Rollback::History));

        // More has happened there since than this device had seen.
        let restored = Shown { change: 100, history: Some(second), ..now };
        assert_eq!(freshness.check(restored), Some(Rollback::History));
        let old_keys = Shown { older_keys: 0, ..now };
        assert_eq!(freshness.check(old_keys), Some(Rollback::Keys { seen: 1, now: 0 }));
        freshness.accept(Shown { older_keys: 0, ..restored }).unwrap();
        let reopened = Freshness::open(&path, key).unwrap();
        assert_eq!(reopened.check(Shown { older_keys: 0, ..restored }), None);

        let current = SecretKey::generate();
        check_older_keys(&dir, &current, false).unwrap();
        check_older_keys(&dir, &current, true).unwrap();
        check_older_keys(&dir, &current, true).unwrap();
        assert!(matches!(
            check_older_keys(&dir, &current, false),
            Err(FreshnessError::KeysLeftOut)
        ));
        check_older_keys(&dir, &SecretKey::generate(), false).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shared_folder_has_to_come_with_the_newest_key_seen() {
        let dir = temp_dir();
        let (own, id) = (SecretKey::generate(), Uuid::from_u128(5));
        let [first, second, third, made_up] = [(); 4].map(|()| crate::shared_folder::key_mark(&SecretKey::generate()));
        // By another name each time, as that comes from the keys that the server gives.
        let open = |name: &str, folder: Uuid, now: &[KeyMark]| {
            Freshness::open(dir.join(name), own.clone()).unwrap().of_folder(&dir, folder, now.to_vec()).unwrap()
        };
        let of = |older_keys: u32| Shown { older_keys, ..shown(1, &[]) };
        for (older_keys, now) in [&[first][..], &[second, first]].into_iter().enumerate() {
            let mut freshness = open("a", id, now);
            assert_eq!(freshness.check(of(older_keys as u32)), None);
            freshness.record(of(older_keys as u32)).unwrap();
        }
        for (name, now) in [("a", &[made_up, first][..]), ("b", &[first]), ("c", &[made_up]), ("d", &[])] {
            let mut other = open(name, id, now);
            assert_eq!(other.check(of(9)), Some(Rollback::OtherKeys), "{name}");
            // Even from a client that did not hear of the newest one.
            other.record(of(9)).unwrap();
        }
        // Two more at once, the same one again, and another folder.
        for (folder, now) in [(id, &[third, made_up, second, first][..]), (id, &[third, made_up, second, first]), (Uuid::from_u128(6), &[first])] {
            let mut freshness = open("e", folder, now);
            assert_eq!(freshness.check(of(3)), None);
            freshness.record(of(3)).unwrap();
        }
        assert_eq!(open("f", id, &[second, first]).check(of(1)), Some(Rollback::OtherKeys));

        // Only the person can say that it is fine, such as after the server was restored.
        open("f", id, &[second, first]).accept(of(1)).unwrap();
        assert_eq!(open("f", id, &[second, first]).check(of(1)), None);
        // One that was cut off is no reason to trust.
        fs::write(dir.join(format!("older-keys-{}", id.simple())), [1, 2]).unwrap();
        assert_eq!(open("f", id, &[second, first]).check(of(1)), Some(Rollback::OtherKeys));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn message_is_in_plain_words() {
        assert!(MESSAGE.contains("server went backwards"));
        assert!(MESSAGE.contains("Nothing on this device"));
        assert!(MESSAGE.contains("go on with the older copy"));
    }
}
