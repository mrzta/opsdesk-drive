//! Recovery key, password change and the upgrade of a vault made before accounts existed. Each only
//! wraps the vault's existing keys again, on this device.

use std::time::Duration;

use drive_core::{
    ValidatedServerUrl,
    decode_b64, derive_account_id, derive_split_auth_keys, encode_b64, encrypt_pq_secret_key,
    format_recovery_key, generate_key, generate_pq_keypair, generate_recovery_key, generate_salt, older_keys_for, parse_recovery_key,
    recovery_key_proof, seal_older_keys, unwrap_recovery_bundle, wrap_master_key_with_kek, wrap_recovery_bundle,
    EncryptedMasterKey, PqSecretKey, RecoveryBundle, SecretKey, SplitAuthKeys, NodeBinding, NodeKind, OlderKeys,
    PQ_CIPHER_SUITE, SALT_LEN,
};
use reqwest::blocking::{Client, Response};
use serde::{Deserialize, Serialize};

use uuid::Uuid;

use crate::{
    check_response, node_binding, parallel, shared_folders::folders_of, ChangesResponse, NodeResponse, NodeVersionDto, TrashItemDto,
    NODE_REQUEST_TIMEOUT,
    unlock_vault_legacy, unlock_vault_with_kek, validate_email,
    validate_server_url, AuthResponseDto, AuthSessionInfo, ChallengeRequestDto,
    ChallengeResponseDto, DriveError, KeyStoreDto, RegisterRequestDto, UnlockedVault, VaultKeys,
    DEFAULT_KEYSTORE_ID,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Clone, Serialize)]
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
    let http = client(&base)?;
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

    let http = client(&base)?;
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
    let http = client(&base)?;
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
        return crate::sign_in_account(server_url, email, new_password);
    }
    let auth: AuthResponseDto = resp.json()?;
    unlock_vault_with_kek(&auth.keystore, &split.kek)?;
    Ok(AuthSessionInfo {
        session_token: auth.session_token,
        kek_b64: encode_b64(split.kek.as_bytes()),
        expires_at: auth.expires_at,
    })
}

#[derive(Serialize)]
struct ReplaceKeysDto {
    current_auth_key_b64: String,
    vault: RewrappedVaultDto,
    cipher_suite: String,
    pq_public_key_b64: String,
    wrapped_older_keys_b64: String,
    seen_change: i64,
}

/// Other devices may be uploading at the same time.
const TRIES: u32 = 5;

/// An item, and its details as the server has them.
type StoredItem = (NodeBinding, Vec<u8>);

pub(crate) struct Everything {
    /// The newest change that was there before.
    pub(crate) latest: i64,
    /// Also those in the trash.
    items: Vec<StoredItem>,
    /// What replaced contents and names can still be restored.
    earlier: Vec<StoredItem>,
}

#[derive(Deserialize)]
struct KeptVersionDto {
    node_id: Uuid,
    version: i64,
    parent_id: Option<Uuid>,
    encrypted_meta_b64: String,
}

impl Everything {
    /// The keys that are replaced, in front of those that were before. They count for what is there now.
    pub(crate) fn sealed_with(&self, keys: VaultKeys, mut older: Vec<OlderKeys>) -> Vec<OlderKeys> {
        fn details(items: &[StoredItem]) -> impl Iterator<Item = (&NodeBinding, &[u8])> {
            items.iter().map(|(of, raw)| (of, &raw[..]))
        }
        for older in &mut older {
            older.complete(details(&self.earlier));
        }
        // What even older keys vouch for stays with those.
        let newer = |(of, raw): &(&NodeBinding, &[u8])| older_keys_for(&older, of, raw).is_none();
        let replaced = OlderKeys::new(keys, details(&self.items).filter(newer), details(&self.earlier).filter(newer));
        older.insert(0, replaced);
        older
    }
}

/// All that is stored in a drive. `get` asks for a path in it.
pub(crate) fn everything(get: impl Fn(&str) -> Result<Response, DriveError> + Sync) -> Result<Everything, DriveError> {
    let latest: ChangesResponse = get("sync/changes?since=0&limit=1")?.json()?;
    let live: Vec<NodeResponse> = get("nodes")?.json()?;
    let trash: Vec<TrashItemDto> = get("trash")?.json()?;
    let items = live
        .into_iter()
        .chain(trash.iter().map(TrashItemDto::to_node))
        .map(|node| Ok((node_binding(&node)?, decode_b64(&node.encrypted_meta_b64)?)))
        .collect::<Result<Vec<_>, DriveError>>()?;

    let binding = |node_id, version: i64, parent_id| NodeBinding {
        node_id,
        parent_id,
        version: u64::try_from(version).unwrap_or(0),
        // Only files have versions.
        kind: NodeKind::File,
    };
    let earlier = match get("versions") {
        Ok(kept) => kept
            .json::<Vec<KeptVersionDto>>()?
            .into_iter()
            .map(|kept| Ok((binding(kept.node_id, kept.version, kept.parent_id), decode_b64(&kept.encrypted_meta_b64)?)))
            .collect::<Result<_, DriveError>>()?,
        // A server from before 1.0.1, which has to be asked about each file.
        Err(DriveError::NotFound { .. }) => {
            let mut files = items.iter().map(|(of, _)| of).filter(|of| of.kind == NodeKind::File && of.version > 1);
            let mut earlier = Vec::new();
            parallel::in_order(
                parallel::CHUNKS,
                || Ok::<_, DriveError>(files.next().map(|of| of.node_id)),
                |id| match get(&format!("nodes/{id}/versions")) {
                    Ok(kept) => Ok((id, kept.json::<Vec<NodeVersionDto>>()?)),
                    Err(DriveError::NotFound { .. }) => Ok((id, Vec::new())),
                    Err(err) => Err(err),
                },
                |(id, kept)| {
                    for kept in kept {
                        let raw = decode_b64(&kept.encrypted_meta_b64)?;
                        earlier.push((binding(id, kept.version, kept.parent_id), raw));
                    }
                    Ok(())
                },
            )?;
            earlier
        }
        Err(err) => return Err(err),
    };
    Ok(Everything { latest: latest.latest_seq, items, earlier })
}

/// For when a device was lost. Gives the vault new keys and a new password and signs out every
/// other device, so that nothing the lost one knows opens what is stored from now on. Files stored
/// before keep the keys they had until they change.
///
/// `session_token` ends too, so that no other part of the app goes on with the old keys; use the
/// returned one. The recovery key stops working, because it holds the old keys.
#[uniffi::export]
pub fn replace_vault_keys(
    server_url: String,
    session_token: String,
    email: String,
    current_password: String,
    new_password: String,
) -> Result<AuthSessionInfo, DriveError> {
    let base = validate_server_url(&server_url)?;
    let email = validate_email(&email)?;
    check_new_password(&new_password)?;
    // With the old one, a server that kept the old keys could pass them off as the current ones.
    if new_password == current_password {
        return Err(DriveError::InvalidArgument {
            message: "choose a password that is different from the current one".to_string(),
        });
    }
    let http = client(&base)?;
    let (current, mut vault) = unlock(&http, &base, &session_token, &email, &current_password)?;
    // What the owner kept of their links is sealed with the key that goes. Without it the links work all the
    // same, so this is not worth failing for.
    let links = http
        .get(format!("{base}/api/v1/shares"))
        .bearer_auth(&session_token)
        .send()
        .map_err(DriveError::from)
        .and_then(check_response)
        .and_then(|listed| Ok(listed.json()?))
        .map(|listed| crate::shares::kept(listed, &vault.master_key))
        .unwrap_or_default();

    let master_key = generate_key();
    let pq = generate_pq_keypair();
    let (split, rewrapped) = rewrap(&email, &new_password, &master_key, Some(&pq.secret))?;
    let mut tries = 0;
    let resp = loop {
        let stored = everything(|path| {
            let req = http.get(format!("{base}/api/v1/{path}")).bearer_auth(&session_token);
            check_response(req.timeout(NODE_REQUEST_TIMEOUT).send()?)
        })?;
        // Those that the keys which go may still open. With a shared folder from later, somebody who has the lost
        // device and controls the server could pass off one of their own. Asked for after the number of the latest
        // change: one that was made of a folder in the drive since then leads to another try.
        let folders = http.get(format!("{base}/api/v1/shared-folders")).bearer_auth(&session_token).send()?;
        let folders = match folders.status() {
            reqwest::StatusCode::NOT_FOUND => Vec::new(),
            _ => folders_of(&vault, &check_response(folders)?.json::<Vec<serde_json::Value>>()?),
        };
        let UnlockedVault { keys, older, folder_key } = vault;
        let mut older = stored.sealed_with(keys, older);
        let replaced = older.remove(0).with_folders(folders);
        older.insert(0, replaced);
        let resp = http
            .post(format!("{base}/api/v1/auth/new-keys"))
            .bearer_auth(&session_token)
            .json(&ReplaceKeysDto {
                current_auth_key_b64: encode_b64(current.auth_key.as_bytes()),
                vault: rewrapped.clone(),
                cipher_suite: PQ_CIPHER_SUITE.to_string(),
                pq_public_key_b64: encode_b64(&pq.public.to_bytes()),
                wrapped_older_keys_b64: encode_b64(&seal_older_keys(&master_key, &older)?),
                seen_change: stored.latest,
            })
            .send()?;
        tries += 1;
        if resp.status() != reqwest::StatusCode::CONFLICT || tries == TRIES {
            break resp;
        }
        // Something was stored in between, which the list has to have too.
        let keys = older.remove(0).keys;
        vault = UnlockedVault { keys, older, folder_key };
    };
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(too_old());
    }
    let session = signed_in(check_response(resp)?.json()?, &split)?;
    for (share, node, secret) in links {
        if let Ok(sealed) = crate::shares::sealed_for_owner(&master_key, share, node, &secret) {
            let url = format!("{base}/api/v1/shares/{share}/secret");
            let _ = http.put(url).bearer_auth(&session.session_token).json(&sealed).send();
        }
    }
    Ok(session)
}

#[derive(Serialize)]
struct DeleteAccountDto {
    auth_key_b64: String,
}

/// Delete the account and everything stored with it from the server, for good.
#[uniffi::export]
pub fn delete_account(
    server_url: String,
    session_token: String,
    email: String,
    password: String,
) -> Result<(), DriveError> {
    post_with_password(&server_url, &session_token, &email, &password, "auth/delete-account")
}

/// Ask for something that needs the password as well as a session, and nothing else.
pub(crate) fn post_with_password(
    server_url: &str,
    session_token: &str,
    email: &str,
    password: &str,
    path: &str,
) -> Result<(), DriveError> {
    let base = validate_server_url(server_url)?;
    let email = validate_email(email)?;
    let http = client(&base)?;
    let (split, _) = unlock(&http, &base, session_token, &email, password)?;
    let resp = http
        .post(format!("{base}/api/v1/{path}"))
        .bearer_auth(session_token)
        .json(&DeleteAccountDto { auth_key_b64: encode_b64(split.auth_key.as_bytes()) })
        .send()?;
    if resp.status() == reqwest::StatusCode::NOT_FOUND {
        return Err(too_old());
    }
    check_response(resp)?;
    Ok(())
}

fn too_old() -> DriveError {
    DriveError::InvalidArgument {
        message: "your server is too old for this; update it first".to_string(),
    }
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
    let http = client(&base)?;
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
                wrapped_older_keys_b64: old.wrapped_older_keys_b64,
            },
            starting_password: None,
        })
        .send()?;
    signed_in(check_response(resp)?.json()?, &split)
}

fn client(server: &ValidatedServerUrl) -> Result<Client, DriveError> {
    Ok(crate::http_builder(server)
        .timeout(REQUEST_TIMEOUT)
        .build()?)
}

/// The one password that everything depends on: whoever gets hold of the server can guess at it for as
/// long as they like.
pub(crate) const SHORTEST_PASSWORD: usize = 12;

pub(crate) fn check_new_password(password: &str) -> Result<(), DriveError> {
    let refuse = |message: String| Err(DriveError::InvalidArgument { message });
    if password.chars().count() < SHORTEST_PASSWORD {
        return refuse(format!("use at least {SHORTEST_PASSWORD} characters, such as four random words"));
    }
    if password.chars().collect::<std::collections::HashSet<_>>().len() < 5 {
        return refuse("that is too easy to guess; use four random words, for example".to_string());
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

fn fetch_keystore(http: &Client, base: &ValidatedServerUrl, token: &str) -> Result<KeyStoreDto, DriveError> {
    let resp = http
        .get(format!("{base}/api/v1/keystore/{DEFAULT_KEYSTORE_ID}"))
        .bearer_auth(token)
        .send()?;
    Ok(check_response(resp)?.json()?)
}

/// Open the signed-in vault with its password.
fn unlock(
    http: &Client,
    base: &ValidatedServerUrl,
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
