//! Waiting on a real server for changes. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-sync --test live -- --ignored`
#![cfg(not(windows))]

use axum::{
    extract::Request,
    http::StatusCode,
    middleware::{self, Next},
    response::IntoResponse,
    Router,
};
use drive_ffi::DriveClient;
use drive_server::{build_router, AppState, BlobStore};
use drive_sync::vault::{ChangedDuringUpload, Node, Unfinished, Vault};
use sqlx::PgPool;
use uuid::Uuid;

const PIECE: usize = 1024 * 1024;

/// Serve `router` on a real port, then run `test` with a vault on it.
async fn with_vault(router: Router, test: impl FnOnce(Vault) + Send + 'static) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await });
    tokio::task::spawn_blocking(move || {
        let app = DriveClient::new(url.clone(), Some("token".into()), "pw".into()).unwrap();
        app.init_keystore(false).unwrap();
        test(Vault::unlock(&url, "token", "pw").unwrap());
    })
    .await
    .unwrap();
}

fn router(pool: PgPool, data: &tempfile::TempDir) -> Router {
    build_router(AppState {
        pool: pool.into(),
        blobs: BlobStore::new(data.path(), 4 << 20),
        api_token: "token".to_string(),
    })
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_vault_hears_of_changes(pool: PgPool) {
    let data = tempfile::tempdir().unwrap();
    with_vault(router(pool, &data), |vault| {
        assert_eq!(vault.wait_for_change(-1).unwrap(), Some(0));
        vault.put_folder(Uuid::new_v4(), None, "Photos").unwrap();
        assert_eq!(vault.wait_for_change(0).unwrap(), Some(1));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_older_server_is_recognised(pool: PgPool) {
    let data = tempfile::tempdir().unwrap();
    // Answers as a server without the route would.
    let older = router(pool, &data).layer(middleware::from_fn(
        |req: Request, next: Next| async move {
            if req.uri().path() == "/api/v1/sync/wait" {
                StatusCode::NOT_FOUND.into_response()
            } else {
                next.run(req).await
            }
        },
    ));
    with_vault(older, |vault| {
        assert_eq!(vault.wait_for_change(-1).unwrap(), None);
        assert_eq!(vault.latest_change().unwrap(), 0);
    })
    .await;
}

/// How many pieces of files the server has.
fn stored(data: &std::path::Path) -> usize {
    std::fs::read_dir(data.join("blobs"))
        .unwrap()
        .map(|folder| folder.unwrap().path())
        .filter(|folder| !folder.ends_with("tmp"))
        .map(|folder| std::fs::read_dir(folder).unwrap().count())
        .sum()
}

fn contents_of(vault: &Vault, node: &Node) -> Vec<u8> {
    let mut contents = Vec::new();
    vault
        .read(node, 0..u64::MAX, |_, part| {
            contents.extend_from_slice(part);
            Ok(())
        })
        .unwrap();
    contents
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn only_changed_pieces_are_sent_again(pool: PgPool) {
    let data = tempfile::tempdir().unwrap();
    let blobs = data.path().to_path_buf();
    let router = router(pool, &data);
    BlobStore::new(data.path(), 4 << 20).init().await.unwrap();
    with_vault(router, move |vault| {
        let state = tempfile::tempdir().unwrap();
        let vault = vault.with_data_dir(state.path());
        let id = Uuid::new_v4();
        let mut contents: Vec<u8> = (0..5 * PIECE + 100).map(|i| (i / 7 % 251) as u8).collect();
        let put = |version: u64, contents: &[u8]| {
            let before = stored(&blobs);
            let node = vault.put_file(id, None, version, "disk.img", contents, || true).unwrap();
            assert_eq!(contents_of(&vault, &node), contents);
            // What the server hands out later is the same, not only what the commit returned.
            assert_eq!(contents_of(&vault, &vault.node(id).unwrap()), contents);
            (node, stored(&blobs) - before)
        };

        let (first, sent) = put(1, &contents);
        let first_contents = contents.clone();
        assert_eq!(sent, 6);
        contents[2 * PIECE + 9] ^= 1;
        assert_eq!(put(2, &contents).1, 1);
        contents[2 * PIECE + 9] ^= 2;
        contents[4 * PIECE] ^= 1;
        assert_eq!(put(3, &contents).1, 2);
        // Longer: the last piece grows, and one more comes after it.
        contents.extend(vec![7; PIECE]);
        assert_eq!(put(4, &contents).1, 2);
        // Shorter, with nothing new in it at all.
        contents.truncate(3 * PIECE);
        let (short, sent) = put(5, &contents);
        assert_eq!(sent, 0);

        // Renaming keeps every piece, and does not get in the way of the next change.
        let renamed = vault.relocate(&short, None, "renamed.img").unwrap();
        assert_eq!(contents_of(&vault, &renamed), contents);
        contents[0] ^= 1;
        assert_eq!(put(7, &contents).1, 1);

        // Going back to the first contents, which consist of one key again, and on from there.
        let back = vault.bring_back(&first, &vault.node(id).unwrap()).unwrap();
        assert_eq!(contents_of(&vault, &back), first_contents);
        let mut contents = first_contents;
        contents[PIECE] ^= 1;
        // This device noted the pieces of version 7 last, so it sends everything once.
        assert_eq!(put(9, &contents).1, 6);
        contents[PIECE] ^= 2;
        assert_eq!(put(10, &contents).1, 1);

        // Another client reads it too, and so does the page behind a link.
        let before = stored(&blobs);
        let link = vault.share(&vault.node(id).unwrap()).unwrap();
        // With a single key, as the link would hand out those of the earlier contents too.
        assert_eq!((stored(&blobs) - before, vault.node(id).unwrap().version), (6, 11));
        let url = link.split_once("/s/").unwrap().0.to_string();
        let app = DriveClient::new(url, Some("token".into()), "pw".into()).unwrap();
        // The app can show the link again.
        assert_eq!(app.list_shares().unwrap()[0].url.as_deref(), Some(link.as_str()));
        let out = state.path().join("out");
        app.download_file(id.to_string(), out.to_str().unwrap().into()).unwrap();
        assert!(std::fs::read(&out).unwrap() == contents);
        let script =
            concat!(env!("CARGO_MANIFEST_DIR"), "/../drive-ffi/tests/run_share_page.mjs");
        let page = std::process::Command::new("node").arg(script).arg(link).output().unwrap();
        assert!(page.status.success(), "{}", String::from_utf8_lossy(&page.stderr));
        let page: serde_json::Value = serde_json::from_slice(&page.stdout).unwrap();
        let hex: String = contents.iter().map(|b| format!("{b:02x}")).collect();
        assert!(page["contents"] == hex.as_str());

        // Without its notes, a device sends the whole file.
        std::fs::read_dir(state.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.file_name().unwrap().to_string_lossy().starts_with("pieces-"))
            .for_each(|path| std::fs::remove_file(path).unwrap());
        contents[PIECE] ^= 4;
        assert_eq!(put(12, &contents).1, 6);

        // The backup of folders stops and goes on, also between pieces that are kept.
        contents[0] ^= 1;
        contents[3 * PIECE] ^= 1;
        let before = stored(&blobs);
        let mut saved = Vec::new();
        let stopped = vault.finish_file(
            Unfinished::new(id, 13), None, "disk.img", Default::default(), &contents[..], || false,
            |upload| saved.push(serde_json::to_vec(upload).unwrap()),
        );
        assert!(stopped.err().unwrap().is::<ChangedDuringUpload>());
        let upload: Unfinished = serde_json::from_slice(&saved[0]).unwrap();
        let node = vault
            .finish_file(upload, None, "disk.img", Default::default(), &contents[..], || true, |_| ())
            .unwrap();
        assert_eq!(stored(&blobs) - before, 2);
        assert_eq!(contents_of(&vault, &node), contents);
    })
    .await;
}
