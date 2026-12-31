//! Folder creation and renames through the real FFI client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test folders -- --ignored`
#![cfg(not(target_os = "windows"))]

use std::path::Path;

use drive_ffi::{DriveClient, DriveError};
use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const PASSWORD: &str = "correct horse";

struct TempDir(std::path::PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn folders_can_be_created_renamed_and_moved(pool: PgPool) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-folders-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 1024);
    blobs.init().await.unwrap();
    let app = build_router(AppState {
        pool: pool.into(),
        blobs,
        api_token: TOKEN.to_string(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path))
        .await
        .unwrap();
}

fn scenario(server: &str, dir: &Path) {
    let client = DriveClient::new(server.into(), Some(TOKEN.into()), PASSWORD.into()).unwrap();
    client.init_keystore(false).unwrap();

    assert!(matches!(
        client.create_folder("   ".into(), None),
        Err(DriveError::InvalidArgument { .. })
    ));
    let documents = client.create_folder("Documents".into(), None).unwrap();
    let archive = client.create_folder("Archive".into(), None).unwrap();

    let source = dir.join("note.txt");
    std::fs::write(&source, b"folder rename test").unwrap();
    let file = client
        .upload_file(
            source.to_str().unwrap().into(),
            "note.txt".into(),
            "text/plain".into(),
            Some(documents.clone()),
            false,
        )
        .unwrap()
        .node_id;

    client
        .rename_node(documents.clone(), "Shared".into(), None)
        .unwrap();
    client
        .rename_node(file.clone(), "moved.txt".into(), Some(archive.clone()))
        .unwrap();

    let nodes = client.list_nodes().unwrap();
    let shared = nodes.iter().find(|node| node.node_id == documents).unwrap();
    assert_eq!((shared.name.as_str(), shared.is_dir), ("Shared", true));
    let moved = nodes.iter().find(|node| node.node_id == file).unwrap();
    assert_eq!(
        (moved.name.as_str(), moved.parent_id.as_deref(), moved.is_dir),
        ("moved.txt", Some(archive.as_str()), false)
    );

    // A rename or move keeps the old chunks, and they must still decrypt at the new version.
    let restored = dir.join("moved.txt");
    client
        .download_file(file, restored.to_string_lossy().into_owned())
        .unwrap();
    assert_eq!(std::fs::read(restored).unwrap(), b"folder rename test");
}
