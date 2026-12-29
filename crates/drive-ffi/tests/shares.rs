//! Public links through the real client, server and share page. Needs PostgreSQL and Node:
//! `DATABASE_URL=... cargo test -p drive-ffi --test shares -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::Path;

use common::with_server;
use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use drive_core::{
    decode_b64, decrypt_bytes_with_aad, derive_kek, encode_b64, encrypt_bytes_with_aad, CHUNK_SIZE,
};
use drive_ffi::{register_account, DriveClient};
use reqwest::{blocking::Client, StatusCode};
use serde_json::Value;
use sqlx::PgPool;

fn open_page(link: &str) -> Value {
    open_page_with(&[link])
}

fn open_page_with(args: &[&str]) -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/run_share_page.mjs");
    let out = std::process::Command::new("node").arg(script).args(args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn a_link_opens_the_file_until_it_is_revoked_or_the_file_is_deleted(pool: PgPool) {
    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        // More than one chunk, so that their order matters.
        let contents: Vec<u8> = (0..CHUNK_SIZE + 1000).map(|i| (i % 251) as u8).collect();
        let source = dir.join("source");
        std::fs::write(&source, &contents).unwrap();
        let source = source.to_str().unwrap().into();
        let id = client
            .upload_file(source, "photo.jpg".into(), "image/jpeg".into(), None, false)
            .unwrap()
            .node_id;

        let share = client.share_file(id.clone(), None).unwrap();
        let page = open_page(&share.url);
        assert_eq!(page["name"], "photo.jpg", "{page}");
        let hex: String = contents.iter().map(|b| format!("{b:02x}")).collect();
        assert!(page["contents"] == hex.as_str());

        // The server never receives the key, and a wrong one opens nothing.
        let (address, key) = share.url.split_once('#').unwrap();
        let manifest_url = address.replace("/s/", "/api/v1/share/");
        let http = Client::new();
        let manifest = http.get(&manifest_url).send().unwrap().text().unwrap();
        assert!(!manifest.contains(key) && !manifest.contains("photo.jpg"));
        let wrong = format!("{address}#{}", key.chars().rev().collect::<String>());
        assert!(open_page(&wrong)["contents"].is_null());

        let status = || http.get(&manifest_url).send().unwrap().status();
        let active = client.list_shares().unwrap();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].node_id, id);
        client.delete_node(id.clone()).unwrap();
        assert_eq!(status(), StatusCode::NOT_FOUND);
        assert_eq!(client.list_shares().unwrap().len(), 0);
        client.restore_from_trash(id.clone(), false).unwrap();
        assert_eq!(status(), StatusCode::OK);
        client.revoke_share(share.share_id).unwrap();
        assert_eq!(status(), StatusCode::NOT_FOUND);
        assert!(client.share_file(id, Some(1)).is_err()); // already expired
    })
    .await;
}

/// The same link in the format from before the salt was authenticated.
fn as_an_older_app_made_it(server: &str, token: &str, url: &str, password: &str) -> String {
    let (address, wrapped) = url.split_once('#').unwrap();
    let api = |path: &str| format!("{server}/api/v1/{path}");
    let id = address.rsplit('/').next().unwrap();
    let share: Value =
        Client::new().get(api(&format!("share/{id}"))).send().unwrap().json().unwrap();
    let mut payload = decode_b64(share["encrypted_payload_b64"].as_str().unwrap()).unwrap();
    assert_eq!(&payload[..8], b"OSDSPW02");
    let salt = payload[8..24].to_vec();
    let kek = derive_kek(password, &salt).unwrap();
    let aad = [b"opsdesk-share-key-v2".as_slice(), &salt].concat();
    let key = decrypt_bytes_with_aad(&kek, &URL_SAFE_NO_PAD.decode(wrapped).unwrap(), &aad).unwrap();
    let wrapped = encrypt_bytes_with_aad(&kek, &key, b"opsdesk-share-key-v1").unwrap();
    payload[7] = b'1';
    let list: Vec<Value> =
        Client::new().get(api("shares")).bearer_auth(token).send().unwrap().json().unwrap();
    let node = &list.iter().find(|share| share["id"] == id).unwrap()["node_id"];
    let created: Value = Client::new()
        .post(api("shares"))
        .bearer_auth(token)
        .json(&serde_json::json!({ "node_id": node, "encrypted_payload_b64": encode_b64(&payload) }))
        .send()
        .unwrap()
        .json()
        .unwrap();
    let id = created["id"].as_str().unwrap();
    format!("{server}/s/{id}#{}", URL_SAFE_NO_PAD.encode(wrapped))
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn a_folder_link_with_a_password_opens_only_with_it(pool: PgPool) {
    with_server(pool, |server, dir: &Path| {
        let session =
            register_account(server.into(), "owner@example.com".into(), "a password".into()).unwrap();
        let session_token = session.session_token.clone();
        let client =
            DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        let store = |name: &str, contents: &[u8], parent: Option<String>| {
            let source = dir.join("source");
            std::fs::write(&source, contents).unwrap();
            let source = source.to_str().unwrap().into();
            client.upload_file(source, name.into(), "text/plain".into(), parent, false).unwrap().node_id
        };
        let folder = client.create_folder("Holiday".into(), None).unwrap();
        let inner = client.create_folder("Day 1".into(), Some(folder.clone())).unwrap();
        store("plan.txt", b"the plan", Some(folder.clone()));
        store("notes.txt", b"the notes", Some(inner));
        let secret = store("secret.txt", b"not shared", None);

        let share =
            client.share_folder_with_password(folder, None, Some("a link password".into())).unwrap();
        let locked = open_page(&share.url);
        assert_eq!(locked["files"].as_array().unwrap().len(), 0, "{locked}");
        assert!(!locked.to_string().contains("plan.txt") && !locked.to_string().contains("Holiday"));
        let wrong = open_page_with(&[&share.url, "a wrong password"]);
        assert_eq!(wrong["files"].as_array().unwrap().len(), 0, "{wrong}");

        for (name, contents) in [("plan.txt", "the plan"), ("Day 1/notes.txt", "the notes")] {
            let page = open_page_with(&[&share.url, "a link password", name]);
            assert_eq!(page["title"], "Holiday", "{page}");
            assert_eq!(page["files"].as_array().unwrap().len(), 2, "{page}");
            let hex: String = contents.bytes().map(|b| format!("{b:02x}")).collect();
            assert_eq!(page["contents"], hex, "{page}");
        }

        // The server learns neither the names nor that password, and nothing outside is reachable.
        let (address, _) = share.url.split_once('#').unwrap();
        let text = Client::new()
            .get(address.replace("/s/", "/api/v1/share/"))
            .send()
            .unwrap()
            .text()
            .unwrap();
        for hidden in ["a link password", "Holiday", "plan.txt", secret.as_str()] {
            assert!(!text.contains(hidden), "{hidden}");
        }

        let file = client
            .share_file_with_password(secret, None, Some("another password".into()))
            .unwrap();
        assert!(open_page(&file.url)["contents"].is_null());
        let hex: String = b"not shared".iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(open_page_with(&[&file.url, "another password"])["contents"], hex);
        let old = as_an_older_app_made_it(server, &session_token, &file.url, "another password");
        assert!(open_page(&old)["contents"].is_null());
        assert_eq!(open_page_with(&[&old, "another password"])["contents"], hex);
    })
    .await;
}
