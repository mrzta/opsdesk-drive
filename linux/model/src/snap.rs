//! What is different when the app came from the Snap Store. A snap has a home folder of its own, and
//! reaches the person's files, but not the hidden ones, no other program and no name on the desktop's bus.

use std::path::PathBuf;

/// The name in the store.
const NAME: &str = "opsdesk-drive";
/// `snap/snapcraft.yaml` names this file as one that starts the app.
const AT_LOGIN: &str = "opsdesk-drive-sync.desktop";
/// Started with this, the app becomes the program that syncs. Newer desktops take each command of a snap for
/// an app of its own, which gets another key for the sign-in.
pub const SYNC: &str = "--sync";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snap {
    /// Counts up with each upload to the store, also if the version stays.
    pub revision: String,
    /// What came with the app.
    pub program: PathBuf,
    /// The person's home folder, and not the one of the snap.
    pub home: PathBuf,
    /// Stays the same with updates.
    pub common: PathBuf,
    /// Is copied for each update, so nothing is in here but what the system looks for.
    pub own: PathBuf,
}

impl Snap {
    /// `None` if the app was installed in another way. That can be so within another snap, such as the
    /// terminal of an editor, which hands on what it was told about itself.
    pub fn here() -> Option<Self> {
        Self::told(|name| std::env::var(name).ok())
    }

    fn told(set: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let dir = |name: &str| set(name).map(PathBuf::from).filter(|path| path.is_absolute());
        if set("SNAP_NAME")? != NAME {
            return None;
        }
        Some(Self {
            revision: set("SNAP_REVISION")?,
            program: dir("SNAP")?,
            home: dir("SNAP_REAL_HOME")?,
            common: dir("SNAP_USER_COMMON")?,
            own: dir("SNAP_USER_DATA")?,
        })
    }

    fn at_login(&self) -> PathBuf {
        self.own.join(".config/autostart").join(AT_LOGIN)
    }

    /// The program that syncs starts whenever the person logs in, or no longer does.
    pub fn start_at_login(&self, on: bool) -> std::io::Result<()> {
        let file = self.at_login();
        if !on {
            return match std::fs::remove_file(file) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => Err(error),
                _ => Ok(()),
            };
        }
        let text = format!("[Desktop Entry]\nType=Application\nName=OpsDesk Drive\nExec={NAME} {SYNC}\n");
        std::fs::create_dir_all(file.parent().expect("it is in a folder"))?;
        std::fs::write(file, text)
    }

    /// What the desktop calls the app.
    pub fn desktop_entry(&self) -> String {
        format!("{NAME}_{NAME}")
    }

    pub fn icon(&self) -> PathBuf {
        self.program.join("meta/gui/icon.svg")
    }
}

/// Tells one build of the app from another, to notice an update.
pub fn build() -> String {
    match Snap::here() {
        Some(snap) => format!("{} ({})", crate::VERSION, snap.revision),
        None => crate::VERSION.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(unix)]
    fn only_the_own_snap_counts() {
        let set = |name: &str| {
            let of = |name: &str| match name {
                "SNAP_REVISION" => Some("7"),
                "SNAP" => Some("/snap/x/7"),
                "SNAP_REAL_HOME" => Some("/home/a"),
                "SNAP_USER_COMMON" => Some("/home/a/snap/x/common"),
                "SNAP_USER_DATA" => Some("/home/a/snap/x/7"),
                _ => None,
            };
            let name = name.to_string();
            move |asked: &str| if asked == "SNAP_NAME" { Some(name.clone()) } else { of(asked).map(String::from) }
        };
        assert_eq!(Snap::told(|_| None), None);
        assert_eq!(Snap::told(set("code")), None);
        let snap = Snap::told(set("opsdesk-drive")).unwrap();
        assert_eq!((snap.revision.as_str(), snap.home.as_path()), ("7", std::path::Path::new("/home/a")));
    }

    #[test]
    fn it_starts_at_login_until_it_is_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        let of = |name: &str| dir.path().join(name);
        let snap = Snap { revision: "1".into(), program: of("p"), home: of("h"), common: of("c"), own: of("7") };
        snap.start_at_login(false).unwrap();
        snap.start_at_login(true).unwrap();
        snap.start_at_login(true).unwrap();
        let text = std::fs::read_to_string(of("7/.config/autostart/opsdesk-drive-sync.desktop")).unwrap();
        assert!(text.contains("Exec=opsdesk-drive --sync\n"));
        snap.start_at_login(false).unwrap();
        assert!(!snap.at_login().exists());
    }
}
