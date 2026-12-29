//! Searching photos with several devices and a real server. Lists are made up here, the model has no
//! part in it. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test photo_search -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::{path::Path, sync::Arc};

use common::with_server;
use drive_ffi::{
    account::replace_vault_keys,
    photo_index::{PhotoPlace, PhotoSearch},
    register_account, AuthSessionInfo, DriveClient, DriveError,
};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const LEN: u16 = 16;

fn client(server: &str, session: &AuthSessionInfo) -> Arc<DriveClient> {
    let (token, kek) = (session.session_token.clone(), session.kek_b64.clone());
    DriveClient::from_session(server.into(), token, kek).unwrap()
}

/// A list that only fits itself.
fn list(what: usize) -> Vec<f32> {
    (0..usize::from(LEN)).map(|at| if at == what { 1.0 } else { 0.01 }).collect()
}

fn put(client: &DriveClient, dir: &Path, name: &str, contents: &str) -> String {
    let source = dir.join("source");
    std::fs::write(&source, contents).unwrap();
    let source = source.to_str().unwrap().to_string();
    client.upload_file(source, name.into(), String::new(), None, false).unwrap().node_id
}

fn search_on(client: &Arc<DriveClient>, dir: &Path, device: &str) -> Arc<PhotoSearch> {
    let folder = dir.join(device).to_str().unwrap().to_string();
    let search = client.clone().open_photo_search(folder, 1, LEN).unwrap();
    client.list_nodes().unwrap();
    search.refresh().unwrap();
    search
}

/// Looks at everything that is left, as the model would see it: photo N fits list N.
fn look(search: &PhotoSearch, client: &DriveClient, most: u32) -> usize {
    let nodes = client.list_nodes().unwrap();
    let next = search.next_photos(most, true).unwrap();
    for photo in &next {
        let name = &nodes.iter().find(|node| node.node_id == photo.node_id).unwrap().name;
        let what: usize = name.split('.').next().unwrap().parse().unwrap();
        if photo.is_video {
            search.add(photo.content.clone(), Some(0), None, list(LEN as usize - 1)).unwrap();
            search.add(photo.content.clone(), Some(30), None, list(what)).unwrap();
        } else {
            let place = Some(PhotoPlace { latitude: 38.7, longitude: -9.1 });
            search.add(photo.content.clone(), None, place, list(what)).unwrap();
        }
    }
    search.store().unwrap();
    next.len()
}

fn found(search: &PhotoSearch, what: usize) -> Vec<String> {
    search.search(list(what), 0.9, 10).unwrap().into_iter().map(|hit| hit.node_id).collect()
}

fn packs(dir: &Path, device: &str) -> usize {
    let vault = std::fs::read_dir(dir.join(device)).unwrap().next().unwrap().unwrap().path();
    let is_pack = |path: &std::path::PathBuf| path.extension().is_some_and(|ext| ext == "pack");
    std::fs::read_dir(vault).unwrap().map(|file| file.unwrap().path()).filter(is_pack).count()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn devices_share_the_work(pool: PgPool) {
    with_server(pool, |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let drive = client(server, &owner);
        let photos: Vec<String> =
            (0..4).map(|n| put(&drive, dir, &format!("{n}.jpg"), &format!("photo {n}"))).collect();
        let video = put(&drive, dir, "4.mp4", "video");
        put(&drive, dir, "5.txt", "no photo");
        let twin = put(&drive, dir, "0.png", "photo 0");

        let pc = search_on(&drive, dir, "pc");
        assert_eq!((pc.progress(true).unwrap().seen, pc.progress(true).unwrap().left), (0, 5));
        assert_eq!((pc.progress(false).unwrap().left, pc.next_photos(100, false).unwrap().len()), (4, 4));
        assert_eq!(look(&pc, &drive, 2), 2);
        assert_eq!(pc.progress(true).unwrap().left, 3);

        // Another device takes over what there is and does the rest.
        let elsewhere = client(server, &owner);
        let phone = search_on(&elsewhere, dir, "phone");
        assert_eq!(phone.progress(true).unwrap().left, 3);
        assert_eq!(look(&phone, &elsewhere, 100), 3);
        pc.refresh().unwrap();
        assert_eq!(pc.progress(true).unwrap().left, 0);
        for search in [&pc, &phone] {
            for (n, photo) in photos.iter().enumerate().take(4).skip(1) {
                assert_eq!(found(search, n), std::slice::from_ref(photo));
            }
            let mut both = found(search, 0);
            both.sort();
            let mut expected = [photos[0].clone(), twin.clone()];
            expected.sort();
            assert_eq!(both, expected);
            let hits = search.search(list(4), 0.9, 10).unwrap();
            assert_eq!((hits.len(), &hits[0].node_id, hits[0].second), (1, &video, Some(30)));
            assert!(found(search, 9).is_empty());
        }

        // A new name changes nothing, new contents do.
        drive.rename_node(photos[1].clone(), "7.jpg".into(), None).unwrap();
        drive.list_nodes().unwrap();
        assert_eq!(pc.progress(true).unwrap().left, 0);
        put(&drive, dir, "2.jpg", "photo 2, changed");
        drive.list_nodes().unwrap();
        assert!(found(&pc, 2).is_empty());
        assert_eq!(look(&pc, &drive, 100), 1);
        assert_eq!(found(&pc, 2), [photos[2].clone()]);

        // In the trash it is not found, and restoring it costs nothing.
        drive.delete_node(photos[3].clone()).unwrap();
        drive.list_nodes().unwrap();
        assert!(found(&pc, 3).is_empty());
        pc.tidy().unwrap();
        drive.restore_from_trash(photos[3].clone(), false).unwrap();
        drive.list_nodes().unwrap();
        assert_eq!(found(&pc, 3), [photos[3].clone()]);

        // One that this device cannot open is left to others, also after a restart.
        put(&drive, dir, "6.heic", "cannot be opened");
        drive.list_nodes().unwrap();
        let next = pc.next_photos(100, true).unwrap();
        assert_eq!(next.len(), 1);
        pc.skip(next[0].content.clone()).unwrap();
        assert!(pc.next_photos(100, true).unwrap().is_empty());
        drop(pc);
        let pc = search_on(&drive, dir, "pc");
        assert!(pc.next_photos(100, true).unwrap().is_empty());
        elsewhere.list_nodes().unwrap();
        phone.refresh().unwrap();
        assert_eq!(phone.next_photos(100, true).unwrap().len(), 1);
        assert_eq!(found(&pc, 3), [photos[3].clone()]);

        for wrong in [vec![], vec![0.0; LEN.into()], vec![f32::NAN; LEN.into()], vec![1.0; 3]] {
            let content = next[0].content.clone();
            assert!(matches!(pc.add(content, None, None, wrong), Err(DriveError::InvalidArgument { .. })));
        }

        // Erased on one device, it is gone on all, and does not come back from another's copy.
        phone.erase().unwrap();
        pc.refresh().unwrap();
        assert_eq!((packs(dir, "pc"), packs(dir, "phone")), (0, 0));
        assert_eq!(pc.progress(true).unwrap().seen, 0);
        pc.store().unwrap();
        assert_eq!(search_on(&elsewhere, dir, "phone").progress(true).unwrap().seen, 0);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn small_packs_are_joined_without_losing_any(pool: PgPool) {
    with_server(pool, |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let drive = client(server, &owner);
        let photos: Vec<String> =
            (0..12).map(|n| put(&drive, dir, &format!("{n}.jpg"), &format!("photo {n}"))).collect();
        let pc = search_on(&drive, dir, "pc");
        assert!(!pc.tidy().unwrap());
        while look(&pc, &drive, 1) > 0 {}
        let elsewhere = client(server, &owner);
        let phone = search_on(&elsewhere, dir, "phone");
        assert_eq!((packs(dir, "pc"), packs(dir, "phone")), (12, 12));

        // One of the photos is deleted for good.
        drive.delete_node(photos[11].clone()).unwrap();
        drive.delete_forever(photos[11].clone()).unwrap();
        assert!(pc.tidy().unwrap());
        assert_eq!(packs(dir, "pc"), 1);
        // The other one was too late with the same, and takes over the result.
        assert!(!phone.tidy().unwrap());
        phone.refresh().unwrap();
        phone.store().unwrap();
        assert_eq!(packs(dir, "phone"), 1);
        assert!(!pc.tidy().unwrap());
        let new = search_on(&client(server, &owner), dir, "new");
        for search in [&pc, &phone, &new] {
            assert_eq!((search.progress(true).unwrap().seen, search.progress(true).unwrap().left), (11, 0));
            for (n, photo) in photos.iter().enumerate().take(11) {
                assert_eq!(found(search, n), std::slice::from_ref(photo));
            }
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn new_keys_keep_the_work_but_not_the_lost_devices_part(pool: PgPool) {
    let database = pool.clone();
    PACKS_BACK.set(Box::new(move || {
        let pool = database.clone();
        // What a server that helps the lost device would do.
        tokio::runtime::Handle::current().block_on(async move {
            let blobs = "SELECT id, 1::bigint FROM old_packs";
            sqlx::query(sqlx::AssertSqlSafe(format!("INSERT INTO photo_search_packs (blob_id, size_bytes) {blobs}")))
                .execute(&pool)
                .await
                .unwrap();
        });
    }))
    .ok()
    .unwrap();
    sqlx::raw_sql(
        "CREATE TABLE old_packs (id UUID);
         CREATE FUNCTION keep() RETURNS trigger LANGUAGE plpgsql AS
             $$ BEGIN INSERT INTO old_packs VALUES (OLD.blob_id); RETURN OLD; END $$;
         CREATE TRIGGER keep BEFORE DELETE ON photo_search_packs FOR EACH ROW EXECUTE FUNCTION keep();",
    )
    .execute(&pool)
    .await
    .unwrap();
    with_server(pool, |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let drive = client(server, &owner);
        let photo = put(&drive, dir, "3.jpg", "photo");
        let pc = search_on(&drive, dir, "pc");
        assert_eq!(look(&pc, &drive, 10), 1);
        drop(pc);
        let token = owner.session_token.clone();
        let owner = replace_vault_keys(
            server.into(), token, EMAIL.into(), "first password".into(), "second password".into(),
        )
        .unwrap();

        // A device with its own copy seals it again.
        PACKS_BACK.get().unwrap()();
        let drive = client(server, &owner);
        let new = search_on(&drive, dir, "new");
        assert_eq!((new.progress(true).unwrap().seen, new.progress(true).unwrap().left), (0, 1));
        let pc = search_on(&drive, dir, "pc");
        assert_eq!((pc.progress(true).unwrap().seen, pc.progress(true).unwrap().left), (1, 0));
        pc.store().unwrap();
        // Nothing sealed with the replaced keys counts, whatever the server lists.
        assert!(pc.tidy().unwrap());
        assert!(!pc.tidy().unwrap());
        new.refresh().unwrap();
        assert_eq!((new.progress(true).unwrap().seen, new.progress(true).unwrap().left), (1, 0));
        assert_eq!(found(&new, 3), std::slice::from_ref(&photo));

        // A copy that was damaged on this device's disk is fetched again.
        drop(pc);
        let vault = std::fs::read_dir(dir.join("pc")).unwrap().next().unwrap().unwrap().path();
        let files = std::fs::read_dir(vault).unwrap().map(|file| file.unwrap().path());
        for file in files.filter(|path| path.extension().is_some_and(|ext| ext == "pack")) {
            std::fs::write(file, b"damaged").unwrap();
        }
        assert_eq!(found(&search_on(&drive, dir, "pc"), 3), [photo]);
    })
    .await;
}

static PACKS_BACK: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
