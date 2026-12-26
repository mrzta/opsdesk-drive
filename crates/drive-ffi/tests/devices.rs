//! Signed-in devices through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test devices -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use common::{with_server, TOKEN};
use drive_ffi::{register_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "first password";

fn client(server: &str, session: &AuthSessionInfo) -> std::sync::Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone())
        .unwrap()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn devices_are_listed_and_signed_out(pool: PgPool) {
    with_server(pool.clone(), |server, _| {
        let first = register_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let second = sign_in_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let laptop = client(server, &first);
        let phone = client(server, &second);
        laptop.register_device("Work laptop".into(), "Windows".into()).unwrap();

        // The phone has not named itself yet, but is listed.
        let devices = laptop.list_devices().unwrap();
        assert_eq!(devices.len(), 2);
        let this = devices.iter().find(|d| d.is_current).unwrap();
        assert_eq!(this.name.as_deref(), Some("Work laptop"));
        assert_eq!(this.platform.as_deref(), Some("Windows"));
        assert!(this.last_used_at.is_some());
        let other = devices.iter().find(|d| !d.is_current).unwrap();
        assert_eq!(other.name, None);

        // The other device reads the name, and sees itself as the current one.
        let seen = phone.list_devices().unwrap();
        let named = seen.iter().find(|d| d.name.is_some()).unwrap();
        assert!(!named.is_current);
        assert_eq!(named.device_id, this.device_id);

        // Nobody can put words in another device's mouth.
        let resp = reqwest::blocking::Client::new()
            .put(format!("{server}/api/v1/devices/{}", this.device_id))
            .bearer_auth(&second.session_token)
            .json(&serde_json::json!({ "encrypted_info_b64": "AAAA" }))
            .send()
            .unwrap();
        assert_eq!(resp.status().as_u16(), 403);

        // The server's API token belongs to no account.
        let resp = reqwest::blocking::Client::new()
            .get(format!("{server}/api/v1/devices"))
            .bearer_auth(TOKEN)
            .send()
            .unwrap();
        assert_eq!(resp.status().as_u16(), 403);

        laptop.sign_out_device(other.device_id.clone()).unwrap();
        laptop.sign_out_device(other.device_id.clone()).unwrap();
        assert!(matches!(phone.list_devices(), Err(DriveError::Unauthorized { .. })));
        assert_eq!(laptop.list_devices().unwrap().len(), 1);
        assert!(laptop
            .sign_out_device("00000000-0000-0000-0000-000000000000".into())
            .is_err());
    })
    .await;

    // Signing out keeps the row, and the name never reached the server in the clear.
    let rows: Vec<Option<Vec<u8>>> = sqlx::query_scalar("SELECT encrypted_info FROM sessions")
        .fetch_all(&pool)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows
        .iter()
        .flatten()
        .all(|info| !info.windows(11).any(|w| w == b"Work laptop")));
}
