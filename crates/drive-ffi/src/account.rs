//! Recovery key, password change and the upgrade of a vault made before accounts existed. Each only
//! wraps the vault's existing keys again, on this device.

use std::time::Duration;

use drive_core::{
    decode_b64, derive_account_id, derive_split_auth_keys, encode_b64, encrypt_pq_secret_key,
    format_recovery_key, generate_recovery_key, generate_salt, parse_recovery_key,
    recovery_key_proof, unwrap_recovery_bundle, wrap_master_key_with_kek, wrap_recovery_bundle,
    EncryptedMasterKey, PqSecretKey, RecoveryBundle, SecretKey, SplitAuthKeys, SALT_LEN,
};
use reqwest::blocking::Client;
use serde::{Deserialize, Serialize};

use crate::{
    check_response, unlock_vault_legacy, unlock_vault_with_kek, validate_email,
    validate_server_url, AuthResponseDto, AuthSessionInfo, ChallengeRequestDto,
    ChallengeResponseDto, DriveError, KeyStoreDto, RegisterRequestDto, UnlockedVault,
    DEFAULT_KEYSTORE_ID,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Serialize)]
struct RewrappedVaultDto {
    salt_b64: String,
    auth_key_b64: String,
    master_key_salt_b64: String,
    wrapped_master_key_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    wrapped_pq_secret_key_b64: Option<String>,
}

#[derive(Serialize)]
struct SetRecoveryKeyDto {
    auth_key_b64: String,
    recovery_proof_b64: String,
    salt_b64: String,
    wrapped_master_key_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    wrapped_pq_secret_key_b64: Option<String>,
}

#[derive(Serialize)]
struct RecoveryStartDto {
    account_id: String,
    recovery_proof_b64: String,
}

#[derive(Deserialize)]
struct RecoveryBundleDto {
    salt_b64: String,
    wrapped_master_key_b64: String,
    #[serde(default)]
    wrapped_pq_secret_key_b64: Option<String>,
}

#[derive(Serialize)]
struct RecoveryFinishDto {
    account_id: String,
    recovery_proof_b64: String,
    vault: RewrappedVaultDto,
}

#[derive(Serialize)]
struct ChangePasswordDto {
    current_auth_key_b64: String,
    vault: RewrappedVaultDto,
}

/// Create a recovery key for the signed-in account and return it to be written down. It replaces an
/// earlier one and is shown only now: neither this device nor the server keeps it.
#[uniffi::export]
pub fn create_recovery_key(
    server_url: String,
    session_token: String,
    email: String,
    password: String,
) -> Result<String, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    let http = client()?;
    let (split, vault) = unlock(&http, &base, &session_token, &email, &password)?;

    let key = generate_recovery_key();
    let bundle = wrap_recovery_bundle(&key, &vault.master_key, pq_secret(&vault))?;
    let resp = http
        .put(format!("{base}/api/v1/auth/recovery-key"))
        .bearer_auth(&session_token)
        .json(&SetRecoveryKeyDto {
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
            recovery_proof_b64: encode_b64(&recovery_key_proof(&key)),
            salt_b64: encode_b64(&bundle.master.salt),
            wrapped_master_key_b64: encode_b64(&bundle.master.wrapped_key),
            wrapped_pq_secret_key_b64: bundle.wrapped_pq_secret_key.as_deref().map(encode_b64),
        })
        .send()?;
    check_response(resp)?;
    Ok(format_recovery_key(&key))
}

pub(crate) struct RecoveredAccount {
    pub(crate) session: AuthSessionInfo,
    pub(crate) two_step_disabled: bool,
    pub(crate) notice: String,
}

/// Set a new password with the recovery key and sign in. Signs out every other device.
#[uniffi::export]
pub fn recover_account(
    server_url: String,
    email: String,
    recovery_key: String,
    new_password: String,
) -> Result<AuthSessionInfo, DriveError> {
    Ok(recover_account_inner(server_url, email, recovery_key, new_password)?.session)
}

pub(crate) fn recover_account_inner(
    server_url: String,
    email: String,
    recovery_key: String,
    new_password: String,
) -> Result<RecoveredAccount, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_new_password(&new_password)?;
    let key = parse_recovery_key(&recovery_key).map_err(|_| DriveError::InvalidArgument {
        message: "that is not a valid recovery key; check it for typing mistakes".to_string(),
    })?;
    let account_id = derive_account_id(&email);
    let recovery_proof_b64 = encode_b64(&recovery_key_proof(&key));

    let http = client()?;
    let resp = http
        .post(format!("{base}/api/v1/auth/recovery/start"))
        .json(&RecoveryStartDto {
            account_id: account_id.clone(),
            recovery_proof_b64: recovery_proof_b64.clone(),
        })
        .send()?;
    let dto: RecoveryBundleDto = check_response(resp)?.json()?;
    let bundle = RecoveryBundle {
        master: EncryptedMasterKey {
            salt: decode_salt(&dto.salt_b64)?,
            wrapped_key: decode_b64(&dto.wrapped_master_key_b64)?,
        },
        wrapped_pq_secret_key: dto
            .wrapped_pq_secret_key_b64
            .as_deref()
            .map(decode_b64)
            .transpose()?,
    };
    let (master_key, pq_secret) = unwrap_recovery_bundle(&key, &bundle)?;

    let (split, vault) = rewrap(&email, &new_password, &master_key, pq_secret.as_ref())?;
    let resp = http
        .post(format!("{base}/api/v1/auth/recovery/finish"))
        .json(&RecoveryFinishDto {
            account_id,
            recovery_proof_b64,
            vault,
        })
        .send()?;
    let auth: AuthResponseDto = check_response(resp)?.json()?;
    let two_step_disabled = auth.two_step_disabled;
    let notice = auth.notice.clone().unwrap_or_else(|| {
        if two_step_disabled {
            "Password replaced and every other device signed out. Two-step sign-in was turned off \
             by this recovery; set it up again after signing in."
                .to_string()
        } else {
            "Password replaced and every other device signed out.".to_string()
        }
    });
    Ok(RecoveredAccount {
        session: signed_in(auth, &split)?,
        two_step_disabled,
        notice,
    })
}

/// Change the password. Signs out every other device; `session_token` stays valid, but its unlock
/// key changes to the returned one.
#[uniffi::export]
pub fn change_password(
    server_url: String,
    session_token: String,
    email: String,
    current_password: String,
    new_password: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_new_password(&new_password)?;
    let http = client()?;
    let (current, vault) = unlock(&http, &base, &session_token, &email, &current_password)?;
    let (split, rewrapped) = rewrap(&email, &new_password, &vault.master_key, pq_secret(&vault))?;
    let resp = http
        .post(format!("{base}/api/v1/auth/password"))
        .bearer_auth(&session_token)
        .json(&ChangePasswordDto {
            current_auth_key_b64: encode_b64(current.auth_key.as_bytes()),
            vault: rewrapped,
        })
        .send()?;
    // Reuse the existing session: signing in again would create a second device row.
    let resp = check_response(resp)?;
    if resp.status() == reqwest::StatusCode::NO_CONTENT {
        // A server from before the session was sent back.
        return crate::sign_in_account(base, email, new_password);
    }
    let auth: AuthResponseDto = resp.json()?;
    unlock_vault_with_kek(&auth.keystore, &split.kek)?;
    Ok(AuthSessionInfo {
        session_token: auth.session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at: auth.expires_at,
    })
}

/// Give a vault made before accounts existed an owner account, keeping its keys and files.
#[uniffi::export]
pub fn upgrade_vault(
    server_url: String,
    api_token: String,
    vault_password: String,
    email: String,
    new_password: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_new_password(&new_password)?;
    let http = client()?;
    let old = fetch_keystore(&http, &base, &api_token)?;
    let vault = unlock_vault_legacy(&old, &vault_password)?;
    let (split, rewrapped) = rewrap(&email, &new_password, &vault.master_key, pq_secret(&vault))?;
    let resp = http
        .post(format!("{base}/api/v1/auth/upgrade"))
        .bearer_auth(&api_token)
        .json(&RegisterRequestDto {
            account_id: derive_account_id(&email),
            salt_b64: rewrapped.salt_b64,
            auth_key_b64: rewrapped.auth_key_b64,
            keystore: KeyStoreDto {
                cipher_suite: old.cipher_suite,
                salt_b64: rewrapped.master_key_salt_b64,
                wrapped_master_key_b64: rewrapped.wrapped_master_key_b64,
                pq_public_key_b64: old.pq_public_key_b64,
                wrapped_pq_secret_key_b64: rewrapped.wrapped_pq_secret_key_b64,
            },
        })
        .send()?;
    signed_in(check_response(resp)?.json()?, &split)
}

fn client() -> Result<Client, DriveError> {
    Ok(crate::http_builder()
        .timeout(REQUEST_TIMEOUT)
        .build()?)
}

fn check_new_password(password: &str) -> Result<(), DriveError> {
    if password.len() < 8 {
        return Err(DriveError::InvalidArgument {
            message: "password must be at least 8 characters".to_string(),
        });
    }
    Ok(())
}

fn decode_salt(value: &str) -> Result<[u8; SALT_LEN], DriveError> {
    decode_b64(value)?.try_into().map_err(|_| DriveError::Integrity {
        message: format!("the server sent a salt that is not {SALT_LEN} bytes"),
    })
}

fn pq_secret(vault: &UnlockedVault) -> Option<&PqSecretKey> {
    vault.pq_keypair.as_ref().map(|pair| &pair.secret)
}

fn fetch_keystore(http: &Client, base: &str, token: &str) -> Result<KeyStoreDto, DriveError> {
    let resp = http
        .get(format!("{base}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}"))
        .bearer_auth(token)
        .send()?;
    Ok(check_response(resp)?.json()?)
}

/// Open the signed-in vault with its password.
fn unlock(
    http: &Client,
    base: &str,
    session_token: &str,
    email: &str,
    password: &str,
) -> Result<(SplitAuthKeys, UnlockedVault), DriveError> {
    let resp = http
        .post(format!("{base}/api/v1/auth/challenge"))
        .json(&ChallengeRequestDto {
            account_id: derive_account_id(email),
        })
        .send()?;
    let challenge: ChallengeResponseDto = check_response(resp)?.json()?;
    let split = derive_split_auth_keys(email, password, &decode_salt(&challenge.salt_b64)?)?;
    let vault = unlock_vault_with_kek(&fetch_keystore(http, base, session_token)?, &split.kek)?;
    Ok((split, vault))
}

/// Wrap the vault's keys under a new password.
fn rewrap(
    email: &str,
    password: &str,
    master_key: &SecretKey,
    pq_secret: Option<&PqSecretKey>,
) -> Result<(SplitAuthKeys, RewrappedVaultDto), DriveError> {
    let salt = generate_salt();
    let split = derive_split_auth_keys(email, password, &salt)?;
    let master = wrap_master_key_with_kek(&split.kek, salt, master_key)?;
    let pq = pq_secret
        .map(|key| encrypt_pq_secret_key(key, &split.kek))
        .transpose()?;
    let dto = RewrappedVaultDto {
        salt_b64: encode_b64(&salt),
        auth_key_b64: encode_b64(split.auth_key.as_bytes()),
        master_key_salt_b64: encode_b64(&master.salt),
        wrapped_master_key_b64: encode_b64(&master.wrapped_key),
        wrapped_pq_secret_key_b64: pq.as_deref().map(encode_b64),
    };
    Ok((split, dto))
}

fn signed_in(auth: AuthResponseDto, split: &SplitAuthKeys) -> Result<AuthSessionInfo, DriveError> {
    unlock_vault_with_kek(&auth.keystore, &split.kek)?;
    Ok(AuthSessionInfo {
        session_token: auth.session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at: auth.expires_at,
    })
}
