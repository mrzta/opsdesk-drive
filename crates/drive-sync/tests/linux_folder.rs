//! Real folders on Linux, syncing through a real server. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync --test linux_folder -- --ignored`
//!
//! `TEST_FOLDERS` says where to make the folders, to try another disk. The one that cuts the program off
//! in the middle of each step also needs `strace`. With `TEST_BIN=desktop`, the trash is out of reach and
//! the desktop is asked to take files, as in a snap.
#![cfg(target_os = "linux")]

mod common;

use std::{
    cell::RefCell,
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{symlink, FileTypeExt, MetadataExt, PermissionsExt},
            process::ExitStatusExt,
        },
    },
    path::PathBuf,
    process::{Command, Stdio},
    sync::Arc,
    thread::sleep,
    time::{Duration, Instant, SystemTime},
};

use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::{
    linux::{needed, prepare, Answer, Bin, Done, Interrupted, LeftOut, Local, Mirror, HIDDEN},
    vault::Vault,
};
use sqlx::PgPool;
use tempfile::TempDir;
use uuid::Uuid;

use common::Device;

const MIB: usize = 1024 * 1024;

struct Setup {
    url: String,
    vault: Arc<Vault>,
    app: Arc<DriveClient>,
    pool: PgPool,
    rt: tokio::runtime::Handle,
    _data: TempDir,
}

/// One computer of a person, with a folder that is synced.
struct Place {
    dir: TempDir,
    vault: Arc<Vault>,
    mirror: RefCell<Option<Mirror>>,
    /// Folders that are not on this computer.
    hidden: RefCell<HashSet<Uuid>>,
}

fn temp_dir() -> TempDir {
    match std::env::var_os("TEST_FOLDERS") {
        Some(dir) => TempDir::new_in(dir).unwrap(),
        None => TempDir::new().unwrap(),
    }
}

fn has_desktop() -> bool {
    std::env::var_os("TEST_BIN").is_some_and(|bin| bin == "desktop")
}

fn bin(home: PathBuf) -> Bin {
    if !has_desktop() {
        return Bin::In(home);
    }
    Bin::Desktop(Box::new(move |file| {
        let from = fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))?;
        let files = home.join("Trash/files");
        fs::create_dir_all(&files)?;
        let name = from.file_name().unwrap().to_string_lossy().into_owned();
        let mut to = files.join(&name);
        for number in 2.. {
            if fs::symlink_metadata(&to).is_err() {
                break;
            }
            to = files.join(match name.rsplit_once('.') {
                Some((stem, ending)) => format!("{stem}.{number}.{ending}"),
                None => format!("{name}.{number}"),
            });
        }
        fs::rename(from, to)
    }))
}

impl Setup {
    fn place(&self) -> Place {
        let place = Place {
            dir: temp_dir(),
            vault: self.vault.clone(),
            mirror: RefCell::default(),
            hidden: RefCell::default(),
        };
        prepare(&place.drive(), &self.vault.fingerprint()).unwrap();
        place.start();
        place
    }

    /// Something that only the server's owner can do.
    fn sql(&self, statements: &'static str) {
        self.rt.block_on(sqlx::raw_sql(statements).execute(&self.pool)).unwrap();
    }

    /// The contents of every stored file, of its earlier versions, and of what is in the trash.
    fn everything_stored(&self) -> HashSet<Vec<u8>> {
        for item in self.app.list_trash().unwrap() {
            self.app.restore_from_trash(item.node_id, false).unwrap();
        }
        let mut stored = HashSet::new();
        for node in self.vault.list().unwrap().0.into_values().filter(|node| !node.is_dir()) {
            stored.insert(self.stored(node.id));
            for old in self.app.list_versions(node.id.to_string()).unwrap() {
                self.app.restore_version(node.id.to_string(), old.version).unwrap();
                stored.insert(self.stored(node.id));
            }
        }
        stored
    }

    fn stored(&self, id: Uuid) -> Vec<u8> {
        let node = self.vault.node(id).unwrap();
        let mut data = Vec::new();
        self.vault
            .read(&node, 0..node.size(), |_, piece| {
                data.extend_from_slice(piece);
                Ok(())
            })
            .unwrap();
        data
    }

    fn id_of(&self, name: &str) -> Uuid {
        let nodes = self.vault.list().unwrap().0;
        nodes.values().find(|node| node.name == name).unwrap_or_else(|| panic!("{name} is not stored")).id
    }

    fn versions(&self, name: &str) -> usize {
        self.app.list_versions(self.id_of(name).to_string()).unwrap().len()
    }

    /// The version that the contents are from, which renaming leaves as it is.
    fn contents_from(&self, name: &str) -> u64 {
        self.vault.node(self.id_of(name)).unwrap().content_version()
    }

    fn names(&self) -> Vec<String> {
        let mut names: Vec<_> = self.vault.list().unwrap().0.into_values().map(|node| node.name).collect();
        names.sort();
        names
    }
}

impl Place {
    fn drive(&self) -> PathBuf {
        self.dir.path().join("OpsDesk Drive")
    }

    fn at(&self, path: &str) -> PathBuf {
        self.drive().join(path)
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("state")
    }

    fn try_start(&self) -> anyhow::Result<()> {
        let home = self.dir.path().join("share");
        let local = Local::open(&self.drive(), &self.vault.fingerprint(), &self.state(), bin(home), || {})?;
        let mirror = Mirror::connect(local, self.vault.clone(), || {}).map_err(|(_, err)| err)?;
        *self.mirror.borrow_mut() = Some(mirror);
        Ok(())
    }

    fn start(&self) {
        self.try_start().unwrap();
    }

    fn stop(&self) {
        drop(self.mirror.borrow_mut().take().map(Mirror::disconnect));
    }

    fn run(&self) -> anyhow::Result<Done> {
        let hidden = self.hidden.borrow();
        self.with(|mirror| mirror.run(&Mirror::rules([]), &hidden, |_| {}))
    }

    fn with<T>(&self, act: impl FnOnce(&mut Mirror) -> T) -> T {
        act(self.mirror.borrow_mut().as_mut().expect("it is running"))
    }

    fn wait_for_downloads(&self) {
        let start = Instant::now();
        while self.with(|mirror| mirror.downloading()).files > 0 {
            assert!(start.elapsed() < Duration::from_secs(90), "the downloads take too long");
            sleep(Duration::from_millis(3));
        }
    }

    /// Until nothing is left to do. Returns the problems of the last run.
    fn settle_with_problems(&self) -> Vec<String> {
        let mut last = String::new();
        for _ in 0..12 {
            let done = self.run().unwrap();
            let quiet = !done.report.again && done.report.activity.is_empty();
            last = format!("{:?}", done.report);
            self.wait_for_downloads();
            if quiet || !done.report.problems.is_empty() {
                return done.report.problems;
            }
        }
        panic!("never settled: {last}");
    }

    fn settle(&self) {
        let problems = self.settle_with_problems();
        assert!(problems.is_empty(), "{problems:?}");
    }

    fn write(&self, path: &str, contents: impl AsRef<[u8]>) {
        fs::write(self.at(path), contents).unwrap();
    }

    fn read(&self, path: &str) -> String {
        String::from_utf8_lossy(&fs::read(self.at(path)).unwrap()).into_owned()
    }

    fn mkdir(&self, path: &str) {
        fs::create_dir_all(self.at(path)).unwrap();
    }

    fn mv(&self, from: &str, to: &str) {
        fs::rename(self.at(from), self.at(to)).unwrap();
    }

    fn rm(&self, path: &str) {
        fs::remove_file(self.at(path)).unwrap();
    }

    /// Everything in the folder but the program's own, folders with a slash.
    fn paths(&self) -> Vec<String> {
        let mut paths = Vec::new();
        let mut next = vec![self.drive()];
        while let Some(dir) = next.pop() {
            for entry in fs::read_dir(dir).unwrap().map(Result::unwrap) {
                let path = entry.path();
                let shown = path.strip_prefix(self.drive()).unwrap().to_string_lossy().into_owned();
                if shown == HIDDEN {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    paths.push(shown + "/");
                    next.push(path);
                } else {
                    paths.push(shown);
                }
            }
        }
        paths.sort();
        paths
    }

    fn files(&self) -> BTreeMap<String, Vec<u8>> {
        let files = self.paths().into_iter().filter(|path| !path.ends_with('/'));
        files.map(|path| (path.clone(), fs::read(self.at(&path)).unwrap())).collect()
    }

    /// The names in the trash of this computer.
    fn trash(&self) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(self.dir.path().join("share/Trash/files"))
            .map(|all| all.map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).collect())
            .unwrap_or_default();
        names.sort();
        names
    }

    /// Nothing may be left behind in the program's own folder.
    fn assert_tidy(&self) {
        for name in ["incoming", "outgoing"] {
            let left: Vec<_> = fs::read_dir(self.at(HIDDEN).join(name)).unwrap().collect();
            assert!(left.is_empty(), "{left:?}");
        }
    }
}

/// Run `test` against a fresh vault, with a server on a real port.
async fn with_server(pool: PgPool, test: impl FnOnce(Setup) + Send + 'static) {
    let data = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Handle::current();
    let router = build_router(AppState {
        pool: pool.clone(),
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
        test(Setup { url, vault, app, pool, rt, _data: data });
    })
    .await
    .unwrap();
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everyday_use_in_both_directions(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        let big: Vec<u8> = (0..5 * MIB + 12345).map(|i| (i % 251) as u8).collect();
        a.mkdir("Photos/2026/Empty");
        a.write("Photos/2026/big.jpg", &big);
        a.write("nothing.txt", "");
        a.write("letter.txt", "Dear Anna");
        a.write(".~lock.letter.odt#", "x");
        a.write("letter.txt~", "older");
        a.settle();
        b.settle();
        let expected =
            ["Photos/", "Photos/2026/", "Photos/2026/Empty/", "Photos/2026/big.jpg", "letter.txt", "nothing.txt"];
        assert_eq!(b.paths(), expected);
        assert!(fs::read(b.at("Photos/2026/big.jpg")).unwrap() == big);
        let made = fs::metadata(b.at("letter.txt")).unwrap();
        assert_eq!(made.permissions().mode() & 0o600, 0o600);
        // The time that it was stored at, as in the app.
        assert!((made.mtime() - fs::metadata(a.at("letter.txt")).unwrap().mtime()).abs() < 60);

        // Edited, renamed and moved, on either side.
        b.write("letter.txt", "Dear Anna, dear Ben");
        b.mv("Photos/2026/big.jpg", "Photos/sun.jpg");
        b.settle();
        a.settle();
        assert_eq!(a.read("letter.txt"), "Dear Anna, dear Ben");
        a.mv("Photos", "Pictures");
        a.mkdir("Letters");
        a.mv("letter.txt", "Letters/anna.txt");
        a.settle();
        b.settle();
        let expected = [
            "Letters/",
            "Letters/anna.txt",
            "Pictures/",
            "Pictures/2026/",
            "Pictures/2026/Empty/",
            "Pictures/sun.jpg",
            "nothing.txt",
        ];
        assert_eq!(b.paths(), expected);
        assert!(fs::read(b.at("Pictures/sun.jpg")).unwrap() == big);
        // Renaming sent no contents again.
        assert_eq!((setup.contents_from("sun.jpg"), setup.contents_from("anna.txt")), (1, 2));

        // Deleted here, and in the trash of the other computer.
        fs::remove_dir_all(b.at("Pictures")).unwrap();
        b.rm("nothing.txt");
        b.settle();
        a.settle();
        assert_eq!(a.files().into_keys().collect::<Vec<_>>(), [".~lock.letter.odt#", "Letters/anna.txt", "letter.txt~"]);
        assert_eq!(a.trash(), ["nothing.txt", "sun.jpg"]);
        assert!(b.trash().is_empty());
        a.assert_tidy();
        b.assert_tidy();

        // Nothing starts over after a restart.
        for place in [&a, &b] {
            place.stop();
            place.start();
            let done = place.run().unwrap();
            assert!(done.report.activity.is_empty() && !done.report.again, "{:?}", done.report);
        }
        // Only one program at a time.
        let second = a.try_start().unwrap_err().to_string();
        assert!(second.contains("another program"), "{second}");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn every_way_to_save_makes_one_new_version(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.write("letter.txt", "version 0");
        a.settle();
        type Save = (&'static str, fn(&Place, &str));
        let ways: [Save; 9] = [
            ("written over", |a, text| a.write("letter.txt", text)),
            ("a new file in its place", |a, text| {
                a.write(".goutputstream-X", text);
                a.mv(".goutputstream-X", "letter.txt");
            }),
            ("the old one becomes a backup that stays", |a, text| {
                a.mv("letter.txt", "letter.txt~");
                a.write("letter.txt", text);
            }),
            ("the old one becomes a backup that goes", |a, text| {
                a.mv("letter.txt", "letter.bak");
                a.write("letter.txt", text);
                a.rm("letter.bak");
            }),
            ("a backup under another name that stays", |a, text| {
                a.mv("letter.txt", "letter.txt.bak");
                a.write("letter.txt", text);
            }),
            ("deleted first", |a, text| {
                a.rm("letter.txt");
                a.write("letter.txt", text);
            }),
            ("in place, with the old time", |a, text| {
                let before = fs::metadata(a.at("letter.txt")).unwrap().modified().unwrap();
                let mut file = OpenOptions::new().write(true).open(a.at("letter.txt")).unwrap();
                file.write_all(text.as_bytes()).unwrap();
                file.set_modified(before).unwrap();
            }),
            ("a changed time only", |a, _| {
                let file = File::open(a.at("letter.txt")).unwrap();
                file.set_modified(SystemTime::now() - Duration::from_secs(9999)).unwrap();
            }),
            ("written over with the same", |a, _| {
                let same = a.read("letter.txt");
                a.write("letter.txt", same);
            }),
        ];
        let mut versions = 0;
        for (number, (way, save)) in ways.into_iter().enumerate() {
            let before = a.read("letter.txt");
            // The same length each time.
            save(&a, &format!("version {}", number + 1));
            a.settle();
            versions += usize::from(a.read("letter.txt") != before);
            assert_eq!(setup.versions("letter.txt"), versions, "{way}");
            b.settle();
            assert_eq!(b.read("letter.txt"), a.read("letter.txt"), "{way}");
        }
        assert_eq!(versions, 7);
        assert_eq!(setup.names(), ["letter.txt", "letter.txt.bak"]);

        // Several times within one step of the clock.
        for round in 0..30 {
            a.write("letter.txt", format!("quick {round:02}"));
            a.run().unwrap();
            a.write("letter.txt", format!("again {round:02}"));
            a.settle();
            assert_eq!(setup.stored(setup.id_of("letter.txt")), format!("again {round:02}").as_bytes());
        }
        // The rights that the person gave it stay.
        fs::set_permissions(b.at("letter.txt"), fs::Permissions::from_mode(0o750)).unwrap();
        b.settle();
        assert_eq!(fs::metadata(b.at("letter.txt")).unwrap().mode() & 0o777, 0o750);
        assert_eq!(b.read("letter.txt"), "again 29");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn only_what_was_seen_to_be_deleted_is_deleted(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.mkdir("Trip");
        for name in ["one.txt", "two.txt", "Trip/map.txt", "Trip/list.txt"] {
            a.write(name, name);
        }
        a.settle();
        b.settle();
        let all = a.files();

        // While nobody was looking.
        a.stop();
        a.rm("one.txt");
        fs::remove_dir_all(a.at("Trip")).unwrap();
        a.start();
        a.settle();
        assert_eq!(a.files(), all);

        // The folder is gone, is another one, is empty, or has lost its mark.
        let is_refused = |what: &str| {
            let err = format!("{:#}", a.run().unwrap_err());
            assert!(err.contains(what), "{err}");
            assert_eq!(setup.names().len(), 5);
        };
        let away = a.dir.path().join("away");
        fs::rename(a.drive(), &away).unwrap();
        is_refused("is not there");
        a.stop();
        assert!(a.try_start().unwrap_err().to_string().contains("is not there"));
        fs::create_dir(a.drive()).unwrap();
        assert!(format!("{:#}", a.try_start().unwrap_err()).contains("hidden folder"));
        fs::remove_dir(a.drive()).unwrap();
        fs::rename(&away, a.drive()).unwrap();
        a.start();
        a.settle();
        fs::rename(a.drive(), &away).unwrap();
        fs::create_dir(a.drive()).unwrap();
        is_refused("another one");
        fs::remove_dir(a.drive()).unwrap();
        fs::rename(&away, a.drive()).unwrap();
        a.settle();
        fs::rename(a.at(HIDDEN), &away).unwrap();
        is_refused("hidden folder");
        fs::rename(&away, a.at(HIDDEN)).unwrap();
        a.settle();
        assert_eq!(a.files(), all);

        // Put back from a copy: the same files, on what is another folder to the computer.
        a.stop();
        fs::rename(a.drive(), &away).unwrap();
        assert!(Command::new("cp").arg("-r").arg(&away).arg(a.drive()).status().unwrap().success());
        a.rm("two.txt");
        a.start();
        a.settle();
        assert_eq!(a.files(), all);
        assert_eq!((setup.names().len(), setup.versions("one.txt")), (5, 0));

        // Seen, but with the server away: still known after a restart.
        a.rm("two.txt");
        assert!(a.with(|mirror| mirror.look(&Mirror::rules([]))).unwrap());
        a.stop();
        a.start();
        a.settle();
        b.settle();
        assert!(!b.at("two.txt").exists());
        assert_eq!(b.trash(), ["two.txt"]);

        // Changed elsewhere since: the change wins.
        b.write("one.txt", "newer than the deletion");
        b.settle();
        a.rm("one.txt");
        a.settle();
        assert_eq!(a.read("one.txt"), "newer than the deletion");

        // Moved out of the folder and back again.
        fs::rename(a.at("one.txt"), away.with_extension("txt")).unwrap();
        a.settle();
        fs::rename(away.with_extension("txt"), a.at("one.txt")).unwrap();
        a.settle();
        b.settle();
        assert_eq!(b.read("one.txt"), "newer than the deletion");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn deleting_a_folder_spares_what_was_not_in_it_yet(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.mkdir("Trip/Films");
        a.mkdir("Trip/Notes");
        for name in ["Trip/map.txt", "Trip/list.txt", "Trip/Films/sea.mp4", "Trip/Notes/one.txt"] {
            a.write(name, name);
        }
        a.settle();
        let all = a.files();
        // The folders are there at once, the files come later.
        b.run().unwrap();
        assert!(b.at("Trip/Films").exists() && b.files().is_empty());
        fs::remove_dir_all(b.at("Trip")).unwrap();
        b.settle();
        assert_eq!((b.files(), setup.names().len()), (all.clone(), 7));

        // One that is left out here, inside of one that is deleted here.
        *b.hidden.borrow_mut() = HashSet::from([setup.id_of("Films")]);
        b.settle();
        assert!(!b.at("Trip/Films").exists());
        fs::remove_dir_all(b.at("Trip")).unwrap();
        b.settle();
        assert_eq!(setup.names(), ["Films", "Trip", "sea.mp4"]);
        assert_eq!(b.paths(), ["Trip/"]);

        // One file in it has changed elsewhere since, and one was moved out before.
        b.hidden.borrow_mut().clear();
        a.settle();
        a.write("Trip/a.txt", "a");
        a.write("Trip/b.txt", "b");
        a.write("Trip/c.txt", "c");
        a.settle();
        b.settle();
        a.write("Trip/b.txt", "newer than the deletion");
        a.settle();
        b.mv("Trip/c.txt", "c.txt");
        fs::remove_dir_all(b.at("Trip")).unwrap();
        b.settle();
        a.settle();
        assert_eq!(a.paths(), ["Trip/", "Trip/b.txt", "c.txt"]);
        assert_eq!(a.read("Trip/b.txt"), "newer than the deletion");
        assert_eq!(a.files(), b.files());

        // And one that is there completely goes completely.
        fs::remove_dir_all(b.at("Trip")).unwrap();
        b.settle();
        assert_eq!(setup.names(), ["c.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn names_that_the_program_needs_itself_do_no_harm(pool: PgPool) {
    with_server(pool, |setup| {
        let (pc, a) = (Device::new(&setup.vault), setup.place());
        pc.mkdir("Old drive");
        pc.mkdir(&format!("Old drive/{HIDDEN}"));
        pc.write(&format!("Old drive/{HIDDEN}/folder.json"), b"of another folder");
        pc.mkdir(HIDDEN);
        pc.mkdir(".Trash-1000");
        pc.write(".Trash-1000/x.txt", b"x");
        pc.write("Old drive/plan.txt", b"plan");
        pc.settle();
        let names = setup.names();
        for _ in 0..2 {
            a.settle();
            assert_eq!(a.paths(), ["Old drive/", "Old drive/plan.txt"]);
            a.stop();
            a.start();
        }
        assert_eq!(setup.names(), names);

        // The folder that it is in can go all the same.
        a.settle();
        fs::remove_dir_all(a.at("Old drive")).unwrap();
        a.settle();
        assert!(a.paths().is_empty());
        assert_eq!(setup.names(), [".Trash-1000", HIDDEN, "x.txt"]);
        // A folder that is here already and gets such a name elsewhere is not taken away.
        let b = setup.place();
        a.mkdir("Files");
        a.mkdir("Old stuff");
        a.write("Old stuff/x.txt", "kept");
        a.settle();
        pc.settle();
        pc.mv("Old stuff", ".Trash-7");
        pc.settle();
        a.settle();
        assert_eq!(a.read(".Trash-7/x.txt"), "kept");
        pc.mv(".Trash-7", "Old stuff");
        pc.settle();
        a.settle();
        assert_eq!(a.read("Old stuff/x.txt"), "kept");
        // And a file can have such a name.
        a.write(".Trash", "a file");
        a.write(&format!("Files/{HIDDEN}"), "a file too");
        a.settle();
        b.settle();
        assert_eq!(a.files(), b.files());
        assert_eq!(a.files().len(), 3);

        // A stored file can get a name of the kind that is not stored, and its own one again.
        a.mv("Old stuff/x.txt", "Old stuff/x.txt.part");
        a.settle();
        assert!(setup.names().contains(&"x.txt".to_string()) && a.at("Old stuff/x.txt.part").exists());
        a.mv("Old stuff/x.txt.part", "Old stuff/y.txt");
        a.settle();
        b.settle();
        assert_eq!(b.read("Old stuff/y.txt"), "kept");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn many_deletions_wait_for_an_answer(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.mkdir("Many");
        for n in 0..30 {
            a.write(&format!("Many/{n}.txt"), format!("number {n}"));
        }
        a.settle();
        b.settle();
        let all = a.files();
        let empty = |place: &Place| fs::remove_dir_all(place.at("Many")).unwrap();

        // Here, by emptying the folder.
        empty(&a);
        let held = a.run().unwrap().report.held_deletions.expect("a question");
        assert_eq!((held.deleted, held.total, held.elsewhere), (31, 31, false));
        // It stays a question, also after a restart, and nothing comes back meanwhile.
        a.stop();
        a.start();
        assert!(a.run().unwrap().report.held_deletions.is_some());
        assert!(a.files().is_empty());
        assert_eq!(setup.names().len(), 31);
        a.with(|mirror| mirror.answer(Answer::RemoveHere)).unwrap();
        assert!(a.run().unwrap().report.held_deletions.is_some(), "that was the answer to another question");
        a.with(|mirror| mirror.answer(Answer::PutBack)).unwrap();
        a.settle();
        assert_eq!(a.files(), all);

        empty(&a);
        a.run().unwrap();
        a.with(|mirror| mirror.answer(Answer::DeleteEverywhere)).unwrap();
        a.settle();
        assert!(setup.names().is_empty());

        // Elsewhere: this computer may have the last copies.
        let done = b.run().unwrap();
        let held = done.report.held_deletions.expect("a question");
        assert!(held.elsewhere && held.deleted == 30);
        assert_eq!(b.files(), all);
        b.with(|mirror| mirror.answer(Answer::KeepHere)).unwrap();
        b.settle();
        assert_eq!((b.files(), setup.names().len()), (all.clone(), 31));
        a.settle();
        assert_eq!(a.files(), all);

        empty(&b);
        b.run().unwrap();
        b.with(|mirror| mirror.answer(Answer::DeleteEverywhere)).unwrap();
        b.settle();
        a.run().unwrap();
        a.with(|mirror| mirror.answer(Answer::RemoveHere)).unwrap();
        a.settle();
        assert!(a.paths().is_empty());
        assert_eq!(a.trash().len(), 30);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_file_in_use_is_left_alone(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.write("film.mp4", "first half");
        let mut writing = OpenOptions::new().append(true).open(a.at("film.mp4")).unwrap();
        for _ in 0..2 {
            let done = a.run().unwrap();
            assert!(done.report.again && done.report.problems.is_empty(), "{:?}", done.report);
        }
        assert!(setup.names().is_empty());
        writing.write_all(b", second half").unwrap();
        drop(writing);
        a.settle();
        b.settle();
        assert_eq!(b.read("film.mp4"), "first half, second half");

        // A new version, or the deletion, of a file that a program has open for writing.
        a.write("film.mp4", "a new version");
        a.settle();
        let mut open = OpenOptions::new().append(true).open(b.at("film.mp4")).unwrap();
        b.run().unwrap();
        b.wait_for_downloads();
        assert!(b.run().unwrap().report.again);
        assert_eq!(b.read("film.mp4"), "first half, second half");
        open.write_all(b", and more").unwrap();
        drop(open);
        b.settle();
        a.settle();
        assert_eq!(a.read("film.mp4"), "first half, second half, and more");
        let kept = setup.everything_stored();
        assert!(kept.contains(&b"a new version"[..]));

        a.settle();
        b.settle();
        a.rm("film.mp4");
        a.settle();
        let mut open = OpenOptions::new().append(true).open(b.at("film.mp4")).unwrap();
        assert!(b.run().unwrap().report.again);
        open.write_all(b"!").unwrap();
        drop(open);
        b.settle();
        a.settle();
        // It was deleted there, but there was something new in it here.
        assert_eq!(a.read("film.mp4"), b.read("film.mp4"));
        assert!(b.read("film.mp4").ends_with('!'));
        b.assert_tidy();
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn unusual_things_stay_out_and_stay_there(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        let outside = a.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("private.txt"), "not for the drive").unwrap();
        a.mkdir("Work");
        a.mkdir("Closed");
        for name in ["Work/plan.txt", "Closed/secret.txt", "linked.txt"] {
            a.write(name, name);
        }
        a.settle();
        b.settle();

        // Links, a pipe, a name that is no text.
        symlink(&outside, a.at("Work/link")).unwrap();
        symlink(outside.join("private.txt"), a.at("private.txt")).unwrap();
        symlink(a.drive(), a.at("Work/round")).unwrap();
        assert!(Command::new("mkfifo").arg(a.at("pipe")).status().unwrap().success());
        fs::write(a.drive().join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), "x").unwrap();
        // A hard link is a file like any other.
        fs::hard_link(a.at("linked.txt"), a.at("same.txt")).unwrap();
        a.settle();
        let why = |a: &Place| {
            let mut left: Vec<_> = a.with(|mirror| mirror.left_out()).into_iter().map(|(_, why)| why).collect();
            left.sort();
            left
        };
        assert_eq!(why(&a), [LeftOut::Link, LeftOut::Link, LeftOut::Link, LeftOut::Special, LeftOut::NoText]);
        let names = ["Closed", "Work", "linked.txt", "plan.txt", "same.txt", "secret.txt"];
        assert_eq!(setup.names(), names);

        // What was synced and is now behind a link, or cannot be read, was not deleted.
        fs::rename(a.at("Work"), a.dir.path().join("Work")).unwrap();
        symlink(a.dir.path().join("Work"), a.at("Work")).unwrap();
        let is_root = fs::metadata("/proc/self").unwrap().uid() == 0;
        fs::set_permissions(a.at("Closed"), fs::Permissions::from_mode(0o0)).unwrap();
        a.settle();
        assert_eq!(setup.names(), names);
        if !is_root {
            assert!(why(&a).contains(&LeftOut::NotReadable));
        }
        // A new version for something behind the link must not reach the other side of it.
        b.write("Work/plan.txt", "a new plan");
        b.settle();
        let done = a.run().unwrap();
        a.wait_for_downloads();
        assert!(done.report.again);
        a.run().unwrap();
        assert_eq!(fs::read(a.dir.path().join("Work/plan.txt")).unwrap(), b"Work/plan.txt");
        fs::set_permissions(a.at("Closed"), fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_file(a.at("Work")).unwrap();
        fs::rename(a.dir.path().join("Work"), a.at("Work")).unwrap();
        a.settle();
        assert_eq!(a.read("Work/plan.txt"), "a new plan");

        // A stored file cannot take the place of a link.
        b.write("private.txt", "from the other computer");
        b.settle();
        a.run().unwrap();
        a.wait_for_downloads();
        let problems = a.run().unwrap().report.problems;
        assert!(problems[0].contains("something that is not synced has this name"), "{problems:?}");
        assert_eq!(fs::read(outside.join("private.txt")).unwrap(), b"not for the drive");
        a.rm("private.txt");
        a.settle();
        assert_eq!(a.read("private.txt"), "from the other computer");

        // A folder that is deleted elsewhere goes to the trash with what is never stored. One with another
        // synced folder in it, say, stays, and the person hears why.
        a.write("Work/draft.txt~", "only here");
        a.mkdir(&format!("Closed/{HIDDEN}"));
        a.write("Closed/secret.txt~", "x");
        b.settle();
        if has_desktop() {
            // It takes nothing but files.
            for name in ["link", "round"] {
                fs::remove_file(a.at("Work").join(name)).unwrap();
            }
        }
        for name in ["Work", "Closed"] {
            fs::remove_dir_all(b.at(name)).unwrap();
        }
        b.settle();
        for _ in 0..2 {
            let problems = a.settle_with_problems();
            assert_eq!(problems, ["could not remove Closed: there is something in it that is not stored"]);
        }
        assert_eq!(setup.names(), ["linked.txt", "private.txt", "same.txt"]);
        assert!(!a.at("Work").exists() && a.at("Closed/secret.txt~").exists());
        let trashed = a.dir.path().join("share/Trash/files");
        if has_desktop() {
            assert_eq!(fs::read(trashed.join("draft.txt~")).unwrap(), b"only here");
        } else {
            assert_eq!(fs::read(trashed.join("Work/draft.txt~")).unwrap(), b"only here");
            assert!(fs::symlink_metadata(trashed.join("Work/link")).unwrap().is_symlink());
        }
        assert!(fs::metadata(a.at("pipe")).unwrap().file_type().is_fifo());
        assert_eq!(fs::read_dir(&outside).unwrap().count(), 1);

        fs::remove_dir_all(a.at("Closed")).unwrap();

        // Something without a name that is text was never stored, so its folder stays with it.
        a.mkdir("Odd");
        a.write("Odd/a.txt", "a");
        a.settle();
        b.settle();
        fs::write(a.at("Odd").join(std::ffi::OsStr::from_bytes(b"caf\xe9.txt")), "only here").unwrap();
        fs::remove_dir_all(b.at("Odd")).unwrap();
        b.settle();
        assert!(a.settle_with_problems().iter().any(|line| line.contains("could not remove Odd")));
        assert_eq!(fs::read_dir(a.at("Odd")).unwrap().count(), 1);

        // Known, and now with a name that is no text.
        fs::rename(a.at("same.txt"), a.drive().join(std::ffi::OsStr::from_bytes(b"s\xe9.txt"))).unwrap();
        a.settle_with_problems();
        assert_eq!(setup.names(), ["linked.txt", "private.txt", "same.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn names_that_other_computers_cannot_have(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        // As on a Windows PC, which cannot show all of them.
        let pc = Device::new(&setup.vault);
        let long = "語".repeat(85);
        let names = ["10:30.txt", "Report.txt", "report.txt", "a\\b.txt", "dot.", "new\nline", "con", &long];
        for name in names {
            a.write(name, format!("this is {name}"));
        }
        a.settle();
        pc.settle();
        b.settle();
        assert_eq!(setup.names().len(), names.len());
        assert_eq!(b.paths().len(), names.len());
        for (path, text) in b.files() {
            let text = String::from_utf8(text).unwrap();
            assert!(names.iter().any(|name| text == format!("this is {name}")), "{path:?}");
        }
        assert!(b.at("10_30.txt").exists());

        // Saved again here in each way, and there. The names here stay, and there are no copies.
        for name in names {
            a.write(".goutputstream-1", format!("new {name}"));
            a.mv(".goutputstream-1", name);
        }
        a.settle();
        b.settle();
        b.write("10_30.txt", "edited there");
        b.settle();
        a.settle();
        assert_eq!(a.read("10:30.txt"), "edited there");
        let mut sorted: Vec<String> = names.iter().map(ToString::to_string).collect();
        sorted.sort();
        assert_eq!(a.paths(), sorted);
        assert_eq!(setup.names(), sorted);
        a.stop();
        fs::remove_dir_all(a.state()).unwrap();
        // Also when all notes are lost.
        a.start();
        a.settle();
        assert_eq!((a.paths(), setup.names()), (sorted.clone(), sorted));
        assert_eq!(setup.versions("10:30.txt"), 2);

        // Very deep folders.
        let mut deep = a.drive();
        for _ in 0..10 {
            deep.push("d".repeat(200));
        }
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("deep.txt"), "deep").unwrap();
        a.settle();
        b.settle();
        assert_eq!(b.files().into_values().filter(|text| text == b"deep").count(), 1);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn changes_in_two_places_keep_both(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.write("plan.txt", "start");
        a.mkdir("A");
        a.mkdir("B");
        a.settle();
        b.settle();
        a.write("plan.txt", "from a");
        a.settle();
        // What the server got counts from then on, in whole seconds.
        sleep(Duration::from_millis(1100));
        b.write("plan.txt", "from b, which is newer");
        b.settle();
        a.settle();
        assert_eq!((a.read("plan.txt"), b.read("plan.txt")), (b.read("plan.txt"), "from b, which is newer".into()));
        assert!(setup.everything_stored().contains(&b"from a"[..]));

        // The same name at the same time, and each other's place.
        a.write("new.txt", "a's");
        b.write("new.txt", "b's");
        a.mv("A", "B/A");
        b.mv("B", "A/B");
        for place in [&a, &b, &a, &b] {
            place.settle();
        }
        assert_eq!(a.files(), b.files());
        let kept = setup.everything_stored();
        assert!(kept.contains(&b"a's"[..]) && kept.contains(&b"b's"[..]));

        // Two files change places.
        a.settle();
        a.write("one", "1");
        a.write("two", "2");
        a.settle();
        a.mv("one", "x");
        a.mv("two", "one");
        a.mv("x", "two");
        a.settle();
        b.settle();
        assert_eq!((b.read("one"), b.read("two")), ("2".into(), "1".into()));
        assert_eq!((setup.contents_from("one"), setup.contents_from("two")), (1, 1));
        // One takes the place of another.
        a.mv("one", "two");
        a.settle();
        b.settle();
        assert_eq!((b.read("two"), b.at("one").exists()), ("2".into(), false));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn folders_can_be_left_out(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.mkdir("Films/Old");
        a.mkdir("Letters");
        a.write("Films/Old/film.mp4", vec![7; 100_000]);
        a.write("Films/film.mp4", vec![8; 50_000]);
        a.write("Letters/a.txt", "a");
        a.settle();
        b.settle();
        let films = setup.id_of("Films");
        let (nodes, _) = setup.vault.list().unwrap();
        assert_eq!(needed(&nodes, &HashSet::new()), 25 * 4096 + 13 * 4096 + 4096);
        assert_eq!(needed(&nodes, &HashSet::from([films])), 4096);

        let choose = |hidden: HashSet<Uuid>| *b.hidden.borrow_mut() = hidden;
        // Not while something in it is only here.
        b.write("Films/new.mp4", "new");
        let open = OpenOptions::new().append(true).open(b.at("Films/new.mp4")).unwrap();
        choose(HashSet::from([films]));
        let done = b.run().unwrap();
        assert!(done.report.problems[0].contains("not uploaded yet"), "{:?}", done.report);
        assert!(b.at("Films/new.mp4").exists());
        drop(open);
        for _ in 0..3 {
            b.run().unwrap();
        }
        assert_eq!(b.paths(), ["Letters/", "Letters/a.txt"]);
        assert!(b.trash().is_empty());
        assert_eq!(setup.names().len(), 7);
        a.settle();
        assert_eq!(a.read("Films/new.mp4"), "new");
        choose(HashSet::new());
        b.settle();
        assert_eq!(b.files(), a.files());
        b.assert_tidy();
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_large_upload_can_be_interrupted_and_goes_on(pool: PgPool) {
    with_server(pool, |setup| {
        let a = setup.place();
        let big: Vec<u8> = (0..40 * MIB).map(|i| (i / 7 % 253) as u8).collect();
        a.write("big", &big);
        let stopper = a.with(|mirror| mirror.stopper());
        let other = stopper.clone();
        let wait = std::thread::spawn(move || {
            sleep(Duration::from_millis(700));
            other.store(true, std::sync::atomic::Ordering::Release);
            Instant::now()
        });
        let err = a.run().unwrap_err();
        assert!(err.is::<Interrupted>(), "{err:#}");
        assert!(wait.join().unwrap().elapsed() < Duration::from_secs(3));
        assert!(setup.names().is_empty());
        stopper.store(false, std::sync::atomic::Ordering::Release);
        a.settle();
        assert!(setup.stored(setup.id_of("big")) == big);
    })
    .await;
}

const REMEMBER: &str = "CREATE TABLE then_nodes AS SELECT * FROM nodes;
    CREATE TABLE then_chunks AS SELECT * FROM file_chunks;";
/// As if a backup from the time of [`REMEMBER`] was put back.
const PUT_BACK: &str = "DELETE FROM node_versions; DELETE FROM file_chunks;
    DELETE FROM nodes WHERE id NOT IN (SELECT id FROM then_nodes);
    UPDATE nodes n SET parent_id = t.parent_id, version = t.version, encrypted_meta = t.encrypted_meta,
        updated_at = t.updated_at, contents_at = t.contents_at, deleted_at = t.deleted_at
        FROM then_nodes t WHERE t.id = n.id;
    INSERT INTO file_chunks SELECT * FROM then_chunks;";

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn nothing_happens_after_the_server_went_back(pool: PgPool) {
    with_server(pool, |setup| {
        let a = setup.place();
        a.write("old.txt", "old");
        a.write("plan.txt", "plan 1");
        a.settle();
        setup.sql(REMEMBER);
        a.write("plan.txt", "plan 2");
        a.write("new.txt", "made after the backup");
        a.rm("old.txt");
        a.settle();
        let before = a.files();
        setup.sql(PUT_BACK);

        a.write("while waiting.txt", "x");
        for _ in 0..2 {
            let done = a.run().unwrap();
            assert!(done.older_copy);
            assert!(done.report.problems[0].contains("went backwards"));
        }
        a.rm("while waiting.txt");
        assert_eq!((a.files(), setup.names().len()), (before.clone(), 2));
        // Also after a restart.
        a.stop();
        a.start();
        assert!(a.run().unwrap().older_copy);

        a.with(Mirror::accept_older);
        a.settle();
        let after = a.files();
        assert_eq!(after["plan.txt"], b"plan 2");
        assert_eq!(after["new.txt"], b"made after the backup");
        assert_eq!(setup.stored(setup.id_of("plan.txt")), b"plan 2");
        assert_eq!(setup.stored(setup.id_of("new.txt")), b"made after the backup");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn leaving_out_a_folder_after_the_server_went_back_loses_nothing(pool: PgPool) {
    with_server(pool, |setup| {
        let a = setup.place();
        a.mkdir("Work");
        a.write("Work/plan.txt", "plan 1");
        a.write("Work/same.txt", "same");
        a.settle();
        setup.sql(REMEMBER);
        a.write("Work/plan.txt", "plan 2");
        a.write("Work/new.txt", "made after the backup");
        a.settle();
        setup.sql(PUT_BACK);
        assert!(a.run().unwrap().older_copy);
        *a.hidden.borrow_mut() = HashSet::from([setup.id_of("Work")]);
        a.with(Mirror::accept_older);
        a.settle();
        assert!(a.paths().is_empty(), "{:?}", a.paths());
        assert_eq!(setup.stored(setup.id_of("plan.txt")), b"plan 2");
        assert_eq!(setup.stored(setup.id_of("new.txt")), b"made after the backup");

        // Left out for long, and what is newer here was in it at the time of the backup.
        let b = setup.place();
        *b.hidden.borrow_mut() = a.hidden.borrow().clone();
        b.settle();
        a.hidden.borrow_mut().clear();
        a.settle();
        setup.sql("DROP TABLE then_nodes; DROP TABLE then_chunks;");
        setup.sql(REMEMBER);
        a.mv("Work/same.txt", "same.txt");
        a.write("same.txt", "newer than the backup");
        a.settle();
        b.settle();
        assert_eq!(b.read("same.txt"), "newer than the backup");
        setup.sql(PUT_BACK);
        assert!(b.run().unwrap().older_copy);
        b.with(Mirror::accept_older);
        b.settle();
        assert_eq!(b.paths(), ["same.txt"]);
        assert_eq!(b.read("same.txt"), "newer than the backup");
        assert_eq!(setup.stored(setup.id_of("same.txt")), b"newer than the backup");
        // The other one has stored it again already, so this one has nothing to ask.
        a.settle();
        assert_eq!(a.read("same.txt"), "newer than the backup");
        a.mv("same.txt", "Work/same.txt");
        a.settle();

        // Deleted elsewhere, and nobody has said yet what should become of it here.
        a.hidden.borrow_mut().clear();
        a.settle();
        for n in 0..30 {
            a.write(&format!("Work/{n}.txt"), format!("{n}"));
        }
        a.settle();
        let pc = Device::new(&setup.vault);
        pc.settle();
        for n in 0..30 {
            pc.delete(&format!("Work/{n}.txt"));
        }
        let mut guard = drive_sync::delete_guard::DeleteGuard::memory();
        guard.approve(pc.deleted.borrow().iter().copied()).unwrap();
        let engine = drive_sync::engine::Engine { vault: &setup.vault, folder: &pc };
        engine.sync_with(&mut pc.deleted.borrow_mut(), &guard, &HashSet::new()).unwrap();
        assert_eq!(setup.names().len(), 4);
        *a.hidden.borrow_mut() = HashSet::from([setup.id_of("Work")]);
        let done = a.run().unwrap();
        assert!(done.report.held_deletions.is_some_and(|held| held.elsewhere));
        assert!(done.report.problems[0].contains("cannot hide Work"), "{:?}", done.report.problems);
        assert_eq!(a.files().len(), 33);
        a.with(|mirror| mirror.answer(Answer::RemoveHere)).unwrap();
        for _ in 0..4 {
            a.run().unwrap();
        }
        assert!(a.paths().is_empty());
        assert_eq!((a.trash().len(), setup.names().len()), (30, 4));
    })
    .await;
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        ((self.0 >> 33) as usize) % end
    }
}

/// What a person does with a folder, at random. Returns the contents that must not be lost any more, and
/// those that may be, because they were replaced or deleted before they were ever synced.
fn something(place: &Place, rng: &mut Rng, step: &str, expected: &mut HashSet<Vec<u8>>) {
    let (dirs, files): (Vec<String>, Vec<String>) =
        place.paths().into_iter().partition(|path| path.ends_with('/'));
    let some_dir = |rng: &mut Rng| match rng.below(dirs.len() + 1) {
        0 => String::new(),
        n => dirs[n - 1].clone(),
    };
    let forget = |expected: &mut HashSet<Vec<u8>>, path: &str| {
        if let Ok(old) = fs::read(place.at(path)) {
            expected.remove(&old);
        }
    };
    let text = format!("step {step}").into_bytes();
    match rng.below(9) {
        0 => drop(fs::create_dir(place.at(&format!("{}dir{}", some_dir(rng), rng.below(6))))),
        way @ 1..=4 => {
            let path = format!("{}file{}", some_dir(rng), rng.below(8));
            forget(expected, &path);
            let aside = place.at(".goutputstream-Q");
            let saved = match way {
                // Written over, or a new file in its place, or that with a backup.
                1 | 2 => fs::write(place.at(&path), &text),
                3 => fs::write(&aside, &text).and_then(|()| fs::rename(&aside, place.at(&path))),
                _ => {
                    let _ = fs::rename(place.at(&path), place.at(&format!("{path}~")));
                    fs::write(place.at(&path), &text)
                }
            };
            if saved.is_ok() {
                expected.insert(text);
            }
        }
        5 | 6 if !files.is_empty() || !dirs.is_empty() => {
            let all: Vec<&String> = files.iter().chain(&dirs).filter(|path| !path.ends_with('~')).collect();
            if !all.is_empty() {
                let from = all[rng.below(all.len())].trim_end_matches('/');
                let to = format!("{}moved{step}", some_dir(rng)).replace(' ', "-");
                let _ = fs::rename(place.at(from), place.at(&to));
            }
        }
        7 if !files.is_empty() => {
            let path = &files[rng.below(files.len())];
            forget(expected, path);
            let _ = fs::remove_file(place.at(path));
        }
        _ => {}
    }
}

fn settle_all(places: &[&Place], what: &str) {
    for _ in 0..15 {
        let quiet = places.iter().fold(true, |quiet, place| {
            let done = place.run().unwrap();
            assert!(done.report.problems.is_empty(), "{what}: {:?}", done.report);
            // With this few files, deleting some is often deleting many.
            if let Some(held) = &done.report.held_deletions {
                let answer = if held.elsewhere { Answer::RemoveHere } else { Answer::DeleteEverywhere };
                place.with(|mirror| mirror.answer(answer)).unwrap();
            }
            place.wait_for_downloads();
            quiet && !done.report.again && done.report.activity.is_empty() && done.report.held_deletions.is_none()
        });
        if quiet {
            return;
        }
    }
    panic!("{what}: never settled");
}

/// Files that are nothing but a program's backup copies are not synced.
fn synced_files(place: &Place) -> BTreeMap<String, Vec<u8>> {
    place.files().into_iter().filter(|(path, _)| !path.ends_with('~')).collect()
}

fn check_nothing_is_lost(setup: &Setup, places: &[&Place], expected: &HashSet<Vec<u8>>, what: &str) {
    let contents = |place: &Place| {
        let mut all: Vec<Vec<u8>> = synced_files(place).into_values().collect();
        all.sort();
        all
    };
    for other in &places[1..] {
        assert_eq!(contents(places[0]), contents(other), "{what}: the folders differ");
    }
    let mut there: HashSet<Vec<u8>> = contents(places[0]).into_iter().collect();
    if !expected.is_subset(&there) {
        there.extend(setup.everything_stored());
    }
    for text in expected {
        assert!(there.contains(text), "{what}: lost {}", String::from_utf8_lossy(text));
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn random_changes_in_two_folders_lose_nothing(pool: PgPool) {
    with_server(pool, |setup| {
        // Set OPS_RANDOM_SEED to repeat a failure or to try others.
        let seed = std::env::var("OPS_RANDOM_SEED").map_or(1, |s| s.parse().unwrap());
        let mut rng = Rng(seed);
        let (a, b) = (setup.place(), setup.place());
        let mut expected = HashSet::new();
        for step in 0..160 {
            let place = if rng.below(2) == 0 { &a } else { &b };
            if rng.below(8) == 0 {
                let done = place.run().unwrap();
                assert!(done.report.problems.is_empty(), "seed {seed}: {:?}", done.report);
            } else {
                something(place, &mut rng, &format!("{step} seed {seed}"), &mut expected);
            }
            if step % 40 == 39 {
                settle_all(&[&a, &b], &format!("seed {seed}"));
            }
        }
        check_nothing_is_lost(&setup, &[&a, &b], &expected, &format!("seed {seed}"));
        a.assert_tidy();
        b.assert_tidy();
    })
    .await;
}

/// Not a test: the program that the following ones cut off. It syncs one folder until all is done.
#[test]
#[ignore = "used by other tests"]
fn the_program_to_cut_off() {
    let Ok(url) = std::env::var("CUT_OFF_URL") else { return };
    let dir = PathBuf::from(std::env::var_os("CUT_OFF_DIR").unwrap());
    let vault = Arc::new(Vault::unlock(&url, "token", "pw").unwrap());
    let local =
        Local::open(&dir.join("OpsDesk Drive"), &vault.fingerprint(), &dir.join("state"), bin(dir.join("share")), || {});
    let mut mirror = Mirror::connect(local.unwrap(), vault, || {}).map_err(|(_, err)| err).unwrap();
    println!("ready");
    for _ in 0..12 {
        let Ok(done) = mirror.run(&Mirror::rules([]), &HashSet::new(), |_| {}) else { continue };
        if !done.report.again && done.report.activity.is_empty() {
            println!("done");
            return;
        }
        while mirror.downloading().files > 0 {
            sleep(Duration::from_millis(2));
        }
    }
}

fn program(setup: &Setup, place: &Place, before: &[&str]) -> Command {
    let me = std::env::current_exe().unwrap();
    let mut words: Vec<&std::ffi::OsStr> = before.iter().map(std::ffi::OsStr::new).collect();
    words.push(me.as_os_str());
    let mut command = Command::new(words[0]);
    command.args(&words[1..]).args(["--exact", "the_program_to_cut_off", "--ignored", "--nocapture"]);
    command.env("CUT_OFF_URL", &setup.url).env("CUT_OFF_DIR", place.dir.path());
    command.stdout(Stdio::piped()).stderr(Stdio::null());
    command
}

/// Some changes on both sides that need every kind of step: new, changed, renamed, moved, deleted. What
/// `b` does is stored by the end of it. `a` is the one that is cut off.
fn work_for(round: usize, a: &Place, b: &Place, expected: &mut HashSet<Vec<u8>>) {
    for n in 0..5 {
        let (theirs, ours) = (format!("round {round} from b {n}"), format!("round {round} from a {n}"));
        b.write(&format!("{n}.txt"), &theirs);
        let path = format!("a{n}.txt");
        // Perhaps it never got further than this folder.
        if let Ok(before) = fs::read(a.at(&path)) {
            expected.remove(&before);
        }
        a.write(&path, &ours);
        expected.extend([theirs.into_bytes(), ours.into_bytes()]);
    }
    b.mkdir(&format!("dir{round}"));
    b.write(&format!("dir{round}/big"), vec![round as u8; 3 * MIB]);
    if round > 0 {
        b.mv(&format!("dir{}", round - 1), &format!("moved{round}"));
        b.rm(&format!("moved{round}/big"));
        a.rm("a0.txt");
        expected.remove(format!("round {round} from a 0").as_bytes());
    }
    b.settle();
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn killed_at_any_moment_it_goes_on_without_loss(pool: PgPool) {
    with_server(pool, |setup| {
        let (a, b) = (setup.place(), setup.place());
        a.stop();
        let mut expected = HashSet::new();
        let mut rng = Rng(7);
        let mut cut = 0;
        for round in 0..12 {
            work_for(round, &a, &b, &mut expected);
            for _ in 0..4 {
                let mut child = program(&setup, &a, &[]).spawn().unwrap();
                let mut told = [0; 6];
                // What the test runner says comes first.
                let mut out = child.stdout.take().unwrap();
                let mut said = Vec::new();
                while !String::from_utf8_lossy(&said).contains("ready") && out.read(&mut told).unwrap_or(0) > 0 {
                    said.extend_from_slice(&told);
                    told = [0; 6];
                }
                sleep(Duration::from_millis(rng.below(400) as u64));
                let _ = child.kill();
                cut += usize::from(child.wait().unwrap().signal().is_some());
            }
        }
        assert!(cut > 20, "only {cut} were cut off in the middle");
        a.start();
        settle_all(&[&a, &b], "killed");
        check_nothing_is_lost(&setup, &[&a, &b], &expected, "killed");
        a.assert_tidy();
    })
    .await;
}

/// Ends the program at, or lets it fail at, the first, second, third… time that it asks Linux for one kind of
/// thing.
fn at_each_step(setup: &Setup, calls: &[&str], what: &[&str]) {
    if Command::new("strace").arg("-V").output().is_err() {
        panic!("this needs strace");
    }
    let (a, b) = (setup.place(), setup.place());
    a.stop();
    let mut expected = HashSet::new();
    let mut round = 0;
    let mut reached = BTreeMap::new();
    for call in calls {
        for how in what {
            for when in 1..=40 {
                work_for(round, &a, &b, &mut expected);
                round += 1;
                let inject = format!("inject={call}:{how}:when={when}");
                let log = a.dir.path().join("strace");
                let trace = ["strace", "-f", "-qq", "-o", log.to_str().unwrap(), "-e", &format!("trace={call}"), "-e", &inject];
                program(setup, &a, &trace).output().unwrap();
                let log = fs::read_to_string(&log).unwrap_or_default();
                // Beyond the last one, there is nothing more to cut.
                if !log.contains("INJECTED") && !log.contains("killed by") {
                    break;
                }
                *reached.entry(format!("{call} {how}")).or_insert(0) += 1;
            }
        }
    }
    println!("{reached:?}");
    assert!(reached.len() >= calls.len() * what.len() / 2, "{reached:?}");
    a.start();
    settle_all(&[&a, &b], "each step");
    check_nothing_is_lost(setup, &[&a, &b], &expected, "each step");
    a.assert_tidy();
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and strace"]
async fn cut_off_at_each_step_of_moving_files(pool: PgPool) {
    with_server(pool, |setup| at_each_step(&setup, &["renameat2", "unlinkat"], &["signal=KILL"])).await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and strace"]
async fn cut_off_at_each_step_of_writing(pool: PgPool) {
    with_server(pool, |setup| at_each_step(&setup, &["fsync", "fdatasync", "pwrite64", "fchmod"], &["signal=KILL"]))
        .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and strace"]
async fn a_full_disk_loses_nothing(pool: PgPool) {
    with_server(pool, |setup| {
        at_each_step(&setup, &["renameat2", "pwrite64", "fsync", "fallocate"], &["error=ENOSPC"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and strace"]
async fn a_failing_disk_loses_nothing(pool: PgPool) {
    with_server(pool, |setup| at_each_step(&setup, &["renameat2", "pwrite64", "openat2", "statx"], &["error=EIO"])).await;
}
