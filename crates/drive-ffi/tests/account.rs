//! Recovery key, password change and vault upgrade through the real client and server. Needs
//! PostgreSQL: `DATABASE_URL=... cargo test -p drive-ffi --test account -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::path::Path;

use drive_core::{
    authenticate_metadata, decode_b64, encode_b64, encrypt_metadata, generate_key, node_metadata_aad,
    unwrap_master_key_with_kek, EncryptedMasterKey, FileMetadata, NodeBinding, NodeKind, SecretKey,
};
use drive_ffi::{
    account::{change_password, create_recovery_key, delete_account, recover_account, replace_vault_keys, upgrade_vault},
    check_server_auth_status, check_starting_password, register_account, set_up_account, sign_in_account,
    AuthSessionInfo, DriveClient, DriveError,
};
use common::{with_new_server, with_server, TOKEN};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const CONTENTS: &[u8] = b"still readable";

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

fn upload_as(client: &DriveClient, dir: &Path, name: &str, contents: &[u8]) -> String {
    let source = dir.join("source");
    std::fs::write(&source, contents).unwrap();
    let source = source.to_str().unwrap().into();
    client.upload_file(source, name.into(), "text/plain".into(), None, false).unwrap().node_id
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
async fn only_the_owner_gets_into_a_new_server(pool: PgPool) {
    with_new_server(pool, |server, dir, starting_password| {
        let status = check_server_auth_status(server.into()).unwrap();
        assert!(!status.has_users && status.needs_admin_login);
        let own = "a password of my own";
        let set_up = |starting: &str, own: &str| {
            set_up_account(server.into(), "Admin".into(), starting.into(), own.into())
        };
        let stranger = register_account(server.into(), "admin".into(), own.into());
        assert!(matches!(stranger, Err(DriveError::Server { status: 403, .. })), "{stranger:?}");
        let guess = check_starting_password(server.into(), "AAAA-AAAA-AAAA-AAAA".into());
        assert!(matches!(guess, Err(DriveError::Unauthorized { .. })), "{guess:?}");
        assert!(matches!(set_up("AAAA-AAAA-AAAA-AAAA", own), Err(DriveError::Unauthorized { .. })));

        check_starting_password(server.into(), starting_password.into()).unwrap();
        // The server has seen that one, so it may not protect the files.
        let same = set_up(starting_password, &starting_password.to_lowercase().replace('-', " "));
        assert!(matches!(same, Err(DriveError::InvalidArgument { .. })), "{same:?}");
        let session = set_up(starting_password, own).unwrap();
        let id = upload(&client(server, &session), dir);

        let status = check_server_auth_status(server.into()).unwrap();
        assert!(status.has_users && !status.needs_admin_login);
        let sign_in = |password: &str| sign_in_account(server.into(), "admin".into(), password.into());
        assert!(matches!(sign_in(starting_password), Err(DriveError::Unauthorized { .. })));
        assert_eq!(read(&client(server, &sign_in(own).unwrap()), dir, &id), CONTENTS);
        assert!(check_starting_password(server.into(), starting_password.into()).is_err());
        create_recovery_key(server.into(), session.session_token, "admin".into(), own.into()).unwrap();
    })
    .await;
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
        let extra = sign_in(server, "second password").unwrap();
        let third = change("second password", "third password").unwrap();
        assert_eq!(third.session_token, second.session_token);
        assert!(sign_in(server, "second password").is_err());
        assert_eq!(read(&client(server, &third), dir, &id), CONTENTS);
        let devices = client(server, &third).list_devices().unwrap();
        assert_eq!(devices.len(), 1);
        assert!(devices[0].is_current);
        assert!(client(server, &extra).list_nodes().is_err());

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

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_lost_device_cannot_open_what_comes_after(pool: PgPool) {
    with_server(pool.clone(), |server, dir| {
        let lost = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let owner = sign_in(server, "first password").unwrap();
        let before = client(server, &owner);
        let folder = before.create_folder("Papers".into(), None).unwrap();
        let old = upload(&before, dir);
        let recovery_key = create_recovery_key(
            server.into(), owner.session_token.clone(), EMAIL.into(), "first password".into(),
        )
        .unwrap();

        let replace = |session: &AuthSessionInfo, current: &str, new: &str| {
            let token = session.session_token.clone();
            replace_vault_keys(server.into(), token, EMAIL.into(), current.into(), new.into())
        };
        assert!(replace(&owner, "wrong password", "second password").is_err());
        assert!(replace(&owner, "first password", "first password").is_err());
        let owner = replace(&owner, "first password", "second password").unwrap();
        let after = client(server, &owner);
        // What this device still has open from before must not go on with the old keys.
        assert!(before.list_nodes().is_err());

        // The lost device is out, and neither its password nor the recovery key get back in.
        assert!(client(server, &lost).list_nodes().is_err());
        assert!(sign_in(server, "first password").is_err());
        assert!(recover_account(
            server.into(), EMAIL.into(), recovery_key, "third password".into()
        )
        .is_err());
        // Nor does the unlock key it had, even with a session that works.
        let mixed = AuthSessionInfo {
            session_token: owner.session_token.clone(),
            kek_b64: lost.kek_b64.clone(),
            expires_at: owner.expires_at,
        };
        assert!(client(server, &mixed).list_nodes().is_err());

        // What was there before still opens and can be changed, also after a second time.
        let owner = replace(&owner, "second password", "third password").unwrap();
        let twice = client(server, &owner);
        for vault in [&twice, &client(server, &sign_in(server, "third password").unwrap())] {
            assert_eq!(read(vault, dir, &old), CONTENTS);
            let names: Vec<String> =
                vault.list_nodes().unwrap().into_iter().map(|node| node.name).collect();
            assert!(names.contains(&"Papers".to_string()) && names.contains(&"note.txt".to_string()));
        }
        assert!(after.list_nodes().is_err());
        twice.rename_node(old.clone(), "renamed.txt".into(), Some(folder)).unwrap();
        assert_eq!(read(&twice, dir, &old), CONTENTS);
        let new = upload(&twice, dir);
        assert_eq!(read(&twice, dir, &new), CONTENTS);

        // A new recovery key brings back both.
        let key = create_recovery_key(
            server.into(), owner.session_token, EMAIL.into(), "third password".into(),
        )
        .unwrap();
        let back =
            recover_account(server.into(), EMAIL.into(), key, "fourth password".into()).unwrap();
        for id in [&old, &new] {
            assert_eq!(read(&client(server, &back), dir, id), CONTENTS);
        }

        // An app that cannot open older keys is told so instead of showing damaged files.
        let answer = reqwest::blocking::Client::new()
            .get(format!("{server}/api/v1/keystore/default"))
            .bearer_auth(TOKEN)
            .send()
            .unwrap();
        assert_eq!(answer.status().as_u16(), 400);
        assert!(answer.text().unwrap().contains("update OpsDesk Drive"));
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn a_deleted_account_leaves_nothing_and_makes_room_for_a_new_one(pool: PgPool) {
    with_server(pool.clone(), |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let drive = client(server, &owner);
        let id = upload(&drive, dir);
        drive.share_file(id.clone(), None).unwrap();
        create_recovery_key(
            server.into(), owner.session_token.clone(), EMAIL.into(), "first password".into(),
        )
        .unwrap();
        let blobs = || {
            fn count(dir: &Path) -> usize {
                std::fs::read_dir(dir).unwrap().map(|entry| entry.unwrap()).map(|entry| {
                    if entry.path().is_dir() { count(&entry.path()) } else { 1 }
                }).sum()
            }
            count(&dir.join("data").join("blobs"))
        };
        assert!(blobs() > 0);

        let delete = |password: &str| {
            let token = owner.session_token.clone();
            delete_account(server.into(), token, EMAIL.into(), password.into())
        };
        assert!(delete("wrong password").is_err());
        assert_eq!(read(&drive, dir, &id), CONTENTS);
        delete("first password").unwrap();
        assert!(drive.list_nodes().is_err());
        assert!(sign_in(server, "first password").is_err());
        for _ in 0..100 {
            if blobs() == 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        assert_eq!(blobs(), 0);

        let again = register_account(server.into(), EMAIL.into(), "other password".into()).unwrap();
        let drive = client(server, &again);
        assert!(drive.list_nodes().unwrap().is_empty());
        let id = upload(&drive, dir);
        assert_eq!(read(&drive, dir, &id), CONTENTS);
    })
    .await;
    for table in ["shares", "recovery_keys", "key_store_archive", "node_versions", "photo_search_packs"] {
        let sql = format!("SELECT count(*) FROM {table}");
        let left: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).fetch_one(&pool).await.unwrap();
        assert_eq!(left, 0, "{table}");
    }
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn an_older_copy_is_noticed_and_needs_a_yes(pool: PgPool) {
    let database = pool.clone();
    let turn_back = move || {
        // As a restored backup would have it.
        let pool = database.clone();
        tokio::runtime::Handle::current().block_on(async move {
            sqlx::query("DELETE FROM sync_events WHERE seq_id = (SELECT max(seq_id) FROM sync_events)")
                .execute(&pool)
                .await
                .unwrap();
        });
    };
    TURN_BACK.set(Box::new(turn_back)).ok().unwrap();
    let database = pool.clone();
    let new_history = move || {
        let pool = database.clone();
        tokio::runtime::Handle::current().block_on(async move {
            sqlx::query("UPDATE server_history SET id = gen_random_uuid()").execute(&pool).await.unwrap();
        });
    };
    NEW_HISTORY.set(Box::new(new_history)).ok().unwrap();
    with_server(pool, |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let history = dir.join("history").to_str().unwrap().to_string();
        let open = || {
            let drive = client(server, &owner);
            drive.remember_history_in(history.clone()).unwrap();
            drive
        };
        let source = dir.join("more");
        let put = |drive: &DriveClient, name: &str| {
            std::fs::write(&source, name).unwrap();
            let source = source.to_str().unwrap().to_string();
            drive.upload_file(source, name.into(), "text/plain".into(), None, false)
        };
        let drive = open();
        let one = put(&drive, "one").unwrap();
        put(&drive, "two").unwrap();
        assert_eq!(drive.list_nodes().unwrap().len(), 2);
        assert_eq!(open().list_nodes().unwrap().len(), 2);

        TURN_BACK.get().unwrap()();
        // Both one that was open all along and one started later.
        for drive in [&drive, &open()] {
            assert!(matches!(drive.list_nodes(), Err(DriveError::OlderCopy)));
            assert!(matches!(put(drive, "three"), Err(DriveError::OlderCopy)));
            // Nor any other change, which would make the server's copy look newer again.
            let id = one.node_id.clone();
            let refused = [
                drive.rename_node(id.clone(), "new".into(), None),
                drive.move_node(id.clone(), None),
                drive.set_starred(id.clone(), true).map(drop),
                drive.delete_node(id.clone()),
                drive.trash_with_contents(id.clone()),
                drive.share_file(id.clone(), None).map(drop),
                drive.restore_version(id, 1).map(drop),
            ];
            assert!(refused.iter().all(|done| matches!(done, Err(DriveError::OlderCopy))));
            assert!(matches!(drive.list_nodes(), Err(DriveError::OlderCopy)));
        }
        // A device that never saw more has nothing to compare with.
        assert!(client(server, &owner).list_nodes().is_ok());

        drive.accept_older_copy().unwrap();
        assert_eq!(drive.list_nodes().unwrap().len(), 2);
        put(&open(), "three").unwrap();
        assert_eq!(drive.list_nodes().unwrap().len(), 3);

        // Filled from a backup, and then more happened there than this device had seen.
        NEW_HISTORY.get().unwrap()();
        let elsewhere = client(server, &owner);
        for name in ["four", "five", "six"] {
            put(&elsewhere, name).unwrap();
        }
        for drive in [&drive, &open()] {
            assert!(matches!(drive.list_nodes(), Err(DriveError::OlderCopy)));
        }
        open().accept_older_copy().unwrap();
        assert_eq!(drive.list_nodes().unwrap().len(), 6);
    })
    .await;
}

static TURN_BACK: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();
static NEW_HISTORY: std::sync::OnceLock<Box<dyn Fn() + Send + Sync>> = std::sync::OnceLock::new();

/// What someone with the lost device and the server together can make: details sealed and signed
/// with the keys from before.
#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn forgeries_with_a_lost_devices_keys_are_noticed(pool: PgPool) {
    with_server(pool.clone(), move |server, dir| {
        let owner = register_account(server.into(), EMAIL.into(), "first password".into()).unwrap();
        let old = upload(&client(server, &owner), dir);
        // With two earlier versions.
        for name in ["second.txt", "note.txt"] {
            client(server, &owner).rename_node(old.clone(), name.into(), None).unwrap();
        }
        let get = |path: &str, token: &str| -> serde_json::Value {
            let http = reqwest::blocking::Client::new();
            let url = format!("{server}/api/v1/{path}");
            let answer = http.get(url).bearer_auth(token).header("x-opsdesk-older-keys", "1");
            answer.send().unwrap().json().unwrap()
        };
        // All that the lost device knew.
        let kek: [u8; 32] = decode_b64(&owner.kek_b64).unwrap().try_into().unwrap();
        let bundle = get("keystore/default", &owner.session_token);
        let text = |value: &serde_json::Value| decode_b64(value.as_str().unwrap()).unwrap();
        let wrapped = EncryptedMasterKey {
            salt: text(&bundle["salt_b64"]).try_into().unwrap(),
            wrapped_key: text(&bundle["wrapped_master_key_b64"]),
        };
        let lost = unwrap_master_key_with_kek(&SecretKey::from_bytes(kek), &wrapped).unwrap();

        let token = owner.session_token.clone();
        let owner = replace_vault_keys(
            server.into(), token, EMAIL.into(), "first password".into(), "second password".into(),
        )
        .unwrap();
        let drive = client(server, &owner);
        let new = upload_as(&drive, dir, "after.txt", b"made after");

        let forged = |id: &str, version: u64| {
            let node_id: uuid::Uuid = id.parse().unwrap();
            let file = FileMetadata {
                name: "forged.txt".into(),
                size_bytes: 0,
                mime_type: "text/plain".into(),
                file_key: generate_key(),
                blake3_hash: blake3::hash(b"").to_hex().to_string(),
                content_version: None,
                starred: false,
                taken_at: None,
                albums: Vec::new(),
                dated_by_owner: false,
                earlier: Vec::new(),
                piece_hashes: Default::default(),
                other: Default::default(),
            };
            let binding = NodeBinding { node_id, parent_id: None, version, kind: NodeKind::File };
            let aad = node_metadata_aad(node_id, version, NodeKind::File.as_u8());
            let sealed = encrypt_metadata(&lost, &file, &aad).unwrap();
            authenticate_metadata(&lost, &binding, &sealed)
        };

        // Earlier versions from before still open, and nothing else that claims to be one does: not even to a
        // device that knows nothing of the newer one yet, when the server shows it as the current one.
        let versions = drive.list_versions(old.clone()).unwrap();
        assert_eq!(versions.iter().map(|v| v.name.as_str()).collect::<Vec<_>>(), ["second.txt", "note.txt"]);
        let sql = |statement: &'static str, raw: Vec<u8>| {
            let id: uuid::Uuid = old.parse().unwrap();
            let query = sqlx::query(statement).bind(id).bind(raw).execute(&pool);
            tokio::runtime::Handle::current().block_on(query).unwrap();
        };
        let real = text(&get(&format!("nodes/{old}"), TOKEN)["encrypted_meta_b64"]);
        for (set, id) in [
            ("UPDATE nodes SET version = 2, encrypted_meta = $2 WHERE id = $1", 2),
            ("UPDATE nodes SET version = 1, encrypted_meta = $2 WHERE id = $1", 1),
        ] {
            sql(set, forged(&old, id));
            let fresh = client(server, &sign_in(server, "second password").unwrap());
            let listed = fresh.list_nodes().unwrap();
            let item = listed.iter().find(|node| node.node_id == old).unwrap();
            assert!(item.name.starts_with("[UNREADABLE]"), "{}", item.name);
        }
        sql("UPDATE nodes SET version = 3, encrypted_meta = $2 WHERE id = $1", real);
        assert_eq!(drive.restore_version(old.clone(), 1).unwrap(), 4);
        assert_eq!(read(&drive, dir, &old), CONTENTS);

        let forge = |id: &str, version: u64| {
            let raw = forged(id, version);
            let answer = reqwest::blocking::Client::new()
                .post(format!("{server}/api/v1/nodes"))
                .bearer_auth(TOKEN)
                .json(&serde_json::json!({
                    "id": id, "version": version, "encrypted_meta_b64": encode_b64(&raw), "chunks": [],
                }))
                .send()
                .unwrap();
            assert!(answer.status().is_success(), "{}", answer.text().unwrap());
        };
        let added = uuid::Uuid::new_v4().to_string();
        forge(&added, 1);
        forge(&new, 2);
        forge(&old, 5);
        let listed = drive.list_nodes().unwrap();
        assert_eq!(listed.len(), 3);
        for node in &listed {
            assert!(node.name.starts_with("[UNREADABLE]"), "{}", node.name);
            let out = dir.join("forged").to_str().unwrap().to_string();
            assert!(drive.download_file(node.node_id.clone(), out).is_err());
            assert!(drive.set_starred(node.node_id.clone(), true).is_err());
        }
        // The real contents are still there, one version back.
        assert_eq!(drive.list_versions(old.clone()).unwrap()[0].name, "note.txt");
        assert_eq!(drive.list_versions(new).unwrap()[0].name, "after.txt");
    })
    .await;
}
