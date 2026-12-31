//! Who may create the account of a new server: only the person who set it up.
//!
//! `drive-server new-admin-login` makes a starting password and prints it once. The app asks for it on
//! the first sign-in, and then for a password of the person's own, which the server never sees. After
//! that the starting password is gone.

use axum::{extract::State, http::StatusCode, Extension, Json};
use sqlx::PgConnection;
use subtle::ConstantTimeEq;

use crate::{
    dto::AdminLoginRequest,
    error::AppError,
    routes::{fill_random, AppState, AUTH_REGISTER_LOCK_KEY},
    tables::Tables,
};

const CONTEXT: &str = "opsdesk-drive 2026-12-29 admin starting password v1";
/// Without letters and digits that look like others: 16 of these are 78 bits.
const LETTERS: &[u8; 30] = b"ABCDEFGHJKMNPQRSTVWXYZ23456789";
const LENGTH: usize = 16;
/// How long a starting password can be used.
const DAYS: i32 = 7;

/// Whether the account can only be created with the starting password. Always so in a real server.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct Needed(pub bool);

/// Make a new starting password, which replaces an earlier one. None if the server has its account.
pub async fn make(pool: impl Into<Tables>) -> Result<Option<String>, sqlx::Error> {
    let pool = pool.into();
    let password = random_password();
    let mut salt = [0u8; 16];
    fill_random(&mut salt);
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock($1)")
        .bind(AUTH_REGISTER_LOCK_KEY)
        .execute(&mut *tx)
        .await?;
    if has_account(&mut tx).await? {
        return Ok(None);
    }
    sqlx::query("DELETE FROM admin_login").execute(&mut *tx).await?;
    sqlx::query("INSERT INTO admin_login (salt, verifier) VALUES ($1, $2)")
        .bind(salt.as_slice())
        .bind(verifier(&salt, &password).as_slice())
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(Some(password))
}

/// `POST /api/v1/auth/admin-login` — whether this is the starting password, before the app asks for
/// another one.
pub(crate) async fn check_admin_login(
    State(state): State<AppState>,
    Extension(needed): Extension<Needed>,
    Json(req): Json<AdminLoginRequest>,
) -> Result<StatusCode, AppError> {
    let mut conn = state.pool.acquire().await?;
    if has_account(&mut conn).await? {
        return Err(AppError::Conflict(
            "this server has its account already; sign in with it".to_string(),
        ));
    }
    if needed.0 {
        check(&mut conn, Some(&req.starting_password)).await?;
    }
    Ok(StatusCode::NO_CONTENT)
}

/// Refuse anyone without the starting password.
pub(crate) async fn check(conn: &mut PgConnection, typed: Option<&str>) -> Result<(), AppError> {
    let stored: Option<(Vec<u8>, Vec<u8>)> = sqlx::query_as(
        "SELECT salt, verifier FROM admin_login WHERE created_at > NOW() - make_interval(days => $1)",
    )
    .bind(DAYS)
    .fetch_optional(conn)
    .await?;
    let Some((salt, expected)) = stored else {
        return Err(AppError::Forbidden(
            "this server has no admin login, or it ran out; run its setup line again, which shows a new one"
                .to_string(),
        ));
    };
    // What an app from before there was such a thing sends.
    let Some(typed) = typed else {
        return Err(AppError::Forbidden(
            "this server only lets its owner in; update this app, then sign in with the username and \
             starting password that the setup of the server showed"
                .to_string(),
        ));
    };
    if bool::from(verifier(&salt, typed).as_slice().ct_eq(&expected)) {
        Ok(())
    } else {
        Err(AppError::Unauthorized)
    }
}

/// The starting password has done its work.
pub(crate) async fn forget(conn: &mut PgConnection) -> Result<(), sqlx::Error> {
    sqlx::query("DELETE FROM admin_login").execute(conn).await.map(|_| ())
}

async fn has_account(conn: &mut PgConnection) -> Result<bool, sqlx::Error> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM users)").fetch_one(conn).await
}

pub(crate) fn random_password() -> String {
    let mut password = String::with_capacity(LENGTH + 3);
    let mut letters = 0;
    while letters < LENGTH {
        let mut byte = [0u8; 1];
        fill_random(&mut byte);
        // The rest would make some letters more likely than others.
        if byte[0] >= 240 {
            continue;
        }
        if letters > 0 && letters % 4 == 0 {
            password.push('-');
        }
        password.push(char::from(LETTERS[usize::from(byte[0]) % LETTERS.len()]));
        letters += 1;
    }
    password
}

/// Small letters, spaces and missing dashes do not matter.
fn verifier(salt: &[u8], password: &str) -> [u8; 32] {
    let mut input = salt.to_vec();
    input.extend(password.bytes().filter(u8::is_ascii_alphanumeric).map(|b| b.to_ascii_uppercase()));
    blake3::derive_key(CONTEXT, &input)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_passwords_are_easy_to_copy_and_all_different() {
        let made: std::collections::HashSet<String> = (0..200).map(|_| random_password()).collect();
        assert_eq!(made.len(), 200);
        for password in &made {
            let parts: Vec<&str> = password.split('-').collect();
            assert_eq!(parts.iter().map(|part| part.len()).collect::<Vec<_>>(), [4; 4], "{password}");
            assert!(parts.concat().bytes().all(|b| LETTERS.contains(&b)), "{password}");
        }
    }

    #[test]
    fn how_it_is_typed_does_not_matter() {
        let expected = verifier(b"salt", "K7QF-92MD-WX4T-HB3N");
        assert_eq!(verifier(b"salt", " k7qf92md wx4t-hb3n "), expected);
        assert_ne!(verifier(b"salt", "K7QF-92MD-WX4T-HB3M"), expected);
        assert_ne!(verifier(b"tlas", "K7QF-92MD-WX4T-HB3N"), expected);
    }
}
