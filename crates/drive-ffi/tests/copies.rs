//! A second copy of a file through the real client, server and encryption. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test copies -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::{
    path::Path,
    sync::{
        atomic::{AtomicU64, Ordering::Relaxed},
        Arc,
    },
};

use common::{with_server, TOKEN};
use drive_core::CHUNK_SIZE;
use drive_ffi::{DriveClient, DriveError, TransferProgress};
use sqlx::PgPool;

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_copy_has_the_same_contents_and_a_name_of_its_own(pool: PgPool) {
    with_server(pool, scenario).await;
}

/// Stops once more than `most` bytes are done.
struct StopAfter {
    most: u64,
    seen: AtomicU64,
}

impl TransferProgress for StopAfter {
    fn on_progress(&self, done_bytes: u64, _total_bytes: u64) -> bool {
        self.seen.fetch_max(done_bytes, Relaxed);
        done_bytes <= self.most
    }
}

fn scenario(server: &str, dir: &Path) {
    let client = DriveClient::new(server.into(), Some(TOKEN.into()), "correct horse".into()).unwrap();
    client.init_keystore(false).unwrap();
    // More than one piece.
    let contents: Vec<u8> = (0..CHUNK_SIZE + 4321).map(|i| (i % 251) as u8).collect();
    let source = dir.join("source");
    std::fs::write(&source, &contents).unwrap();
    let folder = client.create_folder("Papers".into(), None).unwrap();
    let path = source.to_str().unwrap().to_string();
    let first = client.upload_file(path, "plan.txt".into(), "text/plain".into(), Some(folder.clone()), false).unwrap();
    client.set_starred(first.node_id.clone(), true).unwrap();

    let names = || -> Vec<String> {
        let mut names: Vec<String> =
            client.list_nodes().unwrap().into_iter().filter(|node| !node.is_dir).map(|node| node.name).collect();
        names.sort();
        names
    };
    let read = |id: &str| {
        let out = dir.join("out");
        client.download_file(id.into(), out.to_str().unwrap().into()).unwrap();
        std::fs::read(out).unwrap()
    };

    let watched = Arc::new(StopAfter { most: u64::MAX, seen: AtomicU64::new(0) });
    let copy = client.copy_file(first.node_id.clone(), Some(watched.clone())).unwrap();
    assert_ne!(copy.node_id, first.node_id);
    assert_eq!((copy.size_bytes, copy.version, copy.replaced), (contents.len() as u64, 1, false));
    assert_eq!(copy.blake3_hash, first.blake3_hash);
    assert_eq!(watched.seen.load(Relaxed), contents.len() as u64);
    assert_eq!(names(), ["plan copy.txt", "plan.txt"]);
    assert!(read(&copy.node_id) == contents);
    // In the same folder, and without the star of the first one.
    let listed = client.list_nodes().unwrap();
    let it = listed.iter().find(|node| node.node_id == copy.node_id).unwrap();
    assert_eq!((it.parent_id.as_ref(), it.starred, it.mime_type.as_str()), (Some(&folder), false, "text/plain"));

    // The next one gets a number, also when it is a copy of the copy.
    client.copy_file(copy.node_id.clone(), None).unwrap();
    assert_eq!(names(), ["plan copy 2.txt", "plan copy.txt", "plan.txt"]);

    // It is a file of its own: the first one can go for good.
    client.delete_node(first.node_id.clone()).unwrap();
    client.delete_forever(first.node_id.clone()).unwrap();
    assert!(read(&copy.node_id) == contents);

    // Stopping halfway leaves no file.
    let stop = Arc::new(StopAfter { most: 0, seen: AtomicU64::new(0) });
    assert!(matches!(client.copy_file(copy.node_id.clone(), Some(stop)), Err(DriveError::Cancelled)));
    assert_eq!(names().len(), 2);

    // Neither a folder nor what is in the trash can be copied.
    assert!(matches!(client.copy_file(folder, None), Err(DriveError::NotFound { .. })));
    assert!(matches!(client.copy_file(first.node_id, None), Err(DriveError::NotFound { .. })));
    client.delete_node(copy.node_id.clone()).unwrap();
    assert!(matches!(client.copy_file(copy.node_id, None), Err(DriveError::NotFound { .. })));
}
