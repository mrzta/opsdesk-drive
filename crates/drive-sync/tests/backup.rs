//! Backing up real folders to a real server. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync --test backup -- --ignored`
#![cfg(not(windows))]

mod common;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    fs, io,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use axum::{
    body::{to_bytes, Body},
    extract::Request,
    middleware::{self, Next},
    response::IntoResponse,
};
use drive_core::decode_b64;
use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::{
    backup::{status, Backup, Disk, Entry, EntryKind, Files, FolderStatus, Kind, Progress, Settings, State},
    engine::Stamp,
    vault::{Node, Vault},
};
use sqlx::PgPool;
use tempfile::TempDir;

use common::Device;

const MIB: usize = 1024 * 1024;

type Seen = Arc<Mutex<Vec<String>>>;

struct Setup {
    vault: Arc<Vault>,
    app: Arc<DriveClient>,
    /// Every request: method, address and headers, then the body and what it holds in base64.
    seen: Seen,
    data: PathBuf,
    /// Answer this many requests to store a folder with an error.
    refuse: Arc<AtomicUsize>,
}

/// Run `test` against a fresh vault, with a server on a real port that notes what it is sent.
async fn with_server(pool: PgPool, test: impl FnOnce(Setup) + Send + 'static) {
    let data = tempfile::tempdir().unwrap();
    let seen = Seen::default();
    let noted = seen.clone();
    let refuse = Arc::new(AtomicUsize::new(0));
    let refused = refuse.clone();
    let router = build_router(AppState {
        pool: pool.into(),
        blobs: BlobStore::new(data.path(), 2 * MIB as u64),
        api_token: "token".to_string(),
    })
    .layer(middleware::from_fn(move |req: Request, next: Next| {
        let (noted, refused) = (noted.clone(), refused.clone());
        async move {
            let (parts, body) = req.into_parts();
            let body = to_bytes(body, 4 * MIB).await.unwrap();
            let mut text = format!("{} {}\n{:?}\n", parts.method, parts.uri, parts.headers);
            text += &String::from_utf8_lossy(&body);
            if let Ok(json) = serde_json::from_slice::<serde_json::Value>(&body)
                && let Some(meta) = json["encrypted_meta_b64"].as_str()
            {
                text += &String::from_utf8_lossy(&decode_b64(meta).unwrap());
            }
            let folder = text.contains("\"is_dir\":true");
            noted.lock().unwrap().push(text);
            let less = |n: usize| n.checked_sub(1);
            if folder && refused.try_update(Ordering::SeqCst, Ordering::SeqCst, less).is_ok() {
                return axum::http::StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            next.run(Request::from_parts(parts, Body::from(body))).await
        }
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    let path = data.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let app = DriveClient::new(url.clone(), Some("token".into()), "pw".into()).unwrap();
        app.init_keystore(false).unwrap();
        let vault = Arc::new(Vault::unlock(&url, "token", "pw").unwrap());
        test(Setup { vault, app, seen, data: path, refuse });
    })
    .await
    .unwrap();
}

/// The real disk, with troubles that are hard to cause for real.
#[derive(Default)]
struct TestDisk {
    unreadable: Mutex<HashSet<PathBuf>>,
    online_only: Mutex<HashSet<PathBuf>>,
    /// Finds files whatever the case of their name, as Windows does.
    ignore_case: AtomicBool,
    /// Written to while it is being read.
    busy: Mutex<Option<PathBuf>>,
    opened: AtomicUsize,
    read: Arc<AtomicU64>,
}

fn stamp_of(path: &Path) -> io::Result<Stamp> {
    let info = fs::metadata(path)?;
    let modified = info.modified()?.duration_since(UNIX_EPOCH).unwrap();
    Ok(Stamp {
        size: info.len(),
        writes: 0,
        modified: modified.as_nanos() as u64,
    })
}

struct Counted(fs::File, Arc<AtomicU64>);

impl Read for Counted {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read(buf)?;
        self.1.fetch_add(n as u64, Ordering::SeqCst);
        Ok(n)
    }
}

impl Disk for TestDisk {
    fn list(&self, dir: &Path) -> io::Result<Vec<Entry>> {
        if self.unreadable.lock().unwrap().contains(dir) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        let entries = fs::read_dir(dir)?.map(|entry| {
            let entry = entry?;
            let kind = entry.file_type()?;
            Ok(Entry {
                name: entry.file_name(),
                kind: if kind.is_dir() {
                    EntryKind::Folder
                } else if self.online_only.lock().unwrap().contains(&entry.path()) {
                    EntryKind::OnlineOnly(stamp_of(&entry.path())?)
                } else if kind.is_file() {
                    EntryKind::File(stamp_of(&entry.path())?)
                } else {
                    EntryKind::Other
                },
            })
        });
        entries.collect()
    }

    fn stamp(&self, path: &Path) -> io::Result<Stamp> {
        if self.ignore_case.load(Ordering::SeqCst) && !path.exists() {
            let wanted = path.file_name().unwrap().to_ascii_lowercase();
            for entry in fs::read_dir(path.parent().unwrap())? {
                let entry = entry?;
                if entry.file_name().to_ascii_lowercase() == wanted {
                    return stamp_of(&entry.path());
                }
            }
        }
        stamp_of(path)
    }

    fn open(&self, path: &Path) -> io::Result<Box<dyn Read>> {
        assert!(!self.online_only.lock().unwrap().contains(path), "this would download it");
        self.opened.fetch_add(1, Ordering::SeqCst);
        let file = fs::File::open(path)?;
        if self.busy.lock().unwrap().take_if(|busy| busy == path).is_some() {
            fs::write(path, "written during the upload").unwrap();
        }
        Ok(Box::new(Counted(file, self.read.clone())))
    }
}

/// One PC with a `Docs` and a `Pics` folder. `clock` gives every write its own time.
struct Pc {
    home: TempDir,
    state: TempDir,
    name: &'static str,
    vault: Arc<Vault>,
    settings: RefCell<Settings>,
    disk: TestDisk,
    stop: AtomicBool,
    /// Stop once this much was read.
    stop_after: AtomicU64,
    /// Stop as soon as looking through the folders has begun.
    stop_on_list: AtomicBool,
    clock: AtomicU64,
    did: RefCell<Vec<String>>,
    trouble: RefCell<Vec<String>>,
}

impl Pc {
    fn new(vault: &Arc<Vault>, name: &'static str) -> Self {
        let home = tempfile::tempdir().unwrap();
        fs::create_dir(home.path().join("Docs")).unwrap();
        fs::create_dir(home.path().join("Pics")).unwrap();
        Self {
            home,
            state: tempfile::tempdir().unwrap(),
            name,
            vault: vault.clone(),
            settings: RefCell::default(),
            disk: TestDisk::default(),
            stop: AtomicBool::new(false),
            stop_after: AtomicU64::new(u64::MAX),
            stop_on_list: AtomicBool::new(false),
            clock: AtomicU64::new(1_700_000_000),
            did: RefCell::default(),
            trouble: RefCell::default(),
        }
    }

    fn files(&self) -> Files {
        Files::new(self.state.path(), "vault")
    }

    fn at(&self, path: &str) -> PathBuf {
        self.home.path().join(path)
    }

    fn write(&self, path: &str, data: impl AsRef<[u8]>) {
        let full = self.at(path);
        fs::create_dir_all(full.parent().unwrap()).unwrap();
        fs::write(&full, data).unwrap();
        let time = Duration::from_secs(self.clock.fetch_add(1, Ordering::SeqCst));
        let file = fs::File::options().write(true).open(full).unwrap();
        file.set_modified(SystemTime::UNIX_EPOCH + time).unwrap();
    }

    fn mv(&self, from: &str, to: &str) {
        fs::rename(self.at(from), self.at(to)).unwrap();
    }

    fn rm(&self, path: &str) {
        let full = self.at(path);
        if full.is_dir() {
            fs::remove_dir_all(full).unwrap();
        } else {
            fs::remove_file(full).unwrap();
        }
    }

    fn on(&self, path: &str) {
        self.settings.borrow_mut().turn_on(&self.at(path), &[], &[]).unwrap();
    }

    /// One run. The settings and the record come from disk, as after a restart.
    fn run(&self) -> (Vec<FolderStatus>, bool) {
        let files = self.files();
        self.settings.borrow().save(&files.settings).unwrap();
        let mut settings = Settings::load(&files.settings).unwrap();
        let private = [self.state.path().to_path_buf()];
        let (stopped, read, limit) = (&self.stop, &self.disk.read, &self.stop_after);
        let (on_list, asked) = (&self.stop_on_list, AtomicUsize::new(0));
        let stop = || {
            stopped.load(Ordering::SeqCst)
                || (on_list.load(Ordering::SeqCst) && asked.fetch_add(1, Ordering::SeqCst) > 0)
                || read.load(Ordering::SeqCst) > limit.load(Ordering::SeqCst)
        };
        let progress = |progress| match progress {
            Progress::Did(line) => self.did.borrow_mut().push(line),
            Progress::Trouble(line) => self.trouble.borrow_mut().push(line),
            Progress::Left(_) => {}
        };
        let backup = Backup {
            vault: &self.vault,
            disk: &self.disk,
            pc_name: self.name,
            files: &files,
            private: &private,
            stop: &stop,
            progress: &progress,
        };
        let report = backup.run(&mut settings).unwrap();
        let rows = status(&settings, &[], Some(&report));
        *self.settings.borrow_mut() = settings;
        (rows, report.again)
    }

    /// Run until done, expecting no problems.
    fn settle(&self) -> Vec<FolderStatus> {
        for _ in 0..5 {
            let (rows, again) = self.run();
            assert_eq!(*self.trouble.borrow(), Vec::<String>::new());
            if !again {
                return rows;
            }
        }
        panic!("still not settled");
    }

    /// Every file on this PC, with its contents.
    fn originals(&self) -> BTreeMap<PathBuf, (Vec<u8>, Stamp)> {
        fn walk(dir: &Path, all: &mut BTreeMap<PathBuf, (Vec<u8>, Stamp)>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(&path, all);
                } else {
                    let found = (fs::read(&path).unwrap(), stamp_of(&path).unwrap());
                    all.insert(path, found);
                }
            }
        }
        let mut all = BTreeMap::new();
        walk(self.home.path(), &mut all);
        all
    }
}

/// What is in the vault, by path. Fails if two items have the same one.
fn stored(vault: &Vault) -> BTreeMap<String, Node> {
    let nodes = vault.list().unwrap().0;
    let mut tree = BTreeMap::new();
    for node in nodes.values() {
        let mut path = node.name.clone();
        let mut next = node.parent;
        while let Some(id) = next {
            let dir = nodes.get(&id).expect("every folder is there");
            path = format!("{}/{path}", dir.name);
            next = dir.parent;
        }
        let twice = tree.insert(path, node.clone());
        assert!(twice.is_none(), "{} is there twice", twice.unwrap().name);
    }
    tree
}

fn paths(vault: &Vault) -> Vec<String> {
    stored(vault).into_keys().collect()
}

fn contents(vault: &Vault, node: &Node) -> Vec<u8> {
    let mut data = Vec::new();
    let sink = |_, piece: &[u8]| {
        data.extend_from_slice(piece);
        Ok(())
    };
    vault.read(node, 0..node.size(), sink).unwrap();
    data
}

fn read(vault: &Vault, path: &str) -> String {
    let node = &stored(vault)[path];
    String::from_utf8(contents(vault, node)).unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everyday_use(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/a.txt", "a");
        pc.write("Docs/empty.txt", "");
        pc.write("Docs/~$a.docx", "lock");
        pc.write("Docs/Work/2026/plan.txt", "plan");
        pc.write("Pics/never.jpg", "off");
        fs::create_dir(pc.at("Docs/Nothing")).unwrap();
        // Nothing happens until a folder is turned on.
        pc.settle();
        assert!(paths(&vault).is_empty());

        pc.on("Docs");
        let rows = pc.settle();
        assert_eq!((rows[0].state, rows[0].message.as_str()), (State::UpToDate, "Up to date"));
        let first = [
            "Computers",
            "Computers/DESK",
            "Computers/DESK/Docs",
            "Computers/DESK/Docs/Nothing",
            "Computers/DESK/Docs/Work",
            "Computers/DESK/Docs/Work/2026",
            "Computers/DESK/Docs/Work/2026/plan.txt",
            "Computers/DESK/Docs/a.txt",
            "Computers/DESK/Docs/empty.txt",
        ];
        assert_eq!(paths(&vault), first);
        assert_eq!(read(&vault, "Computers/DESK/Docs/Work/2026/plan.txt"), "plan");

        // A run without changes neither reads files nor changes the vault.
        let (opened, change) = (pc.disk.opened.load(Ordering::SeqCst), vault.latest_change().unwrap());
        pc.settle();
        assert_eq!(pc.disk.opened.load(Ordering::SeqCst), opened);
        assert_eq!(vault.latest_change().unwrap(), change);

        // An edit becomes a new version.
        let id = stored(&vault)["Computers/DESK/Docs/a.txt"].id;
        pc.write("Docs/a.txt", "a, edited");
        pc.settle();
        let node = vault.node(id).unwrap();
        assert_eq!((node.version, contents(&vault, &node)), (2, b"a, edited".to_vec()));
        assert_eq!(app.list_versions(id.to_string()).unwrap().len(), 1);

        // Saved again without a change: nothing to store.
        pc.write("Docs/a.txt", "a, edited");
        pc.settle();
        assert_eq!(vault.node(id).unwrap().version, 2);

        // Renamed and moved files and folders keep their history.
        let plan = stored(&vault)["Computers/DESK/Docs/Work/2026/plan.txt"].id;
        pc.mv("Docs/a.txt", "Docs/Nothing/b.txt");
        pc.mv("Docs/Work", "Docs/Archive");
        pc.settle();
        let now = stored(&vault);
        assert_eq!(now["Computers/DESK/Docs/Nothing/b.txt"].id, id);
        assert_eq!(now["Computers/DESK/Docs/Archive/2026/plan.txt"].id, plan);
        assert_eq!(now["Computers/DESK/Docs/Archive/2026/plan.txt"].version, 1);
        assert_eq!(now.len(), first.len());
        assert!(app.list_trash().unwrap().is_empty());

        // A renamed folder in which a file changed as well.
        pc.mv("Docs/Archive", "Docs/Old");
        pc.write("Docs/Old/new.txt", "new");
        pc.settle();
        let now = stored(&vault);
        assert_eq!(now["Computers/DESK/Docs/Old/2026/plan.txt"].id, plan);
        assert!(!now.contains_key("Computers/DESK/Docs/Archive"));

        // Deleted files and folders go to the trash, from where they can be restored.
        pc.rm("Docs/Nothing/b.txt");
        pc.rm("Docs/Old/2026");
        pc.settle();
        let left = paths(&vault);
        assert!(!left.contains(&"Computers/DESK/Docs/Nothing/b.txt".to_string()));
        assert!(!left.contains(&"Computers/DESK/Docs/Old/2026".to_string()));
        assert!(left.contains(&"Computers/DESK/Docs/Old/new.txt".to_string()));
        app.restore_from_trash(plan.to_string(), false).unwrap();
        assert_eq!(read(&vault, "Computers/DESK/Docs/Old/2026/plan.txt"), "plan");
        // Restored in the drive: the PC has no say in it any more.
        pc.settle();
        assert!(!pc.at("Docs/Old/2026").exists());
        assert!(stored(&vault).contains_key("Computers/DESK/Docs/Old/2026/plan.txt"));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_restart_halfway_carries_on(pool: PgPool) {
    with_server(pool, |Setup { vault, seen, .. }| {
        let pc = Pc::new(&vault, "DESK");
        let big: Vec<u8> = (0..14 * MIB + 77).map(|i| (i % 251) as u8).collect();
        for n in 0..6 {
            pc.write(&format!("Docs/{n}.txt"), format!("file {n}"));
        }
        pc.write("Docs/big.bin", &big);
        pc.on("Docs");
        pc.stop_after.store(9 * MIB as u64, Ordering::SeqCst);
        assert!(pc.run().1);
        assert!(!paths(&vault).contains(&"Computers/DESK/Docs/big.bin".to_string()));
        assert!(pc.state.path().join("backup-upload-vault.json").exists());

        // The first note of how far it got is after one batch; the rest is throttled.
        pc.stop_after.store(u64::MAX, Ordering::SeqCst);
        // What was stored just before the restart did not reach the record.
        let _ = fs::remove_file(pc.state.path().join("backup-record-vault.json"));
        let blobs = |seen: &Seen| {
            let seen = seen.lock().unwrap();
            seen.iter().filter(|r| r.starts_with("PUT /api/v1/blobs")).count()
        };
        let before = blobs(&seen);
        pc.settle();
        assert!(blobs(&seen) - before <= 11, "sent {} again", blobs(&seen) - before);
        let now = stored(&vault);
        assert_eq!(now.len(), 3 + 7);
        let node = &now["Computers/DESK/Docs/big.bin"];
        assert_eq!(node.version, 1);
        assert!(contents(&vault, node) == big);
        assert!(!pc.state.path().join("backup-upload-vault.json").exists());

        // Edited between the two halves, without changing its size: sent afresh.
        let mut other = big.clone();
        other[0] = 9;
        pc.write("Docs/big.bin", &other);
        pc.stop_after.store(pc.disk.read.load(Ordering::SeqCst) + 20 * MIB as u64, Ordering::SeqCst);
        assert!(pc.run().1);
        pc.stop_after.store(u64::MAX, Ordering::SeqCst);
        other[1] = 9;
        pc.write("Docs/big.bin", &other);
        pc.settle();
        let node = &stored(&vault)["Computers/DESK/Docs/big.bin"];
        assert!(contents(&vault, node) == other);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_lost_record_duplicates_nothing(pool: PgPool) {
    with_server(pool, |Setup { vault, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/a.txt", "a");
        pc.write("Docs/In/b.txt", "b");
        pc.write("Docs/In/c.txt", "c");
        pc.on("Docs");
        pc.settle();
        let before = stored(&vault);
        let change = vault.latest_change().unwrap();

        let record = pc.state.path().join("backup-record-vault.json");
        fs::remove_file(&record).unwrap();
        pc.settle();
        assert_eq!(vault.latest_change().unwrap(), change);

        // Also if the file is damaged, and one of the files changed in the meantime.
        fs::write(&record, "{\"half").unwrap();
        pc.write("Docs/In/c.txt", "c, edited");
        pc.settle();
        let now = stored(&vault);
        assert_eq!(now.len(), before.len());
        let c = "Computers/DESK/Docs/In/c.txt";
        assert_eq!((now[c].id, now[c].version), (before[c].id, 2));
        assert_eq!(read(&vault, c), "c, edited");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_that_is_missing_or_unreadable_deletes_nothing(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        for n in 0..3 {
            pc.write(&format!("Docs/In/{n}.txt"), format!("{n}"));
            pc.write(&format!("Pics/{n}.jpg"), format!("{n}"));
        }
        pc.on("Docs");
        pc.on("Pics");
        pc.settle();
        let before = paths(&vault);

        // The disk is unplugged. The other folder is still backed up.
        pc.mv("Docs", "Unplugged");
        pc.write("Pics/new.jpg", "new");
        let (rows, _) = pc.run();
        assert_eq!((rows[0].state, rows[1].state), (State::Problem, State::UpToDate));
        assert!(rows[0].message.contains("cannot be found"), "{}", rows[0].message);
        assert_eq!(paths(&vault).len(), before.len() + 1);
        pc.trouble.borrow_mut().clear();
        pc.mv("Unplugged", "Docs");
        assert_eq!(pc.settle()[0].state, State::UpToDate);

        // No permission, for the whole folder and for one inside it.
        for path in ["Docs", "Docs/In"] {
            pc.disk.unreadable.lock().unwrap().insert(pc.at(path));
            let (rows, _) = pc.run();
            assert_eq!(rows[0].state, State::Problem, "{path}");
            pc.disk.unreadable.lock().unwrap().clear();
        }
        pc.trouble.borrow_mut().clear();

        // A junction took the place of a folder.
        pc.mv("Docs/In", "Elsewhere");
        std::os::unix::fs::symlink(pc.at("Elsewhere"), pc.at("Docs/In")).unwrap();
        pc.settle();
        assert_eq!(paths(&vault).len(), before.len() + 1);
        assert!(app.list_trash().unwrap().is_empty());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn many_missing_files_need_an_answer(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        for n in 0..10 {
            pc.write(&format!("Docs/In/{n}.txt"), format!("{n}"));
        }
        pc.on("Docs");
        pc.settle();
        let before = paths(&vault).len();
        let docs = pc.at("Docs");
        let answer = |remove, shown| pc.settings.borrow_mut().answer(&docs, remove, shown);

        pc.rm("Docs/In");
        // More new files than missing ones do not make the question go away, now or later.
        for n in 0..30 {
            pc.write(&format!("Docs/New/{n}.txt"), format!("new {n}"));
        }
        for _ in 0..2 {
            let rows = pc.settle();
            assert_eq!((rows[0].state, rows[0].missing), (State::Question, 10));
            assert_eq!(paths(&vault).len(), before + 31);
        }
        // More went missing since the user was asked: ask again.
        answer(true, 9);
        assert_eq!(pc.settle()[0].state, State::Question);
        assert!(app.list_trash().unwrap().is_empty());
        answer(true, 10);
        assert_eq!(pc.settle()[0].state, State::UpToDate);
        assert_eq!(paths(&vault).len(), before + 31 - 11);
        assert_eq!(app.list_trash().unwrap().len(), 11);

        // Kept this time, and not asked about again.
        pc.rm("Docs/New");
        assert_eq!(pc.settle()[0].state, State::Question);
        let kept = paths(&vault);
        answer(false, 0);
        for _ in 0..2 {
            assert_eq!(pc.settle()[0].state, State::UpToDate);
            assert_eq!(paths(&vault), kept);
        }

        // The files came back by themselves, so there is nothing left to ask.
        for n in 0..10 {
            pc.write(&format!("Docs/{n}.txt"), format!("{n}"));
        }
        pc.settle();
        pc.mv("Docs", "Real");
        fs::create_dir(pc.at("Docs")).unwrap();
        assert_eq!(pc.settle()[0].state, State::Question);
        pc.rm("Docs");
        pc.mv("Real", "Docs");
        assert_eq!(pc.settle()[0].state, State::UpToDate);
        assert_eq!(app.list_trash().unwrap().len(), 11);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn changes_in_the_drive_never_touch_the_originals(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        for name in ["edited", "deleted", "renamed", "moved", "gone"] {
            pc.write(&format!("Docs/{name}.txt"), name);
        }
        pc.write("Docs/Sub/x.txt", "x");
        pc.write("Docs/Sub/y.txt", "y");
        pc.on("Docs");
        pc.settle();

        // The normal drive folder on the same PC shows the copies, and syncs both ways.
        let drive = Device::new(&vault);
        let both = || {
            for _ in 0..3 {
                drive.settle();
                pc.settle();
            }
        };
        both();
        let docs = "Computers/DESK/Docs";
        assert_eq!(drive.read(&format!("{docs}/edited.txt")), b"edited");
        let originals = pc.originals();

        drive.write(&format!("{docs}/edited.txt"), b"edited in the drive");
        drive.write(&format!("{docs}/gone.txt"), b"only in the drive");
        drive.write(&format!("{docs}/added.txt"), b"added in the drive");
        drive.delete(&format!("{docs}/deleted.txt"));
        drive.delete(&format!("{docs}/Sub"));
        drive.mv(&format!("{docs}/renamed.txt"), &format!("{docs}/new name.txt"));
        drive.mv(&format!("{docs}/moved.txt"), "moved.txt");
        both();
        assert_eq!(pc.originals(), originals);
        let after = [
            "Computers",
            "Computers/DESK",
            "Computers/DESK/Docs",
            "Computers/DESK/Docs/added.txt",
            "Computers/DESK/Docs/edited.txt",
            "Computers/DESK/Docs/gone.txt",
            "Computers/DESK/Docs/new name.txt",
            "moved.txt",
        ];
        assert_eq!(paths(&vault), after);
        assert_eq!(read(&vault, "Computers/DESK/Docs/edited.txt"), "edited in the drive");
        let change = vault.latest_change().unwrap();
        both();
        assert_eq!(vault.latest_change().unwrap(), change);

        // Once the originals change, this PC's versions are stored again, next to what the user
        // renamed or moved.
        for name in ["edited", "deleted", "renamed", "moved"] {
            pc.write(&format!("Docs/{name}.txt"), format!("{name} 2"));
        }
        pc.write("Docs/Sub/x.txt", "x 2");
        both();
        for name in ["edited", "deleted", "renamed", "moved"] {
            assert_eq!(read(&vault, &format!("{docs}/{name}.txt")), format!("{name} 2"));
        }
        assert_eq!(read(&vault, &format!("{docs}/new name.txt")), "renamed");
        assert_eq!(read(&vault, "moved.txt"), "moved");
        assert_eq!(read(&vault, &format!("{docs}/Sub/x.txt")), "x 2");
        assert!(!stored(&vault).contains_key(&format!("{docs}/Sub/y.txt")));
        // What was written in the drive is an earlier version now.
        let id = stored(&vault)[&format!("{docs}/edited.txt")].id;
        assert_eq!(app.list_versions(id.to_string()).unwrap().len(), 2);

        // Deleting an original leaves alone what was written in the drive.
        pc.rm("Docs/gone.txt");
        pc.rm("Docs/moved.txt");
        both();
        assert_eq!(read(&vault, &format!("{docs}/gone.txt")), "only in the drive");
        assert_eq!(read(&vault, "moved.txt"), "moved");
        assert!(!stored(&vault).contains_key(&format!("{docs}/moved.txt")));

        // Everything about this PC is deleted in the drive. The next change brings back only that.
        let originals = pc.originals();
        drive.delete("Computers");
        both();
        assert_eq!(pc.originals(), originals);
        assert_eq!(paths(&vault), ["moved.txt"]);
        pc.write("Docs/edited.txt", "edited 3");
        both();
        assert_eq!(
            paths(&vault),
            [
                "Computers",
                "Computers/DESK",
                "Computers/DESK/Docs",
                "Computers/DESK/Docs/edited.txt",
                "moved.txt"
            ]
        );
        assert!(pc.did.borrow().iter().any(|line| line == "Backed up edited.txt"));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn two_pcs_with_the_same_name_stay_apart(pool: PgPool) {
    with_server(pool, |Setup { vault, .. }| {
        let (one, two) = (Pc::new(&vault, "DESK"), Pc::new(&vault, "DESK"));
        one.write("Docs/same.txt", "one");
        two.write("Docs/same.txt", "two");
        one.on("Docs");
        two.on("Docs");
        one.settle();
        two.settle();
        assert_eq!(read(&vault, "Computers/DESK/Docs/same.txt"), "one");
        assert_eq!(read(&vault, "Computers/DESK (2)/Docs/same.txt"), "two");

        two.rm("Docs/same.txt");
        one.write("Docs/same.txt", "one again");
        // Even without a record, each finds its own again.
        for pc in [&one, &two] {
            fs::remove_file(pc.state.path().join("backup-record-vault.json")).unwrap();
            pc.settle();
        }
        assert_eq!(read(&vault, "Computers/DESK/Docs/same.txt"), "one again");
        assert_eq!(paths(&vault).len(), 7);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_server_learns_no_names(pool: PgPool) {
    let db = pool.clone();
    with_server(pool, move |Setup { vault, seen, data, .. }| {
        let pc = Pc::new(&vault, "CANARY-PC");
        fs::create_dir(pc.at("CANARY-Folder")).unwrap();
        pc.write("CANARY-Folder/CANARY-Sub/CANARY-file.txt", "CANARY-contents");
        pc.on("CANARY-Folder");
        pc.settle();
        pc.write("CANARY-Folder/CANARY-Sub/CANARY-file.txt", "CANARY-contents 2");
        pc.settle();
        pc.mv("CANARY-Folder/CANARY-Sub", "CANARY-Folder/CANARY-Sub2");
        pc.settle();
        pc.rm("CANARY-Folder/CANARY-Sub2");
        pc.settle();

        let clean = |what: &str, text: &str| {
            let text = text.to_lowercase();
            // As text, and as the database shows bytes.
            let hex: String = "canary".bytes().map(|b| format!("{b:02x}")).collect();
            let upper: String = "CANARY".bytes().map(|b| format!("{b:02x}")).collect();
            for secret in ["canary", "computers", &hex, &upper] {
                assert!(!text.contains(secret), "{secret} in {what}: {text}");
            }
        };
        let seen = seen.lock().unwrap();
        assert!(seen.len() > 10);
        seen.iter().for_each(|request| clean("a request", request));

        let runtime = tokio::runtime::Handle::current();
        let tables: Vec<String> = runtime
            .block_on(
                sqlx::query_scalar(
                    "SELECT table_name::text FROM information_schema.tables WHERE table_schema = 'public'",
                )
                .fetch_all(&db),
            )
            .unwrap();
        assert!(tables.contains(&"nodes".to_string()));
        for table in tables {
            let query = format!("SELECT t::text FROM \"{table}\" t");
            let rows: Vec<String> = runtime
                .block_on(sqlx::query_scalar(sqlx::AssertSqlSafe(query)).fetch_all(&db))
                .unwrap();
            rows.iter().for_each(|row| clean(&table, row));
        }
        fn files(dir: &Path, all: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() { files(&path, all) } else { all.push(path) }
            }
        }
        let mut blobs = Vec::new();
        files(&data, &mut blobs);
        assert!(!blobs.is_empty());
        for blob in blobs {
            clean("a blob name", &blob.file_name().unwrap().to_string_lossy());
            clean("a blob", &String::from_utf8_lossy(&fs::read(blob).unwrap()));
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn what_cannot_be_read_now_is_left_for_later(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/cloud.txt", "in OneDrive");
        pc.write("Docs/here.txt", "here");
        pc.write("Docs/busy.txt", "first");
        std::os::unix::fs::symlink(pc.at("Docs"), pc.at("Docs/loop")).unwrap();
        std::os::unix::fs::symlink(pc.at("Docs/here.txt"), pc.at("Docs/link.txt")).unwrap();
        pc.disk.online_only.lock().unwrap().insert(pc.at("Docs/cloud.txt"));
        *pc.disk.busy.lock().unwrap() = Some(pc.at("Docs/busy.txt"));
        pc.on("Docs");
        let (rows, again) = pc.run();
        assert!(again);
        assert!(rows[0].message.contains("1 file is in use"), "{}", rows[0].message);
        let rows = pc.settle();
        assert_eq!(rows[0].state, State::UpToDate);
        assert!(rows[0].message.contains("1 file is online-only"), "{}", rows[0].message);
        assert_eq!(read(&vault, "Computers/DESK/Docs/busy.txt"), "written during the upload");
        assert_eq!(paths(&vault).len(), 5);

        // OneDrive frees up space: the file is still there, so its copy is too.
        pc.disk.online_only.lock().unwrap().insert(pc.at("Docs/here.txt"));
        pc.settle();
        assert_eq!(paths(&vault).len(), 5);
        assert!(app.list_trash().unwrap().is_empty());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn turning_off_keeps_what_is_stored(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        for n in 0..8 {
            pc.write(&format!("Docs/{n}.txt"), format!("{n}"));
        }
        pc.on("Docs");
        pc.settle();
        let docs = pc.at("Docs");
        pc.settings.borrow_mut().turn_off(&docs);
        for n in 0..7 {
            pc.rm(&format!("Docs/{n}.txt"));
        }
        pc.write("Docs/new.txt", "new");
        let rows = pc.settle();
        assert_eq!((rows[0].on, rows[0].state), (false, State::Off));
        assert_eq!(paths(&vault).len(), 11);

        // On again: what was deleted meanwhile on this PC stays in the drive, and what was
        // deleted in the drive is stored again.
        vault.delete(stored(&vault)["Computers/DESK/Docs/7.txt"].id).unwrap();
        pc.on("Docs");
        assert_eq!(pc.settle()[0].state, State::UpToDate);
        assert_eq!(paths(&vault).len(), 12);
        assert_eq!(app.list_trash().unwrap().len(), 1);

        // Paused: nothing is stored until it is resumed.
        pc.write("Docs/paused.txt", "paused");
        pc.stop.store(true, Ordering::SeqCst);
        assert!(pc.run().1);
        assert_eq!(paths(&vault).len(), 12);
        pc.stop.store(false, Ordering::SeqCst);
        pc.settle();
        assert_eq!(paths(&vault).len(), 13);

        // Two folders with the same name.
        let known = [(Kind::Pictures, pc.at("Pics"))];
        fs::create_dir_all(pc.at("Other/Docs")).unwrap();
        pc.write("Other/Docs/o.txt", "o");
        pc.settings.borrow_mut().turn_on(&pc.at("Other/Docs"), &known, &[]).unwrap();
        pc.settle();
        assert_eq!(read(&vault, "Computers/DESK/Docs (2)/o.txt"), "o");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_file_and_a_folder_can_trade_names(pool: PgPool) {
    with_server(pool, |Setup { vault, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/one", "a file");
        pc.write("Docs/two/in.txt", "in a folder");
        pc.on("Docs");
        pc.settle();
        pc.rm("Docs/one");
        pc.rm("Docs/two");
        pc.write("Docs/one/in.txt", "now a folder");
        pc.write("Docs/two", "now a file");
        pc.settle();
        let now = stored(&vault);
        assert!(now["Computers/DESK/Docs/one"].is_dir() && !now["Computers/DESK/Docs/two"].is_dir());
        assert_eq!(now.len(), 6);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_change_of_case_is_a_rename(pool: PgPool) {
    with_server(pool, |Setup { vault, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.disk.ignore_case.store(true, Ordering::SeqCst);
        pc.write("Docs/a.txt", "a");
        pc.write("Docs/work/b.txt", "b");
        fs::create_dir(pc.at("Docs/empty")).unwrap();
        pc.on("Docs");
        pc.settle();
        let before = stored(&vault);
        // Edited as well, so that the contents do not show that it is the same file.
        pc.mv("Docs/a.txt", "Docs/A.txt");
        pc.write("Docs/A.txt", "a, edited");
        pc.mv("Docs/work", "Docs/Work");
        pc.write("Docs/Work/b.txt", "b, edited");
        pc.mv("Docs/empty", "Docs/Empty");
        pc.settle();
        let now = stored(&vault);
        assert_eq!(now.len(), before.len());
        let id = |tree: &BTreeMap<String, Node>, path: &str| tree[&format!("Computers/DESK/Docs/{path}")].id;
        for (old, new) in [("a.txt", "A.txt"), ("work/b.txt", "Work/b.txt"), ("empty", "Empty")] {
            assert_eq!(id(&before, old), id(&now, new), "{new}");
        }
        assert_eq!(read(&vault, "Computers/DESK/Docs/A.txt"), "a, edited");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn moving_an_online_only_file_keeps_its_copy(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        let pc = Pc::new(&vault, "DESK");
        for n in 0..4 {
            pc.write(&format!("Docs/In/{n}.txt"), format!("{n}"));
        }
        pc.write("Docs/x.txt", "x");
        for n in 0..9 {
            pc.write(&format!("Docs/Rest/{n}.txt"), format!("rest {n}"));
        }
        pc.on("Docs");
        pc.settle();
        let count = paths(&vault).len();
        // OneDrive freed up the space, and then things were moved. They cannot be uploaded again.
        pc.mv("Docs/In", "Docs/Out");
        pc.mv("Docs/x.txt", "Docs/Rest/x.txt");
        let mut online = pc.disk.online_only.lock().unwrap();
        online.extend((0..4).map(|n| pc.at(&format!("Docs/Out/{n}.txt"))));
        online.insert(pc.at("Docs/Rest/x.txt"));
        drop(online);
        pc.settle();
        assert!(app.list_trash().unwrap().is_empty(), "{:?}", pc.did.borrow());
        assert_eq!(paths(&vault).len(), count);
        assert_eq!(read(&vault, "Computers/DESK/Docs/Out/3.txt"), "3");
        assert_eq!(read(&vault, "Computers/DESK/Docs/Rest/x.txt"), "x");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn pausing_while_looking_is_not_a_problem(pool: PgPool) {
    with_server(pool, |Setup { vault, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/In/a.txt", "a");
        pc.on("Docs");
        pc.settle();
        pc.stop_on_list.store(true, Ordering::SeqCst);
        let (rows, again) = pc.run();
        assert!(again);
        assert_ne!(rows[0].state, State::Problem);
        assert_eq!(*pc.trouble.borrow(), Vec::<String>::new());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn one_folder_that_fails_does_not_stop_the_rest(pool: PgPool) {
    with_server(pool, |Setup { vault, refuse, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/z.txt", "z");
        pc.on("Docs");
        pc.settle();
        fs::create_dir(pc.at("Docs/bad")).unwrap();
        pc.write("Docs/z2.txt", "z2");
        refuse.store(1, Ordering::SeqCst);
        let (rows, again) = pc.run();
        assert!(again && rows[0].state == State::Problem);
        assert_eq!(read(&vault, "Computers/DESK/Docs/z2.txt"), "z2");
        pc.trouble.borrow_mut().clear();
        pc.settle();
        assert!(stored(&vault).contains_key("Computers/DESK/Docs/bad"));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_put_back_from_a_backup_gets_what_it_lacks(pool: PgPool) {
    let database = pool.clone();
    with_server(pool, move |Setup { vault, .. }| {
        let pc = Pc::new(&vault, "DESK");
        pc.write("Docs/changed.txt", "first");
        pc.write("Docs/same.txt", "same");
        pc.on("Docs");
        pc.settle();
        // From here on, nothing is in the backup of the server.
        pc.write("Docs/changed.txt", "second");
        pc.write("Docs/new.txt", "new");
        pc.settle();
        let new = stored(&vault)["Computers/DESK/Docs/new.txt"].id;
        tokio::runtime::Handle::current().block_on(async move {
            sqlx::raw_sql(
                "UPDATE nodes SET encrypted_meta = v.encrypted_meta, version = v.version
                     FROM node_versions v WHERE v.node_id = nodes.id;
                 DELETE FROM file_chunks c USING node_versions v WHERE v.node_id = c.node_id;
                 INSERT INTO file_chunks SELECT node_id, chunk_index, blob_id, size_bytes
                     FROM node_version_chunks;
                 DELETE FROM node_versions;",
            )
            .execute(&database)
            .await
            .unwrap();
            sqlx::query("DELETE FROM nodes WHERE id = $1").bind(new).execute(&database).await.unwrap();
        });
        assert_eq!(read(&vault, "Computers/DESK/Docs/changed.txt"), "first");

        pc.settings.borrow_mut().look_afresh();
        assert_eq!(pc.settle()[0].state, State::UpToDate);
        for (name, contents) in [("changed", "second"), ("same", "same"), ("new", "new")] {
            assert_eq!(read(&vault, &format!("Computers/DESK/Docs/{name}.txt")), contents);
        }
    })
    .await;
}
