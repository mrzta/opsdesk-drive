//! Albums and dates of photos through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test gallery -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::{collections::HashMap, path::Path, sync::Arc};

use common::with_server;
use drive_ffi::{gallery::PhotoOrigin, register_account, DriveClient, NodeSummary, PhotoPreview};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "first password";
const RECORDED: i64 = 1_798_395_300;

fn mp4_box(kind: &[u8; 4], contents: &[u8]) -> Vec<u8> {
    [&(contents.len() as u32 + 8).to_be_bytes()[..], kind, contents].concat()
}

/// As phones write it, with what it says about itself behind three pieces of pictures.
fn video() -> Vec<u8> {
    let since_1904 = (RECORDED + 2_082_844_800) as u32;
    let header = [&[0u8; 4][..], &since_1904.to_be_bytes(), &[0; 12]].concat();
    [
        mp4_box(b"ftyp", b"isom"),
        mp4_box(b"mdat", &vec![7; 3 << 20]),
        mp4_box(b"moov", &mp4_box(b"mvhd", &header)),
    ]
    .concat()
}

fn upload(drive: &DriveClient, dir: &Path, name: &str, contents: &[u8]) -> String {
    let path = dir.join("upload.part");
    std::fs::write(&path, contents).unwrap();
    let path = path.to_string_lossy().into_owned();
    drive.upload_file(path, name.into(), String::new(), None, false).unwrap().node_id
}

fn find(drive: &DriveClient, id: &str) -> NodeSummary {
    drive.list_nodes().unwrap().into_iter().find(|node| node.node_id == id).unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn albums_and_dates_stay_with_a_photo(pool: PgPool) {
    with_server(pool, |server, dir| {
        let session = register_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let open = || -> Arc<DriveClient> {
            let (token, kek) = (session.session_token.clone(), session.kek_b64.clone());
            DriveClient::from_session(server.into(), token, kek).unwrap()
        };
        let drive = open();
        let photo = upload(&drive, dir, "IMG-20261227-WA0001.jpg", b"one");
        let other = upload(&drive, dir, "picture.jpg", b"two");
        let clip = upload(&drive, dir, "clip.mp4", &video());
        assert_eq!(find(&drive, &photo).dated_at, Some(1_798_329_600));
        assert_eq!(find(&drive, &other).dated_at, None);
        assert_eq!(find(&drive, &clip).taken_at, Some(RECORDED));

        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        let changed = drive.change_albums(photo.clone(), names(&["Summer", "Family"]), vec![]).unwrap();
        assert_eq!(drive.change_albums(photo.clone(), names(&["Summer"]), vec![]).unwrap(), changed);
        drive.set_starred(photo.clone(), true).unwrap();
        // New contents under the same name, a new name, and the way back to the first contents.
        assert_eq!(upload(&drive, dir, "IMG-20261227-WA0001.jpg", b"edited"), photo);
        drive.rename_node(photo.clone(), "beach.jpg".into(), None).unwrap();
        let first = drive.list_versions(photo.clone()).unwrap().pop().unwrap().version;
        drive.restore_version(photo.clone(), first).unwrap();
        let seen = find(&open(), &photo);
        assert_eq!(seen.content_id, blake3::hash(b"one").to_hex()[..32]);
        assert_eq!((seen.name.as_str(), seen.starred), ("beach.jpg", true));
        assert_eq!(seen.albums, names(&["Family", "Summer"]));
        let back = dir.join("back");
        drive.download_file(photo.clone(), back.to_string_lossy().into_owned()).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), b"one");
        // An album gets another name by moving its photos.
        drive.change_albums(photo.clone(), names(&["Summer 2026"]), names(&["Summer"])).unwrap();
        assert_eq!(find(&drive, &photo).albums, names(&["Family", "Summer 2026"]));

        // A video stored without its date, as earlier versions did, gets it later.
        drive.set_taken_at(clip.clone(), None).unwrap();
        assert_eq!(find(&drive, &clip).dated_at, None);
        assert_eq!(drive.clone().find_date(clip.clone()).unwrap(), Some(RECORDED));
        assert_eq!(find(&drive, &clip).dated_at, Some(RECORDED));
        assert_eq!(drive.clone().find_date(other.clone()).unwrap(), None);
        assert_eq!(drive.clone().photo_details(clip.clone()).unwrap().taken_at, Some(RECORDED));
        assert_eq!(drive.clone().photo_details(other).unwrap().camera, None);
        // What it holds is still what it was.
        drive.download_file(clip.clone(), back.to_string_lossy().into_owned()).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), video());

        // A phone may only let go of what is really there.
        let hash = |contents: &[u8]| blake3::hash(contents).to_hex().to_string();
        let asked = vec![hash(b"one"), hash(b"never stored"), "not a hash".to_string()];
        assert_eq!(drive.stored_contents(asked.clone()).unwrap(), [hash(b"one")]);
        open().trash_with_contents(photo).unwrap();
        assert!(drive.stored_contents(asked).unwrap().is_empty());

        // The server's disk loses a photo. It is then no reason to delete the one on the phone, and comes back
        // when the phone sends it again, although it has another name in the drive.
        let pieces = || {
            let mut found = std::collections::HashSet::new();
            let mut folders = vec![dir.join("data").join("blobs")];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap().map(|entry| entry.unwrap().path()) {
                    if entry.is_dir() {
                        folders.push(entry);
                    } else {
                        found.insert(entry);
                    }
                }
            }
            found
        };
        let before = pieces();
        let picture = vec![9; (4 << 20) + 100];
        let send = |name: &str, contents: &[u8]| {
            let path = dir.join("lost");
            std::fs::write(&path, contents).unwrap();
            let path = path.to_string_lossy().into_owned();
            drive.upload_photo(path, name.into(), String::new(), None, PhotoOrigin::default()).unwrap()
        };
        let lost = send("lost.jpg", &picture);
        assert!(!lost.replaced);
        drive.rename_node(lost.node_id.clone(), "found.jpg".into(), None).unwrap();
        let asked = || drive.stored_contents(vec![hash(&picture)]).unwrap();
        assert_eq!(asked().len(), 1);
        let its = pieces().difference(&before).cloned().collect::<Vec<_>>();
        assert!(its.len() > 1);
        std::fs::remove_file(&its[0]).unwrap();
        std::fs::OpenOptions::new().write(true).open(&its[1]).unwrap().set_len(5).unwrap();
        assert!(asked().is_empty());
        assert_eq!(send("lost.jpg", &picture).node_id, lost.node_id);
        assert_eq!(asked().len(), 1);
        drive.download_file(lost.node_id.clone(), back.to_string_lossy().into_owned()).unwrap();
        assert_eq!(std::fs::read(&back).unwrap(), picture);
        // Once the file in the drive has other contents, those of the phone are not in the drive any more.
        assert!(upload(&drive, dir, "found.jpg", b"painted over") == lost.node_id);
        let again = send("lost.jpg", &picture);
        assert!(again.node_id != lost.node_id);
        assert_eq!(send("lost.jpg", &picture).node_id, again.node_id);
        // Two files of one name in a folder would be taken for one by the next upload.
        assert!(drive.rename_node(again.node_id, "FOUND.jpg".into(), None).is_err());

        // From a phone, with the album and the date that only the phone knows.
        let sent = dir.join("sent");
        std::fs::write(&sent, b"three").unwrap();
        let origin = PhotoOrigin {
            changed_at: Some(77),
            albums: names(&["Holiday "]),
            preview: Some(b"small".to_vec()),
            ..Default::default()
        };
        let path = sent.to_string_lossy().into_owned();
        let sent = drive.upload_photo(path, "x.jpg".into(), String::new(), None, origin).unwrap();
        let seen = find(&drive, &sent.node_id);
        assert_eq!((seen.dated_at, seen.albums.clone()), (Some(77), names(&["Holiday"])));
        // Its preview is there for other devices, and stays when only its details change.
        let previews = |drive: &DriveClient| {
            drive.photo_previews(vec![sent.node_id.clone(), clip.clone()]).unwrap()
        };
        let small = |picture: &[u8]| {
            [PhotoPreview { node_id: sent.node_id.clone(), picture: picture.to_vec() }]
        };
        drive.change_albums(sent.node_id.clone(), names(&["Beach"]), vec![]).unwrap();
        assert_eq!(previews(&open()), small(b"small"));
        let missing: Vec<_> =
            drive.photos_without_preview().unwrap().into_iter().map(|photo| photo.node_id).collect();
        assert!(missing.contains(&clip) && !missing.contains(&sent.node_id));
        // On this device it is kept as sealed as on the server, and opens without asking there.
        let kept = dir.join("previews");
        let device = open();
        device.keep_previews_in(kept.to_string_lossy().into_owned()).unwrap();
        assert_eq!(previews(&device), small(b"small"));
        let files = || std::fs::read_dir(&kept).unwrap().map(|file| file.unwrap().path()).collect::<Vec<_>>();
        assert_eq!(files().len(), 1);
        let sealed = std::fs::read(&files()[0]).unwrap();
        assert!(!sealed.windows(5).any(|part| part == b"small"));
        std::fs::write(kept.join(clip.as_str()), b"damaged").unwrap();
        std::fs::write(kept.join(uuid::Uuid::new_v4().to_string()), b"of a file that is gone").unwrap();
        device.keep_previews_in(kept.to_string_lossy().into_owned()).unwrap();
        assert_eq!(files().len(), 2);
        assert_eq!(previews(&device), small(b"small"));
        // That of earlier contents is of no use.
        assert_eq!(upload(&drive, dir, "x.jpg", b"edited"), sent.node_id);
        drive.list_nodes().unwrap();
        assert!(previews(&drive).is_empty());
        drive.store_photo_preview(sent.node_id.clone(), b"newer".to_vec()).unwrap();
        assert_eq!(previews(&open()), small(b"newer"));
        device.list_nodes().unwrap();
        assert_eq!(previews(&device), small(b"newer"));
        let first = drive.list_versions(sent.node_id.clone()).unwrap().pop().unwrap().version;
        drive.restore_version(sent.node_id.clone(), first).unwrap();
        assert_eq!(find(&drive, &sent.node_id).added_at, seen.added_at);

        // What the owner says about the date stays, whatever the new contents or a device say.
        drive.set_taken_at(sent.node_id.clone(), Some(486_000_000)).unwrap();
        assert_eq!(upload(&drive, dir, "x.jpg", b"edited again"), sent.node_id);
        let seen = find(&drive, &sent.node_id);
        assert_eq!((seen.taken_at, seen.albums), (Some(486_000_000), names(&["Beach", "Holiday"])));
        drive.clone().find_date(sent.node_id.clone()).unwrap();
        assert_eq!(find(&drive, &sent.node_id).taken_at, Some(486_000_000));
        assert!(drive.set_taken_at(sent.node_id.clone(), Some(i64::MAX)).is_err());
        drive.restore_version(sent.node_id.clone(), first).unwrap();
        assert_eq!(find(&drive, &sent.node_id).taken_at, Some(486_000_000));

        // One that an earlier version stored without a date.
        drive.set_taken_at(sent.node_id.clone(), None).unwrap();
        let dates = HashMap::from([(sent.blake3_hash.clone(), 88), (hash(b"elsewhere"), 99)]);
        assert_eq!(drive.fill_dates(dates.clone()).unwrap(), 1);
        assert_eq!(drive.fill_dates(dates).unwrap(), 0);
        assert_eq!(find(&drive, &sent.node_id).taken_at, Some(88));

        let folder = drive.create_folder("Trips".into(), None).unwrap();
        assert!(drive.change_albums(folder, names(&["Summer"]), vec![]).is_err());
    })
    .await;
}
