//! Folders that several people of one server share. Each is a drive of its own with a key of its own, which
//! every member keeps sealed with their own. [`DriveClient::open_shared_folder`] gives a client for it that does
//! everything that one for somebody's own drive does.
//!
//! Each member shares a key with the owner that nobody else has. It comes from the link that they joined with, and
//! the key of the folder is sealed with it. So when somebody is not in the folder any more, the owner's app can
//! give everybody else another key, and the server learns none. What was stored before then stays as it is, and
//! its keys are kept for it, see [`drive_core::older_keys`].
//!
//! Who is in the folder is not for the server to say. The owner's app keeps a sealed list of everybody whom it let
//! in, see [`drive_core::Guest`], and makes a new key for nobody else.

use std::{
    collections::{HashMap, HashSet},
    sync::{
        atomic::{AtomicBool, Ordering::SeqCst},
        Arc, Mutex,
    },
    thread,
    time::Duration,
};

use drive_core::{
    encode_b64, encrypt_pq_secret_key, generate_key, generate_pq_keypair, generate_salt, key_mark, open_folder_key,
    open_folder_name, open_guests, seal_folder_key, seal_folder_name, seal_guests, seal_older_keys,
    wrap_master_key_with_kek, FolderInvite, Guest, KeyMark, OlderKeys, SecretKey, PQ_CIPHER_SUITE,
};
use reqwest::{
    blocking::{RequestBuilder, Response},
    StatusCode,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{
    account::everything, check_response, names, parse_uuid, DriveClient, DriveError, KeyStoreDto, UnlockedVault,
    VaultAuthMode, VaultKeys, NODE_REQUEST_TIMEOUT,
};

pub(crate) const FOLDER_HEADER: &str = "x-opsdesk-folder";
/// Which of the folder's keys a request is made with.
pub(crate) const KEY_HEADER: &str = "x-opsdesk-folder-key";
/// The server's answer if that is not the newest one.
const KEY_REPLACED: u16 = 412;
const MOST_NAME_CHARS: usize = 100;
/// How often to look again if something is changed meanwhile.
const TRIES: u32 = 5;
const CHANGED: u16 = 409;
/// The server takes nothing for the folder at the moment, as its owner's app is making a new key. That is over soon,
/// and what was sent for an hour must not be for nothing.
const HELD: u16 = 503;
const ASK_AGAIN: Duration = Duration::from_secs(2);
const MOST_ASKED_AGAIN: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, uniffi::Enum)]
#[serde(rename_all = "lowercase")]
pub enum FolderRole {
    /// Only looks.
    Viewer,
    /// Adds, changes and moves to the trash.
    Editor,
    /// Also decides who is in it, and empties the trash.
    Owner,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct SharedFolder {
    pub folder_id: String,
    /// `None` if it cannot be opened with this account's key, which does not happen by itself.
    pub name: Option<String>,
    pub role: FolderRole,
    pub members: u64,
    /// Counts for the owner.
    pub used_bytes: u64,
    pub joined_at: i64,
    /// What its owner should know: somebody left, and the new key could not be made. It is tried again each time the
    /// folders are listed.
    pub problem: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FolderMember {
    /// Empty for somebody whom the server does not name any more.
    pub member_id: String,
    pub name: Option<String>,
    pub role: FolderRole,
    pub joined_at: i64,
    pub is_me: bool,
    /// What its owner should know, if the server says something else than the owner's own list.
    pub problem: Option<String>,
}

/// To pass on. It lets one person in, once.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct FolderInvitation {
    pub invite_id: String,
    pub link: String,
    pub role: FolderRole,
    pub expires_at: i64,
}

/// One that nobody has used yet. Its link is not known any more.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OpenFolderInvite {
    pub invite_id: String,
    pub role: FolderRole,
    pub expires_at: i64,
}

/// What an invitation is for, before somebody says yes.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct OfferedFolder {
    pub folder_id: String,
    pub name: String,
    pub role: FolderRole,
}

#[derive(Deserialize)]
struct FolderDto {
    id: Uuid,
    role: FolderRole,
    encrypted_name_b64: String,
    member_key_b64: String,
    sealed_key_b64: String,
    key: i64,
    guests_b64: Option<String>,
    named: Vec<String>,
    members: u64,
    used_bytes: u64,
    joined_at: i64,
}

#[derive(Deserialize)]
struct MemberDto {
    id: Uuid,
    role: FolderRole,
    encrypted_name_b64: String,
    joined_at: i64,
    is_me: bool,
}

#[derive(Deserialize)]
struct InviteDto {
    id: Uuid,
    role: FolderRole,
    expires_at: i64,
}

#[derive(Deserialize)]
struct OfferedDto {
    folder: Uuid,
    role: FolderRole,
    encrypted_name_b64: String,
    sealed_key_b64: String,
    key: i64,
}

#[derive(Deserialize)]
struct KeptMemberDto {
    id: Uuid,
    role: FolderRole,
    joined_at: i64,
    owners_copy_b64: String,
    owners_name_b64: String,
}

#[derive(Deserialize)]
struct KeptInviteDto {
    id: Uuid,
    role: FolderRole,
    expires_at: i64,
    owners_copy_b64: String,
}

#[derive(Deserialize)]
struct KeptKeysDto {
    key: i64,
    list: i64,
    guests_b64: String,
    members: Vec<KeptMemberDto>,
    invites: Vec<KeptInviteDto>,
}

#[derive(Serialize)]
struct NewKeyDto {
    id: Uuid,
    sealed_key_b64: String,
    owners_copy_b64: String,
    encrypted_name_b64: String,
}

/// The shared folder that a client is for.
pub(crate) struct Inside {
    pub(crate) id: Uuid,
    /// What only this member and the owner have, for opening each new key of the folder.
    member_key: SecretKey,
    /// The key of the folder, and which one it is.
    newest: Mutex<(SecretKey, i64)>,
    /// The server said that there is another by now.
    replaced: AtomicBool,
}

impl Inside {
    pub(crate) fn newest(&self) -> (SecretKey, i64) {
        names::lock(&self.newest).clone()
    }

    pub(crate) fn newest_key(&self) -> i64 {
        names::lock(&self.newest).1
    }

    pub(crate) fn was_replaced(&self) -> bool {
        self.replaced.load(SeqCst)
    }
}

/// A request that notices when a folder got another key.
pub(crate) struct Asked<'a> {
    pub(crate) builder: RequestBuilder,
    pub(crate) folder: Option<&'a Inside>,
}

impl Asked<'_> {
    pub(crate) fn json<T: Serialize + ?Sized>(self, body: &T) -> Self {
        Self { builder: self.builder.json(body), ..self }
    }

    pub(crate) fn timeout(self, timeout: std::time::Duration) -> Self {
        Self { builder: self.builder.timeout(timeout), ..self }
    }

    pub(crate) fn header(self, name: reqwest::header::HeaderName, value: &str) -> Self {
        Self { builder: self.builder.header(name, value), ..self }
    }

    pub(crate) fn body(self, body: Vec<u8>) -> Self {
        Self { builder: self.builder.body(body), ..self }
    }

    pub(crate) fn send(self) -> reqwest::Result<Response> {
        let Some(folder) = self.folder else { return self.builder.send() };
        let mut asked = 0;
        let answer = loop {
            asked += 1;
            let Some(again) = self.builder.try_clone() else { break self.builder.send()? };
            let answer = again.send()?;
            if answer.status() != HELD || asked == MOST_ASKED_AGAIN {
                break answer;
            }
            thread::sleep(ASK_AGAIN);
        };
        if answer.status() == KEY_REPLACED {
            folder.replaced.store(true, SeqCst);
        }
        Ok(answer)
    }
}

pub(crate) fn has_new_key() -> DriveError {
    DriveError::Server { status: KEY_REPLACED, message: "this shared folder just got a new key; try again".to_string() }
}

fn clean(name: &str) -> String {
    name.trim().chars().filter(|c| !c.is_control()).take(MOST_NAME_CHARS).collect()
}

fn seal_name(key: &SecretKey, what: &str, folder: Uuid, name: &str) -> Result<String, DriveError> {
    let name = clean(name);
    if name.is_empty() {
        return Err(DriveError::InvalidArgument { message: "type a name first".to_string() });
    }
    Ok(seal_folder_name(key, what, folder, &name)?)
}

/// Opens something that this account keeps of a folder, and says whether it was sealed with keys that it had before.
/// Those count only for the folders that there were when they were replaced.
fn kept_with<T>(vault: &UnlockedVault, folder: Uuid, open: impl Fn(&SecretKey) -> Option<T>) -> Option<(T, bool)> {
    if let Some(opened) = open(&vault.master_key) {
        return Some((opened, false));
    }
    let older = vault.older.iter().filter(|older| older.knew_folder(folder));
    older.map(|older| &older.keys.master_key).find_map(open).map(|opened| (opened, true))
}

/// The key that a member shares with the owner.
fn member_key(vault: &UnlockedVault, folder: Uuid, sealed: &str) -> Option<(SecretKey, bool)> {
    kept_with(vault, folder, |with| open_folder_key(with, "member-key", folder, sealed))
}

/// The ids of these folders, as the server lists them, that the vault has keys for.
pub(crate) fn folders_of(vault: &UnlockedVault, listed: &[serde_json::Value]) -> Vec<Uuid> {
    let id = |folder: &serde_json::Value| {
        let id = folder["id"].as_str()?.parse().ok()?;
        // As [`keys_of`] does it. What is missing here could never be opened again.
        let named = folder["named"].as_array().into_iter().flatten();
        let mut sealed = std::iter::once(&folder["member_key_b64"]).chain(named).filter_map(|one| one.as_str());
        sealed.any(|sealed| member_key(vault, id, sealed).is_some()).then_some(id)
    };
    listed.iter().filter_map(id).collect()
}

/// Who has the key of a folder, as its owner knows it, and what the server says about them.
struct Guestbook {
    /// Of the owner.
    own: Arc<UnlockedVault>,
    folder: FolderDto,
    mine: SecretKey,
    current: SecretKey,
    kept: KeptKeysDto,
    guests: Vec<Guest>,
}

impl Guestbook {
    /// The key that this member or invitation shares with the owner, if the owner let them in.
    fn guest(&self, owners_copy: &str) -> Option<SecretKey> {
        let (shared, _) = member_key(&self.own, self.folder.id, owners_copy)?;
        let mark = key_mark(&shared);
        self.guests.iter().any(|guest| guest.mark == mark).then_some(shared)
    }

    /// Only they and the owner can have sealed it.
    fn name(&self, shared: &SecretKey, member: &KeptMemberDto) -> Option<String> {
        let name = open_folder_name(shared, "name for the owner", self.folder.id, &member.owners_name_b64)?;
        Some(clean(&name)).filter(|name| !name.is_empty())
    }
}

struct Keys {
    member_key: SecretKey,
    /// It has to be sealed anew, with the key that this account has now.
    was_older: bool,
    /// Of the folder.
    key: SecretKey,
}

/// The owner has what opens it twice. After the server was restored from a backup, it can be that only the other one
/// is from a time that the own keys know of.
fn keys_of(vault: &UnlockedVault, folder: &FolderDto) -> Option<Keys> {
    let own = [(&folder.member_key_b64, false)].into_iter();
    own.chain(folder.named.iter().map(|copy| (copy, true))).find_map(|(sealed, is_other)| {
        let (member_key, was_older) = member_key(vault, folder.id, sealed)?;
        let key = open_folder_key(&member_key, "key", folder.id, &folder.sealed_key_b64)?;
        Some(Keys { member_key, was_older: was_older || is_other, key })
    })
}

fn read(code: &str) -> Result<FolderInvite, DriveError> {
    // The whole link will do too.
    let code = code.trim().rsplit('#').next().unwrap_or_default();
    FolderInvite::read(code).ok_or_else(|| DriveError::InvalidArgument {
        message: "this invitation is not complete; open the whole link again".to_string(),
    })
}

/// Whether this is the link or the code of an invitation to a shared folder.
#[uniffi::export]
pub fn is_folder_invitation(code: String) -> bool {
    read(&code).is_ok()
}

#[uniffi::export]
impl DriveClient {
    /// The shared folders that this account is in. None from a server that does not know them yet.
    pub fn list_shared_folders(&self) -> Result<Vec<SharedFolder>, DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let mut folders = self.shared_folders()?;
        let mut problems = HashMap::new();
        for folder in folders.iter().filter(|folder| folder.role == FolderRole::Owner) {
            // Somebody left, or a link ran out, who still knows the key.
            let problem = match differences(&vault, folder) {
                Ok(Differences { gone: false, .. }) => continue,
                Ok(_) => self.change_key(folder.id, &|_, _| false).err().map(|err| no_new_key(&err)),
                Err(err) => Some(format!("Something is wrong with this folder: {}.", reason(&err))),
            };
            problems.insert(folder.id, problem);
        }
        if problems.values().any(Option::is_none) {
            folders = self.shared_folders()?;
        }
        let mut problem = |folder: &FolderDto| {
            let strangers = folder.role == FolderRole::Owner && differences(&vault, folder).is_ok_and(|found| found.strangers);
            problems.remove(&folder.id).flatten().or_else(|| strangers.then(|| STRANGERS.to_string()))
        };
        Ok(folders
            .iter()
            .map(|folder| SharedFolder {
                folder_id: folder.id.to_string(),
                name: keys_of(&vault, folder)
                    .and_then(|Keys { key, .. }| open_folder_name(&key, "name", folder.id, &folder.encrypted_name_b64)),
                role: folder.role,
                members: folder.members,
                used_bytes: folder.used_bytes,
                joined_at: folder.joined_at,
                problem: problem(folder),
            })
            .collect())
    }

    /// Makes a new one, which only this account is in. `my_name` is what other members will see. Returns its id.
    pub fn create_shared_folder(&self, name: String, my_name: String) -> Result<String, DriveError> {
        Ok(self.make_folder(&name, &my_name, false)?.0.to_string())
    }

    /// A client for what is in the folder. Its files, versions, trash and changes are its own.
    pub fn open_shared_folder(&self, folder_id: String) -> Result<Arc<DriveClient>, DriveError> {
        let (folder, Keys { member_key, key, .. }) = self.shared_folder(&folder_id)?;
        let names = names::Names::default();
        // An older copy of it is noticed as one of the own drive is. The notes are told apart by the key.
        let history = names::lock(&self.names.history).clone();
        *names::lock(&names.history) = history;
        Ok(Arc::new(DriveClient {
            base_url: self.base_url.clone(),
            api_token: self.api_token.clone(),
            auth_mode: VaultAuthMode::SessionKek(key.clone()),
            http: self.http.clone(),
            vault_cache: Mutex::new(None),
            names,
            previews: Mutex::default(),
            folder: Some(Inside {
                id: folder.id,
                member_key,
                newest: Mutex::new((key, folder.key)),
                replaced: AtomicBool::new(false),
            }),
        }))
    }

    pub fn rename_shared_folder(&self, folder_id: String, name: String) -> Result<(), DriveError> {
        let (folder, Keys { key, .. }) = self.shared_folder(&folder_id)?;
        let body = serde_json::json!({
            "encrypted_name_b64": seal_name(&key, "name", folder.id, &name)?,
            "key": folder.key,
        });
        let url = self.folders_url(&format!("/{}", folder.id));
        check_response(self.with_auth(self.http.put(url)).json(&body).send()?)?;
        Ok(())
    }

    /// With everything in it, for everybody. Only the owner can.
    pub fn delete_shared_folder(&self, folder_id: String) -> Result<(), DriveError> {
        self.folders_delete(&format!("/{}", parse_uuid(&folder_id, "folder_id")?))
    }

    /// The owner sees everybody who has the key, from their own list, and what the server says about them. Others see
    /// what the server says.
    pub fn list_folder_members(&self, folder_id: String) -> Result<Vec<FolderMember>, DriveError> {
        let (folder, Keys { key, .. }) = self.shared_folder(&folder_id)?;
        if folder.role == FolderRole::Owner {
            return Ok(everybody(&self.guestbook(&folder_id)?));
        }
        let members: Vec<MemberDto> = self.get_json(&format!("shared-folders/{}/members", folder.id))?;
        Ok(members
            .into_iter()
            .map(|member| FolderMember {
                name: open_folder_name(&key, "member", folder.id, &member.encrypted_name_b64),
                member_id: member.id.to_string(),
                role: member.role,
                joined_at: member.joined_at,
                is_me: member.is_me,
                problem: None,
            })
            .collect())
    }

    pub fn change_folder_member(&self, folder_id: String, member_id: String, role: FolderRole) -> Result<(), DriveError> {
        let (folder, member) = (parse_uuid(&folder_id, "folder_id")?, parse_uuid(&member_id, "member_id")?);
        let url = self.folders_url(&format!("/{folder}/members/{member}"));
        check_response(self.with_auth(self.http.put(url)).json(&serde_json::json!({ "role": role })).send()?)?;
        Ok(())
    }

    /// Takes somebody out, or leaves if it is this account. From then on the server gives them nothing more, and
    /// what is stored later has keys that they never had. What they had on their devices, they may have copied.
    ///
    /// They are out and the folder has its new key, or there is an error and nothing happened. With `end_invites`, all
    /// open invitations end too, as one of them may be theirs.
    pub fn remove_folder_member(&self, folder_id: String, member_id: String, end_invites: bool) -> Result<(), DriveError> {
        let (folder, _) = self.shared_folder(&folder_id)?;
        let member = parse_uuid(&member_id, "member_id")?;
        if folder.role == FolderRole::Owner {
            return self.change_key(folder.id, &|id, is_invite| id == member || is_invite && end_invites);
        }
        self.folders_delete(&format!("/{}/members/{member}", folder.id))
    }

    /// A link that lets one person of this server in.
    pub fn invite_to_folder(&self, folder_id: String, role: FolderRole) -> Result<FolderInvitation, DriveError> {
        let invite = FolderInvite::generate();
        for round in 1.. {
            let Guestbook { own, folder, current, kept, mut guests, .. } = self.guestbook(&folder_id)?;
            guests.push(Guest { mark: key_mark(&invite.key()), name: None });
            let made = self.folders_post(
                &format!("/{}/invites", folder.id),
                &serde_json::json!({
                    "id": invite.id,
                    "role": role,
                    "proof": invite.proof(),
                    "owners_copy_b64": seal_folder_key(&own.master_key, "member-key", folder.id, &invite.key())?,
                    "sealed_key_b64": seal_folder_key(&invite.key(), "key", folder.id, &current)?,
                    "key": folder.key,
                    "guests_b64": seal_guests(&own.master_key, folder.id, &current, &guests)?,
                    "list": kept.list,
                }),
            );
            let made: InviteDto = match made {
                // Another device of the owner changed the list at the same moment.
                Err(err) if is_changed(&err) && round < TRIES => continue,
                made => made?.json()?,
            };
            return Ok(FolderInvitation {
                invite_id: made.id.to_string(),
                link: format!("{}/shared#{}", self.base_url, invite.encode()),
                role: made.role,
                expires_at: made.expires_at,
            });
        }
        unreachable!("it returns after the last try")
    }

    /// Only the owner can ask for them.
    pub fn list_folder_invites(&self, folder_id: String) -> Result<Vec<OpenFolderInvite>, DriveError> {
        let book = self.guestbook(&folder_id)?;
        let used: Vec<_> = book.kept.members.iter().filter_map(|member| book.guest(&member.owners_copy_b64)).collect();
        let made_here = book
            .kept
            .invites
            .iter()
            .filter(|invite| book.guest(&invite.owners_copy_b64).is_some_and(|shared| !used.contains(&shared)));
        let open = |invite: &KeptInviteDto| OpenFolderInvite {
            invite_id: invite.id.to_string(),
            role: invite.role,
            expires_at: invite.expires_at,
        };
        Ok(made_here.map(open).collect())
    }

    /// Whoever has the link may have looked at it, and knows the key of the folder then. So it gets a new one.
    pub fn take_back_folder_invite(&self, folder_id: String, invite_id: String) -> Result<(), DriveError> {
        let (folder, invite) = (parse_uuid(&folder_id, "folder_id")?, parse_uuid(&invite_id, "invite_id")?);
        self.change_key(folder, &|id, _| id == invite)
    }

    /// What the invitation is for. It is not used up by this.
    pub fn look_at_folder_invitation(&self, code: String) -> Result<OfferedFolder, DriveError> {
        let (offered, key) = self.offered(&read(&code)?)?;
        Ok(OfferedFolder {
            name: open_folder_name(&key, "name", offered.folder, &offered.encrypted_name_b64).ok_or_else(damaged)?,
            folder_id: offered.folder.to_string(),
            role: offered.role,
        })
    }

    /// Joins with it. `my_name` is what the other members will see. Returns the id of the folder.
    pub fn accept_folder_invitation(&self, code: String, my_name: String) -> Result<String, DriveError> {
        let invite = read(&code)?;
        let vault = self.fetch_and_unlock_vault()?;
        for tries in 1.. {
            let (offered, key) = self.offered(&invite)?;
            let joined = self.folders_post(
                "/join",
                &serde_json::json!({
                    "invite": invite.id,
                    "proof": invite.proof(),
                    "member_key_b64": seal_folder_key(&vault.master_key, "member-key", offered.folder, &invite.key())?,
                    "encrypted_member_b64": seal_name(&key, "member", offered.folder, &my_name)?,
                    "owners_name_b64": seal_name(&invite.key(), "name for the owner", offered.folder, &my_name)?,
                    "key": offered.key,
                }),
            );
            match joined {
                // Somebody else was taken out at the same moment.
                Err(DriveError::Server { status: KEY_REPLACED, .. }) if tries < TRIES => {}
                joined => return joined.map(|_| offered.folder.to_string()),
            }
        }
        unreachable!("it returns after the last try")
    }
}

/// The keys of a folder, new ones for it or for the first time.
struct New {
    /// What members have sealed.
    key: SecretKey,
    /// What is stored in it is sealed with these.
    keys: VaultKeys,
    keystore: KeyStoreDto,
}

fn new_keys(older: Option<Vec<OlderKeys>>) -> Result<New, DriveError> {
    let (key, master_key, pair) = (generate_key(), generate_key(), generate_pq_keypair());
    let wrapped = wrap_master_key_with_kek(&key, generate_salt(), &master_key)?;
    let older = older.map(|older| seal_older_keys(&master_key, &older)).transpose()?;
    let keystore = KeyStoreDto {
        cipher_suite: PQ_CIPHER_SUITE.to_string(),
        salt_b64: encode_b64(&wrapped.salt),
        wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
        pq_public_key_b64: Some(encode_b64(&pair.public.to_bytes())),
        wrapped_pq_secret_key_b64: Some(encode_b64(&encrypt_pq_secret_key(&pair.secret, &key)?)),
        wrapped_older_keys_b64: older.map(|older| encode_b64(&older)),
    };
    Ok(New { key, keys: VaultKeys { master_key, pq_keypair: Some(pair) }, keystore })
}

fn not_there() -> DriveError {
    DriveError::NotFound { message: "this shared folder is not there, or not for you any more".to_string() }
}

fn no_list() -> DriveError {
    DriveError::Integrity { message: "the server does not show the owner's own list of who is in this folder".to_string() }
}

fn is_changed(error: &DriveError) -> bool {
    matches!(error, DriveError::Server { status: CHANGED | KEY_REPLACED, .. })
}

/// Between the owner's own list and what the server says.
struct Differences {
    /// Somebody left or a link ran out.
    gone: bool,
    /// The server names somebody whom the owner did not let in.
    strangers: bool,
}

fn differences(vault: &UnlockedVault, folder: &FolderDto) -> Result<Differences, DriveError> {
    let Keys { key, .. } = keys_of(vault, folder).ok_or_else(no_key)?;
    let guests = guests_of(vault, folder.id, &key, folder.guests_b64.as_deref().unwrap_or_default())?;
    let mark = |copy: &String| member_key(vault, folder.id, copy).map(|(shared, _)| key_mark(&shared));
    let named: HashSet<Option<KeyMark>> = folder.named.iter().map(mark).collect();
    let is_guest = |mark: &Option<KeyMark>| guests.iter().any(|guest| Some(guest.mark) == *mark);
    Ok(Differences {
        gone: guests.iter().any(|guest| !named.contains(&Some(guest.mark))),
        // Or the same one twice.
        strangers: !named.iter().all(is_guest) || named.len() < folder.named.len(),
    })
}

fn guests_of(vault: &UnlockedVault, folder: Uuid, key: &SecretKey, sealed: &str) -> Result<Vec<Guest>, DriveError> {
    kept_with(vault, folder, |with| open_guests(with, folder, key, sealed)).map(|(guests, _)| guests).ok_or_else(no_list)
}

fn reason(error: &DriveError) -> String {
    match error {
        DriveError::Server { status: CHANGED | KEY_REPLACED, .. } => "files are being added without a break".to_string(),
        DriveError::Server { message, .. } | DriveError::Integrity { message } | DriveError::Network { message } => message.clone(),
        other => other.to_string(),
    }
}

/// For the owner.
fn no_new_key(error: &DriveError) -> String {
    format!(
        "Somebody left this folder or a link ran out, and the folder could not get its new key yet: {}. It is tried \
         again each time you look here.",
        reason(error)
    )
}

/// Everybody who has the key, and everybody else whom the server names.
fn everybody(book: &Guestbook) -> Vec<FolderMember> {
    let mut named: Vec<KeyMark> = Vec::new();
    let mut all: Vec<FolderMember> = Vec::new();
    for member in &book.kept.members {
        let shared = book.guest(&member.owners_copy_b64).filter(|shared| !named.contains(&key_mark(shared)));
        named.extend(shared.as_ref().map(key_mark));
        all.push(FolderMember {
            member_id: member.id.to_string(),
            name: shared.as_ref().and_then(|shared| book.name(shared, member)),
            role: member.role,
            joined_at: member.joined_at,
            is_me: shared.as_ref() == Some(&book.mine),
            problem: shared.is_none().then(|| NOT_INVITED.to_string()),
        });
    }
    for invite in &book.kept.invites {
        // One that was used is somebody by now, and no invitation any more.
        match book.guest(&invite.owners_copy_b64).filter(|shared| !named.contains(&key_mark(shared))) {
            Some(shared) => named.push(key_mark(&shared)),
            None => all.push(somebody(None, NOT_INVITED)),
        }
    }
    let gone = book.guests.iter().filter(|guest| !named.contains(&guest.mark));
    all.extend(gone.map(|guest| somebody(guest.name.clone(), LEFT)));
    all
}

const STRANGERS: &str =
    "The server lists somebody in this folder whom you did not invite. This app gives them no key. Look at who is in it.";
const NOT_INVITED: &str = "You did not invite them, but the server lists them. This app gives them no key.";
const LEFT: &str = "Not in this folder any more, which still has the key that they know.";

/// Of whom the server says nothing more, or nothing that counts.
fn somebody(name: Option<String>, problem: &str) -> FolderMember {
    let (member_id, role) = (String::new(), FolderRole::Viewer);
    FolderMember { member_id, name, role, joined_at: 0, is_me: false, problem: Some(problem.to_string()) }
}

fn no_key() -> DriveError {
    DriveError::Integrity { message: "the key of this shared folder cannot be opened".to_string() }
}

fn not_done() -> DriveError {
    DriveError::Integrity {
        message: "the server says that the folder has a new key, but goes on with the one from before; nothing that you \
                  asked for happened"
            .to_string(),
    }
}

fn damaged() -> DriveError {
    DriveError::Integrity { message: "this invitation does not open the folder it is for".to_string() }
}

impl DriveClient {
    /// The new folder and its keys. One that is made `from_existing` stays hidden until it is finished.
    pub(crate) fn make_folder(&self, name: &str, my_name: &str, from_existing: bool) -> Result<(Uuid, VaultKeys), DriveError> {
        let vault = self.fetch_and_unlock_vault()?;
        let (id, member_key) = (Uuid::new_v4(), generate_key());
        let New { key, keys, keystore } = new_keys(None)?;
        self.folders_post(
            "",
            &serde_json::json!({
                "id": id,
                "encrypted_name_b64": seal_name(&key, "name", id, name)?,
                "member_key_b64": seal_folder_key(&vault.master_key, "member-key", id, &member_key)?,
                "sealed_key_b64": seal_folder_key(&member_key, "key", id, &key)?,
                "encrypted_member_b64": seal_name(&key, "member", id, my_name)?,
                "owners_name_b64": seal_name(&member_key, "name for the owner", id, my_name)?,
                "guests_b64": seal_guests(&vault.master_key, id, &key, &[
                    Guest { mark: key_mark(&member_key), name: Some(clean(my_name)) },
                ])?,
                "keystore": keystore,
                "from_existing": from_existing,
            }),
        )?;
        Ok((id, keys))
    }

    /// Runs something in a shared folder, and once more if the folder got another key meanwhile.
    pub(crate) fn with_newest_key<T>(&self, run: impl Fn() -> Result<T, DriveError>) -> Result<T, DriveError> {
        match (run(), &self.folder) {
            (Err(DriveError::Server { status: KEY_REPLACED, .. }), Some(folder)) => {
                self.open_again(folder)?;
                run()
            }
            (done, _) => done,
        }
    }

    /// Fetches the newest key of the folder that this client is for.
    pub(crate) fn open_again(&self, folder: &Inside) -> Result<(), DriveError> {
        let before = folder.newest_key();
        let there = self.shared_folders()?.into_iter().find(|there| there.id == folder.id).ok_or_else(not_there)?;
        let key = open_folder_key(&folder.member_key, "key", folder.id, &there.sealed_key_b64).ok_or_else(no_key)?;
        // Both or neither, for whoever looks at the vault.
        let mut vault = names::lock(&self.vault_cache);
        let mut newest = names::lock(&folder.newest);
        // Another thread may have been faster, and seen an even newer one. If not, the server went back, which whoever
        // opens the folder with the older key finds out.
        if there.key > newest.1 || there.key != before && newest.1 == before {
            *newest = (key, there.key);
            *vault = None;
        }
        folder.replaced.store(false, SeqCst);
        Ok(())
    }

    /// Whether the folder that the vault is of has no newer key that this client knows of.
    pub(crate) fn is_newest(&self, vault: &UnlockedVault) -> bool {
        vault.folder_key == self.folder.as_ref().map(Inside::newest_key)
    }

    /// Whether it opened its shared folder with this key.
    fn has_key(&self, key: &SecretKey, number: i64) -> bool {
        self.folder.as_ref().is_some_and(|inside| inside.newest() == (key.clone(), number))
    }

    fn guestbook(&self, id: &str) -> Result<Guestbook, DriveError> {
        let own = self.fetch_and_unlock_vault()?;
        for round in 1.. {
            let (folder, Keys { member_key: mine, key: current, .. }) = self.shared_folder(id)?;
            let kept: KeptKeysDto = self.get_json(&format!("shared-folders/{}/keys", folder.id))?;
            if kept.key != folder.key && round < TRIES {
                continue;
            }
            let guests = guests_of(&own, folder.id, &current, &kept.guests_b64)?;
            // The list goes with the key. A server could show both as they were before somebody was taken out, and
            // something newer to whoever looks for that.
            let inside = self.open_shared_folder(folder.id.to_string())?;
            inside.refuse_older_copy(None)?;
            if !inside.has_key(&current, folder.key) {
                if round < TRIES {
                    continue;
                }
                return Err(has_new_key());
            }
            return Ok(Guestbook { own, folder, mine, current, kept, guests });
        }
        unreachable!("it returns after the last try")
    }

    /// Gives the folder another key and everybody who stays in it that key. `goes` says which members and, with true,
    /// which invitations end with this, in the same step.
    ///
    /// Who stays is up to the owner's own list. Whomever else the server names gets nothing.
    fn change_key(&self, id: Uuid, goes: &dyn Fn(Uuid, bool) -> bool) -> Result<(), DriveError> {
        let hold = self.folders_url(&format!("/{id}/hold"));
        let mut is_held = false;
        for round in 1.. {
            match self.try_to_change_key(id, goes) {
                // Something was stored in between, or somebody joined. Now the folder has to stay as it is for a moment,
                // or somebody who adds files all the time could not be taken out.
                Err(err) if is_changed(&err) && round < TRIES => {
                    is_held = self.with_auth(self.http.post(&hold)).send().is_ok_and(|answer| answer.status().is_success());
                }
                done => {
                    if done.is_err() && is_held {
                        // By itself, this takes a few minutes.
                        let _ = self.with_auth(self.http.delete(&hold)).send();
                    }
                    return done;
                }
            }
        }
        unreachable!("it returns after the last try")
    }

    fn try_to_change_key(&self, id: Uuid, goes: &dyn Fn(Uuid, bool) -> bool) -> Result<(), DriveError> {
        let book = self.guestbook(&id.to_string())?;
        let Guestbook { own, folder, mine, current, kept, .. } = &book;
        let name = open_folder_name(current, "name", id, &folder.encrypted_name_b64).ok_or_else(no_key)?;

        // All that is stored now, which the keys that go still have to open.
        let inside = self.open_shared_folder(id.to_string())?;
        let vault = inside.fetch_and_unlock_vault()?;
        // These keys go along to everybody who stays. They must not be older than what the list was checked with.
        inside.refuse_older_copy(None)?;
        let stored = everything(|path| {
            let url = format!("{}/api/v1/{path}", inside.base_url);
            check_response(inside.with_auth(inside.http.get(url)).timeout(NODE_REQUEST_TIMEOUT).send()?)
        })?;
        if !inside.is_newest(&vault) || !inside.has_key(current, folder.key) {
            return Err(has_new_key());
        }
        drop(inside);
        let UnlockedVault { keys, older, .. } = Arc::into_inner(vault).expect("nobody else has this client");
        let replaced = older.len() + 1;
        let New { key, keys: new, keystore } = new_keys(Some(stored.sealed_with(keys, older)))?;

        let named = kept.members.iter().map(|one| (one.id, &one.owners_copy_b64, Some(one)));
        let named: Vec<_> = named.chain(kept.invites.iter().map(|one| (one.id, &one.owners_copy_b64, None))).collect();
        // By their key as well, which another name from the server does not change.
        let going: Vec<KeyMark> = named
            .iter()
            .filter(|(id, _, member)| goes(*id, member.is_none()))
            .filter_map(|(_, owners_copy, _)| book.guest(owners_copy).as_ref().map(key_mark))
            .collect();
        if going.contains(&key_mark(mine)) {
            return Err(DriveError::InvalidArgument { message: "the owner cannot leave the folder, only delete it".to_string() });
        }
        let (mut members, mut invites, mut out, mut guests) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for (one, owners_copy, member) in named {
            let is_out = |mark: &KeyMark| going.contains(mark) || guests.iter().any(|guest: &Guest| guest.mark == *mark);
            let Some(shared) = book.guest(owners_copy).filter(|shared| !is_out(&key_mark(shared))) else {
                out.push(one);
                continue;
            };
            // Nobody can stop this with a name that says nothing.
            let name = member.map(|member| book.name(&shared, member).unwrap_or_else(|| "?".to_string()));
            let sealed = NewKeyDto {
                id: one,
                sealed_key_b64: seal_folder_key(&shared, "key", id, &key)?,
                // Anew, in case the owner's own keys were replaced since.
                owners_copy_b64: seal_folder_key(&own.master_key, "member-key", id, &shared)?,
                encrypted_name_b64: name.as_ref().map_or(Ok(String::new()), |name| seal_name(&key, "member", id, name))?,
            };
            if member.is_some() { members.push(sealed) } else { invites.push(sealed) }
            guests.push(Guest { mark: key_mark(&shared), name });
        }
        // The owner has to be able to open the folder afterwards.
        if !guests.iter().any(|guest| guest.mark == key_mark(mine)) {
            return Err(no_key());
        }
        let body = serde_json::json!({
            "key": folder.key,
            "list": kept.list,
            "seen_change": stored.latest,
            "keystore": keystore,
            "encrypted_name_b64": seal_name(&key, "name", id, &name)?,
            "members": members,
            "invites": invites,
            "out": out,
            "guests_b64": seal_guests(&own.master_key, id, &key, &guests)?,
        });
        let url = self.folders_url(&format!("/{id}/keys"));
        let sent = self.with_auth(self.http.post(url)).json(&body).timeout(NODE_REQUEST_TIMEOUT).send();
        let sent = sent.map_err(DriveError::from).and_then(check_response);
        if let Err(err) = &sent
            && is_changed(err)
        {
            return sent.map(drop);
        }

        // What the server answers proves nothing. The folder has to open with the new key, and with no other.
        let (now, Keys { key: there, .. }) = self.shared_folder(&id.to_string())?;
        if now.key > folder.key + 1 {
            // Another device of the owner was at it right after this.
            return Err(has_new_key());
        }
        if there != key || now.key != folder.key + 1 {
            return Err(sent.err().unwrap_or_else(not_done));
        }
        let inside = self.open_shared_folder(id.to_string())?;
        let vault = inside.fetch_and_unlock_vault()?;
        if vault.master_key != new.master_key || vault.older.len() != replaced {
            return Err(not_done());
        }
        inside.note_keys(&vault)
    }

    /// Whether the folder is there for this account.
    pub(crate) fn has_folder(&self, id: Uuid) -> Result<bool, DriveError> {
        Ok(self.shared_folders()?.iter().any(|folder| folder.id == id))
    }

    pub(crate) fn folders_url(&self, rest: &str) -> String {
        format!("{}/api/v1/shared-folders{rest}", self.base_url)
    }

    pub(crate) fn folders_post(&self, rest: &str, body: &serde_json::Value) -> Result<reqwest::blocking::Response, DriveError> {
        check_response(self.with_auth(self.http.post(self.folders_url(rest))).json(body).send()?)
    }

    pub(crate) fn folders_delete(&self, rest: &str) -> Result<(), DriveError> {
        check_response(self.with_auth(self.http.delete(self.folders_url(rest))).send()?)?;
        Ok(())
    }

    fn shared_folders(&self) -> Result<Vec<FolderDto>, DriveError> {
        let response = self.with_auth(self.http.get(self.folders_url(""))).send()?;
        if response.status() == StatusCode::NOT_FOUND {
            return Ok(Vec::new());
        }
        Ok(check_response(response)?.json()?)
    }

    fn shared_folder(&self, id: &str) -> Result<(FolderDto, Keys), DriveError> {
        let id = parse_uuid(id, "folder_id")?;
        let vault = self.fetch_and_unlock_vault()?;
        let folder = self.shared_folders()?.into_iter().find(|folder| folder.id == id);
        let folder = folder.ok_or_else(not_there)?;
        let keys = keys_of(&vault, &folder).ok_or_else(no_key)?;
        if keys.was_older {
            // A lost device was locked out since. Its old keys must not be what opens this for ever.
            let body = serde_json::json!({ "member_key_b64": seal_folder_key(&vault.master_key, "member-key", id, &keys.member_key)? });
            let url = self.folders_url(&format!("/{id}/key"));
            check_response(self.with_auth(self.http.put(url)).json(&body).send()?)?;
        }
        Ok((folder, keys))
    }

    fn offered(&self, invite: &FolderInvite) -> Result<(OfferedDto, SecretKey), DriveError> {
        let body = serde_json::json!({ "invite": invite.id, "proof": invite.proof() });
        let offered: OfferedDto = self.folders_post("/join/look", &body)?.json()?;
        let key = open_folder_key(&invite.key(), "key", offered.folder, &offered.sealed_key_b64).ok_or_else(damaged)?;
        Ok((offered, key))
    }
}
