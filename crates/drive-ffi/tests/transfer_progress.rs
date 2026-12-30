//! Progress and cancellation through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test transfer_progress -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::sync::{Arc, Barrier, Mutex, Once};

use common::with_server;
use drive_ffi::{register_account, DriveClient, DriveError, TransferProgress};
use sqlx::PgPool;

struct Watch {
    stop_at: u64,
    seen: Mutex<Vec<(u64, u64)>>,
}

impl TransferProgress for Watch {
    fn on_progress(&self, done: u64, total: u64) -> bool {
        self.seen.lock().unwrap().push((done, total));
        done < self.stop_at
    }
}

fn watch(stop_at: u64) -> Arc<Watch> {
    Arc::new(Watch { stop_at, seen: Mutex::new(Vec::new()) })
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn cancelled_transfer_stores_nothing(pool: PgPool) {
    with_server(pool, |server, dir| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into())
                .unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64)
                .unwrap();
        let contents = vec![7u8; 2 * 1024 * 1024 + 5];
        let size = contents.len() as u64;
        let source = dir.join("source");
        std::fs::write(&source, &contents).unwrap();
        let upload = |progress: Arc<Watch>| {
            client.upload_file_with_progress(
                source.to_string_lossy().into_owned(),
                "big.bin".into(),
                String::new(),
                None,
                true,
                Some(progress),
            )
        };

        assert!(matches!(upload(watch(1)), Err(DriveError::Cancelled)));
        assert!(client.list_nodes().unwrap().is_empty());

        let progress = watch(u64::MAX);
        let stored = upload(progress.clone()).unwrap();
        // The first piece at least; others may have been on their way.
        assert!(stored.resumed_skipped_chunks >= 1);
        assert_eq!(progress.seen.lock().unwrap().last(), Some(&(size, size)));

        assert_eq!(
            client.content_hash(stored.node_id.clone()).unwrap(),
            blake3::hash(&contents).to_hex().to_string()
        );

        // The same name again: a new version, or nothing at all for the same contents.
        assert_eq!(upload(watch(u64::MAX)).unwrap().version, 1);
        std::fs::write(&source, b"changed").unwrap();
        let again: Vec<_> = std::thread::scope(|scope| {
            let started: Vec<_> =
                (0..3).map(|_| scope.spawn(|| upload(watch(u64::MAX)).unwrap())).collect();
            started.into_iter().map(|thread| thread.join().unwrap()).collect()
        });
        for result in again {
            assert_eq!((result.node_id, result.version), (stored.node_id.clone(), 2));
        }
        assert_eq!(client.list_nodes().unwrap().len(), 1);
        client.restore_version(stored.node_id.clone(), 1).unwrap();
        let folder = client.create_folder("Work".into(), None).unwrap();
        assert_eq!(client.create_folder("Work".into(), None).unwrap(), folder);
        // Gone, so the name is free again.
        client.delete_node(folder.clone()).unwrap();
        assert_ne!(client.create_folder("Work".into(), None).unwrap(), folder);
        // Photos keep to themselves.
        let photo = || {
            client.upload_photo(
                source.to_string_lossy().into_owned(),
                "big.bin".into(),
                String::new(),
                None,
                Default::default(),
            )
        };
        assert_ne!(photo().unwrap().node_id, stored.node_id);

        let out = dir.join("out");
        let download = |progress: Arc<Watch>| {
            client.download_file_with_progress(
                stored.node_id.clone(),
                out.to_string_lossy().into_owned(),
                Some(progress),
            )
        };
        std::fs::write(&out, b"already here").unwrap();
        assert!(matches!(download(watch(1)), Err(DriveError::Cancelled)));
        assert_eq!(std::fs::read(&out).unwrap(), b"already here");
        assert!(!dir.join("out.tmp").exists());

        download(watch(u64::MAX)).unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), contents);
    })
    .await;
}

/// Waits for the other device when everything but the file's details has been sent.
struct Meet {
    at: Arc<Barrier>,
    once: Once,
}

impl TransferProgress for Meet {
    fn on_progress(&self, done: u64, total: u64) -> bool {
        if done == total {
            self.once.call_once(|| {
                self.at.wait();
            });
        }
        true
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_same_contents_from_two_devices_at_once_are_two_files(pool: PgPool) {
    with_server(pool, |server, dir| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let device = || {
            DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone()).unwrap()
        };
        let (one, two) = (device(), device());
        let folder = one.create_folder("Work".into(), None).unwrap();
        let source = dir.join("source");
        // Two that differ in name, in place, and in nothing.
        let cases = [("a.txt", None, "b.txt", None, 2), ("c.txt", None, "c.txt", Some(folder), 2), ("d.txt", None, "d.txt", None, 1)];
        for (round, (name, into, other_name, other_into, files)) in cases.into_iter().enumerate() {
            let contents = vec![round as u8 + 1; 1024 * 1024 + 5];
            std::fs::write(&source, &contents).unwrap();
            let before = one.list_nodes().unwrap().len();
            let at = Arc::new(Barrier::new(2));
            let send = |client: &DriveClient, name: &str, into: Option<String>| {
                let progress = Meet { at: at.clone(), once: Once::new() };
                let path = source.to_string_lossy().into_owned();
                client
                    .upload_file_with_progress(path, name.into(), String::new(), into, true, Some(Arc::new(progress)))
                    .unwrap()
            };
            let (first, second) = std::thread::scope(|scope| {
                let first = scope.spawn(|| send(&one, name, into));
                let second = send(&two, other_name, other_into.clone());
                (first.join().unwrap(), second)
            });
            let nodes = one.list_nodes().unwrap();
            assert_eq!(nodes.len(), before + files, "{name} and {other_name}");
            for (stored, name, into) in [(first, name, None), (second, other_name, other_into)] {
                let node = nodes.iter().find(|node| node.node_id == stored.node_id).unwrap();
                assert_eq!((node.name.as_str(), &node.parent_id), (name, &into));
                let out = dir.join("out");
                one.download_file(stored.node_id, out.to_string_lossy().into_owned()).unwrap();
                assert!(std::fs::read(out).unwrap() == contents);
            }
        }
    })
    .await;
}
