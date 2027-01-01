//! What the app shows about syncing: the contents of `status.json`.
//!
//! The file stays on this device. It can name the user's files, so it is removed on sign-out,
//! and it never holds keys, tokens or server replies, nor any ids but those of shared folders.

use std::{
    cell::RefCell,
    collections::HashSet,
    fs, io,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::Result;
use serde::Serialize;

use crate::{
    backup::FolderStatus,
    engine::{LocalFolder, LocalItem, Stamp, Tag},
    ignore::Rules,
    vault::Node,
};

pub const FILE_NAME: &str = "status.json";

#[derive(Serialize)]
pub struct StatusFile<'a> {
    /// `starting`, `syncing`, `up_to_date`, `paused`, `needs_attention`, `deleted_elsewhere`,
    /// `older_copy` or `problem`.
    pub state: &'a str,
    pub message: &'a str,
    /// Paused by the settings, so that resuming has no effect.
    pub waiting: bool,
    /// Where the files of the signed-in account are, once connected.
    pub folder: Option<&'a str>,
    /// Newest first.
    pub activity: Vec<&'a str>,
    /// Files on this device still waiting to be uploaded, also those to be backed up.
    pub files_left: usize,
    /// `None` until backups have started.
    pub backup: Option<BackupStatus<'a>>,
    /// Each with its `id`, `name`, `folder`, `state` and `message`.
    #[cfg(windows)]
    pub shared: &'a [crate::windows::shared::FolderStatus],
}

#[derive(Serialize)]
pub struct BackupStatus<'a> {
    pub folders: &'a [FolderStatus],
    /// Why the last request was refused.
    pub notice: Option<&'a str>,
    /// How many requests were dealt with, so that the app can tell when its own was.
    pub requests: u64,
}

/// Replace the file in one step, so that a reader never sees half of it.
pub fn write(path: &Path, contents: &str) -> io::Result<()> {
    let tmp = path.with_extension("new");
    fs::write(&tmp, contents)?;
    fs::rename(tmp, path)
}

/// A problem in words for the user. The full error, which can quote the server and hold ids,
/// belongs in the log only.
pub fn plain(problem: &str) -> String {
    const STEPS: [&str; 11] = [
        "keep both versions of",
        "check",
        "restore",
        "link",
        "upload",
        "move",
        "add",
        "update",
        "remove",
        "delete",
        "hide",
    ];
    if problem.contains("signed out; open OpsDesk Drive") {
        return "You are signed out. Open OpsDesk Drive and sign in again.".to_string();
    }
    if problem == "Sign in again in OpsDesk Drive" {
        return problem.to_string();
    }
    if problem == "Could not update. Open OpsDesk Drive and try again."
        || problem == "Could not update every file. Open the folder."
    {
        return problem.to_string();
    }
    if problem == crate::freshness::MESSAGE {
        return problem.to_string();
    }
    if let Some(rest) = problem.strip_prefix("could not ") {
        for step in STEPS {
            let target = rest
                .strip_prefix(step)
                .and_then(|rest| rest.strip_prefix(' '))
                // Windows names cannot contain a colon, so the first one ends the path.
                .and_then(|rest| rest.split_once(": "));
            if let Some((path, _)) = target {
                let name = last_part(path);
                return format!("Could not {step} {name}. It will be tried again.");
            }
        }
    }
    if let Some(path) = problem.strip_suffix(" belongs to a different vault and was left alone") {
        let name = last_part(path);
        return format!("{name} belongs to a different account and was left alone.");
    }
    if let Some(rest) = problem.strip_prefix("cannot hide ")
        && let Some((path, _)) = rest.split_once(": it has changes that are not uploaded yet")
    {
        return format!("{} has changes that are not uploaded yet and cannot be hidden.", last_part(path));
    }
    if problem.ends_with("are damaged or from an old version and are not shown") {
        return problem.to_string();
    }
    if problem.contains("error sending request") || problem.contains("timed out") {
        return "Cannot reach the server. Syncing will carry on when it can.".to_string();
    }
    if problem.contains("wrong password") || problem.contains("saved sign-in is damaged") {
        return "Sign out of OpsDesk Drive, then sign in again.".to_string();
    }
    "Something went wrong while syncing. It will be tried again.".to_string()
}

fn last_part(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// A folder that counts the files still to be uploaded while the engine works through them.
pub struct Progress<'a, F, R> {
    folder: &'a F,
    rules: Rules,
    waiting: RefCell<HashSet<PathBuf>>,
    report: R,
}

impl<'a, F: LocalFolder, R: Fn(usize)> Progress<'a, F, R> {
    pub fn new(folder: &'a F, report: R) -> Self {
        Self::with_rules(folder, Rules::default(), report)
    }

    pub fn with_rules(folder: &'a F, rules: Rules, report: R) -> Self {
        Self {
            folder,
            rules,
            waiting: RefCell::default(),
            report,
        }
    }

    fn change(&self, change: impl FnOnce(&mut HashSet<PathBuf>)) {
        let mut waiting = self.waiting.borrow_mut();
        change(&mut waiting);
        let left = waiting.len();
        drop(waiting);
        (self.report)(left);
    }
}

impl<F: LocalFolder, R: Fn(usize)> LocalFolder for Progress<'_, F, R> {
    fn scan(&self) -> Result<Vec<LocalItem>> {
        let items = self.folder.scan()?;
        self.change(|waiting| {
            *waiting = items
                .iter()
                .filter(|item| !item.is_dir && (item.tag.is_none() || item.edited))
                .filter(|item| {
                    !self
                        .rules
                        .should_skip(&item.path, item.is_dir, item.tag.is_some())
                })
                .map(|item| item.path.clone())
                .collect();
        });
        Ok(items)
    }

    fn stamp(&self, path: &Path) -> Result<Stamp> {
        self.folder.stamp(path)
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Read>> {
        self.folder.open(path)
    }

    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        self.folder.create(path, node, tag)
    }

    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        self.folder.replace(path, node, tag)
    }

    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()> {
        self.folder.mark_synced(path, tag, stamp)?;
        self.change(|waiting| {
            waiting.remove(path);
        });
        Ok(())
    }

    fn mark_edited(&self, path: &Path) -> Result<()> {
        self.folder.mark_edited(path)
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        self.folder.rename(from, to)?;
        self.change(|waiting| {
            let moving: Vec<(PathBuf, PathBuf)> = waiting
                .iter()
                .filter_map(|path| {
                    path.strip_prefix(from)
                        .ok()
                        .map(|rest| (path.clone(), to.join(rest)))
                })
                .collect();
            for (old, new) in moving {
                waiting.remove(&old);
                waiting.insert(new);
            }
        });
        Ok(())
    }

    fn remove(&self, path: &Path, tag: &Tag) -> Result<()> {
        self.folder.remove(path, tag)?;
        self.change(|waiting| {
            waiting.retain(|waiting| {
                waiting != path && !waiting.starts_with(path)
            });
        });
        Ok(())
    }

    fn recycle(&self, path: &Path, tag: &Tag) -> Result<()> {
        self.folder.recycle(path, tag)?;
        self.change(|waiting| waiting.retain(|waiting| !waiting.starts_with(path)));
        Ok(())
    }

    fn is_here(&self, path: &Path) -> bool {
        self.folder.is_here(path)
    }

    fn deleted_contents(&self, id: uuid::Uuid) -> Option<u64> {
        self.folder.deleted_contents(id)
    }

    fn never_shows(&self, folder: &Node) -> bool {
        self.folder.never_shows(folder)
    }

    fn removed_by_user(&self, id: uuid::Uuid) -> bool {
        self.folder.removed_by_user(id)
    }

    fn lost_tag(&self, path: &Path) -> Option<Tag> {
        self.folder.lost_tag(path)
    }

    fn saved_at(&self, path: &Path) -> Option<i64> {
        self.folder.saved_at(path)
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use uuid::Uuid;

    use super::*;

    #[test]
    fn problems_name_the_file_and_nothing_else() {
        let raw = r#"could not upload Docs/plan.txt: the server answered 500: {"id":"1b4e"}"#;
        assert_eq!(plain(raw), "Could not upload plan.txt. It will be tried again.");
        assert_eq!(
            plain("Cannot sync: error sending request for url (https://x/nodes)"),
            "Cannot reach the server. Syncing will carry on when it can."
        );
        assert_eq!(
            plain("Cannot sync: signed out; open OpsDesk Drive to sign in again"),
            "You are signed out. Open OpsDesk Drive and sign in again."
        );
        assert_eq!(
            plain("Could not update. Open OpsDesk Drive and try again."),
            "Could not update. Open OpsDesk Drive and try again."
        );
        assert_eq!(
            plain("Could not update every file. Open the folder."),
            "Could not update every file. Open the folder."
        );
        assert_eq!(plain(crate::freshness::MESSAGE), crate::freshness::MESSAGE);
        assert_eq!(
            plain("cannot hide Photos/2026: it has changes that are not uploaded yet"),
            "2026 has changes that are not uploaded yet and cannot be hidden."
        );
        assert!(!plain("the server answered 502: secret-detail").contains("secret-detail"));
    }

    #[test]
    fn writing_replaces_the_old_file() {
        let dir = tempfile_dir();
        let path = dir.join(FILE_NAME);
        write(&path, "one").unwrap();
        write(&path, "two").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), "two");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(dir).unwrap();
    }

    fn tempfile_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("status-{}", Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        dir
    }

    /// Two new files and one that programs leave behind. Nothing else is needed here.
    struct Fake;

    impl LocalFolder for Fake {
        fn scan(&self) -> Result<Vec<LocalItem>> {
            Ok(["a.txt", "b.txt", "desktop.ini"]
                .map(|name| LocalItem {
                    path: name.into(),
                    is_dir: false,
                    tag: None,
                    edited: false,
                })
                .into())
        }
        fn stamp(&self, _: &Path) -> Result<Stamp> {
            unimplemented!()
        }
        fn open(&self, _: &Path) -> Result<Box<dyn Read>> {
            unimplemented!()
        }
        fn create(&self, _: &Path, _: &Node, _: &Tag) -> Result<()> {
            unimplemented!()
        }
        fn replace(&self, _: &Path, _: &Node, _: &Tag) -> Result<()> {
            unimplemented!()
        }
        fn mark_synced(&self, _: &Path, _: &Tag, _: Option<Stamp>) -> Result<()> {
            Ok(())
        }
        fn mark_edited(&self, _: &Path) -> Result<()> {
            Ok(())
        }
        fn rename(&self, _: &Path, _: &Path) -> Result<()> {
            Ok(())
        }
        fn remove(&self, _: &Path, _: &Tag) -> Result<()> {
            Ok(())
        }
        fn is_here(&self, _: &Path) -> bool {
            true
        }
        fn removed_by_user(&self, _: uuid::Uuid) -> bool {
            false
        }

        fn lost_tag(&self, _: &Path) -> Option<Tag> {
            None
        }

        fn saved_at(&self, _: &Path) -> Option<i64> {
            None
        }
    }

    #[test]
    fn files_left_counts_down_as_they_are_stored() {
        let left = Cell::new(0);
        let folder = Progress::new(&Fake, |n| left.set(n));
        folder.scan().unwrap();
        assert_eq!(left.get(), 2);
        let tag = Tag {
            id: Uuid::new_v4(),
            version: 1,
            content_version: 1,
            parent: None,
            name: "a.txt".into(),
        };
        folder.mark_synced(Path::new("a.txt"), &tag, None).unwrap();
        assert_eq!(left.get(), 1);
    }

    #[test]
    fn renames_and_removals_keep_the_waiting_list_current() {
        let left = Cell::new(0);
        let folder = Progress::new(&Fake, |n| left.set(n));
        folder.scan().unwrap();
        assert_eq!(left.get(), 2);

        folder.rename(Path::new("a.txt"), Path::new("moved.txt")).unwrap();
        assert_eq!(left.get(), 2);
        let tag = Tag {
            id: Uuid::new_v4(),
            version: 1,
            content_version: 1,
            parent: None,
            name: "moved.txt".into(),
        };
        folder.remove(Path::new("moved.txt"), &tag).unwrap();
        assert_eq!(left.get(), 1);
        folder.remove(Path::new("b.txt"), &tag).unwrap();
        assert_eq!(left.get(), 0);
    }
}
