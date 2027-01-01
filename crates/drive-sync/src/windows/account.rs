//! The saved sign-in, which folder belongs to which vault, and starting with Windows.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use uuid::Uuid;
use windows::{
    core::PCWSTR,
    Win32::{
        Foundation::{LocalFree, HLOCAL},
        Security::{
            Credentials::{
                CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW,
                CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC,
            },
            Cryptography::{
                CryptProtectData, CryptUnprotectData, CRYPTPROTECT_UI_FORBIDDEN,
                CRYPT_INTEGER_BLOB,
            },
        },
        System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
    },
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::{package::is_packaged, wide};

const CREDENTIAL: &str = "OpsDesk Drive";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "OpsDeskDriveSync";

/// Kept in Windows Credential Manager, which encrypts it for this Windows user. Nothing runs when
/// the Store version is removed, so that one keeps it in its own data, which Windows removes with it,
/// encrypted in the same way.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Account {
    pub server: String,
    pub session_token: String,
    /// Unlocks the vault. Made from the password, which is not kept.
    pub kek: String,
}

impl Account {
    pub fn load() -> Option<Self> {
        if is_packaged() {
            return Self::load_file(&store_file().ok()?);
        }
        let target = wide(CREDENTIAL);
        let mut found = std::ptr::null_mut();
        unsafe {
            CredReadW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None, &mut found).ok()?;
            let credential = &*found;
            let blob = std::slice::from_raw_parts(
                credential.CredentialBlob,
                credential.CredentialBlobSize as usize,
            );
            let account = serde_json::from_slice(blob).ok();
            CredFree(found.cast());
            account
        }
    }

    pub fn save(&self) -> Result<()> {
        drive_core::validate_server_url(&self.server).context("invalid server address")?;
        if is_packaged() {
            return self.save_file(&store_file()?);
        }
        let mut target = wide(CREDENTIAL);
        let mut user = wide("OpsDesk Drive");
        let mut blob = Zeroizing::new(serde_json::to_vec(self)?);
        let credential = CREDENTIALW {
            Type: CRED_TYPE_GENERIC,
            TargetName: windows::core::PWSTR(target.as_mut_ptr()),
            UserName: windows::core::PWSTR(user.as_mut_ptr()),
            CredentialBlob: blob.as_mut_ptr(),
            CredentialBlobSize: blob.len() as u32,
            Persist: CRED_PERSIST_LOCAL_MACHINE,
            ..Default::default()
        };
        unsafe { CredWriteW(&credential, 0) }.context("could not save the sign-in")
    }

    fn load_file(path: &Path) -> Option<Self> {
        serde_json::from_slice(&unprotect(&fs::read(path).ok()?)?).ok()
    }

    fn save_file(&self, path: &Path) -> Result<()> {
        let plain = Zeroizing::new(serde_json::to_vec(self)?);
        write_atomically(path, &protect(&plain)?).context("could not save the sign-in")
    }

    pub fn forget() {
        if is_packaged() {
            if let Ok(path) = store_file() {
                let _ = fs::remove_file(path);
            }
            return;
        }
        let target = wide(CREDENTIAL);
        let _ = unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) };
    }
}

fn store_file() -> Result<PathBuf> {
    Ok(data_dir()?.join("account.bin"))
}

/// Encrypt for this Windows user on this PC.
fn protect(plain: &[u8]) -> Result<Vec<u8>> {
    let input = blob(plain);
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptProtectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)?;
        let sealed = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        Ok(sealed)
    }
}

fn unprotect(sealed: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
    let input = blob(sealed);
    let mut output = CRYPT_INTEGER_BLOB::default();
    unsafe {
        CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut output)
            .ok()?;
        let found = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
        let plain = Zeroizing::new(found.to_vec());
        found.zeroize();
        LocalFree(Some(HLOCAL(output.pbData.cast())));
        Some(plain)
    }
}

/// The functions above only read from it.
fn blob(bytes: &[u8]) -> CRYPT_INTEGER_BLOB {
    CRYPT_INTEGER_BLOB { cbData: bytes.len() as u32, pbData: bytes.as_ptr().cast_mut() }
}

pub fn start_with_windows(enabled: bool) -> Result<()> {
    // The Store version's manifest does this. Without a sign-in the program ends right away.
    if is_packaged() {
        return Ok(());
    }
    let (key, value) = (wide(RUN_KEY), wide(RUN_VALUE));
    let (key, value) = (PCWSTR(key.as_ptr()), PCWSTR(value.as_ptr()));
    unsafe {
        if enabled {
            let command = wide(format!("\"{}\" run", std::env::current_exe()?.display()));
            let bytes = (command.len() * 2) as u32;
            let data = Some(command.as_ptr().cast());
            RegSetKeyValueW(HKEY_CURRENT_USER, key, value, REG_SZ.0, data, bytes).ok()?;
        } else {
            let _ = RegDeleteKeyValueW(HKEY_CURRENT_USER, key, value);
        }
    }
    Ok(())
}

/// `%LOCALAPPDATA%\OpsDeskDrive`, for the log and state.
pub fn data_dir() -> Result<PathBuf> {
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").context("no LOCALAPPDATA")?)
        .join("OpsDeskDrive");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// The folder for a vault. Each vault gets its own, so files of two vaults never mix.
pub fn folder_for(fingerprint: &str, server: &str) -> Result<PathBuf> {
    let file = data_dir()?.join("folders.json");
    let mut folders: BTreeMap<String, PathBuf> = fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    if let Some(folder) = folders.get(fingerprint) {
        return Ok(folder.clone());
    }
    let home = PathBuf::from(std::env::var_os("USERPROFILE").context("no USERPROFILE")?);
    let host = server.split("://").last().unwrap_or(server);
    let host = crate::names::safe_name(host.split(['/', ':', '#']).next().unwrap_or(host));
    let folder = free_folder(&home, &host, &folders, fingerprint);
    folders.insert(fingerprint.to_string(), folder.clone());
    write_atomically(&file, &serde_json::to_vec_pretty(&folders)?)?;
    Ok(folder)
}

/// A name not used by another vault, also one from before the app was removed and installed again.
fn free_folder(
    home: &Path,
    host: &str,
    folders: &BTreeMap<String, PathBuf>,
    fingerprint: &str,
) -> PathBuf {
    ["OpsDesk Drive".to_string(), format!("OpsDesk Drive - {host}")]
        .into_iter()
        .chain((2..).map(|n| format!("OpsDesk Drive - {host} ({n})")))
        .map(|name| home.join(name))
        .find(|path| {
            !folders.values().any(|used| used == path)
                && fs::read_to_string(owner_mark(path)).map_or(true, |owner| owner == fingerprint)
        })
        .expect("some name is free")
}

/// A note attached to the folder itself, so that it is still there after installing again.
fn owner_mark(folder: &Path) -> PathBuf {
    let mut mark = folder.as_os_str().to_owned();
    mark.push(":opsdesk-vault");
    mark.into()
}

/// Which vault the files in a folder belong to, if that was noted.
pub fn owner_of(folder: &Path) -> Option<String> {
    fs::read_to_string(owner_mark(folder)).ok()
}

/// Remember which vault the files in a folder belong to.
pub fn mark_folder(folder: &Path, fingerprint: &str) -> Result<()> {
    let mark = owner_mark(folder);
    if fs::read_to_string(&mark).is_ok_and(|owner| owner == fingerprint) {
        return Ok(());
    }
    Ok(fs::write(mark, fingerprint)?)
}

/// The folder of each vault that has had one here.
fn known_folders() -> BTreeMap<String, PathBuf> {
    let folders = data_dir().and_then(|dir| Ok(fs::read(dir.join("folders.json"))?));
    folders
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// The folder of a vault, if it has had one here.
pub fn known_folder(fingerprint: &str) -> Option<PathBuf> {
    known_folders().remove(fingerprint)
}

/// Every vault that has had a folder here.
pub fn known_vaults() -> Vec<String> {
    known_folders().into_keys().collect()
}

/// The folders of all vaults and of shared folders, which must not be backed up. Also where those will be that are
/// not there yet.
pub fn drive_folders() -> Vec<PathBuf> {
    let to_come = std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(crate::shared::PLACE));
    let shared = shared_places().into_values().map(|place| place.path);
    known_folders().into_values().chain(shared).chain(to_come).collect()
}

/// Where a shared folder is on this PC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SharedPlace {
    pub path: PathBuf,
    pub id: Uuid,
    /// The vault of the drive of whoever is in it here.
    pub owner: String,
    /// The person is not in it any more. Something from it can still be in the Recycle Bin, or was never sent.
    #[serde(default)]
    pub gone: bool,
    /// The server was put back from a backup, which may not know this folder. Until it lists it again.
    #[serde(default)]
    pub went_back: bool,
}

fn shared_file() -> Result<PathBuf> {
    Ok(data_dir()?.join("shared-folders.json"))
}

/// The shared folders of whoever is signed in, by the fingerprint of each. Signing out forgets them.
pub fn shared_places() -> BTreeMap<String, SharedPlace> {
    let read = shared_file().ok().and_then(|file| fs::read(file).ok());
    read.and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or_default()
}

pub fn shared_place(fingerprint: &str, change: impl FnOnce(&mut SharedPlace)) -> Result<()> {
    let mut places = shared_places();
    if let Some(place) = places.get_mut(fingerprint) {
        change(place);
        write_atomically(&shared_file()?, &serde_json::to_vec_pretty(&places)?)?;
    }
    Ok(())
}

/// The place of a shared folder, which stays the same as long as the person is in it, whatever it is called.
pub fn take_shared_place(fingerprint: &str, owner: &str, id: Uuid, name: &str) -> Result<PathBuf> {
    let mut places = shared_places();
    if let Some(place) = places.get(fingerprint)
        && (!place.gone || !place.path.exists() || fs::read_to_string(owner_mark(&place.path)).is_ok_and(|owner| owner == fingerprint))
    {
        shared_place(fingerprint, |place| (place.gone, place.owner) = (false, owner.to_string()))?;
        return Ok(place.path.clone());
    }
    let home = PathBuf::from(std::env::var_os("USERPROFILE").context("no USERPROFILE")?);
    let is_free = |path: &Path| {
        !places.values().any(|place| place.path == path)
            && (!path.exists() || fs::read_to_string(owner_mark(path)).is_ok_and(|owner| owner == fingerprint))
    };
    let path = crate::shared::place_for(&home, name, is_free);
    let place = SharedPlace { path: path.clone(), id, owner: owner.to_string(), gone: false, went_back: false };
    places.insert(fingerprint.to_string(), place);
    write_atomically(&shared_file()?, &serde_json::to_vec_pretty(&places)?)?;
    Ok(path)
}

/// Folder ids hidden on this PC for a vault. Kept apart from the vault, so other PCs are unchanged.
pub fn selection_path(fingerprint: &str) -> Result<PathBuf> {
    Ok(data_dir()?.join(format!("selection-{fingerprint}.json")))
}

/// Items the user deleted that the server has not been told about yet. Kept on disk so that a
/// deletion made while offline still happens after a restart.
pub struct PendingDeletes(PathBuf);

impl PendingDeletes {
    pub fn new(fingerprint: &str) -> Result<Self> {
        Ok(Self(
            data_dir()?.join(format!("deleted-{fingerprint}.json")),
        ))
    }

    /// With the version of the contents that each file had, if that is known.
    pub fn load(&self) -> HashMap<Uuid, Option<u64>> {
        let bytes = fs::read(&self.0).unwrap_or_default();
        // Version 1.0.1 only kept the ids.
        let without_contents = |_| {
            let ids: HashSet<Uuid> = serde_json::from_slice(&bytes).unwrap_or_default();
            ids.into_iter().map(|id| (id, None)).collect()
        };
        serde_json::from_slice(&bytes).unwrap_or_else(without_contents)
    }

    /// For the folder at `root`, before that is made again if it is gone. Whoever deletes the folder itself wants it
    /// away from this PC, and not its files from the server.
    pub fn load_for(&self, root: &Path) -> Result<HashMap<Uuid, Option<u64>>> {
        if !root.is_dir() {
            self.save(&HashSet::new(), |_| None)?;
        }
        Ok(self.load())
    }

    pub fn save(&self, ids: &HashSet<Uuid>, contents: impl Fn(Uuid) -> Option<u64>) -> Result<()> {
        let ids: HashMap<Uuid, Option<u64>> = ids.iter().map(|id| (*id, contents(*id))).collect();
        write_atomically(&self.0, &serde_json::to_vec(&ids)?)
    }
}

fn write_atomically(path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, bytes)?;
    Ok(fs::rename(tmp, path)?)
}

/// Append a line to `sync.log`, starting over when it gets large.
pub fn log(line: &str) {
    let Ok(path) = data_dir().map(|dir| dir.join("sync.log")) else {
        return;
    };
    let full = fs::metadata(&path).is_ok_and(|m| m.len() > 1024 * 1024);
    let mut options = fs::OpenOptions::new();
    options.create(true).write(true).append(!full).truncate(full);
    if let Ok(mut file) = options.open(path) {
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{secs} {line}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("opsdesk-account-{}", Uuid::new_v4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_saved_file_is_encrypted_and_opens_again() {
        let dir = temp_dir();
        let path = dir.join("account.bin");
        let account = Account {
            server: "https://drive.example.com".into(),
            session_token: "a-session-token".into(),
            kek: "a-secret-key".into(),
        };
        account.save_file(&path).unwrap();
        let mut stored = fs::read(&path).unwrap();
        for secret in ["a-session-token", "a-secret-key", "example"] {
            assert!(!stored.windows(secret.len()).any(|part| part == secret.as_bytes()));
        }
        assert!(Account::load_file(&path).unwrap() == account);
        let middle = stored.len() / 2;
        stored[middle] ^= 1;
        fs::write(&path, stored).unwrap();
        assert!(Account::load_file(&path).is_none());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn pending_deletions_are_kept_with_the_contents_they_had() {
        let dir = temp_dir();
        let pending = PendingDeletes(dir.join("deleted.json"));
        assert!(pending.load().is_empty());
        let (file, folder) = (Uuid::new_v4(), Uuid::new_v4());
        pending.save(&HashSet::from([file, folder]), |id| (id == file).then_some(7)).unwrap();
        assert_eq!(pending.load(), HashMap::from([(file, Some(7)), (folder, None)]));
        fs::write(&pending.0, serde_json::to_vec(&[file]).unwrap()).unwrap();
        assert_eq!(pending.load(), HashMap::from([(file, None)]));
        // Nothing counts as deleted with the folder itself.
        assert_eq!(pending.load_for(&dir).unwrap().len(), 1);
        assert!(pending.load_for(&dir.join("gone")).unwrap().is_empty());
        assert!(pending.load_for(&dir).unwrap().is_empty());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_shared_folder_that_comes_later_is_not_backed_up_either() {
        let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
        assert!(drive_folders().contains(&home.join("OpsDesk Drive Shared")));
    }

    #[test]
    fn a_folder_of_another_vault_is_not_used_again() {
        let home = temp_dir();
        let none = BTreeMap::new();
        let first = home.join("OpsDesk Drive");
        fs::create_dir(&first).unwrap();
        // One from before folders were marked.
        assert_eq!(free_folder(&home, "host", &none, "a"), first);
        mark_folder(&first, "a").unwrap();
        assert_eq!(free_folder(&home, "host", &none, "a"), first);
        let second = home.join("OpsDesk Drive - host");
        assert_eq!(free_folder(&home, "host", &none, "b"), second);
        let used = BTreeMap::from([("c".to_string(), second)]);
        assert_eq!(free_folder(&home, "host", &used, "b"), home.join("OpsDesk Drive - host (2)"));
        fs::remove_dir_all(home).unwrap();
    }
}
