//! File requests through the real client, server and browser page. Needs PostgreSQL and Node:
//! `DATABASE_URL=... cargo test -p drive-ffi --test requests -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::{Path, PathBuf};

use common::with_server;
use drive_core::CHUNK_SIZE;
use drive_ffi::{register_account, DriveClient};
use reqwest::{blocking::Client, StatusCode};
use serde_json::Value;
use sqlx::PgPool;
use uuid::Uuid;

const FOLDER_ID: &str = "11111111-1111-4111-8111-111111111111";

fn run_page(link: &str, file: Option<&Path>, name: &str, mime: &str) -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/run_request_page.mjs");
    let mut command = std::process::Command::new("node");
    command.arg(script).arg(link);
    if let Some(file) = file {
        command.arg(file).arg(name).arg(mime);
    }
    let out = command.output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn an_upload_link_encrypts_then_the_app_files_it(pool: PgPool) {
    sqlx::query("INSERT INTO nodes (id, is_dir, encrypted_meta) VALUES ($1, TRUE, $2)")
        .bind(Uuid::parse_str(FOLDER_ID).unwrap())
        .bind(b"folder".to_vec())
        .execute(&pool)
        .await
        .unwrap();

    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();

        let request = client
            .create_file_request(FOLDER_ID.into(), CHUNK_SIZE as u64 * 2, 2, None)
            .unwrap();
        let (address, fingerprint) = request.url.split_once('#').unwrap();
        assert_eq!(fingerprint.len(), 32);
        assert!(address.ends_with(&format!("/r/{}", request.request_id)));

        // The server gets neither the fingerprint nor a name.
        let manifest_url = address.replace("/r/", "/api/v1/request/");
        let http = Client::new();
        let manifest_text = http.get(&manifest_url).send().unwrap().text().unwrap();
        let manifest: Value = serde_json::from_str(&manifest_text).unwrap();
        assert!(!manifest_text.contains(fingerprint));
        assert!(!manifest_text.contains("secret.bin"));
        assert_eq!(manifest["remaining_files"], 2);
        assert_eq!(manifest["max_files"], 2);

        // A link with a different fingerprint refuses to encrypt or upload.
        let wrong_link = format!("{address}#{}", "0".repeat(32));
        let wrong = run_page(&wrong_link, None, "", "");
        assert!(
            wrong["error"].as_str().unwrap_or("").contains("fingerprint"),
            "{wrong}"
        );
        assert_eq!(client.list_file_requests().unwrap()[0].uploads_pending, 0);

        // More than one MiB, so chunk order and AAD matter.
        let contents: Vec<u8> = (0..CHUNK_SIZE + 1234).map(|i| (i % 251) as u8).collect();
        let source = dir.join("source.bin");
        std::fs::write(&source, &contents).unwrap();
        let page = run_page(
            &request.url,
            Some(source.as_path()),
            "secret.bin",
            "application/octet-stream",
        );
        assert!(page["failure"].is_null(), "{page}");
        assert_eq!(page["error"], "", "{page}");
        assert_eq!(
            client.list_file_requests().unwrap()[0].uploads_pending,
            1
        );

        // Turning the link off does not lose a file that was already sent.
        client.disable_file_request(request.request_id.clone()).unwrap();
        assert_eq!(http.get(&manifest_url).send().unwrap().status(), StatusCode::NOT_FOUND);
        let refused = run_page(
            &request.url,
            Some(source.as_path()),
            "late.bin",
            "text/plain",
        );
        assert!(!refused["error"].as_str().unwrap_or("").is_empty(), "{refused}");
        assert_eq!(
            client.list_file_requests().unwrap().len(),
            0
        );

        let received = client
            .fetch_file_request_uploads(request.request_id.clone())
            .unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].name, "secret.bin");
        assert_eq!(received[0].size_bytes, contents.len() as u64);
        assert_eq!(received[0].folder_id, FOLDER_ID);

        let nodes = client.list_nodes().unwrap();
        let filed = nodes
            .iter()
            .find(|node| node.name.as_str() == "secret.bin")
            .expect("filed node");
        assert_eq!(filed.node_id, received[0].node_id);
        assert_eq!(filed.parent_id.as_deref(), Some(FOLDER_ID));
        assert_eq!(filed.size_bytes, contents.len() as u64);

        let restored: PathBuf = dir.join("restored.bin");
        client
            .download_file(filed.node_id.clone(), restored.to_string_lossy().into_owned())
            .unwrap();
        assert_eq!(std::fs::read(restored).unwrap(), contents);

        // Already acknowledged, so a second call fetches nothing.
        assert!(client
            .fetch_file_request_uploads(request.request_id.clone())
            .unwrap()
            .is_empty());
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn a_file_whose_acknowledgement_failed_is_not_stored_twice(pool: PgPool) {
    sqlx::query("INSERT INTO nodes (id, is_dir, encrypted_meta) VALUES ($1, TRUE, $2)")
        .bind(Uuid::parse_str(FOLDER_ID).unwrap())
        .bind(b"folder".to_vec())
        .execute(&pool)
        .await
        .unwrap();
    // The first two acknowledgements fail. A sequence keeps counting when a transaction fails.
    for sql in [
        "CREATE SEQUENCE tries",
        "CREATE FUNCTION fail_twice() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF nextval('tries') <= 2 THEN RAISE EXCEPTION 'broken'; END IF; RETURN NULL; END $$",
        "CREATE TRIGGER fail_twice AFTER DELETE ON file_request_upload_chunks \
         FOR EACH STATEMENT EXECUTE FUNCTION fail_twice()",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        let request = client
            .create_file_request(FOLDER_ID.into(), CHUNK_SIZE as u64, 2, None)
            .unwrap();
        let source = dir.join("source.txt");
        std::fs::write(&source, b"sent once").unwrap();
        let page = run_page(&request.url, Some(source.as_path()), "sent.txt", "text/plain");
        assert_eq!(page["error"], "", "{page}");

        let fetch = || client.fetch_file_request_uploads(request.request_id.clone());
        let files = || {
            let mut nodes = client.list_nodes().unwrap();
            nodes.retain(|node| node.node_id != FOLDER_ID);
            nodes
        };
        assert!(fetch().is_err());
        let stored = files();
        assert_eq!(stored.len(), 1);

        // Renamed meanwhile, which the next try must not undo.
        let id = stored[0].node_id.clone();
        client.rename_node(id.clone(), "mine.txt".into(), Some(FOLDER_ID.into())).unwrap();
        assert!(fetch().is_err());
        assert_eq!(files().len(), 1);

        // Nor may a file deleted meanwhile come back.
        client.delete_node(id.clone()).unwrap();
        let received = fetch().unwrap();
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].node_id, id);
        assert!(files().is_empty());
        assert_eq!(client.list_trash().unwrap().len(), 1);
        assert!(fetch().unwrap().is_empty());
    })
    .await;
}
