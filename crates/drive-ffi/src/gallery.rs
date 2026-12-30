//! What the photo gallery of the apps needs. All of it is worked out on the device: the server only
//! ever gets sealed details.

use std::{
    collections::{HashMap, HashSet},
    io::{self, Read, Seek, SeekFrom},
    sync::{Arc, Mutex},
};

use drive_core::{
    album_name, date_in_name, is_likely_date, mime_type_of, photo_facts, taken_at, video_recorded_at,
    FileMetadata, NodeMetadata, PhotoFacts, MOST_ALBUMS, UNKNOWN_MIME_TYPE,
};

use super::{names::lock, DriveClient, DriveError, OpenFile};

/// What a photo or video says about itself.
#[derive(Debug, Clone, PartialEq, uniffi::Record)]
pub struct PhotoDetails {
    /// On the clock of the place where it was taken, in seconds since 1970.
    pub taken_at: Option<i64>,
    /// Such as `Samsung SM-S942B`.
    pub camera: Option<String>,
    /// Seconds.
    pub exposure: Option<f64>,
    pub aperture: Option<f64>,
    pub iso: Option<u32>,
    /// Millimetres.
    pub focal_length: Option<f64>,
    pub latitude: Option<f64>,
    pub longitude: Option<f64>,
}

pub(crate) fn is_media(mime_type: &str) -> bool {
    mime_type.starts_with("image/") || mime_type.starts_with("video/")
}

/// When a photo or video was taken, from what is noted or else from its name.
pub(crate) fn dated(taken_at: Option<i64>, name: &str, mime_type: &str) -> Option<i64> {
    if !is_media(mime_type) {
        return None;
    }
    taken_at.filter(|date| is_likely_date(*date)).or_else(|| date_in_name(name))
}

/// Files that earlier versions stored may not have their kind noted.
fn kind_of<'a>(name: &str, mime_type: &'a str) -> &'a str {
    if matches!(mime_type, "" | UNKNOWN_MIME_TYPE) { mime_type_of(name) } else { mime_type }
}

/// What the phone or computer knows of a photo that it uploads.
#[derive(Debug, Clone, Default, uniffi::Record)]
pub struct PhotoOrigin {
    /// On the clock here, in seconds since 1970.
    pub taken_at: Option<i64>,
    /// When the file was last changed, for one that nothing else says anything about.
    pub changed_at: Option<i64>,
    /// The albums that it starts in.
    pub albums: Vec<String>,
    /// A small picture of it, such as a JPEG, for the other devices.
    pub preview: Option<Vec<u8>>,
}

/// When a photo or video that is being uploaded was taken. A picture knows the time at the place where
/// it was taken, which a phone that has come home since does not. A video only knows it in UTC, so there
/// the phone knows better.
pub(crate) fn first_date(
    contents: &mut (impl Read + Seek),
    name: &str,
    mime_type: &str,
    origin: &PhotoOrigin,
) -> io::Result<Option<i64>> {
    let kind = kind_of(name, mime_type);
    let from_picture =
        if kind.starts_with("image/") { photo_facts(contents)?.taken_at } else { None };
    if let Some(date) = from_picture.or(origin.taken_at) {
        return Ok(Some(date));
    }
    let known = taken_at(contents, name, kind)?;
    Ok(if is_media(kind) { known.or(origin.changed_at) } else { None })
}

pub(crate) fn first_albums(names: &[String]) -> Vec<String> {
    let mut albums: Vec<_> = names.iter().filter_map(|name| album_name(name)).collect();
    albums.sort();
    albums.dedup();
    albums.truncate(MOST_ALBUMS);
    albums
}

/// Reads a file in the drive as if it were on the disk, fetching only the pieces it is asked for.
struct Stored {
    file: Arc<OpenFile>,
    at: u64,
}

impl Read for Stored {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let most = u32::try_from(buffer.len()).unwrap_or(u32::MAX);
        // It comes out as what it was, see `From<io::Error> for DriveError`.
        let part = self.file.read(self.at, most).map_err(io::Error::other)?;
        buffer[..part.len()].copy_from_slice(&part);
        self.at += part.len() as u64;
        Ok(part.len())
    }
}

impl Seek for Stored {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        let at = match to {
            SeekFrom::Start(at) => Some(at),
            SeekFrom::End(by) => self.file.size_bytes().checked_add_signed(by),
            SeekFrom::Current(by) => self.at.checked_add_signed(by),
        };
        self.at = at.ok_or(io::ErrorKind::InvalidInput)?;
        Ok(self.at)
    }
}

/// Puts a file into albums and takes it out of others. False if that changes nothing.
fn sort_into(file: &mut FileMetadata, add: &[String], remove: &[String]) -> Result<bool, DriveError> {
    let clean = |names: &[String]| names.iter().filter_map(|name| album_name(name)).collect::<Vec<_>>();
    let (add, remove) = (clean(add), clean(remove));
    let mut albums = file.albums.clone();
    albums.retain(|album| !remove.contains(album));
    albums.extend(add);
    albums.sort();
    albums.dedup();
    if albums.len() > MOST_ALBUMS {
        return Err(DriveError::InvalidArgument {
            message: format!("a photo can be in {MOST_ALBUMS} albums at most"),
        });
    }
    let changed = albums != file.albums;
    file.albums = albums;
    Ok(changed)
}

impl DriveClient {
    /// A date that a device found, unless there is one meanwhile.
    fn note_date(&self, node_id: String, date: i64) -> Result<u64, DriveError> {
        self.change_details(node_id, |meta| match meta {
            NodeMetadata::File(file) if file.taken_at.is_none() && is_likely_date(date) => {
                file.taken_at = Some(date);
                Ok(true)
            }
            _ => Ok(false),
        })
    }
}

#[uniffi::export]
impl DriveClient {
    /// Put a file into albums, by their names, and take it out of others. Both apps and all devices
    /// see it. Returns the file's version, which only changes if something changed.
    pub fn change_albums(
        &self,
        node_id: String,
        add: Vec<String>,
        remove: Vec<String>,
    ) -> Result<u64, DriveError> {
        self.change_details(node_id, |meta| match meta {
            NodeMetadata::File(file) => sort_into(file, &add, &remove),
            NodeMetadata::Directory(_) => Err(DriveError::InvalidArgument {
                message: "only files can be in albums".to_string(),
            }),
        })
    }

    /// Which of these files, by the BLAKE3 hash of their contents, are in the drive and not in its
    /// trash, with every piece of them on the server's disk. For removing copies from a phone.
    pub fn stored_contents(&self, hashes: Vec<String>) -> Result<Vec<String>, DriveError> {
        let wanted: HashMap<[u8; 32], String> = hashes
            .into_iter()
            .filter_map(|hash| Some((*blake3::Hash::from_hex(&hash).ok()?.as_bytes(), hash)))
            .collect();
        let known = self.known_contents(&wanted.keys().copied().collect())?;
        let whole = self.whole_files(known.iter().map(|(id, _)| *id).collect())?;
        let there: HashSet<_> = known.into_iter().filter(|(id, _)| whole.contains(id)).map(|(_, hash)| hash).collect();
        Ok(there.iter().filter_map(|hash| wanted.get(hash).cloned()).collect())
    }

    /// Note when a photo or video was taken, as its owner says. Nothing found later changes it.
    pub fn set_taken_at(&self, node_id: String, taken_at: Option<i64>) -> Result<u64, DriveError> {
        if taken_at.is_some_and(|date| !is_likely_date(date)) {
            return Err(DriveError::InvalidArgument { message: "no photo is from then".to_string() });
        }
        self.change_details(node_id, |meta| match meta {
            NodeMetadata::File(file) => {
                let changed = file.taken_at != taken_at || file.dated_by_owner != taken_at.is_some();
                file.taken_at = taken_at;
                file.dated_by_owner = taken_at.is_some();
                Ok(changed)
            }
            NodeMetadata::Directory(_) => Ok(false),
        })
    }

    /// Give photos and videos in the drive that have no date the one that this device knows, by the
    /// BLAKE3 hash of their contents. Returns how many got one. An error means that it has to be done again.
    pub fn fill_dates(&self, dates: HashMap<String, i64>) -> Result<u32, DriveError> {
        let dates = dates
            .into_iter()
            .filter_map(|(hash, date)| Some((*blake3::Hash::from_hex(&hash).ok()?.as_bytes(), date)))
            .collect();
        let mut filled = 0;
        for (id, date) in self.undated_contents(&dates)? {
            match self.note_date(id.to_string(), date) {
                Ok(_) => filled += 1,
                // Only about this one, such as one that is damaged or was deleted just now.
                Err(
                    DriveError::NotFound { .. }
                    | DriveError::InvalidArgument { .. }
                    | DriveError::Integrity { .. }
                    | DriveError::Crypto { .. }
                    | DriveError::Server { status: 409, .. },
                ) => {}
                // The others have to wait for another time.
                Err(error) => return Err(error),
            }
        }
        Ok(filled)
    }

    /// Look into a photo or video that has no date yet, and note the one it says. It fetches a small
    /// part of the file. Returns the date, or nothing if the file does not say. An error says nothing
    /// about the file, which can be looked into again later.
    pub fn find_date(self: Arc<Self>, node_id: String) -> Result<Option<i64>, DriveError> {
        let file = Arc::clone(&self).open_file(node_id.clone())?;
        let (name, mime_type) = (file.name().to_string(), file.mime_type().to_string());
        let found = taken_at(&mut Stored { file, at: 0 }, &name, kind_of(&name, &mime_type))?;
        if let Some(date) = found {
            self.note_date(node_id, date)?;
        }
        Ok(found)
    }

    /// The camera, the place and more, for the details of a photo. Fetches its first piece.
    pub fn photo_details(self: Arc<Self>, node_id: String) -> Result<PhotoDetails, DriveError> {
        let file = self.open_file(node_id)?;
        let is_photo = kind_of(file.name(), file.mime_type()).starts_with("image/");
        let mut stored = Stored { file, at: 0 };
        let facts = if is_photo {
            photo_facts(&mut stored)?
        } else {
            PhotoFacts { taken_at: video_recorded_at(&mut stored)?, ..PhotoFacts::default() }
        };
        let (latitude, longitude) = facts.place.unzip();
        Ok(PhotoDetails {
            taken_at: facts.taken_at,
            camera: facts.camera,
            exposure: facts.exposure,
            aperture: facts.aperture,
            iso: facts.iso,
            focal_length: facts.focal_length,
            latitude,
            longitude,
        })
    }
}

/// The date that a name says, for apps that have only the name so far.
#[uniffi::export]
pub fn photo_date_in_name(name: String) -> Option<i64> {
    date_in_name(&name)
}

/// Works out the BLAKE3 hash of contents that an app can only read piece by piece.
#[derive(Default, uniffi::Object)]
pub struct ContentHash(Mutex<blake3::Hasher>);

#[uniffi::export]
impl ContentHash {
    #[uniffi::constructor]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    pub fn add(&self, part: Vec<u8>) {
        lock(&self.0).update(&part);
    }

    pub fn hex(&self) -> String {
        lock(&self.0).finalize().to_hex().to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use drive_core::generate_key;

    use super::*;

    #[test]
    fn dates_come_from_the_contents_or_the_name() {
        let day = Some(1_798_329_600);
        let of = |name: &str, mime: &str| {
            first_date(&mut Cursor::new(b"no date in here"), name, mime, &PhotoOrigin::default()).unwrap()
        };
        assert_eq!(of("IMG-20261227-WA0001.jpg", "image/jpeg"), day);
        assert_eq!(of("VID-20261227-WA0001.mp4", UNKNOWN_MIME_TYPE), day);
        assert_eq!(of("photo.jpg", "image/jpeg"), None);
        // An invoice is not a photo.
        assert_eq!(of("Invoice 2026-12-27.pdf", "application/pdf"), None);
        assert_eq!(dated(Some(5), "IMG-20261227-WA0001.jpg", "image/jpeg"), Some(5));
        assert_eq!(dated(Some(5), "notes.txt", "text/plain"), None);
        // A mistake in a file that somebody sent must not reach the screen.
        assert_eq!(dated(Some(i64::MAX - 5), "clip.mp4", "video/mp4"), None);
    }

    #[test]
    fn a_phone_fills_in_what_the_photo_does_not_say() {
        let origin = |taken_at, changed_at| PhotoOrigin { taken_at, changed_at, ..Default::default() };
        let of = |name: &str, origin| {
            first_date(&mut Cursor::new(b"no date in here"), name, "image/jpeg", &origin).unwrap()
        };
        assert_eq!(of("IMG-20261227-WA0001.jpg", origin(Some(7), Some(9))), Some(7));
        assert_eq!(of("IMG-20261227-WA0001.jpg", origin(None, Some(9))), Some(1_798_329_600));
        assert_eq!(of("received.jpg", origin(None, Some(9))), Some(9));
        assert_eq!(of("received.jpg", origin(None, None)), None);
    }

    #[test]
    fn a_hash_in_parts_is_the_hash_of_the_whole() {
        let hash = ContentHash::new();
        hash.add(b"one ".to_vec());
        hash.add(b"two".to_vec());
        assert_eq!(hash.hex(), blake3::hash(b"one two").to_hex().as_str());
    }

    #[test]
    fn albums_are_a_sorted_list_without_repeats() {
        let mut file = FileMetadata {
            name: "a.jpg".to_string(),
            size_bytes: 1,
            mime_type: "image/jpeg".to_string(),
            file_key: generate_key(),
            blake3_hash: String::new(),
            content_version: None,
            starred: false,
            taken_at: None,
            albums: Vec::new(),
            dated_by_owner: false,
            earlier: Vec::new(),
            piece_hashes: Default::default(),
            other: Default::default(),
        };
        let names = |names: &[&str]| names.iter().map(|name| name.to_string()).collect::<Vec<_>>();
        assert!(sort_into(&mut file, &names(&["Summer", " Family ", "Summer", " "]), &[]).unwrap());
        assert_eq!(file.albums, names(&["Family", "Summer"]));
        assert!(!sort_into(&mut file, &names(&["Family"]), &names(&["Winter"])).unwrap());
        // A new name for an album.
        assert!(sort_into(&mut file, &names(&["Summer 2026"]), &names(&["Summer"])).unwrap());
        assert_eq!(file.albums, names(&["Family", "Summer 2026"]));
        let many: Vec<String> = (0..60).map(|n| n.to_string()).collect();
        assert!(sort_into(&mut file, &many, &[]).is_err());
    }
}
