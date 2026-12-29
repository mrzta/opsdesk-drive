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
    /// Glob patterns of names or paths that sync leaves out. See [`crate::ignore::Rules`].
    #[serde(
        rename = "IgnorePatterns",
        default,
        deserialize_with = "ignore_patterns"
    )]
    pub ignore_patterns: Vec<String>,
    /// Off by default. Never frees up space unless the user turns it on.
    #[serde(rename = "FreeUpSpace")]
    pub free_up_space: bool,
    /// Days without opening before a file is made online-only: 14, 30 or 60.
    #[serde(rename = "FreeUpSpaceAfterDays")]
    pub free_up_space_after_days: u32,
    /// Always free up space when less than this much disk space is free. Zero turns this off.
    #[serde(rename = "FreeUpSpaceBelowFreeBytes")]
    pub free_up_space_below_free_bytes: u64,
}

/// Accept a list, a single string, or an unusable value without breaking the other settings.
fn ignore_patterns<'de, D>(deserializer: D) -> Result<Vec<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match value {
        Some(serde_json::Value::String(pattern)) => vec![pattern],
        Some(serde_json::Value::Array(items)) => items
            .into_iter()
            .filter_map(|item| item.as_str().map(str::to_string))
            .collect(),
        _ => Vec::new(),
    })
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            // Zero means no limit, as in the app.
            max_upload_bytes_per_second: 0,
            max_download_bytes_per_second: 0,
            pause_on_metered_connections: true,
            pause_on_battery_saver: true,
            ignore_patterns: Vec::new(),
            free_up_space: false,
            free_up_space_after_days: 30,
            free_up_space_below_free_bytes: 1024 * 1024 * 1024,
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
        assert!(!settings.free_up_space);
        assert_eq!(settings.free_up_space_after_days, 30);
        assert_eq!(settings.free_up_space_below_free_bytes, 1024 * 1024 * 1024);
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
