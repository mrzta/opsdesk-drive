//! Public links through the real client, server and share page. Needs PostgreSQL and Node:
//! `DATABASE_URL=... cargo test -p drive-ffi --test shares -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::Path;

use common::with_server;
use drive_core::CHUNK_SIZE;
use drive_ffi::{register_account, DriveClient};
use reqwest::{blocking::Client, StatusCode};
use serde_json::Value;
use sqlx::PgPool;

fn open_page(link: &str) -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/run_share_page.mjs");
    let out = std::process::Command::new("node").args([script, link]).output().unwrap();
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
