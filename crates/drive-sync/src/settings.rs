//! Preferences shared with the Windows app, which stores them in `settings.json`.
//!
//! Unknown fields and older files without newer fields keep working; anything unreadable falls
//! back to the defaults so syncing never stops because of this file.

use std::{
    fs,
    path::{Path, PathBuf},
};

use serde::Deserialize;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Settings {
    #[serde(rename = "MaxUploadBytesPerSecond")]
    pub max_upload_bytes_per_second: u64,
    #[serde(rename = "MaxDownloadBytesPerSecond")]
    pub max_download_bytes_per_second: u64,
    #[serde(rename = "PauseOnMeteredConnections")]
    pub pause_on_metered_connections: bool,
    #[serde(rename = "PauseOnBatterySaver")]
    pub pause_on_battery_saver: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Zero means no limit, as in the app.
            max_upload_bytes_per_second: 0,
            max_download_bytes_per_second: 0,
            pause_on_metered_connections: true,
            pause_on_battery_saver: true,
        }
    }
}

impl Settings {
    pub fn load() -> Self {
        Self::path().map_or_else(Self::default, |path| Self::load_from(&path))
    }

    pub fn load_from(path: &Path) -> Self {
        fs::read(path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    /// `%LOCALAPPDATA%\OpsDeskDrive\settings.json`, where the app keeps its settings.
    pub fn path() -> Option<PathBuf> {
        let local = std::env::var_os("LOCALAPPDATA")?;
        Some(PathBuf::from(local).join("OpsDeskDrive").join("settings.json"))
    }

    /// Why syncing should wait, if the current connection or power state asks for it.
    pub fn auto_pause(&self, metered: bool, battery_saver: bool) -> Option<&'static str> {
        if self.pause_on_metered_connections && metered {
            Some("Paused: metered connection")
        } else if self.pause_on_battery_saver && battery_saver {
            Some("Paused: battery saver")
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use uuid::Uuid;

    #[test]
    fn missing_fields_keep_safe_defaults() {
        let settings: Settings = serde_json::from_str(
            r#"{"MaxUploadBytesPerSecond":2048,"KeepSignedIn":false}"#,
        )
        .unwrap();
        assert_eq!(settings.max_upload_bytes_per_second, 2048);
        assert_eq!(settings.max_download_bytes_per_second, 0);
        assert!(settings.pause_on_metered_connections);
        assert!(settings.pause_on_battery_saver);
    }

    #[test]
    fn broken_settings_are_ignored() {
        let path = std::env::temp_dir().join(format!("settings-{}.json", Uuid::new_v4()));
        assert_eq!(Settings::load_from(&path), Settings::default());
        fs::write(&path, b"not json").unwrap();
        assert_eq!(Settings::load_from(&path), Settings::default());
        fs::write(&path, br#"{"PauseOnMeteredConnections":false}"#).unwrap();
        let loaded = Settings::load_from(&path);
        assert!(!loaded.pause_on_metered_connections);
        assert!(loaded.pause_on_battery_saver);
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn each_condition_can_pause_on_its_own() {
        let defaults = Settings::default();
        assert_eq!(defaults.auto_pause(true, false), Some("Paused: metered connection"));
        assert_eq!(defaults.auto_pause(false, true), Some("Paused: battery saver"));
        assert_eq!(defaults.auto_pause(false, false), None);

        let manual = Settings {
            pause_on_metered_connections: false,
            pause_on_battery_saver: false,
            ..Settings::default()
        };
        assert_eq!(manual.auto_pause(true, true), None);
    }
}
