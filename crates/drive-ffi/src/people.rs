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

/// What the server makes of itself or of one part. A word that this app does not know counts as
/// [`HealthState::Attention`], so that a newer server is never shown as fine by mistake.
#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HealthState {
    Good,
    /// Look at it soon.
    Attention,
    /// Something does not work.
    Trouble,
    /// Not set up.
    Off,
}

/// One thing the server checked. The texts are the server's own, in plain English.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HealthCheck {
    pub id: String,
    pub state: HealthState,
    pub title: String,
    pub detail: String,
}

/// What the test of a machine found when its copy of the server started. The words are the server's
/// verdict: one that this app does not know is shown without one.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct CopyMachine {
    /// `strong`, `medium` or `small`.
    pub strength: Option<String>,
    /// `fast` (as NVMe), `medium` (as an ordinary SSD) or `slow` (as a hard disk).
    pub disk: Option<String>,
    /// How long a small file takes until it is safe.
    pub disk_sync_ms: Option<f64>,
    pub disk_write_mb_s: Option<f64>,
    pub disk_read_mb_s: Option<f64>,
    /// How much all processors together can hash.
    pub processor_mb_s: Option<f64>,
    pub tested_at: Option<i64>,
}

/// One running copy of the server program. A normal server has one.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ServerCopy {
    pub id: String,
    pub name: Option<String>,
    pub state: HealthState,
    pub version: Option<String>,
    pub started_at: Option<i64>,
    pub seen_at: Option<i64>,
    /// The one that answered this request.
    pub answered_this: bool,
    /// The one that does the backups and the clean-up.
    pub on_duty: bool,
    pub processors: Option<u64>,
    /// Work waiting for the processors over five minutes.
    pub load: Option<f64>,
    pub memory_free_bytes: Option<u64>,
    pub memory_total_bytes: Option<u64>,
    /// What the server program itself uses.
    pub own_memory_bytes: Option<u64>,
    pub requests_now: Option<u64>,
    pub devices_waiting: Option<u64>,
    pub database_connections: Option<u64>,
    /// How much of the requests of the last minutes this copy answered. `None` with only one copy.
    pub share_percent: Option<f64>,
    /// `None` until the machine was tested.
    pub machine: Option<CopyMachine>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct DatabaseTable {
    pub name: String,
    pub size_bytes: Option<u64>,
    pub rows: Option<u64>,
}

/// A second database that follows the first.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct DatabaseStandby {
    pub name: String,
    pub in_step: Option<bool>,
    pub behind_bytes: Option<u64>,
    pub behind_seconds: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct DatabaseHealth {
    pub version: Option<String>,
    pub started_at: Option<i64>,
    pub size_bytes: Option<u64>,
    pub answer_ms: Option<f64>,
    pub connections: Option<u64>,
    pub connections_max: Option<u64>,
    pub from_memory_percent: Option<f64>,
    pub longest_query_seconds: Option<f64>,
    /// The largest first.
    pub tables: Vec<DatabaseTable>,
    pub standbys: Vec<DatabaseStandby>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct StorageHealth {
    /// Such as `folder`.
    pub kind: Option<String>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub used_bytes: Option<u64>,
    pub write_ms: Option<f64>,
    pub cleaned_at: Option<i64>,
    pub cleaned_bytes: Option<u64>,
    pub cleaning_failed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct BackupHealth {
    pub on: Option<bool>,
    pub running: Option<bool>,
    pub last_at: Option<i64>,
    pub last_seconds: Option<f64>,
    pub copies_kept: Option<u64>,
    pub oldest_at: Option<i64>,
    pub missing_pieces: Option<u64>,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
    pub last_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct UpdatesHealth {
    pub version: Option<String>,
    pub by_itself: Option<bool>,
    pub failed: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SignInsHealth {
    pub devices: Option<u64>,
    pub wrong_last_day: Option<u64>,
    pub waiting_addresses: Option<u64>,
}

/// What the server did in one step of time. Steps without any request are left out.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TrafficPoint {
    pub at: i64,
    pub requests: u64,
    /// Answers that the server could not give, not wrong passwords or missing files.
    pub failed: u64,
    pub slowest_ms: Option<f64>,
    pub average_ms: Option<f64>,
    pub uploaded_bytes: u64,
    pub downloaded_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct TrafficHealth {
    pub step_seconds: u64,
    /// The oldest first.
    pub points: Vec<TrafficPoint>,
}

/// Something that is wrong now.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HealthProblem {
    pub kind: String,
    pub text: String,
    pub detail: Option<String>,
    pub since: Option<i64>,
}

/// Something that happened on the server.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct HealthEvent {
    pub at: i64,
    pub kind: String,
    pub text: String,
    pub detail: Option<String>,
}

/// Everything the server tells its admin about how it is doing. The server decides what is good and
/// what is not; an app only shows it. Times are in milliseconds since 1970, sizes in bytes, and what the
/// server does not know or does not say is `None` or an empty list.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct ServerHealth {
    pub checked_at: Option<i64>,
    /// `None` if the server did not say: the worst of `checks` then.
    pub state: Option<HealthState>,
    pub checks: Vec<HealthCheck>,
    pub copies: Vec<ServerCopy>,
    pub database: Option<DatabaseHealth>,
    pub storage: Option<StorageHealth>,
    pub backup: Option<BackupHealth>,
    pub updates: Option<UpdatesHealth>,
    pub sign_ins: Option<SignInsHealth>,
    pub traffic: Option<TrafficHealth>,
    /// The oldest first.
    pub problems: Vec<HealthProblem>,
    /// The newest first.
    pub events: Vec<HealthEvent>,
}

/// Reading what the server says about its health. A newer server may say more, less, or something
/// in another way: whatever cannot be read counts as not said, and never spoils the rest.
mod health {
    use serde_json::Value;

    use super::*;

    /// More than any server sends. A broken one must not fill the page or the memory.
    const MAX_TEXT: usize = 400;
    const MAX_ROWS: usize = 64;
    const MAX_POINTS: usize = 2016;
    const MAX_EVENTS: usize = 200;

    fn text(from: &Value, key: &str) -> Option<String> {
        let said = from.get(key)?.as_str()?;
        let line: String = said.trim().chars().filter(|c| !c.is_control()).take(MAX_TEXT).collect();
        (!line.is_empty()).then_some(line)
    }

    fn number(from: &Value, key: &str) -> Option<f64> {
        from.get(key)?.as_f64().filter(|number| number.is_finite())
    }

    /// Never less than nothing.
    fn positive(from: &Value, key: &str) -> Option<f64> {
        number(from, key).filter(|number| *number >= 0.0)
    }

    fn count(from: &Value, key: &str) -> Option<u64> {
        let value = from.get(key)?;
        value.as_u64().or_else(|| positive(from, key).map(|number| number as u64))
    }

    fn time(from: &Value, key: &str) -> Option<i64> {
        let value = from.get(key)?;
        value.as_i64().or_else(|| number(from, key).map(|number| number as i64))
    }

    fn flag(from: &Value, key: &str) -> Option<bool> {
        from.get(key)?.as_bool()
    }

    fn state_word(word: Option<&Value>) -> HealthState {
        match word.and_then(Value::as_str) {
            Some("good") => HealthState::Good,
            Some("trouble") => HealthState::Trouble,
            Some("off") => HealthState::Off,
            _ => HealthState::Attention,
        }
    }

    fn rows<T>(from: &Value, key: &str, most: usize, read: fn(&Value) -> Option<T>) -> Vec<T> {
        let rows = from.get(key).and_then(Value::as_array);
        rows.into_iter().flatten().filter(|row| row.is_object()).filter_map(read).take(most).collect()
    }

    fn part<T>(from: &Value, key: &str, read: fn(&Value) -> T) -> Option<T> {
        from.get(key).filter(|part| part.is_object()).map(read)
    }

    fn check(from: &Value) -> Option<HealthCheck> {
        let (title, detail) = (text(from, "title"), text(from, "detail"));
        let id = text(from, "id").unwrap_or_default();
        // Nothing to show.
        (title.is_some() || detail.is_some()).then(|| HealthCheck {
            state: state_word(from.get("state")),
            title: title.unwrap_or_else(|| id.clone()),
            detail: detail.unwrap_or_default(),
            id,
        })
    }

    fn copy(from: &Value) -> Option<ServerCopy> {
        Some(ServerCopy {
            id: text(from, "id").or_else(|| text(from, "name"))?,
            name: text(from, "name"),
            state: state_word(from.get("state")),
            version: text(from, "version"),
            started_at: time(from, "started_at"),
            seen_at: time(from, "seen_at"),
            answered_this: flag(from, "answered_this").unwrap_or(false),
            on_duty: flag(from, "on_duty").unwrap_or(false),
            processors: count(from, "processors"),
            load: positive(from, "load"),
            memory_free_bytes: count(from, "memory_free_bytes"),
            memory_total_bytes: count(from, "memory_total_bytes"),
            own_memory_bytes: count(from, "own_memory_bytes"),
            requests_now: count(from, "requests_now"),
            devices_waiting: count(from, "devices_waiting"),
            database_connections: count(from, "database_connections"),
            share_percent: positive(from, "share_percent").map(|share| share.min(100.0)),
            machine: part(from, "machine", |machine| CopyMachine {
                strength: text(machine, "strength"),
                disk: text(machine, "disk"),
                disk_sync_ms: positive(machine, "disk_sync_ms"),
                disk_write_mb_s: positive(machine, "disk_write_mb_s"),
                disk_read_mb_s: positive(machine, "disk_read_mb_s"),
                processor_mb_s: positive(machine, "processor_mb_s"),
                tested_at: time(machine, "tested_at"),
            }),
        })
    }

    fn database(from: &Value) -> DatabaseHealth {
        DatabaseHealth {
            version: text(from, "version"),
            started_at: time(from, "started_at"),
            size_bytes: count(from, "size_bytes"),
            answer_ms: positive(from, "answer_ms"),
            connections: count(from, "connections"),
            connections_max: count(from, "connections_max"),
            from_memory_percent: positive(from, "from_memory_percent"),
            longest_query_seconds: positive(from, "longest_query_seconds"),
            tables: rows(from, "tables", MAX_ROWS, |table| {
                Some(DatabaseTable {
                    name: text(table, "name")?,
                    size_bytes: count(table, "size_bytes"),
                    rows: count(table, "rows"),
                })
            }),
            standbys: rows(from, "standbys", MAX_ROWS, |standby| {
                Some(DatabaseStandby {
                    name: text(standby, "name")?,
                    in_step: flag(standby, "in_step"),
                    behind_bytes: count(standby, "behind_bytes"),
                    behind_seconds: positive(standby, "behind_seconds"),
                })
            }),
        }
    }

    fn storage(from: &Value) -> StorageHealth {
        StorageHealth {
            kind: text(from, "kind"),
            free_bytes: count(from, "free_bytes"),
            total_bytes: count(from, "total_bytes"),
            used_bytes: count(from, "used_bytes"),
            write_ms: positive(from, "write_ms"),
            cleaned_at: time(from, "cleaned_at"),
            cleaned_bytes: count(from, "cleaned_bytes"),
            cleaning_failed: flag(from, "cleaning_failed"),
        }
    }

    fn backup(from: &Value) -> BackupHealth {
        BackupHealth {
            on: flag(from, "on"),
            running: flag(from, "running"),
            last_at: time(from, "last_at"),
            last_seconds: positive(from, "last_seconds"),
            copies_kept: count(from, "copies_kept"),
            oldest_at: time(from, "oldest_at"),
            missing_pieces: count(from, "missing_pieces"),
            free_bytes: count(from, "free_bytes"),
            total_bytes: count(from, "total_bytes"),
            last_error: text(from, "last_error"),
        }
    }

    fn traffic(from: &Value) -> TrafficHealth {
        TrafficHealth {
            step_seconds: count(from, "step_seconds").filter(|step| *step > 0).unwrap_or(300),
            points: rows(from, "points", MAX_POINTS, |point| {
                Some(TrafficPoint {
                    at: time(point, "at")?,
                    requests: count(point, "requests").unwrap_or(0),
                    failed: count(point, "failed").unwrap_or(0),
                    slowest_ms: positive(point, "slowest_ms"),
                    average_ms: positive(point, "average_ms"),
                    uploaded_bytes: count(point, "uploaded_bytes").unwrap_or(0),
                    downloaded_bytes: count(point, "downloaded_bytes").unwrap_or(0),
                })
            }),
        }
    }

    /// Nothing if this is not an answer about a server at all.
    pub(super) fn read(from: &Value) -> Option<ServerHealth> {
        from.is_object().then(|| ServerHealth {
            checked_at: time(from, "checked_at"),
            state: from.get("state").filter(|word| !word.is_null()).map(|word| state_word(Some(word))),
            checks: rows(from, "checks", MAX_ROWS, check),
            copies: rows(from, "copies", MAX_ROWS, copy),
            database: part(from, "database", database),
            storage: part(from, "storage", storage),
            backup: part(from, "backup", backup),
            updates: part(from, "updates", |updates| UpdatesHealth {
                version: text(updates, "version"),
                by_itself: flag(updates, "by_itself"),
                failed: flag(updates, "failed"),
            }),
            sign_ins: part(from, "sign_ins", |sign_ins| SignInsHealth {
                devices: count(sign_ins, "devices"),
                wrong_last_day: count(sign_ins, "wrong_last_day"),
                waiting_addresses: count(sign_ins, "waiting_addresses"),
            }),
            traffic: part(from, "traffic", traffic),
            problems: rows(from, "problems", MAX_ROWS, |problem| {
                Some(HealthProblem {
                    text: text(problem, "text")?,
                    kind: text(problem, "kind").unwrap_or_default(),
                    detail: text(problem, "detail"),
                    since: time(problem, "since"),
                })
            }),
            events: rows(from, "events", MAX_EVENTS, |event| {
                Some(HealthEvent {
                    at: time(event, "at")?,
                    text: text(event, "text")?,
                    kind: text(event, "kind").unwrap_or_default(),
                    detail: text(event, "detail"),
                })
            }),
        })
    }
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

    /// How the server is doing, in everything it checks. Nothing from a server from before it could
    /// tell: [`Self::server_stats`] is what there is to show then.
    pub fn server_health(&self) -> Result<Option<ServerHealth>, DriveError> {
        match self.get_json::<serde_json::Value>("server/health") {
            Ok(said) => Ok(health::read(&said)),
            Err(DriveError::NotFound { .. }) => Ok(None),
            Err(other) => Err(other),
        }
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

    /// The example of the agreement with the server, as it is written there.
    const EXAMPLE: &str = r#"
{
  "checked_at": 1798675200000,
  "state": "attention",
  "checks": [
    { "id": "copies",   "state": "good",      "title": "Server",      "detail": "All 3 copies are running." },
    { "id": "database", "state": "good",      "title": "Database",    "detail": "Answers in 0.4 ms." },
    { "id": "storage",  "state": "attention", "title": "Storage",     "detail": "4.1 GB of 80.0 GB are free." },
    { "id": "backup",   "state": "off",       "title": "Backup",      "detail": "There is none. If the disk breaks, everybody's files are gone." },
    { "id": "updates",  "state": "good",      "title": "Updates",     "detail": "v1.2.0 installs newer versions by itself." },
    { "id": "sign_ins", "state": "good",      "title": "Sign-ins",    "detail": "3 wrong passwords in the last 24 hours." },
    { "id": "requests", "state": "good",      "title": "Requests",    "detail": "None failed in the last hour." },
    { "id": "mail",     "state": "good",      "title": "Email",       "detail": "Warnings go out by email." }
  ],

  "copies": [
    {
      "id": "0b9f1c1e-5d0c-4c0e-9f43-0a4c2b7b7a01",
      "name": "drive-server-0",
      "state": "good",
      "version": "v1.2.0",
      "started_at": 1798600000000,
      "seen_at": 1798675195000,
      "answered_this": true,
      "on_duty": true,
      "processors": 4,
      "load": 0.35,
      "memory_free_bytes": 2147483648,
      "memory_total_bytes": 4294967296,
      "own_memory_bytes": 73400320,
      "requests_now": 3,
      "devices_waiting": 12,
      "database_connections": 6,
      "share_percent": 41.0,
      "machine": {
        "strength": "strong",
        "disk": "fast",
        "disk_sync_ms": 0.3,
        "disk_write_mb_s": 850.0,
        "disk_read_mb_s": 2100.0,
        "processor_mb_s": 5200.0,
        "tested_at": 1798600004000
      }
    }
  ],

  "database": {
    "version": "19.0",
    "started_at": 1798000000000,
    "size_bytes": 52428800,
    "answer_ms": 0.4,
    "connections": 9,
    "connections_max": 100,
    "from_memory_percent": 99.6,
    "longest_query_seconds": null,
    "tables": [ { "name": "nodes", "size_bytes": 9437184, "rows": 2449 } ],
    "standbys": [ { "name": "drive-db-2", "in_step": true, "behind_bytes": 0, "behind_seconds": 0.0 } ]
  },

  "storage": {
    "kind": "folder",
    "free_bytes": 4402341478,
    "total_bytes": 85899345920,
    "used_bytes": 7516192768,
    "write_ms": 2.1,
    "cleaned_at": 1798674000000,
    "cleaned_bytes": 1048576,
    "cleaning_failed": false
  },

  "backup": {
    "on": true,
    "running": false,
    "last_at": 1798650000000,
    "last_seconds": 41.5,
    "copies_kept": 14,
    "oldest_at": 1797400000000,
    "missing_pieces": 0,
    "free_bytes": 1099511627776,
    "total_bytes": 2199023255552,
    "last_error": null
  },

  "updates": { "version": "v1.2.0", "by_itself": true, "failed": false },

  "sign_ins": {
    "devices": 7,
    "wrong_last_day": 3,
    "waiting_addresses": 0
  },

  "traffic": {
    "step_seconds": 300,
    "points": [
      { "at": 1798588800000, "requests": 210, "failed": 0, "slowest_ms": 180, "average_ms": 6.2,
        "uploaded_bytes": 1048576, "downloaded_bytes": 8388608 }
    ]
  },

  "problems": [
    { "kind": "disk_full", "text": "The server's disk is nearly full.", "detail": "4.1 GB of 80.0 GB are free.",
      "since": 1798670000000 }
  ],

  "events": [
    { "at": 1798675000000, "kind": "backup_made", "text": "Backup made", "detail": "120 new file pieces." }
  ]
}
"#;

    /// A server that gives every request the same answer.
    fn answering(status: &'static str, body: &'static str) -> std::sync::Arc<DriveClient> {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for mut stream in listener.incoming().flatten() {
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    let mut byte = [0];
                    if stream.read(&mut byte).unwrap_or(0) == 0 {
                        break;
                    }
                    request.push(byte[0]);
                }
                assert!(request.starts_with(b"GET /api/v1/server/health "), "{}", String::from_utf8_lossy(&request));
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body.as_bytes()));
            }
        });
        DriveClient::new(address, None, "password".into()).unwrap()
    }

    fn health_of(body: &'static str) -> ServerHealth {
        answering("200 OK", body).server_health().unwrap().expect("a server that tells")
    }

    #[test]
    fn everything_the_server_says_about_its_health_is_read() {
        let health = health_of(EXAMPLE);
        assert_eq!(health.checked_at, Some(1_798_675_200_000));
        assert_eq!(health.state, Some(HealthState::Attention));

        let ids: Vec<&str> = health.checks.iter().map(|check| check.id.as_str()).collect();
        assert_eq!(ids, ["copies", "database", "storage", "backup", "updates", "sign_ins", "requests", "mail"]);
        let storage = &health.checks[2];
        assert_eq!((storage.state, storage.title.as_str()), (HealthState::Attention, "Storage"));
        assert_eq!(storage.detail, "4.1 GB of 80.0 GB are free.");
        assert_eq!(health.checks[3].state, HealthState::Off);

        assert_eq!(
            health.copies,
            [ServerCopy {
                id: "0b9f1c1e-5d0c-4c0e-9f43-0a4c2b7b7a01".into(),
                name: Some("drive-server-0".into()),
                state: HealthState::Good,
                version: Some("v1.2.0".into()),
                started_at: Some(1_798_600_000_000),
                seen_at: Some(1_798_675_195_000),
                answered_this: true,
                on_duty: true,
                processors: Some(4),
                load: Some(0.35),
                memory_free_bytes: Some(2_147_483_648),
                memory_total_bytes: Some(4_294_967_296),
                own_memory_bytes: Some(73_400_320),
                requests_now: Some(3),
                devices_waiting: Some(12),
                database_connections: Some(6),
                share_percent: Some(41.0),
                machine: Some(CopyMachine {
                    strength: Some("strong".into()),
                    disk: Some("fast".into()),
                    disk_sync_ms: Some(0.3),
                    disk_write_mb_s: Some(850.0),
                    disk_read_mb_s: Some(2100.0),
                    processor_mb_s: Some(5200.0),
                    tested_at: Some(1_798_600_004_000),
                }),
            }]
        );
        assert_eq!(
            health.database,
            Some(DatabaseHealth {
                version: Some("19.0".into()),
                started_at: Some(1_798_000_000_000),
                size_bytes: Some(52_428_800),
                answer_ms: Some(0.4),
                connections: Some(9),
                connections_max: Some(100),
                from_memory_percent: Some(99.6),
                longest_query_seconds: None,
                tables: vec![DatabaseTable { name: "nodes".into(), size_bytes: Some(9_437_184), rows: Some(2449) }],
                standbys: vec![DatabaseStandby {
                    name: "drive-db-2".into(),
                    in_step: Some(true),
                    behind_bytes: Some(0),
                    behind_seconds: Some(0.0),
                }],
            })
        );
        assert_eq!(
            health.storage,
            Some(StorageHealth {
                kind: Some("folder".into()),
                free_bytes: Some(4_402_341_478),
                total_bytes: Some(85_899_345_920),
                used_bytes: Some(7_516_192_768),
                write_ms: Some(2.1),
                cleaned_at: Some(1_798_674_000_000),
                cleaned_bytes: Some(1_048_576),
                cleaning_failed: Some(false),
            })
        );
        assert_eq!(
            health.backup,
            Some(BackupHealth {
                on: Some(true),
                running: Some(false),
                last_at: Some(1_798_650_000_000),
                last_seconds: Some(41.5),
                copies_kept: Some(14),
                oldest_at: Some(1_797_400_000_000),
                missing_pieces: Some(0),
                free_bytes: Some(1_099_511_627_776),
                total_bytes: Some(2_199_023_255_552),
                last_error: None,
            })
        );
        let updates = UpdatesHealth { version: Some("v1.2.0".into()), by_itself: Some(true), failed: Some(false) };
        assert_eq!(health.updates, Some(updates));
        let sign_ins = SignInsHealth { devices: Some(7), wrong_last_day: Some(3), waiting_addresses: Some(0) };
        assert_eq!(health.sign_ins, Some(sign_ins));
        assert_eq!(
            health.traffic,
            Some(TrafficHealth {
                step_seconds: 300,
                points: vec![TrafficPoint {
                    at: 1_798_588_800_000,
                    requests: 210,
                    failed: 0,
                    slowest_ms: Some(180.0),
                    average_ms: Some(6.2),
                    uploaded_bytes: 1_048_576,
                    downloaded_bytes: 8_388_608,
                }],
            })
        );
        assert_eq!(
            health.problems,
            [HealthProblem {
                kind: "disk_full".into(),
                text: "The server's disk is nearly full.".into(),
                detail: Some("4.1 GB of 80.0 GB are free.".into()),
                since: Some(1_798_670_000_000),
            }]
        );
        assert_eq!(
            health.events,
            [HealthEvent {
                at: 1_798_675_000_000,
                kind: "backup_made".into(),
                text: "Backup made".into(),
                detail: Some("120 new file pieces.".into()),
            }]
        );
    }

    #[test]
    fn a_server_that_says_nothing_is_read_as_knowing_nothing() {
        let health = health_of("{}");
        assert_eq!((health.checked_at, health.state), (None, None));
        assert!(health.checks.is_empty() && health.copies.is_empty());
        assert!(health.problems.is_empty() && health.events.is_empty());
        assert!(health.database.is_none() && health.storage.is_none() && health.backup.is_none());
        assert!(health.updates.is_none() && health.sign_ins.is_none() && health.traffic.is_none());

        // The parts are there, with nothing in them.
        let health = health_of(r#"{"state": null, "checks": null, "database": {}, "backup": {"on": null}, "traffic": {}}"#);
        assert_eq!(health.state, None);
        let database = health.database.unwrap();
        assert_eq!((database.version, database.size_bytes, database.answer_ms), (None, None, None));
        assert!(database.tables.is_empty() && database.standbys.is_empty());
        assert_eq!(health.backup.unwrap().on, None);
        let traffic = health.traffic.unwrap();
        assert_eq!((traffic.step_seconds, traffic.points.len()), (300, 0));
    }

    #[test]
    fn what_a_newer_server_says_differently_does_not_spoil_the_rest() {
        let health = health_of(
            r#"{
                "state": "on_fire",
                "from_the_future": {"anything": [1, 2, 3]},
                "checks": [
                    {"id": "moon", "state": "waning", "title": "Moon", "detail": "Not full.", "more": true},
                    {"id": "sun", "title": "Sun"},
                    {"id": "nothing_to_show", "state": "good"},
                    "not a check",
                    {"id": "database", "state": "trouble", "title": "Database", "detail": "Does not answer."}
                ],
                "copies": [
                    {"id": "a", "state": "resting", "processors": "many", "load": -1, "memory_free_bytes": 12.0,
                     "share_percent": 250, "machine": {"strength": "huge", "disk": null, "disk_sync_ms": "quick"}},
                    {"id": "b", "machine": null},
                    {"id": "c", "machine": "not tested"},
                    {"state": "good"}
                ],
                "storage": {"kind": "tape", "free_bytes": -5, "total_bytes": "a lot", "cleaning_failed": "no"},
                "sign_ins": [],
                "traffic": {"step_seconds": 0, "points": [{"requests": 5}, {"at": 1000, "requests": 2, "failed": null}]},
                "problems": [{"kind": "new_kind", "text": "Something\nnew."}, {"kind": "no_text"}],
                "events": [{"at": 5, "kind": "new_kind", "text": "It happened"}, {"kind": "started", "text": "No time"}]
            }"#,
        );
        assert_eq!(health.state, Some(HealthState::Attention));
        let checks: Vec<_> = health.checks.iter().map(|check| (check.id.as_str(), check.state)).collect();
        assert_eq!(
            checks,
            [("moon", HealthState::Attention), ("sun", HealthState::Attention), ("database", HealthState::Trouble)]
        );
        assert_eq!(health.checks[1].detail, "");

        assert_eq!(health.copies.len(), 3);
        let copy = &health.copies[0];
        // A word that is not known stays a word, and a share is never more than everything.
        assert_eq!(copy.share_percent, Some(100.0));
        let machine = copy.machine.as_ref().unwrap();
        assert_eq!((machine.strength.as_deref(), machine.disk.as_deref(), machine.disk_sync_ms), (Some("huge"), None, None));
        // Not tested yet.
        assert!(health.copies[1].machine.is_none() && health.copies[2].machine.is_none());
        assert_eq!(health.copies[1].share_percent, None);
        assert_eq!((copy.state, copy.processors, copy.load), (HealthState::Attention, None, None));
        assert_eq!((copy.memory_free_bytes, copy.answered_this, copy.on_duty), (Some(12), false, false));

        let storage = health.storage.unwrap();
        assert_eq!(storage.kind.as_deref(), Some("tape"));
        assert_eq!((storage.free_bytes, storage.total_bytes, storage.cleaning_failed), (None, None, None));
        assert!(health.sign_ins.is_none());

        let traffic = health.traffic.unwrap();
        assert_eq!((traffic.step_seconds, traffic.points.len()), (300, 1));
        assert_eq!((traffic.points[0].at, traffic.points[0].requests, traffic.points[0].failed), (1000, 2, 0));

        assert_eq!(health.problems.len(), 1);
        assert_eq!((health.problems[0].text.as_str(), health.problems[0].since), ("Somethingnew.", None));
        assert_eq!(health.events.len(), 1);
        assert_eq!(health.events[0].kind, "new_kind");
    }

    #[test]
    fn a_server_from_before_has_no_health_to_tell() {
        assert_eq!(answering("404 Not Found", "").server_health().unwrap(), None);
        // Not an answer about a server.
        assert_eq!(answering("200 OK", "[]").server_health().unwrap(), None);
        // Any other refusal is a refusal.
        let refused = answering("403 Forbidden", r#"{"error": "only for the admin"}"#).server_health();
        assert!(matches!(refused, Err(DriveError::Server { status: 403, .. })), "{refused:?}");
        let broken = answering("500 Internal Server Error", "").server_health();
        assert!(matches!(broken, Err(DriveError::Server { status: 500, .. })), "{broken:?}");
    }
}
