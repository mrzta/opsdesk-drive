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

use drive_sync::{
    engine::Engine,
    vault::{Node, Vault},
    windows::{
        account::data_dir,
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
    let program = env!("CARGO_BIN_EXE_OpsDeskDriveSync");
    let mut sign_in = Command::new(program)
        .arg("sign-in")
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let (token, kek) = (&account.session_token, &account.kek_b64);
    let input = format!(r#"{{"server":"{URL}","session_token":"{token}","kek":"{kek}"}}"#);
    let mut stdin = sign_in.stdin.take().unwrap();
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    assert!(sign_in.wait().unwrap().success());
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

    println!("-- a chosen folder is backed up, and only its copies change");
    let work = home.join(format!("backup-test-{}", Uuid::new_v4()));
    fs::create_dir(&work).unwrap();
    cmd(&work, "echo one> report.txt");
    cmd(&work, "mklink /J loop .");
    let ask = |command: &str, path: &Path| {
        let done = Command::new(program).arg(command).arg(path).status().unwrap();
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
    let removed = Command::new(program).arg("uninstall").status().unwrap();
    assert!(removed.success());
    assert!(work.join("renamed.txt").exists());
    cmd(&work, "rmdir loop");
    fs::remove_dir_all(&work).unwrap();
}
