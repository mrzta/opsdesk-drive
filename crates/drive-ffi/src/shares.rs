//! Public links: what the server is told about them, and what their owner keeps to hand them out again.

use drive_core::{decode_b64, encode_b64, open_link_secret, seal_link_secret, LinkSecret, SecretKey};
use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{check_response, parse_uuid, DriveClient, DriveError};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareCreateRequestDto {
    pub node_id: Uuid,
    pub encrypted_payload_b64: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ShareCreateResponseDto {
    pub id: Uuid,
    #[serde(default)]
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct SharePageUploadDto {
    pub encrypted_page_b64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShareResult {
    pub share_id: String,
    pub url: String,
    pub expires_at: Option<i64>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct ShareListEntryDto {
    pub id: Uuid,
    pub node_id: Uuid,
    pub created: i64,
    pub expires: Option<i64>,
    /// Not from a server before 1.1, nor for a link that was made with an app from before.
    #[serde(default)]
    pub owner_secret_b64: Option<String>,
    /// Only a server from 1.1 on says so.
    #[serde(default)]
    pub can_change: bool,
}

#[derive(Serialize)]
pub(crate) struct OwnerSecretDto {
    owner_secret_b64: String,
}

#[derive(Serialize)]
struct ExpiryDto {
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct ShareSummary {
    pub share_id: String,
    pub node_id: String,
    pub created: i64,
    pub expires: Option<i64>,
    /// The whole link, to hand it out again. None for a link whose owner kept nothing of it: one from an app
    /// or a server before 1.1.
    pub url: Option<String>,
    /// Whether it opens only with a password. Not known without `url`.
    pub has_password: bool,
    /// Whether the server can change when the link ends.
    pub can_change_end: bool,
}

/// What the owner keeps of a link, sealed with the vault's key, as the server stores it.
pub(crate) fn sealed_for_owner(
    key: &SecretKey,
    share_id: Uuid,
    node_id: Uuid,
    secret: &LinkSecret,
) -> Result<OwnerSecretDto, DriveError> {
    Ok(OwnerSecretDto { owner_secret_b64: encode_b64(&seal_link_secret(key, share_id, node_id, secret)?) })
}

/// Only what the vault's key of today sealed opens: after a lost device, the key that it knew says nothing.
fn opened(key: &SecretKey, entry: &ShareListEntryDto) -> Option<LinkSecret> {
    let sealed = decode_b64(entry.owner_secret_b64.as_deref()?).ok()?;
    open_link_secret(key, entry.id, entry.node_id, &sealed)
}

/// The links whose owner can hand them out again, for sealing them with a new key.
pub(crate) fn kept(listed: Vec<ShareListEntryDto>, key: &SecretKey) -> Vec<(Uuid, Uuid, LinkSecret)> {
    listed.iter().filter_map(|entry| Some((entry.id, entry.node_id, opened(key, entry)?))).collect()
}

impl DriveClient {
    pub(crate) fn link(&self, share_id: Uuid, fragment: &str) -> String {
        format!("{}/s/{share_id}#{fragment}", self.base_url)
    }

    /// Stores what is after the `#` with the link, sealed, so that its owner can copy it again later. The
    /// link works without it, so that a server from before, which has no place for it, is no failure.
    pub(crate) fn keep_link(&self, key: &SecretKey, share_id: Uuid, node_id: Uuid, secret: &LinkSecret) {
        let Ok(sealed) = sealed_for_owner(key, share_id, node_id, secret) else { return };
        let url = format!("{}/api/v1/shares/{share_id}/secret", self.base_url);
        let _ = self.with_auth(self.http.put(url)).json(&sealed).send();
    }
}

#[uniffi::export]
impl DriveClient {
    /// List active public shares.
    pub fn list_shares(&self) -> Result<Vec<ShareSummary>, DriveError> {
        let entries: Vec<ShareListEntryDto> = self.get_json("shares")?;
        let vault = match entries.iter().any(|entry| entry.owner_secret_b64.is_some()) {
            true => Some(self.fetch_and_unlock_vault()?),
            false => None,
        };
        Ok(entries
            .into_iter()
            .map(|entry| {
                let secret = vault.as_ref().and_then(|vault| opened(&vault.master_key, &entry));
                ShareSummary {
                    share_id: entry.id.to_string(),
                    node_id: entry.node_id.to_string(),
                    created: entry.created,
                    expires: entry.expires,
                    url: secret.as_ref().map(|secret| self.link(entry.id, &secret.fragment)),
                    has_password: secret.is_some_and(|secret| secret.password),
                    can_change_end: entry.can_change,
                }
            })
            .collect())
    }

    /// Change when a link ends, or let it never end. Returns the new end.
    pub fn change_share_end(&self, share_id: String, expires_at: Option<i64>) -> Result<Option<i64>, DriveError> {
        let id = parse_uuid(&share_id, "share_id")?;
        let url = format!("{}/api/v1/shares/{id}/expiry", self.base_url);
        let resp = self.with_auth(self.http.put(url)).json(&ExpiryDto { expires_at }).send()?;
        if resp.status() == StatusCode::NOT_FOUND {
            // A server from before has no such address, and says the same as for a link that is gone.
            let listed: Vec<ShareListEntryDto> = self.get_json("shares")?;
            if listed.iter().any(|entry| entry.id == id && !entry.can_change) {
                return Err(DriveError::InvalidArgument {
                    message: "your server is too old for this; update it first".to_string(),
                });
            }
        }
        Ok(check_response(resp)?.json::<ShareCreateResponseDto>()?.expires_at)
    }

    /// Give a link another password, or none. The password is part of how a link is sealed, so this makes a
    /// new link to the same item as it is now, with the same end, and turns the old one off: who had the
    /// old link needs the new one.
    pub fn change_share_password(
        &self,
        share_id: String,
        password: Option<String>,
    ) -> Result<ShareResult, DriveError> {
        let id = parse_uuid(&share_id, "share_id")?;
        let listed: Vec<ShareListEntryDto> = self.get_json("shares")?;
        let Some(old) = listed.into_iter().find(|entry| entry.id == id) else {
            return Err(DriveError::NotFound { message: format!("share {id} not found") });
        };
        let new = self.share_node(old.node_id.to_string(), old.expires, password.as_deref())?;
        if let Err(err) = self.revoke_share(share_id) {
            // Then nothing has changed, instead of there being two links.
            let _ = self.revoke_share(new.share_id);
            return Err(err);
        }
        Ok(new)
    }
}
