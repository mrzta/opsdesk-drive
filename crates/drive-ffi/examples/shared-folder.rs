//! usage: shared-folder SERVER STARTING_PASSWORD PASSWORD
//! Gives a new test server three people, anna, ben and carl, a shared folder of anna's with something in it, and a folder
//! "Holiday" in ben's own drive. Prints
//! links that let ben in, first as somebody who can change it and then as one who can only look. After each line
//! on its input it says what anna sees. With "out" she first takes carl out, who is in the folder too, and adds a file
//! with the key that the folder gets then.

use drive_ffi::{shared_folders::FolderRole, DriveClient};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [server, starting_password, password] = args.as_slice() else {
        panic!("usage: shared-folder SERVER STARTING_PASSWORD PASSWORD");
    };
    // One that it made itself is fine for a test server.
    let found = drive_ffi::trust::find_unknown_certificate(server.clone()).unwrap();
    let server = found.map_or_else(|| server.clone(), |found| found.trusted_address);
    let join = |name: &str, code: &str| {
        let made = drive_ffi::set_up_account(server.clone(), name.into(), code.into(), password.clone()).unwrap();
        DriveClient::from_session(server.clone(), made.session_token, made.kek_b64).unwrap()
    };
    let anna = join("anna", starting_password);
    let ben = join("ben", &anna.invite_person("ben".into(), None, None).unwrap().starting_password);

    let carl = join("carl", &anna.invite_person("carl".into(), None, None).unwrap().starting_password);

    let id = anna.create_shared_folder("Family".into(), "anna".into()).unwrap();
    let for_carl = anna.invite_to_folder(id.clone(), FolderRole::Editor).unwrap().link;
    carl.accept_folder_invitation(for_carl, "carl".into()).unwrap();
    let family = anna.open_shared_folder(id.clone()).unwrap();
    let trips = family.create_folder("Trips".into(), None).unwrap();
    let dir = std::env::temp_dir().join("opsdesk-shared-folder-example");
    std::fs::create_dir_all(&dir).unwrap();
    for (name, mime, into, contents) in [
        ("Shopping.txt", "text/plain", None, &b"Milk, bread and apples"[..]),
        ("Garden.png", "image/png", None, include_bytes!("garden.png")),
        ("Lisbon.txt", "text/plain", Some(trips), &b"Two nights in May"[..]),
    ] {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        family.upload_file(path.to_string_lossy().into_owned(), name.into(), mime.into(), into, false).unwrap();
    }
    // One of ben's own, which he can share.
    let holiday = ben.create_folder("Holiday".into(), None).unwrap();
    let days = ben.create_folder("Days".into(), Some(holiday.clone())).unwrap();
    for (name, into, contents) in [("Tickets.txt", holiday, "Two tickets"), ("Monday.txt", days, "To the beach")] {
        let path = dir.join(name);
        std::fs::write(&path, contents).unwrap();
        ben.upload_file(path.to_string_lossy().into_owned(), name.into(), "text/plain".into(), Some(into), false).unwrap();
    }
    for role in [FolderRole::Editor, FolderRole::Viewer] {
        println!("{}", anna.invite_to_folder(id.clone(), role).unwrap().link);
    }
    let mut line = String::new();
    while std::io::stdin().read_line(&mut line).unwrap() > 0 {
        if std::mem::take(&mut line).trim() == "out" {
            let members = anna.list_folder_members(id.clone()).unwrap();
            let carl = members.into_iter().find(|member| member.name.as_deref() == Some("carl")).unwrap();
            anna.remove_folder_member(id.clone(), carl.member_id, true).unwrap();
            let path = dir.join("After carl.txt");
            std::fs::write(&path, "Carl has no key for this").unwrap();
            family.upload_file(path.to_string_lossy().into_owned(), "After carl.txt".into(), "text/plain".into(), None, false).unwrap();
        }
        let mut files: Vec<String> = family.list_nodes().unwrap().into_iter().map(|node| node.path).collect();
        files.sort();
        let members: Vec<_> = anna.list_folder_members(id.clone()).unwrap().into_iter().map(|m| (m.name, m.role)).collect();
        println!("anna sees {files:?} and {members:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}
