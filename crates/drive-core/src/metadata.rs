use serde::{Deserialize, Serialize};
use uuid::Uuid;
use zeroize::Zeroizing;

use crate::{
    chunker::{decrypt_chunk, decrypt_stored_chunk},
    crypto::{decode_b64, decrypt_bytes_with_aad, encode_b64, encrypt_bytes_with_aad, SecretKey},
    error::CoreError,
    media::date_in_name,
    piece_hashes::{PieceChecker, PieceHashes},
    pq::{pq_open_with_aad, pq_seal_with_aad, PqPublicKey, PqSecretKey},
};

/// Fixed bucket size (in bytes) used to pad serialized metadata before encryption so filename
/// lengths are concealed on disk.
pub const METADATA_PADDING_BUCKET: usize = 256;

const PADDING_HEADER_LEN: usize = 4;

/// Serialize the star as 0 or 1 rather than a JSON bool, so one state is not a byte longer than
/// the other and crossing a padding bucket cannot hint at it.
pub(crate) fn serialize_starred<S>(starred: &bool, serializer: S) -> Result<S::Ok, S::Error>
where
    S: serde::Serializer,
{
    serializer.serialize_u8(u8::from(*starred))
}

/// Read the numeric flag written by [`serialize_starred`], and also accept a bool for hand-written
/// or older draft metadata.
pub(crate) fn deserialize_starred<'de, D>(deserializer: D) -> Result<bool, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum StarFlag {
        Bool(bool),
        Number(u8),
    }

    match StarFlag::deserialize(deserializer)? {
        StarFlag::Bool(starred) => Ok(starred),
        StarFlag::Number(0) => Ok(false),
        StarFlag::Number(1) => Ok(true),
        StarFlag::Number(_) => Err(serde::de::Error::custom(
            "starred must be true, false, 0 or 1",
        )),
    }
}

/// Client-only file metadata, padded to fixed 256-byte buckets and encrypted before leaving the
/// device. `file_key` is redacted in `Debug` output and zeroized on drop.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "StoredFileMetadata", into = "StoredFileMetadata")]
pub struct FileMetadata {
    pub name: String,
    pub size_bytes: u64,
    pub mime_type: String,
    pub file_key: SecretKey,
    pub blake3_hash: String,
    /// Node version the chunks were encrypted under, when that differs from the node's own
    /// version: renaming or moving a file raises its version without re-uploading its chunks.
    pub content_version: Option<u64>,
    /// Whether the owner starred this file. Always serialized with the same length for either
    /// value so sealed sizes cannot reveal it; defaults to false for older metadata.
    pub starred: bool,
    /// When a photo or video was taken, see [`crate::taken_at`].
    pub taken_at: Option<i64>,
    /// The owner said when, so nothing that is found later counts more.
    pub dated_by_owner: bool,
    /// The names of the photo albums it is in, in order.
    pub albums: Vec<String>,
    /// Pieces that were the same in earlier contents of this file, and so were not sent again.
    /// Every other piece has `file_key`.
    pub earlier: Vec<EarlierPieces>,
    /// For checking a part of the contents without the rest.
    pub piece_hashes: PieceHashes,
    /// What a newer version of the app noted, which this one does not know. It must not get lost here.
    pub other: serde_json::Map<String, serde_json::Value>,
}

/// What was noted about a file, which stays when its contents change.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    pub starred: bool,
    pub albums: Vec<String>,
    pub taken_at: Option<i64>,
    pub dated_by_owner: bool,
    pub other: serde_json::Map<String, serde_json::Value>,
}

impl Marks {
    /// The date for new contents, for which [`crate::taken_at`] said `found`. An edited photo may have
    /// lost its own. One that is only in its name says less than what was known before.
    pub fn date(&self, found: Option<i64>, name: &str) -> Option<i64> {
        if self.dated_by_owner {
            self.taken_at
        } else if found == date_in_name(name) {
            self.taken_at.or(found)
        } else {
            found.or(self.taken_at)
        }
    }
}

/// The longest name of an album, in characters.
pub const LONGEST_ALBUM: usize = 100;
/// More would make the details of a file too large.
pub const MOST_ALBUMS: usize = 50;

/// An album's name as it is stored. None if there is nothing left of it.
pub fn album_name(typed: &str) -> Option<String> {
    let words: Vec<&str> = typed.split_whitespace().collect();
    let name: String =
        words.join(" ").chars().filter(|c| !c.is_control()).take(LONGEST_ALBUM).collect();
    // Where it was cut, there may be a space.
    let name = name.trim();
    (!name.is_empty()).then(|| name.to_string())
}

/// Pieces of a file that still have the key and version of the contents they came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EarlierPieces {
    pub file_key: SecretKey,
    pub version: u64,
    /// `(first, count)`, in order.
    pub pieces: Vec<(u32, u32)>,
}

/// How [`FileMetadata`] is written.
#[derive(Serialize, Deserialize)]
struct StoredFileMetadata {
    name: String,
    size_bytes: u64,
    mime_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_key: Option<SecretKey>,
    /// In place of `file_key` when there are `earlier` pieces. Clients that do not know about
    /// those then cannot read the item at all, rather than drop them when they rename it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    newest_file_key: Option<SecretKey>,
    blake3_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    content_version: Option<u64>,
    #[serde(
        default,
        serialize_with = "serialize_starred",
        deserialize_with = "deserialize_starred"
    )]
    starred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    taken_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    albums: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    dated_by_owner: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    earlier: Vec<EarlierPieces>,
    /// Base64.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    piece_hashes: String,
    #[serde(flatten)]
    other: serde_json::Map<String, serde_json::Value>,
}

impl From<FileMetadata> for StoredFileMetadata {
    fn from(file: FileMetadata) -> Self {
        let (file_key, newest_file_key) = if file.earlier.is_empty() {
            (Some(file.file_key), None)
        } else {
            (None, Some(file.file_key))
        };
        Self {
            name: file.name,
            size_bytes: file.size_bytes,
            mime_type: file.mime_type,
            file_key,
            newest_file_key,
            blake3_hash: file.blake3_hash,
            content_version: file.content_version,
            starred: file.starred,
            taken_at: file.taken_at,
            albums: file.albums,
            dated_by_owner: file.dated_by_owner,
            earlier: file.earlier,
            piece_hashes: encode_b64(&file.piece_hashes.to_bytes()),
            other: file.other,
        }
    }
}

impl TryFrom<StoredFileMetadata> for FileMetadata {
    type Error = &'static str;

    fn try_from(stored: StoredFileMetadata) -> Result<Self, Self::Error> {
        let file_key = match (stored.file_key, stored.newest_file_key) {
            (Some(key), None) if stored.earlier.is_empty() => key,
            (None, Some(key)) if !stored.earlier.is_empty() => key,
            _ => return Err("the file's keys are missing or do not fit together"),
        };
        Ok(Self {
            name: stored.name,
            size_bytes: stored.size_bytes,
            mime_type: stored.mime_type,
            file_key,
            blake3_hash: stored.blake3_hash,
            content_version: stored.content_version,
            starred: stored.starred,
            taken_at: stored.taken_at,
            albums: stored.albums,
            dated_by_owner: stored.dated_by_owner,
            earlier: stored.earlier,
            // Damaged is as good as none: the file can still be checked as a whole.
            piece_hashes: PieceHashes::from_bytes(&decode_b64(&stored.piece_hashes).unwrap_or_default()),
            other: stored.other,
        })
    }
}

impl FileMetadata {
    pub fn marks(&self) -> Marks {
        Marks {
            starred: self.starred,
            albums: self.albums.clone(),
            taken_at: self.taken_at,
            dated_by_owner: self.dated_by_owner,
            other: self.other.clone(),
        }
    }

    /// Version of this file's contents, given the version of its node. Its new pieces are
    /// encrypted under it.
    pub fn chunk_version(&self, node_version: u64) -> u64 {
        self.content_version.unwrap_or(node_version)
    }

    /// For checking parts of the contents. None for a file from before 1.0.1, of which only the whole can be
    /// checked.
    pub fn piece_checker(&self) -> Option<PieceChecker> {
        self.piece_hashes.checker(self.size_bytes, &self.blake3_hash)
    }

    /// The key and version that piece `index` was encrypted with.
    pub fn piece_key(&self, node_version: u64, index: u32) -> (&SecretKey, u64) {
        self.earlier
            .iter()
            .find(|earlier| {
                earlier
                    .pieces
                    .iter()
                    .any(|&(first, count)| index.checked_sub(first).is_some_and(|at| at < count))
            })
            .map_or((&self.file_key, self.chunk_version(node_version)), |earlier| {
                (&earlier.file_key, earlier.version)
            })
    }

    /// Decrypt piece `index` of this file, as the server stores it.
    pub fn open_piece(
        &self,
        node_id: Uuid,
        node_version: u64,
        index: u32,
        encrypted: &[u8],
    ) -> Result<Vec<u8>, CoreError> {
        let (key, version) = self.piece_key(node_version, index);
        if self.earlier.is_empty() {
            // Several releases renamed files without noting the version, see there.
            decrypt_stored_chunk(key, node_id, index, version, encrypted)
        } else {
            decrypt_chunk(key, node_id, index, version, encrypted)
        }
    }
}

/// Pad `payload` to a multiple of [`METADATA_PADDING_BUCKET`] (minimum 256 bytes).
///
/// Format: `[4-byte big-endian u32 payload_len][payload bytes][0x00 padding bytes]`.
pub fn pad_metadata(payload: &[u8]) -> Result<Vec<u8>, CoreError> {
    let payload_len = u32::try_from(payload.len()).map_err(|_| CoreError::EncryptionFailed)?;
    let raw_len = PADDING_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(CoreError::EncryptionFailed)?;
    let padded_len = raw_len
        .div_ceil(METADATA_PADDING_BUCKET)
        .max(1)
        .checked_mul(METADATA_PADDING_BUCKET)
        .ok_or(CoreError::EncryptionFailed)?;

    let mut out = vec![0u8; padded_len];
    out[..PADDING_HEADER_LEN].copy_from_slice(&payload_len.to_be_bytes());
    out[PADDING_HEADER_LEN..PADDING_HEADER_LEN + payload.len()].copy_from_slice(payload);
    Ok(out)
}

/// Strip padding produced by [`pad_metadata`], validating bucket alignment, length bounds, and
/// canonical zero fill.
pub fn unpad_metadata(padded: &[u8]) -> Result<&[u8], CoreError> {
    if padded.len() < METADATA_PADDING_BUCKET
        || !padded.len().is_multiple_of(METADATA_PADDING_BUCKET)
    {
        return Err(CoreError::InvalidPadding);
    }

    let len_bytes: [u8; PADDING_HEADER_LEN] = padded[..PADDING_HEADER_LEN]
        .try_into()
        .map_err(|_| CoreError::InvalidPadding)?;
    let payload_len = u32::from_be_bytes(len_bytes) as usize;
    let end = PADDING_HEADER_LEN
        .checked_add(payload_len)
        .ok_or(CoreError::InvalidPadding)?;

    if end > padded.len() {
        return Err(CoreError::InvalidPadding);
    }

    if padded[end..].iter().any(|&b| b != 0) {
        return Err(CoreError::InvalidPadding);
    }

    Ok(&padded[PADDING_HEADER_LEN..end])
}

/// Serialize `metadata` to JSON, pad to a 256-byte bucket, and seal it with hybrid post-quantum
/// encryption (`ML-KEM-1024 + X25519 + SHA3-256 + AES-256-GCM`) bound to `aad`.
pub fn encrypt_metadata_pq(
    recipient_pk: &PqPublicKey,
    metadata: &FileMetadata,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(metadata)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    pq_seal_with_aad(&padded, recipient_pk, aad)
}

/// Open a hybrid post-quantum sealed metadata envelope, verify `aad`, strip padding, and
/// deserialize [`FileMetadata`].
pub fn decrypt_metadata_pq(
    recipient_sk: &PqSecretKey,
    envelope: &[u8],
    aad: &[u8],
) -> Result<FileMetadata, CoreError> {
    let padded = Zeroizing::new(pq_open_with_aad(envelope, recipient_sk, aad)?);
    let json = unpad_metadata(&padded)?;
    Ok(serde_json::from_slice(json)?)
}

/// Serialize `metadata` to JSON, pad to a 256-byte bucket, and encrypt it symmetrically with
/// `master_key` using versioned AES-256-GCM bound to `aad`.
pub fn encrypt_metadata(
    master_key: &SecretKey,
    metadata: &FileMetadata,
    aad: &[u8],
) -> Result<Vec<u8>, CoreError> {
    let json = Zeroizing::new(serde_json::to_vec(metadata)?);
    let padded = Zeroizing::new(pad_metadata(&json)?);
    encrypt_bytes_with_aad(master_key, &padded, aad)
}

/// Decrypt a symmetrically encrypted metadata blob, verify `aad`, strip padding, and deserialize
/// [`FileMetadata`].
pub fn decrypt_metadata(
    master_key: &SecretKey,
    encrypted: &[u8],
    aad: &[u8],
) -> Result<FileMetadata, CoreError> {
    let padded = Zeroizing::new(decrypt_bytes_with_aad(master_key, encrypted, aad)?);
    let json = unpad_metadata(&padded)?;
    Ok(serde_json::from_slice(json)?)
}

impl FileMetadata {
    /// This file with the contents it had in `old`, read from the node at `old_node_version`.
    /// The name and what was noted about it stay. Commit the result as a new version with the old version's chunks.
    pub fn with_contents_of(&self, old: &FileMetadata, old_node_version: u64) -> FileMetadata {
        FileMetadata {
            name: self.name.clone(),
            content_version: Some(old.chunk_version(old_node_version)),
            starred: self.starred,
            taken_at: self.marks().date(old.taken_at, &self.name),
            dated_by_owner: self.dated_by_owner,
            albums: self.albums.clone(),
            other: self.other.clone(),
            ..old.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{crypto::generate_key, tree::DirectoryMetadata};

    fn file(name: &str, starred: bool) -> FileMetadata {
        FileMetadata {
            name: name.to_string(),
            size_bytes: 3,
            mime_type: "text/plain".to_string(),
            file_key: generate_key(),
            blake3_hash: "abc".to_string(),
            content_version: None,
            starred,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        }
    }

    #[test]
    fn what_a_newer_app_noted_stays() {
        let mut json = serde_json::to_value(file("photo.jpg", true)).unwrap();
        json["faces"] = serde_json::json!({ "count": 2 });
        let photo: FileMetadata = serde_json::from_value(json).unwrap();
        assert_eq!(serde_json::to_value(&photo).unwrap()["faces"]["count"], 2);
        assert_eq!(photo.with_contents_of(&file("older.jpg", false), 1).other, photo.other);
        assert!(!format!("{:?}", photo.other).contains("file_key"));
    }

    #[test]
    fn a_date_stays_when_new_contents_have_none() {
        let mut photo = file("scan.jpg", false);
        photo.taken_at = Some(500);
        assert_eq!(photo.marks().date(None, "scan.jpg"), Some(500));
        assert_eq!(photo.marks().date(Some(900), "scan.jpg"), Some(900));
        // The phone knew the time, and the name only the day.
        let name = "IMG-20261227-WA0001.jpg";
        assert_eq!(photo.marks().date(date_in_name(name), name), Some(500));
        assert_eq!(Marks::default().date(date_in_name(name), name), date_in_name(name));
        photo.dated_by_owner = true;
        assert_eq!(photo.marks().date(Some(900), "scan.jpg"), Some(500));
        let mut older = file("scan.jpg", false);
        older.taken_at = Some(900);
        assert_eq!(photo.with_contents_of(&older, 3).taken_at, Some(500));
        let back: FileMetadata = serde_json::from_str(&serde_json::to_string(&photo).unwrap()).unwrap();
        assert_eq!(back, photo);
    }

    #[test]
    fn albums_are_kept_and_have_clean_names() {
        let mut photo = file("photo.jpg", false);
        // Nothing changes for files in no album.
        assert!(!serde_json::to_string(&photo).unwrap().contains("albums"));
        photo.albums = vec!["Summer 2026".to_string()];
        let back: FileMetadata = serde_json::from_str(&serde_json::to_string(&photo).unwrap()).unwrap();
        assert_eq!(back, photo);
        let older = file("photo.jpg", true);
        assert_eq!(photo.with_contents_of(&older, 3).marks(), photo.marks());

        // Cut in the middle of the words, it is the same when it is typed or stored again.
        let long = album_name(&"ninety-nine characters ".repeat(9)).unwrap();
        assert_eq!(album_name(&long).unwrap(), long);
        assert_eq!(album_name("  Summer \n 2026\t").as_deref(), Some("Summer 2026"));
        assert_eq!(album_name(" \n "), None);
        assert_eq!(album_name(&"x".repeat(500)).unwrap().len(), LONGEST_ALBUM);
    }

    #[test]
    fn starred_is_compatible_with_older_metadata_and_clients() {
        let starred = file("notes.txt", true);
        let value = serde_json::to_value(&starred).unwrap();

        // A client that does not know `starred` still reads the item.
        #[derive(serde::Deserialize)]
        struct OlderFileMetadata {
            name: String,
            size_bytes: u64,
            mime_type: String,
            file_key: SecretKey,
            blake3_hash: String,
            content_version: Option<u64>,
        }
        let older: OlderFileMetadata = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(older.name, "notes.txt");
        assert_eq!(older.size_bytes, 3);
        assert_eq!(older.mime_type, "text/plain");
        assert_eq!(older.blake3_hash, "abc");
        assert_eq!(older.content_version, None);
        assert_eq!(older.file_key, starred.file_key);

        // An older item without the field reads as unstarred.
        let mut old = value;
        old.as_object_mut().unwrap().remove("starred");
        let decoded: FileMetadata = serde_json::from_value(old).unwrap();
        assert!(!decoded.starred);

        // True and false are serialized to the same length, so sealed sizes do not give it away.
        let plain: FileMetadata = serde_json::from_value(serde_json::json!({
            "name": "notes.txt",
            "size_bytes": 3,
            "mime_type": "text/plain",
            "file_key": starred.file_key.clone(),
            "blake3_hash": "abc"
        }))
        .unwrap();
        assert!(!plain.starred);
        assert_eq!(
            serde_json::to_vec(&starred).unwrap().len(),
            serde_json::to_vec(&plain).unwrap().len()
        );

        // A bool written by an older draft of the field is still read.
        let bool_encoded: FileMetadata = serde_json::from_value(serde_json::json!({
            "name": "notes.txt",
            "size_bytes": 3,
            "mime_type": "text/plain",
            "file_key": starred.file_key.clone(),
            "blake3_hash": "abc",
            "starred": true
        }))
        .unwrap();
        assert!(bool_encoded.starred);
    }

    #[test]
    fn pieces_open_with_the_keys_they_were_made_with() {
        let id = Uuid::new_v4();
        let (first, second) = (generate_key(), generate_key());
        let mut meta = file("disk.img", false);
        meta.earlier = vec![
            EarlierPieces { file_key: first.clone(), version: 1, pieces: vec![(0, 2), (4, 1)] },
            EarlierPieces { file_key: second.clone(), version: 3, pieces: vec![(3, 1)] },
        ];
        // Renamed since, at node version 9.
        meta.content_version = Some(7);
        let newest = meta.file_key.clone();
        let made_with = [(&first, 1), (&first, 1), (&newest, 7), (&second, 3), (&first, 1), (&newest, 7)];
        for (index, (key, version)) in made_with.into_iter().enumerate() {
            let index = index as u32;
            assert_eq!(meta.piece_key(9, index), (key, version));
            let sealed = crate::encrypt_chunk(key, id, index, version, b"piece").unwrap();
            assert_eq!(meta.open_piece(id, 9, index, &sealed).unwrap(), b"piece");
            // Neither an older piece nor one from another place passes for it.
            let older = crate::encrypt_chunk(key, id, index, version - 1, b"old").unwrap();
            assert!(meta.open_piece(id, 9, index, &older).is_err());
            assert!(meta.open_piece(id, 9, index + 1, &sealed).is_err());
        }

        let value = serde_json::to_value(&meta).unwrap();
        assert_eq!(serde_json::from_value::<FileMetadata>(value.clone()).unwrap(), meta);
        // An app that does not know about earlier pieces needs a "file_key", and stops here.
        assert!(value.get("file_key").is_none());
        // Nor does half of it pass for a file with one key.
        for lost in ["earlier", "newest_file_key"] {
            let mut half = value.clone();
            half.as_object_mut().unwrap().remove(lost);
            assert!(serde_json::from_value::<FileMetadata>(half).is_err());
        }
        // The old contents come back whole.
        let restored = file("current", true).with_contents_of(&meta, 9);
        assert_eq!((restored.content_version, &restored.earlier), (Some(7), &meta.earlier));
    }

    #[test]
    fn folder_stars_are_compatible_with_older_metadata() {
        let starred = DirectoryMetadata {
            name: "Photos".to_string(),
            created_at: 1,
            updated_at: 2,
            starred: true,
        };
        let value = serde_json::to_value(&starred).unwrap();

        #[derive(serde::Deserialize)]
        struct OlderDirectoryMetadata {
            name: String,
            created_at: i64,
            updated_at: i64,
        }
        let older: OlderDirectoryMetadata = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(
            (older.name.as_str(), older.created_at, older.updated_at),
            ("Photos", 1, 2)
        );

        let mut old = value;
        old.as_object_mut().unwrap().remove("starred");
        let decoded: DirectoryMetadata = serde_json::from_value(old).unwrap();
        assert!(!decoded.starred);
    }

    #[test]
    fn starred_survives_encryption_and_version_restores() {
        let key = generate_key();
        let aad = crate::node_metadata_aad(Uuid::new_v4(), 1, crate::NodeKind::File.as_u8());
        let meta = file("starred.txt", true);
        let sealed = encrypt_metadata(&key, &meta, &aad).unwrap();
        assert!(!sealed.windows(7).any(|w| w == &b"starred"[..]));
        assert_eq!(decrypt_metadata(&key, &sealed, &aad).unwrap(), meta);

        let current = file("current.txt", true);
        let old = file("old.txt", false);
        let restored = current.with_contents_of(&old, 4);
        assert!(restored.starred);
        assert_eq!(restored.name, "current.txt");
        assert_eq!(restored.content_version, Some(4));
    }
}
