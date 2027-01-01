//! Optional authenticator app (TOTP) sign-in, setup, backup codes, and recovery notices.
//! All deriving and sealing stays on this side; the server only ever sees the salted auth key and
//! the six-digit code or one-time backup code for the current request.

use std::{sync::Mutex, time::Duration};

use drive_core::{
    decode_b64, derive_account_id, derive_split_auth_keys, encode_b64, SplitAuthKeys,
    ValidatedServerUrl, SALT_LEN,
};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::{
    check_response, unlock_vault_with_kek, validate_email, validate_server_url, AuthResponseDto,
    AuthSessionInfo, ChallengeRequestDto, ChallengeResponseDto, DriveError, LoginRequestDto,
    LoginResponseDto,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

/// Whether two-step sign-in is on for the signed-in account.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TwoStepStatus {
    pub enabled: bool,
    pub setup_pending: bool,
    pub backup_codes_remaining: u32,
}

/// One enrollment secret and the URI an authenticator app scans or receives.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TwoStepSetup {
    pub secret_base32: String,
    pub otpauth_uri: String,
    pub expires_at: i64,
}

/// Result of the password step of sign-in. Either a session is ready, or a code is needed.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct TwoStepSignIn {
    pub session: Option<AuthSessionInfo>,
    pub two_step_required: bool,
    pub challenge_token: Option<String>,
    pub challenge_expires_at: Option<i64>,
}

/// What a recovery-key password reset did, including whether it turned two-step sign-in off.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct RecoveryOutcome {
    pub session: AuthSessionInfo,
    pub two_step_disabled: bool,
    pub notice: String,
}

#[derive(Serialize)]
struct AuthKeyRequest {
    auth_key_b64: String,
}

#[derive(Deserialize)]
struct SetupDto {
    secret_base32: String,
    expires_at: i64,
}

#[derive(Serialize)]
struct CodeRequest {
    code: String,
}

#[derive(Deserialize)]
struct ConfirmDto {
    backup_codes: Vec<String>,
}

#[derive(Serialize)]
struct DisableRequest {
    auth_key_b64: String,
    code: String,
}

#[derive(Serialize)]
struct VerifyRequest {
    challenge_token: String,
    code: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct StatusDto {
    pub(crate) enabled: bool,
    #[serde(default)]
    pub(crate) setup_pending: bool,
    #[serde(default)]
    pub(crate) backup_codes_remaining: u32,
}

#[uniffi::export]
pub fn get_two_step_status(
    server_url: String,
    session_token: String,
) -> Result<TwoStepStatus, DriveError> {
    let base = validate_server_url(&server_url)?;
    check_session_token(&session_token)?;
    let http = http_client(&base)?;
    let status = fetch_status_internal(&http, &base, session_token.trim())?;
    Ok(TwoStepStatus {
        enabled: status.enabled,
        setup_pending: status.setup_pending,
        backup_codes_remaining: status.backup_codes_remaining,
    })
}

/// Start setting up an authenticator app. Returns the secret and `otpauth://` URI once.
#[uniffi::export]
pub fn start_two_step_setup(
    server_url: String,
    session_token: String,
    email: String,
    password: String,
) -> Result<TwoStepSetup, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_session_token(&session_token)?;
    if password.is_empty() {
        return Err(invalid("password must not be empty"));
    }
    let http = http_client(&base)?;
    let (split, _) = challenge_split(&http, &base, &email, &password)?;
    let resp = http
        .post(format!("{base}/api/v1/auth/two-step/setup"))
        .bearer_auth(session_token.trim())
        .json(&AuthKeyRequest {
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        })
        .send()?;
    let setup: SetupDto = check_response(resp)?.json()?;
    let otpauth_uri = otpauth_uri(&email, &setup.secret_base32);
    Ok(TwoStepSetup {
        secret_base32: setup.secret_base32,
        otpauth_uri,
        expires_at: setup.expires_at,
    })
}

/// Confirm the pending setup with a current code. Returns the ten one-time backup codes once.
#[uniffi::export]
pub fn confirm_two_step_setup(
    server_url: String,
    session_token: String,
    code: String,
) -> Result<Vec<String>, DriveError> {
    let base = validate_server_url(&server_url)?;
    check_session_token(&session_token)?;
    let http = http_client(&base)?;
    let resp = http
        .post(format!("{base}/api/v1/auth/two-step/confirm"))
        .bearer_auth(session_token.trim())
        .json(&CodeRequest { code })
        .send()?;
    let confirmed: ConfirmDto = check_response(resp)?.json()?;
    Ok(confirmed.backup_codes)
}

/// Turn two-step sign-in off. Requires the current password and a valid code or backup code.
#[uniffi::export]
pub fn disable_two_step(
    server_url: String,
    session_token: String,
    email: String,
    password: String,
    code: String,
) -> Result<(), DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_session_token(&session_token)?;
    if password.is_empty() {
        return Err(invalid("password must not be empty"));
    }
    let http = http_client(&base)?;
    let (split, _) = challenge_split(&http, &base, &email, &password)?;
    let resp = http
        .post(format!("{base}/api/v1/auth/two-step/disable"))
        .bearer_auth(session_token.trim())
        .json(&DisableRequest {
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
            code,
        })
        .send()?;
    check_response(resp)?;
    Ok(())
}

/// Begin signing in. Returns a session directly when two-step sign-in is off, otherwise a challenge
/// token for [`complete_two_step_sign_in`].
#[uniffi::export]
pub fn begin_two_step_sign_in(
    server_url: String,
    email: String,
    password: String,
) -> Result<TwoStepSignIn, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    if password.is_empty() {
        return Err(invalid("password must not be empty"));
    }
    let http = http_client(&base)?;
    let (split, salt) = challenge_split(&http, &base, &email, &password)?;
    let resp = http
        .post(format!("{base}/api/v1/auth/login"))
        .json(&LoginRequestDto {
            account_id: derive_account_id(&email),
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        })
        .send()?;
    let login: LoginResponseDto = check_response(resp)?.json()?;

    if login.two_step_required || login.challenge_token.is_some() {
        let challenge_token = login.challenge_token.ok_or_else(|| DriveError::Integrity {
            message: "the server asked for a code but sent no challenge token".to_string(),
        })?;
        let challenge_expires_at =
            login
                .challenge_expires_at
                .ok_or_else(|| DriveError::Integrity {
                    message: "the server sent no challenge expiry".to_string(),
                })?;
        return Ok(TwoStepSignIn {
            session: None,
            two_step_required: true,
            challenge_token: Some(challenge_token),
            challenge_expires_at: Some(challenge_expires_at),
        });
    }

    let session_token = login.session_token.ok_or_else(|| DriveError::Integrity {
        message: "the server returned neither a session nor a two-step challenge".to_string(),
    })?;
    let expires_at = login.expires_at.ok_or_else(|| DriveError::Integrity {
        message: "the server response is missing the session expiry".to_string(),
    })?;
    let keystore = login.keystore.ok_or_else(|| DriveError::Integrity {
        message: "the server response is missing the key bundle".to_string(),
    })?;
    check_keystore_salt(&keystore, &salt)?;
    let _ = unlock_vault_with_kek(&keystore, &split.kek)?;
    Ok(TwoStepSignIn {
        session: Some(AuthSessionInfo {
            session_token,
            kek_b64: encode_b64(split.kek.as_bytes()),
            expires_at,
        }),
        two_step_required: false,
        challenge_token: None,
        challenge_expires_at: None,
    })
}

/// Finish signing in with an authenticator code or an unused backup code.
#[uniffi::export]
pub fn complete_two_step_sign_in(
    server_url: String,
    email: String,
    password: String,
    challenge_token: String,
    code: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    if password.is_empty() {
        return Err(invalid("password must not be empty"));
    }
    if challenge_token.trim().is_empty() {
        return Err(invalid("challenge_token must not be empty"));
    }
    let http = http_client(&base)?;
    let (split, salt) = challenge_split(&http, &base, &email, &password)?;
    let resp = http
        .post(format!("{base}/api/v1/auth/two-step/verify"))
        .json(&VerifyRequest {
            challenge_token: challenge_token.trim().to_string(),
            code,
        })
        .send()?;
    let auth: AuthResponseDto = check_response(resp)?.json()?;
    check_keystore_salt(&auth.keystore, &salt)?;
    let _ = unlock_vault_with_kek(&auth.keystore, &split.kek)?;
    Ok(AuthSessionInfo {
        session_token: auth.session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at: auth.expires_at,
    })
}

/// Recover with the recovery key and receive the notice explaining what changed, including when
/// two-step sign-in was turned off.
#[uniffi::export]
pub fn recover_account_with_notice(
    server_url: String,
    email: String,
    recovery_key: String,
    new_password: String,
) -> Result<RecoveryOutcome, DriveError> {
    let recovered =
        crate::account::recover_account_inner(server_url, email, recovery_key, new_password)?;
    Ok(RecoveryOutcome {
        session: recovered.session,
        two_step_disabled: recovered.two_step_disabled,
        notice: recovered.notice,
    })
}

pub(crate) fn fetch_status_internal(
    http: &Client,
    base: &ValidatedServerUrl,
    session_token: &str,
) -> Result<StatusDto, DriveError> {
    let resp = http
        .get(format!("{base}/api/v1/auth/two-step"))
        .bearer_auth(session_token)
        .send()?;
    Ok(check_response(resp)?.json()?)
}

/// One client for all calls here, which keeps its connections.
fn http_client(server: &ValidatedServerUrl) -> Result<Client, DriveError> {
    static CLIENT: Mutex<Option<(ValidatedServerUrl, Client)>> = Mutex::new(None);
    let mut kept = CLIENT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some((_, client)) = kept.as_ref().filter(|(known, _)| known == server) {
        return Ok(client.clone());
    }
    let client = crate::http_builder(server).timeout(REQUEST_TIMEOUT).build()?;
    *kept = Some((server.clone(), client.clone()));
    Ok(client)
}

fn invalid(message: &str) -> DriveError {
    DriveError::InvalidArgument {
        message: message.to_string(),
    }
}

fn check_session_token(token: &str) -> Result<(), DriveError> {
    if token.trim().is_empty() {
        return Err(invalid("session_token must not be empty"));
    }
    Ok(())
}

pub(crate) fn challenge_split(
    http: &Client,
    base: &ValidatedServerUrl,
    email: &str,
    password: &str,
) -> Result<(SplitAuthKeys, [u8; SALT_LEN]), DriveError> {
    let resp = http
        .post(format!("{base}/api/v1/auth/challenge"))
        .json(&ChallengeRequestDto {
            account_id: derive_account_id(email),
        })
        .send()?;
    let challenge: ChallengeResponseDto = check_response(resp)?.json()?;
    let salt_vec = decode_b64(&challenge.salt_b64)?;
    let salt: [u8; SALT_LEN] = salt_vec.try_into().map_err(|_| DriveError::Integrity {
        message: format!("auth challenge salt must be {SALT_LEN} bytes"),
    })?;
    let split = derive_split_auth_keys(email, password, &salt)?;
    Ok((split, salt))
}

fn check_keystore_salt(
    keystore: &crate::KeyStoreDto,
    salt: &[u8; SALT_LEN],
) -> Result<(), DriveError> {
    let returned = decode_b64(&keystore.salt_b64)?;
    if returned.as_slice() != salt.as_slice() {
        return Err(DriveError::Integrity {
            message: "auth challenge salt does not match the returned key bundle salt".to_string(),
        });
    }
    Ok(())
}

fn percent_encode(input: &str) -> String {
    let mut out = String::new();
    for byte in input.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            use std::fmt::Write as _;
            let _ = write!(&mut out, "%{byte:02X}");
        }
    }
    out
}

fn otpauth_uri(email: &str, secret_base32: &str) -> String {
    let issuer = "OpsDesk Drive";
    let label = format!("{issuer}:{email}");
    format!(
        "otpauth://totp/{}?secret={}&issuer={}&algorithm=SHA1&digits=6&period=30",
        percent_encode(&label),
        secret_base32,
        percent_encode(issuer)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn otpauth_uri_escapes_label_and_issuer() {
        let uri = otpauth_uri("alice@example.com", "ABCDEF");
        assert!(uri.starts_with("otpauth://totp/OpsDesk%20Drive%3Aalice%40example.com?"));
        assert!(uri.contains("secret=ABCDEF"));
        assert!(uri.contains("issuer=OpsDesk%20Drive"));
        assert!(uri.contains("algorithm=SHA1"));
        assert!(uri.contains("digits=6"));
        assert!(uri.contains("period=30"));
    }
}
