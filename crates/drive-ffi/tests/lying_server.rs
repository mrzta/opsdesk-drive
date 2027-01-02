//! What the client does when the server answers with something else than it was asked for. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test lying_server -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::{path::Path, sync::{Arc, Mutex}};

use axum::{extract::Request, middleware, middleware::Next};
use common::with_server_behind;
use drive_ffi::{check_starting_password, register_account, set_up_account, DriveClient, DriveError};
use sqlx::PgPool;

fn store(drive: &DriveClient, dir: &Path, name: &str, contents: &[u8]) -> String {
    let path = dir.join("source");
    std::fs::write(&path, contents).unwrap();
    drive.upload_file(path.to_str().unwrap().into(), name.into(), "text/plain".into(), None, false).unwrap().node_id
}

/// Which path is answered as if it were another one.
type Swap = Arc<Mutex<Option<(String, String)>>>;

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn another_item_or_an_older_version_is_refused(pool: PgPool) {
    let swap = Swap::default();
    let on_server = swap.clone();
    let front = move |app: axum::Router| {
        // Outside of the routes, so that they see the other path.
        axum::Router::new().fallback_service(app).layer(middleware::from_fn(move |mut request: Request, next: Next| {
            let swap = on_server.lock().unwrap().clone();
            if let Some((from, to)) = swap
                && request.uri().path() == format!("/api/v1/nodes/{from}")
            {
                *request.uri_mut() = format!("/api/v1/nodes/{to}").parse().unwrap();
            }
            next.run(request)
        }))
    };
    with_server_behind(pool, front, move |server, dir: &Path| {
        let session = register_account(server.into(), "owner@example.com".into(), "four quite random words".into()).unwrap();
        let drive = DriveClient::from_session(server.into(), session.session_token, session.kek_b64).unwrap();
        drive.remember_history_in(dir.join("history").to_str().unwrap().into()).unwrap();
        let recipe = store(&drive, dir, "recipe.txt", b"flour");
        let secret = store(&drive, dir, "secret.txt", b"nobody may see this");
        drive.list_nodes().unwrap();
        let to = dir.join("saved").to_str().unwrap().to_string();

        *swap.lock().unwrap() = Some((recipe.clone(), secret));
        let other = |result: Result<(), DriveError>, what: &str| {
            assert!(matches!(result, Err(DriveError::Integrity { .. })), "{what}: {result:?}");
        };
        other(drive.share_file(recipe.clone(), None).map(drop), "a link");
        other(drive.download_file(recipe.clone(), to.clone()), "a download");
        other(drive.preview_file(recipe.clone()).map(drop), "a preview");
        other(drive.clone().open_file(recipe.clone()).map(drop), "reading");
        other(drive.content_hash(recipe.clone()).map(drop), "a hash");
        other(drive.is_starred(recipe.clone()).map(drop), "a look at the star");
        other(drive.set_starred(recipe.clone(), true).map(drop), "a star");
        other(drive.rename_node(recipe.clone(), "cake.txt".into(), None).map(drop), "a name");
        assert!(!Path::new(&to).exists());
        *swap.lock().unwrap() = None;
        assert!(drive.list_shares().unwrap().is_empty());

        // The file as it was before, which is genuine, but not what this device has seen since.
        assert_eq!(store(&drive, dir, "recipe.txt", b"flour and eggs"), recipe);
        drive.list_nodes().unwrap();
        *swap.lock().unwrap() = Some((recipe.clone(), format!("{recipe}/versions/1")));
        let older = |result: Result<(), DriveError>, what: &str| {
            assert!(matches!(result, Err(DriveError::OlderCopy)), "{what}: {result:?}");
        };
        older(drive.download_file(recipe.clone(), to.clone()), "a download");
        older(drive.preview_file(recipe.clone()).map(drop), "a preview");
        older(drive.clone().open_file(recipe.clone()).map(drop), "reading");
        *swap.lock().unwrap() = None;
        drive.download_file(recipe, to.clone()).unwrap();
        assert_eq!(std::fs::read(&to).unwrap(), b"flour and eggs");

        // Nobody's own password goes to a server that says it is new.
        let asked = check_starting_password(server.into(), "four quite random words".into());
        assert!(matches!(asked, Err(DriveError::InvalidArgument { .. })), "{asked:?}");
        let own = set_up_account(
            server.into(), "other@example.com".into(), "AAAA-AAAA-AAAA-AAAA".into(), "K7QF 92MD WX4T HB3N".into(),
        ).map(drop);
        assert!(matches!(own, Err(DriveError::InvalidArgument { .. })), "{own:?}");
    })
    .await;
}
