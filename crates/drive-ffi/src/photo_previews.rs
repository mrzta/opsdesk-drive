//! Small pictures of photos and videos. The device that has the original makes one and stores it sealed,
//! so that the others can show thousands of photos without fetching the files.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

use drive_core::PreviewKey;
use serde_json::json;
use uuid::Uuid;

use super::{check_response, names::lock, parse_uuid, DriveClient, DriveError};

const PATH: &str = "photo-previews";
const TIMEOUT: Duration = Duration::from_secs(60);
/// The server gives no more in one answer.
const MOST_AT_ONCE: usize = 120;

#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PhotoPreview {
    pub node_id: String,
    /// A JPEG or whatever the device that made it stored.
    pub picture: Vec<u8>,
}

/// A photo or video that other devices have to fetch in full so far, to show it small.
#[derive(Debug, Clone, PartialEq, Eq, uniffi::Record)]
pub struct PhotoWithoutPreview {
    pub node_id: String,
    pub version: u64,
    /// The BLAKE3 hash of its contents.
    pub content: String,
    pub is_video: bool,
    pub size_bytes: u64,
}

/// A server from before there were previews answers like one that has none.
fn or_none<T: Default>(result: Result<T, DriveError>) -> Result<T, DriveError> {
    match result {
        Err(DriveError::NotFound { .. } | DriveError::Server { status: 405, .. }) => Ok(T::default()),
        result => result,
    }
}

/// The parts of an answer: a file's id, a length and that many bytes, again and again.
fn split(mut answer: &[u8]) -> Vec<(Uuid, &[u8])> {
    let mut parts = Vec::new();
    while let Some((id, rest)) = answer.split_first_chunk::<16>()
        && let Some((length, rest)) = rest.split_first_chunk::<4>()
        && let Some((sealed, rest)) = rest.split_at_checked(u32::from_be_bytes(*length) as usize)
    {
        parts.push((Uuid::from_bytes(*id), sealed));
        answer = rest;
    }
    parts
}

/// Whole or not at all, as two windows may do this at once. Without room for it, it is fetched again.
fn keep(folder: &Path, id: Uuid, sealed: &[u8]) {
    let unfinished = folder.join(format!("{}.tmp", Uuid::new_v4()));
    let kept = fs::create_dir_all(folder)
        .and_then(|()| fs::write(&unfinished, sealed))
        .and_then(|()| fs::rename(&unfinished, folder.join(id.to_string())));
    if kept.is_err() {
        let _ = fs::remove_file(unfinished);
    }
}

impl DriveClient {
    fn preview_folder(&self) -> Option<PathBuf> {
        lock(&self.previews).clone()
    }

    /// One that cannot be stored is only missed for speed, and is made again later.
    pub(crate) fn put_preview(
        &self,
        id: Uuid,
        key: &PreviewKey,
        contents_at: Option<i64>,
        picture: &[u8],
    ) -> Result<(), DriveError> {
        let sealed = key.seal(id, picture)?;
        if let Some(folder) = self.preview_folder() {
            keep(&folder, id, &sealed);
        }
        // The server refuses it if the file got other contents meanwhile.
        let made = contents_at.map(|at| format!("?contents_at={at}")).unwrap_or_default();
        let url = format!("{}/api/v1/{PATH}/{id}{made}", self.base_url);
        let sent = self.with_auth(self.http.put(&url)).timeout(TIMEOUT).body(sealed).send()?;
        or_none(check_response(sent).map(|_| ()))
    }

    fn fetch_previews(&self, keys: &HashMap<Uuid, (PreviewKey, Option<i64>)>, ids: &[Uuid]) -> Result<Vec<PhotoPreview>, DriveError> {
        let url = format!("{}/api/v1/{PATH}", self.base_url);
        let request = self.with_auth(self.http.post(&url)).timeout(TIMEOUT).json(&json!({ "ids": ids }));
        let answer = or_none(check_response(request.send()?).and_then(|answer| Ok(answer.bytes()?)))?;
        let folder = self.preview_folder();
        let opened = split(&answer).into_iter().filter_map(|(id, sealed)| {
            // One of earlier contents does not open. It counts as missing.
            let picture = keys.get(&id)?.0.open(id, sealed).ok()?;
            if let Some(folder) = &folder {
                keep(folder, id, sealed);
            }
            Some(PhotoPreview { node_id: id.to_string(), picture })
        });
        Ok(opened.collect())
    }
}

#[uniffi::export]
impl DriveClient {
    /// The previews of these files, without those that have none. Many at once are quick.
    pub fn photo_previews(&self, node_ids: Vec<String>) -> Result<Vec<PhotoPreview>, DriveError> {
        let ids = node_ids.iter().map(|id| parse_uuid(id, "node_id")).collect::<Result<Vec<_>, _>>()?;
        let keys = self.preview_keys(&ids)?;
        let mut found = Vec::with_capacity(ids.len());
        if let Some(folder) = self.preview_folder() {
            found.extend(keys.iter().filter_map(|(id, (key, _))| {
                let sealed = fs::read(folder.join(id.to_string())).ok()?;
                Some(PhotoPreview { node_id: id.to_string(), picture: key.open(*id, &sealed).ok()? })
            }));
        }
        let here: HashSet<&str> = found.iter().map(|preview| preview.node_id.as_str()).collect();
        let missing: Vec<Uuid> =
            keys.keys().filter(|id| !here.contains(id.to_string().as_str())).copied().collect();
        for part in missing.chunks(MOST_AT_ONCE) {
            found.extend(self.fetch_previews(&keys, part)?);
        }
        Ok(found)
    }

    /// Keep previews in this folder as well, sealed as they are on the server, and remove those of files
    /// that are gone. Only this drive's previews may be in it.
    pub fn keep_previews_in(&self, folder: String) -> Result<(), DriveError> {
        let folder = PathBuf::from(folder);
        fs::create_dir_all(&folder)?;
        *lock(&self.previews) = Some(folder.clone());
        let there: HashSet<Uuid> = self.media()?.into_iter().map(|media| media.id).collect();
        for entry in fs::read_dir(&folder)?.flatten() {
            let id = entry.file_name().to_str().and_then(|name| Uuid::parse_str(name).ok());
            if id.is_some_and(|id| !there.contains(&id)) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }

    /// Store a small picture of a photo or video for the other devices.
    pub fn store_photo_preview(&self, node_id: String, picture: Vec<u8>) -> Result<(), DriveError> {
        let id = parse_uuid(&node_id, "node_id")?;
        match self.preview_keys(&[id])?.get(&id) {
            Some((key, contents_at)) => self.put_preview(id, key, *contents_at, &picture),
            None => Err(DriveError::InvalidArgument { message: "this is no photo or video".to_string() }),
        }
    }

    /// Those that a device with the originals can make previews of, the newest first.
    pub fn photos_without_preview(&self) -> Result<Vec<PhotoWithoutPreview>, DriveError> {
        let there: Option<Vec<Uuid>> = or_none(self.get_json(PATH).map(Some))?;
        let Some(there) = there else { return Ok(Vec::new()) };
        let there: HashSet<Uuid> = there.into_iter().collect();
        let missing = self.media()?.into_iter().filter(|media| !there.contains(&media.id));
        Ok(missing
            .map(|media| PhotoWithoutPreview {
                node_id: media.id.to_string(),
                version: media.version,
                content: blake3::Hash::from(media.content).to_hex().to_string(),
                is_video: media.is_video,
                size_bytes: media.size_bytes,
            })
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_older_server_has_no_previews() {
        for status in [404, 405] {
            let answer = crate::map_http_error(reqwest::StatusCode::from_u16(status).unwrap(), "");
            assert_eq!(or_none(Err::<Vec<u8>, _>(answer)).unwrap(), [0u8; 0]);
        }
        let failed = crate::map_http_error(reqwest::StatusCode::BAD_GATEWAY, "");
        assert!(or_none(Err::<Vec<u8>, _>(failed)).is_err());
    }

    #[test]
    fn a_cut_answer_ends_early() {
        let (one, two) = (Uuid::new_v4(), Uuid::new_v4());
        let answer =
            [one.as_bytes(), &3u32.to_be_bytes()[..], b"abc", two.as_bytes(), &9u32.to_be_bytes(), b"de"].concat();
        assert_eq!(split(&answer), [(one, &b"abc"[..])]);
        assert!(split(b"nonsense").is_empty());
    }
}
