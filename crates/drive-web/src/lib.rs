//! What the page in the browser needs of `drive-core`, for its worker. It asks for nothing over the network and has
//! no clock: bytes and texts go in, and what the page may show or send comes out. The keys never do.
//!
//! Every rule about what to believe is in [`drive_core::client`], the same as in the apps.

use std::{collections::HashMap, io::Cursor};

use drive_core::{
    client::{
        check_new_password, dated, derive_resume_blob_id, derive_resume_plan, first_date, session_after_delete, is_media, kind_of, name_key, node_binding, open_piece, open_verified_file_metadata, pieces_of,
        rename_item, seal_device_info, seal_file_details, seal_folder_details, shown_entry, decrypt_node_summary,
        unlock_vault_with_kek, ChunkRefDto, CommitNodeRequest, DeviceInfo, KeyStoreDto, NodeResponse, UnlockedVault,
    },
    derive_account_id, derive_split_auth_keys, encode_b64, encrypt_chunk, encrypt_pq_secret_key,
    format_recovery_key, generate_key, generate_pq_keypair, generate_recovery_key, generate_salt, mime_type_of,
    recovery_key_proof, wrap_master_key_with_kek, wrap_recovery_bundle, DirectoryMetadata, FileMetadata, Marks, NodeBinding, NodeKind, NodeMetadata, PieceHasher,
    PreviewKey, SecretKey, CHUNK_SIZE, PQ_CIPHER_SUITE, SALT_LEN,
};
use serde::Serialize;
use uuid::Uuid;
use wasm_bindgen::prelude::*;
use zeroize::Zeroizing;

type Answer<T> = Result<T, JsError>;

fn wrong(message: &str) -> JsError {
    JsError::new(message)
}

/// The page then says so and signs out.
const OLDER: &str = "older-copy";

fn id(text: &str) -> Answer<Uuid> {
    Uuid::parse_str(text).map_err(|_| wrong("that is not an id"))
}

fn json(value: &impl Serialize) -> Answer<String> {
    Ok(serde_json::to_string(value)?)
}

/// What the server knows somebody by. It never learns the username.
#[wasm_bindgen]
pub fn account_id(username: &str) -> String {
    derive_account_id(username)
}

/// The keys from a password.
#[wasm_bindgen]
pub struct Password {
    kek: SecretKey,
    auth_key: SecretKey,
    salt: [u8; SALT_LEN],
}

#[wasm_bindgen]
impl Password {
    /// Takes a moment, on purpose.
    #[wasm_bindgen(constructor)]
    pub fn new(username: &str, password: String, salt_b64: &str) -> Answer<Password> {
        // So that it is wiped afterwards.
        let password = Zeroizing::new(password);
        let salt = drive_core::decode_b64(salt_b64)?;
        let salt: [u8; SALT_LEN] = salt.try_into().map_err(|_| wrong("the server's answer makes no sense"))?;
        let split = derive_split_auth_keys(username, &password, &salt)?;
        Ok(Self { kek: split.kek, auth_key: split.auth_key, salt })
    }

    /// Shows the server that the password is right, and nothing else.
    pub fn proof(&self) -> String {
        encode_b64(self.auth_key.as_bytes())
    }

    /// Opens the vault with the key bundle of the server.
    pub fn open(&self, keystore: &str) -> Answer<Vault> {
        let keystore: KeyStoreDto = serde_json::from_str(keystore)?;
        if drive_core::decode_b64(&keystore.salt_b64)? != self.salt {
            return Err(wrong("the server gave out keys that do not belong to this password"));
        }
        let vault = unlock_vault_with_kek(&keystore, &self.kek)?;
        if vault.pq_keypair.is_none() {
            return Err(wrong("sign in with the app once, which brings this drive up to date"));
        }
        Ok(Vault { vault, previews: HashMap::new(), made: HashMap::new(), versions: HashMap::new() })
    }
}

/// An account for whoever has an invitation, as the apps make it.
#[derive(Serialize)]
struct Registration<'a> {
    account_id: String,
    salt_b64: String,
    auth_key_b64: String,
    keystore: KeyStoreDto,
    starting_password: &'a str,
    recovery: Recovery,
}

#[derive(Serialize)]
struct Recovery {
    recovery_proof_b64: String,
    salt_b64: String,
    wrapped_master_key_b64: String,
    wrapped_pq_secret_key_b64: Option<String>,
}

/// An account that was made here, until the server has it.
#[wasm_bindgen]
pub struct NewAccount {
    password: Password,
    keystore: KeyStoreDto,
    body: String,
    recovery_key: Zeroizing<String>,
}

#[wasm_bindgen]
impl NewAccount {
    #[wasm_bindgen(constructor)]
    pub fn new(username: &str, password: String, starting_password: &str) -> Answer<NewAccount> {
        let password = Zeroizing::new(password);
        check_new_password(&password)?;
        if password.trim().eq_ignore_ascii_case(starting_password) {
            return Err(wrong("choose a password of your own; the one in the invitation is known to whoever invited you"));
        }
        let salt = generate_salt();
        let split = derive_split_auth_keys(username, &password, &salt)?;
        let (master_key, pair) = (generate_key(), generate_pq_keypair());
        let wrapped = wrap_master_key_with_kek(&split.kek, salt, &master_key)?;
        let keystore = KeyStoreDto {
            cipher_suite: PQ_CIPHER_SUITE.to_string(),
            salt_b64: encode_b64(&wrapped.salt),
            wrapped_master_key_b64: encode_b64(&wrapped.wrapped_key),
            pq_public_key_b64: Some(encode_b64(&pair.public.to_bytes())),
            wrapped_pq_secret_key_b64: Some(encode_b64(&encrypt_pq_secret_key(&pair.secret, &split.kek)?)),
            wrapped_older_keys_b64: None,
        };
        let key = generate_recovery_key();
        let bundle = wrap_recovery_bundle(&key, &master_key, Some(&pair.secret))?;
        let body = json(&Registration {
            account_id: derive_account_id(username),
            salt_b64: encode_b64(&salt),
            auth_key_b64: encode_b64(split.auth_key.as_bytes()),
            keystore: keystore.clone(),
            starting_password,
            recovery: Recovery {
                recovery_proof_b64: encode_b64(&recovery_key_proof(&key)),
                salt_b64: encode_b64(&bundle.master.salt),
                wrapped_master_key_b64: encode_b64(&bundle.master.wrapped_key),
                wrapped_pq_secret_key_b64: bundle.wrapped_pq_secret_key.as_deref().map(encode_b64),
            },
        })?;
        let password = Password { kek: split.kek, auth_key: split.auth_key, salt };
        Ok(Self { password, keystore, body, recovery_key: Zeroizing::new(format_recovery_key(&key)) })
    }

    /// What to send to the server.
    pub fn body(&self) -> String {
        self.body.clone()
    }

    /// The only way back in without the password. To be shown once.
    pub fn recovery_key(&self) -> String {
        self.recovery_key.to_string()
    }

    /// Opens the new drive, if the server has kept exactly the keys that were made here. With others, somebody else
    /// could read what is stored from now on.
    pub fn open(&self, keystore: &str) -> Answer<Vault> {
        let kept: KeyStoreDto = serde_json::from_str(keystore)?;
        if serde_json::to_value(&kept)? != serde_json::to_value(&self.keystore)? {
            return Err(wrong("the server gave out other keys than those that were made here"));
        }
        self.password.open(keystore)
    }
}

/// An item, as the page shows it.
#[derive(Serialize)]
struct Shown {
    id: Uuid,
    parent: Option<Uuid>,
    dir: bool,
    name: String,
    size: u64,
    kind: String,
    version: i64,
    added: i64,
    changed: i64,
    /// For photos and videos, on the clock where they were taken.
    dated: Option<i64>,
    starred: bool,
    /// Whether its details are proven to be the owner's. Nothing else can be opened.
    sound: bool,
}

#[derive(Serialize)]
struct Part {
    items: Vec<Shown>,
    /// What to ask for next. Empty at the end.
    next: String,
    latest: i64,
    history: Uuid,
}

/// Reads what the server writes in `web.rs`.
struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn take(&mut self, count: usize) -> Answer<&'a [u8]> {
        let (taken, rest) = self.0.split_at_checked(count).ok_or_else(|| wrong("the list breaks off"))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Answer<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("as many as asked for"))
    }

    fn number(&mut self) -> Answer<i64> {
        Ok(i64::from_be_bytes(self.array()?))
    }
}

/// An open drive.
#[wasm_bindgen]
pub struct Vault {
    vault: UnlockedVault,
    previews: HashMap<Uuid, PreviewKey>,
    /// Of what was stored from here, until its small picture is stored too.
    made: HashMap<Uuid, PreviewKey>,
    /// The newest version of each item that was seen here.
    versions: HashMap<Uuid, i64>,
}

/// The largest whole number that JavaScript tells from the next one, and the latest time that it knows, in seconds.
const MOST: i64 = (1 << 53) - 1;
const LATEST: i64 = 8_640_000_000_000;

impl Vault {
    /// Refuses an item that is older than it was before, as the server could hand out what was replaced long ago.
    fn check_version(&self, node: &NodeResponse) -> Answer<()> {
        if !(1..=MOST).contains(&node.version) {
            return Err(wrong("the server sent a version that makes no sense"));
        }
        match self.versions.get(&node.id) {
            Some(seen) if *seen > node.version => Err(wrong(OLDER)),
            _ => Ok(()),
        }
    }

    /// The item that was asked for, as it is now.
    fn current(&self, node: &str, asked_for: &str) -> Answer<NodeResponse> {
        let node: NodeResponse = serde_json::from_str(node)?;
        if node.id != id(asked_for)? || node.deleted_at.is_some() {
            return Err(wrong("the server answered with something else"));
        }
        self.check_version(&node)?;
        Ok(node)
    }

    fn show(&mut self, node: &NodeResponse) -> Answer<Shown> {
        self.check_version(node)?;
        let (shown, key) = self.look(node);
        self.versions.insert(node.id, node.version);
        match key {
            Some(key) => self.previews.insert(node.id, key),
            None => self.previews.remove(&node.id),
        };
        Ok(shown)
    }

    fn look(&self, node: &NodeResponse) -> (Shown, Option<PreviewKey>) {
        let opened = decrypt_node_summary(&self.vault, node);
        let sound = matches!(opened, Ok((_, true)));
        let mut details = shown_entry(node.id, opened);
        let key = details.preview_key.take();
        // These come from the server alone, which can say anything.
        let time = |at: i64| if (0..=LATEST).contains(&at) { at } else { 0 };
        let shown = Shown {
            id: node.id,
            parent: node.parent_id,
            dir: node.is_dir,
            size: details.size_bytes,
            version: node.version,
            added: time(node.created_at.unwrap_or(node.updated_at)),
            changed: time(node.changed_at()),
            dated: dated(details.taken_at, &details.name, &details.mime_type),
            starred: details.marks.starred,
            sound,
            name: details.name,
            kind: details.mime_type,
        };
        (shown, key)
    }

    fn binding(node_id: Uuid, parent_id: Option<Uuid>, version: u64, kind: NodeKind) -> NodeBinding {
        NodeBinding { node_id, parent_id, version, kind }
    }
}

#[wasm_bindgen]
impl Vault {
    /// Opens the names in one part of the list.
    pub fn read_list(&mut self, part: &[u8]) -> Answer<String> {
        let mut part = Reader(part);
        if part.take(4)? != b"ODL1" {
            return Err(wrong("the server sent something other than a list"));
        }
        let latest = part.number()?;
        if !(0..=MOST).contains(&latest) {
            return Err(wrong("the list makes no sense"));
        }
        let history = Uuid::from_bytes(part.array()?);
        let long = u16::from_be_bytes(part.array()?);
        let next = String::from_utf8(part.take(usize::from(long))?.to_vec()).map_err(|_| wrong("the list makes no sense"))?;
        let mut items = Vec::new();
        while !part.0.is_empty() {
            let node_id = Uuid::from_bytes(part.array()?);
            let parent = Uuid::from_bytes(part.array()?);
            let is_dir = part.take(1)? == [1];
            let (version, created, contents, updated) =
                (part.number()?, part.number()?, part.number()?, part.number()?);
            let long = u32::from_be_bytes(part.array()?);
            let sealed = part.take(long as usize)?;
            items.push(self.show(&NodeResponse {
                id: node_id,
                parent_id: Some(parent).filter(|parent| !parent.is_nil()),
                is_dir,
                encrypted_meta_b64: encode_b64(sealed),
                version,
                chunks: Vec::new(),
                created_at: Some(created),
                contents_at: Some(contents),
                updated_at: updated,
                deleted_at: None,
            })?);
        }
        json(&Part { items, next, latest, history })
    }

    /// One item that changed, as the server gives it.
    pub fn read_item(&mut self, node: &str) -> Answer<String> {
        let node: NodeResponse = serde_json::from_str(node)?;
        json(&self.show(&node)?)
    }

    /// One item in the trash. What is known of the items in the drive stays as it is.
    pub fn read_trash(&self, node: &str) -> Answer<String> {
        let node: NodeResponse = serde_json::from_str(node)?;
        json(&self.look(&node).0)
    }

    /// The small picture of a photo.
    pub fn open_preview(&self, node_id: &str, sealed: &[u8]) -> Answer<Vec<u8>> {
        let node_id = id(node_id)?;
        let key = self.previews.get(&node_id).ok_or_else(|| wrong("not a photo"))?;
        Ok(key.open(node_id, sealed)?)
    }

    /// The small picture of a photo that was just stored from here, sealed for exactly its contents.
    pub fn seal_preview(&mut self, node_id: &str, picture: &[u8]) -> Answer<Vec<u8>> {
        let node_id = id(node_id)?;
        let key = self.made.remove(&node_id).ok_or_else(|| wrong("not a photo from here"))?;
        Ok(key.seal(node_id, picture)?)
    }

    /// For reading a file. `asked_for` is what the page wanted, as the server could answer with another one.
    pub fn open_file(&self, node: &str, asked_for: &str) -> Answer<FileReader> {
        let node = self.current(node, asked_for)?;
        if node.is_dir {
            return Err(wrong("the server answered with something else"));
        }
        let metadata = open_verified_file_metadata(&self.vault, &node)?;
        let version = node_binding(&node)?.version;
        let blobs = pieces_of(&metadata, node.chunks)?;
        Ok(FileReader { node_id: node.id, version, metadata, blobs, next: 0, hasher: blake3::Hasher::new() })
    }

    /// For storing a file: a new one, or the next version of `asked_for`, which is `current` now. `date` is when a photo
    /// was taken.
    pub fn new_file(
        &self,
        name: &str,
        parent: Option<String>,
        asked_for: Option<String>,
        current: Option<String>,
        date: Option<f64>,
    ) -> Answer<FileWriter> {
        let parent_id = parent.as_deref().map(id).transpose()?;
        let (node_id, version, marks) = match asked_for.zip(current) {
            Some((asked_for, current)) => {
                let current = self.current(&current, &asked_for)?;
                let stored = open_verified_file_metadata(&self.vault, &current)?;
                if current.parent_id != parent_id || name_key(&stored.name) != name_key(name) {
                    return Err(wrong("the server answered with something else"));
                }
                (current.id, node_binding(&current)?.version + 1, stored.marks())
            }
            None => (Uuid::new_v4(), 1, Marks::default()),
        };
        Ok(FileWriter {
            binding: Self::binding(node_id, parent_id, version, NodeKind::File),
            name: name.to_string(),
            marks,
            date: date.map(|date| date as i64),
            file_key: generate_key(),
            digest: None,
            hasher: PieceHasher::default(),
            chunks: Vec::new(),
            size: 0,
            full: true,
        })
    }

    /// The id that a photo with these contents has, so that the same one is never stored twice, and what an attempt
    /// that broke off has sent is used. `session` comes from [`Self::look_at_photo`], and is empty at first.
    pub fn photo_id(&self, digest: &str, session: Option<String>) -> Answer<String> {
        let digest = blake3::Hash::from_hex(digest)?;
        Ok(derive_resume_plan(&self.vault.master_key, digest.as_bytes(), 1, session.as_deref()).0.to_string())
    }

    /// What there is under that id: nothing for this very photo, or else the `session` to look with again, as it
    /// was deleted or has other contents by now.
    pub fn look_at_photo(&self, node: &str, digest: &str, session: Option<String>) -> Answer<Option<String>> {
        let digest = blake3::Hash::from_hex(digest)?;
        let node: NodeResponse = serde_json::from_str(node)?;
        if node.id != derive_resume_plan(&self.vault.master_key, digest.as_bytes(), 1, session.as_deref()).0 {
            return Err(wrong("the server answered with something else"));
        }
        if let Some(deleted_at) = node.deleted_at {
            return Ok(Some(session_after_delete(session.as_deref(), deleted_at)));
        }
        if open_verified_file_metadata(&self.vault, &node)?.blake3_hash == digest.to_hex().as_str() {
            return Ok(None);
        }
        Ok(Some(format!("{}|after-change", session.unwrap_or_default())))
    }

    /// For storing a photo that is not there yet.
    pub fn new_photo(
        &self,
        name: &str,
        parent: Option<String>,
        digest: &str,
        session: Option<String>,
        date: Option<f64>,
    ) -> Answer<FileWriter> {
        let digest = *blake3::Hash::from_hex(digest)?.as_bytes();
        let (node_id, file_key) = derive_resume_plan(&self.vault.master_key, &digest, 1, session.as_deref());
        let mut file = self.new_file(name, parent, None, None, date)?;
        file.binding.node_id = node_id;
        file.file_key = file_key;
        file.digest = Some(digest);
        Ok(file)
    }

    /// What to send once all pieces are there.
    pub fn commit_file(&mut self, file: FileWriter) -> Answer<String> {
        // Pieces that an earlier attempt sent are only right for the contents that gave them their names.
        if file.digest.is_some_and(|digest| file.hasher.hash() != digest) {
            return Err(wrong("the file was changed while it was being stored; try again"));
        }
        if is_media(mime_type_of(&file.name)) {
            let key = PreviewKey::new(&file.file_key, file.hasher.hash().as_bytes());
            self.made.insert(file.binding.node_id, key);
        }
        let metadata = FileMetadata {
            size_bytes: file.size,
            mime_type: mime_type_of(&file.name).to_string(),
            file_key: file.file_key,
            blake3_hash: file.hasher.hash().to_hex().to_string(),
            content_version: None,
            starred: file.marks.starred,
            taken_at: file.marks.date(file.date, &file.name),
            albums: file.marks.albums,
            dated_by_owner: file.marks.dated_by_owner,
            other: file.marks.other,
            earlier: Vec::new(),
            piece_hashes: file.hasher.finish(),
            name: file.name,
        };
        json(&CommitNodeRequest {
            id: file.binding.node_id,
            parent_id: file.binding.parent_id,
            is_dir: false,
            encrypted_meta_b64: seal_file_details(&self.vault, &file.binding, &metadata)?,
            version: i64::try_from(file.binding.version)?,
            chunks: file.chunks,
        })
    }

    /// `now` is in seconds since 1970.
    pub fn new_folder(&self, name: &str, parent: Option<String>, now: f64) -> Answer<String> {
        let binding =
            Self::binding(Uuid::new_v4(), parent.as_deref().map(id).transpose()?, 1, NodeKind::Directory);
        let folder = NodeMetadata::Directory(DirectoryMetadata {
            name: name.to_string(),
            created_at: now as i64,
            updated_at: now as i64,
            starred: false,
        });
        json(&CommitNodeRequest {
            id: binding.node_id,
            parent_id: binding.parent_id,
            is_dir: true,
            encrypted_meta_b64: seal_folder_details(&self.vault, &binding, &folder)?,
            version: 1,
            chunks: Vec::new(),
        })
    }

    /// Another name, or another folder.
    pub fn rename(&self, node: &str, asked_for: &str, name: &str, parent: Option<String>, now: f64) -> Answer<String> {
        let node = self.current(node, asked_for)?;
        let parent = parent.as_deref().map(id).transpose()?;
        json(&rename_item(&self.vault, id(asked_for)?, &node, name.to_string(), parent, now as i64)?)
    }

    /// What this browser calls itself in the list of devices.
    pub fn device_name(&self, session: &str, name: &str) -> Answer<String> {
        let info = DeviceInfo { name: name.to_string(), platform: "Browser".to_string() };
        Ok(encode_b64(&seal_device_info(&self.vault.master_key, id(session)?, &info)?))
    }

}

/// Opens the pieces of a file, one after the other.
#[wasm_bindgen]
pub struct FileReader {
    node_id: Uuid,
    version: u64,
    metadata: FileMetadata,
    blobs: Vec<Uuid>,
    next: u32,
    hasher: blake3::Hasher,
}

#[wasm_bindgen]
impl FileReader {
    /// The ids of the pieces to fetch, in order.
    pub fn pieces(&self) -> Vec<String> {
        self.blobs.iter().map(Uuid::to_string).collect()
    }

    pub fn name(&self) -> String {
        self.metadata.name.clone()
    }

    pub fn kind(&self) -> String {
        kind_of(&self.metadata.name, &self.metadata.mime_type).to_string()
    }

    pub fn size(&self) -> f64 {
        self.metadata.size_bytes as f64
    }

    /// The pieces have to come in order.
    pub fn open(&mut self, sealed: &[u8]) -> Answer<Vec<u8>> {
        if self.next as usize >= self.blobs.len() {
            return Err(wrong("there are more pieces than the file has"));
        }
        let piece = open_piece(&self.metadata, self.node_id, self.version, self.next, sealed)?;
        self.hasher.update(&piece);
        self.next += 1;
        Ok(piece.to_vec())
    }

    /// After the last piece. Until this says yes, nothing of the file may be taken for real.
    pub fn is_whole(&self) -> bool {
        self.next as usize == self.blobs.len()
            && self.hasher.finalize().to_hex().as_str() == self.metadata.blake3_hash
    }
}

/// Seals the pieces of a file, one after the other.
#[wasm_bindgen]
pub struct FileWriter {
    binding: NodeBinding,
    name: String,
    marks: Marks,
    date: Option<i64>,
    file_key: SecretKey,
    /// Of a photo, whose ids come from it.
    digest: Option<[u8; 32]>,
    hasher: PieceHasher,
    chunks: Vec<ChunkRefDto>,
    size: u64,
    /// Whether the last piece had the full size, as all but the last one must.
    full: bool,
}

#[wasm_bindgen]
impl FileWriter {
    pub fn id(&self) -> String {
        self.binding.node_id.to_string()
    }

    /// The next piece, sealed. [`Self::place`] says where it goes.
    pub fn seal(&mut self, piece: &[u8]) -> Answer<Vec<u8>> {
        if piece.is_empty() || piece.len() > CHUNK_SIZE || !self.full {
            return Err(wrong("a piece of the wrong size"));
        }
        let index = u32::try_from(self.chunks.len())?;
        let sealed = encrypt_chunk(&self.file_key, self.binding.node_id, index, self.binding.version, piece)?;
        self.hasher.add(piece);
        self.size += piece.len() as u64;
        self.full = piece.len() == CHUNK_SIZE;
        self.chunks.push(ChunkRefDto {
            chunk_index: i32::try_from(index)?,
            blob_id: self.digest.map_or_else(Uuid::new_v4, |digest| {
                derive_resume_blob_id(&self.file_key, self.binding.node_id, self.binding.version, index, &digest)
            }),
            size_bytes: i64::try_from(sealed.len())?,
        });
        Ok(sealed)
    }

    /// The id for the piece that was sealed last.
    pub fn place(&self) -> Option<String> {
        self.chunks.last().map(|chunk| chunk.blob_id.to_string())
    }
}

/// The hash of a file, piece by piece.
#[wasm_bindgen]
#[derive(Default)]
pub struct Digest(blake3::Hasher);

#[wasm_bindgen]
impl Digest {
    #[wasm_bindgen(constructor)]
    pub fn new() -> Digest {
        Self::default()
    }

    pub fn add(&mut self, piece: &[u8]) {
        self.0.update(piece);
    }

    pub fn finish(&self) -> String {
        self.0.finalize().to_hex().to_string()
    }
}

/// When a photo or video was taken, from its contents, its name or when the file was last changed.
#[wasm_bindgen]
pub fn photo_date(contents: &[u8], name: &str, changed: f64) -> Option<f64> {
    let kind = mime_type_of(name);
    if !is_media(kind) {
        return None;
    }
    let found = first_date(&mut Cursor::new(contents), name, kind, None, Some(changed as i64));
    found.ok().flatten().or(Some(changed as i64)).map(|date| date as f64)
}

/// Two names with the same key are one for a folder.
#[wasm_bindgen]
pub fn same_name(one: &str, other: &str) -> bool {
    name_key(one) == name_key(other)
}
