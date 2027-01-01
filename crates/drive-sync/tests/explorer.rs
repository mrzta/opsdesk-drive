//! The real File Explorer folder against a real server. Needs a server with an empty vault on
//! 127.0.0.1:18080 and its starting password in `STARTING_PASSWORD`, as the Windows CI job has.
#![cfg(windows)]

use std::{
    collections::HashSet,
    fs,
    io::Write,
    os::windows::{fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{mpsc, Arc},
    thread,
    time::{Duration, Instant},
};

use drive_ffi::{shared_folders::FolderRole, AuthSessionInfo, DriveClient};
use drive_sync::{
    engine::Engine,
    freshness::{self, Freshness, Shown},
    vault::{Node, Vault},
    windows::{
        account::{data_dir, known_folder},
        folder::{unregister, ExplorerFolder},
        icon,
    },
};
use uuid::Uuid;

const URL: &str = "http://127.0.0.1:18080";
const RECALL_ON_DATA_ACCESS: u32 = 0x0040_0000;

/// Act as another program, since Windows treats this one as the drive itself.
fn cmd(dir: &Path, command: &str) {
    let mut cmd = Command::new("cmd.exe");
    let status = cmd.raw_arg(format!("/d /c {command}")).current_dir(dir).status();
    assert!(status.unwrap().success(), "{command}");
}

fn online_only(path: &Path) -> bool {
    fs::metadata(path).unwrap().file_attributes() & RECALL_ON_DATA_ACCESS != 0
}

fn wait_for(what: &str, check: impl Fn() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(60);
    while !check() {
        if Instant::now() >= deadline {
            let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
            let files = fs::read_dir(home.join("OpsDesk Drive")).map(|entries| {
                let names = entries.flatten().map(|entry| entry.file_name());
                names.collect::<Vec<_>>()
            });
            let status = fs::read_to_string(data_dir().unwrap().join("status.json"));
            panic!("timed out: {what}; in the folder: {files:?}; status: {status:?}");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

fn put(vault: &Vault, id: Uuid, version: u64, name: &str, data: &[u8]) {
    vault.put_file(id, None, version, name, data, || true).unwrap();
}

fn find(vault: &Vault, name: &str) -> Option<Node> {
    let (nodes, _) = vault.list().unwrap();
    nodes.into_values().find(|n| n.name == name)
}

fn contents(vault: &Vault, name: &str) -> Vec<u8> {
    let mut data = Vec::new();
    let node = find(vault, name).unwrap();
    let sink = |_, piece: &[u8]| {
        data.extend_from_slice(piece);
        Ok(())
    };
    vault.read(&node, 0..node.size(), sink).unwrap();
    data
}

const PROGRAM: &str = env!("CARGO_BIN_EXE_OpsDeskDriveSync");

/// As the app does it.
fn sign_in(account: &AuthSessionInfo) {
    let mut sign_in = Command::new(PROGRAM).arg("sign-in").stdin(Stdio::piped()).spawn().unwrap();
    let (token, kek) = (&account.session_token, &account.kek_b64);
    let input = format!(r#"{{"server":"{URL}","session_token":"{token}","kek":"{kek}"}}"#);
    let mut stdin = sign_in.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    assert!(sign_in.wait().unwrap().success());
}

fn client(of: &AuthSessionInfo) -> Arc<DriveClient> {
    DriveClient::from_session(URL.into(), of.session_token.clone(), of.kek_b64.clone()).unwrap()
}

fn inside(vault: &Vault, id: &str) -> Vault {
    let folders = vault.shared_folders().unwrap().unwrap();
    vault.open_shared(folders.iter().find(|folder| folder.id.to_string() == id).unwrap()).unwrap()
}

/// One account leaves its files here, such as when it is deleted. Then somebody else signs in, and out again.
/// Returns the first one's shared folder, and where a file in it is.
fn two_accounts(home: &Path, account: &AuthSessionInfo) -> (Vault, PathBuf) {
    println!("-- signing out leaves what another account has here");
    let me = client(account);
    let mine = Vault::from_session(URL, &account.session_token, &account.kek_b64).unwrap();
    let id = me.create_shared_folder("Garden".into(), "Me".into()).unwrap();
    let garden = inside(&mine, &id);
    put(&garden, Uuid::new_v4(), 1, "beds.txt", b"the beds");
    let shared = home.join("OpsDesk Drive Shared");
    let beds = shared.join("Garden").join("beds.txt");
    wait_for("the shared folder to fill", || beds.exists());
    cmd(&shared.join("Garden"), r#"findstr /offline /c:"the beds" beds.txt"#);
    assert!(Command::new(PROGRAM).arg("sign-out").status().unwrap().success());

    let code = me.invite_person("carl".into(), None, None).unwrap().starting_password;
    let account_of_carl = drive_ffi::set_up_account(URL.into(), "carl".into(), code, "a password of carl's".into()).unwrap();
    let carl = Vault::from_session(URL, &account_of_carl.session_token, &account_of_carl.kek_b64).unwrap();
    put(&carl, Uuid::new_v4(), 1, "carl.txt", b"carl");
    let id = client(&account_of_carl).create_shared_folder("Workshop".into(), "Carl".into()).unwrap();
    put(&inside(&carl, &id), Uuid::new_v4(), 1, "tools.txt", b"the tools");
    sign_in(&account_of_carl);
    let (workshop, drive) = (shared.join("Workshop"), || known_folder(&carl.fingerprint()));
    wait_for("the folders of somebody else", || {
        workshop.join("tools.txt").exists() && drive().is_some_and(|drive| drive.join("carl.txt").exists())
    });
    let drive = drive().unwrap();

    // A program that is open in a folder keeps that, and nothing else.
    let mut still_there = Command::new("cmd.exe");
    still_there.raw_arg("/d /c pause").current_dir(&workshop).stdin(Stdio::piped()).stdout(Stdio::null());
    let mut still_there = still_there.spawn().unwrap();
    let before = Command::new(PROGRAM).arg("before-sign-out").output().unwrap();
    let before = String::from_utf8(before.stdout).unwrap();
    assert!(before.contains(r#""state":"ready","only_here":0"#), "{before}");
    assert!(!Command::new(PROGRAM).arg("sign-out-and-remove").status().unwrap().success());
    assert!(!drive.exists() && workshop.exists() && !workshop.join("tools.txt").exists());
    still_there.kill().unwrap();
    still_there.wait().unwrap();
    fs::remove_dir(&workshop).unwrap();
    assert_eq!(fs::read(&beds).unwrap(), b"the beds");
    assert!(home.join("OpsDesk Drive").join("new.txt").exists());

    // The first one comes back, to the same folders.
    sign_in(account);
    put(&garden, Uuid::new_v4(), 1, "paths.txt", b"the paths");
    wait_for("the same shared folder", || beds.with_file_name("paths.txt").exists());
    (garden, beds)
}

/// As after the server was restored from a backup.
fn an_older_copy(garden: &Vault, beds: &Path) {
    println!("-- nothing is freed up while a shared folder may be older than what is here");
    let data = data_dir().unwrap();
    let stop = || assert!(Command::new(PROGRAM).arg("stop").status().unwrap().success());
    let start = || drop(Command::new(PROGRAM).arg("run").spawn().unwrap());
    let state = || -> Option<String> {
        let status: serde_json::Value = serde_json::from_slice(&fs::read(data.join("status.json")).ok()?).ok()?;
        let shared = status["shared"].as_array()?.iter().find(|folder| folder["name"] == "Garden")?;
        Some(shared["state"].as_str()?.to_string())
    };
    stop();
    let noted = data.join(format!("freshness-{}.bin", garden.fingerprint()));
    let mut noted = Freshness::open(noted, garden.local_state_key(freshness::KEY_CONTEXT)).unwrap();
    let (change, history) = garden.history().unwrap();
    noted.record(Shown { change: change + 100, history, older_keys: garden.older_keys(), items: &[] }).unwrap();
    // So that the disk is always too full.
    let settings = serde_json::json!({ "FreeUpSpace": true, "FreeUpSpaceBelowFreeBytes": i64::MAX });
    fs::write(data.join("settings.json"), settings.to_string()).unwrap();
    assert!(!online_only(beds));
    start();
    wait_for("the older copy to be noticed", || state().as_deref() == Some("older_copy"));
    thread::sleep(Duration::from_secs(5));
    assert!(!online_only(beds));

    println!("-- an answer that was given before the folder was open counts for it");
    stop();
    let places = data.join("shared-folders.json");
    let read = || -> serde_json::Value { serde_json::from_slice(&fs::read(&places).unwrap()).unwrap() };
    let mut answered = read();
    answered[garden.fingerprint()]["went_back"] = true.into();
    fs::write(&places, answered.to_string()).unwrap();
    start();
    wait_for("the folder to go on", || state().as_deref() == Some("up_to_date"));
    wait_for("the answer to be used up", || read()[garden.fingerprint()]["went_back"] == false);
    wait_for("the space to be freed up", || online_only(beds));
    fs::remove_file(data.join("settings.json")).unwrap();
}

/// Ben shares a folder with the person whose drive the running program syncs.
fn shared_folders(home: &Path, account: &AuthSessionInfo) {
    println!("-- a shared folder gets a folder of its own");
    let me = client(account);
    let code = me.invite_person("ben".into(), None, None).unwrap().starting_password;
    let ben = drive_ffi::set_up_account(URL.into(), "ben".into(), code, "a password of ben's".into()).unwrap();
    let of_ben = Vault::from_session(URL, &ben.session_token, &ben.kek_b64).unwrap();
    let ben = client(&ben);
    let id = ben.create_shared_folder("Family".into(), "Ben".into()).unwrap();
    let family = of_ben.open_shared(&of_ben.shared_folders().unwrap().unwrap()[0]).unwrap();
    put(&family, Uuid::new_v4(), 1, "plan.txt", b"the plan");
    put(&family, Uuid::new_v4(), 1, "list.txt", b"the list");
    let link = ben.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
    me.accept_folder_invitation(link, "Me".into()).unwrap();
    let root = home.join("OpsDesk Drive Shared").join("Family");
    wait_for("the shared folder to fill", || root.join("plan.txt").exists() && root.join("list.txt").exists());
    cmd(&root, r#"findstr /offline /c:"the plan" plan.txt"#);
    cmd(&root, "echo mine> mine.txt");
    wait_for("the upload to the shared folder", || find(&family, "mine.txt").is_some());
    cmd(&root, "del list.txt");
    wait_for("the deletion in the shared folder", || find(&family, "list.txt").is_none());

    println!("-- whoever deletes the folder itself deletes nothing of anybody else");
    for (at, folder) in [(home.join("OpsDesk Drive Shared"), "Family"), (home.to_path_buf(), "OpsDesk Drive Shared")] {
        cmd(&at, &format!(r#"rmdir /s /q "{folder}""#));
        wait_for("the folder to come back", || root.join("plan.txt").exists() && root.join("mine.txt").exists());
        assert!(find(&family, "plan.txt").is_some() && find(&family, "mine.txt").is_some());
    }

    println!("-- whoever may only look changes nothing");
    let members = ben.list_folder_members(id.clone()).unwrap();
    let member = members.into_iter().find(|member| !member.is_me).unwrap().member_id;
    ben.change_folder_member(id.clone(), member.clone(), FolderRole::Viewer).unwrap();
    // The program looks for this every 15 seconds.
    thread::sleep(Duration::from_secs(25));
    cmd(&root, "del plan.txt");
    cmd(&root, "ren mine.txt yours.txt");
    cmd(&root, "echo only here> new.txt");
    wait_for("the undoing", || root.join("plan.txt").exists() && root.join("mine.txt").exists() && !root.join("yours.txt").exists());
    let status = || fs::read_to_string(data_dir().unwrap().join("status.json")).unwrap_or_default();
    wait_for("the word about it", || status().contains("1 file is only on this PC"));
    assert!(find(&family, "plan.txt").is_some() && find(&family, "mine.txt").is_some() && find(&family, "new.txt").is_none());

    println!("-- taken out of it, only what was never sent stays");
    ben.remove_folder_member(id.clone(), member, true).unwrap();
    wait_for("the files to go", || !root.join("plan.txt").exists() && !root.join("mine.txt").exists());
    assert_eq!(fs::read(root.join("new.txt")).unwrap(), b"only here\r\n");
    fs::remove_dir_all(&root).unwrap();
    ben.delete_shared_folder(id).unwrap();
}

#[test]
#[ignore = "needs a server on 127.0.0.1:18080"]
fn works_like_a_normal_folder() {
    let starting_password = std::env::var("STARTING_PASSWORD").expect("STARTING_PASSWORD is not set");
    let own = "a password of my own".to_string();
    let account = drive_ffi::set_up_account(URL.into(), "admin".into(), starting_password, own).unwrap();
    let vault = Vault::from_session(URL, &account.session_token, &account.kek_b64).unwrap();
    let vault = Arc::new(vault);
    let big: Vec<u8> = (0..3_000_000u32).map(|i| (i % 251) as u8).collect();
    let big_id = Uuid::new_v4();
    put(&vault, big_id, 1, "big.bin", &big);

    let home = PathBuf::from(std::env::var_os("USERPROFILE").unwrap());
    let root = home.join(format!("drive-test-{}", Uuid::new_v4()));
    let icon = icon::save(&data_dir().unwrap()).unwrap();
    let (sender, _events) = mpsc::channel();
    let (folder, connection) =
        ExplorerFolder::connect(&root, &icon, vault.clone(), sender).unwrap();
    let mut deleted = HashSet::new();
    let mut sync = || {
        for _ in 0..5 {
            deleted.extend(folder.take_deleted());
            let engine = Engine {
                vault: &vault,
                folder: &folder,
            };
            let report = engine.sync(&mut deleted).unwrap();
            println!("{report:?}");
            assert!(report.problems.is_empty());
            if !report.again {
                return;
            }
        }
        panic!("still not settled");
    };

    println!("-- a stored file is listed, and downloads when another program reads it");
    sync();
    assert!(online_only(&root.join("big.bin")));
    cmd(&root, r"copy /b big.bin ..\drive-test-copy.bin");
    assert!(fs::read(home.join("drive-test-copy.bin")).unwrap() == big);
    fs::remove_file(home.join("drive-test-copy.bin")).unwrap();

    println!("-- new files and folders are uploaded");
    cmd(&root, "mkdir Docs");
    cmd(&root, r"echo one> Docs\note.txt");
    sync();
    assert_eq!(contents(&vault, "note.txt"), b"one\r\n");
    let docs = find(&vault, "Docs").unwrap().id;
    assert_eq!(find(&vault, "note.txt").unwrap().parent, Some(docs));

    println!("-- edits, renames and moves are uploaded");
    cmd(&root, r"echo two>> Docs\note.txt");
    sync();
    assert_eq!(contents(&vault, "note.txt"), b"one\r\ntwo\r\n");
    cmd(&root, r"move Docs\note.txt moved.txt");
    cmd(&root, "ren Docs Papers");
    sync();
    assert_eq!(find(&vault, "moved.txt").unwrap().parent, None);
    assert_eq!(find(&vault, "Papers").unwrap().id, docs);

    println!("-- changes from another device arrive");
    put(&vault, big_id, 2, "big.bin", b"smaller now");
    sync();
    assert_eq!(fs::metadata(root.join("big.bin")).unwrap().len(), 11);
    cmd(&root, r#"findstr /offline /c:"smaller now" big.bin"#);

    println!("-- renamed and changed on another device at once");
    put(&vault, big_id, 3, "renamed big.bin", b"renamed and changed");
    sync();
    assert!(!root.join("big.bin").exists());
    assert_eq!(fs::read(root.join("renamed big.bin")).unwrap(), b"renamed and changed");
    put(&vault, big_id, 4, "big.bin", b"smaller now");
    sync();
    // Nothing of that was taken for a change made here.
    assert_eq!(vault.node(big_id).unwrap().version, 4);

    println!("-- a program saves by overwriting the whole file");
    cmd(&root, "echo saved whole> moved.txt");
    sync();
    assert_eq!(contents(&vault, "moved.txt"), b"saved whole\r\n");
    assert_eq!(vault.list().unwrap().0.values().filter(|n| n.name == "moved.txt").count(), 1);

    println!("-- keep on this device, and free up space");
    cmd(&root, "attrib -p +u big.bin");
    folder.apply_pins().unwrap();
    assert!(online_only(&root.join("big.bin")));
    cmd(&root, "attrib +p -u big.bin");
    folder.apply_pins().unwrap();
    assert!(!online_only(&root.join("big.bin")));
    put(&vault, big_id, 5, "big.bin", b"changed while pinned");
    sync();
    folder.apply_pins().unwrap();
    assert!(!online_only(&root.join("big.bin")));

    println!("-- deleting works in both directions");
    cmd(&root, "del moved.txt");
    cmd(&root, "rmdir Papers");
    thread::sleep(Duration::from_secs(1));
    sync();
    assert!(find(&vault, "moved.txt").is_none() && find(&vault, "Papers").is_none());
    println!("-- a folder takes along only what was in it here");
    cmd(&root, "mkdir Trip");
    cmd(&root, r"echo seen> Trip\seen.txt");
    sync();
    let trip = find(&vault, "Trip").unwrap().id;
    vault.put_file(Uuid::new_v4(), Some(trip), 1, "new.txt", &b"new"[..], || true).unwrap();
    // Out of the folder in one step, as into the Recycle Bin.
    cmd(&root, r"move Trip ..\drive-test-trip");
    thread::sleep(Duration::from_secs(1));
    sync();
    assert!(find(&vault, "seen.txt").is_none());
    assert!(root.join("Trip").join("new.txt").exists() && !root.join("Trip").join("seen.txt").exists());
    fs::remove_dir_all(home.join("drive-test-trip")).unwrap();
    cmd(&root, "rmdir /s /q Trip");
    thread::sleep(Duration::from_secs(1));
    sync();
    assert!(find(&vault, "Trip").is_none() && find(&vault, "new.txt").is_none());

    vault.delete(big_id).unwrap();
    sync();
    assert_eq!(fs::read_dir(&root).unwrap().count(), 0);

    drop(connection);
    unregister(&vault.fingerprint()).unwrap();
    fs::remove_dir_all(&root).unwrap();

    println!("-- the installed program does all of this by itself");
    put(&vault, Uuid::new_v4(), 1, "hello.txt", b"hello");
    sign_in(&account);
    let root = home.join("OpsDesk Drive");
    wait_for("the folder to fill", || root.join("hello.txt").exists());
    cmd(&root, "findstr /offline hello hello.txt");
    cmd(&root, "echo new> new.txt");
    wait_for("the upload", || find(&vault, "new.txt").is_some());
    cmd(&root, "del hello.txt");
    wait_for("the deletion", || find(&vault, "hello.txt").is_none());
    // Many in a row, as one that goes unnoticed is rare.
    for round in 0..12 {
        let name = format!("short-lived-{round}.txt");
        cmd(&root, &format!("echo round {round}> {name}"));
        wait_for("the next upload", || find(&vault, &name).is_some());
        cmd(&root, &format!("del {name}"));
        wait_for("the next deletion", || find(&vault, &name).is_none());
    }

    println!("-- whoever deletes the folder itself deletes nothing on the server");
    let before = vault.list().unwrap().0.len();
    cmd(&home, r#"rmdir /s /q "OpsDesk Drive""#);
    wait_for("the folder to come back", || root.join("new.txt").exists());
    thread::sleep(Duration::from_secs(5));
    assert_eq!(vault.list().unwrap().0.len(), before);

    shared_folders(&home, &account);

    println!("-- a chosen folder is backed up, and only its copies change");
    let work = home.join(format!("backup-test-{}", Uuid::new_v4()));
    fs::create_dir(&work).unwrap();
    cmd(&work, "echo one> report.txt");
    cmd(&work, "mklink /J loop .");
    let ask = |command: &str, path: &Path| {
        let done = Command::new(PROGRAM).arg(command).arg(path).status().unwrap();
        assert!(done.success(), "{command}");
    };
    let status = || fs::read_to_string(data_dir().unwrap().join("status.json")).unwrap_or_default();
    ask("backup-on", &root);
    wait_for("the drive itself to be refused", || status().contains("cannot be backed up"));
    ask("backup-on", &work);
    wait_for("the first backup", || find(&vault, "report.txt").is_some());
    assert_eq!(contents(&vault, "report.txt"), b"one\r\n");
    assert!(find(&vault, "loop").is_none());
    let copy = find(&vault, "report.txt").unwrap();
    let pc = std::env::var("COMPUTERNAME").unwrap();
    assert!(find(&vault, "Computers").is_some() && find(&vault, &pc).is_some());
    cmd(&work, "echo two>> report.txt");
    wait_for("the new version", || find(&vault, "report.txt").unwrap().version == 2);
    cmd(&work, "ren report.txt renamed.txt");
    wait_for("the rename", || find(&vault, "renamed.txt").is_some_and(|n| n.id == copy.id));
    let shown = root.join("Computers").join(&pc).join(work.file_name().unwrap());
    wait_for("the copy in the drive folder", || shown.join("renamed.txt").exists());
    cmd(&shown, "echo changed in the drive> renamed.txt");
    wait_for("that edit", || find(&vault, "renamed.txt").unwrap().version == 4);
    assert_eq!(fs::read(work.join("renamed.txt")).unwrap(), b"one\r\ntwo\r\n");
    cmd(&work, "echo gone> gone.txt");
    wait_for("another file", || find(&vault, "gone.txt").is_some());
    cmd(&work, "del gone.txt");
    wait_for("its deletion", || find(&vault, "gone.txt").is_none());
    ask("backup-off", &work);
    assert!(find(&vault, "renamed.txt").is_some());

    let (garden, beds) = two_accounts(&home, &account);
    an_older_copy(&garden, &beds);

    let removed = Command::new(PROGRAM).arg("uninstall").status().unwrap();
    assert!(removed.success());
    assert!(work.join("renamed.txt").exists());
    cmd(&work, "rmdir loop");
    fs::remove_dir_all(&work).unwrap();
}
