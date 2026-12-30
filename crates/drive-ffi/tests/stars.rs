//! Starring files and folders through the real client, server and encryption. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test stars -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::Path;

use common::{with_server, TOKEN};
use drive_core::{
    authenticate_metadata, decode_b64, encrypt_chunk, encrypt_metadata_pq, encrypt_node_metadata_pq,
    generate_key, node_metadata_aad, unwrap_master_key, DirectoryMetadata, EncryptedMasterKey,
    FileMetadata, NodeBinding, NodeKind, NodeMetadata, PqPublicKey, CHUNK_SIZE,
};
use drive_ffi::{DriveClient, DriveError};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use sqlx::PgPool;
use uuid::Uuid;

const PASSWORD: &str = "correct horse";

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn files_and_folders_can_be_starred_and_listed(pool: PgPool) {
    with_server(pool, |server, dir: &Path| {
        let client =
            DriveClient::new(server.into(), Some(TOKEN.into()), PASSWORD.into()).unwrap();
        client.init_keystore(false).unwrap();
        let (master_key, public) = raw_keys(server);

        let contents: Vec<u8> = (0..CHUNK_SIZE + 200).map(|i| (i % 251) as u8).collect();
        let source = dir.join("source");
        std::fs::write(&source, &contents).unwrap();
        let file_id = client
            .upload_file(
                source.to_str().unwrap().into(),
                "notes.txt".into(),
                "text/plain".into(),
                None,
                false,
            )
            .unwrap()
            .node_id;

        let folder_id = Uuid::new_v4().to_string();
        create_folder(server, &master_key, &public, folder_id.parse().unwrap(), "Photos");

        assert!(client.list_starred().unwrap().is_empty());
        assert!(!client.is_starred(file_id.clone()).unwrap());
        assert!(!client.is_starred(folder_id.clone()).unwrap());

        // Star a file and a folder. The new version still decrypts the old chunks.
        let file_parsed = file_id.parse().unwrap();
        assert_eq!(client.set_starred(file_id.clone(), true).unwrap(), 2);
        assert_eq!(client.set_starred(file_id.clone(), true).unwrap(), 2);
        assert!(client.is_starred(file_id.clone()).unwrap());
        let out = dir.join("out");
        client
            .download_file(file_id.clone(), out.to_str().unwrap().into())
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), contents);

        assert_eq!(client.set_starred(folder_id.clone(), true).unwrap(), 2);
        assert!(client.is_starred(folder_id.clone()).unwrap());

        let starred = client.list_starred().unwrap();
        assert_eq!(starred.len(), 2);
        let file = starred.iter().find(|n| n.node_id == file_id).unwrap();
        assert_eq!(
            (file.name.as_str(), file.path.as_str(), file.is_dir, file.size_bytes),
            ("notes.txt", "/notes.txt", false, contents.len() as u64)
        );
        let folder = starred.iter().find(|n| n.node_id == folder_id).unwrap();
        assert_eq!(
            (folder.name.as_str(), folder.path.as_str(), folder.is_dir, folder.size_bytes),
            ("Photos", "/Photos", true, 0)
        );

        // The server only stores encrypted details; neither names nor the star are readable.
        let nodes: Vec<Value> = Client::new()
            .get(format!("{server}/api/v1/nodes"))
            .bearer_auth(TOKEN)
            .send()
            .unwrap()
            .json()
            .unwrap();
        let stored = nodes
            .iter()
            .find(|n| n["id"] == file_id)
            .expect("file node");
        let sealed = decode_b64(stored["encrypted_meta_b64"].as_str().unwrap()).unwrap();
        let needles: [&[u8]; 2] = [b"notes.txt", b"starred"];
        for needle in needles {
            assert!(!sealed.windows(needle.len()).any(|w| w == needle));
        }

        // A new version from another client, then a star, then restoring older contents keeps
        // the star and downloads the restored contents.
        let newer = b"second contents".to_vec();
        store_file(server, &master_key, &public, file_parsed, 3, "renamed.txt", &newer, false);
        assert_eq!(client.set_starred(file_id.clone(), true).unwrap(), 4);
        assert!(client.is_starred(file_id.clone()).unwrap());
        assert_eq!(client.restore_version(file_id.clone(), 1).unwrap(), 5);
        assert!(client.is_starred(file_id.clone()).unwrap());
        client
            .download_file(file_id.clone(), out.to_str().unwrap().into())
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), contents);

        // Trash items cannot be changed. Restoring brings the star back unchanged.
        client.delete_node(file_id.clone()).unwrap();
        assert!(matches!(
            client.set_starred(file_id.clone(), false),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            client.rename_node(file_id.clone(), "other.txt".into(), None),
            Err(DriveError::InvalidArgument { .. })
        ));
        client.restore_from_trash(file_id.clone(), false).unwrap();
        assert!(client.is_starred(file_id.clone()).unwrap());

        // Removing stars hides the items from the Starred list.
        assert_eq!(client.set_starred(folder_id.clone(), false).unwrap(), 3);
        assert!(!client.is_starred(folder_id.clone()).unwrap());
        let starred = client.list_starred().unwrap();
        assert_eq!(starred.len(), 1);
        assert_eq!(starred[0].node_id, file_id);
        assert_eq!(client.set_starred(file_id.clone(), false).unwrap(), 6);
        assert!(client.list_starred().unwrap().is_empty());

    })
    .await;
}

fn raw_keys(server: &str) -> (drive_core::SecretKey, PqPublicKey) {
    let keys: Value = Client::new()
        .get(format!("{server}/api/v1/keystore/default"))
        .bearer_auth(TOKEN)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap()
        .json()
        .unwrap();
    let salt = decode_b64(keys["salt_b64"].as_str().unwrap())
        .unwrap()
        .try_into()
        .unwrap();
    let wrapped = EncryptedMasterKey {
        salt,
        wrapped_key: decode_b64(keys["wrapped_master_key_b64"].as_str().unwrap()).unwrap(),
    };
    let master_key = unwrap_master_key(PASSWORD, &wrapped).unwrap();
    let public = PqPublicKey::from_bytes(
        &decode_b64(keys["pq_public_key_b64"].as_str().unwrap()).unwrap(),
    )
    .unwrap();
    (master_key, public)
}

fn create_folder(
    server: &str,
    master_key: &drive_core::SecretKey,
    public: &PqPublicKey,
    id: Uuid,
    name: &str,
) {
    let meta = NodeMetadata::Directory(DirectoryMetadata {
        name: name.to_string(),
        created_at: 1,
        updated_at: 1,
        starred: false,
    });
    let sealed = encrypt_node_metadata_pq(public, id, 1, &meta).unwrap();
    let binding = NodeBinding {
        node_id: id,
        parent_id: None,
        version: 1,
        kind: NodeKind::Directory,
    };
    let body = json!({
        "id": id,
        "is_dir": true,
        "version": 1,
        "encrypted_meta_b64": drive_core::encode_b64(&authenticate_metadata(
            master_key, &binding, &sealed,
        )),
        "chunks": [],
    });
    Client::new()
        .post(format!("{server}/api/v1/nodes"))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
fn store_file(
    server: &str,
    master_key: &drive_core::SecretKey,
    public: &PqPublicKey,
    id: Uuid,
    version: u64,
    name: &str,
    contents: &[u8],
    starred: bool,
) {
    let metadata = FileMetadata {
        name: name.to_string(),
        size_bytes: contents.len() as u64,
        mime_type: "text/plain".to_string(),
        file_key: generate_key(),
        blake3_hash: blake3::hash(contents).to_hex().to_string(),
        content_version: None,
        starred,
        taken_at: None,
        albums: Vec::new(),
        dated_by_owner: false,
        earlier: Vec::new(),
        piece_hashes: Default::default(),
        other: Default::default(),
    };
    let blob = Uuid::new_v4();
    let chunk = encrypt_chunk(&metadata.file_key, id, 0, version, contents).unwrap();
    let size = chunk.len();
    Client::new()
        .put(format!("{server}/api/v1/blobs/{blob}"))
        .bearer_auth(TOKEN)
        .body(chunk)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();

    let binding = NodeBinding {
        node_id: id,
        parent_id: None,
        version,
        kind: NodeKind::File,
    };
    let aad = node_metadata_aad(id, version, NodeKind::File.as_u8());
    let sealed = encrypt_metadata_pq(public, &metadata, &aad).unwrap();
    let body = json!({
        "id": id,
        "version": version,
        "encrypted_meta_b64": drive_core::encode_b64(&authenticate_metadata(
            master_key, &binding, &sealed,
        )),
        "chunks": [{ "chunk_index": 0, "blob_id": blob, "size_bytes": size }],
    });
    Client::new()
        .post(format!("{server}/api/v1/nodes"))
        .bearer_auth(TOKEN)
        .json(&body)
        .send()
        .unwrap()
        .error_for_status()
        .unwrap();
}
