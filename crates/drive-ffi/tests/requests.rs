//! File requests through the real client, server and browser page. Needs PostgreSQL and Node:
//! `DATABASE_URL=... cargo test -p drive-ffi --test requests -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::{Path, PathBuf};

use common::with_server;
use drive_core::{decode_b64, CHUNK_SIZE};
use drive_ffi::{register_account, DriveClient, DriveError};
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

fn files_in(dir: &Path) -> Vec<PathBuf> {
    let entries = std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap().path());
    entries.flat_map(|path| if path.is_dir() { files_in(&path) } else { vec![path] }).collect()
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
        assert_eq!(fingerprint.len(), 64);
        assert!(address.ends_with(&format!("/r/{}", request.request_id)));
        assert_eq!(client.file_request_link(request.request_id.clone()).unwrap(), request.url);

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
            wrong["status"].as_str().unwrap_or("").contains("does not fit this drive"),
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
        assert_eq!(refused["title"], "This link does not work", "{refused}");
        let left = client.list_file_requests().unwrap();
        assert!(left.len() == 1 && left[0].ended && left[0].uploads_pending == 1);

        let received = client
            .fetch_file_request_uploads(request.request_id.clone())
            .unwrap()
            .files;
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
            .files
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

        let fetch = || client.fetch_file_request_uploads(request.request_id.clone()).map(|done| done.files);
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

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn a_link_from_before_requests_were_post_quantum_still_works(pool: PgPool) {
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
        let request = client.create_file_request(FOLDER_ID.into(), 1000, 2, None).unwrap();
        let address = request.url.split_once('#').unwrap().0;
        let manifest: Value = Client::new()
            .get(address.replace("/r/", "/api/v1/request/"))
            .send()
            .unwrap()
            .json()
            .unwrap();
        let x25519 = decode_b64(manifest["x25519_public_key_b64"].as_str().unwrap()).unwrap();
        let fingerprint: String = x25519[..16].iter().map(|byte| format!("{byte:02x}")).collect();

        let source = dir.join("source.txt");
        std::fs::write(&source, b"through an old link").unwrap();
        let old_link = format!("{address}#{fingerprint}");
        let page = run_page(&old_link, Some(source.as_path()), "old.txt", "text/plain");
        assert!(page["failure"].is_null(), "{page}");
        assert_eq!(page["error"], "", "{page}");

        let received = client.fetch_file_request_uploads(request.request_id).unwrap().files;
        assert_eq!(received.len(), 1);
        assert_eq!(received[0].name, "old.txt");
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn a_server_that_swaps_either_half_of_the_key_is_caught(pool: PgPool) {
    sqlx::query("INSERT INTO nodes (id, is_dir, encrypted_meta) VALUES ($1, TRUE, $2)")
        .bind(Uuid::parse_str(FOLDER_ID).unwrap())
        .bind(b"folder".to_vec())
        .execute(&pool)
        .await
        .unwrap();
    // Making a second request changes the ML-KEM-1024 half of the key that senders are offered.
    // Making a third puts that back and changes the X25519 half.
    for sql in [
        "CREATE FUNCTION swap_key() RETURNS trigger LANGUAGE plpgsql AS $$ BEGIN \
         IF NEW.max_files > 1 THEN UPDATE key_store SET pq_public_key = \
         set_byte(pq_public_key, 0, get_byte(pq_public_key, 0) # 1); END IF; \
         IF NEW.max_files > 2 THEN UPDATE key_store SET pq_public_key = \
         set_byte(pq_public_key, 1599, get_byte(pq_public_key, 1599) # 1); END IF; \
         RETURN NULL; END $$",
        "CREATE TRIGGER swap_key AFTER INSERT ON file_requests \
         FOR EACH ROW EXECUTE FUNCTION swap_key()",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        let create = |max_files| client.create_file_request(FOLDER_ID.into(), 1000, max_files, None);
        let request = create(1).unwrap();
        let source = dir.join("source.txt");
        std::fs::write(&source, b"private").unwrap();

        for max_files in [2, 3] {
            assert!(matches!(create(max_files), Err(DriveError::Integrity { .. })));
            assert!(matches!(
                client.file_request_link(request.request_id.clone()),
                Err(DriveError::Integrity { .. })
            ));
            let page = run_page(&request.url, Some(source.as_path()), "a.txt", "text/plain");
            assert!(page["status"].as_str().unwrap().contains("does not fit this drive"), "{page}");
            // Nothing was sent, and the requests without a link are gone.
            let requests = client.list_file_requests().unwrap();
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].uploads_received, 0);
        }
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn damaged_files_do_not_keep_the_good_ones_from_arriving(pool: PgPool) {
    sqlx::query("INSERT INTO nodes (id, is_dir, encrypted_meta) VALUES ($1, TRUE, $2)")
        .bind(Uuid::parse_str(FOLDER_ID).unwrap())
        .bind(b"folder".to_vec())
        .execute(&pool)
        .await
        .unwrap();
    // The first file sent gets details that do not open, and the second a piece of the wrong size.
    for sql in [
        "CREATE SEQUENCE sent",
        "CREATE FUNCTION damage() RETURNS trigger LANGUAGE plpgsql AS $$ DECLARE n bigint; BEGIN \
         n := nextval('sent'); \
         IF n = 1 THEN UPDATE file_request_uploads SET encrypted_meta = 'junk' WHERE id = NEW.upload_id; END IF; \
         IF n = 2 THEN UPDATE file_request_upload_chunks SET size_bytes = size_bytes + 1 \
         WHERE upload_id = NEW.upload_id; END IF; RETURN NULL; END $$",
        "CREATE TRIGGER damage AFTER INSERT ON file_request_upload_chunks \
         FOR EACH ROW EXECUTE FUNCTION damage()",
    ] {
        sqlx::query(sql).execute(&pool).await.unwrap();
    }

    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        let request = client.create_file_request(FOLDER_ID.into(), 1000, 5, None).unwrap();
        let source = dir.join("source.txt");
        std::fs::write(&source, b"some text").unwrap();
        let mut pieces = Vec::new();
        for name in ["one.txt", "two.txt", "three.txt", "four.txt"] {
            let page = run_page(&request.url, Some(source.as_path()), name, "text/plain");
            assert_eq!(page["error"], "", "{page}");
            let new = files_in(&dir.join("data/blobs")).into_iter().find(|path| !pieces.contains(path));
            pieces.push(new.unwrap());
        }

        let fetch = || client.fetch_file_request_uploads(request.request_id.clone()).unwrap();
        // The server's disk lost the third one.
        std::fs::remove_file(&pieces[2]).unwrap();
        let first = fetch();
        let names: Vec<&str> = first.files.iter().map(|file| file.name.as_str()).collect();
        assert_eq!(names, ["four.txt"]);
        assert_eq!(first.unreadable.len(), 3);

        // Only the damaged ones are left, which is told rather than hidden.
        let left = fetch();
        assert!(left.files.is_empty());
        assert_eq!(left.unreadable, first.unreadable);
        client.disable_file_request(request.request_id.clone()).unwrap();
        assert_eq!(client.list_file_requests().unwrap()[0].uploads_pending, 3);

        // Until they are removed, and with them the request that has ended.
        let (one, others) = left.unreadable.split_first().unwrap();
        let remove = |ids: &[String]| client.remove_unreadable_uploads(request.request_id.clone(), ids.to_vec());
        remove(std::slice::from_ref(one)).unwrap();
        assert_eq!(fetch().unreadable, others);
        remove(others).unwrap();
        // Said twice, as after a lost answer.
        remove(others).unwrap();
        assert!(fetch().unreadable.is_empty() && client.list_file_requests().unwrap().is_empty());
    })
    .await;
}
