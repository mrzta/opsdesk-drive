//! What the admin of a server does for everybody else: letting them in, and looking after the server.
//!
//! The names and addresses of people are sealed with the admin's own key. The server knows how many
//! there are and how much each one stores, not who they are.

use drive_core::{
    decode_b64, decrypt_bytes_with_aad, encode_b64, encrypt_bytes_with_aad, pad_metadata,
    unpad_metadata, SecretKey,
};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use uuid::Uuid;

use super::{account, check_response, parse_uuid, DriveClient, DriveError, UnlockedVault};

const LABEL_AAD_CONTEXT: &str = "opsdesk-drive v1 person:";
const MAX_CHARS: usize = 200;

/// Somebody who was let in, or invited.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PersonSummary {
    pub person_id: String,
    /// `None` if it cannot be read with this vault's key.
    pub name: Option<String>,
    pub email: Option<String>,
    pub limit_bytes: Option<u64>,
    pub used_bytes: u64,
    pub file_count: u64,
    pub devices: u64,
    /// Times are in milliseconds since 1970.
    pub last_active_at: Option<i64>,
    pub created_at: i64,
    /// `None` while the invitation was not used.
    pub joined_at: Option<i64>,
    pub invite_expires_at: Option<i64>,
    pub paused: bool,
}

/// To be passed on to the person. The server keeps none of it, so it is only there now.
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct Invitation {
    pub person_id: String,
    pub starting_password: String,
    /// Opens the app on the device of whoever has it, who can then join.
    pub link: String,
    pub expires_at: i64,
}

impl std::fmt::Debug for Invitation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invitation").field("person_id", &self.person_id).finish_non_exhaustive()
    }
}

/// One day on the server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, uniffi::Record)]
pub struct ServerDay {
    /// Such as `2026-12-29`.
    pub day: String,
    pub requests: i64,
    pub uploaded_bytes: i64,
    pub downloaded_bytes: i64,
    pub failed_sign_ins: i64,
    /// `None` for a day when it was not measured.
    pub used_bytes: Option<i64>,
}

/// How the server is doing.
#[derive(Debug, Clone, PartialEq, Deserialize, uniffi::Record)]
pub struct ServerStats {
    pub server_version: Option<String>,
    pub uptime_seconds: u64,
    /// Without the admin.
    pub people: u64,
    pub invited: u64,
    pub admin_used_bytes: u64,
    pub used_bytes: u64,
    pub database_bytes: u64,
    pub disk_free_bytes: u64,
    pub disk_total_bytes: u64,
    pub memory_free_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    /// Over the last five minutes. As much as there are processors means that all are busy.
    pub load: Option<f64>,
    pub processors: u64,
    pub backups_on: bool,
    pub last_backup_at: Option<i64>,
    pub mail_ready: bool,
    /// Whether the server tells its owner of problems, by mail too. A server from before does not.
    #[serde(default)]
    pub warns: bool,
    /// Up to 30, the oldest first.
    pub days: Vec<ServerDay>,
}

/// How the server sends invitations and warnings. Its password never comes back from the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, uniffi::Record)]
pub struct MailSettings {
    pub host: String,
    pub port: u16,
    /// `tls` or `starttls`.
    pub security: String,
    pub username: String,
    pub sender: String,
    #[serde(default, skip_serializing)]
    pub has_password: bool,
    /// Where warnings about the server go. Without it, to the sender's own address.
    #[serde(default)]
    pub warn_to: Option<String>,
}

#[derive(Serialize)]
struct NewMailSettings {
    #[serde(flatten)]
    settings: MailSettings,
    password: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Label {
    name: String,
    #[serde(default)]
    email: Option<String>,
}

#[derive(Deserialize)]
struct PersonDto {
    id: Uuid,
    encrypted_label_b64: String,
    limit_bytes: Option<u64>,
    used_bytes: u64,
    file_count: u64,
    devices: u64,
    last_active_at: Option<i64>,
    created_at: i64,
    joined_at: Option<i64>,
    invite_expires_at: Option<i64>,
    paused: bool,
}

#[derive(Deserialize)]
struct InvitationDto {
    starting_password: String,
    expires_at: i64,
    #[serde(default)]
    takes_name: bool,
}

/// So that the server cannot show one person as another.
fn aad(id: Uuid) -> Vec<u8> {
    format!("{LABEL_AAD_CONTEXT}{id}").into_bytes()
}

fn clean(text: &str) -> String {
    text.trim().chars().filter(|c| !c.is_control()).take(MAX_CHARS).collect()
}

fn seal(key: &SecretKey, id: Uuid, name: &str, email: Option<&str>) -> Result<String, DriveError> {
    let label = Label {
        name: clean(name),
        email: email.map(clean).filter(|email| !email.is_empty()),
    };
    if label.name.is_empty() {
        return Err(DriveError::InvalidArgument { message: "type a name first".to_string() });
    }
    let json = serde_json::to_vec(&label)
        .map_err(|err| DriveError::InvalidArgument { message: err.to_string() })?;
    Ok(encode_b64(&encrypt_bytes_with_aad(key, &pad_metadata(&json)?, &aad(id))?))
}

fn open(vault: &UnlockedVault, id: Uuid, sealed_b64: &str) -> Option<Label> {
    let sealed = decode_b64(sealed_b64).ok()?;
    // Also what was sealed before the keys were replaced.
    let keys = std::iter::once(&vault.master_key)
        .chain(vault.older.iter().map(|older| &older.keys.master_key));
    keys.into_iter().find_map(|key| {
        let padded = decrypt_bytes_with_aad(key, &sealed, &aad(id)).ok()?;
        serde_json::from_slice(unpad_metadata(&padded).ok()?).ok()
    })
}

/// Whether this is written like a starting password, so that an app can ask the server about it before
/// taking it for somebody's own.
#[uniffi::export]
pub fn looks_like_starting_password(text: String) -> bool {
    let letters: Vec<char> = text.chars().filter(|c| !c.is_whitespace() && *c != '-').collect();
    letters.len() == 16 && letters.iter().all(|c| c.is_ascii_uppercase() || ('2'..='9').contains(c))
}

/// Take somebody off the server with all their files, for good. Needs the admin's password.
#[uniffi::export]
pub fn remove_person(
    server_url: String,
    session_token: String,
    username: String,
    password: String,
    person_id: String,
) -> Result<(), DriveError> {
    let id = parse_uuid(&person_id, "person_id")?;
    account::post_with_password(
        &server_url,
        &session_token,
        &username,
        &password,
        &format!("people/{id}/remove"),
    )
}

/// A username to start with, for somebody whom the admin calls `name`. Nothing if it has other letters than
/// those that every keyboard and system writes in the same way.
fn username_for(name: &str) -> Option<String> {
    let first = name.split_whitespace().next()?.to_lowercase();
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || "._-".contains(c);
    (first.len() <= 40 && first.chars().all(plain)).then_some(first)
}

impl DriveClient {
    fn ask<T: DeserializeOwned>(
        &self,
        request: reqwest::blocking::RequestBuilder,
    ) -> Result<T, DriveError> {
        Ok(check_response(self.with_auth(request).send()?)?.json()?)
    }

    fn tell(&self, request: reqwest::blocking::RequestBuilder) -> Result<(), DriveError> {
        check_response(self.with_auth(request).send()?).map(drop)
    }

    fn admin_url(&self, path: &str) -> String {
        format!("{}/api/v1/{path}", self.base_url)
    }

    fn invitation(&self, id: Uuid, name: Option<&str>, dto: InvitationDto) -> Invitation {
        // Behind the #, so that the server does not learn it.
        let name = name.filter(|_| dto.takes_name).and_then(username_for);
        let name = name.map(|name| format!("&name={name}")).unwrap_or_default();
        Invitation {
            person_id: id.to_string(),
            link: format!("{}/join#{}{name}", self.base_url, dto.starting_password),
            starting_password: dto.starting_password,
            expires_at: dto.expires_at,
        }
    }
}

#[uniffi::export]
impl DriveClient {
    /// Everybody besides the admin.
    pub fn list_people(&self) -> Result<Vec<PersonSummary>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let people: Vec<PersonDto> = self.get_json("people")?;
        Ok(people
            .into_iter()
            .map(|person| {
                let label = open(&vault, person.id, &person.encrypted_label_b64);
                let (name, email) = label.map(|label| (label.name, label.email)).unzip();
                PersonSummary {
                    person_id: person.id.to_string(),
                    name,
                    email: email.flatten(),
                    limit_bytes: person.limit_bytes,
                    used_bytes: person.used_bytes,
                    file_count: person.file_count,
                    devices: person.devices,
                    last_active_at: person.last_active_at,
                    created_at: person.created_at,
                    joined_at: person.joined_at,
                    invite_expires_at: person.invite_expires_at,
                    paused: person.paused,
                }
            })
            .collect())
    }

    /// Let somebody in.
    pub fn invite_person(
        &self,
        name: String,
        email: Option<String>,
        limit_bytes: Option<u64>,
    ) -> Result<Invitation, DriveError> {
        let id = Uuid::new_v4();
        let vault = self.fetch_and_unlock_vault()?;
        let label = seal(&vault.master_key, id, &name, email.as_deref())?;
        let request = self.http.post(self.admin_url("people")).json(&serde_json::json!({
            "id": id, "encrypted_label_b64": label, "limit_bytes": limit_bytes
        }));
        Ok(self.invitation(id, Some(&name), self.ask(request)?))
    }

    /// A new invitation for somebody who has not joined. The one before stops working.
    pub fn invite_again(&self, person_id: String) -> Result<Invitation, DriveError> {
        let id = parse_uuid(&person_id, "person_id")?;
        let dto = self.ask(self.http.post(self.admin_url(&format!("people/{id}/invite"))))?;
        // Without it, the person types a username.
        let people = self.list_people().unwrap_or_default();
        let name = people.into_iter().find(|person| person.person_id == id.to_string()).and_then(|person| person.name);
        Ok(self.invitation(id, name.as_deref(), dto))
    }

    /// Let the server send an invitation. It does not keep the address.
    pub fn email_invitation(&self, invitation: Invitation, email: String) -> Result<(), DriveError> {
        let id = parse_uuid(&invitation.person_id, "person_id")?;
        let request = self.http.post(self.admin_url(&format!("people/{id}/email")));
        self.tell(request.json(&serde_json::json!({
            "email": clean(&email), "starting_password": invitation.starting_password
        })))
    }

    /// Change what is known about somebody, how much they may store, and whether they may use it.
    pub fn change_person(
        &self,
        person_id: String,
        name: String,
        email: Option<String>,
        limit_bytes: Option<u64>,
        paused: bool,
    ) -> Result<(), DriveError> {
        let id = parse_uuid(&person_id, "person_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let label = seal(&vault.master_key, id, &name, email.as_deref())?;
        self.tell(self.http.put(self.admin_url(&format!("people/{id}"))).json(&serde_json::json!({
            "encrypted_label_b64": label, "limit_bytes": limit_bytes, "paused": paused
        })))
    }

    pub fn server_stats(&self) -> Result<ServerStats, DriveError> {
        self.get_json("server")
    }

    pub fn mail_settings(&self) -> Result<Option<MailSettings>, DriveError> {
        self.get_json("mail")
    }

    /// `password` is left out to keep the one that the server has.
    pub fn save_mail_settings(
        &self,
        settings: MailSettings,
        password: Option<String>,
    ) -> Result<(), DriveError> {
        self.tell(self.http.put(self.admin_url("mail")).json(&NewMailSettings { settings, password }))
    }

    pub fn forget_mail_settings(&self) -> Result<(), DriveError> {
        self.tell(self.http.delete(self.admin_url("mail")))
    }

    pub fn send_test_mail(&self, email: String) -> Result<(), DriveError> {
        let request = self.http.post(self.admin_url("mail/test"));
        self.tell(request.json(&serde_json::json!({ "email": clean(&email) })))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn starting_passwords_are_recognised() {
        for text in ["K7QF-92MD-WX4T-HB3N", " K7QF 92MD WX4T HB3N ", "K7QF92MDWX4THB3N"] {
            assert!(looks_like_starting_password(text.to_string()), "{text}");
        }
        for text in ["", "correct horse battery", "K7QF-92MD-WX4T-HB3", "K7QF-92MD-WX4T-HB31", "k7qf-92md-wx4t-hb3n"] {
            assert!(!looks_like_starting_password(text.to_string()), "{text}");
        }
    }

    #[test]
    fn names_belong_to_one_person() {
        let (key, id) = (drive_core::generate_key(), Uuid::new_v4());
        let sealed = decode_b64(&seal(&key, id, " Anna\n", Some("")).unwrap()).unwrap();
        assert!(decrypt_bytes_with_aad(&key, &sealed, &aad(id)).is_ok());
        assert!(decrypt_bytes_with_aad(&key, &sealed, &aad(Uuid::new_v4())).is_err());
        assert!(seal(&key, id, "  ", None).is_err());
    }
}
