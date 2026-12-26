use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{bail, ensure, Context, Result};
use drive_sync::{
    engine::{LocalFolder, LocalItem, Report, Stamp, Tag},
    vault::{Node, Vault},
};
use uuid::Uuid;

#[derive(Clone)]
pub struct Entry {
    pub is_dir: bool,
    pub tag: Option<Tag>,
    pub edited: bool,
    /// `None` while the contents are only in the vault.
    pub data: Option<Vec<u8>>,
    pub size: u64,
    pub modified: u64,
}

/// Stands in for a folder managed by Windows: files download when opened, and editing one clears
/// its synced state.
pub struct Device {
    pub vault: Arc<Vault>,
    pub items: RefCell<BTreeMap<PathBuf, Entry>>,
    clock: Cell<u64>,
    pub deleted: RefCell<HashSet<Uuid>>,
    /// Edit this file the first time it is opened, as if the user saved during the upload.
    pub edit_on_open: RefCell<Option<PathBuf>>,
    /// Delete this file just before it is tagged, as if the user did so right after the upload.
    pub delete_on_mark: RefCell<Option<PathBuf>>,
}

impl Device {
    pub fn new(vault: &Arc<Vault>) -> Self {
        Self {
            vault: vault.clone(),
            items: RefCell::default(),
            clock: Cell::new(0),
            deleted: RefCell::default(),
            edit_on_open: RefCell::default(),
            delete_on_mark: RefCell::default(),
        }
    }

    pub fn sync(&self) -> Report {
        let engine = drive_sync::engine::Engine {
            vault: &self.vault,
            folder: self,
        };
        engine.sync(&mut self.deleted.borrow_mut()).unwrap()
    }

    /// Sync until settled, expecting no problems and no endless work.
    pub fn settle(&self) {
        for _ in 0..4 {
            let report = self.sync();
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            if !report.again && report.activity.is_empty() {
                return;
            }
        }
        panic!("still not settled");
    }

    fn tick(&self) -> u64 {
        self.clock.set(self.clock.get() + 1);
        self.clock.get()
    }

    pub fn write(&self, path: &str, data: &[u8]) {
        let modified = self.tick();
        let mut items = self.items.borrow_mut();
        let tag = items.get(Path::new(path)).and_then(|e| e.tag.clone());
        let entry = Entry {
            is_dir: false,
            edited: tag.is_some(),
            tag,
            data: Some(data.to_vec()),
            size: data.len() as u64,
            modified,
        };
        items.insert(path.into(), entry);
    }

    pub fn mkdir(&self, path: &str) {
        let entry = Entry {
            is_dir: true,
            tag: None,
            edited: false,
            data: None,
            size: 0,
            modified: 0,
        };
        self.items.borrow_mut().insert(path.into(), entry);
    }

    pub fn delete(&self, path: &str) {
        self.items.borrow_mut().retain(|p, entry| {
            let hit = p.starts_with(path);
            if hit
                && let Some(tag) = &entry.tag
            {
                self.deleted.borrow_mut().insert(tag.id);
            }
            !hit
        });
    }

    pub fn mv(&self, from: &str, to: &str) {
        self.rename(Path::new(from), Path::new(to)).unwrap();
    }

    pub fn read(&self, path: &str) -> Vec<u8> {
        self.try_read(path).unwrap()
    }

    /// `None` if it is not downloaded and has changed in the vault since the last sync.
    pub fn try_read(&self, path: &str) -> Option<Vec<u8>> {
        let mut out = Vec::new();
        let mut reader = LocalFolder::open(self, Path::new(path)).ok()?;
        reader.read_to_end(&mut out).unwrap();
        Some(out)
    }

    pub fn paths(&self) -> Vec<String> {
        let items = self.items.borrow();
        items.keys().map(|p| p.display().to_string()).collect()
    }

    #[allow(dead_code, reason = "each test file uses only part of this module")]
    pub fn is_downloaded(&self, path: &str) -> bool {
        self.items.borrow()[Path::new(path)].data.is_some()
    }
}

impl LocalFolder for Device {
    fn scan(&self) -> Result<Vec<LocalItem>> {
        let items = self.items.borrow();
        Ok(items
            .iter()
            .map(|(path, e)| LocalItem {
                path: path.clone(),
                is_dir: e.is_dir,
                tag: e.tag.clone(),
                edited: e.edited,
            })
            .collect())
    }

    fn stamp(&self, path: &Path) -> Result<Stamp> {
        let items = self.items.borrow();
        let entry = items.get(path).ok_or(std::io::ErrorKind::NotFound);
        let entry = entry.map_err(std::io::Error::from)?;
        Ok(Stamp {
            size: entry.size,
            modified: entry.modified,
        })
    }

    fn open(&self, path: &Path) -> Result<Box<dyn Read>> {
        let entry = self.items.borrow().get(path).cloned().context("missing")?;
        let data = match entry.data {
            Some(data) => data,
            None => {
                let tag = entry.tag.context("no contents")?;
                let node = self.vault.node(tag.id)?;
                ensure!(node.content_version() == tag.content_version, "stale");
                let mut data = Vec::new();
                self.vault.read(&node, 0..entry.size, |offset, piece| {
                    assert_eq!(offset, data.len() as u64);
                    data.extend_from_slice(piece);
                    Ok(())
                })?;
                self.items.borrow_mut().get_mut(path).unwrap().data = Some(data.clone());
                data
            }
        };
        if self
            .edit_on_open
            .borrow_mut()
            .take_if(|p| p == path)
            .is_some()
        {
            self.write(path.to_str().unwrap(), b"saved again");
        }
        Ok(Box::new(Cursor::new(data)))
    }

    fn create(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        let entry = Entry {
            is_dir: node.is_dir(),
            tag: Some(tag.clone()),
            edited: false,
            data: None,
            size: node.size(),
            modified: 0,
        };
        let previous = self.items.borrow_mut().insert(path.into(), entry);
        ensure!(previous.is_none(), "would overwrite {}", path.display());
        Ok(())
    }

    fn replace(&self, path: &Path, node: &Node, tag: &Tag) -> Result<()> {
        let mut items = self.items.borrow_mut();
        let entry = items.get_mut(path).context("missing")?;
        ensure!(!entry.edited, "would discard edits");
        entry.tag = Some(tag.clone());
        entry.data = None;
        entry.size = node.size();
        Ok(())
    }

    fn mark_synced(&self, path: &Path, tag: &Tag, stamp: Option<Stamp>) -> Result<()> {
        if self.delete_on_mark.borrow().as_deref() == Some(path) {
            self.delete_on_mark.take();
            self.delete(&path.to_string_lossy());
        }
        let now = self.stamp(path)?;
        let mut items = self.items.borrow_mut();
        let entry = items.get_mut(path).context("missing")?;
        entry.tag = Some(tag.clone());
        entry.edited =
            stamp.is_some_and(|stamp| stamp != now) || (stamp.is_none() && entry.edited);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        let mut items = self.items.borrow_mut();
        ensure!(!items.contains_key(to), "{} exists", to.display());
        let moved: Vec<PathBuf> = items
            .keys()
            .filter(|p| p.starts_with(from))
            .cloned()
            .collect();
        ensure!(!moved.is_empty(), "missing");
        for old in moved {
            let entry = items.remove(&old).unwrap();
            let rest = old.strip_prefix(from).unwrap();
            let new = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
            ensure!(!items.contains_key(&new), "{} exists", new.display());
            items.insert(new, entry);
        }
        Ok(())
    }

    fn remove(&self, path: &Path, _: &Tag) -> Result<()> {
        let mut items = self.items.borrow_mut();
        if items.keys().any(|p| p != path && p.starts_with(path)) {
            bail!("not empty");
        }
        items.remove(path).context("missing")?;
        Ok(())
    }
}
