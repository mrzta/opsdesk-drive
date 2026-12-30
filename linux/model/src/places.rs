//! Where the app keeps things on this computer.

use std::path::PathBuf;

#[cfg(unix)]
use crate::snap::Snap;

/// The app's own folders, below the ones that the desktop gives each person.
#[derive(Debug, Clone)]
pub struct Places {
    pub config: PathBuf,
    pub data: PathBuf,
    pub cache: PathBuf,
    /// For the time that the person is logged in, and open to nobody else.
    pub runtime: PathBuf,
    /// Where the person keeps their files.
    pub home: PathBuf,
}

impl Places {
    /// Where the desktop wants them, such as `~/.config/opsdesk-drive`. `None` without a home.
    #[cfg(unix)]
    pub fn of_this_person() -> Option<Self> {
        const NAME: &str = "opsdesk-drive";
        let set = |name: &str| std::env::var_os(name).map(PathBuf::from).filter(|path| path.is_absolute());
        let runtime = set("XDG_RUNTIME_DIR").map(|path| path.join(NAME));
        if let Some(snap) = Snap::here() {
            let of = |usual: &str| snap.common.join(usual).join(NAME);
            let data = of(".local/share");
            return Some(Self {
                config: of(".config"),
                cache: of(".cache"),
                runtime: runtime.unwrap_or_else(|| data.join("run")),
                data,
                home: snap.home,
            });
        }
        let home = set("HOME")?;
        let dir = |name: &str, usual: &str| set(name).unwrap_or_else(|| home.join(usual)).join(NAME);
        let data = dir("XDG_DATA_HOME", ".local/share");
        Some(Self {
            config: dir("XDG_CONFIG_HOME", ".config"),
            cache: dir("XDG_CACHE_HOME", ".cache"),
            runtime: runtime.unwrap_or_else(|| data.join("run")),
            data,
            home,
        })
    }

    /// Remembers, sealed, how new the server has been, to notice when it shows an older copy. It stays
    /// after signing out, as a server could bring that about.
    pub fn history(&self) -> PathBuf {
        self.data.join("history")
    }

    pub fn settings(&self) -> PathBuf {
        self.config.join("settings.json")
    }

    /// What the person chose about the folder that syncs by itself.
    pub fn sync_choices(&self) -> PathBuf {
        self.config.join("sync.json")
    }

    /// Where the program that syncs it listens.
    pub fn sync_socket(&self) -> PathBuf {
        self.runtime.join("sync")
    }

    /// Small pictures of photos, sealed as they are on the server.
    pub fn previews(&self) -> PathBuf {
        self.cache.join("previews")
    }

    /// Readable copies of files that were opened in other apps.
    pub fn opened(&self) -> PathBuf {
        self.cache.join("open")
    }
}
