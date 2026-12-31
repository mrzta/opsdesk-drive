//! Two devices syncing through a real server. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync -- --ignored`
#![cfg(not(windows))]

mod common;

use std::{
    collections::HashSet,
    path::Path,
    sync::Arc,
};

use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::{
    delete_guard::DeleteGuard,
    engine::{Engine, Report},
    ignore::Rules,
    leave::{only_here, remove_stored},
    vault::Vault,
};
use sqlx::PgPool;
use uuid::Uuid;

use common::Device;

const MIB: usize = 1024 * 1024;

struct Setup {
    url: String,
    vault: Arc<Vault>,
    app: Arc<DriveClient>,
    a: Device,
    b: Device,
    _data: tempfile::TempDir,
    pool: PgPool,
    rt: tokio::runtime::Handle,
}

impl Setup {
    /// Something that only the server's owner can do.
    fn sql(&self, statements: &'static str) {
        self.rt.block_on(sqlx::raw_sql(statements).execute(&self.pool)).unwrap();
    }

    /// One run of `device`, with the answers in `guard`.
    fn run(&self, device: &Device, guard: &DeleteGuard, went_back: bool) -> Report {
        self.run_without(&HashSet::new(), device, guard, went_back)
    }

    /// Like [`Self::run`], with these folders left out on `device`.
    fn run_without(&self, hidden: &HashSet<Uuid>, device: &Device, guard: &DeleteGuard, went_back: bool) -> Report {
        device.take_deleted_meanwhile();
        let engine = Engine { vault: &self.vault, folder: device };
        let mut deleted = device.deleted.borrow_mut();
        let listed = self.vault.list().unwrap();
        engine.sync_restored(listed, &mut deleted, guard, hidden, &Rules::default(), went_back).unwrap()
    }

    /// The folder called `name` on the server.
    fn stored_folder(&self, name: &str) -> Uuid {
        let nodes = self.vault.list().unwrap().0;
        nodes.into_values().find(|node| node.is_dir() && node.name == name).unwrap().id
    }
}

/// Run `test` against a fresh vault, with a server on a real port.
async fn with_server(pool: PgPool, test: impl FnOnce(Setup) + Send + 'static) {
    let data = tempfile::tempdir().unwrap();
    let rt = tokio::runtime::Handle::current();
    let router = build_router(AppState {
        pool: pool.clone().into(),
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
            pool,
            rt,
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
    with_server(pool, |Setup { vault, a, b, app, _data, .. }| {
        a.write("note.txt", b"one");
        a.write("other.txt", b"other");
        a.settle();
        b.settle();

        // Edited in two places: one file, showing the newest save, with the other in its history.
        let note = vault.list().unwrap().0.into_values().find(|n| n.name == "note.txt").unwrap();
        let history = || {
            let mut seen = Vec::new();
            for old in app.list_versions(note.id.to_string()).unwrap() {
                app.restore_version(note.id.to_string(), old.version).unwrap();
                a.settle();
                seen.push(a.read("note.txt"));
            }
            seen
        };
        for (b_saved_at, shown, kept) in [
            (i64::MAX, b"from b".to_vec(), b"from a".to_vec()),
            (0, b"from a".to_vec(), b"from b".to_vec()),
        ] {
            a.write("note.txt", b"from a");
            b.write("note.txt", b"from b");
            b.saved_at.set(b_saved_at);
            a.settle();
            b.settle();
            a.settle();
            for device in [&a, &b] {
                assert_eq!(device.paths(), ["note.txt", "other.txt"]);
                assert_eq!(device.read("note.txt"), shown);
            }
            assert!(history().contains(&kept));
            b.settle();
        }
        b.saved_at.set(i64::MAX);

        // Renamed there as well: still one file, under its new name.
        a.write("note.txt", b"a again");
        a.mv("note.txt", "minutes.txt");
        b.write("note.txt", b"b again");
        a.settle();
        b.settle();
        a.settle();
        for device in [&a, &b] {
            assert_eq!(device.paths(), ["minutes.txt", "other.txt"]);
            assert_eq!(device.read("minutes.txt"), b"b again");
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
        assert_eq!(vault.list().unwrap().0.len(), 2);

        // Saved again while uploading: only the final contents are stored.
        a.write("draft.txt", b"half written");
        *a.edit_on_open.borrow_mut() = Some("draft.txt".into());
        assert!(a.sync().again);
        assert_eq!(vault.list().unwrap().0.len(), 2);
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
        let names = ["a:b.txt", "same.txt", "same.txt", "../escape.txt", "CON"];
        for (name, contents) in names.iter().zip(["a:b.txt", "one", "two", "", "CON"]) {
            let id = Uuid::new_v4();
            let put = vault.put_file(id, None, 1, name, contents.as_bytes(), || true);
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
        assert_eq!(vault.list().unwrap().0.len(), 7);
        assert_eq!(a.paths().len(), 7);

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
    let keys = pool.clone();
    with_server(pool, move |Setup { url, .. }| {
        // An account needs a server without a vault.
        tokio::runtime::Handle::current()
            .block_on(sqlx::query("DELETE FROM key_store").execute(&keys))
            .unwrap();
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

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn saving_by_replacing_the_file_keeps_its_history(pool: PgPool) {
    with_server(pool, |Setup { vault, a, b, .. }| {
        a.write("doc.txt", b"first");
        a.settle();
        b.settle();
        let id = a.items.borrow()[Path::new("doc.txt")].tag.clone().unwrap().id;

        a.mv("doc.txt", "doc.txt.tmp");
        a.write("doc.txt", b"second");
        a.delete("doc.txt.tmp");
        a.settle();
        assert_eq!(vault.list().unwrap().0.len(), 1);
        assert_eq!(vault.node(id).unwrap().version, 2);
        b.settle();
        assert_eq!(b.paths(), ["doc.txt"]);
        assert_eq!(b.read("doc.txt"), b"second");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn overwriting_a_file_makes_a_new_version(pool: PgPool) {
    with_server(pool, |Setup { vault, a, b, .. }| {
        a.write("doc.txt", b"first");
        a.settle();
        b.settle();
        let id = a.items.borrow()[Path::new("doc.txt")].tag.clone().unwrap().id;

        a.overwrite("doc.txt", b"second");
        a.settle();
        assert_eq!(vault.list().unwrap().0.len(), 1);
        assert_eq!(vault.node(id).unwrap().version, 2);

        // Changed on the other device as well, or stored under the same name by both: one file.
        b.overwrite("doc.txt", b"from b");
        a.write("new.txt", b"new on a");
        b.write("new.txt", b"new on b");
        a.settle();
        b.settle();
        a.settle();
        for device in [&a, &b] {
            assert_eq!(device.paths(), ["doc.txt", "new.txt"]);
            assert_eq!(device.read("doc.txt"), b"from b");
            assert_eq!(device.read("new.txt"), b"new on b");
        }

        // The same file stored twice under one name: the spare one goes to the trash.
        for _ in 0..2 {
            vault.put_file(Uuid::new_v4(), None, 1, "twin.txt", &b"twin"[..], || true).unwrap();
        }
        a.settle();
        b.settle();
        for device in [&a, &b] {
            assert_eq!(device.paths(), ["doc.txt", "new.txt", "twin.txt"]);
        }

        // Of two photos, the one that is in an album stays, whichever was first.
        let italy = drive_core::Marks { albums: vec!["Italy".to_string()], ..Default::default() };
        for (id, marks) in [(1, Default::default()), (u128::MAX, italy)] {
            let id = Uuid::from_u128(id);
            vault.put_file_resumable(id, None, 1, "photo.jpg", marks, &b"photo"[..], || true, None).unwrap();
        }
        a.settle();
        let photos: Vec<_> = vault.list().unwrap().0.into_values().filter(|node| node.name == "photo.jpg").collect();
        assert_eq!(photos.len(), 1);
        assert_eq!(photos[0].marks().albums, ["Italy"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn case_and_windows_forms_keep_stored_names(pool: PgPool) {
    with_server(pool, |Setup { vault, a, b, _data, .. }| {
        let put = |id: u128, name: &str| {
            let id = Uuid::from_u128(id);
            vault.put_file(id, None, 1, name, name.as_bytes(), || true).unwrap();
        };
        let stored = || {
            let nodes = vault.list().unwrap().0;
            let mut names: Vec<String> = nodes.into_values().map(|n| n.name).collect();
            names.sort();
            names
        };
        put(1, "Same.txt");
        put(2, "same.txt");
        put(3, "a:b.txt");
        a.settle();
        b.settle();
        assert_eq!(a.paths(), ["Same.txt", "a_b.txt", "same (2).txt"]);

        // Saved by writing a new file and deleting the old one.
        a.mv("a_b.txt", "a_b.txt.tmp");
        a.write("a_b.txt", b"saved");
        a.delete("a_b.txt.tmp");
        a.settle();
        assert_eq!(stored(), ["Same.txt", "a:b.txt", "same.txt"]);
        assert_eq!(vault.node(Uuid::from_u128(3)).unwrap().version, 2);

        // Renames that change only case, made on either device, for files and folders.
        a.mkdir("work");
        a.write("work/notes.txt", b"n");
        a.settle();
        b.settle();
        a.mv("work", "Work");
        a.settle();
        b.settle();
        b.mv("Work/notes.txt", "Work/Notes.txt");
        b.settle();
        a.settle();
        assert_eq!(a.paths(), b.paths());
        assert!(a.paths().contains(&"Work/Notes.txt".to_string()));
        assert_eq!(a.read("Work/Notes.txt"), b"n");
        assert_eq!(stored(), ["Notes.txt", "Same.txt", "Work", "a:b.txt", "same.txt"]);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn folders_moved_into_each_other_stay_reachable(pool: PgPool) {
    with_server(pool, |Setup { vault, a, b, _data, .. }| {
        a.mkdir("One");
        a.mkdir("Two");
        a.write("One/1.txt", b"1");
        a.write("Two/2.txt", b"2");
        a.settle();
        b.settle();

        // What both devices send if neither has heard of the other's move.
        let nodes = vault.list().unwrap().0;
        let find = |name: &str| nodes.values().find(|n| n.name == name).unwrap();
        let (one, two) = (find("One"), find("Two"));
        vault.relocate(one, Some(two.id), "One").unwrap();
        vault.relocate(two, Some(one.id), "Two").unwrap();

        a.settle();
        b.settle();
        a.settle();
        assert_eq!(a.paths().len(), 4);
        assert_eq!(a.paths(), b.paths());
        assert_eq!(vault.list().unwrap().0.values().filter(|n| n.parent.is_none()).count(), 1);
    })
    .await;
}

struct Rng(u64);

impl Rng {
    /// SplitMix64.
    fn below(&mut self, end: usize) -> usize {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        ((z ^ (z >> 31)) % end as u64) as usize
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn large_local_deletions_need_a_choice(pool: PgPool) {
    with_server(pool, |Setup { vault, a, .. }| {
        for n in 0..21 {
            a.write(&format!("f{n}.txt"), b"x");
        }
        a.settle();

        for n in 0..11 {
            a.delete(&format!("f{n}.txt"));
        }
        let first = {
            let engine = Engine {
                vault: &vault,
                folder: &a,
            };
            engine
                .sync_with(&mut a.deleted.borrow_mut(), &DeleteGuard::memory(), &HashSet::new())
                .unwrap()
        };
        let held = first.held_deletions.expect("half the files should be held");
        assert_eq!((held.deleted, held.total), (11, 21));
        assert_eq!(vault.list().unwrap().0.len(), 21);
        assert!(!a.paths().contains(&"f0.txt".to_string()));

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("delete-guard.json");
        let mut guard = DeleteGuard::load(file.clone());
        guard.approve(held.ids.iter().copied()).unwrap();
        drop(guard);
        let guard = DeleteGuard::load(file.clone());
        let second = {
            let engine = Engine {
                vault: &vault,
                folder: &a,
            };
            engine
                .sync_with(&mut a.deleted.borrow_mut(), &guard, &HashSet::new())
                .unwrap()
        };
        assert!(second.held_deletions.is_none());
        assert_eq!(vault.list().unwrap().0.len(), 10);
    })
    .await;
}

/// Three devices do random things and sync at random moments. Afterwards they must agree, and what
/// was written must still exist, unless a device that had it replaced or deleted it. Where another
/// device deleted or replaced a file without having seen the newest edit, that edit is in the trash
/// or the version history.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn random_changes_on_three_devices_lose_nothing(pool: PgPool) {
    with_server(pool, |Setup { vault, app, .. }| {
        // Set OPS_RANDOM_SEED to repeat a failure or to try others.
        let seed = std::env::var("OPS_RANDOM_SEED").map_or(1, |s| s.parse().unwrap());
        let mut rng = Rng(seed);
        let devices = [Device::new(&vault), Device::new(&vault), Device::new(&vault)];
        let mut expected: HashSet<Vec<u8>> = HashSet::new();
        let settle = || {
            let mut last = Vec::new();
            for _ in 0..12 {
                last.clear();
                let quiet = devices.iter().fold(true, |quiet, device| {
                    let report = device.sync();
                    last.push(format!("{report:?}"));
                    assert!(report.problems.is_empty(), "seed {seed}: {report:?}");
                    quiet && !report.again && report.activity.is_empty()
                });
                if quiet {
                    return;
                }
            }
            panic!("seed {seed}: never settled: {last:#?}");
        };

        for step in 0..250 {
            let device = &devices[rng.below(3)];
            let (files, dirs): (Vec<String>, Vec<String>) = device
                .paths()
                .into_iter()
                .partition(|p| !device.items.borrow()[Path::new(p)].is_dir);
            let some_dir = |rng: &mut Rng| match rng.below(dirs.len() + 1) {
                0 => String::new(),
                n => format!("{}/", dirs[n - 1]),
            };
            match rng.below(10) {
                0 => {
                    let path = format!("{}dir{}", some_dir(&mut rng), rng.below(6));
                    if !device.items.borrow().contains_key(Path::new(&path)) {
                        device.mkdir(&path);
                    }
                }
                1..=3 => {
                    let path = format!("{}file{}", some_dir(&mut rng), rng.below(8));
                    if files.contains(&path) {
                        match device.try_read(&path) {
                            Some(old) => expected.remove(&old),
                            None => continue,
                        };
                    }
                    let data = format!("step {step} seed {seed}").into_bytes();
                    device.write(&path, &data);
                    expected.insert(data);
                }
                4 | 5 => {
                    let all: Vec<&String> = files.iter().chain(&dirs).collect();
                    if !all.is_empty() {
                        let from = all[rng.below(all.len())].clone();
                        let to = format!("{}moved{step}", some_dir(&mut rng));
                        if !to.starts_with(&format!("{from}/")) {
                            device.mv(&from, &to);
                        }
                    }
                }
                6 if !files.is_empty() => {
                    let path = &files[rng.below(files.len())];
                    if let Some(old) = device.try_read(path) {
                        expected.remove(&old);
                        device.delete(path);
                    }
                }
                _ => drop(device.sync()),
            }
            if step % 50 == 49 {
                settle();
            }
        }
        settle();

        let [a, b, c] = &devices;
        // Two items with the same name in one folder may be numbered differently on each device.
        let tree = |device: &Device| {
            let items = device.items.borrow();
            let tree: Vec<_> = items.values().map(|e| e.tag.clone().expect("all are stored")).collect();
            let mut tree: Vec<_> = tree.iter().map(|t| (t.id, t.version, t.parent)).collect();
            tree.sort();
            tree
        };
        for other in [b, c] {
            let (one, two) = (tree(a), tree(other));
            let differ: Vec<_> = one
                .iter()
                .filter(|t| !two.contains(t))
                .chain(two.iter().filter(|t| !one.contains(t)))
                .map(|t| (t, vault.node(t.0).map(|n| (n.name, n.version, n.parent))))
                .collect();
            assert!(differ.is_empty(), "seed {seed}: devices differ: {differ:#?}");
        }
        assert_eq!(tree(a).len(), vault.list().unwrap().0.len(), "seed {seed}");
        let is_file = |p: &String| !a.items.borrow()[Path::new(p)].is_dir;
        let files: Vec<String> = a.paths().into_iter().filter(is_file).collect();
        let mut stored: HashSet<Vec<u8>> = files.iter().map(|p| a.read(p)).collect();
        if !expected.is_subset(&stored) {
            for item in app.list_trash().unwrap() {
                app.restore_from_trash(item.node_id, false).unwrap();
            }
            let mut read = |id: Uuid| {
                let node = vault.node(id).unwrap();
                let mut data = Vec::new();
                let sink = |_, piece: &[u8]| {
                    data.extend_from_slice(piece);
                    Ok(())
                };
                vault.read(&node, 0..node.size(), sink).unwrap();
                stored.insert(data);
            };
            for node in vault.list().unwrap().0.into_values().filter(|n| !n.is_dir()) {
                read(node.id);
                for old in app.list_versions(node.id.to_string()).unwrap() {
                    app.restore_version(node.id.to_string(), old.version).unwrap();
                    read(node.id);
                }
            }
        }
        for data in &expected {
            assert!(stored.contains(data), "seed {seed}: lost {}", String::from_utf8_lossy(data));
        }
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
async fn what_only_this_pc_has_survives_a_restored_server(pool: PgPool) {
    with_server(pool, |s| {
        let (a, b) = (&s.a, &s.b);
        a.mkdir("Work");
        for (path, contents) in [("Work/report.docx", "old"), ("same.txt", "same"), ("moved.txt", "moved")] {
            a.write(path, contents.as_bytes());
        }
        a.settle();
        s.sql(REMEMBER);

        // The day after the backup.
        a.write("Work/report.docx", b"new work");
        a.mv("moved.txt", "Work/moved.txt");
        a.mkdir("New");
        a.write("New/photo.jpg", b"made yesterday");
        a.settle();
        // The other PC only knows of the new photo, but does not have it.
        b.settle();
        assert_eq!(b.read("Work/report.docx"), b"new work");
        let before = a.paths();
        assert!(!b.is_downloaded("New/photo.jpg"));
        s.sql(PUT_BACK);

        let guard = DeleteGuard::memory();
        let go_on = |device: &Device| {
            for _ in 0..6 {
                let report = s.run(device, &guard, true);
                assert!(report.held_deletions.is_none());
                if !report.again && report.activity.is_empty() {
                    return;
                }
            }
            panic!("still not settled");
        };
        go_on(a);
        assert_eq!(a.paths(), before);
        assert_eq!(a.read("Work/report.docx"), b"new work");
        assert_eq!(a.read("New/photo.jpg"), b"made yesterday");
        // Stored again, so that every other device gets them.
        let fresh = Device::new(&s.vault);
        fresh.settle();
        assert_eq!(fresh.paths(), before);
        assert_eq!(fresh.read("Work/report.docx"), b"new work");
        assert_eq!(fresh.read("New/photo.jpg"), b"made yesterday");
        assert_eq!(fresh.read("Work/moved.txt"), b"moved");

        // The other PC comes later, when the numbers have caught up. Nothing is stored twice.
        let stored = || {
            let nodes = s.vault.list().unwrap().0;
            let mut all: Vec<_> = nodes.into_values().map(|node| (node.name.clone(), node.version)).collect();
            all.sort();
            all
        };
        let there = stored();
        go_on(b);
        assert_eq!(stored(), there);
        assert_eq!(b.read("Work/report.docx"), b"new work");
        assert_eq!(b.read("Work/moved.txt"), b"moved");
        a.settle();
        assert_eq!(a.paths(), before);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn many_deletions_elsewhere_wait_for_an_answer(pool: PgPool) {
    with_server(pool, |s| {
        let a = &s.a;
        a.mkdir("Docs");
        for n in 0..25 {
            a.write(&format!("Docs/{n:02}.txt"), format!("contents {n}").as_bytes());
        }
        a.settle();
        let before = a.paths();
        s.sql("UPDATE nodes SET deleted_at = NOW()");

        let mut guard = DeleteGuard::memory();
        let held = s.run(a, &guard, false).held_deletions.unwrap();
        assert!(held.elsewhere);
        assert_eq!(held.deleted, 25);
        assert_eq!(a.paths(), before);
        // Kept: everything is stored again, in its folder.
        guard.keep(held.ids).unwrap();
        for _ in 0..4 {
            assert!(s.run(a, &guard, false).problems.is_empty());
        }
        guard.clear_keep().unwrap();
        assert_eq!(a.paths(), before);
        let fresh = Device::new(&s.vault);
        fresh.settle();
        assert_eq!(fresh.paths(), before);
        assert_eq!(fresh.read("Docs/07.txt"), b"contents 7");

        // Removed here as well.
        s.sql("UPDATE nodes SET deleted_at = NOW() WHERE deleted_at IS NULL");
        let held = s.run(a, &guard, false).held_deletions.unwrap();
        guard.approve(held.ids).unwrap();
        assert!(s.run(a, &guard, false).held_deletions.is_none());
        assert_eq!(a.paths(), Vec::<String>::new());
        // What was never downloaded is no loss for this device, so it asks nothing.
        s.sql("UPDATE nodes SET deleted_at = NULL");
        let guard = DeleteGuard::memory();
        s.run(a, &guard, false);
        s.sql("UPDATE nodes SET deleted_at = NOW()");
        assert!(s.run(a, &guard, false).held_deletions.is_none());
        assert_eq!(a.paths(), Vec::<String>::new());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_change_wins_over_a_deletion_that_did_not_see_it(pool: PgPool) {
    with_server(pool, |s| {
        s.a.write("plan.txt", b"one");
        s.a.settle();
        let seen = s.vault.list().unwrap();
        let node = seen.0.values().next().unwrap().clone();
        s.vault.put_file(node.id, None, 2, "plan.txt", &b"two"[..], || true).unwrap();

        // The list was read just before the other device stored its change.
        s.a.delete("plan.txt");
        let engine = Engine { vault: &s.vault, folder: &s.a };
        let mut deleted = s.a.deleted.borrow_mut();
        let guard = DeleteGuard::memory();
        let report = engine.sync_listed(seen, &mut deleted, &guard, &HashSet::new(), &Rules::default()).unwrap();
        assert!(report.again && deleted.is_empty());
        drop(deleted);
        s.a.settle();
        assert_eq!(s.a.read("plan.txt"), b"two");

        // Deletions one after the other count together.
        for n in 0..30 {
            s.a.write(&format!("{n:02}.txt"), b"x");
        }
        s.a.settle();
        let guard = DeleteGuard::memory();
        for n in 0..30 {
            s.a.delete(&format!("{n:02}.txt"));
            if let Some(held) = s.run(&s.a, &guard, false).held_deletions {
                assert!(!held.elsewhere && n > 10, "after {n}");
                return;
            }
        }
        panic!("nobody was asked");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn deleting_a_folder_takes_only_what_was_in_it_here(pool: PgPool) {
    with_server(pool, |s| {
        let (a, b) = (&s.a, &s.b);
        for folder in ["Photos", "Photos/2020", "Photos/2021", "Whole", "Whole/Inner"] {
            a.mkdir(folder);
        }
        for file in ["Photos/seen.jpg", "Photos/2020/old.jpg", "Photos/2021/also seen.jpg", "Whole/Inner/x.txt"] {
            a.write(file, file.as_bytes());
        }
        a.write("Photos/plan.txt", b"one");
        a.settle();
        let guard = DeleteGuard::memory();
        let left_out = HashSet::from([s.stored_folder("2020")]);
        while s.run_without(&left_out, a, &guard, false).again {}
        assert!(!a.paths().contains(&"Photos/2020".to_string()));

        // Another device is at work in the same folder, which this one has not heard of yet.
        b.settle();
        b.write("Photos/plan.txt", b"two");
        b.write("Photos/new.jpg", b"new");
        b.settle();

        a.delete("Photos");
        for _ in 0..3 {
            let report = s.run_without(&left_out, a, &guard, false);
            assert!(report.problems.is_empty() && report.held_deletions.is_none(), "{report:?}");
        }
        assert_eq!(a.paths(), ["Photos", "Photos/new.jpg", "Photos/plan.txt", "Whole", "Whole/Inner", "Whole/Inner/x.txt"]);
        assert_eq!(a.read("Photos/plan.txt"), b"two");
        b.settle();
        assert_eq!(b.read("Photos/2020/old.jpg"), b"Photos/2020/old.jpg");
        assert!(!b.paths().iter().any(|path| path.contains("seen.jpg") || path.contains("2021")));

        // With nothing else in it, it goes as one.
        a.delete("Whole");
        let report = s.run_without(&left_out, a, &guard, false);
        assert_eq!(report.activity, ["Deleted Whole"]);
        assert_eq!(report.stats.deleted, 1);
        b.settle();
        assert!(!b.paths().iter().any(|path| path.contains("Whole")));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_is_left_out_only_once_the_restored_server_has_all_of_it(pool: PgPool) {
    with_server(pool, |s| {
        let (a, guard) = (&s.a, DeleteGuard::memory());
        a.mkdir("Work");
        a.write("Work/report.docx", b"old");
        a.settle();
        s.sql(REMEMBER);
        a.write("Work/report.docx", b"new work");
        a.write("Work/yesterday.txt", b"only here");
        a.settle();
        s.sql(PUT_BACK);

        // Left out in the same moment in which the older server is accepted.
        let left_out = HashSet::from([s.stored_folder("Work")]);
        let mut runs = 0;
        let last = loop {
            runs += 1;
            assert!(runs < 6, "still not settled");
            let report = s.run_without(&left_out, a, &guard, true);
            assert!(report.problems.is_empty(), "{report:?}");
            if !report.again {
                break report;
            }
        };
        assert_eq!(a.paths(), ["Work", "Work/report.docx", "Work/yesterday.txt"]);
        assert!(last.leave_out_later);
        let report = s.run_without(&left_out, a, &guard, false);
        assert!(!report.leave_out_later && report.problems.is_empty(), "{report:?}");
        assert_eq!(a.paths(), Vec::<String>::new());

        let fresh = Device::new(&s.vault);
        fresh.settle();
        assert_eq!(fresh.read("Work/report.docx"), b"new work");
        assert_eq!(fresh.read("Work/yesterday.txt"), b"only here");

        // Without a restore, what another device deleted is not in the way.
        a.settle();
        s.sql("UPDATE nodes SET deleted_at = NOW() WHERE NOT is_dir");
        for _ in 0..2 {
            assert!(s.run_without(&left_out, a, &guard, false).problems.is_empty());
        }
        assert_eq!(a.paths(), Vec::<String>::new());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn signing_out_takes_only_what_is_safely_stored(pool: PgPool) {
    with_server(pool, |s| {
        let (a, b) = (&s.a, &s.b);
        for folder in ["Work", "Work/Old", "Empty"] {
            a.mkdir(folder);
        }
        for file in ["Work/plan.txt", "Work/Old/letter.txt", "Work/both.txt", "Work/gone.txt", "a.txt", "copied.txt"] {
            a.write(file, file.as_bytes());
        }
        a.settle();
        b.settle();
        // Another device went on with one file and deleted another. This one has not heard of either.
        b.write("Work/both.txt", b"newer");
        b.delete("Work/gone.txt");
        b.settle();
        // Not stored yet: changed, new, and a copy that still has the tag of the first.
        a.write("Work/plan.txt", b"changed on the way out");
        a.write("new.txt", b"new");
        let copy = a.items.borrow()[Path::new("copied.txt")].clone();
        a.items.borrow_mut().insert("copied - Copy.txt".into(), copy);

        let stored = s.vault.list().unwrap().0;
        let only = only_here(a, &stored).unwrap();
        let names: Vec<String> = only.iter().map(|path| path.to_string_lossy().replace('\\', "/")).collect();
        assert_eq!(names, ["Work/gone.txt", "Work/plan.txt", "copied - Copy.txt", "copied.txt", "new.txt"]);
        assert!(a.paths().contains(&"a.txt".to_string()), "looking removes nothing");
        assert_eq!(remove_stored(a, &stored).unwrap(), only);
        assert_eq!(a.paths(), ["Work", "Work/gone.txt", "Work/plan.txt", "copied - Copy.txt", "copied.txt", "new.txt"]);
        assert_eq!(a.read("Work/plan.txt"), b"changed on the way out");
        // The vault and the other device keep everything.
        assert_eq!(s.vault.list().unwrap().0.len(), stored.len());
        b.settle();
        assert_eq!(b.read("a.txt"), b"a.txt");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_server_that_went_back_does_not_have_the_newer_files(pool: PgPool) {
    with_server(pool, |s| {
        s.a.write("report.docx", b"old");
        s.a.settle();
        s.sql(REMEMBER);
        s.a.write("report.docx", b"new work");
        s.a.write("yesterday.txt", b"only here");
        s.a.settle();
        s.sql(PUT_BACK);
        assert_eq!(remove_stored(&s.a, &s.vault.list().unwrap().0).unwrap().len(), 2);
        assert_eq!(s.a.read("report.docx"), b"new work");
    })
    .await;
}
