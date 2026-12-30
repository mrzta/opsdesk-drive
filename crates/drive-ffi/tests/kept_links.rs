//! Links that their owner can copy again and change, through the real client, server and share page. Needs
//! PostgreSQL and Node: `DATABASE_URL=... cargo test -p drive-ffi --test kept_links -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::Path;

use axum::{
    body::{to_bytes, Body},
    extract::Request,
    http::{header::CONTENT_LENGTH, Method, StatusCode},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use common::{with_server, with_server_behind};
use drive_ffi::{
    account::replace_vault_keys, register_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError,
};
use reqwest::blocking::Client;
use serde_json::{json, Value};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";

fn open_page(args: &[&str]) -> Value {
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/run_share_page.mjs");
    let out = std::process::Command::new("node").arg(script).args(args).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn client(server: &str, session: &AuthSessionInfo) -> std::sync::Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone()).unwrap()
}

fn store(client: &DriveClient, dir: &Path, name: &str, contents: &[u8], parent: Option<String>) -> String {
    let source = dir.join("source");
    std::fs::write(&source, contents).unwrap();
    let source = source.to_str().unwrap().into();
    client.upload_file(source, name.into(), "text/plain".into(), parent, false).unwrap().node_id
}

/// The links as the server hands them to their owner.
fn stored(server: &str, token: &str) -> Vec<Value> {
    let listed = Client::new().get(format!("{server}/api/v1/shares")).bearer_auth(token).send().unwrap();
    listed.json().unwrap()
}

fn is_there(url: &str) -> bool {
    let address = url.split_once('#').unwrap().0.replace("/s/", "/api/v1/share/");
    Client::new().get(address).send().unwrap().status() == StatusCode::OK
}

fn hex(contents: &[u8]) -> String {
    contents.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn in_a_day() -> i64 {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap();
    now.as_secs() as i64 + 86_400
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL) and Node"]
async fn the_owner_copies_a_link_again_and_changes_it(pool: PgPool) {
    let rows = pool.clone();
    with_server(pool, move |server, dir: &Path| {
        let session = register_account(server.into(), EMAIL.into(), "a password".into()).unwrap();
        let drive = client(server, &session);
        let file = store(&drive, dir, "plan.txt", b"the plan", None);
        let folder = drive.create_folder("Holiday".into(), None).unwrap();
        store(&drive, dir, "notes.txt", b"the notes", Some(folder.clone()));
        let end = in_a_day();

        let open = drive.share_file(file.clone(), None).unwrap();
        let locked = drive.share_folder_with_password(folder.clone(), Some(end), Some("a link password".into())).unwrap();
        // An empty password is none.
        let empty = drive.share_file_with_password(file.clone(), None, Some(String::new())).unwrap();
        let of = |id: &str| drive.list_shares().unwrap().into_iter().find(|link| link.share_id == id).unwrap();
        for (made, password, expires, node) in
            [(&open, false, None, &file), (&locked, true, Some(end), &folder), (&empty, false, None, &file)]
        {
            let link = of(&made.share_id);
            assert_eq!(link.url.as_deref(), Some(made.url.as_str()));
            assert_eq!((link.has_password, link.expires, &link.node_id), (password, expires, node));
            assert!(link.can_change_end);
        }
        // Another device of the owner has them too.
        let phone = client(server, &sign_in_account(server.into(), EMAIL.into(), "a password".into()).unwrap());
        let there = phone.list_shares().unwrap();
        assert_eq!(there.iter().find(|link| link.share_id == locked.share_id).unwrap().url, Some(locked.url.clone()));

        // The server holds it sealed: neither what is after the "#" nor anything that somebody else opens.
        let kept = stored(server, &session.session_token);
        for made in [&open, &locked] {
            let after = made.url.split_once('#').unwrap().1;
            assert!(!json!(kept).to_string().contains(after));
        }

        // One link's record under another link opens nothing, and nothing else is lost by it.
        let sql = |statement: &'static str, a: &str, b: &str| {
            let (a, b): (uuid::Uuid, uuid::Uuid) = (a.parse().unwrap(), b.parse().unwrap());
            let query = sqlx::query(statement).bind(a).bind(b).execute(&rows);
            tokio::runtime::Handle::current().block_on(query).unwrap();
        };
        let swap = "UPDATE shares SET owner_secret = (SELECT owner_secret FROM shares WHERE id = $2) WHERE id = $1";
        sql(swap, &empty.share_id, &open.share_id);
        assert_eq!(of(&empty.share_id).url, None);
        assert_eq!(of(&open.share_id).url.as_deref(), Some(open.url.as_str()));
        drive.revoke_share(empty.share_id.clone()).unwrap();

        // When it ends.
        let later = end + 86_400;
        assert_eq!(drive.change_share_end(open.share_id.clone(), Some(later)).unwrap(), Some(later));
        assert_eq!(of(&open.share_id).expires, Some(later));
        assert_eq!(drive.change_share_end(locked.share_id.clone(), None).unwrap(), None);
        assert_eq!(of(&locked.share_id).expires, None);
        assert!(drive.change_share_end(open.share_id.clone(), Some(1)).is_err(), "a time that has passed");
        assert_eq!(of(&open.share_id).expires, Some(later));
        let nowhere = uuid::Uuid::new_v4().to_string();
        assert!(matches!(drive.change_share_end(nowhere.clone(), None), Err(DriveError::NotFound { .. })));
        assert!(matches!(drive.change_share_end("x".into(), None), Err(DriveError::InvalidArgument { .. })));
        assert!(matches!(drive.change_share_end(empty.share_id.clone(), None), Err(DriveError::NotFound { .. })));
        assert_eq!(of(&open.share_id).url.as_deref(), Some(open.url.as_str()), "the link itself stays");

        // Another password makes another link, to the same thing and with the same end, and ends the old one.
        let changed = drive.change_share_password(open.share_id.clone(), Some("a new password".into())).unwrap();
        assert!(changed.share_id != open.share_id && changed.url != open.url);
        assert_eq!(changed.expires_at, Some(later));
        assert!(!is_there(&open.url) && is_there(&changed.url));
        let link = of(&changed.share_id);
        assert_eq!((link.url.as_deref(), link.has_password, &link.node_id), (Some(changed.url.as_str()), true, &file));
        assert_eq!(drive.list_shares().unwrap().len(), 2);
        assert!(open_page(&[&changed.url])["contents"].is_null());
        assert!(open_page(&[&changed.url, "a link password"])["contents"].is_null());
        assert_eq!(open_page(&[&changed.url, "a new password"])["contents"], hex(b"the plan"));

        // And none at all, for a folder too.
        let free = drive.change_share_password(locked.share_id.clone(), None).unwrap();
        assert!(!is_there(&locked.url) && !of(&free.share_id).has_password);
        assert_eq!(free.expires_at, None);
        let page = open_page(&[&free.url, "", "notes.txt"]);
        assert_eq!((&page["title"], &page["contents"]), (&json!("Holiday"), &json!(hex(b"the notes"))), "{page}");

        // Not for a link that is gone, and then nothing new is made either.
        for gone in [open.share_id.clone(), nowhere] {
            let refused = drive.change_share_password(gone, Some("x".into()));
            assert!(matches!(refused, Err(DriveError::NotFound { .. })), "{refused:?}");
        }
        assert_eq!(drive.list_shares().unwrap().len(), 2);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn links_follow_the_new_keys_after_a_lost_device(pool: PgPool) {
    with_server(pool, |server, dir: &Path| {
        let session = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let drive = client(server, &session);
        let file = store(&drive, dir, "plan.txt", b"the plan", None);
        let open = drive.share_file(file.clone(), None).unwrap();
        let locked = drive.share_file_with_password(file.clone(), None, Some("a link password".into())).unwrap();
        let sealed = |token: &str, id: &str| {
            let all = stored(server, token);
            all.iter().find(|link| link["id"] == id).unwrap()["owner_secret_b64"].as_str().unwrap().to_string()
        };
        let before = sealed(&session.session_token, &open.share_id);

        let owner = replace_vault_keys(
            server.into(), session.session_token.clone(), EMAIL.into(), "first password".into(), "second password".into(),
        )
        .unwrap();
        let drive = client(server, &owner);
        let links = drive.list_shares().unwrap();
        let of = |id: &str| links.iter().find(|link| link.share_id == id).unwrap();
        assert_eq!(of(&open.share_id).url.as_deref(), Some(open.url.as_str()));
        assert_eq!(of(&locked.share_id).url.as_deref(), Some(locked.url.as_str()));
        assert!(of(&locked.share_id).has_password && is_there(&open.url));
        assert_ne!(sealed(&owner.session_token, &open.share_id), before, "sealed with the new key");

        // What the key of the lost device sealed says nothing any more, also when the server brings it back.
        let put = Client::new()
            .put(format!("{server}/api/v1/shares/{}/secret", open.share_id))
            .bearer_auth(&owner.session_token)
            .json(&json!({ "owner_secret_b64": before }))
            .send()
            .unwrap();
        assert_eq!(put.status(), StatusCode::NO_CONTENT);
        let links = drive.list_shares().unwrap();
        let of = |id: &str| links.iter().find(|link| link.share_id == id).unwrap();
        assert_eq!(of(&open.share_id).url, None);
        assert_eq!(of(&locked.share_id).url.as_deref(), Some(locked.url.as_str()));

        let new = drive.share_file(file, None).unwrap();
        let listed = drive.list_shares().unwrap();
        assert_eq!(listed.iter().find(|link| link.share_id == new.share_id).unwrap().url, Some(new.url));
    })
    .await;
}

/// As release 1.0 answers: it keeps nothing for the owner and cannot change a link.
async fn as_1_0(request: Request, next: Next) -> Response {
    let path = request.uri().path().to_string();
    let list = request.method() == Method::GET && path == "/api/v1/shares";
    if request.method() == Method::PUT && (path.ends_with("/secret") || path.ends_with("/expiry")) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let response = next.run(request).await;
    if !list || !response.status().is_success() {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let mut links: Vec<Value> = serde_json::from_slice(&to_bytes(body, usize::MAX).await.unwrap()).unwrap();
    for link in &mut links {
        let link = link.as_object_mut().unwrap();
        link.remove("can_change");
        assert!(link.remove("owner_secret_b64").is_none());
    }
    parts.headers.remove(CONTENT_LENGTH);
    Response::from_parts(parts, Body::from(serde_json::to_vec(&links).unwrap()))
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn links_work_as_before_with_a_server_from_before(pool: PgPool) {
    with_server_behind(pool, |app| app.layer(middleware::from_fn(as_1_0)), |server, dir: &Path| {
        let session = register_account(server.into(), EMAIL.into(), "a password".into()).unwrap();
        let drive = client(server, &session);
        let file = store(&drive, dir, "plan.txt", b"the plan", None);
        let made = drive.share_file_with_password(file.clone(), None, Some("a link password".into())).unwrap();
        assert!(is_there(&made.url));

        let links = drive.list_shares().unwrap();
        assert_eq!(links.len(), 1);
        let link = &links[0];
        assert_eq!((&link.share_id, &link.node_id, &link.url), (&made.share_id, &file, &None));
        assert!(!link.has_password && !link.can_change_end);
        let refused = drive.change_share_end(made.share_id.clone(), Some(in_a_day()));
        assert!(
            matches!(&refused, Err(DriveError::InvalidArgument { message }) if message.contains("too old")),
            "{refused:?}"
        );

        // Another password is another link, which such a server can make.
        let changed = drive.change_share_password(made.share_id.clone(), None).unwrap();
        assert!(!is_there(&made.url) && is_there(&changed.url));
        drive.revoke_share(changed.share_id).unwrap();
        assert!(drive.list_shares().unwrap().is_empty());
    })
    .await;
}
