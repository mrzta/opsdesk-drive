//! Keys that a vault used before a device was lost and it got new ones.
//!
//! What was stored before then stays sealed with them, so they are kept, sealed under the current
//! master key. Whoever has the lost device has them too. So with them comes a list of what existed
//! when they were replaced, and they count for nothing else: without it, that person and the server
//! together could pass off anything new as the owner's.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    crypto::{decode_b64, decrypt_bytes_with_aad, encode_b64, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
    node_auth::{verify_metadata, NodeBinding, SealedMetadata},
    pq::{PqKeyPair, PqSecretKey},
};

const OLDER_KEYS_AAD: &[u8] = b"opsdesk-older-keys-v1";
const DIGEST_LEN: usize = 12;
/// Item, version and digest.
const ENTRY_LEN: usize = 16 + 8 + DIGEST_LEN;

/// A vault's keys: the current ones, or ones it used before.
#[derive(Debug)]
pub struct VaultKeys {
    pub master_key: SecretKey,
    pub pq_keypair: Option<PqKeyPair>,
}

/// Replaced keys, and all that they may still open.
#[derive(Debug)]
pub struct OlderKeys {
    pub keys: VaultKeys,
    /// The version each item was at, and what its details were.
    items: BTreeMap<Uuid, (u64, [u8; DIGEST_LEN])>,
    /// The details of each earlier version that was still there. None in a list from before 1.0.1, which
    /// lacks them. Such a list has to trust anything that says it is earlier.
    earlier: Option<BTreeMap<(Uuid, u64), [u8; DIGEST_LEN]>>,
    /// The shared folders that there were. `None` from an app that did not know of any, which has to be trusted too:
    /// otherwise somebody who still has one would lose all of them.
    folders: Option<BTreeSet<Uuid>>,
}

impl OlderKeys {
    /// `items` are all items there are now, and `earlier` all versions that can still be restored, with
    /// their details as the server has them. What was not sealed with these keys is left out, whatever the
    /// server says.
    pub fn new<'a>(
        keys: VaultKeys,
        items: impl IntoIterator<Item = (&'a NodeBinding, &'a [u8])>,
        earlier: impl IntoIterator<Item = (&'a NodeBinding, &'a [u8])>,
    ) -> Self {
        let own = |(binding, raw): &(&NodeBinding, &[u8])| verify_metadata(&keys.master_key, binding, raw).is_ok();
        let items = items.into_iter().filter(own).map(|(of, raw)| (of.node_id, (of.version, digest(raw)))).collect();
        let earlier =
            earlier.into_iter().filter(own).map(|(of, raw)| ((of.node_id, of.version), digest(raw))).collect();
        Self { keys, items, earlier: Some(earlier), folders: None }
    }

    /// Note the shared folders that are still sealed with these keys.
    pub fn with_folders(mut self, folders: impl IntoIterator<Item = Uuid>) -> Self {
        self.folders = Some(folders.into_iter().collect());
        self
    }

    /// Whether these keys may still open what this vault keeps of a shared folder.
    pub fn knew_folder(&self, folder: Uuid) -> bool {
        self.folders.as_ref().is_none_or(|folders| folders.contains(&folder))
    }

    /// Give a list from before 1.0.1 the earlier versions that it lacks, of those that the server has.
    pub fn complete<'a>(&mut self, earlier: impl IntoIterator<Item = (&'a NodeBinding, &'a [u8])>) {
        if self.earlier.is_some() {
            return;
        }
        let there = earlier
            .into_iter()
            .filter(|(of, raw)| self.existed(of, raw) && verify_metadata(&self.keys.master_key, of, raw).is_ok())
            .map(|(of, raw)| ((of.node_id, of.version), digest(raw)))
            .collect();
        self.earlier = Some(there);
    }

    /// Whether this item was there like this before the keys were replaced: at the version it was
    /// at then or at an earlier one, with the same details.
    fn existed(&self, binding: &NodeBinding, raw: &[u8]) -> bool {
        self.items.get(&binding.node_id).is_some_and(|(version, details)| {
            (binding.version == *version && digest(raw) == *details)
                || binding.version < *version
                    && self.earlier.as_ref().is_none_or(|earlier| {
                        earlier.get(&(binding.node_id, binding.version)) == Some(&digest(raw))
                    })
        })
    }

    /// Whether whoever has these keys could know the file key that this version was stored with.
    pub fn knew(&self, node_id: Uuid, version: u64) -> bool {
        self.items.get(&node_id).is_some_and(|(newest, _)| version <= *newest)
    }
}

fn digest(raw: &[u8]) -> [u8; DIGEST_LEN] {
    *blake3::hash(raw).as_bytes().first_chunk().expect("a hash is longer")
}

#[derive(Serialize, Deserialize)]
struct Stored {
    master_key: SecretKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pq_secret_key_b64: Option<Zeroizing<String>>,
    /// How many of the entries that follow belong to these keys.
    items: usize,
    /// How many of those behind the entries of all keys, which hold earlier versions. Apps from before 1.0.1
    /// do not look there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    earlier: Option<usize>,
    /// Since version 2. Apps from before leave it out when they seal the list again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    folders: Option<BTreeSet<Uuid>>,
}

/// Seal `older`, newest first, under the current master key.
pub fn seal_older_keys(current: &SecretKey, older: &[OlderKeys]) -> Result<Vec<u8>, CoreError> {
    let stored: Vec<Stored> = older
        .iter()
        .map(|older| Stored {
            master_key: older.keys.master_key.clone(),
            pq_secret_key_b64: older
                .keys
                .pq_keypair
                .as_ref()
                .map(|pair| Zeroizing::new(encode_b64(pair.secret.to_bytes().as_ref()))),
            items: older.items.len(),
            earlier: older.earlier.as_ref().map(BTreeMap::len),
            folders: older.folders.clone(),
        })
        .collect();
    let json = Zeroizing::new(serde_json::to_vec(&stored)?);
    let entries: usize = stored.iter().map(|stored| stored.items + stored.earlier.unwrap_or(0)).sum();
    let mut plain = Zeroizing::new(Vec::with_capacity(4 + json.len() + entries * ENTRY_LEN));
    plain.extend_from_slice(&(json.len() as u32).to_be_bytes());
    plain.extend_from_slice(&json);
    let items = older.iter().flat_map(|older| &older.items).map(|(id, (version, digest))| (id, version, digest));
    let earlier = older
        .iter()
        .filter_map(|older| older.earlier.as_ref())
        .flatten()
        .map(|((id, version), digest)| (id, version, digest));
    for (id, version, digest) in items.chain(earlier) {
        plain.extend_from_slice(id.as_bytes());
        plain.extend_from_slice(&version.to_be_bytes());
        plain.extend_from_slice(digest);
    }
    encrypt_bytes_with_aad(current, &plain, OLDER_KEYS_AAD)
}

/// Open what [`seal_older_keys`] made.
pub fn open_older_keys(current: &SecretKey, sealed: &[u8]) -> Result<Vec<OlderKeys>, CoreError> {
    let damaged = || CoreError::InvalidManifest("the list of older keys is damaged".to_string());
    let plain = Zeroizing::new(decrypt_bytes_with_aad(current, sealed, OLDER_KEYS_AAD)?);
    let (length, rest) = plain.split_first_chunk().ok_or_else(damaged)?;
    let (json, entries) =
        rest.split_at_checked(u32::from_be_bytes(*length) as usize).ok_or_else(damaged)?;
    let stored: Vec<Stored> = serde_json::from_slice(json)?;
    let mut entries = entries.as_chunks::<ENTRY_LEN>().0.iter().map(|entry| {
        let (id, rest) = entry.split_first_chunk().expect("long enough");
        let (version, digest) = rest.split_first_chunk().expect("long enough");
        let digest: [u8; DIGEST_LEN] = *digest.first_chunk().expect("long enough");
        (Uuid::from_bytes(*id), u64::from_be_bytes(*version), digest)
    });
    let earlier: Vec<Option<usize>> = stored.iter().map(|stored| stored.earlier).collect();
    let mut opened = stored
        .into_iter()
        .map(|stored| {
            let pq_keypair = match stored.pq_secret_key_b64 {
                Some(secret) => {
                    let secret = PqSecretKey::from_bytes(&Zeroizing::new(decode_b64(&secret)?))?;
                    Some(PqKeyPair { public: secret.public_key(), secret })
                }
                None => None,
            };
            let items: BTreeMap<_, _> = entries
                .by_ref()
                .take(stored.items)
                .map(|(id, version, digest)| (id, (version, digest)))
                .collect();
            if items.len() != stored.items {
                return Err(damaged());
            }
            let keys = VaultKeys { master_key: stored.master_key, pq_keypair };
            Ok(OlderKeys { keys, items, earlier: None, folders: stored.folders })
        })
        .collect::<Result<Vec<_>, CoreError>>()?;
    for (older, count) in opened.iter_mut().zip(earlier) {
        let Some(count) = count else { continue };
        let versions: BTreeMap<_, _> =
            entries.by_ref().take(count).map(|(id, version, digest)| ((id, version), digest)).collect();
        if versions.len() != count {
            return Err(damaged());
        }
        older.earlier = Some(versions);
    }
    Ok(opened)
}

/// The ones of `older` that `raw` was sealed with, if it is something that they still count for.
pub fn older_keys_for<'a>(
    older: &'a [OlderKeys],
    binding: &NodeBinding,
    raw: &[u8],
) -> Option<&'a VaultKeys> {
    older
        .iter()
        .find(|older| {
            older.existed(binding, raw)
                && match verify_metadata(&older.keys.master_key, binding, raw) {
                    Ok(SealedMetadata::Verified(_)) => true,
                    // From before details were authenticated. The caller treats it as such.
                    Ok(SealedMetadata::Unverified(_)) => true,
                    Err(_) => false,
                }
        })
        .map(|older| &older.keys)
}

/// Names a vault without revealing its key. `first` is the first master key it ever had, so that
/// the name stays the same when it gets new keys.
pub fn vault_fingerprint(first: &SecretKey) -> String {
    blake3::derive_key("opsdesk-drive 2026-12 vault fingerprint v1", first.as_bytes())[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{authenticate_metadata, generate_key, generate_pq_keypair, NodeKind};

    fn keys(pq: bool) -> VaultKeys {
        VaultKeys { master_key: generate_key(), pq_keypair: pq.then(generate_pq_keypair) }
    }

    #[test]
    fn older_keys_come_back_only_with_the_current_key() {
        let current = generate_key();
        let ids: Vec<Uuid> = (0..5).map(|_| Uuid::new_v4()).collect();
        let at = |id: Uuid, version| NodeBinding { node_id: id, parent_id: None, version, kind: NodeKind::File };
        let made = |keys: VaultKeys, range: std::ops::Range<usize>| {
            let all: Vec<_> = ids[range]
                .iter()
                .flat_map(|id| [at(*id, 7), at(*id, 6)])
                .map(|of| (of, authenticate_metadata(&keys.master_key, &of, b"details")))
                .collect();
            let of = |version| all.iter().filter(move |(of, _)| of.version == version).map(|(of, raw)| (of, &raw[..]));
            OlderKeys::new(keys, of(7), of(6))
        };
        let older = [made(keys(true), 0..5), made(keys(false), 1..3)];
        assert_eq!((older[0].items.len(), older[1].earlier.as_ref().unwrap().len()), (5, 2));
        let sealed = seal_older_keys(&current, &older).unwrap();
        assert!(matches!(
            open_older_keys(&older[0].keys.master_key, &sealed),
            Err(CoreError::AuthenticationFailed)
        ));
        let opened = open_older_keys(&current, &sealed).unwrap();
        assert_eq!(opened.len(), 2);
        for (opened, older) in opened.iter().zip(&older) {
            assert_eq!(opened.keys.master_key, older.keys.master_key);
            assert_eq!(opened.items, older.items);
            assert_eq!(opened.earlier, older.earlier);
            assert_eq!(
                opened.keys.pq_keypair.as_ref().map(|pair| &pair.public),
                older.keys.pq_keypair.as_ref().map(|pair| &pair.public)
            );
        }
        assert!(open_older_keys(&current, &seal_older_keys(&current, &[]).unwrap()).unwrap().is_empty());
    }

    #[test]
    fn older_keys_open_only_the_shared_folders_that_there_were() {
        let (current, there, later) = (generate_key(), Uuid::new_v4(), Uuid::new_v4());
        let again = |older: OlderKeys| {
            let sealed = seal_older_keys(&current, &[older]).unwrap();
            open_older_keys(&current, &sealed).unwrap().remove(0)
        };
        let noted = again(OlderKeys::new(keys(false), [], []).with_folders([there]));
        assert!(noted.knew_folder(there) && !noted.knew_folder(later));
        assert!(!again(OlderKeys::new(keys(false), [], []).with_folders([])).knew_folder(later));
        // From an app that knew nothing of shared folders.
        assert!(again(OlderKeys::new(keys(false), [], [])).knew_folder(there));
    }

    #[test]
    fn older_keys_count_only_for_what_there_was() {
        let id = Uuid::new_v4();
        let at = |version| NodeBinding { node_id: id, parent_id: None, version, kind: NodeKind::File };
        let old = keys(false);
        let made = |binding: &NodeBinding, details: &[u8]| {
            authenticate_metadata(&old.master_key, binding, details)
        };
        let (before, now) = (made(&at(2), b"before"), made(&at(3), b"now"));
        let forged = [
            (at(3), made(&at(3), b"other contents")),
            // Whoever has the lost device can say that it was there before.
            (at(2), made(&at(2), b"never there")),
            (at(1), made(&at(1), b"never there")),
            (at(4), made(&at(4), b"newer")),
            {
                let new = NodeBinding { node_id: Uuid::new_v4(), ..at(1) };
                (new, made(&new, b"new item"))
            },
            (at(3), authenticate_metadata(&generate_key(), &at(3), b"now")),
        ];
        // What the server adds on its own is left out.
        let invented = NodeBinding { node_id: Uuid::new_v4(), ..at(9) };
        let not_ours = authenticate_metadata(&generate_key(), &invented, b"invented");
        let mut older =
            [OlderKeys::new(old, [(&at(3), &now[..]), (&invented, &not_ours[..])], [(&at(2), &before[..])])];
        assert_eq!(older[0].items.len(), 1);
        assert!(older_keys_for(&older, &at(3), &now).is_some());
        assert!(older_keys_for(&older, &at(2), &before).is_some());
        for (binding, raw) in &forged {
            assert!(older_keys_for(&older, binding, raw).is_none());
        }
        assert!(older[0].knew(id, 3) && !older[0].knew(id, 4));

        // A list from an earlier release does not know better, until the next lost device.
        older[0].earlier = None;
        assert!(older_keys_for(&older, &at(1), &forged[2].1).is_some());
        older[0].complete([(&at(2), &before[..])]);
        assert!(older_keys_for(&older, &at(2), &before).is_some());
        assert!(older_keys_for(&older, &at(1), &forged[2].1).is_none());

        // Without a tag, it still opens with the keys of the time, for the caller to doubt.
        let untagged = [OlderKeys::new(keys(false), [(&at(3), &b"sealed"[..])], [])];
        assert!(older_keys_for(&untagged, &at(3), b"sealed").is_some());
        assert!(older_keys_for(&untagged, &at(3), b"other").is_none());
    }
}
