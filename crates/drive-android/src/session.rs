//! What survives the app being closed or killed: the sealed session and where the user was.

use std::{
    fs,
    io::{self, Write},
    path::{Component, Path, PathBuf},
    sync::OnceLock,
};

use serde::{Deserialize, Serialize};

use crate::{navigation::Navigation, platform};

#[derive(Clone, Serialize, Deserialize)]
pub struct StoredSession {
    pub server: String,
    pub token: String,
    pub kek: String,
    #[serde(default)]
    pub android_encrypted: bool,
}

/// Restored after process death. Never holds a password, key or name of a file.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Remembered {
    pub server: String,
    pub email: String,
    pub navigation: Navigation,
}

/// The app's private `files` directory, which only Android can tell us.
static ANDROID_FILES: OnceLock<PathBuf> = OnceLock::new();

#[cfg(target_os = "android")]
pub fn set_android_files_dir(dir: PathBuf) {
    let _ = ANDROID_FILES.set(dir);
}

pub(crate) fn data_dir() -> PathBuf {
    if let Some(dir) = ANDROID_FILES.get() {
        return dir.clone();
    }
    if let Ok(dir) = std::env::var("OPS_DESK_DRIVE_HOME") {
        return PathBuf::from(dir);
    }
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join(".opsdesk-drive")
}

/// Holds decrypted copies only. On Android this is `getCacheDir()`, next to `files`.
pub fn cache_dir() -> PathBuf {
    match ANDROID_FILES.get().and_then(|files| files.parent()) {
        Some(app) => app.join("cache"),
        None => std::env::temp_dir().join("opsdesk-drive"),
    }
}

/// Replace a file in one step, so that being killed halfway leaves the old one.
fn write_private(path: &Path, contents: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(contents.as_bytes())?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}

/// Reads the Keystore on Android, so call it off the UI thread.
pub fn load_session() -> Option<StoredSession> {
    let raw = fs::read_to_string(data_dir().join("session.json")).ok()?;
    let mut session: StoredSession = serde_json::from_str(&raw).ok()?;
    if session.android_encrypted {
        session.token = platform::decrypt_secret(&session.token).ok()?;
        session.kek = platform::decrypt_secret(&session.kek).ok()?;
    } else if cfg!(target_os = "android") {
        return None;
    }
    Some(session)
}

pub fn save_session(session: &StoredSession) -> Result<(), String> {
    let mut sealed = session.clone();
    if cfg!(target_os = "android") {
        sealed.token = platform::encrypt_secret(&session.token)?;
        sealed.kek = platform::encrypt_secret(&session.kek)?;
        sealed.android_encrypted = true;
    }
    let json = serde_json::to_string(&sealed).map_err(|e| e.to_string())?;
    write_private(&data_dir().join("session.json"), &json).map_err(|e| e.to_string())
}

/// Forget the session and every decrypted copy.
pub fn clear_session() {
    let _ = fs::remove_file(data_dir().join("session.json"));
    let _ = fs::remove_dir_all(cache_dir().join("open"));
    let _ = fs::remove_dir_all(cache_dir().join("picked"));
    #[cfg(target_os = "android")]
    platform::clear_android_cache();
}

pub fn load_remembered() -> Remembered {
    fs::read_to_string(data_dir().join("ui.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

pub fn save_remembered(remembered: &Remembered) {
    // Losing this only means starting at the top of the drive, so there is nothing to report.
    if let Ok(json) = serde_json::to_string(remembered) {
        let _ = write_private(&data_dir().join("ui.json"), &json);
    }
}

/// Where a file is decrypted to for viewing. A folder per node keeps equal names apart.
pub fn open_path(node_id: &str, name: &str) -> PathBuf {
    cache_dir().join("open").join(safe_name(node_id)).join(safe_name(name))
}

pub fn safe_name(name: &str) -> String {
    let mut clean: String = name
        .chars()
        .map(|c| if c.is_control() || c == '/' || c == '\\' { '_' } else { c })
        .collect();
    if clean.len() > 240 {
        let dot = clean.rfind('.').filter(|dot| *dot > 0 && clean.len() - dot < 32);
        let (stem, ext) = dot.map_or((String::new(), String::new()), |dot| {
            let (stem, ext) = clean.split_at(dot);
            (stem.to_string(), ext.to_string())
        });
        let budget = 240usize.saturating_sub(ext.len());
        let stem: String = stem
            .chars()
            .scan(0usize, |used, c| {
                if *used + c.len_utf8() <= budget {
                    *used += c.len_utf8();
                    Some(c)
                } else {
                    None
                }
            })
            .collect();
        clean = stem + &ext;
    }
    match clean.as_str() {
        "" | "." | ".." => "file".into(),
        _ => clean,
    }
}

/// Delete the copy the Android file picker made. A file the user chose in a desktop dialog is
/// their original and lies outside `picked`, so it is left alone.
pub fn discard_picked(path: &Path, cache: &Path) {
    let climbs = path.components().any(|c| c == Component::ParentDir);
    if !climbs && path.starts_with(cache.join("picked")) {
        let _ = fs::remove_file(path);
        if let Some(parent) = path.parent() {
            let _ = fs::remove_dir(parent);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_name_cannot_leave_its_folder() {
        assert_eq!(safe_name("../report.pdf"), ".._report.pdf");
        assert_eq!(safe_name(".."), "file");
        assert_eq!(safe_name(""), "file");
        let long = format!("{}.{}", "a".repeat(300), "txt");
        assert!(safe_name(&long).len() <= 240);
    }

    #[test]
    fn only_picker_copies_are_deleted() {
        let root = std::env::temp_dir().join(format!("opsdesk-test-{}", uuid::Uuid::new_v4()));
        let cache = root.join("cache");
        let copy = cache.join("picked").join("1").join("a.txt");
        let original = root.join("a.txt");
        fs::create_dir_all(cache.join("picked").join("1")).unwrap();
        fs::write(&copy, "x").unwrap();
        fs::write(&original, "x").unwrap();

        discard_picked(&copy, &cache);
        discard_picked(&original, &cache);
        discard_picked(&cache.join("picked").join("..").join("..").join("a.txt"), &cache);

        assert!(!copy.exists());
        assert!(original.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_in_the_earlier_format_still_loads() {
        let old = r#"{"server":"https://d.example","token":"t","kek":"k"}"#;
        let session: StoredSession = serde_json::from_str(old).unwrap();
        assert!(!session.android_encrypted);
        assert_eq!(session.server, "https://d.example");
    }
}
