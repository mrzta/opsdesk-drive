//! Two devices syncing through a real server. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync -- --ignored`
#![cfg(not(windows))]

use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, HashSet},
    io::{Cursor, Read},
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{bail, ensure, Context, Result};
use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::{
    engine::{Engine, LocalFolder, LocalItem, Report, Stamp, Tag},
    vault::{Node, Vault},
};
use sqlx::PgPool;
use uuid::Uuid;

const MIB: usize = 1024 * 1024;

#[derive(Clone)]
struct Entry {
    is_dir: bool,
    tag: Option<Tag>,
    edited: bool,
    /// `None` while the contents are only in the vault.
    data: Option<Vec<u8>>,
    size: u64,
    modified: u64,
}

/// Stands in for a folder managed by Windows: files download when opened, and editing one clears
/// its synced state.
struct Device {
    vault: Arc<Vault>,
    items: RefCell<BTreeMap<PathBuf, Entry>>,
    clock: Cell<u64>,
    deleted: RefCell<HashSet<Uuid>>,
    /// Edit this file the first time it is opened, as if the user saved during the upload.
    edit_on_open: RefCell<Option<PathBuf>>,
}

impl Device {
    fn new(vault: &Arc<Vault>) -> Self {
        Self {
            vault: vault.clone(),
            items: RefCell::default(),
            clock: Cell::new(0),
            deleted: RefCell::default(),
            edit_on_open: RefCell::default(),
        }
    }

    fn sync(&self) -> Report {
        let engine = Engine {
            vault: &self.vault,
            folder: self,
        };
        engine.sync(&mut self.deleted.borrow_mut()).unwrap()
    }

    /// Sync until settled, expecting no problems and no endless work.
    fn settle(&self) {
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

    fn write(&self, path: &str, data: &[u8]) {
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

    fn mkdir(&self, path: &str) {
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

    /// The user deletes an item, as Windows would report it.
    fn delete(&self, path: &str) {
        self.items.borrow_mut().retain(|p, entry| {
            let hit = p.starts_with(path);
            if hit && let Some(tag) = &entry.tag {
                self.deleted.borrow_mut().insert(tag.id);
            }
            !hit
        });
    }

    fn mv(&self, from: &str, to: &str) {
        self.rename(Path::new(from), Path::new(to)).unwrap();
    }

    fn read(&self, path: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let mut reader = LocalFolder::open(self, Path::new(path)).unwrap();
        reader.read_to_end(&mut out).unwrap();
        out
    }

    fn paths(&self) -> Vec<String> {
        let items = self.items.borrow();
        items.keys().map(|p| p.display().to_string()).collect()
    }

    fn is_downloaded(&self, path: &str) -> bool {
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
        let entry = items.get(path).context("missing")?;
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
        if self.edit_on_open.borrow_mut().take_if(|p| p == path).is_some() {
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
        let now = self.stamp(path)?;
        let mut items = self.items.borrow_mut();
        let entry = items.get_mut(path).context("missing")?;
        entry.tag = Some(tag.clone());
        entry.edited = stamp.is_some_and(|stamp| stamp != now) || (stamp.is_none() && entry.edited);
        Ok(())
    }

    fn rename(&self, from: &Path, to: &Path) -> Result<()> {
        let mut items = self.items.borrow_mut();
        ensure!(!items.contains_key(to), "{} exists", to.display());
        let moved: Vec<PathBuf> = items.keys().filter(|p| p.starts_with(from)).cloned().collect();
        ensure!(!moved.is_empty(), "missing");
        for old in moved {
            let entry = items.remove(&old).unwrap();
            let rest = old.strip_prefix(from).unwrap();
            let new = if rest.as_os_str().is_empty() {
                to.to_path_buf()
            } else {
                to.join(rest)
            };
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

struct Setup {
    url: String,
    vault: Arc<Vault>,
    app: Arc<DriveClient>,
    a: Device,
    b: Device,
    _data: tempfile::TempDir,
}

/// Run `test` against a fresh vault, with a server on a real port.
async fn with_server(pool: PgPool, test: impl FnOnce(Setup) + Send + 'static) {
    let data = tempfile::tempdir().unwrap();
    let router = build_router(AppState {
        pool,
        blobs: BlobStore::new(data.path(), 2 * MIB as u64),
        api_token: "token".to_string(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    tokio::task::spawn_blocking(move || {
        let app = DriveClient::new(url.clone(), Some("token".into()), "pw".into()).unwrap();
        app.init_keystore(false).unwrap();
        let vault = Arc::new(Vault::unlock(&url, "token", "pw").unwrap());
        test(Setup {
            a: Device::new(&vault),
            b: Device::new(&vault),
            url,
            vault,
            app,
            _data: data,
        });
    })
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everyday_use(pool: PgPool) {
    with_server(pool, |Setup { url, app, a, b, _data, .. }| {
        assert!(Vault::unlock(&url, "token", "wrong").is_err());
        assert!(Vault::unlock(&url, "wrong", "pw").is_err());

        // Files and folders appear on the other device without being downloaded.
        let big: Vec<u8> = (0..2 * MIB + 12345).map(|i| (i % 251) as u8).collect();
        a.mkdir("Photos");
        a.mkdir("Photos/2026");
        a.write("Photos/2026/big.jpg", &big);
        a.write("empty.txt", b"");
        a.write("~$lock.docx", b"x");
        a.settle();
        b.settle();
        let expected = ["Photos", "Photos/2026", "Photos/2026/big.jpg", "empty.txt"];
        assert_eq!(b.paths(), expected);
        assert!(!b.is_downloaded("Photos/2026/big.jpg"));
        assert_eq!(b.read("Photos/2026/big.jpg"), big);

        // Renames and moves carry over, with contents intact, also for files not downloaded yet.
        a.mv("Photos/2026/big.jpg", "Photos/sun.jpg");
        a.mv("Photos", "Pictures");
        a.settle();
        b.settle();
        let expected = ["Pictures", "Pictures/2026", "Pictures/sun.jpg", "empty.txt"];
        assert_eq!(b.paths(), expected);
        let fresh = Device::new(&a.vault);
        fresh.settle();
        assert_eq!(fresh.read("Pictures/sun.jpg"), big);

        // The app can still download a renamed file.
        let node = app.list_nodes().unwrap().into_iter();
        let node = node.filter(|n| n.name == "sun.jpg").collect::<Vec<_>>();
        let out = _data.path().join("sun.jpg");
        let dest = out.to_str().unwrap().to_string();
        app.download_file(node[0].node_id.clone(), dest).unwrap();
        assert_eq!(std::fs::read(out).unwrap(), big);

        // Edits carry over, replacing what was downloaded, also right after a rename.
        b.write("Pictures/sun.jpg", b"edited on b");
        b.mv("Pictures/sun.jpg", "Pictures/moon.jpg");
        b.settle();
        a.settle();
        assert_eq!(a.read("Pictures/moon.jpg"), b"edited on b");
        assert!(!a.paths().contains(&"Pictures/sun.jpg".to_string()));

        // Deleting a folder deletes what is in it, but not what was moved out first.
        a.mv("Pictures/moon.jpg", "moon.jpg");
        a.delete("Pictures");
        a.settle();
        b.settle();
        assert_eq!(b.paths(), ["empty.txt", "moon.jpg"]);
        assert_eq!(a.paths(), ["empty.txt", "moon.jpg", "~$lock.docx"]);
        assert_eq!(b.read("moon.jpg"), b"edited on b");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nothing_is_lost_when_devices_disagree(pool: PgPool) {
    with_server(pool, |Setup { vault, a, b, _data, .. }| {
        a.write("note.txt", b"one");
        a.write("other.txt", b"other");
        a.settle();
        b.settle();

        // Edited in two places: both versions end up on both devices.
        a.write("note.txt", b"from a");
        b.write("note.txt", b"from b");
        a.settle();
        b.settle();
        a.settle();
        for device in [&a, &b] {
            assert_eq!(device.read("note.txt"), b"from a");
            assert_eq!(device.read("note (conflicting copy).txt"), b"from b");
        }

        // Renamed in one place and edited in the other: one file with both changes.
        a.mv("other.txt", "renamed.txt");
        b.write("other.txt", b"edited");
        a.settle();
        b.settle();
        a.settle();
        assert_eq!(a.read("renamed.txt"), b"edited");
        assert_eq!(a.paths(), b.paths());

        // Deleted in one place and edited in the other: the edit survives.
        a.delete("renamed.txt");
        b.write("renamed.txt", b"still needed");
        a.settle();
        b.settle();
        a.settle();
        assert_eq!(a.read("renamed.txt"), b"still needed");

        // The same inside a folder: the folder survives too, without the rest of its contents.
        a.mkdir("Work");
        a.write("Work/keep.txt", b"1");
        a.write("Work/drop.txt", b"2");
        a.settle();
        b.settle();
        a.delete("Work");
        b.write("Work/keep.txt", b"edited");
        b.write("Work/new.txt", b"new");
        a.settle();
        b.settle();
        a.settle();
        assert_eq!(a.paths(), b.paths());
        assert_eq!(a.read("Work/keep.txt"), b"edited");
        assert_eq!(a.read("Work/new.txt"), b"new");
        assert!(!a.paths().contains(&"Work/drop.txt".to_string()));

        // A folder deleted without its contents, as other clients can do, hides nothing.
        let (nodes, _) = vault.list().unwrap();
        let work = nodes.values().find(|n| n.name == "Work").unwrap();
        vault.delete(work.id).unwrap();
        a.settle();
        b.settle();
        assert_eq!(a.read("keep.txt"), b"edited");
        assert_eq!(a.paths(), b.paths());
        assert!(!a.paths().contains(&"Work".to_string()));
        a.delete("keep.txt");
        a.delete("new.txt");
        a.settle();
        b.settle();

        // Missing without the user deleting it is not a deletion: it comes back.
        a.items.borrow_mut().clear();
        a.settle();
        assert_eq!(a.paths(), b.paths());
        assert_eq!(vault.list().unwrap().0.len(), 3);

        // Saved again while uploading: only the final contents are stored.
        a.write("draft.txt", b"half written");
        *a.edit_on_open.borrow_mut() = Some("draft.txt".into());
        assert!(a.sync().again);
        assert_eq!(vault.list().unwrap().0.len(), 3);
        a.settle();
        b.settle();
        assert_eq!(b.read("draft.txt"), b"saved again");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn awkward_names_and_reinstalls(pool: PgPool) {
    with_server(pool, |Setup { url, vault, a, b, _data, .. }| {
        // Names that Windows cannot hold, that clash, or that point outside the folder.
        for name in ["a:b.txt", "same.txt", "same.txt", "../escape.txt", "CON"] {
            let id = Uuid::new_v4();
            let put = vault.put_file(id, None, 1, name, name.as_bytes(), || true);
            put.unwrap();
        }
        a.settle();
        let expected = [".._escape.txt", "_CON", "a_b.txt", "same (2).txt", "same.txt"];
        assert_eq!(a.paths(), expected);
        assert_eq!(a.read("a_b.txt"), b"a:b.txt");

        // Editing such a file keeps its stored name.
        a.write("a_b.txt", b"new");
        a.settle();
        let (nodes, _) = vault.list().unwrap();
        assert_eq!(nodes.len(), 5);
        assert!(nodes.values().any(|n| n.name == "a:b.txt" && n.size() == 3));

        // A folder that lost its sync state is linked up again instead of stored twice.
        a.mkdir("Docs");
        a.write("Docs/x.txt", b"x");
        a.settle();
        b.mkdir("Docs");
        b.write("Docs/x.txt", b"x");
        b.write("same.txt", b"different");
        b.settle();
        a.settle();
        assert_eq!(vault.list().unwrap().0.len(), 8);
        assert_eq!(a.paths().len(), 8);

        // Another vault's items are neither uploaded nor removed.
        let other = Vault::unlock(&url, "token", "pw").unwrap();
        assert_eq!(other.fingerprint(), vault.fingerprint());
        let stray = Uuid::new_v4();
        {
            let mut items = a.items.borrow_mut();
            let entry = items.get_mut(Path::new("_CON")).unwrap();
            entry.tag.as_mut().unwrap().id = stray;
        }
        let report = a.sync();
        assert!(report.problems[0].contains("different vault"), "{report:?}");
        assert!(a.paths().contains(&"_CON".to_string()));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn works_with_an_account(pool: PgPool) {
    with_server(pool, |Setup { url, .. }| {
        // The server allows an account on an empty vault, replacing its unused key.
        let (mail, pw) = ("me@example.com", "long enough");
        let made = drive_ffi::register_account(url.clone(), mail.into(), pw.into()).unwrap();
        let first = Vault::from_session(&url, &made.session_token, &made.kek_b64).unwrap();
        let device = Device::new(&Arc::new(first));
        device.write("hello.txt", b"hello");
        device.settle();

        let again = drive_ffi::sign_in_account(url.clone(), mail.into(), pw.into()).unwrap();
        let second = Vault::from_session(&url, &again.session_token, &again.kek_b64).unwrap();
        let other = Device::new(&Arc::new(second));
        other.settle();
        assert_eq!(other.read("hello.txt"), b"hello");
        assert!(Vault::from_session(&url, "opsd_wrong", &again.kek_b64).is_err());
    })
    .await;
}
