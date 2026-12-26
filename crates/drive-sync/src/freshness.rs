//! Remembers how new the server has been, so a server that goes backwards is noticed before
//! anything local is deleted or replaced.
//!
//! The record holds the highest change number and the newest version of every item this device
//! has seen. It is encrypted with a key derived from the vault key, so it never leaves the
//! device in the clear. A restored backup is refused until the user explicitly accepts it.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use drive_core::{decrypt_bytes_with_aad, encrypt_bytes_with_aad, SecretKey};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// Domain for the local state key. The record is usable by this vault only.
pub const KEY_CONTEXT: &str = "opsdesk-drive 2026-12 sync freshness v1";
const AAD: &[u8] = b"opsdesk-drive 2026-12 sync freshness v1";

/// Plain words shown when the server is older than this device remembers.
pub const MESSAGE: &str = concat!(
    "The server went backwards and is showing an older copy of your drive. ",
    "Nothing on this device was changed, deleted or replaced. ",
    "If you restored the server from a backup, choose to accept the older copy to carry on syncing."
);

/// Why a snapshot from the server is older than one already seen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rollback {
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
    /// Newest version seen for each item, including items no longer listed as live.
    #[serde(rename = "versions", default)]
    versions: BTreeMap<Uuid, u64>,
}

pub struct Freshness {
    path: PathBuf,
    key: SecretKey,
    state: Snapshot,
}

impl Freshness {
    /// Open the saved record at `path`, or start with an empty one. A missing file is normal;
    /// a damaged or foreign one is an error and is left untouched.
    pub fn open(path: impl Into<PathBuf>, key: SecretKey) -> Result<Self> {
        let path = path.into();
        let state = match fs::read(&path) {
            Ok(bytes) => {
                let plain = decrypt_bytes_with_aad(&key, &bytes, AAD)
                    .context("the saved server history is damaged or belongs to another vault")?;
                serde_json::from_slice(&plain).context("the saved server history is damaged")?
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Snapshot::default(),
            Err(err) => {
                return Err(err).with_context(|| format!("could not read {}", path.display()));
            }
        };
        Ok(Self { path, key, state })
    }

    /// Where the record is kept.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Whether the server's snapshot has gone backwards from what was already seen.
    pub fn check(&self, change: i64, items: &[(Uuid, u64)]) -> Option<Rollback> {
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
    pub fn record(&mut self, change: i64, items: &[(Uuid, u64)]) -> Result<()> {
        let mut next = self.state.clone();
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

    /// Explicitly accept the server's current snapshot, even if it is older, for example after
    /// restoring the server from a backup. This replaces the remembered baseline.
    pub fn accept(&mut self, change: i64, items: &[(Uuid, u64)]) -> Result<()> {
        let mut versions = BTreeMap::new();
        for &(id, version) in items {
            let remembered = versions.entry(id).or_insert(0);
            *remembered = (*remembered).max(version);
        }
        let next = Snapshot {
            change,
            versions,
        };
        self.write(&next)?;
        self.state = next;
        Ok(())
    }

    fn write(&self, state: &Snapshot) -> Result<()> {
        let plain = serde_json::to_vec(state)?;
        let sealed = encrypt_bytes_with_aad(&self.key, &plain, AAD)
            .context("could not encrypt the server history")?;
        let tmp = self.path.with_extension("new");
        fs::write(&tmp, sealed)
            .with_context(|| format!("could not write {}", tmp.display()))?;
        fs::rename(&tmp, &self.path)
            .with_context(|| format!("could not replace {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(freshness.check(10, &items), None);
        freshness.record(10, &items).unwrap();
        assert!(path.exists());

        let bytes = fs::read(&path).unwrap();
        let id_text = id.to_string();
        assert!(!bytes.windows(id_text.len()).any(|w| w == id_text.as_bytes()));
        assert!(!bytes.windows(8).any(|w| w == b"versions".as_slice()));

        let reopened = Freshness::open(&path, key.clone()).unwrap();
        assert_eq!(
            reopened.check(9, &items),
            Some(Rollback::Change { seen: 10, now: 9 })
        );
        assert_eq!(
            reopened.check(10, &[(id, 2)]),
            Some(Rollback::Item { id, seen: 3, now: 2 })
        );
        assert_eq!(reopened.check(10, &[(id, 3)]), None);
        assert_eq!(reopened.check(11, &[(id, 4)]), None);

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
        freshness.record(3, &[(a, 2), (b, 5)]).unwrap();
        // `b` was deleted, so it is missing from the next live list.
        freshness.record(5, &[(a, 4)]).unwrap();

        let reopened = Freshness::open(&path, key).unwrap();
        assert_eq!(reopened.check(6, &[(a, 4), (b, 5)]), None);
        assert_eq!(
            reopened.check(6, &[(a, 4), (b, 4)]),
            Some(Rollback::Item { id: b, seen: 5, now: 4 })
        );
        assert_eq!(
            reopened.check(4, &[(a, 4)]),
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
        freshness.record(10, &[(id, 4)]).unwrap();
        let before = fs::read(&path).unwrap();

        assert_eq!(
            freshness.check(7, &[(id, 4)]),
            Some(Rollback::Change { seen: 10, now: 7 })
        );
        assert_eq!(
            freshness.check(11, &[(id, 3)]),
            Some(Rollback::Item { id, seen: 4, now: 3 })
        );
        // Checking never changes the saved record.
        assert_eq!(fs::read(&path).unwrap(), before);

        freshness.accept(7, &[(id, 3)]).unwrap();
        assert_eq!(freshness.check(7, &[(id, 3)]), None);
        assert_eq!(freshness.check(7, &[(id, 2)]).map(|r| r.message()), Some(MESSAGE));

        let reopened = Freshness::open(&path, key).unwrap();
        assert_eq!(reopened.check(7, &[(id, 3)]), None);
        assert_eq!(
            reopened.check(6, &[(id, 3)]),
            Some(Rollback::Change { seen: 7, now: 6 })
        );

        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn message_is_in_plain_words() {
        assert!(MESSAGE.contains("server went backwards"));
        assert!(MESSAGE.contains("Nothing on this device"));
        assert!(MESSAGE.contains("accept"));
    }
}
