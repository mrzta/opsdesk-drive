//! Trash and version history through the real client, server and encryption. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test trash_and_versions -- --ignored`
#![cfg(not(target_os = "windows"))]

use std::path::{Path, PathBuf};

use drive_core::{
    authenticate_metadata, decode_b64, encode_b64, encrypt_chunk, encrypt_metadata_pq,
    generate_key, node_metadata_aad, unwrap_master_key, EncryptedMasterKey, FileMetadata,
    NodeBinding, NodeKind, PqPublicKey, CHUNK_SIZE,
};
use axum::{
    extract::Request,
    http::{Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use drive_ffi::{DriveClient, DriveError};
use drive_server::{build_router, AppState, BlobStore};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const PASSWORD: &str = "correct horse";

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn trash_and_versions_restore_the_original_contents(pool: PgPool) {
    serve(pool, false, scenario).await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_trash_is_emptied_in_one_go(pool: PgPool) {
    serve(pool, false, emptying).await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn the_trash_is_emptied_on_an_older_server_too(pool: PgPool) {
    serve(pool, true, emptying).await;
}

/// `older` is a server that cannot empty the trash by itself yet.
async fn serve(pool: PgPool, older: bool, scenario: fn(&str, &Path)) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 2 * CHUNK_SIZE as u64);
    blobs.init().await.unwrap();
    let mut app = build_router(AppState {
        pool: pool.into(),
        blobs,
        api_token: TOKEN.to_string(),
    });
    if older {
        app = app.layer(middleware::from_fn(without_emptying));
    }
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path))
        .await
        .unwrap();
}

async fn without_emptying(request: Request, next: Next) -> Response {
    if request.method() == Method::DELETE && request.uri().path() == "/api/v1/trash" {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    next.run(request).await
}

fn emptying(server: &str, dir: &Path) {
    let client = DriveClient::new(server.into(), Some(TOKEN.into()), PASSWORD.into()).unwrap();
    client.init_keystore(false).unwrap();
    let upload = |name: &str, folder: Option<String>| {
        let source = dir.join(name);
        std::fs::write(&source, name).unwrap();
        let path = source.to_str().unwrap().to_string();
        client.upload_file(path, name.into(), "text/plain".into(), folder, false).unwrap().node_id
    };
    let trashed = || -> Vec<String> { client.list_trash().unwrap().into_iter().map(|item| item.node_id).collect() };

    let kept = upload("kept.txt", None);
    let folder = client.create_folder("Old".into(), None).unwrap();
    upload("inside.txt", Some(folder.clone()));
    let alone = upload("alone.txt", None);
    // Where each was: below a folder that is still in the drive, below one that is in the trash too, or alone.
    let paths = || -> Vec<String> {
        let mut paths: Vec<String> = client.list_trash().unwrap().into_iter().map(|item| item.path).collect();
        paths.sort();
        paths
    };
    let deep = client.create_folder("Deep".into(), Some(folder.clone())).unwrap();
    let below = upload("below.txt", Some(deep));
    client.delete_node(below.clone()).unwrap();
    assert_eq!(paths(), ["/Old/Deep/below.txt"]);
    client.rename_node(folder.clone(), "Older".into(), None).unwrap();
    assert_eq!(paths(), ["/Older/Deep/below.txt"], "a folder's new name is seen");
    client.restore_from_trash(below, false).unwrap();
    client.trash_with_contents(folder).unwrap();
    client.delete_node(alone).unwrap();
    assert_eq!(paths(), ["/Older", "/Older/Deep", "/Older/Deep/below.txt", "/Older/inside.txt", "/alone.txt"]);
    assert_eq!(trashed().len(), 5);

    assert_eq!(client.empty_trash().unwrap(), 5);
    assert!(trashed().is_empty());
    let left: Vec<String> = client.list_nodes().unwrap().into_iter().map(|node| node.node_id).collect();
    assert_eq!(left, [kept]);
    assert_eq!(client.empty_trash().unwrap(), 0);

    // A folder in the trash that still holds a file stays, as the file would have no place.
    let holding = client.create_folder("Holding".into(), None).unwrap();
    upload("live.txt", Some(holding.clone()));
    client.delete_node(holding.clone()).unwrap();
    assert_eq!(client.empty_trash().unwrap(), 0);
    assert_eq!(trashed(), [holding]);
}

fn scenario(server: &str, dir: &Path) {
    let client = DriveClient::new(server.into(), Some(TOKEN.into()), PASSWORD.into()).unwrap();
    client.init_keystore(false).unwrap();

    let first: Vec<u8> = (0..CHUNK_SIZE + 1000).map(|i| (i % 251) as u8).collect();
    let second = b"second contents".as_slice();
    let source = dir.join("source");
    std::fs::write(&source, &first).unwrap();
    let id = client
        .upload_file(
            source.to_str().unwrap().into(),
            "draft.txt".into(),
            "text/plain".into(),
            None,
            false,
        )
        .unwrap()
        .node_id;
    commit_version_2(server, id.parse().unwrap(), "final.txt", second);

    let contents = || {
        let out = dir.join("out");
        client.download_file(id.clone(), out.to_str().unwrap().into()).unwrap();
        std::fs::read(out).unwrap()
    };
    let versions = || -> Vec<(u64, String, u64)> {
        let versions = client.list_versions(id.clone()).unwrap();
        versions.into_iter().map(|v| (v.version, v.name, v.size_bytes)).collect()
    };
    let v1 = (1, "draft.txt".to_string(), first.len() as u64);
    let v2 = (2, "final.txt".to_string(), second.len() as u64);
    assert_eq!(contents(), second);
    assert_eq!(versions(), std::slice::from_ref(&v1));

    // Version 1 comes back as version 3, under the current name.
    assert_eq!(client.restore_version(id.clone(), 1).unwrap(), 3);
    assert!(contents() == first);
    let nodes = client.list_nodes().unwrap();
    assert_eq!((nodes[0].name.as_str(), nodes[0].size_bytes), ("final.txt", first.len() as u64));
    assert_eq!(versions(), [v2, v1]);
    // Restoring can be undone, and a restored version can itself be restored.
    assert_eq!(client.restore_version(id.clone(), 2).unwrap(), 4);
    assert_eq!(contents(), second);
    assert_eq!(client.restore_version(id.clone(), 3).unwrap(), 5);
    assert!(contents() == first);
    assert!(matches!(
        client.restore_version(id.clone(), 99),
        Err(DriveError::NotFound { .. })
    ));

    client.delete_node(id.clone()).unwrap();
    assert!(client.list_nodes().unwrap().is_empty());
    let trash = client.list_trash().unwrap();
    assert_eq!((trash.len(), trash[0].path.as_str()), (1, "/final.txt"));
    assert_eq!(trash[0].expires_at - trash[0].deleted_at, 30 * 24 * 60 * 60);
    assert!(client.restore_version(id.clone(), 1).is_err());
    let result = client.restore_from_trash(id.clone(), false).unwrap();
    assert_eq!((result.restored, result.incomplete), (vec![id.clone()], vec![]));
    assert!(contents() == first);
    assert_eq!(versions().len(), 4);

    client.delete_node(id.clone()).unwrap();
    assert_eq!(client.delete_forever(id.clone()).unwrap(), 1);
    assert!(client.list_trash().unwrap().is_empty());
    assert!(matches!(
        client.restore_from_trash(id.clone(), false),
        Err(DriveError::NotFound { .. })
    ));
}

/// Store new contents and a new name for a file, as a client that edits files does.
fn commit_version_2(server: &str, id: Uuid, name: &str, contents: &[u8]) {
    let http = Client::new();
    let url = |path: &str| format!("{server}/api/v1/{path}");
    let keys: Value = http
        .get(url("keystore/default"))
        .bearer_auth(TOKEN)
        .send()
        .unwrap()
        .json()
        .unwrap();
    let field = |name: &str| decode_b64(keys[name].as_str().unwrap()).unwrap();
    let wrapped = EncryptedMasterKey {
        salt: field("salt_b64").try_into().unwrap(),
        wrapped_key: field("wrapped_master_key_b64"),
    };
    let master_key = unwrap_master_key(PASSWORD, &wrapped).unwrap();
    let public = PqPublicKey::from_bytes(&field("pq_public_key_b64")).unwrap();

    let metadata = FileMetadata {
        name: name.to_string(),
        size_bytes: contents.len() as u64,
        mime_type: "text/plain".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3::hash(contents).to_hex().to_string(),
        content_version: None,
        starred: false,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    };
    let (blob, chunk) = (
        Uuid::new_v4(),
        encrypt_chunk(&metadata.file_key, id, 0, 2, contents).unwrap(),
    );
    let size = chunk.len();
    let put = http.put(url(&format!("blobs/{blob}"))).bearer_auth(TOKEN).body(chunk);
    put.send().unwrap().error_for_status().unwrap();

    let binding = NodeBinding {
        node_id: id,
        parent_id: None,
        version: 2,
        kind: NodeKind::File,
    };
    let aad = node_metadata_aad(id, 2, NodeKind::File.as_u8());
    let sealed = encrypt_metadata_pq(&public, &metadata, &aad).unwrap();
    let body = json!({
        "id": id,
        "version": 2,
        "encrypted_meta_b64": encode_b64(&authenticate_metadata(&master_key, &binding, &sealed)),
        "chunks": [{ "chunk_index": 0, "blob_id": blob, "size_bytes": size }],
    });
    let post = http.post(url("nodes")).bearer_auth(TOKEN).json(&body);
    post.send().unwrap().error_for_status().unwrap();
}
