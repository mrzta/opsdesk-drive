//! Two-step sign-in through the real client and server. Needs PostgreSQL:
//! `DATABASE_URL=... cargo test -p drive-ffi --test two_step -- --ignored`
#![cfg(not(target_os = "windows"))]

mod common;

use std::time::{SystemTime, UNIX_EPOCH};
use common::with_server;
use drive_ffi::{
    account::create_recovery_key,
    sign_in_account,
    two_step::{
        begin_two_step_sign_in, complete_two_step_sign_in, confirm_two_step_setup,
        disable_two_step, get_two_step_status, recover_account_with_notice, start_two_step_setup,
    },
    register_account, DriveError,
};
use drive_server::two_step::{decode_base32, totp_code};
use sqlx::PgPool;

const EMAIL: &str = "owner@example.com";
const PASSWORD: &str = "first password";

fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn two_step_setup_confirm_login_backup_and_disable(pool: PgPool) {
    with_server(pool, |server, _| {
        let first = register_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let status = get_two_step_status(server.into(), first.session_token.clone()).unwrap();
        assert!(!status.enabled);
        assert_eq!(status.backup_codes_remaining, 0);

        let setup = start_two_step_setup(
            server.into(),
            first.session_token.clone(),
            EMAIL.into(),
            PASSWORD.into(),
        )
        .unwrap();
        assert!(setup.otpauth_uri.starts_with("otpauth://totp/OpsDesk%20Drive%3A"));
        assert!(setup.otpauth_uri.contains(&format!("secret={}", setup.secret_base32)));
        let secret = decode_base32(&setup.secret_base32).unwrap();

        let code = totp_code(&secret, now());
        let wrong = if code == "000000" { "000001" } else { "000000" };
        assert!(matches!(
            confirm_two_step_setup(server.into(), first.session_token.clone(), wrong.into()),
            Err(DriveError::InvalidArgument { .. })
        ));
        let codes = confirm_two_step_setup(
            server.into(),
            first.session_token.clone(),
            code.clone(),
        )
        .unwrap();
        assert_eq!(codes.len(), 10);
        let unique: std::collections::HashSet<_> = codes.iter().collect();
        assert_eq!(unique.len(), 10);

        let status = get_two_step_status(server.into(), first.session_token.clone()).unwrap();
        assert!(status.enabled);
        assert_eq!(status.backup_codes_remaining, 10);

        // The password step now stops at a challenge instead of returning a session.
        let start = begin_two_step_sign_in(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        assert!(start.two_step_required);
        assert!(start.session.is_none());
        let token = start.challenge_token.unwrap();
        // The confirmation code has already been used.
        assert!(matches!(
            complete_two_step_sign_in(
                server.into(),
                EMAIL.into(),
                PASSWORD.into(),
                token.clone(),
                code,
            ),
            Err(DriveError::Unauthorized { .. })
        ));
        let next_code = totp_code(&secret, now() + 30);
        let second = complete_two_step_sign_in(
            server.into(),
            EMAIL.into(),
            PASSWORD.into(),
            token,
            next_code,
        )
        .unwrap();
        assert_ne!(second.session_token, first.session_token);

        // Backup codes work once each.
        let start = begin_two_step_sign_in(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let token = start.challenge_token.unwrap();
        complete_two_step_sign_in(
            server.into(),
            EMAIL.into(),
            PASSWORD.into(),
            token,
            codes[0].clone(),
        )
        .unwrap();
        let start = begin_two_step_sign_in(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let token = start.challenge_token.unwrap();
        assert!(matches!(
            complete_two_step_sign_in(
                server.into(),
                EMAIL.into(),
                PASSWORD.into(),
                token.clone(),
                codes[0].clone(),
            ),
            Err(DriveError::Unauthorized { .. })
        ));
        complete_two_step_sign_in(
            server.into(),
            EMAIL.into(),
            PASSWORD.into(),
            token,
            codes[1].clone(),
        )
        .unwrap();

        // Turning off requires the password and a code.
        assert!(disable_two_step(
            server.into(),
            first.session_token.clone(),
            EMAIL.into(),
            "wrong password".into(),
            codes[2].clone(),
        )
        .is_err());
        disable_two_step(
            server.into(),
            first.session_token.clone(),
            EMAIL.into(),
            PASSWORD.into(),
            codes[2].clone(),
        )
        .unwrap();
        let status = get_two_step_status(server.into(), first.session_token.clone()).unwrap();
        assert!(!status.enabled);
        // The ordinary sign-in works again.
        sign_in_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
    })
    .await;
}

#[sqlx::test(migrations = "../drive-server/migrations")]
#[ignore = "needs PostgreSQL (set DATABASE_URL)"]
async fn recovery_key_turns_two_step_off_and_says_so(pool: PgPool) {
    with_server(pool, |server, _| {
        let first = register_account(server.into(), EMAIL.into(), PASSWORD.into()).unwrap();
        let setup = start_two_step_setup(
            server.into(),
            first.session_token.clone(),
            EMAIL.into(),
            PASSWORD.into(),
        )
        .unwrap();
        let secret = decode_base32(&setup.secret_base32).unwrap();
        let code = totp_code(&secret, now());
        confirm_two_step_setup(server.into(), first.session_token.clone(), code).unwrap();

        let recovery_key = create_recovery_key(
            server.into(),
            first.session_token.clone(),
            EMAIL.into(),
            PASSWORD.into(),
        )
        .unwrap();
        let outcome = recover_account_with_notice(
            server.into(),
            EMAIL.into(),
            recovery_key,
            "second password".into(),
        )
        .unwrap();
        assert!(outcome.two_step_disabled);
        assert!(outcome.notice.to_lowercase().contains("two-step"));
        assert!(outcome.notice.to_lowercase().contains("turned off"));

        // The new session has two-step off, and the old password no longer works.
        let status = get_two_step_status(server.into(), outcome.session.session_token).unwrap();
        assert!(!status.enabled);
        assert!(sign_in_account(server.into(), EMAIL.into(), PASSWORD.into()).is_err());
        let start =
            begin_two_step_sign_in(server.into(), EMAIL.into(), "second password".into()).unwrap();
        assert!(!start.two_step_required);
        assert!(start.session.is_some());
    })
    .await;
}
