//! What people do with the app, against a real server. `scripts/test-live.sh` starts one and runs this:
//! it needs `OPSDESK_TEST_SERVER`, which has no account yet, and its `OPSDESK_TEST_STARTING_PASSWORD`.

use std::{
    env, fs,
    path::Path,
    process::Command,
    sync::{Arc, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

use drive_desktop::{
    account::{recover, Recovery},
    copies,
    library::{trash_shown, Library, Shown},
    links::{share, Shared},
    people::{standing, Standing},
    photos::{albums_of, belongs, days_of, Date, Photo},
    places::Places,
    session::Session,
    sign_in::{accept, choose_password, enter_code, sign_in, Details, Invitation, Step},
    transfers::{plan_download, plan_upload, run_copy, run_download, run_share, run_upload, Meter, SmallPictures},
    DriveClient, DriveError,
};
use drive_server::two_step::{decode_base32, totp_code};

const OWN: &str = "four quite random words";
const NEW: &str = "another four random words";

fn typed(server: &str, password: &str) -> Details {
    Details { server: server.into(), username: "Anna".into(), password: password.into() }
}

fn list(drive: &DriveClient) -> Library {
    Library::new(drive.list_nodes().unwrap())
}

fn names(library: &Library, shown: Shown) -> Vec<String> {
    let mut names: Vec<_> = library.list(&shown).iter().map(|node| node.name.clone()).collect();
    names.sort();
    names
}

#[test]
#[ignore = "needs a server, see scripts/test-live.sh"]
fn a_first_day_with_the_app() {
    let Ok(server) = env::var("OPSDESK_TEST_SERVER") else { return };
    let starting = env::var("OPSDESK_TEST_STARTING_PASSWORD").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let of = |name: &str| dir.path().join(name);
    let places = Places { config: of("config"), data: of("data"), cache: of("cache"), runtime: of("run"), home: of("home") };

    let session = first_sign_in(&server, &starting);
    let (session, backup_codes) = with_a_code(&server, &session);
    let drive = session.connect(&places).unwrap();
    uploads(&drive, dir.path());
    changes(&drive);
    photos(&drive, dir.path());
    versions(&drive, dir.path());
    links(&drive, dir.path());
    downloads(&drive, dir.path(), &places);
    equal_files(&drive, dir.path());
    a_folder_with_others(&drive, dir.path());
    let session = passwords(&server, &places, &session, &backup_codes);
    let drive = session.connect(&places).unwrap();
    people(&server, &places, &session, &drive);

    drive.sign_out().unwrap();
    let again = Session::from_secret(session.secret().as_bytes()).unwrap().connect(&places).unwrap();
    assert!(matches!(again.list_nodes(), Err(DriveError::Unauthorized { .. })));
}

fn first_sign_in(server: &str, starting: &str) -> Session {
    // A new server gets no password at all that is not a starting password, so that it cannot collect them.
    let refused = sign_in(typed(server, "not the password")).unwrap_err();
    assert!(refused.starts_with("This server is new"), "{refused}");
    assert_eq!(
        sign_in(typed(server, "AAAA-AAAA-AAAA-AAAA")).unwrap_err(),
        "The username or password is not right."
    );
    let Step::OwnPassword(invited) = sign_in(typed(server, starting)).unwrap() else {
        panic!("the starting password has to lead to one's own");
    };
    assert!(choose_password(&invited, starting).is_err());
    let welcome = choose_password(&invited, OWN).unwrap();
    assert!(welcome.recovery_key.unwrap().len() > 20);

    let nameless = Details { username: String::new(), ..typed(server, starting) };
    assert!(sign_in(nameless).unwrap_err().contains("used already"));
    assert!(sign_in(typed(server, starting)).unwrap_err().contains("leave the username empty"));
    assert_eq!(
        sign_in(typed(server, "not the password")).unwrap_err(),
        "The username or password is not right."
    );
    let Step::SignedIn(session) = sign_in(typed(server, OWN)).unwrap() else {
        panic!("no code was turned on");
    };
    assert_eq!(session.username, "anna");
    session
}

/// The server has words of its own for it in some places.
#[track_caller]
fn assert_wrong_password(said: &str) {
    assert!(["The password is not right.", "The current password is wrong."].contains(&said), "{said}");
}

/// What an authenticator app shows now.
fn code_for(secret: &str) -> String {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
    totp_code(&decode_base32(secret).unwrap(), now.try_into().unwrap())
}

fn with_a_code(server: &str, session: &Session) -> (Session, Vec<String>) {
    assert!(!session.two_step().unwrap().enabled);
    assert_wrong_password(&session.begin_two_step("not the password").unwrap_err());
    let setup = session.begin_two_step(OWN).unwrap();
    assert!(setup.otpauth_uri.starts_with("otpauth://"));
    let wrong = session.finish_two_step("000000").unwrap_err();
    assert!(wrong.contains("code") && !wrong.contains("password"), "{wrong}");
    let backup_codes = session.finish_two_step(&code_for(&setup.secret_base32)).unwrap();
    assert!(session.two_step().unwrap().enabled);

    let Step::Code(challenge) = sign_in(typed(server, OWN)).unwrap() else {
        panic!("the server has to ask for a code");
    };
    assert!(enter_code(&challenge, "000000").unwrap_err().starts_with("That code is not right"));
    (enter_code(&challenge, &format!(" {} ", backup_codes[0])).unwrap(), backup_codes)
}

fn a_folder_with_others(drive: &DriveClient, dir: &Path) {
    let party = dir.join("Party");
    fs::create_dir_all(party.join("Food")).unwrap();
    fs::write(party.join("Food/cake.txt"), "chocolate").unwrap();
    fs::write(party.join("guests.txt"), "everybody").unwrap();
    let plan = plan_upload(std::slice::from_ref(&party), &[]);
    run_upload(drive, &plan, None, &Arc::default(), |_, _| {});
    let library = list(drive);
    let folder = library.list(&Shown::Folder(None)).into_iter().find(|node| node.name == "Party").unwrap().clone();
    let bytes = library.bytes_in(&folder.node_id);
    assert_eq!(bytes, 18);

    let made = Mutex::new(None);
    let share = |meter: &Arc<Meter>| {
        run_share(drive, &folder, bytes, "Anna", meter, |id| *made.lock().unwrap() = Some(id))
    };
    // Stopped before it began, it leaves everything as it was.
    let stopped = Arc::<Meter>::default();
    stopped.stop();
    assert_eq!(share(&stopped).done, 0);
    assert!(list(drive).get(&folder.node_id).is_some());

    let outcome = share(&Arc::default());
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    let id = made.lock().unwrap().take().unwrap();
    assert!(list(drive).get(&folder.node_id).is_none());
    let shared = list(&drive.open_shared_folder(id.clone()).unwrap());
    assert_eq!(names(&shared, Shown::Folder(None)), ["Food", "guests.txt"]);
    drive.delete_shared_folder(id).unwrap();
    drive.delete_forever(folder.node_id.clone()).unwrap();
}

fn uploads(drive: &DriveClient, dir: &Path) {
    let trip = dir.join("Trip");
    fs::create_dir_all(trip.join("Day 1")).unwrap();
    fs::create_dir_all(trip.join("Empty")).unwrap();
    fs::write(trip.join("Day 1/map.txt"), "turn left").unwrap();
    fs::write(trip.join("same.txt"), "turn left").unwrap();
    fs::write(trip.join("nothing.txt"), "").unwrap();

    // Twice, as people do: the second time changes nothing.
    for _ in 0..2 {
        let plan = plan_upload(std::slice::from_ref(&trip), &[]);
        let meter = Arc::default();
        let outcome = run_upload(drive, &plan, None, &meter, |_, _| {});
        assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
        // Three files and an empty folder.
        assert_eq!((plan.skipped, outcome.done, meter.bytes()), (0, 4, 18));
    }
    let library = list(drive);
    assert_eq!(names(&library, Shown::Folder(None)), ["Trip"]);
    let trip = library.list(&Shown::Folder(None))[0].node_id.clone();
    assert_eq!(names(&library, Shown::Folder(Some(trip))), ["Day 1", "Empty", "nothing.txt", "same.txt"]);
    let map = library.list(&Shown::Search("MAP".into()))[0];
    assert_eq!(library.place(map), "Trip / Day 1");

    let another = dir.join("another.bin");
    fs::write(&another, vec![7; 3 << 20]).unwrap();
    let stopped = Arc::new(Meter::default());
    stopped.stop();
    assert_eq!(run_upload(drive, &plan_upload(&[another], &[]), None, &stopped, |_, _| {}).done, 0);
    assert_eq!(names(&list(drive), Shown::Search("another".into())), Vec::<String>::new());
}

/// Equal contents are one file each, also when they are sent at the same moment.
fn equal_files(drive: &DriveClient, dir: &Path) {
    let equal = dir.join("Equal");
    fs::create_dir(&equal).unwrap();
    let all: Vec<String> = (10..40).map(|n| format!("equal {n}.txt")).collect();
    for name in &all {
        fs::write(equal.join(name), "the same words").unwrap();
    }
    let outcome = run_upload(drive, &plan_upload(&[equal], &[]), None, &Arc::default(), |_, _| {});
    assert_eq!((outcome.done, outcome.problems.len()), (30, 0));
    let library = list(drive);
    let equal = library.list(&Shown::Folder(None)).iter().find(|node| node.name == "Equal").unwrap().node_id.clone();
    assert_eq!(names(&library, Shown::Folder(Some(equal.clone()))), all);
    drive.delete_node(equal).unwrap();
}

fn changes(drive: &DriveClient) {
    let id = |name: &str| list(drive).list(&Shown::Search(name.into()))[0].node_id.clone();
    let (trip, day) = (id("Trip"), id("Day"));

    drive.rename_node(day.clone(), "First day".into(), Some(trip.clone())).unwrap();
    drive.set_starred(day.clone(), true).unwrap();
    assert_eq!(names(&list(drive), Shown::Starred), ["First day"]);

    let map = id("map");
    drive.move_node(map.clone(), None).unwrap();
    assert_eq!(names(&list(drive), Shown::Folder(None)), ["Trip", "map.txt"]);
    drive.move_node(map, Some(day)).unwrap();

    drive.trash_with_contents(trip.clone()).unwrap();
    assert!(list(drive).is_empty());
    let trash = trash_shown(drive.list_trash().unwrap());
    assert_eq!(trash.iter().map(|item| item.name.as_str()).collect::<Vec<_>>(), ["Trip"]);
    drive.restore_from_trash(trip, true).unwrap();
    assert_eq!(list(drive).place(list(drive).get(&id("map")).unwrap()), "Trip / First day");

    let empty = id("Empty");
    drive.delete_node(empty.clone()).unwrap();
    assert_eq!(drive.delete_forever(empty).unwrap(), 1);
    assert!(drive.list_trash().unwrap().is_empty());

    // A second copy next to the first one, and then away with both copies at once.
    let library = list(drive);
    let map = library.list(&Shown::Search("map".into()))[0];
    for _ in 0..2 {
        let made = Mutex::new(Vec::new());
        let done = run_copy(drive, std::slice::from_ref(map), &Arc::default(), |id| made.lock().unwrap().push(id.to_string()));
        assert_eq!((done.done, done.problems.len(), made.into_inner().unwrap().len()), (1, 0, 1));
    }
    assert_eq!(names(&list(drive), Shown::Search("map".into())), ["map copy 2.txt", "map copy.txt", "map.txt"]);
    for copy in list(drive).list(&Shown::Search("copy".into())) {
        assert_eq!((&copy.parent_id, copy.size_bytes), (&map.parent_id, map.size_bytes));
        drive.delete_node(copy.node_id.clone()).unwrap();
    }
    assert_eq!(drive.empty_trash().unwrap(), 2);
    assert!(drive.list_trash().unwrap().is_empty());
}

fn photos(drive: &DriveClient, dir: &Path) {
    let picture = dir.join("IMG_20250102_030405.jpg");
    fs::write(&picture, "not really a picture").unwrap();
    let small = b"a small one";
    let pictures = SmallPictures::default();
    let outcome = run_upload(drive, &plan_upload(&[picture], &[]), None, &Arc::default(), |_, id| {
        pictures.add(drive, id, small.to_vec());
    });
    assert_eq!((outcome.done, outcome.problems.len(), pictures.store(drive)), (1, 0, 1));

    let days = |drive: &DriveClient| {
        let nodes = drive.list_nodes().unwrap();
        let photos: Vec<Photo> = nodes.into_iter().filter(belongs).map(Arc::new).collect();
        days_of(&photos, 20_817, |at| at.div_euclid(86_400))
    };
    let all = days(drive);
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].date(), Date { year: 2025, month: 1, day: 2 });
    let id = all[0].photos[0].node_id.clone();
    let found = drive.photo_previews(vec![id.clone()]).unwrap();
    assert_eq!(found[0].picture, small);

    // The clock said the wrong year.
    let new_year = 1_704_067_200;
    drive.set_taken_at(id.clone(), Some(new_year)).unwrap();
    assert_eq!(days(drive)[0].date(), Date { year: 2024, month: 1, day: 1 });
    assert_eq!(days(drive)[0].photos[0].dated_at, Some(new_year));

    drive.change_albums(id.clone(), vec!["Winter".into()], Vec::new()).unwrap();
    let albums = albums_of(&days(drive));
    assert_eq!(albums.iter().map(|album| (album.name.as_str(), album.own)).collect::<Vec<_>>(), [("Winter", true)]);
    drive.change_albums(id.clone(), Vec::new(), vec!["Winter".into()]).unwrap();
    assert!(albums_of(&days(drive)).is_empty());
    drive.delete_node(id).unwrap();
}

fn versions(drive: &DriveClient, dir: &Path) {
    let file = dir.join("letter.txt");
    for (text, replaced) in [("first", 0), ("second", 1)] {
        fs::write(&file, text).unwrap();
        let plan = plan_upload(std::slice::from_ref(&file), &names(&list(drive), Shown::Folder(None)));
        let outcome = run_upload(drive, &plan, None, &Arc::default(), |_, _| {});
        assert_eq!((outcome.done, outcome.replaced), (1, replaced));
    }
    let library = list(drive);
    let id = library.list(&Shown::Search("letter".into()))[0].node_id.clone();
    let earlier = drive.list_versions(id.clone()).unwrap();
    assert_eq!(earlier.iter().map(|version| version.size_bytes).collect::<Vec<_>>(), [5]);
    drive.restore_version(id.clone(), earlier[0].version).unwrap();
    assert_eq!(list(drive).get(&id).unwrap().size_bytes, 5);
    assert_eq!(drive.list_versions(id.clone()).unwrap().len(), 2);
    drive.delete_node(id).unwrap();
}

/// Opens a page as the browser of somebody without an account.
fn as_a_guest(script: &str, arguments: &[&str]) -> String {
    let script = format!("{}/../../crates/drive-ffi/tests/{script}", env!("CARGO_MANIFEST_DIR"));
    let page = Command::new("node").arg(script).args(arguments).output().expect("needs Node");
    assert!(page.status.success(), "{}", String::from_utf8_lossy(&page.stderr));
    String::from_utf8(page.stdout).unwrap()
}

fn links(drive: &DriveClient, dir: &Path) {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs()).unwrap();
    let library = list(drive);
    let shared = || Shared::ask(drive, &list(drive), now).unwrap();
    let (map, trip) = (library.list(&Shown::Search("map".into()))[0], library.list(&Shown::Folder(None))[0]);
    assert!(shared().is_empty());

    let file = share(drive, map, Some(7), "", now).unwrap();
    let folder = share(drive, trip, None, "a secret word", now).unwrap();
    let hex = |text: &str| text.bytes().map(|byte| format!("{byte:02x}")).collect::<String>();
    assert!(as_a_guest("run_share_page.mjs", &[&file]).contains("map.txt"));
    let opened = as_a_guest("run_share_page.mjs", &[&folder, "a secret word", "same.txt"]);
    assert!(opened.contains(&hex("turn left")), "{opened}");
    assert!(!as_a_guest("run_share_page.mjs", &[&folder, "a wrong word", "same.txt"]).contains(&hex("turn left")));
    let links = shared().links;
    let mut names: Vec<_> = links.iter().map(|link| link.node.as_ref().unwrap().name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, ["Trip", "map.txt"]);
    assert!(links.iter().any(|link| link.until == Some(now + 604_800)));
    assert!(links.iter().all(|link| link.can_change_end));
    for link in links {
        assert_eq!(link.url.as_ref(), Some(if link.has_password { &folder } else { &file }));
        if !link.has_password {
            assert_eq!(drive.change_share_end(link.id.clone(), None).unwrap(), None);
            assert!(shared().links.iter().all(|link| link.until.is_none()));
            drive.revoke_share(link.id).unwrap();
            continue;
        }
        // Another password makes another link, and the old one opens nothing any more.
        let new = drive.change_share_password(link.id, None).unwrap();
        assert!(new.url != folder && as_a_guest("run_share_page.mjs", &[&new.url, "", "same.txt"]).contains(&hex("turn left")));
        drive.revoke_share(new.share_id).unwrap();
    }
    assert!(shared().is_empty());

    let made = drive.create_file_request(trip.node_id.clone(), 1_000_000, 5, None).unwrap();
    let sent = dir.join("from a guest.txt");
    fs::write(&sent, "hello").unwrap();
    let page = as_a_guest("run_request_page.mjs", &[&made.url, sent.to_str().unwrap(), "from a guest.txt", "text/plain"]);
    assert!(page.contains(r#""failure":null"#), "{page}");
    assert_eq!((shared().waiting(), shared().requests[0].state()), (1, "1 new file · 1 of 5 received".to_string()));
    // Turned off, it stays in the list as long as something waits there.
    let second = drive.create_file_request(trip.node_id.clone(), 1_000_000, 5, None).unwrap();
    as_a_guest("run_request_page.mjs", &[&second.url, sent.to_str().unwrap(), "late.txt", "text/plain"]);
    drive.disable_file_request(second.request_id.clone()).unwrap();
    let ended: Vec<_> = shared().requests.into_iter().filter(|request| request.ended).collect();
    assert_eq!(ended.iter().map(|request| request.waiting).collect::<Vec<_>>(), [1]);
    let late = drive.fetch_file_request_uploads(second.request_id).unwrap().files.remove(0).node_id;
    drive.delete_node(late).unwrap();
    assert_eq!(shared().requests.len(), 1);
    assert_eq!(drive.file_request_link(made.request_id.clone()).unwrap(), made.url);
    let collected = drive.fetch_file_request_uploads(made.request_id.clone()).unwrap();
    assert!(collected.files.len() == 1 && collected.unreadable.is_empty(), "{collected:?}");
    assert_eq!(shared().waiting(), 0);
    drive.disable_file_request(made.request_id).unwrap();
    assert!(shared().is_empty());
    let library = list(drive);
    let arrived = library.list(&Shown::Search("guest".into()))[0];
    assert_eq!((library.place(arrived), arrived.size_bytes), ("Trip".to_string(), 5));
    drive.delete_node(arrived.node_id.clone()).unwrap();
}

/// Another password, a lost device, and a forgotten password. Gives the session that is left.
fn passwords(server: &str, places: &Places, session: &Session, backup_codes: &[String]) -> Session {
    let works = |session: &Session| session.connect(places).unwrap().list_nodes().map(|nodes| nodes.len());
    let all = works(session).unwrap();
    assert!(all > 0);
    assert_wrong_password(&session.change_password("not the password", NEW).unwrap_err());
    let changed = session.change_password(OWN, NEW).unwrap();
    assert_eq!(works(&changed).unwrap(), all);

    let locked = changed.lock_lost_device_out(NEW, OWN).unwrap();
    assert_eq!(works(&locked).unwrap(), all);
    assert!(works(&changed).is_err());

    assert_wrong_password(&locked.end_two_step("not the password", &backup_codes[1]).unwrap_err());
    assert!(locked.end_two_step(OWN, "000000").unwrap_err().contains("code"));
    locked.end_two_step(OWN, &backup_codes[1]).unwrap();
    assert!(!locked.two_step().unwrap().enabled);

    assert_wrong_password(&locked.new_recovery_key("not the password").unwrap_err());
    let key = locked.new_recovery_key(OWN).unwrap();
    let wrong = format!("{}{}", if key.starts_with('A') { "B" } else { "A" }, &key[1..]);
    assert!(recover(server, "anna", &wrong, NEW).unwrap_err().contains("recovery key"));
    let Recovery::Done(back, _) = recover(server, " Anna ", &key, NEW).unwrap() else {
        panic!("there is no certificate to compare");
    };
    assert_eq!(works(&back).unwrap(), all);
    assert!(matches!(works(&locked), Err(DriveError::Unauthorized { .. })));
    back
}

/// The admin lets somebody in, and takes them off again.
fn people(server: &str, places: &Places, session: &Session, drive: &DriveClient) {
    let now = i64::try_from(SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()).unwrap();
    assert_eq!(drive.get_usage().unwrap().is_admin, Some(true));
    let invitation = drive.invite_person("Ben".into(), None, Some(5_000_000)).unwrap();
    let person = || drive.list_people().unwrap().into_iter().next();
    assert!(matches!(standing(&person().unwrap(), now), Standing::Invited(1..)));
    assert_eq!(person().unwrap().name.as_deref(), Some("Ben"));

    let ben = Details { username: String::new(), ..typed(server, &invitation.starting_password) };
    let Step::OwnPassword(mut invited) = sign_in(ben).unwrap() else {
        panic!("an invitation leads to one's own password");
    };
    invited.username = "ben".into();
    let his = choose_password(&invited, OWN).unwrap().session;
    let his_drive = his.connect(places).unwrap();
    let usage = his_drive.get_usage().unwrap();
    assert_eq!((usage.is_admin, usage.limit_bytes), (Some(false), Some(5_000_000)));
    assert!(his_drive.list_people().is_err());

    let change = |paused| {
        let id = invitation.person_id.clone();
        drive.change_person(id, "Ben Miller".into(), None, None, paused).unwrap();
    };
    change(true);
    assert_eq!(standing(&person().unwrap(), now), Standing::Paused);
    assert!(his_drive.list_nodes().is_err());
    change(false);
    assert!(his_drive.list_nodes().unwrap().is_empty());
    assert_eq!(person().unwrap().name.as_deref(), Some("Ben Miller"));

    assert_wrong_password(&session.remove_person("not the password", &invitation.person_id).unwrap_err());
    session.remove_person(NEW, &invitation.person_id).unwrap();
    assert!(person().is_none());
    assert!(his_drive.list_nodes().is_err());

    // Somebody who opens the link of the invitation, and leaves by themselves.
    let code = drive.invite_person("Cleo".into(), None, None).unwrap().starting_password;
    let place = server.trim_start_matches("http://");
    let link = Invitation::read(&format!("opsdeskdrive://join?server={place}&name=cleo#{code}")).unwrap();
    assert_eq!((link.server.as_str(), link.name.as_deref()), (place, Some("cleo")));
    let Step::OwnPassword(invited) = accept(server, "cleo", &link).unwrap() else {
        panic!("an invitation leads to one's own password");
    };
    let hers = choose_password(&invited, OWN).unwrap().session;
    assert_eq!(hers.username, "cleo");
    assert!(accept(server, "", &link).unwrap_err().starts_with("This invitation was used already"));
    assert_wrong_password(&hers.delete_account("not the password").unwrap_err());
    hers.delete_account(OWN).unwrap();
    assert!(person().is_none());
    assert!(drive.server_stats().unwrap().disk_total_bytes > 0 || cfg!(windows));
}

fn downloads(drive: &DriveClient, dir: &Path, places: &Places) {
    let library = list(drive);
    let trip = library.list(&Shown::Folder(None))[0].node_id.clone();
    let into = dir.join("saved");
    fs::create_dir(&into).unwrap();
    let plan = plan_download(&library, &[trip], &into);
    let outcome = run_download(drive, &plan, &Arc::default());
    assert!(outcome.problems.is_empty(), "{:?}", outcome.problems);
    assert_eq!(outcome.done, 3);
    assert_eq!(fs::read_to_string(into.join("Trip/First day/map.txt")).unwrap(), "turn left");
    assert_eq!(fs::read(into.join("Trip/nothing.txt")).unwrap(), b"");

    let node = library.list(&Shown::Search("same".into()))[0];
    let copy = copies::place_for(places, node).unwrap();
    drive.download_file(node.node_id.clone(), copy.to_string_lossy().into_owned()).unwrap();
    copies::protect(&copy).unwrap();
    assert_eq!(fs::read_to_string(&copy).unwrap(), "turn left");
    copies::clear(places).unwrap();
    assert!(!copy.exists());
}
