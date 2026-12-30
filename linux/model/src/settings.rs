//! What the app remembers between starts. Nothing in here is secret: the session is in the keyring.

use std::{fs, io, path::Path};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// With the certificate that the person trusted, if the server made its own.
    pub server: String,
    pub username: String,
    pub sort: Sort,
    pub descending: bool,
    /// How large photos are, from 0 for the largest.
    pub tiles: usize,
    pub width: i32,
    pub height: i32,
    pub maximized: bool,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Sort {
    #[default]
    Name,
    Changed,
    Size,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            server: String::new(),
            username: String::new(),
            sort: Sort::Name,
            descending: false,
            tiles: 1,
            width: 1000,
            height: 680,
            maximized: false,
        }
    }
}

impl Settings {
    /// Starts over if they are missing or damaged, as losing them costs little.
    pub fn load(path: &Path) -> Self {
        let read = fs::read(path).ok();
        read.and_then(|text| serde_json::from_slice(&text).ok()).unwrap_or_default()
    }

    /// In one step, so that being stopped halfway leaves the old ones.
    pub fn store(&self, path: &Path) -> io::Result<()> {
        if let Some(folder) = path.parent() {
            fs::create_dir_all(folder)?;
        }
        let next = path.with_extension("tmp");
        fs::write(&next, serde_json::to_vec_pretty(self)?)?;
        fs::rename(next, path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_come_back_and_damaged_ones_start_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("new/settings.json");
        assert_eq!(Settings::load(&path), Settings::default());

        let changed = Settings { server: "https://a.example".into(), sort: Sort::Size, ..Settings::default() };
        changed.store(&path).unwrap();
        assert_eq!(Settings::load(&path), changed);

        // From an older version, which knew less.
        fs::write(&path, r#"{"username":"anna"}"#).unwrap();
        assert_eq!(Settings::load(&path).username, "anna");
        assert_eq!(Settings::load(&path).width, 1000);

        fs::write(&path, "{").unwrap();
        assert_eq!(Settings::load(&path), Settings::default());
    }
}
