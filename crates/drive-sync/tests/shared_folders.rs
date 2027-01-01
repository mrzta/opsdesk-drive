//! Shared folders in sync on several devices, through a real server. They need PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync --test shared_folders -- --ignored`
#![cfg(not(windows))]

mod common;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
};

use common::Device;
use drive_ffi::{set_up_account, shared_folders::FolderRole, DriveClient};
use drive_server::{admin_login, build_server, Access, AppState, BlobStore, People};
use drive_sync::{
    delete_guard::DeleteGuard,
    engine::Engine,
    freshness::{Rollback, Shown},
    ignore::Rules,
    leave::{keep_all, never_sent, retire},
    vault::{has_new_key, is_gone, Role, SharedFolder, Vault},
};
use sqlx::PgPool;
use uuid::Uuid;

struct Person {
    server: String,
    app: Arc<DriveClient>,
    vault: Vault,
}

impl Person {
    fn join(server: &str, name: &str, code: &str) -> Self {
        let session = set_up_account(server.into(), name.into(), code.into(), format!("password of {name}")).unwrap();
        Self {
            server: server.to_string(),
            app: DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone()).unwrap(),
            vault: Vault::from_session(server, &session.session_token, &session.kek_b64).unwrap(),
        }
    }

    fn folder(&self) -> SharedFolder {
        self.vault.shared_folders().unwrap().unwrap().remove(0)
    }

    fn device(&self) -> Device {
        Device::new(&Arc::new(self.vault.open_shared(&self.folder()).unwrap()))
    }
}

async fn with_people(pool: PgPool, test: impl FnOnce(Person, Person, String) + Send + 'static) {
    let data = tempfile::tempdir().unwrap();
    let code = admin_login::make(&pool).await.unwrap().unwrap();
    let blobs = BlobStore::new(data.path(), 4 << 20);
    blobs.init().await.unwrap();
    let state = AppState { pool: pool.into(), blobs, api_token: "token".into() };
    let access = Access { needs_admin_login: true, ..Access::default() };
    let people = People::open(state, access).await.unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, build_server(people)).await });
    tokio::task::spawn_blocking(move || {
        let anna = Person::join(&server, "anna", &code);
        let ben = Person::join(&server, "ben", &anna.app.invite_person("ben".into(), None, None).unwrap().starting_password);
        let id = anna.app.create_shared_folder("Family".into(), "Anna".into()).unwrap();
        test(anna, ben, id);
        drop(data);
    })
    .await
    .unwrap();
}

fn let_in(anna: &Person, ben: &Person, id: &str, role: FolderRole) {
    let link = anna.app.invite_to_folder(id.into(), role).unwrap().link;
    ben.app.accept_folder_invitation(link, "Ben".into()).unwrap();
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn everybody_who_may_change_a_folder_syncs_it_and_nothing_of_their_own(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Editor);
        assert_eq!((anna.folder().role, ben.folder().role), (Role::Owner, Role::Editor));
        assert_eq!(ben.folder().name(), Some("Family"));
        let (a, b) = (anna.device(), ben.device());
        assert_eq!(a.vault.fingerprint(), b.vault.fingerprint());
        assert_ne!(a.vault.fingerprint(), anna.vault.fingerprint());

        let big: Vec<u8> = (0..2_500_000).map(|i| (i % 251) as u8).collect();
        a.mkdir("Trips");
        a.write("Trips/film.mp4", &big);
        a.settle();
        b.settle();
        assert_eq!(b.read("Trips/film.mp4"), big);
        b.write("Trips/film.mp4", b"cut");
        b.mv("Trips/film.mp4", "short film.mp4");
        b.settle();
        a.settle();
        assert_eq!(a.paths(), ["Trips", "short film.mp4"]);
        assert_eq!(a.read("short film.mp4"), b"cut");
        a.delete("short film.mp4");
        a.settle();
        b.settle();
        assert_eq!(b.paths(), ["Trips"]);
        for own in [&anna, &ben] {
            assert!(own.vault.list().unwrap().0.is_empty());
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn syncing_goes_on_with_a_new_key(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Editor);
        let (mut a, mut b) = (anna.device(), ben.device());
        let mut big: Vec<u8> = (0..3_500_000).map(|i| (i % 251) as u8).collect();
        a.write("old.txt", b"old");
        a.write("film.mp4", &big);
        a.write("plan.txt", b"plan");
        a.settle();
        b.settle();

        let code = anna.app.invite_person("carl".into(), None, None).unwrap().starting_password;
        let carl = Person::join(&anna.server, "carl", &code);
        let take_out = || {
            let_in(&anna, &carl, &id, FolderRole::Editor);
            let members = anna.app.list_folder_members(id.clone()).unwrap();
            anna.app.remove_folder_member(id.clone(), members.last().unwrap().member_id.clone(), true).unwrap();
        };
        // Twice, so that there are keys from before the ones before.
        for round in 1..3 {
            take_out();
            // What has it open hears of it before it stores anything, and opens it again.
            let (film, plan) = (format!("film, part {round}"), format!("plan {round}"));
            b.write("plan.txt", plan.as_bytes());
            big[round..round + film.len()].copy_from_slice(film.as_bytes());
            a.write("film.mp4", &big);
            assert!(has_new_key(&b.vault.list().unwrap_err()));
            assert!(has_new_key(&b.vault.wait_for_change(0).unwrap_err()));
            for (device, person) in [(&mut a, &anna), (&mut b, &ben)] {
                let (before, folder) = (device.vault.fingerprint(), person.folder());
                assert_eq!((folder.key, folder.name()), (1 + round as i64, Some("Family")));
                device.vault = Arc::new(person.vault.open_shared(&folder).unwrap());
                // So that it goes on where it was, and does not start from nothing.
                assert_eq!(device.vault.fingerprint(), before);
                assert_eq!(device.vault.older_keys() as usize, round);
                device.settle();
            }
            a.settle();
            assert_eq!(a.paths(), ["film.mp4", "old.txt", "plan.txt"]);
            assert_eq!(a.read("plan.txt"), plan.as_bytes());
            assert_eq!(b.read("film.mp4"), big);
        }
        // A device that was not there before opens all of it too.
        let new = ben.device();
        new.settle();
        assert_eq!(new.paths(), a.paths());
        assert_eq!((new.read("old.txt"), new.read("film.mp4")), (b"old".to_vec(), big));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn whoever_may_only_look_changes_nothing_and_loses_nothing(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Viewer);
        let (a, b) = (anna.device(), ben.device());
        a.mkdir("Trips");
        for name in ["Trips/plan.txt", "Trips/map.txt", "list.txt", "old.txt", "both.txt"] {
            a.write(name, name.as_bytes());
        }
        a.settle();
        b.settle();
        let before = a.paths();
        assert_eq!(b.paths(), before);
        let stored = || {
            let mut stored: Vec<_> = a.vault.list().unwrap().0.into_values().map(|node| (node.id, node.version)).collect();
            stored.sort();
            stored
        };
        let untouched = stored();

        // Deleted, renamed and moved, also into a new folder: all of it goes back.
        b.delete("old.txt");
        b.mv("list.txt", "my list.txt");
        b.mv("Trips/plan.txt", "plan.txt");
        b.mkdir("Mine");
        b.mv("Trips/map.txt", "Mine/map.txt");
        // Edited, and new: these stay, and are told.
        b.write("both.txt", b"by ben");
        b.write("Mine/new.txt", b"new");
        let only_here = ["Mine/new.txt", "both.txt"].map(PathBuf::from);
        for _ in 0..3 {
            let report = b.sync();
            assert!(report.problems.is_empty(), "{:?}", report.problems);
            assert_eq!(report.only_here, only_here);
        }
        assert!(!b.sync().again);
        let mut expected = before.clone();
        expected.extend(["Mine".to_string(), "Mine/new.txt".to_string()]);
        expected.sort();
        assert_eq!(b.paths(), expected);
        assert_eq!(b.read("Trips/map.txt"), b"Trips/map.txt");
        assert_eq!(stored(), untouched);
        // A whole folder.
        b.delete("Trips");
        for _ in 0..3 {
            b.sync();
        }
        assert_eq!(b.paths(), expected);
        assert_eq!(stored(), untouched);

        // What others do arrives, but not over what was written here.
        a.write("both.txt", b"by anna");
        a.write("Trips/plan.txt", b"another plan");
        a.mv("list.txt", "Trips/list.txt");
        a.delete("old.txt");
        a.settle();
        for _ in 0..3 {
            assert_eq!(b.sync().only_here, only_here);
        }
        assert_eq!(b.read("both.txt"), b"by ben");
        assert_eq!(b.read("Trips/plan.txt"), b"another plan");
        assert_eq!(b.paths(), ["Mine", "Mine/new.txt", "Trips", "Trips/list.txt", "Trips/map.txt", "Trips/plan.txt", "both.txt"]);
        a.delete("both.txt");
        a.settle();
        assert_eq!(b.sync().only_here, only_here);
        assert_eq!(b.read("both.txt"), b"by ben");

        // With more rights, what was written here is stored after all.
        let member = anna.app.list_folder_members(id.clone()).unwrap().into_iter().find(|member| !member.is_me).unwrap();
        anna.app.change_folder_member(id.clone(), member.member_id.clone(), FolderRole::Editor).unwrap();
        let now = Device::new(&Arc::new(ben.vault.open_shared(&ben.folder()).unwrap()));
        now.items.replace(b.items.take());
        now.settle();
        a.settle();
        assert_eq!(a.read("Mine/new.txt"), b"new");
        assert_eq!(a.read("both.txt"), b"by ben");

        // Taken out: the server says so, and only what was never sent stays.
        now.write("Mine/later.txt", b"later");
        now.write("Trips/plan.txt", b"my own plan");
        anna.app.remove_folder_member(id, member.member_id, true).unwrap();
        assert!(is_gone(&now.vault.list().unwrap_err()));
        assert!(ben.vault.shared_folders().unwrap().unwrap().is_empty());
        let left = ["Mine/later.txt", "Trips/plan.txt"].map(PathBuf::from);
        assert_eq!(never_sent(&now).unwrap(), left);
        assert_eq!(retire(&now).unwrap(), left);
        assert!(now.paths().iter().all(|path| ["Mine", "Mine/later.txt", "Trips", "Trips/plan.txt"].contains(&path.as_str())));
        assert_eq!(now.read("Trips/plan.txt"), b"my own plan");
    })
    .await;
}

/// Whoever was taken out knows the keys from before, and may have the server.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_folder_has_to_come_with_the_newest_key_that_was_seen(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Editor);
        let dir = tempfile::tempdir().unwrap();
        // By another name each time, as the server can have a say in that.
        let noted = |vault: &Vault, name: &str| vault.freshness(dir.path().join(name), dir.path()).unwrap();
        let shown = Shown { change: 0, history: None, older_keys: 0, items: &[] };
        let before = anna.vault.open_shared(&anna.folder()).unwrap();
        noted(&before, "a").record(shown).unwrap();
        let member = anna.app.list_folder_members(id.clone()).unwrap().into_iter().find(|member| !member.is_me).unwrap();
        anna.app.remove_folder_member(id, member.member_id, true).unwrap();
        let after = anna.vault.open_shared(&anna.folder()).unwrap();
        assert_eq!(noted(&after, "b").check(shown), None);
        noted(&after, "b").record(shown).unwrap();
        assert_eq!(noted(&before, "c").check(shown), Some(Rollback::OtherKeys));
        // Only a shared folder gets its keys from somebody else.
        assert_eq!(noted(&anna.vault, "d").check(shown), None);
    })
    .await;
}

/// The server was put back from a backup, and shows older versions than somebody has who may only look.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn what_is_newer_here_than_on_a_restored_server_stays(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Viewer);
        let (a, b) = (anna.device(), ben.device());
        for name in ["lower.txt", "equal.txt", "same.txt", "later.txt", "online.txt"] {
            a.write(name, b"from the backup");
        }
        a.settle();
        b.settle();
        for name in ["lower.txt", "equal.txt", "same.txt", "later.txt"] {
            b.read(name);
        }
        // As if Ben had got all of these before the server was lost, and the last one was stored after the backup.
        let newer = |name: &str, data: &[u8], versions: u64| {
            let mut items = b.items.borrow_mut();
            let item = items.get_mut(Path::new(name)).unwrap();
            let tag = item.tag.as_mut().unwrap();
            (tag.version, tag.content_version) = (tag.version + versions, tag.content_version + versions);
            item.data = item.data.is_some().then(|| data.to_vec());
            item.size = data.len() as u64;
        };
        newer("lower.txt", b"two versions on", 2);
        newer("equal.txt", b"stored meanwhile", 0);
        newer("same.txt", b"from the backup", 1);
        newer("online.txt", b"not on this device", 1);
        newer("later.txt", b"not there before", 0);
        b.items.borrow_mut().get_mut(Path::new("later.txt")).unwrap().tag.as_mut().unwrap().id = Uuid::new_v4();
        let stored = || a.vault.list().unwrap().0.len();
        let before = stored();

        let only_here = ["equal.txt", "later.txt", "lower.txt"].map(PathBuf::from);
        let report = {
            let engine = Engine { vault: &b.vault, folder: &b };
            let (listed, rules) = (b.vault.list().unwrap(), Rules::default());
            let guard = DeleteGuard::default();
            engine.sync_restored(listed, &mut b.deleted.borrow_mut(), &guard, &HashSet::new(), &rules, true).unwrap()
        };
        assert!(report.problems.is_empty() && !report.again, "{:?}", report.problems);
        // Also once the versions have gone on.
        a.write("lower.txt", b"by anna, one");
        a.settle();
        a.write("lower.txt", b"by anna, two");
        a.write("equal.txt", b"by anna, one");
        a.settle();
        for _ in 0..3 {
            assert_eq!(b.sync().only_here, only_here);
        }
        assert_eq!(b.read("lower.txt"), b"two versions on");
        assert_eq!(b.read("equal.txt"), b"stored meanwhile");
        assert_eq!(b.read("later.txt"), b"not there before");
        assert_eq!((b.read("same.txt"), b.read("online.txt")), (b"from the backup".to_vec(), b"from the backup".to_vec()));
        assert_eq!(stored(), before);

        // Anna stores the same after all, and it is in sync again.
        a.write("lower.txt", b"two versions on");
        a.settle();
        b.sync();
        assert_eq!(b.sync().only_here, only_here[..2]);
        a.write("lower.txt", b"and on");
        a.settle();
        b.settle();
        assert_eq!(b.read("lower.txt"), b"and on");
    })
    .await;
}

/// Somebody came in after the backup from which the server was put back, so it does not know them in there.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn files_stay_if_a_restored_server_does_not_have_the_folder(pool: PgPool) {
    with_people(pool, |anna, ben, id| {
        let_in(&anna, &ben, &id, FolderRole::Editor);
        let (a, b) = (anna.device(), ben.device());
        a.mkdir("Trips");
        a.write("Trips/plan.txt", b"plan");
        a.write("online.txt", b"never opened by ben");
        a.settle();
        b.settle();
        b.read("Trips/plan.txt");
        keep_all(&b).unwrap();
        let left = [PathBuf::from("Trips/plan.txt")];
        assert_eq!(retire(&b).unwrap(), left);
        assert_eq!(b.paths(), ["Trips", "Trips/plan.txt"]);
        assert_eq!(never_sent(&b).unwrap(), left);

        // Invited again, and nothing is there twice.
        b.settle();
        a.settle();
        assert_eq!(b.paths(), ["Trips", "Trips/plan.txt", "online.txt"]);
        assert_eq!((a.paths(), a.read("Trips/plan.txt")), (b.paths(), b"plan".to_vec()));
    })
    .await;
}
