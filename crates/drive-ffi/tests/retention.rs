//! Retention settings through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test retention -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use common::with_server;
use drive_ffi::{register_account, sign_in_account, DriveClient, DriveError};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "first password";

fn client(server: &str, session: &drive_ffi::AuthSessionInfo) -> std::sync::Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone())
        .unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn retention_settings_round_trip_and_change_expiry(pool: PgPool) {
    with_server(pool, |server, dir| {
        let first = register_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let laptop = client(server, &first);

        let initial = laptop.get_retention().unwrap();
        assert_eq!((initial.versions_days, initial.trash_days), (Some(30), Some(30)));

        let source = dir.join("source");
        std::fs::write(&source, b"kept in the trash").unwrap();
        let id = laptop
            .upload_file(
                source.to_str().unwrap().into(),
                "note.txt".into(),
                "text/plain".into(),
                None,
                false,
            )
            .unwrap()
            .node_id;
        laptop.delete_node(id.clone()).unwrap();
        let trash = laptop.list_trash().unwrap();
        assert_eq!(trash[0].expires_at - trash[0].deleted_at, 30 * 24 * 60 * 60);

        let updated = laptop.set_retention(Some(90), Some(90)).unwrap();
        assert_eq!((updated.versions_days, updated.trash_days), (Some(90), Some(90)));
        let trash = laptop.list_trash().unwrap();
        assert_eq!(trash[0].expires_at - trash[0].deleted_at, 90 * 24 * 60 * 60);

        // Another signed-in device sees the same account setting.
        let second = sign_in_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let phone = client(server, &second);
        let seen = phone.get_retention().unwrap();
        assert_eq!((seen.versions_days, seen.trash_days), (Some(90), Some(90)));

        let always = phone.set_retention(None, None).unwrap();
        assert_eq!((always.versions_days, always.trash_days), (None, None));
        let trash = laptop.list_trash().unwrap();
        assert_eq!(trash[0].expires_at, i64::MAX);

        assert!(matches!(
            laptop.set_retention(Some(31), Some(30)),
            Err(DriveError::InvalidArgument { .. })
        ));
        assert!(matches!(
            laptop.set_retention(Some(30), Some(365)),
            Err(DriveError::InvalidArgument { .. })
        ));
    })
    .await;
}
