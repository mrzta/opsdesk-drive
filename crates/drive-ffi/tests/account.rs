//! Recovery key, password change and vault upgrade through the real client and server. Needs
//! PostgreSQL: `DATABASE_URL=... cargo test -p drive-ffi --test account -- --ignored`
#![cfg(not(target_os = "windows"))]

use std::path::{Path, PathBuf};

use drive_ffi::{
    account::{change_password, create_recovery_key, recover_account, upgrade_vault},
    register_account, sign_in_account, AuthSessionInfo, DriveClient, DriveError,
};
use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use uuid::Uuid;

const TOKEN: &str = "test-token";
const EMAIL: &str = "owner@example.com";
const CONTENTS: &[u8] = b"still readable";

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn with_server(pool: PgPool, scenario: fn(&str, &Path)) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let app = build_router(AppState {
        pool,
        blobs,
        api_token: TOKEN.to_string(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    let path = dir.0.clone();
    tokio::task::spawn_blocking(move || scenario(&server, &path)).await.unwrap();
}

fn client(server: &str, session: &AuthSessionInfo) -> std::sync::Arc<DriveClient> {
    DriveClient::from_session(server.into(), session.session_token.clone(), session.kek_b64.clone())
        .unwrap()
}

fn upload(client: &DriveClient, dir: &Path) -> String {
    let source = dir.join("source");
    std::fs::write(&source, CONTENTS).unwrap();
    let source = source.to_str().unwrap().into();
    client
        .upload_file(source, "note.txt".into(), "text/plain".into(), None, false)
        .unwrap()
        .node_id
}

fn read(client: &DriveClient, dir: &Path, id: &str) -> Vec<u8> {
    let out = dir.join("out");
    client.download_file(id.into(), out.to_str().unwrap().into()).unwrap();
    std::fs::read(out).unwrap()
}

fn sign_in(server: &str, password: &str) -> Result<AuthSessionInfo, DriveError> {
    sign_in_account(server.into(), EMAIL.into(), password.into())
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_lost_password_is_replaced_without_losing_files(pool: PgPool) {
    with_server(pool, |server, dir| {
        let first = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let id = upload(&client(server, &first), dir);
        let new_key = |session: &AuthSessionInfo, password: &str| {
            let token = session.session_token.clone();
            create_recovery_key(server.into(), token, EMAIL.into(), password.into())
        };
        let recover = |key: &str, password: &str| {
            recover_account(server.into(), EMAIL.into(), key.into(), password.into())
        };

        assert!(new_key(&first, "wrong password").is_err());
        let replaced = new_key(&first, "first password").unwrap();
        let key = new_key(&first, "first password").unwrap();
        assert!(recover(&replaced, "second password").is_err());
        assert!(recover("not a key", "second password").is_err());

        let second = recover(&key, "second password").unwrap();
        assert_eq!(read(&client(server, &second), dir, &id), CONTENTS);
        assert!(sign_in(server, "first password").is_err());
        // Every other device is signed out.
        assert!(client(server, &first).list_nodes().is_err());

        let change = |current: &str, new: &str| {
            let token = second.session_token.clone();
            change_password(server.into(), token, EMAIL.into(), current.into(), new.into())
        };
        assert!(change("wrong password", "third password").is_err());
        change("second password", "third password").unwrap();
        assert!(sign_in(server, "second password").is_err());
        let third = sign_in(server, "third password").unwrap();
        assert_eq!(read(&client(server, &third), dir, &id), CONTENTS);

        // The recovery key outlives a password change.
        let fourth = recover(&key, "fourth password").unwrap();
        assert_eq!(read(&client(server, &fourth), dir, &id), CONTENTS);
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_vault_from_before_accounts_keeps_its_files(pool: PgPool) {
    with_server(pool, |server, dir| {
        let old = DriveClient::new(server.into(), Some(TOKEN.into()), "vault password".into()).unwrap();
        let upgrade = |token: &str, vault_password: &str| {
            upgrade_vault(
                server.into(),
                token.into(),
                vault_password.into(),
                EMAIL.into(),
                "account password".into(),
            )
        };
        assert!(upgrade(TOKEN, "vault password").is_err()); // nothing to upgrade yet
        old.init_keystore(false).unwrap();
        let id = upload(&old, dir);

        assert!(upgrade("wrong-token", "vault password").is_err());
        assert!(upgrade(TOKEN, "wrong password").is_err());
        let session = upgrade(TOKEN, "vault password").unwrap();
        assert_eq!(read(&client(server, &session), dir, &id), CONTENTS);
        assert!(upgrade(TOKEN, "account password").is_err());

        let session = sign_in(server, "account password").unwrap();
        assert_eq!(read(&client(server, &session), dir, &id), CONTENTS);
        let token = session.session_token.clone();
        create_recovery_key(server.into(), token, EMAIL.into(), "account password".into()).unwrap();
    })
    .await;
}
