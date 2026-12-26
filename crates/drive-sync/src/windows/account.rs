//! The saved sign-in, which folder belongs to which vault, and starting with Windows.

use std::{
    collections::{BTreeMap, HashSet},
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
        Security::Credentials::{
            CredDeleteW, CredFree, CredReadW, CredWriteW, CREDENTIALW, CRED_PERSIST_LOCAL_MACHINE,
            CRED_TYPE_GENERIC,
        },
        System::Registry::{RegDeleteKeyValueW, RegSetKeyValueW, HKEY_CURRENT_USER, REG_SZ},
    },
};
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::wide;

const CREDENTIAL: &str = "OpsDesk Drive";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "OpsDeskDriveSync";

/// Kept only in Windows Credential Manager, which encrypts it for this Windows user.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, Zeroize, ZeroizeOnDrop)]
pub struct Account {
    pub server: String,
    pub session_token: String,
    /// Unlocks the vault. Made from the password, which is not kept.
    pub kek: String,
}

impl Account {
    pub fn load() -> Option<Self> {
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

    pub fn forget() {
        let target = wide(CREDENTIAL);
        let _ = unsafe { CredDeleteW(PCWSTR(target.as_ptr()), CRED_TYPE_GENERIC, None) };
    }
}

pub fn start_with_windows(enabled: bool) -> Result<()> {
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
    let host = crate::names::safe_name(host.split(['/', ':']).next().unwrap_or(host));
    let folder = ["OpsDesk Drive".to_string(), format!("OpsDesk Drive - {host}")]
        .into_iter()
        .chain((2..).map(|n| format!("OpsDesk Drive - {host} ({n})")))
        .map(|name| home.join(name))
        .find(|path| !folders.values().any(|used| used == path))
        .expect("some name is free");
    folders.insert(fingerprint.to_string(), folder.clone());
    write_atomically(&file, &serde_json::to_vec_pretty(&folders)?)?;
    Ok(folder)
}

/// Every vault that has had a folder here.
pub fn known_vaults() -> Vec<String> {
    let folders = data_dir().and_then(|dir| Ok(fs::read(dir.join("folders.json"))?));
    folders
        .ok()
        .and_then(|bytes| serde_json::from_slice::<BTreeMap<String, PathBuf>>(&bytes).ok())
        .map_or_else(Vec::new, |folders| folders.into_keys().collect())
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

    pub fn load(&self) -> HashSet<Uuid> {
        fs::read(&self.0)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, ids: &HashSet<Uuid>) -> Result<()> {
        write_atomically(&self.0, &serde_json::to_vec(ids)?)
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
