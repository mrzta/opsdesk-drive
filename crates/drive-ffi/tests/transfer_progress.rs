//! Progress and cancellation through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test transfer_progress -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::sync::{Arc, Mutex};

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
        assert_eq!(stored.resumed_skipped_chunks, 1);
        assert_eq!(progress.seen.lock().unwrap().last(), Some(&(size, size)));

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
