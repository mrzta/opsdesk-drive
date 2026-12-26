//! Sharing a file with another account through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test people -- --ignored`
#![cfg(not(target_os = "windows"))]

use std::{
    fs,
    path::{Path, PathBuf},
};

use drive_core::{
    derive_account_id, derive_split_auth_keys, encrypt_pq_secret_key, encode_b64, generate_key,
    generate_pq_keypair, generate_salt, wrap_master_key_with_kek, PQ_CIPHER_SUITE,
};
use drive_ffi::{register_account, DriveClient, DriveError};
use drive_server::{build_router, AppState, BlobStore};
use sqlx::PgPool;
use uuid::Uuid;

type OwnerOps = (std::sync::Arc<DriveClient>, String, String, String);
type RecipientOps = (std::sync::Arc<DriveClient>, Vec<u8>);

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

async fn seed_recipient(pool: &PgPool) -> (String, String) {
    let email = "bob@example.com";
    let account_id = derive_account_id(email);
    let salt = generate_salt();
    let split = derive_split_auth_keys(email, "bob password", &salt).unwrap();
    let master_key = generate_key();
    let wrapped = wrap_master_key_with_kek(&split.kek, salt, &master_key).unwrap();
    let pq = generate_pq_keypair();
    let wrapped_pq = encrypt_pq_secret_key(&pq.secret, &split.kek).unwrap();

    sqlx::query(
        r#"
        INSERT INTO key_store
            (id, cipher_suite, salt, wrapped_master_key, pq_public_key, wrapped_pq_secret_key)
        VALUES ('recipient-keystore', $1, $2, $3, $4, $5)
        "#,
    )
    .bind(PQ_CIPHER_SUITE)
    .bind(&wrapped.salt[..])
    .bind(&wrapped.wrapped_key)
    .bind(pq.public.to_bytes())
    .bind(&wrapped_pq)
    .execute(pool)
    .await
    .unwrap();

    let user_id = Uuid::new_v4();
    sqlx::query(
        r#"
        INSERT INTO users
            (id, account_id, salt, auth_salt, auth_verifier, keystore_id)
        VALUES ($1, $2, $3, $4, $5, 'recipient-keystore')
        "#,
    )
    .bind(user_id)
    .bind(&account_id)
    .bind(&salt[..])
    .bind(vec![2u8; 16])
    .bind(vec![3u8; 32])
    .execute(pool)
    .await
    .unwrap();

    let token = "opsd_recipient_test";
    sqlx::query(
        r#"
        INSERT INTO sessions (id, user_id, token_hash, expires_at)
        VALUES ($1, $2, $3, NOW() + INTERVAL '1 day')
        "#,
    )
    .bind(Uuid::new_v4())
    .bind(user_id)
    .bind(blake3::hash(token.as_bytes()).as_bytes().to_vec())
    .execute(pool)
    .await
    .unwrap();

    (token.to_string(), encode_b64(split.kek.as_bytes()))
}

fn write_source(dir: &Path, contents: &[u8]) -> String {
    let path = dir.join("source.txt");
    fs::write(&path, contents).unwrap();
    path.to_string_lossy().into_owned()
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn share_view_download_pin_and_revoke_with_another_account(pool: PgPool) {
    let dir = TempDir(std::env::temp_dir().join(format!("opsdesk-ffi-people-{}", Uuid::new_v4())));
    let blobs = BlobStore::new(dir.0.join("data"), 4 << 20);
    blobs.init().await.unwrap();
    let app = build_router(AppState {
        pool: pool.clone(),
        blobs,
        api_token: "test-token".to_string(),
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });

    let owner_server = server.clone();
    let owner_dir = dir.0.clone();
    let owner_session = tokio::task::spawn_blocking(move || {
        register_account(
            owner_server,
            "alice@example.com".into(),
            "alice password".into(),
        )
    })
    .await
    .unwrap()
    .unwrap();
    let (recipient_token, recipient_kek) = seed_recipient(&pool).await;

    let contents: Vec<u8> = (0..70_000).map(|i| (i % 251) as u8).collect();
    let owner_contents = contents.clone();
    let owner_server = server.clone();
    let owner_dir = owner_dir.clone();
    let owner_token = owner_session.session_token.clone();
    let owner_kek = owner_session.kek_b64.clone();
    let owner_ops = tokio::task::spawn_blocking(move || -> Result<OwnerOps, DriveError> {
        let client = DriveClient::from_session(owner_server, owner_token, owner_kek)?;
        let pins = owner_dir.join("owner-pins.json");
        client.set_people_trust_path(pins.to_string_lossy().into_owned())?;
        let source = write_source(&owner_dir, &owner_contents);
        let uploaded = client.upload_file(source, "budget.txt".into(), "text/plain".into(), None, false)?;
        let looked = client.lookup_person("bob@example.com".into())?;
        let share = client.share_file_with_person(uploaded.node_id.clone(), "bob@example.com".into())?;
        assert_eq!(looked.safety_number, share.safety_number);
        let outgoing = client.list_outgoing_person_shares()?;
        assert_eq!(outgoing.len(), 1);
        assert_eq!(outgoing[0].share_id, share.share_id);
        assert_eq!(outgoing[0].safety_number, share.safety_number);
        assert!(pins.exists());
        Ok((client, uploaded.node_id, share.share_id, share.safety_number))
    })
    .await
    .unwrap()
    .unwrap();
    let (owner_client, _owner_node_id, owner_share_id, owner_safety) = owner_ops;

    // The single-keystore server currently serves `/keystore/default`; point it at the recipient's
    // key bundle for the recipient client. The owner client already holds its unlocked vault.
    sqlx::query(
        r#"
        UPDATE key_store d
        SET cipher_suite = r.cipher_suite,
            salt = r.salt,
            wrapped_master_key = r.wrapped_master_key,
            pq_public_key = r.pq_public_key,
            wrapped_pq_secret_key = r.wrapped_pq_secret_key
        FROM key_store r
        WHERE d.id = 'default' AND r.id = 'recipient-keystore'
        "#,
    )
    .execute(&pool)
    .await
    .unwrap();

    let recipient_server = server.clone();
    let recipient_dir = dir.0.clone();
    let owner_share_id_for_recipient = owner_share_id.clone();
    let owner_safety_for_recipient = owner_safety.clone();
    let recipient_ops = tokio::task::spawn_blocking(
        move || -> Result<RecipientOps, DriveError> {
            let client = DriveClient::from_session(
                recipient_server,
                recipient_token,
                recipient_kek,
            )?;
            let pins = recipient_dir.join("recipient-pins.json");
            client.set_people_trust_path(pins.to_string_lossy().into_owned())?;
            let shared = client.list_shared_with_me()?;
            assert_eq!(shared.len(), 1);
            assert_eq!(shared[0].share_id, owner_share_id_for_recipient);
            assert_eq!(shared[0].name, "budget.txt");
            assert_eq!(shared[0].safety_number, owner_safety_for_recipient);
            let dest = recipient_dir.join("downloaded.txt");
            client.download_shared_file(
                shared[0].share_id.clone(),
                dest.to_string_lossy().into_owned(),
            )?;
            let downloaded = fs::read(&dest)?;
            let revoke = client.revoke_person_share(shared[0].share_id.clone());
            assert!(matches!(revoke, Err(DriveError::NotFound { .. })));
            assert!(pins.exists());
            Ok((client, downloaded))
        },
    )
    .await
    .unwrap()
    .unwrap();
    let (recipient_client, downloaded) = recipient_ops;
    assert_eq!(downloaded, contents);

    // A changed public key is refused with a warning and does not overwrite the first pin.
    let changed_key = generate_pq_keypair().public.to_bytes();
    sqlx::query("UPDATE key_store SET pq_public_key = $1 WHERE id = 'recipient-keystore'")
        .bind(&changed_key)
        .execute(&pool)
        .await
        .unwrap();
    let owner_client_for_lookup = owner_client.clone();
    let changed = tokio::task::spawn_blocking(move || {
        owner_client_for_lookup.lookup_person("bob@example.com".into())
    })
    .await
    .unwrap();
    assert!(matches!(changed, Err(DriveError::KeyChanged { .. })));

    let revoke_id = owner_share_id.clone();
    tokio::task::spawn_blocking(move || owner_client.revoke_person_share(revoke_id))
        .await
        .unwrap()
        .unwrap();

    let revoked_share_id = owner_share_id;
    let after_revoke = tokio::task::spawn_blocking(move || -> Result<usize, DriveError> {
        assert!(recipient_client
            .download_shared_file(
                revoked_share_id,
                std::env::temp_dir()
                    .join(format!("opsdesk-gone-{}", Uuid::new_v4()))
                    .to_string_lossy()
                    .into_owned(),
            )
            .is_err());
        Ok(recipient_client.list_shared_with_me()?.len())
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(after_revoke, 0);
}
